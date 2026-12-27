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

/// `(LaunchMonitorIsReady, LaunchMonitorBallDetected)` for the simulator's
/// STATUS messages (and the Pureplay ready byte, via [`ready_for_simulator`]);
/// the second is `None` when the key stays out of the message.
///
/// A unit with a ball state (FW 6, Square Golf) is judged by it; one without
/// (`BallState::Unknown`: FW 4.x, any driver that cannot tell) keeps `ready =
/// armed` and no ball key, byte for byte as before.
/// - [`StatusFields::ReadyOnly`] (ball flag off): ready only when armed AND
///   locked on a ball in the hitting area; no ball or a ball outside the
///   area is not ready. No ball key.
/// - [`StatusFields::ReadyAndBall`] (ball flag on): ready while armed, the
///   ball key true only for a ball locked in the hitting area.
/// - Not armed, setting up, processing a shot, disconnected: `(false,
///   Some(false))` (`(false, None)` without a ball state).
pub fn simulator_fields(wait: &BallWait, mode: StatusFields) -> (bool, Option<bool>) {
    let waiting = wait.waiting();
    let locked = wait.ball == BallState::Locked;
    let has_ball_state = wait.ball != BallState::Unknown;
    match mode {
        StatusFields::ReadyOnly => (waiting && (locked || !has_ball_state), None),
        StatusFields::ReadyAndBall => (waiting, has_ball_state.then_some(waiting && locked)),
    }
}

/// `LaunchMonitorIsReady` regardless of the ball flag setting: what a
/// simulator that gets no ball key (Pureplay) is told.
pub fn ready_for_simulator(wait: &BallWait) -> bool {
    simulator_fields(wait, StatusFields::ReadyOnly).0
}

