//! MLM2PRO settings, stored as `Monitors.Mlm2Pro` in `Settings.json`.

use crate::launch_monitor::mlm::profile::{
    link_cache_coded_values_mut, scramble_values, unscramble_values,
};
use crate::launch_monitor::mlm2pro::{ConnectionMode, WifiMode};
use crate::settings::deserialize_null_default;
use crate::ui::window_place::SavedPlace;
use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

pub use crate::launch_monitor::mlm::profile::LinkProfile;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Mlm2ProSettings {
    pub connection_mode: ConnectionMode,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub bluetooth_device_name: String,
    pub auto_wake: bool,
    #[serde(
        rename = "KnownBluetoothIDs",
        deserialize_with = "deserialize_null_default"
    )]
    pub known_bluetooth_ids: Vec<String>,
    /// Told to the unit in every connection mode.
    pub ball_type: BallType,
    /// Experimental: a live video of the impact camera opens while the unit
    /// waits for a ball (FW 6 over Wi-Fi or USB). Off by default.
    pub show_ball_position_video: bool,
    /// Where the user left that window.
    pub ball_video_window: SavedPlace,
    /// How long it stays open after the ball is ready, in seconds.
    #[serde(deserialize_with = "close_delay_or_default")]
    pub ball_video_close_delay: f64,
    /// Never close it because the ball is ready (a shot, disarm or
    /// disconnect still closes it).
    pub ball_video_stay_open: bool,
    /// Air pressure in hPa and temperature in °C (FW 6 V3 session info).
    pub barometer: f64,
    pub temperature: f64,
    /// Tell the unit which club the simulator has selected (FW 6 V3).
    pub send_club_selection: bool,
    /// Seconds until the unit sleeps and switches off (FW 6 V3). Zero for
    /// either leaves the unit's own times.
    pub sleep_seconds: u32,
    pub turn_off_seconds: u32,
    #[serde(flatten)]
    pub native_wifi: NativeWifiSettings,
    #[serde(flatten)]
    pub web_api: WebApiSettings,
    #[serde(flatten)]
    pub usb: UsbSettings,
}

/// A close delay outside its range or not a number is the default.
pub(crate) fn close_delay_or_default<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value.as_f64() {
        Some(v) if (0.0..=MAX_BALL_VIDEO_CLOSE_DELAY).contains(&v) => v,
        _ => DEFAULT_BALL_VIDEO_CLOSE_DELAY,
    })
}

/// Seconds the ball position video stays after the ball is ready.
pub const DEFAULT_BALL_VIDEO_CLOSE_DELAY: f64 = 1.5;
pub const MAX_BALL_VIDEO_CLOSE_DELAY: f64 = 10.0;

impl Mlm2ProSettings {
    /// The close delay within its range, whatever the file says.
    pub fn ball_video_close_delay(&self) -> f64 {
        if self.ball_video_close_delay.is_finite() {
            self.ball_video_close_delay
                .clamp(0.0, MAX_BALL_VIDEO_CLOSE_DELAY)
        } else {
            DEFAULT_BALL_VIDEO_CLOSE_DELAY
        }
    }
}

impl Default for Mlm2ProSettings {
    fn default() -> Self {
        Self {
            connection_mode: ConnectionMode::ThirdPartyBle,
            bluetooth_device_name: "MLM2-".to_string(),
            auto_wake: true,
            known_bluetooth_ids: Vec::new(),
            ball_type: BallType::default(),
            show_ball_position_video: false,
            ball_video_window: SavedPlace::default(),
            ball_video_close_delay: DEFAULT_BALL_VIDEO_CLOSE_DELAY,
            ball_video_stay_open: false,
            barometer: crate::launch_monitor::mlm::ids::DEFAULT_BAROMETER_HPA,
            temperature: crate::launch_monitor::mlm::ids::DEFAULT_TEMPERATURE_C,
            send_club_selection: true,
            sleep_seconds: 0,
            turn_off_seconds: 0,
            native_wifi: NativeWifiSettings::default(),
            web_api: WebApiSettings::default(),
            usb: UsbSettings::default(),
        }
    }
}

