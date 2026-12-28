//! The Pureplay Connect session: the device side of the link.
//!
//! After the TCP connection is up: Hello, then wait for the HelloAck (5 s);
//! only then is the link connected. Every Ping is answered with a Heartbeat,
//! the ready state is pushed when it changes, unknown types get an Error and
//! are carried on. A tournament round (`SetStrictMode`) is acknowledged and
//! switches the shot filter on; see [`crate::state::UiState::tournament_mode`].
//!
//! Shot conversion keeps the OpenConnect units and signs: mph becomes m/s,
//! spin axis positive stays right, and only values the drivers say were
//! measured or derived leave the app in a tournament round.

use super::wire::{self, Decoded, FrameDecoder};
use crate::launch_monitor::{
    ready_for_simulator, MonitorCommand, MonitorLinkState, MonitorStatus, ReadyHold,
};
use crate::open_connect::discovery::SimulatorTarget;
use crate::open_connect::incoming::Incoming;
use crate::open_connect::protocol::{
    BallData as OcBallData, ClubData as OcClubData, OpenConnectApiMessage, PlayerInfo, Provenance,
    ShotProvenance,
};
use crate::state::{SharedContext, SimulatorLink, SimulatorPhase};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::net::tcp::OwnedReadHalf;
use tokio::sync::{mpsc, watch};

/// How the device introduces itself. Plain text, no logo, no endorsement
/// (see `licenses/THIRD_PARTY_NOTICES.md`); no serial number, no brand id.
pub const DEVICE_NAME: &str = "MLM2PRO Connector";
/// The host has to answer the Hello within this long.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// `SetDetect(0)` within this window after a sent shot acknowledges it.
pub const SHOT_ACK_WINDOW: Duration = Duration::from_secs(5);
/// mph to m/s.
pub const MPH_TO_MPS: f64 = 2.2369362921;

/// Why a session ended; the manager acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The link closed, normally or not.
    Closed,
    /// No HelloAck within [`HANDSHAKE_TIMEOUT`].
    HandshakeTimeout,
    /// The host sent an Error (code 3: another launch monitor is selected
    /// under the same brand) and closed. Retry at most once a minute.
    HostError(u16),
}

/// The shot ids of one session: from 1, never 0, independent of the app's
/// shot numbers. Every ball frame gets a new id — a repeated shot number is
/// a new shot, not the first one again — and the latest id of each shot
/// number is remembered for club data that arrives late.
#[derive(Debug)]
pub struct ShotIds {
    next: u32,
    mapping: Vec<(i32, u32)>,
}

/// How many late club frames the mapping remembers.
const MAX_MAPPED_SHOTS: usize = 64;

impl Default for ShotIds {
    fn default() -> Self {
        Self::new()
    }
}

impl ShotIds {
    pub fn new() -> Self {
        Self {
            next: 1,
            mapping: Vec::new(),
        }
    }

    /// A fresh id for one ball frame of `shot_number`, remembered for the club
    /// frame that may follow. Every call hands out a new id; a repeated shot
    /// number is a new shot. After the top it wraps to 1; never 0.
    pub fn next_id(&mut self, shot_number: i32) -> u32 {
        let id = self.next;
        self.next = if self.next == u32::MAX {
            1
        } else {
            self.next + 1
        };
        self.mapping.push((shot_number, id));
        if self.mapping.len() > MAX_MAPPED_SHOTS {
            self.mapping.remove(0);
        }
        id
    }

    /// The id of the most recent ball frame of a shot whose ball data already
    /// went out, so late club data lands on the shot it belongs to.
    pub fn id_of(&self, shot_number: i32) -> Option<u32> {
        self.mapping
            .iter()
            .rev()
            .find(|(n, _)| *n == shot_number)
            .map(|(_, id)| *id)
    }
}

/// A shot the wire may not carry, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub &'static str);

/// The frames of one shot: the ball frame first, the club frame with the
/// same [`ShotIds`] id if there is one.
#[derive(Debug, Clone, PartialEq)]
pub struct ShotFrames {
    pub ball: Vec<u8>,
    pub club: Option<Vec<u8>>,
}

fn finite_or_zero(value: f64) -> f32 {
    if value.is_finite() {
        value as f32
    } else {
        0.0
    }
}

fn mph_to_mps(value: f64) -> f32 {
    finite_or_zero(value / MPH_TO_MPS)
}

/// The validity and estimation masks of a ball frame. A non-finite value
/// never gets a bit; a total spin of 0 with no back or side clears every
/// spin bit.
fn ball_masks(ball: &OcBallData, provenance: &ShotProvenance, tournament: bool) -> (u16, u16) {
    let mut valid = 0u16;
    let mut estimated = 0u16;
    let mark = |valid: &mut u16, estimated: &mut u16, bit: u16, provenance: Provenance| {
        *valid |= bit;
        // Estimated and derived both leave the app flagged: Pureplay's
        // written permission asks everything that is not measured to say
        // so. In a recorded round the strict filter below drops them all
        // the same.
        if provenance == Provenance::Estimated || provenance == Provenance::Derived {
            *estimated |= bit;
        }
    };

    if ball.speed.is_finite() && ball.speed > 0.0 {
        mark(
            &mut valid,
            &mut estimated,
            wire::BALL_SPEED,
            provenance.ball_speed,
        );
    }
    if ball.vla.is_finite() && provenance.vla != Provenance::Missing {
        mark(&mut valid, &mut estimated, wire::BALL_VLA, provenance.vla);
    }
    if ball.hla.is_finite() && provenance.hla != Provenance::Missing {
        mark(&mut valid, &mut estimated, wire::BALL_HLA, provenance.hla);
    }

    // The spin group is real when total, back or side is not zero. Then
    // every finite component with a provenance carries its bit — a zero
    // component is a measured value (no side spin, an axis on the line),
    // not a gap. The total spin itself still needs a non-zero value: 0
    // means nothing was measured for it. An axis on its own is not a spin
    // measurement.
    let nonzero = |value: f64| value.is_finite() && value != 0.0;
    let spin_real = nonzero(ball.total_spin) || nonzero(ball.back_spin) || nonzero(ball.side_spin);
    for (bit, value, provenance) in [
        (
            wire::BALL_TOTAL_SPIN,
            ball.total_spin,
            provenance.total_spin,
        ),
        (wire::BALL_BACK_SPIN, ball.back_spin, provenance.back_spin),
        (wire::BALL_SIDE_SPIN, ball.side_spin, provenance.side_spin),
        (wire::BALL_SPIN_AXIS, ball.spin_axis, provenance.spin_axis),
    ] {
        let present = match bit {
            wire::BALL_TOTAL_SPIN => value != 0.0,
            _ => spin_real,
        };
        if value.is_finite() && present && provenance != Provenance::Missing {
            mark(&mut valid, &mut estimated, bit, provenance);
        }
    }

    if tournament {
        // Only measured values; derived ones are left out in favour of the
        // pair the unit actually measured.
        let measured_total =
            provenance.total_spin == Provenance::Measured && valid & wire::BALL_TOTAL_SPIN != 0;
        let measured_axis =
            provenance.spin_axis == Provenance::Measured && valid & wire::BALL_SPIN_AXIS != 0;
        let measured_back =
            provenance.back_spin == Provenance::Measured && valid & wire::BALL_BACK_SPIN != 0;
        let measured_side =
            provenance.side_spin == Provenance::Measured && valid & wire::BALL_SIDE_SPIN != 0;
        let keep_spin = if measured_total && measured_axis {
            wire::BALL_TOTAL_SPIN | wire::BALL_SPIN_AXIS
        } else if measured_back && measured_side {
            wire::BALL_BACK_SPIN | wire::BALL_SIDE_SPIN
        } else {
            0
        };
        let spin_bits = wire::BALL_TOTAL_SPIN
            | wire::BALL_BACK_SPIN
            | wire::BALL_SIDE_SPIN
            | wire::BALL_SPIN_AXIS;
        valid &= !spin_bits;
        valid |= keep_spin;
        // Everything that is not measured leaves the app.
        if provenance.ball_speed != Provenance::Measured {
            valid &= !wire::BALL_SPEED;
        }
        if provenance.vla != Provenance::Measured {
            valid &= !wire::BALL_VLA;
        }
        if provenance.hla != Provenance::Measured {
            valid &= !wire::BALL_HLA;
        }
        estimated = 0;
    }
    (valid, estimated)
}

