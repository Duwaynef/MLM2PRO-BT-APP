//! One connection's conversation with the unit, without any I/O.
//!
//! [`Session`] is fed notifications and the time, and answers with the frames
//! to write ([`Session::next_frame`]) and what happened ([`Output`]).

use super::clubs::{BallPosition, Club, ClubCode, Handed, Model};
use super::protocol::{
    self, BallMetrics, BallStatus, ClubMetrics, Command, DeviceState, Message, SpinMode, Version,
    ALIGNMENT_STICK, FRAME_LEN,
};
use crate::launch_monitor::ChargeState;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The unit drops commands that arrive faster than this.
pub const WRITE_INTERVAL: Duration = Duration::from_millis(250);
/// The only steady traffic, so it doubles as the keepalive.
const STATUS_INTERVAL: Duration = Duration::from_secs(4);
const USABLE_INTERVAL: Duration = Duration::from_secs(3);
const OS_VERSION_INTERVAL: Duration = Duration::from_secs(1);
/// How often a unit that does not answer is asked again.
const MAX_QUERIES: u8 = 10;
/// Ask once more for club data that has not arrived after this long.
const CLUB_DATA_RETRY: Duration = Duration::from_millis(1000);
/// Send the shot without club data after this long.
const CLUB_DATA_TIMEOUT: Duration = Duration::from_millis(1500);
/// Not before the club data is in.
const REARM_DELAY: Duration = CLUB_DATA_TIMEOUT;
/// A shot is sent three times within 0.5 s, possibly with other messages in
/// between. The same numbers within this time are the same shot.
const SHOT_REPEAT_WINDOW: Duration = Duration::from_secs(3);
/// Re-arm after this many status replies saying that an armed unit is idle.
const IDLE_REPLIES_BEFORE_REARM: u8 = 2;
/// A unit that answered before and then stays silent this long is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(20);

/// First OS version of the Home that can measure spin.
const MEASURED_SPIN_OS: Version = Version(1, 1, 0);
/// First Home firmware that knows its OS version.
const OS_VERSION_FIRMWARE: Version = Version(1, 8, 0);
/// First Home firmware that sends validity bits.
const VALIDITY_FIRMWARE: Version = Version(1, 6, 18);

/// What the user and the simulator want the unit to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desired {
    pub armed: bool,
    /// Measure the alignment stick, which comes before `armed`. Home only.
    pub aligning: bool,
    /// Counts explicit ARM requests: each is sent, even if already armed.
    pub arm_requests: u32,
    /// `None` leaves the club selected on the unit alone.
    pub club: Option<Club>,
    pub handed: Handed,
    pub spin: SpinMode,
    /// Whether a shot waits for the club data before it goes out (the
    /// `OpenConnect/WaitForClubData` setting); off sends it at once and the
    /// `GetClubData` answer only updates the stored shot.
    pub wait_for_club: bool,
}

/// A reading of the alignment stick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stick {
    /// Degrees, positive to the right.
    pub angle: f64,
    pub at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Output {
    /// A shot, the club data that was there when it went out, and how long
    /// after the unit's shot message it went out (the send log).
    Shot(BallMetrics, ClubMetrics, Duration),
    /// Club data that arrived for a shot that already went out at once (no
    /// club wait): the driver updates the stored shot with it; the simulator
    /// hears nothing more.
    LateClub(ClubMetrics),
    Battery(u8, ChargeState),
}

struct PendingShot {
    ball: BallMetrics,
    since: Instant,
    retried: bool,
    /// False once the shot went out at once (no club wait): the pending is
    /// then only the club data still to come, for the record — and the
    /// `GetClubData` retry that may bring it.
    waiting: bool,
}

/// Something asked repeatedly until it is answered.
struct Query {
    next: Instant,
    left: u8,
}

impl Query {
    fn due(&mut self, now: Instant, interval: Duration) -> bool {
        let due = self.left > 0 && now >= self.next;
        if due {
            self.left -= 1;
            self.next = now + interval;
        }
        due
    }
}

