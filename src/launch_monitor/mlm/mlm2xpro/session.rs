//! One connection's conversation with the unit, without I/O or a clock of its
//! own. [`link`](super::link) feeds it messages and time and writes what
//! [`Session::next_message`] returns.
//!
//! Only one command is in flight at a time. After the handshake the session
//! works towards [`Desired`].

use super::protocol::{
    self, event, BallAlignment, BallPosition, ClubParameters, Command, CommandResult, DeviceInfo,
    DeviceParams, ShotParameters,
};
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
/// Pause before arming again after the unit disarmed by itself.
const REARM_WAIT: Duration = Duration::from_secs(2);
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
    Alignment(BallAlignment),
    /// A shot, with the club data that was there when it went out, and how
    /// long after the unit's shot event it went out (the send log).
    Shot(Box<ShotParameters>, Option<ClubParameters>, std::time::Duration),
    /// Club data that arrived for a shot already sent (no club wait): the
    /// driver updates the stored shot with it; the simulator hears nothing.
    LateClub(ClubParameters),
    /// Something the user should read.
    Notice(String),
    Log(String),
    /// The connection is of no use; do not reconnect.
    Unusable(String),
    Lost(&'static str),
    /// The answer to `ApiAuthenticate`: whether it worked, the unit's code
    /// and the unit's message. Both the LAN modes and the Bluetooth link
    /// send that command; the LAN task may retry with other key material,
    /// and the Bluetooth link queues its one plaintext retry itself (see
    /// [`Session::set_auth_fallback`]), then carries on either way.
    AuthFinished(bool, i32, Option<String>),
    /// Event 2038: a file on the unit is ready to download.
    FileReady(Value),
    /// A post-login command (never `ApiAuthenticate`) was refused with code
    /// 2 ("not signed in") or 3 ("licence limitation"). The LAN task may
    /// recover (re-provision and re-authenticate); a transport with no
    /// recovery shows the activation notice for it ([`ACTIVATION_NOTICE`]).
    NotSignedIn(Command, i32),
}

/// The unit's code for a command it could not open under the key used.
const CODE_KEY_REJECTED: i32 = 14;

/// What the user reads when the unit wants the vendor's activation.
pub const ACTIVATION_NOTICE: &str =
    "This MLM2XPRO must be activated by Rapsodo first, which this app cannot do yet.";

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

#[derive(Default)]
struct Heartbeat {
    last: Option<Instant>,
    missed: u32,
    /// Silence only counts on a unit that has answered before.
    answered: bool,
}

pub struct Session {
    desired: Desired,
    handshake: VecDeque<(Command, Value)>,
    pending: Option<Pending>,
    retry: Option<Retry>,
    number: u32,
    armed: bool,
    in_session: bool,
    /// Data of the last `SetSessionInfo` and `ConfigureSleep`.
    info_sent: Option<Value>,
    club_sent: Option<String>,
    sleep_sent: Option<Value>,
    /// Arming failed or the unit asked for a rest; wait for the user.
    held: bool,
    arm_after: Option<Instant>,
    processing: Option<Instant>,
    club_data: Option<(ClubParameters, Instant)>,
    /// The shot waiting for its club data: payload, the deadline it goes out
    /// at, and when the unit's shot event arrived (the send log).
    shot: Option<(ShotParameters, Instant, Instant)>,
    /// When the last shot went out without waiting for club data: club data
    /// arriving within [`CLUB_DATA_AGE`] belongs to it.
    last_sent_at: Option<Instant>,
    heartbeat: Heartbeat,
    /// The Bluetooth diagnostic's plaintext fallback for `ApiAuthenticate`
    /// ([`Session::set_auth_fallback`]): once the encrypted form is refused
    /// with a code other than 103/16, it goes back at the front of the
    /// handshake. The LAN task walks its own key forms and never sets it.
    auth_fallback: Option<Value>,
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
    /// A shorter wait for `SetDeviceTime` (6000), which the LAN sets: right
    /// after the CoAP exchange the unit may stay silent on it while it
    /// answers `10001` at once.
    clock_wait: Option<Duration>,
    /// The partner id the handshake announced (`SetPartnerId`), kept for a
    /// re-provisioning handshake.
    partner_id: Option<String>,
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
/// device info. The vendor's connect runs the same three before its
/// ConnectNetwork (`ConnectionManager.connectNetworkLocked`,
/// `V3RdcBleConnector.switchToClientMode`); the session adds CheckBattery.
/// One builder, so the two paths cannot drift apart.
///
/// `ApiAuthenticate` (10001) runs AFTER these — the APK's `syncClock` /
/// `SetDeviceTime` always precedes V3 `APIAuthenticate`, because the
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
        Self {
            desired,
            handshake,
            pending: None,
            retry: None,
            number: 0,
            armed: false,
            in_session: false,
            info_sent: None,
            club_sent: None,
            sleep_sent: None,
            held: false,
            arm_after: None,
            processing: None,
            club_data: None,
            shot: None,
            last_sent_at: None,
            heartbeat: Heartbeat::default(),
            auth_fallback: None,
            last_failed: None,
            comm_key: protocol::comm_seed().unwrap_or([0u8; 32]),
            comm_key_label: "static",
            key_fallback_used: false,
            clock_wait: None,
            partner_id,
        }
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