/// The club frame masks. Smash factor and impact are never sent.
fn club_masks(club: &OcClubData, provenance: &ShotProvenance, tournament: bool) -> (u16, u16) {
    let mut valid = 0u16;
    let mut estimated = 0u16;
    let mark = |valid: &mut u16, estimated: &mut u16, bit: u16, provenance: Provenance| {
        *valid |= bit;
        // Estimated and derived both leave the app flagged: Pureplay's
        // written permission asks everything that is not measured to say
        // so. In a recorded round the strict filter below drops them all
        // the same.
        if provenance == Provenance::Estimated || provenance == Provenance::Derived {
            *estimated |= bit;
        }
    };
    if club.speed.is_finite() && club.speed > 0.0 && provenance.club_speed != Provenance::Missing {
        mark(
            &mut valid,
            &mut estimated,
            wire::CLUB_SPEED,
            provenance.club_speed,
        );
    }
    if let Some(loft) = club.loft {
        if loft.is_finite() && provenance.loft != Provenance::Missing {
            mark(&mut valid, &mut estimated, wire::CLUB_LOFT, provenance.loft);
        }
    }
    if let Some(face) = club.face_to_target {
        if face.is_finite() && provenance.face_angle != Provenance::Missing {
            mark(
                &mut valid,
                &mut estimated,
                wire::CLUB_FACE,
                provenance.face_angle,
            );
        }
    }
    if let Some(path) = club.path {
        if path.is_finite() && provenance.club_path != Provenance::Missing {
            mark(
                &mut valid,
                &mut estimated,
                wire::CLUB_PATH,
                provenance.club_path,
            );
        }
    }
    if let Some(aoa) = club.angle_of_attack {
        if aoa.is_finite() && provenance.attack_angle != Provenance::Missing {
            mark(
                &mut valid,
                &mut estimated,
                wire::CLUB_ATTACK,
                provenance.attack_angle,
            );
        }
    }
    if tournament {
        let measured = |provenance: Provenance, bit: u16| {
            if provenance == Provenance::Measured {
                bit
            } else {
                0
            }
        };
        valid &= measured(provenance.club_speed, wire::CLUB_SPEED)
            | measured(provenance.loft, wire::CLUB_LOFT)
            | measured(provenance.face_angle, wire::CLUB_FACE)
            | measured(provenance.club_path, wire::CLUB_PATH)
            | measured(provenance.attack_angle, wire::CLUB_ATTACK);
        estimated = 0;
    }
    (valid, estimated)
}

fn ball_frame(msg: &OpenConnectApiMessage, shot_id: u32, tournament: bool) -> Option<Vec<u8>> {
    let ball = msg.ball_data.as_ref()?;
    let (valid, estimated) = ball_masks(ball, &msg.provenance, tournament);
    if tournament && (valid & wire::BALL_SPEED == 0 || valid & wire::BALL_HLA == 0) {
        return None; // A tournament round needs measured speed and direction.
    }
    let estimated = if msg.provenance.made_up {
        // A made-up shot: every valid value is an estimate.
        valid
    } else if estimated == 0 {
        0
    } else {
        estimated
    };
    let estimated = if tournament || estimated == 0 {
        None
    } else {
        Some(estimated)
    };
    Some(wire::encode(&wire::Message::BallData(Box::new(
        wire::BallData {
            shot_id,
            valid,
            estimated,
            speed_ms: mph_to_mps(ball.speed),
            vla: finite_or_zero(ball.vla),
            hla: finite_or_zero(ball.hla),
            total_spin: finite_or_zero(ball.total_spin),
            back_spin: finite_or_zero(ball.back_spin),
            side_spin: finite_or_zero(ball.side_spin),
            spin_axis: finite_or_zero(ball.spin_axis),
        },
    ))))
}

fn club_frame(msg: &OpenConnectApiMessage, shot_id: u32, tournament: bool) -> Option<Vec<u8>> {
    let club = msg.club_data.as_ref()?;
    let (valid, estimated) = club_masks(club, &msg.provenance, tournament);
    if valid == 0 {
        return None; // Nothing valid: no club frame.
    }
    let estimated = if msg.provenance.made_up {
        valid
    } else {
        estimated
    };
    let estimated = if tournament || estimated == 0 {
        None
    } else {
        Some(estimated)
    };
    Some(wire::encode(&wire::Message::ClubData(Box::new(
        wire::ClubData {
            shot_id,
            valid,
            estimated,
            speed_ms: mph_to_mps(club.speed),
            smash: 0.0, // Never sent; the host derives it.
            dynamic_loft: club.loft.map(finite_or_zero).unwrap_or(0.0),
            face_angle: club.face_to_target.map(finite_or_zero).unwrap_or(0.0),
            club_path: club.path.map(finite_or_zero).unwrap_or(0.0),
            attack_angle: club.angle_of_attack.map(finite_or_zero).unwrap_or(0.0),
            impact_x: 0.0, // Never sent.
            impact_y: 0.0, // Never sent.
        },
    ))))
}

/// The frames of one shot message. In a tournament round a shot without a
/// measured ball speed or launch direction is refused, and so is anything
/// made up.
pub fn encode_shot(
    msg: &OpenConnectApiMessage,
    shot_id: u32,
    tournament: bool,
) -> Result<ShotFrames, Refused> {
    if tournament && msg.provenance.made_up {
        return Err(Refused("the shot was made up for testing"));
    }
    let ball = match ball_frame(msg, shot_id, tournament) {
        Some(ball) => ball,
        None => {
            return Err(Refused(
                "the ball speed or launch direction was not measured",
            ))
        }
    };
    let club = if msg.is_club_only() {
        None
    } else {
        club_frame(msg, shot_id, tournament)
    };
    Ok(ShotFrames { ball, club })
}

/// A copy of one shot with every spin value that exists marked Estimated:
/// the Pureplay host announced a markerless ball (SetBallType), so the
/// app's ball setting — an RPT/marked ball, or Square Golf's Measured mode —
/// cannot claim a measurement it does not have. This may only add caution:
/// a value the unit did not produce stays Missing, because caution never
/// invents a value. Returns the downgraded copy; the original is untouched.
pub fn with_markerless_spin(msg: &OpenConnectApiMessage) -> OpenConnectApiMessage {
    let mut msg = msg.clone();
    let p = &mut msg.provenance;
    for prov in [
        &mut p.total_spin,
        &mut p.spin_axis,
        &mut p.back_spin,
        &mut p.side_spin,
    ] {
        if *prov != Provenance::Missing {
            *prov = Provenance::Estimated;
        }
    }
    msg
}

/// The club frame of a shot whose ball data went out earlier; `None` when
/// nothing valid is left to send.
pub fn encode_late_club(
    msg: &OpenConnectApiMessage,
    shot_id: u32,
    tournament: bool,
) -> Option<Vec<u8>> {
    if tournament && msg.provenance.made_up {
        return None;
    }
    club_frame(msg, shot_id, tournament)
}

/// Whether the launch monitor is connected and armed, and for a unit with a
/// ball state (FW 6, Square Golf) locked on a ball in the hitting area: the
/// only time the device reports itself ready. Pureplay never gets the ball
/// flag, so the ball rule applies whatever the "Include ball detected"
/// setting says; a unit without a ball state (FW 4.x) is ready when armed.
fn monitor_ready(ctx: &SharedContext) -> bool {
    let connected_armed = ctx.monitor_status().is_some_and(|status: MonitorStatus| {
        status.link == MonitorLinkState::Connected && status.armed
    });
    ready_byte_state(connected_armed, ctx.simulator_readiness())
}

