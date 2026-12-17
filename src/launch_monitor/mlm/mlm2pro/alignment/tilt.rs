//! Device tilt parsing, freshness classification, lock gate, display
//! stabilizer, level-gauge math, and Level page copy/palette constants.

use serde_json::Value;

use super::protocol::data_of;

/// Device-reported tilt alignment status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TiltStatus {
    /// `"OK"` — level, safe to start a session.
    Ok,
    /// `"tiltedTooFront"` — nose-down, level the unit back.
    TooFarForward,
    /// `"tiltedTooBackwards"` — nose-up, level the unit forward.
    TooFarBackwards,
    /// `""` — the device has no reading yet.
    Undefined,
}

impl TiltStatus {
    /// Map the wire string onto the enum.
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim() {
            "OK" => TiltStatus::Ok,
            "tiltedTooFront" => TiltStatus::TooFarForward,
            "tiltedTooBackwards" => TiltStatus::TooFarBackwards,
            _ => TiltStatus::Undefined,
        }
    }
}

/// One tilt/off-axis sample parsed off `9053` / `9045`.
#[derive(Clone, Debug, PartialEq)]
pub struct TiltReading {
    pub status: TiltStatus,
    /// `tiltAngleStatusScore`, degrees (signed) — the value the alignment
    /// screen prints with `"%+.1f"`.
    pub degrees: f64,
    /// `isDevicePlaced`, when the event carries it.
    pub placed: Option<bool>,
    /// `9045 BallAlignmentData.gsCamTiltAngle` (optional field).
    pub gs_cam_tilt_angle: Option<f64>,
    /// `9045 BallAlignmentData.zeroDirectionAngle`.
    pub zero_direction_angle: Option<f64>,
}

impl TiltReading {
    /// `true` when the unit is level enough to start a session.
    ///
    /// Driven purely by the device's `tiltAngleStatus` so the degree value,
    /// direction label, and gate indicator never disagree. `Undefined` (no
    /// reading yet) is never aligned.
    pub fn is_aligned(&self) -> bool {
        self.status == TiltStatus::Ok
    }
}

/// Shared tilt fields extracted from a `9053` / `9045` `Data` payload so
/// [`parse_tilt_reading`] and [`super::parse_ball_position_sample`] stay in sync.
pub(crate) struct RawTiltFields {
    pub status_raw: Option<String>,
    pub degrees: Option<f64>,
    pub placed: Option<bool>,
    pub gs_cam_tilt_angle: Option<f64>,
    pub zero_direction_angle: Option<f64>,
}

fn finite_f64(data: &Value, key: &str) -> Option<f64> {
    data.get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

pub(crate) fn extract_raw_tilt_fields(data: &Value) -> RawTiltFields {
    RawTiltFields {
        status_raw: data
            .get("tiltAngleStatus")
            .and_then(Value::as_str)
            .map(str::to_string),
        degrees: finite_f64(data, "tiltAngleStatusScore"),
        placed: data.get("isDevicePlaced").and_then(Value::as_bool),
        gs_cam_tilt_angle: finite_f64(data, "gsCamTiltAngle"),
        zero_direction_angle: finite_f64(data, "zeroDirectionAngle"),
    }
}

/// Parse `tiltAngleStatus` / `tiltAngleStatusScore` / `isDevicePlaced`.
/// Rejects non-finite or non-numeric `tiltAngleStatusScore` values when present.
pub fn parse_tilt_reading(value: &Value) -> Option<TiltReading> {
    let data = data_of(value);
    let raw = extract_raw_tilt_fields(data);
    let status_raw = raw.status_raw.as_deref()?;
    let degrees = match raw.degrees {
        Some(d) => d,
        None if matches!(data.get("tiltAngleStatusScore"), None | Some(Value::Null)) => 0.0,
        None => return None,
    };
    Some(TiltReading {
        status: TiltStatus::from_wire(status_raw),
        degrees,
        placed: raw.placed,
        gs_cam_tilt_angle: raw.gs_cam_tilt_angle,
        zero_direction_angle: raw.zero_direction_angle,
    })
}

/// Is the tilt readout still being fed by live `9053` / `9045` events?
///
/// FW 4.1.19 stops the `9053 HittingAreaData` stream a moment after
/// `10005 Disarm`, so a frozen readout means "device stopped streaming",
/// not "device stopped tilting". The UI colours the readout accordingly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TiltFreshness {
    /// No sample has arrived yet.
    Never,
    /// A sample arrived within `stale_after`.
    Live,
    /// The last sample is older than `stale_after`.
    Stale,
}

