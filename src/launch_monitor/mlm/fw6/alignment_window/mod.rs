//! **Alignment & Shot Replays** window — a separate native OS viewport with the
//! pre-session Alignment screen and a post-shot replay tab.
//!
//! Decoding is done entirely by `ffmpeg` subprocesses ([`crate::video`]);
//! this module only moves RGB24 buffers into egui textures, so there is no C
//! library to link against and nothing can break the build.
//!
//! Protocol surface used here (see [`crate::launch_monitor::mlm2pro::alignment`] and
//! [`crate::launch_monitor::mlm::file_transfer`] for the verbatim sources):
//!
//! * `10009` / `10010` `StartCameraStream` / `StopCameraStream`,
//!   `{"CameraId": 0|1}` (`RSCamera` / `GSCamera`).
//! * `9000` `MLMRTSPStreamStarted` -> `{"CameraId","Fps","Height","Url","Width"}`.
//! * `9053` `HittingAreaData` / `9045` `BallAlignmentData` ->
//!   `tiltAngleStatus` + `tiltAngleStatusScore` (degrees).
//! * `9012` `MLMFileReady` -> `{"FileName","Fps","ShotFrame"}`, fetched over
//!   `ZMQFileTransfer` `:64646` and persisted under `shots/`.

mod layout;
pub(crate) mod overlay;
pub(crate) mod pumps;
#[cfg(test)]
mod tests;
mod tiles;
mod wizard;

use crate::launch_monitor::mlm2pro::alignment::{
    tilt_freshness, AlignmentWizard, TiltFreshness, TiltGate, TiltStabilizer, CAMERA_GS, CAMERA_RS,
};
use crate::launch_monitor::mlm2pro::LM_STATUS_CONNECTED;
use crate::launch_monitor::mlm2pro::{Mlm2ProContext, Mlm2ProView};
use crate::launch_monitor::{ArmIntent, MonitorCommand};
use crate::state::{BackendCommand, SharedContext, SimulatorPhase, UiState};
use crate::ui::replay_browser::ReplayBrowser;
use crate::ui::theme;
use crate::ui::window_place::WindowMemory;
use crate::video::FramePump;
use eframe::egui;
use pumps::CameraStartGate;
use std::time::{Duration, Instant};

/// Tilt samples older than this are "stale". FW 4.1.19 normally streams `9053`
/// at ~3 Hz whether armed or not; a re-arm restarts a stream that stalled.
pub const TILT_STALE_AFTER: Duration = Duration::from_secs(4);
/// Cooldown between automatic tilt-stream re-arms.
pub const AUTO_ARM_COOLDOWN: Duration = Duration::from_secs(15);
/// How long the Impact camera, which disarms the device, stays off after a
/// level refresh while waiting for a new tilt sample.
const TILT_REFRESH_HOLD: Duration = Duration::from_secs(5);

/// Which pane of the video window is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoTab {
    /// Pre-session alignment: camera view + unit level + "Start Session".
    Alignment,
    /// Persisted shot clips from the `shots/` folder.
    Replay,
}

/// What [`render`] reports back to the app after drawing one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOutcome {
    Open,
    /// Closed with the Close button or the window X, or the gate was released.
    Closed,
    /// The alignment was finished: close and arm.
    SessionStarted,
}

/// Everything the window owns. Held by `Mlm2ProPanel`, never cloned.
pub struct AlignmentWindowState {
    pub tab: VideoTab,
    /// RS (radar / down-the-line) decoder.
    pub(super) pump_rs: FramePump,
    /// GS (impact) decoder.
    pub(super) pump_gs: FramePump,

