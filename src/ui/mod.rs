//! The generic app shell: pages, toolbar and windows every launch monitor
//! shares. Whatever only one of them needs comes from its [`MonitorUiPanel`].

use crate::launch_monitor::{
    unit_is_up, LaunchMonitorKind, MonitorDescriptor, MonitorRegistry, MonitorUiContext,
    MonitorUiPanel, SwitchPick,
};
use eframe::egui;

pub mod form;
pub mod place_controls;
pub mod replay_browser;
pub mod theme;
pub mod video_tiles;
pub mod window_place;
pub use theme::status_banner;

mod about;
mod ball_picker;
mod camera_controls;
mod debug;
mod ffmpeg_notice;
mod home;
mod log_export_window;
mod panel;
mod putting_settings;
mod putting_window;
pub mod replay_player;
mod replay_popup;
mod replay_window;
mod sessions;
mod settings;
mod settings_transfer;
mod test_shot;
mod tester_window;

use self::replay_player::ReplayAngle;
use self::window_place::WindowMemory;
use crate::settings::{write_path, SettingsJsonCache};
use crate::shot_store::StoredShot;
use crate::state::{BackendCommand, SharedContext, UiState, UpdateInstallState};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KOFI_BLUE: egui::Color32 = egui::Color32::from_rgb(41, 171, 226);
/// The main window cannot be made smaller.
pub const MIN_MAIN_SIZE: [f32; 2] = [960.0, 560.0];

/// The second video of a shot comes 2 to 4 s after the first. Do not wait longer
/// than this for one that may never come.
const VIDEO_WAIT: Duration = Duration::from_secs(10);

/// Opens the main window where the user left it.
pub fn main_window_memory(ctx: &SharedContext) -> WindowMemory {
    let saved = ctx.get_settings().application_settings.main_window;
    WindowMemory::open(None, saved, [1280.0, 720.0], MIN_MAIN_SIZE)
}

/// A new shot whose video is to be shown.
struct PendingReplay {
    shot_id: String,
    /// Show what there is by then.
    deadline: Instant,
}

