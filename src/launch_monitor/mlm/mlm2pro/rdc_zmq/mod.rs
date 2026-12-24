//! FW 4.x RDC command/event channel (TCP `:32501`, `0x7EF5`) built on top of
//! the pure-Rust CurveZMQ DEALER transport in [`crate::launch_monitor::mlm2pro::curvezmq`].
//!
//! Responsibilities of this module:
//!
//! * open the `ZMQDealerRouterConnection` endpoint on [`RDC_ZMQ_PORT`] with
//!   the 40-character Z85 `ZMQ_CURVE_SERVERKEY` bootstrapped from `:53560`;
//! * keep the `PIPIPI_DR` / `POPOPO` sentinels the router expects;
//! * drive the verified FW 4.x session order — `EventID == 0` ->
//!   `SyncSystemTime` (`6000`, plain, fire-and-forget) ->
//!   `GetCommunicationKey` (`4029`, plain, answered by event `9040`) ->
//!   `APIAuthenticate` (`10001`, answered by event `9039`) ->
//!   `SetSessionInfo` (`10008`, fire-and-forget) -> `StartSession` (`10002`,
//!   answered by event `9041`) -> `ArmDevice` (`10004`). With `Video.AlignmentGateEnabled` set the GUI
//!   holds `ArmDevice` until the user has aligned the unit; `--headless`
//!   never does;
//! * commands go out PLAINTEXT by default (live-verified on FW 4.1.19,
//!   2026-12-13: the device answers plain frames over the CurveZMQ-
//!   protected channel — handshake -> `APIEvent::APIAuthenticationResult` 9039
//!   license grant, StartSession -> 9041 — and ignores app-layer scrambled frames
//!   while its comm key is the uninitialized `Z` placeholder; CurveZMQ
//!   already provides transport security). `RDC_SCRAMBLE=1` restores the
//!   scrambled path under the chain seed
//!   ([`scramble_rdc_payload`] / `chain_comm_seed`);
//! * the device answers commands with EVENTS, not correlated reply
//!   envelopes — 9039 advances the handshake stage, 9041 the start stage, and
//!   `MLMCommandFailed` (9034) halts a mid-flight chain (§8.9 hard-failure
//!   semantics) or schedules handshake repair during `Handshake`; explicit reply
//!   `Status` (0/8/!=0) is honoured when present;
//! * teardown is ordered (GAP-05): Disarm (`10005`) when armed ->
//!   `EndSession` (`10003`) up to 3 attempts awaiting `9042 SessionEnded` ->
//!   `DisconnectDevice` (`1003`, `{"DeviceId":0}`) -> `POPOPO`; a fatal
//!   `halt_disconnect` (`2024 PowerOff` / `2001 DeviceDisconnected`) sends
//!   ONLY `POPOPO`. User club/handedness sync via `SetSessionInfo` /
//!   `SetGolfClubType` (`10021`) (§8.9/§8.10);
//! * mirror telemetry (`evtID 2020` / `EventID 2006` `APIEvent::DeviceParams`),
//!   alignment/camera streams (`9000`/`9001`/`9045`/`9053`), shots
//!   (`9043`/`9044`/`9046`/`9047`), and shot video announcements (`9012`) into
//!   [`SharedContext`] with value-masked logging.
//!
//! ## Wire format
//!
//! Outbound application frames follow this shape:
//!
//! ```json
//! {
//!   "CommandName": "APICommand::ArmDevice",
//!   "CommandID": 10004,
//!   "CommandNumber": 1,
//!   "IsEncrypted": false,
//!   "Data": {}
//! }
//! ```
//!
//! The `CommandID` / `CommandName` pair is the device's `APICommand`
//! wire enum. For plain commands `Data` is a
//! parsed JSON value and an empty body is carried as `{}`. For scrambled
//! commands `IsEncrypted` is `true` and `Data` is a single Base64 string
//! holding `scramble(inner_json, comm_seed, rdc_offset())` delegated
//! to [`crate::launch_monitor::mlm2pro::native_format`]; [`unscramble_rdc_payload`] unwraps it.
//!
//! `CommandNumber` is a monotonically increasing `u32` starting at `1` per
//! socket connection, matching the native manager's per-socket counter.
//! Every outbound frame is serialised through the single worker task that
//! owns the CurveZMQ dealer, chain state, and camera state.

