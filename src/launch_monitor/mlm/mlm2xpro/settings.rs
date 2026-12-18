//! MLM2XPRO settings, stored as `Monitors.Mlm2xPro` in `Settings.json`.

use super::mode::ConnectionMode;
use crate::settings::{unscramble_setting_value, deserialize_null_default, scramble_setting_value};
use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub use crate::launch_monitor::mlm::profile::LinkProfile;

/// The V3 codes, which differ from the MLM2PRO's. Stored by name, so renaming
/// a variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum BallType {
    Premium,
    Range,
    TitleistProV1,
    TitleistProV1X,
    CallawayChromeSoftX,
    /// The default, from the maker's store page: the MLM2XPRO comes with the
    /// buyer's choice of Titleist Pro V1 or Callaway Chrome Tour RPT balls,
    /// and the Chrome Tour is the one new files start on. Stored files keep
    /// whatever they saved.
    #[default]
    CallawayChromeTour,
}

/// The session type the driver always sends: Courses. The setting is gone
/// from the page and the unit is simply told Courses; the wire value stays.
pub const SESSION_TYPE_COURSES: u8 = 3;

impl BallType {
    /// The menu order: the two balls the unit ships with first (the store
    /// offers the buyer a choice of one of them), then the rest. Display
    /// order only — the wire codes are the declaration's ordinals and never
    /// change with this list.
    pub const MENU_ORDER: [Self; 6] = [
        Self::TitleistProV1,
        Self::CallawayChromeTour,
        Self::TitleistProV1X,
        Self::CallawayChromeSoftX,
        Self::Range,
        Self::Premium,
    ];

    /// The wire code. The declaration order above is the protocol's; it is
    /// fixed and must never follow the menu order.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// The marked balls: the makers' app names the Callaway and Titleist
    /// RPT balls as the ones that give spin (the same four this list has).
    pub fn is_rpt(self) -> bool {
        matches!(
            self,
            Self::CallawayChromeSoftX
                | Self::CallawayChromeTour
                | Self::TitleistProV1
                | Self::TitleistProV1X
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            // The makers' app names these as RPT balls (the dotted ones the
            // MLM2PRO reads); the stored enum names and wire codes stay as
            // they are.
            Self::Premium => "Premium (no markings)",
            Self::Range => "Range Ball",
            Self::TitleistProV1 => "Titleist Pro V1 (RPT)",
            Self::TitleistProV1X => "Titleist Pro V1x (RPT)",
            Self::CallawayChromeSoftX => "Callaway Chrome Soft X (RPT)",
            Self::CallawayChromeTour => "Callaway Chrome Tour (RPT)",
        }
    }
}

/// A name only a newer version knows gets the default instead of resetting the
/// whole settings file.
fn known_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Mlm2xProSettings {
    /// Which transport to use. Bluetooth is the default and the only tested
    /// one; Wi-Fi and USB are experimental.
    pub connection_mode: ConnectionMode,
    /// Also connect to devices whose name contains this.
    #[serde(deserialize_with = "deserialize_null_default")]
    pub device_name_filter: String,
    #[serde(deserialize_with = "known_or_default")]
    pub ball_type: BallType,
    /// Air pressure in hPa and temperature in °C.
    pub barometer: f64,
    pub temperature: f64,
    /// Tell the unit which club the simulator has selected.
    pub send_club_selection: bool,
    /// Seconds until the unit sleeps and switches off. Zero for either leaves
    /// the unit's own times.
    pub sleep_seconds: u32,
    pub turn_off_seconds: u32,
    /// The Wi-Fi network the unit joins in [`ConnectionMode::Wifi`].
    #[serde(deserialize_with = "deserialize_null_default")]
    pub wifi_ssid: String,
    /// Its password, `enc:<hex>` on disk like the MLM2PRO's.
    #[serde(rename = "WifiPassword", deserialize_with = "deserialize_null_default")]
    pub wifi_phrase: String,
    /// Per-serial link data for the LAN modes, maintained by the driver.
    #[serde(rename = "KmsCache", default, deserialize_with = "deserialize_null_default")]
    pub link_cache: BTreeMap<String, LinkProfile>,
}

impl Default for Mlm2xProSettings {
    fn default() -> Self {
        Self {
            connection_mode: ConnectionMode::default(),
            device_name_filter: String::new(),
            ball_type: BallType::default(),
            barometer: 1013.25,
            temperature: 21.0,
            send_club_selection: true,
            sleep_seconds: 0,
            turn_off_seconds: 0,
            wifi_ssid: String::new(),
            wifi_phrase: String::new(),
            link_cache: BTreeMap::new(),
        }
    }
}

impl Mlm2xProSettings {
    /// Take over what the user can edit on the Settings page. The link cache
    /// belongs to the driver: it saves fresh link data during a session, and
    /// the draft is a copy from when the page was opened.
    pub fn merge_draft(&mut self, draft: &Self) {
        self.connection_mode = draft.connection_mode;
        self.device_name_filter = draft.device_name_filter.clone();
        self.ball_type = draft.ball_type;
        self.barometer = draft.barometer;
        self.temperature = draft.temperature;
        self.send_club_selection = draft.send_club_selection;
        self.sleep_seconds = draft.sleep_seconds;
        self.turn_off_seconds = draft.turn_off_seconds;
        self.wifi_ssid = draft.wifi_ssid.clone();
        self.wifi_phrase = draft.wifi_phrase.clone();
    }

