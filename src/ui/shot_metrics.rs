//! The measured values of one shot, labelled the same way everywhere they
//! are shown: the Home "Last Shot" tiles, the replay player's metrics row
//! and the Last Shot window all use this list, so a value never reads
//! differently in one place than in another.
//!
//! Only measured values get a tile: `None` stays absent and never becomes
//! 0.0, and a 0 speed or spin rate is the unit not having measured it. The
//! launch monitor's own distances carry "(LM)" and say on hover that the
//! unit's values are not confirmed on hardware.

use crate::measurement::ShotRecord;

/// The stable identity of a measured value: the settings list, the cards of
/// the Last Shot window and `tiles()` all speak in these, so a pick keeps
/// its meaning whatever the labels are formatted as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum MetricId {
    BallSpeed,
    ClubSpeed,
    Smash,
    Carry,
    Total,
    SideCarry,
    Apex,
    Descent,
    SpinRate,
    SpinAxis,
    BackSpin,
    SideSpin,
    LaunchH,
    LaunchV,
    Attack,
    ClubPath,
    FaceAngle,
    DynamicLoft,
    ImpactH,
    ImpactV,
}

/// The group a value belongs to; the card carries its colour as a thin
/// accent, and the label always names the value, so the colour is never the
/// only cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum MetricGroup {
    Ball,
    Club,
    Flight,
}

impl MetricId {
    /// Every value there is, in the order the panel lists them.
    pub const ALL: &'static [MetricId] = &[
        MetricId::BallSpeed,
        MetricId::ClubSpeed,
        MetricId::Smash,
        MetricId::Attack,
        MetricId::ClubPath,
        MetricId::FaceAngle,
        MetricId::DynamicLoft,
        MetricId::ImpactH,
        MetricId::ImpactV,
        MetricId::LaunchH,
        MetricId::LaunchV,
        MetricId::SpinRate,
        MetricId::SpinAxis,
        MetricId::BackSpin,
        MetricId::SideSpin,
        MetricId::Carry,
        MetricId::Total,
        MetricId::SideCarry,
        MetricId::Apex,
        MetricId::Descent,
    ];

    pub fn group(self) -> MetricGroup {
        use MetricGroup::*;
        match self {
            MetricId::BallSpeed
            | MetricId::LaunchH
            | MetricId::LaunchV
            | MetricId::SpinRate
            | MetricId::SpinAxis
            | MetricId::BackSpin
            | MetricId::SideSpin => Ball,
            MetricId::ClubSpeed
            | MetricId::Smash
            | MetricId::Attack
            | MetricId::ClubPath
            | MetricId::FaceAngle
            | MetricId::DynamicLoft
            | MetricId::ImpactH
            | MetricId::ImpactV => Club,
            MetricId::Carry | MetricId::Total | MetricId::SideCarry | MetricId::Apex
            | MetricId::Descent => Flight,
        }
    }

    /// True for the values whose sign says left or right in this app: the
    /// top view draws Launch H, Club Path and Face Angle positive to the
    /// right, and the spin view draws a positive spin axis tilted right.
    /// Side Spin reads the same way on proof: both connectors compute it as
    /// `spin rate x sin(spin axis)` (`measurement::calculate_side_spin`), so
    /// its sign always follows the axis's — right tilt, positive side spin.
    /// Side Carry keeps its sign: the unit's own value, its direction
    /// documented nowhere and no capture to check it against.
    pub fn left_right(self) -> bool {
        // The values whose sign the sources prove: the launch direction and
        // the spin's own axis read right-positive (the Square unit's wire
        // counts the two spin values left-positive and the app flips them
        // for the simulators; the legacy app passed the MLM2PRO's own
        // values through to the simulators unchanged). Club path and face
        // angle have no sign source anywhere local, so they keep their sign
        // and no letter.
        matches!(
            self,
            MetricId::LaunchH | MetricId::SpinAxis | MetricId::SideSpin
        )
    }
}

/// One measured value of a shot, ready to draw as a tile.
#[derive(Clone)]
pub struct ShotMetric {
    /// Which measured value this is; the settings and the window pick by it.
    /// `None` for the rows that are not measurements (the replay player's
    /// Result and Club), which no pick can name.
    pub id: Option<MetricId>,
    /// What the value is, e.g. "Carry (LM)".
    pub label: &'static str,
    /// The value, already formatted.
    pub value: String,
    /// The unit, e.g. "mph" or "°"; empty when the value carries none.
    pub unit: &'static str,
    /// What the value is and where it came from; set when it needs
    /// explaining, e.g. the launch monitor's own unconfirmed distances.
    pub hover: Option<&'static str>,
}