mod camera;
mod chain;
mod envelope;
mod protocol;
pub(crate) mod shots;
mod teardown;
mod telemetry;
mod worker;

#[cfg(test)]
mod e2e_tests;
#[cfg(test)]
mod shot_video_tests;
#[cfg(test)]
mod tests;

use crate::launch_monitor::mlm2pro::file_transfer::TransferPorts;
use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Semaphore;

use crate::state::SharedContext;

use self::protocol::{preview, ARM_ACK_WINDOW, COMMAND_NUMBER_START, LOG_PREVIEW};
use self::shots::RdcPendingShotState;
use self::telemetry::{HittingAreaKey, TelemetrySnapshot};

#[allow(unused_imports)]
pub use crate::measurement::{map_gspro_club_to_mlm, MS_TO_MPH};

#[allow(unused_imports)]
pub(crate) use self::camera::{camera_slot, camera_start_plan, CameraStartPlan};
#[allow(unused_imports)]
pub(crate) use self::chain::HandshakePhase;
#[allow(unused_imports)]
pub(crate) use self::envelope::{
    open_inbound_envelope, scramble_rdc_payload, unscramble_rdc_payload,
};
#[allow(unused_imports)]
pub use self::envelope::{rdc_offset, rdc_static_comm_seed, RDC_TS_FORMAT};
#[allow(unused_imports)]
pub(crate) use self::protocol::build_disconnect_device_packet;
#[allow(unused_imports)]
pub use self::protocol::{
    build_api_authenticate_packet, build_club_info_packet, build_command_packet,
    build_session_info_packet, cmd_api_authenticate, cmd_arm_device, cmd_disarm_device,
    normalize_ball_type, ApiEventKind, RdcOutbound, SessionInfoParams, CMD_DISCONNECT_DEVICE,
    CMD_END_SESSION, CMD_GET_COMM_KEY, CMD_NAME_API_AUTHENTICATE, CMD_NAME_ARM_DEVICE,
    CMD_NAME_DISARM_DEVICE, CMD_NAME_DISCONNECT_DEVICE, CMD_NAME_END_SESSION,
    CMD_NAME_GET_COMM_KEY, CMD_NAME_SESSION_INFO, CMD_NAME_SET_GOLF_CLUB_TYPE,
    CMD_NAME_START_SESSION, CMD_NAME_SYNC_SYSTEM_TIME, CMD_NAME_WAKEUP_DEVICE,
    CMD_SET_GOLF_CLUB_TYPE, CMD_START_SESSION, CMD_SYNC_SYSTEM_TIME, CMD_WAKEUP_DEVICE,
    DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C, DISARM_TEARDOWN_WAIT, DISCONNECT_FLUSH_DELAY,
    END_SESSION_MAX_ATTEMPTS, END_SESSION_RETRY_PAUSE, END_SESSION_WAIT_PER_ATTEMPT,
    EVT_CLUB_DATA_PARAMETERS, EVT_CRITICAL_BATTERY, EVT_DEVICE_DISCONNECTED,
    EVT_DRY_SWING_PARAMETERS, EVT_HEAT_WARNING, EVT_LOW_BATTERY, EVT_MLM_CLUB_DATA_ALGO_END,
    EVT_MLM_PROCESS_ALGO_BEGIN, EVT_MLM_PROCESS_ALGO_END, EVT_POWER_OFF, EVT_PROCESS_ALGO_END_ALT,
    EVT_SESSION_STARTED, EVT_SHOT_PARAMETERS, EVT_SHOT_TRIGGERED, EVT_SLEEP, RDC_SENTINEL_CONNECT,
    RDC_SENTINEL_DISCONNECT, RDC_ZMQ_PORT, TEARDOWN_PUMP_LOG_CAP,
};
#[allow(unused_imports)]
pub(crate) use self::shots::rdc_payload_of;
#[allow(unused_imports)]
pub use self::shots::{
    build_rdc_open_connect_shot, is_valid_rdc_shot, RdcClubData, RdcDrySwing, RdcShotParameters,
};
#[allow(unused_imports)]
pub(crate) use self::teardown::{end_session_followup, EndSessionFollowup, TeardownStep};

