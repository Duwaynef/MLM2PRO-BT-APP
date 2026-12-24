//! Frame pumping between the USB data endpoints and the network link.
//!
//! Platform-neutral on purpose: the USB side is nusb endpoints behind
//! `std::io::Read`/`Write`, the network side is the [`FrameSource`]/
//! [`FrameSink`] traits (macOS implements them with the feth pair + BPF;
//! tests use synthetic frames). Only [`run_bridge`]'s callers are
//! platform-specific.

use crate::rndis::{self, Inbound};
#[cfg(target_os = "macos")]
use crate::usb::{Control, Usb, BULK_BUFFER};
#[cfg(target_os = "macos")]
use std::io::{Read, Write};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::time::Duration;

/// Network -> USB side: blocks until frames arrive (or the read timeout
/// elapses) and appends them to `out`. Returns `false` when shut down.
pub trait FrameSource: Send {
    fn read_frames(&mut self, out: &mut Vec<Vec<u8>>) -> std::io::Result<bool>;
}

/// USB -> network side.
pub trait FrameSink: Send {
    fn write_frame(&mut self, frame: &[u8]) -> std::io::Result<()>;
}

/// Pure: parse one bulk-IN transfer and forward every frame it carries.
pub fn pump_rx(raw: &[u8], sink: &mut dyn FrameSink) -> std::io::Result<usize> {
    let mut forwarded = 0;
    for msg in rndis::parse_inbound(raw) {
        if let Inbound::Packet { frame } = msg {
            sink.write_frame(&frame)?;
            forwarded += 1;
        }
    }
    Ok(forwarded)
}

/// Pure: one frame as one bulk-OUT transfer. The host must not send
/// zero-length packets; when the transfer length is a multiple of the
/// endpoint's max packet size, one extra `0x00` byte turns it into a short
/// packet instead (the device tolerates trailing bytes past the last
/// `MessageLength` — the same trick the Linux `usbnet` layer uses).
pub fn build_tx_transfer(frame: &[u8], max_packet_size: usize) -> Vec<u8> {
    let mut out = rndis::build_packet_msg(frame);
    if max_packet_size > 0 && out.len().is_multiple_of(max_packet_size) {
        out.push(0x00);
    }
    out
}

/// Run the bridge until `shutdown` is set: device -> link on one thread,
/// link -> device on another, control-channel keepalives on the calling
/// thread. Errors on the data paths end the bridge (the device went away);
/// the control loop ends when told to stop.
#[cfg(target_os = "macos")]
pub fn run_bridge(
    usb: &mut Usb,
    mut source: impl FrameSource + 'static,
    mut sink: impl FrameSink + 'static,
    shutdown: Arc<AtomicBool>,
) -> std::io::Result<()> {
    let (mut bulk_out, max_packet_size) = usb.bulk_out().map_err(std::io::Error::other)?;
    let mut bulk_in = usb.bulk_in().map_err(std::io::Error::other)?;
    // Without a timeout an idle link would never notice the shutdown.
    bulk_in.set_read_timeout(Duration::from_millis(200));
    let control = usb.control();

    // Device -> network.
    let rx_shutdown = Arc::clone(&shutdown);
    let rx = std::thread::Builder::new().name("usb-rx".into()).spawn(
        move || -> std::io::Result<()> {
            let _stop = StopOnDrop(Arc::clone(&rx_shutdown));
            let mut buf = vec![0u8; BULK_BUFFER];
            while !rx_shutdown.load(Ordering::Relaxed) {
                let n = match bulk_in.read(&mut buf) {
                    Ok(0) => continue,
                    Ok(n) => n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::Interrupted | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue
                    }
                    // Device unplugged or the endpoint died: stop the bridge.
                    Err(e) => return Err(e),
                };
                pump_rx(&buf[..n], &mut sink)?;
            }
            Ok(())
        },
    )?;

    // Network -> device.
    let tx_shutdown = Arc::clone(&shutdown);
    let tx =
        std::thread::Builder::new()
            .name("usb-tx".into())
            .spawn(move || -> std::io::Result<()> {
                let _stop = StopOnDrop(Arc::clone(&tx_shutdown));
                let mut frames: Vec<Vec<u8>> = Vec::new();
                while !tx_shutdown.load(Ordering::Relaxed) {
                    frames.clear();
                    if !source.read_frames(&mut frames)? {
                        break;
                    }
                    for frame in frames.drain(..) {
                        let transfer = build_tx_transfer(&frame, max_packet_size);
                        bulk_out.write_all(&transfer)?;
                        // `EndpointWrite` buffers until flushed; per-frame latency
                        // matters more than batching at these rates.
                        bulk_out.flush()?;
                    }
                }
                Ok(())
            });
    let tx = match tx {
        Ok(tx) => tx,
        Err(e) => {
            shutdown.store(true, Ordering::Relaxed);
            let _ = rx.join();
            return Err(e);
        }
    };

    // Control channel: the device may push INDICATE_STATUS and its own
    // KEEPALIVEs; a KEEPALIVE left unanswered can make it drop the host.
    let mut result = Ok(());
    while !shutdown.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(2));
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        result = drain_keepalives(&control);
        if result.is_err() {
            break; // control channel gone
        }
    }

    shutdown.store(true, Ordering::Relaxed);
    // The data threads know best why the bridge ended.
    for thread in [rx, tx] {
        match thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return_first(&mut result, e),
            Err(_) => return_first(&mut result, std::io::Error::other("a data thread panicked")),
        }
    }
    result
}

