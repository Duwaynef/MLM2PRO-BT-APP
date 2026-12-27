//! Which of the MLM2PRO's transports is in use, and which Wi-Fi network it
//! joins once it is awake.

use serde::{Deserialize, Deserializer, Serialize};

/// Stored as `ConnectionMode` in `Settings.json`, so renaming a
/// variant breaks saved settings. A null, unknown or malformed value falls
/// back to [`ConnectionMode::ThirdPartyBle`] instead of failing the file,
/// the same rule [`WifiMode`] follows.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    #[default]
    ThirdPartyBle,
    NativeWifi,
    /// **USB cable.** The unit's USB-C port is a RNDIS network gadget: the
    /// app talks to `192.168.36.1` over the link the unit itself serves.
    /// No Bluetooth and no Wi-Fi join are involved; the data plane is the
    /// same FW 4.x RDC stack as [`ConnectionMode::NativeWifi`].
    Usb,
}

impl ConnectionMode {
    pub const ALL: [Self; 3] = [Self::ThirdPartyBle, Self::NativeWifi, Self::Usb];

    /// Name shown in the UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::ThirdPartyBle => "Bluetooth Only (3rd-Party)",
            Self::NativeWifi => "Wi-Fi + Bluetooth (Full Features)",
            Self::Usb => "USB Cable (Full Features)",
        }
    }

    /// One-line explanation of [`Self::label`], shown under the selector.
    pub fn hint(self) -> &'static str {
        match self {
            Self::ThirdPartyBle => {
                "Shot data over the 3rd-party Bluetooth handshake. No live \
                 video, shot clips or alignment."
            }
            Self::NativeWifi => {
                "Full features over Wi-Fi: the MLM2PRO joins your network or \
                 runs its own hotspot, with Bluetooth for provisioning."
            }
            Self::Usb => {
                "Full features over the USB-C cable: plug in a data-capable \
                 cable and connect. No Wi-Fi or Bluetooth setup needed."
            }
        }
    }
}

/// A null, unknown or malformed mode falls back to [`ConnectionMode::default`]
/// instead of failing the whole file.
impl<'de> Deserialize<'de> for ConnectionMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let name = raw
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        Ok(match name.as_deref() {
            Some("nativewifi") | Some("native_wifi") | Some("native-wifi") => Self::NativeWifi,
            Some("usb") => Self::Usb,
            _ => Self::default(),
        })
    }
}

/// Which Wi-Fi network the MLM2PRO joins in [`ConnectionMode::NativeWifi`].
///
/// Stored as `WifiMode` in `Settings.json`, so renaming a variant breaks saved
/// settings. Like [`ConnectionMode`] a missing key means the first variant, so
/// files written before this setting existed keep their behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum WifiMode {
    /// **Home Wi-Fi (Local Network).** The app provisions the user's router
    /// join data over BLE (`ConnectNetwork` 0x0024 + `ChangeDevConnection`
    /// `[01 00]`) and the unit joins that network as a client. The direct-AP
    /// address `192.168.35.1` is never dialled.
    #[default]
    LocalNetwork,
    /// **Direct Connect (MLM2PRO Hotspot).** The unit runs its own access
    /// point; this computer joins that hotspot and talks to `192.168.35.1`.
    /// The router phrase is not needed and is not sent.
    DirectAp,
}

impl WifiMode {
    pub const ALL: [Self; 2] = [Self::LocalNetwork, Self::DirectAp];

    /// Name shown in the UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalNetwork => "Home Wi-Fi (Local Network)",
            Self::DirectAp => "Direct Connect (MLM2PRO Hotspot)",
        }
    }

    /// One-line explanation of [`Self::label`], shown under the selector.
    pub fn hint(self) -> &'static str {
        match self {
            Self::LocalNetwork => {
                "The MLM2PRO joins your Wi-Fi network as a client. Computer and \
                 MLM2PRO must be on that same network."
            }
            Self::DirectAp => {
                "The MLM2PRO runs its own Wi-Fi hotspot and this computer joins \
                 it. No home Wi-Fi details are needed."
            }
        }
    }
}

