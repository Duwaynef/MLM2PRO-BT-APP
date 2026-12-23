//! Alignment overlay geometry, `9053 HittingAreaData` parsing, dash interval
//! generation, RS player-pan centering math, and overlay paint constants.
//!
//! * RS overlay: sensor space 1536×1440; ball-area box = dashed ring
//!   rx3→rx4→rx1→rx2→rx3 in #FFFF00, club-area box = same ring on
//!   `narrowrx/narrowry` in #FF6C21; dash {10,10} phase 1.5, stroke 3pt;
//!   centre line x = (rx4 + rx3) / 2 (integer division), opaque white, stroke
//!   2pt, full view height. Drawn without the rings while Ball Placement is off.
//! * GS overlay: sensor space 480×640; outer box = 4 dashed segments with
//!   ±5 sensor-unit corner offsets in #FCD34D, dash {15,15} phase 0, stroke
//!   2pt; gsNarrow box = plain ring in #FF6C21; centre line x = (gsrx1 + gsrx2)
//!   / 2 (integer division, skipped when absent), white, stroke 3pt.

use serde_json::Value;

use super::protocol::data_of;
use super::tilt::extract_raw_tilt_fields;

/// Which hitting-area ring the Shot Vision page draws: the wide Ball Data
/// area (`rx`/`ry`, `gsrx`/`gsry`) or the narrow Club Data area
/// (`narrowrx`/`narrowry`, `gsNarrowrx`/`gsNarrowry`). Defaults to
/// `BallAreaActive`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BoxUIState {
    #[default]
    BallAreaActive,
    /// Kept with the state: the wizard still names a ring, but nothing paints
    /// it any more, so only the tests construct it.
    #[allow(dead_code)]
    ClubAreaActive,
}

/// RS sensor space (1536×1440).
pub const RS_SENSOR_W: i32 = 1536;
pub const RS_SENSOR_H: i32 = 1440;
/// GS sensor space (480×640).
pub const GS_SENSOR_W: i32 = 480;
pub const GS_SENSOR_H: i32 = 640;
/// Sensor center used by the RS player-pan formula (`mid - 768`).
pub const RS_SENSOR_CENTER_X: i32 = RS_SENSOR_W / 2;
/// Upper bound on segments emitted by [`dash_intervals`] to prevent unbounded
/// allocations or stalls on extreme zoom / tiny dash periods.
pub const MAX_DASH_SEGMENTS: usize = 2048;

/// One `9053 HittingAreaData` sample (`BallPositionData`, 36 fields).
/// `x1/x2` and `rx1-4/ry1-4` default to 0 when omitted; `narrow*`,
/// `gsNarrow*`, and `gs*` are all-or-nothing optional quads.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct BallPositionSample {
    /// `x1` — RS player-pan line edge, sensor units (0..1536).
    pub x1: i32,
    /// `x2` — RS player-pan line edge, sensor units.
    pub x2: i32,
    /// FW 6 `alignX1`/`alignX2`: the Impact camera's own x line, in GS
    /// (480×640) space. Kept as the unit sent it; never used for the Shot pan.
    pub align_x: Option<(i32, i32)>,
    /// FW 6 `alignY1`/`alignY2` (GS space), as sent.
    pub align_y: Option<(i32, i32)>,
    /// `(rx1,ry1) … (rx4,ry4)` in wire order, sensor units (0..1536, 0..1440)
    /// for the RS Ball Data ring.
    pub rs: [(i32, i32); 4],
    /// True when all eight `rx*/ry*` keys were present on the wire so the UI
    /// only paints when the quad is real.
    pub rs_present: bool,
    /// `narrowrx1-4/narrowry1-4` — the Club Data ring (RS).
    pub rs_narrow: Option<[(i32, i32); 4]>,
    /// `gsrx1-4/gsry1-4` — Ball Data ring (GS, 480×640 space).
    pub gs: Option<[(i32, i32); 4]>,
    /// `gsNarrowrx1-4/gsNarrowry1-4` — Club Data ring (GS).
    pub gs_narrow: Option<[(i32, i32); 4]>,
    /// `tiltAngleStatus` — `"OK"` / `"tiltedTooFront"` / `"tiltedTooBackwards"` / `""`.
    pub tilt_angle_status: Option<String>,
    /// `tiltAngleStatusScore` — signed degrees.
    pub tilt_angle_status_score: Option<f64>,
    // -- FW 4.x wire extras -------------------------------------------------
    /// `isDevicePlaced` (FW 4.1.19 field).
    pub is_device_placed: Option<bool>,
    /// `9045 BallAlignmentData.gsCamTiltAngle`.
    pub gs_cam_tilt_angle: Option<f64>,
    /// `9045 BallAlignmentData.zeroDirectionAngle`.
    pub zero_direction_angle: Option<f64>,
}