impl Mlm2ProSettings {
    /// Take over what the user can edit on the Settings page. The device name,
    /// known ids, link cache and web API account belong to the driver.
    ///
    /// The draft is a copy from when the page was opened, while the driver
    /// keeps storing fresh link data during a session. Never copy a whole
    /// section from it: that would roll them back.
    pub fn merge_draft(&mut self, draft: &Self) {
        // LaunchMonitor (preserve bluetooth_device_name & known_bluetooth_ids)
        self.connection_mode = draft.connection_mode;
        self.auto_wake = draft.auto_wake;
        self.ball_type = draft.ball_type;
        self.show_ball_position_video = draft.show_ball_position_video;
        self.ball_video_close_delay = draft.ball_video_close_delay;
        self.ball_video_stay_open = draft.ball_video_stay_open;
        self.barometer = draft.barometer;
        self.temperature = draft.temperature;
        self.send_club_selection = draft.send_club_selection;
        self.sleep_seconds = draft.sleep_seconds;
        self.turn_off_seconds = draft.turn_off_seconds;
        // Native Wi-Fi (preserve link_cache)
        self.native_wifi.wifi_mode = draft.native_wifi.wifi_mode;
        self.native_wifi.wifi_ssid = draft.native_wifi.wifi_ssid.clone();
        self.native_wifi.wifi_phrase = draft.native_wifi.wifi_phrase.clone();
        self.native_wifi.algo_mode = draft.native_wifi.algo_mode;
        self.native_wifi.auto_provision_wifi = draft.native_wifi.auto_provision_wifi;
        // USB (the bridge choice is user-editable)
        self.usb.usb_bridge = draft.usb.usb_bridge;
    }

    /// Defaults, except for the cached link data and the known devices.
    pub fn restored_defaults(&self) -> Self {
        Self {
            known_bluetooth_ids: self.known_bluetooth_ids.clone(),
            native_wifi: NativeWifiSettings {
                link_cache: self.native_wifi.link_cache.clone(),
                ..NativeWifiSettings::default()
            },
            web_api: self.web_api.clone(),
            ..Self::default()
        }
    }

    fn coded_values_mut(&mut self) -> impl Iterator<Item = &mut String> {
        [
            &mut self.native_wifi.wifi_phrase,
            &mut self.web_api.web_api_code,
        ]
        .into_iter()
        .chain(link_cache_coded_values_mut(
            &mut self.native_wifi.link_cache,
        ))
    }

    /// Turn every coded value into its on-disk `enc:<hex>` form.
    pub fn scramble_coded_values(&mut self) -> Result<()> {
        scramble_values(self.coded_values_mut())
    }

    /// Undo [`scramble_coded_values`](Self::scramble_coded_values). Returns whether any
    /// value was stored as plain, so the file has to be saved again.
    pub fn unscramble_coded_values(&mut self) -> bool {
        unscramble_values(self.coded_values_mut())
    }
}

/// The ball in play, as in the official app. The default is the Callaway RPT
/// ball that comes with the unit.
///
/// With `Premium` the unit has only ever reported a spin axis of 0 over Wi-Fi
/// and USB. The marked balls are expected to change that, which is yet to be
/// confirmed on hardware: over Bluetooth, where it does report one, the app has
/// always configured the Callaway ball.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BallType {
    Premium,
    Range,
    #[default]
    ChromeSoftX,
    ProV1,
    ProV1x,
}

