//! OpenAPI status: tell the connected simulator whether the launch monitor is
//! ready and whether it sees a ball, with a status message on every change.
//!
//! Every value comes from [`simulator_fields`], the one place that decides
//! which readiness fields exist; this module only decides *whether* and
//! *when* to send. Never to Pureplay (only measured values go there) and
//! never in a way that holds back or alters a shot.

use super::protocol::{build_sgo_keepalive_status, build_status_message, OpenConnectApiMessage};
use crate::launch_monitor::{simulator_fields, BallWait, StatusFields};
use std::time::{Duration, Instant};

/// At most two status messages a second.
pub const MIN_GAP: Duration = Duration::from_millis(500);

/// What the decision reads.
pub struct StatusInputs<'a> {
    pub open_api_status: bool,
    /// "Include ball detected".
    pub include_ball_detected: bool,
    pub pretend_sgo: bool,
    pub tournament: bool,
    /// `UiState::pureplay_simulator_active()`.
    pub pureplay: bool,
    /// The active driver has reported its readiness at least once (a status
    /// change or a ball wait). A driver that never reports gets no messages
    /// at all: the simulator keeps the pre-feature behaviour, and the shots
    /// carry `Ready=true` ([`apply_to_shot`] with `None`).
    pub readiness_reported: bool,
    pub wait: &'a BallWait,
}

/// One status message ready to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMessage {
    pub fields: (bool, Option<bool>),
    pub json: String,
}

/// The message to send for this state, or `None` when none may go: the
/// setting is off, a Pureplay simulator is active, or the made-up
/// pretend-SquareGolf format is paused by Tournament Mode.
pub fn plan(inputs: &StatusInputs<'_>) -> Option<StatusMessage> {
    if !inputs.open_api_status || inputs.pureplay || !inputs.readiness_reported {
        return None;
    }
    let fields = simulator_fields(inputs.wait, StatusFields::from_setting(inputs.include_ball_detected));
    let json = if inputs.pretend_sgo {
        // The SquareGolf shape: same fields, its fixed message. The made-up
        // keepalive does not go out in Tournament Mode, nor does this.
        if inputs.tournament {
            return None;
        }
        build_sgo_keepalive_status(fields.0, fields.1)
    } else {
        build_status_message(0, fields.0, fields.1).ok()?
    };
    Some(StatusMessage { fields, json })
}

/// A status message never goes between a shot's send and its answer (200 or
/// 5xx), nor within this gap after the answer: GSPro's ack matching is
/// unreliable with back-to-back messages (third-party notes, unconfirmed).
pub const AFTER_RESPONSE_GAP: Duration = Duration::from_millis(500);
/// A shot nobody answers stops blocking after this.
const RESPONSE_PATIENCE: Duration = Duration::from_secs(5);

/// Where the last shot stands: sent, answered, and when.
#[derive(Debug, Default, Clone, Copy)]
pub struct ShotGate {
    sent_at: Option<Instant>,
    awaiting: bool,
    answered_at: Option<Instant>,
}

impl ShotGate {
    pub fn shot_sent(&mut self, now: Instant) {
        self.sent_at = Some(now);
        self.awaiting = true;
    }

    /// A 200 or 5xx came back.
    pub fn answered(&mut self, now: Instant) {
        self.awaiting = false;
        self.answered_at = Some(now);
    }

    /// Time since the last shot was sent, for the log.
    pub fn since_shot(&self, now: Instant) -> Option<Duration> {
        self.sent_at.map(|at| now.saturating_duration_since(at))
    }

    /// Whether a shot was sent and has not been answered yet. A 200 is a
    /// shot ack only while this holds: a 200 answering a status message
    /// must not touch the armed bookkeeping.
    pub fn awaiting(&self) -> bool {
        self.awaiting
    }

    /// Whether a status message may go now.
    pub fn open(&self, now: Instant) -> bool {
        if self.awaiting {
            let waited = self.sent_at.map_or(RESPONSE_PATIENCE, |at| now.saturating_duration_since(at));
            if waited < RESPONSE_PATIENCE {
                return false;
            }
        }
        self.answered_at
            .is_none_or(|at| now.saturating_duration_since(at) >= AFTER_RESPONSE_GAP)
    }
}

/// What went out last, on which connection.
#[derive(Debug, Default)]
pub struct StatusState {
    last: Option<(u64, Instant, (bool, Option<bool>))>,
}

impl StatusState {
    /// Whether `fields` should go now: a new connection always gets the
    /// current state; otherwise only a change, at most every [`MIN_GAP`]
    /// (a throttled change goes out on a later tick).
    pub fn due(&self, generation: u64, fields: (bool, Option<bool>), now: Instant) -> bool {
        match self.last {
            None => true,
            Some((last_gen, _, _)) if last_gen != generation => true,
            Some((_, _, last)) if last == fields => false,
            Some((_, at, _)) => now.saturating_duration_since(at) >= MIN_GAP,
        }
    }

    pub fn sent(&mut self, generation: u64, fields: (bool, Option<bool>), now: Instant) {
        self.last = Some((generation, now, fields));
    }

    /// The simulator went away or a new one is chosen.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// A shot carries the real mapped `LaunchMonitorIsReady` and ball state.
///
/// `wait` is the readiness as it was JUST BEFORE the shot (the last state
/// that was not processing, see `SharedContext::shot_readiness`), not the
/// live one: by the time the shot message is built the unit is processing,
/// which maps to "not ready" and would mark every normal shot from a ready
/// unit as not ready. The unit was armed and ready when it fired, so the
/// shot says true. `None` (FW 4.x / V2, any driver that cannot report
/// readiness) keeps `true` as always. A measured shot is never held back.
/// Nothing happens for Pureplay or with the setting off, so the shot JSON is
/// byte for byte what it was.
pub fn apply_to_shot(
    msg: &mut OpenConnectApiMessage,
    open_api_status: bool,
    include_ball_detected: bool,
    pureplay: bool,
    wait: Option<&BallWait>,
) {
    if !open_api_status || pureplay {
        return;
    }
    let (Some(wait), Some(options)) = (wait, msg.shot_data_options.as_mut()) else {
        return;
    };
    let (ready, ball) = simulator_fields(wait, StatusFields::from_setting(include_ball_detected));
    options.launch_monitor_is_ready = ready;
    options.launch_monitor_ball_detected = ball;
}

#[cfg(test)]
mod tests;
