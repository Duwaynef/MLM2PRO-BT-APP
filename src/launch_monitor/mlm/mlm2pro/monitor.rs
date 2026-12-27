//! The MLM2PRO driver: wraps the 3rd-party BLE and Native Wi-Fi managers
//! behind [`LaunchMonitor`]. USB mode reuses the Native Wi-Fi manager's
//! data plane (see `native_ble/usb_link.rs`); an MLM2PRO on the V3 firmware
//! runs on the embedded V3 engine in every mode, USB included.

use crate::backend::{
    disconnect_bounded, SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT, SHUTDOWN_DISCONNECT_TIMEOUT,
};
use crate::launch_monitor::mlm::v3::V3Takeover;
use crate::launch_monitor::mlm::v3::{V3Identity, V3Monitor};
use crate::launch_monitor::mlm2pro::alignment::{CAMERA_GS, CAMERA_RS};
use crate::launch_monitor::mlm2pro::bluetooth::BluetoothManager;
use crate::launch_monitor::mlm2pro::file_transfer::ZmqClipSource;
use crate::launch_monitor::mlm2pro::native_ble::NativeWifiManager;
use crate::launch_monitor::mlm2pro::settings::BallType;
use crate::launch_monitor::mlm2pro::ui::Mlm2ProPanel;
use crate::launch_monitor::mlm2pro::{
    fw4_ball_wait, ConnectionMode, Mlm2ProContext, Mlm2ProView, WifiMode, LM_STATUS_CONNECTED,
};
use crate::launch_monitor::{
    ArmIntent, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities, MonitorCommand,
    MonitorDescriptor, MonitorError, MonitorEvent, MonitorExtension, MonitorFuture,
    MonitorLinkState, MonitorServices, MonitorStatus, TransportKind, WifiJoinInput,
};
use crate::state::{BackendCommand, SharedContext, SimulatorPhase, UiState};
use crate::video::{CameraSpec, LiveStreamInfo, LiveVideoSource, ShotClipSource};
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::Mutex as AsyncMutex;

pub const DESCRIPTOR: MonitorDescriptor = MonitorDescriptor {
    kind: LaunchMonitorKind::Mlm2Pro,
    vendor: "Rapsodo",
    display_name: "Rapsodo MLM2PRO",
    short_name: "MLM2PRO",
    capabilities: |settings| mode_capabilities(settings.monitors.mlm2pro.connection_mode),
    create: |services| Arc::new(Mlm2ProMonitor::new(services)),
    ui_panel: || Box::new(Mlm2ProPanel::default()),
};

static THIRD_PARTY_BLE_CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Ble],
    // The BLE provisioning link works whichever mode is selected.
    wifi_provisioning: true,
    live_video: false,
    shot_video_download: false,
    shot_video_angles: 0,
    alignment: false,
    player_sync: false,
    remote_arm: true,
    ball_status: false,
};

static NATIVE_WIFI_CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Ble, TransportKind::Wifi],
    wifi_provisioning: true,
    live_video: true,
    shot_video_download: true,
    shot_video_angles: 2,
    alignment: true,
    player_sync: true,
    remote_arm: true,
    ball_status: true,
};

static USB_CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Usb],
    // No Bluetooth link in USB mode: there is nothing to provision Wi-Fi over.
    wifi_provisioning: false,
    live_video: true,
    shot_video_download: true,
    shot_video_angles: 2,
    alignment: true,
    player_sync: true,
    remote_arm: true,
    ball_status: true,
};

fn mode_capabilities(mode: ConnectionMode) -> &'static MonitorCapabilities {
    match mode {
        ConnectionMode::ThirdPartyBle => &THIRD_PARTY_BLE_CAPS,
        ConnectionMode::NativeWifi => &NATIVE_WIFI_CAPS,
        ConnectionMode::Usb => &USB_CAPS,
    }
}

static CAMERAS: [CameraSpec; 2] = [
    CameraSpec {
        id: CAMERA_RS,
        label: "Shot Vision",
    },
    CameraSpec {
        id: CAMERA_GS,
        label: "Impact Vision",
    },
];

/// Commands for [`MonitorExtension`] that only the MLM2PRO understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mlm2ProCommand {
    /// Fetch a 3rd-party user code from the vendor API.
    TestWebApi,
    /// Scan for Wi-Fi networks although none is configured yet. Opens the
    /// Bluetooth link for it, which the next `Connect` continues on.
    ScanWifiForSetup,
    /// The ball position video: start or stop the impact camera while the
    /// unit stays armed. Only the V3 engine (FW 6) takes it.
    BallViewCamera { start: bool },
}