pub struct Session {
    model: Model,
    firmware: Option<Version>,
    os_version: Option<Version>,
    desired: Desired,
    club_sent: Option<(ClubCode, Handed)>,
    detect_sent: Option<(bool, SpinMode)>,
    arm_requests_seen: u32,
    /// The unit was told to look for the alignment stick.
    aligning: bool,
    /// The hand the unit was last told the stick lies for, while aligning.
    align_hand: Option<Handed>,
    stick: Option<Stick>,

    state: DeviceState,
    ball: BallStatus,
    ball_position: Option<BallPosition>,
    last_shot: Option<(Vec<u8>, Instant)>,
    idle_replies: u8,
    last_frame: Vec<u8>,
    last_heard: Option<Instant>,
    pending: Option<PendingShot>,
    rearm_at: Option<Instant>,

    queue: VecDeque<Command>,
    seq: u8,
    next_write: Instant,
    next_status: Instant,
    usable_query: Query,
    os_query: Query,
}

impl Session {
    /// `firmware` is `None` if it could not be read.
    pub fn new(model: Model, firmware: Option<Version>, desired: Desired, now: Instant) -> Self {
        let asks_os_version =
            model == Model::Home && firmware.is_none_or(|fw| fw >= OS_VERSION_FIRMWARE);
        let mut session = Self {
            model,
            firmware,
            os_version: None,
            desired,
            club_sent: None,
            detect_sent: None,
            arm_requests_seen: desired.arm_requests,
            aligning: false,
            align_hand: None,
            stick: None,
            state: DeviceState::None,
            ball: BallStatus::Missing,
            ball_position: None,
            last_shot: None,
            idle_replies: 0,
            last_frame: Vec::new(),
            last_heard: None,
            pending: None,
            rearm_at: None,
            queue: VecDeque::new(),
            seq: 0,
            next_write: now,
            next_status: now + STATUS_INTERVAL,
            usable_query: Query {
                next: now,
                left: MAX_QUERIES,
            },
            os_query: Query {
                next: now,
                left: if asks_os_version { MAX_QUERIES } else { 0 },
            },
        };
        session.reconcile();
        session
    }

    pub fn state(&self) -> DeviceState {
        self.state
    }

    pub fn ball(&self) -> BallStatus {
        self.ball
    }

    pub fn ball_position(&self) -> Option<BallPosition> {
        self.ball_position
    }

    fn forget_ball(&mut self) {
        self.ball = BallStatus::Missing;
        self.ball_position = None;
    }

    pub fn is_aligning(&self) -> bool {
        self.aligning
    }

    /// The latest reading. The unit sends none while the stick moves.
    pub fn stick(&self) -> Option<Stick> {
        self.stick
    }

    pub fn os_version(&self) -> Option<Version> {
        self.os_version
    }

    /// The last thing the unit was told, not what it confirmed.
    pub fn is_armed(&self) -> bool {
        matches!(self.detect_sent, Some((true, _)))
    }

    pub fn is_processing_shot(&self) -> bool {
        // A shot the app still holds for its club data. A shot that went
        // out at once is not held, whatever its club data does later.
        self.pending.as_ref().is_some_and(|shot| shot.waiting)
    }

    /// The wanted spin mode, or calculated if the unit cannot measure spin.
    pub fn spin_mode(&self) -> SpinMode {
        let can_measure = match self.model {
            Model::Omni => true,
            Model::Home => self.os_version.is_some_and(|os| os >= MEASURED_SPIN_OS),
        };
        if can_measure {
            self.desired.spin
        } else {
            SpinMode::Calculated
        }
    }

    pub fn set_desired(&mut self, desired: Desired) {
        self.desired = desired;
        self.reconcile();
    }

