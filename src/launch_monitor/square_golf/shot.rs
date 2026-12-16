//! From the unit's shot numbers to the OpenConnect message.

use super::protocol::{BallMetrics, ClubMetrics};
use crate::measurement::{round1, round2};
use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage};

const MPS_TO_MPH: f64 = 2.236_936_292_1;

/// Make all directions relative to the target, which is `target_angle` degrees
/// to the right of where the unit points. Angles between ball and club, and
/// with them the spin, stay as they are.
pub fn aim(ball: &mut BallMetrics, club: &mut ClubMetrics, target_angle: f64) {
    for angle in [&mut ball.direction, &mut club.path, &mut club.face_angle] {
        *angle = angle.map(|angle| angle - target_angle);
    }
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
        ..ClubData::from_speed(club.club_speed.map_or(0.0, mph))
    })
}

pub fn message(
    shot_number: i32,
    pretend_square_golf: bool,
    ball: BallData,
    club: &ClubMetrics,
) -> OpenConnectApiMessage {
    let club = club_data(club);
    let has_club = club.is_some();
    OpenConnectApiMessage::new_shot(shot_number, pretend_square_golf, ball, club, has_club)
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
        let without = message(1, false, ball(), &ClubMetrics::default());
        assert!(without.club_data.is_none());
        assert!(!without.shot_data_options.unwrap().contains_club_data);

        let home = ClubMetrics {
            path: Some(3.1),
            face_angle: Some(-1.2),
            ..ClubMetrics::default()
        };
        let json = message(1, false, ball(), &home).to_json().unwrap();
        assert!(json.contains(r#""Path":3.1"#) && json.contains(r#""FaceToTarget":-1.2"#));
        assert!(!json.contains("AngleOfAttack"), "{json}");
    }
}
