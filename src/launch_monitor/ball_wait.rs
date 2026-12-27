//! What a launch monitor says about the ball while it waits for a shot, in
//! one form every driver can fill: the ball popup, the Home page and the
//! simulator's ready/ball status all read it.

/// Whether the unit sees a ball, and whether it is in the hitting area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BallState {
    /// The unit cannot tell (no ball view, or no unit).
    #[default]
    Unknown,
    /// No ball seen.
    Missing,
    /// A ball is seen, but not locked on (out of the hitting area).
    Found,
    /// Locked on a ball in the hitting area: ready for the shot.
    Locked,
}

impl BallState {
    /// From a ball view: how many balls the unit sees and whether it is
    /// locked on one.
    pub fn from_view(active_balls: u32, locked: bool) -> Self {
        if locked && active_balls > 0 {
            Self::Locked
        } else if active_balls > 0 {
            Self::Found
        } else {
            Self::Missing
        }
    }
}

/// The unit's readiness as the generic app sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BallWait {
    pub armed: bool,
    /// A shot is being processed.
    /// A shot is being processed, or the session is still being set up.
    pub processing: bool,
    pub ball: BallState,
    /// Where the unit sees the ball (`9045 ballOfInterest`), in the impact
    /// camera's sensor pixels. UNVERIFIED coordinate space; it jitters every
    /// sample, so nothing compares it. Only the ball video draws it.
    pub spot: Option<(i32, i32)>,
}

impl BallWait {
    /// Armed and not busy with a shot: waiting for a ball or the swing.
    pub fn waiting(&self) -> bool {
        self.armed && !self.processing
    }
}

/// Which readiness fields the simulator gets. THE one switch: every sender
/// (status messages, shot messages, the pretend-SquareGolf keepalive) takes
/// its values from [`simulator_fields`], and nothing else decides them.
///
/// To send only `LaunchMonitorIsReady` and never `LaunchMonitorBallDetected`
/// (if a simulator reacts badly to the ball field), turn off "Include ball
/// detected" in the Simulator settings (`OpenApiIncludeBallDetected`), which
/// selects `StatusFields::ReadyOnly`. Nothing else decides the fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFields {
    /// `LaunchMonitorIsReady`, and `LaunchMonitorBallDetected` when the unit
    /// has a ball state.
    ReadyAndBall,
    /// `LaunchMonitorIsReady` only.
    ReadyOnly,
}

impl StatusFields {
    /// The mode the "Include ball detected" setting picks. THE only place
    /// the setting turns into a mode.
    pub fn from_setting(include_ball_detected: bool) -> Self {
        if include_ball_detected {
            Self::ReadyAndBall
        } else {
            Self::ReadyOnly
        }
    }
}

/// `(LaunchMonitorIsReady, LaunchMonitorBallDetected)` for the simulator;
/// the second is `None` when the key stays out of the message.
///
/// - Not ready (not armed, setting up, processing a shot, disconnected):
///   `(false, Some(false))`.
/// - Ready, no ball seen or not locked: `(true, Some(false))`.
/// - Ready and locked on a ball: `(true, Some(true))`.
/// - A unit with no ball state (FW 4.x, any driver that cannot tell), or
///   [`StatusFields::ReadyOnly`]: the ball key is omitted.
pub fn simulator_fields(wait: &BallWait, mode: StatusFields) -> (bool, Option<bool>) {
    let ready = wait.waiting();
    if mode == StatusFields::ReadyOnly {
        return (ready, None);
    }
    let ball = match wait.ball {
        BallState::Unknown => None,
        BallState::Locked => Some(ready),
        BallState::Missing | BallState::Found => Some(false),
    };
    (ready, ball)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ball_view_maps_to_three_states() {
        assert_eq!(BallState::from_view(0, false), BallState::Missing);
        assert_eq!(BallState::from_view(2, false), BallState::Found);
        assert_eq!(BallState::from_view(1, true), BallState::Locked);
        // A lock without a ball is not a lock.
        assert_eq!(BallState::from_view(0, true), BallState::Missing);
    }

    /// The table the user decided: (armed, processing, ball) -> (ready, detected).
    #[test]
    fn the_simulator_mapping_table() {
        use BallState::*;
        let row = |armed, processing, ball| {
            let wait = BallWait {
                armed,
                processing,
                ball,
                spot: None,
            };
            simulator_fields(&wait, StatusFields::ReadyAndBall)
        };
        // Not ready: not armed, processing or setting up, disconnected.
        assert_eq!(row(false, false, Missing), (false, Some(false)));
        assert_eq!(row(false, false, Locked), (false, Some(false)));
        assert_eq!(row(true, true, Locked), (false, Some(false)));
        assert_eq!(row(false, false, Unknown), (false, None));
        // Ready, no ball seen or not locked.
        assert_eq!(row(true, false, Missing), (true, Some(false)));
        assert_eq!(row(true, false, Found), (true, Some(false)));
        // Ready and locked on a ball.
        assert_eq!(row(true, false, Locked), (true, Some(true)));
        // A monitor without ball state: ready as above, the ball key omitted.
        assert_eq!(row(true, false, Unknown), (true, None));
    }

    /// The 9045 payloads: the no-ball one is from a live FW 6 run; the found
    /// and locked ones are synthetic (no log shows a ball yet).
    #[test]
    fn nine_oh_four_five_payloads_map_to_the_three_states() {
        use crate::launch_monitor::mlm::v3::protocol::BallAlignment;
        let state = |payload: serde_json::Value| {
            let view = BallAlignment::parse(&payload);
            BallState::from_view(view.active_balls, view.locked_on_ball)
        };
        let none = serde_json::json!({"allBalls":[],"ballOfInterest":[0,0],"evtID":9045,
            "isLockedOnBallOfInterest":false,"numActiveBalls":0});
        let found = serde_json::json!({"allBalls":[[300,400]],"ballOfInterest":[300,400],
            "isLockedOnBallOfInterest":false,"numActiveBalls":1});
        let locked = serde_json::json!({"allBalls":[[300,400]],"ballOfInterest":[300,400],
            "isLockedOnBallOfInterest":true,"numActiveBalls":1});
        assert_eq!(state(none), BallState::Missing);
        assert_eq!(state(found), BallState::Found);
        assert_eq!(state(locked), BallState::Locked);
    }

    #[test]
    fn the_ball_spot_is_read_from_the_payload() {
        use crate::launch_monitor::mlm::v3::monitor::ball_spot;
        let spot = |v: serde_json::Value| ball_spot(&v);
        assert_eq!(
            spot(serde_json::json!({"ballOfInterest":[0,0]})),
            Some(None)
        );
        assert_eq!(
            spot(serde_json::json!({"ballOfInterest":[300,400]})),
            Some(Some((300, 400)))
        );
        assert_eq!(spot(serde_json::json!({"evtID":9053})), None);
    }

    #[test]
    fn ready_only_never_has_a_ball_field() {
        use BallState::*;
        for armed in [false, true] {
            for processing in [false, true] {
                for ball in [Unknown, Missing, Found, Locked] {
                    let wait = BallWait {
                        armed,
                        processing,
                        ball,
                        spot: None,
                    };
                    let (ready, ball_field) = simulator_fields(&wait, StatusFields::ReadyOnly);
                    assert_eq!(ready, armed && !processing);
                    assert_eq!(ball_field, None);
                }
            }
        }
    }

    #[test]
    fn the_setting_picks_the_mode() {
        assert_eq!(StatusFields::from_setting(true), StatusFields::ReadyAndBall);
        assert_eq!(StatusFields::from_setting(false), StatusFields::ReadyOnly);
    }
}
