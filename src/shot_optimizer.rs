//! The shot optimizer's reference tables and its pure evaluation (C).
//!
//! Everything here is arithmetic on published tables: no I/O, no state, so
//! the numbers can be tested cell by cell. The sources and the exact cells are
//! in `docs/shot-optimizer.md`; the two flagged source anomalies (the 2010
//! chart's spin against its own quoted example, and the LPGA 3-wood spin
//! typo) are handled as documented there: the 3-wood spin interpolates from
//! the PGA row alone, and the reason is said on the row.
//!
//! Values a unit did not measure are `None` and show as a dash, never as 0.
//! Inputs outside every table are clamped while they stay within 5% of an
//! edge; beyond that there is no reference rather than an extrapolation.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Below,
    In,
    Above,
    NoReference,
    NotMeasured,
}

impl State {
    /// The word the row shows next to the band: never colour alone.
    pub fn word(self) -> &'static str {
        match self {
            State::Below => "Low",
            State::In => "Good",
            State::Above => "High",
            State::NoReference => "No reference",
            State::NotMeasured => "Not measured",
        }
    }
}

/// One measured or derived number of the shot being looked at.
#[derive(Clone, Copy, Debug)]
pub struct Inputs {
    pub club: Club,
    pub ball_speed: Option<f32>,
    pub club_speed: Option<f32>,
    pub launch_angle: Option<f32>,
    pub spin_rate: Option<f32>,
    pub attack: Option<f32>,
    pub dynamic_loft: Option<f32>,
    pub apex: Option<f32>,
}

/// What one row of the optimizer shows: the shot's value, the green band on
/// the slider, the slider's own range, the state word and a short reason.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub label: &'static str,
    pub unit: &'static str,
    pub current: Option<f32>,
    pub green: Option<(f32, f32)>,
    pub scale: (f32, f32),
    pub state: State,
    pub reason: &'static str,
    /// True when the good band runs to the end of the track (a one-sided
    /// target: faster or more is never a fault), so the target text reads
    /// "… or more" instead of quoting the track end as an upper bound.
    pub one_sided: bool,
}

/// The clubs the tables have rows for. Anything else — the other wedges, the
/// putter — has no reference and says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Club {
    Driver,
    Wood3,
    Wood5,
    Hybrid,
    Iron3,
    Iron4,
    Iron5,
    Iron6,
    Iron7,
    Iron8,
    Iron9,
    Pitching,
}

impl Club {
    /// The driver's own names across the three drivers' club codes.
    pub fn from_name(name: &str) -> Option<Club> {
        let n = name.trim().to_lowercase().replace('_', " ");
        let n = n.replace('-', " ");
        let compact = n.replace(' ', "");
        Some(match compact.as_str() {
            // "driver" is the spelled-out name; "dr" is the GSPro club code the
            // stored shots carry (and "d" the unit's mapped shorthand), so a
            // simulator driver shot matches the table like the rest.
            "driver" | "dr" | "d" => Club::Driver,
            "3wood" | "3w" | "fairwaywood3" => Club::Wood3,
            "5wood" | "5w" => Club::Wood5,
            "hybrid" | "uh" => Club::Hybrid,
            "3iron" | "3i" => Club::Iron3,
            "4iron" | "4i" => Club::Iron4,
            "5iron" | "5i" => Club::Iron5,
            "6iron" | "6i" => Club::Iron6,
            "7iron" | "7i" => Club::Iron7,
            "8iron" | "8i" => Club::Iron8,
            "9iron" | "9i" => Club::Iron9,
            "pw" | "pitching" | "pitchingwedge" => Club::Pitching,
            _ => return None,
        })
    }
}

