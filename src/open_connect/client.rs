use super::protocol::{
    build_sgo_keepalive_message, normalize_club_code, normalize_handed,
    shot_record_from_msg, JsonObjectFramer, OpenConnectApiMessage, OpenConnectApiResponse,
    PlayerInfo, MAX_JSON_FRAME_BYTES,
};
use super::relay::OpenConnectRelay;
use crate::launch_monitor::{ArmIntent, MonitorCommand};
use crate::settings::{OpenConnectSettings, SIMULATOR_PORTS};
use crate::state::{BackendCommand, SharedContext, RELAYED_RESULT};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout, Duration};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a launched simulator may take until it accepts connections.
pub const SIMULATOR_START_PATIENCE: Duration = Duration::from_secs(60);
const SIMULATOR_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const WRITER_QUEUE_CAPACITY: usize = 64;
const TCP_KEEPALIVE_TIME: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
const DISARM_AFTER_SHOT_GUARD: Duration = Duration::from_secs(20);
const DISARM_AFTER_ARM_GUARD: Duration = Duration::from_secs(5);

struct ActiveConnection {
    generation: u64,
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

/// Aborts a child Tokio task automatically if the parent session task is aborted
/// or exits early, ensuring both TCP halves are dropped immediately.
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
    conn_gen: Arc<AtomicU64>,
    active_conn: Arc<Mutex<Option<ActiveConnection>>>,
    is_putting: Arc<AtomicBool>,
    is_device_armed: Arc<AtomicBool>,
    last_armed_or_disarmed: Arc<Mutex<Instant>>,
    last_shot_time: Arc<Mutex<Instant>>,
    relay: OpenConnectRelay,
}

struct SessionIo {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    rx: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<Vec<u8>>,
}

impl SessionShared {
    fn is_current(&self, my_gen: u64) -> bool {
        self.conn_gen.load(Ordering::SeqCst) == my_gen
    }

    /// Not after a `disconnect()`, which reports its own status.
    fn set_status_if_current(&self, my_gen: u64, status: impl Into<String>) {
        let _active_guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_current(my_gen) {
            self.ctx.set_gspro_status(status);
        }
    }

    fn clear_active_if_current(&self, my_gen: u64) {
        if let Ok(mut guard) = self.active_conn.lock() {
            if guard.as_ref().is_some_and(|a| a.generation == my_gen) {
                guard.take();
            }
        }
    }

    /// Configures TCP options and installs the live writer channel + connected
    /// flag atomically under `active_conn` iff `my_gen` is still current.
    fn install_connected_stream(
        &self,
        (stream, port): (TcpStream, u16),
        configured_port: u16,
        my_gen: u64,
    ) -> Option<SessionIo> {
        configure_tcp_stream(&stream, &self.ctx);
        let (reader, writer) = stream.into_split();
        let (tx, rx) = mpsc::channel::<Vec<u8>>(WRITER_QUEUE_CAPACITY);

        let installed = {
            let _active_guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_current(my_gen) {
                false
            } else {
                if let Ok(mut w) = self.writer_tx.lock() {
                    *w = Some(tx.clone());
                }
                self.connected.store(true, Ordering::SeqCst);
                true
            }
        };

        if !installed {
            return None;
        }

        self.ctx
            .logger
            .info("OpenConnectTCPClient: Connected to server.");
        self.ctx.set_simulator_port(Some(port));
        self.ctx.set_gspro_status("CONNECTED");
        if port != configured_port {
            self.ctx.show_snackbar(
                format!(
                    "Simulator found on port {port} instead of {configured_port}. \
                     You can change the Simulator Port in the settings."
                ),
                8,
            );
        }
        Some(SessionIo {
            reader,
            writer,
            rx,
            tx,
        })
    }