    /// Alignment screen state (camera tab, Ball Placement, ring selection).
    pub wizard: AlignmentWizard,
    /// The camera the Alignment screen already auto-requested (`10009`) for the
    /// current connection; an explicit tab click re-requests regardless.
    pub(super) wizard_camera_requested: Option<u8>,
    /// Set once the session was started. The Alignment screen then leaves the
    /// cameras off until the user re-aligns.
    pub session_released: bool,
    /// The window was opened by the pre-arm gate and the session has not been
    /// started yet. Outlives `Mlm2ProView::awaiting_alignment`, which ends when a
    /// Shot Vision preview arms the device.
    pre_arm_gate: bool,
    /// The session was started this frame; consumed by [`render`].
    start_requested: bool,
    /// The gate was released this frame; consumed by [`render`].
    close_requested: bool,
    /// Freeze the tilt readout at the value the session was aligned with.
    pub(super) tilt_gate: TiltGate,
    /// Rate-limited / debounced view of the live tilt feed.
    pub(super) tilt_stab: TiltStabilizer,
    /// Tracks previous connection state for edge-triggered disconnect cleanup.
    was_connected: bool,

    /// When each camera start was requested (drives the RTSP fallback).
    pub(super) rs_requested_at: Option<Instant>,
    pub(super) gs_requested_at: Option<Instant>,
    /// Restart backoff per camera: prevents per-frame `ffmpeg` storms.
    rs_gate: CameraStartGate,
    gs_gate: CameraStartGate,
    /// Last URL each pump was aimed at; a change resets the backoff and UDP retry.
    pub(super) rs_last_url: Option<String>,
    pub(super) gs_last_url: Option<String>,
    /// Edge-detection for "entered Failed" (one `note_failure` per episode).
    pub(super) rs_was_failed: bool,
    pub(super) gs_was_failed: bool,
    /// One UDP fallback attempt per URL / camera request.
    pub(super) rs_udp_tried: bool,
    pub(super) gs_udp_tried: bool,
    /// While the unit is armed the device refuses the camera stream: the
    /// view is stopped instead of retried (index 0 = RS, 1 = GS), and the
    /// tile says so. Disarm brings it back while the window is open.
    pub(super) paused_armed: [bool; 2],
    /// Cooldown for the automatic tilt-stream re-arm.
    last_auto_arm: Option<Instant>,
    /// When a level refresh turned the Impact camera off ([`TILT_REFRESH_HOLD`]).
    tilt_refresh_at: Option<Instant>,

    pub(super) tex_rs: Option<egui::TextureHandle>,
    pub(super) tex_gs: Option<egui::TextureHandle>,
    pub(super) size_rs: [usize; 2],
    pub(super) size_gs: [usize; 2],
    /// Size and rate each live decoder was started with; a change restarts it.
    pub(super) rs_started: (u32, u32, u32),
    pub(super) gs_started: (u32, u32, u32),

    /// Content of the Shot Replays tab.
    replay: ReplayBrowser,
    /// The unit has no Alignment screen (MLM2XPRO): the window is the same
    /// one, with the Shot Replays page only.
    replays_only: bool,
    /// Where the window sits and how big it is, while it is open.
    memory: Option<WindowMemory>,
}

impl Default for AlignmentWindowState {
    fn default() -> Self {
        Self {
            tab: VideoTab::Alignment,
            pump_rs: FramePump::default(),
            pump_gs: FramePump::default(),
            wizard: AlignmentWizard::default(),
            wizard_camera_requested: None,
            session_released: false,
            pre_arm_gate: false,
            start_requested: false,
            close_requested: false,
            tilt_gate: TiltGate::new(),
            tilt_stab: TiltStabilizer::new(),
            was_connected: false,
            rs_requested_at: None,
            gs_requested_at: None,
            rs_gate: CameraStartGate::default(),
            gs_gate: CameraStartGate::default(),
            rs_last_url: None,
            gs_last_url: None,
            rs_was_failed: false,
            gs_was_failed: false,
            rs_udp_tried: false,
            gs_udp_tried: false,
            paused_armed: [false, false],
            last_auto_arm: None,
            tilt_refresh_at: None,
            tex_rs: None,
            tex_gs: None,
            size_rs: [0, 0],
            size_gs: [0, 0],
            rs_started: (0, 0, 0),
            gs_started: (0, 0, 0),
            replay: ReplayBrowser::default(),
            replays_only: false,
            memory: None,
        }
    }
}

impl AlignmentWindowState {
    /// Show or hide the Alignment tab (when the unit is connected over Wi-Fi/USB).
    pub fn set_replays_only(&mut self, replays_only: bool) {
        self.replays_only = replays_only;
        if replays_only {
            self.tab = VideoTab::Replay;
        }
    }