/// Pure freshness classification of the tilt feed.
pub fn tilt_freshness(
    updated_at: Option<std::time::Instant>,
    stale_after: std::time::Duration,
    now: std::time::Instant,
) -> TiltFreshness {
    match updated_at {
        None => TiltFreshness::Never,
        Some(at) if now.saturating_duration_since(at) > stale_after => TiltFreshness::Stale,
        Some(_) => TiltFreshness::Live,
    }
}

/// Alignment lock gate: the readout tracks the live `9053` feed until the
/// user clicks "Start Session" (or the auto-start path releases it), at
/// which point the current reading is frozen ("locked") so a later stream
/// hiccup can never change the value the session was aligned with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TiltGate {
    locked: Option<TiltReading>,
}

impl TiltGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Freeze the current live reading (no-op when there is none yet).
    pub fn lock(&mut self, live: Option<&TiltReading>) {
        if self.locked.is_none() {
            self.locked = live.cloned();
        }
    }

    /// Release the lock; the readout follows the live feed again.
    pub fn unlock(&mut self) {
        self.locked = None;
    }

    pub fn is_locked(&self) -> bool {
        self.locked.is_some()
    }

    /// What the UI must display: the locked reading when locked, otherwise
    /// the live feed. Both borrows share one lifetime so the returned
    /// reference stays tied to this gate (clone it for long-lived use).
    pub fn display<'a>(&'a self, live: Option<&'a TiltReading>) -> Option<&'a TiltReading> {
        self.locked.as_ref().or(live)
    }
}

/// Minimum time between two committed display updates of the tilt readout.
/// The `9053 HittingAreaData` stream arrives at ~3-4 Hz; committing every
/// sample makes the row flicker (values oscillate across the 0.1° rounding
/// boundary and the label/color swap back and forth).
pub const TILT_STABILIZER_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
/// Degree change required before a new sample may replace the shown value.
pub const TILT_HYSTERESIS_DEG: f64 = 0.05;
/// Consecutive same-status samples before the status label/color may flip.
pub const TILT_STATUS_DEBOUNCE_SAMPLES: u8 = 2;
/// A slow drift below [`TILT_HYSTERESIS_DEG`] still refreshes the shown value
/// after this long, so a steadily tilting unit can never freeze the readout.
pub const TILT_SLOW_DRIFT_MAX_HOLD: std::time::Duration = std::time::Duration::from_millis(750);

/// Display stabilizer for the live tilt readout.
///
/// Commits a new shown value only when at least
/// [`TILT_STABILIZER_MIN_INTERVAL`] passed since the previous commit **and**
/// either the degrees moved by [`TILT_HYSTERESIS_DEG`] or the status stayed
/// on the new value for [`TILT_STATUS_DEBOUNCE_SAMPLES`] consecutive samples.
/// A status that has not settled yet keeps the previous label/color so the
/// row cannot flap between `Level` and `Tilted too far …` at sample rate.
/// Pure and clock-injected so it is unit-testable without a device.
#[derive(Clone, Debug)]
pub struct TiltStabilizer {
    shown: Option<TiltReading>,
    last_commit: Option<std::time::Instant>,
    last_seen_status: TiltStatus,
    status_streak: u8,
    last_sample_seq: Option<u64>,
}

impl Default for TiltStabilizer {
    fn default() -> Self {
        Self {
            shown: None,
            last_commit: None,
            last_seen_status: TiltStatus::Undefined,
            status_streak: 0,
            last_sample_seq: None,
        }
    }
}

