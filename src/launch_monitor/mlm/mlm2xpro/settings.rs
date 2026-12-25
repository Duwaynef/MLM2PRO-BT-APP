//! MLM2XPRO settings, stored as `Monitors.Mlm2xPro` in `Settings.json`.

use super::mode::ConnectionMode;
use crate::launch_monitor::mlm::fw6::settings::{tracking_mode_or_default, Fw6Settings};
use crate::launch_monitor::mlm::profile::{
    link_cache_coded_values_mut, scramble_values, unscramble_values,
};
use crate::settings::{deserialize_null_default, known_or_default};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use crate::launch_monitor::mlm::profile::LinkProfile;

pub use crate::launch_monitor::mlm::v3::ball::BallType;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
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
    /// Tracking Mode sent as `SetSessionInfo` `SessionType`: 0 = Indoor,
    /// 1 = Outdoor. Default Indoor (0).
    #[serde(deserialize_with = "tracking_mode_or_default")]
    pub tracking_mode: i32,
    /// FW 6 / ball-video values, this unit's own copy (same keys as the MLM2PRO's).
    #[serde(flatten)]
    pub fw6: Fw6Settings,
    // The Wi-Fi network the unit joins is the MLM2PRO's saved one, shared
    // through `mlm::wifi_credentials`; there are no XPRO copies.
    /// Per-serial link data for the LAN modes, maintained by the driver.
    #[serde(
        rename = "KmsCache",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub link_cache: BTreeMap<String, LinkProfile>,
}

impl Mlm2xProSettings {
    /// Take over what the user can edit on the Settings page. The link cache
    /// belongs to the driver: it saves fresh link data during a session, and
    /// the draft is a copy from when the page was opened.
    pub fn merge_draft(&mut self, draft: &Self) {
        self.connection_mode = draft.connection_mode;
        self.device_name_filter = draft.device_name_filter.clone();
        self.ball_type = draft.ball_type;
        self.tracking_mode = draft.tracking_mode;
        self.fw6.merge_draft(&draft.fw6);
    }

    /// Defaults, except for the cached link data.
    pub fn restored_defaults(&self) -> Self {
        Self {
            link_cache: self.link_cache.clone(),
            ..Self::default()
        }
    }

