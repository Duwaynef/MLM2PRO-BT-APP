//! The simulator bridge: finds the simulator on this computer, connects to
//! it, and carries shots and simulator commands over either OpenConnect JSON
//! or the Pureplay Connect protocol, according to the connected target.
//!
//! The search never connects to a listener to test it (that would take the
//! single client slot of GSPro): it reads the OS listener table and names
//! the owners. See [`crate::open_connect::discovery`].

use super::discovery::{
    scan_ports_settings, searchable, settings_target, FoundSimulator, Scanner, SimulatorTarget,
    Wire,
};
use super::incoming::Incoming;
use super::protocol::{
    build_sgo_keepalive_message, build_sgo_keepalive_status, build_status_message,
    shot_record_from_msg, JsonObjectFramer, OpenConnectApiMessage, OpenConnectApiResponse,
    MAX_JSON_FRAME_BYTES, RESULT_FAIL, RESULT_SUCCESS,
};
use super::relay::OpenConnectRelay;
use super::status;
use crate::launch_monitor::{ArmIntent, MonitorCommand};
use crate::pureplay::session::{self as pp_session, End as PureplayEnd, ShotIds};
use crate::settings::Simulator;
use crate::state::{BackendCommand, SharedContext, SimulatorLink, SimulatorPhase, RELAYED_RESULT};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// A session on a connection the Search Network kept that ends within this
/// window fell over at once: the hint about GSPro's one connection follows.
const SEARCH_FAIL_HINT_WINDOW: Duration = Duration::from_secs(3);
/// How long a launched simulator may take until it accepts connections.
pub const SIMULATOR_START_PATIENCE: Duration = Duration::from_secs(60);
/// Scan cadence: fast for the first two minutes after a start or a new
/// listener, slow afterwards.
const FAST_SCAN: Duration = Duration::from_secs(2);
const SLOW_SCAN: Duration = Duration::from_secs(5);
const FAST_PERIOD: Duration = Duration::from_secs(120);
/// A target must be seen in two scans, the second at least this long after
/// the first, so programs starting together are all seen.
const CONFIRM_DELAY: Duration = Duration::from_secs(1);
/// The retry interval of a launched simulator that has its own address.
const LAUNCH_RETRY: Duration = Duration::from_secs(1);
/// A session shorter than this counts as a failed connect and backs off.
const SHORT_SESSION: Duration = Duration::from_secs(10);

/// How long a simulator that vanished gets to come back before the unit it
/// armed is disarmed. GSPro sends nothing after a reconnect, so a blip must
/// not leave the player disarmed; ten seconds is long enough for a game to
/// relink and short enough not to leave a closed game armed.
const SIMULATOR_GONE_GRACE: Duration = Duration::from_secs(10);
/// Backoff of a failed target or a short session.
const BACKOFF_STEPS: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];
/// A Pureplay host error (another launch monitor selected, ...) retries at
/// most once a minute.
const HOST_ERROR_RETRY: Duration = Duration::from_secs(60);
const WRITER_QUEUE_CAPACITY: usize = 64;
const TCP_KEEPALIVE_TIME: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// The wire protocol of the running session.
const WIRE_OPEN_CONNECT: u8 = 0;
const WIRE_PUREPLAY: u8 = 1;

struct ActiveConnection {
    cancel_tx: watch::Sender<bool>,
    task_handle: AbortHandle,
}

/// RAII guard that clears `connecting` on drop iff this attempt is still the
/// current connection generation.
struct ConnectingGuard {
    flag: Arc<AtomicBool>,
    conn_gen: Arc<AtomicU64>,
    my_gen: u64,
}

impl ConnectingGuard {
    fn new(flag: Arc<AtomicBool>, conn_gen: Arc<AtomicU64>, my_gen: u64) -> Self {
        Self {
            flag,
            conn_gen,
            my_gen,
        }
    }
}

impl Drop for ConnectingGuard {
    fn drop(&mut self) {
        if self.conn_gen.load(Ordering::SeqCst) == self.my_gen {
            self.flag.store(false, Ordering::SeqCst);
        }
    }
}

/// Aborts a child Tokio task automatically if the parent session task is
/// aborted or exits early, ensuring both TCP halves are dropped immediately.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
struct SessionShared {
    ctx: SharedContext,
    writer_tx: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    connected: Arc<AtomicBool>,
    connecting: Arc<AtomicBool>,
    conn_gen: Arc<AtomicU64>,
    active_conn: Arc<Mutex<Option<ActiveConnection>>>,
    is_putting: Arc<AtomicBool>,
    is_device_armed: Arc<AtomicBool>,
    last_armed_or_disarmed: Arc<Mutex<Instant>>,
    /// Bumped by every new connection and every session end: a pending
    /// simulator-gone disarm fires only while its sequence still matches.
    disarm_seq: Arc<AtomicU64>,
    last_shot_time: Arc<Mutex<Instant>>,
    relay: OpenConnectRelay,
    /// The target the last session ran on; reconnects go back to it.
    last_target: Arc<Mutex<Option<SimulatorTarget>>>,
    /// The wire protocol of the session being installed.
    wire: Arc<AtomicU8>,
    /// Pureplay shot ids, reset per session.
    shot_ids: Arc<Mutex<Option<ShotIds>>>,
    /// Wakes the SGO keepalive task when the settings change.
    spoof_wake: watch::Receiver<()>,
    /// A connection the Search Network kept for an address: GSPro accepts
    /// exactly one connection, so the socket the scan made is the socket the
    /// session runs on.
    preconnected: Arc<Mutex<Option<(String, TcpStream)>>>,
}

struct SessionIo {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    rx: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<Vec<u8>>,
    /// The target the connection runs on; a Pureplay session needs it to
    /// tell the UI when the HelloAck arrives.
    target: SimulatorTarget,
}

/// What a session run ended with, for the search to act on.
enum SessionOutcome {
    /// The session ran; the link ended.
    Ended {
        duration: Duration,
        pureplay: Option<PureplayEnd>,
    },
    /// The connect itself failed.
    Failed(String),
}

impl SessionShared {
    fn is_current(&self, my_gen: u64) -> bool {
        self.conn_gen.load(Ordering::SeqCst) == my_gen
    }

    /// The Search Network's kept connection for `addr`, once. A session that
    /// runs on it uses the socket the scan made; GSPro accepts exactly one.
    fn take_preconnected(&self, addr: &str) -> Option<TcpStream> {
        let mut guard = self.preconnected.lock().unwrap_or_else(|e| e.into_inner());
        let matches = guard.as_ref().is_some_and(|(held, _)| held == addr);
        if matches {
            guard.take().map(|(_, stream)| stream)
        } else {
            None
        }
    }

    /// Configures TCP options and installs the live writer channel + connected
    /// flag atomically under `active_conn` iff `my_gen` is still current.
    fn install_connected_stream(
        &self,
        (stream, target): (TcpStream, &SimulatorTarget),
        my_gen: u64,
    ) -> Option<SessionIo> {
        configure_tcp_stream(&stream, &self.ctx);
        let (reader, writer) = stream.into_split();
        let (tx, rx) = mpsc::channel::<Vec<u8>>(WRITER_QUEUE_CAPACITY);

        // A Pureplay session counts as connected only once the host
        // acknowledged the Hello; until then the writer runs, but the link
        // is not claimed and the UI is not told.
        let pureplay = target.wire() == Wire::Pureplay;
        let installed = {
            let _active_guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_current(my_gen) {
                false
            } else {
                if let Ok(mut w) = self.writer_tx.lock() {
                    *w = Some(tx.clone());
                }
                if !pureplay {
                    self.connected.store(true, Ordering::SeqCst);
                }
                true
            }
        };

        if !installed {
            return None;
        }

        // The protocol follows the connected target, never the port alone.
        self.wire.store(
            if pureplay {
                WIRE_PUREPLAY
            } else {
                WIRE_OPEN_CONNECT
            },
            Ordering::SeqCst,
        );
        // Pureplay's written permission hangs on the session's wire: the
        // UI and the shot sources read this flag while the session runs.
        self.ctx.set_pureplay_session(pureplay);
        // The rules also follow a Pureplay target discovery named on this
        // computer, whatever the settings choice says: Pureplay Connect on
        // its wire, Pureplay (OpenConnect) on the JSON one.
        self.ctx.set_pureplay_target(matches!(
            target.simulator,
            FoundSimulator::PureplayConnect | FoundSimulator::PureplayOpenConnect
        ));
        // Any new connection cancels a pending simulator-gone disarm: the
        // simulator is here again — or a different one took over, and the
        // new session owns the arm from here.
        self.disarm_seq.fetch_add(1, Ordering::SeqCst);
        // A fresh link starts with no ball announcement: our own provenance
        // rules apply until the host says otherwise.
        self.ctx.set_pureplay_markerless(false);
        if let Ok(mut ids) = self.shot_ids.lock() {
            *ids = if pureplay { Some(ShotIds::new()) } else { None };
        }
        // A fresh session has not sent a shot: a `SetDetect(0)` before any
        // shot is a "no shot came", not an acknowledgement.
        if let Ok(mut last) = self.last_shot_time.lock() {
            *last = Instant::now()
                .checked_sub(SHORT_SESSION * 2)
                .unwrap_or_else(Instant::now);
        }

        if !pureplay {
            self.ctx.logger.info(format!(
                "OpenConnectTCPClient: Connected to {}.",
                target.label
            ));
            self.ctx.set_simulator(Some(target.clone()));
            self.ctx.set_simulator_port(Some(target.port));
            self.ctx.set_gspro_status("CONNECTED");
            self.ctx.set_simulator_link(SimulatorLink {
                phase: SimulatorPhase::Connected,
                label: target.label.clone(),
            });
        }
        Some(SessionIo {
            reader,
            writer,
            rx,
            tx,
            target: target.clone(),
        })
    }

    /// A session ended on its own — the game closed, the link dropped. When
    /// the simulator armed the unit, the grace period starts: if nothing
    /// reconnects within [`SIMULATOR_GONE_GRACE`], the unit is disarmed.
    /// GSPro sends nothing after a reconnect, so a blip must not leave the
    /// player disarmed; a closed game must not stay armed either. A manual
    /// ARM, a disarm, the unit reporting itself disarmed, or any new
    /// connection in the meantime cancels it. Returns the sequence the
    /// pending disarm belongs to for [`spawn_simulator_gone_disarm`], or
    /// `None` when no disarm could be pending.
    fn note_session_ended(&self) -> Option<u64> {
        if !self.ctx.read_ui(|ui| ui.simulator_armed) {
            return None;
        }
        Some(self.disarm_seq.fetch_add(1, Ordering::SeqCst) + 1)
    }

    /// Clears the connection state iff `my_gen` is still current. The search
    /// task stays in `active_conn`: it keeps looking after a session ends.
    fn teardown_stream_if_current(&self, my_gen: u64) -> bool {
        if !self.is_current(my_gen) {
            return false;
        }
        self.connected.store(false, Ordering::SeqCst);
        self.is_device_armed.store(false, Ordering::SeqCst);
        self.is_putting.store(false, Ordering::SeqCst);
        self.ctx.take_simulator_ready_dropped();
        self.ctx.set_pureplay_session(false);
        self.ctx.set_pureplay_target(false);
        self.ctx.set_pureplay_markerless(false);
        self.ctx.set_simulator_port(None);
        self.ctx.set_simulator(None);
        self.ctx.update_ui(|ui| ui.shot_gate.reset());
        if let Ok(mut w) = self.writer_tx.lock() {
            *w = None;
        }
        true
    }

    fn session_state(&self, my_gen: u64, target: &SimulatorTarget) -> pp_session::SessionState {
        pp_session::SessionState {
            ctx: self.ctx.clone(),
            is_putting: self.is_putting.clone(),
            is_device_armed: self.is_device_armed.clone(),
            last_armed: self.last_armed_or_disarmed.clone(),
            last_shot: self.last_shot_time.clone(),
            my_gen,
            conn_gen: self.conn_gen.clone(),
            connected: self.connected.clone(),
            target: target.clone(),
        }
    }
}

fn configure_tcp_stream(stream: &TcpStream, ctx: &SharedContext) {
    if let Err(e) = stream.set_nodelay(true) {
        ctx.logger.error(format!(
            "OpenConnectTCPClient: Failed to set TCP_NODELAY: {e}"
        ));
    }
    let ka = socket2::TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE_TIME)
        .with_interval(TCP_KEEPALIVE_INTERVAL);
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "freebsd"
    ))]
    let ka = ka.with_retries(3);
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&ka) {
        ctx.logger.error(format!(
            "OpenConnectTCPClient: Failed to set TCP keepalive: {e}"
        ));
    }
}

async fn connect_tcp_with_timeout(addr: &str, dur: Duration) -> Result<TcpStream, String> {
    match timeout(dur, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("timed out after {}s", dur.as_secs())),
    }
}

/// The writer task: drains the bounded channel; signals `cancel_tx` on write
/// failure so the reader tears down immediately.
fn spawn_writer(
    shared: SessionShared,
    my_gen: u64,
    mut writer: OwnedWriteHalf,
    mut rx: mpsc::Receiver<Vec<u8>>,
    cancel_tx: watch::Sender<bool>,
) -> AbortHandle {
    let ctx_w = shared.ctx.clone();
    let conn_gen_w = shared.conn_gen.clone();
    let mut cancel_rx_w = cancel_tx.subscribe();
    let cancel_tx_w = cancel_tx.clone();
    let handle = tokio::spawn(async move {
        let mut write_failed = false;
        loop {
            tokio::select! {
                biased;
                res = cancel_rx_w.changed() => {
                    if res.is_err() || *cancel_rx_w.borrow() {
                        break;
                    }
                }
                maybe_bytes = rx.recv() => {
                    let Some(bytes) = maybe_bytes else {
                        break;
                    };
                    let written = writer.write_all(&bytes).await;
                    if written.is_ok() {
                        crate::shot_timing::written(&ctx_w.logger);
                    }
                    if let Err(e) = written {
                        if conn_gen_w.load(Ordering::SeqCst) == my_gen {
                            ctx_w
                                .logger
                                .error(format!("OpenConnectTCPClient: Write error: {e}"));
                        }
                        write_failed = true;
                        break;
                    }
                }
            }
        }
        let _ = writer.shutdown().await;
        if write_failed {
            let _ = cancel_tx_w.send(true);
        }
    });
    handle.abort_handle()
}

