//! Carry estimate from launch conditions: the launch monitors measure no
//! distance, but the session list ranks shots by it.

const BALL_MASS_KG: f64 = 0.04593;
const BALL_RADIUS_M: f64 = 0.021335;
const AIR_DENSITY: f64 = 1.2;
const GRAVITY: f64 = 9.81;
const MPH_TO_MPS: f64 = 0.44704;
const METERS_PER_YARD: f64 = 0.9144;
const STEP_SECS: f64 = 0.01;
const MAX_FLIGHT_SECS: f64 = 20.0;

/// Carry in yards over flat ground at sea level without wind. Drag and lift
/// depend on the spin ratio; their coefficients are fitted to published tour
/// averages, which the result matches within about 5 %.
///
/// `None` for putts, misreads and anything else that does not fly.
pub fn estimate_carry_yards(ball_speed_mph: f64, vla_deg: f64, spin_rpm: f64) -> Option<f64> {
    let inputs = [ball_speed_mph, vla_deg, spin_rpm];
    if !inputs.iter().all(|v| v.is_finite())
        || !(1.0..=250.0).contains(&ball_speed_mph)
        || !(1.0..90.0).contains(&vla_deg)
    {
        return None;
    }
    let area = std::f64::consts::PI * BALL_RADIUS_M * BALL_RADIUS_M;
    let k = AIR_DENSITY * area / (2.0 * BALL_MASS_KG);
    let speed = ball_speed_mph * MPH_TO_MPS;
    let (sin, cos) = vla_deg.to_radians().sin_cos();
    let (mut vx, mut vy) = (speed * cos, speed * sin);
    let (mut x, mut y) = (0.0, 0.0);
    let mut spin = spin_rpm.clamp(0.0, 15_000.0) * std::f64::consts::PI / 30.0;

    for _ in 0..(MAX_FLIGHT_SECS / STEP_SECS) as usize {
        let v = vx.hypot(vy);
        let ratio = spin * BALL_RADIUS_M / v.max(0.1);
        let drag = 0.19 + 0.3 * ratio;
        let lift = (0.4 * ratio.powf(0.4)).min(0.4);
        let ax = -k * v * (drag * vx + lift * vy);
        let ay = -GRAVITY - k * v * (drag * vy - lift * vx);
        let next_x = x + vx * STEP_SECS + 0.5 * ax * STEP_SECS * STEP_SECS;
        let next_y = y + vy * STEP_SECS + 0.5 * ay * STEP_SECS * STEP_SECS;
        if next_y < 0.0 {
            let landing = x + (next_x - x) * y / (y - next_y);
            return Some(landing.max(0.0) / METERS_PER_YARD);
        }
        (x, y) = (next_x, next_y);
        vx += ax * STEP_SECS;
        vy += ay * STEP_SECS;
        spin *= 1.0 - STEP_SECS / 24.5;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carry_matches_published_averages() {
        // Ball speed (mph), launch angle, spin, carry (yd).
        for (speed, vla, spin, carry) in [
            (167.0, 10.9, 2686.0, 275.0),
            (132.0, 12.1, 5361.0, 194.0),
            (120.0, 16.3, 7097.0, 172.0),
            (102.0, 24.2, 9304.0, 136.0),
            (140.0, 13.2, 2611.0, 218.0),
        ] {
            let got = estimate_carry_yards(speed, vla, spin).unwrap();
            assert!((got - carry).abs() / carry < 0.06, "{got} for {carry}");
        }
    }

    #[test]
    fn putts_and_bad_numbers_have_no_carry() {
        assert_eq!(estimate_carry_yards(8.0, 0.0, 0.0), None);
        assert_eq!(estimate_carry_yards(0.0, 12.0, 3000.0), None);
        assert_eq!(estimate_carry_yards(f64::NAN, 12.0, 3000.0), None);
        assert_eq!(estimate_carry_yards(150.0, f64::INFINITY, 3000.0), None);
        assert!(estimate_carry_yards(150.0, 12.0, 0.0).is_some());
    }
}
