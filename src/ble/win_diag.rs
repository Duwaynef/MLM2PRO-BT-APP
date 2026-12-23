//! Windows-only diagnostics for a BLE connect that fails: what WinRT says
//! about the device, so a tester log shows why. Best effort and logging only:
//! every WinRT call has a short deadline and errors become text. The
//! address, names and keys are never logged, only the address type.
//!
//! The formatting helpers are plain Rust and tested on every platform; the
//! WinRT probe is `cfg(windows)`.

use std::time::Duration;

/// Deadline for the whole WinRT probe.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PROBE_LIMIT: Duration = Duration::from_secs(3);

/// How long removing the pairing may take.
#[cfg_attr(not(windows), allow(dead_code))]
pub const UNPAIR_LIMIT: Duration = Duration::from_secs(5);

/// Pause after a removed pairing, before the retry.
pub const AFTER_UNPAIR_DELAY: Duration = Duration::from_secs(1);

/// The error shown when the connect still fails after the pairing was removed.
pub const REFUSED_HINT: &str = "Windows refused the Bluetooth connection. Remove the MLM2 under Settings \u{2192} Bluetooth & devices, turn the unit off and on, and try again.";

/// The error shown on macOS when the system refused the connection.
pub const MACOS_REFUSED_HINT: &str = "macOS refused the Bluetooth connection. If the MLM2 is listed under System Settings \u{2192} Bluetooth, choose \u{201C}Forget This Device\u{201D}, turn the unit off and on, and try again.";

/// The platforms a refused connect has its own hint for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

/// The UI error for a connect the system refused, `None` when the plain
/// error stands. Windows: only after a stale pairing was removed and the
/// retry still failed. macOS (which can neither see nor remove a pairing):
/// the unit was found by the scan and both attempts failed.
pub fn refused_hint(
    platform: Platform,
    found_by_scan: bool,
    both_attempts_failed: bool,
    pairing_removed: bool,
) -> Option<&'static str> {
    if !both_attempts_failed {
        return None;
    }
    match platform {
        Platform::Windows => pairing_removed.then_some(REFUSED_HINT),
        Platform::MacOs => found_by_scan.then_some(MACOS_REFUSED_HINT),
        Platform::Other => None,
    }
}

/// The line for the log plus what the probe learned about the pairing.
pub struct FailureReport {
    pub line: String,
    pub paired: Option<bool>,
}

/// Whether a failed first connect call should remove the system's pairing.
/// Only a unit the probe reported as paired qualifies. Every bond policy
/// allows it: removing a bond never adds one (like `remove_for_stale_bond`
/// on Linux); `NoBond` forbids starting a pairing, not ending one.
pub fn should_remove_pairing(_policy: super::bond_policy::BondPolicy, paired: Option<bool>) -> bool {
    paired == Some(true)
}

/// Everything the probe could read; `None` where a call failed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Probe {
    /// `GattCommunicationStatus` of our own uncached services call.
    pub gatt_status: Option<String>,
    /// The protocol error byte, when the status is `ProtocolError`.
    pub protocol_error: Option<u8>,
    /// How many services that call returned.
    pub services: Option<u32>,
    /// `BluetoothLEDevice.ConnectionStatus`.
    pub connection: Option<String>,
    /// `BluetoothAddressType`.
    pub address_type: Option<String>,
    pub is_paired: Option<bool>,
    pub can_pair: Option<bool>,
    pub protection_level: Option<String>,
    /// The last advertisement's signal strength (dBm), from btleplug.
    pub rssi: Option<i16>,
    /// Why part of the probe is missing (lookup failure, timeout).
    pub note: Option<String>,
}

fn opt<T: std::fmt::Display>(v: &Option<T>) -> String {
    v.as_ref().map_or_else(|| "?".to_string(), |v| v.to_string())
}