#[cfg(target_os = "macos")]
fn return_first(result: &mut std::io::Result<()>, e: std::io::Error) {
    if result.is_ok() {
        *result = Err(e);
    }
}

/// Ends the whole bridge when one of its data threads ends.
#[cfg(target_os = "macos")]
struct StopOnDrop(Arc<AtomicBool>);

#[cfg(target_os = "macos")]
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Answer device-initiated keepalives from whatever the control channel has
/// queued (a short read means "nothing queued", not an error).
#[cfg(target_os = "macos")]
fn drain_keepalives(control: &Control) -> std::io::Result<()> {
    let messages = control.drain().map_err(std::io::Error::other)?;
    for msg in messages {
        if let Inbound::KeepAlive { request_id } = msg {
            control
                .send_command(&rndis::build_keep_alive_complete(
                    request_id,
                    rndis::STATUS_SUCCESS,
                ))
                .map_err(std::io::Error::other)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct CapturingSink {
        frames: Vec<Vec<u8>>,
    }

    impl FrameSink for CapturingSink {
        fn write_frame(&mut self, frame: &[u8]) -> std::io::Result<()> {
            self.frames.push(frame.to_vec());
            Ok(())
        }
    }

    /// A source with one scripted batch, then shutdown — the contract
    /// [`crate::bridge::run_bridge`]'s TX thread relies on.
    struct ScriptedSource {
        batches: Vec<Vec<Vec<u8>>>,
    }

    impl FrameSource for ScriptedSource {
        fn read_frames(&mut self, out: &mut Vec<Vec<u8>>) -> std::io::Result<bool> {
            if self.batches.is_empty() {
                return Ok(false);
            }
            out.extend(self.batches.remove(0));
            Ok(true)
        }
    }

    #[test]
    fn scripted_source_delivers_its_batches_then_stops() {
        let mut source = ScriptedSource {
            batches: vec![vec![frame(4), frame(5)], vec![frame(6)]],
        };
        let mut first = Vec::new();
        assert!(source.read_frames(&mut first).unwrap());
        assert_eq!(first, vec![frame(4), frame(5)]);
        let mut second = Vec::new();
        assert!(source.read_frames(&mut second).unwrap());
        assert_eq!(second, vec![frame(6)]);
        let mut third = Vec::new();
        assert!(!source.read_frames(&mut third).unwrap());
        assert!(third.is_empty());
    }

    fn frame(tag: u8) -> Vec<u8> {
        let mut f = vec![0x5au8; 60];
        f[59] = tag;
        f
    }

    #[test]
    fn pump_rx_forwards_every_frame_of_an_aggregated_transfer() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&rndis::build_packet_msg(&frame(1)));
        raw.extend_from_slice(&rndis::build_packet_msg(&frame(2)));
        raw.extend_from_slice(&[0x00; 5]); // trailing padding

        let mut sink = CapturingSink::default();
        let n = pump_rx(&raw, &mut sink).unwrap();
        assert_eq!(n, 2);
        assert_eq!(sink.frames, vec![frame(1), frame(2)]);
    }

    #[test]
    fn pump_rx_ignores_control_noise_in_a_transfer() {
        // A keepalive interleaved with a packet: only the frame is forwarded.
        let mut raw = Vec::new();
        raw.extend_from_slice(&rndis::build_keep_alive(3));
        raw.extend_from_slice(&rndis::build_packet_msg(&frame(9)));
        let mut sink = CapturingSink::default();
        assert_eq!(pump_rx(&raw, &mut sink).unwrap(), 1);
        assert_eq!(sink.frames, vec![frame(9)]);
    }

    #[test]
    fn tx_transfer_appends_one_byte_only_when_needed() {
        // 44-byte header + 468-byte frame = 512 = one max-packet multiple:
        // the transfer needs the short-packet byte.
        let frame512 = vec![0x11u8; 468];
        let t = build_tx_transfer(&frame512, 512);
        assert_eq!(t.len(), 513);
        assert_eq!(t[512], 0x00);

        // A non-multiple gets no extra byte.
        let t = build_tx_transfer(&frame(1), 512);
        assert_eq!(t.len(), rndis::PACKET_MSG_HEADER + 60);

        // Zero max-packet-size (unknown) never appends.
        let t = build_tx_transfer(&frame512, 0);
        assert_eq!(t.len(), 512);
    }

    #[test]
    fn tx_transfer_round_trips_through_the_parser() {
        let f = frame(7);
        let transfer = build_tx_transfer(&f, 512);
        let parsed = rndis::parse_inbound(&transfer);
        assert_eq!(parsed, vec![Inbound::Packet { frame: f }]);
    }
}