    /// Tear down live RTSP decoders and per-connection state without disturbing
    /// offline shot replay.
    fn stop_live(&mut self) {
        self.pump_rs.stop();
        self.pump_gs.stop();
        self.rs_udp_tried = false;
        self.gs_udp_tried = false;
        self.rs_gate.reset();
        self.gs_gate.reset();
        self.rs_last_url = None;
        self.gs_last_url = None;
        self.rs_was_failed = false;
        self.gs_was_failed = false;
        self.tex_rs = None;
        self.tex_gs = None;
        self.size_rs = [0, 0];
        self.size_gs = [0, 0];
        self.tilt_stab.reset();
        self.wizard = AlignmentWizard::default();
        self.wizard_camera_requested = None;
        self.tilt_refresh_at = None;
    }

    /// Tear every decoder down (window close / app exit).
    pub fn stop_all(&mut self) {
        self.stop_live();
        self.replay.stop();
        self.pre_arm_gate = false;
        self.start_requested = false;
        self.close_requested = false;
    }

    /// Point the Shot Replays page at shot `shot` (the newest with clips for
    /// `None`), play it when `autoplay`, and switch to that page.
    pub fn select_replay(&mut self, shot: Option<&str>, autoplay: bool) {
        self.show_tab(VideoTab::Replay);
        self.replay.select(shot);
        if autoplay {
            self.replay.autoplay();
        }
    }

    /// Stop the replay playback, keeping the shot the page shows.
    pub fn stop_replay(&mut self) {
        self.replay.stop();
    }

    /// The shot the Shot Replays page shows.
    pub fn selected_replay(&self) -> Option<&str> {
        self.replay.selected()
    }

    /// Switch tabs. A replay does not keep playing out of sight.
    pub fn show_tab(&mut self, tab: VideoTab) {
        let tab = if self.replays_only {
            VideoTab::Replay
        } else {
            tab
        };
        if tab != VideoTab::Replay {
            self.replay.pause();
        }
        self.tab = tab;
    }

    /// Edge-triggered disconnect cleanup. Called every frame, window open or
    /// not, so a closed window never carries a released gate or a locked tilt
    /// reading into the next connection.
    pub fn sync_connection(&mut self, connected: bool) {
        if self.was_connected && !connected {
            self.stop_live();
            self.session_released = false;
            self.pre_arm_gate = false;
            self.tilt_gate.unlock();
            self.rs_requested_at = None;
            self.gs_requested_at = None;
        }
        self.was_connected = connected;
    }

    /// Reset the Alignment screen for a session held by the pre-arm gate.
    pub fn begin_alignment_prompt(&mut self) {
        self.stop_live();
        self.show_tab(VideoTab::Alignment);
        self.session_released = false;
        self.tilt_gate.unlock();
        self.last_auto_arm = None;
        self.pre_arm_gate = true;
        self.start_requested = false;
        self.close_requested = false;
    }

    /// Finish the alignment: freeze the tilt reading, release the gate and ask
    /// the app to close the window and arm the device.
    fn start_session(&mut self) {
        self.tilt_gate.lock(self.tilt_stab.shown());
        self.session_released = true;
        self.pre_arm_gate = false;
        self.start_requested = true;
    }

    /// Skip the alignment of a waiting session and ask the app to close the
    /// window. The device stays disarmed, as without the gate.
    fn release_session(&mut self) {
        self.session_released = true;
        self.pre_arm_gate = false;
        self.close_requested = true;
    }

    /// The Alignment page is shown again (window reopened, or the page entered
    /// in the main window). A started session left `session_released` set,
    /// which keeps the cameras off; a reopened page wants its video, so the
    /// camera request is made again (once, for the shown tile).
    ///
    /// FW 6 only (`fw6`: [`Mlm2ProState::camera_while_armed_ok`]). FW 4.x
    /// behaves exactly as before: nothing restarts on reopen, because an
    /// Impact request while armed makes the RDC worker disarm the unit
    /// (`DisarmThenStart`); only the explicit "Re-align" click starts it.
    pub fn prepare_open(&mut self, fw6: bool) {
        if !fw6 {
            return;
        }
        if self.session_released {
            self.realign();
        }
        self.wizard_camera_requested = None;
    }

