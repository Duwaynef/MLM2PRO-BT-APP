//! Native Rust putting tracker window (separate native OS viewport).

use crate::putting_tracker::ball_match::{
    auto_calibrate_sequence, auto_match_ball, BallMatchResult,
};
use crate::putting_tracker::calib::{display_to_tracking, CalibMode, CalibState};
use crate::putting_tracker::{
    shrink_rgba_to, NativePuttingConfig, NativePuttingTracker, TrackerState,
};
use crate::state::SharedContext;
use crate::ui::ball_picker::BallPicker;
use crate::ui::camera_controls::CameraControlsPanel;
use crate::ui::place_controls::{PlaceControls, WindowOptions};
use crate::ui::putting_settings::{self, PanelInput, START_ZONE, TRACK_ZONE};
use crate::ui::theme;
use crate::ui::window_place::{PlacedWindow, SavedPlace};
use eframe::egui;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type CameraScanSlot = Arc<Mutex<Option<Vec<(u32, String)>>>>;

/// Number of recent tracking-size frames fed to [`auto_calibrate_sequence`].
const AUTO_CALIB_FRAMES: usize = 30;

/// What a ball-calibration worker thread measured. `Matched` carries the
/// result in tracking pixels — the draft's own units; `NoFrames` means the
/// tracker had no decoded frames ready for auto-calibration; `NotFound` is a
/// miss (or a panicked measurement, logged as such).
enum BallJobOutcome {
    Matched { result: BallMatchResult, auto: bool },
    NoFrames,
    NotFound { auto: bool },
}

/// A running ball-calibration job's result slot: `None` while the worker runs.
type BallJobSlot = Arc<Mutex<Option<BallJobOutcome>>>;

pub struct PuttingWindowState {
    /// Draft config (what the UI edits).
    pub draft: NativePuttingConfig,
    /// Persistent preview texture handle.
    pub texture: Option<egui::TextureHandle>,
    pub last_tex_size: [usize; 2],
    /// Monotonic frame sequence last uploaded to GPU (avoids redundant uploads).
    pub last_frame_seq: u64,
    /// Available cameras (lazily enumerated off the UI thread).
    pub cameras: Vec<(u32, String)>,
    pub cameras_loaded: bool,
    camera_scan_result: CameraScanSlot,
    camera_scanning: bool,
    /// Auto px/m calibration toggle (`pixels_per_meter <= 0.0` means auto).
    pub calib_auto: bool,
    /// The guided-calibration state: marks in the picture, the entered
    /// distance, the flow. The settings panel drives it; the window draws
    /// the marks and takes the clicks.
    pub calib: CalibState,
    /// Whether the right-side settings panel is visible.
    pub settings_visible: bool,
    pub camera_controls: CameraControlsPanel,
    pub ball_picker: BallPicker,
    /// "Pick Ball (Auto-Match)" is on: the next click in the picture is the ball.
    pub pick_ball: bool,
    /// A ball-calibration job (click pick or auto-calibrate) runs on a worker
    /// thread (far too long for the UI thread): new starts and picture clicks
    /// are ignored while it runs, and `render_inner` polls the result each frame.
    ball_job_running: bool,
    ball_job_result: BallJobSlot,
    /// The tracker's `(session generation, restart count)` when the running job
    /// started: a result is applied only while the camera still runs the same
    /// session and camera, so a stop or restart in between drops it.
    ball_job_stamp: (u64, u64),
    /// The popup's screen, position and size, in the window's settings panel.
    pub place_controls: PlaceControls,
}

impl PuttingWindowState {
    pub fn new(draft: NativePuttingConfig) -> Self {
        let calib_auto = draft.pixels_per_meter <= 0.0;
        Self {
            draft,
            texture: None,
            last_tex_size: [0, 0],
            last_frame_seq: 0,
            cameras: Vec::new(),
            cameras_loaded: false,
            camera_scan_result: Arc::new(Mutex::new(None)),
            camera_scanning: false,
            calib_auto,
            calib: CalibState::new(),
            settings_visible: false,
            camera_controls: CameraControlsPanel::default(),
            ball_picker: BallPicker::default(),
            pick_ball: false,
            ball_job_running: false,
            ball_job_result: Arc::new(Mutex::new(None)),
            ball_job_stamp: (0, 0),
            place_controls: PlaceControls::default(),
        }
    }
}

impl Default for PuttingWindowState {
    fn default() -> Self {
        Self::new(NativePuttingConfig::default())
    }
}

/// Viewport ID of the native putting tracker window (used to focus it from the toolbar).
pub fn putting_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("putting_tracker_window")
}

/// Viewport ID of the borderless video-only putting popup.
pub fn putting_popup_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("putting_tracker_popup")
}

/// The putting popup's place and size, as the Settings page and the Putting
/// window's settings panel show it.
pub const PUTTING_WINDOW: WindowOptions = WindowOptions {
    name: "Putting",
    get: |settings| &settings.putting.popup_place,
    get_mut: |settings| &mut settings.putting.popup_place,
};

/// The popup's opening size and its smallest size, in points.
const POPUP_DEFAULT_SIZE: [f32; 2] = [560.0, 420.0];
const POPUP_MIN_SIZE: [f32; 2] = [320.0, 240.0];

/// The borderless video-only putting popup: the camera picture with the
/// tracking overlays at the chosen place, no configuration controls. It opens
/// when the putter is selected and the auto-open is on — in every layout,
/// Classic included — and closes with the putter, as the full window does.
///
/// The camera is never opened twice: the popup draws the tracker's newest
/// frame, the one the Putting page and the full window draw from as well.
pub struct PuttingPopup {
    window: Option<PlacedWindow>,
    /// The setting the window was opened with.
    opened_for: SavedPlace,
    /// Closed by the app: the next render sends the viewport its Close
    /// command and ends the popup.
    closing: bool,
}

impl PuttingPopup {
    pub fn new() -> Self {
        Self {
            window: None,
            opened_for: SavedPlace::default(),
            closing: false,
        }
    }

