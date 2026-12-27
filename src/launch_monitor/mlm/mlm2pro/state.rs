//! MLM2PRO-only UI state, kept in the generic `UiState::monitor_state` slot.
//!
//! The driver writes it through [`Mlm2ProContext`], the MLM2PRO windows read it
//! through [`Mlm2ProView`].

use crate::launch_monitor::mlm2pro::alignment::{BallPositionSample, TiltReading};
use crate::state::{SharedContext, UiState};
use crate::video::LiveStreamInfo;
use std::time::Instant;

/// Launch monitor status while the pre-arm alignment gate holds the ARM.
pub const LM_STATUS_ALIGN_UNIT: &str = "CONNECTED, ALIGN YOUR MLM2PRO";
/// [`lm_status`](crate::state::UiState::lm_status) of a connected, disarmed FW
/// 4.x session.
pub const LM_STATUS_CONNECTED: &str = "CONNECTED, DISARMED";

#[derive(Debug, Clone)]
pub struct Mlm2ProState {
    pub native_wifi_ip: String,
    pub native_fw_version: String,
    pub native_rhost_connected: bool,
    /// An MLM2PRO on the V3 firmware is signed in over the LAN (Wi-Fi or
    /// USB): its camera streams and alignment feed are available.
    pub v3_lan_connected: bool,
    /// V3 only: the ball position video popup must stay shut (the session's
    /// desired state is disarmed, or it gave up disarming a unit that keeps
    /// arming itself). Never set on FW 4.x.
    pub v3_popup_blocked: bool,
    /// The FW 6 identity (V3 characteristics next to the 3rd-party ones)
    /// known from the last 3rd-party BLE connect. Read-only: it only drives
    /// the Settings note recommending Wi-Fi or USB for FW 6.
    pub ble_fw6_identity: bool,
    /// Device ARM state per the FW 4.x RDC confirmations (2007 / 2008 /
    /// `DeviceParams.State`).
    pub native_armed: bool,
    /// A shot is processing: triggered (`9043`/`9004`/`9044`/`9005`, or
    /// `DeviceParams.State` 5) until the next arm. The FW 4.x unit tells
    /// nothing about the ball, so only the readiness comes from here.
    pub native_processing: bool,
    /// Set when a disarm was user-initiated; cleared on explicit arm or
    /// disconnect so automatic tilt-stream re-arm never fights user intent.
    pub user_disarmed: bool,
    /// `9000 MLMRTSPStreamStarted` per `MLM2ProCameras` id (RS = 0, GS = 1).
    pub camera_streams: [Option<LiveStreamInfo>; 2],
    /// When the device last stopped each camera's stream (`9001`).
    pub camera_stopped_at: [Option<Instant>; 2],
    /// Per-camera `10009 StartCameraStream` rejection verdict surfaced in the
    /// video tile header.
    pub camera_stream_errors: [Option<String>; 2],
    /// Latest `9053 HittingAreaData` / `9045 BallAlignmentData` tilt sample.
    pub tilt: Option<TiltReading>,
    /// Monotonic counter of accepted tilt samples.
    pub tilt_seq: u64,
    /// When the latest tilt sample arrived (staleness classification).
    pub tilt_updated_at: Option<Instant>,
    /// Latest `9053 HittingAreaData` sample (`BallPositionData` model).
    pub ball_position: Option<BallPositionSample>,
    pub wifi_scan_results: Vec<(String, i32)>,
    pub wifi_scanning: bool,
    /// A simulator ready (OpenConnect `201` or the Pureplay equivalent) that
    /// arrived while the alignment hold dropped it: Start Session arms for it
    /// when that simulator link is still connected.
    pub simulator_ready_dropped: bool,
    /// Hotspot the unit runs in Direct Connect mode, read from `AP_MODE`
    /// (`0x003d`) over BLE. Kept in memory only so the Settings page can show
    /// and copy it: never persisted and never logged.
    pub direct_ap_ssid: String,
    pub direct_ap_phrase: String,
    /// Latest Direct Connect status line for the Settings page.
    pub direct_ap_status: String,
}