/// Width of the decoded Shot Vision stream (`768x720`). FW 6 sends the RS
/// quads (`rx/ry`, `narrowrx/ry`) in that stream's pixel space, FW 4 in the
/// 1536×1440 sensor space: FW 6 values are scaled by
/// `RS_SENSOR_W / FW6_RS_STREAM_W` so the drawing code sees one space.
/// Evidence: same unit and placement, FW 4 `rx3/rx4` 923/1010 and FW 6
/// 463/504; the tester's FW 6 unit reports a 768x720 Shot stream.
pub const FW6_RS_STREAM_W: i32 = 768;

const RS_QUAD_KEYS: [(&str, &str); 4] = [
    ("rx1", "ry1"),
    ("rx2", "ry2"),
    ("rx3", "ry3"),
    ("rx4", "ry4"),
];
const RS_NARROW_QUAD_KEYS: [(&str, &str); 4] = [
    ("narrowrx1", "narrowry1"),
    ("narrowrx2", "narrowry2"),
    ("narrowrx3", "narrowry3"),
    ("narrowrx4", "narrowry4"),
];
const GS_QUAD_KEYS: [(&str, &str); 4] = [
    ("gsrx1", "gsry1"),
    ("gsrx2", "gsry2"),
    ("gsrx3", "gsry3"),
    ("gsrx4", "gsry4"),
];
const GS_NARROW_QUAD_KEYS: [(&str, &str); 4] = [
    ("gsNarrowrx1", "gsNarrowry1"),
    ("gsNarrowrx2", "gsNarrowry2"),
    ("gsNarrowrx3", "gsNarrowry3"),
    ("gsNarrowrx4", "gsNarrowry4"),
];

fn parse_i32_field(data: &Value, key: &str) -> Option<i32> {
    data.get(key)
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
}

fn quad_keys(data: &Value, keys: &[(&str, &str); 4]) -> Option<[(i32, i32); 4]> {
    let mut pts = [(0i32, 0i32); 4];
    for (slot, &(xk, yk)) in pts.iter_mut().zip(keys.iter()) {
        let x = parse_i32_field(data, xk)?;
        let y = parse_i32_field(data, yk)?;
        *slot = (x, y);
    }
    Some(pts)
}

/// Parse one `9053`/`9045` envelope into a `BallPositionSample`. `None` only
/// when the payload carries no recognized field at all (a tilt-only or
/// placement-only sample still yields `Some`).
pub fn parse_ball_position_sample(value: &Value) -> Option<BallPositionSample> {
    let data = data_of(value);
    if !data.is_object() {
        return None;
    }
    let (rs, rs_present) = match quad_keys(data, &RS_QUAD_KEYS) {
        Some(q) => (q, true),
        None => {
            // Track presence explicitly so the UI never paints a degenerate
            // (0,0) ring on a tilt-only sample.
            ([(0, 0); 4], false)
        }
    };
    let x1 = parse_i32_field(data, "x1");
    let x2 = parse_i32_field(data, "x2");
    let (ax1, ax2) = (
        parse_i32_field(data, "alignX1"),
        parse_i32_field(data, "alignX2"),
    );
    let (ay1, ay2) = (
        parse_i32_field(data, "alignY1"),
        parse_i32_field(data, "alignY2"),
    );
    // FW 6 style: `alignX/Y` instead of `x1/x2/y1/y2`.
    let fw6 = x1.is_none() && x2.is_none() && (ax1.is_some() || ax2.is_some());
    let mut rs = rs;
    let mut rs_narrow = quad_keys(data, &RS_NARROW_QUAD_KEYS);
    let (mut x1, mut x2) = (x1, x2);
    if fw6 {
        let k = RS_SENSOR_W / FW6_RS_STREAM_W;
        let up = |q: &mut [(i32, i32); 4]| q.iter_mut().for_each(|p| *p = (p.0 * k, p.1 * k));
        if rs_present {
            up(&mut rs);
            // The Shot pan follows the quad's bottom midpoint (the centre line).
            let mid = rs_center_line_x_of(&rs);
            x1 = Some(mid);
            x2 = Some(mid);
        }
        if let Some(q) = rs_narrow.as_mut() {
            up(q);
        }
    }
    let tilt = extract_raw_tilt_fields(data);
    let sample = BallPositionSample {
        x1: x1.unwrap_or(0),
        x2: x2.unwrap_or(0),
        align_x: ax1.zip(ax2),
        align_y: ay1.zip(ay2),
        rs,
        rs_present,
        rs_narrow,
        gs: quad_keys(data, &GS_QUAD_KEYS),
        gs_narrow: quad_keys(data, &GS_NARROW_QUAD_KEYS),
        tilt_angle_status: tilt.status_raw,
        tilt_angle_status_score: tilt.degrees,
        is_device_placed: tilt.placed,
        gs_cam_tilt_angle: tilt.gs_cam_tilt_angle,
        zero_direction_angle: tilt.zero_direction_angle,
    };
    let meaningful = sample.rs_present
        || sample.rs_narrow.is_some()
        || sample.gs.is_some()
        || sample.gs_narrow.is_some()
        || sample.tilt_angle_status.is_some()
        || sample.tilt_angle_status_score.is_some()
        || sample.is_device_placed.is_some()
        || x1.is_some()
        || x2.is_some()
        || ax1.is_some()
        || ax2.is_some();
    meaningful.then_some(sample)
}

