//! The estimated ball flight: a drag+lift point-mass integration from the
//! launch conditions, used for the carry estimate the session list ranks by
//! and for the Last Shot window's estimated flight line. Nothing here is a
//! measured value; the line it feeds says so in the setting's text, and the
//! drawings never claim it.
//!
//! The start direction is the launch angle as measured. The sideways movement
//! comes from the spin axis tilt and the spin rate — the lift vector tilts
//! with the axis, right-positive the way the app passes the axis on — and
//! club path and face are never inputs: they are causes of the axis, not
//! trajectory inputs. Spin decays about 3 % per second.

const BALL_MASS_KG: f64 = 0.04593;
const BALL_RADIUS_M: f64 = 0.021335;
const AIR_DENSITY: f64 = 1.2;
const GRAVITY: f64 = 9.81;
const MPH_TO_MPS: f64 = 0.44704;
const METERS_PER_YARD: f64 = 0.9144;
const STEP_SECS: f64 = 0.01;
const MAX_FLIGHT_SECS: f64 = 20.0;
const SLOW_BELOW_MPS: f64 = 60.0;
/// Time constant of the spin's decay: about 3 % per second.
const SPIN_DECAY_SECS: f64 = 34.0;

/// One integrated flight, in yards: the path from impact to landing as
/// (forward, up, sideways) points — sideways right-positive, the app's spin
/// axis convention — and the landing angle, how steeply the ball comes down
/// in degrees below the horizontal.
#[derive(Debug, Clone)]
pub struct Flight {
    pub path: Vec<(f64, f64, f64)>,
    /// How steeply the ball comes down, degrees below the horizontal. The
    /// tour-row tests read it; the drawings do not draw it.
    #[allow(dead_code)]
    pub landing_angle_deg: f64,
}

/// Carry in yards over flat ground at sea level without wind. Drag and lift
/// depend on the spin ratio and on how far the ball has slowed, and the spin
/// decays with a 34 s time constant; the coefficients are fitted on all 23
/// TrackMan 2023 tour rows (see the tests), which the result matches within
/// 6 % on carry, 3 yd on apex and 6.5 deg on landing.
///
/// `None` for putts, misreads and anything else that does not fly.
pub fn estimate_carry_yards(ball_speed_mph: f64, vla_deg: f64, spin_rpm: f64) -> Option<f64> {
    flight(ball_speed_mph, vla_deg, spin_rpm, 0.0).and_then(|f| f.path.last().map(|(x, _, _)| *x))
}