impl Mlm2ProState {
    const fn new() -> Self {
        Self {
            native_wifi_ip: String::new(),
            native_fw_version: String::new(),
            native_rhost_connected: false,
            v3_lan_connected: false,
            v3_popup_blocked: false,
            ble_fw6_identity: false,
            native_armed: false,
            native_processing: false,
            simulator_ready_dropped: false,
            user_disarmed: false,
            camera_streams: [None, None],
            camera_stopped_at: [None, None],
            camera_stream_errors: [None, None],
            tilt: None,
            tilt_seq: 0,
            tilt_updated_at: None,
            ball_position: None,
            wifi_scan_results: Vec::new(),
            wifi_scanning: false,
            direct_ap_ssid: String::new(),
            direct_ap_phrase: String::new(),
            direct_ap_status: String::new(),
        }
    }
}

impl Mlm2ProState {
    /// Whether a LAN session that carries the cameras is up: the FW 3.x/4.x
    /// RHost session, or a V3-firmware unit over Wi-Fi or USB.
    pub fn camera_link_connected(&self) -> bool {
        self.native_rhost_connected || self.v3_lan_connected
    }

    /// FW 6 (V3 over LAN): both cameras may run while the unit is armed and
    /// the Alignment window never arms or disarms. FW 4.x (RHost) cannot
    /// stream video while armed (9034), so it keeps the pause-while-armed rule.
    pub fn camera_while_armed_ok(&self) -> bool {
        self.v3_lan_connected && !self.native_rhost_connected
    }
}

impl Default for Mlm2ProState {
    fn default() -> Self {
        Self::new()
    }
}

/// MLM2PRO view of a [`UiState`] snapshot.
pub trait Mlm2ProView {
    /// The initial state if the MLM2PRO driver has not stored anything yet.
    fn mlm2pro(&self) -> &Mlm2ProState;
    fn mlm2pro_mut(&mut self) -> &mut Mlm2ProState;
    /// The FW 4.x session is ready but its automatic ARM is held back until
    /// the user finishes (or bypasses) the alignment.
    ///
    /// Ends on an explicit ARM / Start Session, when the gate is turned off,
    /// or on disconnect. The device reporting itself armed does not end it:
    /// the Shot Vision preview and the tilt refresh arm it while aligning.
    fn awaiting_alignment(&self) -> bool;
}

impl Mlm2ProView for UiState {
    fn mlm2pro(&self) -> &Mlm2ProState {
        static INITIAL: Mlm2ProState = Mlm2ProState::new();
        self.monitor_state.get().unwrap_or(&INITIAL)
    }

    fn mlm2pro_mut(&mut self) -> &mut Mlm2ProState {
        self.monitor_state.get_or_default()
    }

    fn awaiting_alignment(&self) -> bool {
        self.remote_arm_held
    }
}