/// One overlay line segment in SENSOR coordinates `((x0,y0),(x1,y1))`.
pub type SensorSegment = ((i32, i32), (i32, i32));

/// RS centre line x (sensor units): `(rx4 + rx3) / 2` with integer division
/// (truncation toward zero). Points 3+4 are the ring's x-anchors.
pub fn rs_center_line_x(sample: &BallPositionSample) -> i32 {
    rs_center_line_x_of(&sample.rs)
}

fn rs_center_line_x_of(rs: &[(i32, i32); 4]) -> i32 {
    ((i64::from(rs[3].0) + i64::from(rs[2].0)) / 2) as i32
}

/// GS centre line x (sensor units): requires both `gsrx1` and `gsrx2` present,
/// then `(gsrx1 + gsrx2) / 2` integer division.
pub fn gs_center_line_x(sample: &BallPositionSample) -> Option<i32> {
    sample
        .gs
        .map(|q| ((i64::from(q[0].0) + i64::from(q[1].0)) / 2) as i32)
}

/// RS hitting-area ring: closed dashed ring `rx3→rx4→rx1→rx2→rx3` (Ball:
/// `rx/ry`; Club: `narrowrx/narrowry`). Returns `None` when the wire carried
/// no quad for the requested state. Nothing paints this ring any more — the
/// Ball/Club Data boxes left with the toggles — but the wire geometry stays,
/// tested, as the protocol record.
#[allow(dead_code)]
pub fn rs_box_segments(
    sample: &BallPositionSample,
    state: BoxUIState,
) -> Option<[SensorSegment; 4]> {
    let pts: [(i32, i32); 4] = match state {
        BoxUIState::BallAreaActive => {
            if !sample.rs_present {
                return None;
            }
            sample.rs
        }
        BoxUIState::ClubAreaActive => sample.rs_narrow?,
    };
    Some([
        (pts[2], pts[3]), // rx3 -> rx4
        (pts[3], pts[0]), // rx4 -> rx1
        (pts[0], pts[1]), // rx1 -> rx2
        (pts[1], pts[2]), // rx2 -> rx3
    ])
}

/// GS outer ring: four dashed segments with ±5 sensor-unit corner offsets:
/// 1. `(gsrx3, gsry3-5) → (gsrx4, gsry4-5)`
/// 2. `(gsrx4+5, gsry4) → (gsrx1+5, gsry1)`
/// 3. `(gsrx1, gsry1+5) → (gsrx2, gsry2+5)`
/// 4. `(gsrx2, gsry2)   → (gsrx3, gsry3)`
pub fn gs_box_segments(sample: &BallPositionSample) -> Option<[SensorSegment; 4]> {
    let q = sample.gs?;
    let o = GS_CORNER_OFFSET;
    Some([
        ((q[2].0, q[2].1 - o), (q[3].0, q[3].1 - o)),
        ((q[3].0 + o, q[3].1), (q[0].0 + o, q[0].1)),
        ((q[0].0, q[0].1 + o), (q[1].0, q[1].1 + o)),
        ((q[1].0, q[1].1), (q[2].0, q[2].1)),
    ])
}