/// The distances are the launch monitor's own: the metric sources report
/// metres and the 3rd-party BLE payload reports a unitless raw value. The
/// yard values are not confirmed on hardware — the hover says so.
const CARRY_HOVER: &str = "The launch monitor's own carry distance, in yards. Its distance values are not confirmed on hardware.";
const TOTAL_HOVER: &str = "The launch monitor's own total distance — carry plus roll, in yards. Its distance values are not confirmed on hardware.";
const SIDE_CARRY_HOVER: &str = "The launch monitor's own side carry, in yards. Its distance values are not confirmed on hardware.";
const APEX_HOVER: &str = "The launch monitor's own apex height, in yards. Its distance values are not confirmed on hardware.";
const DESCENT_HOVER: &str = "The descent angle of the flight, as measured by the launch monitor.";
const FACE_HOVER: &str = "The club face angle to the target line at impact, as measured by the launch monitor.";
const LOFT_HOVER: &str = "The club's dynamic loft at impact, as measured by the launch monitor.";
const IMPACT_HOVER: &str = "Impact position on the face, in inches; 0 is dead centre. The unit reports millimetres; not confirmed on hardware.";
const SMASH_HOVER: &str = "Ball speed divided by club speed.";

pub fn label_of(id: MetricId) -> &'static str {
    match id {
        MetricId::BallSpeed => "Ball Speed",
        MetricId::ClubSpeed => "Club Speed",
        MetricId::Smash => "Smash",
        MetricId::Carry => "Carry (LM)",
        MetricId::Total => "Total (LM)",
        MetricId::SideCarry => "Side Carry (LM)",
        MetricId::Apex => "Apex (LM)",
        MetricId::Descent => "Descent Angle",
        MetricId::SpinRate => "Spin Rate",
        MetricId::SpinAxis => "Spin Axis",
        MetricId::BackSpin => "Back Spin",
        MetricId::SideSpin => "Side Spin",
        MetricId::LaunchH => "Launch H",
        MetricId::LaunchV => "Launch V",
        MetricId::Attack => "Attack",
        MetricId::ClubPath => "Club Path",
        MetricId::FaceAngle => "Face Angle",
        MetricId::DynamicLoft => "Dynamic Loft",
        MetricId::ImpactH => "Impact H",
        MetricId::ImpactV => "Impact V",
    }
}


/// The order the Home Last Shot panel shows its tiles in today: the order
/// [`tiles`] returns, which the panel's default list reproduces.
pub const TILE_ORDER: [MetricId; 20] = [
    MetricId::BallSpeed,
    MetricId::ClubSpeed,
    MetricId::Smash,
    MetricId::Carry,
    MetricId::Total,
    MetricId::SideCarry,
    MetricId::Apex,
    MetricId::SpinRate,
    MetricId::SpinAxis,
    MetricId::LaunchH,
    MetricId::LaunchV,
    MetricId::BackSpin,
    MetricId::SideSpin,
    MetricId::Descent,
    MetricId::Attack,
    MetricId::ClubPath,
    MetricId::FaceAngle,
    MetricId::DynamicLoft,
    MetricId::ImpactH,
    MetricId::ImpactV,
];

/// The order the Shot Data table shows its metric columns in today, and the
/// header each one carries there — the table's names, not the tiles'.
pub const TABLE_ORDER: [MetricId; 20] = [
    MetricId::Smash,
    MetricId::ClubSpeed,
    MetricId::BallSpeed,
    MetricId::SpinAxis,
    MetricId::SpinRate,
    MetricId::LaunchH,
    MetricId::LaunchV,
    MetricId::BackSpin,
    MetricId::SideSpin,
    MetricId::Attack,
    MetricId::ClubPath,
    MetricId::Carry,
    MetricId::Total,
    MetricId::SideCarry,
    MetricId::Apex,
    MetricId::Descent,
    MetricId::FaceAngle,
    MetricId::DynamicLoft,
    MetricId::ImpactH,
    MetricId::ImpactV,
];

/// The columns the Shot Data table shows on new settings: the nine most
/// used metrics, in the table's order. The rest stay one click away in the
/// table's Customize popup — a default, never a limit.
pub const TABLE_DEFAULT: [MetricId; 9] = [
    MetricId::Smash,
    MetricId::ClubSpeed,
    MetricId::BallSpeed,
    MetricId::SpinAxis,
    MetricId::SpinRate,
    MetricId::LaunchH,
    MetricId::LaunchV,
    MetricId::Carry,
    MetricId::Total,
];