/// MLM2PRO state updates on the shared context.
pub trait Mlm2ProContext {
    /// Whether a new session must be aligned before it is armed. Always
    /// `false` in `--headless` runs.
    fn alignment_gate_active(&self) -> bool;
    /// Hold the session's automatic ARM and ask the GUI to open the Alignment
    /// window.
    fn begin_alignment_hold(&self);
    /// See [`Mlm2ProView::awaiting_alignment`].
    fn awaiting_alignment(&self) -> bool;
    /// End the alignment hold, returning whether one was active so that only
    /// one caller acts on the release.
    fn take_awaiting_alignment(&self) -> bool;
    fn set_native_wifi_ip(&self, ip: impl Into<String>);
    fn set_native_fw_version(&self, fw: impl Into<String>);
    fn set_native_rhost_connected(&self, connected: bool);
    /// The V3 engine's LAN session (Wi-Fi or USB) for an MLM2PRO came up or
    /// went; going clears the camera, tilt and alignment state like the
    /// RHost session's end does.
    fn set_v3_lan_connected(&self, connected: bool);
    fn set_v3_popup_blocked(&self, blocked: bool);
    /// Mirror the FW 6 identity read from a 3rd-party BLE connect's GATT.
    fn set_ble_fw6_identity(&self, fw6: bool);
    /// Mark a user-initiated disarm so automatic tilt-stream re-arm stays
    /// suppressed until the user explicitly arms or reconnects.
    fn mark_user_disarmed(&self);
    /// Clear the user-initiated disarm flag when the user explicitly arms.
    fn clear_user_disarmed(&self);
    /// Mirror FW 4.x RDC ARM bookkeeping (`2007`/`2008`/`DeviceParams.State`).
    fn set_native_armed(&self, armed: bool);
    /// Mirror the FW 4.x shot processing state: a shot was triggered
    /// (`9043`/`9004`/`9044`/`9005`, `DeviceParams.State` 5) and the unit
    /// has not been armed again.
    fn set_native_processing(&self, processing: bool);
    /// Set or clear the ARM-unconfirmed warning: the driver's ARM ack window
    /// expired without the unit answering. Both surfaces show it through the
    /// shared status table; it clears on any confirmation, on disarm, on
    /// disconnect or on a new session.
    fn set_arm_unconfirmed(&self, unconfirmed: bool);
    /// Lightweight hot-path getter avoiding a full `UiState` snapshot.
    fn has_camera_stream(&self, camera_id: u8) -> bool;
    /// Record one camera's negotiated RTSP stream (`9000 MLMRTSPStreamStarted`).
    fn set_camera_stream(&self, camera_id: u8, info: LiveStreamInfo);
    /// Drop one camera's stream after `9001 MLMRTSPStreamStopped`.
    fn clear_camera_stream(&self, camera_id: u8);
    /// Stamp the moment the device stopped one camera's stream (`9001`).
    fn note_camera_stopped(&self, camera_id: u8, at: Instant);
    /// Record a `10009 StartCameraStream` rejection for one camera.
    fn set_camera_stream_error(&self, camera_id: u8, error: impl Into<String>);
    /// Forget one camera's start rejection (a fresh `9000` or a new request).
    fn clear_camera_stream_error(&self, camera_id: u8);
    /// Store the latest tilt / off-axis sample (`9053` / `9045`).
    fn set_tilt(&self, reading: TiltReading);
    /// Store the latest `9053 HittingAreaData` sample (`BallPositionData`).
    fn set_ball_position(&self, sample: BallPositionSample);
    fn set_wifi_scan_results(&self, results: Vec<(String, i32)>);
    fn set_wifi_scanning(&self, scanning: bool);
    /// Publish the Direct Connect hotspot the unit is running. The phrase is
    /// for the UI's Copy button only: never log it.
    fn set_direct_ap_info(&self, ssid: impl Into<String>, phrase: impl Into<String>);
    /// Latest Direct Connect status line shown on the Settings page.
    fn set_direct_ap_status(&self, status: impl Into<String>);
}

/// Write one camera's slot; unknown camera ids are ignored.
fn set_slot<T>(slots: &mut [Option<T>; 2], camera_id: u8, value: Option<T>) {
    if let Some(slot) = slots.get_mut(usize::from(camera_id)) {
        *slot = value;
    }
}

impl Mlm2ProContext for SharedContext {
    fn alignment_gate_active(&self) -> bool {
        !self.is_headless() && self.read_ui(|ui| ui.settings.video.alignment_gate_enabled)
    }

    fn begin_alignment_hold(&self) {
        self.hold_for_alignment();
        self.set_lm_status(LM_STATUS_ALIGN_UNIT);
    }

    fn awaiting_alignment(&self) -> bool {
        self.remote_arm_held()
    }

    fn take_awaiting_alignment(&self) -> bool {
        self.release_remote_arm()
    }

    fn set_native_wifi_ip(&self, ip: impl Into<String>) {
        self.update_ui(|ui| ui.mlm2pro_mut().native_wifi_ip = ip.into());
    }

