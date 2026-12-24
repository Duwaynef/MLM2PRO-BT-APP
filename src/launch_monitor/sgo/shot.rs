//! From the unit's shot numbers to the OpenConnect message.

use super::protocol::{BallMetrics, ClubMetrics, SpinMode};
use crate::measurement::{round1, round2};
use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage, Provenance, ShotProvenance};

const MPS_TO_MPH: f64 = 2.236_936_292_1;

/// Make all directions relative to the target, which is `target_angle` degrees
/// to the right of where the unit points. Angles between ball and club, and
/// with them the spin, stay as they are.
pub fn aim(ball: &mut BallMetrics, club: &mut ClubMetrics, target_angle: f64) {
    for angle in [&mut ball.direction, &mut club.path, &mut club.face_angle] {
        *angle = angle.map(|angle| angle - target_angle);
    }
}

/// Correct one club reading's angles to the target, as [`aim`] does for a
/// shot: club data that arrives after the shot gets the same correction.
pub fn aim_club(club: &mut ClubMetrics, target_angle: f64) {
    for angle in [&mut club.path, &mut club.face_angle] {
        *angle = angle.map(|angle| angle - target_angle);
    }
}

/// The club reading as OpenConnect club data, or `None` when nothing of it
/// was measured.
pub fn club_data_of(club: &ClubMetrics) -> Option<ClubData> {
    club_data(club)
}

fn mph(speed: f64) -> f64 {
    round1(speed * MPS_TO_MPH)
}

/// `None` unless the ball speed was measured.
///
/// The unit counts spin axis and side spin positive to the left. Simulators
/// expect positive to the right, like the launch direction.
pub fn ball_data(ball: &BallMetrics) -> Option<BallData> {
    let speed = ball.speed.map(mph).filter(|speed| *speed > 0.0)?;
    let parts = ball.back_spin.zip(ball.side_spin);
    let total = ball
        .total_spin
        .or(parts.map(|(back, side)| back.hypot(side)));
    let total = total.unwrap_or(0.0).abs();
    let axis = ball
        .spin_axis
        .or(parts.map(|(back, side)| side.atan2(back).to_degrees()))
        .unwrap_or(0.0);
    let (sin, cos) = axis.to_radians().sin_cos();
    // `0.0 -` rather than a negation, which would turn 0 into -0.
    Some(BallData {
        speed,
        spin_axis: round2(0.0 - axis),
        total_spin: total.round(),
        back_spin: ball.back_spin.unwrap_or(total * cos).round(),
        side_spin: 0.0 - ball.side_spin.unwrap_or(total * sin).round(),
        hla: round2(ball.direction.unwrap_or(0.0)),
        vla: round2(ball.launch_angle.unwrap_or(0.0)),
    })
}

fn club_data(club: &ClubMetrics) -> Option<ClubData> {
    (!club.is_empty()).then(|| ClubData {
        angle_of_attack: club.attack_angle.map(round2),
        path: club.path.map(round2),
        face_to_target: club.face_angle.map(round2),
        loft: club.dynamic_loft.map(round2),
        // Impact position: only the Omni reports it, probably mm — the unit
        // is unconfirmed on hardware; shown in inches like the app's other
        // lengths. Dead centre is a measured 0, not absent. Never sent to
        // the simulator (the field is process-only).
        impact_horizontal: club.impact_horizontal.map(|mm| round2(mm / 25.4)),
        impact_vertical: club.impact_vertical.map(|mm| round2(mm / 25.4)),
        ..ClubData::from_speed(club.club_speed.map_or(0.0, mph))
    })
}

pub fn message(
    shot_number: i32,
    pretend_sgo: bool,
    ball: BallData,
    metrics: &BallMetrics,
    club: &ClubMetrics,
    spin_mode: SpinMode,
) -> OpenConnectApiMessage {
    let provenance = provenance(&ball, metrics, club, spin_mode);
    let club = club_data(club);
    let has_club = club.is_some();
    OpenConnectApiMessage::new_shot(shot_number, pretend_sgo, ball, club, has_club)
        .with_provenance(provenance)
}