/// Whether `shot` has the videos to show, as far as it will get them.
fn has_wanted_videos(shot: &StoredShot, view: ReplayAngle, wait_for_both: bool) -> bool {
    // Putts are filmed by the webcam alone.
    if shot.video_count() == 0 || shot.shot.club == "PT" {
        return true;
    }
    view.available(shot) || (view == ReplayAngle::SideBySide && !wait_for_both)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePage {
    Home,
    Settings,
    Help,
}

/// The unsaved-text question, and what happens once its text is saved or
/// discarded.
struct UnsavedText {
    /// The fields' names, for "You have unsaved text: ...".
    names: Vec<String>,
    /// What the user was about to do.
    then: UnsavedThen,
}

enum UnsavedThen {
    /// Apply the pending monitor switch.
    Switch,
    /// Leave to this page.
    Page(ActivePage),
    /// Close the window.
    Close,
    /// Shut down and close, as the toolbar power button does.
    PowerOff,
}

pub struct AppShell {
    ctx: SharedContext,
    page: ActivePage,
    show_debug_console: bool,
    show_advanced_test_shot: bool,
    debug_hold: theme::HoldButtonState,
    debug_hold_suppress_click: bool,
    test_shot_hold: theme::HoldButtonState,
    test_shot_hold_suppress_click: bool,
    debug_auto_scroll: bool,
    debug_log_rev: u64,
    debug_log_cache: Arc<String>,
    settings_draft: crate::settings::AppSettings,
    settings_dirty: bool,
    /// The settings Arc [`Self::settings_draft`] was last taken from, so the
    /// draft follows the live settings only when the Arc changed.
    draft_seen: Option<Arc<crate::settings::AppSettings>>,
    confirm_restore_defaults: bool,
    /// The live and default settings' JSON, cached per settings Arc.
    settings_json: SettingsJsonCache,
    /// The texts being edited on the Settings page.
    text_edits: form::TextEdits,
    /// The Undo bar's record of the last change.
    undo: Option<form::UndoRecord>,
    /// A menu pick that would disconnect the unit, waiting for "Switch now?".
    pending_switch: Option<SwitchPick>,
    /// The "Switch now?" question, while it is open.
    switch_confirm: Option<SwitchPick>,
    /// The unsaved-text question, while it is open.
    unsaved: Option<UnsavedText>,
    pub(super) export_feedback: Option<(bool, Instant)>,
    adv_test_shot: test_shot::AdvancedTestShotState,
    kofi_texture: Option<egui::TextureHandle>,
    kofi_texture_attempted: bool,
    /// Page shown on the Help tab (sidebar selection / internal doc links).
    help_page: about::HelpPage,
    /// Reset the Help content scroll to the top on the next frame.
    help_scroll_top: bool,
    /// Theme settings the egui styles currently reflect.
    applied_theme: Option<theme::ThemeKey>,
    /// Result channel of an open simulator file dialog.
    exe_picker: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    /// File dialog for exporting or importing the settings, while it is open.
    settings_transfer: Option<settings_transfer::Transfer>,
    log_export: log_export_window::LogExport,
    putting_tracker: Arc<crate::putting_tracker::NativePuttingTracker>,
    show_putting_window: bool,
    /// What [`putting_follows_club`] said last.
    putting_follow: Option<bool>,
    putting_window_state: putting_window::PuttingWindowState,
    /// Every launch monitor the user can choose from.
    monitors: MonitorRegistry,
    /// The one the backend is driving, see [`Self::sync_monitor`].
    monitor: MonitorDescriptor,
    monitor_panel: Box<dyn MonitorUiPanel>,
    /// Per-shot replay viewport (opened from a Recent Shots row).
    show_shot_replay: bool,
    /// The built-in OpenConnect tester, while its window is open.
    tester: Option<tester_window::TesterWindow>,
    sessions_window: Option<sessions::SessionsWindow>,
    /// "Clear All" was pressed for this list and waits for what to clear. A shot
    /// that arrives meanwhile changes the list, which withdraws the question.
    confirm_clear_shots: Option<Arc<Vec<StoredShot>>>,
    shot_replay_state: Option<replay_window::ShotReplayWindowState>,
    /// Where its window is, while it is open.
    shot_replay_window: Option<WindowMemory>,
    replay_popup: Option<replay_popup::ReplayPopup>,
    popup_place: place_controls::PlaceControls,
    main_window: WindowMemory,
    /// Last [`UiState::replay_prompt_seq`] this shell has acted on.
    last_replay_prompt: u64,
    pending_replay: Option<PendingReplay>,
    /// The shot that was last opened by itself. Its second video does not open
    /// what the user has closed.
    replayed_shot: Option<String>,
    shot_columns: home::ShotColumns,
}

impl AppShell {
    pub fn new(cc: &eframe::CreationContext<'_>, ctx: SharedContext) -> Self {
        ctx.set_repaint_ctx(cc.egui_ctx.clone());
        let initial_settings = ctx.get_settings();
        let putting_window_state = putting_window::PuttingWindowState::new(
            initial_settings.putting.native_putting.clone(),
        );

        let monitors = MonitorRegistry::with_defaults();
        let monitor = *monitors
            .descriptor(ctx.read_ui(|ui| ui.active_monitor))
            .expect("every LaunchMonitorKind is registered");

        let replay_ctx = ctx.clone();
        let putting_tracker = Arc::new(
            crate::putting_tracker::NativePuttingTracker::new()
                .with_logger(ctx.logger.clone())
                .with_replay_callback(Arc::new(move |clip| {
                    replay_ctx.send(BackendCommand::AttachPuttReplay(clip));
                })),
        );
        // A clip attached before the shell existed must not pop a window late.
        let last_replay_prompt = ctx.read_ui(|ui| ui.replay_prompt_seq);
        let main_window = main_window_memory(&ctx);
        let draft_seen = ctx.read_ui(|ui| Arc::clone(&ui.settings));

        Self {
            ctx,
            page: ActivePage::Home,
            show_debug_console: initial_settings.application_settings.debug_console,
            show_advanced_test_shot: false,
            debug_hold: theme::HoldButtonState::default(),
            debug_hold_suppress_click: false,
            test_shot_hold: theme::HoldButtonState::default(),
            test_shot_hold_suppress_click: false,
            debug_auto_scroll: true,
            debug_log_rev: u64::MAX,
            debug_log_cache: Arc::new(String::new()),
            settings_draft: initial_settings,
            settings_dirty: false,
            draft_seen: Some(draft_seen),
            confirm_restore_defaults: false,
            settings_json: SettingsJsonCache::default(),
            text_edits: Default::default(),
            undo: None,
            pending_switch: None,
            switch_confirm: None,
            unsaved: None,
            export_feedback: None,
            adv_test_shot: test_shot::AdvancedTestShotState::default(),
            kofi_texture: None,
            kofi_texture_attempted: false,
            help_page: about::HelpPage::default(),
            help_scroll_top: false,
            applied_theme: None,
            exe_picker: None,
            settings_transfer: None,
            log_export: Default::default(),
            putting_tracker,
            show_putting_window: false,
            putting_follow: None,
            putting_window_state,
            monitors,
            monitor,
            monitor_panel: (monitor.ui_panel)(),
            show_shot_replay: false,
            tester: None,
            sessions_window: None,
            confirm_clear_shots: None,
            shot_replay_state: None,
            shot_replay_window: None,
            replay_popup: None,
            popup_place: Default::default(),
            main_window,
            last_replay_prompt,
            pending_replay: None,
            replayed_shot: None,
            shot_columns: home::ShotColumns::default(),
        }
    }

    /// Swap the driver-specific UI once the backend drives another monitor.
    fn sync_monitor(&mut self, egui_ctx: &egui::Context, active: LaunchMonitorKind) {
        if active == self.monitor.kind {
            return;
        }
        let Some(monitor) = self.monitors.descriptor(active) else {
            return;
        };
        self.monitor_panel.on_exit();
        self.monitor = *monitor;
        self.monitor_panel = (monitor.ui_panel)();
        // The old monitor's text boxes are gone with its panel: their texts
        // stay neither in the draft nor in the questions.
        self.text_edits
            .drop_sections(|section| matches!(section, form::TextSection::Monitor(_)));
        settings::monitor_changed(egui_ctx);
    }

    /// Restyle every window as soon as a theme setting changes.
    fn sync_theme(
        &mut self,
        egui_ctx: &egui::Context,
        settings: &crate::settings::ApplicationSettings,
    ) {
        let key = theme::theme_key(settings);
        if self.applied_theme != Some(key) {
            theme::apply(egui_ctx, key);
            self.applied_theme = Some(key);
        }
    }

    /// Show the built-in Putting viewport and raise it (shared by the top-bar
    /// "Putting Cam" button and the Settings page "Open Putting Window").
    fn open_putting_window(&mut self, egui_ctx: &egui::Context) {
        if !self.show_putting_window {
            self.show_putting();
        }
        theme::focus_window(egui_ctx, putting_window::putting_viewport_id());
    }

    /// Open the Putting viewport with the camera running.
    fn show_putting(&mut self) {
        self.show_putting_window = true;
        putting_window::start_camera(&self.ctx, &self.putting_tracker, &self.putting_window_state);
    }

    fn close_putting(&mut self) {
        self.show_putting_window = false;
        self.putting_tracker.stop_nonblocking();
        self.putting_window_state.camera_controls.close();
    }

    /// Open and close the Putting viewport with the putter ("Auto Close"). Acts
    /// on changes only, so the user can still open or close it in between.
    fn sync_putting_window(&mut self, state: &UiState) {
        let follow = putting_follows_club(state);
        if follow == self.putting_follow {
            return;
        }
        self.putting_follow = follow;
        match follow {
            // Not raised: the simulator keeps the keyboard.
            Some(true) => self.show_putting(),
            Some(false) if self.show_putting_window => self.close_putting(),
            _ => {}
        }
    }

    /// Open or focus the OpenConnect tester.
    fn open_tester(&mut self, egui_ctx: &egui::Context) {
        if self.tester.is_none() {
            self.tester = Some(tester_window::TesterWindow::open(&self.ctx));
        }
        theme::focus_window(egui_ctx, tester_window::tester_viewport_id());
    }

    /// Open or focus the list of sessions.
    fn open_sessions(&mut self, egui_ctx: &egui::Context) {
        self.sessions_window.get_or_insert_default();
        theme::focus_window(egui_ctx, sessions::viewport_id());
    }

    /// Open the dedicated per-shot replay viewport (Recent Shots replay button).
    pub fn open_shot_replay(&mut self, shot: &StoredShot, egui_ctx: &egui::Context) {
        let view = self.ctx.read_ui(|ui| ui.settings.video.replay_view);
        let next = replay_window::ShotReplayWindowState::open(shot, view);
        if let Some(mut previous) = self.shot_replay_state.replace(next) {
            previous.stop_all(&self.ctx);
        }
        self.show_shot_replay = true;
        // Raise the new window: on Wayland it would otherwise map behind the
        // main window.
        theme::focus_window(egui_ctx, replay_window::replay_viewport_id());
    }

    /// Act on [`UiState::replay_prompt_seq`]: the backend attached a fresh
    /// shot video and "Open Shot Replay After Each Shot" is on. Play it in the
    /// popup or the Shot Replay window once the wanted videos are there. An open
    /// player takes up a second video on its own.
    fn sync_shot_replay_prompt(&mut self, egui_ctx: &egui::Context, ui_state: &UiState) {
        if ui_state.replay_prompt_seq != self.last_replay_prompt {
            self.last_replay_prompt = ui_state.replay_prompt_seq;
            let shot_id = ui_state.replay_prompt_shot.clone();
            let shot_id = shot_id.filter(|id| self.replayed_shot.as_ref() != Some(id));
            let waits = |id: &String| {
                let pending = self.pending_replay.as_ref();
                pending.is_some_and(|pending| pending.shot_id == *id)
            };
            if let Some(shot_id) = shot_id.filter(|id| !waits(id)) {
                self.pending_replay = Some(PendingReplay {
                    shot_id,
                    deadline: Instant::now() + VIDEO_WAIT,
                });
            }
        }
        let Some(pending) = &self.pending_replay else {
            return;
        };
        let mut shots = ui_state.shot_store.iter();
        let Some(shot) = shots.find(|s| s.id == pending.shot_id).cloned() else {
            self.pending_replay = None;
            return;
        };
        let video = &ui_state.settings.video;
        // The window explains how to get FFmpeg, the popup has no room for it.
        let popup = video.replay_as_popup && crate::video::find_ffmpeg_for_host().is_some();
        let view = if popup {
            video.popup_view
        } else {
            video.replay_view
        };
        if !has_wanted_videos(&shot, view, video.replay_wait_for_both)
            && Instant::now() < pending.deadline
        {
            egui_ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }
        self.pending_replay = None;
        self.replayed_shot = Some(shot.id.clone());
        if popup {
            self.open_replay_popup(&shot, ui_state);
            return;
        }
        self.open_shot_replay(&shot, egui_ctx);
        if let Some(state) = self.shot_replay_state.as_mut() {
            state.autoplay();
        }
    }

    /// Play `shot` in the popup, unless the user is just choosing its place.
    fn open_replay_popup(&mut self, shot: &StoredShot, ui_state: &UiState) {
        let adjusting = |popup: &replay_popup::ReplayPopup| popup.is_adjusting();
        if self.replay_popup.as_ref().is_some_and(adjusting) {
            return;
        }
        let next = replay_popup::ReplayPopup::play(shot, &ui_state.settings.video);
        if let Some(mut previous) = self.replay_popup.replace(next) {
            previous.stop();
        }
        self.ctx
            .logger
            .info(format!("Shot Replay: popup for {}", shot.id));
    }

    /// Let the user drag the popup to its place, with the last video in it.
    fn adjust_replay_popup(&mut self, ui_state: &UiState) {
        let mut shots = ui_state.shot_store.iter();
        let shot = shots.find(|shot| shot.video_count() > 0);
        let next = replay_popup::ReplayPopup::adjust(shot, &ui_state.settings.video);
        if let Some(mut previous) = self.replay_popup.replace(next) {
            previous.stop();
        }
    }

    /// The draft follows the live settings while nothing waits to be saved,
    /// on every page, and only when the settings Arc changed.
    fn sync_draft(&mut self, settings: &Arc<crate::settings::AppSettings>) {
        if self.settings_dirty {
            return;
        }
        let stale = self
            .draft_seen
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, settings));
        if stale {
            self.settings_draft = (**settings).clone();
            self.draft_seen = Some(Arc::clone(settings));
        }
    }

    /// Whether a text field holds text that differs from the settings.
    fn has_unsaved_text(&mut self, ui_state: &UiState) -> bool {
        self.text_edits
            .has_unsaved(self.settings_json.live(&ui_state.settings))
    }

    /// Whether one of the active monitor's text fields holds unsaved text;
    /// switching the monitor hides those fields.
    fn monitor_text_unsaved(&mut self) -> bool {
        let json = crate::settings::settings_document(&self.ctx.get_settings());
        self.text_edits.unsaved_in(&json, |section| {
            matches!(section, form::TextSection::Monitor(_))
        })
    }

    /// Ask about the unsaved text and remember what the user was about to do.
    fn open_unsaved_dialog(&mut self, then: UnsavedThen) {
        let json = crate::settings::settings_document(&self.ctx.get_settings());
        let names: Vec<String> = self
            .text_edits
            .unsaved(&json)
            .into_iter()
            .map(|(name, _)| name.to_string())
            .collect();
        if names.is_empty() {
            // Nothing to ask about after all.
            return;
        }
        self.unsaved = Some(UnsavedText { names, then });
    }

    /// Leave to `page`, asking about unsaved text first.
    fn goto_page(&mut self, page: ActivePage, ui_state: &UiState) {
        if self.unsaved.is_some() || page == self.page {
            return;
        }
        if self
            .text_edits
            .has_unsaved(self.settings_json.live(&ui_state.settings))
        {
            self.open_unsaved_dialog(UnsavedThen::Page(page));
            return;
        }
        self.page = page;
        self.confirm_restore_defaults = false;
    }

    /// Drop every text being edited, as an exit that must not wait does.
    fn discard_unsaved(&mut self) {
        self.text_edits.clear_all();
        self.unsaved = None;
    }

    /// Apply a switch that is safe or confirmed. Nothing is recorded for the
    /// Undo bar: the unit is disconnected on purpose.
    fn apply_switch(&mut self, pick: SwitchPick) {
        // A monitor switch hides the old monitor's text fields.
        if pick.path == "/Monitors/ActiveMonitor" && self.monitor_text_unsaved() {
            self.pending_switch = Some(pick);
            self.open_unsaved_dialog(UnsavedThen::Switch);
            return;
        }
        self.write_switch(pick);
    }

    /// Write a switch the user already confirmed into the settings and the
    /// draft. On the current settings: a driver write in between stays.
    fn write_switch(&mut self, pick: SwitchPick) {
        let (path, value) = (pick.path, pick.value.clone());
        if write_path(&self.ctx.get_settings(), path, &value).is_none() {
            return;
        }
        self.ctx.update_settings(|s| {
            if let Some(updated) = write_path(s, path, &value) {
                *s = updated;
            }
        });
        // The draft must not roll the switch back if it is dirty.
        if let Some(updated) = write_path(&self.settings_draft, path, &value) {
            self.settings_draft = updated;
        }
    }

    /// The "Switch now?" question and the unsaved-text question, drawn as
    /// overlays so the page does not move.
    fn render_dialogs(&mut self, egui_ctx: &egui::Context) {
        // A menu pick that would disconnect the unit: ask first while the
        // unit is up, switch at once while it is not.
        if self.switch_confirm.is_none() && self.unsaved.is_none() {
            if let Some(pick) = self.pending_switch.take() {
                if unit_is_up(&self.ctx) {
                    self.switch_confirm = Some(pick);
                } else {
                    self.apply_switch(pick);
                }
            }
        }

        if self.switch_confirm.is_some() {
            let mut answer = None;
            egui::Modal::new(egui::Id::new("switch_confirm_dialog"))
                .frame(egui::Frame::new())
                .show(egui_ctx, |ui| {
                    dialog_frame(egui_ctx, ui, 380.0, |ui| {
                        ui.label("Switch now? This disconnects your launch monitor.");
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(theme::accent_button(egui_ctx, "Switch"))
                                .clicked()
                            {
                                answer = Some(true);
                            }
                            if ui.button("Cancel").clicked() {
                                answer = Some(false);
                            }
                        });
                    });
                });
            match answer {
                Some(true) => {
                    let pick = self.switch_confirm.take().expect("just drawn");
                    self.apply_switch(pick);
                }
                Some(false) => self.switch_confirm = None,
                // The question stays until it is answered.
                None => {}
            }
        }

        let Some(names) = self.unsaved.as_ref().map(|question| question.names.clone()) else {
            return;
        };
        // A value the save would skip makes Save unusable, with its reason:
        // the user stays and fixes it instead of losing the text.
        let problem = self
            .text_edits
            .unsaved_problem(&crate::settings::settings_document(&self.ctx.get_settings()));
        let mut answer = None;
        egui::Modal::new(egui::Id::new("unsaved_text_dialog"))
            .frame(egui::Frame::new())
            .show(egui_ctx, |ui| {
                dialog_frame(egui_ctx, ui, 440.0, |ui| {
                    ui.label(format!("You have unsaved text: {}.", names.join(", ")));
                    if let Some(problem) = problem {
                        ui.weak(problem);
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                problem.is_none(),
                                theme::accent_button(egui_ctx, "Save"),
                            )
                            .clicked()
                        {
                            answer = Some(0);
                        }
                        if ui.button("Discard").clicked() {
                            answer = Some(1);
                        }
                        if ui.button("Cancel").clicked() {
                            answer = Some(2);
                        }
                    });
                });
            });
        if let Some(answer) = answer {
            let then = self.unsaved.take().expect("just drawn").then;
            match answer {
                0 => {
                    self.text_edits
                        .save_all(&mut self.settings_draft, &mut self.settings_dirty);
                    settings::commit_draft(self, egui_ctx, true);
                    self.resolve_unsaved(then, egui_ctx);
                }
                1 => {
                    self.text_edits.clear_all();
                    self.resolve_unsaved(then, egui_ctx);
                }
                // Cancel keeps the text and drops the pick that waited for
                // it: the user stays where they were, no question again.
                _ => self.pending_switch = None,
            }
        }
    }

    /// What the unsaved-text question leads to, once its text is settled.
    fn resolve_unsaved(&mut self, then: UnsavedThen, egui_ctx: &egui::Context) {
        match then {
            UnsavedThen::Switch => {
                // The switch was confirmed before the text was settled; apply
                // it now instead of asking again.
                if let Some(pick) = self.pending_switch.take() {
                    self.write_switch(pick);
                }
                egui_ctx.request_repaint();
            }
            UnsavedThen::Page(page) => {
                self.page = page;
                self.confirm_restore_defaults = false;
            }
            UnsavedThen::Close => {
                egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            UnsavedThen::PowerOff => {
                self.ctx.send(BackendCommand::Shutdown);
                egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

/// The framed body of a question dialog.
fn dialog_frame(
    egui_ctx: &egui::Context,
    ui: &mut egui::Ui,
    width: f32,
    add: impl FnOnce(&mut egui::Ui),
) {
    let palette = theme::Palette::of(egui_ctx);
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(palette.border_stroke())
        .corner_radius(theme::CORNER_RADIUS)
        .inner_margin(egui::Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(width);
            add(ui);
        });
}

/// Whether the built-in Putting window should be open for the selected club.
/// `None` if it does not depend on it, or no simulator has told the club.
fn putting_follows_club(state: &UiState) -> Option<bool> {
    let putting = &state.settings.putting;
    let follows = putting.use_native_putting
        && putting.only_launch_when_putting
        && state.putting_wanted
        && !state.gspro_club.is_empty();
    follows.then(|| state.gspro_club == "PT")
}

impl eframe::App for AppShell {
    fn update(&mut self, egui_ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let ui_state = self.ctx.snapshot();
        // An update installation or a requested exit is never held up by
        // unsaved text: it is discarded.
        let forced_exit =
            ui_state.should_exit || ui_state.update_install_state.is_installing();
        if forced_exit {
            self.discard_unsaved();
            egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if egui_ctx.input(|i| i.viewport().close_requested())
            && self.has_unsaved_text(&ui_state)
        {
            // The window close button: ask about unsaved text first.
            egui_ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.unsaved.is_none() {
                self.open_unsaved_dialog(UnsavedThen::Close);
            }
        }
        self.sync_theme(egui_ctx, &ui_state.settings.application_settings);
        settings::poll_exe_picker(self);
        settings_transfer::poll(self, egui_ctx);
        // Apply the app-wide UI scale (5% increments, 70..=200) only when changed.
        let scale_percent = ui_state
            .settings
            .application_settings
            .clamped_ui_scale_percent();
        theme::sync_zoom_factor(egui_ctx, scale_percent);
        if let Some(geometry) = self.main_window.track(egui_ctx) {
            self.ctx
                .update_settings(|s| s.application_settings.main_window = geometry);
        }
        log_export_window::update(self, egui_ctx, scale_percent);

        self.sync_draft(&ui_state.settings);
        self.sync_monitor(egui_ctx, ui_state.active_monitor);
        self.monitor_panel
            .sync_draft(&mut self.settings_draft, &ui_state.settings);
        self.sync_putting_window(&ui_state);
        self.sync_shot_replay_prompt(egui_ctx, &ui_state);
        let cx = MonitorUiContext {
            ctx: &self.ctx,
            state: &ui_state,
        };
        self.monitor_panel.update(egui_ctx, &cx);

        if let Some((_, at)) = self.export_feedback {
            if at.elapsed().as_secs_f32() >= 2.0 {
                self.export_feedback = None;
            } else {
                egui_ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        let nav_height = 54.0;
        egui::TopBottomPanel::top("top_toolbar")
            .exact_height(nav_height)
            .frame(
                egui::Frame::new()
                    .fill(theme::panel_fill(egui_ctx))
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(egui_ctx, |ui| {
                // Horizontal scroll so the many toolbar buttons never
                // overflow the window at high UI scales.
                egui::ScrollArea::horizontal()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let exit_resp = ui.add(
                                theme::toolbar_button("", None)
                                    .min_size(egui::vec2(30.0, theme::TOOLBAR_HEIGHT)),
                            );
                            let icon_color = egui_ctx.style().visuals.strong_text_color();
                            theme::draw_power_icon(ui.painter(), exit_resp.rect, icon_color);
                            if exit_resp.on_hover_text("Shut down and exit").clicked()
                                && self.unsaved.is_none()
                            {
                                if self.has_unsaved_text(&ui_state) {
                                    self.open_unsaved_dialog(UnsavedThen::PowerOff);
                                } else {
                                    self.ctx.send(BackendCommand::Shutdown);
                                    egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            }
                            ui.add_space(6.0);

                            // Global collapse toggle for the three Home panels, kept
                            // in the toolbar so the Home page reclaims the space.
                            // On other pages it is invisible but still takes its
                            // exact space, so the tabs never move.
                            let on_home = self.page == ActivePage::Home;
                            let panels_resp = ui.add_visible(
                                on_home,
                                theme::toolbar_button("", None)
                                    .min_size(egui::vec2(28.0, theme::TOOLBAR_HEIGHT)),
                            );
                            if on_home {
                                let cards_open = egui_ctx
                                    .data(|d| d.get_temp::<bool>(egui::Id::new("home_cards_open")))
                                    .unwrap_or(true);
                                theme::draw_panels_icon(
                                    ui.painter(),
                                    panels_resp.rect,
                                    egui_ctx.style().visuals.strong_text_color(),
                                    cards_open,
                                );
                                if panels_resp
                                    .on_hover_text(if cards_open {
                                        "Collapse all panels"
                                    } else {
                                        "Expand all panels"
                                    })
                                    .clicked()
                                {
                                    egui_ctx.data_mut(|d| {
                                        d.insert_temp(egui::Id::new("home_cards_open"), !cards_open)
                                    });
                                }
                            }
                            ui.add_space(6.0);

                            // Pill tab group. Leaving the Settings page with
                            // text still being typed asks first.
                            if theme::pill_tab_button(
                                ui,
                                "Home",
                                self.page == ActivePage::Home,
                                theme::TOOLBAR_HEIGHT,
                            )
                            .clicked()
                            {
                                self.goto_page(ActivePage::Home, &ui_state);
                            }
                            if theme::pill_tab_button(
                                ui,
                                "Settings",
                                self.page == ActivePage::Settings,
                                theme::TOOLBAR_HEIGHT,
                            )
                            .clicked()
                            {
                                self.goto_page(ActivePage::Settings, &ui_state);
                            }
                            if theme::pill_tab_button(
                                ui,
                                "Help",
                                self.page == ActivePage::Help,
                                theme::TOOLBAR_HEIGHT,
                            )
                            .clicked()
                            {
                                self.goto_page(ActivePage::Help, &ui_state);
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;

                                    update_button(&self.ctx, ui, &ui_state);

                                    let putting_label = if self.show_putting_window {
                                        "Putting Cam (open)"
                                    } else {
                                        "Putting Cam"
                                    };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new(putting_label).strong(),
                                            )
                                            .corner_radius(14.0),
                                        )
                                        .on_hover_text(
                                            "Open or focus the native Rust putting tracker window",
                                        )
                                        .clicked()
                                    {
                                        self.open_putting_window(egui_ctx);
                                    }

                                    let cx = MonitorUiContext {
                                        ctx: &self.ctx,
                                        state: &ui_state,
                                    };
                                    self.monitor_panel.toolbar(ui, &cx);

                                    ui.add_space(4.0);

                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("Buy me a coffee")
                                                    .color(theme::on_status(egui_ctx, KOFI_BLUE))
                                                    .strong(),
                                            )
                                            .fill(KOFI_BLUE)
                                            .corner_radius(theme::TOOLBAR_CORNER_RADIUS)
                                            .min_size(egui::vec2(0.0, theme::TOOLBAR_HEIGHT)),
                                        )
                                        .on_hover_text("Tip your devs so they keep the lights on")
                                        .clicked()
                                    {
                                        let _ = open::that("https://ko-fi.com/D1D8VL7RV");
                                    }
                                },
                            );
                        });
                    });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(egui_ctx.style().visuals.panel_fill)
                    // Small breathing room between the toolbar and the page
                    // content so the cards never sit flush under the top bar.
                    .inner_margin(egui::Margin {
                        top: 8,
                        ..egui::Margin::ZERO
                    }),
            )
            .show(egui_ctx, |ui| match self.page {
                // Vertical-only scroll: the content UI's available_width is
                // always the viewport width, so cards/tiles/table size to fit
                // the window instead of inflating to their desired width.
                ActivePage::Home => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| home::render(self, ui, &ui_state));
                }
                ActivePage::Settings => settings::render(self, ui, &ui_state),
                ActivePage::Help => {
                    if !self.kofi_texture_attempted {
                        self.kofi_texture_attempted = true;
                        self.kofi_texture = load_kofi_texture(ui.ctx());
                    }
                    about::render(self, ui, &ui_state);
                }
            });

        if self.show_debug_console {
            debug::render_debug_console(self, egui_ctx, scale_percent);
        }
        let cx = MonitorUiContext {
            ctx: &self.ctx,
            state: &ui_state,
        };
        self.monitor_panel.debug_window(egui_ctx, &cx);
        if self.show_advanced_test_shot {
            test_shot::render(self, egui_ctx, &ui_state);
        }

        let cx = MonitorUiContext {
            ctx: &self.ctx,
            state: &ui_state,
        };
        self.monitor_panel.windows(egui_ctx, &cx);

        if self.show_shot_replay {
            let still_open = if let Some(state) = self.shot_replay_state.as_mut() {
                let window = &mut self.shot_replay_window;
                replay_window::render(&self.ctx, state, window, &ui_state, egui_ctx)
            } else {
                false
            };
            if !still_open {
                self.show_shot_replay = false;
                if let Some(mut state) = self.shot_replay_state.take() {
                    state.stop_all(&self.ctx);
                }
            }
        }

        if let Some(popup) = &mut self.replay_popup {
            if !popup.render(&self.ctx, &ui_state, egui_ctx) {
                popup.stop();
                self.replay_popup = None;
            }
        }

        if self.show_putting_window {
            let still_open = putting_window::render(
                &self.ctx,
                &self.putting_tracker,
                &mut self.putting_window_state,
                scale_percent,
                egui_ctx,
            );
            if !still_open {
                self.close_putting();
            }
        }

        if let Some(tester) = &mut self.tester {
            if !tester.render(scale_percent, egui_ctx) {
                self.tester = None;
            }
        }
        if let Some(window) = &mut self.sessions_window {
            if !window.render(&self.ctx, &ui_state, scale_percent, egui_ctx) {
                self.sessions_window = None;
            }
        }

        if let Some(text) = theme::take_window_failure(egui_ctx) {
            self.ctx.show_snackbar(text, 6);
        }

        // Snackbar overlay
        if let Some((msg, at, duration)) = &ui_state.snackbar {
            if at.elapsed().as_secs_f32() < *duration as f32 {
                let palette = theme::Palette::of(egui_ctx);
                egui::Area::new(egui::Id::new("snackbar_area"))
                    .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -28.0))
                    .show(egui_ctx, |ui| {
                        egui::Frame::new()
                            .fill(palette.snackbar)
                            .stroke(palette.border_stroke())
                            .corner_radius(theme::CORNER_RADIUS)
                            .inner_margin(egui::Margin::symmetric(20, 10))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(msg)
                                        .color(egui::Color32::WHITE)
                                        .size(16.5),
                                );
                            });
                    });
                egui_ctx.request_repaint_after(Duration::from_millis(250));
            } else {
                self.ctx.clear_expired_snackbar();
            }
        }

        // The switch and unsaved-text questions, last so they sit on top.
        self.render_dialogs(egui_ctx);
    }

    fn on_exit(&mut self) {
        // DEF-24: bounded reap of the camera capture thread on app exit (the
        // baseline waited indefinitely). The putting-window close path above
        // keeps `stop_nonblocking` so the UI never stalls on camera I/O.
        self.putting_tracker
            .stop_with_timeout(Duration::from_millis(1000));
        self.monitor_panel.on_exit();
        if let Some(mut state) = self.shot_replay_state.take() {
            state.stop_all(&self.ctx);
        }
        if let Some(mut popup) = self.replay_popup.take() {
            popup.stop();
        }
        self.ctx.send(BackendCommand::Shutdown);
    }
}