    #[cfg(test)]
    pub fn comm_key(&self) -> [u8; 32] {
        self.comm_key
    }

    /// Queue a re-provisioning handshake in front of everything else: the
    /// unit's clock (`6000`), the partner id (`4029`, completing on `9040`)
    /// and then `auth` (`10001`) — the order of the APK's
    /// `setPartnerIdAndTime` + `syncDeviceClock` before `APIAuthenticate` on
    /// a new connection. The commands are numbered after everything sent so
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
        self.arm_after = None;
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// The last command the unit refused, with its code, for the trace's
    /// session-setup line. `None` while nothing was refused.
    pub fn last_failed(&self) -> Option<(Command, i32)> {
        self.last_failed
    }

    pub fn is_processing_shot(&self) -> bool {
        self.processing.is_some()
    }

    pub fn is_setting_up(&self) -> bool {
        !self.handshake.is_empty()
    }

    pub fn set_desired(&mut self, desired: Desired) {
        let asked_again = desired.arm_requests != self.desired.arm_requests;
        if asked_again || (desired.armed && !self.desired.armed) {
            self.held = false;
            self.arm_after = None;
        }
        self.desired = desired;
    }

    /// The round-ended cancel ([`LinkCommand::CancelPendingArm`](super::link::LinkCommand::CancelPendingArm)):
    /// a retried ARM is dropped so the unit is not armed after the round
    /// ended; the desired state already stops a new ARM being issued. An ARM
    /// in flight is left alone: were the unit to confirm it, the desired
    /// unarmed state walks it back to disarmed again.
    pub fn cancel_pending_arm(&mut self) {
        if self.retry.as_ref().is_some_and(|r| r.command == Command::Arm) {
            self.retry = None;
        }
        self.arm_after = None;
    }

    /// Commands sent after the whole handshake, for a transport that must
    /// authenticate before the session setup: the APK runs `syncClock` /
    /// `SetDeviceTime` (6000) before V3 `APIAuthenticate` (10001), because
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

    /// Queue the `ApiAuthenticate` plaintext fallback for the Bluetooth
    /// diagnostic, once. When the encrypted form is refused with a code
    /// other than 103 ("unknown command") and 16 ("not supported"), the
    /// session puts this form back at the front of the handshake — the
    /// clock is already synced by then — and the session setup follows
    /// whatever the unit's verdict is. A refusal with those two codes, or
    /// no answer at all, gets no retry: the session carries straight on.
    /// The LAN task walks its own key forms and never calls this.
    pub fn set_auth_fallback(&mut self, data: Value) {
        self.auth_fallback = Some(data);
    }