/// Downloads on the file transfer channel (`:64646`) at a time, over both the
/// `9012` swing videos and the `9002` impact archives.
///
/// Must stay 1: the unit serves a single client there. A second connection
/// restarts the first transfer ("chunk index mismatch: expected 21, received 0")
/// and gets no answer itself, so both files are lost. Downloads therefore run
/// one after the other.
const MAX_CONCURRENT_FILE_TRANSFERS: usize = 1;

/// FW 4.x RDC client: one CURVE DEALER peer per `connect`.
#[derive(Clone)]
pub struct RdcZmqClient {
    pub(super) ctx: SharedContext,
    pub(super) tx: Arc<Mutex<Option<UnboundedSender<RdcOutbound>>>>,
    pub(super) connected: Arc<AtomicBool>,
    pub(super) armed: Arc<AtomicBool>,
    pub(super) session_id: Arc<AtomicU64>,
    /// `CommandNumber` counter, monotonically increasing per socket.
    pub(super) command_seq: Arc<AtomicU32>,
    /// Last device params seen, used to keep the 2s tick out of the log.
    telemetry: Arc<Mutex<Option<TelemetrySnapshot>>>,
    /// Last `HittingAreaData` (9053) key (placement + tilt), used to keep
    /// the ~1-2 Hz radar stream out of the log (first/changed only).
    hitting_area: Arc<Mutex<Option<HittingAreaKey>>>,
    /// GAP-01: shot/club merge state.
    pending_shot: Arc<Mutex<RdcPendingShotState>>,
    /// Lets the clip downloads wait for each other, in the order they were
    /// announced; see [`MAX_CONCURRENT_FILE_TRANSFERS`].
    pub(super) file_transfer_sem: Arc<Semaphore>,
    pub(super) transfer_ports: TransferPorts,
    /// RDC channel port: [`RDC_ZMQ_PORT`] outside tests.
    pub(super) rdc_port: u16,
    /// Device CoAP port: [`crate::launch_monitor::mlm2pro::bootstrap::COAP_PORT`] outside tests.
    pub(super) coap_port: u16,
    /// `2007` ack window per ARM attempt; shortened by loopback tests.
    pub(super) arm_ack_window: Duration,
    /// The session chain of the current connection has halted: the socket is
    /// open, but no session will start on it.
    session_failed: Arc<AtomicBool>,
    /// The unit has announced itself (`EventID 0`) on the current connection.
    pub(super) chain_started: Arc<AtomicBool>,
    /// The device telemetry of the current connection carried the V3 link
    /// block: the unit may run the V3 firmware (see `usb_link.rs`).
    pub(super) v3_telemetry: Arc<AtomicBool>,
    /// Close a connection this long after its chain halted; `None` keeps it.
    failed_session_linger: Option<Duration>,
    /// Close a connection on which nothing has arrived for this long; `None`
    /// leaves it to TCP, which can take minutes.
    silence_limit: Option<Duration>,
}