    /// Queue whatever is needed to make the unit do what is wanted.
    fn reconcile(&mut self) {
        let align = self.desired.aligning && self.model == Model::Home;
        if align != self.aligning {
            self.aligning = align;
            self.stick = None;
            self.club_sent = None;
            self.detect_sent = None;
            if align {
                let hand = self.desired.handed;
                self.align_hand = Some(hand);
                self.push(Command::SelectClub(ALIGNMENT_STICK, hand));
                self.send_align();
            } else {
                self.align_hand = None;
                self.push(Command::EndAlign);
                if self.desired.club.is_none() {
                    // It must not go on looking for the stick.
                    let club = Club::Iron(7).code(self.model);
                    self.push(Command::SelectClub(club, self.desired.handed));
                }
            }
        }
        if align {
            // A hand change while the stick is measured re-tells the unit
            // which way it lies.
            let hand = self.desired.handed;
            if self.align_hand != Some(hand) {
                self.align_hand = Some(hand);
                self.push(Command::SelectClub(ALIGNMENT_STICK, hand));
            }
            return;
        }
        let mut detect_again = false;
        if let Some(club) = self.desired.club {
            let wanted = (club.code(self.model), self.desired.handed);
            if self.club_sent != Some(wanted) {
                self.push(Command::SelectClub(wanted.0, wanted.1));
                self.club_sent = Some(wanted);
                // The Home has to be armed again after every club change.
                detect_again = self.model == Model::Home && self.desired.armed;
            }
        }
        if self.arm_requests_seen != self.desired.arm_requests {
            self.arm_requests_seen = self.desired.arm_requests;
            detect_again |= self.desired.armed;
        }
        let wanted = (self.desired.armed, self.spin_mode());
        let changed = match self.detect_sent {
            Some(sent) if sent.0 || wanted.0 => sent != wanted,
            Some(_) => false,
            // A fresh connection: the unit may still be armed from before.
            None => true,
        };
        if changed || detect_again {
            self.send_detect();
        }
    }

    fn send_align(&mut self) {
        self.push(Command::Align(self.spin_mode()));
        self.idle_replies = 0;
        self.rearm_at = None;
        self.forget_ball();
    }

    fn send_detect(&mut self) {
        let (on, spin) = (self.desired.armed, self.spin_mode());
        self.push(Command::Detect { on, spin });
        self.detect_sent = Some((on, spin));
        self.idle_replies = 0;
        self.rearm_at = None;
        if !on {
            // The unit stops reporting the ball.
            self.forget_ball();
        }
    }

    /// Later commands of a kind replace earlier ones still waiting.
    fn push(&mut self, command: Command) {
        self.queue.retain(|c| c.opcode() != command.opcode());
        self.queue.push_back(command);
    }

    /// The next frame to write, if one is due.
    pub fn next_frame(&mut self, now: Instant) -> Option<[u8; FRAME_LEN]> {
        if now < self.next_write {
            return None;
        }
        let frame = self.queue.pop_front()?.encode(self.seq);
        self.seq = self.seq.wrapping_add(1);
        self.next_write = now + WRITE_INTERVAL;
        Some(frame)
    }

    /// The frames that make the unit stop, for an orderly end.
    pub fn final_frames(&mut self) -> Vec<[u8; FRAME_LEN]> {
        self.queue.clear();
        let spin = self.spin_mode();
        let end_align = self.aligning.then_some(Command::EndAlign);
        let commands = end_align
            .into_iter()
            .chain([Command::Detect { on: false, spin }]);
        (self.seq..=u8::MAX)
            .chain(0..)
            .zip(commands)
            .map(|(seq, command)| command.encode(seq))
            .collect()
    }

    pub fn is_silent(&self, now: Instant) -> bool {
        self.last_heard
            .is_some_and(|heard| now.saturating_duration_since(heard) >= SILENCE_LIMIT)
    }