/// The one log line for a failed connect attempt.
pub fn failure_line(attempt: &str, elapsed_ms: u128, probe: &Probe) -> String {
    let protocol = probe
        .protocol_error
        .map_or(String::new(), |b| format!(" (protocol error 0x{b:02X})"));
    let mut line = format!(
        "BLE Windows diagnostic ({attempt}, failed after {elapsed_ms} ms): GATT services call {}{protocol}, \
         services {}, connection {}, address type {}, paired {}, can pair {}, protection {}, last RSSI {}",
        opt(&probe.gatt_status),
        opt(&probe.services),
        opt(&probe.connection),
        opt(&probe.address_type),
        opt(&probe.is_paired),
        opt(&probe.can_pair),
        opt(&probe.protection_level),
        probe.rssi.map_or_else(|| "?".to_string(), |r| format!("{r} dBm")),
    );
    if let Some(note) = &probe.note {
        line.push_str(&format!("; {note}"));
    }
    line
}

/// The once-per-connect line: Bluetooth radio states and whether a USB link
/// to a unit is up.
pub fn preflight_line(radios: &[String], radio_note: Option<&str>, usb_link_up: bool) -> String {
    let radios = if radios.is_empty() {
        radio_note.map_or_else(|| "none found".to_string(), str::to_string)
    } else {
        radios.join(", ")
    };
    format!(
        "BLE Windows diagnostic: Bluetooth radio {radios}; USB/RNDIS link to a unit is {}",
        if usb_link_up { "UP" } else { "down" }
    )
}

#[cfg(windows)]
pub use win::{preflight, probe_blocking};

