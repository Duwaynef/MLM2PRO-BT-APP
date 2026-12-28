//! OpenAPI status: tell the connected simulator whether the launch monitor is
//! ready and whether it sees a ball, with a status message on every change.
//!
//! Every value comes from [`simulator_fields`], the one place that decides
//! which readiness fields exist; this module only decides *whether* and
//! *when* to send. Never to Pureplay (only measured values go there) and
//! never in a way that holds back or alters a shot.

use super::discovery::FoundSimulator;
use super::protocol::{build_sgo_keepalive_status, build_status_message, OpenConnectApiMessage};
use crate::launch_monitor::{
    ready_for_simulator, shot_fields, simulator_fields, BallWait, StatusFields,
};
use crate::settings::Simulator;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// At most two status messages a second.
pub const MIN_GAP: Duration = Duration::from_millis(500);

/// How the connected simulator wants its status messages. Written once, here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusPolicy {
    /// The "Include ball detected" setting decides (Infinite Tees, the others,
    /// the pretend-SquareGolf shape, nothing connected).
    Setting,
    /// GSPro: the setting is ignored; ready only with a locked ball (FW 4.x:
    /// armed), no ball key. `IsHeartBeat` stays true.
    GsPro,
    /// Muni Golf and MaxBogey: ready and the ball key carry the same value
    /// (the "flag off" ready rule), the ball key is always present, state
    /// changes go with `IsHeartBeat:false` (keepalives with true), and a
    /// rising edge goes out as two packets ([`STAGE_GAP`] apart): ready
    /// without the ball, then ready with it.
    Staged,
}

impl StatusPolicy {
    /// The policy for the connected simulator: the user's chosen OpenConnect
    /// simulator when it is a named one (so a listener the discovery could
    /// not name still gets its simulator's policy), the detected kind only
    /// for Auto. The made-up SquareGolf shape keeps today's behaviour.
    pub fn for_simulator(
        chosen: Simulator,
        detected: Option<FoundSimulator>,
        pretend_sgo: bool,
    ) -> Self {
        if pretend_sgo {
            return Self::Setting;
        }
        let detected = match chosen {
            Simulator::Auto => detected,
            Simulator::GsPro => Some(FoundSimulator::GsPro),
            Simulator::MuniGolf => Some(FoundSimulator::MuniGolf),
            Simulator::MaxBogey => Some(FoundSimulator::MaxBogey),
            _ => None,
        };
        match detected {
            Some(FoundSimulator::GsPro) => Self::GsPro,
            Some(FoundSimulator::MuniGolf | FoundSimulator::MaxBogey) => Self::Staged,
            _ => Self::Setting,
        }
    }

    /// The "Include ball detected" value the shot and plain-status fields
    /// use: GSPro ignores the setting (off); the others follow it.
    pub fn include_ball(self, setting: bool) -> bool {
        match self {
            Self::GsPro => false,
            _ => setting,
        }
    }
}

/// The second packet of a staged rising edge follows the first by this long.
pub const STAGE_GAP: Duration = Duration::from_millis(100);

/// The settled ready+ball state a staged simulator is told about.
pub const STAGED_READY: (bool, Option<bool>) = (true, Some(true));
/// The first packet of a staged rising edge: ready without the ball.
pub const STAGED_FIRST: (bool, Option<bool>) = (true, Some(false));

/// What the decision reads.
pub struct StatusInputs<'a> {
    /// How the connected simulator wants its status.
    pub policy: StatusPolicy,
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
    let fields = match inputs.policy {
        StatusPolicy::Staged => {
            let ready = ready_for_simulator(inputs.wait);
            (ready, Some(ready))
        }
        policy => simulator_fields(
            inputs.wait,
            StatusFields::from_setting(policy.include_ball(inputs.include_ball_detected)),
        ),
    };
    // The made-up SquareGolf keepalive does not go out in Tournament Mode,
    // nor does this.
    if inputs.pretend_sgo && inputs.tournament {
        return None;
    }
    let json = json_for(fields, inputs.pretend_sgo, true)?;
    Some(StatusMessage { fields, json })
}

/// The message text for `fields`: the SquareGolf shape (same fields, its
/// fixed message) or the plain status message with `IsHeartBeat` =
/// `heartbeat` (the SquareGolf shape has its own fixed value).
pub fn json_for(
    fields: (bool, Option<bool>),
    pretend_sgo: bool,
    heartbeat: bool,
) -> Option<String> {
    if pretend_sgo {
        Some(build_sgo_keepalive_status(fields.0, fields.1))
    } else {
        build_status_message(0, fields.0, fields.1, heartbeat).ok()
    }
}