    /// Go back to aligning after the session was started: unfreeze the level
    /// readout and let the camera start again.
    fn realign(&mut self) {
        self.tilt_gate.unlock();
        self.session_released = false;
        self.wizard_camera_requested = None;
    }

    /// Whether a stalled tilt stream should be re-armed now. Never after a user
    /// disarm, and never on Impact Vision, which needs the device disarmed.
    fn wants_tilt_resume(&self, ui_state: &UiState, freshness: TiltFreshness) -> bool {
        ui_state.settings.video.auto_resume_tilt_stream
            && ui_state.mlm2pro().camera_link_connected()
            && freshness == TiltFreshness::Stale
            && !ui_state.mlm2pro().camera_while_armed_ok()
            && !ui_state.mlm2pro().native_armed
            && !ui_state.mlm2pro().user_disarmed
            && self.tab == VideoTab::Alignment
            && self.wizard.camera != CAMERA_GS
            && !self.session_released
            && self
                .last_auto_arm
                .is_none_or(|t| t.elapsed() >= AUTO_ARM_COOLDOWN)
    }

    /// Arm the device to restart the tilt stream. On Impact Vision the camera is
    /// stopped first and comes back once the level readout is live again.
    fn push_tilt_resume(&mut self, ui_state: &UiState, actions: &mut Vec<MonitorCommand>) {
        if self.camera_is_live(ui_state, CAMERA_GS) {
            actions.push(MonitorCommand::StopCameraStream {
                camera_id: CAMERA_GS,
            });
        }
        if self.wizard.camera == CAMERA_GS {
            self.wizard_camera_requested = None;
            self.tilt_refresh_at = Some(Instant::now());
        }
        // Not `ArmIntent::User`: that would end the alignment hold.
        actions.push(MonitorCommand::Arm(ArmIntent::AlignmentPreview));
    }

    /// Whether the Alignment screen should request its camera now: once per
    /// connection, not mid-session, and not while a level refresh is pending.
    fn wants_camera_start(&self, ui_state: &UiState, freshness: TiltFreshness) -> bool {
        let refreshing = freshness != TiltFreshness::Live
            && self
                .tilt_refresh_at
                .is_some_and(|t| t.elapsed() < TILT_REFRESH_HOLD);
        ui_state.mlm2pro().camera_link_connected()
            && !self.session_released
            && !refreshing
            && self.wizard_camera_requested != Some(self.wizard.camera)
            && !self.camera_is_live(ui_state, self.wizard.camera)
    }

    /// `true` when the device is currently advertising this camera's stream
    /// (`9000 MLMRTSPStreamStarted` live and no `9001` stop). Out-of-range
    /// camera ids safely return `false`.
    pub fn camera_is_live(&self, ui_state: &UiState, camera_id: u8) -> bool {
        pumps::camera_stream(ui_state, camera_id).is_some()
    }

    /// Remember that a camera start was requested so the RTSP fallback timer
    /// can start, clearing backoff and UDP-retry state for that camera.
    pub(super) fn note_camera_request(&mut self, camera_id: u8, at: Instant) {
        match camera_id {
            CAMERA_RS => {
                self.rs_requested_at = Some(at);
                self.rs_gate.reset();
                self.rs_udp_tried = false;
            }
            CAMERA_GS => {
                self.gs_requested_at = Some(at);
                self.gs_gate.reset();
                self.gs_udp_tried = false;
            }
            _ => {}
        }
    }
}

/// The viewport id of the Alignment & Shot Replays window (used to focus it
/// on open from the toolbar).
pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro_alignment_window")
}

/// `true` when the backend asked for an alignment since `last_seq`, which is
/// advanced so every connection opens the window at most once.
pub fn take_alignment_prompt(last_seq: &mut u64, ui_state: &UiState) -> bool {
    let prompted = ui_state.alignment_prompt_seq > *last_seq;
    *last_seq = ui_state.alignment_prompt_seq;
    prompted
}