/// Top-bar button for an available update, or the progress of its installation.
fn update_button(ctx: &SharedContext, ui: &mut egui::Ui, state: &UiState) {
    let Some(update) = &state.available_update else {
        return;
    };
    let install_state = &state.update_install_state;
    let label = if install_state.is_installing() {
        update_progress_label(install_state)
    } else {
        "Update Available".to_string()
    };
    let text_color = theme::on_status(ui.ctx(), theme::DANGER);
    let button = egui::Button::new(egui::RichText::new(label).color(text_color).strong())
        .fill(theme::DANGER)
        .corner_radius(14.0);
    let self_update = update.can_self_update();
    let hover = if self_update {
        format!("Click to install {} and restart the app", update.tag_name)
    } else {
        format!("Click to download {}", update.tag_name)
    };
    let clicked = ui
        .add_enabled(!install_state.is_busy(), button)
        .on_hover_text(hover)
        .clicked();
    if clicked && self_update {
        ctx.send(BackendCommand::InstallUpdate);
    } else if clicked {
        let _ = open::that(&update.html_url);
    }
    ui.add_space(4.0);
}

/// Short text for what the updater is doing. Empty if it does nothing.
fn update_progress_label(state: &UpdateInstallState) -> String {
    match state {
        UpdateInstallState::Idle | UpdateInstallState::Error(_) => String::new(),
        UpdateInstallState::Checking => "Checking...".to_string(),
        UpdateInstallState::Downloading {
            downloaded,
            total: Some(total @ 1..),
        } => format!("Downloading {}%", (downloaded * 100 / total).min(100)),
        UpdateInstallState::Downloading { downloaded, .. } => {
            format!("Downloading {} MB", downloaded / 1_000_000)
        }
        UpdateInstallState::Verifying => "Verifying...".to_string(),
        UpdateInstallState::Installing => "Installing...".to_string(),
        UpdateInstallState::Restarting => "Restarting...".to_string(),
    }
}