/// A status message never goes between a shot's send and its answer (200 or
/// 5xx), nor within this gap after the answer: GSPro's ack matching is
/// unreliable with back-to-back messages (third-party notes, unconfirmed).
pub const AFTER_RESPONSE_GAP: Duration = Duration::from_millis(500);
/// A shot nobody answers stops blocking after this.
const RESPONSE_PATIENCE: Duration = Duration::from_secs(5);

/// A message in flight, in send order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InFlight {
    /// A shot: its answer acks it.
    Shot,
    /// A status message: its answer changes nothing.
    Status,
}

/// Where the last shot stands: sent, answered, and when.
///
/// GSPro answers a message 1:1, in send order (protocol survey of the
/// working clients), so the gate keeps the kinds in flight in order: a
/// reply answers the oldest in-flight message, and only a shot's answer
/// acks. A 200 answering a status message therefore never clears the
/// armed bookkeeping, and a status 200 that lands while a shot waits
/// never stands in for the shot's answer.
#[derive(Debug, Default, Clone)]
pub struct ShotGate {
    sent_at: Option<Instant>,
    queue: VecDeque<(Instant, InFlight)>,
    answered_at: Option<Instant>,
    /// When the last SHOT's answer came (a status reply does not count).
    shot_answered_at: Option<Instant>,
}

/// A status nobody answers stops holding the line after this: its reply,
/// when it comes at all, comes with the others within milliseconds, so a
/// status older than this is a lost one and drops out of the line.
const STATUS_REPLY_PATIENCE: Duration = Duration::from_secs(1);

impl ShotGate {
    pub fn shot_sent(&mut self, now: Instant) {
        self.sent_at = Some(now);
        self.queue.push_back((now, InFlight::Shot));
    }

    /// The connection ended: nothing is in flight any more.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A status message went out: its answer is in line too.
    pub fn status_sent(&mut self, now: Instant) {
        self.queue.push_back((now, InFlight::Status));
    }

    /// Time since the last shot was sent, for the log.
    pub fn since_shot(&self, now: Instant) -> Option<Duration> {
        self.sent_at.map(|at| now.saturating_duration_since(at))
    }

    /// A 200 or 5xx came back: the oldest in-flight message is answered.
    /// Returns what that message was — only [`InFlight::Shot`] acks. An
    /// empty line answers nothing.
    pub fn answered(&mut self, now: Instant) -> Option<InFlight> {
        // Patience: a message nobody answers stops holding the line.
        while let Some((at, kind)) = self.queue.front().copied() {
            let age = now.saturating_duration_since(at);
            let stale = match kind {
                InFlight::Shot => age >= RESPONSE_PATIENCE,
                InFlight::Status => age >= STATUS_REPLY_PATIENCE,
            };
            if !stale {
                break;
            }
            self.queue.pop_front();
        }
        self.answered_at = Some(now);
        let kind = self.queue.pop_front().map(|(_, kind)| kind);
        if kind == Some(InFlight::Shot) {
            self.shot_answered_at = Some(now);
        }
        kind
    }

    /// Whether the second packet of a staged rising edge may go: like
    /// [`Self::open`], but a STATUS reply's after-response gap does not hold
    /// it back; a shot in flight or just answered still does.
    pub fn open_for_second(&self, now: Instant) -> bool {
        let shot_in_flight = self.queue.iter().any(|(at, kind)| {
            *kind == InFlight::Shot && now.saturating_duration_since(*at) < RESPONSE_PATIENCE
        });
        !shot_in_flight
            && self
                .shot_answered_at
                .is_none_or(|at| now.saturating_duration_since(at) >= AFTER_RESPONSE_GAP)
    }

    /// Whether a status message may go now: no shot waiting for its answer,
    /// and at least the gap after the last answer.
    pub fn open(&self, now: Instant) -> bool {
        let shot_in_flight = self.queue.iter().any(|(at, kind)| {
            *kind == InFlight::Shot && now.saturating_duration_since(*at) < RESPONSE_PATIENCE
        });
        if shot_in_flight {
            return false;
        }
        self.answered_at
            .is_none_or(|at| now.saturating_duration_since(at) >= AFTER_RESPONSE_GAP)
    }