impl From<Mlm2ProCommand> for MonitorCommand {
    fn from(command: Mlm2ProCommand) -> Self {
        Self::Extension(MonitorExtension::new(command))
    }
}

#[derive(Clone)]
pub struct Mlm2ProMonitor {
    ctx: SharedContext,
    /// `ctx` as the managers see it, see [`divert_shots`].
    #[cfg(test)]
    manager_ctx: SharedContext,
    bluetooth: BluetoothManager,
    native_wifi: NativeWifiManager,
    /// The mode commands go to. Follows the settings only in
    /// `settings_changed`, after the previous mode was disconnected.
    mode: Arc<Mutex<ConnectionMode>>,
    /// The Wi-Fi mode being driven. Switching it (Home Wi-Fi <-> Direct
    /// Connect) tears the session down like a transport switch does.
    wifi_mode: Arc<Mutex<WifiMode>>,
    /// Held while a manager disconnects, so that a mode switch waits for a
    /// teardown that is already running.
    teardown: Arc<AsyncMutex<()>>,
    /// The user's last word was Disconnect, not Connect. Survives a switch of
    /// the mode, which disconnects as well.
    user_disconnected: Arc<AtomicBool>,
    /// What the unit was told last, so that a settings change unrelated to
    /// the ball or the hand puts nothing on the wire.
    sync_gate: Arc<Mutex<SessionSyncGate>>,
    /// The V3 engine for an MLM2PRO on the V3 firmware (FW 6.0.9+, see
    /// [`mlm::v3`](crate::launch_monitor::mlm::v3)): the shared V3
    /// transports with the MLM2PRO's settings. In standby until a V2 manager
    /// finds such a unit.
    v3: V3Monitor,
    /// Raised by a V2 manager that found an MLM2PRO on the V3 firmware.
    v3_takeover: Arc<V3Takeover>,
    /// The V3 engine drives the unit (for the rest of this run, or until the
    /// mode changes): every command goes to it.
    v3_active: Arc<AtomicBool>,
    /// Shut down for good: the takeover watcher ends.
    retired: Arc<AtomicBool>,
    /// The backend's event channel, for the V2 readiness reports.
    event_tx: UnboundedSender<MonitorEvent>,
    /// The status [`Self::publish_readiness`] sent last, so a change goes
    /// out once and nothing is repeated.
    last_status: Arc<Mutex<Option<MonitorStatus>>>,
}

/// Whether a session sync (`SetSessionInfo` 10008 and the club) is needed:
/// only when the ball or the hand changed since the last one sent for this
/// session. The first sync of a session always goes; a new session is told
/// everything again after [`SessionSyncGate::reset`].
#[derive(Default)]
pub struct SessionSyncGate {
    last: Option<(BallType, String)>,
}

impl SessionSyncGate {
    /// Whether to send now for this ball and hand, and remember them.
    pub fn should_sync(&mut self, ball: BallType, handed: &str) -> bool {
        let now = (ball, handed.to_string());
        if self.last.as_ref() == Some(&now) {
            return false;
        }
        self.last = Some(now);
        true
    }

    /// Remember what was sent, without deciding.
    pub fn record(&mut self, ball: BallType, handed: &str) {
        self.last = Some((ball, handed.to_string()));
    }

