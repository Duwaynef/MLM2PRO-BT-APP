//! Which transport the MLM2XPRO uses. Stored as `ConnectionMode` in
//! `Monitors.Mlm2xPro.ConnectionMode`, so renaming a variant breaks saved
//! settings; a null, unknown or malformed value falls back to
//! [`ConnectionMode::Bluetooth`] instead of failing the file.
//!
//! Bluetooth is the only mode verified against anything; the other two are
//! **experimental**: they reuse the MLM2PRO's LAN stack (CurveZMQ on the same
//! ports, the same bootstrap service) because the vendor app talks to both
//! units that way, but no MLM2XPRO has confirmed it.

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    /// V3 Bluetooth only. The default, and the only mode tested.
    #[default]
    Bluetooth,
    /// Wi-Fi: the unit joins the home network (provisioned over Bluetooth) or
    /// runs its own hotspot, and the app talks CurveZMQ to it. Experimental.
    Wifi,
    /// USB cable: the unit serves a network link over USB-C. Experimental.
    Usb,
}

impl ConnectionMode {
    pub const ALL: [Self; 3] = [Self::Bluetooth, Self::Wifi, Self::Usb];

    /// Name shown in the UI. The experimental modes say so.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bluetooth => "Bluetooth Only",
            Self::Wifi => "Wi-Fi (experimental)",
            Self::Usb => "USB Cable (experimental)",
        }
    }

    /// One-line explanation of [`Self::label`], shown under the selector.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Bluetooth => "Shot data over V3 Bluetooth. No shot videos.",
            Self::Wifi | Self::Usb => "Experimental: not yet tried with an MLM2XPRO.",
        }
    }
}

impl<'de> Deserialize<'de> for ConnectionMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let name = raw
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        Ok(match name.as_deref() {
            Some("wifi") | Some("wi-fi") | Some("native_wifi") | Some("nativewifi") => Self::Wifi,
            Some("usb") => Self::Usb,
            _ => Self::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_roundtrips_through_its_variant_name() {
        for mode in ConnectionMode::ALL {
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{:?}\"", mode));
            let parsed: ConnectionMode = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, mode);
        }
    }

    #[test]
    fn a_null_or_unknown_mode_falls_back_to_bluetooth() {
        for raw in [
            "null",
            "\"nonsense\"",
            "42",
            "\"\"",
            "\"USB\"",
            "\"usb\"",
            "\"Wifi\"",
            "\"WI-FI\"",
        ] {
            let parsed: ConnectionMode = serde_json::from_str(raw).unwrap();
            let expected = if raw.to_ascii_lowercase().contains("usb") {
                ConnectionMode::Usb
            } else if raw.to_ascii_lowercase().contains('w') {
                ConnectionMode::Wifi
            } else {
                ConnectionMode::Bluetooth
            };
            assert_eq!(parsed, expected, "{raw}");
        }
    }

    #[test]
    fn every_mode_has_a_label_and_hint() {
        for mode in ConnectionMode::ALL {
            assert!(!mode.label().is_empty());
            assert!(!mode.hint().is_empty());
        }
        assert!(ConnectionMode::Wifi.label().contains("experimental"));
        assert!(ConnectionMode::Usb.label().contains("experimental"));
    }
}