impl BallType {
    pub const ALL: [Self; 5] = [
        Self::ChromeSoftX,
        Self::ProV1,
        Self::ProV1x,
        Self::Premium,
        Self::Range,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Premium => "Premium (no markings)",
            Self::Range => "Range Ball",
            Self::ChromeSoftX => "Callaway RPT (came with the MLM2PRO)",
            // The makers' app names these as RPT balls ("Titleist RPT Pro V1"
            // in its own string resources).
            Self::ProV1 => "Titleist Pro V1 (RPT)",
            Self::ProV1x => "Titleist Pro V1x (RPT)",
        }
    }

    /// The balls whose RPT markings give the unit spin: the makers' app
    /// names exactly these as RPT balls (its string resources read
    /// "Callaway RPT Chrome Soft X", "Titleist RPT Pro V1", ...).
    pub fn is_rpt(self) -> bool {
        matches!(self, Self::ChromeSoftX | Self::ProV1 | Self::ProV1x)
    }

    /// `BallType` of `SetSessionInfo`, and the second byte of the Bluetooth
    /// configuration.
    pub fn wire_id(self) -> i32 {
        match self {
            Self::Premium => 0,
            Self::Range => 1,
            Self::ChromeSoftX => 2,
            Self::ProV1 => 3,
            Self::ProV1x => 4,
        }
    }
}

/// Account for the 3rd-party Bluetooth handshake, maintained by the driver.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct WebApiSettings {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub web_api_url: String,
    #[serde(rename = "WebApiToken", deserialize_with = "deserialize_null_default")]
    pub web_api_code: String,
    pub web_api_user_id: i32,
    pub web_api_expire_date: i64,
    pub web_api_device_id: i32,
}

impl Default for WebApiSettings {
    fn default() -> Self {
        Self {
            web_api_url: crate::launch_monitor::mlm::ids::default_web_api_url().to_string(),
            web_api_code: String::new(),
            web_api_user_id: 0,
            web_api_expire_date: 0,
            web_api_device_id: 0,
        }
    }
}

/// The Tracking Mode the app offers and sends: `Outdoor` (1) stays as it is;
/// everything else — the unit's dry-swing and putting codes, and the values
/// of files written by older apps — is Indoor (0). The menu and the wire both
/// go through this, so an old file keeps loading and the unit is never told a
/// mode the app does not offer. The stored key is not rewritten.
pub fn tracking_mode(value: i32) -> i32 {
    if value == 1 {
        1
    } else {
        0
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct NativeWifiSettings {
    /// Which network the unit joins. Missing in files written before this
    /// setting existed, which therefore keep [`WifiMode::LocalNetwork`].
    #[serde(default)]
    pub wifi_mode: WifiMode,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub wifi_ssid: String,
    #[serde(rename = "WifiPassword", deserialize_with = "deserialize_null_default")]
    pub wifi_phrase: String,
    pub algo_mode: i32,
    pub auto_provision_wifi: bool,
    #[serde(
        rename = "KmsCache",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub link_cache: BTreeMap<String, LinkProfile>,
}

impl NativeWifiSettings {
    /// Whether the user has chosen how the unit gets onto Wi-Fi: its own
    /// hotspot, or a home network by name. A new installation has neither.
    pub fn is_configured(&self) -> bool {
        match self.wifi_mode {
            WifiMode::DirectAp => true,
            WifiMode::LocalNetwork => !self.wifi_ssid.trim().is_empty(),
        }
    }
}

/// Which program provides the MLM2PRO's USB network link on macOS.
///
/// Linux and Windows get the link from their built-in RNDIS drivers, so the
/// choice is irrelevant there; it only matters on macOS, where the OS has no
/// RNDIS driver and a user-space bridge has to create the interface. Stored
/// as `UsbBridge` in `Settings.json`; a null, unknown or malformed value
/// falls back to [`UsbBridge::TetherKit`] instead of failing the file.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
pub enum UsbBridge {
    /// The third-party [TetherKit](https://github.com/XiaoMiku01/TetherKit)
    /// app/CLI (MIT): a proven user-space RNDIS driver for macOS.
    #[default]
    TetherKit,
    /// This project's own minimal macOS-only bridge
    /// (`src/bin/mlm2pro_usb_bridge`), clean-room from the public RNDIS
    /// specification. New, and not as battle-tested as TetherKit.
    BuiltIn,
}

impl UsbBridge {
    pub const ALL: [Self; 2] = [Self::TetherKit, Self::BuiltIn];

    /// Name shown in the USB bridge window.
    pub fn label(self) -> &'static str {
        match self {
            Self::TetherKit => "Use TetherKit (third-party app)",
            Self::BuiltIn => "Use the built-in helper (experimental)",
        }
    }

    /// One-line explanation of [`Self::label`], shown under the option.
    pub fn hint(self) -> &'static str {
        match self {
            Self::TetherKit => {
                "A free, MIT-licensed macOS app that adds the missing USB \
                 network driver. Proven with the MLM2PRO by the Rapsodo community."
            }
            Self::BuiltIn => {
                "Comes with this app, nothing to install: press Start and enter \
                 your Mac password. New and less tested."
            }
        }
    }
}