/// Where each value of a Square Golf shot came from.
///
/// Ball speed, launch angle, direction, path and attack angle are measured;
/// the validity mask bits decide between present and missing. Spin is
/// measured only when the unit was armed in the measured mode (0x11): the
/// Calculated fallback is an estimate, and values derived from other measured
/// ones are exact math. Face angle and dynamic loft are always estimates on
/// both models. Club speed: the Omni sends it, the Home never does.
fn provenance(
    ball: &BallData,
    metrics: &BallMetrics,
    club: &ClubMetrics,
    spin_mode: SpinMode,
) -> ShotProvenance {
    let spin = if spin_mode == SpinMode::Measured {
        Provenance::Measured
    } else {
        Provenance::Estimated
    };
    let mut provenance = ShotProvenance {
        ball_speed: Provenance::Measured,
        vla: if metrics.launch_angle.is_some() {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        hla: if metrics.direction.is_some() {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        club_speed: match club.club_speed {
            Some(speed) if speed.is_finite() && speed > 0.0 => Provenance::Measured,
            _ => Provenance::Missing,
        },
        attack_angle: if club.attack_angle.is_some() {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        club_path: if club.path.is_some() {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        // Face angle and dynamic loft are always estimates on both models.
        face_angle: if club.face_angle.is_some() {
            Provenance::Estimated
        } else {
            Provenance::Missing
        },
        loft: if club.dynamic_loft.is_some() {
            Provenance::Estimated
        } else {
            Provenance::Missing
        },
        ..ShotProvenance::default()
    };
    if ball.total_spin == 0.0 {
        // Zero total spin: nothing was measured.
        provenance.total_spin = Provenance::Missing;
        provenance.back_spin = Provenance::Missing;
        provenance.side_spin = Provenance::Missing;
        provenance.spin_axis = Provenance::Missing;
        return provenance;
    }
    // What the unit sent (the mask bits), and what was derived from it.
    let parts = metrics.back_spin.zip(metrics.side_spin);
    let unit_or = |sent: bool, derivable: bool| {
        if sent {
            spin
        } else if derivable {
            Provenance::Derived
        } else {
            Provenance::Missing
        }
    };
    provenance.total_spin = unit_or(metrics.total_spin.is_some(), parts.is_some());
    provenance.spin_axis = unit_or(metrics.spin_axis.is_some(), parts.is_some());
    provenance.back_spin = unit_or(
        metrics.back_spin.is_some(),
        metrics.total_spin.is_some() && metrics.spin_axis.is_some(),
    );
    provenance.side_spin = unit_or(
        metrics.side_spin.is_some(),
        metrics.total_spin.is_some() && metrics.spin_axis.is_some(),
    );
    provenance
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draw_is_negative_for_the_simulator() {
        let ball = ball_data(&BallMetrics {
            speed: Some(50.0),
            launch_angle: Some(18.0),
            direction: Some(2.5),
            total_spin: Some(6000.0),
            spin_axis: Some(5.0),
            back_spin: Some(5977.0),
            side_spin: Some(523.0),
        })
        .unwrap();
        assert_eq!((ball.speed, ball.vla, ball.hla), (111.8, 18.0, 2.5));
        assert_eq!((ball.total_spin, ball.spin_axis), (6000.0, -5.0));
        assert_eq!((ball.back_spin, ball.side_spin), (5977.0, -523.0));
    }

    #[test]
    fn directions_are_relative_to_the_target() {
        let mut ball = BallMetrics {
            speed: Some(50.0),
            direction: Some(1.0),
            spin_axis: Some(5.0),
            ..BallMetrics::default()
        };
        let mut club = ClubMetrics {
            path: Some(3.0),
            attack_angle: Some(-4.0),
            ..ClubMetrics::default()
        };
        // Target to the right: a shot along the unit's axis went left of it.
        aim(&mut ball, &mut club, 2.5);
        assert_eq!((ball.direction, ball.spin_axis), (Some(-1.5), Some(5.0)));
        assert_eq!((club.path, club.attack_angle), (Some(0.5), Some(-4.0)));
        assert_eq!(club.face_angle, None, "not measured");
    }

    #[test]
    fn missing_spin_values_are_derived_from_the_others() {
        let shot = BallMetrics {
            speed: Some(50.0),
            ..BallMetrics::default()
        };
        let from_parts = ball_data(&BallMetrics {
            back_spin: Some(3000.0),
            side_spin: Some(-3000.0),
            ..shot
        })
        .unwrap();
        assert_eq!(from_parts.total_spin, 4243.0);
        assert_eq!(from_parts.spin_axis, 45.0);
        let from_total = ball_data(&BallMetrics {
            total_spin: Some(5000.0),
            spin_axis: Some(-30.0),
            ..shot
        })
        .unwrap();
        assert_eq!(from_total.back_spin, 4330.0);
        assert_eq!(from_total.side_spin, 2500.0);

        let none = ball_data(&shot).unwrap();
        assert_eq!(none.total_spin, 0.0);
        assert!(none.spin_axis.is_sign_positive() && none.side_spin.is_sign_positive());
    }

    #[test]
    fn a_shot_needs_a_ball_speed() {
        for speed in [None, Some(0.0), Some(-1.0)] {
            let ball = BallMetrics {
                speed,
                total_spin: Some(5000.0),
                ..BallMetrics::default()
            };
            assert!(ball_data(&ball).is_none());
        }
    }

    #[test]
    fn absent_club_data_is_not_sent_as_zeros() {
        let ball = || {
            ball_data(&BallMetrics {
                speed: Some(50.0),
                ..BallMetrics::default()
            })
            .unwrap()
        };
        let metrics = BallMetrics {
            speed: Some(50.0),
            ..BallMetrics::default()
        };
        let without = message(
            1,
            false,
            ball(),
            &metrics,
            &ClubMetrics::default(),
            SpinMode::Calculated,
        );
        assert!(without.club_data.is_none());
        assert!(!without.shot_data_options.unwrap().contains_club_data);

        let home = ClubMetrics {
            path: Some(3.1),
            face_angle: Some(-1.2),
            ..ClubMetrics::default()
        };
        let json = message(1, false, ball(), &metrics, &home, SpinMode::Calculated)
            .to_json()
            .unwrap();
        assert!(json.contains(r#""Path":3.1"#) && json.contains(r#""FaceToTarget":-1.2"#));
        assert!(!json.contains("AngleOfAttack"), "{json}");
    }

    /// Where each value of a Square Golf shot comes from: the mask bits say
    /// present or missing, the armed spin mode says measured or estimated,
    /// and face and loft are always estimates.
    #[test]
    fn provenance_follows_the_spin_mode_and_the_mask_bits() {
        use crate::open_connect::Provenance;

        let metrics = BallMetrics {
            speed: Some(50.0),
            launch_angle: Some(14.0),
            direction: Some(2.0),
            total_spin: Some(6000.0),
            spin_axis: Some(5.0),
            back_spin: None,
            side_spin: None,
        };
        let club = ClubMetrics {
            path: Some(1.0),
            attack_angle: Some(-3.0),
            face_angle: Some(-1.0),
            dynamic_loft: Some(18.0),
            club_speed: Some(45.0),
            ..Default::default()
        };
        let ball = ball_data(&metrics).unwrap();

        // Armed in the measured mode: the unit's spin is measured, the parts
        // computed here are derived.
        let msg = message(1, false, ball.clone(), &metrics, &club, SpinMode::Measured);
        let p = msg.provenance;
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.vla, Provenance::Measured);
        assert_eq!(p.hla, Provenance::Measured);
        assert_eq!(p.total_spin, Provenance::Measured);
        assert_eq!(p.spin_axis, Provenance::Measured);
        assert_eq!(p.back_spin, Provenance::Derived);
        assert_eq!(p.side_spin, Provenance::Derived);
        assert_eq!(p.club_speed, Provenance::Measured);
        assert_eq!(p.attack_angle, Provenance::Measured);
        assert_eq!(p.club_path, Provenance::Measured);
        assert_eq!(p.face_angle, Provenance::Estimated);
        assert_eq!(p.loft, Provenance::Estimated);

        // The Calculated fallback: the spin is an estimate.
        let msg = message(1, false, ball, &metrics, &club, SpinMode::Calculated);
        assert_eq!(msg.provenance.total_spin, Provenance::Estimated);
        assert_eq!(msg.provenance.spin_axis, Provenance::Estimated);
        assert_eq!(msg.provenance.ball_speed, Provenance::Measured);

        // Missing mask bits are missing, not zero.
        let empty = BallMetrics {
            speed: Some(50.0),
            ..BallMetrics::default()
        };
        let ball = ball_data(&empty).unwrap();
        let msg = message(
            1,
            false,
            ball,
            &empty,
            &ClubMetrics::default(),
            SpinMode::Measured,
        );
        assert_eq!(msg.provenance.total_spin, Provenance::Missing);
        assert_eq!(msg.provenance.vla, Provenance::Missing);
        assert_eq!(msg.provenance.club_speed, Provenance::Missing);
        assert_eq!(msg.provenance.face_angle, Provenance::Missing);
    }

    /// The Omni's impact position: probably millimetres (the unit is not
    /// confirmed on hardware), shown in inches; dead centre is a measured
    /// 0, not absent; and it never reaches the simulator's JSON.
    #[test]
    fn impact_position_is_inches_and_stays_process_only() {
        let club = ClubMetrics {
            impact_horizontal: Some(12.7),
            impact_vertical: Some(-6.35),
            ..ClubMetrics::default()
        };
        let data = club_data(&club).unwrap();
        assert_eq!(data.impact_horizontal, Some(0.5));
        assert_eq!(data.impact_vertical, Some(-0.25));

        let metrics = BallMetrics {
            speed: Some(50.0),
            ..BallMetrics::default()
        };
        let ball = ball_data(&metrics).unwrap();
        let msg = message(1, false, ball, &metrics, &club, SpinMode::Measured);
        let json = msg.to_json().unwrap();
        assert!(!json.contains("Impact"), "{json}");
    }
}