    pub fn on_notification(&mut self, data: &[u8], now: Instant) -> Vec<Output> {
        // Some units repeat messages. Most real ones differ in a counter.
        if data == self.last_frame {
            return Vec::new();
        }
        self.last_frame = data.to_vec();
        let has_masks =
            self.model == Model::Omni || self.firmware.is_none_or(|fw| fw >= VALIDITY_FIRMWARE);
        let Some(message) = protocol::parse(data, has_masks) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        match message {
            Message::Ball(ball, position) => {
                self.ball = ball;
                self.ball_position = position.map(|raw| self.model.ball_position(raw));
            }
            Message::Shot(_) if self.aligning || self.is_repeated_shot(data, now) => {}
            Message::Shot(ball) => {
                self.last_shot = Some((data.to_vec(), now));
                // A shot still waiting for its club data goes out now,
                // without it. One that already went out at once is not sent
                // a second time.
                if let Some(prev) = self.pending.take() {
                    if prev.waiting {
                        out.push(Output::Shot(
                            prev.ball,
                            ClubMetrics::default(),
                            now.saturating_duration_since(prev.since),
                        ));
                    }
                }
                if self.desired.wait_for_club {
                    self.pending = Some(PendingShot {
                        ball,
                        since: now,
                        retried: false,
                        waiting: true,
                    });
                } else {
                    // No club wait: the shot goes out at once, without club
                    // data. The `GetClubData` query still runs, for the
                    // record: club data arriving late updates the stored
                    // shot, and the simulator hears nothing more.
                    out.push(Output::Shot(ball, ClubMetrics::default(), Duration::ZERO));
                    self.pending = Some(PendingShot {
                        ball,
                        since: now,
                        retried: false,
                        waiting: false,
                    });
                }
                self.forget_ball();
                self.push(Command::GetClubData);
                // The Omni stays armed. The Home has to be armed again.
                if self.model == Model::Home {
                    self.rearm_at = Some(now + REARM_DELAY);
                }
            }
            // Without a shot to go with it, this is an old one's club data.
            Message::Club(club) => out.extend(self.finish_shot(club, now)),
            Message::Stick(angle) => {
                if self.aligning {
                    self.stick = angle.map(|angle| Stick { angle, at: now });
                }
            }
            Message::Status(state) => {
                self.last_heard = Some(now);
                self.state = state;
                if (self.aligning || self.is_armed()) && state.is_idle() {
                    self.idle_replies += 1;
                    if self.idle_replies >= IDLE_REPLIES_BEFORE_REARM {
                        if self.aligning {
                            self.send_align();
                        } else {
                            self.send_detect();
                        }
                    }
                } else {
                    self.idle_replies = 0;
                }
            }
            Message::Usable(usable) => {
                if usable {
                    self.usable_query.left = 0;
                }
            }
            Message::OsVersion(version) => {
                self.os_version = Some(version);
                self.os_query.left = 0;
                // Measured spin may have become available.
                self.reconcile();
            }
            Message::Battery(level, charge) => out.push(Output::Battery(level, charge)),
        }
        if self.last_heard.is_some() {
            self.last_heard = Some(now);
        }
        out
    }

    fn is_repeated_shot(&self, data: &[u8], now: Instant) -> bool {
        self.last_shot.as_ref().is_some_and(|(last, at)| {
            last == data && now.saturating_duration_since(*at) < SHOT_REPEAT_WINDOW
        })
    }