    fn set_native_fw_version(&self, fw: impl Into<String>) {
        self.update_ui(|ui| ui.mlm2pro_mut().native_fw_version = fw.into());
    }

    fn set_native_rhost_connected(&self, connected: bool) {
        self.update_ui(|ui| {
            let state = ui.mlm2pro_mut();
            state.native_rhost_connected = connected;
            if !connected {
                state.camera_streams = [None, None];
                state.camera_stream_errors = [None, None];
                state.camera_stopped_at = [None, None];
                state.tilt = None;
                state.tilt_seq = 0;
                state.tilt_updated_at = None;
                state.ball_position = None;
                state.native_armed = false;
                state.native_processing = false;
                state.user_disarmed = false;
                ui.remote_arm_held = false;
                ui.arm_unconfirmed = false;
            }
        });
    }

    fn set_v3_popup_blocked(&self, blocked: bool) {
        self.update_ui(|ui| ui.mlm2pro_mut().v3_popup_blocked = blocked);
    }

    fn set_ble_fw6_identity(&self, fw6: bool) {
        self.update_ui(|ui| ui.mlm2pro_mut().ble_fw6_identity = fw6);
    }

    fn set_v3_lan_connected(&self, connected: bool) {
        self.update_ui(|ui| {
            let state = ui.mlm2pro_mut();
            state.v3_lan_connected = connected;
            if !connected {
                state.camera_streams = [None, None];
                state.camera_stream_errors = [None, None];
                state.camera_stopped_at = [None, None];
                state.tilt = None;
                state.tilt_seq = 0;
                state.tilt_updated_at = None;
                state.ball_position = None;
                state.native_armed = false;
                state.native_processing = false;
                state.user_disarmed = false;
                ui.remote_arm_held = false;
                ui.arm_unconfirmed = false;
            }
        });
    }

    fn mark_user_disarmed(&self) {
        self.update_ui(|ui| ui.mlm2pro_mut().user_disarmed = true);
    }

    fn clear_user_disarmed(&self) {
        self.update_ui(|ui| ui.mlm2pro_mut().user_disarmed = false);
    }

    fn set_native_armed(&self, armed: bool) {
        self.update_ui(|ui| {
            let state = ui.mlm2pro_mut();
            state.native_armed = armed;
            if armed {
                state.user_disarmed = false;
            }
        });
    }

    fn set_native_processing(&self, processing: bool) {
        self.update_ui(|ui| ui.mlm2pro_mut().native_processing = processing);
    }

    fn set_arm_unconfirmed(&self, unconfirmed: bool) {
        self.update_ui(|ui| ui.arm_unconfirmed = unconfirmed);
    }

    fn has_camera_stream(&self, camera_id: u8) -> bool {
        self.read_ui(|ui| {
            ui.mlm2pro()
                .camera_streams
                .get(usize::from(camera_id))
                .is_some_and(Option::is_some)
        })
    }

    fn set_camera_stream(&self, camera_id: u8, info: LiveStreamInfo) {
        self.update_ui(|ui| set_slot(&mut ui.mlm2pro_mut().camera_streams, camera_id, Some(info)));
    }

    fn clear_camera_stream(&self, camera_id: u8) {
        self.update_ui(|ui| set_slot(&mut ui.mlm2pro_mut().camera_streams, camera_id, None));
    }

    fn note_camera_stopped(&self, camera_id: u8, at: Instant) {
        self.update_ui(|ui| set_slot(&mut ui.mlm2pro_mut().camera_stopped_at, camera_id, Some(at)));
    }

    fn set_camera_stream_error(&self, camera_id: u8, error: impl Into<String>) {
        let error = Some(error.into());
        self.update_ui(|ui| set_slot(&mut ui.mlm2pro_mut().camera_stream_errors, camera_id, error));
    }

    fn clear_camera_stream_error(&self, camera_id: u8) {
        self.update_ui(|ui| set_slot(&mut ui.mlm2pro_mut().camera_stream_errors, camera_id, None));
    }