// ── The tables ──────────────────────────────────────────────────────────────
//
// PING optimal launch & spin chart: rows are driver ball speed (mph), columns
// angle of attack (deg); each cell is launch angle (deg) / spin (rpm).
const PING_BALL_SPEEDS: [f32; 11] = [
    180.0, 170.0, 160.0, 150.0, 140.0, 130.0, 120.0, 110.0, 100.0, 90.0, 80.0,
];
const PING_ATTACKS: [f32; 11] = [-10.0, -8.0, -6.0, -4.0, -2.0, 0.0, 2.0, 4.0, 6.0, 8.0, 10.0];
const PING_LAUNCH: [[f32; 11]; 11] = [
    [3.6, 4.9, 6.2, 7.5, 9.0, 10.4, 11.9, 13.3, 14.8, 16.4, 17.9],
    [4.3, 5.7, 6.9, 8.2, 9.6, 11.0, 12.4, 13.9, 15.3, 16.8, 18.2],
    [5.2, 6.5, 7.7, 9.0, 10.3, 11.7, 13.0, 14.4, 15.9, 17.3, 18.7],
    [6.2, 7.4, 8.6, 9.8, 11.1, 12.4, 13.7, 15.1, 16.4, 17.9, 19.3],
    [
        7.3, 8.3, 9.5, 10.7, 12.0, 13.2, 14.5, 15.8, 17.2, 18.5, 19.9,
    ],
    [
        8.4, 9.4, 10.6, 11.7, 12.8, 14.1, 15.3, 16.6, 17.9, 19.2, 20.6,
    ],
    [
        9.6, 10.6, 11.6, 12.7, 13.8, 15.0, 16.2, 17.4, 18.7, 19.9, 21.2,
    ],
    [
        10.9, 11.8, 12.7, 13.9, 14.9, 15.9, 17.1, 18.2, 19.5, 20.7, 21.9,
    ],
    [
        11.9, 12.9, 13.9, 14.9, 15.9, 16.9, 18.0, 19.1, 20.3, 21.4, 22.6,
    ],
    [
        12.7, 13.9, 15.0, 15.9, 16.9, 18.0, 19.0, 20.0, 21.1, 22.2, 23.3,
    ],
    [
        13.8, 14.5, 15.8, 16.9, 17.8, 18.8, 19.9, 20.8, 21.8, 22.9, 24.0,
    ],
];
const PING_SPIN: [[f32; 11]; 11] = [
    [
        3450.0, 3250.0, 3050.0, 2850.0, 2700.0, 2550.0, 2400.0, 2200.0, 2050.0, 1950.0, 1800.0,
    ],
    [
        3500.0, 3300.0, 3100.0, 2900.0, 2750.0, 2550.0, 2400.0, 2250.0, 2100.0, 1950.0, 1800.0,
    ],
    [
        3500.0, 3300.0, 3100.0, 2950.0, 2750.0, 2600.0, 2400.0, 2300.0, 2100.0, 1950.0, 1800.0,
    ],
    [
        3500.0, 3350.0, 3150.0, 2950.0, 2750.0, 2600.0, 2450.0, 2300.0, 2150.0, 2000.0, 1850.0,
    ],
    [
        3550.0, 3300.0, 3150.0, 2950.0, 2800.0, 2600.0, 2450.0, 2300.0, 2150.0, 2000.0, 1850.0,
    ],
    [
        3500.0, 3300.0, 3150.0, 2950.0, 2750.0, 2600.0, 2450.0, 2300.0, 2150.0, 2000.0, 1850.0,
    ],
    [
        3450.0, 3250.0, 3100.0, 2900.0, 2750.0, 2600.0, 2450.0, 2300.0, 2150.0, 2000.0, 1850.0,
    ],
    [
        3400.0, 3200.0, 3000.0, 2850.0, 2700.0, 2550.0, 2400.0, 2250.0, 2100.0, 1950.0, 1850.0,
    ],
    [
        3250.0, 3100.0, 2950.0, 2800.0, 2600.0, 2450.0, 2300.0, 2150.0, 2050.0, 1900.0, 1750.0,
    ],
    [
        3050.0, 2950.0, 2800.0, 2650.0, 2500.0, 2350.0, 2200.0, 2100.0, 1950.0, 1850.0, 1700.0,
    ],
    [
        2800.0, 2650.0, 2600.0, 2450.0, 2350.0, 2200.0, 2100.0, 1950.0, 1800.0, 1700.0, 1600.0,
    ],
];

// The 2010 fitting chart, optimized for carry: club speed, attack, the ball
// speed it reached, plus the dynamic loft of the row (for spin loft).
const CARRY_2010: [(f32, f32, f32, f32); 30] = [
    (75.0, -5.0, 104.0, 18.2),
    (75.0, 0.0, 107.0, 19.2),
    (75.0, 5.0, 108.0, 21.8),
    (80.0, -5.0, 113.0, 16.2),
    (80.0, 0.0, 115.0, 18.3),
    (80.0, 5.0, 116.0, 20.3),
    (85.0, -5.0, 121.0, 15.0),
    (85.0, 0.0, 123.0, 17.1),
    (85.0, 5.0, 124.0, 19.1),
    (90.0, -5.0, 129.0, 14.0),
    (90.0, 0.0, 131.0, 15.8),
    (90.0, 5.0, 132.0, 18.5),
    (95.0, -5.0, 137.0, 12.6),
    (95.0, 0.0, 138.0, 15.0),
    (95.0, 5.0, 140.0, 17.6),
    (100.0, -5.0, 144.0, 12.2),
    (100.0, 0.0, 146.0, 14.3),
    (100.0, 5.0, 148.0, 16.7),
    (105.0, -5.0, 152.0, 11.1),
    (105.0, 0.0, 154.0, 13.2),
    (105.0, 5.0, 155.0, 16.2),
    (110.0, -5.0, 160.0, 9.9),
    (110.0, 0.0, 162.0, 12.3),
    (110.0, 5.0, 163.0, 15.2),
    (115.0, -5.0, 168.0, 9.2),
    (115.0, 0.0, 170.0, 11.6),
    (115.0, 5.0, 171.0, 14.4),
    (120.0, -5.0, 176.0, 8.1),
    (120.0, 0.0, 178.0, 11.0),
    (120.0, 5.0, 180.0, 14.0),
];

/// One tour-average row: club speed, ball speed, smash, launch, spin and
/// max height in yards. The LPGA 3-wood spin is `None`: the source graphic
/// prints 2595, an anomaly confirmed at 4x zoom and left out on purpose.
#[derive(Clone, Copy)]
struct TourRow {
    club_speed: f32,
    ball_speed: f32,
    smash: f32,
    launch: f32,
    spin: Option<f32>,
    height: f32,
}

const PGA: [TourRow; 12] = [
    TourRow {
        club_speed: 115.0,
        ball_speed: 171.0,
        smash: 1.49,
        launch: 10.4,
        spin: Some(2545.0),
        height: 35.0,
    },
    TourRow {
        club_speed: 110.0,
        ball_speed: 162.0,
        smash: 1.47,
        launch: 9.3,
        spin: Some(3663.0),
        height: 32.0,
    },
    TourRow {
        club_speed: 106.0,
        ball_speed: 156.0,
        smash: 1.47,
        launch: 9.7,
        spin: Some(4322.0),
        height: 33.0,
    },
    TourRow {
        club_speed: 102.0,
        ball_speed: 149.0,
        smash: 1.47,
        launch: 10.2,
        spin: Some(4587.0),
        height: 31.0,
    },
    TourRow {
        club_speed: 100.0,
        ball_speed: 145.0,
        smash: 1.46,
        launch: 10.3,
        spin: Some(4404.0),
        height: 30.0,
    },
    TourRow {
        club_speed: 98.0,
        ball_speed: 140.0,
        smash: 1.44,
        launch: 10.8,
        spin: Some(4782.0),
        height: 31.0,
    },
    TourRow {
        club_speed: 96.0,
        ball_speed: 135.0,
        smash: 1.41,
        launch: 11.9,
        spin: Some(5280.0),
        height: 33.0,
    },
    TourRow {
        club_speed: 94.0,
        ball_speed: 130.0,
        smash: 1.39,
        launch: 14.0,
        spin: Some(6204.0),
        height: 32.0,
    },
    TourRow {
        club_speed: 92.0,
        ball_speed: 123.0,
        smash: 1.34,
        launch: 16.1,
        spin: Some(7124.0),
        height: 34.0,
    },
    TourRow {
        club_speed: 89.0,
        ball_speed: 118.0,
        smash: 1.33,
        launch: 17.8,
        spin: Some(8078.0),
        height: 33.0,
    },
    TourRow {
        club_speed: 87.0,
        ball_speed: 112.0,
        smash: 1.29,
        launch: 20.0,
        spin: Some(8793.0),
        height: 32.0,
    },
    TourRow {
        club_speed: 84.0,
        ball_speed: 104.0,
        smash: 1.24,
        launch: 23.7,
        spin: Some(9316.0),
        height: 32.0,
    },
];