    fn finish_shot(&mut self, club: ClubMetrics, now: Instant) -> Option<Output> {
        let shot = self.pending.take()?;
        if shot.waiting {
            Some(Output::Shot(
                shot.ball,
                club,
                now.saturating_duration_since(shot.since),
            ))
        } else {
            // The shot went out at once; this is its club data for the
            // record, not a second packet.
            Some(Output::LateClub(club))
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        if now >= self.next_status {
            self.next_status = now + STATUS_INTERVAL;
            self.push(Command::GetStatus);
        }
        if self.usable_query.due(now, USABLE_INTERVAL) {
            self.push(Command::GetUsable);
        }
        if self.os_query.due(now, OS_VERSION_INTERVAL) {
            self.push(Command::GetOsVersion);
        }
        if self.rearm_at.is_some_and(|at| now >= at) {
            self.rearm_at = None;
            if self.desired.armed && !self.aligning {
                self.send_detect();
            }
        }
        let waited = self.pending.as_ref().map(|shot| {
            let waited = now.saturating_duration_since(shot.since);
            (waited, shot.retried, shot.waiting)
        });
        match waited {
            // A shot that went out at once has nothing to time out: its
            // club data, when it comes, updates the record.
            Some((waited, _, true)) if waited >= CLUB_DATA_TIMEOUT => {
                return self
                    .finish_shot(ClubMetrics::default(), now)
                    .into_iter()
                    .collect();
            }
            Some((waited, false, _)) if waited >= CLUB_DATA_RETRY => {
                self.push(Command::GetClubData);
                if let Some(shot) = &mut self.pending {
                    shot.retried = true;
                }
            }
            _ => {}
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::fixtures;
    use super::*;

    const NEW: Version = Version(1, 8, 23);
    const IDLE: [u8; 9] = [0x11, 3, 0, 1, 0, 0, 0, 0, 0];

    fn desired() -> Desired {
        Desired {
            armed: false,
            aligning: false,
            arm_requests: 0,
            club: None,
            handed: Handed::Right,
            spin: SpinMode::Measured,
            // These tests pin the waiting behaviour; the no-wait mode has
            // its own tests.
            wait_for_club: true,
        }
    }

    fn armed() -> Desired {
        Desired {
            armed: true,
            club: Some(Club::Iron(7)),
            ..desired()
        }
    }

    /// A session on a simulated clock.
    struct Sim {
        session: Session,
        now: Instant,
        out: Vec<Output>,
        written: Vec<[u8; FRAME_LEN]>,
    }

    impl Sim {
        fn new(model: Model, firmware: Option<Version>, desired: Desired) -> Self {
            let now = Instant::now();
            Self {
                session: Session::new(model, firmware, desired, now),
                now,
                out: Vec::new(),
                written: Vec::new(),
            }
        }

        fn run(&mut self, time: Duration) -> &mut Self {
            let end = self.now + time;
            while self.now < end {
                self.now += Duration::from_millis(50);
                self.out.extend(self.session.tick(self.now));
                self.written.extend(self.session.next_frame(self.now));
            }
            self
        }

        fn receive(&mut self, frame: &[u8]) -> &mut Self {
            for _ in 0..2 {
                self.out
                    .extend(self.session.on_notification(frame, self.now));
            }
            self
        }

        /// Frames with this opcode written so far, without the sequence number.
        fn sent(&self, opcode: u8) -> Vec<[u8; 3]> {
            let frames = self.written.iter().filter(|f| f[1] == opcode);
            frames.map(|f| [f[3], f[4], f[5]]).collect()
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn home_selects_the_club_then_arms_with_the_spin_it_supports() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        sim.run(secs(1));
        assert_eq!(sim.written[0][..6], [0, 0x82, 0, 7, 6, 0]);
        assert_eq!(sim.written[1][..5], [0, 0x81, 1, 1, 0x10]);
        assert_eq!(sim.session.spin_mode(), SpinMode::Calculated);

        // The unit turns out to be able to measure spin.
        sim.receive(&[0x11, 0x10, 0, 1, 1]).run(secs(1));
        assert_eq!(sim.sent(0x81), [[1, 0x10, 0], [1, 0x11, 0]]);

        // The user prefers calculated spin.
        let spin = SpinMode::Calculated;
        sim.session.set_desired(Desired { spin, ..armed() });
        sim.run(secs(1));
        assert_eq!(sim.sent(0x81).last(), Some(&[1, 0x10, 0]));
    }

    #[test]
    fn old_home_units_always_calculate_spin() {
        for os in [[1, 0], [0, 9]] {
            let mut sim = Sim::new(Model::Home, Some(NEW), armed());
            sim.receive(&[0x11, 0x10, 0, os[0], os[1]]).run(secs(3));
            assert_eq!(sim.sent(0x81), [[1, 0x10, 0]]);
        }
        let mut sim = Sim::new(Model::Home, Some(Version(1, 7, 9)), armed());
        sim.run(secs(3));
        assert!(sim.sent(0x92).is_empty(), "does not know the question");
        assert_eq!(sim.sent(0x81), [[1, 0x10, 0]]);
    }

    #[test]
    fn omni_takes_either_spin_mode_and_its_own_club_codes() {
        let mut sim = Sim::new(Model::Omni, Some(Version(1, 5, 8)), armed());
        sim.run(secs(1));
        assert_eq!(sim.sent(0x82), [[7, 2, 0]]);
        assert_eq!(sim.sent(0x81), [[1, 0x11, 0]]);
        assert!(sim.sent(0x92).is_empty());
    }

    #[test]
    fn a_shot_waits_for_its_club_data_and_counts_once() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        // Left over from an earlier shot.
        sim.receive(&fixtures::home_club()).run(secs(2));
        assert_eq!(sim.out, []);

        sim.receive(&fixtures::shot(0))
            .run(Duration::from_millis(300));
        assert_eq!(sim.out, [], "still waiting");
        assert!(sim.session.is_processing_shot());
        assert_eq!(sim.sent(0x87).len(), 1);
        let mut club = fixtures::home_club();
        club[3] += 1;
        sim.receive(&club);
        let [Output::Shot(ball, club, _)] = sim.out[..] else {
            panic!("one shot: {:?}", sim.out);
        };
        assert_eq!((ball.speed, club.path), (Some(50.0), Some(3.11)));

        // Armed again for the next one.
        let before = sim.sent(0x81).len();
        sim.run(secs(2));
        assert_eq!(sim.sent(0x81).len(), before + 1);
        assert_eq!(sim.out.len(), 1);
    }

    /// Timing and messages as recorded from a Home, with the unit's clock
    /// falling in between.
    #[test]
    fn a_putt_sent_three_times_counts_once() {
        const CLOCK: [u8; 9] = [0x71, 0, 0, 0, 0, 0, 0, 2, 0x5c];
        let untracked = hex::decode("110700ffffffffffffffff").unwrap();
        let mut sim = Sim::new(Model::Home, Some(Version(1, 10, 29)), armed());
        sim.run(secs(1));
        let armed_before = sim.sent(0x81).len();
        for frame in [&fixtures::home_putt(), &untracked] {
            for _ in 0..3 {
                sim.receive(frame).receive(&CLOCK);
                sim.run(Duration::from_millis(240));
            }
        }
        sim.run(secs(3));
        assert_eq!(sim.out.len(), 1, "{:?}", sim.out);
        assert_eq!(sim.sent(0x81).len(), armed_before + 1);

        // The same numbers much later are another putt.
        sim.receive(&fixtures::home_putt()).run(secs(2));
        assert_eq!(sim.out.len(), 2);
    }

    #[test]
    fn the_ball_position_is_known_only_while_there_is_one() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        let mut frame = vec![0x11, 1, 0, 0, 1];
        for value in [-11304i32, 2611, -10676] {
            frame.extend(value.to_le_bytes());
        }
        sim.receive(&frame);
        let position = sim.session.ball_position().unwrap();
        assert_eq!((position.forward, position.right), (113.04, 26.11));
        sim.session.set_desired(desired());
        assert_eq!(sim.session.ball_position(), None, "disarmed");
        assert_eq!(sim.session.ball(), BallStatus::Missing);
    }

    #[test]
    fn alignment_measures_the_stick_and_returns_to_the_club() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        sim.receive(&[0x11, 0x10, 0, 1, 1]).run(secs(1));
        sim.receive(&fixtures::stick(2));
        assert_eq!(sim.session.stick(), None, "not asked for");

        let aligning = |on| Desired {
            aligning: on,
            ..armed()
        };
        sim.written.clear();
        sim.session.set_desired(aligning(true));
        sim.session.set_desired(aligning(true));
        sim.run(secs(1));
        assert_eq!(sim.sent(0x82), [[0, 8, 0]]);
        assert_eq!(sim.sent(0x81), [[2, 0x11, 0]]);
        assert!(!sim.session.is_armed() && sim.session.is_aligning());

        for (index, angle) in [(0, -0.98), (1, -5.76), (2, 9.38)] {
            sim.receive(&fixtures::stick(index)).run(secs(1));
            assert_eq!(sim.session.stick().unwrap().angle, angle);
        }
        // What the simulator asks for waits until alignment has ended.
        sim.session.set_desired(Desired {
            club: Some(Club::Putter),
            arm_requests: 1,
            ..aligning(true)
        });
        sim.run(secs(2));
        assert_eq!((sim.sent(0x82).len(), sim.sent(0x81).len()), (1, 1));
        for counter in 0..2 {
            let mut idle = IDLE;
            idle[2] = counter;
            sim.receive(&idle).run(secs(1));
        }
        assert_eq!(sim.sent(0x81), [[2, 0x11, 0]; 2], "it had given up");

        sim.written.clear();
        sim.session.set_desired(Desired {
            club: Some(Club::Putter),
            arm_requests: 1,
            ..armed()
        });
        sim.run(secs(1));
        let sent: Vec<_> = sim.written.iter().map(|f| f[1]).collect();
        assert_eq!(sent[..3], [0x85, 0x82, 0x81]);
        assert_eq!(sim.sent(0x85), [[0, 0, 0]]);
        assert_eq!(sim.sent(0x82), [[1, 7, 0]]);
        assert_eq!(sim.sent(0x81), [[1, 0x11, 0]]);
        assert_eq!(sim.session.stick(), None);
    }

    #[test]
    fn a_hand_change_while_aligning_re_tells_the_unit() {
        let mut sim = Sim::new(
            Model::Home,
            Some(NEW),
            Desired {
                aligning: true,
                ..desired()
            },
        );
        sim.run(secs(1));
        // The stick, right-handed: what the simulator says.
        assert_eq!(sim.sent(0x82), [[0, 8, 0]]);

        // The user overrides the hand while the stick is measured.
        sim.written.clear();
        sim.session.set_desired(Desired {
            aligning: true,
            handed: Handed::Left,
            ..desired()
        });
        sim.run(secs(1));
        assert_eq!(sim.sent(0x82), [[0, 8, 1]], "the stick, left-handed");

        // The same wanted state again sends nothing.
        sim.written.clear();
        sim.session.set_desired(Desired {
            aligning: true,
            handed: Handed::Left,
            ..desired()
        });
        sim.run(secs(1));
        assert!(sim.sent(0x82).is_empty());

        // Leaving alignment tells it the hand with the club it goes back to.
        sim.written.clear();
        sim.session.set_desired(Desired {
            club: Some(Club::Iron(7)),
            handed: Handed::Left,
            ..desired()
        });
        sim.run(secs(1));
        assert_eq!(sim.sent(0x82), [[7, 6, 1]]);
    }

    #[test]
    fn alignment_is_left_behind_in_every_case() {
        // The club is not to be sent, but the stick must not stay selected.
        let no_club = Desired {
            club: None,
            aligning: true,
            ..desired()
        };
        let mut sim = Sim::new(Model::Home, Some(NEW), no_club);
        sim.run(secs(1));
        let last = sim.session.final_frames();
        assert_eq!((last[0][1], last[1][1], last[1][3]), (0x85, 0x81, 0));
        assert_eq!(last[1][2], last[0][2].wrapping_add(1));
        sim.written.clear();
        sim.session.set_desired(Desired {
            aligning: false,
            ..no_club
        });
        sim.run(secs(1));
        assert_eq!(sim.sent(0x82), [[7, 6, 0]]);
        assert_eq!(sim.sent(0x81), [[0, 0x10, 0]]);

        let mut omni = Sim::new(Model::Omni, None, no_club);
        omni.run(secs(1));
        assert!(!omni.session.is_aligning() && omni.sent(0x82).is_empty());
    }

    #[test]
    fn a_shot_without_club_data_is_not_lost() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        sim.receive(&fixtures::shot(0)).run(secs(2));
        assert_eq!(sim.sent(0x87).len(), 2, "asked twice");
        assert!(matches!(sim.out[..], [Output::Shot(_, club, _)] if club.is_empty()));

        // Two quick shots: the first one goes out when the second arrives.
        sim.receive(&fixtures::shot(1)).receive(&fixtures::shot(2));
        assert_eq!(sim.out.len(), 2);
        sim.run(secs(2));
        assert_eq!(sim.out.len(), 3);
    }