/// The header the Shot Data table gives a value.
pub fn table_name(id: MetricId) -> &'static str {
    match id {
        MetricId::BallSpeed => "Ball Speed",
        MetricId::ClubSpeed => "Club Speed",
        MetricId::Smash => "Smash",
        MetricId::Carry => "Carry",
        MetricId::Total => "Total",
        MetricId::SideCarry => "Side Carry",
        MetricId::Apex => "Apex",
        MetricId::Descent => "Descent",
        MetricId::SpinRate => "Spin Rate",
        MetricId::SpinAxis => "Spin Axis",
        MetricId::BackSpin => "Back Spin",
        MetricId::SideSpin => "Side Spin",
        MetricId::LaunchH => "HLaunch",
        MetricId::LaunchV => "VLaunch",
        MetricId::Attack => "Attack",
        MetricId::ClubPath => "Path",
        MetricId::FaceAngle => "Face",
        MetricId::DynamicLoft => "Loft",
        MetricId::ImpactH => "Impact H",
        MetricId::ImpactV => "Impact V",
    }
}

/// The shot's own number for one measured value, as the Shot Data table
/// reads it: `None` is "not measured" — the value stays absent and never
/// becomes 0. The values the unit always reports (the speeds, the spin and
/// the launch angles) are there even when the unit measured nothing: the
/// table shows their 0, so a filter reads their 0 too.
pub fn value(id: MetricId, shot: &ShotRecord) -> Option<f64> {
    let measured = |v: f64| Some(v);
    match id {
        MetricId::BallSpeed => measured(shot.ball_speed),
        MetricId::ClubSpeed => measured(shot.club_speed),
        MetricId::Smash => measured(shot.smash_factor),
        MetricId::SpinAxis => measured(shot.spin_axis),
        MetricId::SpinRate => measured(shot.spin_rate),
        MetricId::LaunchH => measured(shot.hla),
        MetricId::LaunchV => measured(shot.vla),
        MetricId::BackSpin => measured(shot.back_spin),
        MetricId::SideSpin => measured(shot.side_spin),
        MetricId::Attack => shot.attack_angle,
        MetricId::ClubPath => shot.club_path,
        MetricId::Carry => shot.carry,
        MetricId::Total => shot.total,
        MetricId::SideCarry => shot.side_carry,
        MetricId::Apex => shot.apex,
        MetricId::Descent => shot.descent_angle,
        MetricId::FaceAngle => shot.face_angle,
        MetricId::DynamicLoft => shot.dynamic_loft,
        MetricId::ImpactH => shot.impact_horizontal,
        MetricId::ImpactV => shot.impact_vertical,
    }
}

/// One label per shot of a shown list, newest first: the shot's own number,
/// and the shot's created time appended when any shot of the list shares a
/// number with another — the unit's numbering restarts per session, so
/// numbers collide across sessions and sources. When no number collides, all
/// labels stay bare `#N`; when any number collides, every label carries its
/// created time (to the minute first, then seconds, then index on a
/// remaining collision). Every layout's shot ticker labels its rows from
/// this function; the Shot Data table uses [`table_labels`], which shows the
/// number alone while the date setting is off.
pub fn list_labels(numbers: &[(i32, Option<i64>)]) -> Vec<String> {
    use std::collections::{HashMap, HashSet};
    let mut counts: HashMap<i32, usize> = HashMap::new();
    for (number, _) in numbers {
        *counts.entry(*number).or_insert(0) += 1;
    }
    let any_collision = counts.values().any(|&count| count >= 2);
    let mut used: HashSet<String> = HashSet::new();
    numbers
        .iter()
        .enumerate()
        .map(|(index, (number, created))| {
            if !any_collision {
                return format!("#{number}");
            }
            let at = created.and_then(|at| chrono::DateTime::from_timestamp(at, 0));
            // The created time tells the shots apart; to the minute first, and
            // to the second when two of them were made in the same minute, so
            // the labels of a list never repeat.
            let mut label = match at {
                Some(at) => format!("#{number} · {}", at.format("%b %d %H:%M")),
                None => format!("#{number} · {}", index + 1),
            };
            if used.contains(&label) {
                if let Some(at) = at {
                    label = format!("#{number} · {}", at.format("%b %d %H:%M:%S"));
                }
            }
            if used.contains(&label) {
                label = format!("#{number} · {}", index + 1);
            }
            used.insert(label.clone());
            label
        })
        .collect()
}