    /// Forget the session: the next sync goes whatever it carries.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

impl Mlm2ProMonitor {
    /// Must be called from within a Tokio runtime.
    pub fn new(services: MonitorServices) -> Self {
        let MonitorServices { ctx, event_tx } = services;
        // The V3 engine reports like a driver of its own: status, shots and
        // clips straight to the backend, as the MLM2PRO.
        let v3 = V3Monitor::with_identity(
            MonitorServices {
                ctx: ctx.clone(),
                event_tx: event_tx.clone(),
            },
            V3Identity::Mlm2Pro,
        );
        let v3_takeover = Arc::new(V3Takeover::default());
        // The V2 readiness reports go to the backend on the same channel.
        let status_tx = event_tx.clone();
        let manager_ctx = divert_shots(&ctx, event_tx);
        let mode = ctx.get_settings().monitors.mlm2pro.connection_mode;
        let wifi_mode = ctx.get_settings().monitors.mlm2pro.native_wifi.wifi_mode;
        ctx.logger
            .debug(format!("ConnectionMode: {mode:?}, WifiMode: {wifi_mode:?}"));
        Self {
            #[cfg(test)]
            manager_ctx: manager_ctx.clone(),
            bluetooth: BluetoothManager::new(manager_ctx.clone())
                .with_v3_takeover(Arc::clone(&v3_takeover)),
            native_wifi: NativeWifiManager::new(manager_ctx)
                .with_v3_takeover(Arc::clone(&v3_takeover)),
            mode: Arc::new(Mutex::new(mode)),
            wifi_mode: Arc::new(Mutex::new(wifi_mode)),
            teardown: Arc::new(AsyncMutex::new(())),
            user_disconnected: Arc::new(AtomicBool::new(false)),
            sync_gate: Arc::new(Mutex::new(SessionSyncGate::default())),
            v3,
            v3_takeover,
            v3_active: Arc::new(AtomicBool::new(false)),
            retired: Arc::new(AtomicBool::new(false)),
            event_tx: status_tx,
            last_status: Arc::new(Mutex::new(None)),
            ctx,
        }
    }

    /// The V3 engine drives the unit.
    fn v3_active(&self) -> bool {
        self.v3_active.load(Ordering::SeqCst)
    }

    /// A V2 manager found an MLM2PRO on the V3 firmware: the V3 engine takes
    /// the unit over and carries the attempt on at once. The active monitor
    /// stays the MLM2PRO — name, capabilities, Alignment and Shot Replays
    /// all as they were. The V2 managers stay idle meanwhile, so their own
    /// loops never open the unit's Bluetooth link under the engine.
    fn take_v3_request(&self) {
        if !self.v3_takeover.take() || self.retired.load(Ordering::SeqCst) {
            return;
        }
        if self.v3_active.swap(true, Ordering::SeqCst) {
            return;
        }
        self.ctx.logger.info(format!(
            "MLM2PRO: V3 firmware - connecting over the V3 transport ({})",
            V3Identity::Mlm2Pro.mode(&self.ctx.get_settings()).label()
        ));
        self.bluetooth.set_user_disconnected(true);
        self.native_wifi.set_user_disconnected(true);
        self.v3.set_standby(false);
        if !self.user_disconnected.load(Ordering::SeqCst) {
            tokio::spawn(self.v3.connect());
        }
    }

    /// Back to the V2 managers (a mode change): the V3 engine disconnects
    /// and waits in standby; the next connect probes the unit again.
    async fn leave_v3(&self) {
        if !self.v3_active.swap(false, Ordering::SeqCst) {
            return;
        }
        self.v3.set_standby(true);
        self.v3.disconnect_because("V3 engine standing down").await;
    }

