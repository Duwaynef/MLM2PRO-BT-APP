use crate::launch_monitor::mlm::fw6::settings::tracking_mode;
use crate::launch_monitor::mlm2pro::native_format::{
    native_scramble_rhost_data, native_unscramble_rhost_data,
};
use crate::launch_monitor::mlm2pro::settings::BallType;
use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use crate::logger::LogLevel;
use crate::measurement::{
    calculate_back_spin, calculate_side_spin, round1, some_if_measured, M_TO_YD,
};
pub use crate::measurement::{map_gspro_club_to_mlm, map_gspro_handed_to_mlm, MS_TO_MPH};
use crate::open_connect::{BallData, ClubData, LmShotExtras, OpenConnectApiMessage};
use crate::state::{BackendCommand, SharedContext};
use anyhow::{anyhow, Result};
use chrono::{Datelike, Local, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

pub const RHOST_UDP_PORT: u16 = 6023;
pub const RHOST_TCP_PORT: u16 = 6024;

const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;
const FRAME_HEADER_LEN: usize = 16;
const PARSER_COMPACT_THRESHOLD: usize = 64 * 1024;
/// Binary frames can be many MB; cap how much of each is hex-dumped to the log.
const MAX_BINARY_DUMP_BYTES: usize = 4096;

// RHost Command IDs
pub const CMD_ARM_DEVICE: i32 = 2003;
pub const CMD_DISARM_DEVICE: i32 = 2004;
pub const CMD_MLM_SESSION_INFO: i32 = 4003;
pub const CMD_MLM_CLUB_INFO: i32 = 4004;
pub const CMD_CONFIRM_CLIENT_CONNECTION: i32 = 5000;
pub const CMD_KEEP_ALIVE: i32 = 5004;
pub const CMD_SET_SYSTEM_TIME: i32 = 6000;

// RHost Event IDs
pub const EVT_DEVICE_CONNECTED: i32 = 2000;
pub const EVT_DEVICE_DISCONNECTED: i32 = 2001;
pub const EVT_DEVICE_PARAMS: i32 = 2006;
pub const EVT_DEVICE_ARMED: i32 = 2007;
pub const EVT_DEVICE_DISARMED: i32 = 2008;
pub const EVT_MLM_RIFF_READY: i32 = 9002;
pub const EVT_MLM_PROCESS_ALGO_BEGIN: i32 = 9004;
pub const EVT_MLM_PROCESS_ALGO_END: i32 = 9005;
pub const EVT_MLM_FILE_READY: i32 = 9012;
pub const EVT_MLM_SLEEP_MODE_TIMEOUT: i32 = 9025;
pub const EVT_MLM_POWEROFF_MODE: i32 = 9026;
pub const EVT_MLM_VIDEO_RECORD_END: i32 = 9028;
pub const EVT_MLM_CLUB_DATA_ALGO_END: i32 = 9036;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RHostFrame {
    Json(String),
    Binary(Vec<u8>),
}

pub fn encode_json_frame(json: &str) -> Vec<u8> {
    let header = format!("RAPGJSON{:08X}", json.len());
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + json.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(json.as_bytes());
    out
}

#[cfg(test)]
pub fn encode_binary_frame(payload: &[u8]) -> Vec<u8> {
    let header = format!("RAPGCHAR{:08X}", payload.len());
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Debug, Default)]
pub struct RHostFrameParser {
    buf: Vec<u8>,
    head: usize,
}

impl RHostFrameParser {
    #[inline]
    fn unread(&self) -> &[u8] {
        &self.buf[self.head..]
    }

    #[inline]
    fn advance(&mut self, n: usize) {
        self.head += n;
        debug_assert!(self.head <= self.buf.len());
    }

    fn compact_if_needed(&mut self) {
        if self.head == self.buf.len() {
            self.buf.clear();
            self.head = 0;
            if self.buf.capacity() > PARSER_COMPACT_THRESHOLD {
                self.buf.shrink_to(PARSER_COMPACT_THRESHOLD);
            }
        } else if self.head > PARSER_COMPACT_THRESHOLD {
            let remaining = self.buf.len() - self.head;
            self.buf.copy_within(self.head.., 0);
            self.buf.truncate(remaining);
            self.head = 0;
        }
    }

    pub fn push(&mut self, data: &[u8]) -> Vec<RHostFrame> {
        self.buf.extend_from_slice(data);
        let mut frames = Vec::new();

        loop {
            let unread = self.unread();
            if unread.len() < FRAME_HEADER_LEN {
                if let Some(pos) = find_rapg_marker(unread) {
                    if pos > 0 {
                        self.advance(pos);
                    }
                } else if unread.len() > 3 {
                    let drop_len = unread.len() - 3;
                    self.advance(drop_len);
                }
                break;
            }

            let prefix = &unread[..8];
            let is_json = prefix == b"RAPGJSON";
            let is_char = prefix == b"RAPGCHAR";

            if !is_json && !is_char {
                if let Some(pos) = find_rapg_marker(&unread[1..]) {
                    self.advance(pos + 1);
                } else {
                    let drop_len = unread.len().saturating_sub(3);
                    self.advance(drop_len);
                    break;
                }
                continue;
            }

            let len_str = match std::str::from_utf8(&unread[8..16]) {
                Ok(s) => s,
                Err(_) => {
                    self.advance(4);
                    continue;
                }
            };
            let payload_len = match usize::from_str_radix(len_str, 16) {
                Ok(n) if n <= MAX_FRAME_LEN => n,
                _ => {
                    self.advance(4);
                    continue;
                }
            };

            let total_len = FRAME_HEADER_LEN + payload_len;
            if unread.len() < total_len {
                break;
            }

            let payload = unread[FRAME_HEADER_LEN..total_len].to_vec();
            self.advance(total_len);

            if is_json {
                frames.push(RHostFrame::Json(
                    String::from_utf8_lossy(&payload).into_owned(),
                ));
            } else {
                frames.push(RHostFrame::Binary(payload));
            }
        }

        self.compact_if_needed();
        frames
    }
}