impl TiltStabilizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one live sample; returns the (stabilized) value to display.
    /// Rejects non-finite `degrees` without altering the shown value.
    pub fn commit(
        &mut self,
        live: Option<&TiltReading>,
        now: std::time::Instant,
    ) -> Option<&TiltReading> {
        let Some(live) = live.filter(|r| r.degrees.is_finite()) else {
            // Stream gap or non-finite reading: freeze on the last shown value;
            // the freshness readout owns the "stale" story.
            return self.shown.as_ref();
        };

        if live.status == self.last_seen_status {
            self.status_streak = self.status_streak.saturating_add(1);
        } else {
            self.last_seen_status = live.status;
            self.status_streak = 1;
        }
        let status_settled = self.status_streak >= TILT_STATUS_DEBOUNCE_SAMPLES;

        let deg_jump = match &self.shown {
            Some(s) => (s.degrees - live.degrees).abs(),
            None => f64::MAX,
        };
        let deg_changed = deg_jump >= TILT_HYSTERESIS_DEG;
        // A sub-hysteresis drift still refreshes after a slow-drift hold.
        let slow_drift = deg_jump >= 0.001
            && match self.last_commit {
                Some(t) => now.saturating_duration_since(t) >= TILT_SLOW_DRIFT_MAX_HOLD,
                None => true,
            };
        let status_changed = match &self.shown {
            Some(s) => s.status != live.status,
            None => true,
        };
        let due = match self.last_commit {
            Some(t) => now.saturating_duration_since(t) >= TILT_STABILIZER_MIN_INTERVAL,
            None => true,
        };

        let should_commit = self.shown.is_none()
            || (due && (deg_changed || slow_drift || (status_changed && status_settled)));
        if should_commit {
            let mut next = live.clone();
            if !status_settled {
                // Keep the settled label/color until the new status holds.
                if let Some(s) = &self.shown {
                    next.status = s.status;
                }
            }
            self.shown = Some(next);
            self.last_commit = Some(now);
        }
        self.shown.as_ref()
    }

    /// Feed a live sample tagged with its wire sequence counter (`tilt_seq`),
    /// deduplicating repeated UI-frame polls of the same wire event so status
    /// debouncing counts actual wire samples rather than render frames.
    #[allow(dead_code)]
    pub fn commit_sample(
        &mut self,
        sample: Option<&TiltReading>,
        sample_seq: u64,
        now: std::time::Instant,
    ) -> Option<TiltReading> {
        let Some(live) = sample.filter(|r| r.degrees.is_finite()) else {
            return self.shown.clone();
        };
        if self.last_sample_seq == Some(sample_seq) {
            return self.shown.clone();
        }
        self.last_sample_seq = Some(sample_seq);
        self.commit(Some(live), now).cloned()
    }

    /// The currently shown (stabilized) value.
    pub fn shown(&self) -> Option<&TiltReading> {
        self.shown.as_ref()
    }

    /// Drop the frozen value (disconnect / gate unlock).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Level-gauge indicator x as a fraction of the gauge width (0..1) on the
/// linear scale anchored at `-0.3` @ 20% and `+0.3` @ 80% (green band
/// 20%..80%, red bands 0..20% / 80..100%): `x = 0.5 + degrees`, clamped.
/// Non-finite `NaN` falls back to the neutral center (`0.5`).
pub fn gauge_indicator_x(degrees: f64) -> f32 {
    if degrees.is_nan() {
        return 0.5;
    }
    (0.5 + degrees as f32).clamp(0.0, 1.0)
}

/// Format a level reading: `> 0` -> `"+%.1f"`, otherwise `"%.1f"` using
/// HALF_UP rounding (away from zero on magnitude), without a degree sign.
/// Non-finite inputs and values that round to zero format cleanly as `"0.0"`.
pub fn format_level_reading(degrees: f64) -> String {
    if !degrees.is_finite() {
        return "0.0".to_string();
    }
    let scaled = (degrees.abs() * 10.0).round() / 10.0; // f64::round = HALF_UP
    if scaled == 0.0 {
        "0.0".to_string()
    } else if degrees > 0.0 {
        format!("+{scaled:.1}")
    } else {
        format!("-{scaled:.1}")
    }
}