    /// How many messages are in flight, for the log and the tests.
    pub fn in_flight(&self) -> usize {
        self.queue.len()
    }
}

/// What went out last, on which connection.
#[derive(Debug, Default)]
pub struct StatusState {
    last: Option<(u64, Instant, (bool, Option<bool>))>,
    /// A changed state seen but not yet held for [`HOLD`]: when it was
    /// first seen.
    pending: Option<((bool, Option<bool>), Instant)>,
    /// A staged rising edge's first packet went out on this connection at
    /// this time; the second ([`STAGED_READY`]) is owed.
    second: Option<(u64, Instant)>,
}

/// What the owed second packet of a staged rising edge needs now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondStep {
    /// None owed.
    Nothing,
    /// Owed, not yet time.
    Wait,
    /// Time to send [`STAGED_READY`] (the shot gate still decides).
    Send,
    /// The state dropped meanwhile: the second packet is cancelled.
    Cancelled,
}

/// A changed ready/ball state is sent only once it has stood this long, so a
/// brief flip (a ball jittering at the edge of the hitting area) never
/// reaches the simulator. The last state still goes out: the backend ticks
/// several times a second (every 200 ms), so a held change is delivered by the first tick
/// after the hold even when no other event arrives.
pub const HOLD: Duration = Duration::from_millis(500);

/// While OpenAPI status is on and the readiness is known, the current state
/// goes out again after this long even without a change, so a lost update
/// self-heals: the working clients send their heartbeat every 3-5 s carrying
/// the current state. Never during the shot gate — the tick checks it as
/// always.
pub const KEEPALIVE: Duration = Duration::from_secs(5);

impl StatusState {
    /// Whether the keep-alive is due: the last status of this connection
    /// went out at least [`KEEPALIVE`] ago. A connection that sent nothing
    /// gets its first message from [`Self::due`], not from here.
    pub fn keepalive_due(&self, generation: u64, now: Instant) -> bool {
        match self.last {
            None => false,
            Some((last_gen, at, _)) => {
                last_gen == generation && now.saturating_duration_since(at) >= KEEPALIVE
            }
        }
    }
    /// The state last sent on this connection (what a keep-alive repeats
    /// while a change is still settling).
    pub fn last_sent(&self, generation: u64) -> Option<(bool, Option<bool>)> {
        match self.last {
            Some((last_gen, _, fields)) if last_gen == generation => Some(fields),
            _ => None,
        }
    }

    /// A keep-alive of the last sent state went out: only the clock moves;
    /// a pending change keeps its own hold.
    pub fn keepalive_sent(&mut self, generation: u64, now: Instant) {
        if let Some((last_gen, at, _)) = self.last.as_mut() {
            if *last_gen == generation {
                *at = now;
            }
        }
    }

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
        self.pending = None;
        self.second = None;
    }

    /// The anti-flicker hold, called on every tick with the current fields:
    /// `true` when `fields` may be considered for sending (a new connection,
    /// no change, or a change that has stood for [`HOLD`]); `false` while a
    /// change is still settling. A different state restarts the clock, so
    /// only a state that holds is sent, and the latest one at that.
    pub fn held(&mut self, generation: u64, fields: (bool, Option<bool>), now: Instant) -> bool {
        match self.last {
            None => true,
            Some((last_gen, _, _)) if last_gen != generation => true,
            Some((_, _, last)) if last == fields => {
                self.pending = None;
                true
            }
            Some(_) => match self.pending {
                Some((seen, since)) if seen == fields => {
                    now.saturating_duration_since(since) >= HOLD
                }
                _ => {
                    self.pending = Some((fields, now));
                    false
                }
            },
        }
    }

    /// A staged second packet is owed: the caller ticks fast meanwhile.
    pub fn second_owed(&self) -> bool {
        self.second.is_some()
    }

    /// The first packet of a staged rising edge went out: the second is owed
    /// after [`STAGE_GAP`], exempt from [`MIN_GAP`] and the hold.
    pub fn staged_first_sent(&mut self, generation: u64, now: Instant) {
        self.sent(generation, STAGED_FIRST, now);
        self.second = Some((generation, now));
    }

    /// Where the owed second packet stands for the settled `target`.
    /// `Cancelled` and a stale connection clear the debt.
    pub fn second_step(
        &mut self,
        generation: u64,
        target: (bool, Option<bool>),
        now: Instant,
    ) -> SecondStep {
        let Some((gen, at)) = self.second else {
            return SecondStep::Nothing;
        };
        if gen != generation {
            self.second = None;
            return SecondStep::Nothing;
        }
        if target != STAGED_READY {
            self.second = None;
            return SecondStep::Cancelled;
        }
        if now.saturating_duration_since(at) >= STAGE_GAP {
            SecondStep::Send
        } else {
            SecondStep::Wait
        }
    }

    /// The simulator went away or a new one is chosen.
    pub fn reset(&mut self) {
        self.last = None;
        self.pending = None;
        self.second = None;
    }
}