/// The SGO spoof keepalive. It must not wake every two seconds while
/// pretending is off: only a settings change (or the cancel) wakes it then,
/// and switching pretending on while connected still works.
fn spawn_spoof_keepalive(
    shared: SessionShared,
    my_gen: u64,
    tx: mpsc::Sender<Vec<u8>>,
    cancel_tx: watch::Sender<bool>,
) -> AbortHandle {
    let ctx_spoof = shared.ctx.clone();
    let tx_spoof = tx;
    let connected_spoof = shared.connected.clone();
    let conn_gen_spoof = shared.conn_gen.clone();
    let mut cancel_rx_spoof = cancel_tx.subscribe();
    let mut spoof_wake_spoof = shared.spoof_wake.clone();
    let handle = tokio::spawn(async move {
        let mut paused_logged = false;
        loop {
            let pretend = ctx_spoof.get_settings().open_connect.pretend_sgo;
            // While off, nothing but a settings change wakes this task.
            let tick = async {
                if pretend {
                    sleep(Duration::from_secs(2)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                res = cancel_rx_spoof.changed() => {
                    if res.is_err() || *cancel_rx_spoof.borrow() {
                        break;
                    }
                    continue;
                }
                _ = spoof_wake_spoof.changed() => continue,
                _ = tick => {}
            }
            if conn_gen_spoof.load(Ordering::SeqCst) != my_gen
                || !connected_spoof.load(Ordering::SeqCst)
            {
                break;
            }
            if !ctx_spoof.get_settings().open_connect.pretend_sgo {
                continue;
            }
            // PretendSquareGolf invents values: while Tournament Mode or a
            // Pureplay simulator is active the made-up keepalive does not go out.
            if ctx_spoof.tournament_active() || ctx_spoof.pureplay_simulator_active() {
                if !paused_logged {
                    let reason = if ctx_spoof.pureplay_simulator_active() {
                        "Pureplay simulator is active"
                    } else {
                        "Tournament Mode is active"
                    };
                    ctx_spoof.logger.info(format!(
                        "OpenConnectTCPClient: SGO keepalive paused - {reason}."
                    ));
                    paused_logged = true;
                }
                continue;
            }
            paused_logged = false;
            // OpenAPI status: the keepalive carries the unit's real readiness
            // (the same fields as every other message), or the fixed one. A
            // driver that never reports readiness keeps the fixed one, as
            // before the feature.
            let keepalive: String = {
                let settings = ctx_spoof.get_settings();
                let plan = status::plan(&status::StatusInputs {
                    policy: status::StatusPolicy::Setting,
                    open_api_status: settings.open_connect.open_api_status,
                    include_ball_detected: settings.open_connect.open_api_include_ball_detected,
                    pretend_sgo: true,
                    tournament: false,
                    pureplay: ctx_spoof.pureplay_simulator_active(),
                    readiness_reported: ctx_spoof.readiness_reported(),
                    wait: &ctx_spoof.simulator_readiness(),
                });
                // Not between a shot and its answer, with or without a plan.
                if !ctx_spoof.read_ui(|ui| ui.shot_gate.open(Instant::now())) {
                    continue;
                }
                match plan {
                    Some(p) => p.json,
                    None => build_sgo_keepalive_message().to_string(),
                }
            };
            let sent = match tx_spoof.try_send(keepalive.as_bytes().to_vec()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    ctx_spoof
                        .logger
                        .warn("OpenConnectTCPClient: Write queue full; dropping SGO keepalive.");
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => break,
            };
            if sent {
                note_status_sent(&ctx_spoof, Instant::now());
                ctx_spoof
                    .logger
                    .trace("OpenConnectTCPClient: SGO keepalive sent.");
                ctx_spoof.logger.trace(keepalive.as_str());
            } else {
                ctx_spoof
                    .logger
                    .trace("OpenConnectTCPClient: Failed to send SGO spoof message.");
            }
        }
    });
    handle.abort_handle()
}
/// Whether the connected simulator is known to answer status messages 1:1
/// (GSPro). For the others (including when unconnected or Auto connects to
/// another simulator) a status is not put in line, so a shot's 200 is never
/// taken for a status answer.
fn simulator_acks_status(ctx: &SharedContext) -> bool {
    use crate::open_connect::discovery::FoundSimulator;
    ctx.read_ui(|ui| {
        matches!(
            ui.simulator.as_ref().map(|t| t.simulator),
            Some(FoundSimulator::GsPro)
        )
    })
}

/// The full status decision runs this often (a pending second packet: every call).
const STATUS_PACE: Duration = Duration::from_millis(200);

/// The status policy of the connected simulator.
fn status_policy(ctx: &SharedContext, pretend_sgo: bool) -> status::StatusPolicy {
    let detected = ctx.read_ui(|ui| ui.simulator.as_ref().map(|t| t.simulator));
    let chosen = ctx.get_settings().open_connect.simulator;
    status::StatusPolicy::for_simulator(chosen, detected, pretend_sgo)
}

/// Records a status message on the gate (when its answer is expected).
fn note_status_sent(ctx: &SharedContext, now: Instant) {
    if simulator_acks_status(ctx) {
        ctx.update_ui(|ui| ui.shot_gate.status_sent(now));
    }
}

/// Run an OpenConnect JSON session until the link ends.
async fn run_json_session(
    shared: SessionShared,
    my_gen: u64,
    io: SessionIo,
    cancel_tx: watch::Sender<bool>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let SessionIo {
        mut reader,
        writer,
        rx,
        tx,
        target: _,
    } = io;

    let writer_guard = AbortOnDrop(spawn_writer(
        shared.clone(),
        my_gen,
        writer,
        rx,
        cancel_tx.clone(),
    ));
    let spoof_guard = AbortOnDrop(spawn_spoof_keepalive(
        shared.clone(),
        my_gen,
        tx.clone(),
        cancel_tx.clone(),
    ));

    // Reader loop with byte-level streaming JSON object framing
    let mut framer = JsonObjectFramer::new();
    let mut read_buf = vec![0u8; 4096];
    loop {
        let read_res = tokio::select! {
            biased;
            res = cancel_rx.changed() => {
                if res.is_err() || *cancel_rx.borrow() {
                    break;
                }
                continue;
            }
            res = reader.read(&mut read_buf) => res,
        };
        match read_res {
            Ok(0) => break,
            Ok(n) => {
                let messages = framer.push(&read_buf[..n]);
                let dropped = framer.take_overflow_count();
                if dropped > 0 && shared.is_current(my_gen) {
                    shared.ctx.logger.warn(format!(
                        "OpenConnectTCPClient: Dropped {dropped} oversized/unterminated JSON frame(s) (> {MAX_JSON_FRAME_BYTES} bytes)"
                    ));
                }
                for msg in messages {
                    if !shared.is_current(my_gen) {
                        break;
                    }
                    handle_incoming_gspro_message(
                        &msg,
                        &shared.ctx,
                        &shared.relay,
                        &shared.is_putting,
                        &shared.is_device_armed,
                        &shared.last_armed_or_disarmed,
                        &shared.last_shot_time,
                    );
                }
            }
            Err(e) => {
                if shared.is_current(my_gen) {
                    // A reset, an abort or an EOF is the remote host closing
                    // the connection — the simulator quit, rebooted or
                    // refused — not a fault of this side: it is told at warn,
                    // never as an error. Anything else stays an error.
                    if remote_close_is_normal(e.kind()) {
                        shared.ctx.logger.warn(format!(
                            "OpenConnectTCPClient: Connection closed by the remote host: {e}"
                        ));
                    } else {
                        shared
                            .ctx
                            .logger
                            .error(format!("OpenConnectTCPClient: Socket error: {e}"));
                    }
                }
                break;
            }
        }
    }

    let _ = cancel_tx.send(true);
    drop(spoof_guard);
    drop(writer_guard);
    drop(reader);

    if shared.teardown_stream_if_current(my_gen) {
        shared
            .ctx
            .logger
            .info("OpenConnectTCPClient: Disconnected from server.");
        shared.ctx.set_gspro_status("DISCONNECTED");
    }
}

/// Whether the error is the remote host closing the connection: a reset, an
/// abort or an EOF ends a session normally (the simulator quit, rebooted or
/// refused) and is not a fault of this side. Everything else is a real socket
/// error and stays one.
fn remote_close_is_normal(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::UnexpectedEof
    )
}

/// One incoming OpenConnect JSON message. The codes drive the launch monitor
/// through [`Incoming`], shared with the Pureplay session.
fn handle_incoming_gspro_message(
    raw: &str,
    ctx: &SharedContext,
    relay: &OpenConnectRelay,
    is_putting: &Arc<AtomicBool>,
    is_device_armed: &Arc<AtomicBool>,
    last_armed: &Arc<Mutex<Instant>>,
    last_shot: &Arc<Mutex<Instant>>,
) {
    let response: OpenConnectApiResponse = match serde_json::from_str(raw) {
        Ok(r) => r,
        Err(e) => {
            ctx.logger.warn(format!("Error deserializing JSON: {e}"));
            ctx.logger.warn(format!("Problematic message: {raw}"));
            return;
        }
    };

    // Code and the wire's own text, with the simulator's name - never the
    // player block, which names people. Enough for captures from simulators
    // nobody has seen before.
    let sim_label = ctx.read_ui(|ui| ui.simulator_link.label.clone());
    ctx.logger.debug(format!(
        "OpenConnectTCPClient: code {} from {}: {}",
        response.code,
        sim_label,
        response.message.as_deref().unwrap_or("(no message)"),
    ));
    // A simulator that names itself Pureplay in its own text IS Pureplay,
    // whatever discovery could say (a program on another computer cannot be
    // named). The signal only ADDS the Pureplay rules for the rest of the
    // session — never removes them — and only fires while they are not yet
    // on, so it is one line per activation. No other text changes anything.
    if let Some(message) = response.message.as_deref() {
        if message.to_ascii_lowercase().contains("pureplay") && !ctx.pureplay_simulator_active() {
            ctx.set_pureplay_target(true);
            ctx.logger
                .info("Simulator identifies itself as Pureplay: Pureplay rules apply");
        }
    }
    relay.broadcast(raw);

    let incoming = Incoming {
        ctx,
        is_putting,
        is_device_armed,
        last_armed,
        last_shot,
    };
    let now = Instant::now();
    // A 200 answers the oldest message in flight, in send order (GSPro
    // replies 1:1): only a shot's answer acks. A 200 answering a status
    // message must not clear the armed bookkeeping, stamp the shot time or
    // forget the remembered simulator ready — nor stand in for a shot's
    // answer. An error answer (5xx) answers the line too: it may be the
    // shot's, and answering when nothing is in flight is harmless.
    let answered_kind = if response.code == 200 || response.code >= 500 {
        ctx.update_ui(|ui| ui.shot_gate.answered(now))
    } else {
        None
    };
    if response.code == 202 {
        // GSPro says it is ready a few seconds after a shot's ack; it drives
        // part of its own ready display. Logged for the GSPro test.
        let since = ctx.read_ui(|ui| ui.shot_gate.since_shot(now));
        ctx.logger.debug(format!(
            "OpenConnectTCPClient: 202 \"{}\" {} after the last shot was sent",
            response.message.as_deref().unwrap_or(""),
            since.map_or("(no shot yet)".to_string(), |d| format!(
                "{} ms",
                d.as_millis()
            )),
        ));
    }
    match response.code {
        200 if answered_kind == Some(status::InFlight::Shot) => {
            let since = ctx.read_ui(|ui| ui.shot_gate.since_shot(now));
            ctx.logger.info(format!(
                "OpenConnectTCPClient: 200 \"{}\" acks the shot sent {}",
                response.message.as_deref().unwrap_or(""),
                since.map_or("(time unknown)".to_string(), |d| format!(
                    "{} ms ago",
                    d.as_millis()
                )),
            ));
            crate::shot_timing::acked(&ctx.logger);
            incoming.shot_ack(now);
        }
        200 => {
            // The answer to a status message (or to nothing we sent): the
            // shot bookkeeping stays untouched.
            let (since, in_flight) = ctx.read_ui(|ui| {
                (
                    ui.status_sent_at
                        .map(|at| now.saturating_duration_since(at)),
                    ui.shot_gate.in_flight(),
                )
            });
            ctx.logger.debug(format!(
                "OpenConnectTCPClient: 200 \"{}\" with no shot awaiting - not a shot ack{} ({} message(s) in flight)",
                response.message.as_deref().unwrap_or(""),
                since.map_or(String::new(), |d| format!(
                    " (the status message went out {} ms ago)",
                    d.as_millis()
                )),
                in_flight,
            ));
        }
        201 if response.player.as_ref().and_then(|p| p.distance_to_target) != Some(0.0) => {
            incoming.player_info(response.player.as_ref());
            incoming.arm(now);
        }
        201 => {
            // GSPro sends a 201 with a zero distance while it has no target:
            // the unit must not arm on it. Logged: it looks like a ready.
            ctx.logger.info(
                "OpenConnectTCPClient: 201 with DistanceToTarget 0.0 - no ARM requested (zero distance)",
            );
        }
        203 => incoming.round_ended(),
        _ => {}
    }
}

/// What the search task does.
enum SearchMode {
    /// Keep looking until a session is up or the search is stopped.
    Background,
    /// Wait for a launched simulator until the deadline. With Auto,
    /// listeners that were already there are ignored until one new one
    /// appears or the deadline ends the wait.
    Launch { deadline: tokio::time::Instant },
    /// One pass: look once (plus the confirmation), then give up.
    OnePass,
}

struct SearchPlan {
    mode: SearchMode,
    /// Connect to this first, without asking (the user chose it, or the
    /// settings point at it). Bypasses the backoff.
    forced: Option<SimulatorTarget>,
    /// The startup one-shot: a failure reports `NOT CONNECTED`, not the
    /// error state a manual connect shows.
    startup: bool,
}

/// Why one target is on hold after a failed connect or a short session.
struct Backoff {
    level: u32,
    retry_after: tokio::time::Instant,
}

type BackoffTable = Arc<Mutex<std::collections::HashMap<(String, u16), Backoff>>>;

fn backoff_key(target: &SimulatorTarget) -> (String, u16) {
    (target.addr.clone(), target.port)
}

fn note_failure(table: &BackoffTable, target: &SimulatorTarget) {
    if let Ok(mut guard) = table.lock() {
        let entry = guard.entry(backoff_key(target)).or_insert(Backoff {
            level: 0,
            retry_after: tokio::time::Instant::now(),
        });
        entry.level = (entry.level + 1).min(BACKOFF_STEPS.len() as u32);
        entry.retry_after = tokio::time::Instant::now() + BACKOFF_STEPS[(entry.level - 1) as usize];
    }
}

fn note_session_end(
    table: &BackoffTable,
    target: &SimulatorTarget,
    duration: Duration,
    pureplay: Option<PureplayEnd>,
) {
    let forced_retry = match pureplay {
        // A host error (another launch monitor selected, ...) retries at most
        // once a minute.
        Some(PureplayEnd::HostError(_)) => Some(HOST_ERROR_RETRY),
        Some(PureplayEnd::HandshakeTimeout) | Some(PureplayEnd::Closed) | None => None,
    };
    if let Some(retry) = forced_retry {
        if let Ok(mut guard) = table.lock() {
            let entry = guard.entry(backoff_key(target)).or_insert(Backoff {
                level: 0,
                retry_after: tokio::time::Instant::now(),
            });
            entry.level = entry.level.max(BACKOFF_STEPS.len() as u32);
            entry.retry_after = tokio::time::Instant::now() + retry;
        }
        return;
    }
    if duration < SHORT_SESSION {
        note_failure(table, target);
    } else if let Ok(mut guard) = table.lock() {
        // A session that lasted: the backoff is over.
        guard.remove(&backoff_key(target));
    }
}

/// Skip targets whose listener is still there but on hold; forget the hold
/// when the listener goes away, so it resets by itself.
fn apply_backoff(
    table: &BackoffTable,
    found: Vec<SimulatorTarget>,
    now: tokio::time::Instant,
) -> Vec<SimulatorTarget> {
    let Ok(mut guard) = table.lock() else {
        return found;
    };
    guard.retain(|key, _| {
        found
            .iter()
            .any(|t| (t.addr.as_str(), t.port) == (key.0.as_str(), key.1))
    });
    found
        .into_iter()
        .filter(|t| {
            !guard
                .get(&backoff_key(t))
                .is_some_and(|b| b.retry_after > now)
        })
        .collect()
}

/// Wait out a target's backoff hold, unless the search is cancelled. The
/// fixed-address retry loop runs on this: no scanning, just the same
/// address again after the hold.
async fn wait_backoff(
    table: &BackoffTable,
    target: &SimulatorTarget,
    cancel_rx: &mut watch::Receiver<bool>,
) {
    let until = {
        let Ok(guard) = table.lock() else { return };
        guard.get(&backoff_key(target)).map(|b| b.retry_after)
    };
    let Some(until) = until else { return };
    if until <= tokio::time::Instant::now() {
        return;
    }
    tokio::select! {
        _ = tokio::time::sleep_until(until) => {}
        _ = cancel_rx.changed() => {}
    }
}

/// Sets the status only when the live one differs: an idle search must cause
/// zero repaints and zero log lines per scan, and a status changed behind the
/// search's back (a connect, a teardown) is noticed instead of suppressed.
struct StatusKeeper {
    ctx: SharedContext,
    changes: Arc<AtomicU64>,
}

impl StatusKeeper {
    fn new(ctx: SharedContext, changes: Arc<AtomicU64>) -> Self {
        Self { ctx, changes }
    }

    fn set(&mut self, text: &str) {
        if self.ctx.get_gspro_status() == text {
            return;
        }
        self.ctx.set_gspro_status(text);
        self.ctx.logger.info(text);
        self.changes.fetch_add(1, Ordering::SeqCst);
    }
}

/// Run a Pureplay session with its writer task; returns why it ended.
async fn run_pureplay_session(
    shared: SessionShared,
    my_gen: u64,
    io: SessionIo,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
) -> PureplayEnd {
    let writer_guard = AbortOnDrop(spawn_writer(
        shared.clone(),
        my_gen,
        io.writer,
        io.rx,
        cancel_tx.clone(),
    ));
    let end = pp_session::run(
        shared.session_state(my_gen, &io.target),
        io.reader,
        io.tx,
        cancel_rx,
        cancel_tx,
    )
    .await;
    drop(writer_guard);
    end
}

/// Connect to `target` and run its session; returns when the link ends.
async fn connect_and_run(
    shared: &SessionShared,
    my_gen: u64,
    target: &SimulatorTarget,
    mut cancel_rx: watch::Receiver<bool>,
) -> SessionOutcome {
    shared.ctx.set_simulator_link(SimulatorLink {
        phase: SimulatorPhase::Connecting,
        label: target.label.clone(),
    });
    // The Search Network's kept connection comes first: GSPro accepts
    // exactly one connection, so the socket the scan made is the socket the
    // session runs on. Anything else connects by address as usual.
    let preconnected = shared.take_preconnected(&target.connect_addr());
    let from_search = preconnected.is_some();
    let stream = match preconnected {
        Some(stream) => stream,
        None => match connect_tcp_with_timeout(&target.connect_addr(), CONNECT_TIMEOUT).await {
            Ok(stream) => stream,
            Err(e) => return SessionOutcome::Failed(e),
        },
    };
    let Some(io) = shared.install_connected_stream((stream, target), my_gen) else {
        return SessionOutcome::Failed("the connection was superseded".into());
    };
    if let Ok(mut guard) = shared.last_target.lock() {
        *guard = Some(target.clone());
    }
    let started = tokio::time::Instant::now();

    // The session gets its own cancel channel: the writer task signals it on
    // a write failure, while the manager's cancel drops the whole future.
    let (cancel_tx, cancel_rx_inner) = watch::channel(false);
    let run = async {
        if target.wire() == Wire::Pureplay {
            Some(
                run_pureplay_session(
                    shared.clone(),
                    my_gen,
                    io,
                    cancel_tx.clone(),
                    cancel_rx_inner,
                )
                .await,
            )
        } else {
            run_json_session(shared.clone(), my_gen, io, cancel_tx, cancel_rx_inner).await;
            None
        }
    };
    let outcome = tokio::select! {
        biased;
        res = cancel_rx.changed() => {
            if res.is_err() || *cancel_rx.borrow() {
                shared.teardown_stream_if_current(my_gen);
                return SessionOutcome::Failed("cancelled".into());
            }
            None
        }
        end = run => end,
    };

    let duration = started.elapsed();
    if let Some(end) = outcome.as_ref() {
        shared
            .ctx
            .logger
            .info(format!("Pureplay: session ended ({end:?})."));
    }
    // A connection the search kept that fell over right away: GSPro accepts
    // exactly one connection, so the usual cause is a GSPro that is holding
    // one already or was restarted since the scan. Say so once.
    if from_search && duration < SEARCH_FAIL_HINT_WINDOW {
        shared.ctx.show_snackbar(
            "The searched connection did not stay up. GSPro accepts only one connection — restart GSPro and connect again.",
            12,
        );
    }
    if shared.teardown_stream_if_current(my_gen) {
        shared
            .ctx
            .logger
            .info("OpenConnectTCPClient: Disconnected from server.");
        shared.ctx.set_gspro_status("DISCONNECTED");
    }
    // The session ended on its own: when the simulator armed the unit, the
    // grace period starts here — a reconnect within it cancels the disarm.
    if let Some(my_seq) = shared.note_session_ended() {
        spawn_simulator_gone_disarm(shared.ctx.clone(), shared.disarm_seq.clone(), my_seq);
    }
    SessionOutcome::Ended {
        duration,
        pureplay: outcome,
    }
}

/// The grace task: after [`SIMULATOR_GONE_GRACE`], disarm the unit only if
/// nothing cancelled the pending disarm in the meantime.
fn spawn_simulator_gone_disarm(ctx: SharedContext, disarm_seq: Arc<AtomicU64>, my_seq: u64) {
    tokio::spawn(async move {
        tokio::time::sleep(SIMULATOR_GONE_GRACE).await;
        if disarm_seq.load(Ordering::SeqCst) != my_seq {
            ctx.logger
                .debug("Simulator-gone grace: a newer session took over, no disarm requested");
            return;
        }
        if !ctx.read_ui(|ui| ui.simulator_armed) {
            ctx.logger.debug(
                "Simulator-gone grace: the simulator's arm ended (manual ARM or a disarm), no disarm requested",
            );
            return;
        }
        // The simulator's arm ends with the session: any pending post-shot
        // re-arm is withdrawn too, or the unit would come back armed with
        // the simulator gone — even while it reports disarmed mid-shot.
        ctx.send(BackendCommand::Monitor(MonitorCommand::CancelPendingArm));
        if gone_disarms(
            ctx.read_ui(|ui| ui.simulator_armed),
            ctx.monitor_status().is_some_and(|s| s.armed),
        ) {
            ctx.logger
                .info("Simulator gone: disarming the launch monitor.");
            ctx.send(BackendCommand::Monitor(MonitorCommand::Disarm));
        } else {
            ctx.logger
                .debug("Simulator-gone grace: the unit is already disarmed, no disarm requested");
        }
    });
}

/// Whether the disarm scheduled for a session that ended still applies:
/// nothing reconnected since (the sequence still matches), the simulator
/// still holds the arm (a manual ARM or a disarm took it away), and the
/// unit still reports armed. The grace wait itself is the sleep in
/// [`spawn_simulator_gone_disarm`] — a tokio sleep never fires early.
#[cfg(test)]
fn disarm_still_applies(
    seq_now: u64,
    seq_at_end: u64,
    simulator_armed: bool,
    unit_armed: bool,
) -> bool {
    seq_now == seq_at_end && simulator_armed && unit_armed
}

/// Whether a simulator that is gone disarms the unit: only when the
/// simulator armed it and the unit is still armed. A manual ARM is never
/// overridden.
fn gone_disarms(simulator_armed: bool, unit_armed: bool) -> bool {
    simulator_armed && unit_armed
}

/// The search: finds the simulators on this computer and connects to one.
///
/// Scans every two seconds for the first two minutes and every five seconds
/// afterwards; a new listener or the end of a session starts the fast period
/// again. Missed ticks are skipped. A target must be seen in two scans, the
/// second at least a second after the first. One target connects; several
/// are published for the chooser; the one chosen earlier in this run
/// reconnects without asking. No scan runs while connected.
#[allow(clippy::too_many_arguments)]
async fn run_search(
    shared: SessionShared,
    my_gen: u64,
    mut plan: SearchPlan,
    scanner: Scanner,
    backoff: BackoffTable,
    chosen: Arc<Mutex<Option<SimulatorTarget>>>,
    status_changes: Arc<AtomicU64>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let _guard = ConnectingGuard::new(shared.connecting.clone(), shared.conn_gen.clone(), my_gen);
    let ctx = shared.ctx.clone();
    let mut status = StatusKeeper::new(ctx.clone(), status_changes);
    let mut first_seen: std::collections::HashMap<SimulatorTarget, tokio::time::Instant> =
        std::collections::HashMap::new();
    let mut fast_until = tokio::time::Instant::now() + FAST_PERIOD;
    let mut baseline: Option<std::collections::HashSet<(String, u16)>> = None;
    let mut seen_before: Vec<SimulatorTarget> = Vec::new();
    // The fixed-address failure already logged: the retry loop is quiet,
    // one log line per state change.
    let mut last_warned: Option<(String, u16)> = None;

    loop {
        if !shared.is_current(my_gen) || shared.connected.load(Ordering::SeqCst) {
            return;
        }
        let oc = ctx.get_settings().open_connect;

        // 1. A forced target, or the settings address when there is no
        //    search to run: connect to it, without asking.
        let forced = match plan.forced.take() {
            Some(target) => Some(target),
            None if !searchable(&oc) => Some(settings_target(&oc)),
            None => None,
        };
        if let Some(target) = forced {
            let outcome = connect_and_run(&shared, my_gen, &target, cancel_rx.clone()).await;
            match outcome {
                SessionOutcome::Ended { duration, pureplay } => {
                    note_session_end(&backoff, &target, duration, pureplay);
                    last_warned = None;
                    let oc = ctx.get_settings().open_connect;
                    if !oc.auto_connect {
                        // AutoConnect off: an ended session does not start
                        // a new search, whichever target ran. The phase
                        // goes idle.
                        ctx.set_simulator_link(SimulatorLink::default());
                        ctx.set_simulator_choices(Vec::new());
                        return;
                    }
                    if !searchable(&oc) {
                        // A fixed address: keep retrying that address with
                        // the backoff steps, quietly — one log line per
                        // state change, and no scanning.
                        status.set("NOT CONNECTED");
                        ctx.set_simulator_link(SimulatorLink {
                            phase: SimulatorPhase::Looking,
                            label: String::new(),
                        });
                        wait_backoff(&backoff, &target, &mut cancel_rx).await;
                        continue;
                    }
                    fast_until = tokio::time::Instant::now() + FAST_PERIOD;
                    continue;
                }
                SessionOutcome::Failed(e) => {
                    if e != "cancelled" {
                        note_failure(&backoff, &target);
                    }
                    let retry = match plan.mode {
                        SearchMode::Launch { deadline } => tokio::time::Instant::now() < deadline,
                        _ => false,
                    };
                    if retry {
                        sleep(LAUNCH_RETRY).await;
                        continue;
                    }
                    let oc = ctx.get_settings().open_connect;
                    if !searchable(&oc) {
                        // A fixed address (not searchable): AutoConnect on
                        // keeps retrying that address with the backoff
                        // steps — one log line per state change, so only
                        // the first failure of an episode is logged. Off:
                        // one try, then the phase goes idle.
                        if !oc.auto_connect {
                            status.set(if plan.startup {
                                "NOT CONNECTED"
                            } else {
                                "NO SIMULATOR FOUND"
                            });
                            ctx.set_simulator_link(SimulatorLink::default());
                            ctx.set_simulator_choices(Vec::new());
                            return;
                        }
                        if e != "cancelled" && last_warned.as_ref() != Some(&backoff_key(&target)) {
                            ctx.logger.warn(format!(
                                "OpenConnectTCPClient: Failed to connect to {}: {e}",
                                target.label
                            ));
                            last_warned = Some(backoff_key(&target));
                        }
                        status.set("NOT CONNECTED");
                        ctx.set_simulator_link(SimulatorLink {
                            phase: SimulatorPhase::Looking,
                            label: String::new(),
                        });
                        wait_backoff(&backoff, &target, &mut cancel_rx).await;
                        continue;
                    }
                    // A forced target that will not answer: keep looking
                    // when there is a search to run, and give up only for
                    // the one pass (AutoConnect off, or a choice without a
                    // search).
                    if e != "cancelled" {
                        ctx.logger.warn(format!(
                            "OpenConnectTCPClient: Failed to connect to {}: {e}",
                            target.label
                        ));
                    }
                    if matches!(plan.mode, SearchMode::Background) && searchable(&oc) {
                        continue;
                    }
                    status.set(if plan.startup {
                        "NOT CONNECTED"
                    } else {
                        "NO SIMULATOR FOUND"
                    });
                    ctx.set_simulator_link(SimulatorLink::default());
                    ctx.set_simulator_choices(Vec::new());
                    return;
                }
            }
        }

        // 2. Scan the listener table. Blocking work goes to a worker thread.
        let ports = scan_ports_settings(&oc);
        let worker = scanner.clone();
        let mut found = tokio::task::spawn_blocking(move || worker(&ports))
            .await
            .unwrap_or_default();

        // 3. A new listener starts the fast period again.
        let new_listener = found
            .iter()
            .any(|t| !seen_before.iter().any(|seen| seen == t));
        seen_before = found.clone();
        if new_listener {
            fast_until = tokio::time::Instant::now() + FAST_PERIOD;
        }

        // 4. Backoff and the settings choice. The raw list says what is
        //    still listening, before the backoff hides a failed target.
        let raw_found = found.clone();
        found = apply_backoff(&backoff, found, tokio::time::Instant::now());
        found.retain(|t| oc.simulator.matches_found(t.simulator));

        // 5. Launch with Auto: what was already there is ignored until a new
        //    one appears or the deadline ends the wait.
        let eligible = match plan.mode {
            SearchMode::Launch { deadline } if oc.simulator == Simulator::Auto => {
                if baseline.is_none() {
                    baseline = Some(found.iter().map(|t| (t.addr.clone(), t.port)).collect());
                }
                let past = tokio::time::Instant::now() >= deadline;
                found
                    .into_iter()
                    .filter(|t| {
                        past || !baseline
                            .as_ref()
                            .unwrap()
                            .contains(&(t.addr.clone(), t.port))
                    })
                    .collect::<Vec<_>>()
            }
            _ => found,
        };

        // 6. Two scans before anything is believed.
        let scanned = tokio::time::Instant::now();
        let mut confirmed = Vec::new();
        for target in &eligible {
            match first_seen.get(target) {
                Some(first) if scanned.saturating_duration_since(*first) >= CONFIRM_DELAY => {
                    confirmed.push(target.clone());
                }
                // Seen too recently: believe it at the next scan.
                None => {
                    first_seen.insert(target.clone(), scanned);
                }
                Some(_) => {}
            }
        }
        first_seen.retain(|t, _| eligible.contains(t));

        // 7. Decide. The status and the phase follow the decision, and only
        //    change when it does: an idle search stays quiet, the chooser says
        //    so, and neither flickers between scans.
        // A choice holds only while its target is still listening: once the
        // chosen target is gone from the scan results, the choice is released
        // and the search goes on with what is there.
        if let Ok(mut guard) = chosen.lock() {
            if let Some(chosen) = guard.as_ref() {
                if !raw_found.iter().any(|t| t == chosen) {
                    *guard = None;
                }
            }
        }
        let chosen_now = chosen.lock().map(|g| g.clone()).unwrap_or(None);
        // The one chosen earlier in this run reconnects without asking, and
        // only it: a chosen target that is not confirmed yet (waiting for its
        // confirmation scan, or backed off after a refusal) is waited for,
        // never replaced by another simulator. Without a choice, a single
        // confirmed target connects.
        let pick = match chosen_now {
            Some(chosen) => confirmed.iter().find(|t| *t == &chosen).cloned(),
            None => (confirmed.len() == 1).then(|| confirmed[0].clone()),
        };

        if pick.is_none() && confirmed.len() > 1 {
            // Several: publish the list and wait; it keeps updating. The
            // banner is narrow: the short text never gets cut off.
            status.set("CHOOSE A SIMULATOR");
            ctx.set_simulator_link(SimulatorLink {
                phase: SimulatorPhase::Choosing,
                label: String::new(),
            });
            ctx.set_simulator_choices(confirmed.clone());
        } else if pick.is_none() {
            status.set(match plan.mode {
                SearchMode::Launch { .. } => "WAITING FOR THE SIMULATOR TO START",
                _ => "LOOKING FOR SIMULATOR",
            });
            ctx.set_simulator_link(SimulatorLink {
                phase: SimulatorPhase::Looking,
                label: String::new(),
            });
            ctx.set_simulator_choices(Vec::new());
            if let SearchMode::OnePass = plan.mode {
                // A target seen but not confirmed yet gets its second scan
                // before the pass gives up; only nothing seen ends it.
                if first_seen.is_empty() {
                    status.set(if plan.startup {
                        "NOT CONNECTED"
                    } else {
                        "NO SIMULATOR FOUND"
                    });
                    ctx.set_simulator_link(SimulatorLink::default());
                    ctx.set_simulator_choices(Vec::new());
                    return;
                }
            }
        } else {
            ctx.set_simulator_choices(Vec::new());
            if let Some(target) = pick {
                if let Ok(mut guard) = chosen.lock() {
                    *guard = Some(target.clone());
                }
                match connect_and_run(&shared, my_gen, &target, cancel_rx.clone()).await {
                    SessionOutcome::Ended { duration, pureplay } => {
                        note_session_end(&backoff, &target, duration, pureplay);
                        fast_until = tokio::time::Instant::now() + FAST_PERIOD;
                    }
                    SessionOutcome::Failed(e) => {
                        if e != "cancelled" {
                            note_failure(&backoff, &target);
                        }
                        if let SearchMode::OnePass = plan.mode {
                            status.set("NO SIMULATOR FOUND");
                            ctx.set_simulator_link(SimulatorLink::default());
                            ctx.set_simulator_choices(Vec::new());
                            return;
                        }
                    }
                }
            }
        }

        // 9. Sleep to the next tick; missed ticks are skipped, never queued.
        let interval = if tokio::time::Instant::now() < fast_until {
            FAST_SCAN
        } else {
            SLOW_SCAN
        };
        let next = scanned + interval;
        if next > tokio::time::Instant::now() {
            tokio::time::sleep_until(next).await;
        }
    }
}

/// What one attempt to send a Pureplay shot ended with.
enum PureplaySend {
    Sent,
    /// A tournament round may not carry it.
    Refused(&'static str),
    Failed,
}

/// What the payload decision for one shot (or club packet) ended with.
enum ShotPayload {
    /// The JSON to send.
    Send(String),
    /// The shot must not be sent at all; the reason says why.
    Refuse(&'static str),
    /// Serialization failed.
    Failed(serde_json::Error),
}

pub struct OpenConnectManager {
    ctx: SharedContext,
    writer_tx: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    connected: Arc<AtomicBool>,
    connecting: Arc<AtomicBool>,
    conn_gen: Arc<AtomicU64>,
    active_conn: Arc<Mutex<Option<ActiveConnection>>>,
    is_putting: Arc<AtomicBool>,
    is_device_armed: Arc<AtomicBool>,
    last_armed_or_disarmed: Arc<Mutex<Instant>>,
    /// Bumped by every new connection and every session end: a pending
    /// simulator-gone disarm fires only while its sequence still matches.
    disarm_seq: Arc<AtomicU64>,
    last_shot_time: Arc<Mutex<Instant>>,
    relay: OpenConnectRelay,
    /// `(enabled, port)` last handed to the relay. Unrelated settings changes
    /// must not retry (and report) a bind that already failed.
    relay_applied: Option<(bool, u16)>,
    /// Number of the last shot the simulator got, and the connection generation
    /// it went out on.
    last_sent_shot: Option<(i32, u64)>,
    /// What the last OpenAPI status message said, see [`status`].
    status: status::StatusState,
    /// When `status_tick` last ran its full decision.
    last_status_run: Option<Instant>,
    /// The search's worker. Tests inject their own; the real one reads the
    /// OS listener table.
    pub(crate) scanner: Scanner,
    /// The user stopped the search: Connect, Start Simulator, an app
    /// restart, switching the Simulator choice or AutoConnect off-to-on
    /// resume it; AutoConnect on-to-off stops it again. While stopped a
    /// shot must not reconnect.
    stopped: bool,
    /// The target chosen earlier in this run, for reconnects without asking.
    chosen: Arc<Mutex<Option<SimulatorTarget>>>,
    /// A connection the Search Network kept for an address, waiting for the
    /// session that runs on it.
    preconnected: Arc<Mutex<Option<(String, TcpStream)>>>,
    /// The settings values the manager itself writes for a Search Network
    /// pick: the port's named choice plus the fixed address. The settings
    /// change that follows is the pick, not the user — `on_settings_updated`
    /// must not tear the pick's run down for it. Spent with the next
    /// relevant change, matched or not.
    pick_pending: Option<(Simulator, String, u16)>,
    /// The target the last session ran on; reconnects go back to it.
    last_target: Arc<Mutex<Option<SimulatorTarget>>>,
    /// The wire protocol of the running session.
    wire: Arc<AtomicU8>,
    /// Pureplay shot ids of the running session.
    shot_ids: Arc<Mutex<Option<ShotIds>>>,
    /// Wakes the SGO keepalive task when the settings change.
    spoof_wake: watch::Sender<()>,
    spoof_wake_rx: watch::Receiver<()>,
    backoff: BackoffTable,
    /// How many times the search actually changed the status; a test knob.
    status_changes: Arc<AtomicU64>,
    /// The settings snapshot the change detection compares against.
    last_simulator: Simulator,
    last_ip: String,
    last_port: u16,
    last_auto_connect: bool,
}

impl Drop for OpenConnectManager {
    fn drop(&mut self) {
        let prev = self
            .active_conn
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(active) = prev {
            let _ = active.cancel_tx.send(true);
            active.task_handle.abort();
        }
    }
}

impl OpenConnectManager {
    pub fn new(ctx: SharedContext) -> Self {
        let settings = ctx.get_settings();
        let now = Instant::now();
        let relay = OpenConnectRelay::new(ctx.clone());
        let (spoof_wake, spoof_wake_rx) = watch::channel(());
        Self {
            ctx,
            writer_tx: Arc::new(Mutex::new(None)),
            connected: Arc::new(AtomicBool::new(false)),
            connecting: Arc::new(AtomicBool::new(false)),
            conn_gen: Arc::new(AtomicU64::new(0)),
            active_conn: Arc::new(Mutex::new(None)),
            is_putting: Arc::new(AtomicBool::new(false)),
            is_device_armed: Arc::new(AtomicBool::new(false)),
            last_armed_or_disarmed: Arc::new(Mutex::new(now)),
            disarm_seq: Arc::new(AtomicU64::new(0)),
            last_shot_time: Arc::new(Mutex::new(now)),
            relay,
            relay_applied: None,
            last_sent_shot: None,
            status: status::StatusState::default(),
            last_status_run: None,
            scanner: Arc::new(crate::open_connect::discovery::scan),
            stopped: false,
            last_target: Arc::new(Mutex::new(None)),
            chosen: Arc::new(Mutex::new(None)),
            preconnected: Arc::new(Mutex::new(None)),
            pick_pending: None,
            wire: Arc::new(AtomicU8::new(WIRE_OPEN_CONNECT)),
            shot_ids: Arc::new(Mutex::new(None)),
            spoof_wake,
            spoof_wake_rx,
            backoff: Arc::new(Mutex::new(std::collections::HashMap::new())),
            status_changes: Arc::new(AtomicU64::new(0)),
            last_simulator: settings.open_connect.simulator,
            last_ip: settings.open_connect.gs_pro_ip.clone(),
            last_port: settings.open_connect.gs_pro_port,
            last_auto_connect: settings.open_connect.auto_connect,
        }
    }

    fn session_shared(&self) -> SessionShared {
        SessionShared {
            ctx: self.ctx.clone(),
            writer_tx: self.writer_tx.clone(),
            connected: self.connected.clone(),
            connecting: self.connecting.clone(),
            conn_gen: self.conn_gen.clone(),
            active_conn: self.active_conn.clone(),
            is_putting: self.is_putting.clone(),
            is_device_armed: self.is_device_armed.clone(),
            last_armed_or_disarmed: self.last_armed_or_disarmed.clone(),
            disarm_seq: self.disarm_seq.clone(),
            last_shot_time: self.last_shot_time.clone(),
            relay: self.relay.clone(),
            last_target: self.last_target.clone(),
            wire: self.wire.clone(),
            shot_ids: self.shot_ids.clone(),
            spoof_wake: self.spoof_wake_rx.clone(),
            preconnected: self.preconnected.clone(),
        }
    }

    fn store_active_connection(
        &self,
        my_gen: u64,
        cancel_tx: watch::Sender<bool>,
        task_handle: AbortHandle,
    ) {
        let prev = {
            let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            if self.conn_gen.load(Ordering::SeqCst) != my_gen {
                let _ = cancel_tx.send(true);
                task_handle.abort();
                return;
            }
            guard.replace(ActiveConnection {
                cancel_tx,
                task_handle,
            })
        };
        if let Some(old) = prev {
            let _ = old.cancel_tx.send(true);
            old.task_handle.abort();
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn wire_protocol(&self) -> Wire {
        if self.wire.load(Ordering::SeqCst) == WIRE_PUREPLAY {
            Wire::Pureplay
        } else {
            Wire::OpenConnect
        }
    }

    /// Start or stop the relay to match the current settings.
    pub fn sync_relay(&mut self) {
        let oc = self.ctx.get_settings().open_connect;
        let wanted = (oc.enable_api_relay, oc.api_relay_port);
        if self.relay_applied == Some(wanted) {
            return;
        }
        self.relay_applied = Some(wanted);
        if oc.enable_api_relay {
            self.relay.start(oc.api_relay_port);
        } else {
            self.relay.stop();
        }
    }

    pub fn stop_relay(&self) {
        self.relay.stop();
    }

    /// The Connect button: clear a stop and follow the settings.
    pub fn connect(&mut self) {
        self.stopped = false;
        self.begin(SearchMode::Background, false);
    }

    /// The startup one-shot: never blocks the caller, and a failure only
    /// reports `NOT CONNECTED` (the simulator may simply not be running yet).
    /// With AutoConnect on it is the background search; with it off, one
    /// pass at most.
    pub fn connect_at_startup(&mut self) {
        if !self.connecting.load(Ordering::SeqCst) {
            self.begin(SearchMode::Background, true);
        }
    }

    /// Keep trying until the simulator, which was just launched, accepts the
    /// connection. Replaces an attempt that is already running.
    pub fn connect_when_ready(&mut self, patience: Duration) {
        self.stopped = false;
        self.start_search_task(SearchPlan {
            mode: SearchMode::Launch {
                deadline: tokio::time::Instant::now() + patience,
            },
            forced: None,
            startup: false,
        });
    }

    /// Connect to one of the simulators the search found.
    pub fn choose(&mut self, target: SimulatorTarget) {
        if self.is_connected() {
            return;
        }
        self.stopped = false;
        if let Ok(mut guard) = self.chosen.lock() {
            *guard = Some(target.clone());
        }
        if let Ok(mut guard) = self.last_target.lock() {
            *guard = Some(target.clone());
        }
        self.start_search_task(SearchPlan {
            mode: self.forced_search_mode(),
            forced: Some(target),
            startup: false,
        });
    }

    /// The search mode a forced run gets: the setting decides. With
    /// AutoConnect off a run is one pass — it never searches forever —
    /// while the chosen or last target is connected first either way.
    fn forced_search_mode(&self) -> SearchMode {
        if self.ctx.get_settings().open_connect.auto_connect {
            SearchMode::Background
        } else {
            SearchMode::OnePass
        }
    }

    /// Keeps a connection the Search Network made, for the session that runs
    /// on `addr` next: GSPro accepts exactly one connection, so the socket
    /// the scan made is the socket the session runs on. A later session to
    /// another address connects by address as usual; the kept socket is
    /// dropped when it is replaced or never used.
    pub fn install_preconnected(&mut self, addr: String, stream: TcpStream) {
        let mut guard = self.preconnected.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((addr, stream));
    }

    /// The Search Network pick: these are the settings values the backend
    /// writes next (the port's named choice plus the fixed address), so the
    /// `SettingsUpdated` that follows is the pick itself, not a user change.
    /// The forced run [`choose`](Self::choose) started connects on the kept
    /// socket; the settings change must not tear it down.
    pub fn note_settings_pick(&mut self, simulator: Simulator, addr: String, port: u16) {
        self.pick_pending = Some((simulator, addr, port));
    }

    /// Stop looking for a simulator, like a disconnect.
    pub fn cancel_choice(&mut self) {
        self.disconnect();
    }

    fn begin(&mut self, mode: SearchMode, startup: bool) {
        if self.is_connected() {
            return;
        }
        let oc = self.ctx.get_settings().open_connect;
        // Without AutoConnect a background search becomes one pass.
        let mode = if matches!(mode, SearchMode::Background) && !oc.auto_connect {
            SearchMode::OnePass
        } else {
            mode
        };
        self.start_search_task(SearchPlan {
            mode,
            forced: None,
            startup,
        });
    }

    fn start_search_task(&mut self, plan: SearchPlan) {
        let my_gen = {
            let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            if self.connected.load(Ordering::SeqCst) {
                return;
            }
            // Replace whatever ran before, under the lock.
            if let Some(old) = guard.take() {
                let _ = old.cancel_tx.send(true);
                old.task_handle.abort();
            }
            self.connecting.store(true, Ordering::SeqCst);
            self.conn_gen.fetch_add(1, Ordering::SeqCst) + 1
        };
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let shared = self.session_shared();
        let task = tokio::spawn(run_search(
            shared,
            my_gen,
            plan,
            self.scanner.clone(),
            self.backoff.clone(),
            self.chosen.clone(),
            self.status_changes.clone(),
            cancel_rx,
        ));
        self.store_active_connection(my_gen, cancel_tx, task.abort_handle());
    }

    pub fn disconnect(&mut self) {
        // The user's Disconnect: if the simulator armed the unit, disarm it
        // at once — the same rule as the grace path (a manual ARM is never
        // overridden), without the waiting. Any pending grace is cancelled.
        let simulator_armed = self.ctx.read_ui(|ui| ui.simulator_armed);
        let unit_armed = self.ctx.monitor_status().is_some_and(|s| s.armed);
        self.disarm_seq.fetch_add(1, Ordering::SeqCst);
        if simulator_armed {
            // The simulator's arm ends with the connection: any pending
            // post-shot re-arm is withdrawn too, or the unit would come back
            // armed with the simulator gone.
            self.ctx.send(MonitorCommand::CancelPendingArm);
        }
        if gone_disarms(simulator_armed, unit_armed) {
            self.ctx
                .logger
                .info("Simulator disconnected: disarming the launch monitor.");
            self.ctx.send(MonitorCommand::Disarm);
        }
        let prev = {
            let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            self.conn_gen.fetch_add(1, Ordering::SeqCst);
            self.connected.store(false, Ordering::SeqCst);
            self.connecting.store(false, Ordering::SeqCst);
            self.is_device_armed.store(false, Ordering::SeqCst);
            self.is_putting.store(false, Ordering::SeqCst);
            self.ctx.take_simulator_ready_dropped();
            self.ctx.update_ui(|ui| {
                ui.status_sent_at = None;
                ui.shot_gate.reset();
            });
            // The choice ends with the connection: a fresh search starts
            // clean instead of waiting for the old target.
            if let Ok(mut chosen) = self.chosen.lock() {
                *chosen = None;
            }
            // The connection a search kept for the pick ends here too:
            // the socket closes instead of holding the simulator's one
            // connection slot until it is replaced or never used.
            if let Ok(mut pre) = self.preconnected.lock() {
                *pre = None;
            }
            self.ctx.set_simulator_port(None);
            self.ctx.set_simulator(None);
            self.ctx.set_pureplay_session(false);
            self.ctx.set_pureplay_target(false);
            self.ctx.set_pureplay_markerless(false);
            if let Ok(mut w) = self.writer_tx.lock() {
                *w = None;
            }
            guard.take()
        };
        if let Some(active) = prev {
            let _ = active.cancel_tx.send(true);
            active.task_handle.abort();
        }
        // The search stops until Connect, Start Simulator, a restart,
        // switching the Simulator choice or AutoConnect off-to-on.
        self.stopped = true;
        // A disconnect ends a tournament round.
        self.ctx.tournament_round_ended();
        self.ctx.set_simulator_choices(Vec::new());
        self.ctx.set_simulator_link(SimulatorLink::default());
        self.ctx.logger.info("Disconnected from server.");
        self.ctx.set_gspro_status("DISCONNECTED");
    }

    /// Another launch monitor took over: pass on the ARM the simulator already
    /// asked for. The simulator's next message may arm it again, in case the
    /// new one is not connected yet and cannot remember this.
    pub fn rearm_monitor(&self) {
        // The old monitor's bookkeeping is gone; a remembered ready named
        // it, so it goes too.
        self.ctx.take_simulator_ready_dropped();
        if self.is_device_armed.swap(false, Ordering::SeqCst) {
            self.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        }
    }

    /// OpenAPI status: send the unit's readiness when it changed (called by
    /// the backend a few times a second). Nothing goes to Pureplay, to a
    /// simulator that is not connected over OpenConnect, or with the setting
    /// off; a throttled change goes out on a later call.
    pub fn status_tick(&mut self) {
        // The backend calls this often so a staged second packet goes on
        // time; the rest of the decision runs at the old pace.
        let tick_now = Instant::now();
        if !self.status.second_owed()
            && self
                .last_status_run
                .is_some_and(|at| tick_now.saturating_duration_since(at) < STATUS_PACE)
        {
            return;
        }
        self.last_status_run = Some(tick_now);
        if !self.is_connected() || self.wire_protocol() != Wire::OpenConnect {
            self.status.reset();
            // Only when set: this runs every 200 ms while disconnected.
            if self.ctx.read_ui(|ui| ui.status_sent_at).is_some() {
                self.ctx.update_ui(|ui| ui.status_sent_at = None);
            }
            return;
        }
        let settings = self.ctx.get_settings();
        let wait = self.ctx.simulator_readiness();
        let pretend_sgo = settings.open_connect.pretend_sgo;
        let policy = status_policy(&self.ctx, pretend_sgo);
        let Some(message) = status::plan(&status::StatusInputs {
            policy,
            open_api_status: settings.open_connect.open_api_status,
            include_ball_detected: settings.open_connect.open_api_include_ball_detected,
            pretend_sgo,
            tournament: self.ctx.tournament_active(),
            pureplay: self.ctx.pureplay_simulator_active(),
            // A driver that never reports readiness gets no status messages:
            // the simulator keeps the pre-feature behaviour.
            readiness_reported: self.ctx.readiness_reported(),
            wait: &wait,
        }) else {
            self.status.reset();
            return;
        };
        let generation = self.conn_gen.load(Ordering::SeqCst);
        let now = Instant::now();
        let (gate_open, second_gate_open) = self
            .ctx
            .read_ui(|ui| (ui.shot_gate.open(now), ui.shot_gate.open_for_second(now)));
        let Some(packet) = status::decide(
            &mut self.status,
            policy,
            generation,
            message.fields,
            gate_open,
            second_gate_open,
            now,
        ) else {
            return;
        };
        let Some(json) = status::json_for(packet.fields, pretend_sgo, packet.heartbeat) else {
            return;
        };
        if self.send_raw_json(&json) {
            status::commit(&mut self.status, &packet, generation, now);
            self.ctx.update_ui(|ui| ui.status_sent_at = Some(now));
            // In line with the answers: a 200 answering this must not stand
            // in for a shot's answer.
            note_status_sent(&self.ctx, now);
            self.ctx.logger.debug(format!(
                "OpenConnectTCPClient: status sent ({:?}, ready={}, ball={}, heartbeat={})",
                packet.kind,
                packet.fields.0,
                packet
                    .fields
                    .1
                    .map_or("omitted".to_string(), |b| b.to_string()),
                packet.heartbeat
            ));
        }
    }

    /// The mock tester's helper: send one status message with exactly these
    /// values, at once. Still never to Pureplay.
    pub fn send_status_now(&mut self, ready: bool, ball_detected: Option<bool>) {
        if self.ctx.pureplay_simulator_active() || !self.is_connected() {
            return;
        }
        let pretend = self.ctx.get_settings().open_connect.pretend_sgo;
        let json = if pretend {
            build_sgo_keepalive_status(ready, ball_detected)
        } else {
            match build_status_message(0, ready, ball_detected, true) {
                Ok(json) => json,
                Err(_) => return,
            }
        };
        if self.send_raw_json(&json) {
            let now = Instant::now();
            self.ctx.update_ui(|ui| ui.status_sent_at = Some(now));
            note_status_sent(&self.ctx, now);
            self.ctx.logger.debug(format!(
                "OpenConnectTCPClient: status sent now (ready={ready}, ball={})",
                ball_detected.map_or("omitted".to_string(), |b| b.to_string())
            ));
        }
    }

    /// The unit's link went down: its armed bookkeeping and any remembered
    /// simulator ready are stale - a new session starts clean.
    pub fn unit_link_ended(&self) {
        self.is_device_armed.store(false, Ordering::SeqCst);
        self.ctx.take_simulator_ready_dropped();
    }

    /// The unit reports disarmed: the armed flag goes, so a simulator ready
    /// that arrives now can arm it again. The remembered ready stays: it
    /// names the simulator's ask, not the unit's state.
    ///
    /// The simulator's arm hold survives this: the 2008 before the auto re-arm
    /// is the unit's own state, not the simulator letting go. Clearing the hold
    /// (or bumping the sequence to cancel a pending simulator-gone grace) here
    /// left the unit armed with the game gone — after the first shot the hold
    /// was gone for good, so a session end spawned no grace and a Disconnect
    /// had nothing to disarm. The hold ends only on a user disarm, a manual
    /// ARM, a round end, a disconnect or a reconnect.
    pub fn unit_disarmed(&self) {
        self.is_device_armed.store(false, Ordering::SeqCst);
    }

    pub fn on_settings_updated(&mut self) {
        self.sync_relay();
        let _ = self.spoof_wake.send(());
        let oc = self.ctx.get_settings().open_connect;
        let relevant = oc.simulator != self.last_simulator
            || oc.gs_pro_ip != self.last_ip
            || oc.gs_pro_port != self.last_port;
        let auto_now = oc.auto_connect;
        let auto_was = self.last_auto_connect;
        self.last_simulator = oc.simulator;
        self.last_ip = oc.gs_pro_ip.clone();
        self.last_port = oc.gs_pro_port;
        self.last_auto_connect = auto_now;

        if relevant {
            let was_active = self.is_connected() || self.connecting.load(Ordering::SeqCst);
            // A Search Network pick writes its own fixed address (choice,
            // address and port at once): the forced run `choose` started is
            // already connecting on the kept socket, and this write must
            // not tear it down. The marker covers exactly one relevant
            // change, matched or not; a pick on an existing connection is
            // not it, so that still switches.
            let pick_running = self.pick_pending.as_ref().is_some_and(|(sim, addr, port)| {
                *sim == oc.simulator && *addr == oc.gs_pro_ip && *port == oc.gs_pro_port
            }) && !self.is_connected();
            self.pick_pending = None;
            if !pick_running && (was_active || self.stopped) {
                // Disconnect and follow the new choice. A stopped search
                // resumes too: the settings moved on, so the search starts
                // again on them.
                self.disconnect();
                self.stopped = false;
                self.begin(SearchMode::Background, false);
            }
            // Otherwise a running search reads the settings every scan and
            // follows on its own; the next connect uses the new settings.
        } else if auto_now != auto_was {
            if auto_now {
                // AutoConnect switched from off to on: look again, even
                // while the search is stopped.
                self.stopped = false;
                self.begin(SearchMode::Background, false);
            } else if !self.is_connected() && !self.stopped {
                // AutoConnect switched from on to off: the search stops. An
                // existing connection stays.
                self.disconnect();
            }
        }
    }

    /// The retry after a failed send: a forced search back to the target the
    /// last session ran on, waited for a bounded time. A shot never
    /// reconnects while the search is stopped or the user is choosing, and
    /// never to a simulator the app has not been on yet. Returns whether a
    /// connection is up when it returns; the caller encodes the shot for the
    /// wire that is connected then.
    async fn reconnect_for_send(&mut self) -> bool {
        if self.is_connected() {
            return true;
        }
        if self.stopped {
            return false;
        }
        if self.ctx.snapshot().simulator_link.phase == SimulatorPhase::Choosing {
            return false;
        }
        let Some(target) = self
            .last_target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return false;
        };
        // The forced search takes over from whatever runs and goes straight
        // back to the target; the shot waits for it, bounded. The mode
        // follows AutoConnect: off, the run is one pass, never a search
        // that outlives the shot.
        self.start_search_task(SearchPlan {
            mode: self.forced_search_mode(),
            forced: Some(target),
            startup: false,
        });
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT + Duration::from_millis(500);
        while tokio::time::Instant::now() < deadline {
            if self.is_connected() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.is_connected()
    }

    /// Records a shot that could not go out, after the reconnect failed.
    fn note_send_failed(&mut self, msg: &OpenConnectApiMessage) {
        self.ctx.logger.error("Second attempt failed...");
        self.ctx
            .record_shot(shot_record_from_msg(msg, &self.ctx, RESULT_FAIL));
        self.ctx
            .set_gspro_status("DISCONNECTED, FAILED TO SEND SHOT");
    }

    /// No simulator was ever picked or connected: the shot is kept in the
    /// history as not sent, with one quiet line — no error, no "second
    /// attempt" and no FAILED status, since a reconnect cannot help.
    fn note_not_sent(&mut self, msg: &OpenConnectApiMessage) {
        self.ctx
            .logger
            .info("Shot not sent: no simulator connected");
        self.ctx
            .record_shot(shot_record_from_msg(msg, &self.ctx, RESULT_FAIL));
    }

    /// Whether a simulator was ever picked or connected to, so a send failure
    /// knows whether a reconnect can ever help.
    fn has_send_target(&self) -> bool {
        self.last_target
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn send_raw_json(&self, json: &str) -> bool {
        self.send_bytes(json.as_bytes())
    }

    fn send_bytes(&self, bytes: &[u8]) -> bool {
        let tx_opt = self.writer_tx.lock().ok().and_then(|g| g.clone());
        let Some(tx) = tx_opt else {
            return false;
        };
        match tx.try_send(bytes.to_vec()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.ctx
                    .logger
                    .warn("OpenConnectTCPClient: Outgoing write queue full; dropping payload.");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    fn send_frame(&self, bytes: &[u8]) -> bool {
        self.send_bytes(bytes)
    }

    /// Second part of a shot whose ball data went out on its own: pass it on to
    /// the simulator and add it to the stored shot.
    async fn send_club_data(&self, msg: OpenConnectApiMessage) {
        let number = msg.shot_number;
        if self.wire_protocol() == Wire::Pureplay {
            // The club frame of the shot that went out earlier, with the
            // same ShotId.
            let frame = {
                let guard = self.shot_ids.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .and_then(|ids| ids.id_of(number))
                    .and_then(|id| {
                        pp_session::encode_late_club(&msg, id, self.ctx.tournament_locked())
                    })
            };
            let this_connection = self.conn_gen.load(Ordering::SeqCst);
            match frame {
                Some(frame) if self.last_sent_shot == Some((number, this_connection)) => {
                    if self.send_frame(&frame) {
                        self.ctx
                            .logger
                            .info(format!("Club data of shot #{number} sent to the simulator"));
                    } else {
                        self.ctx.logger.warn(format!(
                            "OpenConnectTCPClient: Club data of shot #{number} could not be sent"
                        ));
                    }
                }
                _ => {
                    self.ctx.logger.info(format!(
                        "OpenConnectTCPClient: Club data of shot #{number} only stored - the \
                         simulator did not get its ball data"
                    ));
                }
            }
            if let Some(club) = msg.club_data {
                // Reads the stored shots.
                let ctx = self.ctx.clone();
                let _ =
                    tokio::task::spawn_blocking(move || ctx.attach_club_data(number, &club)).await;
            }
            return;
        }

        let payload = match self.club_payload(&msg) {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                // Pureplay over OpenConnect: nothing measured in the
                // packet, so it says nothing and does not go.
                self.ctx.logger.info(format!(
                    "Pureplay (OpenConnect): club data of shot #{number} not sent - \
                     no measured club value; OpenConnect cannot mark estimates"
                ));
                if let Some(club) = msg.club_data {
                    // Reads the stored shots.
                    let ctx = self.ctx.clone();
                    let _ =
                        tokio::task::spawn_blocking(move || ctx.attach_club_data(number, &club))
                            .await;
                }
                return;
            }
            Err(e) => {
                self.ctx.logger.error(format!(
                    "OpenConnectTCPClient: Failed to serialize club data of shot #{number}: {e}"
                ));
                return;
            }
        };
        // Useless to a simulator that does not have the ball, and one that gets
        // SGO packets would take it for another shot. The format that matters
        // is the one the shot actually used: Tournament Mode switches a
        // PretendSquareGolf shot to the normal format.
        let this_connection = self.conn_gen.load(Ordering::SeqCst);
        let pretend_sgo =
            self.ctx.get_settings().open_connect.pretend_sgo && !self.ctx.tournament_active();
        if self.last_sent_shot != Some((number, this_connection)) || pretend_sgo {
            self.ctx.logger.info(format!(
                "OpenConnectTCPClient: Club data of shot #{number} only stored - the simulator \
                 did not get its ball data"
            ));
        } else if self.send_raw_json(&payload) {
            self.ctx
                .logger
                .info(format!("Club data of shot #{number} sent to the simulator"));
            self.ctx
                .logger
                .debug(format!("Sent club payload: {payload}"));
        } else {
            self.ctx.logger.warn(format!(
                "OpenConnectTCPClient: Club data of shot #{number} could not be sent"
            ));
        }

        if let Some(club) = msg.club_data {
            // Reads the stored shots.
            let ctx = self.ctx.clone();
            let _ = tokio::task::spawn_blocking(move || ctx.attach_club_data(number, &club)).await;
        }
    }

    /// The JSON payload of one shot for the connected simulator. Pureplay
    /// over OpenConnect gets the filtered payload: the JSON cannot mark a
    /// value as estimated, so every unmeasured value is left out and a shot
    /// without a measured ball speed or launch direction does not go at all
    /// (the Pureplay Connect recorded-round rule). The detection is the one
    /// the always-on blocks use, so the two agree. Every other simulator
    /// keeps the format as it always was.
    fn shot_payload(&self, msg: &OpenConnectApiMessage, pretend_sgo: bool) -> ShotPayload {
        if !self.ctx.pureplay_simulator_active() {
            return match msg.build_payload(pretend_sgo) {
                Ok(p) => ShotPayload::Send(p),
                Err(e) => ShotPayload::Failed(e),
            };
        }
        match msg.pureplay_oc_json() {
            None => ShotPayload::Refuse(
                "the ball speed or launch direction is not measured; \
                 OpenConnect cannot mark estimates",
            ),
            Some(Ok(p)) => ShotPayload::Send(p),
            Some(Err(e)) => ShotPayload::Failed(e),
        }
    }

    fn resolve_shot_payload(
        &self,
        msg: &OpenConnectApiMessage,
        pretend_sgo: bool,
    ) -> Option<String> {
        match self.shot_payload(msg, pretend_sgo) {
            ShotPayload::Send(p) => Some(p),
            ShotPayload::Refuse(reason) => {
                // Pureplay over OpenConnect: the shot must not go. One
                // line says why; the shot is recorded as not sent.
                self.ctx.logger.info(format!(
                    "Pureplay (OpenConnect): shot #{} not sent - {reason}",
                    msg.shot_number
                ));
                self.ctx
                    .record_shot(shot_record_from_msg(msg, &self.ctx, RESULT_FAIL));
                if self.is_connected() {
                    self.ctx.set_gspro_status("CONNECTED, SHOT NOT SENT");
                }
                None
            }
            ShotPayload::Failed(e) => {
                self.ctx.logger.error(format!(
                    "OpenConnectTCPClient: Failed to serialize shot payload: {e}"
                ));
                self.ctx
                    .record_shot(shot_record_from_msg(msg, &self.ctx, RESULT_FAIL));
                None
            }
        }
    }

    /// The JSON payload of one club-only packet for the connected
    /// simulator: the filtered payload for Pureplay over OpenConnect (a
    /// packet with nothing measured in it says nothing and does not go —
    /// `Ok(None)`), the normal format everywhere else.
    fn club_payload(
        &self,
        msg: &OpenConnectApiMessage,
    ) -> Result<Option<String>, serde_json::Error> {
        if !self.ctx.pureplay_simulator_active() {
            return msg.to_json().map(Some);
        }
        match msg.pureplay_oc_json() {
            None => Ok(None),
            Some(r) => r.map(Some),
        }
    }

    pub async fn send_shot_data(&mut self, msg: OpenConnectApiMessage) {
        crate::shot_timing::stamp(&self.ctx.logger, "client-send-start");
        if msg.is_club_only() {
            return self.send_club_data(msg).await;
        }
        let ball_speed = msg.ball_data.as_ref().map(|b| b.speed).unwrap_or(0.0);
        if !ball_speed.is_finite() || ball_speed <= 0.0 {
            self.ctx.logger.warn(format!(
                "OpenConnectTCPClient: Ignoring invalid/non-positive ball speed ({ball_speed}); marking LM misread."
            ));
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_FAIL));
            if self.is_connected() {
                self.ctx
                    .set_gspro_status("CONNECTED, SHOT NOT READ, HIT AGAIN");
            }
            return;
        }

        // The Pureplay wire filters by provenance when Tournament Mode is
        // active; the OpenConnect JSON goes out as it always did — except to
        // a Pureplay simulator, where the JSON cannot mark estimates and
        // every unmeasured value is left out (below).
        if self.wire_protocol() == Wire::Pureplay {
            return self.send_pureplay_shot(msg).await;
        }

        let settings = self.ctx.get_settings();
        // OpenAPI status: the shot carries the ball state (never held back).
        let mut msg = msg;
        if !self.is_putting.load(Ordering::SeqCst) {
            status::apply_to_shot(
                &mut msg,
                settings.open_connect.open_api_status,
                settings.open_connect.open_api_include_ball_detected,
                status_policy(&self.ctx, settings.open_connect.pretend_sgo),
                self.ctx.pureplay_simulator_active(),
                self.ctx.shot_readiness().as_ref(),
            );
        }
        // PretendSquareGolf invents values: while Tournament Mode is active
        // the normal format goes out instead, and the keepalive stays paused.
        let pretend_sgo = settings.open_connect.pretend_sgo && !self.ctx.tournament_active();
        let Some(payload) = self.resolve_shot_payload(&msg, pretend_sgo) else {
            return;
        };
        self.ctx
            .logger
            .debug(format!("Sending shot payload: {payload}"));

        if self.send_raw_json(&payload) {
            crate::shot_timing::enqueued(&self.ctx.logger);
            self.ctx.logger.info(format!(
                "message successfully sent! (shot #{} written to the simulator)",
                msg.shot_number
            ));
            self.ctx
                .update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
            self.remember_sent(&msg);
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_SUCCESS));
            self.ctx.set_gspro_status("CONNECTED, SHOT SENT!");
            return;
        }

        if !self.is_connected() && !self.has_send_target() {
            // Nothing was ever picked or connected: one quiet line instead of
            // a warn plus a "second attempt" that can never succeed.
            self.note_not_sent(&msg);
            return;
        }
        self.ctx
            .logger
            .warn("Error sending message: Going to attempt a connection with the simulator");
        if !self.reconnect_for_send().await {
            self.note_send_failed(&msg);
            return;
        }
        if self.wire_protocol() == Wire::Pureplay {
            // The reconnect landed on a Pureplay target: the shot goes out
            // on that wire instead of the JSON one.
            return self.send_pureplay_shot(msg).await;
        }
        // Reconnect may have landed on a different target (such as Pureplay
        // over OpenConnect): rebuild the payload against the active target.
        let pretend_sgo =
            self.ctx.get_settings().open_connect.pretend_sgo && !self.ctx.tournament_active();
        let Some(payload) = self.resolve_shot_payload(&msg, pretend_sgo) else {
            return;
        };

        if self.send_raw_json(&payload) {
            self.ctx.logger.info("Second attempt worked!");
            // The shot awaits its answer on this connection too, like the
            // first attempt's.
            self.ctx
                .update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
            self.remember_sent(&msg);
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_SUCCESS));
            self.ctx.set_gspro_status("CONNECTED, SHOT SENT!");
        } else {
            self.note_send_failed(&msg);
        }
    }

    /// One shot on the Pureplay wire. The flag is re-checked at the moment
    /// of sending, so a shot queued before the switch is filtered as well.
    async fn send_pureplay_shot(&mut self, msg: OpenConnectApiMessage) {
        match self.try_send_pureplay_shot(&msg) {
            PureplaySend::Sent => return,
            PureplaySend::Refused(reason) => {
                self.ctx
                    .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_FAIL));
                self.ctx
                    .show_snackbar(format!("Tournament Mode: shot not sent - {reason}"), 6);
                if self.is_connected() {
                    self.ctx.set_gspro_status("CONNECTED, SHOT NOT SENT");
                }
                return;
            }
            PureplaySend::Failed => {}
        }

        if !self.is_connected() && !self.has_send_target() {
            self.note_not_sent(&msg);
            return;
        }
        self.ctx
            .logger
            .warn("Error sending message: Going to attempt a connection with the simulator");
        if !self.reconnect_for_send().await {
            self.note_send_failed(&msg);
            return;
        }
        if self.wire_protocol() != Wire::Pureplay {
            // The reconnect landed on an OpenConnect target: the shot goes
            // out as JSON instead of the Pureplay wire — the filtered
            // payload when that target is the Pureplay one.
            let pretend_sgo =
                self.ctx.get_settings().open_connect.pretend_sgo && !self.ctx.tournament_active();
            let payload = match self.shot_payload(&msg, pretend_sgo) {
                ShotPayload::Refuse(reason) => {
                    self.ctx.logger.info(format!(
                        "Pureplay (OpenConnect): shot #{} not sent - {reason}",
                        msg.shot_number
                    ));
                    self.ctx
                        .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_FAIL));
                    if self.is_connected() {
                        self.ctx.set_gspro_status("CONNECTED, SHOT NOT SENT");
                    }
                    return;
                }
                ShotPayload::Failed(e) => {
                    self.ctx.logger.error(format!(
                        "OpenConnectTCPClient: Failed to serialize shot payload: {e}"
                    ));
                    None
                }
                ShotPayload::Send(p) => Some(p),
            };
            let sent = match payload {
                Some(payload) => self.send_raw_json(&payload),
                None => false,
            };
            if sent {
                self.ctx.logger.info("Second attempt worked!");
                self.ctx
                    .update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
                self.remember_sent(&msg);
                self.ctx
                    .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_SUCCESS));
                self.ctx.set_gspro_status("CONNECTED, SHOT SENT!");
            } else {
                self.note_send_failed(&msg);
            }
            return;
        }

        match self.try_send_pureplay_shot(&msg) {
            PureplaySend::Sent => {
                self.ctx.logger.info("Second attempt worked!");
            }
            PureplaySend::Refused(reason) => {
                self.ctx
                    .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_FAIL));
                self.ctx
                    .show_snackbar(format!("Tournament Mode: shot not sent - {reason}"), 6);
                if self.is_connected() {
                    self.ctx.set_gspro_status("CONNECTED, SHOT NOT SENT");
                }
            }
            PureplaySend::Failed => {
                self.ctx.logger.error("Second attempt failed...");
                self.ctx
                    .record_shot(shot_record_from_msg(&msg, &self.ctx, RESULT_FAIL));
                self.ctx
                    .set_gspro_status("DISCONNECTED, FAILED TO SEND SHOT");
            }
        }
    }

    /// Encode and send one shot's Pureplay frames, without recording it.
    fn try_send_pureplay_shot(&mut self, msg: &OpenConnectApiMessage) -> PureplaySend {
        // A recorded round takes measured values only; a normal round keeps
        // everything and marks the estimates.
        let tournament = self.ctx.tournament_locked();
        let encoded = {
            let mut guard = self.shot_ids.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                None => return PureplaySend::Failed,
                Some(ids) => {
                    let shot_id = ids.next_id(msg.shot_number);
                    if self.ctx.pureplay_markerless() {
                        // The host announced a markerless ball: spin is at
                        // best an estimate, whatever the ball setting says.
                        pp_session::encode_shot(
                            &pp_session::with_markerless_spin(msg),
                            shot_id,
                            tournament,
                        )
                    } else {
                        pp_session::encode_shot(msg, shot_id, tournament)
                    }
                }
            }
        };
        let frames = match encoded {
            Ok(frames) => frames,
            Err(pp_session::Refused(reason)) => return PureplaySend::Refused(reason),
        };
        if !self.send_frame(&frames.ball) {
            return PureplaySend::Failed;
        }
        if let Some(club) = &frames.club {
            if !self.send_frame(club) {
                self.ctx.logger.warn(
                    "OpenConnectTCPClient: Club frame could not be sent; the ball data went out",
                );
            }
        }
        self.ctx.logger.info("message successfully sent!");
        self.remember_sent(msg);
        self.ctx
            .record_shot(shot_record_from_msg(msg, &self.ctx, RESULT_SUCCESS));
        self.ctx.set_gspro_status("CONNECTED, SHOT SENT!");
        // The host acknowledges with SetDetect(0); note the time now.
        if let Ok(mut last) = self.last_shot_time.lock() {
            *last = Instant::now();
        }
        PureplaySend::Sent
    }

    fn remember_sent(&mut self, msg: &OpenConnectApiMessage) {
        self.last_sent_shot = Some((msg.shot_number, self.conn_gen.load(Ordering::SeqCst)));
    }

    pub fn relay_outgoing_message(&mut self, json: String) {
        if json.trim().is_empty() {
            return;
        }
        self.relay.set_last_message(json.clone());
        self.ctx.logger.debug("Relaying message to GSPro:");
        self.ctx.logger.debug(&json);
        let mut relayed_shot = false;
        let mut parsed = false;
        if let Ok(msg) = serde_json::from_str::<OpenConnectApiMessage>(&json) {
            parsed = true;
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, RELAYED_RESULT));
            relayed_shot = msg.has_shot_data();
            if self.wire_protocol() == Wire::Pureplay {
                // A relay client's shot goes out as Pureplay frames; its
                // values are estimates, the default provenance.
                match self.try_send_pureplay_shot(&msg) {
                    PureplaySend::Sent => {}
                    PureplaySend::Refused(reason) => {
                        self.ctx.logger.warn(format!(
                            "OpenConnectServer: relay shot not sent to Pureplay: {reason}"
                        ));
                    }
                    PureplaySend::Failed => {}
                }
                return;
            }
        }
        if self.send_raw_json(&json) {
            // A relayed shot is a shot: its answer must find the gate
            // awaiting, like one of our own, or its 200 would never ack.
            // A relayed status-like message is in line too: GSPro answers
            // those 1:1 as well.
            let kind = if relayed_shot {
                Some(status::InFlight::Shot)
            } else if parsed {
                Some(status::InFlight::Status)
            } else {
                None
            };
            if let Some(kind) = kind {
                let acks = simulator_acks_status(&self.ctx);
                self.ctx.update_ui(|ui| match kind {
                    status::InFlight::Shot => ui.shot_gate.shot_sent(Instant::now()),
                    status::InFlight::Status if acks => ui.shot_gate.status_sent(Instant::now()),
                    status::InFlight::Status => {}
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::discovery::FoundSimulator;
    use super::super::protocol::{BallData, ClubData, Provenance, ShotProvenance};
    use super::*;
    use crate::state::{BackendCommand, RelayStatus};
    use tokio::net::TcpListener;

    fn test_ctx() -> (
        crate::testdirs::TempDirGuard,
        SharedContext,
        mpsc::UnboundedReceiver<BackendCommand>,
    ) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        // The guard is returned first so callers bind it first: it drops
        // last, after the context that uses the folder.
        let guard = crate::testdirs::TempDirGuard::new("oc-test");
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), cmd_tx);
        (guard, ctx, cmd_rx)
    }

    fn target(port: u16, simulator: FoundSimulator, label: &str) -> SimulatorTarget {
        SimulatorTarget {
            simulator,
            label: label.to_string(),
            addr: "127.0.0.1".to_string(),
            port,
            owner_pid: 0,
        }
    }

    /// A connection the remote host closed — a reset, an abort or an EOF, like
    /// Windows error 10054 "forcibly closed by the remote host" — is a normal
    /// end of a session, told at warn; every other socket error stays an error.
    #[test]
    fn a_connection_the_remote_host_closed_is_not_an_error() {
        use std::io::ErrorKind;
        for kind in [
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::UnexpectedEof,
        ] {
            assert!(remote_close_is_normal(kind), "{kind:?}");
        }
        for kind in [
            ErrorKind::BrokenPipe,
            ErrorKind::ConnectionRefused,
            ErrorKind::TimedOut,
            ErrorKind::NotFound,
        ] {
            assert!(!remote_close_is_normal(kind), "{kind:?}");
        }
    }

    /// The scanner the tests inject: it returns whatever the list holds at
    /// the moment, and counts the scans. Never the real ports.
    struct FakeScanner {
        list: Arc<Mutex<Vec<SimulatorTarget>>>,
        calls: Arc<AtomicU64>,
    }

    type Scanner = Arc<dyn Fn(&[u16]) -> Vec<SimulatorTarget> + Send + Sync>;

    fn fake_scanner(list: Vec<SimulatorTarget>) -> (FakeScanner, Scanner) {
        let fake = FakeScanner {
            list: Arc::new(Mutex::new(list)),
            calls: Arc::new(AtomicU64::new(0)),
        };
        let handle = FakeScanner {
            list: Arc::clone(&fake.list),
            calls: Arc::clone(&fake.calls),
        };
        let scanner: Scanner = Arc::new(move |_ports: &[u16]| {
            handle.calls.fetch_add(1, Ordering::SeqCst);
            handle
                .list
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        });
        (fake, scanner)
    }

    impl FakeScanner {
        fn set(&self, list: Vec<SimulatorTarget>) {
            *self.list.lock().unwrap_or_else(|e| e.into_inner()) = list;
        }

        fn calls(&self) -> u64 {
            self.calls.load(Ordering::SeqCst)
        }
    }

    fn manager_with(
        ctx: SharedContext,
        list: Vec<SimulatorTarget>,
    ) -> (OpenConnectManager, FakeScanner) {
        let (fake, scanner) = fake_scanner(list);
        let mut mgr = OpenConnectManager::new(ctx);
        mgr.scanner = scanner;
        (mgr, fake)
    }

    /// The connection a search kept for the pick ends with a disconnect:
    /// the socket closes, freeing the simulator's one connection slot.
    #[tokio::test]
    async fn a_disconnect_closes_the_kept_search_connection() {
        use tokio::io::AsyncReadExt as _;
        let (_guard, ctx, _rx) = test_ctx();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // The socket the scan held: the client side of a plain connection.
        let held = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();

        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.install_preconnected("127.0.0.1".to_string(), held);
        mgr.disconnect();

        // The kept socket was dropped: the peer sees the connection end.
        let mut buf = [0u8; 1];
        match tokio::time::timeout(Duration::from_secs(2), peer.read(&mut buf)).await {
            Err(_) => panic!("the kept connection is still open after the disconnect"),
            Ok(read) => assert_eq!(read.unwrap_or(0), 0, "the peer sees the end"),
        }
    }

    /// What the backend's SearchNetworkChoose does: note the pick, choose
    /// the target, then store the port's named choice plus the fixed
    /// address — the settings change that follows is the pick itself.
    fn search_pick(mgr: &mut OpenConnectManager, ctx: &SharedContext, target: SimulatorTarget) {
        let choice = crate::open_connect::discovery::simulator_choice_for_port(target.port);
        mgr.note_settings_pick(choice, target.addr.clone(), target.port);
        mgr.choose(target.clone());
        ctx.update_settings(move |s| {
            s.open_connect.simulator = choice;
            s.open_connect.gs_pro_ip = target.addr;
            s.open_connect.gs_pro_port = target.port;
        });
        mgr.on_settings_updated();
    }

    /// A Search Network pick under Auto: the stored choice makes the
    /// address fixed, and the settings write is the pick itself — the run
    /// `choose` started connects on the connection the scan kept, and no
    /// second dial follows.
    #[tokio::test]
    async fn a_search_pick_under_auto_connects_on_the_kept_socket() {
        let (_guard, ctx, _rx) = test_ctx();
        assert_eq!(
            ctx.get_settings().open_connect.simulator,
            crate::settings::Simulator::Auto
        );
        let (listener, port) = listener_port().await;

        // The socket the scan kept: the client side of a plain connection.
        let held = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();

        // The scan would find the same listener again: a torn-down pick
        // would dial it a second time instead.
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::Generic, "Simulator on port")],
        );
        let target = target(port, FoundSimulator::Generic, "Simulator on port");
        mgr.install_preconnected(target.connect_addr(), held);
        search_pick(&mut mgr, &ctx, target);

        // The session runs on the kept socket…
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(mgr.is_connected());

        // …with no second dial: the listener sees only the scan's
        // connection, and the kept peer never sees the end.
        let second = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;
        assert!(second.is_err(), "the pick dialed a second time");
        let mut buf = [0u8; 1];
        let alive =
            match tokio::time::timeout(Duration::from_millis(500), peer.read(&mut buf)).await {
                Err(_) => true,
                Ok(Ok(n)) => n > 0,
                _ => false,
            };
        assert!(
            alive,
            "the kept socket was dropped: the session runs elsewhere"
        );
        drop(peer);
        mgr.disconnect();
    }

    /// A pick whose kept connection is already gone (a click right after a
    /// cancel) falls back to a normal connect by address: a local listener
    /// still answers.
    #[tokio::test]
    async fn a_pick_of_a_local_listener_still_connects() {
        let (_guard, ctx, _rx) = test_ctx();
        let (listener, port) = listener_port().await;
        let (mut mgr, _fake) = manager_with(ctx.clone(), vec![]);
        // No install_preconnected: the row's connection is gone.
        let target = target(port, FoundSimulator::Generic, "Simulator on port");
        search_pick(&mut mgr, &ctx, target);
        let (_peer, _) = tokio::time::timeout(Duration::from_secs(15), listener.accept())
            .await
            .expect("the pick dials the address")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(mgr.is_connected());
        mgr.disconnect();
    }

    /// A user edit of the address after a pick still restarts: the pick
    /// marker is spent with the pick's own settings write.
    #[tokio::test]
    async fn a_later_user_edit_of_the_address_still_restarts() {
        let (_guard, ctx, _rx) = test_ctx();
        let (listener, port) = listener_port().await;
        let held = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let (mut mgr, fake) = manager_with(ctx.clone(), vec![]);
        let pick = target(port, FoundSimulator::Generic, "Simulator on port");
        mgr.install_preconnected(pick.connect_addr(), held);
        search_pick(&mut mgr, &ctx, pick);
        wait_for_status(&ctx, "CONNECTED").await;

        // The user now types a different port: the marker is spent, so the
        // client disconnects and follows the new settings.
        let (listener2, port2) = listener_port().await;
        ctx.update_settings(|s| {
            s.open_connect.gs_pro_port = port2;
        });
        fake.set(vec![target(
            port2,
            FoundSimulator::Generic,
            "Simulator on port",
        )]);
        mgr.on_settings_updated();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!mgr.is_connected(), "the user edit disconnects");
        let (_peer2, _) = tokio::time::timeout(Duration::from_secs(15), listener2.accept())
            .await
            .expect("follows the new port")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        drop(peer);
        mgr.disconnect();
    }

    async fn listener_port() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    async fn wait_for_status(ctx: &SharedContext, wanted: &str) {
        for _ in 0..2000 {
            if ctx.snapshot().gspro_status.starts_with(wanted) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("{wanted:?} never shown: {:?}", ctx.snapshot().gspro_status);
    }

    async fn wait_until<R>(what: &str, ctx: &SharedContext, mut f: impl FnMut() -> Option<R>) -> R {
        for _ in 0..2000 {
            if let Some(value) = f() {
                return value;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let snap = ctx.snapshot();
        panic!(
            "{what} never met: phase {:?}, choices {}, status {:?}",
            snap.simulator_link.phase,
            snap.simulator_choices.len(),
            snap.gspro_status
        );
    }

    /// Nothing listens: the search keeps looking, and says so once.
    #[tokio::test]
    async fn none_found_keeps_looking() {
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        let snap = ctx.snapshot();
        assert_eq!(snap.simulator_link.phase, SimulatorPhase::Looking);
        assert!(snap.simulator_choices.is_empty());
        assert!(!mgr.is_connected());

        // The scans happen; the status does not change again.
        let calls = fake.calls();
        assert!(calls >= 1);
        sleep(Duration::from_millis(2500)).await;
        assert!(fake.calls() > calls, "the search keeps scanning");
        assert_eq!(ctx.snapshot().gspro_status, "LOOKING FOR SIMULATOR");
        assert_eq!(mgr.status_changes.load(Ordering::SeqCst), 1);
        mgr.disconnect();
    }

    /// One target: connect to it, and remember it.
    #[tokio::test]
    async fn one_target_connects() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (_peer, _addr) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("connects to the found simulator")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(mgr.is_connected());
        let snap = ctx.snapshot();
        assert_eq!(snap.simulator_link.phase, SimulatorPhase::Connected);
        assert_eq!(snap.simulator_link.label, "GSPro");
        assert_eq!(snap.simulator.as_ref().map(|t| t.port), Some(port));
        assert_eq!(snap.simulator_port, Some(port));
        assert_eq!(
            mgr.last_target.lock().unwrap().as_ref().map(|t| t.port),
            Some(port)
        );
        mgr.disconnect();
    }

    /// Several targets: publish the list and wait for the chooser; the list
    /// keeps updating; choosing connects to that one.
    #[tokio::test]
    async fn several_targets_publish_the_chooser() {
        let (l1, p1) = listener_port().await;
        let (l2, p2) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(
            ctx.clone(),
            vec![
                target(p1, FoundSimulator::GsPro, "GSPro"),
                target(p2, FoundSimulator::PureplayConnect, "Pureplay"),
            ],
        );

        mgr.connect();
        let choices = wait_until("the chooser appears", &ctx, || {
            let snap = ctx.snapshot();
            (snap.simulator_link.phase == SimulatorPhase::Choosing)
                .then(|| snap.simulator_choices.clone())
        })
        .await;
        assert_eq!(choices.len(), 2);
        assert!(!mgr.is_connected(), "waiting for the choice");

        // The list keeps updating: an empty list is back to looking.
        fake.set(Vec::new());
        drop(l1);
        drop(l2);
        wait_until("back to looking after the list empties", &ctx, || {
            let snap = ctx.snapshot();
            (snap.simulator_link.phase == SimulatorPhase::Looking
                && snap.simulator_choices.is_empty())
            .then_some(())
        })
        .await;

        // One target connects without asking.
        let (l3, p3) = listener_port().await;
        fake.set(vec![target(p3, FoundSimulator::GsPro, "GSPro")]);
        let (_peer, _addr) = tokio::time::timeout(Duration::from_secs(15), l3.accept())
            .await
            .expect("the single one connects")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(mgr.is_connected());
        let _ = p1;
        let _ = p2;
        mgr.disconnect();
    }

    /// The chooser says so: with several confirmed the status asks the user
    /// to choose one, instead of staying on "looking".
    #[tokio::test]
    async fn chooser_status_asks_the_user() {
        let (l1, p1) = listener_port().await;
        let (l2, p2) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![
                target(p1, FoundSimulator::GsPro, "GSPro"),
                target(p2, FoundSimulator::InfiniteTees, "Infinite Tees"),
            ],
        );

        mgr.connect();
        wait_until("the chooser asks the user to choose", &ctx, || {
            let snap = ctx.snapshot();
            (snap.simulator_link.phase == SimulatorPhase::Choosing
                && snap.gspro_status == "CHOOSE A SIMULATOR")
                .then_some(())
        })
        .await;
        let _ = (l1, l2, p1, p2);
        mgr.disconnect();
    }

    /// A chosen target that will not answer does not end the search while
    /// AutoConnect is on: the search goes on and finds another simulator.
    #[tokio::test]
    async fn a_chosen_target_that_will_not_answer_does_not_end_the_search() {
        // A real simulator to find.
        let (listener_b, port_b) = listener_port().await;
        // A port nothing listens on: the chosen target. Its listener is gone,
        // so the scan no longer reports it.
        let (dead, dead_port) = listener_port().await;
        drop(dead);

        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(
                port_b,
                FoundSimulator::InfiniteTees,
                "Infinite Tees",
            )],
        );

        // The user chooses the dead target.
        mgr.choose(target(dead_port, FoundSimulator::GsPro, "GSPro"));
        // It refuses; the search must go on to the other simulator instead of
        // giving up with "NO SIMULATOR FOUND".
        let (_peer, _) = tokio::time::timeout(Duration::from_secs(15), listener_b.accept())
            .await
            .expect("the search goes on to the other simulator")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
    }

    /// A chosen target that will not answer is waited for, never replaced:
    /// the only other simulator stays untouched while the search keeps
    /// looking for the chosen one.
    #[tokio::test]
    async fn a_choice_that_fails_does_not_switch_to_the_only_other() {
        // A real simulator that must NOT be connected to.
        let (listener_b, port_b) = listener_port().await;
        // The chosen target: nothing listens there, so a connect is refused.
        let (dead, dead_port) = listener_port().await;
        drop(dead);

        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![
                target(dead_port, FoundSimulator::GsPro, "GSPro"),
                target(port_b, FoundSimulator::InfiniteTees, "Infinite Tees"),
            ],
        );

        mgr.connect();
        wait_until("the chooser appears", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Choosing).then_some(())
        })
        .await;

        // The user chooses the dead one; it refuses the connection.
        mgr.choose(target(dead_port, FoundSimulator::GsPro, "GSPro"));
        // The other simulator must stay untouched: the search waits for the
        // chosen target instead of switching over to the only other one.
        let switched = tokio::time::timeout(Duration::from_secs(6), listener_b.accept()).await;
        assert!(
            switched.is_err(),
            "switched to the other simulator: {switched:?}"
        );
        assert_ne!(
            ctx.snapshot().simulator_link.phase,
            SimulatorPhase::Connected,
            "must not connect to a target nobody chose"
        );
        mgr.disconnect();
    }

    /// After a chosen target refuses, the chooser comes back with what is
    /// left: a failed choice never ends the search silently.
    #[tokio::test]
    async fn a_failed_choice_brings_the_chooser_back() {
        let (listener_b, port_b) = listener_port().await;
        let (listener_c, port_c) = listener_port().await;
        let (dead, dead_port) = listener_port().await;
        drop(dead);

        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![
                target(dead_port, FoundSimulator::GsPro, "GSPro"),
                target(port_b, FoundSimulator::InfiniteTees, "Infinite Tees"),
                target(port_c, FoundSimulator::MuniGolf, "MuniGolf"),
            ],
        );

        mgr.connect();
        wait_until("the chooser appears", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Choosing).then_some(())
        })
        .await;

        mgr.choose(target(dead_port, FoundSimulator::GsPro, "GSPro"));
        // The refusal does not end the search: the chooser returns with the
        // two targets that are left.
        wait_until("the chooser comes back", &ctx, || {
            let snap = ctx.snapshot();
            (snap.simulator_link.phase == SimulatorPhase::Choosing
                && snap.simulator_choices.len() == 2)
                .then_some(())
        })
        .await;
        let _ = (listener_b, listener_c, port_b, port_c);
        mgr.disconnect();
    }

    /// Cancelling the chooser forgets the choice: a later Connect searches
    /// fresh and connects to the one simulator instead of waiting for the
    /// cancelled target.
    #[tokio::test]
    async fn cancelling_forgets_the_choice() {
        // A real simulator to find.
        let (listener, port) = listener_port().await;
        // The chosen target: nothing listens there, so a connect is refused.
        let (dead, dead_port) = listener_port().await;
        drop(dead);

        let guard = crate::testdirs::TempDirGuard::new("oc-cancel");
        let (cmd_tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), cmd_tx);
        let (mut mgr, fake) = manager_with(
            ctx.clone(),
            vec![
                target(dead_port, FoundSimulator::GsPro, "GSPro"),
                target(port, FoundSimulator::InfiniteTees, "Infinite Tees"),
            ],
        );

        mgr.connect();
        wait_until("the chooser appears", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Choosing).then_some(())
        })
        .await;

        // Choose the dead one and wait for its refusal to be on record: the
        // backoff the refusal starts is what makes the fresh search see one
        // simulator, not two. Cancelling before the record is a race the
        // runner speed decides, and a lost refusal puts both back in the list.
        mgr.choose(target(dead_port, FoundSimulator::GsPro, "GSPro"));
        let refused = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if std::fs::read_to_string(guard.path().join("appLog.log"))
                    .map(|text| text.contains("Failed to connect to GSPro"))
                    .unwrap_or(false)
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            refused.is_ok(),
            "the refusal of the dead target was never logged"
        );
        mgr.cancel_choice();
        wait_until("the cancel lands", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Idle).then_some(())
        })
        .await;

        // A fresh Connect finds the one simulator and connects without
        // asking: the cancelled choice does not hold the search back.
        mgr.connect();
        // A loaded runner can need two search rounds to get here. On a
        // timeout the state says which stage the search is stuck in.
        match tokio::time::timeout(Duration::from_secs(60), listener.accept()).await {
            Ok(Ok((_peer, _))) => {}
            Ok(Err(e)) => panic!("the fresh search connects: {e}"),
            Err(_) => {
                let snap = ctx.snapshot();
                panic!(
                    "the fresh search never connected: phase {:?}, status {:?}, \
                     choices {}, scans {}",
                    snap.simulator_link.phase,
                    snap.gspro_status,
                    snap.simulator_choices.len(),
                    fake.calls()
                );
            }
        }
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
        // The guard removes the folder on drop, also if this test panics.
    }

    /// The chooser: choosing one of several connects to that one.
    #[tokio::test]
    async fn choosing_connects_to_the_chosen_one() {
        let (l1, p1) = listener_port().await;
        let (l2, p2) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![
                target(p1, FoundSimulator::GsPro, "GSPro"),
                target(p2, FoundSimulator::PureplayConnect, "Pureplay"),
            ],
        );

        mgr.connect();
        wait_until("the chooser appears", &ctx, || {
            let snap = ctx.snapshot();
            (snap.simulator_link.phase == SimulatorPhase::Choosing).then_some(())
        })
        .await;

        mgr.choose(target(p2, FoundSimulator::PureplayConnect, "Pureplay"));
        let (mut peer, _addr) = tokio::time::timeout(Duration::from_secs(10), l2.accept())
            .await
            .expect("connects to the chosen one")
            .unwrap();
        // A Pureplay session is connected only once the host answers the
        // Hello, so this host does.
        use crate::pureplay::wire::{self, Decoded, FrameDecoder};
        let mut decoder = FrameDecoder::new();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let mut acked = false;
        for _ in 0..8 {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the host reads the Hello")
                .unwrap();
            if n == 0 {
                break;
            }
            decoder.push(&buf[..n], &mut out);
            for decoded in std::mem::take(&mut out) {
                let Decoded::Frame(kind, _) = decoded;
                if kind == wire::HELLO && !acked {
                    acked = true;
                    let ack = wire::encode(&wire::Message::HelloAck { version: 1 });
                    peer.write_all(&ack).await.unwrap();
                }
            }
            if acked {
                break;
            }
        }
        assert!(acked, "the Hello was answered");
        wait_for_status(&ctx, "CONNECTED").await;
        assert_eq!(ctx.snapshot().simulator.as_ref().map(|t| t.port), Some(p2));
        let _ = l1;
        mgr.disconnect();
    }

    /// Cancelling the choice stops the search, like a disconnect.
    #[tokio::test]
    async fn cancel_stops_the_search() {
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        mgr.cancel_choice();
        wait_until("the search stops", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Idle).then_some(())
        })
        .await;
        assert_eq!(ctx.snapshot().gspro_status, "DISCONNECTED");
        let calls = fake.calls();
        sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.calls(), calls, "no scanning after the cancel");
        // A shot does not reconnect while stopped.
        mgr.send_shot_data(test_shot(1)).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        assert!(!mgr.is_connected());
    }

    fn test_shot(number: i32) -> OpenConnectApiMessage {
        OpenConnectApiMessage::new_shot(
            number,
            false,
            BallData {
                speed: 140.0,
                spin_axis: 1.0,
                total_spin: 3000.0,
                back_spin: 2999.0,
                side_spin: 52.0,
                hla: 0.5,
                vla: 14.0,
            },
            None,
            false,
        )
    }

    /// A shot the way the drivers mark an RPT-ball shot: total spin and
    /// axis measured, back and side derived, the club speed measured.
    fn rpt_shot(number: i32) -> OpenConnectApiMessage {
        OpenConnectApiMessage::new_shot(
            number,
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
            Some(ClubData::from_speed(100.0)),
            true,
        )
        .with_provenance(ShotProvenance {
            ball_speed: Provenance::Measured,
            vla: Provenance::Measured,
            hla: Provenance::Measured,
            total_spin: Provenance::Measured,
            spin_axis: Provenance::Measured,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            club_speed: Provenance::Measured,
            attack_angle: Provenance::Missing,
            club_path: Provenance::Missing,
            face_angle: Provenance::Missing,
            loft: Provenance::Missing,
            made_up: false,
        })
    }

    /// The simulator ends the connection: the search runs again and finds it.
    #[tokio::test]
    async fn simulator_restarts_the_search() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The simulator hangs up.
        drop(peer);
        wait_for_status(&ctx, "DISCONNECTED").await;
        assert!(!mgr.is_connected());

        // A new simulator on the same port: found and connected again,
        // without asking (it is the one from earlier in this run).
        let (listener2, _) = listener_port().await;
        let _ = listener2;
        // The old listener still holds the port; rebind a new one on it.
        let reconnect = async {
            let (peer2, _) = tokio::time::timeout(Duration::from_secs(15), listener.accept())
                .await
                .expect("reconnects to the simulator")
                .unwrap();
            peer2
        };
        // The original listener is still bound, so the search connects to it.
        let _peer2 = reconnect.await;
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(mgr.is_connected());
        mgr.disconnect();
    }

    /// After a session ends on its own the search looks again, and the status
    /// follows it: it does not stay on "disconnected" while it keeps scanning.
    #[tokio::test]
    async fn status_follows_the_search_after_a_session_ends() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The simulator hangs up right away: a short session backs the target
        // off, but the search goes on looking.
        drop(peer);
        wait_for_status(&ctx, "DISCONNECTED").await;

        // The status returns to looking while the search scans again.
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        assert!(!mgr.is_connected());
        mgr.disconnect();
    }

    /// A session that lasted longer than the short-session guard leaves no
    /// backoff; a short one backs off for five seconds.
    #[tokio::test]
    async fn short_session_backs_off() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The simulator hangs up right away: a short session. The reader
        // sees the end of the stream on real time, so this runs on a real
        // clock like the other hang-up tests — a paused clock starves the
        // IO driver and the disconnect never lands.
        drop(peer);
        wait_for_status(&ctx, "DISCONNECTED").await;

        // The short-session guard holds the target off for five seconds, so
        // a quick wait must not see a reconnect.
        let quick = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await;
        assert!(quick.is_err(), "the backoff should hold the reconnect off");

        // After the backoff it tries again; the original listener still
        // accepts on the same port.
        let (_peer2, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept())
            .await
            .expect("reconnects after the backoff")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
    }

    /// While the user stopped the search, a shot is stored as Fail and does
    /// not reconnect. Connect clears the stop.
    #[tokio::test]
    async fn stopped_search_does_not_reconnect_for_a_shot() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
        assert_eq!(ctx.snapshot().gspro_status, "DISCONNECTED");

        // A shot while stopped: stored as Fail, no reconnect.
        let calls_before = 0;
        let _ = calls_before;
        mgr.send_shot_data(test_shot(1)).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        assert!(!mgr.is_connected());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!mgr.is_connected(), "a shot does not reconnect");

        // Connect clears the stop.
        mgr.connect();
        let (_peer2, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("connects again")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        drop(peer);
        mgr.disconnect();
    }

    /// With AutoConnect off, Connect does one pass and reports.
    #[tokio::test]
    async fn auto_connect_off_does_one_pass() {
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "NO SIMULATOR FOUND").await;
        let calls = fake.calls();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(fake.calls(), calls, "one pass, then stopped");
        assert_eq!(
            ctx.snapshot().simulator_link.phase,
            SimulatorPhase::Idle,
            "one pass ends idle"
        );
    }

    /// Giving up ends the search cleanly: the link goes idle and no choices
    /// are left on screen.
    #[tokio::test]
    async fn giving_up_leaves_the_ui_idle() {
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "NO SIMULATOR FOUND").await;
        let snap = ctx.snapshot();
        assert_eq!(
            snap.simulator_link.phase,
            SimulatorPhase::Idle,
            "the search is over: idle, not looking"
        );
        assert!(snap.simulator_choices.is_empty());
        mgr.disconnect();
    }

    /// One pass still confirms: a target seen in the first scan gets its
    /// second (confirmation) scan before the pass gives up.
    #[tokio::test]
    async fn one_pass_gives_a_seen_target_a_second_scan() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        // The target is seen in the first scan but needs the confirmation
        // scan; the one pass must not give up before that.
        let (_peer, _) = tokio::time::timeout(Duration::from_secs(15), listener.accept())
            .await
            .expect("the confirmation scan connects")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
    }

    /// Launch with Auto: listeners that were already there are ignored until
    /// a new one appears.
    #[tokio::test(start_paused = true)]
    async fn launch_ignores_listeners_already_there() {
        let (old_listener, old_port) = listener_port().await;
        let (new_listener, new_port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        // The scanner reports the old simulator only; the new one shows up
        // when the test says so.
        let (fake, scanner) = fake_scanner(vec![target(old_port, FoundSimulator::GsPro, "GSPro")]);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.scanner = scanner;

        mgr.connect_when_ready(Duration::from_secs(60));
        wait_for_status(&ctx, "WAITING FOR THE SIMULATOR TO START").await;

        // Two scans pass: the old simulator is ignored. The scan is a
        // blocking task, so it needs real time to finish: settle, don't
        // just advance the paused clock.
        tokio::time::advance(Duration::from_secs(5)).await;
        settle().await;
        assert!(!mgr.is_connected(), "the old one is ignored");
        let _ = old_listener;

        // A new simulator appears.
        fake.set(vec![
            target(old_port, FoundSimulator::GsPro, "GSPro"),
            target(new_port, FoundSimulator::InfiniteTees, "Infinite Tees"),
        ]);
        tokio::time::advance(Duration::from_secs(5)).await;
        settle().await;
        let _new_peer = tokio::time::timeout(Duration::from_secs(10), new_listener.accept())
            .await
            .expect("the new one connects")
            .unwrap()
            .0;
        wait_for_status(&ctx, "CONNECTED").await;
        let _ = fake;
        mgr.disconnect();
    }

    /// Let the search task run after a virtual-time jump: the scan is a
    /// blocking task, so it needs real time for the worker to finish and
    /// the runtime to poll the search again.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The scan cadence: two seconds for the first two minutes, five after.
    /// An idle search changes the status once and never again.
    #[tokio::test(start_paused = true)]
    async fn scan_cadence_and_idle_status() {
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        settle().await;
        assert_eq!(fake.calls(), 1, "the first scan");
        assert_eq!(ctx.snapshot().gspro_status, "LOOKING FOR SIMULATOR");

        // The fast period: one scan per 2 s for two minutes.
        for _ in 0..60 {
            tokio::time::advance(Duration::from_secs(2)).await;
            settle().await;
        }
        let fast = fake.calls();
        assert!(
            (58..=64).contains(&fast),
            "expected about 61 fast scans, got {fast}"
        );

        // The slow period: one scan per 5 s, on past a hundred scans.
        let slow_start = fake.calls();
        for _ in 0..12 {
            tokio::time::advance(Duration::from_secs(5)).await;
            settle().await;
        }
        let slow = fake.calls() - slow_start;
        assert!(
            (10..=14).contains(&slow),
            "expected about 12 slow scans, got {slow}"
        );
        for _ in 0..30 {
            tokio::time::advance(Duration::from_secs(5)).await;
            settle().await;
        }

        // An idle search changed the status exactly once over 100+ scans:
        // no repaints, no log lines.
        assert!(fake.calls() >= 100, "only {}", fake.calls());
        assert_eq!(mgr.status_changes.load(Ordering::SeqCst), 1);

        // The repaint count is the same promise for the screens: the idle
        // search asks for no repaint at all — no timer, no per-scan poke.
        let repaints = ctx.repaint_count();
        assert!(repaints <= 3, "the search itself asked for {repaints}");
        let scans = fake.calls();
        for _ in 0..30 {
            tokio::time::advance(Duration::from_secs(5)).await;
            settle().await;
        }
        assert!(fake.calls() >= scans + 25, "the scans kept running");
        assert_eq!(
            ctx.repaint_count(),
            repaints,
            "an idle search repaints nothing: no timer, no per-scan poke"
        );
        mgr.disconnect();
    }

    /// A failed send goes back to the same target, never to another.
    #[tokio::test]
    async fn a_shot_goes_back_to_the_same_target() {
        let (listener_a, port_a) = listener_port().await;
        let (listener_b, port_b) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(
            ctx.clone(),
            vec![
                target(port_a, FoundSimulator::GsPro, "GSPro"),
                target(port_b, FoundSimulator::InfiniteTees, "Infinite Tees"),
            ],
        );

        // Connect to A through the chooser.
        mgr.choose(target(port_a, FoundSimulator::GsPro, "GSPro"));
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener_a.accept())
            .await
            .expect("connects to A")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The link breaks: the simulator is gone from the list, so the
        // search looks again instead of reconnecting on its own.
        fake.set(Vec::new());
        drop(peer);
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        assert!(!mgr.is_connected());

        // A shot needs a connection: back to A, not B, and it gets through.
        mgr.send_shot_data(test_shot(2)).await;
        assert_eq!(
            ctx.snapshot().shots[0].result,
            "Success",
            "the shot goes out on the reconnection"
        );
        let (reconnected, _) = tokio::time::timeout(Duration::from_secs(10), listener_a.accept())
            .await
            .expect("the shot reconnects to A")
            .unwrap();
        let _ = listener_b;
        let _ = port_b;
        drop(reconnected);
        mgr.disconnect();
    }

    /// A shot while the chooser is up does not reconnect: it is stored as
    /// Fail, and nothing connects behind the chooser's back.
    #[tokio::test]
    async fn a_shot_does_not_reconnect_while_choosing() {
        let (listener_x, port_x) = listener_port().await;
        let (listener_y, port_y) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_port = port_x;
        });
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![
                target(port_x, FoundSimulator::GsPro, "GSPro"),
                target(port_y, FoundSimulator::InfiniteTees, "Infinite Tees"),
            ],
        );

        mgr.connect();
        wait_until("the chooser appears", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Choosing).then_some(())
        })
        .await;

        mgr.send_shot_data(test_shot(1)).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        assert!(!mgr.is_connected(), "no reconnect while choosing");
        assert_eq!(
            ctx.snapshot().simulator_link.phase,
            SimulatorPhase::Choosing,
            "the chooser stays up"
        );
        let quiet = tokio::time::timeout(Duration::from_millis(300), listener_x.accept()).await;
        assert!(quiet.is_err(), "nothing connected behind the chooser");
        let _ = (listener_y, port_y);
        mgr.disconnect();
    }

    /// A shot with no last target is stored as Fail: it does not dial the
    /// settings address on its own.
    #[tokio::test]
    async fn a_shot_without_a_last_target_is_stored_as_fail() {
        let (listener_x, port_x) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.open_connect.gs_pro_port = port_x;
        });
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        // No search ran, no session, no last target: the shot fails.
        let status_before = ctx.snapshot().gspro_status;
        mgr.send_shot_data(test_shot(1)).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        assert!(!mgr.is_connected());
        // Nothing was ever connected: no FAILED status, the banner stays.
        assert_eq!(ctx.snapshot().gspro_status, status_before);
        let quiet = tokio::time::timeout(Duration::from_millis(300), listener_x.accept()).await;
        assert!(quiet.is_err(), "the settings address was not dialled");
        mgr.disconnect();
    }

    /// A shot whose reconnect lands on a Pureplay target goes out on the
    /// Pureplay wire, not as JSON: the host sees the shot's ball frame.
    #[tokio::test]
    async fn a_shot_reconnects_on_the_wire_the_target_speaks() {
        use crate::pureplay::wire::{self, Decoded, FrameDecoder};

        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        // The last target is a Pureplay one, but no session ran on it yet.
        *mgr.last_target.lock().unwrap() =
            Some(target(port, FoundSimulator::PureplayConnect, "Pureplay"));

        // The host: accepts, decodes frames, answers the Hello, and passes
        // every decoded frame on for the test to look at.
        let (frame_tx, mut frame_rx) = mpsc::channel::<(u8, Vec<u8>)>(16);
        let host = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("the reconnect lands")
                .unwrap();
            stream.set_nodelay(true).unwrap();
            let mut decoder = FrameDecoder::new();
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            let mut acked = false;
            loop {
                let n = match tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buf))
                    .await
                {
                    Ok(Ok(0)) | Ok(Err(_)) => return,
                    Ok(Ok(n)) => n,
                    Err(_) => return,
                };
                decoder.push(&buf[..n], &mut out);
                for decoded in std::mem::take(&mut out) {
                    let Decoded::Frame(kind, payload) = decoded;
                    if kind == wire::HELLO && !acked {
                        acked = true;
                        let ack = wire::encode(&wire::Message::HelloAck { version: 1 });
                        let _ = stream.write_all(&ack).await;
                    }
                    if frame_tx.send((kind, payload)).await.is_err() {
                        return;
                    }
                }
            }
        });

        mgr.send_shot_data(test_shot(1)).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Success");

        // The host sees the shot's ball frame on the Pureplay wire; the JSON
        // wire would never produce one.
        let mut saw_ball = false;
        for _ in 0..8 {
            let frame = tokio::time::timeout(Duration::from_secs(5), frame_rx.recv())
                .await
                .expect("frames keep coming")
                .expect("the host is still up");
            if frame.0 == wire::BALL_DATA {
                saw_ball = true;
                break;
            }
        }
        assert!(saw_ball, "the shot went out as a Pureplay ball frame");
        mgr.disconnect();
        host.abort();
    }

    /// A markerless announcement downgrades the shot's spin on the Pureplay
    /// wire: the EstimatedMask carries every spin value, and a recorded
    /// round leaves spin out entirely.
    #[tokio::test]
    async fn markerless_ball_downgrades_spin_on_the_pureplay_wire() {
        use crate::pureplay::wire::{self, Decoded, FrameDecoder};

        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        // The host: answers the Hello, announces a markerless ball right
        // after it, and forwards whatever the device sends (plus the
        // commands the test sends it) for the test to look at.
        let (frame_tx, mut frame_rx) = mpsc::channel::<(u8, Vec<u8>)>(32);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<wire::Message>(8);
        let host = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("the connect lands")
                .unwrap();
            stream.set_nodelay(true).unwrap();
            let mut decoder = FrameDecoder::new();
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            let mut acked = false;
            loop {
                tokio::select! {
                    r = stream.read(&mut buf) => {
                        let n = match r {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        decoder.push(&buf[..n], &mut out);
                        for decoded in std::mem::take(&mut out) {
                            let Decoded::Frame(kind, payload) = decoded;
                            if kind == wire::HELLO && !acked {
                                acked = true;
                                let ack = wire::encode(&wire::Message::HelloAck { version: 1 });
                                let _ = stream.write_all(&ack).await;
                                // The ball announcement: markerless.
                                let bt = wire::encode(&wire::Message::SetBallType(1));
                                let _ = stream.write_all(&bt).await;
                            }
                            if frame_tx.send((kind, payload)).await.is_err() {
                                return;
                            }
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(m) => {
                                let _ = stream.write_all(&wire::encode(&m)).await;
                            }
                            None => return,
                        }
                    }
                }
            }
        });

        mgr.choose(target(port, FoundSimulator::PureplayConnect, "Pureplay"));
        // The announcement is processed before the first shot goes out.
        wait_until("the markerless flag", &ctx, || {
            ctx.pureplay_markerless().then_some(())
        })
        .await;

        // The first shot: every spin value carries the EstimatedMask.
        mgr.send_shot_data(rpt_shot(1)).await;
        let first = loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), frame_rx.recv())
                .await
                .expect("frames keep coming")
                .expect("the host is still up");
            if frame.0 == wire::BALL_DATA {
                break frame.1;
            }
        };
        let wire::Message::BallData(ba) = wire::decode(wire::BALL_DATA, &first).unwrap() else {
            panic!("not ball data")
        };
        let spin_bits = wire::BALL_TOTAL_SPIN
            | wire::BALL_BACK_SPIN
            | wire::BALL_SIDE_SPIN
            | wire::BALL_SPIN_AXIS;
        assert_eq!(ba.valid & spin_bits, spin_bits);
        assert_eq!(ba.estimated, Some(spin_bits));

        // The recorded round: spin is left out entirely.
        cmd_tx
            .send(wire::Message::SetStrictMode(true))
            .await
            .unwrap();
        wait_until("the round is locked", &ctx, || {
            ctx.tournament_locked().then_some(())
        })
        .await;
        mgr.send_shot_data(rpt_shot(2)).await;
        let second = loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), frame_rx.recv())
                .await
                .expect("frames keep coming")
                .expect("the host is still up");
            if frame.0 == wire::BALL_DATA {
                break frame.1;
            }
        };
        let wire::Message::BallData(ba) = wire::decode(wire::BALL_DATA, &second).unwrap() else {
            panic!("not ball data")
        };
        assert_eq!(ba.valid & spin_bits, 0);
        assert_eq!(ba.estimated, None);
        assert_ne!(ba.valid & wire::BALL_SPEED, 0);

        mgr.disconnect();
        host.abort();
    }

    /// The normal per-shot Pureplay sequence, two shots in a row: the
    /// `SetDetect(0)` while the ball is in flight is an ack — no disarm and
    /// no "Round ended" — and the next `SetDetect(1)` always arms again.
    #[tokio::test]
    async fn two_pureplay_shots_arm_again_without_a_round_end() {
        use crate::pureplay::wire::{self, Decoded, FrameDecoder};
        use tokio::io::AsyncReadExt as _;
        use tokio::io::AsyncWriteExt as _;

        let (listener, port) = listener_port().await;
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        // The host: acks the Hello, forwards everything the app sends, and
        // writes the commands the test feeds it.
        let (frame_tx, mut frame_rx) = mpsc::channel::<(u8, Vec<u8>)>(32);
        let (cmd_tx, mut cmd_host_rx) = mpsc::channel::<wire::Message>(8);
        let host = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("the connect lands")
                .unwrap();
            stream.set_nodelay(true).unwrap();
            let mut decoder = FrameDecoder::new();
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            let mut acked = false;
            loop {
                tokio::select! {
                    r = stream.read(&mut buf) => {
                        let n = match r {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        decoder.push(&buf[..n], &mut out);
                        for decoded in std::mem::take(&mut out) {
                            let Decoded::Frame(kind, payload) = decoded;
                            if kind == wire::HELLO && !acked {
                                acked = true;
                                let ack =
                                    wire::encode(&wire::Message::HelloAck { version: 1 });
                                let _ = stream.write_all(&ack).await;
                            }
                            if frame_tx.send((kind, payload)).await.is_err() {
                                return;
                            }
                        }
                    }
                    cmd = cmd_host_rx.recv() => {
                        match cmd {
                            Some(m) => {
                                if stream.write_all(&wire::encode(&m)).await.is_err() {
                                    return;
                                }
                            }
                            None => return,
                        }
                    }
                }
            }
        });

        mgr.choose(target(port, FoundSimulator::PureplayConnect, "Pureplay"));
        wait_until("the Pureplay session", &ctx, || {
            ctx.snapshot().pureplay_session.then_some(())
        })
        .await;

        // Shot one: SetDetect(1) arms, the shot goes out, the in-flight
        // SetDetect(0) is an ack, and the next SetDetect(1) arms again.
        cmd_tx.send(wire::Message::SetDetect(1)).await.unwrap();
        expect_monitor_cmd(&mut cmd_rx, |c| {
            matches!(c, BackendCommand::Monitor(MonitorCommand::Arm(_)))
        })
        .await;
        mgr.send_shot_data(test_shot(1)).await;
        wait_for_kind(&mut frame_rx, wire::BALL_DATA).await;
        cmd_tx.send(wire::Message::SetDetect(0)).await.unwrap();
        cmd_tx.send(wire::Message::SetDetect(1)).await.unwrap();
        expect_monitor_cmd(&mut cmd_rx, |c| {
            matches!(c, BackendCommand::Monitor(MonitorCommand::Arm(_)))
        })
        .await;

        // Shot two: the same sequence once more.
        mgr.send_shot_data(test_shot(2)).await;
        wait_for_kind(&mut frame_rx, wire::BALL_DATA).await;
        cmd_tx.send(wire::Message::SetDetect(0)).await.unwrap();

        // Nothing else: no disarm and no cancelled re-arm crossed the wire —
        // an in-flight ack is not a round end, so no "Round ended" either
        // (that line only ever goes out with a disarm).
        let quiet = tokio::time::timeout(Duration::from_millis(500), cmd_rx.recv()).await;
        assert!(
            quiet.is_err(),
            "an in-flight ack must not disarm or cancel: {quiet:?}"
        );

        mgr.disconnect();
        host.abort();
    }

    /// Waits for the first monitor command matching `want`.
    async fn expect_monitor_cmd(
        rx: &mut mpsc::UnboundedReceiver<BackendCommand>,
        want: impl Fn(&BackendCommand) -> bool,
    ) {
        let cmd = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a monitor command arrives")
            .expect("the backend is still up");
        assert!(want(&cmd), "unexpected monitor command: {cmd:?}");
    }

    /// Waits for the first frame of `kind` the host received.
    async fn wait_for_kind(rx: &mut mpsc::Receiver<(u8, Vec<u8>)>, kind: u8) {
        for _ in 0..8 {
            let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("frames keep coming")
                .expect("the host is still up");
            if frame.0 == kind {
                return;
            }
        }
        panic!("no frame of kind {kind:#04x}");
    }

    /// Changing the port while connected disconnects and follows the new
    /// choice; unrelated settings do not disturb anything.
    #[tokio::test]
    async fn settings_change_follows_the_new_choice() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| s.open_connect.simulator = crate::settings::Simulator::Custom);
        let (mut mgr, fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // An unrelated setting does not disturb the connection.
        ctx.update_settings(|s| s.video.reduce_live_video = true);
        mgr.on_settings_updated();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(mgr.is_connected(), "unrelated settings keep the link");

        // The port changes: disconnect and follow the new one.
        let (listener2, port2) = listener_port().await;
        ctx.update_settings(|s| {
            s.open_connect.gs_pro_port = port2;
        });
        fake.set(vec![target(port2, FoundSimulator::GsPro, "GSPro")]);
        mgr.on_settings_updated();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!mgr.is_connected(), "the change disconnects");
        let (_peer2, _) = tokio::time::timeout(Duration::from_secs(15), listener2.accept())
            .await
            .expect("follows the new port")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        drop(peer);
        mgr.disconnect();
    }

    /// Switching the Simulator choice resumes a stopped search: the search
    /// starts again on the new settings.
    #[tokio::test]
    async fn choice_switch_resumes_a_stopped_search() {
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        mgr.cancel_choice();
        wait_until("the cancel lands", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Idle).then_some(())
        })
        .await;
        let calls = fake.calls();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.calls(), calls, "stopped means stopped");

        // The choice changes while the search is stopped: it resumes.
        ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::InfiniteTees
        });
        mgr.on_settings_updated();
        wait_until("the choice switch resumes the search", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Looking).then_some(())
        })
        .await;
        assert!(
            fake.calls() > calls,
            "the resumed search scans again (calls: {})",
            fake.calls()
        );
        mgr.disconnect();
    }

    /// AutoConnect back on resumes a stopped search, like the choice switch.
    #[tokio::test]
    async fn auto_connect_on_resumes_a_stopped_search() {
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        mgr.cancel_choice();
        wait_until("the cancel lands", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Idle).then_some(())
        })
        .await;

        // Off, then back on while the search is stopped.
        let calls = fake.calls();
        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        mgr.on_settings_updated();
        tokio::time::sleep(Duration::from_millis(300)).await;
        ctx.update_settings(|s| s.open_connect.auto_connect = true);
        mgr.on_settings_updated();
        wait_until("AutoConnect on resumes the stopped search", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Looking).then_some(())
        })
        .await;
        assert!(
            fake.calls() > calls,
            "the resumed search scans again (calls: {})",
            fake.calls()
        );
        mgr.disconnect();
    }

    /// AutoConnect off stops a running search: no more scanning.
    #[tokio::test]
    async fn auto_connect_off_stops_a_running_search() {
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR").await;
        let calls = fake.calls();

        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        mgr.on_settings_updated();
        wait_until("the search stops", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Idle).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.calls(), calls, "no scanning after AutoConnect off");
        mgr.disconnect();
    }

    /// AutoConnect off keeps an existing connection: only the search stops.
    #[tokio::test]
    async fn auto_connect_off_keeps_an_existing_connection() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(15), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        mgr.on_settings_updated();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(mgr.is_connected(), "the connection stays");
        drop(peer);
        mgr.disconnect();
    }

    /// AutoConnect off: a session that ends does not start a new search,
    /// whichever target ran — a chosen target stays connected, but its end
    /// ends the run.
    #[tokio::test]
    async fn a_chosen_session_that_ends_does_not_start_a_new_search() {
        let (listener_a, port_a) = listener_port().await;
        let (listener_b, port_b) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![
                target(port_a, FoundSimulator::GsPro, "GSPro"),
                target(port_b, FoundSimulator::InfiniteTees, "Infinite Tees"),
            ],
        );

        // The one pass publishes the chooser; the user chooses A.
        mgr.connect();
        wait_until("the chooser appears", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Choosing).then_some(())
        })
        .await;
        mgr.choose(target(port_a, FoundSimulator::GsPro, "GSPro"));
        let (peer, _) = tokio::time::timeout(Duration::from_secs(15), listener_a.accept())
            .await
            .expect("the chosen target still connects")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The session ends. With AutoConnect off no new search starts: the
        // phase goes idle instead of looking (and reconnecting) forever.
        drop(peer);
        wait_until("the link ends", &ctx, || {
            (!mgr.is_connected()).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            ctx.snapshot().simulator_link.phase,
            SimulatorPhase::Idle,
            "an ended session does not start a new search with AutoConnect off"
        );
        let _ = listener_b;
        let _ = port_b;
        mgr.disconnect();
    }

    /// A non-loopback local address for the fixed-address tests: a specific
    /// choice outside this computer gets a retry loop, not a search.
    fn lan_ipv4() -> std::net::Ipv4Addr {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").expect("a UDP socket");
        for peer in ["8.8.8.8:80", "1.1.1.1:80"] {
            // A UDP connect sends nothing: it only picks the source address.
            if socket.connect(peer).is_ok() {
                if let std::net::SocketAddr::V4(v4) = socket.local_addr().unwrap() {
                    return *v4.ip();
                }
            }
        }
        panic!("the fixed-address tests need a non-loopback local address");
    }

    fn fixed_address_settings(ctx: &SharedContext, ip: std::net::Ipv4Addr, port: u16) {
        ctx.update_settings(|s| {
            s.open_connect.simulator = Simulator::Custom;
            s.open_connect.gs_pro_ip = ip.to_string();
            s.open_connect.gs_pro_port = port;
        });
    }

    /// A fixed address (not searchable) with AutoConnect on keeps being
    /// retried with the backoff steps instead of giving up after one
    /// refusal.
    #[tokio::test]
    async fn a_fixed_address_is_retried_with_auto_connect_on() {
        let (dead, dead_port) = listener_port().await;
        drop(dead); // Nothing listens there: every attempt is refused.
        let ip = lan_ipv4();
        let (_guard, ctx, _rx) = test_ctx();
        fixed_address_settings(&ctx, ip, dead_port);
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        // The first attempt is refused; the search retries instead of
        // giving up: the phase stays in the search, never goes idle.
        wait_until("the retry", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Looking).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            ctx.snapshot().simulator_link.phase,
            SimulatorPhase::Looking,
            "the fixed address is retried, not given up on"
        );
        mgr.disconnect();
    }

    /// A fixed address whose session ends with AutoConnect on: the same
    /// address is retried — the phase is back in the search, not stuck.
    #[tokio::test]
    async fn a_fixed_address_session_end_keeps_retrying() {
        let ip = lan_ipv4();
        let listener = TcpListener::bind((ip, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (_guard, ctx, _rx) = test_ctx();
        fixed_address_settings(&ctx, ip, port);
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("the fixed address connects")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The session ends: AutoConnect on retries the same address, so
        // the phase is back in the search instead of stuck on Connected.
        drop(peer);
        wait_until("the retry", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Looking).then_some(())
        })
        .await;
        mgr.disconnect();
    }

    /// A fixed address whose session ends with AutoConnect off: one try,
    /// then the return leaves the phase idle.
    #[tokio::test]
    async fn a_fixed_address_session_end_with_auto_connect_off_ends_idle() {
        let ip = lan_ipv4();
        let listener = TcpListener::bind((ip, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (_guard, ctx, _rx) = test_ctx();
        fixed_address_settings(&ctx, ip, port);
        ctx.update_settings(|s| s.open_connect.auto_connect = false);
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());

        mgr.connect();
        let (peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("the fixed address connects")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        drop(peer);
        wait_until("the idle", &ctx, || {
            (ctx.snapshot().simulator_link.phase == SimulatorPhase::Idle).then_some(())
        })
        .await;
        assert_eq!(ctx.snapshot().gspro_status, "DISCONNECTED");
        mgr.disconnect();
    }

    /// Late club data follows the format the shot actually used: with
    /// Tournament Mode on, a PretendSquareGolf setting still sends the
    /// normal format, so the club packet goes out too.
    #[tokio::test]
    async fn late_club_data_follows_the_format_the_shot_used() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| {
            s.open_connect.pretend_sgo = true;
            s.open_connect.tournament_mode = true;
        });
        ctx.refresh_tournament();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );
        mgr.connect();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        let shot = OpenConnectApiMessage::new_shot(
            1,
            false,
            BallData {
                speed: 120.0,
                spin_axis: 0.0,
                total_spin: 5000.0,
                back_spin: 5000.0,
                side_spin: 0.0,
                hla: 0.0,
                vla: 18.0,
            },
            Some(ClubData::from_speed(100.0)),
            true,
        );
        // The ball goes out in the normal format (Tournament Mode).
        mgr.send_shot_data(shot.clone().ball_only()).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Success");

        // The late club packet of the same shot follows the same format.
        mgr.send_shot_data(shot.club_only()).await;

        use super::super::protocol::JsonObjectFramer;
        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        let mut buf = [0u8; 4096];
        while packets.len() < 2 {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the club packet goes out in the format the shot used")
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let second: serde_json::Value =
            serde_json::from_str(packets.get(1).expect("two packets")).unwrap();
        assert_eq!(second["ShotNumber"], 1);
        assert_eq!(second["ClubData"]["Speed"], 100.0);
        assert!(second["BallData"].is_null());
        mgr.disconnect();
    }

    /// Pureplay over OpenConnect: the JSON cannot mark a value as
    /// estimated, so the packet carries the measured values only — the
    /// derived back and side spin are left out and the club keeps its
    /// measured speed. The detection is the always-on one: the choice.
    #[tokio::test]
    async fn pureplay_open_connect_gets_measured_values_only() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| {
            s.open_connect.simulator = Simulator::PureplayOpenConnect;
        });
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());
        mgr.choose(target(
            port,
            FoundSimulator::PureplayOpenConnect,
            "Pureplay",
        ));
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        mgr.send_shot_data(rpt_shot(1)).await;

        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        let mut buf = [0u8; 4096];
        while packets.is_empty() {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the shot packet goes out")
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let v: serde_json::Value = serde_json::from_str(&packets[0]).unwrap();
        assert_eq!(v["ShotNumber"], 1);
        assert_eq!(v["BallData"]["Speed"], 143.0);
        assert_eq!(v["BallData"]["TotalSpin"], 3000.0);
        assert_eq!(v["BallData"]["SpinAxis"], 2.0);
        // The derived spin is left out: OpenConnect cannot mark it.
        assert!(v["BallData"].get("BackSpin").is_none());
        assert!(v["BallData"].get("SideSpin").is_none());
        assert_eq!(v["ClubData"]["Speed"], 100.0);
        mgr.disconnect();
    }

    /// The built-in putting camera to Pureplay (OpenConnect): the putting
    /// multiplier decides. At anything other than 1.0 the camera's speed
    /// is no longer a measurement — an estimate — and the shot is refused:
    /// nothing goes on the wire. At 1.0 the measured speed and direction
    /// go out, and nothing else a putt has.
    #[tokio::test]
    async fn pureplay_open_connect_putt_follows_the_multiplier() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        ctx.update_settings(|s| {
            s.open_connect.simulator = Simulator::PureplayOpenConnect;
        });
        let (mut mgr, _fake) = manager_with(ctx.clone(), Vec::new());
        mgr.choose(target(
            port,
            FoundSimulator::PureplayOpenConnect,
            "Pureplay",
        ));
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The native-putt provenance shape: everything the camera does not
        // measure is Missing; the speed and the direction are measured
        // only when the multiplier left them alone (1.0).
        let putt = |num: i32, measured: bool| {
            OpenConnectApiMessage::new_shot(
                num,
                false,
                BallData {
                    speed: 3.0,
                    spin_axis: 0.0,
                    total_spin: 0.0,
                    back_spin: 0.0,
                    side_spin: 0.0,
                    hla: 0.2,
                    vla: 0.0,
                },
                None,
                false,
            )
            .with_provenance(ShotProvenance {
                ball_speed: if measured {
                    Provenance::Measured
                } else {
                    Provenance::Estimated
                },
                hla: if measured {
                    Provenance::Measured
                } else {
                    Provenance::Estimated
                },
                vla: Provenance::Missing,
                total_spin: Provenance::Missing,
                back_spin: Provenance::Missing,
                side_spin: Provenance::Missing,
                spin_axis: Provenance::Missing,
                club_speed: Provenance::Missing,
                attack_angle: Provenance::Missing,
                club_path: Provenance::Missing,
                face_angle: Provenance::Missing,
                loft: Provenance::Missing,
                made_up: false,
            })
        };

        // Multiplier other than 1.0: the speed is an estimate — the shot
        // is refused and nothing goes on the wire.
        mgr.send_shot_data(putt(1, false)).await;
        let mut buf = [0u8; 4096];
        assert!(
            tokio::time::timeout(Duration::from_millis(500), peer.read(&mut buf))
                .await
                .is_err(),
            "an estimated putt does not go to Pureplay over OpenConnect"
        );
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        assert_eq!(ctx.snapshot().gspro_status, "CONNECTED, SHOT NOT SENT");

        // Multiplier 1.0: the measured speed and direction go out — and
        // nothing else a putt has.
        mgr.send_shot_data(putt(2, true)).await;
        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        while packets.is_empty() {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the measured putt goes out")
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let v: serde_json::Value = serde_json::from_str(&packets[0]).unwrap();
        assert_eq!(v["ShotNumber"], 2);
        assert_eq!(v["BallData"]["Speed"], 3.0);
        assert_eq!(v["BallData"]["Hla"], 0.2);
        assert!(v["BallData"].get("Vla").is_none());
        assert!(v["BallData"].get("TotalSpin").is_none());
        assert!(v["BallData"].get("SpinAxis").is_none());
        assert!(v["ClubData"].is_null());
        assert_eq!(v["ShotDataOptions"]["ContainsClubData"], false);
        mgr.disconnect();
    }

    /// Discovery named a Pureplay program on this computer while the
    /// settings choice is Auto: the Pureplay rules follow the connected
    /// simulator — the test shot is refused, the measured shot goes with
    /// its estimates left out, and the disconnect ends it.
    #[tokio::test]
    async fn auto_choice_follows_a_found_pureplay_target() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx(); // the default choice: Auto
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(
                port,
                FoundSimulator::PureplayOpenConnect,
                "Pureplay",
            )],
        );
        mgr.connect();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // The found target activates the rules, whatever the choice says.
        assert!(ctx.pureplay_simulator_active());

        // A made-up test shot: refused, nothing on the wire.
        mgr.send_shot_data(OpenConnectApiMessage::random_test_shot(1, false))
            .await;
        let mut buf = [0u8; 4096];
        assert!(
            tokio::time::timeout(Duration::from_millis(500), peer.read(&mut buf))
                .await
                .is_err(),
            "a test shot does not go to a found Pureplay"
        );
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");

        // A measured shot goes, with its estimates left out.
        mgr.send_shot_data(rpt_shot(2)).await;
        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        while packets.is_empty() {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the measured shot goes out")
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let v: serde_json::Value = serde_json::from_str(&packets[0]).unwrap();
        assert_eq!(v["BallData"]["Speed"], 143.0);
        assert_eq!(v["BallData"]["TotalSpin"], 3000.0);
        assert!(v["BallData"].get("BackSpin").is_none());
        assert!(v["BallData"].get("SideSpin").is_none());

        // The disconnect ends the rules.
        mgr.disconnect();
        wait_until("the rules end", &ctx, || {
            (!ctx.pureplay_simulator_active()).then_some(())
        })
        .await;
    }

    /// Auto + a found GSPro: nothing changes — the shot goes with every
    /// value, even the unmeasured ones.
    #[tokio::test]
    async fn a_found_gspro_target_keeps_every_value() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );
        mgr.connect();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(!ctx.pureplay_simulator_active());

        // The default provenance: everything Estimated. GSPro gets it all.
        mgr.send_shot_data(test_shot(1)).await;
        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        let mut buf = [0u8; 4096];
        while packets.is_empty() {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the shot goes out")
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let v: serde_json::Value = serde_json::from_str(&packets[0]).unwrap();
        assert_eq!(v["BallData"]["BackSpin"], 2999.0);
        assert_eq!(v["BallData"]["SideSpin"], 52.0);
        mgr.disconnect();
    }

    /// A simulator that names itself Pureplay in its own text turns the
    /// rules on for the rest of the session — whatever discovery said and
    /// whatever the choice is. Other text changes nothing.
    #[tokio::test]
    async fn a_pureplay_message_turns_on_the_rules() {
        let (listener, port) = listener_port().await;
        let (guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );
        mgr.connect();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(!ctx.pureplay_simulator_active());

        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(true));
        let stamp = Arc::new(Mutex::new(Instant::now()));
        let say = |message: &str| {
            handle_incoming_gspro_message(
                &format!(r#"{{"Code":202,"Message":"{message}"}}"#),
                &ctx,
                &relay,
                &is_putting,
                &is_device_armed,
                &stamp,
                &stamp,
            )
        };

        // "GSPro ready" changes nothing.
        say("GSPro ready");
        assert!(!ctx.pureplay_simulator_active());

        // "Pureplay ready" — the simulator names itself: the rules apply.
        say("Pureplay ready");
        assert!(ctx.pureplay_simulator_active());
        let log_path = guard.path().join("appLog.log");
        let logged = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = std::fs::read_to_string(&log_path).unwrap_or_default();
                if text.contains("Simulator identifies itself as Pureplay") {
                    break text;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the INFO line is logged");
        assert_eq!(
            logged
                .matches("Simulator identifies itself as Pureplay")
                .count(),
            1
        );

        // The test shot is refused now...
        mgr.send_shot_data(OpenConnectApiMessage::random_test_shot(2, false))
            .await;
        let mut buf = [0u8; 4096];
        assert!(
            tokio::time::timeout(Duration::from_millis(500), peer.read(&mut buf))
                .await
                .is_err(),
            "the test shot does not go"
        );
        // ...and the measured shot goes with its estimates left out.
        mgr.send_shot_data(rpt_shot(3)).await;
        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        while packets.is_empty() {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .expect("the measured shot goes out")
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let v: serde_json::Value = serde_json::from_str(&packets[0]).unwrap();
        assert_eq!(v["BallData"]["Speed"], 143.0);
        assert!(v["BallData"].get("BackSpin").is_none());

        // A second "Pureplay ready" adds nothing and logs nothing.
        say("Pureplay ready");
        sleep(Duration::from_millis(300)).await;
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert_eq!(
            text.matches("Simulator identifies itself as Pureplay")
                .count(),
            1
        );
        mgr.disconnect();
    }

    /// The old behaviour, kept: an invalid ball speed is a misread, not wire
    /// traffic; a split shot goes in two packets under one number.
    #[tokio::test]
    async fn shots_keep_their_old_rules() {
        let (listener, port) = listener_port().await;
        let (_guard, ctx, _rx) = test_ctx();
        let (mut mgr, _fake) = manager_with(
            ctx.clone(),
            vec![target(port, FoundSimulator::GsPro, "GSPro")],
        );
        mgr.connect();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .unwrap()
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;

        // Invalid speed: stored as Fail, nothing on the wire.
        let bad = OpenConnectApiMessage::new_shot(
            1,
            false,
            BallData {
                speed: 0.0,
                spin_axis: 0.0,
                total_spin: 0.0,
                back_spin: 0.0,
                side_spin: 0.0,
                hla: 0.0,
                vla: 0.0,
            },
            None,
            false,
        );
        mgr.send_shot_data(bad).await;
        assert_eq!(ctx.snapshot().shots[0].result, "Fail");
        let mut buf = [0u8; 4096];
        let nothing = tokio::time::timeout(Duration::from_millis(200), peer.read(&mut buf)).await;
        assert!(nothing.is_err(), "{nothing:?}");

        // A split shot: ball first, club under the same number.
        let ball = BallData {
            speed: 120.0,
            spin_axis: 0.0,
            total_spin: 5000.0,
            back_spin: 5000.0,
            side_spin: 0.0,
            hla: 0.0,
            vla: 18.0,
        };
        let shot = |number, speed, aoa| {
            OpenConnectApiMessage::new_shot(
                number,
                false,
                ball.clone(),
                Some(ClubData {
                    angle_of_attack: aoa,
                    ..ClubData::from_speed(speed)
                }),
                true,
            )
        };
        mgr.send_shot_data(shot(1, 80.0, None).ball_only()).await;
        assert_eq!(ctx.snapshot().shots[0].club_speed, 80.0, "known already");
        mgr.send_shot_data(shot(1, 100.0, Some(-4.5)).club_only())
            .await;
        wait_until("the late club data is stored", &ctx, || {
            (ctx.snapshot().shots[0].club_speed == 100.0).then_some(())
        })
        .await;

        use super::super::protocol::JsonObjectFramer;
        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        while packets.len() < 2 {
            let n = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            packets.extend(framer.push(&buf[..n]));
        }
        let packets: Vec<serde_json::Value> = packets
            .iter()
            .map(|p| serde_json::from_str(p).unwrap())
            .collect();
        for packet in &packets {
            assert_eq!(packet["ShotNumber"], 1);
        }
        assert!(packets[0]["ClubData"].is_null());
        assert_eq!(packets[1]["ClubData"]["AngleOfAttack"], -4.5);
        mgr.disconnect();
    }

    /// Code 200 clears the armed flag — but only for a shot that awaits its
    /// answer; Code 201 arms, and respects the hold.
    #[test]
    fn incoming_codes_drive_the_monitor() {
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(true));
        let stamp = Arc::new(Mutex::new(Instant::now()));

        // A shot is in flight: its 200 is the ack.
        ctx.update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
        handle_incoming_gspro_message(
            r#"{"Code": 200, "Message": "GSPro received shot"}"#,
            &ctx,
            &relay,
            &is_putting,
            &is_device_armed,
            &stamp,
            &stamp,
        );
        assert!(
            !is_device_armed.load(Ordering::SeqCst),
            "Code 200 must clear is_device_armed"
        );

        let mut auto_arms = |held: bool| {
            ctx.update_ui(|ui| ui.remote_arm_held = held);
            handle_incoming_gspro_message(
                r#"{"Code": 201, "Player": {"DistanceToTarget": 150.0, "Club": "7I"}}"#,
                &ctx,
                &relay,
                &is_putting,
                &is_device_armed,
                &stamp,
                &stamp,
            );
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .filter(|c| {
                    let BackendCommand::Monitor(MonitorCommand::Arm(intent)) = c else {
                        return false;
                    };
                    assert_eq!(*intent, ArmIntent::Simulator);
                    true
                })
                .count()
        };
        assert_eq!(auto_arms(true), 0, "held: no arm");
        ctx.release_remote_arm();
        assert_eq!(auto_arms(false), 1, "the hold is over");
        assert_eq!(auto_arms(false), 0, "already armed");
    }

    /// A 200 is a shot ack only while a shot awaits its answer: a 200 that
    /// answers a status message changes nothing — not the armed bookkeeping,
    /// not the shot stamp, not the remembered simulator ready — while the
    /// shot's own 200 acks. (The bug: every 200 acked, so a simulator that
    /// answers status messages disarmed the bookkeeping between shots.)
    #[test]
    fn a_status_200_changes_nothing_and_a_shot_200_acks() {
        let (_guard, ctx, _cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(true));
        let stamp = Arc::new(Mutex::new(Instant::now()));
        let send = |raw: &str| {
            handle_incoming_gspro_message(
                raw,
                &ctx,
                &relay,
                &is_putting,
                &is_device_armed,
                &stamp,
                &stamp,
            );
        };

        // The simulator armed the unit and a remembered ready is in place.
        send(r#"{"Code": 201, "Player": {"DistanceToTarget": 150.0, "Club": "DR"}}"#);
        ctx.remember_simulator_ready_dropped();
        let armed_stamp = *stamp.lock().unwrap();

        // The 200 answering a status message: nothing changes.
        std::thread::sleep(Duration::from_millis(20));
        send(r#"{"Code": 200, "Message": "Message received"}"#);
        assert!(
            is_device_armed.load(Ordering::SeqCst),
            "a status 200 must not clear the armed flag"
        );
        assert!(
            ctx.take_simulator_ready_dropped(),
            "a status 200 must not forget the remembered ready"
        );
        ctx.remember_simulator_ready_dropped();
        assert_eq!(
            *stamp.lock().unwrap(),
            armed_stamp,
            "a status 200 must not stamp the shot time"
        );

        // The evidence case: a status in flight when the shot goes out. Its
        // 200 arrives first and answers the status — it never acks the shot;
        // the shot's own 200, next in line, still acks.
        std::thread::sleep(Duration::from_millis(20));
        ctx.update_ui(|ui| ui.shot_gate.status_sent(Instant::now()));
        std::thread::sleep(Duration::from_millis(20));
        ctx.update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
        send(r#"{"Code": 200, "Message": "Message received"}"#);
        assert!(
            is_device_armed.load(Ordering::SeqCst),
            "the status's 200 must not ack the shot waiting behind it"
        );
        assert!(
            ctx.take_simulator_ready_dropped(),
            "the status's 200 must not forget the remembered ready"
        );
        ctx.remember_simulator_ready_dropped();

        // The shot's own 200, next in line, acks.
        send(r#"{"Code": 200, "Message": "Club & Ball Data received"}"#);
        assert!(
            !is_device_armed.load(Ordering::SeqCst),
            "the shot's 200 clears the armed flag"
        );
        assert!(
            !ctx.take_simulator_ready_dropped(),
            "the shot's 200 forgets the remembered ready"
        );
        assert!(
            *stamp.lock().unwrap() > armed_stamp,
            "the shot's 200 stamps the shot time"
        );
    }

    /// A 201 with `DistanceToTarget` 0.0 must not arm — GSPro sends it while
    /// it has no target (the one real capture shows it at connect) — and the
    /// reason is logged: it looks like a ready.
    #[test]
    fn a_zero_distance_201_does_not_arm_and_says_why() {
        let (guard, ctx, mut cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(false));
        let stamp = Arc::new(Mutex::new(Instant::now()));
        handle_incoming_gspro_message(
            r#"{"Code": 201, "Player": {"DistanceToTarget": 0.0, "Club": "DR"}}"#,
            &ctx,
            &relay,
            &is_putting,
            &is_device_armed,
            &stamp,
            &stamp,
        );
        assert!(
            !is_device_armed.load(Ordering::SeqCst),
            "a zero distance must not arm"
        );
        assert!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .all(|c| !matches!(c, BackendCommand::Monitor(MonitorCommand::Arm(_)))),
            "no ARM command goes out"
        );
        let log_path = guard.path().join("appLog.log");
        let mut logged = String::new();
        for _ in 0..500 {
            logged = std::fs::read_to_string(&log_path).unwrap_or_default();
            if logged.contains("no ARM requested (zero distance)") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            logged.contains("DistanceToTarget 0.0"),
            "the reason is logged: {logged}"
        );
    }

    /// The remembered ready (a 201 the alignment hold dropped) is forgotten
    /// exactly where the hold era ends: a shot (200), a round end (203), a
    /// simulator disconnect, a monitor switch, a unit link down. Doubled
    /// messages (Infinite Tees sends every message twice) and split-packet
    /// sims (each packet answered with its own 200) change none of it.
    #[test]
    fn a_dropped_ready_is_remembered_and_forgotten_on_doubles() {
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(true));
        let stamp = Arc::new(Mutex::new(Instant::now()));
        let send = |raw: &'static str| {
            handle_incoming_gspro_message(
                raw,
                &ctx,
                &relay,
                &is_putting,
                &is_device_armed,
                &stamp,
                &stamp,
            )
        };
        let mut arms = || {
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .filter(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::Arm(_))))
                .count()
        };

        // The hold drops the 201 and remembers it; Infinite Tees doubles it.
        ctx.update_ui(|ui| ui.remote_arm_held = true);
        send(
            r#"{"Code": 201, "Message": "IT ready", "Player": {"DistanceToTarget": 150.0, "Club": "7I"}}"#,
        );
        send(
            r#"{"Code": 201, "Message": "IT ready", "Player": {"DistanceToTarget": 150.0, "Club": "7I"}}"#,
        );
        ctx.update_ui(|ui| ui.remote_arm_held = false);
        assert_eq!(arms(), 0, "held: no arm, doubled or not");
        assert!(
            ctx.take_simulator_ready_dropped(),
            "the dropped ready is remembered"
        );
        // Put it back for each scenario below.
        ctx.remember_simulator_ready_dropped();

        // A shot (200), doubled: the memory goes and the armed flag clears.
        // The shot is in flight, so its 200s are shot acks.
        ctx.update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
        send(r#"{"Code": 200, "Message": "IT shot"}"#);
        send(r#"{"Code": 200, "Message": "IT shot"}"#);
        assert!(!is_device_armed.load(Ordering::SeqCst), "200 clears armed");
        assert!(!ctx.take_simulator_ready_dropped(), "200 forgets it");
        ctx.remember_simulator_ready_dropped();

        // A round end (203), doubled: with nothing armed (the 200 above
        // cleared it), no disarm goes out either.
        send(r#"{"Code": 203, "Message": "IT round ended"}"#);
        send(r#"{"Code": 203, "Message": "IT round ended"}"#);
        assert!(!ctx.take_simulator_ready_dropped(), "203 forgets it");
        assert!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .all(|c| !matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm))),
            "nothing armed: the doubled 203 sends no disarm"
        );
        ctx.remember_simulator_ready_dropped();

        // A simulator disconnect forgets it too.
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.disconnect();
        assert!(
            !ctx.take_simulator_ready_dropped(),
            "simulator disconnect forgets it"
        );

        // A monitor switch forgets it: the memory named the old unit.
        let mgr = OpenConnectManager::new(ctx.clone());
        mgr.is_device_armed.store(true, Ordering::SeqCst);
        ctx.remember_simulator_ready_dropped();
        mgr.rearm_monitor();
        assert!(!mgr.is_device_armed.load(Ordering::SeqCst));
        assert!(!ctx.take_simulator_ready_dropped(), "switch forgets it");

        // A unit link down: armed bookkeeping and the memory both go.
        let mgr = OpenConnectManager::new(ctx.clone());
        mgr.is_device_armed.store(true, Ordering::SeqCst);
        ctx.remember_simulator_ready_dropped();
        mgr.unit_link_ended();
        assert!(!mgr.is_device_armed.load(Ordering::SeqCst));
        assert!(
            !ctx.take_simulator_ready_dropped(),
            "unit link down forgets it"
        );

        // The unit reporting disarmed: the armed flag goes, the memory stays
        // - it names the simulator's ask, not the unit's state. The simulator's
        // arm hold survives the post-shot 2008 too: it ends on a user disarm, a
        // manual ARM, a round end, a disconnect or a reconnect — not here, or a
        // gone simulator would leave the unit armed with the game closed.
        let mgr = OpenConnectManager::new(ctx.clone());
        mgr.is_device_armed.store(true, Ordering::SeqCst);
        ctx.remember_simulator_ready_dropped();
        ctx.set_simulator_armed(true);
        let seq_before = mgr.disarm_seq.load(Ordering::SeqCst);
        mgr.unit_disarmed();
        assert!(!mgr.is_device_armed.load(Ordering::SeqCst));
        assert!(
            ctx.take_simulator_ready_dropped(),
            "disarm keeps the memory"
        );
        assert!(
            ctx.read_ui(|ui| ui.simulator_armed),
            "the simulator's arm hold survives the unit's 2008"
        );
        assert_eq!(
            mgr.disarm_seq.load(Ordering::SeqCst),
            seq_before,
            "a pending simulator-gone grace is not cancelled by the 2008"
        );
    }

    /// C2-3: the post-shot 2008 must not end the simulator's arm hold. The hold
    /// is what the gone-simulator grace keys on (`note_session_ended` schedules
    /// it only while `simulator_armed`); clearing it on the unit's own 2008 left
    /// a gone simulator's unit armed with the game closed, because after the
    /// first shot the hold was gone for good.
    #[test]
    fn the_post_shot_disarm_keeps_the_simulators_arm_hold() {
        let (_guard, ctx, _rx) = test_ctx();
        let mgr = OpenConnectManager::new(ctx.clone());
        // The simulator armed the unit (201), then the unit fires a shot and
        // reports itself disarmed (the 2008 before the auto re-arm).
        ctx.set_simulator_armed(true);
        mgr.is_device_armed.store(true, Ordering::SeqCst);
        mgr.unit_disarmed();
        // The unit's own armed bookkeeping clears ...
        assert!(!mgr.is_device_armed.load(Ordering::SeqCst));
        // ... but the simulator's hold survives, so a later session end still
        // schedules the disarm grace. Before the fix this was false.
        assert!(
            ctx.read_ui(|ui| ui.simulator_armed),
            "the simulator's arm hold survives the unit's 2008"
        );
    }

    /// A round end after the shot ack still cancels the pending re-arm: the
    /// 200 cleared the armed bookkeeping and the unit reports disarmed
    /// mid-shot, so no disarm goes out — but the driver's queued, retried and
    /// post-shot re-arm must not survive the round. A doubled 203 sends the
    /// cancel twice (idempotent in the driver) and still no disarm.
    #[test]
    fn a_round_end_after_the_shot_ack_cancels_the_pending_rearm() {
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(true));
        let stamp = Arc::new(Mutex::new(Instant::now()));
        let send = |raw: &'static str| {
            handle_incoming_gspro_message(
                raw,
                &ctx,
                &relay,
                &is_putting,
                &is_device_armed,
                &stamp,
                &stamp,
            )
        };
        let mut drains = || {
            let cmds: Vec<_> = std::iter::from_fn(|| cmd_rx.try_recv().ok()).collect();
            let cancels = cmds
                .iter()
                .filter(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::CancelPendingArm)))
                .count();
            let disarms = cmds
                .iter()
                .filter(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm)))
                .count();
            (cancels, disarms)
        };

        // A shot in flight: the simulator armed the unit, then the ack
        // (200) clears the bookkeeping.
        send(
            r#"{"Code": 201, "Message": "IT ready", "Player": {"DistanceToTarget": 150.0, "Club": "7I"}}"#,
        );
        ctx.update_ui(|ui| ui.shot_gate.shot_sent(Instant::now()));
        send(r#"{"Code": 200, "Message": "IT shot"}"#);
        assert!(!is_device_armed.load(Ordering::SeqCst));
        assert_eq!(drains(), (0, 0), "the shot sends nothing");

        // The round ends while the unit still reports disarmed: no disarm,
        // but the cancel goes out — the doubled 203 sends it once more and
        // still no disarm (the unit is not armed to disarm).
        send(r#"{"Code": 203, "Message": "IT round ended"}"#);
        assert_eq!(drains(), (1, 0), "the round end cancels the pending re-arm");
        send(r#"{"Code": 203, "Message": "IT round ended"}"#);
        assert_eq!(
            drains(),
            (1, 0),
            "the doubled 203 sends its own cancel, and still no disarm"
        );
    }

    /// Code 203 always disarms — whoever armed it. The real captures send 203
    /// twice about two seconds
    /// apart with 201s between and around them: the sequence 201, 203, 201,
    /// 201, 203 must end disarmed, the doubled 203s send no second disarm,
    /// and the next 201 arms again.
    #[test]
    fn round_end_always_disarms_and_doubles_send_nothing() {
        {
            let (_guard, ctx, mut cmd_rx) = test_ctx();
            let relay = OpenConnectRelay::new(ctx.clone());
            let is_putting = Arc::new(AtomicBool::new(false));
            let is_device_armed = Arc::new(AtomicBool::new(false));
            let stamp = Arc::new(Mutex::new(Instant::now()));
            let send = |raw: &'static str| {
                handle_incoming_gspro_message(
                    raw,
                    &ctx,
                    &relay,
                    &is_putting,
                    &is_device_armed,
                    &stamp,
                    &stamp,
                )
            };
            const ARM_201: &str =
                r#"{"Code": 201, "Player": {"DistanceToTarget": 150.0, "Club": "7I"}}"#;
            const END_203: &str = r#"{"Code": 203, "Message": "IT round ended"}"#;
            // The capture sequence, with both 203s doubled.
            send(ARM_201);
            send(END_203);
            send(ARM_201);
            send(ARM_201);
            send(END_203);
            send(END_203);
            let kinds: Vec<bool> = std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .filter(|c| {
                    matches!(
                        c,
                        BackendCommand::Monitor(MonitorCommand::Arm(ArmIntent::Simulator))
                            | BackendCommand::Monitor(MonitorCommand::Disarm)
                    )
                })
                .map(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm)))
                .collect();
            // false = Arm(Simulator), true = Disarm: arm, disarm, arm, disarm.
            assert_eq!(
                kinds,
                vec![false, true, false, true],
                "the doubled 201 adds no arm, \
                 the doubled 203s add no disarm, and the second 201 re-armed"
            );
            assert!(
                !is_device_armed.load(Ordering::SeqCst),
                "the sequence ends disarmed"
            );
        }
    }

    /// The 203 decision: the simulator's own bookkeeping, or the unit
    /// reporting armed however it was armed — a manual ARM then 203
    /// disarms; a doubled 203 with the unit already disarmed sends nothing.
    #[test]
    fn round_end_disarms_by_the_simulator_bookkeeping_or_the_unit() {
        assert!(crate::open_connect::incoming::round_end_disarms(
            true, false
        ));
        assert!(crate::open_connect::incoming::round_end_disarms(
            false, true
        ));
        assert!(!crate::open_connect::incoming::round_end_disarms(
            false, false
        ));
    }

    /// The grace is ten seconds; the decision after the wait is the
    /// sequence, the simulator's arm and the unit's own state — nothing
    /// else can cancel it. The wait itself runs on the simulated clock in
    /// `the_grace_task_disarms_a_gone_simulators_unit_and_nothing_else`.
    #[test]
    fn the_grace_is_ten_seconds_and_decided_by_seq_and_flags() {
        assert_eq!(SIMULATOR_GONE_GRACE, Duration::from_secs(10));
        let seq = 7;
        assert!(disarm_still_applies(seq, seq, true, true));
        // A reconnect in the meantime (the sequence moved): cancelled.
        assert!(!disarm_still_applies(seq + 1, seq, true, true));
        // A manual ARM or a disarm took the arm away: cancelled.
        assert!(!disarm_still_applies(seq, seq, false, true));
        // The unit is already disarmed: nothing to do.
        assert!(!disarm_still_applies(seq, seq, true, false));
    }

    /// A simulator that is gone disarms only the unit it armed: a manual
    /// ARM is never overridden, and an already-disarmed unit is left alone.
    #[test]
    fn a_gone_simulator_disarms_only_its_own_arm() {
        assert!(gone_disarms(true, true));
        assert!(
            !gone_disarms(false, true),
            "a manual ARM is never overridden"
        );
        assert!(!gone_disarms(true, false), "already disarmed");
    }

    /// A session that ended schedules the grace only when the simulator
    /// armed the unit; the sequence it returns is what a reconnect moves.
    #[test]
    fn the_grace_is_scheduled_only_for_the_simulators_own_arm() {
        let (_guard, ctx, _cmd_rx) = test_ctx();
        let mgr = OpenConnectManager::new(ctx.clone());
        let shared = mgr.session_shared();
        assert!(
            shared.note_session_ended().is_none(),
            "nothing armed: no grace"
        );
        ctx.set_simulator_armed(true);
        let seq = shared
            .note_session_ended()
            .expect("the simulator armed it: a grace");
        // A reconnect moves the sequence: the pending grace is cancelled.
        shared.disarm_seq.fetch_add(1, Ordering::SeqCst);
        assert_ne!(shared.disarm_seq.load(Ordering::SeqCst), seq);
    }

    /// A mock driver installed as the active monitor, so `monitor_status()`
    /// answers like a real unit's.
    fn mock_monitor_armed(
        ctx: &SharedContext,
        armed: bool,
    ) -> crate::launch_monitor::MonitorHandle {
        use crate::launch_monitor::{mock_monitor::MockMonitor, MonitorHandle, MonitorServices};
        let (event_tx, _events) = mpsc::unbounded_channel();
        let mock = Arc::new(MockMonitor::new(MonitorServices {
            ctx: ctx.clone(),
            event_tx,
        }));
        mock.set_armed(armed);
        let handle: MonitorHandle = mock;
        ctx.set_active_monitor(&handle);
        handle
    }

    /// The whole grace task with a simulated clock: ten seconds of virtual
    /// time, then the disarm — unless a reconnect, a manual ARM or the unit
    /// reporting disarmed cancelled it.
    #[tokio::test(start_paused = true)]
    async fn the_grace_task_disarms_a_gone_simulators_unit_and_nothing_else() {
        // Case 1: everything in place — the disarm goes out.
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let _mock = mock_monitor_armed(&ctx, true);
        ctx.set_simulator_armed(true);
        let mgr = OpenConnectManager::new(ctx.clone());
        let shared = mgr.session_shared();
        let seq = shared.note_session_ended().expect("scheduled");
        spawn_simulator_gone_disarm(shared.ctx.clone(), shared.disarm_seq.clone(), seq);
        // The virtual clock runs the ten seconds for everyone.
        tokio::time::sleep(Duration::from_secs(11)).await;
        tokio::task::yield_now().await;
        assert!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .any(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm))),
            "the simulator stayed gone: the unit is disarmed"
        );

        // Case 2: a reconnect within the grace — cancelled.
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let _mock = mock_monitor_armed(&ctx, true);
        ctx.set_simulator_armed(true);
        let mgr = OpenConnectManager::new(ctx.clone());
        let shared = mgr.session_shared();
        let seq = shared.note_session_ended().expect("scheduled");
        shared.disarm_seq.fetch_add(1, Ordering::SeqCst); // the reconnect
        spawn_simulator_gone_disarm(shared.ctx.clone(), shared.disarm_seq.clone(), seq);
        tokio::time::sleep(Duration::from_secs(11)).await;
        tokio::task::yield_now().await;
        assert!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .all(|c| !matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm))),
            "a reconnect within the grace keeps the arm"
        );

        // Case 3: a manual ARM took over — cancelled.
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let _mock = mock_monitor_armed(&ctx, true);
        ctx.set_simulator_armed(true);
        let mgr = OpenConnectManager::new(ctx.clone());
        let shared = mgr.session_shared();
        let seq = shared.note_session_ended().expect("scheduled");
        ctx.set_simulator_armed(false); // the manual ARM
        spawn_simulator_gone_disarm(shared.ctx.clone(), shared.disarm_seq.clone(), seq);
        tokio::time::sleep(Duration::from_secs(11)).await;
        tokio::task::yield_now().await;
        assert!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .all(|c| !matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm))),
            "a manual ARM is never overridden"
        );

        // Case 4: the unit reports itself disarmed — nothing to do.
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let _mock = mock_monitor_armed(&ctx, false);
        ctx.set_simulator_armed(true);
        let mgr = OpenConnectManager::new(ctx.clone());
        let shared = mgr.session_shared();
        let seq = shared.note_session_ended().expect("scheduled");
        spawn_simulator_gone_disarm(shared.ctx.clone(), shared.disarm_seq.clone(), seq);
        tokio::time::sleep(Duration::from_secs(11)).await;
        tokio::task::yield_now().await;
        assert!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .all(|c| !matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm))),
            "the unit is already disarmed"
        );
    }

    /// The user's Disconnect disarms at once — only when the simulator
    /// armed the unit; a manual ARM is never overridden.
    #[test]
    fn disconnect_disarms_at_once_only_for_the_simulators_own_arm() {
        // Armed by the simulator: the disarm goes out at once.
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let _mock = mock_monitor_armed(&ctx, true);
        ctx.set_simulator_armed(true);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.disconnect();
        assert_eq!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .filter(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm)))
                .count(),
            1,
            "simulator armed it: disarm at once"
        );

        // A manual ARM (the simulator never armed it): nothing goes out.
        let (_guard, ctx, mut cmd_rx) = test_ctx();
        let _mock = mock_monitor_armed(&ctx, true);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.disconnect();
        assert_eq!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .filter(|c| matches!(c, BackendCommand::Monitor(MonitorCommand::Disarm)))
                .count(),
            0,
            "a manual ARM is never overridden"
        );
    }

    /// Toggling the relay setting alone starts and stops the listener.
    #[tokio::test]
    async fn relay_follows_the_setting_live() {
        let (_guard, ctx, _cmd_rx) = test_ctx();
        let mut mgr = OpenConnectManager::new(ctx.clone());
        ctx.update_settings(|s| {
            s.open_connect.enable_api_relay = true;
            s.open_connect.api_relay_port = 0;
        });
        mgr.on_settings_updated();
        for _ in 0..200 {
            if mgr.relay.is_running() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(mgr.relay.is_running());
        // Port 0 lets the OS pick; the status carries the port bound.
        assert!(matches!(
            ctx.snapshot().relay_status,
            RelayStatus::Listening(_)
        ));

        ctx.update_settings(|s| s.open_connect.enable_api_relay = false);
        mgr.on_settings_updated();
        assert!(!mgr.relay.is_running());
        assert_eq!(ctx.snapshot().relay_status, RelayStatus::Stopped);
    }

    /// The unit's own values ride along into the stored record; the
    /// simulator's JSON never sees them.
    #[test]
    fn lm_values_reach_the_record_and_never_the_simulator() {
        let (_guard, ctx, _cmd_rx) = test_ctx();
        let msg = OpenConnectApiMessage::new_shot(
            1,
            false,
            BallData {
                speed: 148.0,
                spin_axis: 0.0,
                total_spin: 2700.0,
                back_spin: 2695.0,
                side_spin: -160.0,
                hla: 1.0,
                vla: 14.0,
            },
            Some(ClubData {
                face_to_target: Some(-0.8),
                loft: Some(24.7),
                impact_horizontal: Some(0.25),
                impact_vertical: Some(-0.5),
                ..ClubData::from_speed(110.0)
            }),
            true,
        )
        .with_lm_extras(crate::open_connect::LmShotExtras {
            carry: Some(240.0),
            total: Some(255.0),
            side_carry: Some(4.0),
            apex: Some(88.0),
            descent_angle: Some(41.0),
            flight_path: Some(crate::flight_path::FlightPath {
                x: [0.1; 7],
                y: [0.2; 7],
                z: [0.3; 7],
                duration_secs: 1.5,
            }),
        });
        let record = shot_record_from_msg(&msg, &ctx, "Good");
        assert_eq!(record.carry, Some(240.0));
        assert_eq!(record.total, Some(255.0));
        assert_eq!(record.side_carry, Some(4.0));
        assert_eq!(record.apex, Some(88.0));
        assert_eq!(record.descent_angle, Some(41.0));
        // The measured flight path rides along into the stored record too.
        assert!(record.flight_path.is_some());
        assert_eq!(record.face_angle, Some(-0.8));
        assert_eq!(record.dynamic_loft, Some(24.7));
        assert_eq!(record.impact_horizontal, Some(0.25));
        assert_eq!(record.impact_vertical, Some(-0.5));
        // The simulator's JSON never sees them — byte for byte the message
        // it was before these fields existed: a message carrying every new
        // value serializes exactly like one without.
        let json = msg.to_json().unwrap();
        for key in [
            "Carry",
            "\"Total\"",
            "SideCarry",
            "Apex",
            "Descent",
            "Impact",
            "Provenance",
            "Measured",
            "Estimated",
        ] {
            assert!(!json.contains(key), "{key} in {json}");
        }
        let plain = OpenConnectApiMessage::new_shot(
            1,
            false,
            BallData {
                speed: 148.0,
                spin_axis: 0.0,
                total_spin: 2700.0,
                back_spin: 2695.0,
                side_spin: -160.0,
                hla: 1.0,
                vla: 14.0,
            },
            Some(ClubData {
                face_to_target: Some(-0.8),
                loft: Some(24.7),
                ..ClubData::from_speed(110.0)
            }),
            true,
        );
        assert_eq!(
            json,
            plain.to_json().unwrap(),
            "the new fields do not change the simulator's JSON"
        );
    }

    #[test]
    fn simulator_acks_status_follows_connected_target_only() {
        use crate::open_connect::discovery::{FoundSimulator, SimulatorTarget};
        use crate::settings::Simulator;

        let make_target = |simulator: FoundSimulator| SimulatorTarget {
            simulator,
            label: "test".into(),
            addr: "127.0.0.1".into(),
            port: 921,
            owner_pid: 0,
        };

        let dir = crate::testdirs::TempDirGuard::new("oc-acks-status");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);

        // Auto with no connected target does not ack status.
        ctx.update_settings(|s| s.open_connect.simulator = Simulator::Auto);
        assert!(!simulator_acks_status(&ctx));

        // Auto connected to GSPro acks status.
        ctx.set_simulator(Some(make_target(FoundSimulator::GsPro)));
        assert!(simulator_acks_status(&ctx));

        // Auto connected to any other simulator does not ack status.
        for sim in [
            FoundSimulator::InfiniteTees,
            FoundSimulator::MuniGolf,
            FoundSimulator::MaxBogey,
            FoundSimulator::PureplayConnect,
            FoundSimulator::PureplayOpenConnect,
        ] {
            ctx.set_simulator(Some(make_target(sim)));
            assert!(
                !simulator_acks_status(&ctx),
                "{sim:?} must not enqueue InFlight::Status"
            );
        }

        // Even with setting=GsPro, a non-GSPro connected target does not ack status.
        ctx.update_settings(|s| s.open_connect.simulator = Simulator::GsPro);
        ctx.set_simulator(Some(make_target(FoundSimulator::InfiniteTees)));
        assert!(!simulator_acks_status(&ctx));
    }
}
