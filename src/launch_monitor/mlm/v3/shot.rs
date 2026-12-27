//! From the unit's shot numbers to the OpenConnect message.

use super::ball::BallType;
use super::protocol::{ClubParameters, ShotParameters};
use crate::measurement::{round1, round2, some_if_measured, MS_TO_MPH};
use crate::open_connect::{
    BallData, ClubData, LmShotExtras, OpenConnectApiMessage, Provenance, ShotProvenance,
};

const METERS_TO_YARDS: f64 = 1.093_613_298_3;
/// Faster than this (m/s) is a misread.
const MAX_BALL_SPEED: f64 = 100.0;
const MAX_CLUB_SPEED: f64 = 67.0;

fn mph(speed: f64) -> f64 {
    round1(speed * MS_TO_MPH)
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
    ball_type: BallType,
) -> OpenConnectApiMessage {
    let club = club_data(shot, club);
    let has_club = club.is_some();
    let provenance = provenance(&ball, shot, club.as_ref(), ball_type);
    // The unit's own distances and descent angle: metres in the payload,
    // yards here — the metric source is unconfirmed on hardware (same
    // factor as `carry_yards`). Absent or 0 stays absent, never 0.0. These
    // never go to the simulator; the app stores and shows them as the LM's
    // own.
    let lm_extras = LmShotExtras {
        carry: shot
            .carry
            .and_then(some_if_measured)
            .map(|m| round1(m * METERS_TO_YARDS)),
        total: shot
            .carry_total
            .and_then(some_if_measured)
            .map(|m| round1(m * METERS_TO_YARDS)),
        side_carry: shot
            .side_carry
            .and_then(some_if_measured)
            .map(|m| round1(m * METERS_TO_YARDS)),
        apex: shot
            .apex
            .and_then(some_if_measured)
            .map(|m| round1(m * METERS_TO_YARDS)),
        descent_angle: shot.decent_angle.and_then(some_if_measured).map(round1),
        // This driver's shots carry no flight trace: no measured path.
        flight_path: None,
    };
    OpenConnectApiMessage::new_shot(shot_number, pretend_sgo, ball, club, has_club)
        .with_provenance(provenance)
        .with_lm_extras(lm_extras)
}