impl RdcZmqClient {
    pub fn new(ctx: SharedContext) -> Self {
        Self {
            ctx,
            tx: Arc::new(Mutex::new(None)),
            connected: Arc::new(AtomicBool::new(false)),
            armed: Arc::new(AtomicBool::new(false)),
            session_id: Arc::new(AtomicU64::new(0)),
            command_seq: Arc::new(AtomicU32::new(COMMAND_NUMBER_START)),
            telemetry: Arc::new(Mutex::new(None)),
            hitting_area: Arc::new(Mutex::new(None)),
            pending_shot: Arc::new(Mutex::new(RdcPendingShotState::default())),
            file_transfer_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_TRANSFERS)),
            transfer_ports: TransferPorts::default(),
            rdc_port: RDC_ZMQ_PORT,
            coap_port: crate::launch_monitor::mlm2pro::bootstrap::COAP_PORT,
            arm_ack_window: ARM_ACK_WINDOW,
            session_failed: Arc::new(AtomicBool::new(false)),
            chain_started: Arc::new(AtomicBool::new(false)),
            v3_telemetry: Arc::new(AtomicBool::new(false)),
            failed_session_linger: None,
            silence_limit: None,
        }
    }

    /// The same client, whose next connection closes itself once nothing has
    /// arrived for `limit`.
    pub(super) fn with_silence_limit(&self, limit: Option<Duration>) -> Self {
        Self {
            silence_limit: limit,
            ..self.clone()
        }
    }

    /// The same client, whose next connection closes itself `linger` after its
    /// login failed.
    pub(super) fn with_failed_session_linger(&self, linger: Option<Duration>) -> Self {
        Self {
            failed_session_linger: linger,
            ..self.clone()
        }
    }

    /// The unit has announced itself, so the session chain is running. It does
    /// not while it still holds the session of an app that was killed.
    pub(super) fn chain_started(&self) -> bool {
        self.chain_started.load(Ordering::SeqCst)
    }

    /// The current connection's device telemetry carried the V3 link block.
    pub(crate) fn v3_telemetry_seen(&self) -> bool {
        self.v3_telemetry.load(Ordering::SeqCst)
    }

    /// The current connection cannot start a session any more.
    pub(super) fn session_failed(&self) -> bool {
        self.session_failed.load(Ordering::SeqCst)
    }

    /// Point the client at loopback mocks on ephemeral ports.
    #[cfg(test)]
    pub(crate) fn with_ports(mut self, rdc_port: u16, coap_port: u16) -> Self {
        self.rdc_port = rdc_port;
        self.coap_port = coap_port;
        self
    }

    pub(crate) fn rdc_port(&self) -> u16 {
        self.rdc_port
    }

    pub(crate) fn coap_port(&self) -> u16 {
        self.coap_port
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Queue one raw application frame; dropped when no session is live.
    #[allow(dead_code)]
    pub fn send_raw(&self, payload: String) {
        let Some(tx) = self.sender() else {
            self.ctx.logger.warn(format!(
                "RDC: dropped TX (not connected): {}",
                preview(&payload, LOG_PREVIEW)
            ));
            return;
        };
        if tx.send(RdcOutbound::Text(payload.clone())).is_ok() {
            self.ctx
                .logger
                .debug(format!("RDC TX: {}", preview(&payload, LOG_PREVIEW)));
        }
    }

    /// `APICommand::StartCameraStream` (10009) — plain, `{"CameraId":0|1}`.
    /// Routed through the worker task so camera state and session chain state
    /// are mutated under a single owner.
    pub fn start_camera_stream(&self, camera_id: u8) {
        if !self.is_connected() {
            self.ctx
                .logger
                .warn("RDC: cannot start camera stream - FW 4.x RDC session not connected");
            return;
        }
        if camera_slot(camera_id).is_none() {
            self.ctx.logger.warn(format!(
                "RDC: ignoring StartCameraStream for unknown CameraId={camera_id}"
            ));
            return;
        }
        if let Some(tx) = self.sender() {
            let _ = tx.send(RdcOutbound::StartCameraStream(camera_id));
        }
    }

    /// `APICommand::StopCameraStream` (10010) for one camera id.
    pub fn stop_camera_stream(&self, camera_id: u8) {
        if !self.is_connected() {
            return;
        }
        if let Some(tx) = self.sender() {
            let _ = tx.send(RdcOutbound::StopCameraStream(camera_id));
        }
    }

    /// Stop both `MLM2ProCameras` streams. Called on window close, shutdown
    /// and disconnect so the device never keeps encoding for an absent viewer.
    pub fn stop_all_camera_streams(&self) {
        if !self.is_connected() {
            return;
        }
        if let Some(tx) = self.sender() {
            let _ = tx.send(RdcOutbound::StopAllCameraStreams);
        }
    }

    /// Ask the device to start measuring (`APICommand::ArmDevice`, `10004`).
    /// The worker task gates the packet on the session chain: it goes out
    /// immediately once the session is ready, and is queued otherwise.
    pub fn arm(&self) {
        self.queue_arm(RdcOutbound::ArmRequest);
    }

    /// ARM on behalf of the simulator. Unlike [`Self::arm`] it never skips a
    /// pending alignment and is not queued while the session is starting.
    pub fn auto_arm(&self) {
        self.queue_arm(RdcOutbound::AutoArmRequest);
    }

    /// ARM only to restart the tilt stream while the unit is being aligned.
    pub fn arm_for_alignment(&self) {
        self.queue_arm(RdcOutbound::AlignmentArmRequest);
    }

    fn queue_arm(&self, request: RdcOutbound) {
        if !self.is_connected() {
            self.ctx
                .logger
                .warn("RDC: cannot ARM - FW 4.x RDC session not connected");
            return;
        }
        match self.sender() {
            Some(tx) => {
                let _ = tx.send(request);
            }
            None => self
                .ctx
                .logger
                .warn("RDC: cannot ARM - no live session task"),
        }
    }

    /// Ask the device to stop measuring (`APICommand::DisarmDevice`, `10005`).
    /// GAP-04: routed through the worker task, which marks `chain.user_disarmed`
    /// before sending so the post-shot auto re-arm on `2008` stays
    /// suppressed.
    pub fn cancel_pending_rearm(&self) {
        if !self.is_connected() {
            return;
        }
        match self.sender() {
            Some(tx) => {
                let _ = tx.send(RdcOutbound::CancelRearm);
            }
            None => self
                .ctx
                .logger
                .warn("RDC: cannot cancel a pending ARM - no live session task"),
        }
    }

    pub fn disarm(&self) {
        if !self.is_connected() {
            self.ctx
                .logger
                .warn("RDC: cannot DISARM - FW 4.x RDC session not connected");
            return;
        }

        match self.sender() {
            Some(tx) => {
                let _ = tx.send(RdcOutbound::Disarm);
                self.ctx.logger.info(format!(
                    "RDC: DISARM requested ({} id={})",
                    CMD_NAME_DISARM_DEVICE,
                    cmd_disarm_device()
                ));
            }
            None => self
                .ctx
                .logger
                .warn("RDC: cannot DISARM - no live session task"),
        }
    }

    /// The ball the user plays, as the unit knows it.
    fn ball_type(&self) -> i32 {
        let settings = self.ctx.get_settings();
        settings.monitors.mlm2pro.ball_type.wire_id()
    }

    /// Queue a user session sync (`SetSessionInfo` 10008) — the FW 4.x
    /// counterpart of the legacy `MLMSessionInfo` (4003) sync (§8.9).
    pub fn sync_session_info(
        &self,
        session_type: i32,
        barometer: f64,
        temperature: f64,
        handedness: i32,
    ) {
        if !self.is_connected() {
            return;
        }
        match self.sender() {
            Some(tx) => {
                let _ = tx.send(RdcOutbound::SessionInfo(SessionInfoParams {
                    ball_type: self.ball_type(),
                    session_type,
                    barometer,
                    temperature,
                    handedness,
                }));
                self.ctx.logger.info(format!(
                    "RDC: SetSessionInfo sync queued (10008, session_type={session_type}, handedness={handedness})"
                ));
            }
            None => self
                .ctx
                .logger
                .warn("RDC: cannot sync session info - no live session task"),
        }
    }

    /// Queue a club sync (`SetGolfClubType` 10021, `{"ClubType": club}`) — the
    /// FW 4.x counterpart of the legacy `MLMClubInfo` (4004) sync (§8.10).
    pub fn sync_club_info(&self, club: &str) {
        if !self.is_connected() {
            return;
        }
        match self.sender() {
            Some(tx) => {
                let _ = tx.send(RdcOutbound::ClubInfo {
                    club: club.to_string(),
                });
                self.ctx.logger.info(format!(
                    "RDC: SetGolfClubType sync queued (10021, club={club})"
                ));
            }
            None => self
                .ctx
                .logger
                .warn("RDC: cannot sync club info - no live session task"),
        }
    }

    /// GAP-05: queue the ordered teardown and wait for the worker task to
    /// finish it (`Disarm` if armed -> `EndSession` retries ->
    /// `DisconnectDevice` 1003 -> `POPOPO`), up to `timeout`.
    pub async fn disconnect_and_wait(&self, timeout: Duration) {
        let Some(tx) = self.sender() else {
            self.mark_disconnected();
            return;
        };

        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        if tx.send(RdcOutbound::Disconnect(Some(done_tx))).is_err() {
            self.mark_disconnected();
            return;
        }

        match tokio::time::timeout(timeout, done_rx).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => self
                .ctx
                .logger
                .warn("RDC: teardown finished but the worker dropped the done signal"),
            Err(_) => {
                // Bump session_id so the timed-out worker cannot tear down a
                // subsequent session when it eventually exits.
                self.session_id.fetch_add(1, Ordering::SeqCst);
                self.ctx.logger.warn(format!(
                    "RDC: teardown did not finish within {timeout:?} - retiring the session anyway"
                ));
            }
        }
        self.mark_disconnected();
    }

    // -- internals -----------------------------------------------------------

    /// Next `CommandNumber`; starts at `COMMAND_NUMBER_START` per socket.
    pub(super) fn next_command_number(&self) -> u32 {
        self.command_seq.fetch_add(1, Ordering::SeqCst)
    }

    pub(super) fn sender(&self) -> Option<UnboundedSender<RdcOutbound>> {
        self.tx.lock().ok().and_then(|guard| guard.clone())
    }

    pub(super) fn is_current_session(&self, sid: u64) -> bool {
        self.session_id.load(Ordering::SeqCst) == sid
    }

    pub(super) fn mark_disconnected(&self) {
        let was_connected = self.connected.swap(false, Ordering::SeqCst);
        self.set_armed(false);
        if let Ok(mut guard) = self.tx.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.telemetry.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.hitting_area.lock() {
            *guard = None;
        }
        self.finish_pending_shot();
        self.ctx.set_native_rhost_connected(false);
        if was_connected {
            self.ctx.set_lm_status("DISCONNECTED");
            self.ctx.logger.info("RDC: session closed");
        }
    }

    /// Store the device ARM state and mirror it into `UiState` so the UI
    /// (alignment pane tilt-stream resumption, camera auto-arm) can react
    /// to `2007` / `2008` / `DeviceParams.State` confirmations.
    ///
    /// Every ARM-state write ends a shot processing: only the shot events
    /// (`9043`/`9004`/`9044`/`9005`, `DeviceParams.State` 5) set the flag
    /// again, right after their own `set_armed(false)`.
    pub(super) fn set_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::SeqCst);
        self.ctx.set_native_armed(armed);
        self.ctx.set_native_processing(false);
    }

    /// Update ARM state only when `sid` is still the active session.
    pub(super) fn set_armed_if_current(&self, sid: u64, armed: bool) {
        if self.is_current_session(sid) {
            self.set_armed(armed);
        }
    }
}