    /// No club wait: the shot goes out at once, the `GetClubData` query
    /// still runs, and the club data that follows is the record's, not a
    /// second packet.
    #[test]
    fn without_waiting_the_shot_goes_out_at_once() {
        let mut sim = Sim::new(
            Model::Home,
            Some(NEW),
            Desired {
                wait_for_club: false,
                ..armed()
            },
        );
        // At once: even 50 ms in, the shot is out and the app holds nothing.
        sim.receive(&fixtures::shot(0));
        assert!(matches!(
            sim.out[..],
            [Output::Shot(ball, club, elapsed)]
                if ball.speed.is_some() && club.is_empty() && elapsed.is_zero()
        ));
        assert!(!sim.session.is_processing_shot());
        sim.out.clear();

        // The query still runs — and is asked once more after a second.
        sim.run(secs(2));
        assert_eq!(sim.sent(0x87).len(), 2, "asked twice");
        assert!(sim.out.is_empty(), "nothing goes out twice");

        // The club data updates the record, not the simulator.
        sim.receive(&fixtures::home_club());
        assert!(matches!(sim.out[..], [Output::LateClub(club)] if club.path.is_some()));

        // And a shot that already went out is not sent again when the next
        // one arrives.
        sim.out.clear();
        sim.receive(&fixtures::shot(1));
        assert!(matches!(sim.out[..], [Output::Shot(_, _, _)]));
        assert_eq!(sim.out.len(), 1);
    }