fn find_rapg_marker(slice: &[u8]) -> Option<usize> {
    slice.windows(4).position(|w| w == b"RAPG")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RHostCommandEnvelope {
    pub command_name: String,
    #[serde(rename = "CommandID")]
    pub command_id: i32,
    pub command_number: u32,
    pub data: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RHostEventEnvelope {
    #[serde(rename = "EventName", alias = "eventName", default)]
    pub event_name: String,
    #[serde(rename = "EventID", alias = "eventID", alias = "eventId", default)]
    pub event_id: i32,
    #[serde(rename = "Data", alias = "data", default)]
    pub data: Value,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ShotSummary {
    #[serde(rename = "ClubSpeed", alias = "clubSpeed")]
    pub club_speed: f64,
    #[serde(rename = "BallSpeed", alias = "ballSpeed")]
    pub ball_speed: f64,
    #[serde(rename = "SmashFactor", alias = "smashFactor")]
    pub smash_factor: f64,
    #[serde(rename = "LaunchDirection", alias = "launchDirection")]
    pub launch_direction: f64,
    #[serde(rename = "LaunchAngle", alias = "launchAngle")]
    pub launch_angle: f64,
    #[serde(rename = "SpinRate", alias = "spinRate")]
    pub spin_rate: f64,
    #[serde(rename = "SpinAxis", alias = "spinAxis")]
    pub spin_axis: f64,
    #[serde(rename = "BackSpin", alias = "backSpin")]
    pub back_spin: f64,
    #[serde(rename = "SideSpin", alias = "sideSpin")]
    pub side_spin: f64,
    #[serde(rename = "Carry", alias = "carry")]
    pub carry: f64,
    #[serde(rename = "CarryTotal", alias = "carryTotal")]
    pub carry_total: f64,
    #[serde(rename = "SideCarry", alias = "sideCarry")]
    pub side_carry: f64,
    #[serde(rename = "Apex", alias = "apex")]
    pub apex: f64,
    /// The unit's API spells it "DecentAngle" (as in `ShotParameters`).
    #[serde(rename = "DecentAngle", alias = "decentAngle")]
    pub decent_angle: f64,
    #[serde(rename = "Club", alias = "club")]
    pub club: String,
    #[serde(rename = "ShotType", alias = "shotType")]
    pub shot_type: Option<i32>,
    #[serde(rename = "CreatedAt", alias = "createdAt")]
    pub created_at: String,
    #[serde(rename = "EstimationType", alias = "estimationType")]
    pub estimation_type: Option<i32>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ClubDataSummary {
    #[serde(rename = "AttackAngle", alias = "attackAngle")]
    pub attack_angle: f64,
    #[serde(rename = "ClubPath", alias = "clubPath")]
    pub club_path: f64,
    #[serde(rename = "ClubSpeed", alias = "clubSpeed")]
    pub club_speed: f64,
    #[serde(rename = "CreatedAt", alias = "createdAt")]
    pub created_at: String,
}

fn parse_shot_summary(val: &Value) -> Result<ShotSummary> {
    let target = val.get("ShotSummary").unwrap_or(val);
    Ok(serde_json::from_value(target.clone())?)
}

fn parse_club_data_summary(val: &Value) -> Result<ClubDataSummary> {
    let target = val.get("ClubDataSummary").unwrap_or(val);
    Ok(serde_json::from_value(target.clone())?)
}

pub(crate) fn parse_arm_flag(v: &serde_json::Value) -> Option<bool> {
    v.as_bool().or_else(|| v.as_i64().map(|n| n != 0))
}

pub fn build_open_connect_shot(
    shot_number: i32,
    pretend_sgo: bool,
    shot: &ShotSummary,
    club: Option<&ClubDataSummary>,
    ball: crate::launch_monitor::mlm2pro::settings::BallType,
    club_source: super::rdc_zmq::shots::ClubSource,
) -> OpenConnectApiMessage {
    use super::rdc_zmq::shots::ClubSource;
    let ball_speed_mph = round1(shot.ball_speed * MS_TO_MPH);
    let club_speed_ms = club
        .filter(|c| c.club_speed > 0.0)
        .map(|c| c.club_speed)
        .unwrap_or(shot.club_speed);
    let club_speed_mph = round1(club_speed_ms * MS_TO_MPH);

    let unit_sent_spin = shot.back_spin != 0.0 || shot.side_spin != 0.0;
    let (back_spin, side_spin) = if unit_sent_spin {
        (shot.back_spin.round(), shot.side_spin.round())
    } else {
        (
            calculate_back_spin(shot.spin_rate, shot.spin_axis),
            calculate_side_spin(shot.spin_rate, shot.spin_axis),
        )
    };

    // Provenance, as for the RDC path: ball speed, launch angle and
    // direction are measured; spin is measured only with the RPT ball, a
    // zero total spin is missing, and back and side spin computed here are
    // derived. This path carries no `ClubDataEstType`, so the club values
    // keep what the makers' pages say they are; a held `recent_club` from
    // before may belong to another club and is an estimate.
    use crate::open_connect::Provenance;
    let mut provenance = crate::open_connect::ShotProvenance {
        ball_speed: Provenance::Measured,
        vla: Provenance::Measured,
        hla: Provenance::Measured,
        club_speed: if club_speed_ms.is_finite() && club_speed_ms > 0.0 {
            Provenance::Measured
        } else {
            Provenance::Missing
        },
        // The club summary carries plain numbers: 0.0 means no value.
        attack_angle: match club.map(|c| c.attack_angle) {
            Some(angle) if angle != 0.0 && club_source != ClubSource::Held => Provenance::Measured,
            Some(angle) if angle != 0.0 => Provenance::Estimated,
            _ => Provenance::Missing,
        },
        club_path: match club.map(|c| c.club_path) {
            Some(path) if path != 0.0 && club_source != ClubSource::Held => Provenance::Measured,
            Some(path) if path != 0.0 => Provenance::Estimated,
            _ => Provenance::Missing,
        },
        face_angle: Provenance::Missing,
        loft: Provenance::Missing,
        ..crate::open_connect::ShotProvenance::default()
    };
    let spin = if ball.is_rpt() {
        Provenance::Measured
    } else {
        Provenance::Estimated
    };
    if shot.spin_rate == 0.0 && shot.back_spin == 0.0 && shot.side_spin == 0.0 {
        provenance.total_spin = Provenance::Missing;
        provenance.back_spin = Provenance::Missing;
        provenance.side_spin = Provenance::Missing;
        provenance.spin_axis = Provenance::Missing;
    } else {
        provenance.total_spin = if shot.spin_rate.is_finite() {
            spin
        } else {
            Provenance::Missing
        };
        provenance.spin_axis = if shot.spin_axis.is_finite() {
            spin
        } else {
            Provenance::Missing
        };
        if unit_sent_spin {
            provenance.back_spin = spin;
            provenance.side_spin = spin;
        } else {
            provenance.back_spin = Provenance::Derived;
            provenance.side_spin = Provenance::Derived;
        }
    }

    // The unit's own distances and descent angle: metres in the payload,
    // yards here — the metric source is unconfirmed on hardware
    // (`measurement::M_TO_YD`). A 0 is absent, never 0.0. These never go to
    // the simulator; the app stores and shows them as the LM's own.
    let lm_extras = LmShotExtras {
        carry: some_if_measured(shot.carry).map(|m| round1(m * M_TO_YD)),
        total: some_if_measured(shot.carry_total).map(|m| round1(m * M_TO_YD)),
        side_carry: some_if_measured(shot.side_carry).map(|m| round1(m * M_TO_YD)),
        apex: some_if_measured(shot.apex).map(|m| round1(m * M_TO_YD)),
        descent_angle: some_if_measured(shot.decent_angle).map(round1),
        // This path's shots carry no flight trace: no measured path.
        flight_path: None,
    };

    OpenConnectApiMessage::new_shot(
        shot_number,
        pretend_sgo,
        BallData {
            speed: ball_speed_mph,
            spin_axis: round1(shot.spin_axis),
            total_spin: shot.spin_rate.round(),
            back_spin,
            side_spin,
            hla: round1(shot.launch_direction),
            vla: round1(shot.launch_angle),
        },
        Some(ClubData {
            angle_of_attack: club.map(|c| round1(c.attack_angle)),
            path: club.map(|c| round1(c.club_path)),
            ..ClubData::from_speed(club_speed_mph)
        }),
        true,
    )
    .with_provenance(provenance)
    .with_lm_extras(lm_extras)
}

#[derive(Default)]
struct PendingShotState {
    /// Stashed shot: token, payload and the instant its summary arrived (the
    /// "sent N ms after the shot" log measures from it).
    pending_shot: Option<(u64, ShotSummary, Instant)>,
    next_token: u64,
    recent_club: Option<(Instant, ClubDataSummary)>,
    /// The shot that went out at once (no club wait): its number and when.
    /// Club data arriving within [`CLUB_DATA_WINDOW`] belongs to it and
    /// updates the stored shot without reaching the simulator again.
    last_sent: Option<(i32, Instant)>,
}

/// How long club data may still belong to a shot that went out at once: the
/// unit reports its club data a couple of seconds after the shot, and the
/// RDC path uses the same window (`CLUB_MERGE_WAIT`).
const CLUB_DATA_WINDOW: Duration = Duration::from_millis(3500);

struct ActiveSession {
    cancel_tx: watch::Sender<bool>,
    handles: [AbortHandle; 3],
}

#[derive(Clone)]
pub struct RHostClient {
    ctx: SharedContext,
    connect_lock: Arc<AsyncMutex<()>>,
    active_session: Arc<Mutex<Option<ActiveSession>>>,
    writer_tx: Arc<Mutex<Option<UnboundedSender<Vec<u8>>>>>,
    connected: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
    session_seed: Arc<Mutex<[u8; 32]>>,
    cmd_seq: Arc<AtomicU32>,
    session_id: Arc<AtomicU64>,
    last_rx_elapsed_ms: Arc<AtomicU64>,
    pending_shot: Arc<Mutex<PendingShotState>>,
}

impl RHostClient {
    pub fn new(ctx: SharedContext) -> Self {
        Self {
            ctx,
            connect_lock: Arc::new(AsyncMutex::new(())),
            active_session: Arc::new(Mutex::new(None)),
            writer_tx: Arc::new(Mutex::new(None)),
            connected: Arc::new(AtomicBool::new(false)),
            armed: Arc::new(AtomicBool::new(false)),
            session_seed: Arc::new(Mutex::new([0u8; 32])),
            cmd_seq: Arc::new(AtomicU32::new(1)),
            session_id: Arc::new(AtomicU64::new(0)),
            last_rx_elapsed_ms: Arc::new(AtomicU64::new(0)),
            pending_shot: Arc::new(Mutex::new(PendingShotState::default())),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub async fn connect(&self, ip: String, session_seed: [u8; 32]) -> Result<()> {
        let _connect_guard = self.connect_lock.lock().await;
        self.disconnect();
        if let Ok(mut guard) = self.session_seed.lock() {
            *guard = session_seed;
        }
        let sid = self.session_id.fetch_add(1, Ordering::SeqCst) + 1;

        self.ctx
            .logger
            .debug(format!("RHost: Confirming UDP 6023 on {ip}..."));
        self.ctx.set_lm_status("CONNECTING OVER WI-FI...");
        self.send_udp_confirm(&ip, &session_seed).await;

        if self.session_id.load(Ordering::SeqCst) != sid {
            return Err(anyhow!("RHost connect cancelled"));
        }

        let addr = format!("{ip}:{RHOST_TCP_PORT}");
        let stream = timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| anyhow!("TCP {addr} connection timed out"))?
            .map_err(|e| anyhow!("TCP {addr} connect failed: {e}"))?;
        let _ = stream.set_nodelay(true);

        if self.session_id.load(Ordering::SeqCst) != sid {
            return Err(anyhow!("RHost connect cancelled"));
        }

        let session_start = Instant::now();
        self.last_rx_elapsed_ms.store(0, Ordering::SeqCst);
        self.connected.store(true, Ordering::SeqCst);
        self.ctx.set_native_rhost_connected(true);
        self.ctx.set_native_wifi_ip(&ip);
        self.ctx.set_lm_status("CONNECTED");
        self.ctx
            .logger
            .info(format!("RHost: TCP {RHOST_TCP_PORT} connected to {ip}"));

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (mut reader, mut writer) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        if let Ok(mut guard) = self.writer_tx.lock() {
            *guard = Some(tx);
        }

        // Writer task
        let client_w = self.clone();
        let mut cancel_w = cancel_rx.clone();
        let writer_handle = tokio::spawn(async move {
            let mut write_failed = false;
            loop {
                if *cancel_w.borrow() {
                    break;
                }
                let bytes = tokio::select! {
                    biased;
                    _ = cancel_w.changed() => {
                        if *cancel_w.borrow() {
                            break;
                        }
                        continue;
                    }
                    maybe_bytes = rx.recv() => match maybe_bytes {
                        Some(b) => b,
                        None => break,
                    }
                };
                tokio::select! {
                    biased;
                    _ = cancel_w.changed() => {
                        if *cancel_w.borrow() {
                            break;
                        }
                    }
                    res = writer.write_all(&bytes) => {
                        if let Err(e) = res {
                            client_w
                                .ctx
                                .logger
                                .error(format!("RHost: TCP write error: {e}"));
                            write_failed = true;
                            break;
                        }
                    }
                }
            }
            let _ = writer.shutdown().await;
            if write_failed {
                client_w.teardown_session(sid);
            }
        });

        // KeepAlive (2.0s) + monotonic RX watchdog (6.0s)
        let client_ka = self.clone();
        let mut cancel_ka = cancel_rx.clone();
        let ka_handle = tokio::spawn(async move {
            loop {
                if *cancel_ka.borrow()
                    || !client_ka.connected.load(Ordering::SeqCst)
                    || client_ka.session_id.load(Ordering::SeqCst) != sid
                {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = cancel_ka.changed() => {
                        if *cancel_ka.borrow() {
                            break;
                        }
                        continue;
                    }
                    _ = sleep(Duration::from_secs(2)) => {}
                }
                if *cancel_ka.borrow()
                    || !client_ka.connected.load(Ordering::SeqCst)
                    || client_ka.session_id.load(Ordering::SeqCst) != sid
                {
                    break;
                }
                if !client_ka.send_command(CMD_KEEP_ALIVE, "KeepAlive", None) {
                    client_ka
                        .ctx
                        .logger
                        .error("RHost: KeepAlive send failed; closing session");
                    client_ka.teardown_session(sid);
                    break;
                }
                let elapsed_ms = session_start.elapsed().as_millis().min(u64::MAX as u128) as u64;
                let last_rx = client_ka.last_rx_elapsed_ms.load(Ordering::SeqCst);
                if elapsed_ms > 6000 && elapsed_ms.saturating_sub(last_rx) > 6000 {
                    client_ka
                        .ctx
                        .logger
                        .warn("RHost: Watchdog timeout (>6s without packet); disconnecting");
                    client_ka.teardown_session(sid);
                    break;
                }
            }
        });

        // Reader task
        let client_r = self.clone();
        let mut cancel_r = cancel_rx;
        let reader_handle = tokio::spawn(async move {
            let mut parser = RHostFrameParser::default();
            let mut buf = vec![0u8; 8192];
            loop {
                if *cancel_r.borrow() || client_r.session_id.load(Ordering::SeqCst) != sid {
                    break;
                }
                let read_res = tokio::select! {
                    biased;
                    _ = cancel_r.changed() => {
                        if *cancel_r.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = reader.read(&mut buf) => res,
                };
                match read_res {
                    Ok(0) => {
                        client_r
                            .ctx
                            .logger
                            .info("RHost: Server closed TCP connection");
                        break;
                    }
                    Ok(n) => {
                        let elapsed_ms =
                            session_start.elapsed().as_millis().min(u64::MAX as u128) as u64;
                        client_r
                            .last_rx_elapsed_ms
                            .store(elapsed_ms, Ordering::SeqCst);
                        for frame in parser.push(&buf[..n]) {
                            client_r.handle_frame(frame, sid);
                            if *cancel_r.borrow()
                                || client_r.session_id.load(Ordering::SeqCst) != sid
                            {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        if client_r.session_id.load(Ordering::SeqCst) == sid
                            && client_r.connected.load(Ordering::SeqCst)
                        {
                            client_r
                                .ctx
                                .logger
                                .error(format!("RHost: TCP read error: {e}"));
                        }
                        break;
                    }
                }
            }

            client_r.teardown_session(sid);
        });

        let handles = [
            writer_handle.abort_handle(),
            ka_handle.abort_handle(),
            reader_handle.abort_handle(),
        ];
        let cancelled = {
            let mut guard = self
                .active_session
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if self.session_id.load(Ordering::SeqCst) != sid {
                let _ = cancel_tx.send(true);
                for handle in handles {
                    handle.abort();
                }
                true
            } else {
                *guard = Some(ActiveSession { cancel_tx, handles });
                false
            }
        };
        if cancelled {
            self.cleanup_after_drop();
            return Err(anyhow!("RHost session cancelled during connect"));
        }

        self.send_initial_handshake();
        Ok(())
    }

    async fn send_udp_confirm(&self, ip: &str, session_seed: &[u8; 32]) {
        let sock = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(e) => {
                self.ctx
                    .logger
                    .warn(format!("RHost: UDP bind failed (continuing to TCP): {e}"));
                return;
            }
        };

        let seq = self.cmd_seq.fetch_add(1, Ordering::SeqCst);
        let data = match native_scramble_rhost_data("{}", session_seed) {
            Ok(v) => v,
            Err(_) => json!({}),
        };
        let env = RHostCommandEnvelope {
            command_name: "ConfirmClientConnection".to_string(),
            command_id: CMD_CONFIRM_CLIENT_CONNECTION,
            command_number: seq,
            data,
        };
        if let Ok(json_str) = serde_json::to_string(&env) {
            let framed = encode_json_frame(&json_str);
            let target = format!("{ip}:{RHOST_UDP_PORT}");
            if let Err(e) = sock.send_to(&framed, &target).await {
                self.ctx
                    .logger
                    .warn(format!("RHost: UDP confirm send warning: {e}"));
                return;
            }
            let mut rx_buf = [0u8; 2048];
            match timeout(Duration::from_millis(1500), sock.recv_from(&mut rx_buf)).await {
                Ok(Ok((n, _peer))) => {
                    self.ctx
                        .logger
                        .debug(format!("RHost: UDP 6023 confirmation received ({n} bytes)"));
                }
                Ok(Err(e)) => {
                    self.ctx
                        .logger
                        .warn(format!("RHost: UDP recv warning (continuing to TCP): {e}"));
                }
                Err(_) => {
                    self.ctx
                        .logger
                        .warn("RHost: No UDP 6023 reply within 1.5s; trying TCP 6024 directly");
                }
            }
        }
    }

    fn send_initial_handshake(&self) {
        let now = Local::now();
        let time_payload = json!({
            "year": now.year(),
            "month": now.month(),
            "day": now.day(),
            "hour": now.hour(),
            "minute": now.minute(),
            "second": now.second(),
        });
        self.send_command(CMD_SET_SYSTEM_TIME, "SetSystemTime", Some(&time_payload));

        let settings = self.ctx.get_settings();
        let handed = self.ctx.current_handed();
        self.send_session_info(settings.monitors.mlm2pro.native_wifi.algo_mode, &handed);

        let club = self.ctx.current_club();
        self.send_club_info(&club);
        // Like the .NET app and the FW 4.x RDC path, the session connects
        // DISARMED: only an explicit user ARM or a simulator `201` arms it.
    }

    pub fn disconnect(&self) {
        self.session_id.fetch_add(1, Ordering::SeqCst);
        self.teardown_active_session();
    }

    fn teardown_session(&self, sid: u64) {
        if self
            .session_id
            .compare_exchange(sid, sid.wrapping_add(1), Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.teardown_active_session();
        }
    }

    fn teardown_active_session(&self) {
        if let Ok(mut guard) = self.active_session.lock() {
            if let Some(session) = guard.take() {
                let _ = session.cancel_tx.send(true);
                for handle in session.handles {
                    handle.abort();
                }
            }
        }
        self.cleanup_after_drop();
    }

    fn cleanup_after_drop(&self) {
        let was_connected = self.connected.swap(false, Ordering::SeqCst);
        self.armed.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.writer_tx.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.pending_shot.lock() {
            guard.pending_shot = None;
            guard.recent_club = None;
            guard.last_sent = None;
            guard.next_token = guard.next_token.wrapping_add(1);
        }
        self.ctx.set_native_rhost_connected(false);
        if was_connected {
            self.ctx.set_lm_status("DISCONNECTED");
        }
    }

    pub fn arm(&self) {
        if self.send_command(CMD_ARM_DEVICE, "ArmDevice", None) {
            self.armed.store(true, Ordering::SeqCst);
        } else {
            self.ctx
                .logger
                .warn("RHost: Cannot ARM — RHost session not connected");
        }
    }

    pub fn disarm(&self) {
        if self.send_command(CMD_DISARM_DEVICE, "DisarmDevice", None) {
            self.armed.store(false, Ordering::SeqCst);
        } else {
            self.ctx
                .logger
                .warn("RHost: Cannot DISARM — RHost session not connected");
        }
    }

    pub fn send_club_info(&self, gspro_club: &str) {
        if !self.is_connected() {
            return;
        }
        let club = map_gspro_club_to_mlm(gspro_club);
        let payload = json!({ "Club": club });
        self.send_command(CMD_MLM_CLUB_INFO, "MLMClubInfo", Some(&payload));
    }

    pub fn send_session_info(&self, algo_mode: i32, gspro_handed: &str) {
        if !self.is_connected() {
            return;
        }
        let ball = self.ctx.get_settings().monitors.mlm2pro.ball_type;
        let payload = session_info_payload(algo_mode, ball, gspro_handed);
        self.send_command(CMD_MLM_SESSION_INFO, "MLMSessionInfo", Some(&payload));
    }

    pub fn send_command(
        &self,
        command_id: i32,
        command_name: &str,
        plaintext_data: Option<&Value>,
    ) -> bool {
        let tx = match self.writer_tx.lock().ok().and_then(|g| g.clone()) {
            Some(tx) => tx,
            None => return false,
        };
        let key = match self.session_seed.lock() {
            Ok(g) => *g,
            Err(_) => return false,
        };
        let seq = self.cmd_seq.fetch_add(1, Ordering::SeqCst);

        let data = match plaintext_data {
            Some(val) => match native_scramble_rhost_data(&val.to_string(), &key) {
                Ok(enc) => enc,
                Err(e) => {
                    self.ctx
                        .logger
                        .error(format!("RHost: Scramble error for {command_name}: {e}"));
                    return false;
                }
            },
            None => json!({}),
        };

        let envelope = RHostCommandEnvelope {
            command_name: command_name.to_string(),
            command_id,
            command_number: seq,
            data,
        };
        let json_str = match serde_json::to_string(&envelope) {
            Ok(s) => s,
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("RHost: Serialize error for {command_name}: {e}"));
                return false;
            }
        };

        let summary = format!("RHost TX [{command_id}] {command_name} (#{seq})");
        if command_id == CMD_KEEP_ALIVE {
            self.ctx.logger.trace(summary);
        } else {
            self.ctx.logger.debug(summary);
        }
        tx.send(encode_json_frame(&json_str)).is_ok()
    }

    fn handle_frame(&self, frame: RHostFrame, sid: u64) {
        match frame {
            RHostFrame::Json(raw) => self.handle_json_event(&raw, sid),
            RHostFrame::Binary(bytes) => {
                // Skip hex formatting entirely unless trace logging is enabled.
                if self.ctx.logger.level() >= LogLevel::Trace {
                    self.ctx.logger.trace(format_binary_frame(&bytes));
                }
            }
        }
    }

    fn handle_json_event(&self, raw: &str, sid: u64) {
        let env: RHostEventEnvelope = match serde_json::from_str(raw) {
            Ok(e) => e,
            Err(e) => {
                self.ctx
                    .logger
                    .error(format!("RHost: Failed to parse event envelope: {e}"));
                return;
            }
        };

        let key = match self.session_seed.lock() {
            Ok(g) => *g,
            Err(_) => return,
        };
        let unscrambled_text = match native_unscramble_rhost_data(&env.data, &key) {
            Ok(opt) => opt,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "RHost: Unscramble error on event {} ({}): {e}",
                    env.event_id, env.event_name
                ));
                None
            }
        };

        let summary = format!("RHost RX [{}] {}", env.event_id, env.event_name);
        if env.event_id == EVT_DEVICE_PARAMS {
            self.ctx.logger.trace(summary);
        } else {
            self.ctx.logger.debug(summary);
        }

        let inner_json: Value = unscrambled_text
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);

        match env.event_id {
            EVT_DEVICE_CONNECTED => {
                self.ctx.set_lm_status("CONNECTED");
            }
            EVT_DEVICE_DISCONNECTED => {
                self.teardown_session(sid);
            }
            EVT_DEVICE_PARAMS => {
                if let Some(batt) = inner_json.get("battery").and_then(|v| v.as_u64()) {
                    self.ctx.set_lm_battery((batt.min(100)) as u8);
                }
                if let Some(fw) = inner_json.get("FWVersion").and_then(|v| v.as_str()) {
                    if !fw.is_empty() {
                        self.ctx.set_native_fw_version(fw);
                    }
                }
                if let Some(arm_val) = inner_json
                    .get("connections")
                    .and_then(|c| c.get("arm"))
                    .and_then(parse_arm_flag)
                {
                    self.armed.store(arm_val, Ordering::SeqCst);
                }
            }
            EVT_DEVICE_ARMED => {
                self.armed.store(true, Ordering::SeqCst);
                self.ctx.set_lm_status("CONNECTED, READY");
            }
            EVT_DEVICE_DISARMED => {
                self.armed.store(false, Ordering::SeqCst);
                self.ctx.set_lm_status("CONNECTED, DISARMED");
            }
            EVT_MLM_PROCESS_ALGO_BEGIN => {
                self.ctx.set_lm_status("CONNECTED, PROCESSING SHOT");
            }
            EVT_MLM_PROCESS_ALGO_END => match parse_shot_summary(&inner_json) {
                Ok(shot) => self.on_shot_summary(shot),
                Err(e) => self
                    .ctx
                    .logger
                    .error(format!("RHost: Failed to parse ShotSummary: {e}")),
            },
            EVT_MLM_CLUB_DATA_ALGO_END => match parse_club_data_summary(&inner_json) {
                Ok(club) => self.on_club_data_summary(club),
                Err(e) => self
                    .ctx
                    .logger
                    .error(format!("RHost: Failed to parse ClubDataSummary: {e}")),
            },
            EVT_MLM_FILE_READY | EVT_MLM_VIDEO_RECORD_END | EVT_MLM_RIFF_READY => {
                if let Some(text) = unscrambled_text {
                    self.ctx
                        .logger
                        .debug(format!("RHost media event [{}]: {text}", env.event_id));
                }
            }
            EVT_MLM_SLEEP_MODE_TIMEOUT => {
                self.ctx.set_lm_status("DEVICE SLEEPING");
            }
            EVT_MLM_POWEROFF_MODE => {
                self.teardown_session(sid);
                self.ctx.set_lm_status("DEVICE POWERED OFF");
            }
            _ => {}
        }
    }

    fn on_shot_summary(&self, shot: ShotSummary) {
        let wait = self.ctx.get_settings().open_connect.wait_for_club_data;
        let event_at = Instant::now();
        let mut emit_now: Option<(ShotSummary, Option<ClubDataSummary>, Instant)> = None;
        let mut spawn_token: Option<u64> = None;
        let mut immediate = false;

        {
            let mut guard = self.pending_shot.lock().unwrap_or_else(|e| e.into_inner());
            let fresh_club = guard
                .recent_club
                .take()
                .and_then(|(at, club)| (at.elapsed() <= Duration::from_secs(2)).then_some(club));
            if let Some(club) = fresh_club {
                emit_now = Some((shot.clone(), Some(club), event_at));
            } else {
                if let Some((_, prev_shot, prev_at)) = guard.pending_shot.take() {
                    emit_now = Some((prev_shot, None, prev_at));
                }
                if wait {
                    guard.next_token = guard.next_token.wrapping_add(1);
                    let token = guard.next_token;
                    guard.pending_shot = Some((token, shot.clone(), event_at));
                    spawn_token = Some(token);
                } else {
                    // No club wait: one packet at once, remembered for the
                    // club data that is still to come.
                    immediate = true;
                }
            }
        }

        if let Some((ready_shot, club, at)) = emit_now {
            // The club came from the 2 s `recent_club` hold when there is
            // one: it may belong to another club.
            let source = if club.is_some() {
                super::rdc_zmq::shots::ClubSource::Held
            } else {
                super::rdc_zmq::shots::ClubSource::Shot
            };
            self.emit_open_connect_shot(&ready_shot, club.as_ref(), source, at);
        }
        if immediate {
            let number = self.emit_open_connect_shot(
                &shot,
                None,
                super::rdc_zmq::shots::ClubSource::Shot,
                event_at,
            );
            if let Ok(mut guard) = self.pending_shot.lock() {
                guard.last_sent = Some((number, Instant::now()));
            }
        }

        if let Some(token) = spawn_token {
            let client = self.clone();
            tokio::spawn(async move {
                sleep(Duration::from_millis(350)).await;
                let flush_shot = {
                    let mut guard = client
                        .pending_shot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if guard
                        .pending_shot
                        .as_ref()
                        .is_some_and(|(t, _, _)| *t == token)
                    {
                        guard.pending_shot.take().map(|(_, s, at)| (s, at))
                    } else {
                        None
                    }
                };
                if let Some((shot, at)) = flush_shot {
                    client.emit_open_connect_shot(
                        &shot,
                        None,
                        super::rdc_zmq::shots::ClubSource::Shot,
                        at,
                    );
                }
            });
        }
    }

    fn on_club_data_summary(&self, club: ClubDataSummary) {
        let (ready_shot, last_sent, late) = {
            let mut guard = self.pending_shot.lock().unwrap_or_else(|e| e.into_inner());
            let shot = guard.pending_shot.take().map(|(_, shot, _)| shot);
            // Club data that belongs to a shot already sent (the no-wait
            // mode) is consumed by the record update, not held for the
            // next shot as well.
            let late = shot.is_none()
                && guard
                    .last_sent
                    .is_some_and(|(_, at)| at.elapsed() <= CLUB_DATA_WINDOW);
            if shot.is_none() && !late {
                guard.recent_club = Some((Instant::now(), club.clone()));
            }
            (shot, guard.last_sent, late)
        };
        if let Some(shot) = ready_shot {
            // A club event that arrives for its own shot.
            self.emit_open_connect_shot(
                &shot,
                Some(&club),
                super::rdc_zmq::shots::ClubSource::Event,
                Instant::now(),
            );
        } else if late {
            // The shot went out at once; this is its club data. Update the
            // stored shot — the simulator hears nothing more.
            if let Some((number, _)) = last_sent {
                let club_data = Self::open_connect_club_for_rhost(&club);
                if self.ctx.attach_club_data(number, &club_data).is_some() {
                    self.ctx.logger.info(format!(
                        "RHost: club data of shot #{number} stored - the shot was sent before it arrived"
                    ));
                }
            }
        }
    }

    /// A club summary as OpenConnect club data for the stored shot: the same
    /// mapping the merged packet uses (plain numbers, 0.0 means no value).
    fn open_connect_club_for_rhost(club: &ClubDataSummary) -> ClubData {
        let speed = if club.club_speed.is_finite() && club.club_speed > 0.0 {
            round1(club.club_speed * MS_TO_MPH)
        } else {
            0.0
        };
        ClubData {
            angle_of_attack: Some(round1(club.attack_angle)),
            path: Some(round1(club.club_path)),
            ..ClubData::from_speed(speed)
        }
    }

    fn emit_open_connect_shot(
        &self,
        shot: &ShotSummary,
        club: Option<&ClubDataSummary>,
        club_source: super::rdc_zmq::shots::ClubSource,
        at: Instant,
    ) -> i32 {
        let settings = self.ctx.get_settings();
        let pretend = settings.open_connect.pretend_sgo;
        let shot_number = self.ctx.next_shot_number();
        let msg = build_open_connect_shot(
            shot_number,
            pretend,
            shot,
            club,
            settings.monitors.mlm2pro.ball_type,
            club_source,
        );
        // The wire serialization happens in the backend; this one is only
        // the debug line (as on the RDC path), and building it for a
        // dropped line is waste on the hot path.
        if self.ctx.logger.is_enabled(LogLevel::Debug) {
            if let Ok(json) = serde_json::to_string(&msg) {
                self.ctx
                    .logger
                    .debug(format!("RHost Shot -> OpenConnect: {json}"));
            }
        }
        self.ctx.send(BackendCommand::SendShot(Box::new(msg)));
        // One info line per shot: how long after the unit's shot event the
        // app handed it to OpenConnect. Users report their delays with this.
        self.ctx.logger.info(format!(
            "RHost: shot #{shot_number} sent {} ms after the shot",
            at.elapsed().as_millis()
        ));
        if self.armed.load(Ordering::SeqCst) {
            self.ctx.set_lm_status("CONNECTED, READY");
        }
        shot_number
    }
}

fn format_binary_frame(bytes: &[u8]) -> String {
    let shown = &bytes[..bytes.len().min(MAX_BINARY_DUMP_BYTES)];
    let hex = shown
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    let omitted = bytes.len() - shown.len();
    let suffix = if omitted > 0 {
        format!(" ... ({omitted} more bytes)")
    } else {
        String::new()
    };
    format!(
        "RHost RX RAPGCHAR binary frame ({} bytes): {hex}{suffix}",
        bytes.len()
    )
}

/// The `4003 MLMSessionInfo` payload: the Tracking Mode the app offers, not
/// the stored code, so a file that still holds Practice, Range or anything
/// else tells the unit Indoor.
pub fn session_info_payload(algo_mode: i32, ball: BallType, gspro_handed: &str) -> Value {
    json!({
        "AlgoMode": tracking_mode(algo_mode),
        "BallType": ball.wire_id(),
        "Barometer": crate::launch_monitor::mlm::ids::DEFAULT_BAROMETER_HPA,
        "Temperature": crate::launch_monitor::mlm::ids::DEFAULT_TEMPERATURE_C,
        "Handiness": map_gspro_handed_to_mlm(gspro_handed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::native_format::derive_native_session_seed;

    /// The 4003 carries the offered Tracking Mode: a stored Practice (3) or
    /// Range (2) goes as Indoor (0), Outdoor (1) as itself.
    #[test]
    fn session_info_carries_the_offered_tracking_mode() {
        let ball = BallType::default();
        for (stored, expected) in [(0, 0), (1, 1), (2, 0), (3, 0), (-1, 0), (42, 0)] {
            let payload = session_info_payload(stored, ball, "RH");
            assert_eq!(
                payload["AlgoMode"].as_i64(),
                Some(expected as i64),
                "stored {stored}"
            );
        }
    }

    #[test]
    fn parse_arm_flag_accepts_bool_and_integer() {
        let doc = json!({"connections": {"arm": 1}});
        assert_eq!(parse_arm_flag(&doc["connections"]["arm"]), Some(true));
        let doc = json!({"connections": {"arm": 0}});
        assert_eq!(parse_arm_flag(&doc["connections"]["arm"]), Some(false));
        let doc = json!({"connections": {"arm": true}});
        assert_eq!(parse_arm_flag(&doc["connections"]["arm"]), Some(true));
        let doc = json!({"connections": {"arm": false}});
        assert_eq!(parse_arm_flag(&doc["connections"]["arm"]), Some(false));
    }

    #[test]
    fn frame_parser_handles_split_coalesced_and_resync() {
        let f1 = encode_json_frame(r#"{"EventID":2007}"#);
        let f2 = encode_binary_frame(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let mut wire = vec![0x00, 0xFF, b'X'];
        wire.extend_from_slice(&f1);
        wire.extend_from_slice(&f2);

        let mut parser = RHostFrameParser::default();
        let mut out = Vec::new();
        for chunk in wire.chunks(5) {
            out.extend(parser.push(chunk));
        }

        assert_eq!(
            out,
            vec![
                RHostFrame::Json(r#"{"EventID":2007}"#.to_string()),
                RHostFrame::Binary(vec![0xDE, 0xAD, 0xBE, 0xEF]),
            ]
        );
    }

    #[test]
    fn rhost_scrambled_envelope_roundtrip() {
        let (key, _) = derive_native_session_seed("MLM2-9999").unwrap();
        let inner = json!({"Club":"7I"});
        let enc = native_scramble_rhost_data(&inner.to_string(), &key).unwrap();
        let cmd = RHostCommandEnvelope {
            command_name: "MLMClubInfo".to_string(),
            command_id: CMD_MLM_CLUB_INFO,
            command_number: 7,
            data: enc,
        };
        let framed = encode_json_frame(&serde_json::to_string(&cmd).unwrap());

        let mut parser = RHostFrameParser::default();
        let frames = parser.push(&framed);
        assert_eq!(frames.len(), 1);
        let RHostFrame::Json(raw) = &frames[0] else {
            panic!("expected json frame");
        };
        let v: Value = serde_json::from_str(raw).unwrap();
        let dec = native_unscramble_rhost_data(&v["Data"], &key)
            .unwrap()
            .unwrap();
        assert_eq!(dec, inner.to_string());
    }

    #[test]
    fn shot_summary_and_club_data_converts_to_open_connect() {
        let shot = ShotSummary {
            club_speed: 44.0,
            ball_speed: 65.0,
            launch_direction: -1.4,
            launch_angle: 13.8,
            spin_rate: 2800.0,
            spin_axis: 3.5,
            back_spin: 0.0,
            side_spin: 0.0,
            ..Default::default()
        };
        let club = ClubDataSummary {
            attack_angle: -2.4,
            club_path: 1.7,
            club_speed: 45.0,
            created_at: String::new(),
        };

        let msg = build_open_connect_shot(
            12,
            false,
            &shot,
            Some(&club),
            crate::launch_monitor::mlm2pro::settings::BallType::default(),
            crate::launch_monitor::mlm2pro::rdc_zmq::shots::ClubSource::Event,
        );
        assert_eq!(msg.shot_number, 12);
        let b = msg.ball_data.as_ref().unwrap();
        assert_eq!(b.speed, round1(65.0 * MS_TO_MPH));
        assert_eq!(b.total_spin, 2800.0);
        assert!(b.back_spin > 2700.0);
        assert!(b.side_spin > 0.0);
        assert_eq!(b.hla, -1.4);
        assert_eq!(b.vla, 13.8);

        let c = msg.club_data.as_ref().unwrap();
        assert_eq!(c.speed, round1(45.0 * MS_TO_MPH));
        assert_eq!(c.angle_of_attack, Some(-2.4));
        assert_eq!(c.path, Some(1.7));
    }

    /// The RHost path's own distances: metres become yards in the record, a
    /// 0 stays absent, and the simulator's JSON is byte for byte what it was
    /// without them.
    #[test]
    fn rhost_distances_reach_the_record_never_the_simulator() {
        let build = |shot: &ShotSummary| {
            build_open_connect_shot(
                12,
                false,
                shot,
                None,
                crate::launch_monitor::mlm2pro::settings::BallType::default(),
                crate::launch_monitor::mlm2pro::rdc_zmq::shots::ClubSource::Event,
            )
        };
        let shot = ShotSummary {
            ball_speed: 65.0,
            club_speed: 44.0,
            carry: 200.0,
            carry_total: 212.0,
            side_carry: 3.0,
            apex: 75.0,
            decent_angle: 41.0,
            ..Default::default()
        };
        let msg = build(&shot);
        let extras = msg.lm_extras;
        assert_eq!(extras.carry, Some(round1(200.0 * M_TO_YD)));
        assert_eq!(extras.total, Some(round1(212.0 * M_TO_YD)));
        assert_eq!(extras.side_carry, Some(round1(3.0 * M_TO_YD)));
        assert_eq!(extras.apex, Some(round1(75.0 * M_TO_YD)));
        assert_eq!(extras.descent_angle, Some(41.0));

        // A 0 distance is absent, never 0.0.
        let mut zero = shot.clone();
        zero.carry = 0.0;
        zero.apex = 0.0;
        let zeroed = build(&zero);
        assert_eq!(zeroed.lm_extras.carry, None);
        assert_eq!(zeroed.lm_extras.apex, None);
        assert_eq!(zeroed.lm_extras.total, extras.total);

        // The simulator's JSON never sees them: byte for byte the message
        // without the distances.
        let plain = ShotSummary {
            ball_speed: 65.0,
            club_speed: 44.0,
            ..Default::default()
        };
        assert_eq!(
            msg.to_json().unwrap(),
            build(&plain).to_json().unwrap(),
            "the distances do not change the simulator's JSON"
        );
    }

    #[test]
    fn frame_parser_cursor_compacts_and_shrinks_after_large_binary_frame() {
        let payload = vec![0xAB; 128 * 1024];
        let big = encode_binary_frame(&payload);
        let mut parser = RHostFrameParser::default();

        let frames = parser.push(&big);
        assert_eq!(frames, vec![RHostFrame::Binary(payload)]);
        assert_eq!(parser.head, 0);
        assert!(parser.buf.is_empty());
        assert!(
            parser.buf.capacity() <= PARSER_COMPACT_THRESHOLD,
            "capacity {} should shrink after large frame drain",
            parser.buf.capacity()
        );
    }

    #[tokio::test]
    async fn rapid_second_shot_flushes_displaced_first_shot_and_disconnect_clears_pending() {
        let guard = crate::testdirs::TempDirGuard::new("rhost-rapid");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
        // This test pins the waiting mode's machinery: the displaced-shot
        // flush and the disconnect clearing only exist while a shot waits
        // for its club data. The default (no wait) has its own test below.
        ctx.update_settings(|s| s.open_connect.wait_for_club_data = true);
        // The settings write queues its own backend command; skip past it.
        match rx.try_recv() {
            Ok(BackendCommand::SettingsUpdated) => {}
            other => panic!("unexpected setup command: {other:?}"),
        }
        let client = RHostClient::new(ctx);

        let shot1 = ShotSummary {
            ball_speed: 60.0,
            club_speed: 40.0,
            ..Default::default()
        };
        let shot2 = ShotSummary {
            ball_speed: 70.0,
            club_speed: 45.0,
            ..Default::default()
        };
        let club2 = ClubDataSummary {
            attack_angle: -3.0,
            club_path: 2.0,
            club_speed: 46.0,
            created_at: String::new(),
        };

        // Two shots arrive back-to-back within 350ms: shot1 must be flushed
        // immediately rather than overwritten/dropped.
        client.on_shot_summary(shot1);
        client.on_shot_summary(shot2);

        let first_cmd = rx
            .try_recv()
            .expect("displaced first shot must be flushed immediately");
        match first_cmd {
            BackendCommand::SendShot(msg) => {
                assert_eq!(msg.ball_data.unwrap().speed, round1(60.0 * MS_TO_MPH));
                assert_eq!(msg.club_data.unwrap().angle_of_attack, None);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // Club data arrives for shot2 and pairs with it.
        client.on_club_data_summary(club2);
        let second_cmd = rx.try_recv().expect("second shot with club data");
        match second_cmd {
            BackendCommand::SendShot(msg) => {
                assert_eq!(msg.ball_data.unwrap().speed, round1(70.0 * MS_TO_MPH));
                assert_eq!(msg.club_data.unwrap().angle_of_attack, Some(-3.0));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // Queue a third shot and immediately disconnect: pending state must be
        // cleared so the 350ms timer never emits a stale shot.
        client.on_shot_summary(ShotSummary {
            ball_speed: 55.0,
            ..Default::default()
        });
        client.disconnect();
        assert!(client.pending_shot.lock().unwrap().pending_shot.is_none());
    }

    /// The default: no club-data wait. The shot goes out at once; club data
    /// that arrives after it updates the stored shot only — the simulator
    /// hears nothing more about that shot, and the club data is consumed
    /// (it is not held for the next shot as well).
    #[tokio::test]
    async fn without_waiting_the_shot_goes_at_once_and_late_club_stays_local() {
        let guard = crate::testdirs::TempDirGuard::new("rhost-nowait");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
        let client = RHostClient::new(ctx.clone());

        // The defaults: split packets on, wait off.
        client.on_shot_summary(ShotSummary {
            ball_speed: 60.0,
            club_speed: 40.0,
            ..Default::default()
        });
        let shot = match rx.try_recv().expect("the shot goes out at once") {
            BackendCommand::SendShot(msg) => msg,
            other => panic!("unexpected command: {other:?}"),
        };
        assert_eq!(
            shot.ball_data.as_ref().unwrap().speed,
            round1(60.0 * MS_TO_MPH)
        );
        // The shot event's own club speed goes out with the ball; the
        // attack angle and the club path are what the club data adds.
        let sent_club = shot.club_data.as_ref().expect("club speed from the shot");
        assert_eq!(sent_club.speed, round1(40.0 * MS_TO_MPH));
        assert!(
            sent_club.angle_of_attack.is_none(),
            "the attack angle comes later"
        );
        assert!(sent_club.path.is_none(), "the club path comes later");

        // Stored the way the backend stores it, so the attach finds it.
        let record = crate::open_connect::shot_record_from_msg(
            &shot,
            &ctx,
            crate::open_connect::RESULT_SUCCESS,
        );
        ctx.record_shot(record);

        client.on_club_data_summary(ClubDataSummary {
            attack_angle: -3.0,
            club_path: 2.0,
            club_speed: 46.0,
            created_at: String::new(),
        });
        assert!(
            rx.try_recv().is_err(),
            "the simulator must hear nothing more"
        );

        // The shot-store worker writes the disk part; wait for it.
        ctx.drain_shot_store();
        let stored = crate::shot_store::load_shots(&ctx.shots_dir())
            .into_iter()
            .find(|s| s.shot.shot_number == shot.shot_number)
            .expect("the shot is stored");
        assert_eq!(stored.shot.attack_angle, Some(round1(-3.0)));
        assert_eq!(stored.shot.club_path, Some(round1(2.0)));
        assert_eq!(stored.shot.club_speed, round1(46.0 * MS_TO_MPH));
        assert!(
            client.pending_shot.lock().unwrap().recent_club.is_none(),
            "consumed: not held for the next shot as well"
        );
    }

    /// Where each value of an RHost (Bluetooth) shot comes from: this path
    /// carries no `ClubDataEstType`, so the club values keep what the makers'
    /// pages say they are; a held `recent_club` is an estimate.
    #[test]
    fn rhost_shot_provenance() {
        use crate::launch_monitor::mlm2pro::rdc_zmq::shots::ClubSource;
        use crate::launch_monitor::mlm2pro::settings::BallType;
        use crate::open_connect::Provenance;

        let shot = ShotSummary {
            club_speed: 40.0,
            ball_speed: 27.0,
            launch_direction: -1.4,
            launch_angle: 12.0,
            spin_rate: 2500.0,
            spin_axis: 3.5,
            ..Default::default()
        };

        // The RPT ball: spin measured; back and side computed here are
        // derived.
        let msg = build_open_connect_shot(
            1,
            false,
            &shot,
            None,
            BallType::ChromeSoftX,
            ClubSource::Shot,
        );
        let p = msg.provenance;
        assert_eq!(p.ball_speed, Provenance::Measured);
        assert_eq!(p.vla, Provenance::Measured);
        assert_eq!(p.hla, Provenance::Measured);
        assert_eq!(p.total_spin, Provenance::Measured);
        assert_eq!(p.spin_axis, Provenance::Measured);
        assert_eq!(p.back_spin, Provenance::Derived);
        assert_eq!(p.side_spin, Provenance::Derived);
        assert_eq!(p.club_speed, Provenance::Measured);
        assert_eq!(p.face_angle, Provenance::Missing);
        assert_eq!(p.loft, Provenance::Missing);

        // Without the RPT ball, the spin is an estimate.
        let msg =
            build_open_connect_shot(1, false, &shot, None, BallType::Premium, ClubSource::Shot);
        assert_eq!(msg.provenance.total_spin, Provenance::Estimated);

        // A zero total spin is missing.
        let zero = ShotSummary {
            ball_speed: 27.0,
            ..Default::default()
        };
        let msg = build_open_connect_shot(
            1,
            false,
            &zero,
            None,
            BallType::ChromeSoftX,
            ClubSource::Shot,
        );
        assert_eq!(msg.provenance.total_spin, Provenance::Missing);
        assert_eq!(msg.provenance.back_spin, Provenance::Missing);

        // A club event that belongs to the shot: measured. A held one: an
        // estimate. A zero angle: missing.
        let club = ClubDataSummary {
            attack_angle: -2.4,
            club_path: 1.7,
            club_speed: 42.0,
            created_at: String::new(),
        };
        let msg = build_open_connect_shot(
            1,
            false,
            &shot,
            Some(&club),
            BallType::ChromeSoftX,
            ClubSource::Event,
        );
        assert_eq!(msg.provenance.attack_angle, Provenance::Measured);
        assert_eq!(msg.provenance.club_path, Provenance::Measured);
        let msg = build_open_connect_shot(
            1,
            false,
            &shot,
            Some(&club),
            BallType::ChromeSoftX,
            ClubSource::Held,
        );
        assert_eq!(msg.provenance.attack_angle, Provenance::Estimated);
        let zero_aoa = ClubDataSummary {
            club_speed: 42.0,
            ..Default::default()
        };
        let msg = build_open_connect_shot(
            1,
            false,
            &shot,
            Some(&zero_aoa),
            BallType::ChromeSoftX,
            ClubSource::Event,
        );
        assert_eq!(msg.provenance.attack_angle, Provenance::Missing);
    }
}