/// GS narrow (Club Data) ring: plain closed ring `gsNarrowrx3→4→1→2→3`
/// without corner offsets.
pub fn gs_narrow_segments(sample: &BallPositionSample) -> Option<[SensorSegment; 4]> {
    let q = sample.gs_narrow?;
    Some([
        ((q[2].0, q[2].1), (q[3].0, q[3].1)),
        ((q[3].0, q[3].1), (q[0].0, q[0].1)),
        ((q[0].0, q[0].1), (q[1].0, q[1].1)),
        ((q[1].0, q[1].1), (q[2].0, q[2].1)),
    ])
}

/// RS player-pan translation in px: when the ratio-locked stream view is wider
/// than its container, shift the view (and its overlay) by this x so the
/// sensor point `mid=(x1+x2)/2` (centre of the ball-placement line) lands in
/// the container's centre, clamped to `[parent - view, 0.0]` so the stream
/// always fills the container on both edges. `None` = no pan (view fits the
/// container).
pub fn player_pan_x(x1: i32, x2: i32, view_w: i32, parent_w: i32) -> Option<f32> {
    if view_w <= parent_w {
        return None;
    }
    let view = i64::from(view_w);
    let parent = i64::from(parent_w);
    let mid = (i64::from(x2) + i64::from(x1)) / 2;
    let shift = ((mid - i64::from(RS_SENSOR_CENTER_X)) * view) / i64::from(RS_SENSOR_W);
    let le = mid <= i64::from(RS_SENSOR_W);
    let off = -((view - parent) / 2).abs();
    let raw = if le { off - shift } else { off + shift };
    let target = (raw as f32).clamp((parent - view) as f32, 0.0);
    Some(target)
}

/// Android `DashPathEffect(intervals, phase)` interval generation: the
/// pattern `[on, off]` repeats along the path, starting `phase` units into
/// the first cycle (pattern coordinate at distance `d` is
/// `(d + phase) mod period`; ON while `< on`). Returns `(start, end)` runs
/// in path-distance units, capped at [`MAX_DASH_SEGMENTS`].
pub fn dash_intervals(len: f32, on: f32, off: f32, phase: f32) -> Vec<(f32, f32)> {
    if !len.is_finite() || !on.is_finite() || !off.is_finite() || !phase.is_finite() {
        return Vec::new();
    }
    let period = on + off;
    if !period.is_finite() || period <= f32::EPSILON || len <= 0.0 || on <= 0.0 || off < 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut d = 0.0f32;
    while d < len && out.len() < MAX_DASH_SEGMENTS {
        let pc = (d + phase).rem_euclid(period);
        let next_d = if pc < on {
            let end = (d + (on - pc)).min(len);
            if end > d {
                out.push((d, end));
            }
            end
        } else {
            d + (period - pc)
        };
        if !next_d.is_finite() || next_d <= d {
            break;
        }
        d = next_d;
    }
    out
}

// -- Overlay paint constants -------------------------------------------------
// Stroke widths are in logical points (1:1 with egui painter coordinates);
// dash intervals are in scaled view pixels.