/// Why a packet goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    /// A changed (or first) state.
    Change,
    /// A staged rising edge's first packet (ready, no ball).
    FirstOfPair,
    /// A staged rising edge's second packet (ready and ball).
    Second,
    /// The 5 s repeat of the last sent state.
    Keepalive,
}

/// One status packet to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet {
    pub fields: (bool, Option<bool>),
    pub heartbeat: bool,
    pub kind: PacketKind,
}

/// The tick's whole decision, pure: which packet (if any) goes now for the
/// settled `target`. `gate_open` is the shot gate. GSPro and staged simulators
/// get `IsHeartBeat:false` on changes and true on keepalives; every other
/// policy keeps `IsHeartBeat:true`. Call [`commit`] once the packet was written.
pub fn decide(
    state: &mut StatusState,
    policy: StatusPolicy,
    generation: u64,
    target: (bool, Option<bool>),
    gate_open: bool,
    second_gate_open: bool,
    now: Instant,
) -> Option<Packet> {
    let staged = policy == StatusPolicy::Staged;
    // A policy that switched away from Staged mid-window owes nothing: the
    // debt goes, so the caller's fast tick stops.
    if !staged {
        state.second = None;
    }
    // The owed second packet of a rising edge: exempt from MIN_GAP and the
    // hold (the state was held already), never past the shot gate.
    if staged {
        match state.second_step(generation, target, now) {
            SecondStep::Wait => return None,
            SecondStep::Send => {
                return second_gate_open.then_some(Packet {
                    fields: STAGED_READY,
                    heartbeat: false,
                    kind: PacketKind::Second,
                });
            }
            SecondStep::Nothing | SecondStep::Cancelled => {}
        }
    }
    let keepalive = |state: &StatusState| {
        let fields = state.last_sent(generation)?;
        Some(Packet {
            fields,
            heartbeat: true,
            kind: PacketKind::Keepalive,
        })
    };
    // Anti-flicker: a changed state must stand for HOLD first. Meanwhile the
    // keep-alive goes out on time carrying the LAST SENT state.
    if !state.held(generation, target, now) {
        if state.keepalive_due(generation, now) && gate_open {
            return keepalive(state);
        }
        return None;
    }
    let change = state.due(generation, target, now);
    if (!change && !state.keepalive_due(generation, now)) || !gate_open {
        return None;
    }
    if !change {
        return keepalive(state);
    }
    if staged && target == STAGED_READY {
        return Some(Packet {
            fields: STAGED_FIRST,
            heartbeat: false,
            kind: PacketKind::FirstOfPair,
        });
    }
    Some(Packet {
        fields: target,
        heartbeat: policy == StatusPolicy::Setting,
        kind: PacketKind::Change,
    })
}

/// The packet from [`decide`] was written at `now`.
pub fn commit(state: &mut StatusState, packet: &Packet, generation: u64, now: Instant) {
    match packet.kind {
        PacketKind::Keepalive => state.keepalive_sent(generation, now),
        PacketKind::FirstOfPair => state.staged_first_sent(generation, now),
        PacketKind::Change | PacketKind::Second => state.sent(generation, packet.fields, now),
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
    policy: StatusPolicy,
    pureplay: bool,
    wait: Option<&BallWait>,
) {
    if !open_api_status || pureplay {
        return;
    }
    let (Some(wait), Some(options)) = (wait, msg.shot_data_options.as_mut()) else {
        return;
    };
    let (ready, ball) = shot_fields(
        wait,
        StatusFields::from_setting(policy.include_ball(include_ball_detected)),
    );
    options.launch_monitor_is_ready = ready;
    options.launch_monitor_ball_detected = ball;
}

#[cfg(test)]
mod tests;