const LPGA: [TourRow; 11] = [
    TourRow {
        club_speed: 96.0,
        ball_speed: 143.0,
        smash: 1.49,
        launch: 12.6,
        spin: Some(2506.0),
        height: 26.0,
    },
    TourRow {
        club_speed: 92.0,
        ball_speed: 135.0,
        smash: 1.47,
        launch: 11.6,
        spin: None,
        height: 25.0,
    },
    TourRow {
        club_speed: 90.0,
        ball_speed: 130.0,
        smash: 1.46,
        launch: 12.3,
        spin: Some(4320.0),
        height: 25.0,
    },
    TourRow {
        club_speed: 87.0,
        ball_speed: 125.0,
        smash: 1.44,
        launch: 13.9,
        spin: Some(4504.0),
        height: 25.0,
    },
    TourRow {
        club_speed: 82.0,
        ball_speed: 118.0,
        smash: 1.43,
        launch: 13.9,
        spin: Some(4608.0),
        height: 25.0,
    },
    TourRow {
        club_speed: 81.0,
        ball_speed: 114.0,
        smash: 1.42,
        launch: 14.6,
        spin: Some(4966.0),
        height: 25.0,
    },
    TourRow {
        club_speed: 80.0,
        ball_speed: 111.0,
        smash: 1.41,
        launch: 16.7,
        spin: Some(5904.0),
        height: 25.0,
    },
    TourRow {
        club_speed: 78.0,
        ball_speed: 106.0,
        smash: 1.38,
        launch: 18.5,
        spin: Some(6630.0),
        height: 26.0,
    },
    TourRow {
        club_speed: 76.0,
        ball_speed: 102.0,
        smash: 1.36,
        launch: 20.8,
        spin: Some(7413.0),
        height: 27.0,
    },
    TourRow {
        club_speed: 74.0,
        ball_speed: 95.0,
        smash: 1.30,
        launch: 23.5,
        spin: Some(7605.0),
        height: 27.0,
    },
    TourRow {
        club_speed: 72.0,
        ball_speed: 88.0,
        smash: 1.25,
        launch: 25.2,
        spin: Some(8465.0),
        height: 27.0,
    },
];

fn rows(club: Club) -> Option<(TourRow, TourRow)> {
    let i = match club {
        Club::Driver => 0,
        Club::Wood3 => 1,
        Club::Wood5 => 2,
        Club::Hybrid => 3,
        Club::Iron3 => 4,
        Club::Iron4 => 5,
        Club::Iron5 => 6,
        Club::Iron6 => 7,
        Club::Iron7 => 8,
        Club::Iron8 => 9,
        Club::Iron9 => 10,
        Club::Pitching => 11,
    };
    let pga = *PGA.get(i)?;
    // The LPGA table has no 3-iron row, so its rows sit one lower from the
    // 4-iron on: match the club, not the PGA index. The 3-iron interpolates
    // from the PGA row alone and the row says so.
    let lpga = match club {
        Club::Driver => LPGA[0],
        Club::Wood3 => LPGA[1],
        Club::Wood5 => LPGA[2],
        Club::Hybrid => LPGA[3],
        Club::Iron3 => pga,
        Club::Iron4 => LPGA[4],
        Club::Iron5 => LPGA[5],
        Club::Iron6 => LPGA[6],
        Club::Iron7 => LPGA[7],
        Club::Iron8 => LPGA[8],
        Club::Iron9 => LPGA[9],
        Club::Pitching => LPGA[10],
    };
    Some((lpga, pga))
}

/// The grid's clamping rule as a value: at most 5% of the span outside an edge
/// is clamped to it, beyond that there is no reference (`None`).
fn within_margin(v: f32, lo: f32, hi: f32) -> Option<f32> {
    let span = (hi - lo).max(f32::EPSILON);
    if v < lo - 0.05 * span || v > hi + 0.05 * span {
        return None;
    }
    Some(v.clamp(lo, hi))
}

/// Bilinear interpolation on a rectangular grid, with the clamping rule: an
/// input at most 5% outside an edge is clamped to it, beyond that there is no
/// reference. Returns `None` when the grid cannot answer.
fn grid_at(xs: &[f32], ys: &[f32], table: &[[f32; 11]; 11], x: f32, y: f32) -> Option<f32> {
    let within = |v: f32, axis: &[f32]| -> Option<f32> {
        // The row axis runs fastest-first, so the two ends are not lo/hi.
        let (a, b) = (*axis.first()?, *axis.last()?);
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        let span = (hi - lo).max(f32::EPSILON);
        if v < lo - 0.05 * span || v > hi + 0.05 * span {
            return None;
        }
        Some(v.clamp(lo, hi))
    };
    let x = within(x, xs)?;
    let y = within(y, ys)?;
    // The rows run top-down (fastest first) and the columns left-right.
    let i = position(xs, x);
    let j = position(ys, y);
    let (i0, i1) = (i.0, i.1);
    let (j0, j1) = (j.0, j.1);
    let fx = i.2;
    let fy = j.2;
    let a = table[i0][j0];
    let b = table[i1][j0];
    let c = table[i0][j1];
    let d = table[i1][j1];
    Some((1.0 - fx) * (1.0 - fy) * a + fx * (1.0 - fy) * b + (1.0 - fx) * fy * c + fx * fy * d)
}

