//! USB side of the bridge, via [nusb] (IOKit on macOS, usbfs on Linux — this
//! module is platform-neutral on purpose so it compiles and is type-checked
//! everywhere; the bridge itself only runs on macOS, where the OS has no
//! RNDIS driver).
//!
//! Device facts (from the `mlm2pro-usb` research skill): the MLM2PRO is a
//! Rockchip `2207:0019` RNDIS gadget — interface 0 is the RNDIS communication
//! class (`e0/01/03`, interrupt-IN `0x82` for notifications), interface 1 is
//! the data class (`0a/00/00`, bulk-OUT `0x01`, bulk-IN `0x81`). `bDeviceClass`
//! is `0x00` (composite), so macOS may not configure the device
//! automatically — [`Usb::open`] does it explicitly.
//!
//! [nusb]: https://docs.rs/nusb

use crate::rndis;
use nusb::descriptors::TransferType;
use nusb::transfer::{
    Bulk, ControlIn, ControlOut, ControlType, In, Out, Recipient, TransferError,
};
use nusb::MaybeFuture;
use std::time::Duration;

/// The MLM2PRO's USB identity.
pub const MLM2PRO_VID: u16 = 0x2207;
pub const MLM2PRO_PID: u16 = 0x0019;

/// USB control request: host -> device, an encapsulated RNDIS command.
const SEND_ENCAPSULATED_COMMAND: u8 = 0x00;
/// USB control request: device -> host, the next queued encapsulated response.
const GET_ENCAPSULATED_RESPONSE: u8 = 0x01;

/// Control timeout. The spec allows 10 s; ActiveSync/Linux use 5 s.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// `GET_ENCAPSULATED_RESPONSE` polling: with no response queued the device
/// returns a single `0x00` byte instead of stalling, so a short read means
/// "not ready" — poll, do not fail.
const RESPONSE_POLLS: usize = 10;
const RESPONSE_POLL_INTERVAL: Duration = Duration::from_millis(40);
/// Control response buffer. The spec minimum is 1024; Windows uses 1025.
/// `ControlIn.length` is u16 (the SETUP packet's wLength).
const RESPONSE_BUF: u16 = 1536;
/// `MaxTransferSize` declared in `INITIALIZE`: a large value is the only way
/// to make the device aggregate many `PACKET_MSG`s into one bulk-IN transfer.
/// 16 KiB is the spec ceiling for USB 1.1-era devices and plenty for USB 2.0.
pub const MAX_TRANSFER_SIZE: u32 = 16384;
/// Bulk endpoint buffers: at least the declared `MaxTransferSize`.
pub const BULK_BUFFER: usize = 16 * 1024 + 512;

/// What the startup sequence learned from the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupInfo {
    /// `OID_802_3_PERMANENT_ADDRESS` — the address the feth system side gets.
    pub device_mac: [u8; 6],
    /// The device's accepted `MaxTransferSize`.
    pub max_transfer_size: u32,
    /// `MaxPacketsPerMessage` (0 is reported by some devices; treated as 1).
    pub max_packets_per_message: u32,
    /// `PacketAlignmentFactor` (clamped to 7; alignment = 1 << factor).
    pub alignment_factor: u32,
}

/// The RNDIS control channel: serialized encapsulated commands/responses.
/// `nusb::Interface` is reference-counted, so clones share one claim.
#[derive(Clone)]
pub struct Control {
    intf: nusb::Interface,
}

impl Control {
    pub fn send_command(&self, cmd: &[u8]) -> Result<(), String> {
        self.intf
            .control_out(
                ControlOut {
                    // CDC class requests: gadgets stall vendor ones.
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: SEND_ENCAPSULATED_COMMAND,
                    value: 0,
                    index: self.intf.interface_number() as u16,
                    data: cmd,
                },
                CONTROL_TIMEOUT,
            )
            .wait()
            .map_err(|e| format!("SEND_ENCAPSULATED_COMMAND: {e}"))
    }