/// Save the "require alignment" setting and apply it to the current session.
///
/// Turning it off while a session waits for its alignment starts that session:
/// returns `true`, and the caller must [`close`] the window with
/// `start_session` (inside [`render`] this is reported as
/// [`WindowOutcome::SessionStarted`]).
pub fn set_alignment_gate(
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    enabled: bool,
) -> bool {
    let release = !enabled
        && ui_state.mlm2pro().camera_link_connected()
        && (ui_state.awaiting_alignment() || state.pre_arm_gate);
    if release {
        // Claim the hold first so the backend's settings handler does not
        // release it a second time.
        if ctx.take_awaiting_alignment() {
            ctx.set_lm_status(LM_STATUS_CONNECTED);
        }
    }
    ctx.update_settings(move |s| s.video.alignment_gate_enabled = enabled);
    if release {
        state.release_session();
    }
    release
}

/// Tear the window down: stop the decoders and the device's camera streams
/// and end the alignment hold. Starting the session never arms the unit
/// itself: it arms only for a simulator ready that arrived while the hold
/// dropped it and whose link is still connected - the simulator did ask.
pub fn close(ctx: &SharedContext, state: &mut AlignmentWindowState, start_session: bool) {
    state.stop_all();
    ctx.send(MonitorCommand::StopAllCameraStreams);
    if start_session {
        // The hold is over: a simulator ready from now on arms as usual.
        if ctx.take_awaiting_alignment() {
            ctx.set_lm_status(LM_STATUS_CONNECTED);
        }
        let remembered = ctx.take_simulator_ready_dropped();
        let simulator_connected =
            ctx.read_ui(|ui| ui.simulator_link.phase == SimulatorPhase::Connected);
        if remembered && simulator_connected {
            ctx.logger.info(
                "Alignment: Start Session clicked - window closed, arming for the \
                 simulator's earlier ready",
            );
            ctx.send(BackendCommand::MonitorDelayed(MonitorCommand::Arm(
                ArmIntent::Simulator,
            )));
        } else {
            ctx.logger
                .info("Alignment: Start Session clicked - window closed, unit left disarmed");
        }
    }
}

/// Render the window as a separate native OS viewport. Unless it stays
/// [`WindowOutcome::Open`] the caller must [`close`] it.
pub fn render(
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    egui_ctx: &egui::Context,
) -> WindowOutcome {
    let scale_percent = ui_state
        .settings
        .application_settings
        .clamped_ui_scale_percent();

    // The window remembers where the user left it (the setting the per-shot
    // replay window used, now this one's).
    const MIN_SIZE: [f32; 2] = [640.0, 560.0];
    let title = if state.replays_only {
        "Shot Replays"
    } else {
        "Alignment & Shot Replays"
    };
    let memory = state.memory.get_or_insert_with(|| {
        let saved = ui_state.settings.video.replay_window.clone();
        WindowMemory::open(Some(egui_ctx), saved, [1080.0, 760.0], MIN_SIZE)
    });
    let save = |changed: Option<_>| {
        if let Some(geometry) = changed {
            ctx.update_settings(|s| s.video.replay_window = geometry);
        }
    };
    let builder = memory
        .configure(theme::viewport_builder(), egui_ctx.zoom_factor())
        .with_title(title)
        .with_min_inner_size(MIN_SIZE);
    let body_state = &mut *state;
    let still_open = theme::show_window(
        egui_ctx,
        viewport_id(),
        builder,
        scale_percent,
        |vp_ctx, ui| {
            if let Some(memory) = body_state.memory.as_mut() {
                save(memory.track(vp_ctx));
            }
            render_inner(ctx, body_state, ui_state, vp_ctx, ui, false);
        },
    );
    if !still_open {
        if let Some(memory) = state.memory.as_mut() {
            save(memory.close());
        }
        state.memory = None;
    }
    if still_open {
        show_customize(ctx, state, ui_state, egui_ctx, scale_percent);
    }
    take_outcome(state, still_open)
}

