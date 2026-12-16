//! Which of the MLM2PRO's two transports is in use, and which Wi-Fi network it
//! joins once it is awake.

use serde::{Deserialize, Deserializer, Serialize};

/// Stored as `ConnectionMode` in `Settings.json`, so renaming a
/// variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    #[default]
    ThirdPartyBle,
    NativeWifi,
}

/// Which Wi-Fi network the MLM2PRO joins in [`ConnectionMode::NativeWifi`].
///
/// Stored as `WifiMode` in `Settings.json`, so renaming a variant breaks saved
/// settings. Like [`ConnectionMode`] a missing key means the first variant, so
/// files written before this setting existed keep their behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum WifiMode {
    /// **Home Wi-Fi (Local Network).** The app provisions the user's router
    /// credentials over BLE (`ConnectNetwork` 0x0024 + `ChangeDevConnection`
    /// `[01 00]`) and the unit joins that network as a client. The direct-AP
    /// address `192.168.35.1` is never dialled.
    #[default]
    LocalNetwork,
    /// **Direct Connect (MLM2PRO Hotspot).** The unit runs its own access
    /// point; this computer joins that hotspot and talks to `192.168.35.1`.
    /// The router credentials are not needed and are not sent.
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