    /// The next queued response; short or empty if there is none.
    fn get_response(&self) -> Result<Vec<u8>, String> {
        let response = self
            .intf
            .control_in(
                ControlIn {
                    // CDC class requests: gadgets stall vendor ones.
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: GET_ENCAPSULATED_RESPONSE,
                    value: 0,
                    index: self.intf.interface_number() as u16,
                    length: RESPONSE_BUF,
                },
                CONTROL_TIMEOUT,
            )
            .wait();
        match response {
            Ok(data) => Ok(data),
            // Linux gadgets stall when nothing is queued, instead of sending the
            // single byte the specification asks for.
            Err(TransferError::Stall) => Ok(Vec::new()),
            Err(e) => Err(format!("GET_ENCAPSULATED_RESPONSE: {e}")),
        }
    }

    /// One command in flight at a time (the device queues responses but has
    /// no way to select one): send, then poll for the next full response.
    pub fn exchange(&self, cmd: &[u8]) -> Result<Vec<u8>, String> {
        self.send_command(cmd)?;
        for _ in 0..RESPONSE_POLLS {
            let resp = self.get_response()?;
            if resp.len() >= 8 {
                return Ok(resp);
            }
            std::thread::sleep(RESPONSE_POLL_INTERVAL);
        }
        Err("no RNDIS response after polling".to_string())
    }

    /// Drain whatever the device queued without sending a command. Used to
    /// answer device-initiated `KEEPALIVE`s (a host that never answers one may
    /// be considered dead) and to observe media indications.
    pub fn drain(&self) -> Result<Vec<rndis::Inbound>, String> {
        let mut out = Vec::new();
        // A couple of polls: the queue may hold more than one message.
        for _ in 0..2 {
            let resp = self.get_response()?;
            if resp.len() < 8 {
                break;
            }
            out.extend(rndis::parse_inbound(&resp));
        }
        Ok(out)
    }
}

/// An opened MLM2PRO: claimed interfaces + request-id counter.
pub struct Usb {
    #[allow(dead_code)]
    device: nusb::Device,
    control: Control,
    data: nusb::Interface,
    request_id: u32,
}

/// Find the MLM2PRO (or any RNDIS gadget with the given identity).
pub fn find_device(vid: u16, pid: u16) -> Result<nusb::DeviceInfo, String> {
    let devices = nusb::list_devices()
        .wait()
        .map_err(|e| format!("list_devices: {e}"))?;
    devices
        .into_iter()
        .find(|d| d.vendor_id() == vid && d.product_id() == pid)
        .ok_or_else(|| {
            format!(
                "no {vid:04x}:{pid:04x} device - is the MLM2PRO plugged in with a data-capable cable?"
            )
        })
}