    /// Defaults, except for the cached link data.
    pub fn restored_defaults(&self) -> Self {
        Self {
            link_cache: self.link_cache.clone(),
            ..Self::default()
        }
    }

    fn coded_values_mut(&mut self) -> impl Iterator<Item = &mut String> {
        [&mut self.wifi_phrase].into_iter().chain(
            self.link_cache.values_mut().flat_map(|creds| {
                [
                    &mut creds.comm_seed,
                    &mut creds.exchange_blob,
                    &mut creds.session_seed_a,
                    &mut creds.session_seed_b,
                ]
            }),
        )
    }

    /// Turn every coded value into its on-disk `enc:<hex>` form.
    pub fn scramble_coded_values(&mut self) -> Result<()> {
        for value in self.coded_values_mut() {
            *value = scramble_setting_value(value)?;
        }
        Ok(())
    }

    /// Undo [`scramble_coded_values`](Self::scramble_coded_values). Returns whether any
    /// value was stored as plain, so the file has to be saved again.
    pub fn unscramble_coded_values(&mut self) -> bool {
        let mut had_plaintext = false;
        for value in self.coded_values_mut() {
            let (plain, was_plaintext) = unscramble_setting_value(value);
            *value = plain;
            had_plaintext |= was_plaintext;
        }
        had_plaintext
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_pascal_case_and_bad_names_reset_only_themselves() {
        let json = serde_json::to_value(Mlm2xProSettings::default()).unwrap();
        for key in [
            "ConnectionMode",
            "DeviceNameFilter",
            "BallType",
            "Barometer",
            "Temperature",
            "SendClubSelection",
            "SleepSeconds",
            "TurnOffSeconds",
            "WifiSsid",
            "WifiPassword",
            "KmsCache",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
        // SessionType is gone from the driver: an old file that still has
        // the key loads without complaint and the key drops on the next save.
        assert!(json.get("SessionType").is_none());
        let json = serde_json::json!({
            "BallType": "Square", "SessionType": "Courses", "Temperature": 5.0, "Later": 1
        });
        let settings: Mlm2xProSettings = serde_json::from_value(json).unwrap();
        assert_eq!(settings.ball_type, BallType::CallawayChromeTour);
        assert_eq!(settings.temperature, 5.0);
        assert_eq!(settings.connection_mode, ConnectionMode::Bluetooth);
    }

    #[test]
    fn the_menu_starts_with_the_box_balls_and_the_wire_codes_are_fixed() {
        // The unit ships with the buyer's choice of these two; they come
        // first in the menu.
        assert_eq!(
            BallType::MENU_ORDER[..2],
            [BallType::TitleistProV1, BallType::CallawayChromeTour]
        );
        // The wire codes are the protocol's, never the menu's order.
        assert_eq!(BallType::Premium.code(), 0);
        assert_eq!(BallType::Range.code(), 1);
        assert_eq!(BallType::TitleistProV1.code(), 2);
        assert_eq!(BallType::TitleistProV1X.code(), 3);
        assert_eq!(BallType::CallawayChromeSoftX.code(), 4);
        assert_eq!(BallType::CallawayChromeTour.code(), 5);
        // A fresh file starts on the Chrome Tour; the labels mark the RPT
        // balls the unit reads.
        assert_eq!(BallType::default(), BallType::CallawayChromeTour);
        assert!(BallType::CallawayChromeTour.is_rpt());
        assert!(BallType::TitleistProV1.is_rpt());
        assert!(!BallType::Premium.is_rpt());
    }

    #[test]
    fn the_mode_survives_a_save_and_load_with_its_coded_password() {
        let mut settings = Mlm2xProSettings {
            connection_mode: ConnectionMode::Wifi,
            wifi_ssid: "HomeNet".into(),
            wifi_phrase: "secret phrase".into(),
            ..Mlm2xProSettings::default()
        };
        settings.scramble_coded_values().unwrap();
        let json = serde_json::to_value(&settings).unwrap();
        assert!(
            json["WifiPassword"]
                .as_str()
                .is_some_and(|s| s.starts_with("enc:")),
            "{}",
            json["WifiPassword"]
        );
        let mut loaded: Mlm2xProSettings = serde_json::from_value(json).unwrap();
        assert!(!loaded.unscramble_coded_values());
        assert_eq!(loaded.connection_mode, ConnectionMode::Wifi);
        assert_eq!(loaded.wifi_ssid, "HomeNet");
        assert_eq!(loaded.wifi_phrase, "secret phrase");
    }

    #[test]
    fn merge_draft_keeps_the_link_cache() {
        let mut live = Mlm2xProSettings::default();
        live.link_cache
            .insert("S1".into(), LinkProfile::default());
        let mut draft = live.clone();
        draft.wifi_ssid = "NewNet".into();
        live.merge_draft(&draft);
        assert_eq!(live.wifi_ssid, "NewNet");
        assert_eq!(live.link_cache.len(), 1, "the driver's cache stays");
    }
}