fn load_kofi_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let bytes = include_bytes!("../../assets/githubbutton_sm.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("kofi_btn", color_image, egui::TextureOptions::LINEAR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProContext, WifiMode};

    /// The draft follows the live settings whenever the settings Arc changed
    /// and nothing waits to be saved; while it is dirty, the draft keeps the
    /// unsaved edits.
    #[test]
    fn the_draft_follows_the_live_settings() {
        let dir = std::env::temp_dir().join(format!("mlm2pro-draft-sync-{}", std::process::id()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = AppShell::new(&cc, ctx.clone());

        // A changed setting reaches the draft once the shell has seen it.
        ctx.update_settings(|s| s.open_connect.gs_pro_port = 1234);
        let settings = ctx.snapshot().settings;
        app.sync_draft(&settings);
        assert_eq!(app.settings_draft.open_connect.gs_pro_port, 1234);

        // The same Arc changes nothing.
        ctx.update_settings(|s| s.open_connect.gs_pro_port = 4321);
        app.sync_draft(&settings);
        assert_eq!(app.settings_draft.open_connect.gs_pro_port, 1234);

        // While the draft waits to be saved, it keeps the unsaved edits.
        app.settings_dirty = true;
        app.settings_draft.open_connect.gs_pro_port = 7777;
        let settings = ctx.snapshot().settings;
        app.sync_draft(&settings);
        assert_eq!(app.settings_draft.open_connect.gs_pro_port, 7777);

        // Once saved, the draft follows the new settings Arc again.
        app.settings_dirty = false;
        let settings = ctx.snapshot().settings;
        app.sync_draft(&settings);
        assert_eq!(app.settings_draft.open_connect.gs_pro_port, 4321);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A switch that would disconnect the unit asks first while the unit is
    /// up, and applies at once while it is not.
    #[tokio::test]
    async fn a_switch_asks_while_the_unit_is_up_and_not_while_it_is_down() {
        use crate::launch_monitor::{MonitorCommand, MonitorServices};

        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-switch-ask-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (cmd_tx, _cmds) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        // The shell is built while a product monitor is active; the mock
        // takes over afterwards, the way the backend would.
        let mut app = AppShell::new(&cc, ctx.clone());
        let (event_tx, _events) = tokio::sync::mpsc::unbounded_channel();
        let mut registry = MonitorRegistry::with_defaults();
        registry.register(crate::launch_monitor::mock_monitor::DESCRIPTOR);
        let mock = registry
            .create(
                LaunchMonitorKind::Mock,
                MonitorServices {
                    ctx: ctx.clone(),
                    event_tx,
                },
            )
            .expect("the mock registers");
        ctx.set_active_monitor(&mock);
        ctx.update_settings(|s| s.monitors.active_monitor = LaunchMonitorKind::Mock);
        mock.execute(MonitorCommand::Connect)
            .expect("connect")
            .await;
        assert!(unit_is_up(&ctx), "the mock is connected");

        let pick = || SwitchPick {
            path: "/Monitors/ActiveMonitor",
            value: serde_json::json!(LaunchMonitorKind::Mlm2Pro),
        };

        // Connected: the pick waits for the question, nothing is applied.
        app.pending_switch = Some(pick());
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            app.render_dialogs(egui_ctx);
        });
        assert!(app.switch_confirm.is_some(), "the question is open");
        assert_eq!(
            ctx.get_settings().monitors.active_monitor,
            LaunchMonitorKind::Mock,
            "nothing applied yet"
        );

        // Disconnected: the same pick applies at once.
        mock.execute(MonitorCommand::Disconnect)
            .expect("disconnect")
            .await;
        app.switch_confirm = None;
        app.pending_switch = Some(pick());
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            app.render_dialogs(egui_ctx);
        });
        assert!(app.switch_confirm.is_none(), "no question needed");
        assert_eq!(
            ctx.get_settings().monitors.active_monitor,
            LaunchMonitorKind::Mlm2Pro,
            "applied at once"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Unsaved text asks before leaving the page or closing the window; an
    /// exit that must not wait discards it instead.
    #[test]
    fn unsaved_text_asks_before_leaving_the_page_or_closing() {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-unsaved-ask-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = AppShell::new(&cc, ctx.clone());

        // The simulator address field, with text being typed into it.
        let ip = app.settings_draft.open_connect.gs_pro_ip.clone();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                app.text_edits.field(
                    ui,
                    "sim_ip",
                    "Simulator IP Address",
                    form::TextSection::Simulator,
                    &ip,
                    None,
                    "/OpenConnect/GsProIp",
                    form::valid_address,
                    false,
                    false,
                    true,
                    None,
                    None,
                    &mut app.settings_draft,
                    &mut app.settings_dirty,
                );
            });
        });
        app.text_edits.fill("sim_ip", "192.0.2.55");

        // Switching pages asks first.
        app.page = ActivePage::Settings;
        app.goto_page(ActivePage::Home, &ctx.snapshot());
        assert_eq!(app.page, ActivePage::Settings, "held for the question");
        let question = app.unsaved.as_ref().expect("the question is open");
        assert!(
            question.names.iter().any(|name| name == "Simulator IP Address"),
            "{:?}",
            question.names
        );

        // Discard leaves to the page.
        app.text_edits.clear_all();
        app.resolve_unsaved(UnsavedThen::Page(ActivePage::Home), &egui_ctx);
        assert_eq!(app.page, ActivePage::Home);

        // Save writes the text first.
        app.page = ActivePage::Settings;
        app.text_edits.fill("sim_ip", "10.0.0.1");
        app.goto_page(ActivePage::Help, &ctx.snapshot());
        assert_eq!(app.page, ActivePage::Settings, "held again");
        app.text_edits
            .save_all(&mut app.settings_draft, &mut app.settings_dirty);
        settings::commit_draft(&mut app, &egui_ctx, false);
        assert_eq!(ctx.get_settings().open_connect.gs_pro_ip, "10.0.0.1");
        app.resolve_unsaved(UnsavedThen::Page(ActivePage::Help), &egui_ctx);
        assert_eq!(app.page, ActivePage::Help);

        // Closing the window asks first, too.
        app.page = ActivePage::Settings;
        app.text_edits.fill("sim_ip", "10.0.0.2");
        let mut frame = eframe::Frame::_new_kittest();
        let output = egui_ctx.run(
            egui::RawInput {
                viewport_id: egui::ViewportId::ROOT,
                viewports: std::iter::once((
                    egui::ViewportId::ROOT,
                    egui::ViewportInfo {
                        events: vec![egui::ViewportEvent::Close],
                        ..Default::default()
                    },
                ))
                .collect(),
                ..Default::default()
            },
            |egui_ctx| {
                eframe::App::update(&mut app, egui_ctx, &mut frame);
            },
        );
        let root = &output.viewport_output[&egui::ViewportId::ROOT];
        assert!(
            root.commands.contains(&egui::ViewportCommand::CancelClose),
            "the close is held: {:?}",
            root.commands
        );
        assert!(app.unsaved.is_some(), "the question is open");

        // An exit that must not wait discards instead.
        ctx.update_ui(|ui| ui.should_exit = true);
        let output = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            eframe::App::update(&mut app, egui_ctx, &mut frame);
        });
        let root = &output.viewport_output[&egui::ViewportId::ROOT];
        assert!(root.commands.contains(&egui::ViewportCommand::Close));
        assert!(app.unsaved.is_none(), "discarded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The centre of the text showing `text`, if drawn: for the question's
    /// buttons.
    fn text_center(output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
        fn walk(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
            match shape {
                egui::Shape::Vec(shapes) => {
                    shapes.iter().find_map(|s| walk(s, text))
                }
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.visual_bounding_rect())
                }
                _ => None,
            }
        }
        for shape in &output.shapes {
            if let Some(rect) = walk(&shape.shape, text) {
                return Some(rect.center());
            }
        }
        None
    }

    /// The unsaved-text question (A.5, A.6): Save is unusable while one of
    /// the texts cannot be saved, Cancel drops the switch that waited for
    /// it, and a switch confirmed before the text is not asked again.
    #[test]
    fn unsaved_question_save_cancel_and_the_confirmed_switch() {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-unsaved-q-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = AppShell::new(&cc, ctx.clone());
        let input = |events: Vec<egui::Event>| egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let frame = |app: &mut AppShell, events: Vec<egui::Event>| {
            egui_ctx.run(input(events), |egui_ctx| app.render_dialogs(egui_ctx))
        };
        let click = |app: &mut AppShell, label: &str| {
            // The modal lays out against the screen of the frame before.
            frame(app, Vec::new());
            let out = frame(app, Vec::new());
            let Some(pos) = text_center(&out, label) else {
                return false;
            };
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            frame(app, vec![egui::Event::PointerMoved(pos)]);
            frame(app, vec![button(true)]);
            frame(app, vec![button(false)]);
            frame(app, Vec::new());
            true
        };
        let pick = || SwitchPick {
            path: "/Monitors/ActiveMonitor",
            value: serde_json::json!(LaunchMonitorKind::Sgo),
        };

        // A text being typed that cannot be saved: the address empty. The
        // field is drawn once so it is registered.
        let ip = app.settings_draft.open_connect.gs_pro_ip.clone();
        let _ = egui_ctx.run(input(Vec::new()), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                app.text_edits.field(
                    ui,
                    "sim_ip",
                    "Simulator IP Address",
                    form::TextSection::Simulator,
                    &ip,
                    None,
                    "/OpenConnect/GsProIp",
                    form::valid_address,
                    false,
                    false,
                    true,
                    None,
                    None,
                    &mut app.settings_draft,
                    &mut app.settings_dirty,
                );
            });
        });
        app.text_edits.fill("sim_ip", "");
        app.pending_switch = Some(pick());
        app.open_unsaved_dialog(UnsavedThen::Switch);
        assert!(app.unsaved.is_some());
        assert!(click(&mut app, "Save"), "the Save button shows");
        assert!(
            app.unsaved.is_some(),
            "an unusable text keeps the question open"
        );
        assert!(app.pending_switch.is_some(), "the pick waits");
        assert_eq!(
            ctx.get_settings().monitors.active_monitor,
            LaunchMonitorKind::Mlm2Pro,
            "nothing applied"
        );

        // Cancel drops the pick instead of asking again every frame.
        assert!(click(&mut app, "Cancel"));
        assert!(app.unsaved.is_none());
        assert!(app.pending_switch.is_none(), "the pick is dropped");
        assert_eq!(ctx.get_settings().monitors.active_monitor, LaunchMonitorKind::Mlm2Pro);

        // A usable text: Save applies the already confirmed switch, once.
        app.text_edits.fill("sim_ip", "192.0.2.55");
        app.pending_switch = Some(pick());
        app.open_unsaved_dialog(UnsavedThen::Switch);
        assert!(click(&mut app, "Save"));
        assert_eq!(
            ctx.get_settings().monitors.active_monitor,
            LaunchMonitorKind::Sgo,
            "the confirmed switch applied"
        );
        assert!(app.unsaved.is_none() && app.pending_switch.is_none());
        frame(&mut app, Vec::new());
        assert!(
            app.switch_confirm.is_none(),
            "the confirmed switch is not asked again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Swapping the monitor drops the old monitor's text fields and their
    /// texts (A.7): they cannot be saved or asked about any more.
    #[test]
    fn monitor_swap_drops_the_old_monitors_texts() {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-swap-drop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = AppShell::new(&cc, ctx.clone());
        app.page = ActivePage::Settings;
        let state = ctx.snapshot();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                settings::render(&mut app, ui, &state);
            });
        });
        app.text_edits.fill("wifi_ssid", "HomeNet");
        let live = crate::settings::settings_document(&ctx.get_settings());
        assert!(
            app.text_edits.unsaved(&live)
                .iter()
                .any(|(_, section)| matches!(section, form::TextSection::Monitor(_))),
            "the Wi-Fi name is unsaved"
        );
        app.sync_monitor(&egui_ctx, LaunchMonitorKind::Sgo);
        assert!(
            app.text_edits.unsaved(&live).is_empty(),
            "the old monitor's texts are gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn putting_window_follows_the_putter_with_its_camera() {
        let dir = std::env::temp_dir().join(format!("mlm2pro-ui-putting-{}", std::process::id()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        // No such camera: the tracker keeps trying, which is all that matters.
        ctx.update_settings(|s| s.putting.native_putting.camera_index = 99);
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = AppShell::new(&cc, ctx.clone());
        let mut select = |club: &str| {
            ctx.set_gspro_club(club);
            app.sync_putting_window(&ctx.snapshot());
            assert_eq!(app.show_putting_window, app.putting_tracker.is_running());
            app.show_putting_window
        };
        let auto = |on| ctx.update_settings(|s| s.putting.only_launch_when_putting = on);

        assert!(!select("PT"), "putting is off");
        ctx.set_putting_wanted(true);
        assert!(select("PT"), "as soon as it is on");
        assert!(!select("DR"));
        assert!(select("PT"));
        assert!(select(""), "the simulator went away");
        auto(false);
        assert!(select("DR"), "no longer its business");
        auto(true);
        assert!(!select("DR"), "closes at once when turned on");
        ctx.update_settings(|s| s.putting.use_native_putting = false);
        assert!(!select("PT"), "the external tracker has its own window");

        // Opened by hand with another club: stays until the club changes.
        ctx.update_settings(|s| s.putting.use_native_putting = true);
        assert!(!select("7I"));
        app.open_putting_window(&egui::Context::default());
        app.sync_putting_window(&ctx.snapshot());
        assert!(app.show_putting_window && app.putting_tracker.is_running());
        app.close_putting();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fresh shot video prompt opens the Shot Replay window; the window for
    /// the same shot is only focused again when the second angle arrives.
    #[test]
    fn shot_replay_prompt_opens_the_window_once() {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-ui-replay-prompt-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = AppShell::new(&cc, ctx.clone());

        ctx.record_shot(crate::measurement::ShotRecord {
            shot_number: 1,
            result: "Good".into(),
            club: "7I".into(),
            smash_factor: 1.38,
            club_speed: 85.0,
            ball_speed: 117.3,
            spin_axis: 0.0,
            spin_rate: 6500.0,
            hla: 0.5,
            vla: 18.0,
            back_spin: 6500.0,
            side_spin: 0.0,
            attack_angle: None,
            club_path: None,
        });
        let shot_id = ctx.snapshot().shot_store[0].id.clone();

        // No prompt yet: nothing opens.
        app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        assert!(!app.show_shot_replay);

        // The backend attached a clip: the window opens for that shot.
        ctx.update_ui(|ui| {
            ui.replay_prompt_seq += 1;
            ui.replay_prompt_shot = Some(shot_id.clone());
        });
        app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        assert!(app.show_shot_replay);
        assert_eq!(
            app.shot_replay_state.as_ref().map(|s| s.shot_id.as_str()),
            Some(shot_id.as_str())
        );

        // The Impact clip of the same shot: stays open (the player picks the
        // new angle up on its own), a repeated prompt does nothing.
        ctx.update_ui(|ui| {
            ui.replay_prompt_seq += 1;
            ui.replay_prompt_shot = Some(shot_id.clone());
        });
        app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        assert!(app.show_shot_replay);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replay_waits_for_the_videos_it_is_to_show() {
        let shot = |club: &str, clips: [bool; 2]| {
            let record = crate::measurement::ShotRecord {
                shot_number: 1,
                result: "Good".into(),
                club: club.into(),
                smash_factor: 1.4,
                club_speed: 80.0,
                ball_speed: 112.0,
                spin_axis: 0.0,
                spin_rate: 6000.0,
                hla: 0.0,
                vla: 18.0,
                back_spin: 6000.0,
                side_spin: 0.0,
                attack_angle: None,
                club_path: None,
            };
            let mut shot = StoredShot::new("shot-1".into(), std::time::UNIX_EPOCH, record);
            shot.angle1 = clips[0].then(|| "angle_1.mp4".into());
            shot.angle2 = clips[1].then(|| "angle_2.mp4".into());
            shot
        };
        use ReplayAngle::{Angle1, Angle2, SideBySide};
        let first = shot("7I", [true, false]);
        let both = shot("7I", [true, true]);
        assert!(has_wanted_videos(&first, SideBySide, false), "at once");
        assert!(!has_wanted_videos(&first, SideBySide, true));
        assert!(has_wanted_videos(&both, SideBySide, true));
        assert!(has_wanted_videos(&first, Angle1, true));
        assert!(!has_wanted_videos(&first, Angle2, false));
        let putt = shot("PT", [true, false]);
        assert!(has_wanted_videos(&putt, SideBySide, true), "has only one");
    }

    /// A text on the screen, and the part of the window it may be seen in.
    #[derive(Debug, Clone)]
    struct Drawn {
        text: String,
        rect: egui::Rect,
        clip: egui::Rect,
    }

    /// A drawn rectangle (a card, a field, a scroll area's content) and the
    /// part of the window it may be seen in. A card or a content area wider
    /// than the window shows here even when no text reaches out of it.
    #[derive(Debug, Clone)]
    struct Framed {
        rect: egui::Rect,
        clip: egui::Rect,
    }

    impl Framed {
        fn all(output: &egui::FullOutput) -> Vec<Self> {
            fn add(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Framed>) {
                match shape {
                    egui::Shape::Vec(shapes) => {
                        shapes.iter().for_each(|s| add(s, clip, out))
                    }
                    egui::Shape::Rect(rect) => out.push(Framed {
                        rect: rect.rect,
                        clip,
                    }),
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for shape in &output.shapes {
                add(&shape.shape, shape.clip_rect, &mut out);
            }
            out.retain(|frame| frame.rect.is_positive());
            out
        }
    }

    impl Drawn {
        fn all(output: &egui::FullOutput) -> Vec<Self> {
            fn add(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Drawn>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, clip, out)),
                    egui::Shape::Text(text) => {
                        out.push(Drawn {
                            text: text.galley.text().to_string(),
                            rect: text.visual_bounding_rect(),
                            clip,
                        })
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for shape in &output.shapes {
                add(&shape.shape, shape.clip_rect, &mut out);
            }
            out.retain(|t| t.rect.is_positive() && !t.text.trim().is_empty());
            out
        }
    }

    /// The size windows are drawn in, unless their smallest one is larger, and
    /// what was drawn last in each, by title.
    #[derive(Default)]
    struct Screen {
        size: Option<egui::Vec2>,
        windows: std::collections::BTreeMap<String, (egui::Vec2, Vec<Drawn>, Vec<Framed>)>,
    }

    /// Draws windows like eframe, except that creating one fails as long as
    /// `failures` is above zero.
    ///
    /// After each window, eframe creates all that egui knows of by then. So one
    /// egui only heard of, but nobody has drawn yet, becomes an empty window.
    /// Those are counted in `empty`.
    fn use_fake_windows(
        egui_ctx: &egui::Context,
        failures: &std::rc::Rc<std::cell::Cell<u32>>,
        empty: &std::rc::Rc<std::cell::Cell<u32>>,
        screen: &std::rc::Rc<std::cell::RefCell<Screen>>,
    ) {
        let (failures, empty, screen) = (failures.clone(), empty.clone(), screen.clone());
        egui_ctx.set_embed_viewports(false);
        egui::Context::set_immediate_viewport_renderer(move |ctx, mut window| {
            if failures.get() > 0 {
                failures.set(failures.get() - 1);
                return;
            }
            let id = window.ids.this;
            let smallest = window.builder.min_inner_size.unwrap_or_default();
            let size = screen.borrow().size.map(|size| size.max(smallest));
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, Default::default())).collect(),
                screen_rect: size.map(|s| egui::Rect::from_min_size(egui::Pos2::ZERO, s)),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| (window.viewport_ui_cb)(ctx));
            if let Some(size) = size {
                let title = window.builder.title.clone().unwrap_or_default();
                let drawn = (size, Drawn::all(&output), Framed::all(&output));
                screen.borrow_mut().windows.insert(title, drawn);
            }
            let mut windows = output.viewport_output.iter();
            let undrawn = |(id, window): (&egui::ViewportId, &egui::ViewportOutput)| {
                *id != egui::ViewportId::ROOT && window.builder.title.is_none()
            };
            if windows.any(undrawn) {
                empty.set(empty.get() + 1);
            }
        });
    }

    /// An app whose windows are drawn by [`use_fake_windows`].
    struct WindowTest {
        dir: std::path::PathBuf,
        ctx: SharedContext,
        egui_ctx: egui::Context,
        failures: std::rc::Rc<std::cell::Cell<u32>>,
        empty: std::rc::Rc<std::cell::Cell<u32>>,
        screen: std::rc::Rc<std::cell::RefCell<Screen>>,
        app: AppShell,
        frame: eframe::Frame,
    }

    impl WindowTest {
        fn new(tag: &str) -> Self {
            let name = format!("mlm2pro-ui-windows-{tag}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), tx);
            ctx.update_settings(|s| s.putting.native_putting.camera_index = 99);
            let egui_ctx = egui::Context::default();
            let failures = std::rc::Rc::new(std::cell::Cell::new(0));
            let empty = std::rc::Rc::new(std::cell::Cell::new(0));
            let screen = std::rc::Rc::default();
            let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
            let app = AppShell::new(&cc, ctx.clone());
            Self {
                dir,
                ctx,
                egui_ctx,
                failures,
                empty,
                screen,
                app,
                frame: eframe::Frame::_new_kittest(),
            }
        }

        fn open_all(&mut self) {
            let shot = StoredShot::new(
                "shot-1".into(),
                std::time::UNIX_EPOCH,
                crate::measurement::ShotRecord {
                    shot_number: 1,
                    result: String::new(),
                    club: String::new(),
                    smash_factor: 0.0,
                    club_speed: 0.0,
                    ball_speed: 1.0,
                    spin_axis: 0.0,
                    spin_rate: 0.0,
                    hla: 0.0,
                    vla: 0.0,
                    back_spin: 0.0,
                    side_spin: 0.0,
                    attack_angle: None,
                    club_path: None,
                },
            );
            // The Wi-Fi setup, as nothing is configured.
            self.ctx.update_settings(|s| {
                s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
            });
            let state = self.ctx.snapshot();
            let cx = MonitorUiContext {
                ctx: &self.ctx,
                state: &state,
            };
            assert!(self
                .app
                .monitor_panel
                .intercept_connect(&self.egui_ctx, &cx));
            self.app.open_shot_replay(&shot, &self.egui_ctx);
            self.app.open_putting_window(&self.egui_ctx);
            self.app.open_tester(&self.egui_ctx);
            self.app.open_sessions(&self.egui_ctx);
            self.app.show_debug_console = true;
            self.app.log_export.open = true;
        }

        /// Returns the titles of the windows eframe has to keep open, which are
        /// `None` for one that nobody draws.
        fn draw(&mut self) -> Vec<Option<String>> {
            // The viewport renderer lives in a thread-local slot that the last
            // `WindowTest` to be built claimed. Re-claim it for this draw, or a
            // sibling test would draw this window at the wrong screen size.
            use_fake_windows(&self.egui_ctx, &self.failures, &self.empty, &self.screen);
            let (app, frame) = (&mut self.app, &mut self.frame);
            let size = self.screen.borrow().size;
            let size = size.map(|size| size.max(MIN_MAIN_SIZE.into()));
            let input = egui::RawInput {
                screen_rect: size.map(|s| egui::Rect::from_min_size(egui::Pos2::ZERO, s)),
                ..Default::default()
            };
            let output = self.egui_ctx.run(input, |egui_ctx| {
                eframe::App::update(app, egui_ctx, frame);
            });
            if let Some(size) = size {
                let drawn = (size, Drawn::all(&output), Framed::all(&output));
                self.screen
                    .borrow_mut()
                    .windows
                    .insert(MAIN.to_string(), drawn);
            }
            let windows = output.viewport_output.into_iter();
            let windows = windows.filter(|(id, _)| *id != egui::ViewportId::ROOT);
            windows.map(|(_, window)| window.builder.title).collect()
        }
    }

    /// What the tests call the main window.
    const MAIN: &str = "main";

    impl WindowTest {
        /// With stored shots, and every window open.
        fn with_shots(tag: &str) -> Self {
            let mut test = Self::new(tag);
            for number in 1..=15 {
                let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + number);
                let shot = crate::measurement::ShotRecord {
                    shot_number: number as i32,
                    result: "Good".into(),
                    club: "7I".into(),
                    smash_factor: 1.38,
                    club_speed: 103.25,
                    ball_speed: 163.25,
                    spin_axis: -12.5,
                    spin_rate: 10500.0,
                    hla: -10.5,
                    vla: 18.5,
                    back_spin: 10400.0,
                    side_spin: -1200.0,
                    attack_angle: Some(-10.5),
                    club_path: Some(-10.5),
                };
                let mut shot = StoredShot::new(format!("shot-{number:02}"), at, shot);
                shot.angle1 = Some("angle_1.mp4".into());
                shot.angle2 = Some("angle_2.mp4".into());
                crate::shot_store::save_shot(&test.ctx.shots_dir(), &shot).unwrap();
            }
            test.ctx.load_shot_store();
            test.ctx.refresh_sessions();
            test.open_all();
            let newest = test.ctx.snapshot().shot_store[0].clone();
            test.app.open_shot_replay(&newest, &test.egui_ctx);
            test
        }

        /// Resize all windows and draw until they have settled.
        fn resize(&mut self, width: f32, height: f32) {
            self.screen.borrow_mut().size = Some(egui::vec2(width, height));
            for _ in 0..6 {
                self.draw();
            }
        }

        /// One more frame at the given input time and with these events.
        fn frame_at(&mut self, time: f64, events: Vec<egui::Event>) {
            use_fake_windows(&self.egui_ctx, &self.failures, &self.empty, &self.screen);
            let (app, frame) = (&mut self.app, &mut self.frame);
            let size = self.screen.borrow().size;
            let size = size.map(|size| size.max(MIN_MAIN_SIZE.into()));
            let input = egui::RawInput {
                screen_rect: size.map(|s| egui::Rect::from_min_size(egui::Pos2::ZERO, s)),
                events,
                time: Some(time),
                ..Default::default()
            };
            let output = self.egui_ctx.run(input, |egui_ctx| {
                eframe::App::update(app, egui_ctx, frame);
            });
            if let Some(size) = size {
                let drawn = (size, Drawn::all(&output), Framed::all(&output));
                self.screen
                    .borrow_mut()
                    .windows
                    .insert(MAIN.to_string(), drawn);
            }
        }

        /// Texts of the window whose title contains `title`, and its size.
        fn window(&self, title: &str) -> (egui::Vec2, Vec<Drawn>) {
            let screen = self.screen.borrow();
            let mut windows = screen.windows.iter();
            let found = windows.find(|(name, _)| name.contains(title));
            let (size, texts, _) = found.unwrap_or_else(|| panic!("no {title}")).1;
            (*size, texts.clone())
        }
    }

    /// From the smallest to a large screen and back, in all proportions.
    const SIZES: [(f32, f32); 9] = [
        (1280.0, 720.0),
        (2560.0, 1400.0),
        (0.0, 0.0),
        (3840.0, 2100.0),
        (1920.0, 0.0),
        (0.0, 1400.0),
        (1100.0, 800.0),
        (0.0, 0.0),
        (1280.0, 720.0),
    ];

    /// Nothing may be cut off at the sides of any window, whatever its size:
    /// with every setting changed (every restore button visible), in every
    /// connection mode and on every monitor, with the questions and the text
    /// fields' Save and Cancel buttons shown.
    #[test]
    fn every_window_fits_its_content_at_any_size() {
        let mut test = WindowTest::with_shots("fits");
        // Every setting differs from its default, so every restore button
        // and every "N changed" shows. The zoom stays at 100: this renderer
        // lays a viewport out in pixels, while the real app lays it out in
        // points (pixels / zoom), so a zoomed run here would not represent
        // the real window.
        test.ctx.update_settings(|s| {
            *s = crate::settings::distinctive::settings();
            s.application_settings.ui_scale_percent = 100;
        });
        let mut problems = Vec::new();
        for page in [ActivePage::Home, ActivePage::Settings, ActivePage::Help] {
            test.app.page = page;
            for kind in [
                LaunchMonitorKind::Mlm2Pro,
                LaunchMonitorKind::Sgo,
                LaunchMonitorKind::Mlm2xPro,
            ] {
                // The shell follows the backend to this monitor.
                test.ctx.update_ui(|ui| ui.active_monitor = kind);
                let registry = MonitorRegistry::with_defaults();
                let descriptor = registry.descriptor(kind).expect("registered");
                test.ctx.reset_monitor_state(descriptor);
                // The Settings page grows a Direct Connect hotspot panel;
                // draw it with and without join data, in every mode, plus
                // the USB mode (which has no Wi-Fi join panel at all).
                for (mode, direct_ap) in [
                    (ConnectionMode::NativeWifi, false),
                    (ConnectionMode::NativeWifi, true),
                    (ConnectionMode::Usb, false),
                    (ConnectionMode::ThirdPartyBle, false),
                ] {
                    test.ctx.update_settings(|s| {
                        s.monitors.mlm2pro.connection_mode = mode;
                        s.monitors.mlm2pro.native_wifi.wifi_mode = if direct_ap {
                            WifiMode::DirectAp
                        } else {
                            WifiMode::LocalNetwork
                        };
                    });
                    test.app.settings_draft.monitors.mlm2pro.connection_mode = mode;
                    test.app.settings_draft.monitors.mlm2pro.native_wifi.wifi_mode =
                        if direct_ap {
                            WifiMode::DirectAp
                        } else {
                            WifiMode::LocalNetwork
                        };
                    test.ctx.set_direct_ap_info(
                        "MLM2PRO-AP_12345678901234567890",
                        "hotspot-phrase-1234567890",
                    );
                    test.ctx.set_direct_ap_status("Joined through 192.168.35.100.");
                    // One frame so the text fields register, then texts
                    // being typed: their Save and Cancel buttons show.
                    test.resize(1280.0, 720.0);
                    test.app.text_edits.fill("sim_ip", "10.0.0.1");
                    test.app.text_edits.fill("sim_port", "1234");
                    test.app.text_edits.fill("export_folder", "MyShots");
                    test.app.text_edits.fill("wifi_ssid", "HomeNet");
                    test.app.text_edits.fill("putting_exe", "tracker.exe");
                    // The questions, as overlays over the page.
                    test.app.switch_confirm = Some(SwitchPick {
                        path: "/Monitors/ActiveMonitor",
                        value: serde_json::json!(LaunchMonitorKind::Mlm2Pro),
                    });
                    test.app.unsaved = Some(UnsavedText {
                        names: vec!["Simulator IP Address".to_string()],
                        then: UnsavedThen::Close,
                    });
                    for (width, height) in SIZES {
                        test.resize(width, height);
                        let screen = test.screen.borrow();
                        assert!(screen.windows.len() >= 7, "{:?}", screen.windows.keys());
                        for (title, (size, texts, frames)) in &screen.windows {
                            // Log lines may be longer than the window.
                            if title.contains("Debug") {
                                continue;
                            }
                            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, *size);
                            for Drawn { text, rect, clip } in texts {
                                let clip = clip.intersect(window);
                                let in_rows = rect.y_range().intersects(clip.y_range());
                                if in_rows
                                    && (rect.left() < clip.left() - 1.0
                                        || rect.right() > clip.right() + 1.0)
                                {
                                    let text: String = text.chars().take(40).collect();
                                    problems.push(format!(
                                        "{page:?} {kind:?} {mode:?} direct_ap={direct_ap} {title} {size:?}: {text:?} {rect:?} in {clip:?}"
                                    ));
                                }
                            }
                            // Cards and scroll content wider than the window:
                            // their border is cut off although no text is. Only
                            // the main window and its full-width scroll areas:
                            // other windows scroll their wide tables sideways
                            // on purpose.
                            if title == MAIN {
                                for Framed { rect, clip } in frames {
                                    let clip = clip.intersect(window);
                                    let full_width = clip.min.x <= 0.5
                                        && clip.max.x >= size.x - 0.5;
                                    if !full_width
                                        || !rect.y_range().intersects(clip.y_range())
                                    {
                                        continue;
                                    }
                                    if rect.left() < clip.left() - 1.0
                                        || rect.right() > clip.right() + 1.0
                                    {
                                        problems.push(format!(
                                            "{page:?} {kind:?} {mode:?} direct_ap={direct_ap} {title} {size:?}: rect {rect:?} in {clip:?}"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    test.app.switch_confirm = None;
                    test.app.unsaved = None;
                    test.app.text_edits.clear_all();
                }
            }
        }
        let shown = problems
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(problems.is_empty(), "{} cut off:\n{shown}", problems.len());
    }





    /// At the smallest window, with every setting changed, no label or
    /// control of a settings row leaves its column or runs under the restore
    /// slot reserved at the row's right edge, on every monitor and in every
    /// connection mode.
    #[test]
    fn rows_stay_in_their_column_at_the_minimum_width() {
        let mut test = WindowTest::new("rows-fit");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            *s = crate::settings::distinctive::settings();
            s.application_settings.ui_scale_percent = 100;
        });
        test.app.settings_draft = test.ctx.get_settings();
        let mut problems = Vec::new();
        for kind in [
            LaunchMonitorKind::Mlm2Pro,
            LaunchMonitorKind::Sgo,
            LaunchMonitorKind::Mlm2xPro,
        ] {
            test.ctx.update_ui(|ui| ui.active_monitor = kind);
            let registry = MonitorRegistry::with_defaults();
            let descriptor = registry.descriptor(kind).expect("registered");
            test.ctx.reset_monitor_state(descriptor);
            for mode in [
                ConnectionMode::ThirdPartyBle,
                ConnectionMode::NativeWifi,
                ConnectionMode::Usb,
            ] {
                test.ctx.update_settings(|s| s.monitors.mlm2pro.connection_mode = mode);
                test.app.settings_draft.monitors.mlm2pro.connection_mode = mode;
                // The Launch Monitor card, with its checkbox rows, in view.
                test.egui_ctx.data_mut(|d| {
                    d.insert_temp(egui::Id::new("settings_scroll_target"), 2usize);
                });
                test.resize(960.0, 560.0);
                let (size, texts, frames) = {
                    let screen = test.screen.borrow();
                    screen.windows[MAIN].clone()
                };
                // The two columns of a card at this width: tree 220, the
                // scroll frame's margins 20/24, the card's 20/20, a 32 gap.
                let inner_left = 220.0 + 20.0 + 20.0;
                let inner_right = size.x - 24.0 - 20.0;
                let col_w = (inner_right - inner_left - 32.0) / 2.0;
                let cols = [
                    (inner_left, inner_left + col_w),
                    (inner_left + col_w + 32.0, inner_right),
                ];
                // A checkbox row: the checkbox widget's frame is box plus
                // label, one or two lines tall. Menus, number boxes and
                // buttons are right-aligned short of the slot and the text
                // boxes are taller, so neither can reach it.
                let bands: Vec<(f32, f32, egui::Rect)> = frames
                    .iter()
                    .filter(|f| {
                        f.rect.height() >= 14.0
                            && f.rect.height() <= 27.0
                            && f.rect.width() >= 14.0
                            && f.rect.width() <= 400.0
                    })
                    .map(|f| (f.rect.min.y - 2.0, f.rect.max.y + 2.0, f.rect))
                    .collect();
                for Drawn { text, rect, .. } in &texts {
                    // Not the tree and not the top bar.
                    if rect.min.x < 230.0 || rect.min.y < 62.0 || rect.min.y > size.y {
                        continue;
                    }
                    // A row's band: a control frame at the same height that
                    // also sits under the text, so a note beside a checkbox in
                    // the other column is not taken for one.
                    let hit: Vec<&egui::Rect> = bands
                        .iter()
                        .filter(|(y0, y1, f)| {
                            rect.min.y < *y1
                                && rect.max.y > *y0
                                && rect.min.x < f.max.x
                                && rect.max.x > f.min.x
                        })
                        .map(|(_, _, f)| f)
                        .collect();
                    if hit.is_empty() {
                        // Not in a row: a hint or a note, full width is fine.
                        continue;
                    }
                    let ci = if rect.center().x < (cols[0].1 + cols[1].0) / 2.0 {
                        0
                    } else {
                        1
                    };
                    let (lo, hi) = cols[ci];
                    if rect.min.x < lo - 1.0 || rect.max.x > hi + 1.0 {
                        let t: String = text.chars().take(40).collect();
                        problems.push(format!(
                            "{kind:?} {mode:?}: {t:?} {rect:?} leaves column [{lo}, {hi}]"
                        ));
                    }
                    // A label of the row must not run under the restore slot.
                    let slot_lo = hi - 26.0;
                    if rect.max.x > slot_lo - 0.5 && rect.min.x < hi {
                        let t: String = text.chars().take(40).collect();
                        problems.push(format!(
                            "{kind:?} {mode:?}: {t:?} {rect:?} under the restore slot of [{lo}, {hi}]"
                        ));
                    }
                }
            }
        }
        let shown = problems
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(problems.is_empty(), "{} rows misplaced:\n{shown}", problems.len());
    }

    /// Clicking a navigation tree entry scrolls its card into view, at once.
    #[test]
    fn tree_click_scrolls_to_the_card() {
        let mut test = WindowTest::new("tree-scroll");
        test.app.page = ActivePage::Settings;
        test.resize(960.0, 560.0);
        // The tree entry for the Video card.
        let pos = {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text == "Video & Alignment" && d.rect.min.x < 220.0)
                .map(|d| d.rect.center())
                .expect("the tree entry")
        };
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        test.frame_at(0.0, vec![egui::Event::PointerMoved(pos)]);
        test.frame_at(0.0, vec![button(true)]);
        test.frame_at(0.0, vec![button(false)]);
        test.frame_at(0.0, Vec::new());
        let (_, texts, _) = {
            let screen = test.screen.borrow();
            screen.windows[MAIN].clone()
        };
        let card = texts
            .iter()
            .find(|d| d.text == "Video & Alignment" && d.rect.min.x > 220.0)
            .expect("the card title");
        assert!(
            card.rect.min.y >= 54.0 && card.rect.max.y <= 560.0,
            "the card scrolled into view: {:?}",
            card.rect
        );
    }

    /// The Settings page at the smallest window: every card and its content
    /// must stay inside the viewport, with its right border and margin in
    /// view, in every connection mode. The ball menu shows the long default
    /// label, the one that overflows a column.
    #[test]
    fn settings_cards_fit_the_window_at_the_minimum_width() {
        let mut test = WindowTest::new("min-width");
        test.app.page = ActivePage::Settings;
        // Distinctive keeps every restore button visible; the ball is the
        // default, whose label is the longest one.
        test.ctx.update_settings(|s| {
            *s = crate::settings::distinctive::settings();
            s.application_settings.ui_scale_percent = 100;
            s.monitors.mlm2pro.ball_type =
                crate::launch_monitor::mlm2pro::settings::BallType::ChromeSoftX;
        });
        test.app.settings_draft = test.ctx.get_settings();
        let mut problems = Vec::new();
        for mode in [
            ConnectionMode::ThirdPartyBle,
            ConnectionMode::NativeWifi,
            ConnectionMode::Usb,
        ] {
            test.ctx.update_settings(|s| s.monitors.mlm2pro.connection_mode = mode);
            test.app.settings_draft.monitors.mlm2pro.connection_mode = mode;
            // Scroll to the Launch Monitor card so it is drawn in the view.
            test.egui_ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new("settings_scroll_target"), 2usize);
            });
            test.resize(960.0, 560.0);
            let (size, texts, frames) = {
                let screen = test.screen.borrow();
                screen.windows[MAIN].clone()
            };
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for Framed { rect, .. } in &frames {
                // The cards (and not the full-width panels, which reach the
                // window edge by design, nor the scroll content wrapper, whose
                // right edge owns the margin): their right border and margin
                // must be inside the viewport.
                if rect.width() > 300.0
                    && rect.height() > 40.0
                    && rect.min.x > 230.0
                    && (rect.right() > window.right() - 12.0 || rect.left() < window.left())
                {
                    problems.push(format!("{mode:?}: block {rect:?} outside {window:?}"));
                }
            }
            for Drawn { text, rect, clip } in &texts {
                let clip = clip.intersect(window);
                if rect.y_range().intersects(clip.y_range())
                    && (rect.left() < clip.left() - 1.0 || rect.right() > clip.right() + 1.0)
                {
                    let text: String = text.chars().take(40).collect();
                    problems.push(format!("{mode:?}: {text:?} {rect:?} in {clip:?}"));
                }
            }
        }
        let shown = problems
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(problems.is_empty(), "{} cut off:\n{shown}", problems.len());
    }

    /// The About page and the top bar while there is an update, in every state.
    #[test]
    fn updates_are_offered_and_fit_at_any_size() {
        let mut test = WindowTest::new("updates");
        test.app.page = ActivePage::Help;
        test.app.help_page = about::HelpPage::About;
        let update = |self_update: bool| crate::updates::UpdateInfo {
            tag_name: "preview-12-10-10-1234".into(),
            html_url: "https://example.test/release".into(),
            asset_name: Some("a.tar.gz".into()),
            asset_url: Some("https://example.test/a.tar.gz".into()),
            sha256sums_url: self_update.then(|| "https://example.test/SHA256SUMS.txt".into()),
            body: None,
            is_prerelease: true,
        };
        let downloading = UpdateInstallState::Downloading {
            downloaded: 45_000_000,
            total: Some(100_000_000),
        };
        let long_error = "The app folder cannot be written to. ".repeat(12);
        let cases = [
            (None, UpdateInstallState::Idle, "Up to Date"),
            (None, UpdateInstallState::Checking, "Checking..."),
            (
                Some(update(true)),
                UpdateInstallState::Idle,
                "Install Update & Restart",
            ),
            (
                Some(update(false)),
                UpdateInstallState::Idle,
                "Download the New Version",
            ),
            (Some(update(true)), downloading, "Downloading 45%"),
            (
                Some(update(true)),
                UpdateInstallState::Error(long_error.clone()),
                long_error.as_str(),
            ),
        ];
        for (available, state, expected) in cases {
            test.ctx.update_ui(|ui| {
                ui.available_update = available;
                ui.update_install_state = state;
            });
            for (width, height) in SIZES {
                test.resize(width, height);
                let (size, texts) = test.window(MAIN);
                assert!(texts.iter().any(|t| t.text == expected), "no {expected}");
                let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                for Drawn { text, rect, clip } in &texts {
                    let clip = clip.intersect(window);
                    assert!(
                        !rect.y_range().intersects(clip.y_range())
                            || (rect.left() >= clip.left() - 1.0
                                && rect.right() <= clip.right() + 1.0),
                        "{text:?} {rect:?} in {clip:?} at {size:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_app_closes_for_an_installed_update() {
        let test = WindowTest::new("update-exit");
        let WindowTest { ctx, egui_ctx, .. } = &test;
        let mut app = AppShell::new(
            &eframe::CreationContext::_new_kittest(egui_ctx.clone()),
            ctx.clone(),
        );
        let mut frame = eframe::Frame::_new_kittest();
        let mut closes = || {
            let output = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
                eframe::App::update(&mut app, egui_ctx, &mut frame);
            });
            let root = &output.viewport_output[&egui::ViewportId::ROOT];
            root.commands.contains(&egui::ViewportCommand::Close)
        };
        assert!(!closes());
        ctx.update_ui(|ui| ui.should_exit = true);
        assert!(closes());
    }

    /// The controls of a replay have to stay in reach below the video.
    #[test]
    fn replay_controls_stay_in_the_window() {
        let mut test = WindowTest::with_shots("replay-controls");
        for (width, height) in SIZES {
            test.resize(width, height);
            let (size, texts) = test.window("Shot Replay");
            for label in ["Play", "+1f", "Speed:", "Angle 2", "Launch V"] {
                let text = texts.iter().find(|t| t.text == label);
                let rect = text
                    .unwrap_or_else(|| panic!("no {label} at {size:?}"))
                    .rect;
                assert!(rect.bottom() <= size.y, "{label} {rect:?} at {size:?}");
            }
        }
    }

    /// The table takes the whole width and height, also after the window grew.
    #[test]
    fn the_shot_table_scales_with_the_window() {
        let mut test = WindowTest::with_shots("table");
        for (width, height) in SIZES {
            test.resize(width, height);
            let (size, texts) = test.window(MAIN);
            let header = |title: &str| {
                let text = texts.iter().rfind(|t| t.text == title);
                text.unwrap_or_else(|| panic!("no {title} at {size:?}"))
                    .rect
            };
            let (first, last) = (header("Shot"), header("Replay"));
            // The last column is as wide as the others, about.
            let column = size.x / 13.0;
            assert!(
                last.left() > size.x - 1.5 * column - 40.0,
                "{last:?} {size:?}"
            );
            assert!(last.right() < size.x, "{last:?} {size:?}");
            assert!(first.left() < 40.0);
            let rows = texts.iter().filter(|t| t.text == "163.25 mph");
            let visible = rows.filter(|t| t.clip.contains_rect(t.rect)).count();
            let expected = ((size.y - first.bottom() - 60.0) / 40.0).clamp(0.0, 15.0);
            assert!(
                visible as f32 >= expected.floor(),
                "{visible} rows at {size:?}"
            );
        }
    }

    /// What a window looks like depends on its size, not on the ones before.
    #[test]
    fn resizing_back_and_forth_leaves_no_traces() {
        let mut resized = WindowTest::with_shots("resized");
        for (width, height) in SIZES {
            resized.resize(width, height);
        }
        for (width, height) in [(1280.0, 720.0), (2560.0, 1400.0)] {
            resized.resize(width, height);
            let mut fresh = WindowTest::with_shots("fresh");
            fresh.resize(width, height);
            for window in [MAIN, "Sessions", "Shot Replay"] {
                let (_, after) = resized.window(window);
                let (_, before) = fresh.window(window);
                let texts = |drawn: &[Drawn]| {
                    let texts = drawn.iter().map(|t| t.text.clone());
                    texts.collect::<Vec<_>>()
                };
                assert_eq!(texts(&after), texts(&before), "{window}");
                for (a, b) in after.iter().zip(&before) {
                    let off = (a.rect.min - b.rect.min).length();
                    assert!(off < 1.5, "{window} at {width}: {a:?} was {b:?}");
                }
            }
        }
    }

    impl Drop for WindowTest {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Asking for the focus of a window that was not shown yet made eframe open
    /// an empty black one that could not be closed, and crash.
    #[test]
    fn opening_windows_at_once_creates_exactly_these() {
        let mut test = WindowTest::new("once");
        // Between two frames, like from another thread or a late click.
        test.open_all();
        for _ in 0..3 {
            let windows = test.draw();
            assert_eq!(windows.len(), 7, "{windows:?}");
            assert!(windows.iter().all(Option::is_some), "{windows:?}");
        }
        // And while nothing is drawn for them: closed by the user, reopened.
        test.app.tester = None;
        assert_eq!(test.draw().len(), 6);
        test.app.open_tester(&test.egui_ctx);
        test.app.open_tester(&test.egui_ctx);
        let windows = test.draw();
        assert!(windows.len() == 7 && windows.iter().all(Option::is_some));
        assert_eq!(test.empty.get(), 0, "empty windows");
    }

    /// `theme::focus_window` explains why.
    #[test]
    fn nobody_sends_commands_to_windows_that_may_not_exist() {
        fn check(dir: &std::path::Path) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    check(&path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let code = std::fs::read_to_string(&path).unwrap();
                    let call = concat!(".send_viewport_", "cmd_to(");
                    assert!(!code.contains(call), "{}", path.display());
                }
            }
        }
        check(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
    }

    #[test]
    fn a_window_that_cannot_be_created_does_not_crash_the_app() {
        let mut test = WindowTest::new("fails");
        test.app.open_putting_window(&test.egui_ctx);
        test.draw();

        // It is given up at once, the others stay.
        test.app.open_tester(&test.egui_ctx);
        test.app.show_putting_window = false;
        test.failures.set(1);
        test.draw();
        assert!(test.app.tester.is_none());
        let (message, ..) = test.ctx.snapshot().snackbar.expect("the user is told");
        assert!(message.contains("OpenConnect Tester"), "{message}");

        // Opening it again works.
        test.app.open_tester(&test.egui_ctx);
        test.draw();
        assert!(test.app.tester.is_some());

        test.open_all();
        test.failures.set(u32::MAX);
        test.draw();
        let app = &test.app;
        assert!(app.tester.is_none() && !app.show_putting_window && !app.show_shot_replay);
        assert!(app.sessions_window.is_none() && !app.show_debug_console);
        assert!(!app.putting_tracker.is_running(), "camera released");
    }

    #[test]
    fn the_driver_ui_follows_the_backend() {
        let dir = std::env::temp_dir().join(format!("mlm2pro-ui-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = AppShell::new(&cc, ctx.clone());
        let mut frame = eframe::Frame::_new_kittest();
        let mut shown = || {
            let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
                eframe::App::update(&mut app, egui_ctx, &mut frame);
            });
            (app.monitor.kind, app.monitor_panel.kind())
        };
        let (mlm2pro, sgo) = (LaunchMonitorKind::Mlm2Pro, LaunchMonitorKind::Sgo);

        // Saved, but the old monitor is still being disconnected.
        ctx.update_settings(|s| s.monitors.active_monitor = sgo);
        assert_eq!(shown(), (mlm2pro, mlm2pro));

        for kind in [sgo, LaunchMonitorKind::Mlm2xPro, mlm2pro] {
            let monitors = MonitorRegistry::with_defaults();
            ctx.reset_monitor_state(monitors.descriptor(kind).unwrap());
            assert_eq!(shown(), (kind, kind));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