/// A null, unknown or malformed mode falls back to [`WifiMode::LocalNetwork`],
/// the behaviour every `Settings.json` written before this setting existed has,
/// instead of failing the whole file.
impl<'de> Deserialize<'de> for WifiMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let name = raw
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        Ok(match name.as_deref() {
            Some("directap") | Some("direct-ap") | Some("direct_ap") => Self::DirectAp,
            _ => Self::default(),
        })
    }
}

/// Owner-approved recommendation (2026-12-26), shown as a weak note under
/// the Connection Mode row — never a popup, never a snackbar.
pub const FW6_BLE_RECOMMENDATION: &str = "For an MLM2PRO on FW 6, Wi-Fi or USB is \
     recommended. Over Bluetooth the unit cannot be disarmed from the app.";

/// Whether [`FW6_BLE_RECOMMENDATION`] shows: 3rd-party BLE mode AND the
/// known/last FW 6 identity. With the firmware unknown (no 3rd-party BLE
/// connect yet, or an FW 4.x unit) it shows nothing.
pub fn fw6_ble_recommendation(
    mode: ConnectionMode,
    fw6_identity: bool,
) -> Option<&'static str> {
    (mode == ConnectionMode::ThirdPartyBle && fw6_identity).then_some(FW6_BLE_RECOMMENDATION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fw6_ble_recommendation_shows_only_on_ble_with_a_known_fw6() {
        assert_eq!(
            fw6_ble_recommendation(ConnectionMode::ThirdPartyBle, true),
            Some(FW6_BLE_RECOMMENDATION)
        );
        assert_eq!(
            fw6_ble_recommendation(ConnectionMode::ThirdPartyBle, false),
            None
        );
        assert_eq!(
            fw6_ble_recommendation(ConnectionMode::NativeWifi, true),
            None
        );
        assert_eq!(fw6_ble_recommendation(ConnectionMode::Usb, true), None);
    }

    #[test]
    fn connection_mode_roundtrips_through_its_variant_name() {
        for mode in ConnectionMode::ALL {
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(
                json,
                format!("\"{:?}\"", mode),
                "{mode:?} serializes as its name"
            );
            let parsed: ConnectionMode = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, mode);
        }
    }

    #[test]
    fn usb_mode_is_the_stored_form() {
        assert_eq!(
            serde_json::to_string(&ConnectionMode::Usb).unwrap(),
            "\"Usb\""
        );
        let parsed: ConnectionMode = serde_json::from_str("\"Usb\"").unwrap();
        assert_eq!(parsed, ConnectionMode::Usb);
    }

    #[test]
    fn a_null_or_unknown_mode_falls_back_instead_of_failing_the_file() {
        for raw in [
            "null",
            "\"nonsense\"",
            "42",
            "\"\"",
            "\"usb\"",
            "\"USB\"",
            "\"Usb\"",
        ] {
            let parsed: ConnectionMode = serde_json::from_str(raw).unwrap();
            let expected = if raw.to_ascii_lowercase().contains("usb") {
                ConnectionMode::Usb
            } else {
                ConnectionMode::ThirdPartyBle
            };
            assert_eq!(parsed, expected, "{raw}");
        }
        // The Wi-Fi spellings stay accepted too.
        for raw in ["\"NativeWifi\"", "\"native_wifi\"", "\"native-wifi\""] {
            let parsed: ConnectionMode = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed, ConnectionMode::NativeWifi, "{raw}");
        }
    }

    #[test]
    fn every_mode_has_a_label_and_hint() {
        for mode in ConnectionMode::ALL {
            assert!(!mode.label().is_empty());
            assert!(!mode.hint().is_empty());
        }
    }
}