/// Where `v` sits between two neighbours of an axis, ascending or descending:
/// the two indices and the fraction between them.
fn position(axis: &[f32], v: f32) -> (usize, usize, f32) {
    let n = axis.len();
    for k in 0..n.saturating_sub(1) {
        let (a, b) = (axis[k], axis[k + 1]);
        if v <= a.max(b) && v >= a.min(b) {
            let f = ((v - a) / (b - a)).clamp(0.0, 1.0);
            return (k, k + 1, f);
        }
    }
    (0, 1, 0.0)
}

/// Linear interpolation between the LPGA and PGA row of a club by any axis of
/// the tour rows, clamped to the slower row: the two rows are the reference
/// there is, and nothing outside them is invented.
fn interp_by_speed(lpga: &TourRow, pga: &TourRow, field: impl Fn(&TourRow) -> f32, by: f32) -> f32 {
    let (lo, hi) = (lpga.club_speed, pga.club_speed);
    if (hi - lo).abs() < f32::EPSILON {
        return field(pga);
    }
    let f = ((by - lo) / (hi - lo)).clamp(0.0, 1.0);
    (1.0 - f) * field(lpga) + f * field(pga)
}

fn no_reference(label: &'static str, unit: &'static str, reason: &'static str) -> Target {
    Target {
        label,
        unit,
        current: None,
        green: None,
        scale: (0.0, 1.0),
        state: State::NoReference,
        reason,
        one_sided: false,
    }
}

fn banded(
    label: &'static str,
    unit: &'static str,
    current: Option<f32>,
    target: Option<f32>,
    half: f32,
    scale: (f32, f32),
    reason: &'static str,
) -> Target {
    let Some(target) = target else {
        return no_reference(label, unit, reason);
    };
    let Some(current) = current else {
        // A row the unit did not measure still shows the reference band and
        // says why the number is a dash, instead of hiding both.
        return Target {
            label,
            unit,
            current: None,
            green: Some((target - half, target + half)),
            scale,
            state: State::NotMeasured,
            reason: if reason.is_empty() {
                "The unit did not measure this."
            } else {
                reason
            },
            one_sided: false,
        };
    };
    let green = (target - half, target + half);
    let state = if current < green.0 {
        State::Below
    } else if current > green.1 {
        State::Above
    } else {
        State::In
    };
    Target {
        label,
        unit,
        current: Some(current),
        green: Some(green),
        scale,
        state,
        reason,
        one_sided: false,
    }
}

