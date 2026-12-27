//! The unit's measured ball flight path, for the Last Shot window's flight
//! line: the polynomial coefficients per axis the `9044` shot event already
//! carries (`TracePolyCoeffsXYZ`), stored with the shot and evaluated where
//! the line is drawn. Nothing here is estimated: it is the unit's own
//! trajectory measurement, and the drawings use it whenever the shot has one.
//!
//! The wire is in device coordinates and metres, `t` in seconds from impact:
//! `x` lateral, `y` up, `z` downrange — and `z` starts at the ball's distance
//! from the unit (~2.35 m), not at the unit. The unit's own reported signs
//! are flipped against the device's `x`: `LaunchDirection` (HLA) is
//! `-atan2(vx, vz)` and `SideCarry` is `-(x_end - x_0)`; verified against
//! 33 shots' zips and their wire traces (research, 2026-12-19: the
//! polynomials reproduce the zips' 512-point traces to 1.7 mm, the landing
//! and apex match `Carry` and `Apex`, and a positive spin axis curves right
//! in the app's convention on every shot).
//!
//! The app's convention is right-positive — the same axes the estimate model
//! hands the drawings (`crate::ui::last_shot_window::drawings`) — so
//! [`FlightPath::points`] returns forward = `z(t) − z(0)`, up = `y(t) − y(0)`
//! and sideways-right = `−(x(t) − x(0))`, in yards, relative to the impact
//! position: the ball's distance and height on impact drop out and the path
//! starts at the origin, like the model's.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::measurement::M_TO_YD;

/// The coefficients per axis the wire carries: ascending powers of `t`,
/// `t^0` first (`TracePolyCoeffsXYZ`'s seven-value rows).
pub const COEFFS: usize = 7;

/// One shot's measured flight path: the unit's `TracePolyCoeffsXYZ` (three
/// axes, ascending powers of seconds from impact) and the valid duration
/// (`TraceLastTime`). The coefficients are yards — the wire's metres converted
/// at parse time, like every other distance the unit reports
/// (`crate::measurement::M_TO_YD`) — device orientation preserved: `x` lateral
/// (the unit's own sign, see the module note), `y` up, `z` downrange starting
/// at the ball's distance. Stored with the shot as an optional field: shots
/// without one (older files, other monitors, a unit that sent no trace) simply
/// have no measured path.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FlightPath {
    /// Lateral (device `x`), ascending powers of seconds from impact, yards.
    pub x: [f64; COEFFS],
    /// Up (device `y`), ascending powers of seconds from impact, yards.
    pub y: [f64; COEFFS],
    /// Downrange (device `z`), ascending powers of seconds from impact, yards;
    /// `z(0)` is the ball's distance from the unit on impact.
    pub z: [f64; COEFFS],
    /// The valid duration, seconds from impact (`TraceLastTime`): the path is
    /// the unit's measurement from 0 to here, and no further.
    pub duration_secs: f64,
}

/// One axis of [`FlightPath::from_wire`]: exactly [`COEFFS`] numbers, all
/// finite, metres converted to yards.
fn axis_from_wire(row: &Value) -> Option<[f64; COEFFS]> {
    let arr = row.as_array()?;
    if arr.len() != COEFFS {
        return None;
    }
    let mut out = [0.0; COEFFS];
    for (slot, value) in out.iter_mut().zip(arr) {
        let metres = value.as_f64()?;
        if !metres.is_finite() {
            return None;
        }
        *slot = metres * M_TO_YD;
    }
    Some(out)
}

impl FlightPath {
    /// From the wire's `TracePolyCoeffsXYZ` value and `TraceLastTime`: `None`
    /// unless all three axes carry the full coefficient set, every value is
    /// finite and the duration is positive and finite — anything else stays
    /// "no measured path", and the drawings fall back to what they had.
    pub fn from_wire(coeffs: &Value, duration_secs: f64) -> Option<Self> {
        let rows = coeffs.as_array()?;
        if rows.len() != 3 {
            return None;
        }
        let x = axis_from_wire(&rows[0])?;
        let y = axis_from_wire(&rows[1])?;
        let z = axis_from_wire(&rows[2])?;
        if !duration_secs.is_finite() || duration_secs <= 0.0 {
            return None;
        }
        Some(Self {
            x,
            y,
            z,
            duration_secs,
        })
    }

    /// Evaluate one axis at `t` seconds: ascending powers, Horner's method.
    fn eval(coeffs: &[f64; COEFFS], t: f64) -> f64 {
        let mut value = coeffs[COEFFS - 1];
        for coefficient in coeffs.iter().rev().skip(1) {
            value = value * t + coefficient;
        }
        value
    }