/// Everything connected, for `--list` (needs no root).
pub fn list_known() -> Vec<(u16, u16, String)> {
    let Ok(devices) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    devices
        .into_iter()
        .map(|d| {
            (
                d.vendor_id(),
                d.product_id(),
                d.product_string().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

impl Usb {
    pub fn open(vid: u16, pid: u16) -> Result<Self, String> {
        let info = find_device(vid, pid)?;
        let device = info
            .open()
            .wait()
            .map_err(|e| format!("open: {e}"))?;
        // Composite-class devices may come up unconfigured on macOS.
        if device.active_configuration().is_err() {
            device
                .set_configuration(1)
                .wait()
                .map_err(|e| format!("set_configuration: {e}"))?;
        }
        let control = device
            .claim_interface(0)
            .wait()
            .map_err(|e| format!("claim interface 0: {e}"))?;
        let data = device
            .claim_interface(1)
            .wait()
            .map_err(|e| format!("claim interface 1: {e}"))?;
        Ok(Self {
            device,
            control: Control { intf: control.clone() },
            data,
            request_id: 0,
        })
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }

    fn next_request_id(&mut self) -> u32 {
        self.request_id += 1;
        self.request_id
    }

    /// The startup sequence (mirrors the Linux RNDIS host driver's bind):
    /// `INITIALIZE` -> `QUERY(OID_802_3_PERMANENT_ADDRESS)` ->
    /// `SET(OID_GEN_CURRENT_PACKET_FILTER)`.
    pub fn startup(&mut self) -> Result<StartupInfo, String> {
        let rid = self.next_request_id();
        let resp = self
            .control
            .exchange(&rndis::build_initialize(rid, MAX_TRANSFER_SIZE))?;
        let init = rndis::parse_initialize_complete(&resp)
            .ok_or_else(|| "INITIALIZE: no completion in the response".to_string())?;
        if init.request_id != rid {
            return Err(format!(
                "INITIALIZE: completion for request {} (wanted {rid})",
                init.request_id
            ));
        }
        if rndis::status_is_failure(init.status) {
            return Err(format!(
                "INITIALIZE failed: {:#010x} ({})",
                init.status,
                rndis::status_name(init.status)
            ));
        }

        let rid = self.next_request_id();
        let resp = self.control.exchange(&rndis::build_query(
            rid,
            rndis::OID_802_3_PERMANENT_ADDRESS,
            48,
        ))?;
        let mac = rndis::query_info(&resp, rid)
            .and_then(|info| {
                (info.len() >= 6)
                    .then(|| [info[0], info[1], info[2], info[3], info[4], info[5]])
            })
            .ok_or_else(|| "QUERY permanent address: no 6-byte MAC in the response".to_string())?;

        let rid = self.next_request_id();
        let resp = self
            .control
            .exchange(&rndis::build_set_packet_filter(rid, rndis::PKT_FILTER_DEFAULT))?;
        let set = rndis::parse_set_complete(&resp)
            .ok_or_else(|| "SET packet filter: no completion".to_string())?;
        if set.status != rndis::STATUS_SUCCESS {
            return Err(format!(
                "SET packet filter failed: {:#010x} ({})",
                set.status,
                rndis::status_name(set.status)
            ));
        }

        Ok(StartupInfo {
            device_mac: mac,
            max_transfer_size: init.max_transfer_size,
            // Some devices report 0; that means "one packet per message".
            max_packets_per_message: init.max_packets_per_message.max(1),
            // A factor above 7 would compute an absurd alignment; clamp it.
            alignment_factor: init.alignment_factor.min(7),
        })
    }

    /// Best-effort teardown: stop the data flow (filter = 0), then `HALT`
    /// (the device does not reply to it).
    pub fn shutdown_rndis(&mut self) {
        let rid = self.next_request_id();
        let _ = self
            .control
            .exchange(&rndis::build_set_packet_filter(rid, 0));
        let _ = self.control.send_command(&rndis::build_halt());
    }

    /// The bulk-OUT writer (network -> device) and its endpoint's max packet
    /// size (for the zero-length-packet-avoidance byte).
    pub fn bulk_out(&self) -> Result<(nusb::io::EndpointWrite<Bulk>, usize), String> {
        let ep = self
            .data
            .endpoint::<Bulk, Out>(bulk_address(&self.data, false)?)
            .map_err(|e| format!("bulk-out endpoint: {e}"))?;
        let max_packet_size = ep.max_packet_size();
        Ok((ep.writer(BULK_BUFFER), max_packet_size))
    }

    /// The bulk-IN reader (device -> network).
    pub fn bulk_in(&self) -> Result<nusb::io::EndpointRead<Bulk>, String> {
        let ep = self
            .data
            .endpoint::<Bulk, In>(bulk_address(&self.data, true)?)
            .map_err(|e| format!("bulk-in endpoint: {e}"))?;
        Ok(ep.reader(BULK_BUFFER))
    }
}

/// The data interface's bulk endpoint address, read from the descriptor
/// (0x01 out / 0x81 in on every RNDIS device seen so far, but the descriptor
/// is the source of truth).
fn bulk_address(intf: &nusb::Interface, want_in: bool) -> Result<u8, String> {
    let descriptor = intf
        .descriptor()
        .ok_or_else(|| "no interface descriptor".to_string())?;
    for ep in descriptor.endpoints() {
        if ep.transfer_type() != TransferType::Bulk {
            continue;
        }
        if (ep.address() & 0x80 != 0) == want_in {
            return Ok(ep.address());
        }
    }
    Err("no bulk endpoint on the data interface".to_string())
}