/// The Customize popup is its own opaque window over the one that shows the
/// replays (this window, or the main window with the page inside it).
fn show_customize(
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    egui_ctx: &egui::Context,
    scale_percent: u32,
) {
    if let Some(stats) = crate::ui::replay_stats::show_customize_window(
        egui_ctx,
        egui::ViewportId::from_hash_of("mlm2pro_replay_stats_customize_alignment"),
        &ui_state.settings.video.replay_stats,
        state.replay.stats_controls_mut(),
        scale_percent,
    ) {
        ctx.update_settings(|s| s.video.replay_stats = stats);
    }
}

/// What one frame of the content asked for, flags consumed.
fn take_outcome(state: &mut AlignmentWindowState, still_open: bool) -> WindowOutcome {
    let close_requested = std::mem::take(&mut state.close_requested);
    if std::mem::take(&mut state.start_requested) {
        WindowOutcome::SessionStarted
    } else if still_open && !close_requested {
        WindowOutcome::Open
    } else {
        WindowOutcome::Closed
    }
}

/// Draw the window's content inside the main window's central area (`ui`):
/// the same content as [`render`], without its viewport, its Close button
/// and its tab pills (the main window's navigation switches pages). Unless
/// the outcome is [`WindowOutcome::Open`] the caller must [`close`] it.
pub fn draw_embedded(
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    ui: &mut egui::Ui,
) -> WindowOutcome {
    let egui_ctx = ui.ctx().clone();
    render_inner(ctx, state, ui_state, &egui_ctx, ui, true);
    let scale_percent = ui_state
        .settings
        .application_settings
        .clamped_ui_scale_percent();
    show_customize(ctx, state, ui_state, &egui_ctx, scale_percent);
    take_outcome(state, true)
}

/// Which side of a top-bar row a closure draws.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
}

/// One row of the replay window's top bar: `draw` is called for the left
/// side (left to right), then for the right side (right to left). One
/// closure serves both, so both may borrow the window state.
fn bar_row(ui: &mut egui::Ui, mut draw: impl FnMut(&mut egui::Ui, Side)) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), theme::TOOLBAR_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            draw(ui, Side::Left);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                draw(ui, Side::Right)
            });
        },
    );
}

/// The replay window's top bar: its pieces and how they are laid out.
struct TopBar<'a> {
    ctx: &'a SharedContext,
    ui_state: &'a UiState,
    vp_ctx: &'a egui::Context,
    embedded: bool,
    stats_overflow: usize,
}

/// The pieces of the top bar, in the order they give way: A stays on the
/// first row, then B, D and C move down.
#[derive(Clone, Copy, PartialEq, Debug)]
enum BarPlan {
    /// A D ... C B on one row.
    OneRow,
    /// A D ... B, then C on a row of its own.
    CBelow,
    /// A ... B, then D ... C below.
    DcBelow,
    /// A, then D ... C B below (the window's minimum width).
    Stacked,
}

/// The widest plan whose rows all fit `avail`, from the measured widths.
fn bar_plan(avail: f32, gap: f32, a: f32, d: f32, b: f32, c: f32) -> BarPlan {
    let fits = |need: f32| need + 12.0 <= avail;
    if fits(a + d + c + b + 3.0 * gap) {
        BarPlan::OneRow
    } else if fits(a + d + b + 2.0 * gap) {
        BarPlan::CBelow
    } else if fits(a + b + gap) {
        BarPlan::DcBelow
    } else {
        BarPlan::Stacked
    }
}