    /// Draw the popup. `false` once the user closed the window from outside;
    /// its place is saved when it goes.
    pub fn render(
        &mut self,
        app_ctx: &SharedContext,
        tracker: &Arc<NativePuttingTracker>,
        state: &mut PuttingWindowState,
        egui_ctx: &egui::Context,
    ) -> bool {
        let scale_percent = app_ctx
            .get_settings()
            .application_settings
            .clamped_ui_scale_percent();
        let place = app_ctx.get_settings().putting.popup_place.clone();
        // Another place was picked in the settings: go there.
        if self.opened_for != place && !self.closing {
            self.opened_for = place.clone();
            self.window = None;
        }
        let mut window = self.window.take().unwrap_or_else(|| {
            PlacedWindow::open_borderless(
                egui_ctx,
                "MLM2PRO Putting",
                false,
                place,
                POPUP_DEFAULT_SIZE,
                POPUP_MIN_SIZE,
            )
        });
        let closing = self.closing;
        let builder = window
            .configure(theme::viewport_builder())
            .with_min_inner_size(POPUP_MIN_SIZE);
        let still_open = theme::show_window(
            egui_ctx,
            putting_popup_viewport_id(),
            builder,
            scale_percent,
            |vp_ctx, ui| {
                if closing {
                    // Closing from inside the viewport's own pass is what
                    // makes the native window go; the viewport is no longer
                    // drawn after this frame.
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                window.track(vp_ctx);
                // Up to the edges of the window, past the margin of its panel:
                // the picture fills the borderless window, and there is
                // nothing else in it — no controls, no configuration.
                let area = vp_ctx.screen_rect();
                let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
                ui.set_clip_rect(area);
                ui.painter()
                    .rect_filled(area, 0.0, theme::video_bg(&theme::Palette::of(vp_ctx)));
                let mut snap = tracker.snapshot();
                snap.running |= tracker.is_running();
                draw_camera_view(app_ctx, tracker, state, vp_ctx, &mut ui, &snap, false);
            },
        );
        if closing {
            self.window = None;
            return false;
        }
        self.window = Some(window);
        if !still_open {
            self.save_drag(app_ctx);
            self.window = None;
        }
        still_open
    }

    /// Close the popup, saving where the user dragged it to. Returns `true`
    /// when the popup was drawn: egui drops a viewport that is simply not
    /// drawn any more together with its pending commands, so the owner keeps
    /// the popup for one more [`render`](Self::render), which sends the
    /// viewport its own `ViewportCommand::Close` from inside and ends it. A
    /// popup that never drew needs nothing (the command would create an empty
    /// window for an id that does not exist yet).
    pub fn close(&mut self, app_ctx: &SharedContext) -> bool {
        self.save_drag(app_ctx);
        app_ctx.logger.info("Putting popup: window closed");
        if self.window.is_some() {
            self.closing = true;
            true
        } else {
            false
        }
    }

    /// Tests read where the popup window was placed, in desktop units.
    #[cfg(test)]
    pub fn shape_for_test(&self) -> Option<(Option<egui::Pos2>, egui::Vec2)> {
        self.window.as_ref().map(|w| w.shape_for_test())
    }

    fn save_drag(&mut self, app_ctx: &SharedContext) {
        if let Some(place) = self.window.as_mut().and_then(|w| w.close()) {
            app_ctx.update_settings(|s| s.putting.popup_place = place);
        }
    }
}

impl Default for PuttingPopup {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders the separate putting-tracker viewport. Returns `false` when the
/// user closed the window (caller should clear `show_putting_window`).
pub fn render(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &mut PuttingWindowState,
    scale_percent: u32,
    egui_ctx: &egui::Context,
) -> bool {
    theme::show_secondary_window(
        egui_ctx,
        putting_viewport_id(),
        "MLM2PRO Putting Tracker",
        [1180.0, 720.0],
        [640.0, 400.0],
        scale_percent,
        |vp_ctx, ui| {
            draw_content(app_ctx, tracker, state, vp_ctx, ui);
        },
    )
}

/// The putting tracker's content (preview, HUD, settings panel) in `ui`: the
/// window's body, or the Putting page of the main window. The caller makes
/// sure only one of them draws it.
pub fn draw_content(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &mut PuttingWindowState,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    render_inner(app_ctx, tracker, state, ctx, ui);
}

/// Start the camera with the settings of the window, unless it runs already.
pub fn start_camera(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &PuttingWindowState,
) {
    if tracker.is_running() {
        return;
    }
    // Enable Webcam Putting is the master switch: with it off no camera starts.
    if !super::putting_master_on(app_ctx) {
        return;
    }
    let ctx = app_ctx.clone();
    let tracker_for_cb = Arc::clone(tracker);
    let on_shot: crate::putting_tracker::ShotCallback = Arc::new(move |putt| {
        ctx.send(crate::state::BackendCommand::SubmitNativePutt {
            putt,
            bypass_club_check: tracker_for_cb.bypass_club_check(),
        });
    });
    // The session starts with the lock in force if a Pureplay simulator is
    // already active; the window's render keeps it in step from here on.
    tracker.set_pureplay_active(app_ctx.pureplay_simulator_active());
    tracker.start(state.draft.clone(), on_shot);
}

fn start_camera_scan(state: &mut PuttingWindowState, repaint_ctx: &egui::Context) {
    if state.camera_scanning {
        return;
    }
    state.camera_scanning = true;
    let slot = Arc::clone(&state.camera_scan_result);
    let ctx = repaint_ctx.clone();
    let res = std::thread::Builder::new()
        .name("putting-cam-scan".into())
        .spawn(move || {
            let list = NativePuttingTracker::list_cameras();
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(list);
            ctx.request_repaint();
        });
    if res.is_err() {
        state.camera_scanning = false;
        state.cameras_loaded = true;
    }
}

fn render_inner(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &mut PuttingWindowState,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    // The Pureplay speed lock follows the app state live: the tracker reads
    // this every frame, so connecting or disconnecting a Pureplay simulator
    // changes the next putt's speed without a restart.
    tracker.set_pureplay_active(app_ctx.pureplay_simulator_active());
    // Poll async camera enumeration result without blocking the UI thread.
    if state.camera_scanning {
        let finished = state
            .camera_scan_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(list) = finished {
            state.cameras = list;
            state.cameras_loaded = true;
            state.camera_scanning = false;
        }
    } else if !state.cameras_loaded {
        start_camera_scan(state, ctx);
    }

    // Poll a ball-calibration worker thread the same way: apply its match to
    // the draft when it lands, and keep repainting until it does.
    let mut pick_applied = false;
    if state.ball_job_running {
        let finished = state
            .ball_job_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(outcome) = finished {
            state.ball_job_running = false;
            // The job measured frames of the session and camera it started
            // on; a stop or a camera restart in between makes them stale.
            let current = ball_job_result_is_current(tracker, state);
            if !current {
                app_ctx.show_snackbar(
                    "Camera stopped or restarted — ball measurement discarded.",
                    4,
                );
            }
            if current {
                match outcome {
                    BallJobOutcome::Matched { result, auto } => {
                        // The match is already in tracking pixels — the
                        // draft's own units — so there is no rescale.
                        result.apply(&mut state.draft, 1.0);
                        state.pick_ball = false;
                        pick_applied = true;
                        let msg = if auto {
                            format!(
                                "Auto-calibrated ball (~{:.0} px) — fine-tune below if needed",
                                result.radius_px
                            )
                        } else {
                            format!(
                                "Matched ball (~{:.0} px) — fine-tune below if needed",
                                result.radius_px
                            )
                        };
                        app_ctx.show_snackbar(msg, 4);
                    }
                    BallJobOutcome::NoFrames => app_ctx.show_snackbar(
                        "No camera frames available yet — wait a moment and try again.",
                        4,
                    ),
                    BallJobOutcome::NotFound { auto: true } => app_ctx
                        .show_snackbar("No ball found — place one ball in view and try again.", 4),
                    BallJobOutcome::NotFound { auto: false } => app_ctx.show_snackbar(
                        "No ball found there — click the middle of the ball and try again.",
                        4,
                    ),
                }
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    let mut snap = tracker.snapshot();
    // Already while the camera is being opened.
    snap.running |= tracker.is_running();
    if snap.running {
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    let running = snap.running;
    if state.camera_controls.sync(app_ctx, &mut state.draft, &snap) {
        app_ctx
            .logger
            .info("Putting camera: restarting its stream for a changed camera setting");
        tracker.restart_camera();
    }
    let mut cfg_changed = false;
    let mut start_clicked = false;
    let mut stop_clicked = false;
    let mut refresh_cameras = false;
    let mut auto_calibrate_clicked = false;

    // ------------------------------------------------------------------
    // Right settings panel (collapsible via the HUD toggle)
    // ------------------------------------------------------------------
    if state.settings_visible {
        let frame = egui::Frame::new()
            .fill(theme::panel_fill(ctx))
            .inner_margin(egui::Margin::symmetric(10, 2));
        let out = egui::SidePanel::right("putting_cfg_panel")
            .resizable(true)
            // Narrow windows leave the camera picture and the HUD what is
            // left of the panel: the panel opens at its narrowest there,
            // and the user can still drag it wider.
            .default_width(if ui.available_width() < 900.0 {
                340.0
            } else {
                400.0
            })
            .width_range(340.0..=560.0)
            .frame(frame)
            .show_inside(ui, |ui| {
                let input = PanelInput {
                    ctx: app_ctx,
                    cfg: &mut state.draft,
                    controls: &mut state.camera_controls,
                    calib_auto: &mut state.calib_auto,
                    calib: &mut state.calib,
                    ball_picker: &mut state.ball_picker,
                    pick_ball: &mut state.pick_ball,
                    ball_job_running: state.ball_job_running,
                    snap: &snap,
                    cameras: (!state.camera_scanning).then_some(&state.cameras[..]),
                    // The popup's place and size are rows of the panel's own
                    // flow, drawn inside its scroll area with the sections.
                    place_controls: Some(&mut state.place_controls),
                    place_window: Some(&PUTTING_WINDOW),
                };
                putting_settings::show(ui, input)
            })
            .inner;
        cfg_changed = out.changed;
        refresh_cameras = out.refresh_cameras;
        auto_calibrate_clicked = out.auto_calibrate;
        if out.save {
            let draft = state.draft.clone();
            app_ctx.update_settings(|s| s.putting.native_putting = draft);
            app_ctx.show_snackbar("Putting tracker settings saved.", 2);
        }
        if out.revert {
            let saved = app_ctx.get_settings().putting.native_putting;
            state.camera_controls.revert(&state.draft, &saved);
            state.calib_auto = saved.pixels_per_meter <= 0.0;
            state.draft = saved;
            state.calib.reset();
            state.ball_picker = BallPicker::default();
            state.pick_ball = false;
            cfg_changed = true;
        }
    }

    if refresh_cameras {
        start_camera_scan(state, ctx);
    }
    if auto_calibrate_clicked {
        start_auto_calibrate(app_ctx, tracker, state, ctx);
    }

    // ------------------------------------------------------------------
    // Left/main pane: bottom HUD + preview
    // ------------------------------------------------------------------
    // The HUD sits beside the settings panel while it is open, so its room
    // is what is left of the window. Widgets are placed in sequence with an
    // explicit spacer between them — never a right-to-left group that
    // overflows backwards over what precedes it — and the readouts are one
    // truncating label, so nothing paints over anything at any width: one
    // row when the controls and a readout all fit beside each other, two
    // rows — controls over readouts — when only the controls fit, and three
    // when even the controls do not (the panel then clips what overflows
    // instead of overlapping it).
    let hud_room = ui.available_width();
    let toggle_w = if hud_room < 420.0 { 120.0 } else { 164.0 };
    // The right-hand group at its widest: the toggle, the ball radius and
    // the rate ("r = 123.4 px" and "240 fps" together are under 150).
    let readout_group_w = toggle_w + 150.0;
    let one_row = hud_room >= 130.0 + readout_group_w + 48.0 + 2.0 * ui.spacing().item_spacing.x;
    let controls_row = hud_room >= 130.0 + toggle_w + 8.0;
    let hud_h = if one_row {
        46.0
    } else if controls_row {
        84.0
    } else {
        118.0
    };
    egui::TopBottomPanel::bottom("putting_hud")
        .exact_height(hud_h)
        .show_inside(ui, |ui| {
            let mut hide_clicked = false;
            let mut toggle = |ui: &mut egui::Ui| {
                let label = if state.settings_visible {
                    "Hide Settings >>"
                } else {
                    "<< Show Settings"
                };
                let w = toggle_w.min(ui.available_width().max(40.0));
                if ui
                    .add_sized(egui::vec2(w, 34.0), egui::Button::new(label))
                    .clicked()
                {
                    hide_clicked = true;
                }
            };
            let mut camera_clicked = false;
            let mut camera_button = |ui: &mut egui::Ui| {
                let label = if running {
                    "Stop Camera"
                } else {
                    "Start Camera"
                };
                let w = 130.0_f32.min(ui.available_width().max(60.0));
                if ui
                    .add_sized(egui::vec2(w, 34.0), egui::Button::new(label))
                    .clicked()
                {
                    camera_clicked = true;
                }
            };
            // The state, the last putt and the rate as one truncating line:
            // two truncating labels side by side would each claim the whole
            // remainder and paint over one another.
            let readouts = |ui: &mut egui::Ui| {
                let mut text = state_badge(&snap.state, running).to_string();
                if let Some((speed, hla)) = snap.last_putt {
                    text.push_str(&format!("   Last: {speed:.1} mph  {hla:+.1}°"));
                }
                if let Some(r) = snap.detected_ball.as_ref().map(|b| b.radius_px) {
                    text.push_str(&format!("   r = {r:.1} px"));
                }
                text.push_str(&format!("   {:.0} fps", snap.fps));
                ui.separator();
                ui.add(egui::Label::new(text).truncate());
            };
            if one_row {
                ui.horizontal_centered(|ui| {
                    camera_button(ui);
                    // The middle takes exactly what is left of the row after
                    // the camera button and the right-hand group.
                    ui.horizontal(|ui| {
                        let middle = (ui.available_width() - readout_group_w - 8.0).max(0.0);
                        ui.set_width(middle);
                        let mut text = state_badge(&snap.state, running).to_string();
                        if let Some((speed, hla)) = snap.last_putt {
                            text.push_str(&format!("   Last: {speed:.1} mph  {hla:+.1}°"));
                        }
                        ui.separator();
                        ui.add(egui::Label::new(text).truncate());
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.set_width(readout_group_w);
                        toggle(ui);
                        if let Some(r) = snap.detected_ball.as_ref().map(|b| b.radius_px) {
                            ui.monospace(format!("r = {r:.1} px"));
                        }
                        ui.monospace(format!("{:.0} fps", snap.fps));
                    });
                });
            } else {
                ui.vertical(|ui| {
                    // The controls row: the camera button, then the toggle at
                    // the row's end when it fits beside it, on a row of its
                    // own when it does not.
                    let mut toggle_alone = true;
                    ui.horizontal(|ui| {
                        camera_button(ui);
                        let gap = ui.available_width() - toggle_w;
                        if gap >= 8.0 {
                            ui.allocate_response(egui::vec2(gap, 1.0), egui::Sense::hover());
                            toggle(ui);
                            toggle_alone = false;
                        }
                    });
                    if toggle_alone {
                        ui.horizontal(|ui| {
                            toggle(ui);
                        });
                    }
                    readouts(ui);
                });
            }
            if hide_clicked {
                state.settings_visible = !state.settings_visible;
            }
            if camera_clicked {
                if running {
                    stop_clicked = true;
                } else {
                    start_clicked = true;
                }
            }
        });

    // The camera picture with its overlays: the window's body, the Putting
    // page and the borderless popup all draw it from the one camera.
    draw_camera_view(app_ctx, tracker, state, ctx, ui, &snap, true);

    // ------------------------------------------------------------------
    // Act on buttons (after panels, to avoid borrow conflicts)
    // ------------------------------------------------------------------
    if start_clicked {
        start_camera(app_ctx, tracker, state);
    }
    if stop_clicked {
        tracker.stop_nonblocking();
        state.camera_controls.close();
    }
    if (cfg_changed || pick_applied) && tracker.is_running() {
        tracker.update_config(state.draft.clone());
    }
}

/// The camera picture with its tracking overlays — zones, trail, ball,
/// ignored blobs and errors — contain-fit in `ui`. The preview window, the
/// Putting page and the borderless popup all draw it from the tracker's
/// newest frame, so the camera runs once for all of them.
///
/// `interactive` adds what only a configured view takes: the calibration
/// clicks and their marks, and the ball picking. The popup draws the view
/// without them.
fn draw_camera_view(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &mut PuttingWindowState,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    snap: &crate::putting_tracker::TrackerSnapshot,
    interactive: bool,
) {
    // Preview area. While calibrating it takes clicks: a click lands in the
    // tracking picture — the same pixel space the tracker measures in.
    let calibrating = interactive && state.calib.mode != CalibMode::Off;
    // Calibration marks win over picking the ball.
    let picking = interactive && state.pick_ball && !calibrating;
    let response = ui.allocate_rect(
        ui.available_rect_before_wrap(),
        if calibrating || picking {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let rect = response.rect;

    let w = snap.width as usize;
    let h = snap.height as usize;
    let expected_len = w.saturating_mul(h).saturating_mul(4);

    if calibrating && response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let local = (pos.x - rect.min.x, pos.y - rect.min.y);
            let tracking = (snap.tracking_size.0, snap.tracking_size.1);
            if let Some(pt) = display_to_tracking(
                local,
                (rect.width(), rect.height()),
                (w as f32, h as f32),
                tracking,
            ) {
                state.calib.add_mark(pt, tracking);
                // The distance controls live in the settings panel: make
                // sure it is there when both marks are in.
                if state.calib.mode == CalibMode::Enter && !state.settings_visible {
                    state.settings_visible = true;
                }
            }
        }
    }

    if picking {
        if response.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        // Clicks while a measurement runs are ignored: one job at a time.
        if response.clicked() && !state.ball_job_running {
            if let Some(pos) = response.interact_pointer_pos() {
                pick_ball_at(app_ctx, tracker, state, snap, rect, pos, ctx);
            }
        }
    }

    if w == 0 || h == 0 || snap.rgba.len() != expected_len {
        ui.painter()
            .rect_filled(rect, 0.0, theme::video_bg(&theme::Palette::of(ui.ctx())));
        let msg = if let Some(err) = &snap.error {
            err.as_str()
        } else if snap.running {
            "Starting camera..."
        } else {
            "Camera stopped -- press Start Camera"
        };
        let text = ui.painter().layout(
            msg.to_string(),
            egui::FontId::proportional(20.0),
            theme::video_dim_text(),
            (rect.width() - 40.0).max(100.0),
        );
        let at = rect.center() - text.size() / 2.0;
        ui.painter_at(rect)
            .galley(at, text, theme::video_dim_text());
    } else {
        // Upload to GPU only when a new frame sequence or dimension arrives.
        let needs_upload = state.texture.is_none()
            || state.last_tex_size != [w, h]
            || snap.frame_seq != state.last_frame_seq;
        if needs_upload {
            let color_image =
                egui::ColorImage::from_rgba_unmultiplied([w, h], snap.rgba.as_slice());
            match &mut state.texture {
                Some(tex) if state.last_tex_size == [w, h] => {
                    tex.set(color_image, tex_tuning());
                }
                slot => {
                    *slot = Some(ctx.load_texture("putting_preview", color_image, tex_tuning()));
                    state.last_tex_size = [w, h];
                }
            }
            state.last_frame_seq = snap.frame_seq;
        }

        if let Some(tex) = state.texture.as_ref() {
            // Contain-fit rect preserving aspect ratio.
            let scale = (rect.width() / w as f32).min(rect.height() / h as f32);
            let disp_w = w as f32 * scale;
            let disp_h = h as f32 * scale;
            let to_disp = egui::Pos2 {
                x: rect.center().x - disp_w / 2.0,
                y: rect.center().y - disp_h / 2.0,
            };
            let map_x = |x: f32| to_disp.x + x * scale;
            let map_y = |y: f32| to_disp.y + y * scale;
            // Ball and trail are measured in a smaller picture than the preview.
            let tracked = disp_h / snap.tracking_size.1.max(1.0);
            let map_tracked =
                |x: f32, y: f32| egui::pos2(to_disp.x + x * tracked, to_disp.y + y * tracked);

            ui.painter().image(
                tex.id(),
                egui::Rect::from_min_size(to_disp, egui::vec2(disp_w, disp_h)),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                theme::image_tint(),
            );

            // Overlays
            let painter = ui.painter_at(rect);
            let roi_y0 = map_y(cfg_frac(state.draft.roi_y_min) * h as f32);
            let roi_y1 = map_y(cfg_frac(state.draft.roi_y_max) * h as f32);

            // Track zone (cyan) & start zone (green)
            let tz_x0 = map_x(cfg_frac(state.draft.track_zone_x_min) * w as f32);
            let tz_x1 = map_x(cfg_frac(state.draft.track_zone_x_max) * w as f32);
            painter.rect_stroke(
                egui::Rect::from_two_pos(egui::pos2(tz_x0, roi_y0), egui::pos2(tz_x1, roi_y1)),
                0.0,
                egui::Stroke::new(1.5_f32, TRACK_ZONE),
                egui::StrokeKind::Inside,
            );
            let sz_x0 = map_x(cfg_frac(state.draft.start_zone_x_min) * w as f32);
            let sz_x1 = map_x(cfg_frac(state.draft.start_zone_x_max) * w as f32);
            painter.rect_filled(
                egui::Rect::from_two_pos(egui::pos2(sz_x0, roi_y0), egui::pos2(sz_x1, roi_y1)),
                0.0,
                // The start zone's own tint over the camera picture.
                theme::putting_start_zone_fill(),
            );
            painter.rect_stroke(
                egui::Rect::from_two_pos(egui::pos2(sz_x0, roi_y0), egui::pos2(sz_x1, roi_y1)),
                0.0,
                egui::Stroke::new(1.5_f32, START_ZONE),
                egui::StrokeKind::Inside,
            );

            // Trail
            if snap.trail.len() >= 2 {
                let pts: Vec<egui::Pos2> = snap
                    .trail
                    .iter()
                    .map(|(x, y)| map_tracked(*x, *y))
                    .collect();
                painter.add(egui::Shape::dashed_line(
                    &pts,
                    egui::Stroke::new(2.0_f32, theme::PUTTING_TRAIL),
                    6.0_f32,
                    4.0_f32,
                ));
            }

            // Detected ball
            if let Some(ball) = snap.detected_ball {
                let c = map_tracked(ball.cx, ball.cy);
                painter.circle_stroke(
                    c,
                    (ball.radius_px * tracked).max(4.0),
                    egui::Stroke::new(2.0_f32, theme::PUTTING_BALL_RING),
                );
                let r = (ball.radius_px * tracked).max(6.0) + 3.0;
                painter.line_segment(
                    [egui::pos2(c.x - r, c.y), egui::pos2(c.x + r, c.y)],
                    egui::Stroke::new(1.0_f32, theme::PUTTING_BALL_CROSS),
                );
                painter.line_segment(
                    [egui::pos2(c.x, c.y - r), egui::pos2(c.x, c.y + r)],
                    egui::Stroke::new(1.0_f32, theme::PUTTING_BALL_CROSS),
                );
            }

            // Something like a ball: say why it does not count.
            if let Some(blob) = &snap.ignored_ball {
                let c = map_tracked(blob.cx, blob.cy);
                let r = (blob.radius_px * tracked).max(6.0) + 3.0;
                painter.circle_stroke(c, r, egui::Stroke::new(2.0_f32, IGNORED));
                let text = painter.layout_no_wrap(
                    format!("Ignored, {}", blob.reason),
                    egui::FontId::proportional(15.0),
                    IGNORED,
                );
                let x = (c.x - text.size().x / 2.0)
                    .min(to_disp.x + disp_w - text.size().x - 8.0)
                    .max(to_disp.x + 8.0);
                let at = egui::pos2(x, c.y + r + 6.0);
                let back = egui::Rect::from_min_size(at, text.size()).expand(4.0);
                painter.rect_filled(back, 4.0, theme::video_scrim(190));
                painter.galley(at, text, IGNORED);
            }

            // Error banner
            if let Some(err) = &snap.error {
                painter.text(
                    egui::pos2(to_disp.x + 8.0, to_disp.y + 34.0),
                    egui::Align2::LEFT_TOP,
                    err,
                    egui::FontId::proportional(16.0),
                    theme::Palette::of(ui.ctx()).error,
                );
            }

            if picking || state.ball_job_running {
                let hint = if state.ball_job_running {
                    "Measuring the ball…"
                } else {
                    "Click directly on the ball in the camera view"
                };
                let text = painter.layout(
                    hint.to_string(),
                    egui::FontId::proportional(16.0),
                    theme::video_text(),
                    (disp_w - 24.0).max(120.0),
                );
                let at = egui::pos2(to_disp.x + (disp_w - text.size().x) / 2.0, to_disp.y + 8.0);
                let back = egui::Rect::from_min_size(at, text.size()).expand(5.0);
                painter.rect_filled(back, 4.0, theme::video_scrim(190));
                painter.galley(at, text, theme::video_text());
            }

            // Guided calibration: the marks, the line between them and its
            // pixel distance, and what to do next. The marks live in the
            // tracking picture; map_tracked puts them on screen.
            if calibrating {
                // The guided-calibration marks: the theme owns them.
                const CALIB: egui::Color32 = theme::PUTTING_CALIB_MARKS;
                if let Some(a) = state.calib.mark_a {
                    let ca = map_tracked(a.0, a.1);
                    painter.circle_stroke(ca, 8.0, egui::Stroke::new(2.0_f32, CALIB));
                    painter.line_segment(
                        [egui::pos2(ca.x - 11.0, ca.y), egui::pos2(ca.x + 11.0, ca.y)],
                        egui::Stroke::new(1.5_f32, CALIB),
                    );
                    painter.line_segment(
                        [egui::pos2(ca.x, ca.y - 11.0), egui::pos2(ca.x, ca.y + 11.0)],
                        egui::Stroke::new(1.5_f32, CALIB),
                    );
                }
                if let (Some(a), Some(b)) = (state.calib.mark_a, state.calib.mark_b) {
                    let ca = map_tracked(a.0, a.1);
                    let cb = map_tracked(b.0, b.1);
                    painter.line_segment([ca, cb], egui::Stroke::new(1.5_f32, CALIB));
                    if let Some(px) = state.calib.mark_distance_px() {
                        let mid = egui::pos2((ca.x + cb.x) / 2.0, (ca.y + cb.y) / 2.0);
                        let text = painter.layout_no_wrap(
                            format!("{px:.0} px"),
                            egui::FontId::proportional(15.0),
                            CALIB,
                        );
                        let at = mid - text.size() / 2.0;
                        let back = egui::Rect::from_min_size(at, text.size()).expand(3.0);
                        painter.rect_filled(back, 3.0, theme::video_scrim(190));
                        painter.galley(at, text, CALIB);
                    }
                }
                let hint = match state.calib.mode {
                    CalibMode::PickA => Some("Click the first mark in the picture"),
                    CalibMode::PickB => Some("Click the second mark in the picture"),
                    CalibMode::Enter => {
                        Some("Marks set — enter the real distance in the settings panel")
                    }
                    CalibMode::Off => None,
                };
                if let Some(hint) = hint {
                    let text = painter.layout(
                        hint.to_string(),
                        egui::FontId::proportional(16.0),
                        theme::video_text(),
                        (disp_w - 24.0).max(120.0),
                    );
                    let at =
                        egui::pos2(to_disp.x + (disp_w - text.size().x) / 2.0, to_disp.y + 8.0);
                    let back = egui::Rect::from_min_size(at, text.size()).expand(5.0);
                    painter.rect_filled(back, 4.0, theme::video_scrim(190));
                    painter.galley(at, text, theme::video_text());
                }
            }
        }
    }
}

/// Whether a finished ball job still measures the session and camera it
/// started on: the camera runs and its `(generation, restarts)` stamp is the
/// one stored when the job began. A stop or a camera restart in between makes
/// the job's frames stale, and its result is dropped.
fn ball_job_result_is_current(tracker: &NativePuttingTracker, state: &PuttingWindowState) -> bool {
    tracker.is_running() && tracker.session_stamp() == state.ball_job_stamp
}

/// Runs one ball-calibration job on a background thread under `crash::guard`.
/// At most one job runs at a time; `render_inner` polls `state.ball_job_result`.
fn spawn_ball_job(
    state: &mut PuttingWindowState,
    ctx: &egui::Context,
    stamp: (u64, u64),
    name: &'static str,
    panic_msg: &'static str,
    miss: BallJobOutcome,
    work: impl FnOnce() -> BallJobOutcome + Send + 'static,
) {
    if state.ball_job_running {
        return;
    }
    state.ball_job_running = true;
    state.ball_job_stamp = stamp;
    let slot = Arc::clone(&state.ball_job_result);
    let repaint = ctx.clone();
    let res = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let outcome = crate::crash::guard(work).unwrap_or_else(|_| {
                crate::crash::log_warning(panic_msg);
                miss
            });
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
            repaint.request_repaint();
        });
    if res.is_err() {
        state.ball_job_running = false;
    }
}

/// Starts zero-input automatic ball calibration across the tracker's latest
/// tracking-size frames on a worker thread.
fn start_auto_calibrate(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &mut PuttingWindowState,
    ctx: &egui::Context,
) {
    if !tracker.is_running() {
        app_ctx.show_snackbar("Start the camera first, then try Auto-Calibrate.", 3);
        return;
    }
    let stamp = tracker.session_stamp();
    let tracker = Arc::clone(tracker);
    let cfg = state.draft.clone();
    spawn_ball_job(
        state,
        ctx,
        stamp,
        "putting-auto-calib",
        "Auto-calibrate panicked; treated as no ball found.",
        BallJobOutcome::NotFound { auto: true },
        move || {
            let (frames, w, h) = tracker.recent_tracking_frames(AUTO_CALIB_FRAMES);
            if frames.is_empty() || w == 0 || h == 0 {
                return BallJobOutcome::NoFrames;
            }
            let slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
            match auto_calibrate_sequence(&slices, w, h, &cfg) {
                Some(found) => BallJobOutcome::Matched {
                    result: found.ball,
                    auto: true,
                },
                None => BallJobOutcome::NotFound { auto: true },
            }
        },
    );
}

/// A click while picking the ball: the measurement — color and size from the
/// newest frame — runs on a worker thread and `render_inner` polls its result.
/// It is a few hundred ms on a real frame, far too long for the UI thread, and
/// it measures the picture the tracker measures in: the preview is shrunk to
/// the tracking size first, the way the camera shrinks its own frames, so the
/// calibration sees exactly the pixels the detector sees (the draft's radius
/// limits are in those pixels too — no rescale on the way back). Clicks while
/// it runs are ignored; picking stays on until the match lands.
fn pick_ball_at(
    app_ctx: &SharedContext,
    tracker: &Arc<NativePuttingTracker>,
    state: &mut PuttingWindowState,
    snap: &crate::putting_tracker::TrackerSnapshot,
    rect: egui::Rect,
    pos: egui::Pos2,
    ctx: &egui::Context,
) {
    let (w, h) = (snap.width as usize, snap.height as usize);
    if w == 0 || h == 0 || snap.rgba.len() != w * h * 4 {
        app_ctx.show_snackbar("Start the camera first, then click the ball.", 3);
        return;
    }
    let tracking = (snap.tracking_size.0 as usize, snap.tracking_size.1 as usize);
    if tracking.0 == 0 || tracking.1 == 0 {
        app_ctx.show_snackbar("The picture is not ready yet — try again in a moment.", 3);
        return;
    }
    if state.ball_job_running {
        return;
    }
    // The click in tracking pixels: the contain-fit mapping the calibration
    // marks use, straight into the size the tracker measures in.
    let Some(click) = display_to_tracking(
        (pos.x - rect.min.x, pos.y - rect.min.y),
        (rect.width(), rect.height()),
        (w as f32, h as f32),
        (tracking.0 as f32, tracking.1 as f32),
    ) else {
        return;
    };
    let rgba = Arc::clone(&snap.rgba);
    let cfg = state.draft.clone();
    let stamp = tracker.session_stamp();
    spawn_ball_job(
        state,
        ctx,
        stamp,
        "putting-ball-pick",
        "Ball pick panicked; treated as no ball found.",
        BallJobOutcome::NotFound { auto: false },
        move || {
            let (shrunk, w, h) = if (w, h) == tracking {
                (None, w, h)
            } else {
                let (small, sw, sh) = shrink_rgba_to(&rgba, (w, h), tracking.1);
                (Some(small), sw, sh)
            };
            let src: &[u8] = shrunk.as_deref().unwrap_or(rgba.as_slice());
            match auto_match_ball(src, w, h, click.0, click.1, &cfg) {
                Some(result) => BallJobOutcome::Matched {
                    result,
                    auto: false,
                },
                None => BallJobOutcome::NotFound { auto: false },
            }
        },
    );
}

/// Color of a blob that does not count as ball.
// The theme owns the ignored-ball colour.
const IGNORED: egui::Color32 = theme::PUTTING_IGNORED_BALL;

fn tex_tuning() -> egui::TextureOptions {
    egui::TextureOptions::LINEAR
}

fn state_badge(state: &TrackerState, running: bool) -> &'static str {
    if !running {
        "IDLE"
    } else {
        match state {
            TrackerState::Idle => "IDLE",
            TrackerState::WaitingForBall => "WAITING FOR BALL",
            TrackerState::Armed => "ARMED",
            TrackerState::Tracking => "TRACKING",
            TrackerState::Cooldown => "COOLDOWN",
        }
    }
}

/// Config fractions are stored as f32 in 0..=1; clamp defensively for drawing.
fn cfg_frac(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_texts(shapes: &[egui::epaint::ClippedShape], out: &mut Vec<(String, egui::Rect)>) {
        for cs in shapes {
            match &cs.shape {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_string(), t.visual_bounding_rect()));
                }
                egui::Shape::Vec(vs) => {
                    for s in vs {
                        if let egui::Shape::Text(t) = s {
                            out.push((t.galley.text().to_string(), t.visual_bounding_rect()));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn putting_window_starts_with_settings_hidden_and_button_shows_it() {
        let _guard = crate::testdirs::TempDirGuard::new("putting-win-hidden");
        let dir = _guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir, tx);
        let tracker = Arc::new(NativePuttingTracker::new());
        let mut state = PuttingWindowState::new(NativePuttingConfig::default());
        assert!(!state.settings_visible, "settings panel defaults hidden");
        // Avoid spawning a camera-scan thread inside the unit test.
        state.cameras_loaded = true;

        let egui_ctx = egui::Context::default();
        let run = |state: &mut PuttingWindowState,
                   events: Vec<egui::Event>|
         -> Vec<(String, egui::Rect)> {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1180.0, 720.0),
                )),
                events,
                ..Default::default()
            };
            let output = egui_ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_inner(&app_ctx, &tracker, state, ctx, ui);
                });
            });
            let mut texts = Vec::new();
            collect_texts(&output.shapes, &mut texts);
            texts
        };

        let texts = run(&mut state, Vec::new());
        assert!(!state.settings_visible);
        assert!(
            !texts.iter().any(|(t, _)| t == "Hide Settings >>"),
            "settings panel must not be visible by default"
        );
        let show_pos = texts
            .iter()
            .find(|(t, _)| t == "<< Show Settings")
            .map(|(_, r)| r.center())
            .expect("Show Settings button is rendered");

        let button = |pressed| egui::Event::PointerButton {
            pos: show_pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let _ = run(&mut state, vec![egui::Event::PointerMoved(show_pos)]);
        let _ = run(&mut state, vec![button(true)]);
        let _ = run(&mut state, vec![button(false)]);
        assert!(
            state.settings_visible,
            "clicking Show Settings opens the panel"
        );
        // The release flips the flag mid-frame, so the frame after the click
        // is the first that paints the open panel and the toggle's new label.
        let texts = run(&mut state, Vec::new());
        assert!(
            texts.iter().any(|(t, _)| t == "Hide Settings >>"),
            "panel toggle now reads Hide Settings >>"
        );
    }

    fn wait_for_ball_job(
        app_ctx: &SharedContext,
        tracker: &Arc<NativePuttingTracker>,
        state: &mut PuttingWindowState,
        egui_ctx: &egui::Context,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state.ball_job_running && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            let _ = egui_ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_inner(app_ctx, tracker, state, ctx, ui);
                });
            });
        }
        assert!(!state.ball_job_running, "ball job did not finish in time");
    }

    #[test]
    fn auto_calibrate_runs_off_thread_and_applies_synthetic_ball() {
        use nokhwa::utils::{FrameFormat, Resolution};
        let _guard = crate::testdirs::TempDirGuard::new("putting-auto-calib");
        let dir = _guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir, tx);
        let tracker = Arc::new(NativePuttingTracker::new());
        tracker.set_running_for_test(true);

        // Synthetic scene: green mat with a bright orange ball inside the start zone.
        let (w, h) = (320usize, 180usize);
        let (cx, cy, r) = (255i32, 90i32, 16i32);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let d2 = (x - cx).pow(2) + (y - cy).pow(2);
                if d2 <= r * r {
                    rgb.extend_from_slice(&[245, 115, 25]);
                } else {
                    rgb.extend_from_slice(&[35, 95, 45]);
                }
            }
        }
        for _ in 0..3 {
            tracker.push_recent_frame_for_test(nokhwa::Buffer::new(
                Resolution::new(w as u32, h as u32),
                &rgb,
                FrameFormat::RAWRGB,
            ));
        }

        let initial = NativePuttingConfig::default();
        let mut state = PuttingWindowState::new(initial.clone());
        state.cameras_loaded = true;
        let egui_ctx = egui::Context::default();

        start_auto_calibrate(&app_ctx, &tracker, &mut state, &egui_ctx);
        assert!(state.ball_job_running, "job runs off the UI thread");

        wait_for_ball_job(&app_ctx, &tracker, &mut state, &egui_ctx);
        assert_ne!(
            state.draft.hsv_min, initial.hsv_min,
            "auto-calibration should update draft HSV range"
        );
        assert!(
            state.draft.min_radius_px < r as f32 && state.draft.max_radius_px > r as f32,
            "radius window should bracket the synthetic ball ({}..{} vs {r})",
            state.draft.min_radius_px,
            state.draft.max_radius_px
        );
    }

    #[test]
    fn auto_calibrate_disabled_when_off_and_reports_no_frames() {
        let _guard = crate::testdirs::TempDirGuard::new("putting-auto-calib-empty");
        let dir = _guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir, tx);
        let tracker = Arc::new(NativePuttingTracker::new());
        let initial = NativePuttingConfig::default();
        let mut state = PuttingWindowState::new(initial.clone());
        state.cameras_loaded = true;
        let egui_ctx = egui::Context::default();

        // Camera stopped: must not spawn a job.
        start_auto_calibrate(&app_ctx, &tracker, &mut state, &egui_ctx);
        assert!(!state.ball_job_running);

        // Camera running with no frames: finishes with NoFrames, draft
        // unchanged, and the user is told there are no frames yet.
        tracker.set_running_for_test(true);
        start_auto_calibrate(&app_ctx, &tracker, &mut state, &egui_ctx);
        assert!(state.ball_job_running);
        wait_for_ball_job(&app_ctx, &tracker, &mut state, &egui_ctx);
        assert_eq!(state.draft, initial);
        let (msg, _, _) = app_ctx
            .snapshot()
            .snackbar
            .expect("the NoFrames hint is shown");
        assert!(msg.contains("No camera frames available"), "{msg}");
    }

    #[test]
    fn ball_job_result_is_current_tracks_session_and_camera() {
        let tracker = Arc::new(NativePuttingTracker::new());
        let mut state = PuttingWindowState::new(NativePuttingConfig::default());
        state.ball_job_stamp = tracker.session_stamp();
        assert!(
            !ball_job_result_is_current(&tracker, &state,),
            "a stopped camera drops the result"
        );
        tracker.set_running_for_test(true);
        assert!(
            ball_job_result_is_current(&tracker, &state),
            "the same session applies the result"
        );
        tracker.restart_camera();
        assert!(
            !ball_job_result_is_current(&tracker, &state),
            "a camera restart drops the result"
        );
        tracker.stop_nonblocking();
        state.ball_job_stamp = tracker.session_stamp();
        assert!(
            !ball_job_result_is_current(&tracker, &state),
            "a stopped camera drops the result"
        );
    }

    #[test]
    fn auto_calibrate_result_dropped_when_camera_stops_mid_job() {
        fn frame(value: u8) -> nokhwa::Buffer {
            use nokhwa::utils::{FrameFormat, Resolution};
            nokhwa::Buffer::new(
                Resolution::new(640, 500),
                &vec![value; 640 * 500 * 3],
                FrameFormat::RAWRGB,
            )
        }
        let _guard = crate::testdirs::TempDirGuard::new("putting-auto-calib-stop");
        let dir = _guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir, tx);
        let tracker = Arc::new(NativePuttingTracker::new());
        tracker.set_running_for_test(true);
        for value in 1..=30u8 {
            tracker.push_recent_frame_for_test(frame(value));
        }

        let initial = NativePuttingConfig::default();
        let mut state = PuttingWindowState::new(initial.clone());
        state.cameras_loaded = true;
        let egui_ctx = egui::Context::default();

        start_auto_calibrate(&app_ctx, &tracker, &mut state, &egui_ctx);
        // The camera stops while the job runs: whatever it measured is stale.
        tracker.stop_nonblocking();
        wait_for_ball_job(&app_ctx, &tracker, &mut state, &egui_ctx);
        assert_eq!(state.draft, initial, "a stale job must not apply");
        let (msg, _, _) = app_ctx.snapshot().snackbar.expect("the drop hint is shown");
        assert!(msg.contains("discarded"), "{msg}");
    }
}