    fn set_tilt(&self, reading: TiltReading) {
        self.update_ui(|ui| {
            let state = ui.mlm2pro_mut();
            state.tilt = Some(reading);
            state.tilt_seq = state.tilt_seq.wrapping_add(1);
            state.tilt_updated_at = Some(Instant::now());
        });
    }

    fn set_ball_position(&self, sample: BallPositionSample) {
        self.update_ui(|ui| ui.mlm2pro_mut().ball_position = Some(sample));
    }

    fn set_wifi_scan_results(&self, results: Vec<(String, i32)>) {
        self.update_ui(|ui| ui.mlm2pro_mut().wifi_scan_results = results);
    }

    fn set_wifi_scanning(&self, scanning: bool) {
        self.update_ui(|ui| ui.mlm2pro_mut().wifi_scanning = scanning);
    }

    fn set_direct_ap_info(&self, ssid: impl Into<String>, phrase: impl Into<String>) {
        self.update_ui(|ui| {
            let state = ui.mlm2pro_mut();
            state.direct_ap_ssid = ssid.into();
            state.direct_ap_phrase = phrase.into();
        });
    }

    fn set_direct_ap_status(&self, status: impl Into<String>) {
        self.update_ui(|ui| ui.mlm2pro_mut().direct_ap_status = status.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdirs::TempDirGuard;

    fn test_ctx(tag: &str) -> (SharedContext, TempDirGuard) {
        let guard = TempDirGuard::new(&format!("device-state-{tag}"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        (
            SharedContext::new_in_dir(guard.path().to_path_buf(), tx),
            guard,
        )
    }

    #[test]
    fn user_disarmed_clears_on_explicit_clear_arm_or_disconnect() {
        let (ctx, _guard) = test_ctx("disarm");
        ctx.mark_user_disarmed();
        assert!(ctx.snapshot().mlm2pro().user_disarmed);

        ctx.clear_user_disarmed();
        assert!(!ctx.snapshot().mlm2pro().user_disarmed);

        ctx.mark_user_disarmed();
        ctx.set_native_armed(true);
        assert!(!ctx.snapshot().mlm2pro().user_disarmed);

        ctx.mark_user_disarmed();
        ctx.set_native_rhost_connected(false);
        assert!(!ctx.snapshot().mlm2pro().user_disarmed);
    }

    #[test]
    fn alignment_hold_prompts_once_and_ends_on_release_or_disconnect() {
        let (ctx, _guard) = test_ctx("align-hold");
        assert!(ctx.alignment_gate_active(), "on by default");
        ctx.update_settings(|s| s.video.alignment_gate_enabled = false);
        assert!(!ctx.alignment_gate_active(), "the user can turn it off");
        ctx.update_settings(|s| s.video.alignment_gate_enabled = true);
        assert!(!ctx.clone().with_headless(true).alignment_gate_active());

        ctx.set_native_rhost_connected(true);
        ctx.begin_alignment_hold();
        let snap = ctx.snapshot();
        assert!(snap.awaiting_alignment() && snap.mlm2pro().native_rhost_connected);
        assert_eq!(snap.alignment_prompt_seq, 1);
        assert_eq!(snap.lm_status, LM_STATUS_ALIGN_UNIT);
        ctx.set_native_armed(false);
        assert!(ctx.awaiting_alignment(), "a disarm report keeps the hold");
        ctx.set_native_armed(true);
        assert!(
            ctx.awaiting_alignment(),
            "a camera preview arming the device keeps the hold"
        );
        assert!(ctx.take_awaiting_alignment());
        assert!(!ctx.take_awaiting_alignment(), "released exactly once");

        ctx.begin_alignment_hold();
        ctx.set_native_rhost_connected(false);
        let snap = ctx.snapshot();
        assert!(!snap.awaiting_alignment());
        assert_eq!(
            snap.alignment_prompt_seq, 2,
            "the sequence survives a disconnect"
        );
    }
}