    /// Wake on a takeover request; the V2 search that raised it ends first,
    /// so its own last status line cannot land on top of the engine's.
    fn spawn_takeover_watcher(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.v3_takeover.wait().await;
                if this.retired.load(Ordering::SeqCst) {
                    break;
                }
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
                while (this.native_wifi.is_searching() || this.bluetooth.is_searching())
                    && tokio::time::Instant::now() < deadline
                {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                this.take_v3_request();
            }
        });
    }

    fn mode(&self) -> ConnectionMode {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_mode(&self, mode: ConnectionMode) {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        // Keep the Native manager's background loop idle until it is the
        // driver's mode again: a BLE -> Native switch must finish tearing the
        // 3rd-party BLE session down before Native BLE starts.
        // Likewise the other way round.
        self.native_wifi.set_driver_mode(mode);
        self.bluetooth.set_driver_mode(mode);
    }

    /// Tear the active mode's link down. `reason` is static text naming who
    /// asked, so the log always says why the session ended.
    async fn tear_down(&self, reason: &'static str) {
        // A new session has to be told the ball and the hand again.
        self.sync_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset();
        let mode = self.mode();
        let _teardown = self.teardown.lock().await;
        let v3 = self.v3_active();
        self.ctx.logger.info(format!(
            "MLM2PRO: tearing down the {mode:?}{} link ({reason})",
            if v3 { " V3" } else { "" }
        ));
        if v3 {
            self.v3.disconnect_because(reason).await;
            return;
        }
        match mode {
            ConnectionMode::ThirdPartyBle => self.bluetooth.disconnect().await,
            ConnectionMode::NativeWifi | ConnectionMode::Usb => self.native_wifi.disconnect().await,
        }
    }

    /// The alignment gate was turned off while a session waited for its
    /// alignment: the hold ends, the cameras stop, and a simulator ready the
    /// hold dropped is honoured while its link is still up; otherwise the
    /// unit stays disarmed. The FW 4.x session and a V3-firmware unit alike.
    fn release_alignment_if_gate_off(&self, gate_enabled: bool) {
        if gate_enabled || !self.ctx.take_awaiting_alignment() {
            return;
        }
        self.ctx.send(MonitorCommand::StopAllCameraStreams);
        self.ctx.set_lm_status(LM_STATUS_CONNECTED);
        let remembered = self.ctx.take_simulator_ready_dropped();
        let simulator_connected = self
            .ctx
            .read_ui(|ui| ui.simulator_link.phase == SimulatorPhase::Connected);
        if remembered && simulator_connected {
            self.ctx.logger.info(
                "Alignment gate turned off while waiting - the device arms for the simulator's earlier ready",
            );
            self.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        } else {
            self.ctx.logger
                .info("Alignment gate turned off while waiting - the device stays disarmed until it is asked to arm");
        }
    }

    /// After a [`Self::tear_down`] for new settings: connect again with
    /// Auto-Connect, unless the user wants to stay disconnected.
    fn resume_connection(&self, auto_start: bool) {
        let stay = self.user_disconnected.load(Ordering::SeqCst);
        self.bluetooth.set_user_disconnected(stay);
        self.native_wifi.set_user_disconnected(stay);
        if auto_start && !stay {
            tokio::spawn(self.connect());
        }
    }

    /// The V2 managers write their state to the shared UI only; this turns it
    /// into the driver's status and readiness reports, the way the V3 engine's
    /// `session_changed` does. The FW 4.x units have no session object to push
    /// from, so the emitter polls the state the managers write; while the V3
    /// engine drives, it reports for itself and this stays out.
    fn spawn_readiness_emitter(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(250));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                if this.retired.load(Ordering::SeqCst) {
                    break;
                }
                this.publish_readiness();
            }
        });
    }

    /// The arm flags the V2 managers keep: armed per the unit's confirmations,
    /// and processing a shot from its trigger until the next arm.
    fn v2_readiness(&self) -> (bool, bool) {
        match self.mode() {
            ConnectionMode::ThirdPartyBle => (
                self.bluetooth.is_armed(),
                self.bluetooth.is_shot_processing(),
            ),
            ConnectionMode::NativeWifi | ConnectionMode::Usb => {
                let state = self.ctx.snapshot();
                let mlm = state.mlm2pro();
                (mlm.native_armed, mlm.native_processing)
            }
        }
    }

    /// Report the V2 state once to the backend and the simulator: the ball
    /// wait first, so a status change finds it in place (the V3 engine's
    /// order), then the status when it changed. The ticker task runs it; the
    /// tests call it directly.
    fn publish_readiness(&self) {
        if self.v3_active() {
            return;
        }
        let (armed, processing) = self.v2_readiness();
        // The FW 4.x unit tells nothing about the ball: unknown, key omitted.
        self.ctx.set_ball_wait(fw4_ball_wait(armed, processing));
        let status = self.status();
        let changed = {
            let mut last = self.last_status.lock().unwrap_or_else(|e| e.into_inner());
            if last.as_ref() == Some(&status) {
                false
            } else {
                *last = Some(status.clone());
                true
            }
        };
        if changed
            && self
                .event_tx
                .send(MonitorEvent::StatusChanged(status))
                .is_err()
        {
            self.ctx
                .logger
                .debug("MLM2PRO: status dropped - nobody listens for monitor events");
        }
    }
}

/// Context for the managers: the shots and shot clips they send to the
/// backend become [`MonitorEvent`]s, every other command passes through.
fn divert_shots(ctx: &SharedContext, event_tx: UnboundedSender<MonitorEvent>) -> SharedContext {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = ctx.clone();
    tokio::spawn(async move {
        while let Some(cmd) = rx.recv().await {
            match cmd {
                BackendCommand::SendShot(msg) => {
                    // The command already carries the boxed message; the
                    // event takes the same box.
                    if event_tx.send(MonitorEvent::Shot(msg)).is_err() {
                        backend
                            .logger
                            .error("MLM2PRO: shot dropped - nobody listens for monitor events");
                    }
                }
                BackendCommand::ShotClipReady(clip) => {
                    if event_tx.send(MonitorEvent::ShotClipReady(clip)).is_err() {
                        backend.logger.error(
                            "MLM2PRO: shot clip dropped - nobody listens for monitor events",
                        );
                    }
                }
                other => backend.send(other),
            }
        }
    });
    ctx.with_command_sink(tx)
}