/// Level gauge band geometry: left red band 0..20%, green band 20%..80%,
/// right red band 80%..100%, 1pt ticks at 20%/80%, 2pt #404040 bottom bar.
pub const GAUGE_BAND_LEFT_END: f32 = 0.2;
pub const GAUGE_BAND_RIGHT_START: f32 = 0.8;
pub const GAUGE_BAR_COLOR: [u8; 3] = [0x40, 0x40, 0x40];
pub const GAUGE_RED_COLOR: [u8; 3] = [0xEF, 0x44, 0x44];
pub const GAUGE_GREEN_COLOR: [u8; 3] = [0x05, 0x94, 0x4F];
/// Band fill alpha.
pub const GAUGE_BAND_ALPHA: f32 = 0.2;
/// Degree-label anchors: `-0.3` centred on 20%, `+0.3` on 80%.
pub const GAUGE_LABEL_MINUS: &str = "-0.3";
pub const GAUGE_LABEL_PLUS: &str = "+0.3";

/// Unit Level status strings and colours.
pub const LEVEL_WARNING_FORWARD: &str = "Unit Tilted Too Far Forward";
pub const LEVEL_WARNING_BACKWARD: &str = "Unit Tilted Too Far Backward";
pub const LEVEL_INFO_OK: &str = "Your unit is level.";
pub const LEVEL_INFO_FORWARD: &str = "Tilt the unit back to level the device by placing a ball marker, tee, or other item under the tripod legs.";
pub const LEVEL_INFO_BACKWARD: &str = "Tilt the unit forward to level the device by placing a ball marker, tee, or other item under the tripod legs.";
/// Warning text + non-OK reading colour (#EF4444).
pub const LEVEL_ERROR_COLOR: [u8; 3] = GAUGE_RED_COLOR;
/// OK reading colour (#05944F).
pub const LEVEL_OK_COLOR: [u8; 3] = GAUGE_GREEN_COLOR;

