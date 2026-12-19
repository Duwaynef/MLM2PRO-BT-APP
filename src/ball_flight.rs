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
    flight_path(ball_speed_mph, vla_deg, spin_rpm)
        .and_then(|path| path.last().map(|(x, _)| *x))
}

/// The flight as (distance, height) points in yards, from impact to landing:
/// the integrated path [`estimate_carry_yards`] ranks shots by, kept whole so
/// the Last Shot window can draw it. The first point is impact, the last the
/// landing on the ground; the height peaks once at the apex.
///
/// `None` exactly where [`estimate_carry_yards`] is `None`: putts, misreads
/// and anything else that does not fly.
pub fn flight_path(ball_speed_mph: f64, vla_deg: f64, spin_rpm: f64) -> Option<Vec<(f64, f64)>> {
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
    let mut path = vec![(0.0, 0.0)];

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
            path.push((landing.max(0.0) / METERS_PER_YARD, 0.0));
            return Some(path);
        }
        (x, y) = (next_x, next_y);
        vx += ax * STEP_SECS;
        vy += ay * STEP_SECS;
        spin *= 1.0 - STEP_SECS / 24.5;
        path.push((x / METERS_PER_YARD, y / METERS_PER_YARD));
    }
    None
}

/// The flight path scaled to what the unit measured: the distance axis to the
/// measured carry and the height axis to the measured apex, each axis on its
/// own and only when the unit measured it (a positive value). With neither,
/// the pure computed path. Nothing is invented: an axis without a measurement
/// keeps the computed scale, and the path keeps its shape between them.
pub fn fit_flight_path(
    path: &[(f64, f64)],
    carry: Option<f64>,
    apex: Option<f64>,
) -> Vec<(f64, f64)> {
    let end_x = path.last().map_or(0.0, |(x, _)| *x);
    let top_y = path.iter().fold(0.0f64, |top, &(_, y)| top.max(y));
    let scale_x = match carry {
        Some(c) if c > 0.0 && end_x > 0.0 => c / end_x,
        _ => 1.0,
    };
    let scale_y = match apex {
        Some(a) if a > 0.0 && top_y > 0.0 => a / top_y,
        _ => 1.0,
    };
    path.iter()
        .map(|&(x, y)| (x * scale_x, y * scale_y))
        .collect()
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

    /// The kept points: impact at the origin, the landing on the ground last,
    /// one clear apex, and the carry estimate is the path's end — the very
    /// number the old integration returned.
    #[test]
    fn the_path_keeps_the_integrated_points() {
        let path = flight_path(150.0, 12.0, 2500.0).unwrap();
        assert!(path.len() > 50, "a flight has many steps: {}", path.len());
        assert_eq!(path.first(), Some(&(0.0, 0.0)), "impact at the origin");
        let (end_x, end_y) = *path.last().unwrap();
        assert!(end_x > 0.0, "the ball lands somewhere");
        assert_eq!(end_y, 0.0, "the landing is on the ground");
        assert_eq!(
            estimate_carry_yards(150.0, 12.0, 2500.0),
            Some(end_x),
            "the estimate is the path's end"
        );
        // The height rises to one apex and falls again.
        let top = path
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.1.total_cmp(&b.1.1))
            .map(|(i, point)| (i, *point));
        let (top_i, (top_x, top_y)) = top.unwrap();
        assert!(top_y > 0.0 && top_i > 0 && top_i < path.len() - 1);
        assert!(path[..top_i].iter().all(|&(_, y)| y < top_y));
        assert!(path[top_i + 1..path.len() - 1]
            .iter()
            .all(|&(_, y)| y < top_y));
        assert!(path.iter().all(|&(x, y)| x >= 0.0 && y >= 0.0));
        assert!(top_x > 0.0 && top_x < end_x, "the apex is before the landing");
        // The same gates: no flight, no path.
        assert!(flight_path(8.0, 0.0, 0.0).is_none());
        assert!(flight_path(f64::NAN, 12.0, 3000.0).is_none());
    }

    /// The fit: the measured carry and apex are hit exactly, each axis on its
    /// own; with neither measured the computed path is untouched.
    #[test]
    fn the_fit_hits_the_measured_carry_and_apex() {
        let path = flight_path(150.0, 12.0, 2500.0).unwrap();
        let computed_top = path.iter().fold(0.0f64, |t, &(_, y)| t.max(y));
        // Both measured: the end lands on the carry, the peak on the apex.
        let fitted = fit_flight_path(&path, Some(200.0), Some(60.0));
        assert_eq!(fitted.last().unwrap().0, 200.0);
        assert_eq!(fitted.last().unwrap().1, 0.0);
        let top = fitted.iter().fold(0.0f64, |t, &(_, y)| t.max(y));
        assert!((top - 60.0).abs() < 1e-9, "apex hit: {top}");
        assert_eq!(fitted.len(), path.len());
        // Only the carry: the height keeps its computed shape.
        let fitted = fit_flight_path(&path, Some(100.0), None);
        assert_eq!(fitted.last().unwrap().0, 100.0);
        let top = fitted.iter().fold(0.0f64, |t, &(_, y)| t.max(y));
        assert!((top - computed_top).abs() < 1e-12, "height untouched");
        // Only the apex: the distance keeps its computed shape.
        let fitted = fit_flight_path(&path, None, Some(80.0));
        let end = fitted.last().unwrap().0;
        assert!((end - path.last().unwrap().0).abs() < 1e-12, "distance untouched");
        assert!((fitted.iter().fold(0.0f64, |t, &(_, y)| t.max(y)) - 80.0).abs() < 1e-9);
        // Neither: the pure computed path.
        assert_eq!(fit_flight_path(&path, None, None), path);
        // A zero or negative measurement is not a measurement.
        assert_eq!(fit_flight_path(&path, Some(0.0), Some(-5.0)), path);
    }
}