impl TopBar<'_> {
    fn key(&self, name: &str) -> egui::Id {
        egui::Id::new(("replay_top_bar_width", self.embedded, name))
    }

    fn width_of(&self, name: &str) -> f32 {
        self.vp_ctx
            .data(|d| d.get_temp::<f32>(self.key(name)))
            .unwrap_or(0.0)
    }

    /// Draw one group in a scope and remember its width; a changed width asks
    /// for another frame, which lays the rows out again.
    fn measured(&self, ui: &mut egui::Ui, name: &str, keep: bool, add: impl FnOnce(&mut egui::Ui)) {
        let width = ui.scope(add).response.rect.width();
        if keep {
            let old = self.width_of(name);
            if (old - width).abs() > 0.5 {
                self.vp_ctx
                    .data_mut(|d| d.insert_temp(self.key(name), width));
                self.vp_ctx.request_repaint();
            }
        }
    }

    fn group_a(&self, ui: &mut egui::Ui, state: &mut AlignmentWindowState) {
        let replay = state.tab == VideoTab::Replay;
        self.measured(ui, "a", replay, |ui| {
            if !self.embedded
                && ui
                    .button("Close")
                    .on_hover_text("Close (stops all camera streams)")
                    .clicked()
            {
                self.vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if replay {
                // Shot selection, Older / Newer and Details live here.
                state.replay.render_shot_picker(ui, self.ui_state);
                // The picker's Details button: raise the request to the
                // shell, which opens the shot's details window.
                if let Some(shot_id) = state.replay.take_details_request() {
                    self.ctx.update_ui(|ui| ui.details_request = Some(shot_id));
                }
            }
        });
    }

    fn group_d(&self, ui: &mut egui::Ui, state: &mut AlignmentWindowState) {
        if state.tab == VideoTab::Replay {
            let shots_dir = self.ctx.shots_dir();
            self.measured(ui, "d", true, |ui| {
                state.replay.render_saved_in(ui, &shots_dir);
            });
        }
    }

    fn group_b(&self, ui: &mut egui::Ui, state: &mut AlignmentWindowState) {
        self.measured(ui, "b", true, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tabs = [
                    (VideoTab::Replay, "Shot Replays"),
                    (VideoTab::Alignment, "Alignment"),
                ];
                for (tab, label) in tabs {
                    // Inside the main window the navigation is the tabs.
                    if self.embedded || (state.replays_only && tab == VideoTab::Alignment) {
                        continue;
                    }
                    let active = state.tab == tab;
                    let hover = match tab {
                        VideoTab::Alignment => {
                            "Line up and level your launch monitor before hitting"
                        }
                        VideoTab::Replay => "Watch saved shot videos",
                    };
                    if theme::pill_tab_button(ui, label, active, 32.0)
                        .on_hover_text(hover)
                        .clicked()
                    {
                        state.show_tab(tab);
                    }
                }
            });
        });
    }

    fn group_c(&self, ui: &mut egui::Ui, state: &mut AlignmentWindowState) {
        if state.tab != VideoTab::Replay {
            return;
        }
        self.measured(ui, "c", true, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(stats) = crate::ui::replay_stats::render_controls(
                    ui,
                    &self.ui_state.settings.video.replay_stats,
                    state.replay.stats_controls_mut(),
                    self.stats_overflow,
                ) {
                    self.ctx.update_settings(|s| s.video.replay_stats = stats);
                }
                // The playback menu (video RAM, Lossless), beside the
                // stats controls.
                state.replay.render_playback_menu(ui);
            });
        });
    }

    fn show(&mut self, ui: &mut egui::Ui, state: &mut AlignmentWindowState) {
        let gap = ui.spacing().item_spacing.x;
        let avail = ui.available_width();
        // The widths are those of the Replay page (the widest), so the tabs
        // sit in the same place on both pages.
        let (a, d, b, c) = (
            self.width_of("a"),
            self.width_of("d"),
            self.width_of("b"),
            self.width_of("c"),
        );
        let plan = bar_plan(avail, gap, a, d, b, c);
        let replay = state.tab == VideoTab::Replay;
        match plan {
            BarPlan::OneRow => bar_row(ui, |ui, side| match side {
                Side::Left => {
                    self.group_a(ui, state);
                    self.group_d(ui, state);
                }
                Side::Right => {
                    self.group_b(ui, state);
                    self.group_c(ui, state);
                }
            }),
            BarPlan::CBelow => {
                bar_row(ui, |ui, side| match side {
                    Side::Left => {
                        self.group_a(ui, state);
                        self.group_d(ui, state);
                    }
                    Side::Right => self.group_b(ui, state),
                });
                if replay {
                    bar_row(ui, |ui, side| {
                        if side == Side::Right {
                            self.group_c(ui, state);
                        }
                    });
                }
            }
            BarPlan::DcBelow => {
                bar_row(ui, |ui, side| match side {
                    Side::Left => self.group_a(ui, state),
                    Side::Right => self.group_b(ui, state),
                });
                if replay {
                    bar_row(ui, |ui, side| match side {
                        Side::Left => self.group_d(ui, state),
                        Side::Right => self.group_c(ui, state),
                    });
                }
            }
            BarPlan::Stacked => {
                bar_row(ui, |ui, side| {
                    if side == Side::Left {
                        self.group_a(ui, state);
                    }
                });
                bar_row(ui, |ui, side| match side {
                    Side::Left => self.group_d(ui, state),
                    Side::Right => {
                        self.group_b(ui, state);
                        self.group_c(ui, state);
                    }
                });
            }
        }
    }
}