/// The fields a SHOT carries: the unit fired, so it was ready whatever the
/// ball view says now (the ball has just left). Unchanged by the ball rules:
/// `ready = armed and not processing`; the ball key as [`StatusFields`] says.
pub fn shot_fields(wait: &BallWait, mode: StatusFields) -> (bool, Option<bool>) {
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

/// The anti-flicker hold for a plain ready flag (the Pureplay ready byte):
/// a change is reported by [`Self::poll`] only once it has stood for
/// [`Self::HOLD`]; polled on a timer, the last state always arrives.
#[derive(Debug, Clone, Copy)]
pub struct ReadyHold {
    sent: bool,
    pending: Option<(bool, std::time::Instant)>,
}

impl ReadyHold {
    pub const HOLD: std::time::Duration = std::time::Duration::from_millis(500);

    /// `sent` is the value the simulator already has.
    pub fn new(sent: bool) -> Self {
        Self {
            sent,
            pending: None,
        }
    }

    /// The new value to send now, if `current` differs from what was sent
    /// and has held for [`Self::HOLD`].
    pub fn poll(&mut self, current: bool, now: std::time::Instant) -> Option<bool> {
        if current == self.sent {
            self.pending = None;
            return None;
        }
        match self.pending {
            Some((seen, since)) if seen == current => {
                if now.saturating_duration_since(since) >= Self::HOLD {
                    self.sent = current;
                    self.pending = None;
                    Some(current)
                } else {
                    None
                }
            }
            _ => {
                self.pending = Some((current, now));
                None
            }
        }
    }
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
                    // A unit with a ball state is ready only with the ball locked in
                    // the area; one without (FW 4.x) is ready when armed.
                    let waiting = armed && !processing;
                    assert_eq!(ready, waiting && matches!(ball, Locked | Unknown));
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

    fn wait(armed: bool, processing: bool, ball: BallState) -> BallWait {
        BallWait {
            armed,
            processing,
            ball,
            spot: None,
        }
    }

    /// Ball flag off: armed AND locked in the hitting area, nothing else.
    #[test]
    fn flag_off_is_ready_only_with_a_locked_ball() {
        use BallState::*;
        let f = |w: BallWait| simulator_fields(&w, StatusFields::ReadyOnly);
        assert_eq!(f(wait(true, false, Missing)), (false, None));
        assert_eq!(f(wait(true, false, Found)), (false, None));
        assert_eq!(f(wait(true, false, Locked)), (true, None));
        assert_eq!(f(wait(false, false, Locked)), (false, None));
        assert_eq!(f(wait(true, true, Locked)), (false, None));
        // FW 4.x: no ball state, ready when armed, exactly as before.
        assert_eq!(f(wait(true, false, Unknown)), (true, None));
        assert_eq!(f(wait(false, false, Unknown)), (false, None));
    }

    /// Ball flag on: ready while armed; the flag only for a locked ball.
    #[test]
    fn flag_on_stays_ready_while_armed_and_flags_only_a_locked_ball() {
        use BallState::*;
        let f = |w: BallWait| simulator_fields(&w, StatusFields::ReadyAndBall);
        assert_eq!(f(wait(true, false, Missing)), (true, Some(false)));
        assert_eq!(f(wait(true, false, Found)), (true, Some(false)));
        assert_eq!(f(wait(true, false, Locked)), (true, Some(true)));
        assert_eq!(f(wait(true, false, Unknown)), (true, None));
        assert_eq!(f(wait(false, false, Locked)), (false, Some(false)));
    }

    /// Pureplay never gets the ball flag: its ready is the flag-off rule.
    #[test]
    fn pureplay_ready_needs_a_locked_ball_but_fw4_just_armed() {
        use BallState::*;
        assert!(!ready_for_simulator(&wait(true, false, Missing)));
        assert!(!ready_for_simulator(&wait(true, false, Found)));
        assert!(ready_for_simulator(&wait(true, false, Locked)));
        assert!(!ready_for_simulator(&wait(false, false, Locked)));
        assert!(ready_for_simulator(&wait(true, false, Unknown)));
    }

    /// A shot says what it always said: ready when armed and not busy, the
    /// ball key as the setting says, whatever the ball view shows now.
    #[test]
    fn shot_fields_keep_the_old_mapping() {
        use BallState::*;
        for ball in [Unknown, Missing, Found, Locked] {
            let w = wait(true, false, ball);
            assert!(shot_fields(&w, StatusFields::ReadyOnly).0);
            assert_eq!(shot_fields(&w, StatusFields::ReadyOnly).1, None);
        }
        assert_eq!(
            shot_fields(&wait(true, false, Missing), StatusFields::ReadyAndBall),
            (true, Some(false))
        );
        assert_eq!(
            shot_fields(&wait(true, false, Locked), StatusFields::ReadyAndBall),
            (true, Some(true))
        );
        assert_eq!(
            shot_fields(&wait(true, false, Unknown), StatusFields::ReadyAndBall),
            (true, None)
        );
    }

    #[test]
    fn ready_hold_suppresses_a_flip_and_delivers_the_last_state() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut hold = ReadyHold::new(false);
        // A brief flip to ready and back: never sent.
        assert_eq!(hold.poll(true, t0), None);
        assert_eq!(hold.poll(true, t0 + ms(250)), None);
        assert_eq!(hold.poll(false, t0 + ms(300)), None);
        assert_eq!(hold.poll(false, t0 + ms(900)), None);
        // A change that holds is delivered by a later poll, no other event.
        assert_eq!(hold.poll(true, t0 + ms(1000)), None);
        assert_eq!(hold.poll(true, t0 + ms(1400)), None);
        assert_eq!(hold.poll(true, t0 + ms(1500)), Some(true));
        assert_eq!(hold.poll(true, t0 + ms(2500)), None);
        // The hold restarts when the value changes in between.
        assert_eq!(hold.poll(false, t0 + ms(3000)), None);
        assert_eq!(hold.poll(true, t0 + ms(3400)), None);
        assert_eq!(hold.poll(false, t0 + ms(3450)), None);
        assert_eq!(hold.poll(false, t0 + ms(3950)), Some(false));
    }
}