    fn coded_values_mut(&mut self) -> impl Iterator<Item = &mut String> {
        link_cache_coded_values_mut(&mut self.link_cache)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm::fw6::settings::DEFAULT_BALL_VIDEO_CLOSE_DELAY;

    #[test]
    fn keys_are_pascal_case_and_bad_names_reset_only_themselves() {
        let json = serde_json::to_value(Mlm2xProSettings::default()).unwrap();
        for key in [
            "ConnectionMode",
            "DeviceNameFilter",
            "BallType",
            "TrackingMode",
            "Barometer",
            "Temperature",
            "SendClubSelection",
            "SleepSeconds",
            "TurnOffSeconds",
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
        assert_eq!(settings.fw6.temperature, 5.0);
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
    fn the_xpro_keeps_no_wifi_copy_of_its_own() {
        // The network is the MLM2PRO's saved one (see `wifi_credentials`).
        let json = serde_json::to_value(Mlm2xProSettings::default()).unwrap();
        assert!(json.get("WifiSsid").is_none() && json.get("WifiPassword").is_none());
    }

    #[test]
    fn merge_draft_keeps_the_link_cache() {
        let mut live = Mlm2xProSettings::default();
        live.link_cache.insert("S1".into(), LinkProfile::default());
        let mut draft = live.clone();
        draft.device_name_filter = "NewName".into();
        live.merge_draft(&draft);
        assert_eq!(live.device_name_filter, "NewName");
        assert_eq!(live.link_cache.len(), 1, "the driver's cache stays");
    }

    #[test]
    fn tracking_mode_defaults_indoor_loads_leniently_and_round_trips() {
        let defaults = Mlm2xProSettings::default();
        assert_eq!(defaults.tracking_mode, 0);

        let outdoor: Mlm2xProSettings =
            serde_json::from_value(serde_json::json!({ "TrackingMode": 1 })).unwrap();
        assert_eq!(outdoor.tracking_mode, 1);

        let outdoor_str: Mlm2xProSettings =
            serde_json::from_value(serde_json::json!({ "TrackingMode": "Outdoor" })).unwrap();
        assert_eq!(outdoor_str.tracking_mode, 1);

        for raw in [
            serde_json::json!(0),
            serde_json::json!(2),
            serde_json::json!(3),
            serde_json::json!(-1),
            serde_json::json!("Indoor"),
            serde_json::json!("bogus"),
            serde_json::json!(null),
            serde_json::json!(true),
        ] {
            let s: Mlm2xProSettings =
                serde_json::from_value(serde_json::json!({ "TrackingMode": raw })).unwrap();
            assert_eq!(s.tracking_mode, 0, "raw={raw}");
        }

        let mut live = Mlm2xProSettings::default();
        let mut draft = live.clone();
        draft.tracking_mode = 1;
        live.merge_draft(&draft);
        assert_eq!(live.tracking_mode, 1);
        assert_eq!(live.restored_defaults().tracking_mode, 0);
    }

    #[test]
    fn ball_video_keys_round_trip_merge_and_restore() {
        let mut live = Mlm2xProSettings::default();
        assert!(!live.fw6.show_ball_position_video);
        assert_eq!(
            live.fw6.ball_video_close_delay(),
            DEFAULT_BALL_VIDEO_CLOSE_DELAY
        );
        assert!(!live.fw6.ball_video_stay_open);

        let mut draft = live.clone();
        draft.fw6.show_ball_position_video = true;
        draft.fw6.ball_video_close_delay = 4.0;
        draft.fw6.ball_video_stay_open = true;

        let json = serde_json::to_value(&draft).unwrap();
        for key in [
            "ShowBallPositionVideo",
            "BallVideoWindow",
            "BallVideoCloseDelay",
            "BallVideoStayOpen",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
        let back: Mlm2xProSettings = serde_json::from_value(json).unwrap();
        assert_eq!(back, draft);

        // Out-of-range close delay falls back to default on load.
        let bad: Mlm2xProSettings =
            serde_json::from_value(serde_json::json!({ "BallVideoCloseDelay": 99.0 })).unwrap();
        assert_eq!(
            bad.fw6.ball_video_close_delay(),
            DEFAULT_BALL_VIDEO_CLOSE_DELAY
        );

        live.merge_draft(&draft);
        assert!(live.fw6.show_ball_position_video);
        assert_eq!(live.fw6.ball_video_close_delay, 4.0);
        assert!(live.fw6.ball_video_stay_open);

        let restored = live.restored_defaults();
        assert!(!restored.fw6.show_ball_position_video);
        assert_eq!(
            restored.fw6.ball_video_close_delay,
            DEFAULT_BALL_VIDEO_CLOSE_DELAY
        );
        assert!(!restored.fw6.ball_video_stay_open);
    }

    /// The exact keys this unit writes into `Settings.json` (its own section).
    #[test]
    fn snapshot_of_the_keys_on_disk() {
        let json = serde_json::to_value(Mlm2xProSettings::default()).unwrap();
        let mut keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let mut expected = vec![
            "Barometer",
            "BallType",
            "BallVideoCloseDelay",
            "BallVideoStayOpen",
            "BallVideoWindow",
            "ConnectionMode",
            "DeviceNameFilter",
            "KmsCache",
            "SendClubSelection",
            "ShowBallPositionVideo",
            "SleepSeconds",
            "Temperature",
            "TrackingMode",
            "TurnOffSeconds",
        ];
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert_eq!(json["Barometer"], 1013.25);
        assert_eq!(json["Temperature"], 21.0);
        assert_eq!(json["SendClubSelection"], true);
        assert_eq!(json["ShowBallPositionVideo"], false);
        assert_eq!(json["BallVideoCloseDelay"], 1.5);
        assert_eq!(json["BallVideoStayOpen"], false);
        assert_eq!(json["SleepSeconds"], 0);
        assert_eq!(json["TurnOffSeconds"], 0);
        assert_eq!(json["TrackingMode"], 0);
    }

    /// An old file with only some keys: the rest get their defaults, an
    /// unknown key is dropped, a bad close delay is the default.
    #[test]
    fn an_old_file_fills_the_missing_keys_with_defaults() {
        let defaults = serde_json::to_value(Mlm2xProSettings::default()).unwrap();
        let old = serde_json::json!({
            "DeviceNameFilter": "x", "Barometer": 990.0, "SleepSeconds": 60,
            "BallVideoCloseDelay": 99.0, "Later": 1
        });
        let loaded: Mlm2xProSettings = serde_json::from_value(old).unwrap();
        let mut expected = defaults.clone();
        expected["DeviceNameFilter"] = "x".into();
        expected["Barometer"] = 990.0.into();
        expected["SleepSeconds"] = 60.into();
        assert_eq!(serde_json::to_value(&loaded).unwrap(), expected);
        let empty: Mlm2xProSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(serde_json::to_value(&empty).unwrap(), defaults);
    }
}