    /// The path as points — (forward, up, sideways-right) in yards, the
    /// drawings' own axis convention — relative to the impact position and
    /// evenly spaced in time from 0 to the valid duration, `steps` samples
    /// with both ends included. The device's `x` is flipped to right-positive
    /// (the module note: the wire's sign runs the other way), and every axis
    /// drops its own `t = 0` value, so the path starts at the origin like the
    /// estimate model's.
    pub fn points(&self, steps: usize) -> Vec<(f64, f64, f64)> {
        let steps = steps.max(1);
        let (x0, y0, z0) = (
            Self::eval(&self.x, 0.0),
            Self::eval(&self.y, 0.0),
            Self::eval(&self.z, 0.0),
        );
        (0..=steps)
            .map(|i| {
                let t = self.duration_secs * (i as f64) / (steps as f64);
                (
                    Self::eval(&self.z, t) - z0,
                    Self::eval(&self.y, t) - y0,
                    x0 - Self::eval(&self.x, t),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A row of seven numbers as a JSON value, built without relying on the
    /// macro's array grammar.
    fn row(values: [f64; COEFFS]) -> Value {
        Value::Array(values.map(Value::from).to_vec())
    }

    /// A hand-built path: x drifts −0.5 m/s (the linear coefficient), y is
    /// `10t − 2.5t²` metres (an apex of 10 m at 2 s), z starts 2 m out and
    /// runs 10 m/s downrange.
    fn wire() -> Value {
        Value::Array(vec![
            row([0.0, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0]),
            row([0.0, 10.0, -2.5, 0.0, 0.0, 0.0, 0.0]),
            row([2.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        ])
    }

    #[test]
    fn eval_matches_known_polynomial_values() {
        // Ascending powers, Horner: 2 + 10t at t = 1.5 is 17.
        let z = [2.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert!((FlightPath::eval(&z, 1.5) - 17.0).abs() < 1e-12);
        // 10t − 2.5t² at t = 2 is 20 − 10 = 10.
        let y = [0.0, 10.0, -2.5, 0.0, 0.0, 0.0, 0.0];
        assert!((FlightPath::eval(&y, 2.0) - 10.0).abs() < 1e-12);
        // The last coefficient counts: t^6 at t = 2 is 64.
        let p = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        assert!((FlightPath::eval(&p, 2.0) - 64.0).abs() < 1e-9);
        // t = 0 is the constant term on every axis.
        assert_eq!(FlightPath::eval(&y, 0.0), 0.0);
    }

    #[test]
    fn from_wire_converts_to_yards_and_validates() {
        let path = FlightPath::from_wire(&wire(), 2.0).expect("the fixture parses");
        // 2 m at t=0 is 2.187 yd; 10 m/s is 10.936 yd/s.
        assert!((path.z[0] - 2.0 * M_TO_YD).abs() < 1e-9);
        assert!((path.z[1] - 10.0 * M_TO_YD).abs() < 1e-9);
        assert!((path.duration_secs - 2.0).abs() < 1e-12);

        // Two rows, four coefficients, a string, a non-numeric and every bad
        // duration: none of them is a path.
        let two_rows = Value::Array(vec![row([0.0; 7]), row([0.0; 7])]);
        assert!(FlightPath::from_wire(&two_rows, 1.0).is_none());
        let short_row = Value::Array(vec![0.0_f64; 4].into_iter().map(Value::from).collect());
        let short = Value::Array(vec![short_row, row([0.0; 7]), row([0.0; 7])]);
        assert!(FlightPath::from_wire(&short, 1.0).is_none());
        let strided = Value::Array(vec![
            json!(["a", 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            row([0.0; 7]),
            row([0.0; 7]),
        ]);
        assert!(FlightPath::from_wire(&strided, 1.0).is_none());
        assert!(FlightPath::from_wire(&wire(), 0.0).is_none());
        assert!(FlightPath::from_wire(&wire(), -1.0).is_none());
        assert!(FlightPath::from_wire(&wire(), f64::NAN).is_none());
        assert!(FlightPath::from_wire(&wire(), f64::INFINITY).is_none());
        assert!(FlightPath::from_wire(&json!("nope"), 1.0).is_none());
    }

    #[test]
    fn points_are_relative_and_right_positive() {
        let path = FlightPath::from_wire(&wire(), 2.0).expect("the fixture parses");
        let pts = path.points(4);
        assert_eq!(pts.len(), 5, "both ends included");
        // The path starts at the origin: the ball's distance and height drop out.
        assert!(
            pts[0].0.abs() < 1e-9 && pts[0].1.abs() < 1e-9 && pts[0].2.abs() < 1e-9,
            "{:?}",
            pts[0]
        );
        // At t = 2 s: 20 m downrange, y back down to 10 m, x at −1 m. In
        // yards, and x flipped to right-positive: +1 m.
        let (fwd, up, right) = pts[4];
        assert!((fwd - 20.0 * M_TO_YD).abs() < 1e-9, "{fwd}");
        assert!((up - 10.0 * M_TO_YD).abs() < 1e-9, "{up}");
        assert!((right - 1.0 * M_TO_YD).abs() < 1e-9, "{right}");
        // Evenly spaced in time: the forward samples are in step.
        let step = pts[1].0 - pts[0].0;
        for pair in pts.windows(2) {
            assert!(((pair[1].0 - pair[0].0) - step).abs() < 1e-9);
        }
        // steps = 0 still gives the two ends.
        assert_eq!(path.points(0).len(), 2);
    }

    /// The real wire shape: a seventh-order set per axis, exactly as the unit
    /// sent it (a 7-iron from the 2026-12-18 session logs; the shot payload
    /// carries no device identity). The path it describes must agree with the
    /// same event's own reported numbers — carry, apex, side carry and launch
    /// direction — because those are the unit's measurements of the same
    /// flight.
    #[test]
    fn a_real_wire_path_agrees_with_the_shots_own_numbers() {
        let coeffs = Value::Array(vec![
            row([
                -0.05474882945418358,
                1.8920297622680664,
                -0.46176019310951233,
                0.11686696857213974,
                -0.03519054129719734,
                0.0070266579277813435,
                -0.0005752862780354917,
            ]),
            row([
                -0.3064577877521515,
                5.563354969024658,
                -4.065065860748291,
                -0.043347783386707306,
                0.06105310097336769,
                -0.01007175538688898,
                0.0004518457571975887,
            ]),
            row([
                2.350374460220337,
                18.62295913696289,
                -1.600282907485962,
                0.3832522928714752,
                -0.07876066863536835,
                0.013290522620081902,
                -0.0010374371195212009,
            ]),
        ]);
        // The event's own numbers, metres as the wire sends them.
        let carry_m = 23.505056381225582_f64;
        let apex_m = 1.901486873626709_f64;
        let side_carry_m = -1.9415355920791624_f64;
        let hla_deg = -5.515398025512695_f64;
        let duration = 1.375_f64;

        let path = FlightPath::from_wire(&coeffs, duration).expect("the real fixture parses");
        // A fine sampling: the apex must not slip between samples.
        let pts = path.points(4096);
        let end = *pts.last().expect("a point");
        let apex = pts.iter().fold(0.0_f64, |top, p| top.max(p.1));

        // The path ends at the landing, which is the carry: the unit measures
        // carry to the roll start, within the trace's own ~0.4 m.
        let carry_yd = end.0;
        assert!(
            (carry_yd - carry_m * M_TO_YD).abs() < 0.6 * M_TO_YD,
            "carry {carry_yd} yd for {}",
            carry_m * M_TO_YD
        );
        // The apex is the path's highest point, to within the wire's float32
        // coefficient rounding.
        assert!(
            (apex - apex_m * M_TO_YD).abs() < 0.01 * M_TO_YD,
            "apex {apex} yd for {}",
            apex_m * M_TO_YD
        );
        // The sideways end is the side carry: the wire's sign runs opposite
        // the device's x, and the path is right-positive — so it equals the
        // event's SideCarry in yards.
        assert!(
            (end.2 - side_carry_m * M_TO_YD).abs() < 0.05 * M_TO_YD,
            "side {} yd for {}",
            end.2,
            side_carry_m * M_TO_YD
        );
        // The path stays at or above the height it started from.
        assert!(pts.iter().all(|p| p.1 >= -1e-9));
        // And the launch direction the event reports is the path's own start:
        // HLA = -atan2(vx, vz) on the wire, right-positive here.
        let start_slope = (pts[1].2 - pts[0].2) / (pts[1].0 - pts[0].0);
        let hla = hla_deg.to_radians().tan();
        assert!(
            (start_slope - hla).abs() < 0.01,
            "start slope {start_slope} for HLA {hla}"
        );
    }

    /// A round trip through JSON: what is stored is what comes back, and a
    /// file without the key is no path at all (old shots and other monitors).
    #[test]
    fn json_round_trip_and_absent_paths() {
        let path = FlightPath::from_wire(&wire(), 2.0).expect("the fixture parses");
        let json = serde_json::to_string(&path).expect("serializes");
        let back: FlightPath = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back, path);

        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct Holder {
            #[serde(default)]
            flight_path: Option<FlightPath>,
        }
        let old: Holder = serde_json::from_str("{}").expect("an old file loads");
        assert_eq!(old.flight_path, None);
        let stored = format!("{{\"flight_path\":{json}}}");
        let new: Holder = serde_json::from_str(&stored).expect("parses");
        assert_eq!(new.flight_path, Some(path));
    }
}