    /// Clears shared connection state iff `my_gen` is still current. Returns
    /// `true` if this session owned the active state and cleared it.
    fn teardown_if_current(&self, my_gen: u64) -> bool {
        let mut active_guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_current(my_gen) {
            return false;
        }
        self.connected.store(false, Ordering::SeqCst);
        self.is_device_armed.store(false, Ordering::SeqCst);
        self.is_putting.store(false, Ordering::SeqCst);
        self.ctx.set_simulator_port(None);
        if let Ok(mut w) = self.writer_tx.lock() {
            *w = None;
        }
        if active_guard
            .as_ref()
            .is_some_and(|a| a.generation == my_gen)
        {
            active_guard.take();
        }
        true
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

/// Where to look for the simulator.
struct Endpoint {
    ip: String,
    port: u16,
    /// Usual ports of other simulators, in case the setting is that of the
    /// wrong one. Empty if the user chose a port of their own.
    others: Vec<u16>,
}

impl Endpoint {
    fn new(settings: &OpenConnectSettings, known_ports: &[u16]) -> Self {
        let port = settings.gs_pro_port;
        let mut others = Vec::new();
        if known_ports.contains(&port) {
            others.extend(known_ports.iter().copied().filter(|p| {
                // Not our own relay.
                let relay = settings.enable_api_relay && *p == settings.api_relay_port;
                *p != port && !relay
            }));
        }
        Self {
            ip: settings.gs_pro_ip.clone(),
            port,
            others,
        }
    }

    async fn try_port(&self, port: u16) -> Result<(TcpStream, u16), String> {
        let addr = format!("{}:{port}", self.ip);
        let stream = connect_tcp_with_timeout(&addr, CONNECT_TIMEOUT).await?;
        Ok((stream, port))
    }

    /// The connections that `ports` accept, in their order.
    async fn try_ports(&self, ports: &[u16]) -> Vec<(TcpStream, u16)> {
        let attempts = ports.iter().map(|port| self.try_port(*port));
        let results = futures::future::join_all(attempts).await;
        results.into_iter().flatten().collect()
    }

    /// Try every port once, the one from the settings first.
    async fn connect(&self) -> Result<(TcpStream, u16), String> {
        match self.try_port(self.port).await {
            Ok(found) => Ok(found),
            Err(e) => {
                let found = self.try_ports(&self.others).await.into_iter().next();
                found.ok_or(e)
            }
        }
    }
}

/// Try again and again until `deadline`, counting down in the status.
async fn wait_for_simulator(
    shared: &SessionShared,
    my_gen: u64,
    endpoint: &Endpoint,
    deadline: Instant,
) -> Result<(TcpStream, u16), String> {
    let mut others = endpoint.others.clone();
    let mut first = true;
    loop {
        let started = Instant::now();
        let left = deadline.saturating_duration_since(started);
        let seconds = left.as_secs_f32().ceil();
        shared.set_status_if_current(my_gen, format!("LOOKING FOR SIMULATOR... {seconds}s"));
        let (configured, found) = tokio::join!(
            endpoint.try_port(endpoint.port),
            endpoint.try_ports(&others)
        );
        let error = match configured {
            Ok(found) => return Ok(found),
            Err(e) => e,
        };
        if first {
            // Open before the launched simulator can be ready: this is another
            // program, which must not get the shots meant for that one.
            others.retain(|port| !found.iter().any(|(_, open)| open == port));
            first = false;
        } else if let Some(found) = found.into_iter().next() {
            return Ok(found);
        }
        let next = started + SIMULATOR_RETRY_INTERVAL;
        if next.max(Instant::now()) >= deadline {
            // Nothing new came up, so it may have been running all along.
            let found = endpoint
                .try_ports(&endpoint.others)
                .await
                .into_iter()
                .next();
            return found
                .ok_or_else(|| format!("the simulator did not get ready in time ({error})"));
        }
        tokio::time::sleep_until(next.into()).await;
    }
}

async fn run_connected_session(
    shared: SessionShared,
    my_gen: u64,
    io: SessionIo,
    cancel_tx: watch::Sender<bool>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let SessionIo {
        mut reader,
        mut writer,
        mut rx,
        tx,
    } = io;

    // Writer task: drains bounded channel; signals cancel_tx on write failure so
    // the reader tears down immediately without waiting for TCP read timeout.
    let ctx_w = shared.ctx.clone();
    let conn_gen_w = shared.conn_gen.clone();
    let mut cancel_rx_w = cancel_tx.subscribe();
    let cancel_tx_w = cancel_tx.clone();
    let writer_handle = tokio::spawn(async move {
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
                    if let Err(e) = writer.write_all(&bytes).await {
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
    let writer_guard = AbortOnDrop(writer_handle.abort_handle());

    // SGO spoof keepalive loop
    let ctx_spoof = shared.ctx.clone();
    let tx_spoof = tx;
    let connected_spoof = shared.connected.clone();
    let conn_gen_spoof = shared.conn_gen.clone();
    let mut cancel_rx_spoof = cancel_tx.subscribe();
    let spoof_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                res = cancel_rx_spoof.changed() => {
                    if res.is_err() || *cancel_rx_spoof.borrow() {
                        break;
                    }
                    continue;
                }
                _ = sleep(Duration::from_secs(2)) => {}
            }
            if conn_gen_spoof.load(Ordering::SeqCst) != my_gen
                || !connected_spoof.load(Ordering::SeqCst)
            {
                break;
            }
            let settings = ctx_spoof.get_settings();
            if !settings.open_connect.pretend_sgo {
                continue;
            }
            let keepalive = build_sgo_keepalive_message();
            let sent = match tx_spoof.try_send(keepalive.as_bytes().to_vec()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    ctx_spoof.logger.warn(
                        "OpenConnectTCPClient: Write queue full; dropping SGO keepalive.",
                    );
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => break,
            };
            if sent {
                ctx_spoof
                    .logger
                    .trace("OpenConnectTCPClient: SGO keepalive sent.");
                ctx_spoof.logger.trace(keepalive);
            } else {
                ctx_spoof
                    .logger
                    .trace("OpenConnectTCPClient: Failed to send SGO spoof message.");
            }
        }
    });
    let spoof_guard = AbortOnDrop(spoof_handle.abort_handle());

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
                    shared
                        .ctx
                        .logger
                        .error(format!("OpenConnectTCPClient: Socket error: {e}"));
                }
                break;
            }
        }
    }

    let _ = cancel_tx.send(true);
    drop(spoof_guard);
    drop(writer_guard);
    drop(reader);

    if shared.teardown_if_current(my_gen) {
        shared
            .ctx
            .logger
            .info("OpenConnectTCPClient: Disconnected from server.");
        shared.ctx.set_gspro_status("DISCONNECTED");
    }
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
    last_shot_time: Arc<Mutex<Instant>>,
    current_ip: String,
    current_port: u16,
    /// Until when the latest connection attempt keeps trying; `None` if once.
    wait_until: Option<Instant>,
    /// Tried if the port from the settings is one of these but does not answer.
    known_ports: Vec<u16>,
    relay: OpenConnectRelay,
    /// `(enabled, port)` last handed to the relay. Unrelated settings changes
    /// must not retry (and report) a bind that already failed.
    relay_applied: Option<(bool, u16)>,
    /// Number of the last shot the simulator got, and the connection generation
    /// it went out on.
    last_sent_shot: Option<(i32, u64)>,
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
            last_shot_time: Arc::new(Mutex::new(now)),
            current_ip: settings.open_connect.gs_pro_ip,
            current_port: settings.open_connect.gs_pro_port,
            wait_until: None,
            known_ports: SIMULATOR_PORTS.to_vec(),
            relay,
            relay_applied: None,
            last_sent_shot: None,
        }
    }

    fn session_shared(&self) -> SessionShared {
        SessionShared {
            ctx: self.ctx.clone(),
            writer_tx: self.writer_tx.clone(),
            connected: self.connected.clone(),
            conn_gen: self.conn_gen.clone(),
            active_conn: self.active_conn.clone(),
            is_putting: self.is_putting.clone(),
            is_device_armed: self.is_device_armed.clone(),
            last_armed_or_disarmed: self.last_armed_or_disarmed.clone(),
            last_shot_time: self.last_shot_time.clone(),
            relay: self.relay.clone(),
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
                generation: my_gen,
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

    /// Try to connect once.
    pub fn connect(&mut self) {
        if !self.connecting.load(Ordering::SeqCst) {
            self.start_connecting(None, false);
        }
    }

    /// The startup one-shot attempt: never blocks the caller, and a failure
    /// only reports `NOT CONNECTED` (the simulator may simply not be running
    /// yet), not the error state a manual connect shows.
    pub fn connect_at_startup(&mut self) {
        if !self.connecting.load(Ordering::SeqCst) {
            self.start_connecting(None, true);
        }
    }

    /// Keep trying until the simulator, which was just launched, accepts the
    /// connection. Replaces an attempt that is already running.
    pub fn connect_when_ready(&mut self, patience: Duration) {
        self.start_connecting(Some(Instant::now() + patience), false);
    }

    fn start_connecting(&mut self, wait_until: Option<Instant>, startup: bool) {
        let my_gen = {
            // A running attempt must not succeed between the check and the new
            // generation.
            let _active_guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_connected() {
                return;
            }
            self.connecting.store(true, Ordering::SeqCst);
            self.conn_gen.fetch_add(1, Ordering::SeqCst) + 1
        };
        self.wait_until = wait_until;

        let settings = self.ctx.get_settings();
        self.current_ip = settings.open_connect.gs_pro_ip.clone();
        self.current_port = settings.open_connect.gs_pro_port;
        let addr = format!("{}:{}", self.current_ip, self.current_port);
        let endpoint = Endpoint::new(&settings.open_connect, &self.known_ports);

        let guard = ConnectingGuard::new(self.connecting.clone(), self.conn_gen.clone(), my_gen);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let shared = self.session_shared();

        if wait_until.is_some() {
            shared.ctx.logger.info(format!(
                "Waiting for the simulator to open its OpenConnect API at {addr}."
            ));
        } else {
            shared.ctx.logger.info("Connecting to OpenConnect API.");
        }

        let cancel_tx_for_task = cancel_tx.clone();
        let join = tokio::spawn(async move {
            let attempt = async {
                match wait_until {
                    Some(deadline) => {
                        wait_for_simulator(&shared, my_gen, &endpoint, deadline).await
                    }
                    None => endpoint.connect().await,
                }
            };
            let result = tokio::select! {
                biased;
                _ = cancel_rx.changed() => return,
                res = attempt => res,
            };
            drop(guard);
            let stream = match result {
                Ok(stream) => stream,
                Err(e) => {
                    if startup {
                        shared.ctx.logger.info(format!(
                            "OpenConnectTCPClient: GSPro was not reachable at startup ({e}); \
                             use Connect once it is running, or enable auto-start."
                        ));
                    } else {
                        shared.ctx.logger.error(format!(
                            "OpenConnectTCPClient: Failed to connect to {addr}: {e}"
                        ));
                    }
                    let status = if wait_until.is_some() {
                        "NOT CONNECTED, SIMULATOR NOT FOUND"
                    } else if startup {
                        "NOT CONNECTED"
                    } else {
                        "CONNECTION FAILED, IS THE SIMULATOR RUNNING?"
                    };
                    shared.set_status_if_current(my_gen, status);
                    shared.clear_active_if_current(my_gen);
                    return;
                }
            };

            if !shared.is_current(my_gen) || *cancel_rx.borrow() {
                return;
            }

            let Some(io) = shared.install_connected_stream(stream, endpoint.port, my_gen) else {
                return;
            };

            run_connected_session(shared, my_gen, io, cancel_tx_for_task, cancel_rx).await;
        });

        self.store_active_connection(my_gen, cancel_tx, join.abort_handle());
    }

    pub fn disconnect(&self) {
        let prev = {
            let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            self.conn_gen.fetch_add(1, Ordering::SeqCst);
            self.connected.store(false, Ordering::SeqCst);
            self.connecting.store(false, Ordering::SeqCst);
            self.is_device_armed.store(false, Ordering::SeqCst);
            self.is_putting.store(false, Ordering::SeqCst);
            self.ctx.set_simulator_port(None);
            if let Ok(mut w) = self.writer_tx.lock() {
                *w = None;
            }
            guard.take()
        };
        if let Some(active) = prev {
            let _ = active.cancel_tx.send(true);
            active.task_handle.abort();
        }
        self.ctx.logger.info("Disconnected from server.");
        self.ctx.set_gspro_status("DISCONNECTED");
    }

    /// Another launch monitor took over: pass on the ARM the simulator already
    /// asked for. The simulator's next message may arm it again, in case the
    /// new one is not connected yet and cannot remember this.
    pub fn rearm_monitor(&self) {
        if self.is_device_armed.swap(false, Ordering::SeqCst) {
            self.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        }
    }

    pub fn on_settings_updated(&mut self) {
        self.sync_relay();
        let settings = self.ctx.get_settings();
        if self.current_ip != settings.open_connect.gs_pro_ip
            || self.current_port != settings.open_connect.gs_pro_port
        {
            let was_connected = self.is_connected() || self.connecting.load(Ordering::SeqCst);
            self.ctx.logger.warn(format!(
                "GSPro settings updated from {}:{} to {}:{}. Recreating client.",
                self.current_ip,
                self.current_port,
                settings.open_connect.gs_pro_ip,
                settings.open_connect.gs_pro_port
            ));
            self.disconnect();
            self.current_ip = settings.open_connect.gs_pro_ip;
            self.current_port = settings.open_connect.gs_pro_port;
            if was_connected {
                self.ctx
                    .logger
                    .warn("Reconnecting to OpenConnect API using updated settings.");
                // Still waiting for the simulator: go on at the new address.
                let waiting = self.wait_until.filter(|until| *until > Instant::now());
                self.start_connecting(waiting, false);
            }
        }
    }

    pub async fn auto_connect(&mut self) {
        if self.is_connected() {
            return;
        }

        if self
            .connecting
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
            while self.connecting.load(Ordering::SeqCst)
                && !self.is_connected()
                && tokio::time::Instant::now() < deadline
            {
                sleep(Duration::from_millis(25)).await;
            }
            return;
        }

        let settings = self.ctx.get_settings();
        self.current_ip = settings.open_connect.gs_pro_ip.clone();
        self.current_port = settings.open_connect.gs_pro_port;
        let endpoint = Endpoint::new(&settings.open_connect, &self.known_ports);

        let my_gen = self.conn_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let guard = ConnectingGuard::new(self.connecting.clone(), self.conn_gen.clone(), my_gen);

        let stream = match endpoint.connect().await {
            Ok(s) => {
                drop(guard);
                s
            }
            Err(e) => {
                drop(guard);
                if self.conn_gen.load(Ordering::SeqCst) == my_gen {
                    self.ctx.logger.error(format!(
                        "No listener detected on OpenAPI port {} within timeout ({e}).",
                        self.current_port
                    ));
                    self.ctx.set_gspro_status("NOT CONNECTED");
                }
                return;
            }
        };

        let shared = self.session_shared();
        let Some(io) = shared.install_connected_stream(stream, endpoint.port, my_gen) else {
            return;
        };

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let cancel_tx_for_task = cancel_tx.clone();
        let join = tokio::spawn(async move {
            run_connected_session(shared, my_gen, io, cancel_tx_for_task, cancel_rx).await;
        });
        self.store_active_connection(my_gen, cancel_tx, join.abort_handle());
    }

    pub fn send_raw_json(&self, json: &str) -> bool {
        let tx_opt = self.writer_tx.lock().ok().and_then(|g| g.clone());
        let Some(tx) = tx_opt else {
            return false;
        };
        match tx.try_send(json.as_bytes().to_vec()) {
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

    /// Second part of a shot whose ball data went out on its own: pass it on to
    /// the simulator and add it to the stored shot.
    async fn send_club_data(&self, msg: OpenConnectApiMessage) {
        let number = msg.shot_number;
        let payload = match msg.to_json() {
            Ok(payload) => payload,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "OpenConnectTCPClient: Failed to serialize club data of shot #{number}: {e}"
                ));
                return;
            }
        };
        // Useless to a simulator that does not have the ball, and one that gets
        // SGO packets would take it for another shot.
        let this_connection = self.conn_gen.load(Ordering::SeqCst);
        if self.last_sent_shot != Some((number, this_connection))
            || self.ctx.get_settings().open_connect.pretend_sgo
        {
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
            let _ =
                tokio::task::spawn_blocking(move || ctx.attach_club_data(number, &club)).await;
        }
    }

    pub async fn send_shot_data(&mut self, msg: OpenConnectApiMessage) {
        if msg.is_club_only() {
            return self.send_club_data(msg).await;
        }
        let ball_speed = msg.ball_data.as_ref().map(|b| b.speed).unwrap_or(0.0);
        if !ball_speed.is_finite() || ball_speed <= 0.0 {
            self.ctx.logger.warn(format!(
                "OpenConnectTCPClient: Ignoring invalid/non-positive ball speed ({ball_speed}); marking LM misread."
            ));
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, "Fail"));
            if self.is_connected() {
                self.ctx.set_gspro_status("CONNECTED, SHOT NOT READ, HIT AGAIN");
            }
            return;
        }

        let settings = self.ctx.get_settings();
        let pretend_sgo = settings.open_connect.pretend_sgo;
        let payload = match msg.build_payload(pretend_sgo) {
            Ok(p) => p,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "OpenConnectTCPClient: Failed to serialize shot payload: {e}"
                ));
                self.ctx
                    .record_shot(shot_record_from_msg(&msg, &self.ctx, "Fail"));
                return;
            }
        };
        self.ctx
            .logger
            .debug(format!("Sending shot payload: {payload}"));

        if self.send_raw_json(&payload) {
            self.ctx.logger.info("message successfully sent!");
            self.remember_sent(&msg);
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, "Success"));
            self.ctx.set_gspro_status("CONNECTED, SHOT SENT!");
            return;
        }

        self.ctx
            .logger
            .warn("Error sending message: Going to attempt a connection with GSPro");
        self.auto_connect().await;

        if self.send_raw_json(&payload) {
            self.ctx.logger.info("Second attempt worked!");
            self.remember_sent(&msg);
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, "Success"));
            self.ctx.set_gspro_status("CONNECTED, SHOT SENT!");
        } else {
            self.ctx.logger.error("Second attempt failed...");
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, "Fail"));
            self.ctx
                .set_gspro_status("DISCONNECTED, FAILED TO SEND SHOT");
        }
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
        if let Ok(msg) = serde_json::from_str::<OpenConnectApiMessage>(&json) {
            self.ctx
                .record_shot(shot_record_from_msg(&msg, &self.ctx, RELAYED_RESULT));
        }
        self.send_raw_json(&json);
    }
}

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

    ctx.logger.debug(format!(
        "OpenConnectTCPClient: Received code {}: {raw}",
        response.code
    ));
    relay.broadcast(raw);

    let now = Instant::now();
    let auto_disarm_enabled = ctx.get_settings().launch_monitor.auto_disarm;

    match response.code {
        200 => {
            if let Ok(mut guard) = last_shot.lock() {
                *guard = now;
            }
            // GAP-04: GSPro acknowledged the shot; clear the stale armed flag
            // so a subsequent Code 201 (next hole/player info) can re-arm cleanly.
            is_device_armed.store(false, Ordering::SeqCst);
        }
        201 if response.player.as_ref().and_then(|p| p.distance_to_target) != Some(0.0) => {
            process_player_info(response.player.as_ref(), ctx, is_putting);
            if ctx.remote_arm_held() {
                // Leave `is_device_armed` clear: the next 201 after the hold
                // ends must be able to arm.
                ctx.logger.info(
                    "OpenConnectTCPClient: Automatic ARM held until the launch monitor is ready for it",
                );
            } else if !is_device_armed.swap(true, Ordering::SeqCst) {
                if let Ok(mut guard) = last_armed.lock() {
                    *guard = now;
                }
                ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
            }
        }
        203 if auto_disarm_enabled => {
            let since_shot = last_shot
                .lock()
                .map(|g| now.saturating_duration_since(*g))
                .unwrap_or(Duration::ZERO);
            if since_shot >= DISARM_AFTER_SHOT_GUARD
                && is_device_armed.swap(false, Ordering::SeqCst)
            {
                ctx.logger
                    .info("OpenConnectTCPClient: Sending disarm message");
                let prev = last_armed
                    .lock()
                    .map(|mut g| std::mem::replace(&mut *g, now))
                    .unwrap_or(now);
                if now.saturating_duration_since(prev) > DISARM_AFTER_ARM_GUARD {
                    ctx.send(MonitorCommand::Disarm);
                } else {
                    ctx.send(BackendCommand::MonitorDelayed(MonitorCommand::Disarm));
                }
            }
        }
        _ => {}
    }
}