/// The Unit Level warning + instruction-text mapping — one pure
/// function of the device `tiltAngleStatus`, so warning, instruction, and the
/// Start Session gate never contradict each other.
pub fn level_page_texts(
    status: Option<TiltStatus>,
) -> (Option<&'static str>, Option<&'static str>) {
    match status {
        Some(TiltStatus::Ok) => (None, Some(LEVEL_INFO_OK)),
        Some(TiltStatus::TooFarForward) => (Some(LEVEL_WARNING_FORWARD), Some(LEVEL_INFO_FORWARD)),
        Some(TiltStatus::TooFarBackwards) => {
            (Some(LEVEL_WARNING_BACKWARD), Some(LEVEL_INFO_BACKWARD))
        }
        // UNDEFINED ("") and no-reading: leave banner/info hidden.
        Some(TiltStatus::Undefined) | None => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tilt_status_maps_wire_strings() {
        assert_eq!(TiltStatus::from_wire("OK"), TiltStatus::Ok);
        assert_eq!(
            TiltStatus::from_wire("tiltedTooFront"),
            TiltStatus::TooFarForward
        );
        assert_eq!(
            TiltStatus::from_wire("tiltedTooBackwards"),
            TiltStatus::TooFarBackwards
        );
        assert_eq!(TiltStatus::from_wire(""), TiltStatus::Undefined);
        assert_eq!(TiltStatus::from_wire("garbage"), TiltStatus::Undefined);
        assert_eq!(TiltStatus::from_wire("  OK "), TiltStatus::Ok);
    }

    #[test]
    fn tilt_reading_parses_score_and_placement() {
        let evt = json!({
            "EventID": 9053,
            "Data": {
                "isDevicePlaced": true,
                "tiltAngleStatus": "OK",
                "tiltAngleStatusScore": 0.4,
                "tiltMaxLineY": 12,
                "tiltMinLineY": -3
            }
        });
        let reading = parse_tilt_reading(&evt).expect("must parse");
        assert_eq!(reading.status, TiltStatus::Ok);
        assert!((reading.degrees - 0.4).abs() < f64::EPSILON);
        assert_eq!(reading.placed, Some(true));
        assert!(reading.is_aligned());
        assert_eq!(format_level_reading(reading.degrees), "+0.4");
    }

    #[test]
    fn tilt_reading_rejects_missing_status_or_bad_score() {
        assert!(parse_tilt_reading(&json!({"Data": {}})).is_none());
        assert!(parse_tilt_reading(&json!({"tiltAngleStatusScore": 1.0})).is_none());
        assert!(parse_tilt_reading(&json!({
            "Data": { "tiltAngleStatus": "OK", "tiltAngleStatusScore": "NaN" }
        }))
        .is_none());
        // Missing or null score defaults to 0.0.
        let missing_score = parse_tilt_reading(&json!({
            "Data": { "tiltAngleStatus": "OK" }
        }))
        .expect("missing score defaults to 0.0");
        assert_eq!(missing_score.degrees, 0.0);
    }

    #[test]
    fn alignment_gate_is_status_driven_and_never_contradicts_the_label() {
        let within_old_band_but_not_ok = TiltReading {
            status: TiltStatus::TooFarBackwards,
            degrees: 0.5,
            placed: Some(true),
            gs_cam_tilt_angle: None,
            zero_direction_angle: None,
        };
        assert!(!within_old_band_but_not_ok.is_aligned());
        assert_eq!(
            within_old_band_but_not_ok.is_aligned(),
            within_old_band_but_not_ok.status == TiltStatus::Ok
        );

        let mut ok = within_old_band_but_not_ok.clone();
        ok.status = TiltStatus::Ok;
        assert!(ok.is_aligned());

        let mut undefined = ok.clone();
        undefined.status = TiltStatus::Undefined;
        assert!(!undefined.is_aligned());

        let ok_large = TiltReading {
            status: TiltStatus::Ok,
            degrees: 3.5,
            placed: Some(true),
            gs_cam_tilt_angle: None,
            zero_direction_angle: None,
        };
        assert!(ok_large.is_aligned());
    }

    #[test]
    fn level_reading_format_is_signed_half_up_and_handles_zero_and_non_finite() {
        assert_eq!(format_level_reading(0.3), "+0.3");
        assert_eq!(format_level_reading(-0.5), "-0.5");
        assert_eq!(format_level_reading(0.0), "0.0");
        assert_eq!(format_level_reading(-0.0), "0.0");
        assert_eq!(format_level_reading(0.04), "0.0");
        assert_eq!(format_level_reading(-0.04), "0.0");
        assert_eq!(format_level_reading(0.25), "+0.3"); // HALF_UP, not 0.2
        assert_eq!(format_level_reading(-0.25), "-0.3");
        assert_eq!(format_level_reading(1.04), "+1.0");
        assert_eq!(format_level_reading(-1.06), "-1.1");
        assert_eq!(format_level_reading(-2.34), "-2.3");
        assert_eq!(format_level_reading(f64::NAN), "0.0");
        assert_eq!(format_level_reading(f64::INFINITY), "0.0");
        assert_eq!(format_level_reading(f64::NEG_INFINITY), "0.0");
    }

    #[test]
    fn ball_alignment_event_exposes_the_gs_cam_tilt() {
        let evt = json!({
            "EventID": 9045,
            "Data": {
                "tiltAngleStatus": "tiltedTooFront",
                "tiltAngleStatusScore": -3.4,
                "gsCamTiltAngle": 7.25,
                "zeroDirectionAngle": 0.5
            }
        });
        let reading = parse_tilt_reading(&evt).expect("must parse");
        assert_eq!(reading.status, TiltStatus::TooFarForward);
        assert!((reading.degrees + 3.4).abs() < 1e-9);
        assert_eq!(reading.gs_cam_tilt_angle, Some(7.25));
        assert_eq!(reading.zero_direction_angle, Some(0.5));
        assert!(!reading.is_aligned());
    }

    #[test]
    fn tilt_freshness_classifies_live_stale_and_missing() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let stale_after = Duration::from_secs(4);

        assert_eq!(tilt_freshness(None, stale_after, now), TiltFreshness::Never);
        assert_eq!(
            tilt_freshness(Some(now - Duration::from_millis(500)), stale_after, now),
            TiltFreshness::Live
        );
        assert_eq!(
            tilt_freshness(Some(now - stale_after), stale_after, now),
            TiltFreshness::Live
        );
        assert_eq!(
            tilt_freshness(
                Some(now - stale_after - Duration::from_millis(1)),
                stale_after,
                now
            ),
            TiltFreshness::Stale
        );
        assert_eq!(
            tilt_freshness(Some(now + Duration::from_secs(60)), stale_after, now),
            TiltFreshness::Live
        );
    }

    #[test]
    fn tilt_gate_locks_on_session_start_and_releases_on_unlock() {
        let reading = TiltReading {
            status: TiltStatus::Ok,
            degrees: 0.4,
            placed: Some(true),
            gs_cam_tilt_angle: None,
            zero_direction_angle: None,
        };
        let mut gate = TiltGate::new();
        assert!(!gate.is_locked());
        assert_eq!(gate.display(Some(&reading)), Some(&reading));
        assert_eq!(gate.display(None), None);

        gate.lock(Some(&reading));
        assert!(gate.is_locked());
        let drifted = TiltReading {
            degrees: -7.9,
            status: TiltStatus::TooFarForward,
            ..reading.clone()
        };
        assert_eq!(gate.display(Some(&drifted)), Some(&reading));
        assert_eq!(gate.display(None), Some(&reading));

        gate.unlock();
        assert!(!gate.is_locked());
        assert_eq!(gate.display(Some(&drifted)), Some(&drifted));
        assert_eq!(gate.display(None), None);

        let mut empty = TiltGate::new();
        empty.lock(None);
        assert!(!empty.is_locked());
    }

    fn reading(deg: f64, status: TiltStatus) -> TiltReading {
        TiltReading {
            status,
            degrees: deg,
            placed: Some(true),
            gs_cam_tilt_angle: None,
            zero_direction_angle: None,
        }
    }

    #[test]
    fn stabilizer_commits_the_first_sample_immediately() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        let live = reading(0.4, TiltStatus::Ok);
        let shown = st.commit(Some(&live), t0).expect("first sample commits");
        assert_eq!(shown.degrees, 0.4);
        assert_eq!(shown.status, TiltStatus::Ok);
    }

    #[test]
    fn stabilizer_rejects_non_finite_degrees() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        assert!(st
            .commit(Some(&reading(f64::NAN, TiltStatus::Ok)), t0)
            .is_none());
        assert!(st
            .commit(Some(&reading(f64::INFINITY, TiltStatus::Ok)), t0)
            .is_none());

        st.commit(Some(&reading(0.2, TiltStatus::Ok)), t0);
        let kept = st
            .commit(
                Some(&reading(f64::NAN, TiltStatus::TooFarForward)),
                t0 + TILT_STABILIZER_MIN_INTERVAL,
            )
            .expect("previous valid reading kept");
        assert_eq!(kept.degrees, 0.2);
        assert_eq!(kept.status, TiltStatus::Ok);
    }

    #[test]
    fn stabilizer_commit_sample_deduplicates_repeated_wire_seq() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        let ok = reading(0.0, TiltStatus::Ok);
        let first = st.commit_sample(Some(&ok), 1, t0).expect("first commits");
        assert_eq!(first.status, TiltStatus::Ok);

        // One tilted wire sample (seq=2) polled repeatedly across UI frames
        // must NOT satisfy the 2-sample status debounce on its own.
        let tilted = reading(-2.0, TiltStatus::TooFarForward);
        let s1 = st
            .commit_sample(Some(&tilted), 2, t0 + TILT_STABILIZER_MIN_INTERVAL)
            .unwrap();
        assert_eq!(s1.degrees, -2.0);
        assert_eq!(s1.status, TiltStatus::Ok);

        let s2 = st
            .commit_sample(Some(&tilted), 2, t0 + TILT_STABILIZER_MIN_INTERVAL * 2)
            .unwrap();
        assert_eq!(
            s2.status,
            TiltStatus::Ok,
            "same wire seq must not advance debounce streak"
        );

        // A genuinely new wire sample (seq=3) with the same tilted status settles it.
        let s3 = st
            .commit_sample(Some(&tilted), 3, t0 + TILT_STABILIZER_MIN_INTERVAL * 3)
            .unwrap();
        assert_eq!(s3.status, TiltStatus::TooFarForward);
    }

    #[test]
    fn stabilizer_rate_limits_and_hysteresis() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        st.commit(Some(&reading(0.0, TiltStatus::Ok)), t0);

        let wiggle = reading(0.01, TiltStatus::Ok);
        let shown = st.commit(Some(&wiggle), t0 + std::time::Duration::from_millis(50));
        assert_eq!(
            shown.unwrap().degrees,
            0.0,
            "sub-hysteresis must not commit"
        );

        let shown = st.commit(Some(&wiggle), t0 + std::time::Duration::from_millis(100));
        assert_eq!(shown.unwrap().degrees, 0.0);

        let jump = reading(0.3, TiltStatus::Ok);
        let shown = st.commit(Some(&jump), t0 + TILT_STABILIZER_MIN_INTERVAL);
        assert_eq!(shown.unwrap().degrees, 0.3);
    }

    #[test]
    fn stabilizer_refreshes_slow_drift_after_the_hold() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        st.commit(Some(&reading(0.0, TiltStatus::Ok)), t0);

        for i in 1..=4u32 {
            let d = 0.01 * f64::from(i);
            let shown = st.commit(
                Some(&reading(d, TiltStatus::Ok)),
                t0 + std::time::Duration::from_millis(60 * u64::from(i)),
            );
            assert_eq!(shown.unwrap().degrees, 0.0, "step {i} must hold");
        }
        let shown = st.commit(
            Some(&reading(0.05, TiltStatus::Ok)),
            t0 + TILT_SLOW_DRIFT_MAX_HOLD,
        );
        assert_eq!(shown.unwrap().degrees, 0.05);
    }

    #[test]
    fn stabilizer_debounces_status_flaps() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        st.commit(Some(&reading(0.0, TiltStatus::Ok)), t0);

        let shown = st.commit(
            Some(&reading(-2.0, TiltStatus::TooFarForward)),
            t0 + TILT_STABILIZER_MIN_INTERVAL,
        );
        assert_eq!(shown.unwrap().degrees, -2.0);
        assert_eq!(
            shown.unwrap().status,
            TiltStatus::Ok,
            "status must not flap"
        );

        let shown = st.commit(
            Some(&reading(-2.1, TiltStatus::TooFarForward)),
            t0 + TILT_STABILIZER_MIN_INTERVAL * 2,
        );
        assert_eq!(
            shown.unwrap().status,
            TiltStatus::TooFarForward,
            "settled status commits"
        );
    }

    #[test]
    fn stabilizer_freezes_on_stream_gap_and_resets() {
        let mut st = TiltStabilizer::new();
        let t0 = std::time::Instant::now();
        st.commit(Some(&reading(1.2, TiltStatus::Ok)), t0);
        let shown = st.commit(None, t0 + std::time::Duration::from_secs(9));
        assert_eq!(shown.unwrap().degrees, 1.2);
        st.reset();
        assert!(st.shown().is_none());
        assert!(st.commit(None, t0).is_none());
    }

    #[test]
    fn gauge_indicator_uses_label_anchors_and_guards_nan() {
        assert!((gauge_indicator_x(-0.3) - 0.2).abs() < 1e-6);
        assert!((gauge_indicator_x(0.0) - 0.5).abs() < 1e-6);
        assert!((gauge_indicator_x(0.3) - 0.8).abs() < 1e-6);
        assert_eq!(gauge_indicator_x(-5.0), 0.0);
        assert_eq!(gauge_indicator_x(5.0), 1.0);
        assert_eq!(gauge_indicator_x(f64::NAN), 0.5);
        assert_eq!(gauge_indicator_x(f64::INFINITY), 1.0);
        assert_eq!(gauge_indicator_x(f64::NEG_INFINITY), 0.0);
    }
}