/// The five rows, in the order the window shows them.
pub fn evaluate(inputs: &Inputs) -> [Target; 5] {
    let Some((lpga, pga)) = rows(inputs.club) else {
        let none = |label| no_reference(label, "", "No reference for this club.");
        return [
            none("Spin Loft"),
            none("Ball Speed"),
            none("Launch Angle"),
            none("Spin Rate"),
            none("Height"),
        ];
    };
    // An unmeasured attack stays `None` here; the driver's rule (read as flat
    // and say so) happens where the target is built.
    let attack = inputs.attack;
    let driver = inputs.club == Club::Driver;
    let mut reason_attack = "";

    // Launch angle and spin rate.
    let (launch_target, spin_target) = if driver {
        match inputs.ball_speed {
            Some(ball) => {
                let (a, note) = match attack {
                    Some(a) => (a, ""),
                    None => (0.0, "Attack not measured; read as 0."),
                };
                reason_attack = note;
                (
                    grid_at(&PING_BALL_SPEEDS, &PING_ATTACKS, &PING_LAUNCH, ball, a),
                    grid_at(&PING_BALL_SPEEDS, &PING_ATTACKS, &PING_SPIN, ball, a),
                )
            }
            None => (None, None),
        }
    } else {
        let by = inputs.club_speed.unwrap_or(pga.club_speed);
        (
            Some(interp_by_speed(&lpga, &pga, |r| r.launch, by)),
            // The LPGA 3-wood spin is the flagged typo: it stays out, and the
            // row interpolates from the PGA side alone.
            lpga.spin
                .zip(pga.spin)
                .or_else(|| pga.spin.map(|p| (p, p)))
                .and_then(|(l, p)| interp_spin(&lpga, &pga, l, p, by)),
        )
    };
    let launch_reason = if driver { reason_attack } else { "" };
    // Ball speed: the driver's from the 2010 carry chart by club speed and
    // attack; every other club from the interpolated smash factor times the
    // club speed, whose green starts at -3% of the target.
    let (ball_target, ball_reason, ball_half) = if driver {
        match (inputs.club_speed, attack) {
            (Some(cs), Some(a)) => (grid_at_carry(cs, a), "", 0.03),
            (Some(_), None) => (
                grid_at_carry(inputs.club_speed.unwrap(), 0.0),
                "Attack not measured; read as 0.",
                0.03,
            ),
            _ => (None, "", 0.03),
        }
    } else {
        match inputs.club_speed {
            Some(cs) => {
                let smash = interp_by_speed(&lpga, &pga, |r| r.smash, cs);
                (Some(smash * cs), "", 0.03)
            }
            None => (None, "Club speed not measured; no target.", 0.03),
        }
    };

    // Height between the two tours' averages, four yards either side.
    let height_target = if driver {
        inputs.ball_speed.map(|ball| {
            let f = ((ball - lpga.ball_speed) / (pga.ball_speed - lpga.ball_speed)).clamp(0.0, 1.0);
            (1.0 - f) * lpga.height + f * pga.height
        })
    } else if inputs
        .club_speed
        .is_some_and(|cs| cs < 0.9 * lpga.club_speed)
    {
        None
    } else {
        inputs
            .club_speed
            .map(|cs| interp_by_speed(&lpga, &pga, |r| r.height, cs))
    };
    let height_reason = if !driver
        && inputs
            .club_speed
            .is_some_and(|cs| cs < 0.9 * lpga.club_speed)
    {
        "Reference is for faster swings."
    } else if !driver && inputs.club_speed.is_none() {
        "Club speed not measured; no target."
    } else {
        ""
    };

    // Spin loft: the shot's dynamic loft minus its attack. The driver has a
    // published reference — the 2010 chart's own dynamic loft for the swing,
    // the attack taken off it — and two degrees either side is good; nothing
    // publishes one for the other clubs, so those rows say so instead of
    // inventing one.
    let spin_loft_current = match (inputs.dynamic_loft, attack) {
        (Some(loft), Some(a)) => Some(loft - a),
        (Some(loft), None) => Some(loft),
        _ => None,
    };
    let spin_loft_target = if driver {
        // Clamp the attack with the grid's 5% rule once, so the lookup and the
        // subtraction use the same attack. Subtracting the unclamped attack
        // shifted the target by the chart's loft delta once the attack went past
        // the edge, and the grid used to answer for club speeds it never covered.
        let a = within_margin(attack.unwrap_or(0.0), -5.0, 5.0);
        match (inputs.club_speed, a) {
            (Some(cs), Some(a)) => grid_at_carry_loft(cs, a).map(|loft| loft - a),
            _ => None,
        }
    } else {
        None
    };
    let spin_loft = match (spin_loft_current, spin_loft_target) {
        (Some(current), Some(target)) => {
            let green = (target - 2.0, target + 2.0);
            let state = if current < green.0 {
                State::Below
            } else if current > green.1 {
                State::Above
            } else {
                State::In
            };
            Target {
                label: "Spin Loft",
                unit: "deg",
                current: Some(current),
                green: Some(green),
                scale: (4.0, 24.0),
                state,
                reason: "",
                one_sided: false,
            }
        }
        (None, Some(target)) => Target {
            label: "Spin Loft",
            unit: "deg",
            current: None,
            green: Some((target - 2.0, target + 2.0)),
            scale: (4.0, 24.0),
            state: State::NotMeasured,
            reason: "The unit did not measure this.",
            one_sided: false,
        },
        (current, None) => Target {
            label: "Spin Loft",
            unit: "deg",
            current,
            green: None,
            scale: (4.0, 24.0),
            state: State::NoReference,
            reason: if driver {
                "Club speed not measured; no target."
            } else {
                "No published spin loft for this club."
            },
            one_sided: false,
        },
    };

    let ball_scale = (
        0.6 * ball_target.unwrap_or(100.0),
        1.4 * ball_target.unwrap_or(100.0),
    );
    let scale = |lo: f32, hi: f32| (lo, hi);
    // The tolerances are the app's own choice, not the sources': the driver's
    // chart gives an optimum, so its launch keeps one degree and its spin
    // three hundred rpm; the tour averages are averages, so the other clubs
    // get two degrees and ten percent — a wider band around an average than
    // around an optimum.
    let launch_half = if driver { 1.0 } else { 2.0 };
    let spin_half = if driver {
        300.0
    } else {
        spin_target.map(|t| t * 0.10).unwrap_or(300.0)
    };
    [
        spin_loft,
        // Ball speed is one-sided: three percent under the reference is the
        // bottom of the good band and faster is never a fault, so the band
        // runs to the end of the track and the state is never "High".
        banded_one_sided(
            "Ball Speed",
            "mph",
            inputs.ball_speed,
            ball_target,
            ball_half,
            (ball_scale.0, ball_scale.1),
            ball_reason,
        ),
        banded(
            "Launch Angle",
            "deg",
            inputs.launch_angle,
            launch_target,
            launch_half,
            scale(0.0, 30.0),
            launch_reason,
        ),
        banded(
            "Spin Rate",
            "rpm",
            inputs.spin_rate,
            spin_target,
            spin_half,
            scale(1000.0, 10000.0),
            "",
        ),
        banded(
            "Height",
            "yd",
            inputs.apex,
            height_target,
            4.0,
            scale(10.0, 80.0),
            height_reason,
        ),
    ]
}

/// The 2010 carry chart, bilinear over club speed and attack.
fn grid_at_carry(club_speed: f32, attack: f32) -> Option<f32> {
    let speeds = [75.0, 120.0];
    let attacks = [-5.0, 5.0];
    let _ = (speeds, attacks);
    // The chart's three rows per club speed make a small grid; interpolate on
    // club speed and attack directly from the rows instead.
    let cs = club_speed.clamp(75.0, 120.0);
    let a = attack.clamp(-5.0, 5.0);
    let at = |cs: f32, a: f32| -> Option<f32> {
        CARRY_2010
            .iter()
            .find(|(c, x, _, _)| *c == cs && *x == a)
            .map(|(_, _, b, _)| *b)
    };
    let c0 = (cs / 5.0).floor() * 5.0;
    let c1 = (c0 + 5.0).min(120.0);
    let a0 = (a / 5.0).floor() * 5.0;
    let a1 = (a0 + 5.0).min(5.0);
    let (v00, v01, v10, v11) = (at(c0, a0)?, at(c0, a1)?, at(c1, a0)?, at(c1, a1)?);
    let fc = if (c1 - c0).abs() < f32::EPSILON {
        0.0
    } else {
        (cs - c0) / (c1 - c0)
    };
    let fa = if (a1 - a0).abs() < f32::EPSILON {
        0.0
    } else {
        (a - a0) / (a1 - a0)
    };
    Some(
        (1.0 - fc) * (1.0 - fa) * v00
            + fc * (1.0 - fa) * v10
            + (1.0 - fc) * fa * v01
            + fc * fa * v11,
    )
}