impl<'de> Deserialize<'de> for UsbBridge {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let name = raw
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        Ok(match name.as_deref() {
            Some("builtin") | Some("built-in") | Some("built_in") => Self::BuiltIn,
            _ => Self::default(),
        })
    }
}

/// USB-mode settings beyond the connection mode itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct UsbSettings {
    /// Which bridge provides the USB network link on macOS.
    pub usb_bridge: UsbBridge,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offered Tracking Mode: Outdoor stays, every other stored code —
    /// the unit's dry-swing and putting codes and the values of old files —
    /// is Indoor.
    #[test]
    fn tracking_mode_maps_everything_but_outdoor_to_indoor() {
        for (stored, expected) in [(0, 0), (1, 1), (2, 0), (3, 0), (-1, 0), (42, 0)] {
            assert_eq!(tracking_mode(stored), expected, "stored {stored}");
        }
    }

    /// A file that still holds Practice or Range loads without a warning and
    /// shows Indoor: the stored value stays as it is, only the offer maps it.
    #[test]
    fn old_tracking_modes_load_and_show_indoor() {
        for stored in [2, 3] {
            let json = serde_json::json!({ "AlgoMode": stored });
            let settings: NativeWifiSettings = serde_json::from_value(json).unwrap();
            assert_eq!(settings.algo_mode, stored, "the stored value is kept");
            assert_eq!(tracking_mode(settings.algo_mode), 0);
        }
    }

    #[test]
    fn fw6_keys_round_trip_merge_and_restore() {
        let mut live = Mlm2ProSettings::default();
        assert_eq!(live.barometer, 1013.25);
        assert_eq!(live.temperature, 21.0);
        assert!(live.send_club_selection);
        assert_eq!(live.sleep_seconds, 0);
        assert_eq!(live.turn_off_seconds, 0);

        let mut draft = live.clone();
        draft.barometer = 995.0;
        draft.temperature = 14.5;
        draft.send_club_selection = false;
        draft.sleep_seconds = 300;
        draft.turn_off_seconds = 600;
        draft.show_ball_position_video = true;
        draft.ball_video_close_delay = 3.5;
        draft.ball_video_stay_open = true;

        let json = serde_json::to_value(&draft).unwrap();
        let back: Mlm2ProSettings = serde_json::from_value(json).unwrap();
        assert_eq!(back, draft);

        live.merge_draft(&draft);
        assert_eq!(live.barometer, 995.0);
        assert_eq!(live.temperature, 14.5);
        assert!(!live.send_club_selection);
        assert_eq!(live.sleep_seconds, 300);
        assert_eq!(live.turn_off_seconds, 600);
        assert!(live.show_ball_position_video);
        assert_eq!(live.ball_video_close_delay, 3.5);
        assert!(live.ball_video_stay_open);

        let restored = live.restored_defaults();
        assert_eq!(restored.barometer, 1013.25);
        assert_eq!(restored.temperature, 21.0);
        assert!(restored.send_club_selection);
        assert_eq!(restored.sleep_seconds, 0);
        assert_eq!(restored.turn_off_seconds, 0);
        assert!(!restored.show_ball_position_video);
        assert_eq!(
            restored.ball_video_close_delay,
            DEFAULT_BALL_VIDEO_CLOSE_DELAY
        );
        assert!(!restored.ball_video_stay_open);
    }
}
