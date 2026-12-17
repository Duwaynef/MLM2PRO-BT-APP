//! From the unit's shot numbers to the OpenConnect message.

use super::protocol::{ClubParameters, ShotParameters};
use crate::measurement::{round1, round2};
use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage};

const MPS_TO_MPH: f64 = 2.236_936_292_1;
const METERS_TO_YARDS: f64 = 1.093_613_298_3;
/// Faster than this (m/s) is a misread.
const MAX_BALL_SPEED: f64 = 100.0;
const MAX_CLUB_SPEED: f64 = 67.0;

fn mph(speed: f64) -> f64 {
    round1(speed * MPS_TO_MPH)
}

/// OpenConnect has no field for distances; this is for the log and the UI.
pub fn carry_yards(shot: &ShotParameters) -> Option<f64> {
    shot.carry.map(|meters| round1(meters * METERS_TO_YARDS))
}

/// `None` without a plausible ball speed.
///
/// The spin axis keeps the unit's sign, as the MLM2PRO driver does for the same
/// family of values. Not yet checked against an MLM2XPRO.
pub fn ball_data(shot: &ShotParameters) -> Option<BallData> {
    let speed = shot
        .ball_speed
        .filter(|speed| *speed > 0.0 && *speed < MAX_BALL_SPEED)?;
    let parts = shot.back_spin.zip(shot.side_spin);
    let total = shot
        .spin_rate
        .or(parts.map(|(back, side)| back.hypot(side)));
    let total = total.unwrap_or(0.0).abs();
    let axis = shot
        .spin_axis
        .or(parts.map(|(back, side)| side.atan2(back).to_degrees()))
        .unwrap_or(0.0);
    let (sin, cos) = axis.to_radians().sin_cos();
    Some(BallData {
        speed: mph(speed),
        spin_axis: round2(axis),
        total_spin: total.round(),
        back_spin: shot.back_spin.unwrap_or(total * cos).round(),
        side_spin: shot.side_spin.unwrap_or(total * sin).round(),
        hla: round2(shot.launch_direction.unwrap_or(0.0)),
        vla: round2(shot.launch_angle.unwrap_or(0.0)),
    })
}

/// `None` if nothing about the club was measured.
fn club_data(shot: &ShotParameters, apart: Option<&ClubParameters>) -> Option<ClubData> {
    let valid = shot.valid_club != Some(false);
    let apart = apart.copied().unwrap_or_default();
    let speed = shot
        .club_speed
        .filter(|speed| valid && *speed > 0.0 && *speed < MAX_CLUB_SPEED);
    let angle_of_attack = apart
        .attack_angle
        .or(shot.attack_angle.filter(|_| valid))
        .map(round2);
    let path = apart.path.or(shot.club_path.filter(|_| valid)).map(round2);
    (speed.is_some() || angle_of_attack.is_some() || path.is_some()).then(|| ClubData {
        angle_of_attack,
        path,
        ..ClubData::from_speed(speed.map_or(0.0, mph))
    })
}

pub fn message(
    shot_number: i32,
    pretend_sgo: bool,
    ball: BallData,
    shot: &ShotParameters,
    club: Option<&ClubParameters>,
) -> OpenConnectApiMessage {
    let club = club_data(shot, club);
    let has_club = club.is_some();
    OpenConnectApiMessage::new_shot(shot_number, pretend_sgo, ball, club, has_club)
}

#[cfg(test)]
mod tests {
    use super::super::protocol::fixtures;
    use super::*;

    fn parsed() -> ShotParameters {
        ShotParameters::parse(&fixtures::shot())
    }

    #[test]
    fn a_shot_is_converted_for_the_simulator() {
        let shot = parsed();
        let ball = ball_data(&shot).unwrap();
        assert_eq!((ball.speed, ball.vla, ball.hla), (134.2, 14.26, -1.5));
        assert_eq!((ball.total_spin, ball.spin_axis), (3000.0, 6.0));
        assert_eq!((ball.back_spin, ball.side_spin), (2984.0, 314.0));
        assert_eq!(carry_yards(&shot), Some(164.0));

        let message = message(3, false, ball, &shot, None);
        assert_eq!(message.shot_number, 3);
        assert_eq!(
            (message.units.as_str(), message.api_version.as_str()),
            ("Yards", "1")
        );
        let club = message.club_data.unwrap();
        assert_eq!((club.speed, club.path), (94.0, None));
    }

    #[test]
    fn spin_parts_are_derived_both_ways() {
        let mut shot = parsed();
        (shot.back_spin, shot.side_spin) = (None, None);
        let ball = ball_data(&shot).unwrap();
        assert_eq!((ball.back_spin, ball.side_spin), (2984.0, 314.0));
        let mut shot = parsed();
        (shot.spin_rate, shot.spin_axis) = (None, None);
        let ball = ball_data(&shot).unwrap();
        assert_eq!((ball.total_spin, ball.spin_axis), (3000.0, 6.0));
    }

    #[test]
    fn implausible_speeds_are_not_sent() {
        for speed in [None, Some(0.0), Some(-1.0), Some(100.0)] {
            let mut shot = parsed();
            shot.ball_speed = speed;
            assert!(ball_data(&shot).is_none(), "{speed:?}");
        }
    }

    #[test]
    fn club_data_prefers_the_separate_report_and_is_omitted_when_empty() {
        let mut shot = parsed();
        shot.club_path = Some(9.0);
        let apart = ClubParameters {
            attack_angle: Some(-2.0),
            path: Some(1.234),
        };
        let club = club_data(&shot, Some(&apart)).unwrap();
        assert_eq!((club.angle_of_attack, club.path), (Some(-2.0), Some(1.23)));

        shot.valid_club = Some(false);
        assert!(club_data(&shot, None).is_none());
        let ball = ball_data(&shot).unwrap();
        let message = message(1, true, ball, &shot, None);
        assert_eq!(message.device_id, "SquareGolf");
        assert!(!message.shot_data_options.unwrap().contains_club_data);
    }
}