fn render_inner(
    ctx: &SharedContext,
    state: &mut AlignmentWindowState,
    ui_state: &UiState,
    vp_ctx: &egui::Context,
    ui: &mut egui::Ui,
    embedded: bool,
) {
    let connected = ui_state.mlm2pro().camera_link_connected();

    let mut actions: Vec<MonitorCommand> = Vec::new();

    if connected {
        pumps::sync_live_pumps(state, ui_state);
    }

    // --- tilt feed freshness + auto re-arm ----------------------------------
    let freshness = tilt_freshness(
        ui_state.mlm2pro().tilt_updated_at,
        TILT_STALE_AFTER,
        Instant::now(),
    );
    if !state.replays_only && state.wants_tilt_resume(ui_state, freshness) {
        state.last_auto_arm = Some(Instant::now());
        ctx.logger
            .info("Video: 9053 tilt stream stale (device disarmed) - re-arming to resume it");
        state.push_tilt_resume(ui_state, &mut actions);
    }

    // --- top tab bar --------------------------------------------------------
    // The stats controls and the Compare control sit in this bar, just left
    // of the tabs, and only on the Shot Replays page; the tabs are
    // right-anchored, so they never move between pages. The "+N" is measured
    // at the band's full width, the same width the browser's band packs at —
    // the compare band's while comparing.
    let stats_overflow = if state.tab == VideoTab::Replay && state.replay.comparing() {
        crate::ui::replay_stats::compare_overflow(ui, &ui_state.settings.video.replay_stats)
    } else {
        crate::ui::replay_stats::overflow(ui, &ui_state.settings.video.replay_stats)
    };
    // The bar is four groups: A (Close and the shot picker), D ("Saved in"),
    // B (the tabs) and C (the stats controls and the playback menu). Their
    // widths are measured as drawn (kept for the next frame), and the bar
    // takes as many rows as the window's width needs — never an overlap,
    // never a button painted under another — down to the window's minimum.
    let mut bar = TopBar {
        ctx,
        ui_state,
        vp_ctx,
        embedded,
        stats_overflow,
    };
    bar.show(ui, state);
    ui.separator();

    match state.tab {
        VideoTab::Alignment => {
            wizard::render_alignment(ui, ctx, state, ui_state, &mut actions, freshness)
        }
        VideoTab::Replay => {
            let shots_dir = ctx.shots_dir();
            state.replay.ui(ui, ui_state, &shots_dir);
            if let Some(angle) = state.replay.take_picked() {
                ctx.update_settings(|s| s.video.replay_view = angle);
            }
            if let Some(mode) = state.replay.take_picked_preload() {
                ctx.update_settings(|s| s.video.preload_mode = mode);
            }
            if let Some(lossless) = state.replay.take_picked_lossless() {
                ctx.update_settings(|s| s.video.lossless_compression = lossless);
            }
        }
    }

    if state.start_requested || state.close_requested {
        // `close` queues the stream stop and the ARM; a camera start from this
        // frame must not slip in front of them.
        return;
    }
    for action in actions {
        ctx.send(action);
    }

    // Replays ask for repaints themselves. Repaint at ~15 FPS only while a camera
    // is streaming; when idle on Alignment, tick at 1 Hz to update the level
    // readout's age without spinning the UI loop.
    let pumping = state.pump_rs.is_running() || state.pump_gs.is_running();
    if pumping {
        vp_ctx.request_repaint_after(Duration::from_millis(66));
    } else if state.tab == VideoTab::Alignment && connected {
        vp_ctx.request_repaint_after(Duration::from_secs(1));
    }
}