/// The 2010 carry chart's own dynamic loft (its fourth column), bilinear over
/// club speed and attack: the driver's published spin loft reference, before
/// the attack is taken off it.
fn grid_at_carry_loft(club_speed: f32, attack: f32) -> Option<f32> {
    // The same 5% rule the grid uses: at most 5% outside an edge is clamped to
    // it, beyond that there is no reference. Clamping unconditionally used to
    // hand back a reference for club speeds and attacks the chart never covered.
    let cs = within_margin(club_speed, 75.0, 120.0)?;
    let a = within_margin(attack, -5.0, 5.0)?;
    let at = |cs: f32, a: f32| -> Option<f32> {
        CARRY_2010
            .iter()
            .find(|(c, x, _, _)| *c == cs && *x == a)
            .map(|(_, _, _, l)| *l)
    };
    let c0 = (cs / 5.0).floor() * 5.0;
    let c1 = (c0 + 5.0).min(120.0);
    let a0 = (a / 5.0).floor() * 5.0;
    let a1 = (a0 + 5.0).min(5.0);
    let (v00, v01, v10, v11) = (at(c0, a0)?, at(c0, a1)?, at(c1, a0)?, at(c1, a1)?);
    let fc = if (c1 - c0).abs() < f32::EPSILON {
        0.0
    } else {
        (cs - c0) / (c1 - c0)
    };
    let fa = if (a1 - a0).abs() < f32::EPSILON {
        0.0
    } else {
        (a - a0) / (a1 - a0)
    };
    Some(
        (1.0 - fc) * (1.0 - fa) * v00
            + fc * (1.0 - fa) * v10
            + (1.0 - fc) * fa * v01
            + fc * fa * v11,
    )
}

/// One-sided banding for the ball speed row: the good band starts at the
/// reference minus `below_frac` of it and runs to the end of the track, and a
/// ball faster than the reference is never "High" — faster is not a fault.
fn banded_one_sided(
    label: &'static str,
    unit: &'static str,
    current: Option<f32>,
    target: Option<f32>,
    below_frac: f32,
    scale: (f32, f32),
    reason: &'static str,
) -> Target {
    let Some(target) = target else {
        return no_reference(label, unit, reason);
    };
    let lo = target * (1.0 - below_frac);
    let green = (lo, scale.1);
    let Some(current) = current else {
        return Target {
            label,
            unit,
            current: None,
            green: Some(green),
            scale,
            state: State::NotMeasured,
            reason: if reason.is_empty() {
                "The unit did not measure this."
            } else {
                reason
            },
            one_sided: true,
        };
    };
    let state = if current < lo {
        State::Below
    } else {
        State::In
    };
    Target {
        label,
        unit,
        current: Some(current),
        green: Some(green),
        scale,
        state,
        reason,
        one_sided: true,
    }
}