    #[test]
    fn disarming_stops_every_kind_of_rearming() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        sim.run(secs(1)).receive(&fixtures::shot(0));
        sim.session.set_desired(desired());
        sim.run(secs(3));
        for counter in 0..6 {
            let mut idle = IDLE;
            idle[2] = counter;
            sim.receive(&idle).run(secs(4));
        }
        let detect = sim.sent(0x81);
        assert_eq!(detect.last().unwrap()[0], 0);
        assert_eq!(detect.iter().filter(|f| f[0] == 0).count(), 1);
        assert!(!sim.session.is_armed());
    }

    #[test]
    fn an_armed_unit_that_goes_idle_is_armed_again() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        sim.run(secs(1));
        let before = sim.sent(0x81).len();
        for (counter, expected) in [(1, 0), (2, 1), (3, 1), (4, 2)] {
            let mut idle = IDLE;
            idle[2] = counter;
            sim.receive(&idle).run(secs(1));
            assert_eq!(sim.sent(0x81).len() - before, expected, "{counter}");
        }
    }

    #[test]
    fn explicit_arm_requests_are_always_sent() {
        let mut sim = Sim::new(Model::Omni, None, armed());
        sim.run(secs(1));
        sim.session.set_desired(armed());
        sim.run(secs(1));
        assert_eq!(sim.sent(0x81).len(), 1, "nothing changed");
        let arm_requests = 1;
        sim.session.set_desired(Desired {
            arm_requests,
            ..armed()
        });
        sim.run(secs(1));
        assert_eq!(sim.sent(0x81).len(), 2);
    }

    #[test]
    fn frames_are_paced_and_numbered() {
        let mut sim = Sim::new(Model::Home, Some(NEW), armed());
        let mut last: Option<Instant> = None;
        for _ in 0..400 {
            sim.now += Duration::from_millis(50);
            sim.session.tick(sim.now);
            if let Some(frame) = sim.session.next_frame(sim.now) {
                if let Some(last) = last {
                    assert!(sim.now - last >= WRITE_INTERVAL);
                }
                last = Some(sim.now);
                assert_eq!(usize::from(frame[2]), sim.written.len());
                sim.written.push(frame);
            }
        }
        assert_eq!(sim.sent(0x83).len(), 5, "every 4 s");
        assert_eq!(sim.sent(0x92).len(), usize::from(MAX_QUERIES));
        let last = sim.session.final_frames();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0][1..4], [0x81, sim.session.seq, 0]);
    }

    #[test]
    fn silence_only_counts_after_the_unit_has_answered() {
        let mut sim = Sim::new(Model::Home, Some(NEW), desired());
        sim.run(secs(60));
        assert!(!sim.session.is_silent(sim.now));
        sim.receive(&IDLE).run(secs(19));
        assert!(!sim.session.is_silent(sim.now));
        sim.run(secs(2));
        assert!(sim.session.is_silent(sim.now));
    }
}