    /// Continue the command numbering after commands the transport already
    /// sent on its own, e.g. a device query before the session started.
    pub fn resume_numbering_at(&mut self, next: u32) {
        self.number = next.saturating_sub(1);
    }

    /// The next command to send, if it is time for one.
    pub fn next_message(&mut self, now: Instant) -> Option<Vec<u8>> {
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
                    None => self.wanted(now)?,
                };
                (command, data, 1)
            }
        };
        self.number += 1;
        let message = protocol::encode_with_key(command, self.number, &data, &self.comm_key);
        self.pending = Some(Pending {
            command,
            number: self.number,
            data,
            deadline: now + self.wait_for(command),
            attempts,
        });
        Some(message)
    }

    /// The command that brings the unit closer to [`Desired`].
    fn wanted(&self, now: Instant) -> Option<(Command, Value)> {
        let desired = &self.desired;
        if let Some((sleep, off)) = desired.sleep {
            let data = json!({ "SleepSec": sleep, "TurnOffSec": off });
            if self.sleep_sent.as_ref() != Some(&data) {
                return Some((Command::ConfigureSleep, data));
            }
        }
        if !desired.armed && self.armed {
            return Some((Command::Disarm, Value::Null));
        }
        let arming = desired.armed && !self.armed && !self.held;
        if !(arming || self.in_session) {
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
        if arming && !self.in_session {
            return Some((Command::StartSession, Value::Null));
        }
        if let Some(club) = &desired.club {
            if self.club_sent.as_ref() != Some(club) {
                return Some((Command::SetClub, json!({ "ClubType": club })));
            }
        }
        let rested = self.arm_after.is_none_or(|at| now >= at);
        (arming && rested).then_some((Command::Arm, Value::Null))
    }

    /// A command is done with, one way or the other. Failed settings are not
    /// repeated, or they would block arming for good. What counts as sent is the
    /// command's own data: [`Desired`] may have changed since.
    fn finish(&mut self, pending: &Pending, error: Option<i32>) {
        let ok = error.is_none();
        if let Some(code) = error.filter(|_| pending.command != Command::ApiAuthenticate) {
            self.last_failed = Some((pending.command, code));
        }
        match pending.command {
            Command::SetSessionInfo => self.info_sent = Some(pending.data.clone()),
            Command::SetClub => {
                self.club_sent = pending.data["ClubType"].as_str().map(str::to_string);
            }
            Command::ConfigureSleep => self.sleep_sent = Some(pending.data.clone()),
            // Even refused, do not ask again: the unit is told to arm anyway.
            Command::StartSession => self.in_session = true,
            Command::Arm => {
                self.armed |= ok;
                self.held = !ok && !self.armed;
            }
            Command::Disarm => self.armed = false,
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
        if code == protocol::BUSY && pending.attempts < BUSY_ATTEMPTS {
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
        // Without its result event the partner id is not accepted yet.
        if pending.command == Command::SetPartnerId && code == protocol::SUCCESS {
            self.pending = Some(pending);
            return;
        }
        let ok = code == protocol::SUCCESS
            || (pending.command == Command::StartSession && code == protocol::IN_SESSION);
        if pending.command == Command::ApiAuthenticate {
            out.push(Output::AuthFinished(ok, code, result.message.clone()));
        }
        if ok {
            match protocol::open_data_with(result.data, result.is_scrambled, &self.comm_key) {
                Ok(data) => self.command_data(pending.command, &data, out),
                Err(e) => out.push(Output::Log(format!("unreadable answer: {e:#}"))),
            }
        } else {
            let text = format!(
                "{} failed: {} (code {code}) {}",
                pending.command.name(),
                protocol::error_text(code),
                result.message.unwrap_or_default()
            );
            out.push(Output::Log(text));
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
            }
        }
        self.finish(&pending, (!ok).then_some(code));
        // The Bluetooth diagnostic's plaintext fallback: a real refusal of
        // the encrypted form — the unit knows the command but not these
        // keys — puts the plain JSON form back at the front, once. The
        // session setup follows whatever the unit's verdict is, so this is
        // never fatal. (After `finish`: it pops the handshake's front when
        // it is the answered command.)
        if pending.command == Command::ApiAuthenticate
            && !ok
            && protocol::auth_refusal_wants_plaintext(code)
        {
            if let Some(data) = self.auth_fallback.take() {
                out.push(Output::Log(format!(
                    "the authentication refusal (code {code}) queues one plaintext retry"
                )));
                self.push_handshake_front(Command::ApiAuthenticate, data);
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
            Command::CheckBattery => out.push(Output::Params(DeviceParams::parse(data))),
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
                "This does not seem to be an MLM2XPRO. Select the MLM2PRO in Settings instead.".to_string(),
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
            event::HEARTBEAT_SIGNAL => self.on_heartbeat(),
            event::DEVICE_INFO => self.device_info(&data, &mut out),
            event::DEVICE_PARAMS => out.push(Output::Params(DeviceParams::parse(&data))),
            event::DEVICE_DISCONNECTED => out.push(Output::Lost("the unit hung up")),
            event::DEVICE_ARMED => self.armed = true,
            event::DEVICE_DISARMED => {
                if self.armed {
                    self.arm_after = Some(now + REARM_WAIT);
                }
                self.armed = false;
            }
            event::SHOT_TRIGGER => {
                self.flush_shot(now, &mut out);
                self.club_data = None;
                self.processing = Some(now + NO_READ_AFTER);
            }
            event::SHOT_PARAMETERS => self.shot_parameters(&data, now, &mut out),
            event::CLUB_DATA => {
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
            event::SHOT_COMPLETED => self.flush_shot(now, &mut out),
            event::HITTING_AREA => {
                out.push(Output::BallPosition(BallPosition::parse(&data)));
            }
            event::FILE_READY => out.push(Output::FileReady(data)),
            event::BALL_ALIGNMENT => {
                out.push(Output::Alignment(BallAlignment::parse(&data)));
            }
            event::GOLF_CLUB_DETECTED => {
                out.push(Output::Log(format!("unit set to club {data}")));
            }
            event::LOW_BATTERY => out.push(notice("The launch monitor's battery is low.")),
            event::CRITICAL_BATTERY => {
                self.hold(&mut out, "The launch monitor's battery is nearly empty.");
            }
            event::HEAT_WARNING => self.hold(&mut out, "The launch monitor is too hot."),
            event::SLEEP_MODE => self.hold(&mut out, "The launch monitor went to sleep."),
            event::POWER_OFF_MODE => self.hold(&mut out, "The launch monitor is switching off."),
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
        let shot = ShotParameters::parse(data);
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
        let mut out = Vec::new();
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
                out.push(notice("The launch monitor did not get ready. Click ARM to try again."));
            }
            self.finish(&pending, Some(-1));
            // Mirror `v3lib.dis` `setPartnerIdAndTime` (0x1a0010 -> 0x1a0084):
            // on the LAN a silent 6000 skips the rest of the pre-auth
            // handshake (4029, 10026, 10007) and goes straight to 10001.
            if pending.command == Command::SetDeviceTime
                && self.clock_wait.is_some()
                && self
                    .handshake
                    .iter()
                    .any(|(c, _)| *c == Command::ApiAuthenticate)
            {
                while self
                    .handshake
                    .front()
                    .is_some_and(|(c, _)| *c != Command::ApiAuthenticate)
                {
                    self.handshake.pop_front();
                }
                out.push(Output::Log(
                    "no answer to SetDeviceTime - skipping the rest of the handshake, \
                     authenticating now"
                        .to_string(),
                ));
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

    /// Commands that leave the unit idle, sent without waiting for answers.
    pub fn final_messages(&mut self) -> Vec<Vec<u8>> {
        let mut commands = Vec::new();
        if self.in_session {
            commands.push(Command::EndSession);
        }
        if self.armed || matches!(&self.pending, Some(p) if p.command == Command::Arm) {
            commands.push(Command::Disarm);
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
                session_type: 3,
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
            assert!(chrono::NaiveDateTime::parse_from_str(ts, "%d-%m-%Y-%H-%M-%S").is_ok(), "{ts}");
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
                outputs
                    .iter()
                    .any(|o| matches!(o, Output::NotSignedIn(Command::SetSessionInfo, c) if *c == code)),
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
        // The vendor's connect runs the same three before ConnectNetwork
        // (ConnectionManager connectNetworkLocked; V3RdcBleConnector
        // switchToClientMode): time, partner id, device info. The Wi-Fi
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
            session.handshake.iter().map(|(c, _)| c.id()).collect::<Vec<_>>(),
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
            !outputs
                .iter()
                .any(|o| matches!(o, Output::Log(line) if line.contains("answer to another command"))),
            "the unit's own time answer was discarded: {outputs:?}"
        );
        // The handshake moved on: SetPartnerId is next.
        let next = talk.sent();
        assert!(next.is_some(), "the handshake did not advance past SetDeviceTime");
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
            outputs
                .iter()
                .any(|o| matches!(o, Output::Log(line) if line.contains("answer to another command"))),
            "a foreign zero-numbered answer was accepted: {outputs:?}"
        );
        assert!(talk.sent().is_none(), "the session moved on without its answer");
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
        assert_eq!(ids, [json!(10003), json!(10005)], "session ends first");

        wanted.armed = false;
        talk.session.set_desired(wanted);
        assert_eq!(talk.run(), [10005]);
        assert!(!talk.session.is_armed());
    }

    /// A refused command is recorded with its code, for the trace's
    /// session-setup line; successes and the authentication refusal are not.
    #[test]
    fn a_refused_command_is_recorded_for_the_trace() {
        let mut talk = Talk::new(desired());
        talk.run();
        assert_eq!(talk.session.last_failed(), None, "successes are no failures");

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
    /// carries on either way. The auth runs after the vendor's handshake, in
    /// the APK's order: the encrypted payload embeds the UTC `TS`, so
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
            !outputs
                .iter()
                .any(|o| matches!(o, Output::Notice(_))),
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

    /// The APK's handshake order, end to end: `syncClock` / `SetDeviceTime`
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

    /// The Bluetooth diagnostic's two-form walk: the encrypted form is
    /// refused with a real code, the session queues the plaintext fallback
    /// at the front of the handshake — one retry only — and the session
    /// setup follows whatever the verdict is, with the numbering carrying
    /// on across both attempts.
    #[test]
    fn the_refused_encrypted_auth_retries_once_in_plaintext() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<encrypted>"))]);
        talk.session.set_auth_fallback(json!({
            "PartnerId": "p", "ApiKey": "a", "SecretKey": "s",
        }));
        let first = run_handshake(&mut talk);
        // The encrypted form goes out after the vendor's three...
        assert_eq!(first["CommandID"], 10001);
        assert_eq!(first["CommandNumber"], 5);
        assert_eq!(first["IsEncrypted"], true, "the encrypted form");
        // ...and is refused with a real code: the verdict rides the output,
        // and the refusal queues the plaintext retry.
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
                .any(|o| matches!(o, Output::Log(t) if t.contains("plaintext retry"))),
            "the refusal queues the plaintext retry: {outputs:?}"
        );
        // The plaintext retry goes out next — before any session setup.
        let second = talk.sent().expect("the plaintext retry follows");
        assert_eq!(second["CommandID"], 10001);
        assert_eq!(second["CommandNumber"], 6, "the numbering carries on");
        assert_eq!(second["IsEncrypted"], false, "the plaintext form");
        assert_eq!(
            second["Data"],
            json!({"PartnerId": "p", "ApiKey": "a", "SecretKey": "s"})
        );
        // Accepted: the session setup follows, and no third auth goes out.
        talk.answer(&second, 0, Value::Null);
        assert_eq!(talk.run(), [10008, 10002, 10021, 10004]);
    }

    /// A refusal the unit gives for a command it does not use (103 "unknown
    /// command", 16 "not supported") gets no plaintext retry: the session
    /// carries straight on to the setup.
    #[test]
    fn an_unsupported_auth_gets_no_plaintext_retry() {
        for code in [103, 16] {
            let mut wanted = desired();
            wanted.armed = true;
            let mut talk = Talk::new(wanted);
            talk.session
                .append_handshake(vec![(Command::ApiAuthenticate, json!("<encrypted>"))]);
            talk.session.set_auth_fallback(json!({"PartnerId": "p"}));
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
                    .any(|o| matches!(o, Output::Log(t) if t.contains("plaintext retry"))),
                "code {code} queues no retry: {outputs:?}"
            );
            let next = talk.sent().expect("the handshake moved on");
            assert_eq!(next["CommandID"], 10008, "code {code}: the setup follows");
        }
    }

    /// The plaintext retry happens once: when it is refused too, no third
    /// attempt goes out — the session setup follows.
    #[test]
    fn the_plaintext_retry_happens_only_once() {
        let mut wanted = desired();
        wanted.armed = true;
        let mut talk = Talk::new(wanted);
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<encrypted>"))]);
        talk.session.set_auth_fallback(json!({"PartnerId": "p"}));
        let first = run_handshake(&mut talk);
        assert_eq!(first["CommandID"], 10001);
        talk.answer(&first, 4, Value::Null);
        let second = talk.sent().expect("the plaintext retry follows");
        assert_eq!(second["CommandID"], 10001);
        // The plaintext form is refused too — and there the walk stops.
        let outputs = talk.answer(&second, 5, Value::Null);
        assert!(
            outputs
                .iter()
                .any(|o| matches!(o, Output::AuthFinished(false, 5, _))),
            "the second refusal reports its verdict: {outputs:?}"
        );
        assert!(
            !outputs
                .iter()
                .any(|o| matches!(o, Output::Log(t) if t.contains("plaintext retry"))),
            "no third attempt goes out: {outputs:?}"
        );
        let next = talk.sent().expect("the handshake moved on");
        assert_eq!(next["CommandID"], 10008, "the setup follows the walk");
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
        let trigger = fixtures::event(2007, Value::Null);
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
            outputs.iter().any(|o| matches!(o, Output::Log(t) if t.contains("no answer to"))),
            "{outputs:?}"
        );
        let next = talk.sent().unwrap();
        assert_ne!(next["CommandID"], 6000, "the handshake moved on after 2 s");
    }

    #[test]
    fn a_silent_6000_on_the_lan_goes_straight_to_10001() {
        let mut talk = Talk::new(desired());
        talk.session.set_clock_wait(Duration::from_millis(1500));
        talk.session
            .append_handshake(vec![(Command::ApiAuthenticate, json!("<auth>"))]);
        let first = talk.sent().unwrap();
        assert_eq!(first["CommandID"], 6000);
        let outputs = talk.wait(1600);
        assert!(
            outputs.iter().any(|o| matches!(o, Output::Log(t) if t.contains("no answer to"))),
            "{outputs:?}"
        );
        let next = talk.sent().unwrap();
        assert_eq!(
            next["CommandID"], 10001,
            "4029, 10026 and 10007 are skipped after a silent 6000"
        );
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
        assert!(outputs.iter().any(|o| matches!(o, Output::Params(_))), "{outputs:?}");
        assert!(!outputs.iter().any(|o| matches!(o, Output::Notice(_))), "{outputs:?}");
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

        talk.receive(&fixtures::event(2007, Value::Null));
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
}