/// The Shot Data table's shot labels. With the date setting off (the
/// default) a label is the bare `#N` — the number alone, the space saving
/// the table asks for. With it on, every label carries its created date,
/// falling back to seconds and then to the list index so no two rows of a
/// list look identical.
pub fn table_labels(numbers: &[(i32, Option<i64>)], show_date: bool) -> Vec<String> {
    if !show_date {
        return numbers
            .iter()
            .map(|(number, _)| format!("#{number}"))
            .collect();
    }
    use std::collections::HashSet;
    let mut used: HashSet<String> = HashSet::new();
    numbers
        .iter()
        .enumerate()
        .map(|(index, (number, created))| {
            let at = created.and_then(|at| chrono::DateTime::from_timestamp(at, 0));
            let mut label = match at {
                Some(at) => format!("#{number} · {}", at.format("%b %d %H:%M")),
                None => format!("#{number} · {}", index + 1),
            };
            if used.contains(&label) {
                if let Some(at) = at {
                    label = format!("#{number} · {}", at.format("%b %d %H:%M:%S"));
                }
            }
            if used.contains(&label) {
                label = format!("#{number} · {}", index + 1);
            }
            used.insert(label.clone());
            label
        })
        .collect()
}

/// Every measured value of the shot, in display order. A value the unit did
/// not measure gets no tile: `None` stays absent, and 0 speeds and spin
/// rates are not measurements. The spin axis and the launch angles appear
/// only with the spin resp. ball measurement they belong to, so a 0.0 axis
/// of a shot without spin data is not shown as a measurement.
pub fn tiles(shot: &ShotRecord) -> Vec<ShotMetric> {
    let mut tiles = Vec::with_capacity(20);
    if shot.ball_speed > 0.0 {
        tiles.push(ShotMetric {
            id: Some(MetricId::BallSpeed),
            label: label_of(MetricId::BallSpeed),
            value: format!("{:.1}", shot.ball_speed),
            unit: "mph",
            hover: None,
        });
    }
    if shot.club_speed > 0.0 {
        tiles.push(ShotMetric {
            id: Some(MetricId::ClubSpeed),
            label: label_of(MetricId::ClubSpeed),
            value: format!("{:.1}", shot.club_speed),
            unit: "mph",
            hover: None,
        });
        tiles.push(ShotMetric {
            id: Some(MetricId::Smash),
            label: label_of(MetricId::Smash),
            value: format!("{:.2}", shot.smash_factor),
            unit: "",
            hover: Some(SMASH_HOVER),
        });
    }
    // The launch monitor's own values: stored as the unit measures them
    // (yards here, see `measurement::M_TO_YD`); never converted for the
    // simulator, so they carry "(LM)".
    if let Some(carry) = shot.carry {
        tiles.push(ShotMetric {
            id: Some(MetricId::Carry),
            label: label_of(MetricId::Carry),
            value: format!("{carry:.0}"),
            unit: "yd",
            hover: Some(CARRY_HOVER),
        });
    }
    if let Some(total) = shot.total {
        tiles.push(ShotMetric {
            id: Some(MetricId::Total),
            label: label_of(MetricId::Total),
            value: format!("{total:.0}"),
            unit: "yd",
            hover: Some(TOTAL_HOVER),
        });
    }
    if let Some(side) = shot.side_carry {
        tiles.push(ShotMetric {
            id: Some(MetricId::SideCarry),
            label: label_of(MetricId::SideCarry),
            value: format!("{side:.0}"),
            unit: "yd",
            hover: Some(SIDE_CARRY_HOVER),
        });
    }
    if let Some(apex) = shot.apex {
        tiles.push(ShotMetric {
            id: Some(MetricId::Apex),
            label: label_of(MetricId::Apex),
            value: format!("{apex:.0}"),
            unit: "yd",
            hover: Some(APEX_HOVER),
        });
    }
    if shot.spin_rate > 0.0 {
        tiles.push(ShotMetric {
            id: Some(MetricId::SpinRate),
            label: label_of(MetricId::SpinRate),
            value: format!("{:.0}", shot.spin_rate),
            unit: "rpm",
            hover: None,
        });
        tiles.push(ShotMetric {
            id: Some(MetricId::SpinAxis),
            label: label_of(MetricId::SpinAxis),
            value: format!("{:.1}", shot.spin_axis),
            unit: "°",
            hover: None,
        });
    }
    if shot.ball_speed > 0.0 {
        tiles.push(ShotMetric {
            id: Some(MetricId::LaunchH),
            label: label_of(MetricId::LaunchH),
            value: format!("{:.1}", shot.hla),
            unit: "°",
            hover: None,
        });
        tiles.push(ShotMetric {
            id: Some(MetricId::LaunchV),
            label: label_of(MetricId::LaunchV),
            value: format!("{:.1}", shot.vla),
            unit: "°",
            hover: None,
        });
    }
    if shot.spin_rate > 0.0 {
        tiles.push(ShotMetric {
            id: Some(MetricId::BackSpin),
            label: label_of(MetricId::BackSpin),
            value: format!("{:.0}", shot.back_spin),
            unit: "rpm",
            hover: None,
        });
        tiles.push(ShotMetric {
            id: Some(MetricId::SideSpin),
            label: label_of(MetricId::SideSpin),
            value: format!("{:.0}", shot.side_spin),
            unit: "rpm",
            hover: None,
        });
    }
    if let Some(angle) = shot.descent_angle {
        tiles.push(ShotMetric {
            id: Some(MetricId::Descent),
            label: label_of(MetricId::Descent),
            value: format!("{angle:.1}"),
            unit: "°",
            hover: Some(DESCENT_HOVER),
        });
    }
    if let Some(angle) = shot.attack_angle {
        tiles.push(ShotMetric {
            id: Some(MetricId::Attack),
            label: label_of(MetricId::Attack),
            value: format!("{angle:.1}"),
            unit: "°",
            hover: None,
        });
    }
    if let Some(angle) = shot.club_path {
        tiles.push(ShotMetric {
            id: Some(MetricId::ClubPath),
            label: label_of(MetricId::ClubPath),
            value: format!("{angle:.1}"),
            unit: "°",
            hover: None,
        });
    }
    if let Some(angle) = shot.face_angle {
        tiles.push(ShotMetric {
            id: Some(MetricId::FaceAngle),
            label: label_of(MetricId::FaceAngle),
            value: format!("{angle:.1}"),
            unit: "°",
            hover: Some(FACE_HOVER),
        });
    }
    if let Some(loft) = shot.dynamic_loft {
        tiles.push(ShotMetric {
            id: Some(MetricId::DynamicLoft),
            label: label_of(MetricId::DynamicLoft),
            value: format!("{loft:.1}"),
            unit: "°",
            hover: Some(LOFT_HOVER),
        });
    }
    // Impact position: a measured 0 (dead centre) is a measurement, so the
    // check is `Some`, not "non-zero".
    if let Some(position) = shot.impact_horizontal {
        tiles.push(ShotMetric {
            id: Some(MetricId::ImpactH),
            label: label_of(MetricId::ImpactH),
            value: format!("{position:.2}"),
            unit: "in",
            hover: Some(IMPACT_HOVER),
        });
    }
    if let Some(position) = shot.impact_vertical {
        tiles.push(ShotMetric {
            id: Some(MetricId::ImpactV),
            label: label_of(MetricId::ImpactV),
            value: format!("{position:.2}"),
            unit: "in",
            hover: Some(IMPACT_HOVER),
        });
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_shot() -> ShotRecord {
        ShotRecord {
            shot_number: 1,
            result: "Good".into(),
            club: "7I".into(),
            ball_speed: 148.5,
            club_speed: 110.0,
            smash_factor: 1.35,
            spin_rate: 2700.0,
            spin_axis: -3.5,
            hla: 1.2,
            vla: 14.5,
            back_spin: 2695.0,
            side_spin: -165.0,
            attack_angle: Some(-3.1),
            club_path: Some(1.4),
            carry: Some(240.6),
            total: Some(255.2),
            side_carry: Some(4.1),
            apex: Some(88.4),
            descent_angle: Some(41.2),
            face_angle: Some(-0.8),
            dynamic_loft: Some(24.7),
            impact_horizontal: Some(0.25),
            impact_vertical: Some(-0.5),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        }
    }

    /// Every measured value gets a tile, labelled and explained the same
    /// way everywhere.
    #[test]
    fn every_measured_value_gets_a_tile() {
        let tiles = tiles(&full_shot());
        let labels: Vec<&str> = tiles.iter().map(|tile| tile.label).collect();
        for expected in [
            "Ball Speed",
            "Club Speed",
            "Smash",
            "Carry (LM)",
            "Total (LM)",
            "Side Carry (LM)",
            "Apex (LM)",
            "Spin Rate",
            "Spin Axis",
            "Launch H",
            "Launch V",
            "Back Spin",
            "Side Spin",
            "Descent Angle",
            "Attack",
            "Club Path",
            "Face Angle",
            "Dynamic Loft",
            "Impact H",
            "Impact V",
        ] {
            assert!(labels.contains(&expected), "missing {expected}: {labels:?}");
        }
        // The launch monitor's own distances say so on the label, and their
        // hover explains the unconfirmed units.
        for tile in tiles.iter().filter(|tile| tile.label.ends_with("(LM)")) {
            assert!(tile.hover.is_some(), "{} has no hover", tile.label);
        }
        let carry = tiles.iter().find(|tile| tile.label == "Carry (LM)").unwrap();
        assert_eq!(carry.value, "241");
        assert_eq!(carry.unit, "yd");
    }

    /// A value that was not measured gets no tile: `None` stays absent, and
    /// 0 speeds and spin rates are not measurements.
    #[test]
    fn absent_values_get_no_tile() {
        // A fail shot: nothing measured, 0 everywhere.
        let failed = ShotRecord {
            result: "Fail".into(),
            ..Default::default()
        };
        assert!(tiles(&failed).is_empty());

        // A 0 spin axis with spin measured is a measurement (dead straight);
        // without a spin rate it is not.
        let mut straight = full_shot();
        straight.spin_axis = 0.0;
        assert!(tiles(&straight)
            .iter()
            .any(|tile| tile.label == "Spin Axis"));
        straight.spin_rate = 0.0;
        assert!(!tiles(&straight)
            .iter()
            .any(|tile| tile.label == "Spin Axis"));

        // Club speed arriving late: no Smash tile until it does.
        let mut early = full_shot();
        early.club_speed = 0.0;
        early.smash_factor = 0.0;
        let labels: Vec<&str> = tiles(&early).iter().map(|tile| tile.label).collect();
        assert!(!labels.contains(&"Club Speed") && !labels.contains(&"Smash"));
        assert!(labels.contains(&"Ball Speed"));
    }

    /// Dead centre is a measured 0, not absent: the impact tiles stay.
    #[test]
    fn dead_centre_impact_keeps_its_tiles() {
        let mut centred = full_shot();
        centred.impact_horizontal = Some(0.0);
        centred.impact_vertical = Some(0.0);
        let tiles = tiles(&centred);
        let horizontal = tiles.iter().find(|tile| tile.label == "Impact H").unwrap();
        assert_eq!(horizontal.value, "0.00");
        assert_eq!(horizontal.unit, "in");
    }

    /// Every metric has a stable id and every id can be shown: the tiles of
    /// a full shot carry exactly the ids the settings list speaks in, and
    /// the list is the one the picker and the cards use.
    #[test]
    fn every_metric_has_an_id_and_can_be_shown() {
        use super::MetricId;
        let tiles = tiles(&full_shot());
        let ids: Vec<Option<MetricId>> = tiles.iter().map(|tile| tile.id).collect();
        for id in MetricId::ALL {
            assert!(
                ids.contains(&Some(*id)),
                "{id:?} has no tile in a full shot"
            );
        }
        // No tile without an id: the non-measurement rows (Result, Club)
        // live in the replay player, not in this list.
        assert!(ids.iter().all(|id| id.is_some()));
        assert_eq!(MetricId::ALL.len(), 20);
    }

    /// The table's labels: the number alone while the date setting is off —
    /// however many shots share a unit number — and the created date on
    /// every label when it is on, never repeating within a list.
    #[test]
    fn table_labels_stay_the_number_alone_until_the_date_is_asked_for() {
        let numbers = [
            (3, Some(1_700_000_010)),
            (3, Some(1_700_000_020)),
            (3, Some(1_700_000_025)),
        ];
        assert_eq!(
            table_labels(&numbers, false),
            vec!["#3", "#3", "#3"],
            "the number alone, however many share it"
        );
        let dated = table_labels(&numbers, true);
        assert_eq!(
            dated.iter().collect::<std::collections::HashSet<_>>().len(),
            3,
            "the dated labels repeat: {dated:?}"
        );
        assert!(
            dated.iter().all(|l| l.starts_with("#3 · ")),
            "{dated:?}"
        );
        // A missing created time falls back to the list index.
        assert_eq!(table_labels(&[(5, None)], true), vec!["#5 · 1"]);
    }
}
