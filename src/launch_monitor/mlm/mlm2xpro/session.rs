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
use chrono::{Datelike, Timelike};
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
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Device(DeviceInfo),
    Params(DeviceParams),
    BallPosition(BallPosition),
    Alignment(BallAlignment),
    Shot(Box<ShotParameters>, Option<ClubParameters>),
    /// Something the user should read.
    Notice(String),
    Log(String),
    /// The connection is of no use; do not reconnect.
    Unusable(String),
    Lost(&'static str),
}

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
    shot: Option<(ShotParameters, Instant)>,
    heartbeat: Heartbeat,
}

impl Session {
    pub fn new(desired: Desired, peer_id: Option<String>) -> Self {
        let now = chrono::Local::now();
        let time = json!({
            "year": now.year(), "month": now.month(), "day": now.day(),
            "hour": now.hour(), "minute": now.minute(), "second": now.second(),
        });
        let mut handshake = VecDeque::from([(Command::SetDeviceTime, time)]);
        if let Some(id) = peer_id {
            handshake.push_back((Command::SetPartnerId, json!({ "PartnerId": id })));
        }
        handshake.push_back((Command::GetDeviceInfo, Value::Null));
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
            heartbeat: Heartbeat::default(),
        }
    }

    pub fn is_armed(&self) -> bool {
        self.armed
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
        let message = protocol::encode(command, self.number, &data);
        self.pending = Some(Pending {
            command,
            number: self.number,
            data,
            deadline: now + command.timeout(),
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
        if result.command_number != pending.number {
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
        // Without its result event the partner id is not accepted yet.
        if pending.command == Command::SetPartnerId && code == protocol::SUCCESS {
            self.pending = Some(pending);
            return;
        }
        let ok = code == protocol::SUCCESS
            || (pending.command == Command::StartSession && code == protocol::IN_SESSION);
        if ok {
            match protocol::open_data(result.data, result.is_scrambled) {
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
            if protocol::needs_activation(code) {
                out.push(Output::Notice(
                    "This MLM2XPRO must be activated by Rapsodo first, which this app cannot \
                     do yet."
                        .to_string(),
                ));
            } else if pending.command == Command::Arm {
                out.push(notice(protocol::arm_advice(code)));
            }
        }
        self.finish(&pending, (!ok).then_some(code));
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
        let envelope = match protocol::decode(message) {
            Ok(envelope) => envelope,
            Err(e) => {
                out.push(Output::Log(format!("unreadable message: {e:#}")));
                return out;
            }
        };
        // Any message shows the link works.
        self.heartbeat.missed = 0;
        let data = envelope.data;
        match envelope.event_id {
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
                self.flush_shot(&mut out);
                self.club_data = None;
                self.processing = Some(now + NO_READ_AFTER);
            }
            event::SHOT_PARAMETERS => self.shot_parameters(&data, now, &mut out),
            event::CLUB_DATA => {
                self.club_data = ClubParameters::parse(&data).map(|club| (club, now));
                if self.shot.is_some() {
                    self.flush_shot(&mut out);
                }
            }
            event::SHOT_COMPLETED => self.flush_shot(&mut out),
            event::HITTING_AREA => {
                out.push(Output::BallPosition(BallPosition::parse(&data)));
            }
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
        self.flush_shot(out);
        self.shot = Some((shot, now + CLUB_DATA_WAIT));
        let club_known = self
            .club_data
            .is_some_and(|(_, at)| now.saturating_duration_since(at) < CLUB_DATA_AGE);
        if !club_known {
            self.club_data = None;
        }
        let complete = |s: &ShotParameters| s.attack_angle.is_some() && s.club_path.is_some();
        if club_known || self.shot.as_ref().is_some_and(|(s, _)| complete(s)) {
            self.flush_shot(out);
        }
    }

    fn flush_shot(&mut self, out: &mut Vec<Output>) {
        if let Some((shot, _)) = self.shot.take() {
            let club = self.club_data.take().map(|(club, _)| club);
            out.push(Output::Shot(Box::new(shot), club));
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.shot.as_ref().is_some_and(|(_, at)| now >= *at) {
            self.flush_shot(&mut out);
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

    fn shots(outputs: &[Output]) -> usize {
        outputs
            .iter()
            .filter(|o| matches!(o, Output::Shot(..)))
            .count()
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
        assert_eq!(sleep["Data"]["SleepSec"], 300);
        talk.answer(&sleep, 0, Value::Null);

        let info = talk.sent().unwrap();
        assert_eq!(info["CommandID"], 10008);
        wanted.info.handedness = 0;
        talk.session.set_desired(wanted);
        talk.answer(&info, 0, Value::Null);
        let info = talk.sent().unwrap();
        assert_eq!(info["CommandID"], 10008);
        assert_eq!(info["Data"]["Handedness"], 0);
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
            .any(|o| matches!(o, Output::Notice(t) if t.contains("activated"))));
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
        assert!(matches!(&outputs[0], Output::Shot(_, Some(c)) if c.path == Some(1.0)));

        // Club data first.
        talk.receive(&trigger);
        talk.receive(&club);
        assert_eq!(shots(&talk.receive(&shot)), 1);

        // None at all, and exactly once.
        talk.receive(&trigger);
        talk.receive(&shot);
        let outputs = talk.wait(1000);
        assert!(matches!(&outputs[0], Output::Shot(_, None)));
        assert_eq!(shots(&talk.receive(&fixtures::event(2039, Value::Null))), 0);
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
