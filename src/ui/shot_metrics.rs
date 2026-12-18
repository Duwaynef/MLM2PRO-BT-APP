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

/// One measured value of a shot, ready to draw as a tile.
pub struct ShotMetric {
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

/// Every measured value of the shot, in display order. A value the unit did
/// not measure gets no tile: `None` stays absent, and 0 speeds and spin
/// rates are not measurements. The spin axis and the launch angles appear
/// only with the spin resp. ball measurement they belong to, so a 0.0 axis
/// of a shot without spin data is not shown as a measurement.
pub fn tiles(shot: &ShotRecord) -> Vec<ShotMetric> {
    let mut tiles = Vec::with_capacity(20);
    if shot.ball_speed > 0.0 {
        tiles.push(ShotMetric {
            label: "Ball Speed",
            value: format!("{:.1}", shot.ball_speed),
            unit: "mph",
            hover: None,
        });
    }
    if shot.club_speed > 0.0 {
        tiles.push(ShotMetric {
            label: "Club Speed",
            value: format!("{:.1}", shot.club_speed),
            unit: "mph",
            hover: None,
        });
        tiles.push(ShotMetric {
            label: "Smash",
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
            label: "Carry (LM)",
            value: format!("{carry:.0}"),
            unit: "yd",
            hover: Some(CARRY_HOVER),
        });
    }
    if let Some(total) = shot.total {
        tiles.push(ShotMetric {
            label: "Total (LM)",
            value: format!("{total:.0}"),
            unit: "yd",
            hover: Some(TOTAL_HOVER),
        });
    }
    if let Some(side) = shot.side_carry {
        tiles.push(ShotMetric {
            label: "Side Carry (LM)",
            value: format!("{side:.0}"),
            unit: "yd",
            hover: Some(SIDE_CARRY_HOVER),
        });
    }
    if let Some(apex) = shot.apex {
        tiles.push(ShotMetric {
            label: "Apex (LM)",
            value: format!("{apex:.0}"),
            unit: "yd",
            hover: Some(APEX_HOVER),
        });
    }
    if shot.spin_rate > 0.0 {
        tiles.push(ShotMetric {
            label: "Spin Rate",
            value: format!("{:.0}", shot.spin_rate),
            unit: "rpm",
            hover: None,
        });
        tiles.push(ShotMetric {
            label: "Spin Axis",
            value: format!("{:.1}", shot.spin_axis),
            unit: "°",
            hover: None,
        });
    }
    if shot.ball_speed > 0.0 {
        tiles.push(ShotMetric {
            label: "Launch H",
            value: format!("{:.1}", shot.hla),
            unit: "°",
            hover: None,
        });
        tiles.push(ShotMetric {
            label: "Launch V",
            value: format!("{:.1}", shot.vla),
            unit: "°",
            hover: None,
        });
    }
    if shot.spin_rate > 0.0 {
        tiles.push(ShotMetric {
            label: "Back Spin",
            value: format!("{:.0}", shot.back_spin),
            unit: "rpm",
            hover: None,
        });
        tiles.push(ShotMetric {
            label: "Side Spin",
            value: format!("{:.0}", shot.side_spin),
            unit: "rpm",
            hover: None,
        });
    }
    if let Some(angle) = shot.descent_angle {
        tiles.push(ShotMetric {
            label: "Descent Angle",
            value: format!("{angle:.1}"),
            unit: "°",
            hover: Some(DESCENT_HOVER),
        });
    }
    if let Some(angle) = shot.attack_angle {
        tiles.push(ShotMetric {
            label: "Attack",
            value: format!("{angle:.1}"),
            unit: "°",
            hover: None,
        });
    }
    if let Some(angle) = shot.club_path {
        tiles.push(ShotMetric {
            label: "Club Path",
            value: format!("{angle:.1}"),
            unit: "°",
            hover: None,
        });
    }
    if let Some(angle) = shot.face_angle {
        tiles.push(ShotMetric {
            label: "Face Angle",
            value: format!("{angle:.1}"),
            unit: "°",
            hover: Some(FACE_HOVER),
        });
    }
    if let Some(loft) = shot.dynamic_loft {
        tiles.push(ShotMetric {
            label: "Dynamic Loft",
            value: format!("{loft:.1}"),
            unit: "°",
            hover: Some(LOFT_HOVER),
        });
    }
    // Impact position: a measured 0 (dead centre) is a measurement, so the
    // check is `Some`, not "non-zero".
    if let Some(position) = shot.impact_horizontal {
        tiles.push(ShotMetric {
            label: "Impact H",
            value: format!("{position:.2}"),
            unit: "in",
            hover: Some(IMPACT_HOVER),
        });
    }
    if let Some(position) = shot.impact_vertical {
        tiles.push(ShotMetric {
            label: "Impact V",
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
}