fn process_player_info(
    player: Option<&PlayerInfo>,
    ctx: &SharedContext,
    is_putting: &Arc<AtomicBool>,
) {
    let Some(player) = player else {
        ctx.logger
            .warn("OpenConnectTCPClient: Invalid response or no player information");
        ctx.set_gspro_club("");
        ctx.set_gspro_handed("");
        return;
    };

    let handed_norm = if let Some(handed) = &player.handed {
        let h = normalize_handed(handed);
        ctx.set_gspro_handed(&h);
        h
    } else {
        ctx.set_gspro_handed("");
        String::new()
    };

    let club_norm = if let Some(club_raw) = &player.club {
        let club = normalize_club_code(club_raw);
        ctx.logger
            .debug(format!("OpenConnectTCPClient: Response: {club}"));
        ctx.set_gspro_club(&club);
        if club == "PT" {
            ctx.logger
                .debug("OpenConnectTCPClient: Club selection is a putter");
            if !is_putting.swap(true, Ordering::SeqCst) {
                ctx.send(BackendCommand::StartPutting);
            }
        } else {
            ctx.logger.debug(format!(
                "OpenConnectTCPClient: Club selection is NOT a putter, it is {club}"
            ));
            if is_putting.swap(false, Ordering::SeqCst) {
                ctx.send(BackendCommand::StopPutting);
                if ctx.read_ui(|ui| ui.putting_wanted) {
                    ctx.set_putting_status("CONNECTED, PUTTER NOT SELECTED");
                }
            }
        }
        club
    } else {
        ctx.logger
            .debug("OpenConnectTCPClient: No club information available");
        ctx.set_gspro_club("");
        String::new()
    };

    if !club_norm.is_empty() || !handed_norm.is_empty() {
        ctx.send(MonitorCommand::SyncPlayer {
            club: club_norm,
            handed: handed_norm,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::{BallData, ClubData};
    use super::*;
    use tokio::net::{TcpListener, TcpSocket};

    fn test_ctx() -> (SharedContext, mpsc::UnboundedReceiver<BackendCommand>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-oc-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let ctx = SharedContext::new_in_dir(dir, cmd_tx);
        (ctx, cmd_rx)
    }

    fn set_test_endpoint(ctx: &SharedContext, ip: &str, port: u16) {
        let mut guard = ctx.ui.lock().unwrap();
        let mut next = (*guard.settings).clone();
        next.open_connect.gs_pro_ip = ip.to_string();
        next.open_connect.gs_pro_port = port;
        guard.settings = Arc::new(next);
    }

    /// GAP-04: GSPro acknowledging a shot (Code 200) must clear the stale
    /// `is_device_armed` flag so a subsequent Code 201 can re-arm cleanly.
    #[test]
    fn code_200_clears_is_device_armed() {
        let (ctx, _cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(true));
        let last_armed = Arc::new(Mutex::new(Instant::now()));
        let last_shot = Arc::new(Mutex::new(Instant::now()));

        handle_incoming_gspro_message(
            r#"{"Code": 200, "Message": "GSPro received shot"}"#,
            &ctx,
            &relay,
            &is_putting,
            &is_device_armed,
            &last_armed,
            &last_shot,
        );

        assert!(
            !is_device_armed.load(Ordering::SeqCst),
            "Code 200 must clear is_device_armed"
        );
    }

    /// `201` arms automatically, but never while the launch monitor holds it off,
    /// and works again as soon as the hold is over.
    #[test]
    fn code_201_respects_the_remote_arm_hold() {
        let (ctx, mut cmd_rx) = test_ctx();
        let relay = OpenConnectRelay::new(ctx.clone());
        let is_putting = Arc::new(AtomicBool::new(false));
        let is_device_armed = Arc::new(AtomicBool::new(false));
        let stamp = Arc::new(Mutex::new(Instant::now()));
        let mut auto_arms = || {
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

        ctx.update_ui(|ui| ui.remote_arm_held = true);
        assert_eq!(auto_arms(), 0);
        assert!(ctx.remote_arm_held());
        ctx.release_remote_arm();
        assert_eq!(auto_arms(), 1);
        assert_eq!(auto_arms(), 0, "already armed");
    }

    /// Toggling the relay setting alone starts and stops the listener.
    #[tokio::test]
    async fn relay_follows_the_setting_live() {
        use crate::state::RelayStatus;
        let (ctx, _cmd_rx) = test_ctx();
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
        assert_eq!(ctx.snapshot().relay_status, RelayStatus::Listening(0));

        ctx.update_settings(|s| s.open_connect.enable_api_relay = false);
        mgr.on_settings_updated();
        assert!(!mgr.relay.is_running());
        assert_eq!(ctx.snapshot().relay_status, RelayStatus::Stopped);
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

    /// A port that refuses connections until the socket listens. Holding on to
    /// the socket keeps other tests from getting the same port.
    fn closed_port() -> (TcpSocket, u16) {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = socket.local_addr().unwrap().port();
        (socket, port)
    }

    #[tokio::test]
    async fn waits_for_a_launched_simulator() {
        let (socket, port) = closed_port();
        let (ctx, _cmd_rx) = test_ctx();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        let mut mgr = OpenConnectManager::new(ctx.clone());

        mgr.connect_when_ready(Duration::from_secs(30));
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR... 30s").await;
        // Windows needs 2 s to find a port closed, so it skips a second.
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR... 2").await;
        mgr.connect(); // the button does not cut the wait short
        let _sim = socket.listen(8).unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        assert!(mgr.is_connected());

        // Launching it again leaves the connection alone.
        mgr.connect_when_ready(Duration::from_secs(30));
        assert!(mgr.is_connected());
        assert_eq!(ctx.snapshot().gspro_status, "CONNECTED");
        mgr.disconnect();
    }

    #[tokio::test]
    async fn waiting_for_the_simulator_ends() {
        let (ctx, _cmd_rx) = test_ctx();
        let (_closed, port) = closed_port();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        let mut mgr = OpenConnectManager::new(ctx.clone());

        mgr.connect_when_ready(Duration::from_millis(1500));
        wait_for_status(&ctx, "LOOKING").await;
        wait_for_status(&ctx, "NOT CONNECTED, SIMULATOR NOT FOUND").await;
        // The button works again.
        mgr.connect();
        wait_for_status(&ctx, "CONNECTION FAILED, IS THE SIMULATOR RUNNING?").await;

        mgr.connect_when_ready(Duration::from_secs(30));
        wait_for_status(&ctx, "LOOKING").await;
        mgr.disconnect();
        sleep(Duration::from_millis(1300)).await;
        assert_eq!(ctx.snapshot().gspro_status, "DISCONNECTED");
        assert!(!mgr.connecting.load(Ordering::SeqCst));
    }

    /// The startup one-shot never blocks and does not leave the app looking
    /// broken when GSPro is not running yet: a clean `NOT CONNECTED`.
    #[tokio::test]
    async fn startup_connect_is_non_blocking_and_clean_without_gspro() {
        let (ctx, _cmd_rx) = test_ctx();
        let (_closed, port) = closed_port();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        let mut mgr = OpenConnectManager::new(ctx.clone());

        let started = Instant::now();
        mgr.connect_at_startup();
        // The call itself returned without waiting for the connect attempt.
        assert!(started.elapsed() < Duration::from_millis(500));

        // The attempt ends on its own (each port has a 2 s timeout).
        let deadline = Instant::now() + Duration::from_secs(15);
        while mgr.connecting.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "the startup attempt must finish"
            );
            sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(ctx.snapshot().gspro_status, "NOT CONNECTED");
        assert!(!mgr.is_connected());
        // The Connect button works again and reports the error state.
        mgr.connect();
        wait_for_status(&ctx, "CONNECTION FAILED, IS THE SIMULATOR RUNNING?").await;
    }

    #[tokio::test]
    async fn finds_a_simulator_on_another_usual_port() {
        let (ctx, _cmd_rx) = test_ctx();
        let ((_closed, wrong), (socket, right)) = (closed_port(), closed_port());
        set_test_endpoint(&ctx, "127.0.0.1", wrong);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        let sim = socket.listen(8).unwrap();

        // Not if the user chose a port of their own.
        mgr.known_ports = vec![right];
        mgr.connect();
        wait_for_status(&ctx, "CONNECTION FAILED, IS THE SIMULATOR RUNNING?").await;

        mgr.known_ports = vec![wrong, right];
        mgr.connect();
        wait_for_status(&ctx, "CONNECTED").await;
        for _ in 0..100 {
            if ctx.snapshot().snackbar.is_some() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let (message, ..) = ctx.snapshot().snackbar.expect("tells the user");
        assert!(message.contains(&format!("port {right} instead of {wrong}")));
        mgr.disconnect();

        // Also when sending a shot finds the connection gone.
        mgr.auto_connect().await;
        assert!(mgr.is_connected());
        mgr.disconnect();
        drop(sim);
    }

    #[tokio::test]
    async fn a_launched_simulator_is_not_confused_with_one_already_running() {
        let (ctx, _cmd_rx) = test_ctx();
        let ((_closed, wrong), (socket, launched)) = (closed_port(), closed_port());
        let running = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let running_port = running.local_addr().unwrap().port();
        set_test_endpoint(&ctx, "127.0.0.1", wrong);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.known_ports = vec![wrong, running_port, launched];

        mgr.connect_when_ready(Duration::from_secs(30));
        wait_for_status(&ctx, "LOOKING FOR SIMULATOR... 2").await;
        let sim = socket.listen(8).unwrap();
        let _link = timeout(Duration::from_secs(20), sim.accept())
            .await
            .expect("the launched one")
            .unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
        drop(sim);

        // With nothing new, the one already running is it.
        mgr.connect_when_ready(Duration::from_millis(1500));
        wait_for_status(&ctx, "LOOKING").await;
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
    }

    #[test]
    fn looks_only_where_a_simulator_may_be() {
        let mut settings = OpenConnectSettings::default();
        let others = |settings: &_| Endpoint::new(settings, &SIMULATOR_PORTS).others;
        assert_eq!(others(&settings), [999, 9210]);
        settings.enable_api_relay = true;
        settings.api_relay_port = 999;
        assert_eq!(others(&settings), [9210], "not our own relay");
        settings.gs_pro_port = 5000;
        assert!(others(&settings).is_empty());
    }

    #[tokio::test]
    async fn keeps_waiting_at_a_corrected_address() {
        let (ctx, _cmd_rx) = test_ctx();
        let (_closed, port) = closed_port();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.connect_when_ready(Duration::from_secs(30));

        let (socket, port) = closed_port();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        mgr.on_settings_updated();
        wait_for_status(&ctx, "LOOKING").await;
        sleep(Duration::from_millis(200)).await;
        let _sim = socket.listen(8).unwrap();
        wait_for_status(&ctx, "CONNECTED").await;
        mgr.disconnect();
    }

    #[tokio::test]
    async fn disconnect_closes_tcp_socket_immediately_and_blocks_stale_clobber() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let (ctx, _cmd_rx) = test_ctx();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        let mut mgr = OpenConnectManager::new(ctx.clone());

        mgr.auto_connect().await;
        assert!(mgr.is_connected());
        let (mut peer, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .unwrap()
            .unwrap();

        mgr.disconnect();
        assert!(!mgr.is_connected());

        // Peer must promptly observe EOF because disconnect() closed the socket.
        let mut buf = [0u8; 16];
        let n = timeout(Duration::from_secs(1), peer.read(&mut buf))
            .await
            .expect("peer should see EOF promptly after disconnect()")
            .unwrap();
        assert_eq!(n, 0);

        // Immediately reconnect and verify the old dying task cannot clobber it.
        mgr.auto_connect().await;
        assert!(mgr.is_connected());
        let (_peer2, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .unwrap()
            .unwrap();
        sleep(Duration::from_millis(50)).await;
        assert!(mgr.is_connected());
        assert_eq!(ctx.snapshot().gspro_status, "CONNECTED");
        mgr.disconnect();
    }

    /// Both packets reach the simulator under one number, and the shot list ends
    /// up with one complete shot.
    #[tokio::test]
    async fn a_split_shot_is_sent_in_two_packets_and_stored_as_one() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ctx, _cmd_rx) = test_ctx();
        set_test_endpoint(&ctx, "127.0.0.1", port);
        let mut mgr = OpenConnectManager::new(ctx.clone());
        mgr.auto_connect().await;
        assert_eq!(ctx.snapshot().simulator_port, Some(port));
        let (mut peer, _) = listener.accept().await.unwrap();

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
            let club = ClubData {
                angle_of_attack: aoa,
                ..ClubData::from_speed(speed)
            };
            OpenConnectApiMessage::new_shot(number, false, ball.clone(), Some(club), true)
        };
        mgr.send_shot_data(shot(1, 80.0, None).ball_only()).await;
        assert_eq!(ctx.snapshot().shots[0].club_speed, 80.0, "known already");
        mgr.send_shot_data(shot(1, 100.0, Some(-4.5)).club_only()).await;

        let mut framer = JsonObjectFramer::new();
        let mut packets = Vec::new();
        let mut buf = [0u8; 4096];
        while packets.len() < 2 {
            let n = timeout(Duration::from_secs(5), peer.read(&mut buf)).await;
            packets.extend(framer.push(&buf[..n.unwrap().unwrap()]));
        }
        let packets: Vec<serde_json::Value> = packets
            .iter()
            .map(|p| serde_json::from_str(p).unwrap())
            .collect();
        for packet in &packets {
            assert_eq!(packet["ShotNumber"], 1);
        }
        assert!(packets[0]["ClubData"].is_null());
        assert_eq!(packets[0]["ShotDataOptions"]["ContainsClubData"], false);
        assert_eq!(packets[1]["ClubData"]["AngleOfAttack"], -4.5);
        assert_eq!(packets[1]["ShotDataOptions"]["ContainsBallData"], false);

        let state = ctx.snapshot();
        assert_eq!((state.shots.len(), state.shot_store.len()), (1, 1));
        let stored = &state.shot_store[0].shot;
        assert_eq!((stored.club_speed, stored.smash_factor), (100.0, 1.2));
        assert_eq!(stored.attack_angle, Some(-4.5));

        // The ball data never got there: only stored.
        mgr.disconnect();
        assert_eq!(ctx.snapshot().simulator_port, None);
        mgr.auto_connect().await;
        mgr.send_shot_data(shot(1, 90.0, None).club_only()).await;
        assert_eq!(ctx.snapshot().shots[0].club_speed, 90.0);
        let (mut peer, _) = listener.accept().await.unwrap();
        let nothing = timeout(Duration::from_millis(200), peer.read(&mut buf)).await;
        assert!(nothing.is_err(), "{nothing:?}");
        mgr.disconnect();
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    #[tokio::test]
    async fn send_shot_rejects_invalid_ball_speed_without_connected_misread_when_disconnected() {
        let (ctx, _cmd_rx) = test_ctx();
        let mut mgr = OpenConnectManager::new(ctx.clone());
        ctx.set_gspro_status("NOT CONNECTED");

        for bad_speed in [0.0, -3.5, f64::NAN, f64::INFINITY] {
            let msg = OpenConnectApiMessage::new_shot(
                1,
                false,
                BallData {
                    speed: bad_speed,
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
            mgr.send_shot_data(msg).await;
            assert_eq!(ctx.snapshot().gspro_status, "NOT CONNECTED");
        }
    }
}