/// The managers only publish their link as a status line, so the state is
/// derived from it (the same rule `--headless` uses to detect a ready link).
fn link_state(mode: ConnectionMode, state: &UiState) -> MonitorLinkState {
    const CONNECTING: [&str; 10] = [
        "LOOKING FOR",
        "ATTEMPTING TO CONNECT",
        "SEARCHING",
        "SETTING UP CONNECTION",
        "CONNECTING",
        "SENDING WI-FI DETAILS",
        "JOINING",
        "DIRECT CONNECT: STARTING",
        "DIRECT CONNECT: JOINING",
        "Watching for",
    ];
    let connected = match mode {
        ConnectionMode::ThirdPartyBle => state.lm_status.starts_with("CONNECTED"),
        ConnectionMode::NativeWifi | ConnectionMode::Usb => state.mlm2pro().native_rhost_connected,
    };
    if connected {
        MonitorLinkState::Connected
    } else if CONNECTING.iter().any(|p| state.lm_status.starts_with(p)) {
        MonitorLinkState::Connecting
    } else {
        MonitorLinkState::Disconnected
    }
}

impl LaunchMonitor for Mlm2ProMonitor {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2Pro
    }

    fn capabilities(&self) -> &'static MonitorCapabilities {
        mode_capabilities(self.mode())
    }

    fn status(&self) -> MonitorStatus {
        if self.v3_active() {
            return self.v3.status();
        }
        let mode = self.mode();
        let state = self.ctx.snapshot();
        let link = link_state(mode, &state);
        let (ready, arm_unconfirmed) = match mode {
            // The driver knows when its handshake and CONFIG were accepted,
            // and when the unit answered the last ARM/DISARM.
            ConnectionMode::ThirdPartyBle => (
                link == MonitorLinkState::Connected && self.bluetooth.session_ready(),
                self.bluetooth.arm_unconfirmed(),
            ),
            // The native driver's setup shows in its status lines.
            ConnectionMode::NativeWifi | ConnectionMode::Usb => (
                crate::launch_monitor::text_session_ready(link, &state.lm_status),
                false,
            ),
        };
        MonitorStatus {
            ready,
            arm_unconfirmed,
            link,
            armed: match mode {
                ConnectionMode::ThirdPartyBle => self.bluetooth.is_armed(),
                ConnectionMode::NativeWifi | ConnectionMode::Usb => state.mlm2pro().native_armed,
            },
            firmware: state.mlm2pro().native_fw_version.clone(),
            text: state.lm_status,
            battery: state.lm_battery,
            charging: state.lm_charging,
            rssi: state.lm_rssi,
        }
    }

    fn start_background_tasks(&self) {
        // Both loops run in either mode and idle while the other one is selected.
        self.bluetooth.start_background_tasks();
        self.native_wifi.start_background_tasks();
        // The V3 engine's reconnect loop idles in standby until a takeover.
        self.v3.start_background_tasks();
        self.spawn_takeover_watcher();
        self.spawn_readiness_emitter();
    }

    fn connect(&self) -> MonitorFuture {
        self.user_disconnected.store(false, Ordering::SeqCst);
        let this = self.clone();
        if self.v3_active() {
            return Box::pin(async move { this.v3.connect().await });
        }
        // A V2 search that finds an MLM2PRO on the V3 firmware hands the
        // attempt to the V3 engine as soon as it returns.
        match self.mode() {
            ConnectionMode::ThirdPartyBle => Box::pin(async move {
                this.bluetooth.manual_connect().await;
                this.take_v3_request();
            }),
            ConnectionMode::NativeWifi => Box::pin(async move {
                this.native_wifi.manual_connect().await;
                this.take_v3_request();
            }),
            // Over USB the V3 firmware shows itself on the opened data
            // channel instead (see `native_ble/usb_link.rs`).
            ConnectionMode::Usb => Box::pin(async move {
                this.native_wifi.connect_usb().await;
                this.take_v3_request();
            }),
        }
    }

    fn disconnect(&self) -> MonitorFuture {
        self.user_disconnected.store(true, Ordering::SeqCst);
        let this = self.clone();
        Box::pin(async move { this.tear_down("disconnect requested").await })
    }

    fn shutdown(&self) -> MonitorFuture {
        // DEF-08: the inactive manager can still hold a stale link. Both are
        // disconnected concurrently, and the inactive one gets a short budget of
        // its own, so it never adds to the active one's teardown time. `teardown`
        // is not taken: a wedged earlier disconnect must not stall the exit.
        self.bluetooth.retire();
        self.native_wifi.retire();
        self.retired.store(true, Ordering::SeqCst);
        self.v3_takeover.wake();
        let this = self.clone();
        let mode = self.mode();
        let v3_active = self.v3_active();
        Box::pin(async move {
            let (bt_budget, wifi_budget) = match mode {
                ConnectionMode::ThirdPartyBle => (
                    SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT,
                    SHUTDOWN_DISCONNECT_TIMEOUT,
                ),
                ConnectionMode::NativeWifi | ConnectionMode::Usb => (
                    SHUTDOWN_DISCONNECT_TIMEOUT,
                    SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT,
                ),
            };
            let logger = &this.ctx.logger;
            tokio::join!(
                disconnect_bounded("Bluetooth", logger, bt_budget, this.bluetooth.shutdown()),
                disconnect_bounded(
                    "NativeWifi",
                    logger,
                    wifi_budget,
                    this.native_wifi.shutdown(),
                ),
                disconnect_bounded(
                    "V3",
                    logger,
                    if v3_active {
                        SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT
                    } else {
                        SHUTDOWN_DISCONNECT_TIMEOUT
                    },
                    this.v3.shutdown(),
                ),
            );
        })
    }

    fn arm(&self, intent: ArmIntent) -> MonitorFuture {
        if self.v3_active() {
            match intent {
                ArmIntent::User => {
                    self.ctx.clear_user_disarmed();
                    // As on the FW 4.x session: the user's ARM ends the
                    // alignment hold, and the banner stops saying ALIGN.
                    if self.ctx.take_awaiting_alignment() {
                        self.ctx.set_lm_status(LM_STATUS_CONNECTED);
                    }
                }
                // The Alignment window's preview / tilt refresh arm: only a
                // LAN session (Wi-Fi or USB) carries the cameras and the
                // level feed, and it never ends the alignment hold.
                ArmIntent::AlignmentPreview => {
                    if self.v3.live_video().is_none() {
                        return crate::launch_monitor::done();
                    }
                    self.ctx.clear_user_disarmed();
                }
                ArmIntent::Simulator => {}
            }
            return self.v3.arm(intent);
        }
        let mode = self.mode();
        match (intent, mode) {
            (ArmIntent::User, _) => {
                self.ctx.clear_user_disarmed();
                // The user's explicit ARM ends the alignment hold, so the
                // status must stop saying ALIGN YOUR MLM2PRO right here:
                // Start Session later finds no hold to take and would
                // never rewrite the status. The unit confirms with its
                // 2007, which reads READY.
                if self.ctx.take_awaiting_alignment() {
                    self.ctx.set_lm_status(LM_STATUS_CONNECTED);
                }
            }
            (ArmIntent::Simulator, ConnectionMode::ThirdPartyBle)
            | (ArmIntent::AlignmentPreview, ConnectionMode::NativeWifi | ConnectionMode::Usb) => {
                self.ctx.clear_user_disarmed();
            }
            // The native session decides whether the simulator may arm it.
            (ArmIntent::Simulator, ConnectionMode::NativeWifi | ConnectionMode::Usb) => {}
            (ArmIntent::AlignmentPreview, ConnectionMode::ThirdPartyBle) => {
                return crate::launch_monitor::done();
            }
        }
        let this = self.clone();
        Box::pin(async move {
            match (mode, intent) {
                (ConnectionMode::ThirdPartyBle, _) => this.bluetooth.arm_device().await,
                (ConnectionMode::NativeWifi | ConnectionMode::Usb, ArmIntent::User) => {
                    this.native_wifi.arm_device()
                }
                (ConnectionMode::NativeWifi | ConnectionMode::Usb, ArmIntent::Simulator) => {
                    this.native_wifi.auto_arm_device();
                }
                (ConnectionMode::NativeWifi | ConnectionMode::Usb, ArmIntent::AlignmentPreview) => {
                    this.native_wifi.arm_for_alignment();
                }
            }
        })
    }

    fn disarm(&self) -> MonitorFuture {
        self.ctx.mark_user_disarmed();
        // A disarm the user asked for ends any ARM-unconfirmed warning:
        // the next ARM starts a fresh sequence with its own ack window.
        self.ctx.set_arm_unconfirmed(false);
        if self.v3_active() {
            return self.v3.disarm();
        }
        let this = self.clone();
        let mode = self.mode();
        Box::pin(async move {
            match mode {
                ConnectionMode::ThirdPartyBle => this.bluetooth.disarm_device().await,
                ConnectionMode::NativeWifi | ConnectionMode::Usb => {
                    this.native_wifi.disarm_device()
                }
            }
        })
    }

    /// Round end, simulator gone or user Disconnect ([`MonitorCommand::CancelPendingArm`]):
    /// the post-shot re-arm on `2008` and any queued or retried ARM are
    /// withdrawn, so the unit stays disarmed until the next arm request.
    fn cancel_pending_arm(&self) -> MonitorFuture {
        if self.v3_active() {
            return self.v3.cancel_pending_arm();
        }
        let this = self.clone();
        let mode = self.mode();
        Box::pin(async move {
            if matches!(mode, ConnectionMode::NativeWifi | ConnectionMode::Usb) {
                this.native_wifi.cancel_pending_rearm();
            }
        })
    }

    fn resubscribe(&self) -> MonitorFuture {
        if self.v3_active() {
            return self.v3.resubscribe();
        }
        let this = self.clone();
        match self.mode() {
            ConnectionMode::ThirdPartyBle => {
                Box::pin(async move { this.bluetooth.resubscribe().await })
            }
            ConnectionMode::NativeWifi | ConnectionMode::Usb => {
                Box::pin(async move { this.native_wifi.resubscribe().await })
            }
        }
    }

    fn settings_changed(&self) -> MonitorFuture {
        let this = self.clone();
        Box::pin(async move {
            let settings = this.ctx.get_settings();
            let (old, new) = (this.mode(), settings.monitors.mlm2pro.connection_mode);
            let wifi_mode = settings.monitors.mlm2pro.native_wifi.wifi_mode;
            let direct_changed = {
                let mut driven = this.wifi_mode.lock().unwrap_or_else(|e| e.into_inner());
                let changed = *driven != wifi_mode;
                *driven = wifi_mode;
                changed
            };
            if new != old {
                this.ctx
                    .logger
                    .info(format!("Connection mode switched from {old:?} to {new:?}"));
                this.tear_down("connection mode switched").await;
                // The V3 engine stands down with the old mode; the next
                // connect probes the unit afresh in the new one.
                this.leave_v3().await;
                this.set_mode(new);
                this.resume_connection(settings.launch_monitor.auto_start_launch_monitor);
            } else if direct_changed
                && new == ConnectionMode::NativeWifi
                // The Wi-Fi setup window connects right after saving.
                && !this.native_wifi.is_choosing_wifi()
            {
                // Home Wi-Fi <-> Direct Connect: the unit has to be asked again
                // which network it joins, so the session is rebuilt.
                this.ctx
                    .logger
                    .info(format!("Wi-Fi mode switched to {wifi_mode:?}"));
                this.tear_down("Wi-Fi mode switched").await;
                this.leave_v3().await;
                this.resume_connection(settings.launch_monitor.auto_start_launch_monitor);
            } else if this.v3_active() {
                // Ball, club, sleep: the V3 engine tells the unit itself.
                this.v3.settings_changed().await;
                this.release_alignment_if_gate_off(settings.video.alignment_gate_enabled);
            } else if matches!(new, ConnectionMode::NativeWifi | ConnectionMode::Usb) {
                // Right-handed until a simulator tells, as when the session
                // starts. Without a hand, a new ball would not be sent.
                let handed = this.ctx.current_handed();
                let handed = if handed.is_empty() { "RH" } else { &handed };
                // Only the ball and the hand reach the unit through here; a
                // settings change unrelated to them must not put bytes on the
                // wire. The first sync of the session always goes.
                let send = {
                    let mut gate = this.sync_gate.lock().unwrap_or_else(|e| e.into_inner());
                    gate.should_sync(settings.monitors.mlm2pro.ball_type, handed)
                };
                if send {
                    this.sync_player(&this.ctx.current_club(), handed);
                }
                this.release_alignment_if_gate_off(settings.video.alignment_gate_enabled);
            }
        })
    }

    fn sync_player(&self, club: &str, handed: &str) {
        // The V3 engine keeps the club and hand for when it runs; nothing
        // goes out while it is in standby.
        self.v3.sync_player(club, handed);
        // Whatever goes out now is what the unit was told last.
        let ball = self.ctx.get_settings().monitors.mlm2pro.ball_type;
        self.sync_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(ball, handed);
        if matches!(
            self.mode(),
            ConnectionMode::NativeWifi | ConnectionMode::Usb
        ) {
            self.native_wifi.sync_player_info(club, handed);
        }
    }

    fn live_video(&self) -> Option<&dyn LiveVideoSource> {
        // A V3-firmware unit streams through the V3 engine's LAN session
        // (Wi-Fi or USB); over Bluetooth it has none.
        if self.v3_active() {
            return self.v3.live_video();
        }
        self.capabilities().live_video.then_some(self)
    }

    fn shot_clips(&self) -> Option<Box<dyn ShotClipSource>> {
        // The V3 engine downloads its clips itself (event 2038) and hands
        // them to the backend like any driver's.
        if !self.capabilities().shot_video_download || self.v3_active() {
            return None;
        }
        let ip = self.ctx.read_ui(|ui| ui.mlm2pro().native_wifi_ip.clone());
        if ip.is_empty() {
            return None;
        }
        Some(Box::new(ZmqClipSource::new(self.ctx.clone(), ip)))
    }

    fn scan_wifi_networks(&self) -> Result<MonitorFuture, MonitorError> {
        let this = self.clone();
        Ok(Box::pin(async move {
            this.native_wifi.scan_wifi_networks().await;
        }))
    }

    fn provision_wifi(&self, join: WifiJoinInput) -> Result<MonitorFuture, MonitorError> {
        let this = self.clone();
        Ok(Box::pin(async move {
            let WifiJoinInput { ssid, phrase } = join;
            this.native_wifi.provision_wifi(ssid, phrase).await;
        }))
    }

    fn extension_command(&self, command: MonitorExtension) -> Result<MonitorFuture, MonitorError> {
        match command.downcast_ref::<Mlm2ProCommand>() {
            Some(Mlm2ProCommand::TestWebApi) => {
                let this = self.clone();
                Ok(Box::pin(async move { this.bluetooth.test_web_api().await }))
            }
            Some(Mlm2ProCommand::ScanWifiForSetup) => {
                let this = self.clone();
                Ok(Box::pin(async move {
                    this.native_wifi.scan_wifi_for_setup().await;
                }))
            }
            Some(Mlm2ProCommand::BallViewCamera { start }) => {
                // FW 4.x keeps its own rule: the impact camera needs the
                // unit disarmed there.
                if !self.v3_active() {
                    return Err(MonitorError::Unsupported(
                        "the ball position video on this firmware",
                    ));
                }
                let v3 = self.v3.clone();
                let start = *start;
                Ok(Box::pin(async move { v3.ball_view_camera(start) }))
            }
            None => Err(MonitorError::Unsupported("another monitor's command")),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl LiveVideoSource for Mlm2ProMonitor {
    fn cameras(&self) -> &'static [CameraSpec] {
        &CAMERAS
    }

    fn active_stream(&self, camera_id: u8) -> Option<LiveStreamInfo> {
        self.ctx.read_ui(|ui| {
            ui.mlm2pro()
                .camera_streams
                .get(usize::from(camera_id))
                .cloned()
                .flatten()
        })
    }

    /// `APICommand::StartCameraStream` (10009) for one `MLM2ProCameras` id.
    fn start_stream(&self, camera_id: u8) {
        self.native_wifi.start_camera_stream(camera_id);
    }

    /// `APICommand::StopCameraStream` (10010) for one camera id.
    fn stop_stream(&self, camera_id: u8) {
        self.native_wifi.stop_camera_stream(camera_id);
    }

    /// Stop every camera stream the device is currently pushing.
    fn stop_all_streams(&self) {
        self.native_wifi.stop_all_camera_streams();
    }
}

#[cfg(test)]
mod tests;
