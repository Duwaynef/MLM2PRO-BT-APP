//! The FW 6 / ball-video settings both MLM units keep, with the same keys,
//! defaults and limits. Each unit embeds its own copy (`#[serde(flatten)]`),
//! so the keys stay in that unit's `Settings.json` section and the values
//! of the two units never meet.

use crate::ui::window_place::SavedPlace;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Seconds the ball position video stays after the ball is ready.
pub const DEFAULT_BALL_VIDEO_CLOSE_DELAY: f64 = 1.5;
pub const MAX_BALL_VIDEO_CLOSE_DELAY: f64 = 10.0;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Fw6Settings {
    /// A live video of the impact camera opens while the unit waits for a
    /// ball (FW 6 over Wi-Fi or USB). On by default: the popup is borderless
    /// and closes on a shot, a disarm or a disconnect.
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
}

impl Default for Fw6Settings {
    fn default() -> Self {
        Self {
            show_ball_position_video: true,
            ball_video_window: SavedPlace::default(),
            ball_video_close_delay: DEFAULT_BALL_VIDEO_CLOSE_DELAY,
            ball_video_stay_open: false,
            barometer: crate::launch_monitor::mlm::ids::DEFAULT_BAROMETER_HPA,
            temperature: crate::launch_monitor::mlm::ids::DEFAULT_TEMPERATURE_C,
            send_club_selection: true,
            sleep_seconds: 0,
            turn_off_seconds: 0,
        }
    }
}

impl Fw6Settings {
    /// The close delay within its range, whatever the file says.
    pub fn ball_video_close_delay(&self) -> f64 {
        if self.ball_video_close_delay.is_finite() {
            self.ball_video_close_delay
                .clamp(0.0, MAX_BALL_VIDEO_CLOSE_DELAY)
        } else {
            DEFAULT_BALL_VIDEO_CLOSE_DELAY
        }
    }

    /// Take over what the user can edit on the Settings page: everything but
    /// the window place, which the video window saves itself.
    pub fn merge_draft(&mut self, draft: &Self) {
        self.show_ball_position_video = draft.show_ball_position_video;
        self.ball_video_close_delay = draft.ball_video_close_delay;
        self.ball_video_stay_open = draft.ball_video_stay_open;
        self.barometer = draft.barometer;
        self.temperature = draft.temperature;
        self.send_club_selection = draft.send_club_selection;
        self.sleep_seconds = draft.sleep_seconds;
        self.turn_off_seconds = draft.turn_off_seconds;
    }
}

/// A close delay outside its range or not a number is the default.
pub(crate) fn close_delay_or_default<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(match value.as_f64() {
        Some(v) if (0.0..=MAX_BALL_VIDEO_CLOSE_DELAY).contains(&v) => v,
        _ => DEFAULT_BALL_VIDEO_CLOSE_DELAY,
    })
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

/// [`tracking_mode`] for a stored JSON value that may be a number or a name:
/// 1 or `"Outdoor"` is Outdoor (1); everything else (0, the dry-swing and
/// putting codes, null, unknown strings, other types) is Indoor (0).
pub fn tracking_mode_from_value(raw: &Value) -> i32 {
    match raw {
        Value::Number(n) => tracking_mode(i32::try_from(n.as_i64().unwrap_or(0)).unwrap_or(0)),
        Value::String(s) if s.trim().eq_ignore_ascii_case("outdoor") => 1,
        _ => 0,
    }
}

/// Lenient load for the MLM2XPRO's stored `TrackingMode` (see
/// [`tracking_mode_from_value`]).
pub(crate) fn tracking_mode_or_default<'de, D: Deserializer<'de>>(d: D) -> Result<i32, D::Error> {
    Ok(tracking_mode_from_value(&Value::deserialize(d)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tracking_mode_maps_everything_but_outdoor_to_indoor() {
        for (stored, expected) in [(0, 0), (1, 1), (2, 0), (3, 0), (-1, 0), (42, 0)] {
            assert_eq!(tracking_mode(stored), expected, "stored {stored}");
        }
    }

    #[test]
    fn a_stored_value_of_any_type_gives_the_same_mode_as_before() {
        for (raw, expected) in [
            (json!(1), 1),
            (json!("Outdoor"), 1),
            (json!(" outdoor "), 1),
            (json!(0), 0),
            (json!(2), 0),
            (json!(-1), 0),
            (json!(4_294_967_297_i64), 0),
            (json!(1.0), 0),
            (json!("Indoor"), 0),
            (json!(null), 0),
            (json!(true), 0),
        ] {
            assert_eq!(tracking_mode_from_value(&raw), expected, "raw {raw}");
        }
    }

    #[test]
    fn two_copies_never_share_values() {
        let mut a = Fw6Settings::default();
        let b = Fw6Settings::default();
        let mut draft = a.clone();
        draft.barometer = 990.0;
        draft.sleep_seconds = 5;
        a.merge_draft(&draft);
        assert_eq!(a.barometer, 990.0);
        assert_eq!(b, Fw6Settings::default());
    }

    /// A unit owner may have both units: changing, merging, restoring or
    /// saving one unit's FW 6 values never changes the other's, and each
    /// unit's keys stay in its own section of the document.
    #[test]
    fn changing_one_units_values_never_changes_the_others() {
        use crate::settings::AppSettings;
        let mut live = AppSettings::default();
        let mut draft = live.clone();
        draft.monitors.mlm2pro.fw6.barometer = 990.0;
        draft.monitors.mlm2pro.fw6.sleep_seconds = 300;
        draft.monitors.mlm2pro.fw6.ball_video_stay_open = true;
        live.monitors.merge_draft(&draft.monitors);
        assert_eq!(live.monitors.mlm2pro.fw6.barometer, 990.0);
        assert_eq!(live.monitors.mlm2xpro.fw6, Fw6Settings::default());

        let mut draft = live.clone();
        draft.monitors.mlm2xpro.fw6.temperature = 5.0;
        draft.monitors.mlm2xpro.fw6.send_club_selection = false;
        live.monitors.merge_draft(&draft.monitors);
        assert_eq!(live.monitors.mlm2xpro.fw6.temperature, 5.0);
        assert_eq!(live.monitors.mlm2pro.fw6.barometer, 990.0);
        assert_eq!(live.monitors.mlm2pro.fw6.temperature, 21.0);
        assert!(live.monitors.mlm2pro.fw6.send_club_selection);

        let json = serde_json::to_value(&live).unwrap();
        assert_eq!(json["Monitors"]["Mlm2Pro"]["Barometer"], 990.0);
        assert_eq!(json["Monitors"]["Mlm2xPro"]["Barometer"], 1013.25);
        assert_eq!(json["Monitors"]["Mlm2xPro"]["Temperature"], 5.0);
        assert_eq!(json["Monitors"]["Mlm2Pro"]["Temperature"], 21.0);

        let mut restored = live.monitors.clone();
        restored.mlm2pro = restored.mlm2pro.restored_defaults();
        assert_eq!(restored.mlm2pro.fw6, Fw6Settings::default());
        assert_eq!(restored.mlm2xpro.fw6.temperature, 5.0);
    }
}