/// Where each value of an MLM2XPRO shot came from.
///
/// Ball speed, launch angle, launch direction, club speed, attack angle and
/// club path are measured by the unit. Spin is measured only with an RPT
/// ball AND `ValidSpinParams`; anything else is an estimate. A zero total spin is missing, and values derived from
/// other measured ones are exact math. Face angle and loft: the unit has
/// neither.
fn provenance(
    ball: &BallData,
    shot: &ShotParameters,
    club: Option<&ClubData>,
    ball_type: BallType,
) -> ShotProvenance {
    let rpt = ball_type.is_rpt();
    let spin = if rpt && shot.valid_spin == Some(true) {
        Provenance::Measured
    } else {
        Provenance::Estimated
    };
    let mut provenance = ShotProvenance {
        ball_speed: Provenance::Measured,
        vla: if shot.launch_angle.is_some() {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        hla: if shot.launch_direction.is_some() {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        club_speed: match club.map(|c| c.speed) {
            Some(speed) if speed > 0.0 => Provenance::Measured,
            _ => Provenance::Missing,
        },
        attack_angle: match club.and_then(|c| c.angle_of_attack) {
            Some(_) => Provenance::Measured,
            None => Provenance::Missing,
        },
        club_path: match club.and_then(|c| c.path) {
            Some(_) => Provenance::Measured,
            None => Provenance::Missing,
        },
        face_angle: Provenance::Missing,
        loft: Provenance::Missing,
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
    // What the unit sent, and what was derived from it.
    let unit = |sent: bool| {
        if sent {
            spin
        } else {
            Provenance::Derived
        }
    };
    provenance.total_spin = unit(shot.spin_rate.is_some());
    provenance.spin_axis = unit(shot.spin_axis.is_some());
    provenance.back_spin = unit(shot.back_spin.is_some());
    provenance.side_spin = unit(shot.side_spin.is_some());
    provenance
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

        let message = message(3, false, ball, &shot, None, BallType::default());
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
        let message = message(1, true, ball, &shot, None, BallType::default());
        assert_eq!(message.device_id, "SquareGolf");
        assert!(!message.shot_data_options.unwrap().contains_club_data);
    }

    /// The spin is measured only with an RPT ball AND `ValidSpinParams`; the
    /// rest follows the makers' pages, and a zero total spin is missing.
    #[test]
    fn provenance_needs_the_rpt_ball_and_valid_spin() {
        use crate::open_connect::Provenance;

        let mut shot = parsed();
        let ball = ball_data(&shot).unwrap();

        // RPT ball and ValidSpinParams: measured.
        shot.valid_spin = Some(true);
        let msg = message(
            1,
            false,
            ball.clone(),
            &shot,
            None,
            BallType::CallawayChromeSoftX,
        );
        assert_eq!(msg.provenance.ball_speed, Provenance::Measured);
        assert_eq!(msg.provenance.total_spin, Provenance::Measured);
        assert_eq!(msg.provenance.spin_axis, Provenance::Measured);
        assert_eq!(msg.provenance.club_speed, Provenance::Measured);

        // Without ValidSpinParams the spin stays an estimate.
        shot.valid_spin = None;
        let msg = message(
            1,
            false,
            ball.clone(),
            &shot,
            None,
            BallType::CallawayChromeSoftX,
        );
        assert_eq!(msg.provenance.total_spin, Provenance::Estimated);

        // So does any ball that is not the RPT one.
        shot.valid_spin = Some(true);
        let msg = message(1, false, ball.clone(), &shot, None, BallType::Premium);
        assert_eq!(msg.provenance.total_spin, Provenance::Estimated);
        assert_eq!(msg.provenance.ball_speed, Provenance::Measured);

        // A zero total spin is missing.
        let mut zero = parsed();
        (
            zero.spin_rate,
            zero.spin_axis,
            zero.back_spin,
            zero.side_spin,
        ) = (None, None, None, None);
        let ball = ball_data(&zero).unwrap();
        assert_eq!(ball.total_spin, 0.0);
        let msg = message(1, false, ball, &zero, None, BallType::CallawayChromeSoftX);
        assert_eq!(msg.provenance.total_spin, Provenance::Missing);
        assert_eq!(msg.provenance.back_spin, Provenance::Missing);
    }

    /// The unit's own distances and descent angle: metres in the payload,
    /// yards in the record (unconfirmed on hardware); absent or 0 stays
    /// absent, never 0.0; and none of it reaches the simulator's JSON.
    #[test]
    fn the_units_own_distances_are_converted_and_never_sent() {
        let mut shot = parsed();
        shot.carry_total = Some(233.0);
        shot.side_carry = Some(3.7);
        shot.apex = Some(80.6);
        shot.decent_angle = Some(41.2);
        let ball = ball_data(&shot).unwrap();
        let msg = message(3, false, ball, &shot, None, BallType::default());
        let extras = msg.lm_extras;
        // The fixture's Carry is 150.0 metres.
        assert_eq!(extras.carry, Some(164.0));
        assert_eq!(extras.total, Some(round1(233.0 * METERS_TO_YARDS)));
        assert_eq!(extras.side_carry, Some(round1(3.7 * METERS_TO_YARDS)));
        assert_eq!(extras.apex, Some(round1(80.6 * METERS_TO_YARDS)));
        assert_eq!(extras.descent_angle, Some(41.2));

        // A 0 distance is absent, never 0.0.
        shot.carry = Some(0.0);
        let ball = ball_data(&shot).unwrap();
        let msg = message(3, false, ball, &shot, None, BallType::default());
        assert_eq!(msg.lm_extras.carry, None);
        assert_eq!(msg.lm_extras.total, extras.total, "the others stay");

        // The simulator's JSON never sees them.
        let payload = msg.build_payload(false).unwrap();
        assert!(
            !payload.contains("Carry") && !payload.contains("Apex"),
            "{payload}"
        );
    }

    #[test]
    fn club_provenance_marks_missing_attack_angle_and_path() {
        use crate::open_connect::Provenance;

        let mut shot = parsed();
        shot.club_path = None;
        let ball = ball_data(&shot).unwrap();

        // ClubSpeed only: attack angle and path are missing, not measured.
        let msg = message(1, false, ball.clone(), &shot, None, BallType::default());
        assert_eq!(msg.provenance.club_speed, Provenance::Measured);
        assert_eq!(msg.provenance.attack_angle, Provenance::Missing);
        assert_eq!(msg.provenance.club_path, Provenance::Missing);

        // When the separate club report supplies them, they are measured.
        let apart = ClubParameters {
            attack_angle: Some(-2.5),
            path: Some(1.2),
        };
        let msg = message(1, false, ball, &shot, Some(&apart), BallType::default());
        assert_eq!(msg.provenance.club_speed, Provenance::Measured);
        assert_eq!(msg.provenance.attack_angle, Provenance::Measured);
        assert_eq!(msg.provenance.club_path, Provenance::Measured);
    }
}