/// RS Ball Data ring colour (#FFFF00).
// CONTENT_COLOR: the tracking box drawn over the alignment video, never chrome.
#[allow(dead_code)]
pub const RS_BOX_COLOR_BALL: [u8; 3] = [0xFF, 0xFF, 0x00];
/// RS Club Data ring + GS narrow ring colour (#FF6C21).
pub const RS_BOX_COLOR_CLUB: [u8; 3] = [0xFF, 0x6C, 0x21];
pub const GS_BOX_COLOR_NARROW: [u8; 3] = RS_BOX_COLOR_CLUB;
/// GS outer ring colour (#FCD34D).
pub const GS_BOX_COLOR: [u8; 3] = [0xFC, 0xD3, 0x4D];
/// Centre-line colour (both cameras) — opaque white.
// CONTENT_COLOR: the centre line over the alignment video, never chrome.
pub const CENTER_LINE_COLOR: [u8; 3] = [0xFF, 0xFF, 0xFF];
/// GS centre-line alpha — opaque white over the grayscale Impact Vision feed.
pub const GS_CENTER_LINE_ALPHA: u8 = 255;
/// RS ring: dash {10,10} phase 1.5, stroke 3pt.
#[allow(dead_code)]
pub const RS_BOX_DASH_ON: f32 = 10.0;
#[allow(dead_code)]
pub const RS_BOX_DASH_OFF: f32 = 10.0;
#[allow(dead_code)]
pub const RS_BOX_DASH_PHASE: f32 = 1.5;
#[allow(dead_code)]
pub const RS_BOX_STROKE_DP: f32 = 3.0;
/// RS centre line: solid, stroke 2pt.
pub const RS_CENTER_STROKE_DP: f32 = 2.0;
/// GS rings: dash {15,15} phase 0, stroke 2pt.
pub const GS_BOX_DASH_ON: f32 = 15.0;
pub const GS_BOX_DASH_OFF: f32 = 15.0;
pub const GS_BOX_DASH_PHASE: f32 = 0.0;
pub const GS_BOX_STROKE_DP: f32 = 2.0;
/// GS centre line: solid, stroke 3pt.
pub const GS_CENTER_STROKE_DP: f32 = 3.0;
/// GS ring corner offset (±5 sensor units).
pub const GS_CORNER_OFFSET: i32 = 5;

/// Ball Placement page description.
pub const ALIGNMENT_DESCRIPTION: &str =
    "Place the unit approximately 7.5ft (between 2-3 paces) from the ball and align the center line with your desired target.";