/// The pure part of [`monitor_ready`]: connected and armed, and a unit with a
/// ball state needs its ball locked in the hitting area and no shot being
/// processed. A unit without a ball state (FW 4.x) keeps the old rule,
/// connected and armed only: its `processing` was never looked at here.
fn ready_byte_state(connected_armed: bool, wait: crate::launch_monitor::BallWait) -> bool {
    let processing = wait.processing && wait.ball != crate::launch_monitor::BallState::Unknown;
    connected_armed
        && ready_for_simulator(&crate::launch_monitor::BallWait {
            armed: true,
            processing,
            ..wait
        })
}

/// Everything the session needs besides the socket.
pub struct SessionState {
    pub ctx: SharedContext,
    pub is_putting: Arc<AtomicBool>,
    pub is_device_armed: Arc<AtomicBool>,
    pub last_armed: Arc<Mutex<Instant>>,
    pub last_shot: Arc<Mutex<Instant>>,
    pub my_gen: u64,
    pub conn_gen: Arc<AtomicU64>,
    /// The manager's connected flag: a Pureplay session sets it when the
    /// HelloAck arrives, not when the TCP connection comes up.
    pub connected: Arc<AtomicBool>,
    /// The target this session runs on; the UI learns about it with the
    /// HelloAck.
    pub target: SimulatorTarget,
}

impl SessionState {
    fn incoming(&self) -> Incoming<'_> {
        Incoming {
            ctx: &self.ctx,
            is_putting: &self.is_putting,
            is_device_armed: &self.is_device_armed,
            last_armed: &self.last_armed,
            last_shot: &self.last_shot,
        }
    }

    /// The HelloAck arrived: the session is connected, and the UI learns
    /// about it now. A session that was replaced while it handshakes stays
    /// quiet: the newer one owns the link.
    pub fn mark_connected(&self) {
        if self.conn_gen.load(Ordering::SeqCst) != self.my_gen {
            return;
        }
        self.connected.store(true, Ordering::SeqCst);
        self.ctx.set_simulator(Some(self.target.clone()));
        self.ctx.set_simulator_port(Some(self.target.port));
        self.ctx.logger.info(format!(
            "OpenConnectTCPClient: Connected to {}.",
            self.target.label
        ));
        self.ctx.set_gspro_status("CONNECTED");
        self.ctx.set_simulator_link(SimulatorLink {
            phase: SimulatorPhase::Connected,
            label: self.target.label.clone(),
        });
    }
}

/// What reading until the HelloAck ends with.
enum AckRead {
    Acked,
    Closed,
}

/// Read until the HelloAck arrives.
async fn read_until_ack(
    reader: &mut OwnedReadHalf,
    decoder: &mut FrameDecoder,
    buf: &mut [u8; 4096],
    out: &mut Vec<Decoded>,
) -> AckRead {
    loop {
        match reader.read(buf).await {
            Ok(0) | Err(_) => return AckRead::Closed,
            Ok(n) => {
                decoder.push(&buf[..n], out);
                if out
                    .iter()
                    .any(|decoded| matches!(decoded, Decoded::Frame(wire::HELLO_ACK, _)))
                {
                    return AckRead::Acked;
                }
            }
        }
    }
}

/// Run the session until the link ends. `tx` is the writer channel of the
/// open connection; frames go through it like every other byte.
pub async fn run(
    state: SessionState,
    mut reader: OwnedReadHalf,
    tx: mpsc::Sender<Vec<u8>>,
    mut cancel_rx: watch::Receiver<bool>,
    cancel_tx: watch::Sender<bool>,
) -> End {
    let ctx = state.ctx.clone();
    let mut decoder = FrameDecoder::new();
    let mut buf = [0u8; 4096];
    let mut out: Vec<Decoded> = Vec::new();

    // Hello, then the HelloAck within 5 s: only then connected.
    let hello = wire::encode(&wire::Message::Hello {
        version: wire::VERSION,
        caps: 0,
        name: DEVICE_NAME.to_string(),
        firmware: crate::updates::current_version_display(),
    });
    if !try_send(&tx, hello) {
        return End::Closed;
    }
    let handshake = tokio::select! {
        biased;
        res = cancel_rx.changed() => {
            if res.is_err() || *cancel_rx.borrow() {
                return End::Closed;
            }
            None
        }
        result = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            read_until_ack(&mut reader, &mut decoder, &mut buf, &mut out),
        ) => Some(result),
    };
    match handshake {
        None => return End::Closed,
        Some(Ok(AckRead::Acked)) => {}
        Some(Ok(AckRead::Closed)) => {
            ctx.logger
                .warn("Pureplay: the host closed the link during the handshake");
            return End::Closed;
        }
        Some(Err(_)) => {
            ctx.logger
                .warn("Pureplay: the host did not answer the Hello within 5 s");
            return End::HandshakeTimeout;
        }
    }
    // The HelloAck: only now is the session connected, and only now does
    // the UI say so.
    state.mark_connected();
    ctx.logger.info("Pureplay: connected (handshake done).");

    let mut ready = monitor_ready(&ctx);
    if !try_send(
        &tx,
        wire::encode(&wire::Message::ReadyState(ready_byte(ready))),
    ) {
        return End::Closed;
    }

    let incoming = state.incoming();
    // The latest club and handedness of the host.
    let mut club = String::new();
    let mut handed = String::new();
    let mut end = End::Closed;
    // 250 ms: the ready flag is held 500 ms before a change is sent.
    let mut ready_hold = ReadyHold::new(ready);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    'session: loop {
        if state.conn_gen.load(Ordering::SeqCst) != state.my_gen {
            break;
        }
        // Everything decoded so far is processed before the next wait:
        // frames the host pipelines with the HelloAck, and anything a
        // read just brought in.
        for decoded in std::mem::take(&mut out) {
            let Decoded::Frame(kind, payload) = decoded;
            let message = match wire::decode(kind, &payload) {
                Ok(message) => message,
                Err(malformed) => {
                    ctx.logger.warn(format!(
                        "Pureplay: malformed {kind:#04x} frame ignored ({:?})",
                        malformed.0
                    ));
                    continue;
                }
            };
            match message {
                wire::Message::Ping => {
                    // Every Ping gets a Heartbeat.
                    let heartbeat = wire::encode(&wire::Message::Heartbeat {
                        connection: wire::CONNECTED,
                        ready: ready_byte(ready),
                        battery: wire::BATTERY_UNKNOWN,
                    });
                    if !try_send(&tx, heartbeat) {
                        break 'session;
                    }
                }
                wire::Message::SetClubInfo {
                    handed: hand,
                    club: club_byte,
                } => {
                    handed = if hand == wire::LEFT_HANDED {
                        "LEFT"
                    } else {
                        "RIGHT"
                    }
                    .to_string();
                    incoming.set_handed(&handed);
                    if let Some(code) = wire::club_to_code(club_byte) {
                        club = code.to_string();
                        incoming.set_club(&club);
                    }
                    // An unknown club (including 255) changes nothing
                    // and is never refused.
                    let current = ctx.current_club();
                    if !current.is_empty() || !handed.is_empty() {
                        ctx.send(MonitorCommand::SyncPlayer {
                            club: current,
                            handed: handed.clone(),
                        });
                    }
                }
                wire::Message::SetDetect(mode) => {
                    let now = Instant::now();
                    if mode == 1 {
                        // Like a 201: arm with the latest club and
                        // handedness. Pureplay's written permission keeps
                        // the session out of the relay clients: no 201, no
                        // state for a late joiner.
                        if !club.is_empty() || !handed.is_empty() {
                            incoming.player_info(Some(&PlayerInfo {
                                handed: Some(handed.clone()),
                                club: (!club.is_empty()).then(|| club.clone()),
                                distance_to_target: None,
                            }));
                        }
                        incoming.arm(now);
                    } else {
                        let since_shot = state
                            .last_shot
                            .lock()
                            .map(|g| now.saturating_duration_since(*g))
                            .unwrap_or(Duration::from_secs(u64::MAX));
                        if since_shot <= SHOT_ACK_WINDOW {
                            // Like a 200: the shot we sent is
                            // acknowledged. The ack stays inside the app:
                            // relay clients hear nothing from Pureplay.
                            incoming.shot_ack(now);
                        } else {
                            // Like a 203: the round ended.
                            incoming.round_ended();
                        }
                    }
                }
                wire::Message::SetShotContext(_metres) => {
                    // Ignored: the distance fed the relay clients' 201, and
                    // relay clients hear nothing from a Pureplay session.
                }
                wire::Message::SetBallType(kind) => {
                    // A single-mode device ignores this; Pureplay's written
                    // permission asks for caution instead: a markerless ball
                    // means the spin of every shot on this link is at best
                    // an estimate, whatever the app's ball setting says. It
                    // only adds caution — Marker (0) or nothing leaves our
                    // own provenance rules alone — and the flag resets with
                    // the link. The unit's own ball configuration is never
                    // touched.
                    let markerless = kind != 0;
                    let was = ctx.pureplay_markerless();
                    if markerless != was {
                        ctx.set_pureplay_markerless(markerless);
                        if markerless {
                            ctx.logger.info(
                                "Pureplay says a markerless ball is in play: \
                                 spin is sent as an estimate",
                            );
                        }
                    }
                }
                wire::Message::SetStrictMode(strict) => {
                    // A recorded round forces Tournament Mode on
                    // FIRST, then the acknowledgement; it ends with
                    // the link.
                    if strict {
                        ctx.tournament_round_started();
                    } else {
                        ctx.tournament_round_ended();
                    }
                    let ack = wire::encode(&wire::Message::StrictModeAck {
                        accepted: true,
                        reason: String::new(),
                    });
                    if !try_send(&tx, ack) {
                        break 'session;
                    }
                }
                wire::Message::Error { code, message } => {
                    ctx.logger
                        .error(format!("Pureplay: host error {code}: {message}"));
                    if code == wire::ERR_BRAND_REJECTED {
                        ctx.show_snackbar("Pureplay has another launch monitor selected.", 8);
                    } else {
                        ctx.show_snackbar(format!("Pureplay: {message}"), 8);
                    }
                    end = End::HostError(code);
                    break 'session;
                }
                wire::Message::Unknown(kind) => {
                    // Forward compatibility: answer with an Error and
                    // carry on.
                    ctx.logger
                        .warn(format!("Pureplay: unknown message type {kind:#04x}"));
                    let error = wire::encode(&wire::Message::Error {
                        code: wire::ERR_GENERIC,
                        message: format!("Unknown message type {kind}"),
                    });
                    let _ = try_send(&tx, error);
                }
                // The host does not send these; ignore them.
                _ => {}
            }
        }

        tokio::select! {
            biased;
            res = cancel_rx.changed() => {
                if res.is_err() || *cancel_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = tick.tick() => {
                // Ready only while the launch monitor is connected and armed;
                // there is no notification to wait for, so check four times a
                // second; a change is sent once it has held (the last state
                // always arrives from a later tick).
                if let Some(now_ready) = ready_hold.poll(monitor_ready(&ctx), Instant::now()) {
                    ready = now_ready;
                    if !try_send(&tx, wire::encode(&wire::Message::ReadyState(ready_byte(ready)))) {
                        break;
                    }
                }
            }
            read = reader.read(&mut buf) => {
                let Ok(n) = read else {
                    if state.conn_gen.load(Ordering::SeqCst) == state.my_gen {
                        ctx.logger.error("Pureplay: the link broke");
                    }
                    break;
                };
                if n == 0 {
                    break;
                }
                decoder.push(&buf[..n], &mut out);
                let resynced = decoder.take_resync_count();
                if resynced > 0 {
                    ctx.logger.warn(format!(
                        "Pureplay: dropped {resynced} byte(s) resynchronising the stream"
                    ));
                }
            }
        }
    }

    // A disconnect ends the tournament round.
    ctx.tournament_round_ended();
    let _ = cancel_tx.send(true);
    end
}

