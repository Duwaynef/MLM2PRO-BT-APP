//! The MLM2PRO driver: wraps the 3rd-party BLE and Native Wi-Fi managers
//! behind [`LaunchMonitor`]. USB mode reuses the Native Wi-Fi manager's
//! data plane (see `native_ble/usb_link.rs`).

use crate::backend::{
    disconnect_bounded, SHUTDOWN_ACTIVE_DISCONNECT_TIMEOUT, SHUTDOWN_DISCONNECT_TIMEOUT,
};
use crate::launch_monitor::mlm2pro::alignment::{CAMERA_GS, CAMERA_RS};
use crate::launch_monitor::mlm2pro::bluetooth::BluetoothManager;
use crate::launch_monitor::mlm2pro::file_transfer::ZmqClipSource;
use crate::launch_monitor::mlm2pro::native_ble::NativeWifiManager;
use crate::launch_monitor::mlm2pro::settings::BallType;
use crate::launch_monitor::mlm2pro::ui::Mlm2ProPanel;
use crate::launch_monitor::mlm2pro::{
    ConnectionMode, Mlm2ProContext, Mlm2ProView, WifiMode, LM_STATUS_CONNECTED,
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
        let manager_ctx = divert_shots(&ctx, event_tx);
        let mode = ctx.get_settings().monitors.mlm2pro.connection_mode;
        let wifi_mode = ctx.get_settings().monitors.mlm2pro.native_wifi.wifi_mode;
        ctx.logger.debug(format!("ConnectionMode: {mode:?}, WifiMode: {wifi_mode:?}"));
        Self {
            #[cfg(test)]
            manager_ctx: manager_ctx.clone(),
            bluetooth: BluetoothManager::new(manager_ctx.clone()),
            native_wifi: NativeWifiManager::new(manager_ctx),
            mode: Arc::new(Mutex::new(mode)),
            wifi_mode: Arc::new(Mutex::new(wifi_mode)),
            teardown: Arc::new(AsyncMutex::new(())),
            user_disconnected: Arc::new(AtomicBool::new(false)),
            sync_gate: Arc::new(Mutex::new(SessionSyncGate::default())),
            ctx,
        }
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

    /// Tear the active mode's link down.
    async fn tear_down(&self) {
        // A new session has to be told the ball and the hand again.
        self.sync_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset();
        let mode = self.mode();
        let _teardown = self.teardown.lock().await;
        match mode {
            ConnectionMode::ThirdPartyBle => self.bluetooth.disconnect().await,
            ConnectionMode::NativeWifi | ConnectionMode::Usb => {
                self.native_wifi.disconnect().await
            }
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
        ConnectionMode::NativeWifi | ConnectionMode::Usb => {
            state.mlm2pro().native_rhost_connected
        }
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
        let mode = self.mode();
        let state = self.ctx.snapshot();
        MonitorStatus {
            link: link_state(mode, &state),
            armed: match mode {
                ConnectionMode::ThirdPartyBle => self.bluetooth.is_armed(),
                ConnectionMode::NativeWifi | ConnectionMode::Usb => {
                    state.mlm2pro().native_armed
                }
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
    }

    fn connect(&self) -> MonitorFuture {
        self.user_disconnected.store(false, Ordering::SeqCst);
        let this = self.clone();
        match self.mode() {
            ConnectionMode::ThirdPartyBle => {
                Box::pin(async move { this.bluetooth.manual_connect().await })
            }
            ConnectionMode::NativeWifi => {
                Box::pin(async move { this.native_wifi.manual_connect().await })
            }
            ConnectionMode::Usb => {
                Box::pin(async move { this.native_wifi.connect_usb().await })
            }
        }
    }

    fn disconnect(&self) -> MonitorFuture {
        self.user_disconnected.store(true, Ordering::SeqCst);
        let this = self.clone();
        Box::pin(async move { this.tear_down().await })
    }

    fn shutdown(&self) -> MonitorFuture {
        // DEF-08: the inactive manager can still hold a stale link. Both are
        // disconnected concurrently, and the inactive one gets a short budget of
        // its own, so it never adds to the active one's teardown time. `teardown`
        // is not taken: a wedged earlier disconnect must not stall the exit.
        self.bluetooth.retire();
        self.native_wifi.retire();
        let this = self.clone();
        let mode = self.mode();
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
            );
        })
    }

    fn arm(&self, intent: ArmIntent) -> MonitorFuture {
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
            | (
                ArmIntent::AlignmentPreview,
                ConnectionMode::NativeWifi | ConnectionMode::Usb,
            ) => {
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
        let this = self.clone();
        let mode = self.mode();
        Box::pin(async move {
            if matches!(mode, ConnectionMode::NativeWifi | ConnectionMode::Usb) {
                this.native_wifi.cancel_pending_rearm();
            }
        })
    }

    fn resubscribe(&self) -> MonitorFuture {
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
                this.tear_down().await;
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
                this.tear_down().await;
                this.resume_connection(settings.launch_monitor.auto_start_launch_monitor);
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
                if !settings.video.alignment_gate_enabled && this.ctx.take_awaiting_alignment() {
                    this.ctx.send(MonitorCommand::StopAllCameraStreams);
                    this.ctx.set_lm_status(LM_STATUS_CONNECTED);
                    // A simulator ready the hold dropped is honoured here too,
                    // while its link is still up; otherwise disarmed.
                    let remembered = this.ctx.take_simulator_ready_dropped();
                    let simulator_connected = this
                        .ctx
                        .read_ui(|ui| ui.simulator_link.phase == SimulatorPhase::Connected);
                    if remembered && simulator_connected {
                        this.ctx.logger.info(
                            "Alignment gate turned off while waiting - the device arms for the simulator's earlier ready",
                        );
                        this.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
                    } else {
                        this.ctx.logger
                            .info("Alignment gate turned off while waiting - the device stays disarmed until it is asked to arm");
                    }
                }
            }
        })
    }

    fn sync_player(&self, club: &str, handed: &str) {
        // Whatever goes out now is what the unit was told last.
        let ball = self.ctx.get_settings().monitors.mlm2pro.ball_type;
        self.sync_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(ball, handed);
        if matches!(self.mode(), ConnectionMode::NativeWifi | ConnectionMode::Usb) {
            self.native_wifi.sync_player_info(club, handed);
        }
    }

    fn live_video(&self) -> Option<&dyn LiveVideoSource> {
        self.capabilities().live_video.then_some(self)
    }

    fn shot_clips(&self) -> Option<Box<dyn ShotClipSource>> {
        if !self.capabilities().shot_video_download {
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