/// Legend labels.
pub const LEGEND_BALL_DATA: &str = "Ball Data";
pub const LEGEND_CLUB_DATA: &str = "Club Data";
/// Legend dot colours: Ball = #FCD34D, Club = #FF6C21.
pub const LEGEND_BALL_DOT: [u8; 3] = GS_BOX_COLOR;
pub const LEGEND_CLUB_DOT: [u8; 3] = RS_BOX_COLOR_CLUB;
/// Legend bar background in RGBA (translucent black: RGB `#000000`, alpha `0x40`).
pub const LEGEND_BAR_BG: [u8; 4] = [0x00, 0x00, 0x00, 0x40];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::alignment::{
        fallback_rtsp_url, CAMERA_GS, CAMERA_RS, LEVEL_INFO_OK, LEVEL_WARNING_BACKWARD,
        LEVEL_WARNING_FORWARD,
    };
    use serde_json::json;

    /// Typical FW 4.1.19 `9053 HittingAreaData` payload carrying the RS
    /// `rx/ry` quad (1536×1440), GS `gsrx/gsry` quad (480×640), `x1/x2` pan
    /// line, partial narrow quad (`narrowrx1` only), and tilt fields.
    fn live_9053() -> Value {
        json!({
            "EventID": 9053,
            "Data": {
                "rx1": 1023, "ry1": 1148, "rx2": 912, "ry2": 1152,
                "rx3": 923, "ry3": 1115, "rx4": 1011, "ry4": 1112,
                "gsrx1": 364, "gsry1": 606, "gsrx2": 178, "gsry2": 611,
                "gsrx3": 184, "gsry3": 564, "gsrx4": 349, "gsry4": 559,
                "narrowrx1": 1017, "x1": 967, "x2": 967, "y1": 1150, "y2": 1113,
                "isDevicePlaced": true,
                "tiltAngleStatus": "tiltedTooBackwards",
                "tiltAngleStatusScore": 0.564
            }
        })
    }

    /// A complete 9053 sample with all four rings present.
    fn full_9053() -> Value {
        json!({
            "EventID": 9053,
            "Data": {
                "x1": 700, "x2": 836,
                "rx1": 600, "ry1": 1000, "rx2": 936, "ry2": 1000,
                "rx3": 936, "ry3": 1300, "rx4": 600, "ry4": 1300,
                "narrowrx1": 660, "narrowry1": 1060,
                "narrowrx2": 876, "narrowry2": 1060,
                "narrowrx3": 876, "narrowry3": 1240,
                "narrowrx4": 660, "narrowry4": 1240,
                "gsrx1": 120, "gsry1": 250, "gsrx2": 360, "gsry2": 250,
                "gsrx3": 360, "gsry3": 590, "gsrx4": 120, "gsry4": 590,
                "gsNarrowrx1": 160, "gsNarrowry1": 300,
                "gsNarrowrx2": 320, "gsNarrowry2": 300,
                "gsNarrowrx3": 320, "gsNarrowry3": 540,
                "gsNarrowrx4": 160, "gsNarrowry4": 540,
                "isDevicePlaced": true,
                "tiltAngleStatus": "OK",
                "tiltAngleStatusScore": 0.0
            }
        })
    }

    #[test]
    fn ball_position_sample_parses_the_live_9053_schema() {
        let s = parse_ball_position_sample(&live_9053()).expect("sample");
        assert!(s.rs_present);
        assert_eq!(s.rs[0], (1023, 1148));
        assert_eq!(s.rs[3], (1011, 1112));
        assert_eq!((s.x1, s.x2), (967, 967));
        assert!(s.rs_narrow.is_none());
        assert_eq!(s.gs, Some([(364, 606), (178, 611), (184, 564), (349, 559)]));
        assert!(s.gs_narrow.is_none());
        assert_eq!(s.tilt_angle_status.as_deref(), Some("tiltedTooBackwards"));
        assert!((s.tilt_angle_status_score.unwrap() - 0.564).abs() < 1e-9);
        assert_eq!(s.is_device_placed, Some(true));
    }

    #[test]
    fn ball_position_sample_parses_the_full_36_field_schema() {
        let s = parse_ball_position_sample(&full_9053()).expect("sample");
        assert!(s.rs_present && s.rs_narrow.is_some() && s.gs.is_some() && s.gs_narrow.is_some());
        assert_eq!(s.rs_narrow.unwrap()[2], (876, 1240));
        assert_eq!(s.gs.unwrap()[0], (120, 250));
        assert_eq!(s.gs_narrow.unwrap()[3], (160, 540));
        assert_eq!(s.tilt_angle_status.as_deref(), Some("OK"));
    }

    #[test]
    fn quad_keys_reject_non_integer_or_out_of_range_i32_values() {
        let bad_type = json!({
            "Data": {
                "rx1": "oops", "ry1": 1, "rx2": 2, "ry2": 2,
                "rx3": 3, "ry3": 3, "rx4": 4, "ry4": 4,
                "tiltAngleStatus": "OK"
            }
        });
        let s = parse_ball_position_sample(&bad_type).expect("tilt-only fallback");
        assert!(!s.rs_present);

        let overflow = json!({
            "Data": {
                "rx1": i64::from(i32::MAX) + 10, "ry1": 1, "rx2": 2, "ry2": 2,
                "rx3": 3, "ry3": 3, "rx4": 4, "ry4": 4,
                "tiltAngleStatus": "OK"
            }
        });
        let s2 = parse_ball_position_sample(&overflow).expect("tilt-only fallback");
        assert!(!s2.rs_present);
    }

    #[test]
    fn rs_center_line_uses_integer_midpoint_without_overflow() {
        let s = parse_ball_position_sample(&live_9053()).unwrap();
        assert_eq!(rs_center_line_x(&s), (1011 + 923) / 2);
        assert_eq!(rs_center_line_x(&s), 967);
        let mut odd = s.clone();
        odd.rs = [(0, 0), (0, 0), (101, 0), (204, 0)];
        assert_eq!(rs_center_line_x(&odd), 152);

        let mut extreme = s;
        extreme.rs = [(0, 0), (0, 0), (i32::MAX, 0), (i32::MAX, 0)];
        assert_eq!(rs_center_line_x(&extreme), i32::MAX);
    }

    #[test]
    fn gs_center_line_requires_both_anchors_without_overflow() {
        let s = parse_ball_position_sample(&live_9053()).unwrap();
        assert_eq!(gs_center_line_x(&s), Some((364 + 178) / 2));
        let mut no_gs = s.clone();
        no_gs.gs = None;
        assert_eq!(gs_center_line_x(&no_gs), None);

        let mut extreme = s;
        extreme.gs = Some([(i32::MAX, 0), (i32::MAX, 0), (0, 0), (0, 0)]);
        assert_eq!(gs_center_line_x(&extreme), Some(i32::MAX));
    }

    #[test]
    fn rs_box_ring_follows_segment_order() {
        let s = parse_ball_position_sample(&full_9053()).unwrap();
        let ball = rs_box_segments(&s, BoxUIState::BallAreaActive).unwrap();
        assert_eq!(ball[0], ((936, 1300), (600, 1300)));
        assert_eq!(ball[1], ((600, 1300), (600, 1000)));
        assert_eq!(ball[2], ((600, 1000), (936, 1000)));
        assert_eq!(ball[3], ((936, 1000), (936, 1300)));

        let club = rs_box_segments(&s, BoxUIState::ClubAreaActive).unwrap();
        assert_eq!(club[0], ((876, 1240), (660, 1240)));
        assert_eq!(club[1], ((660, 1240), (660, 1060)));
        assert_eq!(club[2], ((660, 1060), (876, 1060)));
        assert_eq!(club[3], ((876, 1060), (876, 1240)));

        let live = parse_ball_position_sample(&live_9053()).unwrap();
        assert!(rs_box_segments(&live, BoxUIState::ClubAreaActive).is_none());
        assert!(rs_box_segments(&live, BoxUIState::BallAreaActive).is_some());
    }

    #[test]
    fn gs_box_segments_carry_the_exact_plus_minus_5_corner_offsets() {
        let s = parse_ball_position_sample(&full_9053()).unwrap();
        let segs = gs_box_segments(&s).unwrap();
        assert_eq!(segs[0], ((360, 585), (120, 585)));
        assert_eq!(segs[1], ((125, 590), (125, 250)));
        assert_eq!(segs[2], ((120, 255), (360, 255)));
        assert_eq!(segs[3], ((360, 250), (360, 590)));

        let narrow = gs_narrow_segments(&s).unwrap();
        assert_eq!(narrow[0], ((320, 540), (160, 540)));
        assert_eq!(narrow[1], ((160, 540), (160, 300)));
        assert_eq!(narrow[2], ((160, 300), (320, 300)));
        assert_eq!(narrow[3], ((320, 300), (320, 540)));
    }

    #[test]
    fn player_pan_uses_integer_centering_math() {
        // Worked example: view 1067 px wide inside a 1000 px container,
        // ball line centre mid = (967+967)/2 = 967.
        // shift = ((967-768)*1067)/1536 = 212333/1536 = 138 (int trunc)
        // off = -abs((1067-1000)/2) = -33; mid <= 1536 -> target = -33-138 = -171
        // clamped into [parent - view, 0.0] = [-67.0, 0.0] -> -67.0.
        assert_eq!(player_pan_x(967, 967, 1067, 1000), Some(-67.0));
        // Centred ball line -> the pan is exactly the centring offset.
        assert_eq!(player_pan_x(768, 768, 1067, 1000), Some(-33.0));
        // Left-edge clamp: extreme mid values never shift past x = 0.0.
        assert_eq!(player_pan_x(1600, 1600, 1067, 1000), Some(0.0));
        assert_eq!(player_pan_x(0, 0, 1067, 1000), Some(0.0));
        // i32::MAX inputs do not overflow intermediate arithmetic.
        assert_eq!(player_pan_x(i32::MAX, i32::MAX, 1067, 1000), Some(0.0));
        // View fits the container -> no pan (`view_w <= parent_w` guard).
        assert_eq!(player_pan_x(967, 967, 1000, 1067), None);
        // Equal widths -> no pan.
        assert_eq!(player_pan_x(967, 967, 1000, 1000), None);
    }

    #[test]
    fn dash_intervals_reproduce_the_pattern_and_guard_extremes() {
        // {10,10} phase 1.5 over 45 px: pattern coord (d+1.5) mod 20 < 10.
        let iv = dash_intervals(45.0, 10.0, 10.0, 1.5);
        assert_eq!(iv.first().copied(), Some((0.0, 8.5)));
        assert_eq!(iv.last().copied(), Some((38.5, 45.0)));
        assert!(iv
            .iter()
            .all(|(a, b)| b > a && b - a <= 10.0 + f32::EPSILON));
        let on: f32 = iv.iter().map(|(a, b)| b - a).sum();
        assert!(on > 0.0 && on < 45.0);

        // Zero/negative/non-finite inputs yield nothing.
        assert!(dash_intervals(0.0, 10.0, 10.0, 0.0).is_empty());
        assert!(dash_intervals(-5.0, 10.0, 10.0, 0.0).is_empty());
        assert!(dash_intervals(f32::NAN, 10.0, 10.0, 0.0).is_empty());
        assert!(dash_intervals(f32::INFINITY, 10.0, 10.0, 0.0).is_empty());
        assert!(dash_intervals(100.0, f32::NAN, 10.0, 0.0).is_empty());
        assert!(dash_intervals(100.0, 10.0, f32::INFINITY, 0.0).is_empty());
        assert!(dash_intervals(100.0, 10.0, 10.0, f32::NAN).is_empty());

        // Extreme length / tiny period is bounded by MAX_DASH_SEGMENTS.
        let capped = dash_intervals(1e9, 1.0, 1.0, 0.0);
        assert_eq!(capped.len(), MAX_DASH_SEGMENTS);
    }

    #[test]
    fn legend_bar_bg_is_translucent_black_rgba() {
        assert_eq!(LEGEND_BAR_BG, [0x00, 0x00, 0x00, 0x40]);
        assert_eq!(&LEGEND_BAR_BG[..3], &[0, 0, 0]);
        assert_eq!(LEGEND_BAR_BG[3], 0x40);
    }

    #[test]
    fn overlay_constants_are_expected() {
        assert_eq!(RS_SENSOR_W, 1536);
        assert_eq!(RS_SENSOR_H, 1440);
        assert_eq!(GS_SENSOR_W, 480);
        assert_eq!(GS_SENSOR_H, 640);
        assert_eq!(RS_BOX_COLOR_BALL, [0xFF, 0xFF, 0x00]);
        assert_eq!(RS_BOX_COLOR_CLUB, [0xFF, 0x6C, 0x21]);
        assert_eq!(GS_BOX_COLOR, [0xFC, 0xD3, 0x4D]);
        assert_eq!(GS_BOX_COLOR_NARROW, [0xFF, 0x6C, 0x21]);
        assert_eq!(CENTER_LINE_COLOR, [0xFF, 0xFF, 0xFF]);
        assert_eq!(GS_CENTER_LINE_ALPHA, 255);
        assert_eq!(
            (RS_BOX_DASH_ON, RS_BOX_DASH_OFF, RS_BOX_DASH_PHASE),
            (10.0, 10.0, 1.5)
        );
        assert_eq!(
            (GS_BOX_DASH_ON, GS_BOX_DASH_OFF, GS_BOX_DASH_PHASE),
            (15.0, 15.0, 0.0)
        );
        assert_eq!(RS_BOX_STROKE_DP, 3.0);
        assert_eq!(RS_CENTER_STROKE_DP, 2.0);
        assert_eq!(GS_BOX_STROKE_DP, 2.0);
        assert_eq!(GS_CENTER_STROKE_DP, 3.0);
        assert_eq!(GS_CORNER_OFFSET, 5);
        assert_eq!(LEVEL_WARNING_FORWARD, "Unit Tilted Too Far Forward");
        assert_eq!(LEVEL_WARNING_BACKWARD, "Unit Tilted Too Far Backward");
        assert_eq!(LEVEL_INFO_OK, "Your unit is level.");
        assert_eq!(LEGEND_BALL_DATA, "Ball Data");
        assert_eq!(LEGEND_CLUB_DATA, "Club Data");
        assert_eq!(LEGEND_BALL_DOT, [0xFC, 0xD3, 0x4D]);
        assert_eq!(LEGEND_CLUB_DOT, [0xFF, 0x6C, 0x21]);
        assert_eq!(LEGEND_BAR_BG, [0x00, 0x00, 0x00, 0x40]);
        assert_eq!(
            ALIGNMENT_DESCRIPTION,
            "Place the unit approximately 7.5ft (between 2-3 paces) from the ball and align the center line with your desired target."
        );
        assert_eq!(
            fallback_rtsp_url("192.168.1.50", CAMERA_GS),
            Some("rtsp://192.168.1.50:1554/rapsodo/impact".to_string())
        );
        assert_eq!(
            fallback_rtsp_url("192.168.1.50", CAMERA_RS),
            Some("rtsp://192.168.1.50:554/rapsodo/live".to_string())
        );
        assert_eq!(fallback_rtsp_url("", CAMERA_GS), None);
    }

    #[test]
    fn tilt_only_sample_still_parses_but_draws_no_ring() {
        let s = parse_ball_position_sample(&json!({"Data": {"tiltAngleStatus": "OK"}})).unwrap();
        assert!(!s.rs_present);
        assert!(s.rs_narrow.is_none() && s.gs.is_none());
        assert!(rs_box_segments(&s, BoxUIState::BallAreaActive).is_none());
        assert!(parse_ball_position_sample(&json!({"Data": {"unrelated": 1}})).is_none());
    }
}