fn interp_spin(lpga: &TourRow, pga: &TourRow, l: f32, p: f32, by: f32) -> Option<f32> {
    let (lo, hi) = (lpga.club_speed, pga.club_speed);
    // A club whose LPGA and PGA rows share one club speed (Iron3 maps both to
    // the same row) has no span to interpolate across: taking the PGA-side spin
    // keeps the reference real instead of dividing by zero into a NaN that read
    // as permanently green. Same guard as `interp_by_speed`.
    if (hi - lo).abs() < f32::EPSILON {
        return Some(p);
    }
    let f = ((by - lo) / (hi - lo)).clamp(0.0, 1.0);
    Some((1.0 - f) * l + f * p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(club: Club) -> Inputs {
        Inputs {
            club,
            ball_speed: None,
            club_speed: None,
            launch_angle: None,
            spin_rate: None,
            attack: None,
            dynamic_loft: None,
            apex: None,
        }
    }

    /// The three cells the extraction cross-checked exactly against the PING
    /// chart at 140 mph ball speed.
    #[test]
    fn ping_cells_match_the_extracted_chart() {
        for (attack, launch, spin) in [
            (-4.0, 10.7, 2950.0),
            (0.0, 13.2, 2600.0),
            (4.0, 15.8, 2300.0),
        ] {
            let l = grid_at(
                &PING_BALL_SPEEDS,
                &PING_ATTACKS,
                &PING_LAUNCH,
                140.0,
                attack,
            )
            .unwrap();
            let s = grid_at(&PING_BALL_SPEEDS, &PING_ATTACKS, &PING_SPIN, 140.0, attack).unwrap();
            assert!((l - launch).abs() < 0.01, "launch at {attack}: {l}");
            assert!((s - spin).abs() < 0.5, "spin at {attack}: {s}");
        }
    }

    /// The bilinear midpoint between two chart rows and two columns.
    #[test]
    fn ping_bilinear_midpoint() {
        let l = grid_at(&PING_BALL_SPEEDS, &PING_ATTACKS, &PING_LAUNCH, 145.0, 1.0).unwrap();
        // The four corners around (145, 1): 140/150 mph at 0/2 deg.
        let expected = (13.2 + 14.5 + 12.4 + 13.7) / 4.0;
        assert!((l - expected).abs() < 0.05, "{l} vs {expected}");
    }

    /// Beyond 5% of an edge there is no reference, never an extrapolation.
    #[test]
    fn far_outside_the_chart_has_no_reference() {
        assert!(grid_at(&PING_BALL_SPEEDS, &PING_ATTACKS, &PING_LAUNCH, 200.0, 0.0).is_none());
        assert!(grid_at(&PING_BALL_SPEEDS, &PING_ATTACKS, &PING_LAUNCH, 184.0, 0.0).is_some());
    }

    /// A driver with club speed and attack takes its ball-speed target from
    /// the 2010 carry chart row (100 mph, 0 deg -> 146 mph).
    #[test]
    fn driver_ball_speed_comes_from_the_carry_chart() {
        let mut shot = inputs(Club::Driver);
        shot.club_speed = Some(100.0);
        shot.attack = Some(0.0);
        shot.ball_speed = Some(146.0);
        shot.launch_angle = Some(13.0);
        let rows = evaluate(&shot);
        let ball = &rows[1];
        assert_eq!(ball.state, State::In);
        let green = ball.green.unwrap();
        assert!((green.0 - 146.0 * 0.97).abs() < 0.1, "{green:?}");
        // Launch comes from the PING chart at 146 mph, 0 deg (~12.7 deg), so
        // a measured 13.0 sits inside its one-degree band.
        let launch = &rows[2];
        assert_eq!(launch.state, State::In);
    }

    /// An unmeasured attack on the driver is read as flat and said so.
    #[test]
    fn driver_unmeasured_attack_is_read_as_zero_and_said() {
        let mut shot = inputs(Club::Driver);
        shot.club_speed = Some(100.0);
        shot.ball_speed = Some(146.0);
        let rows = evaluate(&shot);
        assert_eq!(rows[2].reason, "Attack not measured; read as 0.");
    }

    /// Every other club interpolates the two tours by club speed; the 7-iron
    /// at the PGA row's own speed takes the PGA row's smash (1.34).
    #[test]
    fn other_clubs_interpolate_the_tours_by_club_speed() {
        let mut shot = inputs(Club::Iron7);
        shot.club_speed = Some(92.0);
        // At the PGA row's own club speed the smash is the PGA row's 1.34,
        // so the target is 123.28 and a shot at it is Good.
        shot.ball_speed = Some(123.28);
        let rows = evaluate(&shot);
        let ball = &rows[1];
        assert_eq!(ball.state, State::In);
        let (lo, hi) = ball.green.unwrap();
        // One-sided band: it starts three percent under the reference and
        // runs to the end of the track, so the midpoint is not the target.
        assert!((lo - 123.28 * 0.97).abs() < 0.5, "{lo}");
        assert!(hi > 123.28, "{hi}");
    }

    /// The LPGA 3-wood spin typo stays out: the row interpolates from the PGA
    /// side alone, so a 92 mph swing takes the PGA 3-wood's 3663 rpm.
    #[test]
    fn lpga_3wood_spin_typo_is_skipped() {
        let mut shot = inputs(Club::Wood3);
        shot.club_speed = Some(92.0);
        shot.spin_rate = Some(3663.0);
        let rows = evaluate(&shot);
        assert_eq!(rows[3].state, State::In);
    }

    /// A swing slower than the LPGA row has no height target, and the row
    /// says the reference is for faster swings.
    #[test]
    fn slow_swing_has_no_height_reference() {
        let mut shot = inputs(Club::Iron7);
        shot.club_speed = Some(70.0);
        shot.apex = Some(30.0);
        let rows = evaluate(&shot);
        assert_eq!(rows[4].state, State::NoReference);
        assert_eq!(rows[4].reason, "Reference is for faster swings.");
    }

    /// The putter and the other wedges are not in the tables at all.
    #[test]
    fn clubs_without_rows_have_no_reference() {
        assert!(Club::from_name("Putter").is_none());
        assert!(Club::from_name("SW").is_none());
        assert_eq!(Club::from_name("Pitching Wedge"), Some(Club::Pitching));
        assert_eq!(Club::from_name("3 Wood"), Some(Club::Wood3));
        assert_eq!(Club::from_name("7i"), Some(Club::Iron7));
    }

    /// Every club code the drivers send maps to the table's club, whatever
    /// the case, spacing, hyphens or underscores; anything else is no club.
    #[test]
    fn club_names_map_to_the_tables_club() {
        let cases = [
            ("Driver", Club::Driver),
            ("DRIVER", Club::Driver),
            // The GSPro club code the stored simulator shots carry, and the
            // unit's mapped shorthand: a driver shot must match the table.
            ("DR", Club::Driver),
            ("D", Club::Driver),
            ("dr", Club::Driver),
            ("3 Wood", Club::Wood3),
            ("3W", Club::Wood3),
            ("Fairway_Wood_3", Club::Wood3),
            ("5 Wood", Club::Wood5),
            ("5W", Club::Wood5),
            ("Hybrid", Club::Hybrid),
            ("UH", Club::Hybrid),
            ("3 Iron", Club::Iron3),
            ("4i", Club::Iron4),
            ("5-Iron", Club::Iron5),
            ("6 iron", Club::Iron6),
            ("7I", Club::Iron7),
            ("8i", Club::Iron8),
            ("9 Iron", Club::Iron9),
            ("PW", Club::Pitching),
            ("Pitching", Club::Pitching),
            ("Pitching Wedge", Club::Pitching),
        ];
        for (name, want) in cases {
            assert_eq!(Club::from_name(name), Some(want), "{name}");
        }
        // The wedges and the putter have no row, and neither does junk.
        for name in ["GW", "SW", "LW", "Putter", "", "nonsense"] {
            assert!(Club::from_name(name).is_none(), "{name} must not map");
        }
    }

    /// C2-5: the 3-iron's LPGA row is the PGA row, so its spin interpolation has
    /// no club-speed span. With the club speed unmeasured the old code divided
    /// 0/0 into a NaN target whose comparisons are all false — a permanently
    /// green Spin Rate row. It now returns the PGA-side spin, so the band is real
    /// and the state a real comparison.
    #[test]
    fn an_iron3_spin_target_is_real_without_a_club_speed() {
        let mut inputs = inputs(Club::Iron3);
        inputs.spin_rate = Some(3000.0);
        let rows = evaluate(&inputs);
        let spin = &rows[3];
        assert_eq!(spin.label, "Spin Rate");
        let (lo, hi) = spin.green.expect("the spin reference exists");
        assert!(
            lo.is_finite() && hi.is_finite(),
            "the spin target is NaN: {lo}..{hi}"
        );
        // The 3-iron's reference spin is ~4404 rpm with a ten percent band, so a
        // 3000 rpm shot is below it — not the always-green NaN of the old code.
        assert_eq!(spin.state, State::Below);
    }

    /// C2-8: the carry-loft grid answers only within 5% of the chart's edges.
    /// The old code clamped unconditionally, so it handed back a reference for
    /// club speeds and attacks the 2010 chart never covered.
    #[test]
    fn the_carry_loft_grid_follows_the_five_percent_rule() {
        assert!(grid_at_carry_loft(100.0, 0.0).is_some());
        // Within 5% of the 120 edge: clamped to it, still a reference.
        assert!(grid_at_carry_loft(122.0, 0.0).is_some());
        // More than 5% past an edge: no reference.
        assert!(grid_at_carry_loft(123.0, 0.0).is_none());
        assert!(grid_at_carry_loft(140.0, 0.0).is_none());
        assert!(grid_at_carry_loft(100.0, 10.0).is_none());
        assert!(grid_at_carry_loft(100.0, -10.0).is_none());
    }

    /// C2-8 end to end: the driver's spin loft reference follows the same 5%
    /// rule, and the attack taken off the chart's loft is the clamped one, so a
    /// swing past the edge has no reference instead of a shifted one.
    #[test]
    fn the_driver_spin_loft_needs_a_swings_the_chart_covers() {
        let driver_inputs = |club_speed: f32, attack: f32| {
            let mut inputs = inputs(Club::Driver);
            inputs.club_speed = Some(club_speed);
            inputs.attack = Some(attack);
            inputs.ball_speed = Some(146.0);
            inputs.dynamic_loft = Some(14.3);
            inputs
        };
        // A swing inside the chart has a spin loft reference.
        let normal = evaluate(&driver_inputs(100.0, 0.0));
        assert_ne!(
            normal[0].state,
            State::NoReference,
            "a covered driver swing has a spin loft reference"
        );
        // An attack more than 5% past the edge has none.
        assert_eq!(
            evaluate(&driver_inputs(100.0, 10.0))[0].state,
            State::NoReference
        );
        // A club speed more than 5% past the edge has none.
        assert_eq!(
            evaluate(&driver_inputs(140.0, 0.0))[0].state,
            State::NoReference
        );
    }
}

#[cfg(test)]
mod probe {
    use super::*;
    /// The two shots the design preview draws (driver 95 mph club, 140 mph
    /// ball, attack 0, dynamic loft 14.1; 7 iron 85 mph club): the reference
    /// bands this module computes for them, with the decided semantics — the
    /// ball-speed band one-sided, the driver's chart optimum at ±1° and
    /// ±300 rpm, the tour averages at ±2° and ±10 %.
    #[test]
    fn the_two_design_examples() {
        let driver = Inputs {
            club: Club::Driver,
            ball_speed: Some(140.0),
            club_speed: Some(95.0),
            launch_angle: None,
            spin_rate: None,
            attack: Some(0.0),
            dynamic_loft: Some(14.1),
            apex: None,
        };
        let iron7 = Inputs {
            club: Club::Iron7,
            ball_speed: None,
            club_speed: Some(85.0),
            launch_angle: None,
            spin_rate: None,
            attack: None,
            dynamic_loft: None,
            apex: None,
        };
        let rows = evaluate(&driver);
        assert_eq!(rows[0].green, Some((13.0, 17.0)), "driver spin loft");
        assert_eq!(rows[0].current, Some(14.1));
        assert_eq!(rows[0].state, State::In);
        // The chart's ball speed for 95/0 is 138; one-sided: three percent
        // under is the bottom of the band, and the band runs to the track end.
        assert_eq!(rows[1].green, Some((133.86, 193.2)), "driver ball speed");
        assert_eq!(rows[1].state, State::In);
        assert_eq!(rows[2].green, Some((12.2, 14.2)), "driver launch");
        assert_eq!(rows[3].green, Some((2300.0, 2900.0)), "driver spin");
        assert_eq!(rows[4].green, Some((22.0, 30.0)), "driver height");
        let rows = evaluate(&iron7);
        assert_eq!(rows[0].state, State::NoReference, "7 iron spin loft");
        assert_eq!(rows[0].reason, "No published spin loft for this club.");
        let approx = |t: crate::shot_optimizer::Target, lo: f32, hi: f32| {
            let (g_lo, g_hi) = t.green.expect("a band");
            assert!(
                (g_lo - lo).abs() < 0.01 && (g_hi - hi).abs() < 0.01,
                "{}: {g_lo}..{g_hi}",
                t.label
            );
        };
        approx(rows[1], 112.132, 161.84);
        // The tour averages are averages: two degrees and ten percent.
        approx(rows[2], 15.3, 19.3);
        approx(rows[3], 6189.3, 7564.7);
        approx(rows[4], 26.0, 34.0);
    }

    /// A ball faster than the reference is never "High": faster is not a
    /// fault, so the one-sided band stays Good all the way up.
    #[test]
    fn faster_than_the_reference_is_still_good() {
        let mut inputs = Inputs {
            club: Club::Driver,
            ball_speed: Some(160.0),
            club_speed: Some(95.0),
            launch_angle: Some(13.0),
            spin_rate: Some(2600.0),
            attack: Some(0.0),
            dynamic_loft: Some(14.1),
            apex: Some(26.0),
        };
        let rows = evaluate(&inputs);
        assert_eq!(rows[1].state, State::In, "160 mph on 95 club speed");
        inputs.ball_speed = Some(130.0);
        let rows = evaluate(&inputs);
        assert_eq!(rows[1].state, State::Below, "130 is under 133.86");
    }
}