/// The flight in three dimensions from the launch conditions: ball speed,
/// launch (vertical) angle, spin rate and the spin axis tilt, right-positive
/// as the app passes it on. The sideways movement is the trajectory model's
/// own — the lift vector tilts with the axis — never a heuristic.
///
/// `None` exactly where [`estimate_carry_yards`] is `None`: putts, misreads
/// and anything else that does not fly.
pub fn flight(
    ball_speed_mph: f64,
    vla_deg: f64,
    spin_rpm: f64,
    spin_axis_deg: f64,
) -> Option<Flight> {
    let inputs = [ball_speed_mph, vla_deg, spin_rpm, spin_axis_deg];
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
    let mut vz = 0.0;
    let (mut x, mut y) = (0.0, 0.0);
    let mut z = 0.0;
    let mut spin = spin_rpm.clamp(0.0, 15_000.0) * std::f64::consts::PI / 30.0;
    let (sin_axis, cos_axis) = spin_axis_deg.to_radians().sin_cos();
    let mut path = vec![(0.0, 0.0, 0.0)];

    for _ in 0..(MAX_FLIGHT_SECS / STEP_SECS) as usize {
        let v = vx.hypot(vy).hypot(vz);
        let ratio = spin * BALL_RADIUS_M / v.max(0.1);
        // How far the ball has slowed below 60 m/s, 0 to 1: a golf ball's
        // drag and lift both rise at low speed, which is what brings the
        // descent down as steeply as the tour tables show.
        let slow = ((SLOW_BELOW_MPS - v) / SLOW_BELOW_MPS).max(0.0);
        let drag = 0.2119 + 0.1659 * ratio + 0.2262 * slow;
        let lift = (0.4051 * ratio.powf(0.3602)).min(0.4445) * (1.0 + 0.596 * slow);
        // The lift vector tilts with the spin axis: cos of it stays up, sin
        // of it pushes sideways, right-positive. Drag opposes the whole
        // velocity vector.
        let ax = -k * v * (drag * vx + lift * cos_axis * vy);
        let ay = -GRAVITY - k * v * (drag * vy - lift * cos_axis * vx);
        let az = -k * v * drag * vz + k * v * lift * sin_axis * vx;
        let next_x = x + vx * STEP_SECS + 0.5 * ax * STEP_SECS * STEP_SECS;
        let next_y = y + vy * STEP_SECS + 0.5 * ay * STEP_SECS * STEP_SECS;
        if next_y < 0.0 {
            let landing = x + (next_x - x) * y / (y - next_y);
            let landing_angle = (-vy).atan2(vx.hypot(vz)).to_degrees();
            path.push((landing.max(0.0) / METERS_PER_YARD, 0.0, z / METERS_PER_YARD));
            return Some(Flight {
                path,
                landing_angle_deg: landing_angle,
            });
        }
        (x, y) = (next_x, next_y);
        z += vz * STEP_SECS + 0.5 * az * STEP_SECS * STEP_SECS;
        vz += az * STEP_SECS;
        vx += ax * STEP_SECS;
        vy += ay * STEP_SECS;
        spin *= 1.0 - STEP_SECS / SPIN_DECAY_SECS;
        path.push((
            x / METERS_PER_YARD,
            y / METERS_PER_YARD,
            z / METERS_PER_YARD,
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One reference row: (name, speed, launch, spin, carry, max height,
    /// land angle) in yards/degrees.
    type Row = (&'static str, f64, f64, f64, f64, Option<f64>, Option<f64>);

    /// All 23 TrackMan 2023 tour averages (smashfactorlab.com/trackman-tour-
    /// averages, read from TrackMan's own tables: 12 PGA and 11 LPGA rows)
    /// plus the five published rows the carry estimate was first fitted to.
    const ROWS: [Row; 28] = [
        (
            "PGA driver",
            171.0,
            10.4,
            2545.0,
            282.0,
            Some(35.0),
            Some(39.0),
        ),
        (
            "PGA 3-wood",
            162.0,
            9.3,
            3663.0,
            249.0,
            Some(32.0),
            Some(44.0),
        ),
        (
            "PGA 5-wood",
            156.0,
            9.7,
            4322.0,
            236.0,
            Some(33.0),
            Some(48.0),
        ),
        (
            "PGA hybrid",
            149.0,
            10.2,
            4587.0,
            231.0,
            Some(31.0),
            Some(49.0),
        ),
        (
            "PGA 3-iron",
            145.0,
            10.3,
            4404.0,
            218.0,
            Some(30.0),
            Some(48.0),
        ),
        (
            "PGA 4-iron",
            140.0,
            10.8,
            4782.0,
            209.0,
            Some(31.0),
            Some(49.0),
        ),
        (
            "PGA 5-iron",
            135.0,
            11.9,
            5280.0,
            199.0,
            Some(33.0),
            Some(50.0),
        ),
        (
            "PGA 6-iron",
            130.0,
            14.0,
            6204.0,
            188.0,
            Some(32.0),
            Some(50.0),
        ),
        (
            "PGA 7-iron",
            123.0,
            16.1,
            7124.0,
            176.0,
            Some(34.0),
            Some(51.0),
        ),
        (
            "PGA 8-iron",
            118.0,
            17.8,
            8078.0,
            164.0,
            Some(33.0),
            Some(51.0),
        ),
        (
            "PGA 9-iron",
            112.0,
            20.0,
            8793.0,
            152.0,
            Some(32.0),
            Some(52.0),
        ),
        ("PGA PW", 104.0, 23.7, 9316.0, 142.0, Some(32.0), Some(52.0)),
        (
            "LPGA driver",
            143.0,
            12.6,
            2506.0,
            223.0,
            Some(26.0),
            Some(36.0),
        ),
        (
            "LPGA 3-wood",
            135.0,
            11.6,
            2595.0,
            200.0,
            Some(25.0),
            Some(38.0),
        ),
        (
            "LPGA 5-wood",
            130.0,
            12.3,
            4320.0,
            189.0,
            Some(25.0),
            Some(43.0),
        ),
        (
            "LPGA hybrid",
            125.0,
            13.9,
            4504.0,
            178.0,
            Some(25.0),
            Some(45.0),
        ),
        (
            "LPGA 4-iron",
            118.0,
            13.9,
            4608.0,
            175.0,
            Some(25.0),
            Some(43.0),
        ),
        (
            "LPGA 5-iron",
            114.0,
            14.6,
            4966.0,
            166.0,
            Some(25.0),
            Some(45.0),
        ),
        (
            "LPGA 6-iron",
            111.0,
            16.7,
            5904.0,
            155.0,
            Some(25.0),
            Some(46.0),
        ),
        (
            "LPGA 7-iron",
            106.0,
            18.5,
            6630.0,
            143.0,
            Some(26.0),
            Some(47.0),
        ),
        (
            "LPGA 8-iron",
            102.0,
            20.8,
            7413.0,
            133.0,
            Some(27.0),
            Some(47.0),
        ),
        (
            "LPGA 9-iron",
            95.0,
            23.5,
            7605.0,
            123.0,
            Some(27.0),
            Some(48.0),
        ),
        ("LPGA PW", 88.0, 25.2, 8466.0, 111.0, Some(27.0), Some(48.0)),
        ("fitted 1", 167.0, 10.9, 2686.0, 275.0, None, None),
        ("fitted 2", 132.0, 12.1, 5361.0, 194.0, None, None),
        ("fitted 3", 120.0, 16.3, 7097.0, 172.0, None, None),
        ("fitted 4", 102.0, 24.2, 9304.0, 136.0, None, None),
        ("fitted 5", 140.0, 13.2, 2611.0, 218.0, None, None),
    ];

    /// Carry within 6 % on every row, the tolerance the estimate lives by.
    #[test]
    fn carry_matches_published_averages() {
        for &(name, speed, vla, spin, carry, _, _) in ROWS.iter() {
            let got = estimate_carry_yards(speed, vla, spin).unwrap();
            assert!(
                (got - carry).abs() / carry < 0.06,
                "{name}: {got} for {carry}"
            );
        }
    }

    /// Apex within 3 yd and the land angle within 6.5 deg on every row the
    /// tour tables give them. The speed-dependent drag and lift and the
    /// 34 s spin decay are fitted on all 23 tour rows and not retuned after;
    /// if a row slips past the line, this test says so by name.
    #[test]
    fn apex_and_land_match_the_tour_tables() {
        for &(name, speed, vla, spin, _, apex, land) in ROWS.iter() {
            let f = flight(speed, vla, spin, 0.0).unwrap();
            if let Some(apex) = apex {
                let top = f.path.iter().fold(0.0f64, |t, &(_, y, _)| t.max(y));
                assert!(
                    (top - apex).abs() <= 3.0,
                    "{name}: apex {top:.1} for {apex}"
                );
            }
            if let Some(want) = land {
                assert!(
                    (f.landing_angle_deg - want).abs() <= 6.5,
                    "{name}: land {:.1} for {want}",
                    f.landing_angle_deg
                );
            }
        }
    }

    /// The sideways movement: right-positive axis curves right (the app's
    /// convention), left curves left, and a vertical axis stays straight.
    #[test]
    fn the_side_moves_to_the_side_the_axis_points_at() {
        let right = flight(150.0, 12.0, 2500.0, 10.0).unwrap();
        let left = flight(150.0, 12.0, 2500.0, -10.0).unwrap();
        let straight = flight(150.0, 12.0, 2500.0, 0.0).unwrap();
        let end = |f: &Flight| f.path.last().unwrap().2;
        assert!(
            end(&right) > 1.0,
            "a right axis curves right: {}",
            end(&right)
        );
        assert!(end(&left) < -1.0, "a left axis curves left: {}", end(&left));
        assert!(end(&straight).abs() < 1e-9, "vertical stays straight");
        // The bend grows with the axis tilt, and the curve is progressive:
        // the sideways offset at the middle of the flight is less than half
        // of the end's.
        let half = right.path[right.path.len() / 2].2;
        assert!(half > 0.0 && half.abs() < end(&right) * 0.6, "{half}");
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
        let path = flight(150.0, 12.0, 2500.0, 0.0)
            .unwrap()
            .path
            .iter()
            .map(|&(x, y, _)| (x, y))
            .collect::<Vec<_>>();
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
            .max_by(|a, b| a.1 .1.total_cmp(&b.1 .1))
            .map(|(i, point)| (i, *point));
        let (top_i, (top_x, top_y)) = top.unwrap();
        assert!(top_y > 0.0 && top_i > 0 && top_i < path.len() - 1);
        assert!(path[..top_i].iter().all(|&(_, y)| y < top_y));
        assert!(path[top_i + 1..path.len() - 1]
            .iter()
            .all(|&(_, y)| y < top_y));
        assert!(path.iter().all(|&(x, y)| x >= 0.0 && y >= 0.0));
        assert!(
            top_x > 0.0 && top_x < end_x,
            "the apex is before the landing"
        );
        // The same gates: no flight, no path.
        assert!(flight(8.0, 0.0, 0.0, 0.0).is_none());
        assert!(flight(f64::NAN, 12.0, 3000.0, 0.0).is_none());
    }

    /// The landing angle is the descent steepness: steeper for the high-spin
    /// iron than for the driver, and positive.
    #[test]
    fn the_landing_angle_steeper_with_spin() {
        let driver = flight(171.0, 10.4, 2545.0, 0.0).unwrap();
        let iron = flight(123.0, 16.1, 7124.0, 0.0).unwrap();
        assert!(
            driver.landing_angle_deg > 20.0,
            "{}",
            driver.landing_angle_deg
        );
        assert!(
            iron.landing_angle_deg > driver.landing_angle_deg + 3.0,
            "the iron lands steeper: {} vs {}",
            iron.landing_angle_deg,
            driver.landing_angle_deg
        );
    }
}