#[cfg(windows)]
mod win {
    use super::{preflight_line, Probe, PROBE_LIMIT};
    use crate::ble::bond::windows_pair::wait;
    use std::time::Instant;
    use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothLEDevice};
    use windows::Devices::Bluetooth::GenericAttributeProfile::GattCommunicationStatus;
    use windows::Devices::Radios::{Radio, RadioKind};

    fn gatt_text(s: GattCommunicationStatus) -> String {
        match s {
            GattCommunicationStatus::Success => "Success".into(),
            GattCommunicationStatus::Unreachable => "Unreachable".into(),
            GattCommunicationStatus::ProtocolError => "ProtocolError".into(),
            GattCommunicationStatus::AccessDenied => "AccessDenied".into(),
            other => format!("status {}", other.0),
        }
    }

    /// Read what WinRT knows about the device at `mac`. Blocking; call it
    /// from `spawn_blocking`.
    pub fn probe_blocking(mac: [u8; 6]) -> Probe {
        let mut p = Probe::default();
        let deadline = Instant::now() + PROBE_LIMIT;
        let device = match BluetoothLEDevice::FromBluetoothAddressAsync(super::super::bond::address_u64(mac))
            .map_err(|e| format!("device lookup: {e}"))
            .and_then(|op| wait(op, deadline, "device lookup"))
        {
            Ok(d) => d,
            Err(e) => {
                p.note = Some(e);
                return p;
            }
        };
        p.connection = device.ConnectionStatus().ok().map(|s| format!("{s:?}"));
        p.address_type = device.BluetoothAddressType().ok().map(|t| format!("{t:?}"));
        if let Ok(pairing) = device.DeviceInformation().and_then(|i| i.Pairing()) {
            p.is_paired = pairing.IsPaired().ok();
            p.can_pair = pairing.CanPair().ok();
            p.protection_level = pairing.ProtectionLevel().ok().map(|l| format!("{l:?}"));
        }
        match device
            .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .map_err(|e| format!("services call: {e}"))
            .and_then(|op| wait(op, deadline, "services call"))
        {
            Ok(result) => {
                p.gatt_status = result.Status().ok().map(gatt_text);
                p.protocol_error = result
                    .ProtocolError()
                    .and_then(|r| r.Value())
                    .ok();
                p.services = result
                    .Services()
                    .and_then(|s| s.Size())
                    .ok();
            }
            Err(e) => p.note = Some(e),
        }
        p
    }

    /// The preflight line: Bluetooth radio states and the USB link.
    pub fn preflight() -> String {
        let deadline = Instant::now() + PROBE_LIMIT;
        let mut note = None;
        let mut radios = Vec::new();
        match Radio::GetRadiosAsync()
            .map_err(|e| format!("radio lookup: {e}"))
            .and_then(|op| wait(op, deadline, "radio lookup"))
        {
            Ok(list) => {
                for radio in list {
                    if radio.Kind().ok() == Some(RadioKind::Bluetooth) {
                        radios.push(
                            radio
                                .State()
                                .map_or_else(|e| format!("state unreadable ({e})"), |s| format!("{s:?}")),
                        );
                    }
                }
            }
            Err(e) => note = Some(e),
        }
        let usb = crate::launch_monitor::mlm::mlm2pro::usb::detect_usb_device_ip().is_some();
        preflight_line(&radios, note.as_deref(), usb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_failure_line_shows_every_field_and_no_address() {
        let probe = Probe {
            gatt_status: Some("Unreachable".into()),
            protocol_error: None,
            services: Some(0),
            connection: Some("Disconnected".into()),
            address_type: Some("Public".into()),
            is_paired: Some(false),
            can_pair: Some(true),
            protection_level: Some("Default".into()),
            rssi: Some(-62),
            note: None,
        };
        let line = failure_line("attempt 1", 265, &probe);
        for part in [
            "attempt 1",
            "265 ms",
            "GATT services call Unreachable",
            "services 0",
            "connection Disconnected",
            "address type Public",
            "paired false",
            "can pair true",
            "protection Default",
            "last RSSI -62 dBm",
        ] {
            assert!(line.contains(part), "{part} in {line}");
        }
        assert!(!line.contains("protocol error"));
    }

    #[test]
    fn only_a_paired_unit_loses_its_pairing_under_every_policy() {
        use crate::ble::bond_policy::BondPolicy::*;
        for policy in [Current, NoBond, NoTrust, UndoAfter] {
            assert!(should_remove_pairing(policy, Some(true)), "{policy:?}");
            assert!(!should_remove_pairing(policy, Some(false)), "{policy:?}");
            assert!(!should_remove_pairing(policy, None), "{policy:?}");
        }
    }

    #[test]
    fn the_refused_hint_is_per_platform() {
        use Platform::*;
        // macOS: found by the scan and both attempts failed.
        assert_eq!(refused_hint(MacOs, true, true, false), Some(MACOS_REFUSED_HINT));
        assert!(MACOS_REFUSED_HINT.contains("Forget This Device"));
        // macOS: not found, or the first attempt worked.
        assert_eq!(refused_hint(MacOs, false, true, false), None);
        assert_eq!(refused_hint(MacOs, true, false, false), None);
        // Linux and the rest: never.
        assert_eq!(refused_hint(Other, true, true, true), None);
        // Windows: unchanged, only after a removed pairing.
        assert_eq!(refused_hint(Windows, true, true, true), Some(REFUSED_HINT));
        assert_eq!(refused_hint(Windows, true, true, false), None);
        assert_eq!(refused_hint(Windows, true, false, true), None);
    }

    #[test]
    fn missing_values_show_a_question_mark_and_the_note() {
        let probe = Probe {
            protocol_error: Some(0x0E),
            note: Some("device lookup: timed out".into()),
            ..Probe::default()
        };
        let line = failure_line("retry", 5, &probe);
        assert!(line.contains("protocol error 0x0E"));
        assert!(line.contains("connection ?"));
        assert!(line.ends_with("; device lookup: timed out"));
    }

    #[test]
    fn the_preflight_line_names_radio_and_usb_state() {
        let up = preflight_line(&["On".into()], None, true);
        assert!(up.contains("radio On") && up.contains("link to a unit is UP"));
        let none = preflight_line(&[], Some("radio lookup: timed out"), false);
        assert!(none.contains("radio radio lookup: timed out") && none.contains("is down"));
        assert!(preflight_line(&[], None, false).contains("none found"));
    }
}