fn ready_byte(ready: bool) -> u8 {
    if ready {
        wire::READY
    } else {
        wire::NOT_READY
    }
}

/// Queue a frame for the writer task. `false` when the connection is gone.
fn try_send(tx: &mpsc::Sender<Vec<u8>>, bytes: Vec<u8>) -> bool {
    match tx.try_send(bytes) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            // Never happens at session rates; dropping a heartbeat is better
            // than stalling the reader.
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_connect::protocol::{BallData, ClubData};

    #[test]
    fn pureplay_ready_follows_the_ball_rule_whatever_the_ball_flag_setting() {
        use crate::launch_monitor::{BallState, BallWait};
        let wait = |ball| BallWait {
            armed: true,
            ball,
            ..Default::default()
        };
        assert!(!ready_byte_state(true, wait(BallState::Missing)));
        assert!(!ready_byte_state(true, wait(BallState::Found)));
        assert!(ready_byte_state(true, wait(BallState::Locked)));
        // FW 4.x has no ball state: armed is enough, as before.
        assert!(ready_byte_state(true, wait(BallState::Unknown)));
        assert!(!ready_byte_state(false, wait(BallState::Locked)));
        // A shot being processed is not ready on a unit with a ball state;
        // FW 4.x (Unknown) never looked at it.
        let busy = |ball| BallWait {
            processing: true,
            ..wait(ball)
        };
        assert!(!ready_byte_state(true, busy(BallState::Locked)));
        assert!(ready_byte_state(true, busy(BallState::Unknown)));
    }

    fn shot(provenance: ShotProvenance) -> OpenConnectApiMessage {
        OpenConnectApiMessage::new_shot(
            1,
            false,
            BallData {
                speed: 143.0,
                spin_axis: 2.0,
                total_spin: 3000.0,
                back_spin: 2998.0,
                side_spin: 105.0,
                hla: 1.0,
                vla: 12.0,
            },
            Some(ClubData {
                angle_of_attack: Some(-4.0),
                path: Some(1.0),
                face_to_target: Some(0.5),
                loft: Some(15.0),
                ..ClubData::from_speed(100.0)
            }),
            true,
        )
        .with_provenance(provenance)
    }

    fn masks(msg: &OpenConnectApiMessage, tournament: bool) -> (u16, Option<u16>) {
        let frames = encode_shot(msg, 1, tournament).expect("sent");
        let mut out = Vec::new();
        FrameDecoder::new().push(&frames.ball, &mut out);
        let decoded = out.remove(0);
        let wire::Decoded::Frame(wire::BALL_DATA, payload) = decoded else {
            panic!("not a ball frame")
        };
        let wire::Message::BallData(ball) = wire::decode(wire::BALL_DATA, &payload).unwrap() else {
            panic!()
        };
        (ball.valid, ball.estimated)
    }

    #[test]
    fn units_and_masks_of_a_normal_round() {
        let provenance = ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Measured,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            spin_axis: Provenance::Measured,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Measured,
            club_path: Provenance::Measured,
            face_angle: Provenance::Estimated,
            loft: Provenance::Estimated,
            made_up: false,
        };
        let (valid, estimated) = masks(&shot(provenance), false);
        // Everything present carries a bit; the derived and estimated ones
        // are marked as estimates.
        assert_eq!(
            valid,
            wire::BALL_SPEED
                | wire::BALL_VLA
                | wire::BALL_HLA
                | wire::BALL_TOTAL_SPIN
                | wire::BALL_BACK_SPIN
                | wire::BALL_SIDE_SPIN
                | wire::BALL_SPIN_AXIS
        );
        // Derived is estimated too: Pureplay's written permission wants
        // everything that is not measured to say so (back and side spin
        // here are derived from the measured total and axis).
        assert_eq!(estimated, Some(wire::BALL_BACK_SPIN | wire::BALL_SIDE_SPIN));

        // m/s: 143 mph is 63.9 m/s.
        let frames = encode_shot(&shot(provenance), 1, false).unwrap();
        let mut out = Vec::new();
        FrameDecoder::new().push(&frames.ball, &mut out);
        let Decoded::Frame(_, payload) = &out[0];
        let wire::Message::BallData(ball) = wire::decode(wire::BALL_DATA, payload).unwrap() else {
            panic!()
        };
        assert!((ball.speed_ms - 143.0 / MPH_TO_MPS as f32).abs() < 0.01);
        assert_eq!(ball.shot_id, 1);
    }

    #[test]
    fn missing_and_zero_spin_clear_bits() {
        let provenance = ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Missing,
            hla: Provenance::Measured,
            total_spin: Provenance::Missing,
            back_spin: Provenance::Missing,
            side_spin: Provenance::Missing,
            spin_axis: Provenance::Missing,
            ..ShotProvenance::default()
        };
        let mut msg = shot(provenance);
        // A camera putt: speed and direction only.
        msg.ball_data.as_mut().unwrap().vla = 0.0;
        msg.ball_data.as_mut().unwrap().total_spin = 0.0;
        msg.ball_data.as_mut().unwrap().back_spin = 0.0;
        msg.ball_data.as_mut().unwrap().side_spin = 0.0;
        msg.ball_data.as_mut().unwrap().spin_axis = 0.0;
        let (valid, estimated) = masks(&msg, false);
        assert_eq!(valid, wire::BALL_SPEED | wire::BALL_HLA);
        assert_eq!(estimated, None, "nothing estimated: the mask stays off");

        // A zero total spin with measured back and side keeps them.
        let mut msg = shot(ShotProvenance::default());
        msg.ball_data.as_mut().unwrap().total_spin = 0.0;
        let (valid, _) = masks(&msg, false);
        assert_eq!(valid & wire::BALL_TOTAL_SPIN, 0);
        assert_ne!(valid & (wire::BALL_BACK_SPIN | wire::BALL_SIDE_SPIN), 0);
    }

    /// A zero spin component is a real value when the rest of the spin is not
    /// zero — no side spin, an axis on the target line — and keeps its bit.
    /// A launch angle of 0.0 is measured like any other.
    #[test]
    fn zero_spin_components_keep_their_bits_when_the_spin_is_real() {
        let measured_spin = ShotProvenance {
            total_spin: Provenance::Measured,
            back_spin: Provenance::Measured,
            side_spin: Provenance::Measured,
            spin_axis: Provenance::Measured,
            ..ShotProvenance::default()
        };

        // Side 0.0: a real shot with no side spin.
        let mut msg = shot(measured_spin);
        msg.ball_data.as_mut().unwrap().side_spin = 0.0;
        let (valid, _) = masks(&msg, false);
        assert_ne!(
            valid & wire::BALL_SIDE_SPIN,
            0,
            "side 0.0 is a measured value"
        );

        // Back 0.0 while the total is measured.
        let mut msg = shot(measured_spin);
        msg.ball_data.as_mut().unwrap().back_spin = 0.0;
        let (valid, _) = masks(&msg, false);
        assert_ne!(
            valid & wire::BALL_BACK_SPIN,
            0,
            "back 0.0 is a measured value"
        );

        // The axis at 0.0 (on the target line) keeps its bit.
        let mut msg = shot(measured_spin);
        msg.ball_data.as_mut().unwrap().spin_axis = 0.0;
        let (valid, _) = masks(&msg, false);
        assert_ne!(
            valid & wire::BALL_SPIN_AXIS,
            0,
            "axis 0.0 is a measured value"
        );

        // A launch angle of 0.0 carries its bit when it is measured.
        let flat = ShotProvenance {
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            ..ShotProvenance::default()
        };
        let mut msg = shot(flat);
        msg.ball_data.as_mut().unwrap().vla = 0.0;
        msg.ball_data.as_mut().unwrap().hla = 0.0;
        let (valid, _) = masks(&msg, false);
        assert_ne!(valid & wire::BALL_VLA, 0, "VLA 0.0 is a measured value");
        assert_ne!(valid & wire::BALL_HLA, 0, "HLA 0.0 is a measured value");

        // An axis on its own, with no total, back or side, is not a spin
        // measurement: no spin bit at all.
        let mut msg = shot(measured_spin);
        msg.ball_data.as_mut().unwrap().total_spin = 0.0;
        msg.ball_data.as_mut().unwrap().back_spin = 0.0;
        msg.ball_data.as_mut().unwrap().side_spin = 0.0;
        let (valid, _) = masks(&msg, false);
        assert_eq!(
            valid
                & (wire::BALL_TOTAL_SPIN
                    | wire::BALL_BACK_SPIN
                    | wire::BALL_SIDE_SPIN
                    | wire::BALL_SPIN_AXIS),
            0,
            "an axis without spin magnitude carries no bit"
        );
    }

    #[test]
    fn made_up_shots_carry_the_estimated_mask() {
        let provenance = ShotProvenance {
            made_up: true,
            ball_speed: Provenance::Measured,
            ..ShotProvenance::default()
        };
        let msg = shot(provenance);
        let (valid, estimated) = masks(&msg, false);
        assert_eq!(estimated, Some(valid), "every valid value is an estimate");
        // In a tournament round nothing made up leaves the app.
        assert!(encode_shot(&msg, 1, true).is_err());
    }

    #[test]
    fn tournament_sends_measured_only() {
        let provenance = ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Measured,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            spin_axis: Provenance::Measured,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Estimated,
            club_path: Provenance::Measured,
            face_angle: Provenance::Estimated,
            loft: Provenance::Estimated,
            made_up: false,
        };
        let msg = shot(provenance);
        let frames = encode_shot(&msg, 1, true).expect("sent");
        let mut out = Vec::new();
        FrameDecoder::new().push(&frames.ball, &mut out);
        let Decoded::Frame(_, payload) = &out[0];
        let wire::Message::BallData(ball) = wire::decode(wire::BALL_DATA, payload).unwrap() else {
            panic!()
        };
        // The measured pair total + axis; the derived back and side are out.
        assert_eq!(
            ball.valid,
            wire::BALL_SPEED
                | wire::BALL_VLA
                | wire::BALL_HLA
                | wire::BALL_TOTAL_SPIN
                | wire::BALL_SPIN_AXIS
        );
        assert_eq!(ball.estimated, None);
        let mut out = Vec::new();
        FrameDecoder::new().push(frames.club.as_ref().unwrap(), &mut out);
        let Decoded::Frame(_, payload) = &out[0];
        let wire::Message::ClubData(club) = wire::decode(wire::CLUB_DATA, payload).unwrap() else {
            panic!()
        };
        // Speed, path and attack... attack is estimated: out. Face and loft
        // estimated: out.
        assert_eq!(club.valid, wire::CLUB_SPEED | wire::CLUB_PATH);
        assert_eq!(club.estimated, None);
    }

    #[test]
    fn tournament_refuses_a_shot_without_measured_speed_or_direction() {
        let provenance = ShotProvenance {
            ball_speed: Provenance::Estimated,
            hla: Provenance::Measured,
            ..ShotProvenance::default()
        };
        let refused = encode_shot(&shot(provenance), 1, true).expect_err("not measured");
        assert!(refused.0.contains("not measured"));

        let provenance = ShotProvenance {
            ball_speed: Provenance::Measured,
            hla: Provenance::Estimated,
            ..ShotProvenance::default()
        };
        assert!(encode_shot(&shot(provenance), 1, true).is_err());
    }

    #[test]
    fn club_frames_need_something_valid() {
        let mut msg = shot(ShotProvenance::default());
        msg.club_data = None;
        let frames = encode_shot(&msg, 1, false).unwrap();
        assert!(frames.club.is_none());

        // Nothing valid: no club frame.
        let mut msg = shot(ShotProvenance::default());
        msg.club_data.as_mut().unwrap().speed = 0.0;
        msg.club_data.as_mut().unwrap().angle_of_attack = None;
        msg.club_data.as_mut().unwrap().path = None;
        msg.club_data.as_mut().unwrap().face_to_target = None;
        msg.club_data.as_mut().unwrap().loft = None;
        let frames = encode_shot(&msg, 1, false).unwrap();
        assert!(frames.club.is_none());
    }

    #[test]
    fn shot_ids_run_from_one_and_remember() {
        let mut ids = ShotIds::new();
        assert_eq!(ids.next_id(10), 1);
        assert_eq!(ids.next_id(11), 2);
        // A repeated shot number is a new shot: a new id, and the mapping
        // points at the latest one.
        assert_eq!(ids.next_id(10), 3);
        assert_eq!(ids.id_of(10), Some(3));
        assert_eq!(ids.id_of(11), Some(2));
        assert_eq!(ids.id_of(99), None);
        // Wraps after the top, never 0.
        ids.next = u32::MAX;
        assert_eq!(ids.next_id(500), u32::MAX);
        assert_eq!(ids.next_id(501), 1);
    }

    /// A second ball frame under the same shot number is a new shot, not
    /// the first one repeated: it must not reuse the first shot's id.
    #[test]
    fn a_repeated_shot_number_is_a_new_shot() {
        let mut ids = ShotIds::new();
        assert_eq!(ids.next_id(10), 1);
        assert_ne!(ids.next_id(10), 1, "a new ball frame gets a new id");
    }

    // ---------------------------------------------------------------------
    // A full session against a test host written from the specification.
    // ---------------------------------------------------------------------

    use crate::launch_monitor::ArmIntent;
    use crate::open_connect::discovery::{FoundSimulator, SimulatorTarget};
    use crate::open_connect::protocol::{OpenConnectApiMessage, Provenance, ShotProvenance};
    use crate::open_connect::OpenConnectManager;
    use crate::state::{BackendCommand, RelayStatus};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use wire::Message;

    /// The host side of the link: speaks the wire format, keeps what the
    /// device sent, and answers on command.
    struct TestHost {
        stream: TcpStream,
        decoder: FrameDecoder,
        /// Decoded frames not handed out yet: one read can carry several.
        pending: Vec<(u8, Vec<u8>)>,
        received: Vec<(u8, Vec<u8>)>,
    }

    impl TestHost {
        async fn accept(listener: &TcpListener) -> Self {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("the device connects")
                .unwrap();
            stream.set_nodelay(true).unwrap();
            Self {
                stream,
                decoder: FrameDecoder::new(),
                pending: Vec::new(),
                received: Vec::new(),
            }
        }

        /// The next frame from the device, waiting up to 5 s.
        async fn next_frame(&mut self, what: &str) -> (u8, Vec<u8>) {
            let mut buf = [0u8; 4096];
            loop {
                if let Some(frame) = self.pending.first().cloned() {
                    self.pending.remove(0);
                    self.received.push(frame.clone());
                    return frame;
                }
                // 20 s: under a loaded suite the frame can be minutes of CPU
                // away; the timeout is a ceiling, not a wait.
                let n = tokio::time::timeout(Duration::from_secs(20), self.stream.read(&mut buf))
                    .await
                    .unwrap_or_else(|_| panic!("the device sends {what}"))
                    .unwrap();
                assert_ne!(n, 0, "the device closed before {what}");
                let mut decoded = Vec::new();
                self.decoder.push(&buf[..n], &mut decoded);
                for frame in decoded {
                    let Decoded::Frame(kind, payload) = frame;
                    self.pending.push((kind, payload));
                }
            }
        }

        async fn send(&mut self, message: &wire::Message) {
            let bytes = wire::encode(message);
            self.stream.write_all(&bytes).await.unwrap();
        }

        async fn send_raw(&mut self, bytes: &[u8]) {
            self.stream.write_all(bytes).await.unwrap();
        }
    }

    fn pureplay_target(port: u16) -> SimulatorTarget {
        SimulatorTarget {
            simulator: FoundSimulator::PureplayConnect,
            label: "Pureplay".to_string(),
            addr: "127.0.0.1".to_string(),
            port,
            owner_pid: 0,
        }
    }

    /// A manager whose search finds the host's port.
    fn manager_on(ctx: crate::state::SharedContext, port: u16) -> OpenConnectManager {
        let mut mgr = OpenConnectManager::new(ctx.clone());
        let target = pureplay_target(port);
        mgr.scanner = Arc::new(move |_ports: &[u16]| vec![target.clone()]);
        mgr
    }

    /// Connect the manager to the host and run the handshake up to the
    /// HelloAck: the device is only connected then. Hands back the manager,
    /// the host (with the Hello frame already read) and that frame.
    async fn connect_to_host(
        ctx: crate::state::SharedContext,
        listener: &TcpListener,
    ) -> (OpenConnectManager, TestHost, (u8, Vec<u8>)) {
        let port = listener.local_addr().unwrap().port();
        let mut mgr = manager_on(ctx.clone(), port);
        mgr.connect();
        let mut host = TestHost::accept(listener).await;
        let hello = host.next_frame("hello").await;
        assert_eq!(hello.0, wire::HELLO);
        host.send(&wire::Message::HelloAck { version: 1 }).await;
        wait_connected(&ctx).await;
        (mgr, host, hello)
    }

    /// Wait until the device claims to be connected.
    async fn wait_connected(ctx: &crate::state::SharedContext) {
        for _ in 0..1000 {
            if ctx.snapshot().gspro_status.starts_with("CONNECTED") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never connected: {:?}", ctx.snapshot().gspro_status);
    }

    /// The device is connected only once the host answered the Hello: during
    /// the handshake there is no connection, after the HelloAck there is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pureplay_session_is_connected_only_after_the_hello_ack() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp6");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let mut mgr = manager_on(ctx.clone(), port);
        mgr.connect();
        let mut host = TestHost::accept(&listener).await;

        // The device said Hello: until the host answers, there is no
        // connection.
        let (kind, _) = host.next_frame("hello").await;
        assert_eq!(kind, wire::HELLO);
        assert!(!mgr.is_connected(), "not connected during the handshake");
        assert_ne!(ctx.snapshot().gspro_status, "CONNECTED");

        // The HelloAck: now the device is connected.
        host.send(&wire::Message::HelloAck { version: 1 }).await;
        wait_connected(&ctx).await;
        assert!(mgr.is_connected());

        mgr.disconnect();
        ctx.drain_shot_store();
    }

    fn measured_shot(number: i32) -> OpenConnectApiMessage {
        OpenConnectApiMessage::new_shot(
            number,
            false,
            crate::open_connect::protocol::BallData {
                speed: 143.0,
                spin_axis: 2.0,
                total_spin: 3000.0,
                back_spin: 2998.0,
                side_spin: 105.0,
                hla: 1.0,
                vla: 12.0,
            },
            Some(crate::open_connect::protocol::ClubData::from_speed(100.0)),
            true,
        )
        .with_provenance(ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Measured,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            spin_axis: Provenance::Measured,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Measured,
            club_path: Provenance::Measured,
            face_angle: Provenance::Missing,
            loft: Provenance::Missing,
            made_up: false,
        })
    }

    /// The whole handshake and a normal round: Hello, HelloAck, ReadyState,
    /// Ping/Heartbeat, club info without arming, arm on SetDetect(1), and a
    /// shot with its club frame under the same ShotId.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_full_session_against_the_spec_host() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let (mut mgr, mut host, hello) = connect_to_host(ctx.clone(), &listener).await;

        // Hello: version 1, caps 0, the plain name, the app version; no
        // serial number and no brand id.
        let (kind, payload) = hello;
        assert_eq!(kind, wire::HELLO);
        let Message::Hello {
            version,
            caps,
            name,
            firmware,
        } = wire::decode(wire::HELLO, &payload).unwrap()
        else {
            panic!("not Hello")
        };
        assert_eq!(version, 1);
        assert_eq!(caps, 0);
        assert_eq!(name, "MLM2PRO Connector");
        assert_eq!(firmware, crate::updates::current_version_display());

        // The host acknowledged in the handshake; the device pushes its
        // ready state.
        let (kind, payload) = host.next_frame("readystate").await;
        assert_eq!(kind, wire::READY_STATE);
        assert_eq!(
            wire::decode(wire::READY_STATE, &payload).unwrap(),
            Message::ReadyState(wire::NOT_READY)
        );

        // A Ping is answered with a Heartbeat: connected, battery unknown.
        host.send(&wire::Message::Ping).await;
        let (kind, payload) = host.next_frame("heartbeat").await;
        assert_eq!(kind, wire::HEARTBEAT);
        assert_eq!(
            wire::decode(wire::HEARTBEAT, &payload).unwrap(),
            Message::Heartbeat {
                connection: wire::CONNECTED,
                ready: wire::NOT_READY,
                battery: wire::BATTERY_UNKNOWN,
            }
        );

        // Club info updates the player without arming.
        host.send(&wire::Message::SetClubInfo {
            handed: wire::RIGHT_HANDED,
            club: 24, // Iron 8
        })
        .await;
        for _ in 0..200 {
            if ctx.current_club() == "8I" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(ctx.current_club(), "8I");
        assert_eq!(ctx.current_handed(), "RIGHT");
        while let Ok(cmd) = cmd_rx.try_recv() {
            assert!(
                !matches!(cmd, BackendCommand::Monitor(MonitorCommand::Arm(_))),
                "club info alone must not arm: {cmd:?}"
            );
        }

        // Arm: SetDetect(1) arms with the latest club and handedness. The
        // distance is ignored now: it only fed the relay clients' 201, and
        // relay clients hear nothing from a Pureplay session.
        host.send(&wire::Message::SetShotContext(142.5)).await;
        host.send(&wire::Message::SetDetect(1)).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(cmd) = cmd_rx.recv().await {
                    if matches!(
                        cmd,
                        BackendCommand::Monitor(MonitorCommand::Arm(ArmIntent::Simulator))
                    ) {
                        return;
                    }
                }
            }
        })
        .await
        .expect("SetDetect(1) arms");

        // A shot: ball frame first, club frame with the same ShotId.
        mgr.send_shot_data(measured_shot(1)).await;
        let (kind, ball_payload) = host.next_frame("balldata").await;
        assert_eq!(kind, wire::BALL_DATA);
        let Message::BallData(ball) = wire::decode(wire::BALL_DATA, &ball_payload).unwrap() else {
            panic!("not BallData")
        };
        assert_eq!(ball.shot_id, 1);
        assert!((ball.speed_ms - 143.0 / super::MPH_TO_MPS as f32).abs() < 0.01);
        let (kind, club_payload) = host.next_frame("clubdata").await;
        assert_eq!(kind, wire::CLUB_DATA);
        let Message::ClubData(club) = wire::decode(wire::CLUB_DATA, &club_payload).unwrap() else {
            panic!("not ClubData")
        };
        assert_eq!(club.shot_id, ball.shot_id, "the pair shares its ShotId");
        assert_eq!(club.valid & wire::CLUB_SMASH, 0, "smash is never sent");
        assert_eq!(club.valid & (wire::CLUB_IMPACT_X | wire::CLUB_IMPACT_Y), 0);

        // Late club data: the same shot again, under the same ShotId.
        let late = OpenConnectApiMessage::new_shot(
            1,
            false,
            crate::open_connect::protocol::BallData {
                speed: 0.0,
                spin_axis: 0.0,
                total_spin: 0.0,
                back_spin: 0.0,
                side_spin: 0.0,
                hla: 0.0,
                vla: 0.0,
            },
            Some(crate::open_connect::protocol::ClubData {
                angle_of_attack: Some(-4.5),
                ..crate::open_connect::protocol::ClubData::from_speed(101.0)
            }),
            true,
        )
        .club_only()
        .with_provenance(ShotProvenance {
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Measured,
            ..ShotProvenance::default()
        });
        mgr.send_shot_data(late).await;
        let (kind, club_payload) = host.next_frame("lateclub").await;
        assert_eq!(kind, wire::CLUB_DATA);
        let Message::ClubData(club) = wire::decode(wire::CLUB_DATA, &club_payload).unwrap() else {
            panic!("not ClubData")
        };
        assert_eq!(club.shot_id, 1, "late club keeps the shot's id");
        assert!((club.dynamic_loft - 0.0).abs() < 1e-6);

        // An unknown type gets an Error and the session carries on.
        host.send_raw(&wire::encode(&Message::Unknown(0x7E))).await;
        let (kind, payload) = host.next_frame("errorframe").await;
        assert_eq!(kind, wire::ERROR);
        let Message::Error { code, .. } = wire::decode(wire::ERROR, &payload).unwrap() else {
            panic!("not Error")
        };
        assert_eq!(code, wire::ERR_GENERIC);
        // The link still works afterwards.
        host.send(&wire::Message::Ping).await;
        let (kind, _) = host.next_frame("heartbeat2").await;
        assert_eq!(kind, wire::HEARTBEAT);

        mgr.disconnect();
        ctx.drain_shot_store();
    }

    /// A frame the host pipelines with the HelloAck must be processed at
    /// once: the device cannot wait for the host's next message to apply it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frames_pipelined_with_the_hello_ack_are_processed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp3");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let mut mgr = manager_on(ctx.clone(), port);
        mgr.connect();
        let mut host = TestHost::accept(&listener).await;

        // The device says Hello.
        let (kind, _) = host.next_frame("hello").await;
        assert_eq!(kind, wire::HELLO);

        // The ack and the club info arrive as one segment; after that the
        // host stays silent.
        let mut bytes = wire::encode(&wire::Message::HelloAck { version: 1 });
        bytes.extend(wire::encode(&wire::Message::SetClubInfo {
            handed: wire::RIGHT_HANDED,
            club: 24, // Iron 8
        }));
        host.send_raw(&bytes).await;

        // The connection comes up and the pipelined club is applied without
        // another message from the host.
        for _ in 0..500 {
            if ctx.current_club() == "8I" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            ctx.current_club(),
            "8I",
            "the pipelined club info is applied"
        );

        mgr.disconnect();
        ctx.drain_shot_store();
    }

    /// A recorded round: SetStrictMode(1) is acknowledged and the filter
    /// goes on first; a shot without measured speed or direction does not go
    /// out; SetStrictMode(0) ends it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_recorded_round_filters_the_shots() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp2");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let (mut mgr, mut host, _) = connect_to_host(ctx.clone(), &listener).await;
        let (kind, _) = host.next_frame("a frame").await; // ReadyState
        assert_eq!(kind, wire::READY_STATE);

        // The round starts: the filter is on BEFORE the acknowledgement.
        host.send(&wire::Message::SetStrictMode(true)).await;
        let (kind, payload) = host.next_frame("a frame").await;
        assert_eq!(kind, wire::STRICT_MODE_ACK);
        assert_eq!(
            wire::decode(wire::STRICT_MODE_ACK, &payload).unwrap(),
            Message::StrictModeAck {
                accepted: true,
                reason: String::new()
            }
        );
        assert!(ctx.tournament_locked());

        // A made-up shot does not go out, and is stored as Fail.
        let made_up = OpenConnectApiMessage::new_shot(
            2,
            false,
            crate::open_connect::protocol::BallData {
                speed: 150.0,
                spin_axis: 0.0,
                total_spin: 0.0,
                back_spin: 0.0,
                side_spin: 0.0,
                hla: 0.0,
                vla: 0.0,
            },
            None,
            false,
        )
        .with_made_up();
        mgr.send_shot_data(made_up).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        // Nothing on the wire for it.
        let nothing =
            tokio::time::timeout(Duration::from_millis(300), host.stream.read(&mut [0u8; 16]))
                .await;
        assert!(nothing.is_err(), "{nothing:?}");

        // The round ends.
        host.send(&wire::Message::SetStrictMode(false)).await;
        let (kind, _) = host.next_frame("a frame").await;
        assert_eq!(kind, wire::STRICT_MODE_ACK);
        assert!(!ctx.tournament_locked());

        mgr.disconnect();
        ctx.drain_shot_store();
    }

    /// The host stays silent during the handshake: the link fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_silence_at_the_handshake_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp3");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let mut mgr = manager_on(ctx.clone(), port);
        mgr.connect();
        let mut host = TestHost::accept(&listener).await;
        let (kind, _) = host.next_frame("a frame").await;
        assert_eq!(kind, wire::HELLO);

        // No HelloAck: the session gives up after 5 s and is not connected.
        for _ in 0..1200 {
            if !mgr.is_connected() && ctx.snapshot().gspro_status != "CONNECTED" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!mgr.is_connected());
        drop(host);
        mgr.disconnect();
        ctx.drain_shot_store();
    }

    /// The host closes the link: the session ends and the search looks again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_closing_ends_the_session() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp4");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let (mut mgr, mut host, _) = connect_to_host(ctx.clone(), &listener).await;
        let (kind, _) = host.next_frame("a frame").await; // ReadyState
        assert_eq!(kind, wire::READY_STATE);

        // The host hangs up.
        drop(host);
        for _ in 0..1000 {
            if !mgr.is_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!mgr.is_connected(), "the link ended");
        mgr.disconnect();
        ctx.drain_shot_store();
    }

    /// Pureplay's written permission: relay clients hear nothing from a
    /// Pureplay session — no 201 on the arm, no state for a late joiner, no
    /// shot ack. The relay itself still listens, and the app's session flag
    /// follows the wire.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pureplay_sends_nothing_to_relay_clients() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let _guard = crate::testdirs::TempDirGuard::new("pp5");
        let dir = _guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);
        ctx.update_settings(|s| {
            s.open_connect.enable_api_relay = true;
            s.open_connect.api_relay_port = 0; // the OS picks one
        });

        let (mut mgr, mut host, _) = connect_to_host(ctx.clone(), &listener).await;
        // The backend passes settings changes on; the relay starts with them.
        mgr.on_settings_updated();
        let (kind, _) = host.next_frame("readystate").await;
        assert_eq!(kind, wire::READY_STATE);

        // The session flag follows the wire: a Pureplay session is running.
        assert!(
            ctx.snapshot().pureplay_session,
            "a Pureplay session sets the flag"
        );

        // Wait for the relay listener.
        let relay_port = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let RelayStatus::Listening(port) = ctx.snapshot().relay_status {
                    return port;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the relay starts");

        // The arm reaches nowhere: the client connected before it stays quiet.
        let mut relay = TcpStream::connect(("127.0.0.1", relay_port)).await.unwrap();
        host.send(&wire::Message::SetClubInfo {
            handed: wire::RIGHT_HANDED,
            club: 0,
        })
        .await;
        host.send(&wire::Message::SetDetect(1)).await;
        let mut buf = [0u8; 4096];
        let quiet = tokio::time::timeout(Duration::from_secs(2), relay.read(&mut buf)).await;
        assert!(quiet.is_err(), "the arm leaked to a relay client");

        // A late joiner hears nothing either: the session's state is not
        // kept for clients that register after the fact.
        let mut late = TcpStream::connect(("127.0.0.1", relay_port)).await.unwrap();
        host.send(&wire::Message::SetDetect(0)).await;
        host.send(&wire::Message::SetDetect(1)).await;
        let quiet_late = tokio::time::timeout(Duration::from_secs(2), late.read(&mut buf)).await;
        assert!(
            quiet_late.is_err(),
            "the state leaked to a late-joining relay client"
        );

        // The flag ends with the session.
        mgr.disconnect();
        assert!(
            !ctx.snapshot().pureplay_session,
            "the flag ends with the session"
        );
        ctx.drain_shot_store();
    }

    /// Poll until the markerless flag reaches `want`.
    async fn wait_markerless(ctx: &crate::state::SharedContext, want: bool) {
        for _ in 0..500 {
            if ctx.pureplay_markerless() == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the markerless flag never reached {want}");
    }

    /// The host announced a markerless ball: every spin value that exists
    /// is now an estimate — the EstimatedMask carries all four — and a
    /// recorded round leaves spin out entirely.
    #[test]
    fn markerless_spin_is_estimated_and_dropped_in_a_strict_round() {
        // The RPT-ball shape the drivers produce: total and axis measured,
        // back and side derived.
        let msg = with_markerless_spin(&shot(ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Measured,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            spin_axis: Provenance::Measured,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Measured,
            club_path: Provenance::Measured,
            face_angle: Provenance::Estimated,
            loft: Provenance::Estimated,
            made_up: false,
        }));
        let p = &msg.provenance;
        assert_eq!(p.total_spin, Provenance::Estimated);
        assert_eq!(p.spin_axis, Provenance::Estimated);
        assert_eq!(p.back_spin, Provenance::Estimated);
        assert_eq!(p.side_spin, Provenance::Estimated);
        // The rest of the shot is untouched.
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.vla, Provenance::Measured);
        assert_eq!(p.hla, Provenance::Measured);

        let spin_bits = wire::BALL_TOTAL_SPIN
            | wire::BALL_BACK_SPIN
            | wire::BALL_SIDE_SPIN
            | wire::BALL_SPIN_AXIS;
        // A normal round: every spin value goes out, the EstimatedMask
        // carries all four.
        let (valid, estimated) = masks(&msg, false);
        assert_eq!(valid & spin_bits, spin_bits);
        assert_eq!(estimated, Some(spin_bits));
        // A recorded round: spin is left out entirely.
        let (valid, estimated) = masks(&msg, true);
        assert_eq!(valid & spin_bits, 0);
        assert_eq!(estimated, None);
        assert_ne!(valid & wire::BALL_SPEED, 0);
        assert_ne!(valid & wire::BALL_HLA, 0);
    }

    /// Caution never invents a value: spin the unit did not produce stays
    /// Missing under a markerless announcement.
    #[test]
    fn markerless_keeps_missing_spin_missing() {
        let msg = with_markerless_spin(&shot(ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Missing,
            back_spin: Provenance::Missing,
            side_spin: Provenance::Missing,
            spin_axis: Provenance::Missing,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Missing,
            club_path: Provenance::Missing,
            face_angle: Provenance::Missing,
            loft: Provenance::Missing,
            made_up: false,
        }));
        let p = &msg.provenance;
        assert_eq!(p.total_spin, Provenance::Missing);
        assert_eq!(p.spin_axis, Provenance::Missing);
        assert_eq!(p.back_spin, Provenance::Missing);
        assert_eq!(p.side_spin, Provenance::Missing);
        // The measured speeds and angles are untouched.
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.hla, Provenance::Measured);
    }

    /// Marker — or no announcement at all: our own rules. An RPT-ball shot
    /// keeps its measured spin; the derived back and side carry the
    /// EstimatedMask as they always did, and a recorded round keeps the
    /// measured total + axis pair.
    #[test]
    fn a_marker_ball_changes_nothing() {
        let msg = shot(ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Measured,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            spin_axis: Provenance::Measured,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Measured,
            club_path: Provenance::Measured,
            face_angle: Provenance::Estimated,
            loft: Provenance::Estimated,
            made_up: false,
        });
        let (_valid, estimated) = masks(&msg, false);
        assert_eq!(estimated, Some(wire::BALL_BACK_SPIN | wire::BALL_SIDE_SPIN));
        let (valid, _estimated) = masks(&msg, true);
        assert_ne!(valid & wire::BALL_TOTAL_SPIN, 0);
        assert_ne!(valid & wire::BALL_SPIN_AXIS, 0);
        assert_eq!(valid & (wire::BALL_BACK_SPIN | wire::BALL_SIDE_SPIN), 0);
    }

    /// The host's ball announcement only adds caution: Markerless turns
    /// the flag on and one line says so — once per change; Marker leaves
    /// our own rules alone; the flag resets with the link.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_ball_type_only_adds_caution() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let guard = crate::testdirs::TempDirGuard::new("pp-balltype");
        let dir = guard.path().to_path_buf();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), cmd_tx);

        let (mut mgr, mut host, _hello) = connect_to_host(ctx.clone(), &listener).await;

        // Markerless: the flag goes on and one line says so.
        host.send(&wire::Message::SetBallType(1)).await;
        wait_markerless(&ctx, true).await;
        let log_path = dir.join("appLog.log");
        let line = "Pureplay says a markerless ball is in play";
        let logged = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = std::fs::read_to_string(&log_path).unwrap_or_default();
                if text.contains(line) {
                    break text;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the INFO line is logged");
        assert_eq!(logged.matches(line).count(), 1);

        // A repeat of the same announcement adds nothing.
        host.send(&wire::Message::SetBallType(1)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert_eq!(text.matches(line).count(), 1);

        // Marker: our own rules again, and no line for it.
        host.send(&wire::Message::SetBallType(0)).await;
        wait_markerless(&ctx, false).await;

        // The link ends: the flag is gone with it.
        mgr.disconnect();
        wait_markerless(&ctx, false).await;
        drop(host);
        ctx.drain_shot_store();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
