//! One connection's conversation with the unit, without I/O or a clock of its
//! own. [`link`](super::link) feeds it messages and time and writes what
//! [`Session::next_message`] returns.
//!
//! Only one command is in flight at a time. After the handshake the session
//! works towards [`Desired`].

use super::protocol::{
    self, event, BallAlignment, BallPosition, ClubParameters, Command, CommandResult, DeviceInfo,
    DeviceParams, ShotParameters, Tilt,
};
use crate::launch_monitor::mlm::self_arm::{self, SelfArmAction, SelfArmGuard};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const BUSY_ATTEMPTS: u32 = 3;
const BUSY_WAIT: Duration = Duration::from_secs(1);
/// How long a shot waits for club data sent apart from it.
const CLUB_DATA_WAIT: Duration = Duration::from_millis(1000);
/// Club data older than this belongs to an earlier swing.
const CLUB_DATA_AGE: Duration = Duration::from_secs(3);
const NO_READ_AFTER: Duration = Duration::from_secs(10);
/// How long an Arm or Disarm command waits for the unit's confirmation (its
/// result or its `2007`/`2008` event) before it is sent once more: the
/// official app's 10 s wait. A BUSY refusal is retried after `BUSY_WAIT`, up
/// to `BUSY_ATTEMPTS` in all; any other refusal stops the intent.
const CONFIRM_WAIT: Duration = Duration::from_secs(10);
/// Commands for one Arm or Disarm intent in all: no-answer and BUSY attempts
/// share this budget (the official app's three).
const MAX_ATTEMPTS: u8 = 3;
/// The "unit did it by itself" log line comes at most this often.
const SELF_NOTE_GAP: Duration = Duration::from_secs(10);
/// The real interval is not known.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const MAX_MISSED_HEARTBEATS: u32 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub ball_type: u8,
    pub session_type: u8,
    pub barometer: f64,
    pub temperature: f64,
    /// 0 is left, 1 right.
    pub handedness: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Desired {
    pub armed: bool,
    /// Counts the user's requests, so that a new one retries a failed arm.
    pub arm_requests: u32,
    pub club: Option<String>,
    pub info: SessionInfo,
    /// Seconds until sleep and power off.
    pub sleep: Option<(u32, u32)>,
    /// Whether a shot waits for the club data before it goes out (the
    /// `OpenConnect/WaitForClubData` setting); off sends it at once.
    pub wait_for_club: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Device(DeviceInfo),
    Params(DeviceParams),
    BallPosition(BallPosition),
    /// The unit's tilt changed (`2034` / `9053`); sent only on a change.
    TiltChanged(Tilt),
    /// The ball view changed (`2025` / `9045`); sent only when the count or
    /// the lock differ from the last sample.
    Alignment(BallAlignment),
    /// Ball Detected / Ready changed: `true` once the unit is locked on a
    /// ball, `false` when it lost it. Edge-triggered, so the ~1 Hz `9045`
    /// stream never repeats it.
    BallReady(bool),
    /// A shot, with the club data that was there when it went out, and how
    /// long after the unit's shot event it went out (the send log).
    Shot(
        Box<ShotParameters>,
        Option<ClubParameters>,
        std::time::Duration,
    ),
    /// Club data that arrived for a shot already sent (no club wait): the
    /// driver updates the stored shot with it; the simulator hears nothing.
    LateClub(ClubParameters),
    /// Something the user should read.
    Notice(String),
    Log(String),
    /// A line for the app log at INFO (the debug-level `Log` is for chatter).
    Info(String),
    /// A line for the app log at WARN.
    Warn(String),
    /// The connection is of no use; do not reconnect.
    Unusable(String),
    Lost(&'static str),
    /// The answer to `ApiAuthenticate`: whether it worked, the unit's code
    /// and the unit's message. Both the LAN modes and the Bluetooth link
    /// send that command; the LAN task may retry with other key material,
    /// and the Bluetooth link walks its own form list ([`Session::set_auth_walk`]):
    /// a refusal or a no-answer puts the next form at the front, and the
    /// last form's ends the walk logged-only ([`Output::Lost`], no popup).
    AuthFinished(bool, i32, Option<String>),
    /// `APIAuthenticate` got no answer within its wait.
    AuthTimedOut,
    /// Event 2038: a file on the unit is ready to download.
    FileReady(Value),
    /// A post-login command (never `ApiAuthenticate`) was refused with code
    /// 2 ("not signed in") or 3 ("licence limitation"). The LAN task may
    /// recover (re-provision and re-authenticate); a transport with no
    /// recovery shows the activation notice for it ([`ACTIVATION_NOTICE`]).
    NotSignedIn(Command, i32),
    /// Event 9000: a camera stream is up; the unit's payload (`CameraId`,
    /// `Url`, `Width`, `Height`, `Fps`).
    CameraStarted(Value),
    /// Event 9001: the stream of this camera id ended.
    CameraStopped(u8),
    /// The unit refused `StartCameraStream` for this camera id, with the
    /// reason to show.
    CameraFailed(u8, String),
    /// A raw ball-view or hitting-area sample (`2025`/`9045`/`2034`/`9053`)
    /// for the Alignment window's level readout and overlay.
    AlignmentFeed(Value),
}

/// The camera id of Shot Vision (RS). Any arm state may start it on FW 6.
pub const CAMERA_ARMED: u8 = 0;
/// The camera id of Impact Vision (GS). Any arm state may start it on FW 6
/// (armed proven on MLM2PRO 6.0.9 and MLM2XPRO).
pub const CAMERA_DISARMED: u8 = 1;

/// Whether a camera stream command may go out in the unit's arm state. On
/// FW 6 (this engine) every command may, armed or not: Shot Vision (0) and
/// Impact Vision (1) both stream disarmed (the official wizard), Impact
/// Vision armed is proven (MLM2PRO FW 6.0.9, MLM2XPRO) and Shot Vision armed
/// is its normal in-game state. A unit that refuses is reported by its
/// answer. FW 4.x (9034 while armed) never runs through here.
pub fn camera_command_allowed(_command: Command, _camera_id: u8, _armed: bool) -> bool {
    true
}

/// A camera start also needs the unit's session to be open (`StartSession`
/// answered): an idle unit answers `StartCameraStream not allowed in current
/// state (IdleTag)` (the 2026-12-23 logs, unit state 1 and 2), and only a
/// session started by the arm made it work later. A stop needs nothing.
pub fn camera_session_ready(command: Command, in_session: bool) -> bool {
    command != Command::StartCameraStream || in_session
}

/// The unit's code for a command it could not open under the key used.
const CODE_KEY_REJECTED: i32 = 14;

/// What the user reads when the unit wants the vendor's activation.
pub const ACTIVATION_NOTICE: &str =
    "This MLM2XPRO must be activated by Rapsodo first, which this app cannot do yet.";

/// Why the Bluetooth attempt ends when no auth form was taken (logged only,
/// no popup — the owner did not want one): the link task
/// closes the connection and the driver's reconnect takes over, the way the
/// LAN ends an attempt whose last auth form was refused (`Flow::Stop`).
pub const BLE_AUTH_ENDED: &str = "the Bluetooth sign-in ended without the unit taking a form";

struct Pending {
    command: Command,
    number: u32,
    data: Value,
    deadline: Instant,
    attempts: u32,
}

struct Retry {
    command: Command,
    data: Value,
    at: Instant,
    attempts: u32,
}

/// One prepared `ApiAuthenticate` form of the Bluetooth walk: the wire data
/// and what it means. The LAN and the Bluetooth walk build their forms from
/// the one list (`lan::auth_commands`), so the two cannot drift apart.
#[derive(Clone)]
pub struct AuthForm {
    /// The `10001` body: encrypted under a comm key or plain JSON.
    pub data: Value,
    /// The comm key the session talks under once this form is accepted.
    pub key: [u8; 32],
    /// The form's label for the log (never the key itself).
    pub label: &'static str,
    /// The comm-key source the label names (`static`, `profile`,
    /// `factory-null`), for the log.
    pub key_label: &'static str,
}

/// The Bluetooth authentication walk's state: every prepared form, in
/// order, and how many went out. The walk replaces the one plaintext
/// fallback the Bluetooth diagnostic used to queue: a refusal or a
/// no-answer puts the next form at the front, and the last form's ends the
/// walk — with no CoAP re-provisioning over Bluetooth, there is nothing
/// else to try.
struct AuthWalk {
    forms: Vec<AuthForm>,
    /// The form in flight: `forms[tried]`.
    tried: usize,
}

#[derive(Default)]
struct Heartbeat {
    last: Option<Instant>,
    missed: u32,
    /// Silence only counts on a unit that has answered before.
    answered: bool,
}

/// What the session owes the unit about arming: ONE command per intent (a
/// change of what is wanted, the user's ARM, or the post-shot re-arm), then
/// done. Nothing is sent again while the unit is in the wanted state, whatever
/// it does by itself later. The official app's rule: commands are not
/// re-sent per tick or polled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArmIntent {
    want: bool,
    phase: IntentPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IntentPhase {
    /// To send; `attempt` is the number of this try (1 to [`MAX_ATTEMPTS`]).
    Todo { attempt: u8 },
    /// Sent at `at`, waiting for the unit's result or event.
    Sent { at: Instant, attempt: u8 },
    /// The unit is in the wanted state.
    Done,
    /// Refused, or not confirmed after the retry: nothing more is sent.
    Stopped,
}

pub struct Session {
    desired: Desired,
    handshake: VecDeque<(Command, Value)>,
    pending: Option<Pending>,
    retry: Option<Retry>,
    number: u32,
    armed: bool,
    in_session: bool,
    /// When the previous connection was lost while `in_session`, send one
    /// `EndSession` (10003) after auth and before `10008` on this connection.
    end_stale_session: bool,
    /// Data of the last `SetSessionInfo` and `ConfigureSleep`.
    info_sent: Option<Value>,
    club_sent: Option<String>,
    sleep_sent: Option<Value>,
    /// Arming failed or the unit asked for a rest; wait for the user.
    held: bool,
    /// The Arm or Disarm the session owes the unit: one command per intent
    /// (see [`ArmIntent`]), never repeated while the unit is in the wanted
    /// state, whatever it does by itself later.
    intent: Option<ArmIntent>,
    /// When the "unit did it by itself" line was last written.
    last_self_note: Option<Instant>,
    /// When the queued-Disarm decision line was last written. The send has
    /// its own line in [`Self::intent_sent`], so this gap only throttles the
    /// decision line: a toggle storm must not spam the log.
    last_self_queued: Option<Instant>,
    /// A self-arm Disarm is queued but not sent yet: the decision line
    /// belongs to [`Self::decide_self_arm`], the send line to
    /// [`Self::intent_sent`]. Cleared wherever a queued Disarm stops being
    /// the session's next command.
    self_arm_queued: bool,
    /// The rate limit for disarming a unit that arms itself while disarmed
    /// is wanted ([`crate::launch_monitor::mlm::self_arm`]).
    self_arm: SelfArmGuard,
    /// The unit armed itself inside the gap: ask again when it has passed,
    /// if it is still armed.
    self_arm_recheck: bool,
    /// The unit told us it went to sleep (event 2010) or is switching off
    /// (2011). Cleared by any command it accepts, by `2007`/`2001` showing
    /// it up, and when the wake goes out.
    sleeping: bool,
    /// The opt-in read-only sleep query (`MLM2PRO_QUERY_SLEEP=1`): asked
    /// once per session, never written.
    query_sleep: bool,
    sleep_queried: bool,
    /// The attempt of the current Arm intent a wake was sent for.
    woken_attempt: Option<u8>,
    /// The current Arm intent started with a wake: every later attempt gets
    /// one too (three wakes at most, like the three attempts).
    woke_for_intent: bool,
    /// The unit's first reported state of this session was looked at (see
    /// [`Self::check_start_state`]): later changes are the unit's own doing.
    start_state_seen: bool,
    /// Lines for the log, handed out by [`Session::tick`]: INFO unless the
    /// flag says warning.
    notes: Vec<(bool, String)>,
    processing: Option<Instant>,
    club_data: Option<(ClubParameters, Instant)>,
    /// The shot waiting for its club data: payload, the deadline it goes out
    /// at, and when the unit's shot event arrived (the send log).
    shot: Option<(ShotParameters, Instant, Instant)>,
    /// When the last shot went out without waiting for club data: club data
    /// arriving within [`CLUB_DATA_AGE`] belongs to it.
    last_sent_at: Option<Instant>,
    heartbeat: Heartbeat,
    /// The Bluetooth authentication walk ([`Session::set_auth_walk`]): the
    /// prepared forms, the one in flight, and whether it is still running.
    /// `None` when the session has no walk — the LAN task walks its own key
    /// forms, and a session without forms carries on as before.
    auth_walk: Option<AuthWalk>,
    /// The Bluetooth authentication ended without the unit taking any form
    /// (every form refused or unanswered, or none prepared): the session
    /// setup and the arm commands would only be refused with code 2, so
    /// nothing more goes out and the ended attempt stays logged-only, with
    /// no popup.
    auth_failed: bool,
    /// The ended-attempt line waits for the first tick:
    /// [`Session::set_auth_walk`] can stop the auth before the link task
    /// runs, and the line goes out through the output stream like every
    /// other (logged only, no popup).
    auth_notice_pending: bool,
    /// The last command the unit refused, with its code; the trace's
    /// session-setup failure line names it. The authentication refusal is
    /// the trace's own step, so it is not recorded here.
    last_failed: Option<(Command, i32)>,
    /// The active session comm key: the static Bluetooth key by default, the
    /// licence's (or profile's) on TCP once the LAN task sets it
    /// ([`Session::set_comm_key`]). Encrypts 10008/10011/10021 and opens
    /// encrypted answers.
    comm_key: [u8; 32],
    /// Which key material `comm_key` is, for the log only (`static`,
    /// `factory-null` or `profile`; never the key itself).
    comm_key_label: &'static str,
    /// Whether the one code-14 retry under the factory-null `COMM_KEY` was
    /// spent (see [`Session::key_fallback`]).
    key_fallback_used: bool,
    /// Whether the transport (LAN) runs its own `APIAuthenticate` walk, so
    /// [`Session::key_fallback`] must not hijack `10001`.
    external_auth_walk: bool,
    /// A shorter wait for `SetDeviceTime` (6000), which the LAN sets: right
    /// after the CoAP exchange the unit may stay silent on it while it
    /// answers `10001` at once.
    clock_wait: Option<Duration>,
    /// The partner id the handshake announced (`SetPartnerId`), kept for a
    /// re-provisioning handshake.
    partner_id: Option<String>,
    /// The last ball view (`2025` / `9045`), so repeats send nothing.
    ball: Option<BallAlignment>,
    /// Ball Detected / Ready as last reported; `None` until the unit sends
    /// a ball view (older firmware never does).
    ball_ready: Option<bool>,
    /// The last tilt (`2034` / `9053`), so repeats send nothing.
    tilt: Option<Tilt>,
    /// The unit saw a swing since it was last armed: its next disarm is the
    /// post-shot auto-disarm, after which it may be armed again at once.
    shot_since_arm: bool,
    /// Camera stream commands (`10009`/`10010`) with their camera id, in
    /// request order. Each goes out once the unit's arm state allows it
    /// ([`camera_command_allowed`]).
    cameras: VecDeque<(Command, u8)>,
}

/// The `SetDeviceTime` (6000) payload. The unit answers the old FW4.x
/// date-parts shape with error 1 "key 'epoch' not found" (2026-12-20 log,
/// XPRO FW 1.12.7), so it wants a Unix epoch. The vendor notes do not
/// document the field — 6000 is `enc=0`, fire-and-forget with
/// `expectedEvents=[]` — and Unix seconds UTC is the inference: a wrong
/// unit would show up as a wrong unit clock, never as a broken session.
fn device_time_payload(epoch_seconds: i64) -> Value {
    json!({ "epoch": epoch_seconds })
}

/// The handshake commands the session path and the Wi-Fi join path both run
/// before their own first command: the unit's time, the partner id, the
/// device info. The protocol runs the same three before ConnectNetwork;
/// the session adds CheckBattery.
/// One builder, so the two paths cannot drift apart.
///
/// `ApiAuthenticate` (10001) runs AFTER these — `SetDeviceTime` always
/// precedes V3 `APIAuthenticate`, because the
/// encrypted auth payload embeds the UTC `TS` — which [`Session::append_handshake`]
/// queues behind them, ahead of the session setup.
pub(crate) fn prejoin_handshake(peer_id: Option<String>) -> Vec<(Command, Value)> {
    // XPRO FW 1.12.7 wants a Unix epoch for 6000; `timestamp()` is UTC
    // seconds since 1970 whatever the local zone.
    let time = device_time_payload(chrono::Utc::now().timestamp());
    let mut handshake = vec![(Command::SetDeviceTime, time)];
    if let Some(id) = peer_id {
        handshake.push((Command::SetPartnerId, json!({ "PartnerId": id })));
    }
    handshake.push((Command::GetDeviceInfo, Value::Null));
    handshake
}

impl Session {
    pub fn new(desired: Desired, peer_id: Option<String>) -> Self {
        let partner_id = peer_id.clone();
        let mut handshake: VecDeque<(Command, Value)> = prejoin_handshake(peer_id).into();
        handshake.push_back((Command::CheckBattery, Value::Null));
        let wants_armed = desired.armed;
        Self {
            desired,
            handshake,
            pending: None,
            retry: None,
            number: 0,
            armed: false,
            in_session: false,
            end_stale_session: false,
            info_sent: None,
            club_sent: None,
            sleep_sent: None,
            held: false,
            // Born wanting the unit armed: that is the first intent.
            intent: wants_armed.then_some(ArmIntent {
                want: true,
                phase: IntentPhase::Todo { attempt: 1 },
            }),
            last_self_note: None,
            last_self_queued: None,
            self_arm_queued: false,
            self_arm: SelfArmGuard::default(),
            self_arm_recheck: false,
            sleeping: false,
            query_sleep: false,
            sleep_queried: false,
            woken_attempt: None,
            woke_for_intent: false,
            start_state_seen: false,
            notes: Vec::new(),
            processing: None,
            club_data: None,
            shot: None,
            last_sent_at: None,
            heartbeat: Heartbeat::default(),
            auth_walk: None,
            auth_failed: false,
            auth_notice_pending: false,
            last_failed: None,
            comm_key: protocol::comm_seed().unwrap_or([0u8; 32]),
            comm_key_label: "static",
            key_fallback_used: false,
            external_auth_walk: false,
            clock_wait: None,
            partner_id,
            ball: None,
            ball_ready: None,
            tilt: None,
            shot_since_arm: false,
            cameras: VecDeque::new(),
        }
    }

    /// Ask for one camera stream to start or stop. A newer request for the
    /// same camera replaces one still waiting.
    pub fn request_camera(&mut self, start: bool, camera_id: u8) {
        self.cameras.retain(|(_, id)| *id != camera_id);
        let command = if start {
            Command::StartCameraStream
        } else {
            Command::StopCameraStream
        };
        self.cameras.push_back((command, camera_id));
    }

    /// The ball position video's impact camera. Every camera start may go
    /// out armed on FW 6 now ([`camera_command_allowed`]), so this is the
    /// plain request.
    pub fn request_ball_view_camera(&mut self, start: bool) {
        self.request_camera(start, CAMERA_DISARMED);
    }

    /// [`camera_command_allowed`] in the unit's current arm state.
    fn camera_allowed(&self, command: Command, camera_id: u8) -> bool {
        camera_command_allowed(command, camera_id, self.armed)
    }

    fn note(&mut self, text: impl Into<String>) {
        self.notes.push((false, text.into()));
    }

    /// A new intent: the desired arm state changed, or the user asked again.
    /// A unit that is in the wanted state needs no command.
    fn start_intent(&mut self, want: bool) {
        // A new intent replaces whatever was queued, guard-queued or not:
        // the guard's send line only belongs to its own Disarm going out.
        self.self_arm_queued = false;
        self.woken_attempt = None;
        self.woke_for_intent = false;
        // A command for the opposite state still on its way (ARM clicked, then
        // DISARM) needs its own command even though the unit is not there yet.
        let opposite_on_its_way = self.intent.is_some_and(|i| {
            i.want != want && matches!(i.phase, IntentPhase::Todo { .. } | IntentPhase::Sent { .. })
        });
        self.intent = (self.armed != want || opposite_on_its_way).then_some(ArmIntent {
            want,
            phase: IntentPhase::Todo { attempt: 1 },
        });
    }

    /// The first state the unit reports in a session. A unit that is armed
    /// (State 4; a shot in progress is State 5 and left alone) while the app
    /// wants it disarmed gets ONE disarm intent. Later self-arm changes go
    /// through the rate-limited FW 6 guard ([`Self::decide_self_arm`]), not
    /// an intent per event.
    fn check_start_state(&mut self, params: &DeviceParams) {
        if self.start_state_seen || params.state.is_none() {
            return;
        }
        self.start_state_seen = true;
        if params.state == Some(protocol::DEVICE_STATE_ARMED) && !self.desired.armed && !self.armed
        {
            self.mark_armed();
            self.note("unit was already armed at session start; disarming once");
            self.start_intent(false);
        }
    }

    /// The command of an intent still to send; its attempt number.
    fn intent_todo(&self, want: bool) -> Option<u8> {
        match self.intent {
            Some(ArmIntent {
                want: w,
                phase: IntentPhase::Todo { attempt },
            }) if w == want => Some(attempt),
            _ => None,
        }
    }

    /// The unit is (now) in the state the intent wants: the intent is done,
    /// whether the command's result or the unit's event said so.
    fn confirm_intent(&mut self, armed: bool) -> bool {
        match self.intent {
            Some(intent) if intent.want == armed && intent.phase != IntentPhase::Done => {
                // The unit's own event completed the queued Disarm: nothing
                // is sent, so the guard's send line must not fire later.
                self.self_arm_queued = false;
                self.intent = Some(ArmIntent {
                    want: armed,
                    phase: IntentPhase::Done,
                });
                true
            }
            _ => false,
        }
    }

    /// The unit's arm state changed by its own event. What the session asked
    /// for is confirmed; the shot rule arms again once; an armed unit while
    /// disarmed is wanted goes through the rate-limited FW 6 guard
    /// ([`Self::decide_self_arm`]); anything else is the unit's own doing:
    /// logged (at most every [`SELF_NOTE_GAP`]) and left as it is.
    fn unit_changed(&mut self, armed: bool, after_shot: bool, now: Instant) {
        if !armed {
            self.self_arm.unit_disarmed(now);
        }
        if self.confirm_intent(armed) {
            return;
        }
        if !armed && after_shot && self.desired.armed {
            // The one exception: the unit disarms itself after a shot and
            // the simulator still wants it armed. One Arm per shot.
            self.start_intent(true);
            return;
        }
        // An opposite intent still on its way is not "by itself".
        if self.intent.is_some_and(|i| {
            matches!(i.phase, IntentPhase::Todo { .. } | IntentPhase::Sent { .. })
                && i.want != armed
        }) {
            return;
        }
        // A FW 6 unit that arms itself while disarmed is wanted gets a
        // rate-limited Disarm; a user/simulator ARM (`desired.armed`) wins.
        if armed && !self.desired.armed {
            self.decide_self_arm(now);
            return;
        }
        if self
            .last_self_note
            .is_some_and(|at| now.saturating_duration_since(at) < SELF_NOTE_GAP)
        {
            return;
        }
        self.last_self_note = Some(now);
        self.note(format!(
            "unit {} itself (not requested); leaving it as is",
            if armed { "armed" } else { "disarmed" }
        ));
    }

    /// The unit is armed and disarmed is wanted: Disarm now, wait for the gap
    /// (the unit sends no periodic state here, so [`Self::tick`] asks again),
    /// or give up after the cap.
    fn decide_self_arm(&mut self, now: Instant) {
        self.self_arm_recheck = false;
        match self.self_arm.unit_armed_itself(now) {
            SelfArmAction::Disarm => {
                // Truthful log: here the Disarm is only queued — a blocked
                // pipeline may never send it and the unit's own 2008 may
                // complete it — so the decision line says queued, throttled
                // like [`SELF_NOTE_GAP`]; the send is logged in
                // [`Self::intent_sent`].
                if !self
                    .last_self_queued
                    .is_some_and(|at| now.saturating_duration_since(at) < SELF_NOTE_GAP)
                {
                    self.last_self_queued = Some(now);
                    self.note("unit armed itself (not requested); disarm queued");
                }
                self.start_intent(false);
                // The send line belongs only while this Disarm is actually
                // the session's pending command.
                self.self_arm_queued = self
                    .intent
                    .is_some_and(|i| !i.want && matches!(i.phase, IntentPhase::Todo { .. }));
            }
            SelfArmAction::Wait => self.self_arm_recheck = true,
            SelfArmAction::GiveUp => self
                .notes
                .push((true, self_arm::GIVE_UP_WARNING.to_string())),
            SelfArmAction::Quiet => {}
        }
    }

    /// The intent's command was refused for good: no retry.
    fn stop_intent(&mut self, want: bool) {
        if self.intent.is_some_and(|i| i.want == want) {
            // A stopped intent never goes out: the guard's send line, if
            // this was its queued Disarm, must not fire later.
            self.self_arm_queued = false;
            self.intent = Some(ArmIntent {
                want,
                phase: IntentPhase::Stopped,
            });
        }
    }

    /// An intent that waits for a state the unit is in already is done.
    fn settle_intent(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| matches!(p.command, Command::Arm | Command::Disarm))
        {
            return;
        }
        if let Some(intent) = self.intent {
            if matches!(intent.phase, IntentPhase::Todo { .. }) && self.armed == intent.want {
                // Settled without going out: the guard's send line, if
                // this was its queued Disarm, must not fire later.
                self.self_arm_queued = false;
                self.intent = Some(ArmIntent {
                    want: intent.want,
                    phase: IntentPhase::Done,
                });
            }
        }
    }

    /// The Arm or Disarm of the intent just went out.
    fn intent_sent(&mut self, command: Command, now: Instant) {
        let want = command == Command::Arm;
        let attempt = self.intent_todo(want).unwrap_or(1);
        self.intent = Some(ArmIntent {
            want,
            phase: IntentPhase::Sent { at: now, attempt },
        });
        if !want && attempt == 1 {
            // Every Disarm counts against the self-arm cap and gap.
            self.self_arm.note_sent(now);
            if std::mem::take(&mut self.self_arm_queued) {
                self.note("self-arm guard: DisarmDevice sent");
            }
        }
        if attempt == 1 {
            self.note(if want {
                "Arm sent by the session (desired: armed)"
            } else {
                "Disarm sent by the session (desired: disarmed)"
            });
        }
    }

    /// An Arm or Disarm that nothing confirmed within [`CONFIRM_WAIT`]: sent
    /// again, up to [`MAX_ATTEMPTS`] in all (BUSY retries share that budget),
    /// then a warning and no more. A superseded intent is not looked at: the
    /// newer one replaced it.
    fn intent_timeout(&mut self, now: Instant, out: &mut Vec<Output>) {
        let Some(ArmIntent {
            want,
            phase: IntentPhase::Sent { at, attempt },
        }) = self.intent
        else {
            return;
        };
        if now.saturating_duration_since(at) < CONFIRM_WAIT {
            return;
        }
        let name = if want { "ARM" } else { "DISARM" };
        let command = if want { Command::Arm } else { Command::Disarm };
        // The unanswered command is dropped so that the retry can go out.
        self.pending.take_if(|p| p.command == command);
        if attempt >= MAX_ATTEMPTS {
            self.intent = Some(ArmIntent {
                want,
                phase: IntentPhase::Stopped,
            });
            out.push(Output::Warn("unit did not confirm Arm/Disarm".to_string()));
            if want {
                out.push(notice(
                    "The launch monitor did not get ready. Click ARM to try again.",
                ));
            }
        } else {
            let next = attempt + 1;
            self.intent = Some(ArmIntent {
                want,
                phase: IntentPhase::Todo { attempt: next },
            });
            out.push(Output::Info(format!(
                "{name} not confirmed after 10 s; retrying ({next}/{MAX_ATTEMPTS})"
            )));
        }
    }

    /// The first camera command the arm state allows, taken off the queue.
    fn next_camera_command(&mut self) -> Option<(Command, Value)> {
        let index = self.cameras.iter().position(|(command, id)| {
            self.camera_allowed(*command, *id) && camera_session_ready(*command, self.in_session)
        })?;
        let (command, id) = self.cameras.remove(index)?;
        Some((command, json!({ "CameraId": id })))
    }

    /// The unit is armed, by its own event or the arm command's answer.
    fn mark_armed(&mut self) {
        self.armed = true;
        self.shot_since_arm = false;
    }

    /// Cap the wait for the clock command's answer (see the field).
    pub fn set_clock_wait(&mut self, wait: Duration) {
        self.clock_wait = Some(wait);
    }

    fn wait_for(&self, command: Command) -> Duration {
        match (command, self.clock_wait) {
            (Command::SetDeviceTime, Some(wait)) => wait.min(command.timeout()),
            _ => command.timeout(),
        }
    }

    /// The active session comm key (see the field).
    pub fn set_comm_key(&mut self, key: [u8; 32], label: &'static str) {
        self.comm_key = key;
        self.comm_key_label = label;
    }

    /// Tell the session that the transport runs its own `APIAuthenticate`
    /// walk (LAN), so code-14 [`Session::key_fallback`] skips `10001`.
    pub fn set_external_auth_walk(&mut self, external: bool) {
        self.external_auth_walk = external;
    }

    #[cfg(test)]
    pub fn comm_key(&self) -> [u8; 32] {
        self.comm_key
    }

    /// Queue a re-provisioning handshake in front of everything else: the
    /// unit's clock (`6000`), the partner id (`4029`, completing on `9040`)
    /// and then `auth` (`10001`) — the protocol sets the partner id and the
    /// clock before `APIAuthenticate` on a new connection. The commands are numbered after everything sent so
    /// far, so no old answer can be mistaken for theirs.
    pub fn push_reprovision_handshake(&mut self, auth: Value) {
        self.push_handshake_front(Command::ApiAuthenticate, auth);
        let steps = prejoin_handshake(self.partner_id.clone());
        for (command, data) in steps.into_iter().rev() {
            if command != Command::GetDeviceInfo {
                self.push_handshake_front(command, data);
            }
        }
    }

    /// Forget what the session setup already sent, so the setup runs again
    /// after a recovery: the unit was re-provisioned and the settings that
    /// were refused (or lost) are sent anew.
    pub fn redo_setup(&mut self) {
        self.info_sent = None;
        self.club_sent = None;
        self.sleep_sent = None;
        self.in_session = false;
        self.armed = false;
        self.held = false;
        // A fresh setup pass: any guard-queued Disarm is no longer the
        // session's next command.
        self.self_arm_queued = false;
        // A new session: the unit is armed again if the simulator wants it.
        self.intent = self.desired.armed.then_some(ArmIntent {
            want: true,
            phase: IntentPhase::Todo { attempt: 1 },
        });
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    pub fn is_in_session(&self) -> bool {
        self.in_session
    }

    /// Ask the session to send one `EndSession` (10003) after auth and before
    /// `10008` to clear a stale session left by an unexpected link loss.
    pub fn set_end_stale_session(&mut self, end_stale: bool) {
        self.end_stale_session = end_stale;
    }

    /// Whether an ARM is wanted: the driver's arm state as the session last
    /// saw it ([`Session::set_desired`]). The LAN's session-setup step ends
    /// differently for a unit that was never asked to arm.
    pub fn wants_arm(&self) -> bool {
        self.desired.armed
    }

    /// The last command the unit refused, with its code, for the trace's
    /// session-setup line. `None` while nothing was refused.
    pub fn last_failed(&self) -> Option<(Command, i32)> {
        self.last_failed
    }

    pub fn is_processing_shot(&self) -> bool {
        self.processing.is_some()
    }

    /// Turn the one read-only `GetSleepConfiguration` on for this session.
    pub fn set_query_sleep(&mut self, on: bool) {
        self.query_sleep = on;
    }

    pub fn is_setting_up(&self) -> bool {
        !self.handshake.is_empty()
    }

    /// Ball Detected / Ready from the unit's ball view; `None` until the
    /// unit sends one (firmware without `2025`/`9045`).
    pub fn ball_ready(&self) -> Option<bool> {
        self.ball_ready
    }

    /// The balls the unit sees, from its last ball view (0 without one).
    pub fn active_balls(&self) -> u32 {
        self.ball.as_ref().map_or(0, |ball| ball.active_balls)
    }

    /// A ball view (`2025` / `9045`): send the view and Ball Detected / Ready
    /// only when they changed, so the ~1 Hz stream stays quiet.
    fn ball_alignment(&mut self, data: &Value, out: &mut Vec<Output>) {
        let ball = BallAlignment::parse(data);
        if self.ball.as_ref() != Some(&ball) {
            self.ball = Some(ball.clone());
            out.push(Output::Alignment(ball.clone()));
        }
        let ready = ball.is_ready();
        if self.ball_ready != Some(ready) {
            self.ball_ready = Some(ready);
            out.push(Output::BallReady(ready));
        }
    }

    /// A hitting-area sample (`2034` / `9053`): the coordinates go on every
    /// time (the trace reads them only with verbose diagnostics), the tilt
    /// only when it changed.
    fn hitting_area(&mut self, data: &Value, out: &mut Vec<Output>) {
        let position = BallPosition::parse(data);
        if let Some(tilt) = position.tilt {
            if self.tilt != Some(tilt) {
                self.tilt = Some(tilt);
                out.push(Output::TiltChanged(tilt));
            }
        }
        out.push(Output::BallPosition(position));
    }

    pub fn set_desired(&mut self, desired: Desired) {
        let asked_again = desired.arm_requests != self.desired.arm_requests;
        if asked_again || (desired.armed && !self.desired.armed) {
            self.held = false;
        }
        let changed = asked_again || desired.armed != self.desired.armed;
        if changed {
            self.self_arm.reset();
        }
        let want = desired.armed;
        self.desired = desired;
        // One command per intent: only a change of what is wanted (or the
        // user's repeated ARM) starts one.
        if changed {
            self.start_intent(want);
        }
    }

    /// The round-ended cancel ([`LinkCommand::CancelPendingArm`](super::link::LinkCommand::CancelPendingArm)):
    /// a retried ARM is dropped so the unit is not armed after the round
    /// ended; the desired state already stops a new ARM being issued. An ARM
    /// in flight is left alone: were the unit to confirm it, the desired
    /// unarmed state walks it back to disarmed again.
    pub fn cancel_pending_arm(&mut self) {
        if self
            .retry
            .as_ref()
            .is_some_and(|r| r.command == Command::Arm)
        {
            self.retry = None;
        }
    }

    /// Commands sent after the whole handshake, for a transport that must
    /// authenticate before the session setup: `SetDeviceTime` (6000) runs
    /// before V3 `APIAuthenticate` (10001), because
    /// the encrypted auth payload embeds the UTC `TS` — the unit's clock
    /// must already be set. Appending keeps that order: the prejoin
    /// commands and `CheckBattery` first, the new commands next, and the
    /// session setup ([`Desired`], from `SetSessionInfo` 10008 on) only
    /// once the handshake is empty. They are numbered and answered like
    /// any other.
    pub fn append_handshake(&mut self, commands: Vec<(Command, Value)>) {
        self.handshake.extend(commands);
    }

    /// Put a command back at the front of the handshake, e.g. to retry
    /// authentication once with other key material after a refusal. By
    /// then the clock is already synced, so the front is the right place.
    pub fn push_handshake_front(&mut self, command: Command, data: Value) {
        self.handshake.push_front((command, data));
    }

    /// Start the Bluetooth authentication walk: every prepared form,
    /// likeliest first (the cloud profile's keys, then the factory null
    /// licence's — [`lan::auth_commands`]' one list). The first goes out
    /// through the handshake like any command; a refusal or a no-answer
    /// puts the next one at the front, and the last form's ends the walk.
    /// With no forms there is nothing to authenticate with — Bluetooth has
    /// no CoAP re-provisioning — so the session stops its auth at once with
    /// [`Output::Lost`] instead of sending an arm command the unit would
    /// only refuse with code 2 — logged-only, no popup.
    pub fn set_auth_walk(&mut self, forms: Vec<AuthForm>) {
        if forms.is_empty() {
            self.stop_auth();
            self.auth_notice_pending = true;
            return;
        }
        self.auth_failed = false;
        let first = forms[0].clone();
        self.auth_walk = Some(AuthWalk { forms, tried: 0 });
        self.append_handshake(vec![(Command::ApiAuthenticate, first.data)]);
    }

    /// Authentication is over for good without the unit taking a form: the
    /// session setup and the arm commands would only be refused (code 2),
    /// so nothing more goes out. The ended-attempt line goes out with the
    /// next tick ([`auth_notice_pending`](Self::auth_notice_pending)) or with
    /// the caller's own outputs, logged-only with no popup.
    fn stop_auth(&mut self) {
        self.auth_walk = None;
        self.auth_failed = true;
    }

    /// One form of the Bluetooth walk was refused — or went unanswered: the
    /// next one goes to the front of the handshake; the last form's ends the
    /// walk, and the session with it. `refusal` is the unit's code, or
    /// `None` for a no-answer.
    fn advance_auth_walk(&mut self, refusal: Option<i32>, out: &mut Vec<Output>) {
        let Some(walk) = self.auth_walk.as_mut() else {
            return;
        };
        let why = match refusal {
            Some(code) => format!(
                "the unit refused it (code {code}, {})",
                protocol::error_text(code)
            ),
            None => "the unit did not answer it".to_string(),
        };
        if walk.tried + 1 < walk.forms.len() {
            walk.tried += 1;
            let next = walk.forms[walk.tried].clone();
            out.push(Output::Log(format!(
                "the Bluetooth authentication walk: {why}; trying {}",
                next.label
            )));
            self.push_handshake_front(Command::ApiAuthenticate, next.data);
        } else {
            self.stop_auth();
            out.push(Output::Log(format!(
                "the Bluetooth authentication walk: {why}, and the unit took no \
                 other form; the session stops here"
            )));
            // The attempt ends, as on the LAN: the link task closes it and
            // the driver's reconnect takes over. No popup, only the log.
            out.push(Output::Lost(BLE_AUTH_ENDED));
        }
    }

    /// Continue the command numbering after commands the transport already
    /// sent on its own, e.g. a device query before the session started.
    pub fn resume_numbering_at(&mut self, next: u32) {
        self.number = next.saturating_sub(1);
    }

    /// The next command to send, if it is time for one.
    pub fn next_message(&mut self, now: Instant) -> Option<Vec<u8>> {
        self.settle_intent();
        if self.pending.is_some() {
            return None;
        }
        let (command, data, attempts) = match &self.retry {
            Some(retry) if now < retry.at => return None,
            Some(_) => {
                let retry = self.retry.take()?;
                (retry.command, retry.data, retry.attempts)
            }
            None => {
                let (command, data) = match self.handshake.front() {
                    Some(step) => step.clone(),
                    None => match self.next_camera_command() {
                        Some(step) => step,
                        None => {
                            let step = self.wanted()?;
                            if matches!(step.0, Command::Arm | Command::Disarm) {
                                self.intent_sent(step.0, now);
                            }
                            if step.0 == Command::GetSleep {
                                self.sleep_queried = true;
                            }
                            if step.0 == Command::Wake {
                                self.woken_attempt = self.intent_todo(true);
                                self.woke_for_intent = true;
                                self.sleeping = false;
                                self.note("Wake sent: the unit was asleep");
                            }
                            step
                        }
                    },
                };
                (command, data, 1)
            }
        };
        self.number += 1;
        let message = protocol::encode_with_key(command, self.number, &data, &self.comm_key);
        // The wake is fire-and-forget: the unit never answers it, so nothing
        // waits for it and the Arm follows at once.
        if command == Command::Wake {
            return Some(message);
        }
        self.pending = Some(Pending {
            command,
            number: self.number,
            data,
            deadline: now + self.wait_for(command),
            attempts,
        });
        Some(message)
    }

    /// The message went out whole — every Bluetooth packet of it was
    /// written. The unit can only answer once it holds the whole message,
    /// so the wait starts now, not when the first packet left: a 1414-byte
    /// `10001` is 57 packets, and over Bluetooth the write itself takes
    /// seconds (the 2026-12-22 log gave it its whole 15 s before the first
    /// packet had landed).
    pub fn note_message_written(&mut self, now: Instant) {
        let command = match &self.pending {
            Some(pending) => pending.command,
            None => return,
        };
        let deadline = now + self.wait_for(command);
        if let Some(pending) = self.pending.as_mut() {
            pending.deadline = deadline;
        }
    }

    /// The command that brings the unit closer to [`Desired`].
    fn wanted(&self) -> Option<(Command, Value)> {
        // The Bluetooth authentication ended without the unit taking a
        // form: the session setup and the arm commands would only be
        // refused with code 2, so nothing more goes out.
        if self.auth_failed {
            return None;
        }
        if self.end_stale_session {
            return Some((Command::EndSession, Value::Null));
        }
        if self.query_sleep && !self.sleep_queried {
            return Some((Command::GetSleep, Value::Null));
        }
        let desired = &self.desired;
        if let Some((sleep, off)) = desired.sleep {
            let data = json!({ "SleepSec": sleep, "TurnOffSec": off });
            if self.sleep_sent.as_ref() != Some(&data) {
                return Some((Command::ConfigureSleep, data));
            }
        }
        if self.intent_todo(false).is_some() && self.armed {
            return Some((Command::Disarm, Value::Null));
        }
        let arming = self.intent_todo(true).is_some() && !self.armed && !self.held;
        // A camera start waiting for its arm state also needs the session
        // open, which the arm normally opens: open it without arming.
        let camera_wants_session = !self.held
            && self.cameras.iter().any(|(command, id)| {
                !camera_session_ready(*command, self.in_session)
                    && self.camera_allowed(*command, *id)
            });
        if !(arming || self.in_session || camera_wants_session) {
            return None;
        }
        let info = &desired.info;
        let data = json!({
            "BallType": info.ball_type, "SessionType": info.session_type,
            "Barometer": info.barometer, "Temperature": info.temperature,
            "Handedness": info.handedness,
        });
        if self.info_sent.as_ref() != Some(&data) {
            return Some((Command::SetSessionInfo, data));
        }
        if (arming || camera_wants_session) && !self.in_session {
            return Some((Command::StartSession, Value::Null));
        }
        if let Some(club) = &desired.club {
            if self.club_sent.as_ref() != Some(club) {
                return Some((Command::SetClub, json!({ "ClubType": club })));
            }
        }
        if arming {
            // A sleeping unit is woken first (never for a disarm, never when
            // it is not known to sleep): once before the first Arm, and
            // again before every retry of an intent that needed one.
            if let Some(attempt) = self.intent_todo(true) {
                let needs = if attempt == 1 {
                    self.sleeping
                } else {
                    self.woke_for_intent
                };
                if needs && self.woken_attempt != Some(attempt) {
                    return Some((Command::Wake, Value::Null));
                }
            }
        }
        arming.then_some((Command::Arm, Value::Null))
    }

    /// A command is done with, one way or the other. Failed settings are not
    /// repeated, or they would block arming for good. What counts as sent is the
    /// command's own data: [`Desired`] may have changed since.
    fn finish(&mut self, pending: &Pending, error: Option<i32>) {
        let ok = error.is_none();
        if let Some(code) = error.filter(|_| {
            !matches!(
                pending.command,
                Command::ApiAuthenticate | Command::EndSession
            )
        }) {
            self.last_failed = Some((pending.command, code));
        }
        match pending.command {
            Command::EndSession => {
                self.end_stale_session = false;
                // The unit's session is over, whatever it answered: a
                // `2006 State` that still said armed — the CheckBattery
                // answer of this very handshake can carry the stale
                // report — must not skip the arm the new session needs.
                self.armed = false;
                if self.desired.armed {
                    // The new session needs its arm, whatever was settled.
                    self.start_intent(true);
                }
            }
            Command::SetSessionInfo => self.info_sent = Some(pending.data.clone()),
            Command::SetClub => {
                self.club_sent = pending.data["ClubType"].as_str().map(str::to_string);
            }
            Command::ConfigureSleep => self.sleep_sent = Some(pending.data.clone()),
            // Even refused, do not ask again: the unit is told to arm anyway.
            Command::StartSession => self.in_session = true,
            Command::Arm => {
                if ok {
                    if !self.armed {
                        self.mark_armed();
                    }
                    self.confirm_intent(true);
                } else {
                    // A refusal other than BUSY (those were retried) stops
                    // the intent at once; the unit's own state decides later.
                    self.held = !self.armed;
                    self.stop_intent(true);
                }
            }
            // A refused disarm (e.g. "Device is shot processing") leaves the
            // unit armed: only a success or its `2008`/`2024` event clears it.
            Command::Disarm => {
                if ok {
                    self.armed = false;
                    self.confirm_intent(false);
                } else {
                    self.stop_intent(false);
                }
            }
            _ => {}
        }
        if self
            .handshake
            .front()
            .is_some_and(|(c, _)| *c == pending.command)
        {
            self.handshake.pop_front();
        }
    }

    fn command_result(&mut self, result: CommandResult, now: Instant, out: &mut Vec<Output>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if !protocol::result_matches(&result, pending.number, pending.command) {
            out.push(Output::Log(format!(
                "answer to another command: #{} (id {})",
                result.command_number, result.command_id
            )));
            self.pending = Some(pending);
            return;
        }
        let code = result.error_code;
        let arm_command = matches!(pending.command, Command::Arm | Command::Disarm);
        // An Arm or Disarm is retried only while its own intent is still the
        // current one, and only within the intent's budget of attempts.
        let intent_attempt = match self.intent {
            Some(ArmIntent {
                want,
                phase: IntentPhase::Sent { attempt, .. },
            }) if want == (pending.command == Command::Arm) => Some(attempt),
            _ => None,
        };
        if code == protocol::BUSY
            && pending.command != Command::EndSession
            && pending.attempts < BUSY_ATTEMPTS
            && (!arm_command || intent_attempt.is_some_and(|a| a < MAX_ATTEMPTS))
        {
            if let Some(attempt) = intent_attempt {
                self.intent = Some(ArmIntent {
                    want: pending.command == Command::Arm,
                    phase: IntentPhase::Sent {
                        at: now + BUSY_WAIT,
                        attempt: attempt + 1,
                    },
                });
            }
            self.retry = Some(Retry {
                command: pending.command,
                data: pending.data,
                at: now + BUSY_WAIT,
                attempts: pending.attempts + 1,
            });
            return;
        }
        if code == CODE_KEY_REJECTED {
            let previous = self.comm_key_label;
            // The walk replaces the one-shot key fallback: it would switch
            // the comm key mid-walk, and the form list already carries the
            // factory-null forms under their own keys.
            if self.auth_walk.is_none() {
                if let Some(retry) = self.key_fallback(&pending, now) {
                    out.push(Output::Log(format!(
                        "{} was refused with code 14 under the {previous} key - retrying once \
                         with the {} comm key",
                        pending.command.name(),
                        self.comm_key_label
                    )));
                    self.retry = Some(retry);
                    return;
                }
            }
        }
        // Without its result event the partner id is not accepted yet.
        if pending.command == Command::SetPartnerId && code == protocol::SUCCESS {
            self.pending = Some(pending);
            return;
        }
        let ok = code == protocol::SUCCESS
            || pending.command == Command::EndSession
            || (pending.command == Command::StartSession && code == protocol::IN_SESSION);
        if pending.command == Command::EndSession && code != protocol::SUCCESS {
            out.push(Output::Log(format!(
                "stale EndSession answered with code {code} ({}); continuing",
                protocol::error_text(code)
            )));
        }
        let auth_finished = (pending.command == Command::ApiAuthenticate)
            .then(|| Output::AuthFinished(ok, code, result.message.clone()));
        if ok {
            // The unit took a command: it is awake.
            self.sleeping = false;
            if let Some(finished) = auth_finished {
                out.push(finished);
            }
            match protocol::open_data_with(result.data, result.is_scrambled, &self.comm_key) {
                Ok(data) => self.command_data(pending.command, &data, out),
                Err(e) => out.push(Output::Log(format!("unreadable answer: {e:#}"))),
            }
        } else {
            let text = format!(
                "{} failed: {} (code {code}) {}",
                pending.command.name(),
                protocol::error_text(code),
                result.message.clone().unwrap_or_default()
            );
            let unit_message = result.message.unwrap_or_default();
            out.push(Output::Log(text));
            if let Some(finished) = auth_finished {
                out.push(finished);
            }
            // The LAN task retries authentication with other key material;
            // an activation notice there would be wrong.
            if protocol::needs_activation(code) && pending.command != Command::ApiAuthenticate {
                if matches!(code, 2 | 3) {
                    // The transport decides: the LAN task may recover once.
                    out.push(Output::NotSignedIn(pending.command, code));
                } else {
                    out.push(Output::Notice(ACTIVATION_NOTICE.to_string()));
                }
            } else if pending.command == Command::Arm {
                out.push(notice(protocol::arm_advice(code)));
            } else if pending.command == Command::StartCameraStream {
                let camera = camera_id_of(&pending.data).unwrap_or(CAMERA_ARMED);
                out.push(Output::CameraFailed(
                    camera,
                    // The unit's own words stay in the text: the monitor
                    // tells "not allowed in current state" (retried) from a
                    // real refusal.
                    if unit_message.trim().is_empty() {
                        format!(
                            "The camera did not start: {} (code {code})",
                            protocol::error_text(code)
                        )
                    } else {
                        format!(
                            "The camera did not start: {} (code {code}) - {}",
                            protocol::error_text(code),
                            unit_message.trim()
                        )
                    },
                ));
            }
        }
        self.finish(&pending, (!ok).then_some(code));
        // The Bluetooth walk: a real refusal of the form — the unit knows
        // the command but not these keys — puts the next form at the front;
        // the last form's refusal ends the walk, and the session with it.
        // 103/16 mean the unit does not use the command at all: the walk
        // ends and the session carries on. Accepted: the session talks
        // under that form's comm key, as on the LAN. (After `finish`: it
        // pops the handshake's front when it is the answered command.)
        if pending.command == Command::ApiAuthenticate && self.auth_walk.is_some() {
            if ok {
                if let Some(walk) = self.auth_walk.take() {
                    if let Some(accepted) = walk.forms.get(walk.tried) {
                        self.comm_key = accepted.key;
                        self.comm_key_label = accepted.key_label;
                        out.push(Output::Log(format!(
                            "the Bluetooth authentication walk accepted {}",
                            accepted.label
                        )));
                    }
                }
            } else if !protocol::auth_refusal_wants_plaintext(code) {
                self.auth_walk = None;
                out.push(Output::Log(format!(
                    "the unit refused the authentication with code {code} ({}): it does not \
                     use the command, so the walk ends",
                    protocol::error_text(code)
                )));
            } else {
                self.advance_auth_walk(Some(code), out);
            }
        }
    }

    /// Code 14 under the static Bluetooth key: a unit the CoAP upload
    /// re-keyed to the factory-null `COMM_KEY` no longer opens commands
    /// sealed with the static key. Once per session the key switches to the
    /// factory one and the refused command (10001, 10008, 10011, 10021) goes
    /// out again; the authentication body is rebuilt under the new key.
    fn key_fallback(&mut self, pending: &Pending, now: Instant) -> Option<Retry> {
        if self.key_fallback_used
            || (self.external_auth_walk && pending.command == Command::ApiAuthenticate)
            || !matches!(
                pending.command,
                Command::ApiAuthenticate
                    | Command::SetSessionInfo
                    | Command::ConfigureSleep
                    | Command::SetClub
            )
            || protocol::comm_seed().ok() != Some(self.comm_key)
        {
            return None;
        }
        let licence = crate::launch_monitor::mlm::ids::factory_null_licence().ok()?;
        let key = protocol::decode_comm_key(&licence.comm_key).ok()?;
        if key == self.comm_key {
            return None;
        }
        let data = if pending.command == Command::ApiAuthenticate {
            protocol::auth_body_encrypted(
                &licence.partner_id,
                &licence.api_key,
                &licence.secret_key,
                &key,
            )
            .ok()?
        } else {
            pending.data.clone()
        };
        self.key_fallback_used = true;
        self.comm_key = key;
        self.comm_key_label = "factory-null";
        Some(Retry {
            command: pending.command,
            data,
            at: now,
            attempts: 1,
        })
    }

    fn command_data(&mut self, command: Command, data: &Value, out: &mut Vec<Output>) {
        match command {
            Command::GetDeviceInfo => self.device_info(data, out),
            Command::GetSleep => out.push(Output::Info(protocol::sleep_answer_line(data))),
            Command::CheckBattery => {
                let params = DeviceParams::parse(data);
                self.check_start_state(&params);
                out.push(Output::Params(params));
            }
            _ => {}
        }
    }

    fn device_info(&mut self, data: &Value, out: &mut Vec<Output>) {
        let info = DeviceInfo::parse(data);
        if info == DeviceInfo::default() {
            return;
        }
        if info.is_older_than_v3() {
            out.push(Output::Unusable(
                "This does not seem to be an MLM2XPRO. Select the MLM2PRO in Settings instead."
                    .to_string(),
            ));
        }
        out.push(Output::Device(info));
    }

    /// Take a message, already taken out of its Bluetooth packets.
    pub fn on_message(&mut self, message: &[u8], now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let envelope = match protocol::decode_with(message, &self.comm_key) {
            Ok(envelope) => envelope,
            Err(e) => {
                out.push(Output::Log(format!("unreadable message: {e:#}")));
                return out;
            }
        };
        // Any message shows the link works.
        self.heartbeat.missed = 0;
        let routed = envelope.routed_event_id();
        let data = envelope.data;
        match routed {
            event::COMMAND_RESULT => match serde_json::from_value(data) {
                Ok(result) => self.command_result(result, now, &mut out),
                Err(e) => out.push(Output::Log(format!("unreadable command result: {e}"))),
            },
            event::SET_PARTNER_ID_RESULT => {
                if let Some(pending) = self.pending.take_if(|p| p.command == Command::SetPartnerId)
                {
                    self.finish(&pending, None);
                }
            }
            event::SLEEP_CONFIGURATION => {
                if let Some(pending) = self.pending.take_if(|p| p.command == Command::GetSleep) {
                    self.finish(&pending, None);
                }
                out.push(Output::Info(protocol::sleep_answer_line(&data)));
            }
            event::HEARTBEAT_SIGNAL => self.on_heartbeat(),
            event::DEVICE_INFO => self.device_info(&data, &mut out),
            event::DEVICE_PARAMS => {
                let params = DeviceParams::parse(&data);
                if params.state.is_some() {
                    self.sleeping = false;
                }
                self.check_start_state(&params);
                if params.is_armed_state() && self.desired.armed && !self.armed {
                    self.mark_armed();
                    self.confirm_intent(true);
                }
                out.push(Output::Params(params));
            }
            event::DEVICE_DISCONNECTED => out.push(Output::Lost("the unit hung up")),
            // The arm confirmation. It never starts shot processing.
            event::DEVICE_ARMED | event::DEVICE_ARMED_ALT => {
                self.sleeping = false;
                if !self.armed {
                    self.mark_armed();
                    self.unit_changed(true, false, now);
                }
            }
            // The disarm confirmation, also the unit's own disarm right after
            // every shot: the session must stop counting itself armed, or
            // the next shot is never armed for.
            event::DEVICE_DISARMED | event::DEVICE_DISARMED_ALT => {
                let was_armed = self.armed;
                let after_shot = self.shot_since_arm;
                self.armed = false;
                self.shot_since_arm = false;
                if was_armed {
                    self.unit_changed(false, after_shot, now);
                }
            }
            event::SHOT_TRIGGERED => {
                out.push(Output::Info("ShotTrigger (9043) received".into()));
                self.shot_since_arm = true;
                // The ball is gone; the next ball view sets it again. The
                // last view goes too, so the status says PLACE BALL (not
                // BALL FOUND from the ball just hit) until the unit's next
                // view arrives.
                if self.ball_ready == Some(true) {
                    self.ball_ready = Some(false);
                    out.push(Output::BallReady(false));
                }
                self.ball = None;
                self.flush_shot(now, &mut out);
                self.club_data = None;
                self.processing = Some(now + NO_READ_AFTER);
            }
            event::SHOT_PARAMETERS | event::SHOT_PARAMETERS_DATA => {
                self.shot_parameters(&data, now, &mut out)
            }
            event::CLUB_DATA | event::CLUB_DATA_PARAMETERS => {
                let parsed = ClubParameters::parse(&data).map(|club| (club, now));
                if self.shot.is_some() {
                    self.club_data = parsed;
                    self.flush_shot(now, &mut out);
                } else if !self.desired.wait_for_club
                    && self
                        .last_sent_at
                        .is_some_and(|at| now.saturating_duration_since(at) <= CLUB_DATA_AGE)
                {
                    // The shot went out at once; this is its club data.
                    // Update the stored shot — the simulator hears nothing.
                    if let Some((club, _)) = parsed {
                        out.push(Output::LateClub(club));
                    }
                } else {
                    // Held for the shot still to come (2 s/3 s windows).
                    self.club_data = parsed;
                }
            }
            event::SHOT_COMPLETED | event::SHOT_COMPLETED_DATA => self.flush_shot(now, &mut out),
            event::HITTING_AREA | event::HITTING_AREA_DATA => {
                self.hitting_area(&data, &mut out);
                out.push(Output::AlignmentFeed(data));
            }
            event::FILE_READY | event::FILE_READY_DATA => out.push(Output::FileReady(data)),
            event::BALL_ALIGNMENT | event::BALL_ALIGNMENT_DATA => {
                self.ball_alignment(&data, &mut out);
                out.push(Output::AlignmentFeed(data));
            }
            event::RTSP_STREAM_STARTED => out.push(Output::CameraStarted(data)),
            event::RTSP_STREAM_STOPPED => match camera_id_of(&data) {
                Some(camera) => out.push(Output::CameraStopped(camera)),
                None => out.push(Output::Log(format!(
                    "camera stop without a camera id: {data}"
                ))),
            },
            event::LOW_BATTERY => out.push(notice("The launch monitor's battery is low.")),
            event::CRITICAL_BATTERY => {
                self.hold(&mut out, "The launch monitor's battery is nearly empty.");
            }
            event::HEAT_WARNING => self.hold(&mut out, "The launch monitor is too hot."),
            event::SLEEP_MODE => {
                self.sleeping = true;
                self.hold(&mut out, "The launch monitor went to sleep.")
            }
            event::POWER_OFF_MODE => {
                self.sleeping = true;
                self.hold(&mut out, "The launch monitor is switching off.")
            }
            id => out.push(Output::Log(format!(
                "ignored event {id} ({})",
                envelope.event_name
            ))),
        }
        out
    }

    fn hold(&mut self, out: &mut Vec<Output>, text: &str) {
        self.held = true;
        out.push(notice(text));
    }

    fn shot_parameters(&mut self, data: &Value, now: Instant, out: &mut Vec<Output>) {
        self.processing = None;
        self.shot_since_arm = true;
        let shot = ShotParameters::parse(data);
        out.push(Output::Info(format!(
            "ShotParameters (9005) received and decoded (valid={:?})",
            shot.valid_shot
        )));
        if shot.valid_shot != Some(true) {
            out.push(Output::Log(format!("shot not valid: {data}")));
            out.push(notice("The launch monitor could not read that shot."));
            return;
        }
        self.flush_shot(now, out);
        self.shot = Some((shot, now + CLUB_DATA_WAIT, now));
        let club_known = self
            .club_data
            .is_some_and(|(_, at)| now.saturating_duration_since(at) < CLUB_DATA_AGE);
        if !club_known {
            self.club_data = None;
        }
        let complete = |s: &ShotParameters| s.attack_angle.is_some() && s.club_path.is_some();
        if !self.desired.wait_for_club {
            // No club wait: the shot goes out at once, whatever the club
            // data; club data still to come updates the stored shot.
            self.flush_shot(now, out);
            self.last_sent_at = Some(now);
        } else if club_known || self.shot.as_ref().is_some_and(|(s, _, _)| complete(s)) {
            self.flush_shot(now, out);
        }
    }

    fn flush_shot(&mut self, now: Instant, out: &mut Vec<Output>) {
        if let Some((shot, _, at)) = self.shot.take() {
            let club = self.club_data.take().map(|(club, _)| club);
            let elapsed = now.saturating_duration_since(at);
            out.push(Output::Shot(Box::new(shot), club, elapsed));
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out: Vec<Output> = std::mem::take(&mut self.notes)
            .into_iter()
            .map(|(warn, text)| {
                if warn {
                    Output::Warn(text)
                } else {
                    Output::Info(text)
                }
            })
            .collect();
        self.intent_timeout(now, &mut out);
        if self.self_arm_recheck {
            if self.armed && !self.desired.armed {
                // Only once nothing of ours is on its way.
                if self
                    .intent
                    .is_none_or(|i| matches!(i.phase, IntentPhase::Done | IntentPhase::Stopped))
                {
                    self.decide_self_arm(now);
                    out.extend(
                        std::mem::take(&mut self.notes)
                            .into_iter()
                            .map(|(warn, text)| {
                                if warn {
                                    Output::Warn(text)
                                } else {
                                    Output::Info(text)
                                }
                            }),
                    );
                }
            } else {
                self.self_arm_recheck = false;
            }
        }
        // The Bluetooth auth stopped before the link task ran (no forms
        // prepared): the attempt ends (logged only, no popup).
        if std::mem::take(&mut self.auth_notice_pending) {
            out.push(Output::Lost(BLE_AUTH_ENDED));
        }
        if self
            .shot
            .as_ref()
            .is_some_and(|(_, deadline, _)| now >= *deadline)
        {
            self.flush_shot(now, &mut out);
        }
        if self.processing.is_some_and(|at| now >= at) {
            self.processing = None;
            out.push(notice("No shot data arrived for that swing."));
        }
        if let Some(pending) = self.pending.take_if(|p| now >= p.deadline) {
            out.push(Output::Log(format!(
                "no answer to {}",
                pending.command.name()
            )));
            if pending.command == Command::Arm && !self.armed {
                out.push(notice(
                    "The launch monitor did not get ready. Click ARM to try again.",
                ));
            }
            if pending.command == Command::GetSleep {
                out.push(Output::Info(protocol::sleep_answer_line(&Value::Null)));
            }
            self.finish(&pending, Some(-1));
            // A silent 6000 never skips 4029 (SetPartnerId): 10001 on a
            // session with no registered partner id gets no answer at all.
            if pending.command == Command::ApiAuthenticate {
                out.push(Output::AuthTimedOut);
                // The walk treats a no-answer like a refusal: the next form
                // goes out, and the last form's timeout ends the walk. (After
                // `finish`: it pops the handshake's front.)
                if self.auth_walk.is_some() {
                    self.advance_auth_walk(None, &mut out);
                }
            }
        }
        out
    }

    /// Whether to write the heartbeat now.
    pub fn heartbeat_due(&mut self, now: Instant) -> bool {
        let due = self
            .heartbeat
            .last
            .is_none_or(|last| now >= last + HEARTBEAT_INTERVAL);
        if due {
            self.heartbeat.last = Some(now);
            self.heartbeat.missed = self.heartbeat.missed.saturating_add(1);
        }
        due
    }

    /// The unit answered a heartbeat.
    pub fn on_heartbeat(&mut self) {
        self.heartbeat.missed = 0;
        self.heartbeat.answered = true;
    }

    pub fn is_silent(&self) -> bool {
        self.heartbeat.answered && self.heartbeat.missed > MAX_MISSED_HEARTBEATS
    }

    /// `1003 DisconnectDevice` (`{"DeviceId": 0}`, as the FW 4.x handover
    /// teardown builds it), sent after the final commands and before `POPOPO`.
    pub fn disconnect_device_message(&mut self) -> Vec<u8> {
        self.number += 1;
        protocol::encode(
            Command::DisconnectDevice,
            self.number,
            &serde_json::json!({ "DeviceId": 0 }),
        )
    }

    /// Commands that leave the unit idle, sent without waiting for answers,
    /// in the documented order: `Disarm` (only if armed, and never when one
    /// is already in flight), then `EndSession` (once; the teardown waits
    /// for it, the protocol's up-to-3 retries are for a connect that can
    /// still be repaired, not for a socket that is closing).
    pub fn final_messages(&mut self) -> Vec<Vec<u8>> {
        let mut commands = Vec::new();
        let disarm_in_flight = matches!(&self.pending, Some(p) if p.command == Command::Disarm);
        if (self.armed || matches!(&self.pending, Some(p) if p.command == Command::Arm))
            && !disarm_in_flight
        {
            commands.push(Command::Disarm);
        }
        if self.in_session {
            commands.push(Command::EndSession);
        }
        commands
            .into_iter()
            .map(|command| {
                self.number += 1;
                protocol::encode(command, self.number, &Value::Null)
            })
            .collect()
    }
}

fn notice(text: &str) -> Output {
    Output::Notice(text.to_string())
}

/// The `CameraId` of a camera command's data or a camera event's payload.
fn camera_id_of(data: &Value) -> Option<u8> {
    data.get("CameraId")
        .or_else(|| data.get("cameraId"))
        .and_then(Value::as_u64)
        .and_then(|id| u8::try_from(id).ok())
}

#[cfg(test)]
mod tests {
    use super::super::protocol::fixtures;
    use super::*;

    pub fn desired() -> Desired {
        Desired {
            armed: false,
            arm_requests: 0,
            club: Some("DR".into()),
            info: SessionInfo {
                ball_type: 1,
                // Indoor: the wire value the driver sends for the default
                // Tracking Mode (`AlgoMode::Indoor`).
                session_type: 0,
                barometer: 1013.0,
                temperature: 20.0,
                handedness: 1,
            },
            sleep: None,
            // These tests pin the waiting behaviour; the no-wait mode has
            // its own tests.
            wait_for_club: true,
        }
    }

    /// A session and its clock.
    struct Talk {
        session: Session,
        now: Instant,
    }

    impl Talk {
        fn new(desired: Desired) -> Self {
            Self {
                session: Session::new(desired, Some("partner".into())),
                now: Instant::now(),
            }
        }

        fn sent(&mut self) -> Option<Value> {
            let message = self.session.next_message(self.now)?;
            Some(serde_json::from_slice(&message).unwrap())
        }

        fn receive(&mut self, message: &[u8]) -> Vec<Output> {
            self.session.on_message(message, self.now)
        }

        fn answer(&mut self, command: &Value, error: i32, data: Value) -> Vec<Output> {
            let number = command["CommandNumber"].as_u64().unwrap() as u32;
            self.receive(&fixtures::result(number, error, data))
        }

        fn wait(&mut self, millis: u64) -> Vec<Output> {
            self.now += Duration::from_millis(millis);
            self.session.tick(self.now)
        }

        /// Answer everything with success; the command ids sent.
        fn run(&mut self) -> Vec<u64> {
            let mut ids = Vec::new();
            while let Some(command) = self.sent() {
                let id = command["CommandID"].as_u64().unwrap();
                ids.push(id);
                if id == 4029 {
                    self.receive(&fixtures::event(9040, Value::Null));
                } else {
                    self.answer(&command, 0, Value::Null);
                }
            }
            ids
        }
    }

    /// The plain data of an encrypting command as sent, opened under the
    /// static Bluetooth key (what a default session uses).
    fn open_sent(command: &Value) -> Value {
        assert_eq!(command["IsEncrypted"], true, "{command}");
        let key = protocol::comm_seed().unwrap();
        protocol::open_data_with(command["Data"].clone(), true, &key).expect("the data opens")
    }

    #[test]
    fn set_session_info_sleep_and_club_go_out_encrypted_with_a_utc_ts() {
        let mut wanted = desired();
        wanted.armed = true;
        wanted.sleep = Some((600, 900));
        let mut talk = Talk::new(wanted);
        let mut seen = std::collections::HashMap::new();
        while let Some(command) = talk.sent() {
            let id = command["CommandID"].as_u64().unwrap();
            if [10008, 10011, 10021].contains(&id) {
                assert!(command["Data"].is_string(), "{id} is base64, not JSON");
                seen.insert(id, open_sent(&command));
            }
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
        assert_eq!(seen[&10011]["SleepSec"], 600);
        assert_eq!(seen[&10008]["BallType"], 1);
        assert_eq!(seen[&10021]["ClubType"], "DR");
        for body in seen.values() {
            let ts = body["TS"].as_str().expect("a TS");
            // dd-MM-yyyy-HH-mm-ss
            assert!(
                chrono::NaiveDateTime::parse_from_str(ts, "%d-%m-%Y-%H-%M-%S").is_ok(),
                "{ts}"
            );
        }
    }

    #[test]
    fn the_session_encrypts_under_its_active_comm_key() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_comm_key([7u8; 32], "profile");
        assert_eq!(talk.session.comm_key(), [7u8; 32]);
        loop {
            let command = talk.sent().unwrap();
            let id = command["CommandID"].as_u64().unwrap();
            if id == 10008 {
                let data = command["Data"].clone();
                let body = protocol::open_data_with(data.clone(), true, &[7u8; 32]).unwrap();
                assert_eq!(body["BallType"], 1);
                let static_key = protocol::comm_seed().unwrap();
                assert!(
                    crate::transform::unscramble_with_offset(
                        &base64::Engine::decode(
                            &base64::engine::general_purpose::STANDARD,
                            data.as_str().unwrap()
                        )
                        .unwrap(),
                        &static_key,
                        &protocol::COMM_OFFSET
                    )
                    .ok()
                    .and_then(|p| serde_json::from_slice::<Value>(&p).ok())
                    .is_none(),
                    "the static key must not open a TCP session's data"
                );
                break;
            }
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
    }

    #[test]
    fn a_reprovision_handshake_runs_the_clock_and_partner_id_before_the_auth() {
        let mut talk = Talk::new(desired());
        let ids = talk.run();
        assert_eq!(ids, [6000, 4029, 10026, 10007]);
        talk.session.push_reprovision_handshake(json!("<auth>"));
        let mut again = Vec::new();
        for _ in 0..3 {
            let command = talk.sent().unwrap();
            let id = command["CommandID"].as_u64().unwrap();
            again.push(id);
            if id == 6000 {
                assert!(command["Data"]["epoch"].is_i64());
            }
            if id == 4029 {
                assert_eq!(command["Data"]["PartnerId"], "partner");
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
        assert_eq!(again, [6000, 4029, 10001]);
    }

    #[test]
    fn codes_2_and_3_on_post_login_commands_are_reported_but_not_on_the_auth() {
        let mut wanted = desired();
        wanted.armed = true;
        for code in [2, 3] {
            let mut talk = Talk::new(wanted.clone());
            let mut outputs = Vec::new();
            while let Some(command) = talk.sent() {
                match command["CommandID"].as_u64().unwrap() {
                    4029 => outputs = talk.receive(&fixtures::event(9040, Value::Null)),
                    10008 => {
                        outputs = talk.answer(&command, code, Value::Null);
                        break;
                    }
                    _ => outputs = talk.answer(&command, 0, Value::Null),
                };
            }
            assert!(
                outputs.iter().any(
                    |o| matches!(o, Output::NotSignedIn(Command::SetSessionInfo, c) if *c == code)
                ),
                "{outputs:?}"
            );
        }
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        let mut outputs = Vec::new();
        while let Some(command) = talk.sent() {
            match command["CommandID"].as_u64().unwrap() {
                4029 => outputs = talk.receive(&fixtures::event(9040, Value::Null)),
                10001 => {
                    outputs = talk.answer(&command, 2, Value::Null);
                    break;
                }
                _ => outputs = talk.answer(&command, 0, Value::Null),
            };
        }
        assert!(
            !outputs.iter().any(|o| matches!(o, Output::NotSignedIn(..))),
            "10001 itself never triggers the recovery: {outputs:?}"
        );
    }

    #[test]
    fn the_auth_command_waits_15_seconds() {
        assert_eq!(Command::ApiAuthenticate.timeout(), Duration::from_secs(15));
    }

    fn shots(outputs: &[Output]) -> usize {
        outputs
            .iter()
            .filter(|o| matches!(o, Output::Shot(..)))
            .count()
    }

    /// A command result carrying the unit's message, as a refusal does.
    fn result_with_message(number: u32, error: i32, message: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "EventID": 10100, "EventName": "APIEvent::CommandResult",
            "EventNumber": 1, "DeviceID": 0, "IsEncrypted": false,
            "Data": {"CommandNumber": number, "CommandID": 0, "ErrorCode": error,
                     "Message": message, "Data": {}, "IsEncrypted": false},
        }))
        .unwrap()
    }

    #[test]
    fn the_prejoin_handshake_is_the_vendor_three() {
        // The protocol runs the same three before ConnectNetwork: time,
        // partner id, device info. The Wi-Fi
        // join path runs them through the one builder the session uses.
        let with_id = super::prejoin_handshake(Some("pid".to_string()));
        assert_eq!(
            with_id.iter().map(|(c, _)| c.id()).collect::<Vec<_>>(),
            [6000, 4029, 10026]
        );
        assert_eq!(with_id[1].1["PartnerId"], "pid");
        assert_eq!(with_id[2].1, Value::Null);
        // The time payload is the epoch alone.
        assert_eq!(with_id[0].1.as_object().unwrap().len(), 1);
        assert!(with_id[0].1["epoch"].as_i64().is_some());
        // Without a partner id, the middle step is simply not there.
        let without_id = super::prejoin_handshake(None);
        assert_eq!(
            without_id.iter().map(|(c, _)| c.id()).collect::<Vec<_>>(),
            [6000, 10026]
        );
        // The session path starts with exactly these three, then CheckBattery.
        let session = super::Session::new(desired(), Some("pid".to_string()));
        assert_eq!(
            session
                .handshake
                .iter()
                .map(|(c, _)| c.id())
                .collect::<Vec<_>>(),
            [6000, 4029, 10026, 10007]
        );
    }

    /// The 2026-12-20 unit answered 6000 with error 1 "key 'epoch' not
    /// found": the handshake must carry an integer epoch, not the old
    /// FW4.x date parts, and nothing else.
    #[test]
    fn the_time_command_sent_at_connect_carries_an_epoch() {
        let mut talk = Talk::new(desired());
        let command = talk.sent().unwrap();
        assert_eq!(command["CommandID"], 6000);
        assert_eq!(command["CommandName"], "APICommand::SetDeviceTime");
        let data = &command["Data"];
        let epoch = data["epoch"].as_i64().expect("an integer epoch key");
        assert!(
            (1_735_689_600..4_102_444_800).contains(&epoch),
            "epoch out of a sane range: {epoch}"
        );
        assert!(data.get("year").is_none(), "the old date-parts are gone");
        assert_eq!(data.as_object().unwrap().len(), 1, "the epoch alone");
    }

    /// The 2026-12-20 unit answered the successful SetDeviceTime with
    /// CommandNumber 0 (it echoed the number for every other command). The
    /// session has to match that answer by its CommandID instead of dropping
    /// it and waiting out a 10 s no-answer timeout.
    #[test]
    fn a_zero_numbered_time_answer_is_matched_by_its_command_id() {
        let mut talk = Talk::new(desired());
        let command = talk.sent().unwrap();
        assert_eq!(command["CommandID"], 6000);
        assert_eq!(command["CommandNumber"], 1);
        // The unit's real reply shape: CommandNumber 0, CommandID 6000, code 0.
        let outputs = talk.receive(&fixtures::result_with_id(0, 6000, 0, Value::Null));
        assert!(
            !outputs.iter().any(
                |o| matches!(o, Output::Log(line) if line.contains("answer to another command"))
            ),
            "the unit's own time answer was discarded: {outputs:?}"
        );
        // The handshake moved on: SetPartnerId is next.
        let next = talk.sent();
        assert!(
            next.is_some(),
            "the handshake did not advance past SetDeviceTime"
        );
        assert_eq!(next.unwrap()["CommandID"], 4029);
    }

    /// A zero-numbered answer carrying another command's id is foreign and
    /// must stay rejected.
    #[test]
    fn a_zero_numbered_answer_for_another_command_is_rejected() {
        let mut talk = Talk::new(desired());
        let command = talk.sent().unwrap();
        assert_eq!(command["CommandID"], 6000);
        // CommandNumber 0 but CommandID 10026: not this command's answer.
        let outputs = talk.receive(&fixtures::result_with_id(0, 10026, 0, Value::Null));
        assert!(
            outputs.iter().any(
                |o| matches!(o, Output::Log(line) if line.contains("answer to another command"))
            ),
            "a foreign zero-numbered answer was accepted: {outputs:?}"
        );
        assert!(
            talk.sent().is_none(),
            "the session moved on without its answer"
        );
    }

    #[test]
    fn the_device_time_payload_is_the_injected_epoch_alone() {
        // A fixed instant injected as the clock: the payload must carry
        // exactly that integer epoch and nothing else — no date parts, no
        // secret data.
        let epoch = 1_700_000_000_i64;
        let payload = device_time_payload(epoch);
        assert_eq!(payload["epoch"].as_i64(), Some(epoch));
        assert_eq!(payload.as_object().unwrap().len(), 1);
        assert!(payload.as_object().unwrap().contains_key("epoch"));
    }

    #[test]
    fn handshake_then_arm_then_teardown() {
        let mut talk = Talk::new(desired());
        assert_eq!(talk.run(), [6000, 4029, 10026, 10007]);
        assert!(!talk.session.is_setting_up());
        assert!(talk.session.final_messages().is_empty());

        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted.clone());
        assert_eq!(talk.run(), [10008, 10002, 10021, 10004]);
        assert!(talk.session.is_armed());

        // Changes during the session follow.
        wanted.club = Some("PT".into());
        wanted.info.handedness = 0;
        talk.session.set_desired(wanted.clone());
        assert_eq!(talk.run(), [10008, 10021]);

        let ids: Vec<Value> = talk
            .session
            .final_messages()
            .iter()
            .map(|m| serde_json::from_slice::<Value>(m).unwrap()["CommandID"].clone())
            .collect();
        assert_eq!(
            ids,
            [json!(10005), json!(10003)],
            "disarm first, then the session ends"
        );

        wanted.armed = false;
        talk.session.set_desired(wanted);
        assert_eq!(talk.run(), [10005]);
        assert!(!talk.session.is_armed());
    }

    /// A refused `10005 DisarmDevice` (code -1, "Device is shot processing")
    /// leaves the unit armed: the session keeps counting itself armed, stops
    /// at once (no retry, as the official app does for a non-busy refusal)
    /// and clears on the unit's `2008` event.
    #[test]
    fn a_refused_disarm_keeps_the_session_armed() {
        let mut talk = Talk::new(desired());
        talk.run();
        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted.clone());
        talk.run();
        assert!(talk.session.is_armed());

        wanted.armed = false;
        talk.session.set_desired(wanted);
        let disarm = talk.sent().expect("the disarm goes out");
        assert_eq!(disarm["CommandID"], 10005);
        talk.answer(&disarm, -1, Value::Null);
        assert!(talk.session.is_armed(), "a refused disarm does not disarm");
        for _ in 0..10 {
            talk.wait(1_000);
            assert!(talk.sent().is_none(), "a refused disarm is not asked again");
        }

        talk.receive(&fixtures::event(2008, Value::Null));
        assert!(!talk.session.is_armed(), "2008 clears the armed state");
        talk.wait(2_000);
        assert!(talk.sent().is_none(), "nothing more to disarm");
    }

    /// A successful disarm clears the armed state at once.
    #[test]
    fn a_successful_disarm_clears_the_armed_state() {
        let mut talk = Talk::new(desired());
        talk.run();
        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted.clone());
        talk.run();
        wanted.armed = false;
        talk.session.set_desired(wanted);
        let disarm = talk.sent().unwrap();
        talk.answer(&disarm, 0, Value::Null);
        assert!(!talk.session.is_armed());
    }

    /// A refused command is recorded with its code, for the trace's
    /// session-setup line; successes and the authentication refusal are not.
    #[test]
    fn a_refused_command_is_recorded_for_the_trace() {
        let mut talk = Talk::new(desired());
        talk.run();
        assert_eq!(
            talk.session.last_failed(),
            None,
            "successes are no failures"
        );

        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted);
        let command = talk.sent().expect("the setup command goes out");
        talk.answer(&command, 7, Value::Null);
        let (refused, code) = talk.session.last_failed().expect("the refusal is recorded");
        assert_eq!(code, 7);
        assert_ne!(refused, Command::ApiAuthenticate, "auth is its own step");
    }

    /// A change made while the old value is on its way must still be sent.
    #[test]
    fn settings_changed_while_being_sent_are_sent_again() {
        let mut wanted = desired();
        wanted.armed = true;
        wanted.sleep = Some((600, 900));
        let mut talk = Talk::new(wanted.clone());
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().unwrap();
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }

        let sleep = talk.sent().unwrap();
        assert_eq!(sleep["CommandID"], 10011);
        wanted.sleep = Some((300, 900));
        talk.session.set_desired(wanted.clone());
        talk.answer(&sleep, 0, Value::Null);
        let sleep = talk.sent().unwrap();
        assert_eq!(sleep["CommandID"], 10011);
        assert_eq!(open_sent(&sleep)["SleepSec"], 300);
        talk.answer(&sleep, 0, Value::Null);

        let info = talk.sent().unwrap();
        assert_eq!(info["CommandID"], 10008);
        wanted.info.handedness = 0;
        talk.session.set_desired(wanted);
        talk.answer(&info, 0, Value::Null);
        let info = talk.sent().unwrap();
        assert_eq!(info["CommandID"], 10008);
        assert_eq!(open_sent(&info)["Handedness"], 0);
        talk.answer(&info, 0, Value::Null);
        assert_eq!(talk.run(), [10002, 10021, 10004]);
    }

    /// The Settings page's live save reaches a connected unit: a Tracking
    /// Mode change is the `SessionType` of `SetSessionInfo`, and the session
    /// sends it again without a reconnect — while nothing else repeats.
    #[test]
    fn tracking_mode_change_while_connected_resends_session_info() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted.clone());
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().unwrap();
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }
        // The unit is told the stored Tracking Mode: Indoor (0).
        let info = talk.sent().unwrap();
        assert_eq!(info["CommandID"], 10008);
        assert_eq!(open_sent(&info)["SessionType"], 0);
        talk.answer(&info, 0, Value::Null);
        // The session opens: the unit is connected and in it.
        let start = talk.sent().unwrap();
        assert_eq!(start["CommandID"], 10002);
        talk.answer(&start, 0, Value::Null);

        // The user flips Tracking Mode to Outdoor on the Settings page.
        wanted.info.session_type = 1;
        talk.session.set_desired(wanted);
        let again = talk.sent().expect("the new session type is sent again");
        assert_eq!(again["CommandID"], 10008);
        assert_eq!(open_sent(&again)["SessionType"], 1);
        talk.answer(&again, 0, Value::Null);
        // Nothing else repeats: the club and the arm finish the ladder once.
        assert_eq!(talk.run(), [10021, 10004]);
    }

    #[test]
    fn only_the_matching_result_completes_a_command() {
        let mut talk = Talk::new(desired());
        let first = talk.sent().unwrap();
        talk.receive(&fixtures::result(99, 0, Value::Null));
        assert_eq!(talk.sent(), None, "still waiting");
        talk.answer(&first, 0, Value::Null);
        let second = talk.sent().unwrap();
        assert_eq!(second["CommandID"], 4029);
        assert_eq!(second["Data"], json!({"PartnerId": "partner"}));
        talk.answer(&second, 0, Value::Null);
        assert_eq!(talk.sent(), None, "waits for event 9040");
        talk.receive(&fixtures::event(9040, Value::Null));
        assert_eq!(talk.sent().unwrap()["CommandID"], 10026);
    }

    #[test]
    fn unanswered_commands_time_out() {
        let mut talk = Talk::new(desired());
        talk.sent().unwrap();
        talk.wait(10_000);
        assert_eq!(talk.sent().unwrap()["CommandID"], 4029);
        talk.wait(8_000);
        assert_eq!(talk.sent().unwrap()["CommandID"], 10026);
    }

    #[test]
    fn a_busy_unit_is_asked_three_times() {
        let mut talk = Talk::new(desired());
        for _ in 0..2 {
            let command = talk.sent().expect("asked");
            assert_eq!(command["CommandID"], 6000);
            talk.answer(&command, protocol::BUSY, Value::Null);
            assert_eq!(talk.sent(), None, "waits first");
            talk.wait(1000);
        }
        let third = talk.sent().expect("asked");
        talk.answer(&third, protocol::BUSY, Value::Null);
        assert_eq!(talk.sent().unwrap()["CommandID"], 4029, "given up");
    }

    /// The unit's verdict on `ApiAuthenticate` — code and message — rides the
    /// `AuthFinished` output, for the trace's auth line, and the session
    /// carries on either way. The auth runs after the prejoin handshake, in
    /// the protocol's order: the encrypted payload embeds the UTC `TS`, so
    /// `SetDeviceTime` (6000) has already set the unit's clock.
    #[test]
    fn an_auth_refusal_reports_the_verdict_and_carries_on() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        // The vendor's three and the battery check run first.
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().expect("the handshake runs first");
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }
        // Then the authentication, and its refusal reports the verdict...
        let command = talk.sent().expect("the auth runs after the handshake");
        assert_eq!(command["CommandID"], 10001);
        let outputs = talk.receive(&result_with_message(5, 4, "sign-in failed"));
        assert!(
            outputs.iter().any(
                |o| matches!(o, Output::AuthFinished(false, 4, Some(m)) if m == "sign-in failed")
            ),
            "the verdict carries the code and the unit's message: {outputs:?}"
        );
        // Not fatal: no activation notice, and the session setup follows.
        assert!(
            !outputs.iter().any(|o| matches!(o, Output::Notice(_))),
            "an auth refusal is not an activation notice: {outputs:?}"
        );
        let next = talk.sent().expect("the handshake moved on");
        assert_eq!(next["CommandID"], 10008, "SetSessionInfo follows the auth");
    }

    /// A Bluetooth `ApiAuthenticate` the unit never answers is not fatal
    /// either: the timeout is logged like any other no-answer, there is no
    /// verdict to report, and the session setup follows.
    #[test]
    fn an_unanswered_auth_never_blocks_the_session() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().expect("the handshake runs first");
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }
        let command = talk.sent().expect("the auth runs after the handshake");
        assert_eq!(command["CommandID"], 10001);
        let outputs = talk.wait(15_000);
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("no answer to"))),
            "the timeout is logged: {outputs:?}"
        );
        assert!(
            !outputs
                .iter()
                .any(|o| matches!(o, Output::AuthFinished(..))),
            "a timeout has no verdict to report: {outputs:?}"
        );
        let next = talk.sent().expect("the handshake moved on");
        assert_eq!(next["CommandID"], 10008, "SetSessionInfo follows the auth");
    }

    /// The answer wait starts after the message is fully written: a slow
    /// multi-packet Bluetooth write does not eat into the unit's 15 s. The
    /// 2026-12-22 log gave a 57-packet `10001` its whole 15 s before the
    /// first packet had even landed.
    #[test]
    fn the_auth_wait_starts_when_the_message_is_fully_written() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().expect("the handshake runs first");
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }
        let command = talk.sent().expect("the auth goes out");
        assert_eq!(command["CommandID"], 10001);
        // The write takes five seconds (57 packets over Bluetooth) — and the
        // wait runs from its end, not its start.
        talk.now += Duration::from_secs(5);
        talk.session.note_message_written(talk.now);
        // Ten seconds after the write started (five after it ended): the
        // unit is still within its 15 s.
        talk.now += Duration::from_secs(10);
        assert!(
            talk.session.tick(talk.now).is_empty(),
            "the wait runs from the last packet, not the first"
        );
        // Five seconds after the write ended: the timeout, with the verdict.
        talk.now += Duration::from_secs(5);
        let outputs = talk.session.tick(talk.now);
        assert!(
            outputs.iter().any(|o| matches!(o, Output::AuthTimedOut)),
            "the wait ends 15 s after the last packet: {outputs:?}"
        );
    }

    /// The session-setup step of a LAN attempt ends differently for a unit
    /// that was never asked to arm: `wants_arm` tells the two apart.
    #[test]
    fn wants_arm_follows_the_desired_arm_state() {
        let mut wanted = desired();
        let mut session = Session::new(wanted.clone(), None);
        assert!(!session.wants_arm(), "nothing asked for an ARM");
        wanted.armed = true;
        session.set_desired(wanted);
        assert!(session.wants_arm(), "an ARM is wanted now");
    }

    /// The handshake order, end to end: `SetDeviceTime`
    /// (6000) first — the encrypted auth payload embeds the UTC `TS`, so the
    /// unit's clock must already be set — then the partner id, the device
    /// info and the battery check, then `APIAuthenticate` (10001), and only
    /// then the session setup (`SetSessionInfo` 10008 and after).
    #[test]
    fn the_auth_runs_after_the_prejoin_handshake_and_before_the_session_setup() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        assert_eq!(
            talk.run(),
            [6000, 4029, 10026, 10007, 10001, 10008, 10002, 10021, 10004]
        );
        assert!(talk.session.is_armed());
    }

    /// Run the vendor's handshake and the battery check, answering every
    /// step with success; returns the command the session sends next.
    fn run_handshake(talk: &mut Talk) -> Value {
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().expect("the handshake runs first");
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }
        talk.sent().expect("the next command follows")
    }

    /// The Bluetooth walk's two forms: the first is refused with a real
    /// code, the session puts the second at the front of the handshake —
    /// and the session setup follows the acceptance, with the numbering
    /// carrying on across both attempts.
    #[test]
    fn a_refused_form_is_followed_by_the_next_form_of_the_walk() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_auth_walk(vec![
            AuthForm {
                data: json!("<encrypted>"),
                key: [1u8; 32],
                label: "the first form",
                key_label: "static",
            },
            AuthForm {
                data: json!({"PartnerId": "p", "ApiKey": "a", "SecretKey": "s"}),
                key: [2u8; 32],
                label: "the second form",
                key_label: "profile",
            },
        ]);
        let first = run_handshake(&mut talk);
        // The first form goes out after the vendor's three...
        assert_eq!(first["CommandID"], 10001);
        assert_eq!(first["CommandNumber"], 5);
        // ...and is refused with a real code: the verdict rides the output,
        // and the walk puts the next form at the front.
        let outputs = talk.answer(&first, 4, Value::Null);
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::AuthFinished(false, 4, _))),
            "the refusal reports its verdict: {outputs:?}"
        );
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("trying the second form"))),
            "the refusal moves the walk on: {outputs:?}"
        );
        // The second form goes out next — before any session setup.
        let second = talk.sent().expect("the next form follows");
        assert_eq!(second["CommandID"], 10001);
        assert_eq!(second["CommandNumber"], 6, "the numbering carries on");
        assert_eq!(
            second["Data"],
            json!({"PartnerId": "p", "ApiKey": "a", "SecretKey": "s"})
        );
        // Accepted: the session setup follows, and no third auth goes out.
        talk.answer(&second, 0, Value::Null);
        assert_eq!(talk.run(), [10008, 10002, 10021, 10004]);
    }

    /// A refusal the unit gives for a command it does not use (103 "unknown
    /// command", 16 "not supported") ends the walk: no second form goes
    /// out, and the session carries straight on to the setup.
    #[test]
    fn an_unsupported_auth_ends_the_walk_and_the_session_carries_on() {
        for code in [103, 16] {
            let mut wanted = desired();
            wanted.armed = true;
            let mut talk = Talk::new(wanted);
            talk.session.set_auth_walk(vec![
                AuthForm {
                    data: json!("<encrypted>"),
                    key: [1u8; 32],
                    label: "the first form",
                    key_label: "static",
                },
                AuthForm {
                    data: json!({"PartnerId": "p"}),
                    key: [2u8; 32],
                    label: "the second form",
                    key_label: "profile",
                },
            ]);
            let command = run_handshake(&mut talk);
            assert_eq!(command["CommandID"], 10001);
            let outputs = talk.answer(&command, code, Value::Null);
            assert!(
                outputs
                    .iter()
                    .any(|o| matches!(o, Output::AuthFinished(false, c, _) if *c == code)),
                "code {code} reports its verdict: {outputs:?}"
            );
            assert!(
                !outputs
                    .iter()
                    .any(|o| matches!(o, Output::Log(t) if t.contains("trying the second form"))),
                "code {code} ends the walk: {outputs:?}"
            );
            let next = talk.sent().expect("the handshake moved on");
            assert_eq!(next["CommandID"], 10008, "code {code}: the setup follows");
        }
    }

    /// Every form refused: no further attempt goes out, the user is told
    /// why, and the session setup — the arm commands that would only be
    /// refused with code 2 — never starts.
    #[test]
    fn a_walk_whose_last_form_is_refused_stops_the_session_with_the_notice() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_auth_walk(vec![
            AuthForm {
                data: json!("<first>"),
                key: [1u8; 32],
                label: "the first form",
                key_label: "static",
            },
            AuthForm {
                data: json!("<second>"),
                key: [2u8; 32],
                label: "the second form",
                key_label: "factory-null",
            },
        ]);
        let first = run_handshake(&mut talk);
        assert_eq!(first["CommandID"], 10001);
        talk.answer(&first, 4, Value::Null);
        let second = talk.sent().expect("the second form follows");
        assert_eq!(second["CommandID"], 10001);
        // The last form is refused too — and there the walk stops.
        let outputs = talk.answer(&second, 14, Value::Null);
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::AuthFinished(false, 14, _))),
            "the last refusal reports its verdict: {outputs:?}"
        );
        assert!(
            outputs.iter().all(|o| !matches!(o, Output::Notice(_))),
            "no popup: {outputs:?}"
        );
        // The attempt ends with the notice, as on the LAN.
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Lost(t) if *t == BLE_AUTH_ENDED)),
            "the attempt ends with the notice: {outputs:?}"
        );
        // No third attempt, and no session setup: the arm commands would
        // only be refused with code 2.
        assert!(talk.sent().is_none(), "the session stops here");
    }

    /// A no-answer moves the walk on like a refusal: the next form goes
    /// out, and the last form's timeout stops the session with the notice.
    #[test]
    fn the_walk_also_cycles_on_a_no_answer() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_auth_walk(vec![
            AuthForm {
                data: json!("<first>"),
                key: [1u8; 32],
                label: "the first form",
                key_label: "static",
            },
            AuthForm {
                data: json!("<second>"),
                key: [2u8; 32],
                label: "the second form",
                key_label: "profile",
            },
        ]);
        let first = run_handshake(&mut talk);
        assert_eq!(first["CommandID"], 10001);
        // The unit does not answer the first form: its 15 s run out.
        let outputs = talk.wait(15_000);
        assert!(
            outputs.iter().any(|o| matches!(o, Output::AuthTimedOut)),
            "the no-answer reports itself: {outputs:?}"
        );
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("trying the second form"))),
            "the no-answer moves the walk on: {outputs:?}"
        );
        let second = talk.sent().expect("the second form follows");
        assert_eq!(second["CommandID"], 10001);
        // The second form is answered: the setup follows.
        talk.answer(&second, 0, Value::Null);
        assert_eq!(talk.run(), [10008, 10002, 10021, 10004]);
    }

    /// With no forms prepared there is nothing to authenticate with —
    /// Bluetooth has no CoAP re-provisioning — so no `10001` goes out at
    /// all, the notice says why, and the session setup never starts.
    #[test]
    fn a_walk_with_no_forms_stops_at_once_with_the_notice() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_auth_walk(Vec::new());
        // The prejoin handshake runs, and then nothing: no 10001, no setup.
        for id in [6000, 4029, 10026, 10007] {
            let command = talk.sent().expect("the handshake runs first");
            assert_eq!(command["CommandID"], id);
            talk.answer(&command, 0, Value::Null);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            }
        }
        assert!(talk.sent().is_none(), "no authentication, no setup");
        let outputs = talk.wait(50);
        assert!(
            outputs.iter().all(|o| !matches!(o, Output::Notice(_))),
            "no popup: {outputs:?}"
        );
        // The attempt ends with the notice, as on the LAN.
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Lost(t) if *t == BLE_AUTH_ENDED)),
            "the attempt ends with the notice: {outputs:?}"
        );
    }

    /// A late answer to a form that already timed out: the walk moved on to
    /// the next form, and the late refusal of the previous one must not
    /// count against it — it is logged as an answer to another command and
    /// ignored while the next form is pending.
    #[test]
    fn a_late_answer_to_an_earlier_form_is_ignored_while_the_next_is_pending() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_auth_walk(vec![
            AuthForm {
                data: json!("<first>"),
                key: protocol::comm_seed().unwrap(),
                label: "the first form",
                key_label: "static",
            },
            AuthForm {
                data: json!("<second>"),
                key: [2u8; 32],
                label: "the second form",
                key_label: "factory-null",
            },
        ]);
        let first = run_handshake(&mut talk);
        assert_eq!(first["CommandID"], 10001);
        let first_number = first["CommandNumber"].as_u64().unwrap();
        // The first form goes unanswered: the wait runs out and the walk
        // puts the second form out.
        let timed_out = talk.wait(15_000);
        assert!(
            timed_out.iter().any(|o| matches!(o, Output::AuthTimedOut)),
            "{timed_out:?}"
        );
        let second = talk.sent().expect("the walk moves on");
        assert_eq!(second["CommandID"], 10001);
        assert_eq!(second["Data"], json!("<second>"));
        let second_number = second["CommandNumber"].as_u64().unwrap();
        assert_ne!(first_number, second_number, "the numbering carries on");
        // The unit's late answer to the FIRST form arrives while the second
        // is pending: ignored — the second stays pending, the walk does not
        // move on and no notice goes out.
        let late = talk.receive(&fixtures::result(first_number as u32, 4, Value::Null));
        assert!(
            late.iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("answer to another command"))),
            "the late answer is logged and ignored: {late:?}"
        );
        assert!(
            !late.iter().any(|o| matches!(o, Output::Notice(_))),
            "the late answer does not end the walk: {late:?}"
        );
        assert!(talk.sent().is_none(), "the second form is still pending");
        // Answering the second form properly runs the session on.
        talk.answer(&second, 0, Value::Null);
        let setup = talk.sent().expect("the session setup follows");
        assert_eq!(setup["CommandID"], 10008);
    }

    /// An accepted form switches the session to that form's comm key, as
    /// on the LAN: the session setup goes out encrypted under it.
    #[test]
    fn an_accepted_form_switches_the_session_to_its_key() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        let accepted_key = [7u8; 32];
        talk.session.set_auth_walk(vec![AuthForm {
            data: json!("<form>"),
            key: accepted_key,
            label: "the form",
            key_label: "profile",
        }]);
        let first = run_handshake(&mut talk);
        assert_eq!(first["CommandID"], 10001);
        talk.answer(&first, 0, Value::Null);
        // The session setup (10008) is encoded under the accepted key now:
        // parse the outbound CommandID and unseal its Data, the way the
        // LAN's auth walk verifies a form's body.
        let setup = talk.sent().expect("the setup follows");
        assert_eq!(setup["CommandID"], 10008);
        assert_eq!(setup["IsEncrypted"], true);
        let data = setup["Data"].clone();
        let body = protocol::open_data_with(data.clone(), true, &accepted_key)
            .expect("the setup opens under the accepted key");
        assert_eq!(body["BallType"], 1);
        // ...and not under the static key it started with. The unseal is
        // manual: open_data_with falls back to the static key, so it alone
        // could not tell the two apart.
        let static_key = protocol::comm_seed().unwrap();
        assert!(
            crate::transform::unscramble_with_offset(
                &base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    data.as_str().expect("sealed data is base64")
                )
                .unwrap(),
                &static_key,
                &protocol::COMM_OFFSET
            )
            .ok()
            .and_then(|p| serde_json::from_slice::<Value>(&p).ok())
            .is_none(),
            "the setup does not open under the old static key"
        );
    }

    /// The one-shot code-14 key fallback stays out of the walk's way: it
    /// would switch the comm key mid-walk, and the form list already
    /// carries the factory-null forms under their own keys.
    #[test]
    fn the_walk_suppresses_the_code_14_key_fallback() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session.set_auth_walk(vec![
            AuthForm {
                data: json!("<first>"),
                key: protocol::comm_seed().unwrap(),
                label: "the first form",
                key_label: "static",
            },
            AuthForm {
                data: json!("<second>"),
                key: [2u8; 32],
                label: "the second form",
                key_label: "factory-null",
            },
        ]);
        let first = run_handshake(&mut talk);
        assert_eq!(first["CommandID"], 10001);
        // Code 14 under the static key: the fallback would retry this same
        // form under the factory-null comm key. The walk moves on instead.
        let outputs = talk.answer(&first, 14, Value::Null);
        assert!(
            !outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("retrying once"))),
            "the one-shot key fallback stays out of the walk: {outputs:?}"
        );
        let second = talk.sent().expect("the walk moves on");
        assert_eq!(second["CommandID"], 10001);
        assert_eq!(
            second["Data"],
            json!("<second>"),
            "the walk's own next form goes out, not a rebuilt one"
        );
    }

    #[test]
    fn a_refused_arm_waits_for_the_user() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted.clone());
        let mut outputs = Vec::new();
        while let Some(command) = talk.sent() {
            match command["CommandID"].as_u64().unwrap() {
                4029 => outputs = talk.receive(&fixtures::event(9040, Value::Null)),
                10004 => outputs = talk.answer(&command, 2, Value::Null),
                _ => outputs = talk.answer(&command, 0, Value::Null),
            };
        }
        assert!(!talk.session.is_armed());
        assert!(outputs
            .iter()
            .any(|o| matches!(o, Output::NotSignedIn(Command::Arm, 2))));
        wanted.arm_requests = 1;
        talk.session.set_desired(wanted);
        assert_eq!(talk.run(), [10004]);
    }

    #[test]
    fn an_old_unit_is_rejected() {
        let mut talk = Talk::new(desired());
        let outputs = talk.receive(&fixtures::event(2002, json!({"ApiVersion": "2.1"})));
        assert!(matches!(outputs[0], Output::Unusable(_)));
    }

    #[test]
    fn a_shot_waits_briefly_for_its_club_data() {
        let mut talk = Talk::new(desired());
        let trigger = fixtures::event(9043, Value::Null);
        let shot = fixtures::event(2006, fixtures::shot());
        let club = fixtures::event(2021, json!({"AttackAngle": -2.0, "ClubPath": 1.0}));

        talk.receive(&trigger);
        assert!(talk.session.is_processing_shot());
        assert_eq!(shots(&talk.receive(&shot)), 0);
        let outputs = talk.receive(&club);
        assert!(matches!(&outputs[0], Output::Shot(_, Some(c), _) if c.path == Some(1.0)));

        // Club data first.
        talk.receive(&trigger);
        talk.receive(&club);
        assert_eq!(shots(&talk.receive(&shot)), 1);

        // None at all, and exactly once.
        talk.receive(&trigger);
        talk.receive(&shot);
        let outputs = talk.wait(1000);
        assert!(matches!(&outputs[0], Output::Shot(_, None, _)));
        assert_eq!(shots(&talk.receive(&fixtures::event(2039, Value::Null))), 0);
    }

    /// FW 6.0.9 sends the shot under 9043/9005/9046 and its files under
    /// 9055; none of them may end up as "ignored event".
    #[test]
    fn fw_6_0_9_shot_and_file_events_are_handled() {
        let mut talk = Talk::new(desired());
        let trigger = fixtures::event(9043, Value::Null);
        let shot = fixtures::event(9005, fixtures::shot());
        let club = fixtures::event(9046, json!({"attackAngle": -2.0, "clubPath": 1.0}));

        let outputs = talk.receive(&trigger);
        assert!(!ignored(&outputs), "{outputs:?}");
        assert!(talk.session.is_processing_shot());
        let outputs = talk.receive(&shot);
        assert!(!ignored(&outputs), "{outputs:?}");
        assert_eq!(shots(&outputs), 0);
        let outputs = talk.receive(&club);
        assert!(matches!(&outputs[0], Output::Shot(_, Some(c), _) if c.path == Some(1.0)));

        for name in ["swing.mp4", "impact.mp4", "riff.zip"] {
            let outputs = talk.receive(&fixtures::event(
                9055,
                json!({"DeviceFilePath": format!("/data/shots/1/{name}"), "ShotNumber": 1}),
            ));
            assert!(
                outputs.iter().any(|o| matches!(o, Output::FileReady(_))),
                "{name}: {outputs:?}"
            );
        }
    }

    #[test]
    fn code_14_under_the_static_key_retries_once_under_the_factory_null_key() {
        let licence = crate::launch_monitor::mlm::ids::factory_null_licence().unwrap();
        let factory = protocol::decode_comm_key(&licence.comm_key).unwrap();
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        let mut refused = false;
        let mut retried = false;
        while let Some(command) = talk.sent() {
            let id = command["CommandID"].as_u64().unwrap();
            if id == 10008 {
                if !refused {
                    refused = true;
                    assert_eq!(open_sent(&command)["BallType"], 1);
                    talk.answer(&command, 14, Value::Null);
                    continue;
                }
                let body = protocol::open_data_with(command["Data"].clone(), true, &factory)
                    .expect("the retry opens under the factory-null key");
                assert_eq!(body["BallType"], 1);
                retried = true;
                assert_eq!(talk.session.comm_key(), factory);
            }
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
        assert!(refused && retried);
    }

    #[test]
    fn code_14_on_the_auth_rebuilds_it_under_the_factory_null_key_once() {
        let licence = crate::launch_monitor::mlm::ids::factory_null_licence().unwrap();
        let factory = protocol::decode_comm_key(&licence.comm_key).unwrap();
        let mut talk = Talk::new(desired());
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        let mut auths = Vec::new();
        while let Some(command) = talk.sent() {
            match command["CommandID"].as_u64().unwrap() {
                4029 => {
                    talk.receive(&fixtures::event(9040, Value::Null));
                }
                10001 => {
                    auths.push(command["Data"].clone());
                    talk.answer(&command, 14, Value::Null);
                }
                _ => {
                    talk.answer(&command, 0, Value::Null);
                }
            }
        }
        assert_eq!(auths.len(), 2, "one retry, no more: {auths:?}");
        let body = protocol::open_data_with(auths[1].clone(), true, &factory)
            .expect("the second auth opens under the factory-null key");
        assert_eq!(body["PartnerId"], licence.partner_id);
    }

    #[test]
    fn the_lan_can_cap_the_clock_wait() {
        let mut talk = Talk::new(desired());
        talk.session.set_clock_wait(Duration::from_secs(2));
        let first = talk.sent().unwrap();
        assert_eq!(first["CommandID"], 6000);
        let outputs = talk.wait(2100);
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("no answer to"))),
            "{outputs:?}"
        );
        let next = talk.sent().unwrap();
        assert_ne!(next["CommandID"], 6000, "the handshake moved on after 2 s");
    }

    #[test]
    fn a_silent_6000_on_the_lan_still_sends_4029_before_10001() {
        let mut talk = Talk::new(desired());
        talk.session.set_clock_wait(Duration::from_secs(3));
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        let first = talk.sent().unwrap();
        assert_eq!(first["CommandID"], 6000);
        let outputs = talk.wait(3100);
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("no answer to"))),
            "{outputs:?}"
        );
        let next = talk.sent().unwrap();
        assert_eq!(next["CommandID"], 4029, "the partner id is never skipped");
        talk.answer(&next, 0, Value::Null);
        talk.receive(&fixtures::event(9040, Value::Null));
        let mut ids = Vec::new();
        while let Some(c) = talk.sent() {
            let id = c["CommandID"].as_u64().unwrap();
            ids.push(id);
            if id == 10001 {
                break;
            }
            talk.answer(&c, 0, Value::Null);
        }
        assert_eq!(ids.last(), Some(&10001), "10001 follows 4029: {ids:?}");
    }

    #[test]
    fn device_params_pushed_under_event_2006_are_not_a_shot() {
        let mut talk = Talk::new(desired());
        let message = serde_json::to_vec(&json!({
            "EventID": 2006, "EventName": "APIEvent::DeviceParams",
            "EventNumber": 1, "DeviceID": 0, "IsEncrypted": false,
            "Data": { "BatteryLevel": 80 },
        }))
        .unwrap();
        let outputs = talk.session.on_message(&message, talk.now);
        assert!(
            outputs.iter().any(|o| matches!(o, Output::Params(_))),
            "{outputs:?}"
        );
        assert!(
            !outputs.iter().any(|o| matches!(o, Output::Notice(_))),
            "{outputs:?}"
        );
        assert_eq!(shots(&talk.wait(3000)), 0);
    }

    #[test]
    fn invalid_and_missing_shots_are_reported() {
        let mut talk = Talk::new(desired());
        let mut data = fixtures::shot();
        data["ValidShotParams"] = json!(false);
        let outputs = talk.receive(&fixtures::event(2006, data));
        assert_eq!(shots(&outputs), 0);
        assert!(outputs.iter().any(|o| matches!(o, Output::Notice(_))));
        assert_eq!(shots(&talk.wait(2000)), 0);

        talk.receive(&fixtures::event(9043, Value::Null));
        assert!(matches!(&talk.wait(10_000)[..], [Output::Notice(_)]));
        assert!(!talk.session.is_processing_shot());
    }

    #[test]
    fn silence_counts_only_after_the_unit_answered_once() {
        let mut talk = Talk::new(desired());
        let beat = |talk: &mut Talk, times: u32| {
            for _ in 0..times {
                talk.now += HEARTBEAT_INTERVAL;
                assert!(talk.session.heartbeat_due(talk.now));
            }
        };
        // Other messages do not show that the unit answers heartbeats.
        talk.receive(&fixtures::event(2001, Value::Null));
        beat(&mut talk, 20);
        assert!(!talk.session.is_silent());
        talk.receive(&fixtures::event(8005, Value::Null));
        beat(&mut talk, MAX_MISSED_HEARTBEATS);
        assert!(!talk.session.is_silent());
        beat(&mut talk, 1);
        assert!(talk.session.is_silent());
        assert!(!talk.session.heartbeat_due(talk.now), "not twice");
    }

    fn ball_view(locked: bool, balls: u32) -> Vec<u8> {
        let all: Vec<Value> = (0..balls)
            .map(|i| json!([f64::from(i) * 10.0, 5.0]))
            .collect();
        json!({
            "EventID": 9045, "EventName": "APIEvent::BallAlignmentData",
            "EventNumber": 1, "DeviceID": 0, "IsEncrypted": false,
            "Data": {
                "allBalls": all, "ballOfInterest": [100.0, 50.0],
                "isLockedOnBallOfInterest": locked, "numActiveBalls": balls,
            },
        })
        .to_string()
        .into_bytes()
    }

    fn ready_edges(outputs: &[Output]) -> Vec<bool> {
        outputs
            .iter()
            .filter_map(|o| match o {
                Output::BallReady(ready) => Some(*ready),
                _ => None,
            })
            .collect()
    }

    /// Nothing but the raw alignment feed, which goes on every sample.
    fn quiet(outputs: &[Output]) -> bool {
        outputs
            .iter()
            .all(|o| matches!(o, Output::AlignmentFeed(_)))
    }

    fn ignored(outputs: &[Output]) -> bool {
        outputs
            .iter()
            .any(|o| matches!(o, Output::Log(text) if text.starts_with("ignored event")))
    }

    /// `9045 BallAlignmentData` at ~1 Hz drives Ball Detected / Ready only on
    /// a change: repeats send nothing, a lock and a loss send one edge each.
    #[test]
    fn ball_alignment_9045_is_edge_triggered() {
        let mut talk = Talk::new(desired());
        assert_eq!(talk.session.ball_ready(), None, "unknown before any view");

        let first = talk.receive(&ball_view(false, 0));
        assert!(!ignored(&first), "9045 is no longer ignored: {first:?}");
        assert_eq!(ready_edges(&first), vec![false]);
        assert!(first.iter().any(|o| matches!(o, Output::Alignment(_))));
        // The same view again, many times: silence.
        for _ in 0..5 {
            assert!(quiet(&talk.receive(&ball_view(false, 0))));
        }
        // A ball appears, not yet locked: the view changes, readiness not.
        let seen = talk.receive(&ball_view(false, 1));
        assert!(ready_edges(&seen).is_empty(), "{seen:?}");
        assert!(seen
            .iter()
            .any(|o| matches!(o, Output::Alignment(a) if a.active_balls == 1)));
        assert_eq!(talk.session.active_balls(), 1);
        // Locked: one edge to ready, then nothing on repeats.
        let locked = talk.receive(&ball_view(true, 1));
        assert_eq!(ready_edges(&locked), vec![true]);
        assert_eq!(talk.session.ball_ready(), Some(true));
        for _ in 0..5 {
            assert!(quiet(&talk.receive(&ball_view(true, 1))));
        }
        // Lost: one edge back.
        let lost = talk.receive(&ball_view(false, 0));
        assert_eq!(ready_edges(&lost), vec![false]);
        assert_eq!(talk.session.ball_ready(), Some(false));
        // The older 2025 id feeds the same state.
        let old_id = talk.receive(&fixtures::event(
            event::BALL_ALIGNMENT,
            json!({"isLockedOnBallOfInterest": true, "numActiveBalls": 1}),
        ));
        assert_eq!(ready_edges(&old_id), vec![true]);
    }

    /// The shot takes the ball away: the ready state drops at once, and the
    /// next view of a ball raises it again.
    #[test]
    fn a_shot_trigger_drops_ball_ready() {
        let mut talk = Talk::new(desired());
        talk.receive(&ball_view(true, 1));
        let shot = talk.receive(&fixtures::event(event::SHOT_TRIGGERED, Value::Null));
        assert_eq!(ready_edges(&shot), vec![false]);
        assert_eq!(talk.session.active_balls(), 0, "the ball just hit is gone");
        let next = talk.receive(&ball_view(true, 1));
        assert_eq!(ready_edges(&next), vec![true]);
        assert!(
            next.iter()
                .any(|o| matches!(o, Output::Alignment(a) if a.active_balls == 1)),
            "the first view after the shot is sent again: {next:?}"
        );
        // Without a ball view first, a shot sends no edge.
        let mut quiet = Talk::new(desired());
        let shot = quiet.receive(&fixtures::event(event::SHOT_TRIGGERED, Value::Null));
        assert!(ready_edges(&shot).is_empty());
        assert_eq!(quiet.session.ball_ready(), None);
    }

    /// `9053 HittingAreaData` is read like `2034`: the coordinates go on, the
    /// tilt only when it changes.
    #[test]
    fn hitting_area_9053_reports_tilt_changes_only() {
        let area = |status: &str| {
            json!({
                "EventID": 9053, "EventName": "APIEvent::HittingAreaData",
                "EventNumber": 1, "DeviceID": 0, "IsEncrypted": false,
                "Data": {"rx1": 10, "ry1": 20, "tiltAngleStatus": status},
            })
            .to_string()
            .into_bytes()
        };
        let tilts = |outputs: &[Output]| -> Vec<Tilt> {
            outputs
                .iter()
                .filter_map(|o| match o {
                    Output::TiltChanged(tilt) => Some(*tilt),
                    _ => None,
                })
                .collect()
        };
        let mut talk = Talk::new(desired());
        let first = talk.receive(&area("OK"));
        assert!(!ignored(&first), "9053 is no longer ignored: {first:?}");
        assert_eq!(tilts(&first), vec![Tilt::Level]);
        assert!(first
            .iter()
            .any(|o| matches!(o, Output::BallPosition(p) if p.tilt == Some(Tilt::Level))));
        let again = talk.receive(&area("OK"));
        assert!(tilts(&again).is_empty(), "no repeat: {again:?}");
        assert_eq!(
            tilts(&talk.receive(&area("tiltedTooFront"))),
            vec![Tilt::TooFarForward]
        );
        assert!(tilts(&talk.receive(&area("tiltedTooFront"))).is_empty());
        assert_eq!(tilts(&talk.receive(&area("OK"))), vec![Tilt::Level]);
        // A sample with no tilt says nothing about it.
        let no_tilt = talk.receive(&fixtures::event(
            event::HITTING_AREA_DATA,
            json!({"rx1": 1}),
        ));
        assert!(tilts(&no_tilt).is_empty());
        assert!(!ignored(&no_tilt));
    }

    /// The log lines (INFO and WARN) of these outputs.
    fn lines(outputs: &[Output]) -> Vec<String> {
        outputs
            .iter()
            .filter_map(|o| match o {
                Output::Info(t) | Output::Warn(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    fn count_sent(talk: &mut Talk, id: u64) -> usize {
        let mut n = 0;
        while let Some(command) = talk.sent() {
            if command["CommandID"] == id {
                n += 1;
            }
            talk.answer(&command, 0, Value::Null);
        }
        n
    }

    /// (a) One intent, one ArmDevice; confirmed, nothing more goes out however
    /// long the session runs.
    #[test]
    fn an_arm_intent_sends_one_command_and_a_confirmed_arm_is_never_repeated() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        let mut arms = 0;
        while let Some(command) = talk.sent() {
            let id = command["CommandID"].as_u64().unwrap();
            if id == 10004 {
                arms += 1;
            }
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
        talk.receive(&fixtures::event(2007, Value::Null));
        assert_eq!(arms, 1);
        for _ in 0..30 {
            talk.wait(1_000);
            assert!(talk.sent().is_none());
        }
        // The unit loses its arm state by itself (no shot): left as it is.
        let outputs = talk.receive(&fixtures::event(2008, Value::Null));
        assert!(!talk.session.is_armed());
        let outputs = [outputs, talk.wait(10)].concat();
        assert!(talk.sent().is_none(), "no ARM for an unrequested disarm");
        assert!(
            lines(&outputs)
                .contains(&"unit disarmed itself (not requested); leaving it as is".to_string()),
            "{outputs:?}"
        );
    }

    /// (b) The 2026-12-24 loop: the unit re-arms itself every 270 ms for 60 s
    /// of session time. FW 6 self-arm rule (2026-12-26): a rate-limited
    /// Disarm each time (at most one per 5 s), at most five in a row, then
    /// one warning and nothing more. Before this the session sent exactly
    /// one and only logged; the unit's real state was wrong in the UI.
    #[test]
    fn a_unit_that_rearms_itself_after_a_disarm_is_disarmed_rate_limited_then_left() {
        let mut talk = Talk::new(desired());
        talk.run();
        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted.clone());
        talk.run();
        assert!(talk.session.is_armed());
        wanted.armed = false;
        talk.session.set_desired(wanted);
        let mut disarm_at: Vec<u64> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        for i in 0..(60_000 / 270) {
            if let Some(command) = talk.sent() {
                if command["CommandID"] == 10005 {
                    disarm_at.push(i * 270);
                    talk.answer(&command, 0, Value::Null);
                    talk.receive(&fixtures::event(2008, Value::Null));
                    // The unit arms itself again right after every disarm.
                    talk.receive(&fixtures::event(2007, Value::Null));
                }
            }
            notes.extend(lines(&talk.wait(270)));
            // ... and again by itself, in between.
            talk.receive(&fixtures::event(2008, Value::Null));
            talk.receive(&fixtures::event(2007, Value::Null));
        }
        assert_eq!(
            disarm_at.len(),
            usize::from(self_arm::MAX_IN_A_ROW),
            "{disarm_at:?} {notes:?}"
        );
        assert!(
            disarm_at.windows(2).all(|w| w[1] - w[0] >= 5_000),
            "at most one Disarm per 5 s: {disarm_at:?}"
        );
        assert_eq!(
            notes
                .iter()
                .filter(|t| t.as_str() == self_arm::GIVE_UP_WARNING)
                .count(),
            1,
            "{notes:?}"
        );
    }

    /// A user ARM always wins: a unit that is armed while armed is wanted
    /// never gets a Disarm, however often it reports itself armed.
    #[test]
    fn a_unit_armed_while_armed_is_wanted_never_gets_a_disarm() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.run();
        for _ in 0..30 {
            talk.receive(&fixtures::event(2008, Value::Null));
            talk.receive(&fixtures::event(2007, Value::Null));
            talk.wait(1_000);
            while let Some(command) = talk.sent() {
                assert_ne!(
                    command["CommandID"], 10005,
                    "no Disarm while armed is wanted"
                );
                talk.answer(&command, 0, Value::Null);
            }
        }
    }

    /// (c) No confirmation within 10 s: up to three attempts in all, then a
    /// warning and stop.
    #[test]
    fn an_unconfirmed_arm_is_tried_three_times_then_warned_about() {
        let mut talk = Talk::new(desired());
        talk.run();
        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted);
        let mut arms = 0;
        let mut notes: Vec<String> = Vec::new();
        let mut outputs_all: Vec<Output> = Vec::new();
        for _ in 0..60 {
            // Setup commands are answered; the ArmDevice is never answered.
            while let Some(command) = talk.sent() {
                if command["CommandID"] == 10004 {
                    arms += 1;
                } else {
                    talk.answer(&command, 0, Value::Null);
                }
            }
            let outputs = talk.wait(1_000);
            notes.extend(lines(&outputs));
            outputs_all.extend(outputs);
        }
        assert_eq!(arms, 3, "the command and its two retries");
        for line in [
            "ARM not confirmed after 10 s; retrying (2/3)",
            "ARM not confirmed after 10 s; retrying (3/3)",
        ] {
            assert!(notes.contains(&line.to_string()), "{notes:?}");
        }
        assert!(outputs_all
            .iter()
            .any(|o| matches!(o, Output::Warn(t) if t == "unit did not confirm Arm/Disarm")));
        assert!(
            outputs_all
                .iter()
                .any(|o| matches!(o, Output::Notice(t) if t.contains("did not get ready"))),
            "the existing notice style"
        );
    }

    /// Confirmed on the second attempt: two commands; a superseded intent
    /// is not retried; any confirmation ends the attempts.
    #[test]
    fn the_attempts_stop_on_a_confirmation_or_a_newer_intent() {
        let arms_until = |talk: &mut Talk, rounds: usize, on_round: Option<(usize, &[u8])>| {
            let mut arms = 0;
            for round in 0..rounds {
                while let Some(command) = talk.sent() {
                    if command["CommandID"] == 10004 {
                        arms += 1;
                    } else {
                        talk.answer(&command, 0, Value::Null);
                    }
                }
                if let Some((at, message)) = on_round {
                    if round == at {
                        talk.receive(message);
                    }
                }
                talk.wait(1_000);
            }
            arms
        };
        let mut wanted = desired();
        wanted.armed = true;

        // Confirmed by 2007 after the second attempt went out (about 11 s).
        let mut talk = Talk::new(desired());
        talk.run();
        talk.session.set_desired(wanted.clone());
        let event = serde_json::to_vec(&json!({
            "EventID": 2007, "EventName": "APIEvent::DeviceArmed", "EventNumber": 1,
            "DeviceID": 0, "IsEncrypted": false, "Data": null,
        }))
        .unwrap();
        assert_eq!(arms_until(&mut talk, 60, Some((12, &event))), 2);

        // DeviceParams showing the armed state confirms as well.
        let mut talk = Talk::new(desired());
        talk.run();
        talk.session.set_desired(wanted.clone());
        let params = params_event(protocol::DEVICE_STATE_ARMED);
        assert_eq!(arms_until(&mut talk, 60, Some((12, &params))), 2);

        // A newer intent (DISARM clicked) ends the ARM attempts.
        let mut talk = Talk::new(desired());
        talk.run();
        talk.session.set_desired(wanted.clone());
        let mut arms = arms_until(&mut talk, 12, None);
        assert_eq!(arms, 2);
        let mut off = wanted.clone();
        off.armed = false;
        talk.session.set_desired(off);
        arms += arms_until(&mut talk, 40, None);
        assert_eq!(arms, 2, "no more ArmDevice once superseded");
    }

    /// (d) A refusal other than BUSY stops the intent at once; BUSY is retried
    /// after 1 s, three attempts in all.
    #[test]
    fn a_refused_command_stops_and_a_busy_one_is_tried_three_times() {
        let mut talk = Talk::new(desired());
        talk.run();
        let mut wanted = desired();
        wanted.armed = true;
        talk.session.set_desired(wanted.clone());
        let mut arms = 0;
        while let Some(command) = talk.sent() {
            if command["CommandID"] == 10004 {
                arms += 1;
                talk.answer(&command, -1, Value::Null);
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
        assert_eq!(arms, 1);
        for _ in 0..30 {
            talk.wait(1_000);
            assert!(talk.sent().is_none(), "a refused arm is not repeated");
        }

        // BUSY: attempts one second apart, three in all.
        let mut talk = Talk::new(desired());
        talk.run();
        talk.session.set_desired(wanted);
        let mut busy_arms = 0;
        for _ in 0..40 {
            while let Some(command) = talk.sent() {
                if command["CommandID"] == 10004 {
                    busy_arms += 1;
                    talk.answer(&command, protocol::BUSY, Value::Null);
                } else {
                    talk.answer(&command, 0, Value::Null);
                }
            }
            talk.wait(1_000);
        }
        assert_eq!(busy_arms, 3);
    }

    /// (e) The unit disarms itself after a shot and the simulator still
    /// wants it armed: one ArmDevice per shot.
    #[test]
    fn the_post_shot_rearm_is_one_arm_per_shot() {
        let (mut talk, _) = armed_talk();
        talk.receive(&fixtures::event(2007, Value::Null));
        for shot in 1..=3 {
            talk.receive(&fixtures::event(9043, Value::Null));
            talk.receive(&fixtures::event(2008, Value::Null));
            let arms = count_sent(&mut talk, 10004);
            assert_eq!(arms, 1, "shot {shot}");
            talk.receive(&fixtures::event(2007, Value::Null));
            for _ in 0..5 {
                talk.wait(1_000);
                assert!(talk.sent().is_none());
            }
        }
    }

    /// Two quick user clicks, ARM then DISARM: one command each, in order.
    #[test]
    fn arm_then_disarm_clicks_send_two_commands_in_order() {
        let mut talk = Talk::new(desired());
        talk.run();
        let mut wanted = desired();
        wanted.armed = true;
        wanted.arm_requests = 1;
        talk.session.set_desired(wanted.clone());
        let mut ids = Vec::new();
        // Run the setup up to the ArmDevice, then click DISARM before the
        // unit has answered it.
        loop {
            let command = talk.sent().expect("a command");
            let id = command["CommandID"].as_u64().unwrap();
            ids.push(id);
            if id == 10004 {
                wanted.armed = false;
                talk.session.set_desired(wanted.clone());
                talk.answer(&command, 0, Value::Null);
                break;
            }
            talk.answer(&command, 0, Value::Null);
        }
        let disarm = talk.sent().expect("the disarm follows");
        assert_eq!(disarm["CommandID"], 10005);
        talk.answer(&disarm, 0, Value::Null);
        assert!(talk.sent().is_none());
        assert_eq!(ids.iter().filter(|i| **i == 10004).count(), 1);
    }

    fn params_event(state: u8) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "EventID": 2006,
            "EventName": "APIEvent::DeviceParams",
            "EventNumber": 1,
            "DeviceID": 0,
            "IsEncrypted": false,
            "Data": { "State": state },
        }))
        .unwrap()
    }

    /// Runs the setup to the end; the ids sent and the log lines seen.
    fn run_logged(talk: &mut Talk) -> (Vec<u64>, Vec<String>) {
        let mut ids = Vec::new();
        let mut notes = Vec::new();
        while let Some(command) = talk.sent() {
            let id = command["CommandID"].as_u64().unwrap();
            ids.push(id);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
            notes.extend(lines(&talk.wait(10)));
        }
        (ids, notes)
    }

    /// A unit already armed when the session starts, the app wanting it
    /// disarmed: one DisarmDevice at once; when the unit arms itself again
    /// the FW 6 self-arm rule applies (one per 5 s, five in a row).
    #[test]
    fn a_unit_armed_at_session_start_is_disarmed_first_then_rate_limited() {
        let mut talk = Talk::new(desired());
        talk.receive(&params_event(protocol::DEVICE_STATE_ARMED));
        let (ids, notes) = run_logged(&mut talk);
        assert_eq!(ids.iter().filter(|i| **i == 10005).count(), 1, "{ids:?}");
        assert!(
            notes.contains(&"unit was already armed at session start; disarming once".to_string()),
            "{notes:?}"
        );
        assert!(notes.contains(&"Disarm sent by the session (desired: disarmed)".to_string()));
        talk.receive(&fixtures::event(2008, Value::Null));
        // The unit arms itself again every second for 20 s (and the same
        // session reports its state again): the FW 6 self-arm rule allows
        // one Disarm per 5 s, so at most four more, never one per event.
        let mut more = 0;
        for _ in 0..20 {
            talk.receive(&fixtures::event(2007, Value::Null));
            talk.receive(&params_event(protocol::DEVICE_STATE_ARMED));
            talk.wait(1_000);
            while let Some(command) = talk.sent() {
                if command["CommandID"] == 10005 {
                    more += 1;
                }
                talk.answer(&command, 0, Value::Null);
            }
            talk.receive(&fixtures::event(2008, Value::Null));
        }
        assert!((1..=4).contains(&more), "rate-limited: {more}");
    }

    /// The 2026-12-26 live run: the unit toggles itself (2007/2008) while
    /// the pipeline is busy with the handshake — the queued Disarm never
    /// goes out and the unit's own 2008 keeps completing the unsent intent.
    /// The decision line is logged once per [`SELF_NOTE_GAP`], and the send
    /// line never fires without a send.
    #[test]
    fn a_toggle_storm_with_a_blocked_pipeline_logs_one_decision_per_gap() {
        let mut talk = Talk::new(desired());
        let mut queued = 0;
        let mut sent_lines = 0;
        let mut ids = Vec::new();
        // 12 s of the FW 6.0.9 storm: 2007/2008 every second, nothing
        // answered, so the handshake keeps the pipeline busy and the
        // queued Disarm never goes out.
        for _ in 0..12 {
            talk.receive(&fixtures::event(2007, Value::Null));
            talk.receive(&fixtures::event(2008, Value::Null));
            if let Some(command) = talk.sent() {
                ids.push(command["CommandID"].as_u64().unwrap());
            }
            for line in lines(&talk.wait(1_000)) {
                match line.as_str() {
                    "unit armed itself (not requested); disarm queued" => queued += 1,
                    "self-arm guard: DisarmDevice sent" => sent_lines += 1,
                    _ => {}
                }
            }
        }
        assert!(!ids.contains(&10005), "no Disarm went out: {ids:?}");
        assert_eq!(sent_lines, 0, "no send without a send");
        // One decision line per 10 s gap over the 12 s storm, never one
        // per event: the old code logged every 2007 (3x in 0.5 s live).
        assert_eq!(queued, 2, "{queued} decision lines, ids {ids:?}");
    }

    #[test]
    fn a_unit_armed_at_start_that_is_wanted_armed_or_disarmed_at_start_needs_no_command() {
        // Armed at start, the app wants it armed: no ArmDevice, no disarm.
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.receive(&params_event(protocol::DEVICE_STATE_ARMED));
        let (ids, _) = run_logged(&mut talk);
        assert!(!ids.contains(&10004) && !ids.contains(&10005), "{ids:?}");
        // Disarmed at start, the app wants it disarmed: no command.
        let mut talk = Talk::new(desired());
        talk.receive(&params_event(1));
        let (ids, notes) = run_logged(&mut talk);
        assert!(!ids.contains(&10004) && !ids.contains(&10005), "{ids:?}");
        assert!(!notes.iter().any(|n| n.contains("already armed")));
        // ... and a later self-arm is only logged by the unit-changed path.
        talk.receive(&params_event(protocol::DEVICE_STATE_ARMED));
        talk.wait(1_000);
        assert!(talk.sent().is_none());
        // A shot in progress (State 5) at start is left alone.
        let mut talk = Talk::new(desired());
        talk.receive(&params_event(protocol::DEVICE_STATE_TRIGGERED));
        let (ids, _) = run_logged(&mut talk);
        assert!(!ids.contains(&10005), "{ids:?}");
    }

    /// Everything sent while the clock runs `secs` seconds: setup answered,
    /// Wake and Arm left unanswered. The command ids in order.
    fn ids_over(talk: &mut Talk, secs: usize) -> Vec<u64> {
        let mut ids = Vec::new();
        for _ in 0..secs {
            while let Some(command) = talk.sent() {
                let id = command["CommandID"].as_u64().unwrap();
                ids.push(id);
                if id != 10004 && id != 10006 {
                    talk.answer(&command, 0, Value::Null);
                }
            }
            talk.wait(1_000);
        }
        ids
    }

    /// A session whose setup is done and whose unit is disarmed and asleep:
    /// the next ARM needs nothing but the Arm (and the wake).
    fn sleeping_talk() -> Talk {
        let mut talk = Talk::new(arm_wish());
        talk.run();
        let mut off = arm_wish();
        off.armed = false;
        talk.session.set_desired(off);
        talk.run();
        assert!(!talk.session.is_armed());
        talk.receive(&fixtures::event(2010, Value::Null));
        talk
    }

    fn arm_again() -> Desired {
        Desired {
            arm_requests: 2,
            ..arm_wish()
        }
    }

    /// Run the setup, answering everything with success; a `10012` gets the
    /// unit's sleep answer. The command ids sent and the info lines logged.
    fn run_with_sleep_answer(talk: &mut Talk) -> (Vec<u64>, Vec<String>) {
        let mut ids = Vec::new();
        let mut notes = Vec::new();
        for _ in 0..4 {
            while let Some(command) = talk.sent() {
                let id = command["CommandID"].as_u64().unwrap();
                ids.push(id);
                let outputs = if id == 4029 {
                    talk.receive(&fixtures::event(9040, Value::Null))
                } else if id == 10012 {
                    talk.answer(&command, 0, json!({"SleepSec": 300, "TurnOffSec": 600}))
                } else {
                    talk.answer(&command, 0, Value::Null)
                };
                notes.extend(lines(&outputs));
            }
            notes.extend(lines(&talk.wait(1_000)));
        }
        (ids, notes)
    }

    /// Opt in: the read-only query goes out once after the setup, the answer
    /// is logged, and no ConfigureSleep is sent by it. Not opted in: nothing.
    #[test]
    fn the_sleep_query_is_read_only_once_and_opt_in() {
        let mut talk = Talk::new(desired());
        talk.session.set_query_sleep(true);
        let (ids, notes) = run_with_sleep_answer(&mut talk);
        assert_eq!(ids.iter().filter(|i| **i == 10012).count(), 1, "{ids:?}");
        assert!(
            !ids.contains(&10011),
            "never writes the sleep config: {ids:?}"
        );
        assert!(
            notes.contains(&"Sleep configuration (read-only): sleep 300s, off 600s".to_string()),
            "{notes:?}"
        );

        let mut talk = Talk::new(desired());
        let (ids, notes) = run_with_sleep_answer(&mut talk);
        assert!(!ids.contains(&10012) && !ids.contains(&10011), "{ids:?}");
        assert!(!notes.iter().any(|n| n.contains("Sleep configuration")));
    }

    /// No answer within the window: one "not answered" line, no retry.
    #[test]
    fn an_unanswered_sleep_query_says_so_and_is_not_repeated() {
        let mut talk = Talk::new(desired());
        talk.session.set_query_sleep(true);
        let mut ids = Vec::new();
        let mut notes = Vec::new();
        for _ in 0..30 {
            while let Some(command) = talk.sent() {
                let id = command["CommandID"].as_u64().unwrap();
                ids.push(id);
                if id == 4029 {
                    talk.receive(&fixtures::event(9040, Value::Null));
                } else if id != 10012 {
                    talk.answer(&command, 0, Value::Null);
                }
            }
            notes.extend(lines(&talk.wait(1_000)));
        }
        assert_eq!(ids.iter().filter(|i| **i == 10012).count(), 1, "{ids:?}");
        assert!(
            notes.contains(&"Sleep configuration (read-only): not answered".to_string()),
            "{notes:?}"
        );
    }

    fn arm_wish() -> Desired {
        let mut wanted = desired();
        wanted.armed = true;
        wanted.arm_requests = 1;
        wanted
    }

    /// A sleeping unit is woken once before the first Arm (fire-and-forget:
    /// the Arm follows at once); an awake one is not woken.
    #[test]
    fn a_sleeping_unit_is_woken_once_before_the_arm_and_an_awake_one_is_not() {
        let mut talk = sleeping_talk();
        talk.session.set_desired(arm_again());
        // The Arm is answered this time.
        let mut ids = Vec::new();
        let mut notes = Vec::new();
        for _ in 0..3 {
            while let Some(command) = talk.sent() {
                let id = command["CommandID"].as_u64().unwrap();
                ids.push(id);
                if id == 10006 {
                    assert!(command["Data"].is_null() || command.get("Data").is_none());
                } else {
                    talk.answer(&command, 0, Value::Null);
                }
            }
            notes.extend(lines(&talk.wait(10)));
        }
        let wakes = ids.iter().filter(|i| **i == 10006).count();
        assert_eq!(wakes, 1, "{ids:?}");
        let at = ids.iter().position(|i| *i == 10006).unwrap();
        assert_eq!(ids[at + 1], 10004, "the Arm follows the wake: {ids:?}");
        assert_eq!(ids.iter().filter(|i| **i == 10004).count(), 1);
        assert!(
            notes.contains(&"Wake sent: the unit was asleep".to_string()),
            "{notes:?}"
        );

        // Awake: no wake. A disarm never wakes either.
        let mut talk = sleeping_talk();
        talk.receive(&fixtures::event(2007, Value::Null));
        talk.receive(&fixtures::event(2008, Value::Null));
        talk.session.set_desired(arm_again());
        let ids = ids_over(&mut talk, 3);
        assert!(ids.contains(&10004) && !ids.contains(&10006), "{ids:?}");
        // Asleep, but a DISARM never wakes: the unit is armed by itself first.
        let mut talk = sleeping_talk();
        talk.receive(&fixtures::event(2007, Value::Null));
        let mut off = arm_again();
        off.armed = false;
        talk.session.set_desired(off);
        let ids = ids_over(&mut talk, 3);
        assert!(ids.contains(&10005) && !ids.contains(&10006), "{ids:?}");
    }

    /// An Arm nobody confirms while the unit sleeps: a wake before each of
    /// the three attempts, no more.
    #[test]
    fn an_unconfirmed_arm_of_a_sleeping_unit_wakes_before_each_attempt() {
        let mut talk = sleeping_talk();
        talk.session.set_desired(arm_again());
        let ids = ids_over(&mut talk, 60);
        let pairs: Vec<u64> = ids
            .into_iter()
            .filter(|i| *i == 10004 || *i == 10006)
            .collect();
        assert_eq!(pairs, vec![10006, 10004, 10006, 10004, 10006, 10004]);
    }

    /// `2007` shows the unit up: the sleeping flag is gone.
    #[test]
    fn the_sleeping_flag_is_cleared_by_2007() {
        let mut talk = sleeping_talk();
        talk.receive(&fixtures::event(2007, Value::Null));
        talk.receive(&fixtures::event(2008, Value::Null));
        talk.session.set_desired(arm_again());
        let ids = ids_over(&mut talk, 3);
        assert!(ids.contains(&10004) && !ids.contains(&10006), "{ids:?}");
    }

    /// An armed session: the whole setup answered with success.
    fn armed_talk() -> (Talk, Desired) {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted.clone());
        let ids = talk.run();
        assert_eq!(ids.last(), Some(&10004), "{ids:?}");
        assert!(talk.session.is_armed());
        (talk, wanted)
    }

    /// FW 6.0.9's `2007 DeviceArmed` arms the session and never starts shot
    /// processing (no PROCESSING SHOT, no "No shot data arrived" later);
    /// `2008 DeviceDisarmed` disarms it and is no club event.
    #[test]
    fn event_2007_arms_without_processing_and_2008_disarms() {
        let mut talk = Talk::new(desired());
        let outputs = talk.receive(&fixtures::event(2007, Value::Null));
        assert!(!ignored(&outputs), "{outputs:?}");
        assert!(talk.session.is_armed());
        assert!(!talk.session.is_processing_shot(), "an arm is not a shot");
        let later = talk.wait(10_500);
        assert!(
            !later
                .iter()
                .any(|o| matches!(o, Output::Notice(t) if t.contains("No shot data"))),
            "{later:?}"
        );
        let outputs = talk.receive(&fixtures::event(2008, Value::Null));
        assert!(!talk.session.is_armed());
        assert!(
            !outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("club"))),
            "2008 is no club event: {outputs:?}"
        );
        // 9043 is the shot trigger.
        talk.receive(&fixtures::event(9043, Value::Null));
        assert!(talk.session.is_processing_shot());
    }

    /// The multi-shot freeze: after Shot #1 the unit disarms by itself
    /// (`2008`). The session must stop counting itself armed and arm again
    /// at once with `10004 ArmDevice`, so Shot #2 is armed for.
    #[test]
    fn after_shot_1_and_the_2008_auto_disarm_the_session_rearms_at_once_for_shot_2() {
        let (mut talk, _) = armed_talk();
        // Shot #1: trigger, numbers, end.
        talk.receive(&fixtures::event(9043, Value::Null));
        let outputs = talk.receive(&fixtures::event(9005, fixtures::shot()));
        let outputs = [
            outputs,
            talk.receive(&fixtures::event(
                9046,
                json!({"attackAngle": -1.0, "clubPath": 0.5}),
            )),
        ]
        .concat();
        assert_eq!(shots(&outputs), 1, "{outputs:?}");
        talk.receive(&fixtures::event(9057, Value::Null));
        assert!(
            talk.session.is_armed(),
            "still armed until the unit says otherwise"
        );
        // The post-shot auto-disarm.
        talk.receive(&fixtures::event(2008, Value::Null));
        assert!(!talk.session.is_armed(), "2008 clears the armed state");
        // No wait: the very next message re-arms.
        let next = talk.sent().expect("the session re-arms at once");
        assert_eq!(next["CommandID"], 10004);
        assert_eq!(next["CommandName"], "APICommand::ArmDevice");
        talk.answer(&next, 0, Value::Null);
        talk.receive(&fixtures::event(2007, Value::Null));
        assert!(talk.session.is_armed());
        // Shot #2 goes out as well.
        talk.receive(&fixtures::event(9043, Value::Null));
        let outputs = talk.receive(&fixtures::event(9005, fixtures::shot()));
        let outputs = [outputs, talk.wait(1_000)].concat();
        assert_eq!(shots(&outputs), 1, "shot #2: {outputs:?}");
    }

    /// A disarm without a shot (the unit took a rest) is the unit's own
    /// doing: logged, left as it is, no ARM follows.
    #[test]
    fn a_disarm_without_a_shot_is_left_alone() {
        let (mut talk, _) = armed_talk();
        talk.receive(&fixtures::event(2008, Value::Null));
        assert!(!talk.session.is_armed());
        for _ in 0..10 {
            talk.wait(1_000);
            assert!(talk.sent().is_none(), "no ARM for the unit's own disarm");
        }
    }

    /// `10009`/`10010` go out when the arm state allows them: Shot Vision
    /// starts only while armed, Impact Vision only while disarmed; a stop
    /// always. `9000`/`9001` come back as camera outputs.
    /// Impact Vision on a disarmed unit streams without any Arm or Disarm.
    #[test]
    fn impact_vision_while_disarmed_sends_no_arm_or_disarm() {
        let mut talk = Talk::new(desired());
        talk.run();
        talk.session.request_camera(true, CAMERA_DISARMED);
        let mut ids = Vec::new();
        for _ in 0..6 {
            while let Some(c) = talk.sent() {
                ids.push(c["CommandID"].as_u64().unwrap());
                talk.answer(&c, 0, Value::Null);
            }
            talk.wait(10);
        }
        assert!(ids.contains(&10009), "{ids:?}");
        assert!(!ids.contains(&10004) && !ids.contains(&10005), "{ids:?}");
    }

    #[test]
    fn camera_streams_follow_the_arm_state() {
        let mut talk = Talk::new(desired());
        assert!(talk.run().ends_with(&[10007]));
        // Disarmed: Impact Vision opens the session first (an idle unit
        // refuses the start), then starts.
        talk.session.request_camera(true, CAMERA_DISARMED);
        let info = talk.sent().unwrap();
        assert_eq!(info["CommandID"], 10008, "session info first");
        talk.answer(&info, 0, Value::Null);
        let open = talk.sent().unwrap();
        assert_eq!(open["CommandID"], 10002, "StartSession, no arm");
        talk.answer(&open, 0, Value::Null);
        let start = talk.sent().unwrap();
        assert_eq!(start["CommandID"], 10009);
        assert_eq!(start["Data"]["CameraId"], 1);
        assert_eq!(start["IsEncrypted"], false);
        talk.answer(&start, 0, Value::Null);
        let started = talk.receive(&fixtures::event(
            9000,
            json!({"CameraId": 1, "Url": "rtsp://0.0.0.0:1554/rapsodo/impact", "Width": 640, "Height": 480, "Fps": 30}),
        ));
        assert!(
            matches!(&started[..], [Output::CameraStarted(d)] if d["CameraId"] == 1),
            "{started:?}"
        );
        // The open session sends its settings (the club); no ARM goes out.
        while let Some(next) = talk.sent() {
            assert_ne!(next["CommandID"], 10004, "no ARM for a camera");
            assert_ne!(next["CommandID"], 10009, "no second start");
            talk.answer(&next, 0, Value::Null);
        }
        // Disarmed: Shot Vision starts at once (the official DISARM_RS view)
        // and no ARM goes out for it.
        talk.session.request_camera(true, CAMERA_ARMED);
        let start = talk.sent().unwrap();
        assert_eq!(
            (
                start["CommandID"].as_u64(),
                start["Data"]["CameraId"].as_u64()
            ),
            (Some(10009), Some(0))
        );
        talk.answer(&start, 0, Value::Null);
        assert!(talk.sent().is_none(), "no ARM for Shot Vision");
        // The unit is armed by someone else (the simulator, in game).
        talk.receive(&fixtures::event(2007, Value::Null));
        // Armed: Impact Vision starts at once too (FW 6 allows both cameras
        // while armed); a stop goes at once as well.
        talk.session.request_camera(true, CAMERA_DISARMED);
        let armed_start = talk.sent().unwrap();
        assert_eq!(
            (
                armed_start["CommandID"].as_u64(),
                armed_start["Data"]["CameraId"].as_u64()
            ),
            (Some(10009), Some(1))
        );
        talk.answer(&armed_start, 0, Value::Null);
        talk.session.request_camera(false, CAMERA_ARMED);
        let stop = talk.sent().unwrap();
        assert_eq!(
            (
                stop["CommandID"].as_u64(),
                stop["Data"]["CameraId"].as_u64()
            ),
            (Some(10010), Some(0))
        );
        talk.answer(&stop, 0, Value::Null);
        let stopped = talk.receive(&fixtures::event(9001, json!({"CameraId": 0})));
        assert!(
            matches!(&stopped[..], [Output::CameraStopped(0)]),
            "{stopped:?}"
        );
        // A refused start names its camera.
        talk.receive(&fixtures::event(2008, Value::Null));
        talk.session.request_camera(true, CAMERA_DISARMED);
        let start = talk.sent().unwrap();
        assert_eq!(start["Data"]["CameraId"], 1);
        let refused = talk.answer(&start, 16, Value::Null);
        assert!(
            refused
                .iter()
                .any(|o| matches!(o, Output::CameraFailed(1, _))),
            "{refused:?}"
        );
    }

    /// FW 6 allows both cameras while the unit is ARMED (Impact Vision armed
    /// proven on MLM2PRO FW 6.0.9 and MLM2XPRO; Shot Vision armed untested,
    /// the user accepted the risk): no start waits, none sends ARM/DISARM.
    #[test]
    fn both_cameras_start_while_armed_without_arm_or_disarm() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.run();
        talk.receive(&fixtures::event(2007, Value::Null));
        while let Some(next) = talk.sent() {
            talk.answer(&next, 0, Value::Null);
        }
        for camera in [CAMERA_DISARMED, CAMERA_ARMED] {
            talk.session.request_camera(true, camera);
            let start = talk.sent().unwrap();
            assert_eq!(
                (
                    start["CommandID"].as_u64(),
                    start["Data"]["CameraId"].as_u64()
                ),
                (Some(10009), Some(u64::from(camera)))
            );
            talk.answer(&start, 0, Value::Null);
            assert!(talk.sent().is_none(), "no ARM/DISARM for camera {camera}");
        }
        let ball = camera_command_allowed(Command::StartCameraStream, CAMERA_DISARMED, true);
        assert!(ball);
    }

    #[test]
    fn end_stale_session_sends_10003_once_after_auth_before_10008() {
        for code in [0, protocol::IN_SESSION, protocol::BUSY, 2] {
            let mut wanted = desired();
            wanted.armed = true;
            let mut talk = Talk::new(wanted);
            talk.session
                .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
            talk.session.set_end_stale_session(true);
            let mut ids = Vec::new();
            while let Some(command) = talk.sent() {
                let id = command["CommandID"].as_u64().unwrap();
                ids.push(id);
                match id {
                    4029 => {
                        talk.receive(&fixtures::event(9040, Value::Null));
                    }
                    10003 => {
                        let outputs = talk.answer(&command, code, Value::Null);
                        assert!(
                            !outputs.iter().any(|o| matches!(o, Output::NotSignedIn(..))),
                            "stale 10003 error must not trigger NotSignedIn (code {code})"
                        );
                        assert!(
                            !outputs.iter().any(|o| matches!(o, Output::Notice(_))),
                            "stale 10003 error must not show a notice (code {code})"
                        );
                        assert_eq!(talk.session.last_failed(), None);
                    }
                    _ => {
                        talk.answer(&command, 0, Value::Null);
                    }
                }
            }
            assert_eq!(
                ids,
                [6000, 4029, 10026, 10007, 10001, 10003, 10008, 10002, 10021, 10004],
                "code {code}"
            );
            assert_eq!(ids.iter().filter(|&&id| id == 10003).count(), 1);
        }

        // Timeout on stale 10003 also clears and continues normally.
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        talk.session.set_end_stale_session(true);
        let mut ids = Vec::new();
        while let Some(command) = talk.sent() {
            let id = command["CommandID"].as_u64().unwrap();
            ids.push(id);
            match id {
                4029 => {
                    talk.receive(&fixtures::event(9040, Value::Null));
                }
                10003 => {
                    talk.wait(Command::EndSession.timeout().as_millis() as u64);
                    assert_eq!(talk.session.last_failed(), None);
                }
                _ => {
                    talk.answer(&command, 0, Value::Null);
                }
            }
        }
        assert_eq!(
            ids,
            [6000, 4029, 10026, 10007, 10001, 10003, 10008, 10002, 10021, 10004]
        );
    }

    /// The stale `2006 State` report — what the CheckBattery answer carries
    /// — arms the session before the stale `EndSession` runs. 10003 must
    /// clear that flag, or the new session's arm would be skipped and the
    /// unit left idle.
    #[test]
    fn end_stale_session_clears_the_armed_flag_so_the_arm_is_not_skipped() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        talk.session.set_end_stale_session(true);
        // The unit's stale report, as the CheckBattery answer carries it:
        // armed before the session even started.
        let params_2006 = serde_json::to_vec(&json!({
            "EventID": 2006,
            "EventName": "APIEvent::DeviceParams",
            "EventNumber": 1,
            "DeviceID": 0,
            "IsEncrypted": false,
            "Data": { "State": protocol::DEVICE_STATE_ARMED },
        }))
        .unwrap();
        talk.receive(&params_2006);
        assert!(talk.session.is_armed(), "the stale report arms the session");
        let mut ids = Vec::new();
        while let Some(command) = talk.sent() {
            let id = command["CommandID"].as_u64().unwrap();
            ids.push(id);
            if id == 4029 {
                talk.receive(&fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&command, 0, Value::Null);
            }
        }
        // 10003 ran, the stale arm is forgotten, and the new session's
        // setup and arm follow — 10004 is not skipped.
        assert_eq!(
            ids,
            [6000, 4029, 10026, 10007, 10001, 10003, 10008, 10002, 10021, 10004],
            "the arm must not be skipped after the stale EndSession"
        );
    }

    #[test]
    fn device_params_2006_state_skips_redundant_arm_but_never_skips_disarm() {
        for state in [
            protocol::DEVICE_STATE_ARMED,
            protocol::DEVICE_STATE_TRIGGERED,
        ] {
            let mut wanted = desired();
            wanted.armed = true;
            let mut talk = Talk::new(wanted);
            let params_2006 = serde_json::to_vec(&json!({
                "EventID": 2006,
                "EventName": "APIEvent::DeviceParams",
                "EventNumber": 1,
                "DeviceID": 0,
                "IsEncrypted": false,
                "Data": { "State": state },
            }))
            .unwrap();
            talk.receive(&params_2006);
            assert!(
                talk.session.is_armed(),
                "state {state} marks armed when wanting arm"
            );
            let ids = talk.run();
            assert!(
                !ids.contains(&10004),
                "redundant 10004 should be skipped for state {state}: {ids:?}"
            );
        }

        // Disarming is never skipped even when DeviceParams reports Armed/triggered or idle.
        for state in [
            0u8,
            protocol::DEVICE_STATE_ARMED,
            protocol::DEVICE_STATE_TRIGGERED,
        ] {
            let (mut talk, mut wanted) = armed_talk();
            wanted.armed = false;
            talk.session.set_desired(wanted);
            let params_2006 = serde_json::to_vec(&json!({
                "EventID": 2006,
                "EventName": "APIEvent::DeviceParams",
                "EventNumber": 1,
                "DeviceID": 0,
                "IsEncrypted": false,
                "Data": { "State": state },
            }))
            .unwrap();
            talk.receive(&params_2006);
            assert!(
                talk.session.is_armed(),
                "DeviceParams state {state} must not clear armed before Disarm is sent"
            );
            let next = talk.sent().expect("Disarm 10005 must still be sent");
            assert_eq!(next["CommandID"], 10005);
        }
    }

    #[test]
    fn auth_failure_log_precedes_auth_finished_output() {
        let mut talk = Talk::new(desired());
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        // The session seeds its handshake with the pre-join steps (6000,
        // 4029, 10026, 10007); the appended auth command goes out after
        // them. Answer each with success until 10001 itself is pending
        // (4029 completes on its 9040 event, like `Talk::run`).
        let seq = loop {
            let sent = talk.sent().expect("a command to answer");
            let id = sent["CommandID"].as_u64().expect("command id");
            if id == 10001 {
                break sent["CommandNumber"].as_u64().expect("number") as u32;
            }
            if id == 4029 {
                talk.receive(&protocol::fixtures::event(9040, Value::Null));
            } else {
                talk.answer(&sent, 0, Value::Null);
            }
        };
        let reply = protocol::fixtures::result(seq, 4, Value::Null);
        let outputs = talk.session.on_message(&reply, talk.now);
        let log_idx = outputs
            .iter()
            .position(|o| matches!(o, Output::Log(t) if t.contains("APIAuthenticate failed")))
            .expect("failure log emitted");
        let finish_idx = outputs
            .iter()
            .position(|o| matches!(o, Output::AuthFinished(false, 4, _)))
            .expect("AuthFinished emitted");
        assert!(
            log_idx < finish_idx,
            "failure log must flush before AuthFinished triggers CoAP re-provision"
        );
    }
}
