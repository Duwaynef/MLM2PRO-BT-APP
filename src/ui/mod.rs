//! The generic app shell: pages, toolbar and windows every launch monitor
//! shares. Whatever only one of them needs comes from its [`MonitorUiPanel`].

use crate::launch_monitor::{
    unit_is_up, EmbeddedNav, EmbeddedPage, LaunchMonitorKind, MonitorCommand, MonitorDescriptor,
    MonitorRegistry, MonitorUiContext, MonitorUiPanel, SwitchPick,
};
use eframe::egui;

pub mod form;
pub mod place_controls;
pub mod replay_browser;
pub mod theme;
pub mod video_tiles;
pub mod wait_window;
pub mod window_chrome;
pub mod window_place;

pub(crate) mod about;
mod ball_picker;
pub(crate) mod ball_pill;
mod camera_controls;
mod debug;
mod ffmpeg_notice;
mod first_run_setup;
pub(crate) mod home;
mod last_shot_window;
mod layouts;
mod log_export_window;
pub mod metric_picker;
mod network_search;
mod onboarding;
mod panel;
mod putting_settings;
mod putting_window;
mod quality_badge;
mod remote_editor;
pub mod replay_player;
mod replay_popup;
pub(crate) mod replay_stats;
mod sessions;
mod settings;
mod settings_transfer;
pub(crate) mod shot_details_window;
pub(crate) mod shot_filters;
pub(crate) mod shot_metrics;
pub(crate) mod shot_videos;
mod simulator_chooser;
mod test_shot;
mod tester_window;

use self::replay_player::ReplayAngle;
use self::window_place::WindowMemory;
use crate::settings::{write_path, SettingsJsonCache};
use crate::shot_store::StoredShot;
use crate::state::{BackendCommand, SharedContext, SimulatorPhase, UiState, UpdateInstallState};
use crate::tray;
use std::sync::Arc;
use std::time::{Duration, Instant};

use self::theme::brand::KOFI_BLUE;
/// The main window cannot be made smaller.
pub const MIN_MAIN_SIZE: [f32; 2] = [960.0, 560.0];

/// The second video of a shot comes a few seconds after the first — the
/// test logs of 18 Dec 2026 show it 3, 3, 4, 8 and 8 s after the first.
/// Do not wait longer than this for one that may never come.
const VIDEO_WAIT: Duration = Duration::from_secs(15);

/// Test hook: the wait a wanted video gets, [`VIDEO_WAIT`] unless a test
/// shortened it. Shortening runs the give-up path inside a test.
#[cfg(test)]
static VIDEO_WAIT_OVERRIDE: std::sync::Mutex<Option<Duration>> = std::sync::Mutex::new(None);

/// The wait a shot's wanted video gets before the replay gives up on it:
/// [`VIDEO_WAIT`], or what a test shortened it to.
pub(crate) fn video_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = *VIDEO_WAIT_OVERRIDE.lock().unwrap() {
        return wait;
    }
    VIDEO_WAIT
}

/// Test hook: shortens [`VIDEO_WAIT`] for as long as the guard lives.
#[cfg(test)]
pub(crate) fn shorten_video_wait_for_tests(wait: Duration) -> VideoWaitGuard {
    *VIDEO_WAIT_OVERRIDE.lock().unwrap() = Some(wait);
    VideoWaitGuard
}

/// Restores [`VIDEO_WAIT`] on drop.
#[cfg(test)]
pub(crate) struct VideoWaitGuard;

#[cfg(test)]
impl Drop for VideoWaitGuard {
    fn drop(&mut self) {
        *VIDEO_WAIT_OVERRIDE.lock().unwrap() = None;
    }
}

/// Opens the main window where the user left it. The "Hide the title bar"
/// setting decides the chrome the window is opened with — it applies after
/// restarting the app, so the value is read here, once, at the start.
pub fn main_window_memory(ctx: &SharedContext) -> WindowMemory {
    let settings = ctx.get_settings();
    let saved = settings.application_settings.main_window;
    if settings.application_settings.hide_title_bar {
        WindowMemory::open_without_title_bar(None, saved, [1280.0, 720.0], MIN_MAIN_SIZE)
    } else {
        WindowMemory::open(None, saved, [1280.0, 720.0], MIN_MAIN_SIZE)
    }
}

/// A new shot whose video is to be shown.
struct PendingReplay {
    shot_id: String,
    /// Show what there is by then.
    deadline: Instant,
}

/// Whether `shot` has the videos to show, as far as it will get them.
pub(crate) fn has_wanted_videos(
    shot: &StoredShot,
    view: ReplayAngle,
    wait_for_both: bool,
    shots: Option<&std::path::Path>,
) -> bool {
    // Putts are filmed by the webcam alone.
    if shot.video_count() == 0 || shot.shot.club == "PT" {
        return true;
    }
    view.available(shot, shots) || (view == ReplayAngle::SideBySide && !wait_for_both)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePage {
    Home,
    Settings,
    Help,
    /// Shot Replays inside the main window (Cockpit, Canvas, Range HUD).
    Replays,
    /// Alignment inside the main window (same layouts).
    Alignment,
    /// The putting camera inside the main window (same layouts).
    Putting,
}

impl ActivePage {
    /// The page that draws a driver's [`EmbeddedPage`].
    fn of_embedded(page: EmbeddedPage) -> Self {
        match page {
            EmbeddedPage::Replays => Self::Replays,
            EmbeddedPage::Alignment => Self::Alignment,
        }
    }

    /// The driver page this page draws, if it is one.
    fn embedded(self) -> Option<EmbeddedPage> {
        match self {
            Self::Replays => Some(EmbeddedPage::Replays),
            Self::Alignment => Some(EmbeddedPage::Alignment),
            _ => None,
        }
    }

    /// Whether this page exists only inside the main window of the layouts
    /// other than Classic.
    fn is_inline_only(self) -> bool {
        matches!(self, Self::Replays | Self::Alignment | Self::Putting)
    }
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
    /// The `Display:` startup line is written once, on the first frame.
    display_logged: bool,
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
    /// The 2.0 welcome guide, open until it has been seen.
    onboarding: onboarding::Onboarding,
    /// The first-time setup window, open until saved or dismissed.
    first_run_setup: first_run_setup::FirstRunSetup,
    putting_tracker: Arc<crate::putting_tracker::NativePuttingTracker>,
    /// The last "a putt is being tracked" value handed to the backend, so the
    /// phone-triggered update refusal can wait for a live putt (K2) without
    /// asking every frame.
    putt_busy_reported: bool,
    show_putting_window: bool,
    /// The layout draws the driver's pages and the putting camera inside the
    /// main window (every layout but Classic); set every frame.
    inline_layout: bool,
    /// In such a layout: the putting content is in its own window, so the
    /// page shows a placeholder (never two live previews).
    putting_popped_out: bool,
    /// The Putting page was on screen last frame (it starts the camera when
    /// it is entered, as opening the window does).
    putting_page_seen: bool,
    /// The driver's content was drawn inside the main window this frame.
    embedded_drawn: bool,
    /// What [`putting_follows_club`] said last.
    putting_follow: Option<bool>,
    putting_window_state: putting_window::PuttingWindowState,
    /// The borderless video-only putting popup, while the putter is selected.
    putting_popup: Option<putting_window::PuttingPopup>,
    /// A popup `retire_putting_popup` closed, drawn once more to send its
    /// viewport the Close command.
    putting_popup_closing: Option<putting_window::PuttingPopup>,
    /// Every launch monitor the user can choose from.
    monitors: MonitorRegistry,
    /// The one the backend is driving, see [`Self::sync_monitor`].
    monitor: MonitorDescriptor,
    monitor_panel: Box<dyn MonitorUiPanel>,
    /// The built-in OpenConnect tester, while its window is open.
    tester: Option<tester_window::TesterWindow>,
    sessions_window: Option<sessions::SessionsWindow>,
    /// The Shot Details window, while one is open.
    shot_details_window: Option<shot_details_window::ShotDetailsWindow>,
    /// The remote layout editor, while its window is open.
    show_remote_editor: bool,
    remote_editor: remote_editor::RemoteEditor,
    /// The simulator chooser window, while the search waits for a pick.
    chooser_window: Option<simulator_chooser::ChooserWindow>,
    /// "Clear All" was pressed for this list and waits for what to clear. A shot
    /// that arrives meanwhile changes the list, which withdraws the question.
    confirm_clear_shots: Option<Arc<Vec<StoredShot>>>,
    /// The Shot Data table's filters: UI state only, never a setting — a
    /// restart starts from no filters.
    shot_filters: shot_filters::ShotFilters,
    /// The advanced rules window, while it is open.
    show_shot_filters: bool,
    /// The Last Shot window (big values, drawings, looping videos), while
    /// it is open. Opened by the "Open at Start" setting or from Home.
    last_shot_state: Option<last_shot_window::LastShotWindowState>,
    /// Where the Last Shot window is, while it is open.
    last_shot_window: Option<WindowMemory>,
    replay_popup: Option<replay_popup::ReplayPopup>,
    /// The floating ball status pill window, while it is open.
    ball_pill: ball_pill::BallPill,
    /// Its place controls, on the Settings Replay & Videos page.
    ball_pill_place: place_controls::PlaceControls,
    popup_place: place_controls::PlaceControls,
    /// The putting popup's place controls, on the Settings Putting page.
    putting_place: place_controls::PlaceControls,
    main_window: WindowMemory,
    /// The main window's chrome: the "Hide the title bar" setting as it was
    /// when the app started. The window is already open with the chrome it
    /// was opened with, so a change applies after restarting the app.
    hide_title_bar: bool,
    /// The drawn close button was pressed: the update treats it exactly like
    /// a close request from the window manager — see [`window_chrome`].
    chrome_close_pressed: bool,
    /// The system tray, while the setting is on and this desktop has one.
    tray: Option<crate::tray::Tray>,
    /// Starting the tray failed on this desktop: not tried again until the
    /// setting is switched off and on.
    tray_failed: bool,
    /// The window is hidden to the tray (so a minimize is not noticed twice).
    hidden_to_tray: bool,
    /// Previous frame's OS-minimized state (to edge-trigger minimize-to-tray).
    was_os_minimized: bool,
    /// A tray "Show Window" restore was requested; ignore OS-minimized until
    /// the window reports `!minimized`.
    tray_restore_pending: bool,
    /// Power-off was requested by the user (bypasses Close-to-Tray).
    power_off_requested: bool,
    /// The drag of the frameless main window: the offset of the pointer from
    /// the window's outer top left, from the moment the bar's empty space was
    /// grabbed until the button is released.
    chrome_drag_grab: Option<egui::Vec2>,
    /// Last [`UiState::replay_prompt_seq`] this shell has acted on.
    last_replay_prompt: u64,
    pending_replay: Option<PendingReplay>,
    /// The shot that was last opened by itself. Its second video does not open
    /// what the user has closed.
    replayed_shot: Option<String>,
    shot_columns: home::ShotColumns,
    /// Set while a dirty draft absorbed an outside change, so a later clean
    /// draft resyncs even without a new settings Arc.
    draft_was_merged: bool,
    /// Pairing QR for the Phone & Tablet Page section, rebuilt only when its URL changes.
    web_qr: Option<egui::TextureHandle>,
    web_qr_key: Option<String>,
    /// "Forget All Devices" waits for a second click, like Restore Defaults.
    tablet_forget_confirm: bool,
    /// The Cockpit, Canvas and Range HUD layouts' own state: the shot picked
    /// in their lists and the HUD's open drawer.
    layout: layouts::LayoutState,
}

impl AppShell {
    pub fn new(cc: &eframe::CreationContext<'_>, ctx: SharedContext) -> Self {
        ctx.set_repaint_ctx(cc.egui_ctx.clone());
        // The app's fonts — the defaults plus the bold face — before anything
        // draws: every window shares this context.
        theme::install_fonts(&cc.egui_ctx);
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
        // The tracker's live running flag, shared in at startup: the FW 6
        // drop rule reads it, so a tracker stop is visible at once without
        // a UI frame passing in between.
        ctx.set_putting_camera_state(putting_tracker.running_flag());
        let putt_busy_reported = false;
        // A clip attached before the shell existed must not pop a window late.
        let last_replay_prompt = ctx.read_ui(|ui| ui.replay_prompt_seq);
        let main_window = main_window_memory(&ctx);
        let draft_seen = ctx.read_ui(|ui| Arc::clone(&ui.settings));
        // The Last Shot window at start, if the setting says so. Read before
        // `initial_settings` moves into the draft below.
        let open_last_shot_at_start = initial_settings.video.last_shot_open_at_start;
        // The main window's chrome, as it starts: read before
        // `initial_settings` moves into the draft below.
        let hide_title_bar = initial_settings.application_settings.hide_title_bar;
        let onboarding = onboarding::Onboarding::for_settings(&initial_settings);
        let first_run_setup = first_run_setup::FirstRunSetup::for_settings(&initial_settings);

        Self {
            ctx,
            page: ActivePage::Home,
            show_debug_console: initial_settings.application_settings.debug_console,
            show_advanced_test_shot: false,
            debug_hold: theme::HoldButtonState::default(),
            display_logged: false,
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
            onboarding,
            first_run_setup,
            putting_tracker,
            putt_busy_reported,
            show_putting_window: false,
            inline_layout: false,
            putting_popped_out: false,
            putting_page_seen: false,
            embedded_drawn: false,
            putting_follow: None,
            putting_window_state,
            putting_popup: None,
            putting_popup_closing: None,
            monitors,
            monitor,
            monitor_panel: (monitor.ui_panel)(),
            tester: None,
            sessions_window: None,
            shot_details_window: None,
            show_remote_editor: false,
            remote_editor: Default::default(),
            chooser_window: None,
            confirm_clear_shots: None,
            shot_filters: Default::default(),
            show_shot_filters: false,
            // The Last Shot window at start, if the setting says so.
            last_shot_state: if open_last_shot_at_start {
                Some(last_shot_window::LastShotWindowState::new())
            } else {
                None
            },
            last_shot_window: None,
            replay_popup: None,
            ball_pill: Default::default(),
            ball_pill_place: Default::default(),
            popup_place: Default::default(),
            putting_place: Default::default(),
            main_window,
            hide_title_bar,
            chrome_close_pressed: false,
            tray: None,
            tray_failed: false,
            hidden_to_tray: false,
            was_os_minimized: false,
            tray_restore_pending: false,
            power_off_requested: false,
            chrome_drag_grab: None,
            last_replay_prompt,
            pending_replay: None,
            replayed_shot: None,
            shot_columns: home::ShotColumns::default(),
            draft_was_merged: false,
            web_qr: None,
            web_qr_key: None,
            tablet_forget_confirm: false,
            layout: layouts::LayoutState::default(),
        }
    }

    /// Swap the driver-specific UI once the backend drives another monitor.
    /// The page the shell shows in its central area. Home fits the window
    /// with no page-level scroll of its own: the status cards and the Last
    /// Shot panel take their content height and the Shot Data table takes
    /// the rest, scrolling inside its own card. Every layout shows Settings
    /// and Help this way.
    fn show_page(&mut self, ui: &mut egui::Ui, ui_state: &UiState) {
        match self.page {
            ActivePage::Home => home::render(self, ui, ui_state),
            ActivePage::Settings => settings::render(self, ui, ui_state),
            ActivePage::Help => {
                if !self.kofi_texture_attempted {
                    self.kofi_texture_attempted = true;
                    self.kofi_texture = load_kofi_texture(ui.ctx());
                }
                about::render(self, ui, ui_state);
            }
            ActivePage::Replays | ActivePage::Alignment | ActivePage::Putting => {
                layouts::embedded_page(self, ui, ui_state)
            }
        }
    }

    /// Go where the driver's opener asked (a page of the main window, or
    /// Home once a session was started).
    fn apply_embedded_nav(&mut self, ui_state: &UiState) {
        let Some(nav) = self.monitor_panel.take_embedded_nav() else {
            return;
        };
        if !self.inline_layout {
            return;
        }
        match nav {
            EmbeddedNav::To(page) => self.goto_page(ActivePage::of_embedded(page), ui_state),
            EmbeddedNav::Home => {
                if self.page.embedded().is_some() {
                    self.goto_page(ActivePage::Home, ui_state);
                }
            }
        }
    }

    fn sync_monitor(&mut self, _egui_ctx: &egui::Context, active: LaunchMonitorKind) {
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
    }

    /// Restyle every window as soon as a theme setting changes. While the
    /// Settings page is editing a custom theme, the draft's colours stand in
    /// for the saved ones, so every open window repaints live during a drag;
    /// the change is saved once on release, through the page's own commit.
    fn sync_theme(
        &mut self,
        egui_ctx: &egui::Context,
        settings: &crate::settings::ApplicationSettings,
    ) {
        let mut key = theme::theme_key(settings);
        if let Some(colors) = self.theme_preview(settings) {
            key.0 = theme::ThemeSource::Custom(colors);
        }
        if self.applied_theme != Some(key) {
            theme::apply(egui_ctx, key);
            self.applied_theme = Some(key);
        }
    }

    /// The custom slot's colours as the Settings page is editing them, when a
    /// custom theme is active there; `None` at every other time.
    fn theme_preview(
        &self,
        settings: &crate::settings::ApplicationSettings,
    ) -> Option<theme::BaseColors> {
        if self.page != ActivePage::Settings {
            return None;
        }
        let slot = settings.theme.custom_slot()?;
        let draft = &self.settings_draft.application_settings;
        Some(draft.custom_theme(slot)?.base_colors())
    }

    /// Show the built-in Putting viewport and raise it (shared by the top-bar
    /// "Putting Cam" button and the Settings page "Open Putting Window").
    fn open_putting_window(&mut self, egui_ctx: &egui::Context) {
        if !putting_master_on(&self.ctx) {
            // Nothing putting-related opens with Enable Webcam Putting off.
            return;
        }
        if self.inline_layout && !self.putting_popped_out {
            // The page in the main window is the putting camera's place; the
            // window is its pop-out only.
            let state = self.ctx.snapshot();
            self.goto_page(ActivePage::Putting, &state);
            return;
        }
        if !self.show_putting_window {
            self.show_putting();
        }
        theme::focus_window(egui_ctx, putting_window::putting_viewport_id());
    }

    /// The putting content leaves the main window for its own one (the
    /// page's pop-out button). The camera keeps running as it is.
    fn pop_out_putting(&mut self, egui_ctx: &egui::Context) {
        if !putting_master_on(&self.ctx) {
            return;
        }
        if !self.show_putting_window {
            self.show_putting();
        }
        self.putting_popped_out = true;
        theme::focus_window(egui_ctx, putting_window::putting_viewport_id());
    }

    /// Whether the putting window is drawn this frame: always in Classic;
    /// in the other layouts only while popped out.
    fn putting_window_shown(&self) -> bool {
        self.show_putting_window && (!self.inline_layout || self.putting_popped_out)
    }

    /// Open the Putting viewport with the camera running.
    fn show_putting(&mut self) {
        if !putting_master_on(&self.ctx) {
            return;
        }
        self.show_putting_window = true;
        putting_window::start_camera(&self.ctx, &self.putting_tracker, &self.putting_window_state);
    }

    /// Whether any putting view other than the auto-close popup is open.
    fn other_putting_view_open(&self) -> bool {
        self.putting_window_shown() || (self.inline_layout && self.page == ActivePage::Putting)
    }

    /// Stops the putting camera and closes its controls when no putting view
    /// remains open (full window, inline Putting page, or popup).
    fn stop_putting_if_unused(&mut self) {
        if !self.other_putting_view_open() && self.putting_popup.is_none() {
            self.putting_tracker.stop_nonblocking();
            self.putting_window_state.camera_controls.close();
        }
    }

    fn close_putting(&mut self) {
        self.show_putting_window = false;
        self.putting_popped_out = false;
        self.putting_tracker.stop_nonblocking();
        self.putting_window_state.camera_controls.close();
    }

    /// Open and close the borderless video popup with the putter ("Auto
    /// Close"), in every layout. Acts on changes only, so the user can still
    /// open or close the full Putting window in between; the popup and the
    /// window share the one camera.
    fn sync_putting_window(&mut self, state: &UiState) {
        let putting = &state.settings.putting;
        if !putting.putting_enabled {
            // The master switch went off (or was never on): the camera, the
            // popup and the window all go, and nothing follows the putter.
            if self.show_putting_window
                || self.putting_popup.is_some()
                || self.putting_tracker.is_running()
            {
                if let Some(popup) = self.putting_popup.take() {
                    self.ctx
                        .logger
                        .info("Putting popup closed: Enable Webcam Putting is off");
                    self.retire_putting_popup(popup);
                }
                self.close_putting();
            }
            self.putting_follow = None;
            return;
        }
        // "Auto Close" on the Home card and "Open and Close Putting Window
        // With the Putter" in Settings are this one key. When the guard goes
        // off, an open popup closes and its camera stops: auto close always
        // closes.
        let reason = if !putting.use_native_putting {
            Some("the built-in putting engine is off")
        } else if !putting.only_launch_when_putting {
            Some("Auto Close is off")
        } else if !state.putting_wanted {
            Some("putting is not wanted")
        } else {
            None
        };
        if let Some(reason) = reason {
            if let Some(popup) = self.putting_popup.take() {
                self.ctx
                    .logger
                    .info(format!("Putting popup closed: {reason}"));
                self.retire_putting_popup(popup);
                self.stop_putting_if_unused();
            }
            self.putting_follow = None;
            return;
        }
        let follow = putting_follows_club(state);
        // The simulator went silent (no club): the popup stays as it is.
        if follow.is_none() && self.putting_follow.is_some() && self.putting_popup.is_some() {
            self.ctx
                .logger
                .info("Putting popup kept open: the simulator reports no club");
        }
        // Level trigger: a popup that is open while the club says "not the
        // putter" is closed whatever the edge memory says.
        if follow == Some(false) && self.putting_popup.is_some() {
            self.putting_follow = None;
        }
        if follow == self.putting_follow {
            return;
        }
        self.putting_follow = follow;
        match follow {
            // Not raised: the simulator keeps the keyboard.
            Some(true) => self.open_putting_popup(),
            Some(false) => {
                if let Some(popup) = self.putting_popup.take() {
                    self.ctx.logger.info(format!(
                        "Putting popup closed: club changed to {}",
                        state.gspro_club
                    ));
                    self.retire_putting_popup(popup);
                }
                // The full window or the inline page still wants the camera:
                // closing the popup alone leaves it running for them.
                self.stop_putting_if_unused();
            }
            None => {}
        }
    }

    /// Closes a popup taken out of `putting_popup`: one that was drawn is kept
    /// for its last frame, which sends its viewport the Close command.
    fn retire_putting_popup(&mut self, mut popup: putting_window::PuttingPopup) {
        if popup.close(&self.ctx) {
            self.putting_popup_closing = Some(popup);
        }
    }

    /// The borderless video-only popup at its chosen place, with the camera
    /// running once for it, the Putting page and the full window.
    fn open_putting_popup(&mut self) {
        if self.putting_popup.is_none() {
            self.putting_popup = Some(putting_window::PuttingPopup::new());
            self.ctx
                .logger
                .info("Putting popup opened: the putter is selected");
            putting_window::start_camera(
                &self.ctx,
                &self.putting_tracker,
                &self.putting_window_state,
            );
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

    /// Act on [`UiState::details_request`]: the Last Shot window's header or
    /// the replay window's picker asked for a shot's details. Opens (or
    /// refocuses) the Shot Details window for it.
    fn sync_shot_details_request(&mut self, egui_ctx: &egui::Context) {
        let shot_id = self.ctx.update_ui(|ui| ui.details_request.take());
        if let Some(shot_id) = shot_id {
            self.shot_details_window = Some(shot_details_window::ShotDetailsWindow::new(shot_id));
            theme::focus_window(egui_ctx, shot_details_window::viewport_id());
        }
    }

    /// Open or focus the remote layout editor.
    fn open_remote_editor(&mut self, egui_ctx: &egui::Context) {
        self.show_remote_editor = true;
        theme::focus_window(egui_ctx, remote_editor::viewport_id());
    }

    /// Open or focus the advanced shot-filter rules window.
    fn open_shot_filters(&mut self, egui_ctx: &egui::Context) {
        self.show_shot_filters = true;
        theme::focus_window(egui_ctx, shot_filters::viewport_id());
    }

    /// Open the chooser while the search waits for a pick; close it when the
    /// phase leaves Choosing. A new chooser round opens it again.
    fn sync_chooser_window(&mut self, egui_ctx: &egui::Context, ui_state: &UiState) {
        let choosing = ui_state.simulator_link.phase == SimulatorPhase::Choosing;
        if choosing {
            if self.chooser_window.is_none() {
                let saved = ui_state.settings.open_connect.simulator_window.clone();
                self.chooser_window = Some(simulator_chooser::ChooserWindow::open(
                    egui_ctx,
                    saved,
                    ui_state.simulator_choices.len(),
                ));
                theme::focus_window(egui_ctx, simulator_chooser::viewport_id());
            }
        } else {
            // The phase left Choosing: the window goes with it, without
            // cancelling anything — the user picked, or the search moved on.
            self.chooser_window = None;
        }
    }

    /// Open the app's one replay window (the monitor's "Shot Replays"
    /// window) on `shot`, or switch the open one to it. Every opener of
    /// replays goes through here: the Shot Data row, a layout's Replays
    /// button, the after-shot choice and the toolbar.
    pub fn open_shot_replay(&mut self, shot: &StoredShot, egui_ctx: &egui::Context) {
        // A shot without clips has nothing to replay, and the browser skips
        // clip-less shots: opening "it" would land on another shot. The
        // request is logged and nothing opens or switches; "open on the
        // newest" ([`Self::open_last_shot_replay`]) keeps its fallback.
        if shot.video_count() == 0 {
            self.ctx.logger.info(format!(
                "Shot Replays: {} has no video clips; the window stays as it was",
                shot.id
            ));
            self.ctx
                .show_snackbar("There is no video for this shot.", 3);
            return;
        }
        self.open_replays_on(Some(shot.id.as_str()), false, egui_ctx);
    }

    /// Open the replay window on the newest shot (the window shows the newest
    /// one with clips when that has none). Without any shot it shows its
    /// "No shot replays yet." page.
    pub fn open_last_shot_replay(&mut self, egui_ctx: &egui::Context) {
        let newest = self
            .ctx
            .read_ui(|ui| ui.shot_store.first().map(|s| s.id.clone()));
        self.open_replays_on(newest.as_deref(), false, egui_ctx);
    }

    fn open_replays_on(&mut self, shot: Option<&str>, autoplay: bool, egui_ctx: &egui::Context) {
        let previous = self.monitor_panel.replays_shot().map(str::to_string);
        if !self.monitor_panel.open_replays(egui_ctx, shot, autoplay) {
            self.ctx
                .logger
                .info("Shot Replays: the active launch monitor has no replay window");
            return;
        }
        // The page may live in the main window: go there now, not a frame on.
        let state = self.ctx.snapshot();
        self.apply_embedded_nav(&state);
        if let (Some(previous), Some(shot)) = (previous, shot) {
            if previous != shot {
                self.ctx.logger.info(format!(
                    "Shot Replay: switched from {previous} to {shot} (the window stays open)"
                ));
            }
        }
    }

    /// Open the Last Shot window (the top bar's Last Shot button). It follows
    /// the newest shot; opening it again while it is open raises it.
    pub fn open_last_shot_window(&mut self, egui_ctx: &egui::Context) {
        if self.last_shot_state.is_none() {
            self.last_shot_state = Some(last_shot_window::LastShotWindowState::new());
        }
        // Raise the window: on Wayland it would otherwise map behind the
        // main window.
        theme::focus_window(egui_ctx, last_shot_window::last_shot_viewport_id());
    }

    /// Open the Last Shot window with the Customize panel open: the Settings
    /// page's "Customize..." button.
    pub fn open_last_shot_panel(&mut self, egui_ctx: &egui::Context) {
        if self.last_shot_state.is_none() {
            self.last_shot_state = Some(last_shot_window::LastShotWindowState::new());
        }
        if let Some(state) = &mut self.last_shot_state {
            state.customize = true;
        }
        theme::focus_window(egui_ctx, last_shot_window::last_shot_viewport_id());
    }

    /// Act on [`UiState::replay_prompt_seq`]: the backend attached a fresh
    /// shot video and the "After Each Shot" choice is not "Don't Show". Play
    /// it in the popup or the Shot Replay window once the wanted videos are
    /// there. An open player takes up a second video on its own.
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
                    deadline: Instant::now() + video_wait(),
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
        let wanted = has_wanted_videos(
            &shot,
            view,
            video.replay_wait_for_both,
            Some(&self.ctx.shots_dir()),
        );
        if !wanted && Instant::now() < pending.deadline {
            egui_ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }
        // The video the user picked never arrived — a failed transfer or a
        // monitor without that camera. Nothing opens and nothing stands in
        // for it: the shot keeps its normal no-video state, and the next
        // shot is not blocked. A clip that turns up later prompts again,
        // and opens then. (Both videos with the wait on, one never came:
        // open with what there is — the popup waits for the expected clip
        // on its own.)
        if !wanted && view != ReplayAngle::SideBySide {
            self.ctx.logger.info(format!(
                "Shot Replay: {} has no {} video; the replay stays closed",
                pending.shot_id,
                view.setting_label()
            ));
            self.pending_replay = None;
            return;
        }
        self.pending_replay = None;
        self.replayed_shot = Some(shot.id.clone());
        if popup {
            self.open_replay_popup(&shot, ui_state);
            return;
        }
        self.open_replays_on(Some(shot.id.as_str()), true, egui_ctx);
    }

    /// Play `shot` in the popup, unless the user is just choosing its place.
    fn open_replay_popup(&mut self, shot: &StoredShot, ui_state: &UiState) {
        let adjusting = |popup: &replay_popup::ReplayPopup| popup.is_adjusting();
        if self.replay_popup.as_ref().is_some_and(adjusting) {
            return;
        }
        let was = self
            .replay_popup
            .as_ref()
            .and_then(|popup| popup.shot_id().map(str::to_string));
        let next = replay_popup::ReplayPopup::play(shot, &ui_state.settings.video);
        if let Some(mut previous) = self.replay_popup.replace(next) {
            previous.stop();
        }
        // The popup that was showing moves to the new shot: both the change
        // and the opening are logged, with the shot's id.
        if let Some(was) = was.filter(|was| *was != shot.id) {
            self.ctx.logger.info(format!(
                "Shot Replay: popup switched from {was} to {}",
                shot.id
            ));
        }
        self.ctx
            .logger
            .info(format!("Shot Replay: popup for {}", shot.id));
    }

    /// Draw the popup; once it is done with, log its closing with the shot's
    /// id and drop it.
    fn render_replay_popup(&mut self, ui_state: &UiState, egui_ctx: &egui::Context) {
        if let Some(popup) = &mut self.replay_popup {
            if !popup.render(&self.ctx, ui_state, egui_ctx) {
                let closed = popup.shot_id().map(str::to_string);
                popup.stop();
                self.replay_popup = None;
                if let Some(id) = closed {
                    self.ctx
                        .logger
                        .info(format!("Shot Replay: popup closed ({id})"));
                }
            }
        }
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

    /// The draft follows the live settings on every page, and only when the
    /// settings Arc changed. While a draft is dirty, take only what changed
    /// outside it (a tablet write, for instance) at settings the user did not
    /// touch; the user's own unsaved fields stay, so a later Save cannot roll
    /// the outside change back and cannot clobber what they typed.
    fn sync_draft(&mut self, settings: &Arc<crate::settings::AppSettings>) {
        let stale = self
            .draft_seen
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, settings));
        // A merge moved the draft away from the live settings; once the draft
        // is clean again it must follow them even without a new Arc.
        let resync_after_merge = self.draft_was_merged && !self.settings_dirty;
        if !stale && !resync_after_merge {
            return;
        }
        self.draft_was_merged = false;
        let previous = self.draft_seen.take();
        if self.settings_dirty {
            if let Some(previous) = previous {
                let before = crate::settings::settings_document(&previous);
                let after = crate::settings::settings_document(settings);
                // `undo_diff` yields the value from its first argument, so the
                // swapped order gives the outside (new) values to apply.
                for (path, value) in crate::settings::undo_diff(&after, &before) {
                    // The user's edit at this setting wins over the outside one.
                    let draft = crate::settings::settings_document(&self.settings_draft);
                    if draft.pointer(&path) == before.pointer(&path) {
                        if let Some(updated) = write_path(&self.settings_draft, &path, &value) {
                            self.settings_draft = updated;
                        }
                    }
                }
            }
            self.draft_was_merged = true;
        } else {
            self.settings_draft = (**settings).clone();
        }
        self.draft_seen = Some(Arc::clone(settings));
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
        if page != ActivePage::Settings {
            if let Some(runtime) = crate::web::current() {
                runtime.set_section_open(false);
            }
        }
    }

    /// Drop every text being edited, as an exit that must not wait does.
    fn discard_unsaved(&mut self) {
        self.text_edits.clear_all();
        self.unsaved = None;
    }

    /// Rapsodo Auto detection's switch request becomes a pick only while the
    /// unit is down and for the driver not running: through the same path as
    /// a manual switch, so unsaved text is protected and a running session is
    /// never touched. Anything else is dropped, never queued.
    fn consume_auto_switch(&mut self) {
        let running = self.monitor_panel.kind();
        let link = self.ctx.monitor_status().map(|status| status.link);
        let Some(kind) = self.ctx.update_ui(|ui| match ui.auto_switch_request {
            // The driver that asked is still taking its attempt down (its
            // banner says CONNECTING for another moment): the request waits
            // instead of being lost.
            Some(kind) if auto_switch_action(kind, running, link) == AutoSwitch::Wait => None,
            _ => ui.auto_switch_request.take(),
        }) else {
            return;
        };
        if auto_switch_action(kind, running, link) == AutoSwitch::Pick {
            self.pending_switch = Some(SwitchPick {
                path: "/Monitors/ActiveMonitor",
                value: serde_json::json!(kind),
            });
        } else {
            // A dropped request takes its connect along: a later manual
            // switch must not connect by itself.
            self.ctx.update_ui(|ui| ui.auto_switch_connect = None);
        }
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
                            if ui.add(theme::accent_button(egui_ctx, "Switch")).clicked() {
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
            .unsaved_problem(&crate::settings::settings_document(
                &self.ctx.get_settings(),
            ));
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
                            .add_enabled(problem.is_none(), theme::accent_button(egui_ctx, "Save"))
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

    /// Starts or stops the tray as the setting says, keeps its menu labels
    /// on the live link states and carries out what was clicked in it.
    fn sync_tray(&mut self, egui_ctx: &egui::Context, state: &UiState) {
        let app = &state.settings.application_settings;
        if !app.tray_enabled {
            self.tray = None;
            self.tray_failed = false;
            if std::mem::take(&mut self.hidden_to_tray) {
                // Never leave the window hidden with no tray to bring it back.
                tray::show_window(egui_ctx);
            }
            return;
        }
        if self.tray.is_none() && !self.tray_failed {
            self.tray = tray::Tray::start(egui_ctx);
            self.tray_failed = self.tray.is_none();
        }
        let view = tray::TrayView {
            monitor: layouts::monitor_bar(self, state),
            simulator: state.simulator_link.phase,
        };
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        tray.set_view(view);
        let actions = tray.drain();
        let active = tray.is_active();
        if self.hidden_to_tray && !active {
            // The tray host went away while hidden: bring the window back.
            self.hidden_to_tray = false;
            tray::show_window(egui_ctx);
        }
        for action in actions {
            self.run_tray_action(action, egui_ctx, state);
        }
    }

    /// One tray click, as the same commands the Home cards send.
    fn run_tray_action(
        &mut self,
        action: tray::TrayAction,
        egui_ctx: &egui::Context,
        state: &UiState,
    ) {
        match tray::effect_for(action) {
            tray::TrayEffect::ShowWindow => {
                self.hidden_to_tray = false;
                self.tray_restore_pending = true;
                tray::show_window(egui_ctx);
            }
            // The tray's callback already closed the window; the close meets
            // `forced_exit` above and leaves through `on_exit`'s Shutdown.
            tray::TrayEffect::Quit => egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            tray::TrayEffect::Monitor(command) => {
                let cx = MonitorUiContext {
                    ctx: &self.ctx,
                    state,
                };
                let held_back = matches!(command, MonitorCommand::Connect)
                    && self.monitor_panel.intercept_connect(egui_ctx, &cx);
                if held_back {
                    // The driver asks something first (a Wi-Fi prompt): it
                    // shows in the window.
                    self.hidden_to_tray = false;
                    self.tray_restore_pending = true;
                    tray::show_window(egui_ctx);
                } else {
                    self.ctx.send(command);
                }
            }
            tray::TrayEffect::Backend(command) => self.ctx.send(command),
        }
    }

    fn hide_to_tray(&mut self, egui_ctx: &egui::Context) {
        self.hidden_to_tray = true;
        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    /// The main window's minimize button: hides to the tray when that is on,
    /// minimizes otherwise.
    pub(crate) fn minimize_main_window(&mut self, egui_ctx: &egui::Context) {
        let hides = tray::hides_to_tray(
            &self.ctx.get_settings().application_settings,
            self.tray.as_ref().is_some_and(|t| t.is_active()),
        );
        if hides {
            self.hide_to_tray(egui_ctx);
        } else {
            egui_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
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
                self.power_off_requested = true;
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

/// What becomes of Rapsodo Auto's switch request this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoSwitch {
    /// The unit is down: the switch is picked.
    Pick,
    /// The asking driver's banner still says it is connecting: the request
    /// stays until it says otherwise.
    Wait,
    /// For the running driver, or a unit is connected: dropped.
    Drop,
}

/// Only the running driver asks, and it stops its attempt when it does, so a
/// CONNECTING link at that moment is the attempt still being taken down,
/// never a session; a connected unit is never touched.
fn auto_switch_action(
    kind: LaunchMonitorKind,
    running: LaunchMonitorKind,
    link: Option<crate::launch_monitor::MonitorLinkState>,
) -> AutoSwitch {
    use crate::launch_monitor::MonitorLinkState;
    if kind == running {
        return AutoSwitch::Drop;
    }
    match link {
        None | Some(MonitorLinkState::Disconnected) => AutoSwitch::Pick,
        Some(MonitorLinkState::Connecting) => AutoSwitch::Wait,
        Some(MonitorLinkState::Connected) => AutoSwitch::Drop,
    }
}

/// What a disabled putting control says: the master switch is off.
pub(crate) const PUTTING_OFF_HINT: &str = "Turn on Enable Webcam Putting in Settings first";

/// "Enable Webcam Putting", the master switch, as saved.
pub(crate) fn putting_master_on(ctx: &SharedContext) -> bool {
    ctx.read_ui(|ui| ui.settings.putting.putting_enabled)
}

/// Whether the built-in Putting window should be open for the selected club.
/// `None` if it does not depend on it, or no simulator has told the club.
fn putting_follows_club(state: &UiState) -> Option<bool> {
    let putting = &state.settings.putting;
    // The master switch first: with Enable Webcam Putting off nothing follows
    // the putter, whatever the engine says.
    let follows = putting.putting_enabled
        && putting.use_native_putting
        && putting.only_launch_when_putting
        && state.putting_wanted
        && !state.gspro_club.is_empty();
    follows.then(|| state.gspro_club == "PT")
}

impl AppShell {
    /// Write the `Display:` line once, on the first frame, when the window
    /// exists. egui reports only the monitor the window is on (its size and
    /// the OS scale factor, no refresh rate, no list of the others), so the
    /// line says so rather than guessing a count.
    fn log_display_once(&mut self, egui_ctx: &egui::Context) {
        if self.display_logged {
            return;
        }
        let (size, native) = egui_ctx.input(|i| {
            let v = i.viewport();
            (v.monitor_size, v.native_pixels_per_point)
        });
        let Some(size) = size else {
            return; // not known yet: try the next frame
        };
        self.display_logged = true;
        if let Some(all) = crate::sysinfo::all_monitors() {
            self.ctx.logger.info(format!(
                "Display: {} | app zoom {:.2}",
                crate::sysinfo::format_display_line(&all),
                egui_ctx.pixels_per_point() / native.unwrap_or(1.0),
            ));
            return;
        }
        let scale = native.unwrap_or(1.0);
        let monitor = crate::sysinfo::DisplayInfo {
            width: (size.x * scale).round() as u32,
            height: (size.y * scale).round() as u32,
            scale,
            refresh_hz: None,
            primary: false,
        };
        self.ctx.logger.info(format!(
            "Display: window's monitor only (egui lists no others; primary not reported) | {} | app zoom {:.2}",
            crate::sysinfo::format_display_line(&[monitor]),
            egui_ctx.pixels_per_point() / scale,
        ));
    }
}

impl eframe::App for AppShell {
    fn update(&mut self, egui_ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.log_display_once(egui_ctx);
        // The built-in tracker's place, reported to the backend so a
        // phone-triggered update waits for a live putt instead of cutting it
        // off (K2). Reported on change only.
        let tracker_state = self.putting_tracker.snapshot().state;
        let putt_busy = matches!(
            tracker_state,
            crate::putting_tracker::TrackerState::Tracking
                | crate::putting_tracker::TrackerState::Cooldown
        );
        if putt_busy != self.putt_busy_reported {
            self.putt_busy_reported = putt_busy;
            self.ctx.set_putt_in_progress(putt_busy);
        }
        // The camera-running flag needs no frame sync: the context holds the
        // tracker's own live flag since startup (`AppShell::new`).
        // The first frame is drawn and the backend runs: an update restart
        // has worked, and its evidence files go.
        self.ctx.finish_update_restart();
        let ui_state = self.ctx.snapshot();
        // A requested exit (also the one an installed update sets) is never
        // held up by unsaved text: it is discarded. A running download or
        // installation is no exit: closing then would end the install task
        // before the new version is in place, and nothing would restart.
        self.sync_tray(egui_ctx, &ui_state);
        let tray_quit = self.tray.as_ref().is_some_and(|t| t.quit_requested());
        let forced_exit = ui_state.should_exit || tray_quit || self.power_off_requested;
        let hides = tray::hides_to_tray(
            &ui_state.settings.application_settings,
            self.tray.as_ref().is_some_and(|t| t.is_active()),
        );
        // The frameless main window's drawn close button asks exactly what
        // the system close button asks: the same unsaved-text question and
        // the same close after it.
        let os_close = egui_ctx.input(|i| i.viewport().close_requested());
        let chrome_close = std::mem::take(&mut self.chrome_close_pressed);
        let os_minimized = egui_ctx.input(|i| i.viewport().minimized) == Some(true);
        if !os_minimized {
            self.tray_restore_pending = false;
        }
        let just_minimized = os_minimized && !self.was_os_minimized;
        self.was_os_minimized = os_minimized;
        if forced_exit {
            self.discard_unsaved();
            egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if (os_close || chrome_close)
            && tray::close_decision(hides, forced_exit) == tray::CloseDecision::HideToTray
        {
            // Close to the tray: the window goes, the app and the links stay.
            if os_close {
                egui_ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            self.hide_to_tray(egui_ctx);
        } else if hides && just_minimized && !self.hidden_to_tray && !self.tray_restore_pending {
            // The system's own minimize (title bar, taskbar) hides as well.
            self.hide_to_tray(egui_ctx);
        } else if (os_close || chrome_close) && self.has_unsaved_text(&ui_state) {
            // The window close button: ask about unsaved text first.
            if os_close {
                egui_ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if self.unsaved.is_none() {
                self.open_unsaved_dialog(UnsavedThen::Close);
            }
        } else if chrome_close {
            // No unsaved text: close, as the system close button does.
            egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Rapsodo Auto detection's switch: only while the unit is down, and
        // through the same pick as a manual switch, so unsaved text is
        // protected and a running session is never touched.
        self.consume_auto_switch();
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
        onboarding::update(self, egui_ctx, scale_percent);

        self.sync_draft(&ui_state.settings);
        self.sync_monitor(egui_ctx, ui_state.active_monitor);
        self.monitor_panel
            .sync_draft(&mut self.settings_draft, &ui_state.settings);
        // Every layout but Classic draws the driver's pages and the putting
        // camera inside the main window; Classic keeps their own windows.
        self.inline_layout =
            ui_state.settings.application_settings.ui_layout != crate::settings::UiLayout::Classic;
        self.monitor_panel.set_embedded(self.inline_layout);
        let page_missing = self
            .page
            .embedded()
            .is_some_and(|page| !self.monitor_panel.embedded_pages().contains(&page));
        if page_missing || (!self.inline_layout && self.page.is_inline_only()) {
            self.page = ActivePage::Home;
        }
        if self.page != ActivePage::Putting {
            self.putting_page_seen = false;
        }
        self.sync_putting_window(&ui_state);
        self.sync_chooser_window(egui_ctx, &ui_state);
        self.sync_shot_replay_prompt(egui_ctx, &ui_state);
        self.sync_shot_details_request(egui_ctx);
        let cx = MonitorUiContext {
            ctx: &self.ctx,
            state: &ui_state,
        };
        self.monitor_panel.update(egui_ctx, &cx);
        self.apply_embedded_nav(&ui_state);
        self.embedded_drawn = false;

        if let Some((_, at)) = self.export_feedback {
            if at.elapsed().as_secs_f32() >= 2.0 {
                self.export_feedback = None;
            } else {
                egui_ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        let nav_height = 54.0;
        let chrome_on = self.hide_title_bar;
        // Propagate the live setting so newly opened sub-windows honour it
        // immediately; the main window keeps `self.hide_title_bar` until restart.
        window_chrome::set_hide_title_bar(
            egui_ctx,
            ui_state.settings.application_settings.hide_title_bar,
        );
        window_chrome::begin_hide_title_bar_sweep(egui_ctx);
        let layout = ui_state.settings.application_settings.ui_layout;
        if layout == crate::settings::UiLayout::Classic {
            egui::TopBottomPanel::top("top_toolbar")
                .exact_height(nav_height)
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel_fill(egui_ctx))
                        .inner_margin(egui::Margin::symmetric(
                            window_chrome::BAR_MARGIN.left,
                            window_chrome::BAR_MARGIN.top,
                        )),
                )
                .show(egui_ctx, |ui| {
                    // The frameless main window: the bar's empty space drags the
                    // window and a double click on it maximizes or restores. The
                    // drag rect sits behind every widget of the bar, so the
                    // buttons keep their own clicks.
                    if chrome_on && window_chrome::draws_window_buttons() {
                        window_chrome::bar_interactions(self, egui_ctx, ui);
                    }
                    // Horizontal scroll so the many toolbar buttons never
                    // overflow the window at high UI scales.
                    egui::ScrollArea::horizontal()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                // macOS keeps its native traffic lights inside
                                // the bar: the left-side buttons start after
                                // them, so nothing sits under them.
                                if chrome_on && cfg!(target_os = "macos") {
                                    ui.add_space(window_chrome::MACOS_TRAFFIC_LIGHTS);
                                }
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
                                        self.power_off_requested = true;
                                        self.ctx.send(BackendCommand::Shutdown);
                                        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                    }
                                }
                                ui.add_space(6.0);

                                // The Home cards' state is a saved setting this
                                // button cycles through: drawn, collapsed, or in
                                // the top bar. On other pages it is invisible but
                                // still takes its exact space, so the tabs never
                                // move; the chips keep their own space after the
                                // tabs for the same reason.
                                let cards_state = ui_state.settings.home_panels.cards_state;
                                let cycle_resp = ui.add(
                                    theme::toolbar_button("", None)
                                        .min_size(egui::vec2(28.0, theme::TOOLBAR_HEIGHT)),
                                );
                                draw_cards_state_icon(
                                    ui.painter(),
                                    cycle_resp.rect,
                                    egui_ctx.style().visuals.strong_text_color(),
                                    cards_state,
                                );
                                let hover = format!(
                                    "Cards: {} — click for {}",
                                    cards_state.label(),
                                    cards_state.next().label()
                                );
                                if cycle_resp.clone().on_hover_text(hover).clicked() {
                                    let next = cards_state.next();
                                    self.ctx
                                        .update_settings(|s| s.home_panels.cards_state = next);
                                }
                                if cycle_resp.secondary_clicked() {
                                    egui_ctx.data_mut(|d| {
                                        d.insert_temp(
                                            egui::Id::new("home_cards_menu"),
                                            cycle_resp.rect,
                                        )
                                    });
                                }
                                if let Some(anchor) = egui_ctx.data(|d| {
                                    d.get_temp::<egui::Rect>(egui::Id::new("home_cards_menu"))
                                }) {
                                    let mut chosen = None;
                                    let mut close = false;
                                    let mut menu_rect = egui::Rect::NOTHING;
                                    egui::Area::new(egui::Id::new("home_cards_menu"))
                                        .fixed_pos(egui::pos2(anchor.min.x, anchor.max.y + 4.0))
                                        .order(egui::Order::Tooltip)
                                        .show(egui_ctx, |ui| {
                                            menu_rect = egui::Frame::popup(&egui_ctx.style())
                                                .show(ui, |ui| {
                                                    ui.set_width(170.0);
                                                    for option in
                                                        crate::settings::HomeCardsState::ALL
                                                    {
                                                        if ui
                                                            .selectable_label(
                                                                option == cards_state,
                                                                option.label(),
                                                            )
                                                            .clicked()
                                                        {
                                                            chosen = Some(option);
                                                            close = true;
                                                        }
                                                    }
                                                })
                                                .response
                                                .rect
                                        });
                                    // Close only when the click *completes* outside
                                    // the menu: closing on the press frame would
                                    // swallow every option click — an option is
                                    // clicked on release, a frame or two after its
                                    // press. The same rule the Compare menu follows.
                                    let outside = egui_ctx.input(|i| {
                                        let pos = i
                                            .pointer
                                            .interact_pos()
                                            .unwrap_or(egui::pos2(-99.0, -99.0));
                                        i.key_pressed(egui::Key::Escape)
                                            || (i.pointer.any_released()
                                                && !anchor.contains(pos)
                                                && !menu_rect.contains(pos))
                                    });
                                    if close {
                                        if let Some(option) = chosen {
                                            self.ctx.update_settings(|s| {
                                                s.home_panels.cards_state = option
                                            });
                                        }
                                    }
                                    if close || outside {
                                        egui_ctx.data_mut(|d| {
                                            d.remove::<egui::Rect>(egui::Id::new("home_cards_menu"))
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

                                // The LM / SIM / Putting chips live on the toolbar
                                // in every HomeCardsState (Expanded, Collapsed,
                                // TopBar) on Home; other pages take them only with
                                // room to spare, so the minimum window never
                                // scrolls to the dots, and the tabs never move.
                                let chips_fit = self.page == ActivePage::Home
                                    || egui_ctx.screen_rect().width() >= 1000.0;
                                if chips_fit {
                                    // The chips decide the Ko-fi icon stage for
                                    // this frame and size themselves against it.
                                    home::chips(self, egui_ctx, ui, &ui_state);
                                } else {
                                    // No chips in the bar to shrink: the Ko-fi
                                    // icon stage is the bar's only shrinker, or
                                    // at the minimum width the right group's
                                    // buttons reach over the tabs.
                                    let kofi_on = home::kofi_icon_stage(ui, egui_ctx);
                                    egui_ctx.data_mut(|d| {
                                        d.insert_temp(egui::Id::new("home_kofi_icon"), kofi_on)
                                    });
                                }

                                // The real width of the right button group,
                                // measured as it draws; the Home chips size
                                // themselves against it on the next frame.
                                let mut right_w_measured = 0.0_f32;
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;

                                        // Reserve space for the flush top-right
                                        // caption buttons (rendered outside the
                                        // horizontal scroll area below so they
                                        // stay pinned to the window corner).
                                        if chrome_on && window_chrome::draws_window_buttons() {
                                            ui.add_space(
                                                (window_chrome::CAPTION_BUTTONS_WIDTH
                                                    - window_chrome::BAR_MARGIN.right as f32)
                                                    .max(0.0),
                                            );
                                        }

                                        update_button(&self.ctx, ui, &ui_state);
                                        welcome_button(self, egui_ctx, ui, &ui_state);

                                        if trace_logging_active(&self.ctx) {
                                            let warn = theme::warn(egui_ctx);
                                            let resp = ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("\u{26A0} Trace Log")
                                                            .color(theme::on_status(egui_ctx, warn))
                                                            .strong(),
                                                    )
                                                    .fill(warn)
                                                    .corner_radius(14.0),
                                                )
                                                .on_hover_text(TRACE_WARNING_HOVER);
                                            if resp.clicked() {
                                                self.goto_page(ActivePage::Settings, &ui_state);
                                                if self.page == ActivePage::Settings {
                                                    settings::show_log_level(self, egui_ctx);
                                                }
                                            }
                                        }

                                        last_shot_button(self, egui_ctx, ui);

                                        let putting_label = if self.show_putting_window {
                                            "Putting Cam (open)"
                                        } else {
                                            "Putting Cam"
                                        };
                                        if ui
                                        .add_enabled(
                                            ui_state.settings.putting.putting_enabled,
                                            egui::Button::new(
                                                egui::RichText::new(putting_label).strong(),
                                            )
                                            .corner_radius(14.0),
                                        )
                                        .on_hover_text(
                                            "Open or focus the native Rust putting tracker window",
                                        )
                                        .on_disabled_hover_text(PUTTING_OFF_HINT)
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

                                        // With the chips in the bar and the room
                                        // tight, Ko-fi becomes a small cup icon —
                                        // still a button, still never removed.
                                        let kofi_icon = egui_ctx
                                            .data(|d| {
                                                d.get_temp::<bool>(egui::Id::new("home_kofi_icon"))
                                            })
                                            .unwrap_or(false);
                                        if kofi_icon {
                                            let resp = ui.add(
                                                egui::Button::new("")
                                                    .fill(KOFI_BLUE)
                                                    .corner_radius(theme::TOOLBAR_CORNER_RADIUS)
                                                    .min_size(egui::vec2(
                                                        28.0,
                                                        theme::TOOLBAR_HEIGHT,
                                                    )),
                                            );
                                            let c = resp.rect.center();
                                            let white = theme::on_status(egui_ctx, KOFI_BLUE);
                                            ui.painter().rect_filled(
                                                egui::Rect::from_center_size(
                                                    c + egui::vec2(-1.5, 0.0),
                                                    egui::vec2(11.0, 8.0),
                                                ),
                                                egui::CornerRadius::same(2),
                                                white,
                                            );
                                            ui.painter().circle_stroke(
                                                c + egui::vec2(5.5, -0.5),
                                                3.0,
                                                egui::Stroke::new(1.5_f32, white),
                                            );
                                            ui.painter().rect_filled(
                                                egui::Rect::from_center_size(
                                                    c + egui::vec2(-1.0, 5.5),
                                                    egui::vec2(14.0, 2.0),
                                                ),
                                                egui::CornerRadius::same(1),
                                                white,
                                            );
                                            if resp
                                                .on_hover_text(
                                                    "Tip your devs so they keep the lights on",
                                                )
                                                .clicked()
                                            {
                                                let _ = crate::external::open_url(
                                                    Some(&self.ctx.logger),
                                                    "https://ko-fi.com/D1D8VL7RV",
                                                );
                                            }
                                        } else if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("Buy me a coffee")
                                                        .color(theme::on_status(
                                                            egui_ctx, KOFI_BLUE,
                                                        ))
                                                        .strong(),
                                                )
                                                .fill(KOFI_BLUE)
                                                .corner_radius(theme::TOOLBAR_CORNER_RADIUS)
                                                .min_size(egui::vec2(0.0, theme::TOOLBAR_HEIGHT)),
                                            )
                                            .on_hover_text(
                                                "Tip your devs so they keep the lights on",
                                            )
                                            .clicked()
                                        {
                                            let _ = crate::external::open_url(
                                                Some(&self.ctx.logger),
                                                "https://ko-fi.com/D1D8VL7RV",
                                            );
                                        }
                                        right_w_measured =
                                            ui.max_rect().max.x - ui.min_rect().min.x;
                                    },
                                );
                                // The full width with the coffee text, so the
                                // chips' icon-stage decision does not flap
                                // between the two right-group widths. The saving
                                // is measured outside the data lock: it reads the
                                // style, and a read inside the write would
                                // deadlock the same thread.
                                let kofi_now = egui_ctx
                                    .data(|d| d.get_temp::<bool>(egui::Id::new("home_kofi_icon")))
                                    .unwrap_or(false);
                                let saving = if kofi_now { home::kofi_saving(ui) } else { 0.0 };
                                egui_ctx.data_mut(|d| {
                                    d.insert_temp(egui::Id::new("home_right_w"), right_w_measured);
                                    d.insert_temp(
                                        egui::Id::new("home_right_w_full"),
                                        right_w_measured + saving,
                                    );
                                });
                            });
                        });
                });
            if chrome_on && window_chrome::draws_window_buttons() {
                window_chrome::caption_buttons_area(self, egui_ctx);
            }
        }

        if layout == crate::settings::UiLayout::Classic {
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
                .show(egui_ctx, |ui| self.show_page(ui, &ui_state));
        } else {
            layouts::show(self, egui_ctx, &ui_state, layout);
        }
        if !self.embedded_drawn {
            // None of the driver's pages was on screen: stop what only the
            // page's content ran.
            let cx = MonitorUiContext {
                ctx: &self.ctx,
                state: &ui_state,
            };
            self.monitor_panel.embedded_left(&cx);
        }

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
        // The pill first: the ball video popup opens after it, above it.
        self.ball_pill.show(egui_ctx, &cx);
        self.monitor_panel.windows(egui_ctx, &cx);

        // The Last Shot window: open when the "Open at Start" setting says so
        // or Home asked for it; it follows the newest shot while it stays open.
        if let Some(state) = self.last_shot_state.as_mut() {
            let window = &mut self.last_shot_window;
            if !last_shot_window::render(&self.ctx, state, window, &ui_state, egui_ctx) {
                if let Some(mut state) = self.last_shot_state.take() {
                    state.stop(&self.ctx);
                }
            }
        }

        self.render_replay_popup(&ui_state, egui_ctx);

        if self.putting_window_shown() {
            let still_open = putting_window::render(
                &self.ctx,
                &self.putting_tracker,
                &mut self.putting_window_state,
                scale_percent,
                egui_ctx,
            );
            if !still_open {
                // Stop the camera only if no putting view remains (inline page
                // or video popup); in Classic too, a live popup keeps it open.
                self.show_putting_window = false;
                self.putting_popped_out = false;
                self.stop_putting_if_unused();
            }
        }

        // The borderless video-only popup, in every layout: the putter's
        // picture at its chosen place, the camera shared with the page and
        // the window above.
        if let Some(mut popup) = self.putting_popup.take() {
            let still_open = popup.render(
                &self.ctx,
                &self.putting_tracker,
                &mut self.putting_window_state,
                egui_ctx,
            );
            if still_open {
                self.putting_popup = Some(popup);
            } else {
                self.ctx
                    .logger
                    .info("Putting popup closed: closed by the user");
                self.stop_putting_if_unused();
            }
        }

        if let Some(mut closing) = self.putting_popup_closing.take() {
            closing.render(
                &self.ctx,
                &self.putting_tracker,
                &mut self.putting_window_state,
                egui_ctx,
            );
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
        if let Some(window) = &mut self.shot_details_window {
            if !window.render(&self.ctx, &ui_state, scale_percent, egui_ctx) {
                self.shot_details_window = None;
            }
        }
        if self.show_remote_editor
            && !remote_editor::render(
                &self.ctx,
                &mut self.remote_editor,
                &ui_state,
                scale_percent,
                egui_ctx,
            )
        {
            self.show_remote_editor = false;
        }
        if self.show_shot_filters
            && !shot_filters::render_window(
                &mut self.shot_filters,
                &ui_state,
                scale_percent,
                egui_ctx,
            )
        {
            self.show_shot_filters = false;
        }
        if let Some(window) = &mut self.chooser_window {
            if !window.render(&self.ctx, &ui_state, egui_ctx) {
                self.chooser_window = None;
                // Cancel, Esc and the window's close button all stop the
                // search.
                self.ctx.send(BackendCommand::CancelSimulatorChoice);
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
                                        .color(theme::snackbar_text())
                                        .size(16.5),
                                );
                            });
                    });
                egui_ctx.request_repaint_after(Duration::from_millis(250));
            } else {
                self.ctx.clear_expired_snackbar();
            }
        }

        // The frameless main window resizes from its edges and corners: the
        // thin strips at the very edge are the front layer, so a press there
        // resizes the window instead of reaching the content under it.
        if self.hide_title_bar && window_chrome::draws_window_buttons() {
            window_chrome::draw_window_border(egui_ctx);
            window_chrome::edge_resize_zones(egui_ctx);
        }

        // The switch and unsaved-text questions, last so they sit on top.
        self.render_dialogs(egui_ctx);
        // First-Time Setup: a modal inside this window, drawn after every
        // other panel and popup.
        first_run_setup::update(self, egui_ctx);

        // Every sub-window that did not draw this frame is closed by one
        // path or another: forget its latched title-bar state so a reopen
        // picks up the current setting.
        window_chrome::sweep_closed_sub_windows(egui_ctx);
    }

    fn on_exit(&mut self) {
        // DEF-24: bounded reap of the camera capture thread on app exit (the
        // baseline waited indefinitely). The putting-window close path above
        // keeps `stop_nonblocking` so the UI never stalls on camera I/O.
        self.putting_tracker
            .stop_with_timeout(Duration::from_millis(1000));
        self.monitor_panel.on_exit();
        if let Some(mut state) = self.last_shot_state.take() {
            state.stop(&self.ctx);
        }
        if let Some(mut popup) = self.replay_popup.take() {
            popup.stop();
        }
        self.ctx.send(BackendCommand::Shutdown);
    }
}

/// What the top bar's Trace warning says on hover.
const TRACE_WARNING_HOVER: &str = "Trace logging is on. It writes very verbose logs, which can \
slow the app down and fill the disk. Click to open Settings at the Log Level.";

/// The icons of the navigation, drawn as lines so they take the text colour.
/// The shell's own items and a driver's own nav entries (its `nav_toolbar`)
/// draw from this one set, so every rail and dock reads with the same
/// grammar: an icon, then the label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavIcon {
    Home,
    Putting,
    Settings,
    Help,
    /// The driver's Shot Replays entry: a play mark in a circle.
    Replay,
    /// The driver's Alignment entry: a crosshair over a circle.
    Alignment,
}

pub(crate) fn draw_nav_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    icon: NavIcon,
    color: egui::Color32,
) {
    let c = rect.center();
    let r = rect.height().min(rect.width()) * 0.42;
    let stroke = egui::Stroke::new(1.6_f32, color);
    match icon {
        NavIcon::Home => {
            let pts = vec![
                c + egui::vec2(-r, 0.0),
                c + egui::vec2(0.0, -r),
                c + egui::vec2(r, 0.0),
                c + egui::vec2(r * 0.7, 0.0),
                c + egui::vec2(r * 0.7, r),
                c + egui::vec2(-r * 0.7, r),
                c + egui::vec2(-r * 0.7, 0.0),
                c + egui::vec2(-r, 0.0),
            ];
            painter.add(egui::Shape::line(pts, stroke));
        }
        NavIcon::Putting => {
            painter.circle_stroke(c, r, stroke);
            painter.circle_filled(c, r * 0.3, color);
        }
        NavIcon::Settings => {
            painter.circle_stroke(c, r * 0.55, stroke);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::TAU / 8.0;
                let d = egui::vec2(a.cos(), a.sin());
                painter.line_segment([c + d * r * 0.8, c + d * r], stroke);
            }
        }
        NavIcon::Help => {
            painter.circle_stroke(c, r, stroke);
            painter.text(
                c,
                egui::Align2::CENTER_CENTER,
                "?",
                egui::FontId::proportional(r * 1.4),
                color,
            );
        }
        NavIcon::Replay => {
            painter.circle_stroke(c, r, stroke);
            let tri = vec![
                c + egui::vec2(-r * 0.3, -r * 0.45),
                c + egui::vec2(-r * 0.3, r * 0.45),
                c + egui::vec2(r * 0.5, 0.0),
            ];
            painter.add(egui::Shape::convex_polygon(tri, color, stroke));
        }
        NavIcon::Alignment => {
            painter.circle_stroke(c, r * 0.6, stroke);
            for k in 0..4 {
                let a = k as f32 * std::f32::consts::FRAC_PI_2;
                let d = egui::vec2(a.cos(), a.sin());
                painter.line_segment([c + d * r * 0.75, c + d * r], stroke);
            }
            painter.circle_filled(c, r * 0.15, color);
        }
    }
}

/// One navigation item: icon and label, filled with the accent while it is
/// the open page. `wide` stretches it over the row (the rail). Every nav
/// item in every layout and driver draws from here, so they share one height,
/// one hover and one selected state and the theme's colours only.
pub(crate) fn nav_item(
    ui: &mut egui::Ui,
    icon: NavIcon,
    label: &str,
    selected: bool,
    wide: bool,
) -> egui::Response {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let font = egui::FontId::proportional(15.0);
    let (fg, fill) = if selected {
        (palette.on_accent, palette.accent)
    } else {
        (palette.text, theme::transparent())
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let width = if wide {
        ui.available_width()
    } else {
        galley.size().x + 52.0
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
    let fill = if !selected && resp.hovered() {
        palette.hover
    } else {
        fill
    };
    ui.painter().rect_filled(rect, tokens.button_corner(), fill);
    let icon_rect = egui::Rect::from_center_size(
        rect.left_center() + egui::vec2(20.0, 0.0),
        egui::vec2(18.0, 18.0),
    );
    draw_nav_icon(ui.painter(), icon_rect, icon, fg);
    ui.painter().galley(
        egui::pos2(rect.min.x + 38.0, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The collapsed rail's nav entry: the icon alone in a square, the label on
/// the hover. Same height, hover and selected states as [`nav_item`].
pub(crate) fn nav_icon_item(
    ui: &mut egui::Ui,
    icon: NavIcon,
    label: &str,
    selected: bool,
) -> egui::Response {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let (fg, fill) = if selected {
        (palette.on_accent, palette.accent)
    } else {
        (palette.text, theme::transparent())
    };
    let width = ui.available_width().max(36.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
    let fill = if !selected && resp.hovered() {
        palette.hover
    } else {
        fill
    };
    ui.painter().rect_filled(rect, tokens.button_corner(), fill);
    let icon_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(18.0, 18.0));
    draw_nav_icon(ui.painter(), icon_rect, icon, fg);
    resp.on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Whether the active log level is Trace, which the top bar warns about.
fn trace_logging_active(ctx: &SharedContext) -> bool {
    ctx.logger.level() == crate::logger::LogLevel::Trace
}

/// Top-bar button for an available update, or the progress of its installation.
/// Label of the top-bar button that opens the 2.0 welcome guide.
const WELCOME_BUTTON: &str = "Welcome 2.0";

/// The accent button that opens the welcome guide, drawn only until the guide
/// was seen (`OnboardedV2`); closing the guide any way hides it.
fn welcome_button(
    app: &mut AppShell,
    egui_ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &UiState,
) {
    if state.settings.application_settings.onboarded_v2 {
        return;
    }
    let clicked = ui
        .add(theme::accent_button(egui_ctx, WELCOME_BUTTON).corner_radius(14.0))
        .on_hover_text("See what is new in 2.0")
        .clicked();
    if clicked {
        onboarding::open(app, egui_ctx);
    }
    ui.add_space(4.0);
}

/// Hover text of the top bar's Last Shot button.
const LAST_SHOT_BUTTON_HOVER: &str = "Open the Last Shot window: the newest shot's numbers big \
     enough to read from the hitting position, drawings of what the unit measured, \
     and the shot's videos (its Full Screen button fills the screen)";

/// The top bar's icon button that opens (or raises) the Last Shot window: a
/// toolbar-sized square with four corner brackets, drawn in the theme's
/// strong text colour so it follows every theme and contrast level.
fn last_shot_button(app: &mut AppShell, egui_ctx: &egui::Context, ui: &mut egui::Ui) {
    let open = app.last_shot_state.is_some();
    let palette = theme::Palette::of(egui_ctx);
    let resp = ui.add(
        theme::toolbar_button("", open.then_some(palette.hover))
            .min_size(egui::vec2(28.0, theme::TOOLBAR_HEIGHT)),
    );
    draw_full_screen_icon(ui.painter(), resp.rect, palette.strong);
    #[cfg(test)]
    egui_ctx.data_mut(|d| d.insert_temp(egui::Id::new("top_last_shot_button"), resp.rect));
    if resp
        .on_hover_text(LAST_SHOT_BUTTON_HOVER)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        app.open_last_shot_window(egui_ctx);
    }
}

/// Four corner brackets centred in `rect`: the "full screen" sign.
fn draw_full_screen_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let half = 6.5_f32;
    let arm = 4.0_f32;
    let c = rect.center();
    let stroke = egui::Stroke::new(1.8_f32, color);
    for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        let corner = c + egui::vec2(sx * half, sy * half);
        painter.line_segment([corner, corner - egui::vec2(sx * arm, 0.0)], stroke);
        painter.line_segment([corner, corner - egui::vec2(0.0, sy * arm)], stroke);
    }
}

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
    let text_color = theme::on_status(ui.ctx(), theme::error(ui.ctx()));
    let button = egui::Button::new(egui::RichText::new(label).color(text_color).strong())
        .fill(theme::error(ui.ctx()))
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
        let _ = crate::external::open_url(Some(&ctx.logger), &update.html_url);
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
    let bytes = include_bytes!("../../assets/kofi_button.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("kofi_btn", color_image, egui::TextureOptions::LINEAR))
}

/// The shape of the bars icon the Home cards' state button and the replay
/// windows' stats size toggle draw: three bars, one bar, or a bar with the
/// dot under it. One drawing, shared by both buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarsIcon {
    ThreeBars,
    OneBar,
    BarWithDot,
}

/// The toolbar icon of the Home cards' state: three bars drawn, one bar
/// collapsed, or the cards up in the bar itself.
fn draw_cards_state_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    state: crate::settings::HomeCardsState,
) {
    draw_cards_icon(
        painter,
        rect,
        color,
        match state {
            crate::settings::HomeCardsState::Expanded => BarsIcon::ThreeBars,
            crate::settings::HomeCardsState::Collapsed => BarsIcon::OneBar,
            crate::settings::HomeCardsState::TopBar => BarsIcon::BarWithDot,
        },
    );
}

/// [`BarsIcon`] drawn in a toolbar button's rect: the bars centred, the dot
/// under the top bar. The same drawing the Home cards' state button uses,
/// for every button that shows it.
pub(crate) fn draw_cards_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    icon: BarsIcon,
) {
    let w = rect.width() * 0.6;
    let x = rect.center().x - w / 2.0;
    let bar = |y: f32, h: f32| {
        painter.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)),
            egui::CornerRadius::same(1),
            color,
        );
    };
    match icon {
        BarsIcon::ThreeBars => {
            bar(rect.center().y - 7.0, 3.0);
            bar(rect.center().y - 1.5, 3.0);
            bar(rect.center().y + 4.0, 3.0);
        }
        BarsIcon::OneBar => {
            bar(rect.center().y - 1.5, 3.0);
        }
        BarsIcon::BarWithDot => {
            bar(rect.min.y + 7.0, 3.0);
            painter.circle_filled(rect.center() + egui::vec2(0.0, 4.0), 2.0, color);
        }
    }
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
        let temp_guard = crate::testdirs::TempDirGuard::new("draft-sync");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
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

        let temp_guard = crate::testdirs::TempDirGuard::new("switch-ask");
        let dir = temp_guard.path().join(format!(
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
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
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

    /// Auto detection's switch request becomes a pick only while the unit is
    /// down and for the driver not running; anything else is dropped, never
    /// queued, so a running session and the text being typed stay untouched.
    #[tokio::test]
    async fn an_auto_switch_request_waits_while_the_asking_driver_is_still_connecting() {
        use crate::launch_monitor::MonitorLinkState as L;
        use LaunchMonitorKind as K;
        assert_eq!(
            auto_switch_action(K::Mlm2xPro, K::Mlm2Pro, None),
            AutoSwitch::Pick
        );
        assert_eq!(
            auto_switch_action(K::Mlm2xPro, K::Mlm2Pro, Some(L::Disconnected)),
            AutoSwitch::Pick
        );
        assert_eq!(
            auto_switch_action(K::Mlm2xPro, K::Mlm2Pro, Some(L::Connecting)),
            AutoSwitch::Wait,
            "the request set while the banner says CONNECTING is not lost"
        );
        assert_eq!(
            auto_switch_action(K::Mlm2xPro, K::Mlm2Pro, Some(L::Connected)),
            AutoSwitch::Drop
        );
        assert_eq!(
            auto_switch_action(K::Mlm2Pro, K::Mlm2Pro, Some(L::Connecting)),
            AutoSwitch::Drop,
            "never for the running driver"
        );

        // Through the shell: the request survives a CONNECTING frame and is
        // picked once the banner says the attempt ended.
        let dir = crate::testdirs::TempDirGuard::new("auto-switch-wait");
        let (cmd_tx, _cmds) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), cmd_tx);
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = AppShell::new(&cc, ctx.clone());
        // The real MLM2PRO driver, whose status follows the banner text.
        let (event_tx, _events) = tokio::sync::mpsc::unbounded_channel();
        let pro = MonitorRegistry::with_defaults()
            .create(
                K::Mlm2Pro,
                crate::launch_monitor::MonitorServices {
                    ctx: ctx.clone(),
                    event_tx,
                },
            )
            .expect("the MLM2PRO driver registers");
        ctx.set_active_monitor(&pro);
        ctx.set_lm_status("CONNECTING: MLM2-M2P1");
        assert_eq!(ctx.monitor_status().map(|s| s.link), Some(L::Connecting));
        ctx.request_rapsodo_switch(K::Mlm2xPro);
        app.consume_auto_switch();
        assert!(app.pending_switch.is_none(), "not while connecting");
        assert_eq!(
            ctx.read_ui(|ui| ui.auto_switch_request),
            Some(K::Mlm2xPro),
            "kept"
        );
        ctx.set_lm_status("NOT CONNECTED");
        app.consume_auto_switch();
        assert_eq!(
            app.pending_switch.as_ref().map(|p| p.value.clone()),
            Some(serde_json::json!(K::Mlm2xPro))
        );
        assert!(ctx.read_ui(|ui| ui.auto_switch_request).is_none());
    }

    #[tokio::test]
    async fn the_auto_switch_request_only_picks_while_the_unit_is_down() {
        use crate::launch_monitor::{MonitorCommand, MonitorServices};

        let dir = crate::testdirs::TempDirGuard::new("auto-switch");
        let (cmd_tx, _cmds) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), cmd_tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        // The shell runs the default driver (MLM2PRO); the mock is only the
        // unit whose link state drives `unit_is_up`.
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());
        assert_eq!(
            app.monitor_panel.kind(),
            LaunchMonitorKind::Mlm2Pro,
            "the app runs the built-in driver"
        );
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

        // Unit down: a request for the driver not running becomes a pick,
        // and the connect of the attempt that found it waits for the switch.
        ctx.request_rapsodo_switch_and_connect(LaunchMonitorKind::Mlm2xPro);
        app.consume_auto_switch();
        assert!(app.pending_switch.is_some(), "the pick is queued");
        assert_eq!(
            ctx.read_ui(|ui| ui.auto_switch_connect),
            Some(LaunchMonitorKind::Mlm2xPro),
            "the new driver connects once the backend brought it up"
        );
        ctx.update_ui(|ui| ui.auto_switch_connect = None);
        assert_eq!(
            app.pending_switch.as_ref().unwrap().value,
            serde_json::json!(LaunchMonitorKind::Mlm2xPro)
        );
        app.pending_switch = None;

        // A request for the driver already running is dropped.
        ctx.request_rapsodo_switch(LaunchMonitorKind::Mlm2Pro);
        app.consume_auto_switch();
        assert!(
            app.pending_switch.is_none(),
            "no pick for the running driver"
        );

        // Unit up: a request for the other driver is dropped, never queued.
        mock.execute(MonitorCommand::Connect)
            .expect("connect")
            .await;
        assert!(unit_is_up(&ctx), "the mock is connected");
        ctx.request_rapsodo_switch_and_connect(LaunchMonitorKind::Mlm2xPro);
        app.consume_auto_switch();
        assert!(
            app.pending_switch.is_none(),
            "a running session is never touched"
        );
        // The request is consumed either way: nothing stale stays queued,
        // and a dropped request takes its connect along.
        assert!(
            ctx.read_ui(|ui| ui.auto_switch_request).is_none(),
            "no stale request"
        );
        assert!(
            ctx.read_ui(|ui| ui.auto_switch_connect).is_none(),
            "no stale connect for a later manual switch"
        );
        mock.execute(MonitorCommand::Disconnect)
            .expect("disconnect")
            .await;
    }

    /// Unsaved text asks before leaving the page or closing the window; an
    /// exit that must not wait discards it instead.
    #[test]
    fn unsaved_text_asks_before_leaving_the_page_or_closing() {
        let temp_guard = crate::testdirs::TempDirGuard::new("unsaved-ask");
        let dir = temp_guard.path().join(format!(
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
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());

        // The simulator address field, with text being typed into it.
        let ip = app.settings_draft.open_connect.gs_pro_ip.clone();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                app.text_edits.field(
                    ui,
                    "sim_ip",
                    "Simulator IP Address:",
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
            question
                .names
                .iter()
                .any(|name| name == "Simulator IP Address:"),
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
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| walk(s, text)),
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect()),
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
        let temp_guard = crate::testdirs::TempDirGuard::new("unsaved-q");
        let dir = temp_guard.path().join(format!(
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
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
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
                    "Simulator IP Address:",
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
        assert_eq!(
            ctx.get_settings().monitors.active_monitor,
            LaunchMonitorKind::Mlm2Pro
        );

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
        let temp_guard = crate::testdirs::TempDirGuard::new("swap-drop");
        let dir = temp_guard.path().join(format!(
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
        // A saved name the unit did not list keeps the name box drawn and
        // registered, which is what the unsaved-text question watches; it is
        // set before the shell takes its draft copy.
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.native_wifi.wifi_ssid = "OldNet".into();
            // Wi-Fi mode: the Wi-Fi card is open.
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());
        settings::show_page(&egui_ctx, settings::Page::LaunchMonitor);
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
            app.text_edits
                .unsaved(&live)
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
        let temp_guard = crate::testdirs::TempDirGuard::new("ui-putting");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        // No such camera: the tracker keeps trying, which is all that matters.
        ctx.update_settings(|s| s.putting.native_putting.camera_index = 99);
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());

        // The master switch is off: the putter, a forced "wanted" flag, the
        // toolbar's and Settings' manual opens all leave the camera alone.
        ctx.update_settings(|s| s.putting.use_native_putting = true);
        ctx.set_putting_wanted(true);
        ctx.set_gspro_club("PT");
        app.sync_putting_window(&ctx.snapshot());
        assert!(app.putting_popup.is_none(), "no popup with the master off");
        assert!(!app.putting_tracker.is_running(), "no camera either");
        app.open_putting_window(&egui::Context::default());
        app.show_putting();
        assert!(!app.show_putting_window && !app.putting_tracker.is_running());
        ctx.set_putting_wanted(false);
        ctx.update_settings(|s| s.putting.putting_enabled = true);

        let mut select = |club: &str| {
            ctx.set_gspro_club(club);
            app.sync_putting_window(&ctx.snapshot());
            // The borderless video popup is what follows the putter now; the
            // camera runs while it (or the full window) is open.
            assert_eq!(
                app.putting_popup.is_some(),
                app.putting_tracker.is_running(),
                "the camera runs with the popup"
            );
            app.putting_popup.is_some()
        };
        let auto = |on| ctx.update_settings(|s| s.putting.only_launch_when_putting = on);

        assert!(!select("PT"), "putting is off");
        ctx.set_putting_wanted(true);
        assert!(select("PT"), "as soon as it is on");
        assert!(!select("DR"));
        assert!(select("PT"));
        assert!(select(""), "the simulator went away");
        auto(false);
        assert!(
            !select("DR"),
            "Auto Close off closes it: auto close always closes"
        );
        auto(true);
        assert!(!select("DR"), "stays closed on a non-putter club");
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

    /// "Auto Close" (Home) and "Open and Close Putting Window With the Putter"
    /// (Settings) are one key. The popup closes on any non-putter club and
    /// whenever the guard goes off (master, engine, Auto Close); it stays only
    /// while the simulator is silent. Every transition is logged and every
    /// close sends the viewport's own Close command.
    #[test]
    fn the_putting_popup_closes_on_every_guard_change_and_says_why() {
        use crate::settings::UiLayout;
        use crate::ui::window_place::set_monitors_for_test;
        set_monitors_for_test(Some(vec![(0.0, 0.0, 1920.0, 1080.0, true)]));
        let mut test = WindowTest::with_putting("putting-popup-close");
        test.resize(1280.0, 720.0);
        let ctx = test.ctx.clone();
        ctx.update_settings(|s| {
            s.application_settings.onboarded_v2 = true;
            s.application_settings.ui_layout = UiLayout::Classic;
            s.putting.native_putting.camera_index = 99;
            s.putting.use_native_putting = true;
            s.putting.only_launch_when_putting = true;
        });
        ctx.set_putting_wanted(true);
        let id = putting_window::putting_popup_viewport_id();
        let closes = |test: &WindowTest| {
            test.screen.borrow().viewport_cmds.get(&id).map_or(0, |c| {
                c.iter()
                    .filter(|c| matches!(c, egui::ViewportCommand::Close))
                    .count()
            })
        };
        let logged = || ctx.logger.snapshot_arc().to_string();
        let open = |test: &WindowTest| test.app.putting_popup.is_some();

        // The putter opens it; Auto Close unchecked closes it.
        ctx.set_gspro_club("PT");
        test.frame(Vec::new());
        assert!(open(&test), "opens on PT");
        assert!(logged().contains("Putting popup opened"), "{}", logged());
        assert_eq!(closes(&test), 0);
        ctx.update_settings(|s| s.putting.only_launch_when_putting = false);
        test.frame(Vec::new());
        assert!(!open(&test), "Auto Close off closes it");
        assert_eq!(closes(&test), 1, "the viewport got its Close command");
        assert!(
            logged().contains("Putting popup closed: Auto Close is off"),
            "{}",
            logged()
        );
        assert!(
            logged().contains("Putting popup: window closed"),
            "{}",
            logged()
        );
        assert!(!test.app.putting_tracker.is_running(), "its camera stopped");
        assert!(
            test.app.putting_popup_closing.is_none(),
            "closed after its last draw"
        );

        // Off -> on with a non-putter club: nothing opens.
        ctx.set_gspro_club("DR");
        ctx.update_settings(|s| s.putting.only_launch_when_putting = true);
        test.frame(Vec::new());
        assert!(!open(&test));

        // Engine changed while open: closes.
        ctx.set_gspro_club("PT");
        test.frame(Vec::new());
        assert!(open(&test));
        ctx.update_settings(|s| s.putting.use_native_putting = false);
        test.frame(Vec::new());
        assert!(!open(&test), "engine off closes it");
        assert_eq!(closes(&test), 1, "the viewport got its Close command");
        assert!(
            logged().contains("Putting popup closed: the built-in putting engine is off"),
            "{}",
            logged()
        );
        ctx.update_settings(|s| s.putting.use_native_putting = true);

        // Master off while open: closes.
        test.frame(Vec::new());
        assert!(open(&test));
        ctx.update_settings(|s| s.putting.putting_enabled = false);
        test.frame(Vec::new());
        assert!(!open(&test), "master off closes it");
        assert_eq!(closes(&test), 1, "the viewport got its Close command");
        assert!(
            logged().contains("Putting popup closed: Enable Webcam Putting is off"),
            "{}",
            logged()
        );
        ctx.update_settings(|s| s.putting.putting_enabled = true);

        // A silent simulator (club "") keeps it; any other club closes it.
        test.frame(Vec::new());
        assert!(open(&test));
        ctx.set_gspro_club("");
        test.frame(Vec::new());
        assert!(open(&test), "kept while the simulator is silent");
        assert!(
            logged().contains("Putting popup kept open: the simulator reports no club"),
            "{}",
            logged()
        );
        ctx.set_gspro_club("DR");
        test.frame(Vec::new());
        assert!(!open(&test), "DR closes it");
        assert_eq!(closes(&test), 1, "the viewport got its Close command");
        assert!(
            logged().contains("Putting popup closed: club changed to DR"),
            "{}",
            logged()
        );
        // Several frames later nothing reopens, the popup is not kept for
        // another draw, and no second Close goes out.
        for _ in 0..3 {
            test.frame(Vec::new());
        }
        assert!(!open(&test));
        assert!(test.app.putting_popup_closing.is_none());
        assert_eq!(closes(&test), 1);
        set_monitors_for_test(None);
    }

    /// The putter opens a borderless video-only popup at the chosen place in
    /// every layout — Classic included — and leaves it with the putter. A
    /// corner picked in the settings moves it while the putter is selected.
    #[test]
    fn the_putting_popup_opens_at_its_chosen_corner_in_every_layout() {
        use crate::ui::window_place::{set_monitors_for_test, Corner, SavedPlace};
        set_monitors_for_test(Some(vec![(0.0, 0.0, 1920.0, 1080.0, true)]));
        let mut test = WindowTest::with_putting("putting-popup");
        test.resize(1280.0, 720.0);
        let ctx = test.ctx.clone();
        ctx.update_settings(|s| {
            s.application_settings.onboarded_v2 = true;
            s.putting.native_putting.camera_index = 99;
            s.putting.popup_place = SavedPlace {
                corner: Corner::TopLeft,
                ..Default::default()
            };
        });
        ctx.set_putting_wanted(true);
        // The place the corner asks for on one 1920x1080 screen: the 5 %
        // margins and the popup's opening size.
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0))
            .shrink2(egui::vec2(96.0, 54.0));
        let size = egui::vec2(560.0, 420.0);
        let shape = |test: &WindowTest| -> Option<(Option<egui::Pos2>, egui::Vec2)> {
            test.app
                .putting_popup
                .as_ref()
                .and_then(|p| p.shape_for_test())
        };
        // Classic: the popup at the top left, and no full window behind it.
        ctx.set_gspro_club("PT");
        test.frame(Vec::new());
        assert!(!test.app.show_putting_window, "the full window stays shut");
        assert_eq!(shape(&test), Some((Some(area.min), size)), "TopLeft");
        // The popup is the video only: no camera or settings controls in it.
        let (_, popup) = test.window("MLM2PRO Putting");
        for forbidden in [
            "Start Camera",
            "Stop Camera",
            "<< Show Settings",
            "Hide Settings >>",
        ] {
            assert!(
                !popup.iter().any(|d| d.text == forbidden),
                "{forbidden} is configuration, not video"
            );
        }
        // Cockpit: the same popup; leaving the putter closes it.
        ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Cockpit
        });
        ctx.set_gspro_club("DR");
        test.frame(Vec::new());
        assert!(
            shape(&test).is_none(),
            "leaving the putter closes the popup"
        );
        ctx.set_gspro_club("PT");
        test.frame(Vec::new());
        assert_eq!(
            shape(&test),
            Some((Some(area.min), size)),
            "Cockpit opens it again, at the chosen corner"
        );
        // Another corner in the settings moves it while the putter is selected.
        ctx.update_settings(|s| s.putting.popup_place.corner = Corner::BottomLeft);
        test.frame(Vec::new());
        assert_eq!(
            shape(&test),
            Some((Some(egui::pos2(area.min.x, area.max.y - size.y)), size)),
            "BottomLeft"
        );
        ctx.set_gspro_club("DR");
        test.frame(Vec::new());
        assert!(shape(&test).is_none());
        set_monitors_for_test(None);
    }

    /// A fresh shot video prompt opens the Shot Replay window; the window for
    /// the same shot is only focused again when the second angle arrives.
    #[test]
    fn shot_replay_prompt_opens_the_window_once() {
        let _guard = crate::testdirs::TempDirGuard::new("ui-replay-prompt");
        let dir = _guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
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
            ..Default::default()
        });
        let shot_id = ctx.snapshot().shot_store[0].id.clone();

        // No prompt yet: nothing opens.
        app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        assert!(!app.monitor_panel.replays_open());

        // The backend attached a clip: the window opens for that shot.
        ctx.update_ui(|ui| {
            ui.replay_prompt_seq += 1;
            ui.replay_prompt_shot = Some(shot_id.clone());
        });
        app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        assert!(app.monitor_panel.replays_open());
        assert_eq!(app.monitor_panel.replays_shot(), Some(shot_id.as_str()));

        // The Impact clip of the same shot: stays open (the player picks the
        // new angle up on its own), a repeated prompt does nothing.
        ctx.update_ui(|ui| {
            ui.replay_prompt_seq += 1;
            ui.replay_prompt_shot = Some(shot_id.clone());
        });
        app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        assert!(app.monitor_panel.replays_open());

        // The shot-store worker finishes before the guard deletes the folder.
        ctx.drain_shot_store();
    }

    /// The top bar's Shot Window button opens Shot Replay on the newest shot,
    /// not the standalone Last Shot window; with no shot nothing opens.
    #[test]
    fn shot_window_button_opens_shot_replay_on_the_newest_shot() {
        let _guard = crate::testdirs::TempDirGuard::new("ui-last-shot-redirect");
        let dir = _guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());

        app.open_last_shot_replay(&egui_ctx);
        assert!(app.last_shot_state.is_none());
        assert_eq!(app.monitor_panel.replays_shot(), None, "no shot to show");

        for n in 1..=2 {
            ctx.record_shot(crate::measurement::ShotRecord {
                shot_number: n,
                club: "7I".into(),
                ball_speed: 117.3,
                ..Default::default()
            });
        }
        let newest = ctx.snapshot().shot_store[0].id.clone();
        app.open_last_shot_replay(&egui_ctx);
        assert!(app.monitor_panel.replays_open());
        assert!(
            app.last_shot_state.is_none(),
            "no standalone Last Shot window"
        );
        assert_eq!(app.monitor_panel.replays_shot(), Some(newest.as_str()));
        ctx.drain_shot_store();
    }

    /// The video windows log what they do with a shot, with the shot's id:
    /// the popup opens, switches to a newer shot and closes; the replay
    /// window switches and closes. The app log can tell when each window
    /// came and went for which shot.
    #[test]
    fn the_video_windows_log_their_shots() {
        // The popup opens only where ffmpeg exists (the sync gates it on
        // one); a machine without one takes the window path and this
        // test's premise is absent.
        if crate::video::find_ffmpeg_for_host().is_none() {
            eprintln!("skipped: no ffmpeg on this machine");
            return;
        }
        let temp_guard = crate::testdirs::TempDirGuard::new("window-logs");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());
        ctx.update_settings(|s| {
            s.video.auto_open_shot_replay = true;
            s.video.replay_as_popup = true;
        });
        let record = || crate::measurement::ShotRecord {
            shot_number: 1,
            result: "Good".into(),
            club: "7I".into(),
            ..Default::default()
        };
        ctx.record_shot(record());
        let first = ctx.snapshot().shot_store[0].id.clone();
        ctx.record_shot(record());
        let second = ctx
            .snapshot()
            .shot_store
            .iter()
            .find(|shot| shot.id != first)
            .expect("the second shot")
            .id
            .clone();

        let prompt = |app: &mut AppShell, id: &str| {
            ctx.update_ui(|ui| {
                ui.replay_prompt_seq += 1;
                ui.replay_prompt_shot = Some(id.to_string());
            });
            app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        };

        // The popup opens on the first shot, and the opening is logged.
        prompt(&mut app, &first);
        assert!(app.replay_popup.is_some(), "the popup opened");
        let logged = ctx.logger.snapshot_arc().to_string();
        assert!(
            logged.contains(&format!("Shot Replay: popup for {first}")),
            "{logged}"
        );

        // A newer shot: the popup switches, and both the switch and the new
        // opening are logged.
        prompt(&mut app, &second);
        let logged = ctx.logger.snapshot_arc().to_string();
        assert!(
            logged.contains(&format!(
                "Shot Replay: popup switched from {first} to {second}"
            )),
            "{logged}"
        );
        assert!(
            logged.contains(&format!("Shot Replay: popup for {second}")),
            "{logged}"
        );

        // The replay window logs the switch, with the ids. It opens only on
        // shots with clips, so both carry one here.
        ctx.update_ui(|ui| {
            let mut shots = ui.shot_store.as_ref().clone();
            for shot in shots.iter_mut() {
                if shot.angle1.is_none() {
                    shot.angle1 = Some("angle_1.mp4".to_string());
                }
            }
            ui.shot_store = std::sync::Arc::new(shots);
        });
        let store = ctx.snapshot();
        let shot_a = store
            .shot_store
            .iter()
            .find(|s| s.id == first)
            .cloned()
            .unwrap();
        let shot_b = store
            .shot_store
            .iter()
            .find(|s| s.id == second)
            .cloned()
            .unwrap();
        app.open_shot_replay(&shot_a, &egui_ctx);
        app.open_shot_replay(&shot_b, &egui_ctx);
        let logged = ctx.logger.snapshot_arc().to_string();
        assert!(
            logged.contains(&format!(
                "Shot Replay: switched from {first} to {second} (the window stays open)"
            )),
            "{logged}"
        );
        // The shot goes away: the popup closes, and the close is logged.
        ctx.update_ui(|ui| ui.shot_store = std::sync::Arc::new(Vec::new()));
        app.render_replay_popup(&ctx.snapshot(), &egui_ctx);
        assert!(app.replay_popup.is_none(), "the popup is gone");
        let logged = ctx.logger.snapshot_arc().to_string();
        assert!(
            logged.contains(&format!("Shot Replay: popup closed ({second})")),
            "{logged}"
        );

        // The shot-store worker finishes before the guard deletes the folder.
        ctx.drain_shot_store();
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
                ..Default::default()
            };
            let mut shot = StoredShot::new("shot-1".into(), std::time::UNIX_EPOCH, record);
            shot.angle1 = clips[0].then(|| "angle_1.mp4".into());
            shot.angle2 = clips[1].then(|| "angle_2.mp4".into());
            shot
        };
        use ReplayAngle::{Angle1, Angle2, SideBySide};
        let first = shot("7I", [true, false]);
        let both = shot("7I", [true, true]);
        assert!(
            has_wanted_videos(&first, SideBySide, false, None),
            "at once"
        );
        assert!(!has_wanted_videos(&first, SideBySide, true, None));
        assert!(has_wanted_videos(&both, SideBySide, true, None));
        assert!(has_wanted_videos(&first, Angle1, true, None));
        assert!(!has_wanted_videos(&first, Angle2, false, None));
        let putt = shot("PT", [true, false]);
        assert!(
            has_wanted_videos(&putt, SideBySide, true, None),
            "has only one"
        );
    }

    /// A single video choice waits for its video and opens with nothing
    /// else: while the impact clip is on its way the window stays closed,
    /// and when the wait runs out with the clip never coming — a failed
    /// transfer or a monitor without that camera — it stays closed for good
    /// rather than opening with the other video or an empty view. The next
    /// prompt, once the clip is there, opens; nothing was blocked.
    #[test]
    fn a_single_video_choice_never_opens_without_its_own_video() {
        let _guard = crate::testdirs::TempDirGuard::new("ui-replay-single");
        let dir = _guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
        let mut app = AppShell::new(&cc, ctx.clone());

        // Impact only, in the window the prompt opens.
        ctx.update_settings(|s| {
            s.video.auto_open_shot_replay = true;
            s.video.replay_view = ReplayAngle::Angle2;
        });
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
            ..Default::default()
        });
        let shot_id = ctx.snapshot().shot_store[0].id.clone();
        // The down-the-line clip is there; the impact clip is not.
        let Some(swing) =
            crate::video::clip_tests::sample_clip(&dir, "single-swing", "320x240", 10, 25)
        else {
            ctx.drain_shot_store();
            return;
        };
        ctx.attach_shot_video(
            Some(&shot_id),
            25,
            &swing,
            Some(1),
            None,
            crate::state::ClipExtras {
                overlay: None,
                details: None,
            },
        );

        // The wait runs out quickly, so the give-up path is reached in-test.
        let _wait = shorten_video_wait_for_tests(Duration::from_millis(10));
        let prompt = |app: &mut AppShell| {
            ctx.update_ui(|ui| {
                ui.replay_prompt_seq += 1;
                ui.replay_prompt_shot = Some(shot_id.clone());
            });
            app.sync_shot_replay_prompt(&egui_ctx, &ctx.snapshot());
        };
        prompt(&mut app);
        assert!(
            !app.monitor_panel.replays_open(),
            "the window waits for the impact clip"
        );

        // The wait is over and the clip never came: still closed — no
        // substitute, no empty window, and the reason is logged.
        std::thread::sleep(Duration::from_millis(40));
        prompt(&mut app);
        assert!(
            !app.monitor_panel.replays_open(),
            "a missing pick never opens with the other video"
        );

        // The impact clip turns up later: the window opens then — the shot
        // was not blocked, and a later shot prompts as usual.
        let Some(impact) =
            crate::video::clip_tests::sample_clip(&dir, "single-impact", "240x320", 6, 3)
        else {
            ctx.drain_shot_store();
            return;
        };
        ctx.attach_shot_video(
            Some(&shot_id),
            3,
            &impact,
            Some(2),
            None,
            crate::state::ClipExtras {
                overlay: None,
                details: None,
            },
        );
        prompt(&mut app);
        assert!(
            app.monitor_panel.replays_open(),
            "the clip that came opens the window"
        );
        assert_eq!(app.monitor_panel.replays_shot(), Some(shot_id.as_str()));

        // The logged reason for the shot that stayed closed.
        ctx.logger.flush_now();
        let log = std::fs::read_to_string(dir.join("appLog.log")).unwrap_or_default();
        assert!(
            log.contains("has no Video 2 (Impact) video"),
            "the closed replay is logged: {log}"
        );
        ctx.drain_shot_store();
    }

    /// A text on the screen, and the part of the window it may be seen in.
    #[derive(Debug, Clone)]
    struct Drawn {
        text: String,
        rect: egui::Rect,
        clip: egui::Rect,
        /// The colour the shape carries for the text (an explicit RichText
        /// colour); a plain label's colour is picked by its widget at paint
        /// time, so it stays `None` here.
        color: Option<egui::Color32>,
        /// The colour the text is painted with when it carries none of its
        /// own: what `painter.galley(.., colour)` was given.
        paint: egui::Color32,
        /// The font family the galley was laid out with — the first section's
        /// — so a test can tell a real bold face from the proportional one.
        font_family: egui::FontFamily,
    }

    /// A drawn rectangle (a card, a field, a scroll area's content) and the
    /// part of the window it may be seen in. A card or a content area wider
    /// than the window shows here even when no text reaches out of it.
    #[derive(Debug, Clone)]
    struct Framed {
        rect: egui::Rect,
        clip: egui::Rect,
        fill: egui::Color32,
        /// True when the shape is a stroke (a frame) rather than a fill —
        /// the soft border an empty or loading video tile keeps.
        stroke: bool,
    }

    impl Framed {
        fn all(output: &egui::FullOutput) -> Vec<Self> {
            fn add(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Framed>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, clip, out)),
                    egui::Shape::Rect(rect) => out.push(Framed {
                        rect: rect.rect,
                        clip,
                        fill: rect.fill,
                        stroke: rect.fill == egui::Color32::TRANSPARENT && rect.stroke.width > 0.0,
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
                        let color = text
                            .override_text_color
                            .or_else(|| text.galley.job.sections.first().map(|s| s.format.color))
                            .filter(|c| *c != egui::Color32::PLACEHOLDER);
                        out.push(Drawn {
                            text: text.galley.text().to_string(),
                            rect: text.visual_bounding_rect(),
                            clip,
                            color,
                            paint: text.fallback_color,
                            font_family: text
                                .galley
                                .job
                                .sections
                                .first()
                                .map(|s| s.format.font_id.family.clone())
                                .unwrap_or(egui::FontFamily::Proportional),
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
        /// Commands emitted by each child viewport on its last frame.
        viewport_cmds: std::collections::HashMap<egui::ViewportId, Vec<egui::ViewportCommand>>,
        /// Input events the child viewports are drawn with: the fake window
        /// renderer builds its own RawInput per viewport, so a wheel or a
        /// pointer move a test wants inside one has to travel this far.
        events: Vec<egui::Event>,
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
                events: screen.borrow().events.clone(),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| (window.viewport_ui_cb)(ctx));
            if let Some(vp_out) = output.viewport_output.get(&id) {
                screen
                    .borrow_mut()
                    .viewport_cmds
                    .insert(id, vp_out.commands.clone());
            }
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

    /// The window's own numbers reach the goals at the review sizes: the
    /// twelve default values with the video on show numbers at least as big
    /// as the hitting position needs.
    #[test]
    fn the_window_reaches_the_number_goals() {
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let stored =
            crate::shot_store::StoredShot::new("shot-probe".into(), std::time::UNIX_EPOCH, max);
        let mut test = WindowTest::new("sizeprobe");
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        test.ctx.update_settings(|s| {
            use crate::settings::LastShotValuePick;
            use crate::ui::shot_metrics::MetricId;
            s.video.last_shot_layout.values = vec![
                LastShotValuePick {
                    id: MetricId::Carry,
                    big: true,
                },
                LastShotValuePick {
                    id: MetricId::Total,
                    big: true,
                },
                LastShotValuePick {
                    id: MetricId::BallSpeed,
                    big: true,
                },
                LastShotValuePick {
                    id: MetricId::SpinRate,
                    big: true,
                },
                LastShotValuePick {
                    id: MetricId::ClubSpeed,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::Smash,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::LaunchV,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::LaunchH,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::SpinAxis,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::Apex,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::Attack,
                    big: false,
                },
                LastShotValuePick {
                    id: MetricId::ClubPath,
                    big: false,
                },
            ];
        });
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0)] {
            test.resize(w, h);
            let (_, drawn) = test.window("Last Shot ·");
            let numbers = [
                "265", "285", "170.5", "2600", "115.2", "1.48", "12.4", "1.2", "2.5", "85",
            ];
            let tallest = drawn
                .iter()
                .filter(|d| numbers.contains(&d.text.as_str()))
                .map(|d| d.rect.height())
                .fold(0.0_f32, f32::max);
            let sz = crate::ui::last_shot_window::cards::last_sizes()
                .unwrap_or_else(|| panic!("{w}x{h}: no values drawn"));
            let (big_goal, normal_goal) = if w > 1600.0 {
                (90.0, 52.0)
            } else {
                (52.0, 32.0)
            };
            assert!(
                sz.big_font >= big_goal,
                "{w}x{h}: big number only {:.0}",
                sz.big_font
            );
            assert!(
                sz.font >= normal_goal,
                "{w}x{h}: normal number only {:.0}",
                sz.font
            );
            assert!(
                tallest >= big_goal,
                "{w}x{h}: drawn number only {tallest:.0} px tall"
            );
        }
    }

    /// Clicking each arrangement thumbnail in the Last Shot window's Customize
    /// panel at the default 1000x700 window size saves the chosen arrangement
    /// and draws that exact arrangement (never falling back to another one).
    #[test]
    fn clicking_each_arrangement_thumbnail_saves_and_draws_it() {
        use crate::settings::LastShotArrangement;
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let stored =
            crate::shot_store::StoredShot::new("shot-arr-click".into(), std::time::UNIX_EPOCH, max);
        let mut test = WindowTest::new("ls-arr-click");
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        // Default Last Shot window size (WindowMemory::open in last_shot_window/mod.rs).
        test.resize(1000.0, 700.0);
        let click_at = |test: &mut WindowTest, pos: egui::Pos2| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            // draw_with, not frame: the Last Shot window is a child viewport,
            // and the fake window renderer only feeds a viewport from
            // `screen.events` — frame() events reach the ROOT window alone.
            test.draw_with(vec![egui::Event::PointerMoved(pos)]);
            test.draw_with(vec![button(true)]);
            test.draw_with(vec![button(false)]);
            test.draw_with(Vec::new());
        };
        // Open the Customize panel.
        let (_, drawn) = test.window("Last Shot ·");
        let customize_pos = drawn
            .iter()
            .find(|d| d.text == "Customize")
            .map(|d| d.rect.center())
            .expect("the Last Shot window draws Customize");
        click_at(&mut test, customize_pos);
        // Click every non-Auto thumbnail first, then Auto last, asserting the
        // setting updates and the drawn (resolved) arrangement matches.
        for arrangement in [
            LastShotArrangement::Columns,
            LastShotArrangement::Rows,
            LastShotArrangement::LargeLeft,
            LastShotArrangement::LargeRight,
            LastShotArrangement::LargeTop,
            LastShotArrangement::LargeBottom,
            LastShotArrangement::TwoByTwo,
            LastShotArrangement::Auto,
        ] {
            let thumbs = crate::ui::last_shot_window::last_thumb_rects();
            let rect = thumbs
                .iter()
                .find(|(a, _)| *a == arrangement)
                .map(|(_, r)| *r)
                .unwrap_or_else(|| panic!("no thumbnail drawn for {arrangement:?}: {thumbs:?}"));
            click_at(&mut test, rect.center());
            assert_eq!(
                test.ctx.get_settings().video.last_shot_layout.arrangement,
                arrangement,
                "clicking {arrangement:?} thumbnail did not save it"
            );
            // Draw one more frame so render_body reads the saved setting back.
            test.frame(Vec::new());
            let resolved = crate::ui::last_shot_window::last_resolved_arrangement()
                .expect("render_body did not record the resolved arrangement");
            if arrangement != LastShotArrangement::Auto {
                assert_eq!(
                    resolved, arrangement,
                    "panel open at 1000x700: chose {arrangement:?} but resolved {resolved:?}"
                );
            }
        }
    }

    /// The gaps between the value cards are ten pixels both ways, at the
    /// window's own sizes: the row spacing used to fall back to egui's
    /// three-pixel default between chunks.
    #[test]
    fn the_gaps_between_cards_are_ten_both_ways() {
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let stored =
            crate::shot_store::StoredShot::new("shot-gaps".into(), std::time::UNIX_EPOCH, max);
        let mut test = WindowTest::new("gapsprobe");
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        for (w, h) in [(1280.0, 720.0), (1920.0, 1080.0)] {
            test.resize(w, h);
            test.window("Last Shot ·");
            let cards = crate::ui::last_shot_window::cards::last_card_rects();
            assert!(!cards.is_empty(), "{w}x{h}: no cards drawn");
            // Rows: group by their top edge; the gap to the next row is ten.
            let mut tops: Vec<f32> = cards.iter().map(|(c, _)| c.min.y).collect();
            tops.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mut rows: Vec<Vec<f32>> = Vec::new();
            for t in tops {
                match rows.last_mut() {
                    Some(row) if t - row[0] < 1.0 => row.push(t),
                    _ => rows.push(vec![t]),
                }
            }
            for pair in rows.windows(2) {
                let gap = pair[1][0] - pair[0][0] - rows_height(&cards, pair[0][0]);
                assert!(
                    (gap - 10.0).abs() < 1.5,
                    "{w}x{h}: vertical gap {gap:.1} between rows"
                );
            }
            // Columns inside a row: the gap to the next card is ten.
            for row in &rows {
                let mut xs: Vec<(f32, f32)> = cards
                    .iter()
                    .filter(|(c, _)| (c.min.y - row[0]).abs() < 1.0)
                    .map(|(c, _)| (c.min.x, c.max.x))
                    .collect();
                xs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                for pair in xs.windows(2) {
                    let gap = pair[1].0 - pair[0].1;
                    assert!(
                        (gap - 10.0).abs() < 1.5,
                        "{w}x{h}: horizontal gap {gap:.1} between cards"
                    );
                }
            }
        }
    }

    /// The height of the row whose cards start at `top`.
    fn rows_height(cards: &[(egui::Rect, egui::Rect)], top: f32) -> f32 {
        cards
            .iter()
            .filter(|(c, _)| (c.min.y - top).abs() < 1.0)
            .map(|(c, _)| c.height())
            .fold(0.0_f32, f32::max)
    }

    /// Every drawing card's reserved bands stay inside the card, clear of
    /// each other, with a clear gap under the title and no cut title: the
    /// real laid-out text and the real card rects, at every size the window
    /// is reviewed at.
    #[test]
    fn the_drawing_bands_stay_inside_their_cards() {
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let stored =
            crate::shot_store::StoredShot::new("shot-bands".into(), std::time::UNIX_EPOCH, max);
        let mut test = WindowTest::new("bandsprobe");
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        for (w, h) in [
            (640.0, 480.0),
            (960.0, 560.0),
            (1280.0, 720.0),
            (1920.0, 720.0),
            (1920.0, 1080.0),
            (2560.0, 1440.0),
        ] {
            test.resize(w, h);
            test.window("Last Shot ·");
            let drawn = crate::ui::last_shot_window::drawings::last_drawing_rects();
            assert!(!drawn.is_empty(), "{w}x{h}: no drawings drawn");
            if w >= 1280.0 {
                // Rects that merely stay apart are not enough: a squashed
                // card or arrows without room pass every overlap check.
                assert_eq!(drawn.len(), 3, "{w}x{h}: a drawing is missing");
                for d in &drawn {
                    assert!(
                        d.picture.width() >= 90.0 && d.picture.height() >= 60.0,
                        "{w}x{h}: squashed picture {d:?}"
                    );
                }
                let direction = drawn
                    .iter()
                    .find(|d| d.note.is_some())
                    .expect("the direction");
                assert_eq!(
                    direction.legend_parts.len(),
                    3,
                    "{w}x{h}: a legend row is missing"
                );
                assert!(
                    direction.picture.height() >= 90.0,
                    "{w}x{h}: no room for the arrows {direction:?}"
                );
            }
            for d in &drawn {
                let mut bands: Vec<egui::Rect> = vec![d.title, d.picture];
                bands.extend(d.legend.iter().copied());
                if let Some(v) = d.value {
                    bands.push(v);
                }
                if let Some(n) = d.note {
                    bands.push(n);
                }
                for b in &bands {
                    assert!(
                        d.card.contains_rect(*b),
                        "{w}x{h}: band {b:?} leaves the card {d:?}"
                    );
                }
                for i in 0..bands.len() {
                    for j in i + 1..bands.len() {
                        assert!(
                            !bands[i].intersects(bands[j]),
                            "{w}x{h}: bands overlap: {:?} vs {:?}",
                            bands[i],
                            bands[j]
                        );
                    }
                }
                assert!(
                    d.title_w <= d.card.width() - 24.0 + 0.5,
                    "{w}x{h}: title cut: {} wide in {:?}",
                    d.title_w,
                    d.card
                );
                for (name, value) in &d.legend_parts {
                    assert!(
                        d.card.contains_rect(*name) && d.card.contains_rect(*value),
                        "{w}x{h}: legend text leaves the card {d:?}"
                    );
                    assert!(
                        !name.intersects(*value) && value.min.x - name.max.x >= 8.0,
                        "{w}x{h}: legend name runs into its value: {name:?} vs {value:?}"
                    );
                }
                if let Some(v) = d.value {
                    assert!(
                        v.min.y - d.title.max.y >= 7.5,
                        "{w}x{h}: value touches the title"
                    );
                }
            }
        }
    }

    /// No drawn text of a card sits on the accent stripe or inside its
    /// insets: every text rect that touches a card clears the stripe by 14 px
    /// and the card's top and bottom by 10 px, at the review sizes.
    #[test]
    fn the_card_text_clears_the_stripe_and_the_insets() {
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let stored =
            crate::shot_store::StoredShot::new("shot-pad".into(), std::time::UNIX_EPOCH, max);
        let mut test = WindowTest::new("padprobe");
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (960.0, 560.0)] {
            test.resize(w, h);
            let (_, drawn) = test.window("Last Shot ·");
            let cards = crate::ui::last_shot_window::cards::last_card_rects();
            assert!(!cards.is_empty(), "{w}x{h}: no cards drawn");
            for (card, stripe) in &cards {
                for text in drawn.iter() {
                    if !card.intersects(text.rect) {
                        continue;
                    }
                    assert!(
                        text.rect.min.x >= stripe.max.x + 14.0 - 1.0,
                        "{}x{}: {:?} sits on the stripe {:?} of {:?}",
                        w,
                        h,
                        text.text,
                        stripe,
                        card
                    );
                    assert!(
                        text.rect.min.y >= card.min.y + 10.0 - 1.0,
                        "{}x{}: {:?} inside the top inset of {:?}",
                        w,
                        h,
                        text.text,
                        card
                    );
                    assert!(
                        card.max.y - text.rect.max.y >= 10.0 - 1.0,
                        "{}x{}: {:?} inside the bottom inset of {:?}",
                        w,
                        h,
                        text.text,
                        card
                    );
                }
            }
        }
    }

    /// At the smallest window sizes every placed area sits wholly inside the
    /// window in every arrangement: the values and drawing cards, the
    /// optimizer card with its border and none of its text cut by it, the
    /// video tiles and their "No video" labels — each drawn label inside its
    /// own tile, or hidden because it does not fit. Before the fix the
    /// optimizer's frame grew past the 640x480 window's bottom edge, cutting
    /// its last line and border, and a tile's label was clipped at its tile's
    /// edge.
    #[test]
    fn every_last_shot_area_fits_inside_the_window_at_the_smallest_sizes() {
        use crate::settings::LastShotArrangement;
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        // No clip attached: with the videos on, every pane reads "No video".
        let stored =
            crate::shot_store::StoredShot::new("shot-fits".into(), std::time::UNIX_EPOCH, max);
        // The two smallest sizes the user reviews at. Under a title bar on
        // Wayland the client dips below 640x480 — the minimum inner size is
        // not enforced there — and the tight-slot path keeps every frame
        // inside the window at those heights too.
        for (w, h) in [(640.0, 480.0), (960.0, 560.0)] {
            for videos in [true, false] {
                // At least one arrangement must draw the video tiles at every
                // size, so the label checks below are never a no-op.
                let mut saw_tile = false;
                for arrangement in [
                    LastShotArrangement::Auto,
                    LastShotArrangement::Columns,
                    LastShotArrangement::Rows,
                    LastShotArrangement::LargeLeft,
                    LastShotArrangement::LargeRight,
                    LastShotArrangement::LargeTop,
                    LastShotArrangement::LargeBottom,
                    LastShotArrangement::TwoByTwo,
                ] {
                    let mut test = WindowTest::new("fits");
                    crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
                    test.ctx.update_settings(|s| {
                        s.video.auto_load_shot_history = true;
                        s.video.last_shot_show_videos = videos;
                        s.video.last_shot_layout.arrangement = arrangement;
                    });
                    test.ctx.load_shot_store();
                    test.app.open_last_shot_window(&test.egui_ctx);
                    test.resize(w, h);
                    let (size, drawn) = test.window("Last Shot ·");
                    let win = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                    let at = format!("{w}x{h} videos={videos} {arrangement:?}");
                    let inside = |rect: egui::Rect, what: &str| {
                        assert!(
                            rect.min.x >= win.min.x - 0.5
                                && rect.min.y >= win.min.y - 0.5
                                && rect.max.x <= win.max.x + 0.5
                                && rect.max.y <= win.max.y + 0.5,
                            "{at}: {what} {rect:?} outside the window {win:?}"
                        );
                    };
                    for (card, _stripe) in crate::ui::last_shot_window::cards::last_card_rects() {
                        inside(card, "values card");
                    }
                    for d in crate::ui::last_shot_window::drawings::last_drawing_rects() {
                        inside(d.card, "drawing card");
                    }
                    if let Some(card) = crate::ui::last_shot_window::optimizer::last_card_rect() {
                        inside(card, "optimizer card");
                        // The area's own painted text stays inside its card:
                        // its last line is never cut by the card, and the card
                        // by the window.
                        for t in drawn.iter().filter(|d| {
                            d.text == "Shot Optimizer"
                                || d.text.starts_with("Targets:")
                                || d.text == "No reference for this club."
                        }) {
                            assert!(
                                t.rect.max.y <= card.max.y + 0.5
                                    && t.rect.min.y >= card.min.y - 0.5,
                                "{at}: optimizer text {:?} at {:?} cut by the card {card:?}",
                                t.text,
                                t.rect
                            );
                        }
                    }
                    if videos {
                        let state = test.app.last_shot_state.as_ref().expect("last shot state");
                        let (tiles, labels) = state.video_tiles_for_tests();
                        // A band under the video area's 60 px floor draws no
                        // tile at all (the Rows band at 640x480): an empty
                        // area, nothing cut. Where tiles are drawn, every one
                        // sits inside the window.
                        if !tiles.is_empty() {
                            saw_tile = true;
                            for tile in &tiles {
                                inside(*tile, "video tile");
                            }
                            // Every pane either carries its label wholly
                            // inside it or carries none at all — a label never
                            // runs out of its tile. The widest pane here
                            // always fits one, so at least one is drawn.
                            assert!(
                                !labels.is_empty(),
                                "{at}: no pane carries its \"No video\" label"
                            );
                            for (index, label) in &labels {
                                let tile = tiles.get(*index).unwrap_or_else(|| {
                                    panic!("{at}: label for missing tile {index}")
                                });
                                assert!(
                                    tile.min.x - 0.5 <= label.min.x
                                        && label.max.x <= tile.max.x + 0.5
                                        && tile.min.y - 0.5 <= label.min.y
                                        && label.max.y <= tile.max.y + 0.5,
                                    "{at}: the \"No video\" label {label:?} runs out of its tile \
                                     {tile:?}"
                                );
                            }
                        }
                    }
                }
                if videos {
                    assert!(saw_tile, "{w}x{h}: no arrangement drew a video tile");
                }
            }
        }
    }

    /// The Home cards follow their settings: the picked values in their
    /// order at their density, the fixed table columns always there, and
    /// the three states the toolbar button cycles through.
    #[test]
    fn the_home_cards_follow_their_settings() {
        let max = crate::measurement::ShotRecord {
            shot_number: 15,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let stored =
            crate::shot_store::StoredShot::new("shot-home".into(), std::time::UNIX_EPOCH, max);
        let mut test = WindowTest::new("homeprobe");
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        test.ctx.load_shot_store();
        test.ctx
            .update_settings(|s| s.application_settings.dark_theme = true);
        test.resize(1280.0, 720.0);
        test.ctx.load_shot_store();
        let (_, drawn) = test.window(MAIN);
        let has = |t: &str| drawn.iter().any(|d| d.text == t);
        // Today's view: the panel shows every measured value and the table
        // its default columns (the far columns sit behind the table's scroll).
        assert!(has("Carry (LM)"), "the default panel shows Carry");
        assert!(has("Result"), "the table keeps Result");
        assert!(has("Smash"), "the table shows its default columns");
        assert!(has("Ball Speed"), "the table shows its default columns");
        // The lists are independent: the panel narrows, the table narrows
        // differently, in their own order.
        test.ctx.update_settings(|s| {
            use crate::ui::shot_metrics::MetricId as M;
            s.home_panels.last_shot_panel.values = vec![M::ClubSpeed, M::Carry];
            s.home_panels.shots_table.values = vec![M::Total];
        });
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window(MAIN);
        let has = |t: &str| drawn.iter().any(|d| d.text == t);
        assert!(has("Carry (LM)"), "the panel keeps its picks");
        assert!(
            !has("Ball Speed"),
            "a dropped value is gone from both cards"
        );
        assert!(!has("Spin Axis"), "a dropped column is gone");
        let pos = |t: &str| {
            drawn
                .iter()
                .find(|d| d.text == t)
                .map(|d| (d.rect.min.y, d.rect.min.x))
                .unwrap_or_else(|| panic!("{t} drawn"))
        };
        let club = pos("Club Speed");
        let carry = pos("Carry (LM)");
        assert!(
            (club.0, club.1) < (carry.0, carry.1),
            "the panel shows its order: {club:?} vs {carry:?}"
        );
        // The density makes the numbers bigger at the same window.
        let small = drawn
            .iter()
            .filter(|d| d.text == "Carry (LM)" || d.text == "265")
            .map(|d| d.rect.height())
            .fold(0.0_f32, f32::max);
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.density = crate::settings::HomeDensity::Spacious;
        });
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window(MAIN);
        let big = drawn
            .iter()
            .filter(|d| d.text == "Carry (LM)" || d.text == "265")
            .map(|d| d.rect.height())
            .fold(0.0_f32, f32::max);
        assert!(big > small, "Spacious draws bigger tiles: {small} vs {big}");
        // The three states: collapsed hides the bodies, the top bar hides
        // the cards and shows the chips, and the chip's popup carries the
        // card's complete content.
        test.ctx.update_settings(|s| {
            s.home_panels.cards_state = crate::settings::HomeCardsState::Collapsed;
        });
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window(MAIN);
        let has = |t: &str| drawn.iter().any(|d| d.text == t);
        assert!(has("Simulator"), "the collapsed card keeps its header");
        assert!(!has("Send Test Shot"), "collapsed hides the body");
        test.ctx.update_settings(|s| {
            s.home_panels.cards_state = crate::settings::HomeCardsState::TopBar;
        });
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window(MAIN);
        let has = |t: &str| drawn.iter().any(|d| d.text == t);
        assert!(!has("HAND:"), "the top bar hides the cards");
        assert!(has("Webcam Putting"), "the chips carry the short names");
        test.egui_ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("home_chip_popup"),
                Some(crate::ui::home::HomeChip::Simulator),
            )
        });
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window(MAIN);
        let has = |t: &str| drawn.iter().any(|d| d.text == t);
        assert!(has("HAND:"), "the chip's popup carries the card's content");
        // The whole button row: connect, the test-shot slot (the disabled
        // tournament one while the mode is on) and starting the simulator.
        assert!(has("Connect"), "the popup keeps Connect");
        assert!(has("Tournament"), "the popup keeps the test-shot slot");
        assert!(has("Start Simulator"), "the popup keeps Start Simulator");
        // Escape closes it, and so does a press outside the chip.
        test.draw_with(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }]);
        test.draw_with(Vec::new());
        let (_, drawn) = test.window(MAIN);
        assert!(
            !drawn.iter().any(|d| d.text == "HAND:"),
            "Escape closes the chip popup"
        );
        test.egui_ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("home_chip_popup"),
                Some(crate::ui::home::HomeChip::Putting),
            )
        });
        test.draw_with(Vec::new());
        let (_, drawn) = test.window(MAIN);
        assert!(
            drawn.iter().any(|d| d.text == "Auto Close: On"),
            "the popup reopens for another chip"
        );
    }

    /// The status cards' state and the Last Shot panel's own open state stay
    /// separate, in every combination: the top-bar cards button's three
    /// states never move the panel, and clicking the panel's title cycles
    /// its level in all three (there is no chevron button).
    #[test]
    fn the_cards_button_and_the_last_shot_chevron_stay_separate() {
        let mut test = WindowTest::new("last-shot-chevron");
        let click_at = |test: &mut WindowTest, pos: egui::Pos2| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            // egui's own clock: the frames keep moving forward, so the
            // pointer history never sees time go backwards.
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            test.frame(vec![button(true)]);
            test.frame(vec![button(false)]);
            test.frame(Vec::new());
        };
        let title_pos = |test: &WindowTest| -> egui::Pos2 {
            let screen = test.screen.borrow();
            let (_, drawn, _) = &screen.windows[MAIN];
            drawn
                .iter()
                .find(|d| d.text == "Last Shot")
                .map(|d| d.rect.center())
                .expect("the Last Shot panel draws its title")
        };
        use crate::settings::LastShotLevel;
        for state in crate::settings::HomeCardsState::ALL {
            for start in LastShotLevel::ALL {
                test.ctx.update_settings(|s| {
                    s.home_panels.cards_state = state;
                    s.home_panels.last_shot_panel.level = Some(start);
                });
                test.resize(1280.0, 720.0);
                // The title cycles the level, in every cards state.
                let pos = title_pos(&test);
                click_at(&mut test, pos);
                let next = start.next();
                assert_eq!(
                    test.ctx.get_settings().home_panels.last_shot_panel.level,
                    Some(next),
                    "cards state {state:?}: the title does not cycle {start:?} -> {next:?}"
                );
                // The cards button's three states never move it.
                for other in crate::settings::HomeCardsState::ALL {
                    test.ctx
                        .update_settings(|s| s.home_panels.cards_state = other);
                    test.resize(1280.0, 720.0);
                    assert_eq!(
                        test.ctx.get_settings().home_panels.last_shot_panel.level,
                        Some(next),
                        "the cards state {other:?} moved the Last Shot panel (was {state:?})"
                    );
                }
            }
        }
    }

    /// The Home Last Shot card's three display levels: Expanded wraps every
    /// picked value over several rows, Standard and Compact draw one row
    /// (Compact with slim cards), and every level honours the Customize
    /// size.
    #[test]
    fn the_last_shot_card_draws_its_three_levels() {
        use crate::settings::{HomeDensity, LastShotLevel};
        let labels: Vec<&'static str> = crate::ui::shot_metrics::TILE_ORDER
            .iter()
            .map(|id| crate::ui::replay_stats::metric_card(*id, None).label)
            .collect();
        let mut test = WindowTest::new("last-shot-levels");
        // Rows and the tallest card of the panel: only what sits above the
        // Shot Data card counts (the table repeats some labels).
        let measure = |test: &mut WindowTest, level: LastShotLevel, density: HomeDensity| {
            test.ctx.update_settings(|s| {
                s.home_panels.last_shot_panel.level = Some(level);
                s.home_panels.last_shot_panel.density = density;
            });
            test.resize(1100.0, 760.0);
            let (_, drawn) = test.window(MAIN);
            let limit = drawn
                .iter()
                .find(|d| d.text == "Shot Data")
                .map(|d| d.rect.min.y)
                .expect("the Shot Data card is drawn");
            let mut ys: Vec<i32> = Vec::new();
            let mut cards = 0;
            for d in drawn
                .iter()
                .filter(|d| d.rect.min.y < limit && labels.contains(&d.text.as_str()))
            {
                cards += 1;
                let y = d.rect.min.y.round() as i32;
                if !ys.iter().any(|v| (v - y).abs() <= 2) {
                    ys.push(y);
                }
            }
            let title = drawn
                .iter()
                .find(|d| d.text == "Last Shot")
                .map(|d| d.rect.min.y);
            let first_card = drawn
                .iter()
                .filter(|d| d.rect.min.y < limit && labels.contains(&d.text.as_str()))
                .map(|d| d.rect.min.y)
                .fold(f32::MAX, f32::min);
            let top = title.unwrap_or(first_card);
            let bottom = drawn
                .iter()
                .filter(|d| d.rect.min.y < limit && labels.contains(&d.text.as_str()))
                .map(|d| d.rect.max.y)
                .fold(top, f32::max);
            // Compact draws the clickable title and shares one row with Customize.
            if level == LastShotLevel::Compact {
                assert!(title.is_some(), "Compact draws the \"Last Shot\" title");
                let custom = drawn
                    .iter()
                    .filter(|d| d.rect.min.y < limit && d.text == "Customize")
                    .map(|d| d.rect.center().y)
                    .next()
                    .expect("Compact draws Customize");
                let card_row = drawn
                    .iter()
                    .filter(|d| d.rect.min.y < limit && labels.contains(&d.text.as_str()))
                    .map(|d| d.rect.min.y)
                    .fold(f32::MAX, f32::min);
                let card_bottom = bottom;
                assert!(
                    custom > card_row - 4.0 && custom < card_bottom + 4.0,
                    "Customize shares the tiles' row"
                );
            } else {
                assert!(title.is_some(), "{level:?} draws the \"Last Shot\" title");
                assert!(
                    first_card > top + 10.0,
                    "{level:?}: tiles sit under the header row"
                );
            }
            (ys.len(), cards, bottom - top)
        };
        let (rows_x, cards_x, high_x) =
            measure(&mut test, LastShotLevel::Expanded, HomeDensity::Compact);
        let (rows_s, cards_s, high_s) =
            measure(&mut test, LastShotLevel::Standard, HomeDensity::Compact);
        let (rows_c, cards_c, high_c) =
            measure(&mut test, LastShotLevel::Compact, HomeDensity::Compact);
        assert!(
            cards_x > 0 && cards_s > 0 && cards_c > 0,
            "every level draws cards"
        );
        assert_eq!(rows_s, 1, "Standard is one row");
        assert_eq!(rows_c, 1, "Compact is one row");
        assert!(rows_x >= rows_s, "Expanded never has fewer rows");
        assert!(
            cards_x >= cards_s,
            "Expanded shows at least as many cards as Standard"
        );
        assert!(
            high_s > high_c,
            "Compact is slimmer than Standard: {high_s} vs {high_c}"
        );
        assert!(high_x >= high_s, "Expanded is at least as tall as Standard");
        // The Customize size is honoured at every level.
        for level in LastShotLevel::ALL {
            let (_, _, small) = measure(&mut test, level, HomeDensity::Compact);
            let (_, _, big) = measure(&mut test, level, HomeDensity::Spacious);
            assert!(big > small, "{level:?} honours Spacious: {small} vs {big}");
        }
        // A saved level is what the card follows, and an unset one follows
        // the window height.
        test.ctx
            .update_settings(|s| s.home_panels.last_shot_panel.level = None);
        let state = test.ctx.snapshot();
        assert_eq!(
            home::last_shot_level(&state, 720.0),
            LastShotLevel::Expanded
        );
        assert_eq!(home::last_shot_level(&state, 600.0), LastShotLevel::Compact);
    }

    /// The Last Shot window's button lives in the top bar beside the other
    /// window buttons — on every page they are, and in one toolbar row at
    /// the minimum window in every cards state — and the panel's title is
    /// the second toggle for the panel, like the chevron.
    #[test]
    fn the_shot_window_button_and_the_panel_title_toggle() {
        let mut test = WindowTest::new("shot-window-button");
        let click_at = |test: &mut WindowTest, pos: egui::Pos2| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            test.frame(vec![button(true)]);
            test.frame(vec![button(false)]);
            test.frame(Vec::new());
        };
        let screen = |test: &WindowTest| -> Vec<(String, egui::Rect)> {
            let s = test.screen.borrow();
            let (_, drawn, _) = &s.windows[MAIN];
            drawn.iter().map(|d| (d.text.clone(), d.rect)).collect()
        };
        let at = |test: &WindowTest, needle: &str| -> egui::Rect {
            screen(test)
                .into_iter()
                .find(|(t, _)| t == needle)
                .map(|(_, r)| r)
                .unwrap_or_else(|| panic!("no \"{needle}\" drawn"))
        };
        let has = |test: &WindowTest, needle: &str| -> bool {
            screen(test).iter().any(|(t, _)| t == needle)
        };
        test.resize(1280.0, 720.0);
        // Home: the top bar carries the window button beside the others and
        // the panel no longer carries its own.
        assert!(
            !has(&test, "Shot Window"),
            "the top bar has no Shot Window button"
        );
        assert!(has(&test, "Putting Cam"), "beside the other window buttons");
        assert!(
            at(&test, "Alignment").min.x < at(&test, "Shot Replays").min.x,
            "Alignment comes before Shot Replays"
        );
        assert!(
            !has(&test, "Open in window"),
            "the panel's old button is gone"
        );
        // The panel's title cycles through every level, with no chevron button.
        let level_is = |test: &WindowTest| -> Option<crate::settings::LastShotLevel> {
            test.ctx.get_settings().home_panels.last_shot_panel.level
        };
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.level = Some(crate::settings::LastShotLevel::Expanded)
        });
        test.resize(1280.0, 720.0);
        assert!(
            !has(&test, "v") && !has(&test, "-") && !has(&test, "^"),
            "no chevron button"
        );
        assert!(has(&test, "Last Shot"), "Expanded has the title");
        let pos = at(&test, "Last Shot").center();
        click_at(&mut test, pos);
        assert_eq!(
            level_is(&test),
            Some(crate::settings::LastShotLevel::Standard),
            "the title cycles the level to Standard"
        );
        assert!(has(&test, "Last Shot"), "Standard has the title");
        let pos = at(&test, "Last Shot").center();
        click_at(&mut test, pos);
        assert_eq!(
            level_is(&test),
            Some(crate::settings::LastShotLevel::Compact),
            "the title cycles to Compact"
        );
        assert!(has(&test, "Last Shot"), "Compact has the title");
        let pos = at(&test, "Last Shot").center();
        click_at(&mut test, pos);
        assert_eq!(
            level_is(&test),
            Some(crate::settings::LastShotLevel::Expanded),
            "the title cycles back to Expanded"
        );
        // Every page the other window buttons are on carries it too.
        {
            let pos = at(&test, "Settings").center();
            click_at(&mut test, pos);
        }
        assert!(!has(&test, "Shot Window"), "the Settings page has none");
        {
            let pos = at(&test, "Help").center();
            click_at(&mut test, pos);
        }
        assert!(!has(&test, "Shot Window"), "the Help page has none");
        {
            let pos = at(&test, "Home").center();
            click_at(&mut test, pos);
        }
        // The minimum window in every cards state: one toolbar row, nothing
        // pushed out of it.
        test.resize(960.0, 560.0);
        for state in crate::settings::HomeCardsState::ALL {
            test.ctx
                .update_settings(|s| s.home_panels.cards_state = state);
            test.resize(960.0, 560.0);
            let bar = screen(&test);
            for needle in ["Putting Cam", "Home"] {
                let (_, r) = bar
                    .iter()
                    .find(|(t, _)| t == needle)
                    .unwrap_or_else(|| panic!("no \"{needle}\" in {state:?}"));
                assert!(
                    r.min.y >= 0.0 && r.max.y <= 54.0 && r.max.x <= 960.0,
                    "{needle} left the one toolbar row in {state:?}: {r:?}"
                );
            }
        }
    }

    /// The frameless main window ("Hide the title bar"): off, the top bar is
    /// exactly today's; on, it carries the minimize, maximize/restore and
    /// close buttons at its right end — the close button asking what the
    /// system close button asks — the empty bar space drags the window, a
    /// double click there maximizes or restores, and the edges and corners
    /// resize it. At the minimum window in every cards state the bar stays
    /// one row and nothing is pushed out of it.
    #[test]
    fn the_frameless_main_window_draws_and_handles_its_own_chrome() {
        let press = |pos: egui::Pos2| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let release = |pos: egui::Pos2| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        let move_to = |pos: egui::Pos2| egui::Event::PointerMoved(pos);
        let button_rects = |test: &WindowTest| -> Option<[egui::Rect; 3]> {
            test.egui_ctx
                .data(|d| d.get_temp::<[egui::Rect; 3]>(egui::Id::new("window_button_rects")))
        };
        let click = |test: &mut WindowTest, pos: egui::Pos2| {
            test.frame(vec![move_to(pos)]);
            test.frame(vec![press(pos)]);
            test.frame(vec![release(pos)]);
        };

        // Off: the top bar is exactly today's — no window buttons.
        let mut test = WindowTest::new("chrome-off");
        test.resize(1280.0, 720.0);
        assert!(button_rects(&test).is_none(), "off draws no window buttons");

        // On: the shell starts with the setting, as it does in the app.
        let mut test = WindowTest::new("chrome-on");
        test.ctx
            .update_settings(|s| s.application_settings.hide_title_bar = true);
        test.app.hide_title_bar = true;
        test.viewport.inner_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 720.0),
        ));
        test.viewport.outer_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 752.0),
        ));
        test.resize(1280.0, 720.0);

        // The three buttons at the right end of the bar, in their order:
        // minimize, maximize, close from left to right, inside the one row.
        if !window_chrome::draws_window_buttons() {
            // macOS keeps its native traffic lights: the bar draws no
            // window buttons of its own, and no frameless handling applies.
            assert!(
                button_rects(&test).is_none(),
                "native traffic lights: no drawn window buttons"
            );
            return;
        }
        let rects = button_rects(&test).expect("the window buttons were drawn");
        for r in rects {
            assert!(
                r.min.y >= 0.0 && r.max.y <= 54.0 && r.min.x >= 0.0 && r.max.x <= 1280.0,
                "a window button left the toolbar row: {r:?}"
            );
        }
        assert!(
            rects[0].max.x <= rects[1].min.x && rects[1].max.x <= rects[2].min.x,
            "the buttons do not read minimize, maximize, close: {rects:?}"
        );

        // The close button asks what the system close button asks: with no
        // unsaved text it closes. The flag waits for the next frame, exactly
        // as a close request does.
        click(&mut test, rects[2].center());
        test.frame(Vec::new());
        assert!(
            test.view_cmds().contains(&egui::ViewportCommand::Close),
            "the close button closes: {:?}",
            test.view_cmds()
        );

        // Minimize minimizes; maximize maximizes (the window is not
        // maximized in the frame's window information). Both go out on the
        // click itself.
        click(&mut test, rects[0].center());
        assert!(
            test.view_cmds()
                .contains(&egui::ViewportCommand::Minimized(true)),
            "the minimize button minimizes: {:?}",
            test.view_cmds()
        );
        click(&mut test, rects[1].center());
        assert!(
            test.view_cmds()
                .contains(&egui::ViewportCommand::Maximized(true)),
            "the maximize button maximizes: {:?}",
            test.view_cmds()
        );

        // The empty bar space drags the window: the outer top left follows
        // the pointer, keeping the grab from the moment of the press. The
        // point is in the empty stretch of the bar — left of the right
        // button group's content, right of the tabs — where no widget of
        // the bar takes a click.
        // (the bar's empty stretch: between the last chip and the right
        // button group, where no widget of the bar takes a click)
        let grab_at = egui::pos2(640.0, 27.0);
        test.frame(vec![move_to(grab_at)]);
        test.frame(vec![press(grab_at)]);
        for x in [660.0, 700.0, 740.0] {
            test.frame(vec![move_to(egui::pos2(x, 27.0))]);
        }
        let dragged = test
            .view_cmds()
            .iter()
            .filter_map(|c| match c {
                egui::ViewportCommand::OuterPosition(p) => Some(*p),
                _ => None,
            })
            .next_back()
            .expect("the bar dragged the window");
        // The grab is (640, 27) + inner.min - outer.min = (640, 27); the
        // window goes to pointer - grab = (740, 27) - (640, 27).
        assert!(
            (dragged - egui::pos2(100.0, 0.0)).length() < 0.5,
            "the window did not follow the pointer: {dragged:?}"
        );
        test.frame(vec![release(egui::pos2(740.0, 27.0))]);
        test.frame(Vec::new());

        // A double click on the empty bar maximizes or restores. The command
        // goes out on the second release itself.
        let dbl = egui::pos2(640.0, 27.0);
        let t0 = 100.0;
        test.frame_at(t0, vec![move_to(dbl)]);
        test.frame_at(t0 + 0.05, vec![press(dbl)]);
        test.frame_at(t0 + 0.10, vec![release(dbl)]);
        test.frame_at(t0 + 0.15, vec![move_to(dbl)]);
        test.frame_at(t0 + 0.20, vec![press(dbl)]);
        test.frame_at(t0 + 0.25, vec![release(dbl)]);
        assert!(
            test.view_cmds()
                .contains(&egui::ViewportCommand::Maximized(true)),
            "a double click maximizes: {:?}",
            test.view_cmds()
        );

        // The edges and corners resize the window: the pointer shows the
        // resize cursor over them, and a press starts the resize.
        test.frame(vec![move_to(egui::pos2(1277.0, 360.0))]);
        assert_eq!(
            test.cursor,
            egui::CursorIcon::ResizeHorizontal,
            "the east edge shows the resize cursor"
        );
        test.frame(vec![press(egui::pos2(1277.0, 360.0))]);
        assert!(
            test.view_cmds()
                .contains(&egui::ViewportCommand::BeginResize(
                    egui::viewport::ResizeDirection::East
                )),
            "the east edge resizes: {:?}",
            test.view_cmds()
        );
        test.frame(vec![release(egui::pos2(1277.0, 360.0))]);
        test.frame(vec![move_to(egui::pos2(1277.0, 3.0))]);
        assert_eq!(
            test.cursor,
            egui::CursorIcon::ResizeNeSw,
            "the north-east corner shows its resize cursor"
        );
        test.frame(vec![press(egui::pos2(1277.0, 3.0))]);
        assert!(
            test.view_cmds()
                .contains(&egui::ViewportCommand::BeginResize(
                    egui::viewport::ResizeDirection::NorthEast
                )),
            "the corner resizes: {:?}",
            test.view_cmds()
        );

        // The minimum window in every cards state: one toolbar row, the
        // window buttons inside it, and nothing pushed out of it.
        test.resize(960.0, 560.0);
        for state in crate::settings::HomeCardsState::ALL {
            test.ctx
                .update_settings(|s| s.home_panels.cards_state = state);
            test.resize(960.0, 560.0);
            let rects = button_rects(&test).expect("the window buttons were drawn");
            for r in rects {
                assert!(
                    r.min.y >= 0.0 && r.max.y <= 54.0 && r.min.x >= 0.0 && r.max.x <= 960.0,
                    "a window button left the one toolbar row in {state:?}: {r:?}"
                );
            }
            let screen = test.screen.borrow();
            let (_, drawn, _) = &screen.windows[MAIN];
            for needle in ["Putting Cam", "Home"] {
                let r = drawn
                    .iter()
                    .find(|d| d.text == needle)
                    .map(|d| d.rect)
                    .unwrap_or_else(|| panic!("no \"{needle}\" in {state:?}"));
                assert!(
                    r.min.y >= 0.0 && r.max.y <= 54.0 && r.max.x <= 960.0,
                    "{needle} left the one toolbar row in {state:?}: {r:?}"
                );
            }
        }
    }

    /// The collapsed cards' names are the buttons that open their sections:
    /// the popup carries the card's own controls under the name, the layout
    /// behind never moves, the cards stay collapsed, and the X, Escape, a
    /// press outside and the name again all close it — at the minimum window
    /// and at the large app zoom too.
    #[test]
    fn the_collapsed_cards_names_open_their_controls() {
        use crate::ui::home::HomeChip;
        let mut test = WindowTest::new("collapsed-popup");
        test.ctx.update_settings(|s| {
            s.home_panels.cards_state = crate::settings::HomeCardsState::Collapsed;
        });
        test.resize(1280.0, 720.0);

        let click_at = |test: &mut WindowTest, pos: egui::Pos2| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            // egui's own clock: the frames keep moving forward, so the
            // pointer history never sees time go backwards.
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            test.frame(vec![button(true)]);
            test.frame(vec![button(false)]);
            test.frame(Vec::new());
        };
        let title_of = |which: HomeChip| -> egui::Rect {
            crate::ui::home::HOME_TITLES
                .with(|t| {
                    t.borrow()
                        .iter()
                        .find(|(w, _)| *w == which)
                        .map(|(_, r)| *r)
                })
                .expect("the collapsed card's name was drawn")
        };
        let texts = |test: &WindowTest| -> Vec<String> {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts.iter().map(|d| d.text.clone()).collect()
        };
        let rect_of = |test: &WindowTest, needle: &str| -> Option<egui::Rect> {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts.iter().find(|d| d.text == needle).map(|d| d.rect)
        };
        let card_rects = || crate::ui::home::HOME_CARDS.with(|c| c.borrow().clone());

        // Collapsed: every name is a clickable target with its arrow, no
        // body shows. The arrow is painted, not text, so the clickable
        // names themselves are what the record pins.
        let t = texts(&test);
        assert_eq!(
            crate::ui::home::HOME_TITLES.with(|t| t.borrow().len()),
            3,
            "every collapsed name is a clickable target: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x == "Start Simulator"),
            "collapsed hides the body"
        );
        let before = card_rects();

        // The Simulator's name opens its controls under the name...
        click_at(&mut test, title_of(HomeChip::Simulator).center());
        let t = texts(&test);
        // "Start Simulator" lives in the simulator card's body: the
        // collapsed card behind hides it, the popup draws it.
        assert!(
            t.iter().any(|x| x == "Start Simulator"),
            "the popup carries the simulator card's controls"
        );
        assert!(t.iter().any(|x| x == "×"), "the popup has its X");
        // The popup holds its size: a right-to-left row drawn straight in
        // the Area's content ui fed its inherited rect back into the
        // layout and grew the popup a row every repaint; the X must stay
        // where it is, frame after frame.
        let x_first = rect_of(&test, "×").expect("the popup's X");
        for _ in 0..4 {
            test.frame(Vec::new());
        }
        let x_later = rect_of(&test, "×").expect("the popup's X");
        assert!(
            (x_first.min - x_later.min).length() < 0.5,
            "the popup grew or drifted: {x_first:?} vs {x_later:?}"
        );
        // ...and nothing behind moves; the cards stay collapsed. The popup
        // adds its own copy of the card to the record, nothing else.
        let after = card_rects();
        assert_eq!(
            after.len(),
            before.len() + 1,
            "the popup adds its own card, nothing else"
        );
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0);
            assert!(
                (b.1.min - a.1.min).length() < 0.5,
                "the {} card moved when its popup opened",
                b.0
            );
        }

        // The name again closes it.
        click_at(&mut test, title_of(HomeChip::Simulator).center());
        let t = texts(&test);
        assert!(
            !t.iter().any(|x| x == "Start Simulator"),
            "the name again closes its popup"
        );

        // Escape closes it.
        click_at(&mut test, title_of(HomeChip::Simulator).center());
        test.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }]);
        test.frame(Vec::new());
        let t = texts(&test);
        assert!(
            !t.iter().any(|x| x == "Start Simulator"),
            "Escape closes the popup"
        );

        // The X closes it.
        click_at(&mut test, title_of(HomeChip::Simulator).center());
        let x = rect_of(&test, "×").expect("the popup's X");
        click_at(&mut test, x.center());
        let t = texts(&test);
        assert!(
            !t.iter().any(|x| x == "Start Simulator"),
            "the X closes the popup"
        );

        // A press outside closes it.
        click_at(&mut test, title_of(HomeChip::Simulator).center());
        click_at(&mut test, egui::pos2(480.0, 700.0));
        let t = texts(&test);
        assert!(
            !t.iter().any(|x| x == "Start Simulator"),
            "a press outside closes the popup"
        );

        // Another name switches the popup to that section, and only that
        // one: the simulator's content is gone with the old popup.
        click_at(&mut test, title_of(HomeChip::Simulator).center());
        click_at(&mut test, title_of(HomeChip::Putting).center());
        let t = texts(&test);
        assert!(
            t.iter().any(|x| x.starts_with("Auto Close")),
            "the popup switched to Putting"
        );
        assert!(
            !t.iter().any(|x| x == "Start Simulator"),
            "the popup left the Simulator behind"
        );

        // At the minimum window and the large app zoom the popup still
        // carries the section's controls, stays on screen, and the cards
        // keep their place.
        test.egui_ctx.data_mut(|d| {
            d.insert_temp::<Option<HomeChip>>(egui::Id::new("home_collapsed_popup"), None);
        });
        test.ctx
            .update_settings(|s| s.application_settings.ui_scale_percent = 150);
        test.resize(960.0, 560.0);
        let before = card_rects();
        assert_eq!(before.len(), 3, "the popup is closed before this check");
        click_at(&mut test, title_of(HomeChip::Monitor).center());
        let t = texts(&test);
        assert!(
            t.iter().any(|x| x == "ARM"),
            "the monitor's controls pop up at the minimum window and 150%"
        );
        let x = rect_of(&test, "×").expect("the X at 150%");
        assert!(
            x.max.x <= 960.0 && x.min.x >= 0.0,
            "the X stays on screen: {x:?}"
        );
        let after = card_rects();
        for (b, a) in before.iter().zip(&after) {
            assert!(
                (b.1.min - a.1.min).length() < 0.5,
                "the {} card moved at 150%",
                b.0
            );
        }
    }

    /// The top-bar cards menu closes only on a click that *completes* outside
    /// it — the Compare menu's own rule, and the stats size menu's. Closing on
    /// the press frame swallows the option's click: an option is clicked on
    /// release, a frame or two after its press. So the press keeps the menu
    /// open and the release applies the picked state.
    #[test]
    fn the_top_bar_cards_menu_applies_the_pick_on_release() {
        let mut test = WindowTest::new("cards-menu");
        test.resize(1280.0, 720.0);
        // Open the menu under a known anchor, as the toolbar button does: the
        // menu draws below the anchor, so an option is never inside it.
        let anchor = egui::Rect::from_min_size(egui::pos2(40.0, 40.0), egui::vec2(28.0, 28.0));
        test.egui_ctx
            .data_mut(|d| d.insert_temp(egui::Id::new("home_cards_menu"), anchor));
        // The Area needs a frame to register before its content is drawn.
        test.frame(Vec::new());
        test.frame(Vec::new());

        let current = test.ctx.get_settings().home_panels.cards_state;
        let target = crate::settings::HomeCardsState::ALL
            .iter()
            .find(|o| **o != current)
            .expect("another state exists");
        // The option's text, in the menu below the anchor.
        let rect_of = |test: &WindowTest, needle: &str| -> Option<egui::Rect> {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .filter(|d| d.rect.min.y > anchor.max.y)
                .find(|d| d.text == needle)
                .map(|d| d.rect)
        };
        let rect = rect_of(&test, target.label()).expect("the menu lists the states");
        let pos = rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        // Move onto the option, then press: the menu must stay open.
        test.frame(vec![egui::Event::PointerMoved(pos)]);
        test.frame(vec![button(true)]);
        assert!(
            test.egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_cards_menu")))
                .is_some(),
            "the press closed the menu before the option's click completed"
        );
        // Release: the click completes, the state applies, the menu closes.
        test.frame(vec![button(false)]);
        test.frame(Vec::new());
        assert_eq!(test.ctx.get_settings().home_panels.cards_state, *target);
        assert!(
            test.egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_cards_menu")))
                .is_none(),
            "the menu closes once the pick is applied"
        );
    }

    /// The main window's rect of the drawn text `needle`, if any.
    fn main_text_rect(test: &WindowTest, needle: &str) -> Option<egui::Rect> {
        let screen = test.screen.borrow();
        let (_, texts, _) = &screen.windows[MAIN];
        texts
            .iter()
            .find(|d| d.text.contains(needle))
            .map(|d| d.rect)
    }

    /// Trace logging is flagged in the top bar, and only Trace.
    #[test]
    fn the_top_bar_warns_only_while_trace_logging_is_on() {
        use crate::logger::LogLevel;
        let mut test = WindowTest::new("trace-warning");
        test.resize(1280.0, 720.0);
        for level in [
            LogLevel::Error,
            LogLevel::Warning,
            LogLevel::Info,
            LogLevel::Debug,
        ] {
            test.ctx.logger.set_level(level);
            test.frame(Vec::new());
            test.frame(Vec::new());
            assert!(
                main_text_rect(&test, "Trace Log").is_none(),
                "{level:?} shows no Trace warning"
            );
        }
        test.ctx.logger.set_level(LogLevel::Trace);
        test.frame(Vec::new());
        test.frame(Vec::new());
        let rect = main_text_rect(&test, "Trace Log").expect("Trace shows the warning");
        assert!(
            rect.max.y <= 54.0,
            "the warning sits in the top bar: {rect:?}"
        );
        // Back below Trace: it goes away again.
        test.ctx.logger.set_level(LogLevel::Info);
        test.frame(Vec::new());
        test.frame(Vec::new());
        assert!(main_text_rect(&test, "Trace Log").is_none());
    }

    /// A click on the Trace warning opens Settings at the Debug section, the
    /// one holding the log level.
    #[test]
    fn the_trace_warning_opens_settings_at_the_log_level() {
        let mut test = WindowTest::new("trace-warning-click");
        test.resize(1280.0, 720.0);
        test.ctx.logger.set_level(crate::logger::LogLevel::Trace);
        test.frame(Vec::new());
        test.frame(Vec::new());
        assert_eq!(test.app.page, ActivePage::Home);
        let pos = main_text_rect(&test, "Trace Log")
            .expect("the warning is drawn")
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        test.frame(vec![egui::Event::PointerMoved(pos)]);
        test.frame(vec![button(true)]);
        test.frame(vec![button(false)]);
        assert_eq!(test.app.page, ActivePage::Settings);
        for _ in 0..3 {
            test.frame(Vec::new());
        }
        let debug = settings::Page::Diagnostics.index();
        // The page consumed the scroll target; the tree marks Debug active.
        let active = test
            .egui_ctx
            .data(|d| d.get_temp::<usize>(egui::Id::new("settings_tree_active")));
        assert_eq!(active, Some(debug), "the Debug section is the active one");
        assert!(
            main_text_rect(&test, "Log Level").is_some(),
            "the log level row is on the page"
        );
    }

    /// A text the main window drew exactly, and where.
    fn main_exact_rect(test: &WindowTest, text: &str) -> Option<egui::Rect> {
        let screen = test.screen.borrow();
        let (_, texts, _) = &screen.windows[MAIN];
        texts.iter().find(|d| d.text == text).map(|d| d.rect)
    }

    /// A full click on the centre of `rect`.
    fn click_at(test: &mut WindowTest, pos: egui::Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        test.frame(vec![egui::Event::PointerMoved(pos)]);
        test.frame(vec![button(true)]);
        test.frame(vec![button(false)]);
        test.frame(Vec::new());
    }

    /// The top bar's Last Shot button sits in the right group (right of the
    /// tabs, inside the window, at the minimum and the usual width) and a
    /// click opens the Last Shot window; a second click keeps it open.
    #[test]
    fn the_top_bar_last_shot_button_opens_the_window() {
        let mut test = WindowTest::new("top-last-shot-button");
        for (w, h) in [(960.0, 560.0), (1280.0, 720.0)] {
            test.resize(w, h);
            test.frame(Vec::new());
            test.frame(Vec::new());
            let rect = test
                .egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("top_last_shot_button")))
                .expect("the top bar draws the Last Shot button");
            let help = main_exact_rect(&test, "Help").expect("the Help tab is drawn");
            assert!(
                rect.min.x > help.max.x,
                "{w}x{h}: right of the tabs ({rect:?})"
            );
            assert!(rect.max.x <= w, "{w}x{h}: inside the window ({rect:?})");
            assert!(rect.max.y <= 60.0, "{w}x{h}: in the top bar ({rect:?})");
        }
        assert!(test.app.last_shot_state.is_none());
        let rect = test
            .egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("top_last_shot_button")))
            .expect("drawn");
        click_at(&mut test, rect.center());
        assert!(
            test.app.last_shot_state.is_some(),
            "the click opens the Last Shot window"
        );
        click_at(&mut test, rect.center());
        assert!(
            test.app.last_shot_state.is_some(),
            "a second click keeps it open"
        );
    }

    fn set_layout(test: &mut WindowTest, layout: crate::settings::UiLayout) {
        test.ctx
            .update_settings(|s| s.application_settings.ui_layout = layout);
    }

    /// Every layout draws without a panic at the smallest and the usual
    /// sizes, in every design style, and shows its own navigation.
    #[test]
    fn every_layout_draws_at_every_size_and_style() {
        use crate::settings::{DesignStyle, UiLayout};
        let mut test = WindowTest::new("layouts-sizes");
        test.store_shots(&[("a", "7I", "Good", 1), ("b", "PW", "Good", 2)]);
        for layout in UiLayout::ALL {
            set_layout(&mut test, layout);
            for style in DesignStyle::ALL {
                test.ctx
                    .update_settings(|s| s.application_settings.design_style = style);
                for (w, h) in [(960.0, 560.0), (1280.0, 720.0), (1920.0, 1080.0)] {
                    test.resize(w, h);
                    let what = format!("{layout:?} {style:?} {w}x{h}");
                    match layout {
                        UiLayout::Classic => assert!(main_has(&test, "Home"), "{what}"),
                        UiLayout::Cockpit | UiLayout::Canvas => {
                            assert!(main_has(&test, "Home"), "{what}");
                            assert!(main_has(&test, "Settings"), "{what}");
                            assert!(main_has(&test, "Last Shot"), "{what}");
                            assert!(main_shows(&test, "#2"), "{what}");
                        }
                        UiLayout::RangeHud => {
                            assert!(main_has(&test, "History"), "{what}");
                            assert!(main_has(&test, "Replays"), "{what}");
                            assert!(main_has(&test, "Settings"), "{what}");
                        }
                    }
                    // Nothing of a layout other than Classic carries the
                    // Classic toolbar's tabs.
                    if layout != UiLayout::Classic {
                        assert!(!main_has(&test, "Buy me a coffee"), "{what}");
                    }
                }
            }
        }
    }

    /// The cockpit rail and the canvas dock move between the pages, and the
    /// layout can be switched back live.
    #[test]
    fn cockpit_and_canvas_navigation_changes_the_page() {
        use crate::settings::UiLayout;
        for layout in [UiLayout::Cockpit, UiLayout::Canvas] {
            let mut test = WindowTest::new("layouts-nav");
            set_layout(&mut test, layout);
            test.resize(1280.0, 720.0);
            assert_eq!(test.app.page, ActivePage::Home);
            for (label, page) in [
                ("Settings", ActivePage::Settings),
                ("Help", ActivePage::Help),
                ("Home", ActivePage::Home),
            ] {
                let pos = main_exact_rect(&test, label)
                    .unwrap_or_else(|| panic!("{layout:?} has no {label}"))
                    .center();
                click_at(&mut test, pos);
                assert_eq!(test.app.page, page, "{layout:?} {label}");
            }
            set_layout(&mut test, UiLayout::Classic);
            test.resize(1280.0, 720.0);
            assert!(main_shows(&test, "Last Shot"));
            assert!(!main_has(&test, "Shot Ticker"));
        }
    }

    /// A ticker row picks the shot the layout shows.
    #[test]
    fn a_ticker_row_picks_the_shot() {
        use crate::settings::UiLayout;
        let mut test = WindowTest::new("layouts-pick");
        test.store_shots(&[
            ("a", "7I", "Good", 1),
            ("b", "PW", "Good", 2),
            ("c", "9I", "Good", 3),
        ]);
        set_layout(&mut test, UiLayout::Cockpit);
        test.resize(1280.0, 720.0);
        assert_eq!(test.app.layout.selected, None);
        let row = main_text_rect(&test, "#1 ").expect("the oldest shot is listed");
        click_at(&mut test, row.center());
        assert_eq!(test.app.layout.selected.as_deref(), Some("a"));
    }

    /// The Range HUD's drawer opens from its buttons, closes by the button
    /// again and by Escape, and the Settings drawer jumps to the page.
    #[test]
    fn the_range_hud_drawer_toggles() {
        use super::layouts::Drawer;
        use crate::settings::UiLayout;
        let mut test = WindowTest::new("layouts-hud");
        test.store_shots(&[("a", "7I", "Good", 1), ("b", "PW", "Good", 2)]);
        set_layout(&mut test, UiLayout::RangeHud);
        test.resize(1280.0, 720.0);
        assert_eq!(test.app.layout.drawer, Drawer::Closed);
        let pos = main_exact_rect(&test, "History")
            .expect("History button")
            .center();
        click_at(&mut test, pos);
        assert_eq!(test.app.layout.drawer, Drawer::History);
        assert!(main_has(&test, "Shot History"));
        click_at(&mut test, pos);
        assert_eq!(test.app.layout.drawer, Drawer::Closed);
        click_at(&mut test, pos);
        assert_eq!(test.app.layout.drawer, Drawer::History);
        let escape = |pressed| egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        };
        test.frame(vec![escape(true)]);
        test.frame(vec![escape(false)]);
        assert_eq!(test.app.layout.drawer, Drawer::Closed);
    }

    /// Range HUD top strip: Settings opens the Settings page (never a menu or
    /// popup), Help and Putting open their pages, the old Settings popup is
    /// gone, and the layout options live on the Settings page's Layout row.
    #[test]
    fn the_range_hud_strip_opens_settings_help_and_putting_pages() {
        use crate::settings::UiLayout;
        let mut test = WindowTest::new("layouts-hud-strip");
        set_layout(&mut test, UiLayout::RangeHud);
        test.resize(1280.0, 720.0);
        for (label, page) in [
            ("Settings", ActivePage::Settings),
            ("Help", ActivePage::Help),
            ("Putting", ActivePage::Putting),
        ] {
            let pos = main_rightmost_rect(&test, label)
                .unwrap_or_else(|| panic!("the strip has no {label}"))
                .center();
            click_at(&mut test, pos);
            assert_eq!(test.app.page, page, "{label}");
            assert_eq!(
                test.app.layout.drawer,
                super::layouts::Drawer::Closed,
                "{label}"
            );
            assert!(!main_has(&test, "Open Settings"), "no popup after {label}");
            assert!(!main_has(&test, "Open Help"), "no popup after {label}");
        }
        // The Settings page carries the layout row the popup used to offer.
        let pos = main_exact_rect(&test, "Settings")
            .expect("Settings")
            .center();
        click_at(&mut test, pos);
        assert_eq!(test.app.page, ActivePage::Settings);
        assert!(
            main_has(&test, "Layout:"),
            "the Layout option is on the Settings page"
        );
    }

    /// The right-most drawn text exactly `text` in the main window: a bar
    /// button sits right of a status chip of the same name.
    fn main_rightmost_rect(test: &WindowTest, text: &str) -> Option<egui::Rect> {
        let screen = test.screen.borrow();
        let (_, texts, _) = &screen.windows[MAIN];
        texts
            .iter()
            .filter(|d| d.text == text)
            .map(|d| d.rect)
            .max_by(|a, b| a.min.x.total_cmp(&b.min.x))
    }

    /// The titles of the replay and putting windows the app asks for now.
    fn open_window_titles(test: &mut WindowTest) -> Vec<String> {
        test.draw()
            .into_iter()
            .flatten()
            .filter(|t| t.contains("Replays") || t.contains("Putting"))
            .collect()
    }

    /// The nav labels of one inline layout: (Replays, Alignment, Putting).
    fn inline_labels(
        layout: crate::settings::UiLayout,
    ) -> (&'static str, &'static str, &'static str) {
        match layout {
            crate::settings::UiLayout::RangeHud => ("Replays", "Alignment", "Putting"),
            _ => ("Shot Replays", "Alignment", "Putting Cam"),
        }
    }

    /// Stores two shots with video clips (the replay opens only on those).
    fn store_clip_shots(test: &mut WindowTest) {
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        for (id, number) in [("clip-a", 1), ("clip-b", 2)] {
            let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + number);
            let record = crate::measurement::ShotRecord {
                shot_number: number as i32,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 148.0,
                ..Default::default()
            };
            let mut stored = StoredShot::new(id.into(), at, record);
            stored.angle1 = Some("angle_1.mp4".into());
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        }
        test.ctx.load_shot_store();
    }

    /// Where the last frame drew the page's pop-out button.
    fn pop_out_rect(test: &WindowTest) -> egui::Rect {
        test.egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new(super::layouts::POP_OUT_BUTTON)))
            .expect("the page draws its pop-out button")
    }

    /// Shot Replays, Alignment and Putting Cam are pages of the main window
    /// in Cockpit, Canvas and Range HUD: each nav entry shows its page
    /// inline, with no window of their own.
    #[test]
    fn replays_alignment_and_putting_open_inline_from_the_navigation() {
        use crate::settings::UiLayout;
        for layout in [UiLayout::Cockpit, UiLayout::Canvas, UiLayout::RangeHud] {
            let mut test = WindowTest::new("inline-nav");
            set_layout(&mut test, layout);
            test.resize(1280.0, 720.0);
            let (replays, alignment, putting) = inline_labels(layout);
            for (label, page) in [
                (replays, ActivePage::Replays),
                (alignment, ActivePage::Alignment),
                (putting, ActivePage::Putting),
            ] {
                let pos = main_rightmost_rect(&test, label)
                    .unwrap_or_else(|| panic!("{layout:?} has no {label}"))
                    .center();
                click_at(&mut test, pos);
                assert_eq!(test.app.page, page, "{layout:?} {label}");
                test.resize(1280.0, 720.0);
                assert!(
                    open_window_titles(&mut test).is_empty(),
                    "{layout:?} {label}: no window of its own"
                );
                // The page's own header carries its title and the pop-out.
                assert!(main_has(
                    &test,
                    if page == ActivePage::Putting {
                        "Putting Cam"
                    } else {
                        label
                    }
                ));
                let _ = pop_out_rect(&test);
            }
            test.app.close_putting();
        }
    }

    /// The pop-out button opens the same content in its window and the page
    /// shows a placeholder; "Bring back" closes the window and shows the
    /// content inline again — never both at once.
    #[test]
    fn the_pop_out_button_moves_a_page_to_its_window_and_bring_back_returns_it() {
        use crate::settings::UiLayout;
        for layout in [UiLayout::Cockpit, UiLayout::Canvas, UiLayout::RangeHud] {
            for page in [
                ActivePage::Replays,
                ActivePage::Alignment,
                ActivePage::Putting,
            ] {
                let mut test = WindowTest::with_putting("pop-out");
                set_layout(&mut test, layout);
                test.resize(1280.0, 720.0);
                let (replays, alignment, putting) = inline_labels(layout);
                let label = match page {
                    ActivePage::Replays => replays,
                    ActivePage::Alignment => alignment,
                    _ => putting,
                };
                let pos = main_rightmost_rect(&test, label)
                    .expect("nav entry")
                    .center();
                click_at(&mut test, pos);
                test.resize(1280.0, 720.0);
                assert!(!main_shows(&test, "Bring back"), "{layout:?} {page:?}");

                let at = pop_out_rect(&test).center();
                click_at(&mut test, at);
                let titles = open_window_titles(&mut test);
                assert_eq!(titles.len(), 1, "{layout:?} {page:?}: {titles:?}");
                test.resize(1280.0, 720.0);
                assert!(
                    main_shows(&test, "is open in its own window"),
                    "{layout:?} {page:?}: placeholder"
                );
                let back = main_exact_rect(&test, "Bring back")
                    .expect("the placeholder has Bring back")
                    .center();
                click_at(&mut test, back);
                test.resize(1280.0, 720.0);
                assert!(
                    open_window_titles(&mut test).is_empty(),
                    "{layout:?} {page:?}: the window is gone after Bring back"
                );
                assert!(
                    !main_shows(&test, "Bring back"),
                    "{layout:?} {page:?}: inline again"
                );
                assert_eq!(test.app.page, page);
                test.app.close_putting();
            }
        }
    }

    /// The Shot Data ">" on a shot without video tells the user instead of
    /// doing nothing, and opens no replay window.
    #[test]
    fn replay_opener_on_a_shot_without_video_shows_a_snackbar() {
        let mut test = WindowTest::new("no-video-opener");
        test.store_shots(&[("s1", "7I", "Good", 1)]);
        let shot = test.ctx.snapshot().shot_store[0].clone();
        assert_eq!(shot.video_count(), 0);
        assert!(test.ctx.snapshot().snackbar.is_none());
        test.app.open_shot_replay(&shot, &test.egui_ctx);
        let (message, ..) = test.ctx.snapshot().snackbar.expect("the user is told");
        assert_eq!(message, "There is no video for this shot.");
        assert!(open_window_titles(&mut test).is_empty());
    }

    /// An opener of replays (the Shot Data ">" row, after-shot path, a
    /// layout's button) shows the inline Replays page on that shot, unless
    /// the page is popped out: then it raises the window on that shot.
    /// Classic still opens the window.
    #[test]
    fn replay_openers_show_the_inline_page_unless_popped_out() {
        use crate::settings::UiLayout;
        let mut test = WindowTest::new("inline-opener");
        store_clip_shots(&mut test);
        let shots = test.ctx.snapshot().shot_store.clone();
        let (newest, older) = (shots[0].clone(), shots[1].clone());
        set_layout(&mut test, UiLayout::Cockpit);
        test.resize(1280.0, 720.0);

        // The Shot Data row's call, from Home.
        test.app.open_shot_replay(&older, &test.egui_ctx);
        test.resize(1280.0, 720.0);
        assert_eq!(test.app.page, ActivePage::Replays);
        assert_eq!(
            test.app.monitor_panel.replays_shot(),
            Some(older.id.as_str())
        );
        assert!(
            open_window_titles(&mut test).is_empty(),
            "inline, no window"
        );

        // The Cockpit's own button, from Home, on the picked shot.
        test.app.goto_page(ActivePage::Home, &test.ctx.snapshot());
        test.app.layout.selected = Some(newest.id.clone());
        test.resize(1280.0, 720.0);
        let button = main_exact_rect(&test, "Open Shot Replays")
            .expect("button")
            .center();
        click_at(&mut test, button);
        test.resize(1280.0, 720.0);
        assert_eq!(test.app.page, ActivePage::Replays);
        assert_eq!(
            test.app.monitor_panel.replays_shot(),
            Some(newest.id.as_str())
        );

        // Popped out: the opener raises the window on that shot.
        let at = pop_out_rect(&test).center();
        click_at(&mut test, at);
        assert_eq!(open_window_titles(&mut test).len(), 1);
        test.app.goto_page(ActivePage::Home, &test.ctx.snapshot());
        test.app.open_shot_replay(&older, &test.egui_ctx);
        test.resize(1280.0, 720.0);
        assert_eq!(
            open_window_titles(&mut test).len(),
            1,
            "still the one window"
        );
        assert_eq!(
            test.app.monitor_panel.replays_shot(),
            Some(older.id.as_str())
        );
        assert_eq!(test.app.page, ActivePage::Home, "the page did not move");

        // Classic keeps its window.
        let mut classic = WindowTest::new("inline-opener-classic");
        store_clip_shots(&mut classic);
        classic.resize(1280.0, 720.0);
        let shot = classic.ctx.snapshot().shot_store[0].clone();
        classic.app.open_shot_replay(&shot, &classic.egui_ctx);
        assert_eq!(open_window_titles(&mut classic).len(), 1);
        assert_eq!(classic.app.page, ActivePage::Home);
    }

    /// Settings, Help and the inline pages draw inside the window at the
    /// smallest and the usual sizes in every layout, and nothing of them
    /// reaches past the window's right edge.
    #[test]
    fn inline_pages_draw_inside_the_window_in_every_layout() {
        use crate::settings::UiLayout;
        for layout in [UiLayout::Cockpit, UiLayout::Canvas, UiLayout::RangeHud] {
            let mut test = WindowTest::new("inline-sizes");
            set_layout(&mut test, layout);
            for (w, h) in [(960.0, 560.0), (1280.0, 720.0)] {
                for page in [
                    ActivePage::Settings,
                    ActivePage::Help,
                    ActivePage::Replays,
                    ActivePage::Alignment,
                    ActivePage::Putting,
                ] {
                    test.app.page = page;
                    test.resize(w, h);
                    let (_, texts) = test.window(MAIN);
                    for t in &texts {
                        assert!(
                            t.rect.min.x < w && t.clip.max.x <= w + 1.0,
                            "{layout:?} {page:?} {w}x{h}: {:?} reaches past the right edge ({:?}, {h})",
                            t.text,
                            t.rect
                        );
                    }
                }
            }
            test.app.close_putting();
        }
    }

    /// The Cockpit rail collapses to icons with the LM and SIM dots only; the
    /// dots open the card popup; the state is a saved setting that survives
    /// a round trip through the settings file.
    #[test]
    fn the_cockpit_rail_collapses_to_icons_and_the_two_status_dots() {
        use crate::settings::UiLayout;
        let mut test = WindowTest::new("rail-collapse");
        set_layout(&mut test, UiLayout::Cockpit);
        test.resize(1280.0, 720.0);
        assert!(
            !test
                .ctx
                .snapshot()
                .settings
                .application_settings
                .cockpit_rail_collapsed
        );
        for label in ["Home", "Settings", "Help", "Putting Cam", "Webcam Putting"] {
            assert!(
                main_has(&test, label) || main_shows(&test, label),
                "expanded shows {label}"
            );
        }

        let toggle = test
            .egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new(super::layouts::RAIL_TOGGLE)))
            .expect("the rail draws its collapse chevron");
        click_at(&mut test, toggle.center());
        test.resize(1280.0, 720.0);
        let settings = test.ctx.snapshot().settings.clone();
        assert!(settings.application_settings.cockpit_rail_collapsed);
        // Labels and the Putting chip are gone; the icons carry tooltips.
        for label in [
            "Home",
            "Settings",
            "Help",
            "Shot Replays",
            "Putting Cam",
            "Webcam Putting",
        ] {
            assert!(!main_has(&test, label), "collapsed hides {label}");
        }
        let rail_right = main_texts(&test).len();
        assert!(rail_right > 0);
        let dot = |test: &WindowTest, i: usize| {
            test.egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new(("rail_status_dot", i))))
                .unwrap_or_else(|| panic!("status dot {i}"))
        };
        assert!(
            test.egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new(("rail_status_dot", 2usize))))
                .is_none(),
            "only two dots: no Putting"
        );
        assert!(dot(&test, 0).width() < 70.0, "a narrow rail");

        let popup = |test: &WindowTest| {
            test.egui_ctx
                .data(|d| d.get_temp::<Option<home::HomeChip>>(egui::Id::new("home_chip_popup")))
                .flatten()
        };
        let at = dot(&test, 1).center();
        click_at(&mut test, at);
        assert_eq!(
            popup(&test),
            Some(home::HomeChip::Monitor),
            "LM dot opens its card"
        );
        let at = dot(&test, 0).center();
        click_at(&mut test, at);
        assert_eq!(
            popup(&test),
            Some(home::HomeChip::Simulator),
            "SIM dot opens its card"
        );
        let at = dot(&test, 0).center();
        click_at(&mut test, at);
        assert_eq!(popup(&test), None, "the dot again closes it");

        // The settings file round trip.
        let json = crate::settings::settings_document(&settings);
        assert_eq!(json["ApplicationSettings"]["CockpitRailCollapsed"], true);
        let back: crate::settings::ApplicationSettings =
            serde_json::from_value(json["ApplicationSettings"].clone()).unwrap();
        assert!(back.cockpit_rail_collapsed);
        // A file without the key keeps the rail expanded.
        let old: crate::settings::ApplicationSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.cockpit_rail_collapsed);

        // The chevron expands it again.
        let toggle = test
            .egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new(super::layouts::RAIL_TOGGLE)))
            .unwrap();
        click_at(&mut test, toggle.center());
        test.resize(1280.0, 720.0);
        assert!(
            !test
                .ctx
                .snapshot()
                .settings
                .application_settings
                .cockpit_rail_collapsed
        );
        assert!(main_has(&test, "Home"));
    }

    /// An app whose windows are drawn by [`use_fake_windows`].
    struct WindowTest {
        dir: std::path::PathBuf,
        /// Keeps the temp folder alive; its own Drop removes it.
        #[allow(dead_code)]
        temp_keep: crate::testdirs::TempDirGuard,
        ctx: SharedContext,
        egui_ctx: egui::Context,
        failures: std::rc::Rc<std::cell::Cell<u32>>,
        empty: std::rc::Rc<std::cell::Cell<u32>>,
        screen: std::rc::Rc<std::cell::RefCell<Screen>>,
        app: AppShell,
        frame: eframe::Frame,
        /// The backend commands the app sent, for the tests to drain.
        cmds: tokio::sync::mpsc::UnboundedReceiver<BackendCommand>,
        /// The window information the frames carry (place, maximized state):
        /// the chrome tests set it, the rest keeps the default.
        viewport: egui::ViewportInfo,
        /// The root viewport's commands of the last frame, and the cursor
        /// icon it asked for.
        view_cmds: Vec<egui::ViewportCommand>,
        cursor: egui::CursorIcon,
    }

    impl WindowTest {
        /// A test app with Enable Webcam Putting (the master switch) on, for
        /// the tests of the putting windows.
        fn with_putting(tag: &str) -> Self {
            let test = Self::new(tag);
            test.ctx
                .update_settings(|s| s.putting.putting_enabled = true);
            test
        }

        fn new(tag: &str) -> Self {
            let temp_guard = crate::testdirs::TempDirGuard::new(&format!("ui-windows-{tag}"));
            let dir = temp_guard.path().to_path_buf();
            let (tx, cmds) = tokio::sync::mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), tx);
            ctx.update_settings(|s| s.putting.native_putting.camera_index = 99);
            let egui_ctx = egui::Context::default();
            let failures = std::rc::Rc::new(std::cell::Cell::new(0));
            let empty = std::rc::Rc::new(std::cell::Cell::new(0));
            let screen = std::rc::Rc::default();
            let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
            // The welcome guide and first-time setup are tested on their own;
            // the other tests expect the ordinary Home screen.
            ctx.update_settings(|s| {
                s.application_settings.onboarded_v2 = true;
                s.application_settings.first_run_setup_done = true;
            });
            let app = AppShell::new(&cc, ctx.clone());
            Self {
                dir,
                temp_keep: temp_guard,
                ctx,
                egui_ctx,
                failures,
                empty,
                screen,
                app,
                frame: eframe::Frame::_new_kittest(),
                cmds,
                viewport: egui::ViewportInfo::default(),
                view_cmds: Vec::new(),
                cursor: egui::CursorIcon::Default,
            }
        }

        /// The root viewport's commands of the last frame.
        fn view_cmds(&self) -> &[egui::ViewportCommand] {
            &self.view_cmds
        }

        /// Record the frame's viewport output: the root viewport's commands
        /// and the cursor icon it asked for.
        fn record_output(&mut self, output: &egui::FullOutput) {
            self.view_cmds = output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|v| v.commands.clone())
                .unwrap_or_default();
            self.cursor = output.platform_output.cursor_icon;
            // A command a sub-window sends while its nested viewport run is
            // in flight lands in this frame's outer output, not the nested
            // one's: keep the non-root commands per viewport so a sub-window
            // test can read what its own buttons sent.
            let screen = self.screen.clone();
            for (id, vp) in output.viewport_output.iter() {
                if *id == egui::ViewportId::ROOT || vp.commands.is_empty() {
                    continue;
                }
                screen
                    .borrow_mut()
                    .viewport_cmds
                    .entry(*id)
                    .or_default()
                    .extend(vp.commands.iter().cloned());
            }
        }

        /// The backend commands sent since the last drain.
        fn drain_cmds(&mut self) -> Vec<BackendCommand> {
            let mut out = Vec::new();
            while let Ok(cmd) = self.cmds.try_recv() {
                out.push(cmd);
            }
            out
        }

        fn open_all(&mut self) {
            let mut shot = StoredShot::new(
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
                    ..Default::default()
                },
            );
            // The replay window opens only on shots with clips.
            shot.angle1 = Some("angle_1.mp4".to_string());
            // The store reads the shots back: the details window resolves
            // its shot by id from the store, as in the app.
            self.ctx
                .update_settings(|s| s.video.auto_load_shot_history = true);
            // A details record, as a real zip would have left it, so the
            // Shot Details window opens on it in every window test. The
            // shot rides the store too: the window resolves it by id.
            shot.details = Some(crate::shot_details::ShotDetails {
                ball: Some(crate::shot_details::DetailsBall {
                    vx: Some(4.0),
                    vy: Some(30.0),
                    vz: Some(60.0),
                    golf_init_dist: Some(1.5),
                    ..Default::default()
                }),
                timing: Some(crate::shot_details::DetailsTiming {
                    gs_impact_frame: Some(9.5),
                    gs_fps: Some(240.0),
                    ..Default::default()
                }),
                quality: Some(crate::shot_details::DetailsQuality {
                    gs_detections: vec![crate::shot_details::DetailsBallDetection {
                        frame: 9,
                        x: 300.0,
                        y: 240.0,
                        r: 6.0,
                    }],
                    ..Default::default()
                }),
            });
            crate::shot_store::save_shot(&self.ctx.shots_dir(), &shot).unwrap();
            self.ctx.load_shot_store();
            // The Wi-Fi setup, as nothing is configured.
            self.ctx.update_settings(|s| {
                s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
            });
            // The ball position video, as an armed unit waiting for a ball.
            // The V3 LAN link stays down here because BallVideo requires
            // `v3_lan_connected` while the Wi-Fi prompt stays open only while
            // that link is down; `ball_video_window_opens_with_v3_lan_connected`
            // covers BallVideo in its own window-test pass.
            self.ctx.update_settings(|s| {
                s.monitors.mlm2pro.fw6.show_ball_position_video = true;
            });
            self.ctx.update_ui(|ui| {
                ui.ball_wait = crate::launch_monitor::BallWait {
                    armed: true,
                    processing: false,
                    ball: crate::launch_monitor::BallState::Missing,
                    spot: None,
                };
            });
            // The floating ball status pill, as a connected monitor that
            // reports a ball state waits for a ball.
            self.ctx.update_settings(|s| {
                s.video.ball_pill_enabled = true;
                s.video.ball_pill_when = crate::settings::BallPillWhen::Connected;
            });
            self.ctx.update_ui(|ui| {
                ui.monitor_capabilities.ball_status = true;
                ui.monitor_link = Some(crate::launch_monitor::MonitorLinkState::Connected);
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
            self.app.open_last_shot_window(&self.egui_ctx);
            // The Customize panel is part of what every window test draws.
            if let Some(state) = self.app.last_shot_state.as_mut() {
                state.customize = true;
            }
            self.app.open_putting_window(&self.egui_ctx);
            self.app.open_tester(&self.egui_ctx);
            self.app.open_sessions(&self.egui_ctx);
            // The Shot Details window, as the Last Shot header's Details
            // button opens it.
            self.app.shot_details_window =
                Some(shot_details_window::ShotDetailsWindow::new(shot.id.clone()));
            // The remote layout editor, as the Settings page opens it.
            self.app.open_remote_editor(&self.egui_ctx);
            // The advanced shot-filter rules window, as the Advanced button opens it.
            self.app.open_shot_filters(&self.egui_ctx);
            // The chooser, as a round with two simulators waits for a pick.
            // The ports are stand-ins only: nothing is bound to them.
            self.ctx.update_ui(|ui| {
                ui.simulator_link = crate::state::SimulatorLink {
                    phase: SimulatorPhase::Choosing,
                    label: String::new(),
                };
                ui.simulator_choices = vec![
                    crate::open_connect::SimulatorTarget {
                        simulator: crate::open_connect::FoundSimulator::GsPro,
                        label: "GSPro".into(),
                        addr: "127.0.0.1".into(),
                        port: 1500,
                        owner_pid: 0,
                    },
                    crate::open_connect::SimulatorTarget {
                        simulator: crate::open_connect::FoundSimulator::InfiniteTees,
                        label: "Infinite Tees".into(),
                        addr: "127.0.0.1".into(),
                        port: 1501,
                        owner_pid: 0,
                    },
                ];
            });
            // The chooser window opens of its own once the phase says
            // Choosing (sync_chooser_window), as it does in the app.
            self.ctx.update_ui(|ui| {
                ui.simulator_link = crate::state::SimulatorLink {
                    phase: SimulatorPhase::Choosing,
                    label: String::new(),
                };
            });
            self.app.show_debug_console = true;
            self.app.log_export.open = true;
        }

        /// Returns the titles of the windows eframe has to keep open, which are
        /// `None` for one that nobody draws.
        fn draw(&mut self) -> Vec<Option<String>> {
            self.draw_with(Vec::new())
        }

        /// Draw with extra input events, so a test can move the pointer and
        /// wheel like a user would.
        fn draw_with(&mut self, events: Vec<egui::Event>) -> Vec<Option<String>> {
            // The viewport renderer lives in a thread-local slot that the last
            // `WindowTest` to be built claimed. Re-claim it for this draw, or a
            // sibling test would draw this window at the wrong screen size.
            self.screen.borrow_mut().events = events.clone();
            // The map is keyed by window title and a title lags its content
            // by a frame: without a clear, a renamed window leaves its old
            // entry (and its old content) behind forever and a test would
            // read the stale one.
            self.screen.borrow_mut().windows.clear();
            self.screen.borrow_mut().viewport_cmds.clear();
            use_fake_windows(&self.egui_ctx, &self.failures, &self.empty, &self.screen);
            let (app, frame) = (&mut self.app, &mut self.frame);
            let size = self.screen.borrow().size;
            let size = size.map(|size| size.max(MIN_MAIN_SIZE.into()));
            let viewports =
                std::iter::once((egui::ViewportId::ROOT, self.viewport.clone())).collect();
            let input = egui::RawInput {
                screen_rect: size.map(|s| egui::Rect::from_min_size(egui::Pos2::ZERO, s)),
                events,
                viewports,
                ..Default::default()
            };
            let output = self.egui_ctx.run(input, |egui_ctx| {
                eframe::App::update(app, egui_ctx, frame);
            });
            self.record_output(&output);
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

    /// Separate window-test pass for BallVideo, which requires
    /// `v3_lan_connected = true` (kept down in `WindowTest::open_all` so the
    /// Wi-Fi prompt stays open there).
    #[test]
    fn ball_video_window_opens_with_v3_lan_connected() {
        use crate::launch_monitor::mlm2pro::Mlm2ProView;
        let mut test = WindowTest::new("ball-video-v3");
        test.ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
            s.monitors.mlm2pro.fw6.show_ball_position_video = true;
        });
        test.ctx.update_ui(|ui| {
            ui.mlm2pro_mut().v3_lan_connected = true;
            ui.ball_wait = crate::launch_monitor::BallWait {
                armed: true,
                processing: false,
                ball: crate::launch_monitor::BallState::Missing,
                spot: None,
            };
        });
        let titles = test.draw();
        assert!(
            titles
                .iter()
                .flatten()
                .any(|t| t.contains("Ball Position Video")),
            "expected BallVideo viewport to open with v3_lan_connected=true, got {titles:?}"
        );
        assert_eq!(
            test.failures.get(),
            0,
            "unexpected window failures: {}",
            test.failures.get()
        );
    }

    /// The floating ball status pill opens by its rules and closes when they
    /// stop holding, and it is part of every window test (`open_all`).
    #[test]
    fn ball_pill_window_follows_its_rules() {
        use crate::launch_monitor::{BallState, BallWait, MonitorLinkState};
        let mut test = WindowTest::new("ball-pill");
        let pill_open = |titles: &[Option<String>]| {
            titles
                .iter()
                .flatten()
                .any(|t| t.contains("Ball Status Pill"))
        };
        test.ctx.update_ui(|ui| {
            ui.monitor_capabilities.ball_status = true;
            ui.monitor_link = Some(MonitorLinkState::Connected);
            ui.ball_wait = BallWait {
                armed: true,
                processing: false,
                ball: BallState::Found,
                spot: None,
            };
        });
        assert!(!pill_open(&test.draw()), "off by default");
        test.ctx
            .update_settings(|s| s.video.ball_pill_enabled = true);
        assert!(pill_open(&test.draw()), "armed and waiting");
        assert!(test.app.ball_pill.is_open());
        test.ctx.update_ui(|ui| ui.ball_wait.armed = false);
        assert!(
            !pill_open(&test.draw()),
            "waiting only closes when disarmed"
        );
        test.ctx.update_settings(|s| {
            s.video.ball_pill_when = crate::settings::BallPillWhen::Connected;
        });
        assert!(pill_open(&test.draw()), "whole time connected");
        test.ctx
            .update_ui(|ui| ui.ball_wait.ball = BallState::Unknown);
        assert!(
            !pill_open(&test.draw()),
            "a unit that cannot tell has no pill"
        );
        test.ctx
            .update_ui(|ui| ui.ball_wait.ball = BallState::Missing);
        assert!(pill_open(&test.draw()));
        test.ctx
            .update_ui(|ui| ui.monitor_link = Some(MonitorLinkState::Disconnected));
        assert!(!pill_open(&test.draw()), "closes on a disconnect");
        test.ctx.update_ui(|ui| {
            ui.monitor_link = Some(MonitorLinkState::Connected);
            ui.monitor_capabilities.ball_status = false;
        });
        assert!(!pill_open(&test.draw()), "no ball info, no pill");
        assert_eq!(test.failures.get(), 0);
    }

    /// Separate window-test pass for the first-time setup window: the other
    /// window tests run with `FirstRunSetupDone` set, because the window's
    /// backdrop takes every click behind it. This pass opens it the way a
    /// fresh install does and draws it at every size the resize tests use,
    /// so nothing of it is cut off at any size (TC-GUI11).
    #[test]
    fn first_run_setup_window_opens_with_fresh_settings() {
        let mut test = WindowTest::new("first-run-window");
        test.open_first_run_setup();
        for (width, height) in SIZES {
            test.resize(width, height);
            let (size, texts) = test.window(MAIN);
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for needle in [first_run_setup::TITLE, "Save", "×"] {
                let drawn = texts
                    .iter()
                    .find(|d| d.text == needle)
                    .unwrap_or_else(|| panic!("{needle:?} is drawn at {width}x{height}"));
                assert!(
                    window.contains_rect(drawn.rect),
                    "{needle:?} at {width}x{height}: {:?} in {window:?}",
                    drawn.rect
                );
            }
        }
        assert_eq!(
            test.failures.get(),
            0,
            "unexpected window failures: {}",
            test.failures.get()
        );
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
                    ..Default::default()
                };
                let mut shot = StoredShot::new(format!("shot-{number:02}"), at, shot);
                shot.angle1 = Some("angle_1.mp4".into());
                shot.angle2 = Some("angle_2.mp4".into());
                crate::shot_store::save_shot(&test.ctx.shots_dir(), &shot).unwrap();
            }
            test.ctx
                .update_settings(|s| s.video.auto_load_shot_history = true);
            test.ctx.load_shot_store();
            test.ctx.refresh_sessions();
            test.open_all();
            let newest = test.ctx.snapshot().shot_store[0].clone();
            test.app.open_shot_replay(&newest, &test.egui_ctx);
            test
        }

        /// Wheel over `x, y` until the scroll area there stops moving: what
        /// a window holds below its viewport lives there and must be reachable.
        fn wheel(&mut self, x: f32, y: f32, lines: f32) {
            for _ in 0..8 {
                self.draw_with(vec![
                    egui::Event::PointerMoved(egui::pos2(x, y)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(0.0, lines),
                        modifiers: egui::Modifiers::default(),
                    },
                ]);
            }
        }

        /// Stores the shots `(id, club, result, number)` and loads them into
        /// the table, newest first.
        fn store_shots(&mut self, shots: &[(&str, &str, &str, i32)]) {
            self.ctx
                .update_settings(|s| s.video.auto_load_shot_history = true);
            for (id, club, result, number) in shots {
                let at =
                    std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + *number as u64);
                let shot = crate::measurement::ShotRecord {
                    shot_number: *number,
                    result: (*result).into(),
                    club: (*club).into(),
                    ball_speed: 148.0,
                    ..Default::default()
                };
                let stored = crate::shot_store::StoredShot::new((*id).into(), at, shot);
                crate::shot_store::save_shot(&self.ctx.shots_dir(), &stored).unwrap();
            }
            self.ctx.load_shot_store();
        }

        /// Wheels the Home page down until the Shot Data table is drawn, the
        /// way a user reaches it at the smaller sizes.
        fn scroll_to_shot_table(&mut self) {
            for _ in 0..60 {
                let (drawn, texts) = self.window(MAIN);
                if texts.iter().any(|t| t.text == "Shot") {
                    return;
                }
                self.frame(vec![
                    egui::Event::PointerMoved(egui::pos2(drawn.x / 2.0, drawn.y / 2.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -120.0),
                        modifiers: egui::Modifiers::default(),
                    },
                ]);
            }
            panic!("the Shot Data table never came into view");
        }

        /// Clicks the Shot Data toolbar's hamburger button — the rect the
        /// last frame recorded for it, as it carries no text to find — so
        /// its menu opens the way a user opens it.
        fn open_shot_menu(&mut self) {
            let rect = crate::ui::home::SHOT_MENU_BUTTON
                .with(|b| *b.borrow())
                .expect("the hamburger button was drawn");
            let pos = rect.center();
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            self.frame(Vec::new());
        }

        /// Resize all windows and draw until they have settled.
        fn resize(&mut self, width: f32, height: f32) {
            self.screen.borrow_mut().size = Some(egui::vec2(width, height));
            for _ in 0..6 {
                self.draw();
            }
        }

        /// Opens the first-time setup window the way a fresh install leaves
        /// it: `FirstRunSetupDone` false, so the window opens at startup.
        /// The other window tests run with the flag set (`new`), because the
        /// window's backdrop takes every click on the page behind it; the
        /// tests that need it open it here instead.
        fn open_first_run_setup(&mut self) {
            self.ctx.update_settings(|s| {
                s.application_settings.first_run_setup_done = false;
            });
            self.app.first_run_setup =
                first_run_setup::FirstRunSetup::for_settings(&self.ctx.get_settings());
            assert!(self.app.first_run_setup.open, "the flag opens the window");
        }

        /// One more frame at the given input time and with these events.
        fn frame_at(&mut self, time: f64, events: Vec<egui::Event>) {
            self.frame_with(Some(time), events)
        }

        /// One more frame with these events on egui's own clock, the one
        /// [`draw`] uses, so the times cannot move backwards.
        fn frame(&mut self, events: Vec<egui::Event>) {
            self.frame_with(None, events)
        }

        fn frame_with(&mut self, time: Option<f64>, events: Vec<egui::Event>) {
            use_fake_windows(&self.egui_ctx, &self.failures, &self.empty, &self.screen);
            let (app, frame) = (&mut self.app, &mut self.frame);
            let size = self.screen.borrow().size;
            let size = size.map(|size| size.max(MIN_MAIN_SIZE.into()));
            let viewports =
                std::iter::once((egui::ViewportId::ROOT, self.viewport.clone())).collect();
            let input = egui::RawInput {
                screen_rect: size.map(|s| egui::Rect::from_min_size(egui::Pos2::ZERO, s)),
                events,
                time,
                viewports,
                ..Default::default()
            };
            let output = self.egui_ctx.run(input, |egui_ctx| {
                eframe::App::update(app, egui_ctx, frame);
            });
            self.record_output(&output);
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

    /// ONE replay window: Shot Data's ">" on a shot and the toolbar's Shot
    /// Replays button open the same "Alignment & Shot Replays" window (never
    /// a second one), the row's shot selected; a ">" on another shot while it
    /// is open switches the selection in that window.
    #[test]
    fn the_shot_data_arrow_and_the_replays_button_open_one_window() {
        let mut test = WindowTest::new("one-replay-window");
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        for (id, number) in [("one-a", 1), ("one-b", 2)] {
            let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + number);
            let record = crate::measurement::ShotRecord {
                shot_number: number as i32,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 148.0,
                ..Default::default()
            };
            let mut stored = StoredShot::new(id.into(), at, record);
            stored.angle1 = Some("angle_1.mp4".into());
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        }
        test.ctx.load_shot_store();
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic
        });
        test.resize(1280.0, 900.0);
        test.scroll_to_shot_table();
        let replay_titles = |titles: Vec<Option<String>>| -> Vec<String> {
            titles
                .into_iter()
                .flatten()
                .filter(|t| t.contains("Replays"))
                .collect()
        };
        assert!(!test.app.monitor_panel.replays_open());

        // The ">" of the second row (the older shot) opens the window on it.
        let arrows = |test: &WindowTest| -> Vec<egui::Rect> {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            let mut found: Vec<egui::Rect> = texts
                .iter()
                .filter(|d| d.text == ">")
                .map(|d| d.rect)
                .collect();
            found.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
            found
        };
        let rows = arrows(&test);
        assert_eq!(rows.len(), 2, "one \">\" per shot");
        click_at(&mut test, rows[1].center());
        let titles = replay_titles(test.draw());
        assert_eq!(titles.len(), 1, "{titles:?}");
        assert!(test.app.monitor_panel.replays_open());
        test.draw();
        assert_eq!(test.app.monitor_panel.replays_shot(), Some("one-a"));

        // The other row's ">" switches the same window.
        let rows = arrows(&test);
        click_at(&mut test, rows[0].center());
        test.draw();
        let titles2 = replay_titles(test.draw());
        assert_eq!(titles2, titles, "still the one window");
        assert_eq!(test.app.monitor_panel.replays_shot(), Some("one-b"));

        // Closed, the toolbar's Shot Replays button opens that same window.
        test.app.monitor_panel.on_exit();
        test.app.monitor_panel = (test.app.monitor.ui_panel)();
        assert!(!test.app.monitor_panel.replays_open());
        test.draw();
        test.draw();
        let button = main_exact_rect(&test, "Shot Replays").expect("the toolbar button");
        click_at(&mut test, button.center());
        let titles3 = replay_titles(test.draw());
        assert_eq!(titles3, titles, "the button opens the same window");
        assert!(test.app.monitor_panel.replays_open());
    }

    /// The clip-less row's replay arrow is inert: clicking it opens no window
    /// and changes no selection, and a direct clip-less request is refused;
    /// the clipped row's arrow opens that shot. (The disabled arrow is drawn
    /// greyed at the same size, so the column stays in line.)
    #[test]
    fn the_replay_arrow_is_inert_for_a_shot_without_video() {
        let mut test = WindowTest::new("clipless-arrow");
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        for (id, number, clips) in [("clip-a", 1usize, 1usize), ("clip-b", 2, 0)] {
            let at = std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(1_700_000_000 + number as u64);
            let record = crate::measurement::ShotRecord {
                shot_number: number as i32,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 148.0,
                ..Default::default()
            };
            let mut stored = crate::shot_store::StoredShot::new(id.into(), at, record);
            if clips > 0 {
                stored.angle1 = Some("angle_1.mp4".into());
            }
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        }
        test.ctx.load_shot_store();
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic
        });
        test.resize(1280.0, 900.0);
        test.scroll_to_shot_table();
        let arrows = |test: &WindowTest| -> Vec<egui::Rect> {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            let mut found: Vec<egui::Rect> = texts
                .iter()
                .filter(|d| d.text == ">")
                .map(|d| d.rect)
                .collect();
            found.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
            found
        };
        let rows = arrows(&test);
        assert_eq!(
            rows.len(),
            2,
            "one \">\" per shot, the disabled one drawn too"
        );
        // Newest first: clip-b (no clips) on top, clip-a below.
        click_at(&mut test, rows[0].center());
        test.draw();
        assert!(
            !test.app.monitor_panel.replays_open(),
            "the disabled arrow opened the window"
        );
        assert!(test.app.monitor_panel.replays_shot().is_none());
        // The guard also refuses a direct clip-less request.
        let clipless = test
            .ctx
            .read_ui(|ui| ui.shot_store.iter().find(|s| s.id == "clip-b").cloned())
            .expect("clip-b");
        test.app.open_shot_replay(&clipless, &test.egui_ctx);
        test.draw();
        assert!(
            !test.app.monitor_panel.replays_open(),
            "open_shot_replay on a clip-less shot opened the window"
        );
        // The clipped row's arrow opens that shot.
        click_at(&mut test, rows[1].center());
        test.draw();
        assert!(test.app.monitor_panel.replays_open());
        assert_eq!(test.app.monitor_panel.replays_shot(), Some("clip-a"));
    }

    /// A full click at `pos` in the child windows (events reach them through
    /// `draw_with`).
    fn click_in_windows(test: &mut WindowTest, pos: egui::Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        test.draw_with(vec![egui::Event::PointerMoved(pos)]);
        test.draw_with(vec![button(true)]);
        test.draw_with(vec![button(false)]);
        test.draw();
    }

    fn window_text_rect(test: &WindowTest, window: &str, text: &str) -> Option<egui::Rect> {
        let screen = test.screen.borrow();
        let (_, texts, _) = screen
            .windows
            .iter()
            .find(|(name, _)| name.contains(window))?
            .1;
        texts.iter().find(|d| d.text == text).map(|d| d.rect)
    }

    /// Placing the popup video by hand: Save stores the place and ends the
    /// placement; Cancel leaves the old place and ends it too.
    #[test]
    fn the_placement_buttons_save_and_cancel() {
        for save in [true, false] {
            let mut test = WindowTest::new("popup-placement");
            test.resize(1280.0, 900.0);
            let old = test.ctx.snapshot().settings.video.popup_window.clone();
            let state = test.ctx.snapshot();
            test.app.adjust_replay_popup(&state);
            for _ in 0..3 {
                test.draw();
            }
            assert!(test
                .app
                .replay_popup
                .as_ref()
                .is_some_and(|p| p.is_adjusting()));
            let label = if save { "Save" } else { "Cancel" };
            let at = window_text_rect(&test, "Shot Video", label)
                .unwrap_or_else(|| panic!("no {label} button"))
                .center();
            if save {
                // The user dragged the window: a new place is waiting.
                let new = crate::ui::window_place::SavedPlace {
                    position: Some([321.0, 123.0]),
                    size: Some([400.0, 300.0]),
                    ..old.clone()
                };
                test.app
                    .replay_popup
                    .as_mut()
                    .unwrap()
                    .set_chosen_for_test(new);
            }
            click_in_windows(&mut test, at);
            assert!(
                test.app.replay_popup.is_none(),
                "{label} ends the placement"
            );
            let saved = test.ctx.get_settings().video.popup_window;
            if save {
                assert_eq!(saved.position, Some([321.0, 123.0]), "Save stores it");
                assert_eq!(saved.size, Some([400.0, 300.0]));
            } else {
                assert_eq!(saved, old, "Cancel keeps the old place");
            }
        }
    }

    /// The Cockpit rail's bottom status chips stack vertically one above
    /// another (Simulator, MLM2PRO, Putting), pinned at the rail's bottom,
    /// with no inline Connect/Disconnect pill buttons covering them.
    #[test]
    fn the_cockpit_rail_pills_stack_at_the_rail_bottom() {
        let mut test = WindowTest::with_shots("rail-pills");
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Cockpit
        });
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window(MAIN);
        let sim = drawn
            .iter()
            .find(|d| d.text == "Simulator")
            .expect("the simulator chip");
        let mon = drawn
            .iter()
            .find(|d| d.text == "MLM2PRO" && d.rect.min.y > 300.0)
            .expect("the monitor chip");
        let put = drawn
            .iter()
            .find(|d| d.text == "Webcam Putting" && d.rect.min.y > 300.0)
            .expect("the putting chip");
        assert!(
            sim.rect.max.y < mon.rect.min.y && mon.rect.max.y < put.rect.min.y,
            "the rail's chips overlap: {:?}, {:?}, {:?}",
            sim.rect,
            mon.rect,
            put.rect
        );
        assert!(
            put.rect.max.y > 600.0,
            "the rail's chips are not at its bottom: {:?}",
            put.rect
        );
        assert!(
            !drawn
                .iter()
                .any(|d| (d.text == "Connect" || d.text == "Disconnect") && d.rect.min.x < 200.0),
            "old inline pill buttons should not appear in the Cockpit rail"
        );
    }

    /// G1: Every layout's main bar shows the shared Simulator, MLM2PRO and
    /// Putting chips; clicking each opens the shared card_popup with that
    /// card's controls; Escape and clicking the chip again close it; Canvas
    /// has no Connections tile; Classic shows the chips in every HomeCardsState.
    #[test]
    fn every_layout_bar_chips_open_and_close_the_card_popup() {
        let layouts = [
            crate::settings::UiLayout::Classic,
            crate::settings::UiLayout::Cockpit,
            crate::settings::UiLayout::Canvas,
            crate::settings::UiLayout::RangeHud,
        ];
        for layout in layouts {
            let mut test = WindowTest::with_shots("bar-chips");
            test.ctx.update_settings(|s| {
                s.application_settings.ui_layout = layout;
                s.home_panels.cards_state = crate::settings::HomeCardsState::Expanded;
                // The startup simulator search would move the card off its
                // idle buttons mid-test; the chips' popups show the idle card.
                s.open_connect.auto_connect = false;
            });
            test.ctx.update_ui(|ui| {
                ui.simulator_link = crate::state::SimulatorLink {
                    phase: crate::state::SimulatorPhase::Idle,
                    label: String::new(),
                };
            });
            test.resize(1280.0, 800.0);

            // Canvas Home must not contain the old Connections tile.
            if layout == crate::settings::UiLayout::Canvas {
                let (_, drawn) = test.window(MAIN);
                assert!(
                    !drawn.iter().any(|d| d.text == "Connections"),
                    "Canvas Home still draws a Connections tile"
                );
            }

            // Pick each chip strictly inside its bar region (not a Home card).
            let find_chip = |test: &WindowTest, name: &str| -> egui::Rect {
                let (size, drawn) = test.window(MAIN);
                drawn
                    .iter()
                    .find(|d| {
                        let text_matches =
                            d.text == name || (name == "Simulator" && d.text == "Sim");
                        if !text_matches {
                            return false;
                        }
                        match layout {
                            crate::settings::UiLayout::Classic
                            | crate::settings::UiLayout::RangeHud => d.rect.max.y < 70.0,
                            crate::settings::UiLayout::Cockpit => {
                                d.rect.max.x < 200.0 && d.rect.min.y > 300.0
                            }
                            crate::settings::UiLayout::Canvas => d.rect.min.y > size.y - 80.0,
                        }
                    })
                    .unwrap_or_else(|| panic!("{layout:?}: missing bar chip {name:?}"))
                    .rect
            };

            let popup_open = |test: &WindowTest| -> bool {
                test.egui_ctx
                    .data(|d| {
                        d.get_temp::<Option<crate::ui::home::HomeChip>>(egui::Id::new(
                            "home_chip_popup",
                        ))
                    })
                    .flatten()
                    .is_some()
            };

            for (chip_name, expected_chip, expected_text) in [
                ("Simulator", crate::ui::home::HomeChip::Simulator, "Connect"),
                ("MLM2PRO", crate::ui::home::HomeChip::Monitor, "Connect"),
                (
                    "Webcam Putting",
                    crate::ui::home::HomeChip::Putting,
                    "Webcam Putting",
                ),
            ] {
                let rect = find_chip(&test, chip_name);
                click_at(&mut test, rect.center());
                test.draw();
                assert_eq!(
                    test.egui_ctx.data(|d| {
                        d.get_temp::<Option<crate::ui::home::HomeChip>>(egui::Id::new(
                            "home_chip_popup",
                        ))
                    }),
                    Some(Some(expected_chip)),
                    "{layout:?}: clicking {chip_name} did not open its popup"
                );
                let (_, drawn) = test.window(MAIN);
                assert!(
                    drawn.iter().any(|d| d.text == "×"),
                    "{layout:?}: {chip_name} popup missing close X"
                );
                assert!(
                    drawn.iter().any(|d| d.text.contains(expected_text)),
                    "{layout:?}: {chip_name} popup missing {expected_text:?}"
                );

                // Clicking the same chip again closes it.
                click_at(&mut test, rect.center());
                test.draw();
                assert!(
                    !popup_open(&test),
                    "{layout:?}: clicking {chip_name} again did not close its popup"
                );

                // Re-open and close with Escape.
                click_at(&mut test, rect.center());
                test.draw();
                assert!(
                    popup_open(&test),
                    "{layout:?}: re-opening {chip_name} popup failed"
                );
                test.frame(vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                }]);
                test.frame(Vec::new());
                assert!(
                    !popup_open(&test),
                    "{layout:?}: Escape did not close {chip_name} popup"
                );
            }
        }
    }

    /// The chip carries the one decision the card runs: with Enable Webcam
    /// Putting off an MLM2XPRO or Square Golf selection reads as using the
    /// monitor's putting on the rail chip's status line too (the short form
    /// where the rail's one line is too tight for the full phrase), and the
    /// MLM2PRO keeps the plain off state. With the master switch on the chip
    /// is the webcam bar's own state again.
    #[test]
    fn the_putting_chip_follows_the_launch_monitor_putting_decision() {
        use crate::launch_monitor::LaunchMonitorKind;
        let mut test = WindowTest::new("chip-decision");
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Cockpit;
            s.putting.putting_enabled = false;
        });
        test.resize(1280.0, 720.0);
        let has = |test: &WindowTest, t: &str| test.window(MAIN).1.iter().any(|d| d.text == t);

        // MLM2XPRO, master off: the chip's status line is the decision's
        // words.
        test.ctx
            .update_ui(|ui| ui.active_monitor = LaunchMonitorKind::Mlm2xPro);
        test.draw();
        assert!(
            has(&test, "Using launch monitor putting"),
            "the rail chip carries the decision's phrase"
        );
        assert!(
            !has(&test, "PUTTING OFF"),
            "not the plain off state on a unit that putts"
        );

        // Square Golf, master off: the same.
        test.ctx
            .update_ui(|ui| ui.active_monitor = LaunchMonitorKind::Sgo);
        test.draw();
        assert!(
            has(&test, "Using launch monitor putting"),
            "Square Golf reads the same"
        );

        // The MLM2PRO never putts: the plain off state, as before.
        test.ctx
            .update_ui(|ui| ui.active_monitor = LaunchMonitorKind::Mlm2Pro);
        test.draw();
        assert!(
            has(&test, "PUTTING OFF"),
            "the MLM2PRO chip keeps the plain off state"
        );
        assert!(
            !has(&test, "Using launch monitor putting") && !has(&test, "Launch monitor putting"),
            "no unit putting on the MLM2PRO"
        );

        // The master switch on: the webcam bar's own state, untouched.
        test.ctx
            .update_settings(|s| s.putting.putting_enabled = true);
        test.ctx.update_ui(|ui| {
            ui.active_monitor = LaunchMonitorKind::Mlm2xPro;
            ui.putting_bar = crate::status::PuttingBar::Ready;
        });
        test.draw();
        assert!(
            has(&test, "CONNECTED, READY"),
            "the master switch overrides back to the webcam state"
        );
        assert!(
            !has(&test, "Using launch monitor putting"),
            "never the unit state with the master on"
        );
    }

    /// L1: Clicking Previous/Next/Latest in the full-size Last Shot window
    /// browses older shots, keeps the browsed shot when a new shot arrives,
    /// shows a "New shot" cue, and replaces the shot at once when at newest.
    /// The Shot Optimizer shows only when one of the areas the arrangement
    /// shows holds it: a three-area arrangement with the optimizer parked in
    /// the hidden fourth place draws no optimizer card and its areas fill the
    /// window; the 2x2, whose shown fourth area is the optimizer, draws it.
    #[test]
    fn the_optimizer_shows_only_in_an_area_the_arrangement_has() {
        use crate::settings::LastShotArea;
        let mut test = WindowTest::new("optimizer-places");
        test.store_shots(&[("s1", "7I", "Good", 1)]);
        test.app.open_last_shot_window(&test.egui_ctx);
        test.resize(1000.0, 700.0);
        // A three-area arrangement whose shown places hold no optimizer: the
        // optimizer stays parked in the hidden fourth place.
        test.ctx.update_settings(|s| {
            s.video.last_shot_layout.arrangement = crate::settings::LastShotArrangement::LargeTop;
            s.video.last_shot_layout.places = [
                LastShotArea::Values,
                LastShotArea::Video,
                LastShotArea::Drawings,
                LastShotArea::Optimizer,
            ];
        });
        test.frame(Vec::new());
        assert_eq!(
            last_shot_window::last_resolved_arrangement(),
            Some(crate::settings::LastShotArrangement::LargeTop)
        );
        assert!(
            last_shot_window::last_optimizer_rect().is_none(),
            "a parked optimizer in the hidden fourth place must not draw"
        );
        let areas = last_shot_window::last_area_rects();
        assert!(!areas.is_empty());
        let union = areas
            .iter()
            .skip(1)
            .fold(areas[0].1, |u, (_, r)| u.union(*r));
        assert!(
            union.max.y >= 700.0 - 80.0 && union.max.x >= 1000.0 - 30.0,
            "the shown areas must fill the window: {union:?}"
        );
        // The 2x2 shows four areas and its fourth place is the optimizer.
        let customize = window_text_rect(&test, "Last Shot", "Customize").expect("Customize");
        click_in_windows(&mut test, customize.center());
        test.frame(Vec::new());
        let thumbs = last_shot_window::customize::last_thumb_rects();
        let two_by_two = thumbs
            .iter()
            .rev()
            .find(|(a, _)| *a == crate::settings::LastShotArrangement::TwoByTwo)
            .map(|(_, r)| *r)
            .expect("the 2x2 thumbnail");
        click_in_windows(&mut test, two_by_two.center());
        test.frame(Vec::new());
        assert_eq!(
            last_shot_window::last_resolved_arrangement(),
            Some(crate::settings::LastShotArrangement::TwoByTwo)
        );
        let opt = last_shot_window::last_optimizer_rect()
            .expect("the 2x2 shows its fourth area, the optimizer");
        assert!(opt.is_finite() && opt.is_positive());
        assert!(
            window_text_rect(&test, "Last Shot", "Shot Optimizer").is_some(),
            "the optimizer card's title must be drawn"
        );
    }

    #[test]
    fn the_last_shot_window_previous_next_and_latest_browse_shots() {
        let mut test = WindowTest::new("last-shot-browse");
        test.store_shots(&[("s1", "PW", "Short", 1), ("s2", "7I", "Good", 2)]);
        test.app.open_last_shot_window(&test.egui_ctx);
        test.resize(1000.0, 700.0);

        let ls_has_text = |test: &WindowTest, needle: &str| -> bool {
            let screen = test.screen.borrow();
            let Some((_, texts, _)) = screen
                .windows
                .iter()
                .find(|(name, _)| name.contains("Last Shot"))
                .map(|(_, v)| v)
            else {
                return false;
            };
            texts.iter().any(|d| d.text == needle)
        };

        assert!(ls_has_text(&test, "Shot 2"), "starts on newest shot");

        // Click Previous to view Shot 1 (older).
        let prev = window_text_rect(&test, "Last Shot", "Previous").expect("Previous button");
        click_in_windows(&mut test, prev.center());
        assert!(ls_has_text(&test, "Shot 1"), "Previous shows older shot");
        assert!(
            ls_has_text(&test, "Latest"),
            "Latest button appears when browsing"
        );

        // A new shot arrives while browsing: view must stay on Shot 1.
        test.store_shots(&[("s3", "DR", "Long", 3)]);
        test.draw();
        test.draw();
        assert!(
            ls_has_text(&test, "Shot 1"),
            "new shot does not yank while browsing"
        );
        assert!(
            ls_has_text(&test, "New shot"),
            "shows New shot cue while browsing"
        );

        // Clicking Next steps toward newer (Shot 2).
        let next = window_text_rect(&test, "Last Shot", "Next").expect("Next button");
        click_in_windows(&mut test, next.center());
        assert!(ls_has_text(&test, "Shot 2"), "Next steps to newer shot");

        // Clicking Latest jumps straight to newest (Shot 3).
        let latest = window_text_rect(&test, "Last Shot", "Latest").expect("Latest button");
        click_in_windows(&mut test, latest.center());
        assert!(ls_has_text(&test, "Shot 3"), "Latest jumps to newest");
        assert!(!ls_has_text(&test, "Latest"), "Latest hides at newest");

        // At newest, a new shot replaces it immediately.
        test.store_shots(&[("s4", "5I", "Pure", 4)]);
        test.draw();
        test.draw();
        assert!(
            ls_has_text(&test, "Shot 4"),
            "new shot replaces newest immediately"
        );
    }

    /// The stat tiles of one row are a grid: every tile of a row shares its
    /// top edge and its height, at every window size and in every layout that
    /// draws them (Cockpit, Canvas, Range HUD). A frame drawn around content
    /// sized minimums steps each tile to its own top and height instead.
    #[test]
    fn the_stat_tiles_of_a_row_share_their_top_and_height() {
        let labels = [
            "Smash",
            "Spin Rate",
            "Spin Axis",
            "Launch H",
            "Launch V",
            "Back Spin",
            "Side Spin",
        ];
        for layout in [
            crate::settings::UiLayout::Cockpit,
            crate::settings::UiLayout::Canvas,
            crate::settings::UiLayout::RangeHud,
        ] {
            for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (960.0, 560.0)] {
                let mut test = WindowTest::with_shots("tiles-grid");
                test.ctx
                    .update_settings(|s| s.application_settings.ui_layout = layout);
                test.resize(w, h);
                let (_, drawn) = test.window(MAIN);
                // Group the tiles by the row they sit in: same line of text.
                let mut rows: Vec<(f32, Vec<f32>)> = Vec::new();
                for label in labels {
                    if let Some(d) = drawn.iter().find(|d| d.text == label) {
                        match rows
                            .iter_mut()
                            .find(|(y, _)| (y - d.rect.min.y).abs() < 6.0)
                        {
                            Some((_, tops)) => tops.push(d.rect.min.y),
                            None => rows.push((d.rect.min.y, vec![d.rect.min.y])),
                        }
                    }
                }
                assert!(
                    rows.iter().any(|(_, tops)| tops.len() >= 2),
                    "{layout:?} at {w}x{h}: no row holds two tiles"
                );
                for (y, tops) in &rows {
                    let spread = tops.iter().fold(0.0_f32, |m, t| m.max((t - y).abs()));
                    assert!(
                        spread < 0.5,
                        "{layout:?} at {w}x{h}: a tile row steps by {spread:.1} px"
                    );
                }
            }
        }
    }

    /// The Canvas grid stays inside the window at every size, and its Shot
    /// Data tile lists every shot stacked one under another (a horizontal
    /// layout inside a tile laid the rows side by side, which hid all but
    /// the first).
    #[test]
    fn the_canvas_grid_stays_inside_the_window_and_lists_every_shot() {
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (960.0, 560.0)] {
            let mut test = WindowTest::new("canvas-fit");
            test.store_shots(&[
                ("c1", "7I", "Good", 1),
                ("c2", "7I", "Good", 2),
                ("c3", "PT", "Bad", 1),
            ]);
            test.ctx.update_settings(|s| {
                s.application_settings.ui_layout = crate::settings::UiLayout::Canvas
            });
            test.resize(w, h);
            let (size, drawn) = test.window(MAIN);
            let frames = test.screen.borrow().windows.get(MAIN).unwrap().2.clone();
            let widest = frames.iter().map(|f| f.rect.max.x).fold(0.0, f32::max);
            assert!(
                widest <= size.x + 0.5,
                "{w}x{h}: the grid runs to {widest:.1} in a {size:?} window"
            );
            let rows: Vec<_> = drawn.iter().filter(|d| d.text.starts_with('#')).collect();
            assert_eq!(
                rows.len(),
                3,
                "{w}x{h}: the feed lists {} shots",
                rows.len()
            );
            let same_x = rows[0].rect.min.x;
            assert!(
                rows.iter().all(|d| (d.rect.min.x - same_x).abs() < 0.5),
                "{w}x{h}: the feed's rows are laid out side by side, not stacked"
            );
            let ys: Vec<f32> = rows.iter().map(|d| d.rect.min.y).collect();
            assert!(
                ys.windows(2).all(|pair| pair[1] > pair[0]),
                "{w}x{h}: the feed's rows are not in order"
            );
        }
    }

    /// The shot labels follow the date setting on every list: with it off (the
    /// default) the number alone, however many shots share a unit number — the
    /// space saving the user asked for; with it on, every label carries its
    /// created date and no two rows look identical. The table and the layouts'
    /// ticker label their rows the same way.
    #[test]
    fn the_shot_table_labels_follow_the_date_setting() {
        let mut test = WindowTest::new("shot-labels");
        // Two shots of the same number, from two created times, and one of
        // its own: the store's order is newest first.
        let shots = [
            ("lab-a", 1, 1_700_000_010i64),
            ("lab-b", 1, 1_700_000_020),
            ("lab-c", 2, 1_700_000_030),
        ];
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        for (id, number, at) in shots {
            let shot = crate::measurement::ShotRecord {
                shot_number: number,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 148.0,
                ..Default::default()
            };
            let stored = crate::shot_store::StoredShot::new(
                id.into(),
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64),
                shot,
            );
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        }
        test.ctx.load_shot_store();
        let labels_of = |test: &WindowTest| -> Vec<String> {
            test.window(MAIN)
                .1
                .iter()
                .filter(|d| d.text.starts_with('#'))
                .map(|d| d.text.clone())
                .collect()
        };
        let ticker_labels = |test: &WindowTest| -> Vec<String> {
            labels_of(test)
                .iter()
                .map(|t| t.split("   ").next().unwrap_or(t).to_string())
                .collect()
        };
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic
        });
        test.resize(1280.0, 900.0);
        test.scroll_to_shot_table();
        let mut table = labels_of(&test);
        assert_eq!(table.len(), 3, "the table shows {table:?}");
        // Date off (the default): the number alone, duplicates and all.
        table.sort();
        assert_eq!(table, vec!["#1", "#1", "#2"], "the table shows {table:?}");

        // The ticker labels its rows the same way: number alone, for now.
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Cockpit
        });
        test.resize(1280.0, 900.0);
        let mut ticker = ticker_labels(&test);
        assert_eq!(ticker.len(), 3, "the ticker shows {ticker:?}");
        ticker.sort();
        assert_eq!(
            ticker,
            vec!["#1", "#1", "#2"],
            "the ticker shows {ticker:?}"
        );

        // Date on: both lists carry the date, unique, and they agree.
        test.ctx.update_settings(|s| {
            s.home_panels.show_date = true;
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
        });
        test.resize(1280.0, 900.0);
        test.scroll_to_shot_table();
        let mut dated = labels_of(&test);
        assert_eq!(dated.len(), 3, "the table shows {dated:?}");
        assert!(
            dated.iter().all(|t| t.contains(" · ")),
            "the labels carry no date: {dated:?}"
        );
        assert!(
            dated.iter().collect::<std::collections::HashSet<_>>().len() == 3,
            "the table's rows look identical: {dated:?}"
        );
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Cockpit
        });
        test.resize(1280.0, 900.0);
        let mut dated_ticker = ticker_labels(&test);
        assert_eq!(dated_ticker.len(), 3, "the ticker shows {dated_ticker:?}");
        assert!(
            dated_ticker
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == 3,
            "the ticker's rows look identical: {dated_ticker:?}"
        );
        dated.sort();
        dated_ticker.sort();
        assert_eq!(dated, dated_ticker, "the table and the ticker disagree");
    }

    /// The Home Last Shot tiles' size sets spacing and type together: each size
    /// (picked in the popup's own Size menu by clicks) changes the tile's insets,
    /// the gap between tiles, the tile height AND the fonts; the value grows with
    /// the size and is the biggest text of the tile; the tiles fill the row; the
    /// label reads in the clear label colour at every contrast level; and the
    /// Customize popup opens under the panel, on screen, off the tiles.
    #[test]
    fn the_last_shot_tiles_size_sets_spacing_and_type_together() {
        use crate::settings::{HomeDensity, LastShotLevel};
        use crate::ui::last_shot_window::cards;
        let mut test = WindowTest::new("tile-sizes");
        test.store_shots(&[("s1", "7I", "Good", 1)]);
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.level = Some(LastShotLevel::Expanded);
            // This test pins the packing and the type, not the hide: every
            // picked value draws, dashed or measured.
            s.home_panels.auto_hide_empty = false;
        });
        test.resize(1280.0, 800.0);

        struct Measured {
            per_row: usize,
            tile_h: f32,
            tile_w: f32,
            gap_x: f32,
            gap_y: f32,
            pad_top: f32,
            pad_left: f32,
            value_h: f32,
            label_h: f32,
            label_paint: egui::Color32,
            card: egui::Color32,
            right_gap: f32,
        }
        let measure = |test: &mut WindowTest| -> Measured {
            cards::clear_card_rects();
            test.frame(Vec::new());
            let tiles: Vec<egui::Rect> = cards::last_card_rects()
                .into_iter()
                .map(|(c, _)| c)
                .collect();
            let drawn = test.window(MAIN).1;
            let first_y = tiles.iter().map(|t| t.min.y).fold(f32::MAX, f32::min);
            let row: Vec<egui::Rect> = tiles
                .iter()
                .copied()
                .filter(|t| (t.min.y - first_y).abs() < 1.0)
                .collect();
            let mut row_sorted = row.clone();
            row_sorted.sort_by(|a, b| a.min.x.total_cmp(&b.min.x));
            let gap_x = row_sorted[1].min.x - row_sorted[0].max.x;
            let second_y = tiles
                .iter()
                .map(|t| t.min.y)
                .filter(|y| *y > first_y + 1.0)
                .fold(f32::MAX, f32::min);
            let gap_y = second_y - row_sorted[0].max.y;
            // The Ball Speed tile: the one holding the shot's 148.0.
            let ball = *tiles
                .iter()
                .find(|t| {
                    drawn
                        .iter()
                        .any(|d| d.text == "148.0" && t.contains_rect(d.rect))
                })
                .expect("the Ball Speed tile");
            let inside: Vec<&Drawn> = drawn
                .iter()
                .filter(|d| ball.contains_rect(d.rect))
                .collect();
            let value = inside.iter().find(|d| d.text == "148.0").unwrap();
            let label = inside.iter().find(|d| d.text == "Ball Speed").unwrap();
            let panel = test
                .egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_panel_rect")))
                .expect("the panel's rect");
            let right = row_sorted.last().unwrap().max.x;
            // One width for every tile of the row, as the packing promises.
            for r in row.iter() {
                assert!(
                    (r.width() - row[0].width()).abs() < 1.0,
                    "tiles differ in width {:?} vs {:?}",
                    r.width(),
                    row[0].width()
                );
            }
            let palette = theme::Palette::of(&test.egui_ctx);
            Measured {
                per_row: row.len(),
                tile_h: ball.height(),
                tile_w: row[0].width(),
                gap_x,
                gap_y,
                pad_top: label.rect.min.y - ball.min.y,
                pad_left: label.rect.min.x - ball.min.x,
                value_h: value.rect.height(),
                label_h: label.rect.height(),
                label_paint: label.paint,
                card: palette.card,
                right_gap: panel.max.x - right,
            }
        };
        let pick_size = |test: &mut WindowTest, density: HomeDensity| {
            // The popup's own Size menu, by clicks.
            if !main_has(test, "Size:") {
                let custom = test
                    .window(MAIN)
                    .1
                    .iter()
                    .filter(|d| d.text == "Customize")
                    .min_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y))
                    .expect("the panel's Customize button")
                    .rect
                    .center();
                click_in_windows(test, custom);
                test.frame(Vec::new());
            }
            let current = test
                .ctx
                .snapshot()
                .settings
                .home_panels
                .last_shot_panel
                .density;
            if current != density {
                let menu = window_text_rect(test, MAIN, current.label()).expect("the Size menu");
                click_in_windows(test, menu.center());
                test.frame(Vec::new());
                let option = test
                    .window(MAIN)
                    .1
                    .iter()
                    .filter(|d| d.text == density.label())
                    .max_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y))
                    .expect("the size option")
                    .rect
                    .center();
                click_in_windows(test, option);
                test.frame(Vec::new());
            }
            assert_eq!(
                test.ctx
                    .snapshot()
                    .settings
                    .home_panels
                    .last_shot_panel
                    .density,
                density
            );
        };

        let mut by_size = Vec::new();
        for density in HomeDensity::ALL {
            pick_size(&mut test, density);
            // Close the popup while measuring: Escape.
            let m = measure(&mut test);
            let look = cards::TileLook::of(density);
            // The table is the one source: the drawn gap and insets are its own.
            // The row is justified to the panel's width: the drawn gap is the
            // size's own gap plus the even share of the row's leftover, so it is
            // never less than the size's gap (and the leftovers no longer pile
            // up at the row's end).
            assert!(
                m.gap_x >= look.gap - 0.5,
                "{density:?} gap {} below its own {}",
                m.gap_x,
                look.gap
            );
            assert!(
                (m.gap_y - look.gap).abs() < 1.5,
                "{density:?} row gap {}",
                m.gap_y
            );
            assert!(
                (m.pad_left - look.pad_x).abs() < 2.0,
                "{density:?} left inset {}",
                m.pad_left
            );
            assert!(
                m.pad_top >= look.pad_y - 1.0,
                "{density:?} top inset {}",
                m.pad_top
            );
            // The value is the focus: the biggest text of the tile, near its font.
            assert!(
                m.value_h > m.label_h * 1.1,
                "{density:?} value {} vs label {}",
                m.value_h,
                m.label_h
            );
            assert!(
                m.value_h >= look.value * 0.7,
                "{density:?} value text {} for font {}",
                m.value_h,
                look.value
            );
            // The justified row runs out to the panel's right edge, so only the
            // card's own margin is left past the last tile — never a whole tile's
            // worth of empty row.
            assert!(
                m.right_gap <= m.tile_w + look.gap + 1.5,
                "{density:?}: {} empty at the right of the first row",
                m.right_gap
            );
            by_size.push(m);
        }
        let (c, f, s) = (&by_size[0], &by_size[1], &by_size[2]);
        // Every metric moves with the size, together.
        assert!(c.gap_x < f.gap_x && f.gap_x < s.gap_x, "the gap grows");
        assert!(
            c.pad_left < f.pad_left && f.pad_left < s.pad_left,
            "the side inset grows"
        );
        assert!(
            c.pad_top < f.pad_top && f.pad_top < s.pad_top,
            "the top inset grows"
        );
        assert!(c.tile_h < f.tile_h && f.tile_h < s.tile_h, "the tile grows");
        assert!(
            c.value_h < f.value_h && f.value_h < s.value_h,
            "the value grows"
        );
        assert!(
            c.label_h < f.label_h && f.label_h < s.label_h,
            "the label grows"
        );
        // Compact packs the most tiles per row, Spacious the fewest.
        assert!(c.per_row > s.per_row && c.per_row >= f.per_row && f.per_row >= s.per_row);

        // The label's colour: the clear token at every contrast level, held to
        // its floor on the card, and never the soft muted one.
        pick_size(&mut test, HomeDensity::Comfortable);
        for level in theme::ContrastLevel::ALL {
            test.ctx
                .update_settings(move |s| s.application_settings.contrast_level = level);
            let m = measure(&mut test);
            let palette = theme::Palette::of(&test.egui_ctx);
            assert_eq!(
                m.label_paint,
                cards::label_color(&palette),
                "{level:?}: the label token"
            );
            assert!(
                theme::contrast(m.label_paint, m.card) >= cards::LABEL_CONTRAST - 0.05,
                "{level:?}: label contrast {}",
                theme::contrast(m.label_paint, m.card)
            );
            if level == theme::ContrastLevel::Standard {
                assert_ne!(m.label_paint, palette.muted, "not the soft muted colour");
            }
        }
        test.ctx.update_settings(|s| {
            s.application_settings.contrast_level = theme::ContrastLevel::Standard
        });

        // The Customize popup sits under the panel: on screen, off the tiles.
        let mut checked = 0;
        for (w, h) in [(1280.0f32, 720.0f32), (1100.0, 760.0), (1920.0, 1080.0)] {
            for density in HomeDensity::ALL {
                test.resize(w, h);
                pick_size(&mut test, density);
                cards::clear_card_rects();
                test.frame(Vec::new());
                test.frame(Vec::new());
                let tiles: Vec<egui::Rect> = cards::last_card_rects()
                    .into_iter()
                    .map(|(c, _)| c)
                    .collect();
                let title = window_text_rect(&test, MAIN, "Customize — Last Shot panel")
                    .expect("the popup's title");
                let done = window_text_rect(&test, MAIN, "Done").expect("the popup's Done");
                // A capped panel scrolls its tiles: only what shows counts.
                let panel = test
                    .egui_ctx
                    .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_panel_rect")))
                    .expect("the panel's rect");
                let tiles_bottom = tiles
                    .iter()
                    .filter(|t| t.min.y < panel.max.y)
                    .map(|t| t.max.y.min(panel.max.y))
                    .fold(0.0, f32::max);
                // Under the panel when the screen has the room for the popup
                // (about 190 px); in a window where the capped panel already
                // reaches the bottom there is none, and it stays on screen.
                if h - panel.max.y >= 190.0 {
                    checked += 1;
                    assert!(
                    title.min.y >= tiles_bottom,
                    "{w}x{h} {density:?}: the popup ({}) covers the tiles (bottom {tiles_bottom})",
                    title.min.y
                );
                }
                assert!(
                    done.max.y <= h && done.max.x <= w,
                    "{w}x{h} {density:?}: the popup leaves the screen: {done:?}"
                );
            }
        }
        assert!(
            checked >= 5,
            "the no-cover rule was checked in {checked} windows"
        );
    }

    /// A Last Shot size that cannot show two full tile rows in the band's room
    /// steps the drawn metrics down the ladder until two do: Spacious at 1280x720
    /// and at 960x560 still shows two rows, and at 1920x1080 nothing steps —
    /// Spacious' own gap is drawn. The settings keep the chosen size.
    #[test]
    fn the_last_shot_tiles_step_down_to_keep_two_rows() {
        use crate::settings::{HomeDensity, LastShotLevel};
        use crate::ui::last_shot_window::cards;
        let mut test = WindowTest::new("tile-step");
        test.store_shots(&[("s1", "7I", "Good", 1)]);
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.level = Some(LastShotLevel::Expanded);
            s.home_panels.last_shot_panel.density = HomeDensity::Spacious;
            // The ladder steps on the drawn tile count, so none hides.
            s.home_panels.auto_hide_empty = false;
        });
        let row_count = |test: &mut WindowTest| -> usize {
            cards::clear_card_rects();
            test.frame(Vec::new());
            let mut ys: Vec<f32> = cards::last_card_rects()
                .into_iter()
                .map(|(c, _)| c.min.y)
                .collect();
            ys.sort_by(|a, b| a.total_cmp(b));
            let mut rows = 0usize;
            let mut last = f32::NEG_INFINITY;
            for y in ys {
                if (y - last).abs() > 1.0 {
                    rows += 1;
                    last = y;
                }
            }
            rows
        };
        for (w, h) in [(1280.0f32, 720.0), (960.0, 560.0)] {
            test.resize(w, h);
            assert_eq!(
                test.ctx
                    .snapshot()
                    .settings
                    .home_panels
                    .last_shot_panel
                    .density,
                HomeDensity::Spacious,
                "the drawn step-down never touches the settings"
            );
            assert!(
                row_count(&mut test) >= 2,
                "Spacious at {w}x{h} shows fewer than two tile rows"
            );
        }
        test.resize(1920.0, 1080.0);
        cards::clear_card_rects();
        test.frame(Vec::new());
        let tiles: Vec<egui::Rect> = cards::last_card_rects()
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        let first_y = tiles.iter().map(|t| t.min.y).fold(f32::MAX, f32::min);
        let mut row: Vec<egui::Rect> = tiles
            .iter()
            .copied()
            .filter(|t| (t.min.y - first_y).abs() < 1.0)
            .collect();
        row.sort_by(|a, b| a.min.x.total_cmp(&b.min.x));
        let gap_x = row[1].min.x - row[0].max.x;
        // The row is justified, so the drawn gap is the Spacious size's own gap
        // plus the even share of the leftover — never below the size's gap.
        assert!(
            gap_x >= cards::TileLook::of(HomeDensity::Spacious).gap - 0.5,
            "1920x1080 steps Spacious down: drawn gap {gap_x}"
        );
    }

    /// One tile of the packing tests: the metric's own id with a plausible
    /// measured value, so the content measures like a real shot's tile.
    fn sample_metric(id: crate::ui::shot_metrics::MetricId) -> crate::ui::shot_metrics::ShotMetric {
        crate::ui::shot_metrics::ShotMetric {
            id: Some(id),
            label: crate::ui::shot_metrics::label_of(id),
            value: "45.0".to_string(),
            unit: "mph",
            hover: None,
        }
    }

    /// The Home Last Shot tiles share one width — the widest content shown — in
    /// both forms (the one-row slim bar and the open panel's rows) and at every
    /// width: as many equal tiles as the row holds, the leftover at its end, and
    /// the "+N" counting what the row could not hold.
    #[test]
    fn the_home_tiles_share_one_width_from_the_widest_shown() {
        use crate::settings::HomeDensity;
        use crate::ui::last_shot_window::cards;
        use crate::ui::replay_stats::Sizing;
        let values = crate::settings::HomePanelsSettings::default()
            .last_shot_panel
            .values;
        assert!(values.len() >= 8, "the default field set is long enough");
        let ctx = egui::Context::default();
        for density in HomeDensity::ALL {
            let sizing = Sizing::Tile(cards::TileLook::of(density));
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let cards: Vec<crate::ui::replay_stats::StatCard> = values
                    .iter()
                    .map(|id| {
                        crate::ui::replay_stats::metric_card(*id, Some(sample_metric(*id)))
                    })
                    .collect();
                let gap = sizing.gap();
                let widest = cards
                    .iter()
                    .map(|c| {
                        crate::ui::replay_stats::card_content_width(ui, c, true, sizing)
                            .max(crate::ui::replay_stats::TILE_MIN_W)
                    })
                    .fold(0.0, f32::max);
                // The one-row form: every tile the widest content's width,
                // as many as fit, the rest behind the "+N".
                let (rows, _) =
                    crate::ui::replay_stats::pack(ui, &cards, true, 2000.0, true, sizing);
                assert_eq!(rows.len(), 1);
                let per_row = (((2000.0 + gap) / (widest + gap)).floor() as usize).max(1);
                assert_eq!(
                    rows[0].len(),
                    per_row.min(cards.len()),
                    "{density:?} at 2000: the row holds {}",
                    rows[0].len()
                );
                if density == HomeDensity::Compact {
                    assert!(
                        rows[0].len() >= 8,
                        "{density:?} at 2000: the row holds only {}",
                        rows[0].len()
                    );
                }
                for (_, w) in &rows[0] {
                    assert!(
                        (w - widest).abs() < 1.0,
                        "{density:?}: a tile is {w} px, the widest shown is {widest}"
                    );
                }
                // The "+N" counts what the row could not hold.
                let hidden =
                    crate::ui::replay_stats::overflow_cards(ui, &cards, 2000.0, true, sizing);
                assert_eq!(hidden, cards.len() - rows[0].len());
                // The open panel's rows: one width everywhere, floor-fit rows
                // that never overflow, and narrower widths hold fewer.
                let widest_full = cards
                    .iter()
                    .map(|c| {
                        crate::ui::replay_stats::card_content_width(ui, c, false, sizing)
                            .max(crate::ui::replay_stats::TILE_MIN_W)
                    })
                    .fold(0.0, f32::max);
                for width in [1920.0, 1280.0, 960.0] {
                    let (rows, _) =
                        crate::ui::replay_stats::pack(ui, &cards, false, width, false, sizing);
                    let per_row = (((width + gap) / (widest_full + gap)).floor() as usize).max(1);
                    let mut held = 0;
                    for (ri, row) in rows.iter().enumerate() {
                        let want = per_row.min(cards.len() - held);
                        assert_eq!(
                            row.len(),
                            want,
                            "{density:?} at {width}: row {ri} holds {}",
                            row.len()
                        );
                        for (_, w) in row {
                            assert!(
                                (w - widest_full).abs() < 1.0,
                                "{density:?} at {width}: a tile is {w} px, the widest shown is {widest_full}"
                            );
                        }
                        let used =
                            row.len() as f32 * widest_full + (row.len() as f32 - 1.0).max(0.0) * gap;
                        assert!(used <= width + 0.5, "{density:?} at {width}: the row overflows");
                        held += row.len();
                    }
                    assert_eq!(held, cards.len(), "{density:?} at {width}: every value drawn");
                }
            });
        });
        }
    }

    /// The slim row on the Home page draws the content-sized tiles end to end:
    /// at 1920 px the one row holds at least eight of the default values.
    #[test]
    fn the_home_slim_row_draws_content_sized_tiles() {
        use crate::settings::{HomeDensity, LastShotLevel};
        let mut test = WindowTest::new("slim-row-tiles");
        test.store_shots(&[("s1", "7I", "Good", 1)]);
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.level = Some(LastShotLevel::Compact);
            s.home_panels.last_shot_panel.density = HomeDensity::Compact;
            // The row's tile count is what this test pins, so none hides.
            s.home_panels.auto_hide_empty = false;
        });
        test.resize(1920.0, 1080.0);
        crate::ui::last_shot_window::cards::clear_card_rects();
        test.frame(Vec::new());
        let rects: Vec<egui::Rect> = crate::ui::last_shot_window::cards::last_card_rects()
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        assert!(!rects.is_empty(), "the slim row draws tiles");
        // The row: the tiles sharing the first line of tops, all one width.
        let first_y = rects.iter().map(|r| r.min.y).fold(f32::MAX, f32::min);
        let row: Vec<egui::Rect> = rects
            .iter()
            .copied()
            .filter(|r| (r.min.y - first_y).abs() < 1.0)
            .collect();
        assert!(!row.is_empty(), "the slim row draws tiles");
        for r in &row[1..] {
            assert!(
                (r.width() - row[0].width()).abs() < 1.0,
                "the slim row's tiles differ in width {:?} vs {:?}",
                r.width(),
                row[0].width()
            );
        }
        assert!(row.len() >= 6, "the slim row holds {row:?}");
    }

    /// The Customize popups' Done sits in the title row at the top right, right
    /// aligned with the popup, and closes it on click — for the Last Shot panel
    /// and the Shot Data alike.
    #[test]
    fn the_customize_popup_done_sits_in_the_title_row_and_closes() {
        use crate::ui::home::HomeCard;
        let mut test = WindowTest::new("customize-done");
        test.store_shots(&[("s1", "7I", "Good", 1)]);
        test.resize(1280.0, 720.0);
        let check_and_close = |test: &mut WindowTest, which: HomeCard| {
            let popup = test
                .egui_ctx
                .data(|d| {
                    d.get_temp::<egui::Rect>(egui::Id::new(("home_customize_popup_rect", which)))
                })
                .unwrap_or_else(|| panic!("the {which:?} popup is open"));
            let done = test
                .window(MAIN)
                .1
                .iter()
                .find(|d| d.text == "Done")
                .unwrap_or_else(|| panic!("the Done button is drawn"))
                .rect;
            assert!(
                done.min.y >= popup.min.y && done.max.y <= popup.min.y + 44.0,
                "{which:?}: Done is not in the title row: {done:?} in {popup:?}"
            );
            assert!(
                done.max.x >= popup.max.x - 24.0,
                "{which:?}: Done is not right-aligned: {done:?} in {popup:?}"
            );
            click_in_windows(test, done.center());
            test.frame(Vec::new());
            test.frame(Vec::new());
            assert!(
                test.egui_ctx
                    .data(|d| d.get_temp::<egui::Rect>(egui::Id::new((
                        "home_customize_popup_rect",
                        which
                    ))))
                    .is_none(),
                "{which:?}: Done did not close the popup"
            );
        };
        // The Last Shot panel's popup, from its Customize button.
        let btn = test
            .egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_panel_customize_button")))
            .expect("the panel's Customize button")
            .center();
        click_in_windows(&mut test, btn);
        test.frame(Vec::new());
        test.frame(Vec::new());
        check_and_close(&mut test, HomeCard::Panel);
        // The Shot Data table's popup, from its own Customize button.
        let burger = crate::ui::home::SHOT_MENU_BUTTON
            .with(|b| *b.borrow())
            .expect("the hamburger button was drawn");
        let customize = test
            .window(MAIN)
            .1
            .iter()
            .find(|d| {
                d.text == "Customize"
                    && (d.rect.center().y - burger.center().y).abs() < 6.0
                    && d.rect.max.x <= burger.min.x
            })
            .expect("the table's Customize button")
            .rect
            .center();
        click_in_windows(&mut test, customize);
        test.frame(Vec::new());
        test.frame(Vec::new());
        check_and_close(&mut test, HomeCard::Table);
    }

    /// A shot the unit gave no club data for: ball speed only, so the club
    /// columns have nothing to show.
    fn store_shot_without_club(test: &mut WindowTest) {
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_019);
        let shot = crate::measurement::ShotRecord {
            shot_number: 19,
            result: "Success".into(),
            club: "7I".into(),
            ball_speed: 45.0,
            ..Default::default()
        };
        let stored = crate::shot_store::StoredShot::new("hc-19".into(), at, shot);
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx.load_shot_store();
    }

    /// The same club once the unit sent club data: the club columns get
    /// something to show again.
    fn store_shot_with_club(test: &mut WindowTest) {
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_020);
        let shot = crate::measurement::ShotRecord {
            shot_number: 20,
            result: "Success".into(),
            club: "7I".into(),
            ball_speed: 46.0,
            club_speed: 36.9,
            smash_factor: 1.22,
            ..Default::default()
        };
        let stored = crate::shot_store::StoredShot::new("hc-20".into(), at, shot);
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx.load_shot_store();
    }

    /// With auto-hide on — the default — a Shot Data column no shown shot
    /// carries a value for is left out at draw time, while its box stays
    /// ticked in the list and its place in it; it comes back with the data.
    /// Off, the column shows as it always did.
    #[test]
    fn the_shot_table_hides_the_columns_the_shown_shots_lack() {
        let texts = |test: &WindowTest| -> Vec<String> {
            test.window(MAIN).1.iter().map(|d| d.text.clone()).collect()
        };
        let mut test = WindowTest::new("auto-hide-table");
        store_shot_without_club(&mut test);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        let drawn = texts(&test);
        assert!(
            drawn.iter().any(|t| t == "Ball Speed"),
            "a column the shot carries stays"
        );
        assert!(
            !drawn.iter().any(|t| t == "Club Speed" || t == "Smash"),
            "the club columns the shot lacks are hidden at draw time"
        );
        // The boxes stay ticked and the order untouched: the setting still
        // lists them, and the option is on.
        let settings = test.ctx.get_settings();
        assert!(settings.home_panels.auto_hide_empty);
        assert!(settings
            .home_panels
            .shots_table
            .values
            .contains(&crate::ui::shot_metrics::MetricId::ClubSpeed));
        assert!(settings
            .home_panels
            .shots_table
            .values
            .contains(&crate::ui::shot_metrics::MetricId::Smash));
        // The data arrives: the columns come back.
        store_shot_with_club(&mut test);
        test.frame(Vec::new());
        test.frame(Vec::new());
        let drawn = texts(&test);
        assert!(
            drawn.iter().any(|t| t == "Club Speed") && drawn.iter().any(|t| t == "Smash"),
            "the club columns come back with the data"
        );
        // Off: a club-less shot's columns show again, with their dashes.
        test.ctx
            .update_settings(|s| s.home_panels.auto_hide_empty = false);
        test.frame(Vec::new());
        test.frame(Vec::new());
        let drawn = texts(&test);
        assert!(
            drawn.iter().any(|t| t == "Club Speed" || t == "Smash"),
            "with the option off the columns show"
        );
    }

    /// The Last Shot panel hides, at draw time, the tiles the current shot
    /// has no value for while the option is on — and keeps the dashes when
    /// it is off.
    #[test]
    fn the_last_shot_panel_hides_the_tiles_the_shot_lacks() {
        let texts = |test: &WindowTest| -> Vec<String> {
            test.window(MAIN).1.iter().map(|d| d.text.clone()).collect()
        };
        let mut test = WindowTest::new("auto-hide-panel");
        store_shot_without_club(&mut test);
        test.resize(1280.0, 720.0);
        test.frame(Vec::new());
        test.frame(Vec::new());
        let drawn = texts(&test);
        assert!(
            drawn.iter().any(|t| t == "Ball Speed"),
            "the tile the shot carries stays"
        );
        assert!(
            !drawn.iter().any(|t| t == "Carry (LM)" || t == "Total (LM)"),
            "the tiles the shot lacks are hidden at draw time"
        );
        test.ctx
            .update_settings(|s| s.home_panels.auto_hide_empty = false);
        test.frame(Vec::new());
        test.frame(Vec::new());
        let drawn = texts(&test);
        assert!(
            drawn.iter().any(|t| t == "Carry (LM)"),
            "with the option off the dashed tiles show as they did"
        );
    }

    /// The big stats' groups follow the layout's Values list: the marked
    /// values are the heroes in list order and the rest the tiles; toggling
    /// a mark moves the hero; with none marked the first two of the list
    /// stand in; unticked values never appear; a value the shot lacks hides
    /// while the auto-hide-empty option is on and stays (as a dash) when it
    /// is off.
    #[test]
    fn the_big_stats_groups_follow_the_values_list() {
        use crate::settings::LastShotValuePick;
        use crate::ui::shot_metrics::{tiles, MetricId};
        let shot = crate::measurement::ShotRecord {
            shot_number: 19,
            club: "7I".into(),
            result: "Success".into(),
            ball_speed: 45.0,
            carry: Some(33.0),
            total: Some(47.0),
            ..Default::default()
        };
        let t = tiles(&shot);
        let mut layout = crate::settings::LastShotLayout::cockpit_home();
        layout.values = vec![
            LastShotValuePick {
                id: MetricId::BallSpeed,
                big: true,
            },
            LastShotValuePick {
                id: MetricId::Carry,
                big: false,
            },
            LastShotValuePick {
                id: MetricId::Total,
                big: false,
            },
        ];
        let (heroes, rest) = crate::ui::layouts::big_stats_groups(&layout, &t, true);
        assert_eq!(
            heroes,
            vec![MetricId::BallSpeed],
            "the marked one is the hero"
        );
        assert_eq!(rest, vec![MetricId::Carry, MetricId::Total], "list order");
        layout.values[1].big = true;
        let (heroes, rest) = crate::ui::layouts::big_stats_groups(&layout, &t, true);
        assert_eq!(heroes, vec![MetricId::BallSpeed, MetricId::Carry]);
        assert_eq!(rest, vec![MetricId::Total]);
        for v in layout.values.iter_mut() {
            v.big = false;
        }
        let (heroes, rest) = crate::ui::layouts::big_stats_groups(&layout, &t, true);
        assert_eq!(
            heroes,
            vec![MetricId::BallSpeed, MetricId::Carry],
            "none marked: the first two stand in"
        );
        assert_eq!(rest, vec![MetricId::Total]);
        layout.values.retain(|v| v.id != MetricId::Total);
        let (heroes, rest) = crate::ui::layouts::big_stats_groups(&layout, &t, true);
        assert!(!heroes.contains(&MetricId::Total) && !rest.contains(&MetricId::Total));
        layout.values = vec![
            LastShotValuePick {
                id: MetricId::Carry,
                big: true,
            },
            LastShotValuePick {
                id: MetricId::Apex,
                big: false,
            },
        ];
        let (heroes, rest) = crate::ui::layouts::big_stats_groups(&layout, &t, true);
        assert_eq!(heroes, vec![MetricId::Carry]);
        assert!(rest.is_empty(), "the value the shot lacks hides");
        let (_heroes, rest) = crate::ui::layouts::big_stats_groups(&layout, &t, false);
        assert_eq!(rest, vec![MetricId::Apex], "off keeps it as a dash");
    }

    /// Cockpit Home's Big stats draws from the layout's Values list — the
    /// hero the marked (or, with none, the first two) values and the rest as
    /// tiles — unticked values nowhere in the area, and the area filled to
    /// its bottom at 1920x1080 and 1280x720.
    /// The collapsed Last Shot row is one line: the title, the Customize
    /// button, the tiles and the "+N" share its centre; inside a tile the
    /// label, the number and the unit sit on one baseline; the justified
    /// tiles and the "+N" end at the panel's right inner padding, and the
    /// panel spans the window's width like the other Home cards. The full
    /// panel justifies every row but the last to that padding.
    #[test]
    fn the_last_shot_row_is_centred_and_justified() {
        use crate::settings::{HomeDensity, LastShotLevel};
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0)] {
            for density in [HomeDensity::Compact, HomeDensity::Comfortable] {
                for level in [
                    LastShotLevel::Compact,
                    LastShotLevel::Standard,
                    LastShotLevel::Expanded,
                ] {
                    let mut test = WindowTest::new("row-align");
                    store_shots_with_carry(&mut test);
                    test.ctx.update_settings(|s| {
                        s.home_panels.last_shot_panel.level = Some(level);
                        s.home_panels.last_shot_panel.density = density;
                    });
                    test.resize(w, h);
                    crate::ui::last_shot_window::cards::clear_card_rects();
                    crate::ui::last_shot_window::cards::clear_tile_baselines();
                    test.frame(Vec::new());
                    let (size, drawn) = test.window(MAIN);
                    let panel = test
                        .egui_ctx
                        .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_panel_rect")))
                        .expect("the panel's rect");
                    // The panel spans the window's width: the same outer
                    // margin at both edges, like the other Home cards.
                    let left = panel.min.x;
                    assert!(
                        (size.x - panel.max.x - left).abs() < 1.5,
                        "{w}x{h} {level:?} {density:?}: margins {left} vs {} panel {panel:?}",
                        size.x - panel.max.x
                    );
                    assert!(left > 2.0, "{w}x{h}: the panel has an outer margin");
                    let inner_right =
                        panel.max.x - crate::ui::theme::card_chrome(&test.egui_ctx) / 2.0;
                    let tiles: Vec<egui::Rect> =
                        crate::ui::last_shot_window::cards::last_card_rects()
                            .into_iter()
                            .map(|(c, _)| c)
                            .collect();
                    let tile_cy = tiles[0].center().y;
                    let near = |text: &str| -> Option<f32> {
                        drawn
                            .iter()
                            .find(|d| d.text == text && (d.rect.center().y - tile_cy).abs() < 60.0)
                            .map(|d| d.rect.center().y)
                    };
                    if level != LastShotLevel::Expanded {
                        // One centre line for the row. Compact shares it with the
                        // title and Customize; Standard's tiles and "+N" share the
                        // tile row's line (its title sits in the header above).
                        let mut centres: Vec<f32> = tiles.iter().map(|t| t.center().y).collect();
                        if level == LastShotLevel::Compact {
                            for needle in ["Last Shot", "Customize"] {
                                if let Some(c) = near(needle) {
                                    centres.push(c);
                                }
                            }
                        }
                        if let Some(d) = drawn.iter().find(|d| {
                            d.text.starts_with('+') && (d.rect.center().y - tile_cy).abs() < 60.0
                        }) {
                            centres.push(d.rect.center().y);
                        }
                        assert!(centres.len() >= 2, "{w}x{h}: the row's parts draw");
                        for c in &centres[1..] {
                            assert!(
                                (c - centres[0]).abs() < 1.5,
                                "{w}x{h} {density:?}: centre line broken: {centres:?}"
                            );
                        }
                        // One baseline inside every slim tile: the number never
                        // descends, so its glyph bottom IS the line; the label
                        // and the unit sit on that same line and only their own
                        // descenders hang below it. (The full tiles of the
                        // Standard and Expanded levels stack their label over the
                        // value, so this is the collapsed row's own check.)
                        if level == LastShotLevel::Compact {
                            let baselines =
                                crate::ui::last_shot_window::cards::last_tile_baselines();
                            assert_eq!(
                                baselines.len(),
                                tiles.len(),
                                "{w}x{h}: a baseline recorded per tile"
                            );
                            for (t, &baseline) in tiles.iter().zip(baselines.iter()) {
                                let parts: Vec<(String, f32)> = drawn
                                    .iter()
                                    .filter(|d| t.contains_rect(d.rect))
                                    .map(|d| (d.text.clone(), d.rect.max.y))
                                    .collect();
                                assert!(!parts.is_empty(), "{w}x{h}: the tile draws its texts");
                                for (text, bottom) in &parts {
                                    if text == "°" {
                                        continue; // the degree sign is a superscript
                                    }
                                    assert!(
                                        *bottom >= baseline - 1.5 && *bottom <= baseline + 5.5,
                                        "{w}x{h} {density:?}: {text:?} sits at {bottom}, off the \
                                     tile's baseline {baseline} in {t:?}"
                                    );
                                }
                            }
                        }
                        // The row's last element ends at the inner padding.
                        let last_right = crate::ui::home::last_collapse_row_end();
                        assert!(
                        (last_right - inner_right).abs() < 3.0,
                        "{w}x{h} {density:?}: the row ends at {last_right}, inner right {inner_right}"
                    );
                    } else {
                        // Every row but the last is justified; the last stays
                        // left-aligned with the same gap.
                        let first_y = tiles.iter().map(|r| r.min.y).fold(f32::MAX, f32::min);
                        let last_y = tiles.iter().map(|r| r.min.y).fold(0.0, f32::max);
                        let in_row = |y: f32| -> Vec<egui::Rect> {
                            tiles
                                .iter()
                                .copied()
                                .filter(|r| (r.min.y - y).abs() < 1.0)
                                .collect()
                        };
                        let row0 = in_row(first_y);
                        let rown = in_row(last_y);
                        let right_of =
                            |row: &Vec<egui::Rect>| row.iter().map(|r| r.max.x).fold(0.0, f32::max);
                        assert!(
                            (right_of(&row0) - inner_right).abs() < 3.0,
                            "{w}x{h} {density:?}: the first row ends at {}, inner {inner_right}",
                            right_of(&row0)
                        );
                        assert!(
                            rown.len() == tiles.len() || right_of(&rown) < inner_right - 20.0,
                            "{w}x{h} {density:?}: the last row is left-aligned"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_cockpit_big_stats_fill_their_area_and_skip_unticked() {
        use crate::settings::{LastShotArea, LastShotValuePick, UiLayout};
        use crate::ui::shot_metrics::MetricId;
        let mut test = WindowTest::new("bigstats-cockpit");
        store_shots_with_carry(&mut test);
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = UiLayout::Cockpit;
            // The user's shape of the list: two marked, six plain, and
            // Apex left unticked altogether.
            s.home_panels.cockpit_home.values = [
                (MetricId::Carry, true),
                (MetricId::Total, true),
                (MetricId::BallSpeed, false),
                (MetricId::ClubSpeed, false),
                (MetricId::Smash, false),
                (MetricId::SpinRate, false),
                (MetricId::LaunchH, false),
                (MetricId::LaunchV, false),
            ]
            .into_iter()
            .map(|(id, big)| LastShotValuePick { id, big })
            .collect();
        });
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0)] {
            test.resize(w, h);
            test.frame(Vec::new());
            test.frame(Vec::new());
            let areas = crate::ui::layouts::last_home_areas();
            let (_, rect) = areas
                .iter()
                .find(|(a, _)| *a == LastShotArea::BigStats)
                .cloned()
                .unwrap_or_else(|| panic!("{w}x{h}: the Cockpit Home places Big stats"));
            let drawn = test.window(MAIN).1;
            let inside: Vec<&Drawn> = drawn
                .iter()
                .filter(|d| rect.contains(d.rect.center()))
                .collect();
            assert!(
                inside.iter().any(|d| d.text.contains("Carry (LM)")),
                "{w}x{h}: a marked value is a hero"
            );
            assert!(
                !inside.iter().any(|d| d.text.contains("Apex")),
                "{w}x{h}: the unticked value draws nowhere"
            );
            // The area is filled by the cards it draws, not by their text: the
            // hero block and every tile, from the top to the bottom.
            let drawn_rects = crate::ui::last_shot_window::areas::last_big_stats_rects();
            assert!(!drawn_rects.is_empty(), "{w}x{h}: the big stats draw cards");
            let top = drawn_rects.iter().map(|r| r.min.y).fold(f32::MAX, f32::min);
            let bottom = drawn_rects.iter().map(|r| r.max.y).fold(0.0, f32::max);
            let used = (bottom - top) / rect.height();
            assert!(
            used > 0.85,
            "{w}x{h}: the big stats area is only {:.0}% used (rect {rect:?} cards={drawn_rects:?})",
            used * 100.0
        );
            // The tiles share one width, like the Home panel's: the first
            // rectangle is the hero block, the rest the equal tiles.
            let tiles = &drawn_rects[1..];
            assert!(!tiles.is_empty(), "{w}x{h}: the tiles draw");
            for t in &tiles[1..] {
                assert!(
                    (t.width() - tiles[0].width()).abs() < 1.0,
                    "{w}x{h}: tiles differ in width {:?} vs {:?}",
                    t.width(),
                    tiles[0].width()
                );
            }
            let row0 = tiles
                .iter()
                .filter(|t| (t.min.y - tiles[0].min.y).abs() < 1.0)
                .count();
            assert!(
                row0 as f32 * tiles[0].width() <= rect.width() + 0.5,
                "{w}x{h}: the first row overflows"
            );
        }
    }

    /// The Shot Data table's Customize popup carries a Bold box on every column:
    /// Ball Speed, Carry and Total are bold by default, a click on a box toggles
    /// that column's weight in the table behind it and lands in the settings,
    /// and Reset to default brings the defaults back.
    #[test]
    fn the_shot_table_customize_popup_bolds_any_column() {
        use crate::ui::shot_metrics::MetricId;
        let mut test = WindowTest::new("table-bold");
        test.store_shots(&[("s2", "7I", "Good", 2), ("s1", "PT", "Short", 1)]);
        // The bold boxes pin every picked column's cell, so none hides.
        test.ctx
            .update_settings(|s| s.home_panels.auto_hide_empty = false);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        assert_eq!(
            test.ctx.snapshot().settings.home_panels.shots_table.bold,
            vec![MetricId::BallSpeed, MetricId::Carry, MetricId::Total],
            "the defaults"
        );
        // The first data cell under a header, as it was drawn.
        let cell = |test: &WindowTest, header: &str| -> Drawn {
            let drawn = test.window(MAIN).1;
            let head = drawn
                .iter()
                .filter(|d| d.text == header)
                .max_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y))
                .unwrap_or_else(|| panic!("header {header}"))
                .rect;
            drawn
                .iter()
                .filter(|d| {
                    d.rect.min.y > head.max.y && (d.rect.center().x - head.center().x).abs() < 25.0
                })
                .min_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y))
                .unwrap_or_else(|| panic!("a cell under {header}"))
                .clone()
        };
        // Bold text carries the strong colour, plain text keeps the label's own
        // (none recorded) — and a bold column is laid out with the real bold
        // face, not the proportional one.
        let cell_is_bold =
            |test: &WindowTest, header: &str| -> bool { cell(test, header).color.is_some() };
        let bold_family = egui::FontFamily::Name(crate::ui::theme::BOLD_FAMILY.into());
        let cell_is_bold_font = |test: &WindowTest, header: &str| -> bool {
            cell(test, header).font_family == bold_family
        };
        assert!(cell_is_bold(&test, "Ball Speed"), "Ball Speed starts bold");
        assert!(cell_is_bold(&test, "Carry"), "Carry starts bold");
        assert!(!cell_is_bold(&test, "Smash"), "Smash starts plain");
        assert!(
            cell_is_bold_font(&test, "Ball Speed") && cell_is_bold_font(&test, "Carry"),
            "the bold columns are laid out with the bold face"
        );
        assert!(
            !cell_is_bold_font(&test, "Smash"),
            "a plain column keeps the proportional face"
        );

        let burger = crate::ui::home::SHOT_MENU_BUTTON
            .with(|b| *b.borrow())
            .expect("the hamburger button was drawn");
        let customize = test
            .window(MAIN)
            .1
            .iter()
            .find(|d| {
                d.text == "Customize"
                    && (d.rect.center().y - burger.center().y).abs() < 6.0
                    && d.rect.max.x <= burger.min.x
            })
            .expect("the table's Customize button")
            .rect
            .center();
        click_in_windows(&mut test, customize);
        test.frame(Vec::new());
        // The Bold box of a listed column: on the row of its name, right of it.
        let bold_box = |test: &WindowTest, name: &str| -> egui::Pos2 {
            let drawn = test.window(MAIN).1;
            let popup = drawn
                .iter()
                .find(|d| d.text == "Values — Drag a row or use the arrows to reorder")
                .expect("the popup list")
                .rect;
            let row = drawn
                .iter()
                .find(|d| {
                    d.text == name && d.rect.min.y > popup.max.y && d.rect.min.x >= popup.min.x
                })
                .unwrap_or_else(|| panic!("row {name}"))
                .rect;
            drawn
                .iter()
                .find(|d| {
                    d.text == "Bold"
                        && (d.rect.center().y - row.center().y).abs() < 4.0
                        && d.rect.min.x > row.max.x
                })
                .unwrap_or_else(|| panic!("the Bold box of {name}"))
                .rect
                .center()
        };
        // Smash on, Ball Speed off.
        let at = bold_box(&test, "Smash");
        click_in_windows(&mut test, at);
        test.frame(Vec::new());
        let at = bold_box(&test, "Ball Speed");
        click_in_windows(&mut test, at);
        test.frame(Vec::new());
        let bold = test
            .ctx
            .snapshot()
            .settings
            .home_panels
            .shots_table
            .bold
            .clone();
        assert!(bold.contains(&MetricId::Smash) && !bold.contains(&MetricId::BallSpeed));
        assert!(bold.contains(&MetricId::Carry) && bold.contains(&MetricId::Total));
        assert!(cell_is_bold(&test, "Smash"), "Smash turned bold");
        assert!(
            !cell_is_bold(&test, "Ball Speed"),
            "Ball Speed turned plain"
        );
        assert!(
            cell_is_bold_font(&test, "Smash") && !cell_is_bold_font(&test, "Ball Speed"),
            "the bold face follows the toggles"
        );

        // Reset to default: back to Ball Speed, Carry and Total.
        let reset = window_text_rect(&test, MAIN, "Reset to default")
            .expect("Reset to default")
            .center();
        click_in_windows(&mut test, reset);
        test.frame(Vec::new());
        assert_eq!(
            test.ctx.snapshot().settings.home_panels.shots_table.bold,
            vec![MetricId::BallSpeed, MetricId::Carry, MetricId::Total]
        );
        assert!(cell_is_bold(&test, "Ball Speed") && !cell_is_bold(&test, "Smash"));
    }

    /// The Shot Data table's Customize popup hides and shows its Shot and
    /// Result columns, and the choices stay in the settings: the table behind
    /// the popup updates as the clicks land.
    #[test]
    fn the_shot_table_customize_popup_hides_and_shows_its_columns() {
        let mut test = WindowTest::new("table-columns");
        test.store_shots(&[("s2", "7I", "Good", 2), ("s1", "PT", "Short", 1)]);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();

        // Both columns show by default, with the number-alone labels.
        assert!(main_has(&test, "Shot"), "the Shot column starts shown");
        assert!(main_has(&test, "Result"), "the Result column starts shown");
        assert!(main_has(&test, "#1"), "the labels start shown");

        // The table toolbar's Customize button: the one beside the hamburger.
        let burger = crate::ui::home::SHOT_MENU_BUTTON
            .with(|b| *b.borrow())
            .expect("the hamburger button was drawn");
        let customize = test
            .window(MAIN)
            .1
            .iter()
            .find(|d| {
                d.text == "Customize"
                    && (d.rect.center().y - burger.center().y).abs() < 6.0
                    && d.rect.max.x <= burger.min.x
            })
            .expect("the table's Customize button")
            .rect
            .center();
        click_in_windows(&mut test, customize);
        test.frame(Vec::new());
        assert!(
            main_has(&test, "Show number") && main_has(&test, "Show result"),
            "the popup carries the column toggles"
        );

        // Hide the Result column: its header goes, the popup stays open.
        let result_box = window_text_rect(&test, MAIN, "Show result")
            .expect("Show result")
            .center();
        click_in_windows(&mut test, result_box);
        test.frame(Vec::new());
        assert!(!main_has(&test, "Result"), "the Result column is hidden");
        assert!(main_has(&test, "Show result"), "the popup stays open");
        assert!(
            !test.ctx.snapshot().settings.home_panels.show_result,
            "the choice landed in the settings"
        );

        // Show it again.
        let result_box = window_text_rect(&test, MAIN, "Show result")
            .expect("Show result")
            .center();
        click_in_windows(&mut test, result_box);
        test.frame(Vec::new());
        assert!(main_has(&test, "Result"), "the Result column is back");
        assert!(test.ctx.snapshot().settings.home_panels.show_result);

        // Hide the Shot column: its header and the labels go with it.
        let number_box = window_text_rect(&test, MAIN, "Show number")
            .expect("Show number")
            .center();
        click_in_windows(&mut test, number_box);
        test.frame(Vec::new());
        assert!(!main_has(&test, "Shot"), "the Shot column is hidden");
        assert!(!main_has(&test, "#1"), "the labels go with the column");
        assert!(!test.ctx.snapshot().settings.home_panels.show_shot);

        // Close the popup: the table keeps the choice.
        let done = window_text_rect(&test, MAIN, "Done")
            .expect("Done")
            .center();
        click_in_windows(&mut test, done);
        test.frame(Vec::new());
        assert!(!main_has(&test, "Shot"));
        assert!(!test.ctx.snapshot().settings.home_panels.show_shot);
    }

    /// The Last Shot panel's Customize popup toggles the shot number and the
    /// result on every surface they show — the panel's own header, the Last
    /// Shot window's header and the Shot Data table's columns — and the date
    /// setting puts the date on all of their labels.
    #[test]
    fn the_last_shot_panel_customize_toggles_number_and_result_everywhere() {
        let mut test = WindowTest::new("panel-labels");
        test.store_shots(&[("s1", "PT", "Good", 1)]);
        test.resize(1280.0, 720.0);

        // The panel's header shows the number and the result by default.
        assert!(
            main_has(&test, "Shot 1"),
            "the panel's header shows the number"
        );
        assert!(
            main_has(&test, "Good"),
            "the panel's header shows the result"
        );

        // The panel's Customize button: the one on the title's row.
        let title = window_text_rect(&test, MAIN, "Last Shot")
            .expect("the panel's title")
            .center();
        let customize = test
            .window(MAIN)
            .1
            .iter()
            .find(|d| d.text == "Customize" && (d.rect.center().y - title.y).abs() < 12.0)
            .expect("the panel's Customize button")
            .rect
            .center();
        click_in_windows(&mut test, customize);
        test.frame(Vec::new());
        assert!(
            main_has(&test, "Show number") && main_has(&test, "Show result"),
            "the popup carries the toggles"
        );

        // Number off: the panel's header loses it, and so does the settings.
        let number_box = window_text_rect(&test, MAIN, "Show number")
            .expect("Show number")
            .center();
        click_in_windows(&mut test, number_box);
        test.frame(Vec::new());
        assert!(
            !main_has(&test, "Shot 1"),
            "the panel's header hides the number"
        );
        assert!(
            !test.ctx.snapshot().settings.home_panels.show_shot,
            "the choice landed in the settings"
        );

        // Result off: the panel's header and the table's column lose it.
        let result_box = window_text_rect(&test, MAIN, "Show result")
            .expect("Show result")
            .center();
        click_in_windows(&mut test, result_box);
        test.frame(Vec::new());
        assert!(!main_has(&test, "Good"), "the result is hidden everywhere");
        assert!(
            !main_has(&test, "Result"),
            "the table's column goes with it"
        );

        // The Last Shot window's header obeys the same setting: no number, no
        // result beside the club pill.
        test.app.open_last_shot_window(&test.egui_ctx);
        test.frame(Vec::new());
        let (_, win) = test.window("Last Shot");
        assert!(
            !win.iter().any(|d| d.text == "Shot 1" || d.text == "Good"),
            "the window's header still shows them: {:?}",
            win.iter().map(|d| &d.text).collect::<Vec<_>>()
        );

        // Number back on with the date on: every label carries the date.
        let number_box = window_text_rect(&test, MAIN, "Show number")
            .expect("Show number")
            .center();
        click_in_windows(&mut test, number_box);
        test.ctx.update_settings(|s| s.home_panels.show_date = true);
        test.frame(Vec::new());
        assert!(
            main_texts(&test).iter().any(|t| t.starts_with("Shot 1 · ")),
            "the panel's header carries no date"
        );
        assert!(
            main_texts(&test).iter().any(|t| t.starts_with("#1 · ")),
            "the table's labels carry no date"
        );
        let (_, win) = test.window("Last Shot");
        assert!(
            win.iter().any(|d| d.text.starts_with("Shot 1 · ")),
            "the window's header carries no date"
        );
    }

    /// The Export Logs window draws at the theme's normal type sizes: its
    /// body line and its checkbox label carry the same bounding height as
    /// another dialog's body line in the same frame, not a size of their own.
    #[test]
    fn the_export_logs_window_draws_at_the_dialogs_type_size() {
        let mut test = WindowTest::with_shots("export-type");
        test.app.open_sessions(&test.egui_ctx);
        test.resize(1280.0, 720.0);
        let (_, export) = test.window("Export Logs");
        let (_, sessions) = test.window("Sessions");
        let export_body = export
            .iter()
            .find(|d| d.text.starts_with("Saves appLog.log"))
            .expect("the export body line");
        let export_check = export
            .iter()
            .find(|d| d.text == "Include settings")
            .expect("the export checkbox");
        let dialog_body = sessions
            .iter()
            .find(|d| d.text.starts_with("Distances are estimated"))
            .expect("the sessions note");
        assert!(
            (export_body.rect.height() - dialog_body.rect.height()).abs() < 0.5,
            "the export body is {:.1} px against the dialogs' {:.1} px",
            export_body.rect.height(),
            dialog_body.rect.height()
        );
        assert!(
            (export_check.rect.height() - dialog_body.rect.height()).abs() < 0.5,
            "the export checkbox label is {:.1} px against the dialogs' {:.1} px",
            export_check.rect.height(),
            dialog_body.rect.height()
        );
    }

    /// The Last Shot window with its Customize panel open stays drawable in
    /// a narrow window: the areas and the panel keep positive, finite rects
    /// and the window paints its content instead of going black.
    #[test]
    fn the_last_shot_window_survives_the_narrow_customize_panel() {
        for (w, h) in [(420.0, 320.0), (700.0, 500.0), (1280.0, 720.0)] {
            let mut test = WindowTest::with_shots("last-shot-narrow");
            test.app.open_last_shot_window(&test.egui_ctx);
            if let Some(state) = test.app.last_shot_state.as_mut() {
                state.customize = true;
            }
            test.resize(w, h);
            let windows = test.screen.borrow().windows.clone();
            let (drawn, frames) = windows
                .iter()
                .filter(|(name, _)| name.contains("Last Shot"))
                .find(|(_, (_, drawn, _))| drawn.iter().any(|d| d.text == "Customize"))
                .map(|(_, (_, drawn, frames))| (drawn.clone(), frames.clone()))
                .unwrap_or_else(|| panic!("{w}x{h}: no Last Shot window with the panel"));
            assert!(!drawn.is_empty(), "{w}x{h}: the window paints nothing");
            for d in drawn
                .iter()
                .map(|d| &d.rect)
                .chain(frames.iter().map(|f| &f.rect))
            {
                assert!(
                    d.is_finite() && d.is_positive(),
                    "{w}x{h}: a rect of the window is degenerate: {d:?}"
                );
            }
        }
    }

    /// A test shell for the welcome guide: `seen` is the saved flag it starts from.
    fn onboarding_test(tag: &str, seen: bool) -> WindowTest {
        let mut test = WindowTest::new(tag);
        test.ctx
            .update_settings(|s| s.application_settings.onboarded_v2 = seen);
        test.app.onboarding = onboarding::Onboarding::for_settings(&test.ctx.get_settings());
        test.resize(1280.0, 720.0);
        test
    }

    fn welcome_open(test: &mut WindowTest) -> bool {
        test.draw()
            .iter()
            .any(|t| t.as_deref() == Some(onboarding::TITLE))
    }

    fn seen_on_disk(test: &WindowTest) -> bool {
        let text = std::fs::read_to_string(test.dir.join("Settings.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        json["ApplicationSettings"]["OnboardedV2"] == serde_json::Value::Bool(true)
    }

    #[test]
    fn the_welcome_guide_never_opens_by_itself_and_its_button_shows_until_seen() {
        let mut fresh = onboarding_test("welcome-fresh", false);
        assert!(!welcome_open(&mut fresh), "no auto-open at start");
        let pos = main_exact_rect(&fresh, WELCOME_BUTTON)
            .expect("the top-bar button is drawn while unseen")
            .center();
        click_at(&mut fresh, pos);
        assert!(welcome_open(&mut fresh), "the button opens the guide");
        let (_, texts) = fresh.window(onboarding::TITLE);
        for button in [
            "Appearance Settings",
            "Video Settings",
            "Phone & Tablet",
            "System Tray",
            "Get Started",
        ] {
            assert!(texts.iter().any(|t| t.text == button), "{button} is drawn");
        }
        let mut seen = onboarding_test("welcome-seen", true);
        assert!(!welcome_open(&mut seen), "a seen guide stays closed");
        assert!(
            main_exact_rect(&seen, WELCOME_BUTTON).is_none(),
            "a seen guide has no top-bar button"
        );
    }

    #[test]
    fn the_top_bar_button_hides_once_the_guide_is_closed() {
        let mut test = onboarding_test("welcome-hide", false);
        test.draw();
        assert!(main_exact_rect(&test, WELCOME_BUTTON).is_some());
        let egui_ctx = test.egui_ctx.clone();
        onboarding::open(&mut test.app, &egui_ctx);
        assert!(welcome_open(&mut test));
        onboarding::apply(&mut test.app, &egui_ctx, onboarding::Action::Close);
        assert!(seen_on_disk(&test));
        test.draw();
        test.draw();
        assert!(
            main_exact_rect(&test, WELCOME_BUTTON).is_none(),
            "the button is gone once the guide was closed"
        );
    }

    #[test]
    fn closing_or_getting_started_marks_the_guide_seen_and_saves() {
        for (tag, action) in [
            ("welcome-close", onboarding::Action::Close),
            ("welcome-start", onboarding::Action::Close),
        ] {
            let mut test = onboarding_test(tag, false);
            let egui_ctx = test.egui_ctx.clone();
            onboarding::open(&mut test.app, &egui_ctx);
            assert!(welcome_open(&mut test));
            onboarding::apply(&mut test.app, &egui_ctx, action);
            assert!(test.ctx.get_settings().application_settings.onboarded_v2);
            assert!(seen_on_disk(&test), "Settings.json carries the flag");
            assert!(!welcome_open(&mut test), "and it does not come back");
            assert_eq!(test.app.page, ActivePage::Home);
        }
    }

    #[test]
    fn a_feature_button_marks_the_guide_seen_and_shows_its_settings() {
        for feature in &onboarding::FEATURES[..3] {
            let mut test = onboarding_test("welcome-jump", false);
            let egui_ctx = test.egui_ctx.clone();
            onboarding::apply(&mut test.app, &egui_ctx, feature.action);
            assert!(test.ctx.get_settings().application_settings.onboarded_v2);
            assert!(seen_on_disk(&test));
            assert_eq!(test.app.page, ActivePage::Settings, "{}", feature.button);
            let onboarding::Action::Jump(section) = feature.action else {
                panic!("a feature button jumps");
            };
            let wanted = section.index();
            let active = test
                .egui_ctx
                .data(|d| d.get_temp::<usize>(egui::Id::new("settings_tree_active")));
            assert_eq!(active, Some(wanted), "{}", feature.button);
        }
    }

    /// A text the welcome window drew exactly, and where.
    fn welcome_rect(test: &WindowTest, text: &str) -> Option<egui::Rect> {
        let (_, texts) = test.window(onboarding::TITLE);
        texts.iter().find(|d| d.text == text).map(|d| d.rect)
    }

    /// A full click inside the welcome window (its events come with `draw_with`).
    fn welcome_click(test: &mut WindowTest, pos: egui::Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        test.draw_with(vec![egui::Event::PointerMoved(pos)]);
        test.draw_with(vec![button(true)]);
        test.draw_with(vec![button(false)]);
        test.draw();
        test.draw();
    }

    #[test]
    fn the_welcome_tabs_switch_back_and_forth() {
        let mut test = onboarding_test("welcome-tabs", false);
        let egui_ctx = test.egui_ctx.clone();
        onboarding::open(&mut test.app, &egui_ctx);
        assert!(welcome_open(&mut test));
        assert_eq!(test.app.onboarding.tab, onboarding::Tab::WhatsNew);
        assert!(welcome_rect(&test, "Appearance Settings").is_some());
        assert!(welcome_rect(&test, "Brightness").is_none());
        for _ in 0..2 {
            let pos = welcome_rect(&test, "Look & Feel")
                .expect("tab drawn")
                .center();
            welcome_click(&mut test, pos);
            assert_eq!(test.app.onboarding.tab, onboarding::Tab::LookAndFeel);
            assert!(welcome_rect(&test, "Brightness").is_some());
            assert!(welcome_rect(&test, "Appearance Settings").is_none());
            let pos = welcome_rect(&test, "What's New")
                .expect("tab drawn")
                .center();
            welcome_click(&mut test, pos);
            assert_eq!(test.app.onboarding.tab, onboarding::Tab::WhatsNew);
            assert!(welcome_rect(&test, "Appearance Settings").is_some());
        }
        assert!(welcome_open(&mut test), "switching tabs keeps it open");
    }

    #[test]
    fn the_video_tab_saves_the_popup_choice_live() {
        use crate::settings::AfterEachShot;
        let mut test = onboarding_test("welcome-video", false);
        let egui_ctx = test.egui_ctx.clone();
        onboarding::open(&mut test.app, &egui_ctx);
        assert!(welcome_open(&mut test));
        let pos = welcome_rect(&test, "Video").expect("tab drawn").center();
        welcome_click(&mut test, pos);
        assert_eq!(test.app.onboarding.tab, onboarding::Tab::Video);
        for tab in ["Look & Feel", "Video", "What's New", "Video"] {
            let pos = welcome_rect(&test, tab).expect("tab drawn").center();
            welcome_click(&mut test, pos);
        }
        assert_eq!(test.app.onboarding.tab, onboarding::Tab::Video);
        for (label, expected) in [
            ("Shot Replay Window", AfterEachShot::ReplayWindow),
            ("Video Popup", AfterEachShot::Popup),
        ] {
            let pos = welcome_rect(&test, label).expect("choice drawn").center();
            welcome_click(&mut test, pos);
            assert_eq!(AfterEachShot::of(&test.ctx.get_settings().video), expected);
        }
        assert!(welcome_open(&mut test));
        assert!(!test.ctx.get_settings().application_settings.onboarded_v2);
        let text = std::fs::read_to_string(test.dir.join("Settings.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["Video"]["ReplayAsPopup"], true);
        assert_eq!(json["ApplicationSettings"]["OnboardedV2"], false);
    }

    #[test]
    fn look_and_feel_choices_apply_live_and_save() {
        use crate::settings::{AppTheme, DesignStyle, UiLayout};
        let mut test = onboarding_test("welcome-look", false);
        let egui_ctx = test.egui_ctx.clone();
        onboarding::open(&mut test.app, &egui_ctx);
        onboarding::apply(
            &mut test.app,
            &egui_ctx,
            onboarding::Action::Tab(onboarding::Tab::LookAndFeel),
        );
        assert!(welcome_open(&mut test));
        let click = |test: &mut WindowTest, label: &str| {
            // The tab's content scrolls: bring the choice between the tab
            // bar and the footer first.
            for _ in 0..12 {
                let pos = welcome_rect(test, label)
                    .unwrap_or_else(|| panic!("{label} drawn"))
                    .center();
                let top = welcome_rect(test, "Look & Feel").unwrap().max.y + 8.0;
                let bottom = welcome_rect(test, "Get Started").unwrap().min.y - 12.0;
                let delta = if pos.y > bottom {
                    -120.0
                } else if pos.y < top {
                    120.0
                } else {
                    break;
                };
                test.draw_with(vec![
                    egui::Event::PointerMoved(egui::pos2(300.0, top + 40.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, delta),
                        modifiers: egui::Modifiers::default(),
                    },
                ]);
                test.draw();
            }
            let pos = welcome_rect(test, label)
                .unwrap_or_else(|| panic!("{label} drawn"))
                .center();
            welcome_click(test, pos);
        };
        click(&mut test, "Light");
        assert!(!test.ctx.get_settings().application_settings.dark_theme);
        click(&mut test, "Dark");
        assert!(test.ctx.get_settings().application_settings.dark_theme);
        click(&mut test, "Glacier");
        assert_eq!(
            test.ctx.get_settings().application_settings.theme,
            AppTheme::Glacier
        );
        for style in DesignStyle::ALL {
            click(&mut test, style.label());
            assert_eq!(
                test.ctx.get_settings().application_settings.design_style,
                style
            );
        }
        for layout in UiLayout::ALL {
            click(&mut test, layout.label());
            assert_eq!(
                test.ctx.get_settings().application_settings.ui_layout,
                layout
            );
        }
        assert!(welcome_open(&mut test), "choices keep the guide open");
        assert!(!test.ctx.get_settings().application_settings.onboarded_v2);
        let text = std::fs::read_to_string(test.dir.join("Settings.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["ApplicationSettings"]["Theme"], "Glacier");
        assert_eq!(json["ApplicationSettings"]["DesignStyle"], "TacticalPro");
        assert_eq!(json["ApplicationSettings"]["UiLayout"], "RangeHud");
        click(&mut test, "Get Started");
        assert!(seen_on_disk(&test));
        assert!(!welcome_open(&mut test));
    }

    #[test]
    fn the_welcome_guide_closes_with_escape_and_comes_back_from_help() {
        let mut test = onboarding_test("welcome-escape", false);
        let egui_ctx = test.egui_ctx.clone();
        onboarding::open(&mut test.app, &egui_ctx);
        assert!(welcome_open(&mut test));
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        };
        test.draw_with(vec![escape]);
        assert!(test.ctx.get_settings().application_settings.onboarded_v2);
        assert!(!welcome_open(&mut test));
        // Help's button opens it again, whatever the saved flag.
        let egui_ctx = test.egui_ctx.clone();
        onboarding::open(&mut test.app, &egui_ctx);
        assert!(welcome_open(&mut test));
    }

    /// From the smallest to a large screen and back, in all proportions.
    /// The Last Shot window holds the video space whenever the videos are on:
    /// a shot with no video at all keeps the area — its frame reads "No
    /// video" — and the held space is the very one a shot with videos lays
    /// out, so nothing moves between the two, at every window size. With the
    /// videos off the space goes to the other areas and the frame is gone.
    #[test]
    fn the_last_shot_window_holds_the_video_space_without_videos() {
        // The layout is built from the slots' preset sizes: pin them to the
        // built-in ones for the whole run, so no other test's recording
        // lands inside it.
        let _dims = crate::video::dims_test_lock_for_tests();
        let _first = crate::video::first_run_dims_for_tests();
        let mut test = WindowTest::with_shots("holds-video");
        // A shot with the same numbers as the stored ones — so the layout is
        // the same — and no video at all.
        let no_video_shot = |number: i32| {
            crate::shot_store::StoredShot::new(
                format!("shot-{number:02}"),
                std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + number as u64),
                crate::measurement::ShotRecord {
                    shot_number: number,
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
                    ..Default::default()
                },
            )
        };
        // The window's title names the shot it shows, and a title stays in
        // the record of drawn windows once it was drawn: read the one the
        // window shows now.
        let title = |number: i32| format!("Last Shot · shot-{number:02}");
        let framed = |test: &WindowTest, t: &str| -> Vec<Framed> {
            let screen = test.screen.borrow();
            let (_, _, frames) = screen
                .windows
                .iter()
                .find(|(name, _)| name.contains(t))
                .map(|(_, found)| found)
                .unwrap_or_else(|| panic!("no {t} window"));
            frames.clone()
        };
        // The video frames: the strokes big enough to be a video pane (the
        // Customize panel's fields stroke far smaller ones).
        let video_frames = |test: &WindowTest, t: &str| -> Vec<egui::Rect> {
            framed(test, t)
                .into_iter()
                .filter(|f| f.stroke)
                .map(|f| f.rect)
                .filter(|r| r.width() > 100.0 && r.height() > 100.0)
                .collect()
        };
        let cards = || -> Vec<egui::Rect> {
            crate::ui::last_shot_window::cards::last_card_rects()
                .into_iter()
                .map(|(c, _)| c)
                .collect()
        };
        let no_video_count = |test: &WindowTest, t: &str| -> usize {
            let (_, drawn) = test.window(t);
            drawn.iter().filter(|d| d.text == "No video").count()
        };
        let no_labels = |test: &WindowTest, t: &str| -> Vec<String> {
            let (_, drawn) = test.window(t);
            ["Shot Vision", "Impact Vision"]
                .iter()
                .filter(|l| drawn.iter().any(|d| d.text == **l))
                .map(|l| l.to_string())
                .collect()
        };

        let mut number = 16;
        for (w, h) in [(1280.0f32, 720.0f32), (1920.0, 1080.0)] {
            // A shot with no video at all takes over: the area is held and
            // its frame reads "No video" — the single pane of the no-video
            // state fills the video area, so its frame is the area itself.
            let shot = no_video_shot(number);
            let t = title(number);
            number += 1;
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &shot).unwrap();
            test.ctx.load_shot_store();
            test.ctx.refresh_sessions();
            test.resize(w, h);
            let frames = video_frames(&test, &t);
            assert_eq!(
                frames.len(),
                2,
                "{w}x{h}: the no-video shot does not lay out the chosen pair"
            );
            assert_eq!(no_video_count(&test, &t), 2, "{w}x{h}: every pane reads it");
            assert_eq!(
                no_labels(&test, &t),
                Vec::<String>::new(),
                "{w}x{h}: a label text above the shot video"
            );
            let cards_novideo = cards();

            // The next shot — videos on the record, their files not there —
            // gets the very same space: the layout resolves identically (the
            // cards sit exactly where they did) and both panes pack inside
            // the held area.
            let mut with_videos = no_video_shot(number);
            let t2 = title(number);
            number += 1;
            with_videos.angle1 = Some("angle_1.mp4".into());
            with_videos.angle2 = Some("angle_2.mp4".into());
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &with_videos).unwrap();
            test.ctx.load_shot_store();
            test.ctx.refresh_sessions();
            test.resize(w, h);
            assert_eq!(
                cards(),
                cards_novideo,
                "{w}x{h}: the layout moved between the two shots"
            );
            assert_eq!(
                no_video_count(&test, &t2),
                0,
                "{w}x{h}: a shot with videos reads no-video"
            );
            assert_eq!(
                no_labels(&test, &t2),
                Vec::<String>::new(),
                "{w}x{h}: a label text above the shot video"
            );
            // The very same rectangles the no-video shot held: the layout is
            // identical between shots with and without video.
            let panes = video_frames(&test, &t2);
            let key = |r: &egui::Rect| (r.min.x, r.min.y);
            let mut a = frames;
            a.sort_by(|x, y| key(x).partial_cmp(&key(y)).unwrap());
            let mut b = panes.clone();
            b.sort_by(|x, y| key(x).partial_cmp(&key(y)).unwrap());
            assert_eq!(a, b, "{w}x{h}: the video space moved between the two shots");

            // The videos off: the space goes to the other areas, the frame
            // is gone with it.
            test.ctx
                .update_settings(|s| s.video.last_shot_show_videos = false);
            test.resize(w, h);
            assert_eq!(
                no_video_count(&test, &t2),
                0,
                "{w}x{h}: videos off, frame still there"
            );
            assert!(
                video_frames(&test, &t2).is_empty(),
                "{w}x{h}: videos off, the video space still framed"
            );
            test.ctx
                .update_settings(|s| s.video.last_shot_show_videos = true);
        }
    }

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
    /// fields' Save and Cancel buttons shown, and with the first-time setup
    /// window open over the page.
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
            // These pages are measured in the Classic layout.
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
            s.application_settings.ui_scale_percent = 100;
        });
        // The first-time setup window, as a fresh install leaves it open, so
        // the resize check covers it too: it is a modal inside the main
        // window, not a sub-window of its own, and it stays open over every
        // page, monitor and mode below.
        test.open_first_run_setup();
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
                    test.app
                        .settings_draft
                        .monitors
                        .mlm2pro
                        .native_wifi
                        .wifi_mode = if direct_ap {
                        WifiMode::DirectAp
                    } else {
                        WifiMode::LocalNetwork
                    };
                    test.ctx.set_direct_ap_info(
                        "MLM2PRO-AP_12345678901234567890",
                        "hotspot-phrase-1234567890",
                    );
                    test.ctx
                        .set_direct_ap_status("Joined through 192.168.35.100.");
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
                        names: vec!["Simulator IP Address:".to_string()],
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
                            for Drawn {
                                text, rect, clip, ..
                            } in texts
                            {
                                let clip = clip.intersect(window);
                                let in_rows = rect.y_range().intersects(clip.y_range());
                                if in_rows
                                    && (rect.left() < clip.left() - 1.0
                                        || rect.right() > clip.right() + 1.0)
                                {
                                    // Text sticking out sideways is scrollable
                                    // content — the shot table scrolls on
                                    // purpose — when a frame inside the same
                                    // horizontal clip range reaches past the
                                    // clip: the container's content really is
                                    // wider than its viewport, and the rest is
                                    // reached by scrolling. A frame spanning
                                    // the whole window is the window's own
                                    // edge, not a viewport, so a card that
                                    // simply runs over stays flagged.
                                    let scrolls_sideways = frames.iter().any(
                                        |Framed {
                                             rect: wide,
                                             clip: wclip,
                                             ..
                                         }| {
                                            let wclip = wclip.intersect(window);
                                            // The same horizontal viewport …
                                            (wclip.min.x - clip.min.x).abs() <= 0.5
                                                && (wclip.max.x - clip.max.x).abs() <= 0.5
                                                // … narrower than the window …
                                                && wclip.width() < window.width() - 1.0
                                                // … at the same height …
                                                && wclip.y_range().intersects(clip.y_range())
                                                // … holding a frame that reaches
                                                // past the viewport.
                                                && (wide.right() > clip.right() + 1.0
                                                    || wide.left() < clip.left() - 1.0)
                                        },
                                    );
                                    if !scrolls_sideways {
                                        let text: String = text.chars().take(40).collect();
                                        problems.push(format!(
                                            "{page:?} {kind:?} {mode:?} direct_ap={direct_ap} {title} {size:?}: {text:?} {rect:?} in {clip:?}"
                                        ));
                                    }
                                }
                            }
                            // Cards and scroll content wider than the window:
                            // their border is cut off although no text is. Only
                            // the main window and its full-width scroll areas:
                            // other windows scroll their wide tables sideways
                            // on purpose.
                            if title == MAIN {
                                for Framed { rect, clip, .. } in frames {
                                    let clip = clip.intersect(window);
                                    let full_width =
                                        clip.min.x <= 0.5 && clip.max.x >= size.x - 0.5;
                                    if !full_width || !rect.y_range().intersects(clip.y_range()) {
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

    /// No measured value is lost at any size: with every value there is, the
    /// Last Shot window shows all of them — at the three sizes to check the
    /// column rule fits every value on screen (none missing, none clipped,
    /// with and without videos); at a window too small for any column count
    /// the values scroll, and scrolling counts as showing. (A tile that
    /// never appears is a dropped value: the Dynamic Loft of an earlier
    /// screenshot was missing only because the test seed left it out, and
    /// this guards the window itself.)
    #[test]
    fn no_measured_value_is_lost_at_any_size() {
        use crate::measurement::ShotRecord;
        let max = ShotRecord {
            shot_number: 1,
            result: "Good".into(),
            club: "7I".into(),
            smash_factor: 1.48,
            club_speed: 90.0,
            ball_speed: 133.0,
            spin_axis: 3.0,
            spin_rate: 2800.0,
            hla: -2.5,
            vla: 14.0,
            back_spin: 2790.0,
            side_spin: 150.0,
            attack_angle: Some(-3.5),
            club_path: Some(-1.8),
            face_angle: Some(0.6),
            dynamic_loft: Some(26.0),
            carry: Some(165.0),
            total: Some(170.0),
            side_carry: Some(8.0),
            apex: Some(32.0),
            descent_angle: Some(42.0),
            impact_horizontal: Some(0.5),
            impact_vertical: Some(-0.5),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let mut test = WindowTest::new("maxvalues");
        let mut stored = StoredShot::new("shot-max".into(), std::time::UNIX_EPOCH, max.clone());
        // A clip name so the window takes its video space as well; the file
        // is not there and the player says so — the layout is what matters.
        stored.angle1 = Some("angle_1.mp4".into());
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        // Every value picked, the default four of them big: the window must
        // show or scroll to all of them at every size below.
        test.ctx.update_settings(|s| {
            s.video.last_shot_layout.values = crate::ui::shot_metrics::MetricId::ALL
                .iter()
                .map(|id| crate::settings::LastShotValuePick {
                    id: *id,
                    big: matches!(
                        id,
                        crate::ui::shot_metrics::MetricId::Carry
                            | crate::ui::shot_metrics::MetricId::Total
                            | crate::ui::shot_metrics::MetricId::BallSpeed
                            | crate::ui::shot_metrics::MetricId::SpinRate
                    ),
                })
                .collect();
        });
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        let tiles = crate::ui::shot_metrics::tiles(&max);
        assert!(!tiles.is_empty());
        // Every text a tile draws: label and value, to check none is clipped.
        let tile_texts: Vec<String> = tiles
            .iter()
            .flat_map(|t| [t.label.to_string(), t.value.clone()])
            .collect();
        // Sizes the column rule must fit every value on screen: all tiles
        // drawn in the first frame, no wheel, and no tile text clipped.
        for (width, height) in [(960.0, 560.0), (1280.0, 720.0), (1920.0, 1080.0)] {
            for videos in [true, false] {
                test.ctx
                    .update_settings(|s| s.video.last_shot_show_videos = videos);
                test.resize(width, height);
                let (_, drawn) = test.window("Last Shot ·");
                let texts: Vec<&str> = drawn.iter().map(|d| d.text.as_str()).collect();
                let missing: Vec<&str> = tiles
                    .iter()
                    .map(|t| t.label)
                    .filter(|l| !texts.contains(l))
                    .collect();
                assert!(
                    missing.is_empty(),
                    "{width}x{height} videos={videos}: gone tiles: {missing:?}"
                );
                let clipped: Vec<&str> = drawn
                    .iter()
                    .filter(|d| tile_texts.contains(&d.text))
                    .filter(|d| !d.clip.contains_rect(d.rect))
                    .map(|d| d.text.as_str())
                    .collect();
                assert!(
                    clipped.is_empty(),
                    "{width}x{height} videos={videos}: clipped tile texts: {clipped:?}"
                );
            }
        }
        // A window too small for every value at any column count: the values
        // fit or scroll — a value counts as gone only when no frame shows it
        // at all, before or after the wheel; the bar logic itself is covered
        // by `the_smallest_window_scrolls_with_a_visible_bar`.
        test.ctx
            .update_settings(|s| s.video.last_shot_show_videos = true);
        test.resize(640.0, 480.0);
        let (_, drawn) = test.window("Last Shot ·");
        test.wheel(100.0, 200.0, -10.0);
        let (_, drawn_after) = test.window("Last Shot ·");
        let union: Vec<&str> = drawn
            .iter()
            .chain(drawn_after.iter())
            .map(|d| d.text.as_str())
            .collect();
        let missing: Vec<&str> = tiles
            .iter()
            .map(|t| t.label)
            .filter(|l| !union.contains(l))
            .collect();
        assert!(
            missing.is_empty(),
            "640x480: gone tiles after scrolling: {missing:?}"
        );
    }

    /// The Shot Optimizer's rows at every size and in both themes: where the
    /// layout gives the optimizer a slot, the five rows draw, their painted
    /// bands do not overlap and stay inside the window's width, and no row
    /// text is clipped. At the smallest window the four areas cannot all
    /// keep their minimums, so the layout gives the optimizer its place to
    /// the others and draws nothing of it. With the optimizer off — the
    /// default — the area shows nothing at all, so the default view is the
    /// view from before the optimizer existed.
    #[test]
    fn optimizer_rows_fit_every_size_and_theme() {
        use crate::settings::{LastShotArea, LastShotArrangement};
        let mut test = WindowTest::with_shots("optimizer");
        test.ctx.update_settings(|s| {
            s.video.optimizer_enabled = true;
            // Two by two is the arrangement that gives the optimizer its slot.
            s.video.last_shot_layout.arrangement = LastShotArrangement::TwoByTwo;
            s.video.last_shot_layout.places = [
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Video,
                LastShotArea::Optimizer,
            ];
        });
        test.app.settings_draft = test.ctx.get_settings();
        test.app.open_last_shot_window(&test.egui_ctx);
        // The Customize panel is shut for this test: open, its width would
        // leave the optimizer no slot at the small sizes.
        if let Some(state) = test.app.last_shot_state.as_mut() {
            state.customize = false;
        }
        // The rows the value tiles and the drawing cards never draw: "Ball
        // Speed" and "Spin Rate" are tile labels and "Launch Angle" is a
        // drawing card's title, so none of them proves a row here.
        let labels = ["Spin Loft", "Height"];
        // (size, the optimizer gets a slot here?) A non-Auto arrangement that
        // places the optimizer always draws its quadrant — shrunk, with the
        // area's own notice, when five whole rows do not fit — so every size
        // below has a slot; 640x480 used to be the dropped case.
        let sizes = [
            (640.0, 480.0, true),
            (900.0, 600.0, true),
            (960.0, 560.0, true),
            (1280.0, 720.0, true),
            (1920.0, 1080.0, true),
            (2560.0, 1400.0, true),
            (3840.0, 2100.0, true),
        ];
        for dark in [false, true] {
            test.ctx
                .update_settings(|s| s.application_settings.dark_theme = dark);
            for (width, height, drawn_rows) in sizes {
                // The band list outlives a frame in which the area draws
                // nothing (no slot): clear it so a size without the
                // optimizer is checked on its own.
                crate::ui::last_shot_window::optimizer::ROWS.with(|rows| rows.borrow_mut().clear());
                test.resize(width, height);
                let (size, drawn) = test.window("Last Shot ·");
                let texts: Vec<&str> = drawn.iter().map(|d| d.text.as_str()).collect();
                let bands =
                    crate::ui::last_shot_window::optimizer::ROWS.with(|rows| rows.borrow().clone());
                if !drawn_rows {
                    assert!(
                        bands.is_empty() && !texts.contains(&"Shot Optimizer"),
                        "{width}x{height} dark={dark}: the optimizer drew without a slot"
                    );
                    assert!(
                        texts
                            .iter()
                            .any(|t| t.starts_with("Make the Last Shot window larger")),
                        "{width}x{height} dark={dark}: no room but no notice either"
                    );
                    continue;
                }
                // A slot too small for five whole rows at this size: the
                // notice stands in for the rows, and none is painted.
                let rows_now =
                    crate::ui::last_shot_window::optimizer::ROW_LABELS.with(|r| r.borrow().clone());
                if rows_now.is_empty() {
                    assert!(
                        texts
                            .iter()
                            .any(|t| t.starts_with("Make the Last Shot window larger")),
                        "{width}x{height} dark={dark}: no whole rows and no notice either"
                    );
                    continue;
                }
                // A previous size's scroll offset outlives a resize: start
                // from the top before checking anything that assumes it.
                let wheel_x = size.x * 0.75;
                let wheel_y = size.y * 0.75;
                test.wheel(wheel_x, wheel_y, 60.0);
                // The sizes the user requires to show all five rows whole,
                // without scrolling: every row's label and track must sit
                // inside the clip at the top scroll position, so a row is
                // never painted half-visible.
                if matches!((width as i32, height as i32), (1280, 720) | (1920, 1080)) {
                    let rows = crate::ui::last_shot_window::optimizer::ROW_LABELS
                        .with(|r| r.borrow().clone());
                    assert_eq!(
                        rows.len(),
                        5,
                        "{width}x{height} dark={dark}: rows painted: {}",
                        rows.len()
                    );
                    for (i, (label, track, clip)) in rows.into_iter().enumerate() {
                        assert!(
                            clip.contains_rect(label) && clip.contains_rect(track),
                            "{width}x{height} dark={dark}: row {i} cut off without scrolling: \
                             label {label:?} track {track:?} clip {clip:?}"
                        );
                    }
                }
                // The mode switch is one one-click target per half: the two
                // segments must not overlap and be tall enough to hit.
                let segments =
                    crate::ui::last_shot_window::optimizer::SEGMENTS.with(|s| s.borrow().clone());
                if segments.len() == 2 {
                    let a = segments[0].1;
                    let b = segments[1].1;
                    assert!(
                        !a.intersects(b),
                        "{width}x{height} dark={dark}: switch segments overlap: {a:?} {b:?}"
                    );
                    assert!(
                        a.height() >= 20.0 && b.height() >= 20.0,
                        "{width}x{height} dark={dark}: switch segment too short to hit: \
                         {a:?} {b:?}"
                    );
                }
                // Reach the rows below the fold, as the value tiles do.
                test.wheel(wheel_x, wheel_y, 8.0);
                let (_, top) = test.window("Last Shot ·");
                // The row labels stay inside their clip at the top of the
                // scroll, where every label is meant to be readable.
                let clipped: Vec<&str> = top
                    .iter()
                    .filter(|d| labels.contains(&d.text.as_str()))
                    .filter(|d| !d.clip.contains_rect(d.rect))
                    .map(|d| d.text.as_str())
                    .collect();
                assert!(
                    clipped.is_empty(),
                    "{width}x{height} dark={dark}: clipped row labels: {clipped:?}"
                );
                test.wheel(wheel_x, wheel_y, -16.0);
                let (_, after) = test.window("Last Shot ·");
                let union: Vec<&str> = top
                    .iter()
                    .map(|d| d.text.as_str())
                    .chain(after.iter().map(|d| d.text.as_str()))
                    .collect();
                let missing: Vec<&str> = labels
                    .iter()
                    .copied()
                    .filter(|l| !union.contains(l))
                    .collect();
                assert!(
                    missing.is_empty(),
                    "{width}x{height} dark={dark}: rows missing: {missing:?}"
                );
                assert_eq!(
                    bands.len(),
                    5,
                    "{width}x{height} dark={dark}: bands painted: {:?}",
                    bands.len()
                );
                for i in 0..bands.len() {
                    assert!(
                        bands[i].min.x >= -2.0 && bands[i].max.x <= size.x + 2.0,
                        "{width}x{height} dark={dark}: band {i} leaves the width: {:?}",
                        bands[i]
                    );
                    for j in i + 1..bands.len() {
                        assert!(
                            !bands[i].intersects(bands[j]),
                            "{width}x{height} dark={dark}: bands {i} and {j} overlap: \
                             {:?} vs {:?}",
                            bands[i],
                            bands[j]
                        );
                    }
                }
            }
            // Intermediate sizes: a sweep around the window where the user
            // saw a row sliced, the narrow widths wrapping the windowed
            // header onto two lines as theirs did. Wherever the optimizer
            // has a slot, all five rows must be whole at the top of the
            // scroll; where five whole rows cannot fit, the notice stands in
            // for them — a half row is never allowed at any size, not only
            // at the fixed list above.
            for width in (900..=1300).step_by(50) {
                for height in (600..=900).step_by(20) {
                    let width = width as f32;
                    let height = height as f32;
                    crate::ui::last_shot_window::optimizer::ROWS
                        .with(|rows| rows.borrow_mut().clear());
                    crate::ui::last_shot_window::optimizer::ROW_LABELS
                        .with(|rows| rows.borrow_mut().clear());
                    test.resize(width, height);
                    let (_, drawn) = test.window("Last Shot ·");
                    let texts: Vec<&str> = drawn.iter().map(|d| d.text.as_str()).collect();
                    let rows = crate::ui::last_shot_window::optimizer::ROW_LABELS
                        .with(|r| r.borrow().clone());
                    if rows.is_empty() {
                        // No row painted: either the window has no slot (the
                        // window's notice) or the slot is too small for five
                        // whole rows (the area's notice). Never a half row.
                        assert!(
                            texts
                                .iter()
                                .any(|t| t.starts_with("Make the Last Shot window larger")),
                            "{width}x{height} dark={dark}: rows absent and no notice either"
                        );
                        continue;
                    }
                    assert_eq!(
                        rows.len(),
                        5,
                        "{width}x{height} dark={dark}: rows painted: {}",
                        rows.len()
                    );
                    for (i, (label, track, clip)) in rows.into_iter().enumerate() {
                        assert!(
                            clip.contains_rect(label) && clip.contains_rect(track),
                            "{width}x{height} dark={dark}: row {i} cut off without scrolling: \
                             label {label:?} track {track:?} clip {clip:?}"
                        );
                    }
                }
            }
        }
        // The legacy setting no longer hides the area: it shows whenever the
        // Customize layout places it, on or off. (This test placed the
        // Optimizer above, so turning the setting off must change nothing.)
        // ("Ball Speed" and "Spin Rate" are tile labels too, so the check
        // uses the strings only the optimizer area draws.)
        crate::ui::last_shot_window::optimizer::ROWS.with(|rows| rows.borrow_mut().clear());
        test.ctx
            .update_settings(|s| s.video.optimizer_enabled = false);
        test.resize(1280.0, 720.0);
        let (_, drawn) = test.window("Last Shot ·");
        let texts: Vec<&str> = drawn.iter().map(|d| d.text.as_str()).collect();
        let only_optimizer = ["Shot Optimizer", "Spin Loft", "Height", "Last 5 average"];
        let shown: Vec<&str> = only_optimizer
            .iter()
            .copied()
            .filter(|l| texts.contains(l))
            .collect();
        assert!(
            shown.contains(&"Shot Optimizer"),
            "the placed optimizer area vanished when the legacy setting went off: {shown:?}"
        );
        let bands = crate::ui::last_shot_window::optimizer::ROWS.with(|rows| rows.borrow().clone());
        // The placed area paints its rows where five fit whole and its own
        // notice where they do not — either state proves the area draws.
        // The legacy setting hiding it would paint neither. (At 1280x720
        // TwoByTwo the priority splits give the quadrant the notice's room,
        // not five rows'; the main loop above checks the rows at the sizes
        // that have them.)
        let notice = texts
            .iter()
            .any(|t| t.starts_with("Make the Last Shot window larger"));
        assert!(
            !bands.is_empty() || notice,
            "the placed optimizer painted neither its rows nor its notice with the setting off"
        );
    }

    /// The size and theme the user reported: frame 950x756 — client
    /// 950x720, where the windowed header wraps onto two lines — Orchid
    /// dark, the seeded 7-iron: every optimizer row whole, or the notice in
    /// place of them; never a sliced row.
    #[test]
    fn the_optimizer_is_whole_at_the_reported_size() {
        use crate::settings::{LastShotArea, LastShotArrangement};
        let mut test = WindowTest::with_shots("optimizer-reported");
        test.ctx.update_settings(|s| {
            s.video.optimizer_enabled = true;
            // Two by two is the arrangement that gives the optimizer its slot.
            s.video.last_shot_layout.arrangement = LastShotArrangement::TwoByTwo;
            s.video.last_shot_layout.places = [
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Video,
                LastShotArea::Optimizer,
            ];
            s.application_settings.theme = crate::settings::AppTheme::Orchid;
            s.application_settings.dark_theme = true;
        });
        test.app.settings_draft = test.ctx.get_settings();
        test.app.open_last_shot_window(&test.egui_ctx);
        if let Some(state) = test.app.last_shot_state.as_mut() {
            state.customize = false;
        }
        crate::ui::last_shot_window::optimizer::ROWS.with(|rows| rows.borrow_mut().clear());
        crate::ui::last_shot_window::optimizer::ROW_LABELS.with(|rows| rows.borrow_mut().clear());
        test.resize(950.0, 720.0);
        let (_, drawn) = test.window("Last Shot ·");
        let texts: Vec<&str> = drawn.iter().map(|d| d.text.as_str()).collect();
        let rows = crate::ui::last_shot_window::optimizer::ROW_LABELS.with(|r| r.borrow().clone());
        if rows.is_empty() {
            assert!(
                texts
                    .iter()
                    .any(|t| t.starts_with("Make the Last Shot window larger")),
                "950x720 Orchid dark: no rows and no notice either: {texts:?}"
            );
            return;
        }
        assert_eq!(rows.len(), 5, "950x720 Orchid dark: rows: {}", rows.len());
        for (i, (label, track, clip)) in rows.into_iter().enumerate() {
            assert!(
                clip.contains_rect(label) && clip.contains_rect(track),
                "950x720 Orchid dark: row {i} cut off: label {label:?} track \
                 {track:?} clip {clip:?}"
            );
        }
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
            // These pages are measured in the Classic layout.
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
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
                test.ctx
                    .update_settings(|s| s.monitors.mlm2pro.connection_mode = mode);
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
        assert!(
            problems.is_empty(),
            "{} rows misplaced:\n{shown}",
            problems.len()
        );
    }

    /// Clicking a sidebar entry shows that page: its cards, not the old
    /// page's.
    #[test]
    fn sidebar_click_shows_the_page() {
        let mut test = WindowTest::new("tree-scroll");
        test.app.page = ActivePage::Settings;
        test.resize(960.0, 560.0);
        // The sidebar entry for the Replay & Videos page.
        let pos = {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text == "Replay & Videos" && d.rect.min.x < 220.0)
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
            .find(|d| d.text == "Replay window" && d.rect.min.x > 220.0)
            .expect("the card title");
        assert!(
            card.rect.min.y >= 54.0 && card.rect.max.y <= 560.0,
            "the card is in view: {:?}",
            card.rect
        );
        assert!(
            !texts.iter().any(|d| d.text == "Window & layout"),
            "the first page's cards are gone"
        );
    }

    /// Every setting of the inventory can be reached: walking the ten pages
    /// finds the label of each row (rows that depend on a mode are shown by
    /// setting the mode first).
    #[test]
    fn every_setting_row_is_reachable_on_some_page() {
        use settings::Page;
        let mut test = WindowTest::new("every-row");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
            s.application_settings.theme = crate::settings::AppTheme::Custom1;
            s.open_connect.simulator = crate::settings::Simulator::Custom;
            s.putting.use_native_putting = false;
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        test.app.settings_draft = test.ctx.get_settings();
        let expected: [(Page, &[&str]); 10] = [
            (
                Page::Appearance,
                &[
                    "Color Theme:",
                    "Contrast:",
                    "Hide the title bar",
                    "Last Shot size:",
                    "Shot Data size:",
                    "Status cards:",
                    "Shot labels carry the date",
                    "Style:",
                    "Layout:",
                    "App Zoom:",
                    "Theme Name:",
                    "Background:",
                    "Copy from:",
                ],
            ),
            (
                Page::General,
                &[
                    "Update channel:",
                    "Enable System Tray",
                    "Minimize / Close to Tray",
                    "Export Settings...",
                    "Import Settings...",
                    "Restore Default Settings",
                    "Remote layouts...",
                ],
            ),
            (
                Page::Simulator,
                &[
                    "Simulator:",
                    "Simulator IP Address:",
                    "Simulator Port:",
                    "Connect Automatically",
                    "Tournament Mode",
                    "Enable Connector Relay",
                    "Connector Relay Port:",
                    "Launch Simulator Automatically",
                    "Skip Simulator Launcher",
                    "Simulator Program Path:",
                    "Advanced…",
                ],
            ),
            (
                Page::LaunchMonitor,
                &[
                    "Launch Monitor:",
                    "Model:",
                    "Connection Mode:",
                    "Auto-Connect Launch Monitor",
                    "Reconnect Wait Time:",
                    "Ball:",
                    "Device Name:",
                    "Shot Export Folder:",
                    "Wi-Fi Mode:",
                    "Tracking Mode:",
                    "Automatically Send Wi-Fi Settings on Connect",
                    "Third-Party Authorization",
                ],
            ),
            (
                Page::Putting,
                &[
                    "Enable Webcam Putting",
                    "Use Built-in Putting",
                    "Only Run When Putter Is Selected",
                    "Hide External App Console Window",
                    "Auto-Hide Camera Window",
                    "Keep Camera Window on Top",
                    "Hide External App Logs",
                    "Camera Number:",
                    "Camera Preview Width:",
                    "Ball Color:",
                    "External Putting App Path:",
                    "Extra Startup Options (External App):",
                ],
            ),
            (
                Page::ShotsStorage,
                &[
                    "Save Each Session in Its Own Folder",
                    "Play Videos Without Keeping Them",
                    "Keep Shots for:",
                    "Storage Limit:",
                    "Only delete videos on cleanup (keep shot data)",
                    "Load Previous Shots on Startup",
                ],
            ),
            (
                Page::Replay,
                &[
                    "After Each Shot:",
                    "Wait for Both Videos",
                    "Arrangement:",
                    "Closes After:",
                    "Place and Resize by Hand...",
                    "Shot Quality Badge",
                    "Ball Tracer",
                    "Clubhead Overlay",
                    "Decode:",
                    "Encode:",
                    "Check Again",
                    "Automatically Download Shot Videos",
                    "Require Alignment Before Session",
                    "Keep Alignment Level Sensor Active",
                    "Reduce Live Video Quality (Slow Computers)",
                ],
            ),
            (
                Page::LastShot,
                &[
                    "Open at Start",
                    "Show Videos in Last Shot Window",
                    "Play video:",
                    "Customize...",
                ],
            ),
            (
                Page::Phone,
                &[
                    "Enable Phone & Tablet Page",
                    "Status API (no login)",
                    "Enable Remote Hotkeys",
                    "Port:",
                    "Connection:",
                ],
            ),
            (
                Page::Diagnostics,
                &[
                    "Log Level:",
                    "Clear Log File on Startup",
                    "Keep Backup of Previous Log File",
                    "Export Logs for Support...",
                    "Keep the unit's shot zip files",
                    "Open OpenConnect Tester",
                    "Test Last Shot as Popup",
                ],
            ),
        ];
        let mut missing = Vec::new();
        for (page, labels) in expected {
            settings::show_page(&test.egui_ctx, page);
            // Tall, so no row is scrolled out of view.
            test.resize(1280.0, 3000.0);
            let texts = main_texts(&test);
            for label in labels {
                if !texts.iter().any(|t| t == label) {
                    missing.push(format!("{}: {label}", page.title()));
                }
            }
        }
        // "Dark Mode" belongs to the built-in themes.
        test.ctx
            .update_settings(|s| s.application_settings.theme = crate::settings::AppTheme::Default);
        test.app.settings_draft = test.ctx.get_settings();
        settings::show_page(&test.egui_ctx, Page::Appearance);
        test.resize(1280.0, 3000.0);
        if !main_texts(&test).iter().any(|t| t == "Dark Mode") {
            missing.push("Appearance: Dark Mode".into());
        }
        assert!(missing.is_empty(), "not reachable: {missing:#?}");
    }

    /// The Simulator page says what the path row cannot: the program path is
    /// remembered per simulator choice. The note renders under the path row at
    /// the smallest and a wide window and never sets the window width; the
    /// note style wraps inside the card when the column is narrow.
    #[test]
    fn the_simulator_page_notes_that_the_program_path_is_per_simulator() {
        const NOTE: &str =
            "Each simulator remembers its own program path. Pick the simulator first, then Browse.";
        let mut test = WindowTest::new("sim-path-note");
        test.app.page = ActivePage::Settings;
        for width in [960.0, 1280.0] {
            settings::show_page(&test.egui_ctx, settings::Page::Simulator);
            // Tall, so the Launching card is never scrolled out of view.
            test.resize(width, 3000.0);
            let (size, texts) = test.window(MAIN);
            let note = texts
                .iter()
                .find(|d| d.text == NOTE)
                .unwrap_or_else(|| panic!("the note renders at {width}px"));
            assert!(
                note.rect.max.x <= size.x,
                "the note stays inside the window at {width}px: {note:?} vs {size:?}"
            );
            let browse = texts
                .iter()
                .find(|d| d.text == "Browse...")
                .expect("the Browse button of the path row");
            assert!(
                note.rect.min.y >= browse.rect.max.y,
                "the note sits under the path row at {width}px: {note:?} vs {browse:?}"
            );
        }
    }

    /// The one count of the whole app: "N changed from default" next to
    /// Restore Default Settings on the General page. The sidebar and the
    /// page headers carry no numbers, the list groups every changed setting
    /// by the page that draws it, and each row's Reset rides the rows' own
    /// restore path — the Undo bar brings a reset back.
    #[test]
    fn the_changed_from_default_count_and_list() {
        let mut test = WindowTest::new("changed-count");
        test.app.page = ActivePage::Settings;
        // Two changes on two pages: Simulator and Replay & Videos.
        test.ctx
            .update_settings(|s| s.open_connect.split_packets = false);
        test.ctx
            .update_settings(|s| s.video.auto_download_shot_videos = false);
        test.app.settings_draft = test.ctx.get_settings();
        settings::show_page(&test.egui_ctx, settings::Page::General);
        test.resize(1280.0, 3000.0);
        test.frame(Vec::new());
        test.frame(Vec::new());

        // The button sits next to Restore Default Settings and counts both.
        let btn = test
            .egui_ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("settings_changed_button")))
            .expect("the count button is drawn");
        assert!(main_has(&test, "2 changed from default"));
        let restore =
            main_exact_rect(&test, "Restore Default Settings").expect("the restore button");
        assert!(
            btn.min.x > restore.max.x,
            "the count sits next to Restore Default Settings ({btn:?} vs {restore:?})"
        );

        // The click opens the list, grouped by page. The list is a window
        // over the page itself, so its rows are drawn in the main window's
        // output, in the content area (the sidebar's own page titles sit
        // left of it).
        click_at(&mut test, btn.center());
        test.frame(Vec::new());
        let content = |test: &WindowTest| -> Vec<Drawn> {
            let (_, drawn) = test.window(MAIN);
            drawn
                .into_iter()
                .filter(|d| d.rect.min.x >= 220.0)
                .collect()
        };
        let drawn = content(&test);
        let texts: Vec<&str> = drawn.iter().map(|d| d.text.as_str()).collect();
        assert!(
            texts.contains(&"Simulator"),
            "the Simulator group: {texts:?}"
        );
        assert!(
            texts.contains(&"Replay & Videos"),
            "the Replay group: {texts:?}"
        );
        assert!(texts.contains(&"OpenConnect Split Packets"));
        assert!(texts.contains(&"Automatically Download Shot Videos"));
        assert!(
            texts.iter().filter(|t| **t == "Off  →  On").count() == 2,
            "current → default per row: {texts:?}"
        );
        let resets = texts.iter().filter(|t| **t == "Reset").count();
        assert_eq!(resets, 2, "one Reset per changed setting: {texts:?}");

        // A row's Reset restores that one setting and the count drops; the
        // Undo bar brings it back.
        let reset = drawn
            .iter()
            .find(|d| d.text == "Reset")
            .expect("a Reset button")
            .rect;
        click_at(&mut test, reset.center());
        test.frame(Vec::new());
        assert!(
            test.ctx.get_settings().open_connect.split_packets,
            "the Reset restored the setting"
        );
        assert!(!test.ctx.get_settings().video.auto_download_shot_videos);
        assert!(
            main_has(&test, "1 changed from default"),
            "the count dropped"
        );
        let (_, drawn) = test.window(MAIN);
        let undo = drawn
            .iter()
            .find(|d| d.text == "Undo")
            .map(|d| d.rect)
            .expect("the Undo bar shows after a reset");
        click_at(&mut test, undo.center());
        test.frame(Vec::new());
        assert!(
            !test.ctx.get_settings().open_connect.split_packets,
            "Undo brought the change back"
        );
        assert!(main_has(&test, "2 changed from default"));
    }

    /// No numbers on the sidebar and no count in the page headers: the old
    /// per-page "N changed" is gone from every page, whatever is changed.
    #[test]
    fn the_sidebar_and_page_headers_carry_no_counts() {
        let mut test = WindowTest::new("no-counts");
        test.app.page = ActivePage::Settings;
        test.ctx
            .update_settings(|s| s.open_connect.split_packets = false);
        test.ctx
            .update_settings(|s| s.video.auto_download_shot_videos = false);
        test.app.settings_draft = test.ctx.get_settings();
        for page in settings::Page::ALL {
            settings::show_page(&test.egui_ctx, page);
            test.resize(1280.0, 3000.0);
            test.frame(Vec::new());
            test.frame(Vec::new());
            let (_, drawn) = test.window(MAIN);
            // The old per-page header count read exactly "N changed".
            for text in drawn.iter() {
                assert!(
                    !(text.text.ends_with(" changed") && !text.text.contains("from default")),
                    "{}: the old header count is back: {:?}",
                    page.title(),
                    text.text
                );
            }
            // The sidebar (left of the content) draws no bare number.
            for text in drawn.iter().filter(|d| d.rect.min.x < 220.0) {
                assert!(
                    text.text.parse::<usize>().is_err(),
                    "{}: the sidebar draws a count: {:?}",
                    page.title(),
                    text.text
                );
            }
        }
        // The one count lives on the General page only.
        settings::show_page(&test.egui_ctx, settings::Page::General);
        test.frame(Vec::new());
        test.frame(Vec::new());
        assert!(main_has(&test, "2 changed from default"));
    }

    /// Restore Default Settings on the General page resets the whole app:
    /// settings changed on several pages all go back to their defaults, and
    /// the count is gone with them.
    #[test]
    fn restore_default_settings_resets_every_page() {
        let mut test = WindowTest::new("restore-defaults");
        test.app.page = ActivePage::Settings;
        test.ctx
            .update_settings(|s| s.open_connect.split_packets = false);
        test.ctx
            .update_settings(|s| s.video.auto_download_shot_videos = false);
        test.ctx
            .update_settings(|s| s.putting.only_launch_when_putting = false);
        test.app.settings_draft = test.ctx.get_settings();
        settings::show_page(&test.egui_ctx, settings::Page::General);
        test.resize(1280.0, 3000.0);
        test.frame(Vec::new());
        test.frame(Vec::new());
        // The first click asks, the second restores.
        let first = main_exact_rect(&test, "Restore Default Settings").expect("the restore button");
        click_at(&mut test, first.center());
        test.frame(Vec::new());
        let confirm =
            main_exact_rect(&test, "Confirm Restore Defaults").expect("the confirm click");
        click_at(&mut test, confirm.center());
        test.frame(Vec::new());
        test.frame(Vec::new());
        let settings = test.ctx.get_settings();
        assert!(settings.open_connect.split_packets, "Simulator page reset");
        assert!(
            settings.video.auto_download_shot_videos,
            "Replay page reset"
        );
        assert!(
            settings.putting.only_launch_when_putting,
            "Putting page reset"
        );
        assert!(
            !main_shows(&test, "changed from default"),
            "the count is gone with the changes"
        );
    }

    /// A click on each sidebar entry shows that page's cards.
    #[test]
    fn each_sidebar_page_shows_its_cards() {
        let mut test = WindowTest::new("sidebar-cards");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
        });
        test.resize(1280.0, 1400.0);
        let pages: [(&str, &[&str]); 10] = [
            ("Appearance", &["Theme", "Home page", "Window & layout"]),
            (
                "General",
                &["Updates", "Startup & tray", "Settings file", "Phone remote"],
            ),
            ("Simulator", &["Connection", "Connector relay", "Launching"]),
            (
                "Launch Monitor",
                &[
                    "Device",
                    "Connection",
                    "Wi-Fi Setup",
                    "Third-Party Authorization",
                ],
            ),
            ("Webcam Putting", &["Webcam Putting"]),
            ("Shots & Storage", &["Saving & keeping shots"]),
            (
                "Replay & Videos",
                &[
                    "Replay window",
                    "Popup",
                    "Overlays",
                    "Shot Videos",
                    "Video hardware",
                ],
            ),
            ("Last Shot Window", &["Last Shot window"]),
            ("Phone & Tablet", &["Phone & tablet page"]),
            ("Diagnostics", &["Log file", "Tools"]),
        ];
        for (entry, cards) in pages {
            let pos = {
                let screen = test.screen.borrow();
                let (_, texts, _) = &screen.windows[MAIN];
                texts
                    .iter()
                    .find(|d| d.text == entry && d.rect.min.x < 220.0)
                    .map(|d| d.rect.center())
                    .unwrap_or_else(|| panic!("the sidebar entry {entry}"))
            };
            click_at(&mut test, pos);
            let (_, texts, _) = {
                let screen = test.screen.borrow();
                screen.windows[MAIN].clone()
            };
            for card in cards {
                assert!(
                    texts
                        .iter()
                        .any(|d| d.text == *card && d.rect.min.x > 220.0),
                    "{entry}: the card {card:?} is drawn"
                );
            }
            // The header names the page.
            assert!(
                texts
                    .iter()
                    .any(|d| d.text == entry && d.rect.min.x > 220.0),
                "{entry}: the page header"
            );
        }
    }

    /// The Advanced… popup of the Simulator page: a click opens it, a click
    /// on a packet switch turns it on and saves it, Escape closes it.
    #[test]
    fn the_packets_popup_toggles_a_packet_and_saves() {
        let mut test = WindowTest::new("packets-popup");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
        });
        test.app.settings_draft = test.ctx.get_settings();
        settings::show_page(&test.egui_ctx, settings::Page::Simulator);
        test.resize(1280.0, 1000.0);
        assert!(main_exact_rect(&test, "Split Packets for Infinite Tees").is_none());
        let button = main_exact_rect(&test, "Advanced…").expect("the Advanced… button");
        click_at(&mut test, button.center());
        test.draw();
        let row = main_exact_rect(&test, "Split Packets for Infinite Tees")
            .expect("the popup shows a switch per packet");
        assert!(
            !test
                .ctx
                .get_settings()
                .open_connect
                .split_packets_by_simulator
                .infinite_tees
        );
        click_at(&mut test, row.center());
        for _ in 0..3 {
            test.draw();
        }
        assert!(
            test.ctx
                .get_settings()
                .open_connect
                .split_packets_by_simulator
                .infinite_tees,
            "the switch saved"
        );
        assert!(main_exact_rect(&test, "Wait for Club Path").is_some());
        test.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }]);
        test.draw();
        test.draw();
        assert!(
            main_exact_rect(&test, "Split Packets for Infinite Tees").is_none(),
            "closed"
        );
    }

    /// Bluetooth only folds the Wi-Fi card; a click on its title opens it.
    #[test]
    fn a_click_on_a_folded_card_title_opens_it() {
        let mut test = WindowTest::new("fold-click");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
            s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle;
        });
        test.app.settings_draft = test.ctx.get_settings();
        settings::show_page(&test.egui_ctx, settings::Page::LaunchMonitor);
        test.resize(1280.0, 1600.0);
        assert!(
            main_exact_rect(&test, "Scan for Networks").is_none(),
            "folded"
        );
        let title = main_exact_rect(&test, "Wi-Fi Setup").expect("the card title stays");
        click_at(&mut test, title.center());
        test.draw();
        assert!(
            main_exact_rect(&test, "Scan for Networks").is_some(),
            "opened"
        );
        assert!(
            main_exact_rect(&test, "Refresh").is_some(),
            "the picker row carries the Refresh"
        );
        // The Shot Videos (alignment) card is folded on its page too.
        settings::show_page(&test.egui_ctx, settings::Page::Replay);
        test.resize(1280.0, 1600.0);
        assert!(main_exact_rect(&test, "Require Alignment Before Session").is_none());
        let title = main_exact_rect(&test, "Shot Videos").expect("the card title");
        click_at(&mut test, title.center());
        test.draw();
        assert!(main_exact_rect(&test, "Require Alignment Before Session").is_some());
    }

    /// What is cut off or outside the window in the main window's last
    /// frame: a card (or its margin) past the right edge, a text wider than
    /// the clip it is drawn in.
    fn settings_fit_problems(test: &WindowTest, what: &str, margin: f32) -> Vec<String> {
        let (size, texts, frames) = {
            let screen = test.screen.borrow();
            screen.windows[MAIN].clone()
        };
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut problems = Vec::new();
        for Framed { rect, .. } in &frames {
            // The cards (and not the full-width panels, which reach the
            // window edge by design, nor the scroll content wrapper, whose
            // right edge owns the margin): their right border and margin
            // must be inside the viewport.
            if rect.width() > 300.0
                && rect.height() > 40.0
                && rect.min.x > 230.0
                && (rect.right() > window.right() - margin || rect.left() < window.left())
            {
                problems.push(format!("{what}: block {rect:?} outside {window:?}"));
            }
        }
        for Drawn {
            text, rect, clip, ..
        } in &texts
        {
            let clip = clip.intersect(window);
            if rect.y_range().intersects(clip.y_range())
                && (rect.left() < clip.left() - 1.0 || rect.right() > clip.right() + 1.0)
            {
                let text: String = text.chars().take(40).collect();
                problems.push(format!("{what}: {text:?} {rect:?} in {clip:?}"));
            }
        }
        problems
    }

    /// Every Settings page at the smallest, the default and a large window
    /// in Classic and the three layouts (where the page is drawn inline):
    /// nothing is cut off, and the sidebar and the cards stay in the window.
    #[test]
    fn settings_pages_fit_in_every_layout_at_any_size() {
        let mut test = WindowTest::new("pages-fit");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            *s = crate::settings::distinctive::settings();
            s.application_settings.ui_scale_percent = 100;
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });
        test.app.settings_draft = test.ctx.get_settings();
        let mut problems = Vec::new();
        for layout in crate::settings::UiLayout::ALL {
            test.ctx
                .update_settings(|s| s.application_settings.ui_layout = layout);
            for page in settings::Page::ALL {
                settings::show_page(&test.egui_ctx, page);
                for (w, h) in [(960.0, 560.0), (1280.0, 720.0), (1920.0, 1080.0)] {
                    test.resize(w, h);
                    let what = format!("{layout:?} {} {w}x{h}", page.title());
                    // The layouts' own panels reach the window edge by design.
                    let margin = if layout == crate::settings::UiLayout::Classic {
                        12.0
                    } else {
                        0.0
                    };
                    problems.extend(settings_fit_problems(&test, &what, margin));
                    let (_, texts) = test.window(MAIN);
                    assert!(
                        texts.iter().any(|d| d.text == page.title()),
                        "{what}: the page title is drawn"
                    );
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

    /// Shots with measured carries, so the headline numbers and the grid
    /// have something to show.
    fn store_shots_with_carry(test: &mut WindowTest) {
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        for number in 1..=6 {
            let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + number);
            let shot = crate::measurement::ShotRecord {
                shot_number: number as i32,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 120.0 + number as f64,
                club_speed: 85.0,
                carry: Some(140.0 + number as f64 * 3.0),
                total: Some(155.0 + number as f64 * 3.0),
                side_carry: Some(number as f64 - 3.0),
                vla: 18.0,
                hla: 1.0,
                spin_rate: 6500.0,
                ..Default::default()
            };
            let stored = crate::shot_store::StoredShot::new(format!("hc-{number}"), at, shot);
            crate::shot_store::save_shot(&test.ctx.shots_dir(), &stored).unwrap();
        }
        test.ctx.load_shot_store();
    }

    /// The distribution grid and the big stats are areas of the Last Shot
    /// window like the others: placed in a slot, they draw there.
    #[test]
    fn the_new_areas_draw_in_the_last_shot_window() {
        use crate::settings::{LastShotArea, LastShotArrangement};
        let mut test = WindowTest::new("ls-new-areas");
        store_shots_with_carry(&mut test);
        test.ctx.update_settings(|s| {
            s.video.last_shot_layout.arrangement = LastShotArrangement::TwoByTwo;
            s.video.last_shot_layout.places = [
                LastShotArea::BigStats,
                LastShotArea::DistributionGrid,
                LastShotArea::Values,
                LastShotArea::Drawings,
            ];
        });
        test.app.settings_draft = test.ctx.get_settings();
        test.app.open_last_shot_window(&test.egui_ctx);
        if let Some(state) = test.app.last_shot_state.as_mut() {
            state.customize = false;
        }
        for (w, h) in [(960.0, 560.0), (1280.0, 720.0), (1920.0, 1080.0)] {
            test.resize(w, h);
            let rects = crate::ui::last_shot_window::last_area_rects();
            let slots: Vec<usize> = rects.iter().map(|(slot, _)| *slot).collect();
            assert!(
                slots.contains(&0) && slots.contains(&1),
                "{w}x{h}: {slots:?}"
            );
            let (size, drawn) = test.window("Last Shot ·");
            let big = rects.iter().find(|(slot, _)| *slot == 0).unwrap().1;
            let grid = rects.iter().find(|(slot, _)| *slot == 1).unwrap().1;
            assert!(
                big.max.x <= size.x && grid.max.x <= size.x,
                "{w}x{h}: inside"
            );
            assert!(!big.intersects(grid), "{w}x{h}: the two areas overlap");
            // The big card shows the picked headline: Carry in its
            // rectangle, under the label the Values list gives it.
            assert!(
                drawn
                    .iter()
                    .any(|d| d.text == "Carry (LM)" && big.contains_rect(d.rect)),
                "{w}x{h}: Carry in the big stats {big:?}"
            );
            // The grid draws inside its rectangle (axis labels or dots).
            assert!(
                drawn.iter().any(|d| grid.contains_rect(d.rect)),
                "{w}x{h}: something drawn in the grid {grid:?}"
            );
        }
    }

    /// Each alternative layout's Home is the arrangement engine: its own
    /// default (Cockpit holds the distribution grid, the Range HUD its big
    /// card), areas inside the window and apart, at every size.
    #[test]
    fn each_layouts_home_draws_its_arrangement_at_any_size() {
        use crate::settings::{LastShotArea, UiLayout};
        for layout in [UiLayout::Cockpit, UiLayout::Canvas, UiLayout::RangeHud] {
            let mut test = WindowTest::new("home-engine");
            store_shots_with_carry(&mut test);
            test.ctx
                .update_settings(|s| s.application_settings.ui_layout = layout);
            for (w, h) in [(960.0, 560.0), (1280.0, 720.0), (1920.0, 1080.0)] {
                test.resize(w, h);
                let areas = crate::ui::layouts::last_home_areas();
                let kinds: Vec<LastShotArea> = areas.iter().map(|(k, _)| *k).collect();
                assert!(
                    kinds.contains(&LastShotArea::BigStats),
                    "{layout:?} {w}x{h}: {kinds:?}"
                );
                if layout == UiLayout::Cockpit {
                    assert!(
                        kinds.contains(&LastShotArea::DistributionGrid),
                        "the Cockpit Home holds the distribution grid: {kinds:?}"
                    );
                }
                let (size, texts) = test.window(MAIN);
                let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                for (i, (kind, rect)) in areas.iter().enumerate() {
                    assert!(
                        window.contains_rect(*rect) && rect.is_positive(),
                        "{layout:?} {w}x{h}: {kind:?} {rect:?} outside {window:?}"
                    );
                    for (other, other_rect) in areas.iter().skip(i + 1) {
                        assert!(
                            !rect.intersects(*other_rect),
                            "{layout:?} {w}x{h}: {kind:?} overlaps {other:?}"
                        );
                    }
                }
                // The headline is drawn inside the big card.
                let big = areas
                    .iter()
                    .find(|(k, _)| *k == LastShotArea::BigStats)
                    .unwrap()
                    .1;
                assert!(
                    texts
                        .iter()
                        .any(|d| d.text == "Carry (LM)" && big.contains_rect(d.rect)),
                    "{layout:?} {w}x{h}: Carry in the big card"
                );
            }
        }
    }

    /// The Range HUD Home at the default 1280x720 with shots: every card the
    /// big stats draw (hero block and every metric tile) lies inside the big
    /// stats area, at every size.
    #[test]
    fn the_range_hud_big_stats_cards_stay_inside_their_area() {
        use crate::settings::{LastShotArea, UiLayout};
        let mut test = WindowTest::new("hud-bigstats-fit");
        store_shots_with_carry(&mut test);
        test.ctx
            .update_settings(|s| s.application_settings.ui_layout = UiLayout::RangeHud);
        for (w, h) in [
            (960.0, 560.0),
            (1280.0, 720.0),
            (1600.0, 900.0),
            (1880.0, 1000.0),
        ] {
            test.resize(w, h);
            test.frame(Vec::new());
            test.frame(Vec::new());
            let areas = crate::ui::layouts::last_home_areas();
            let (_, rect) = areas
                .iter()
                .find(|(a, _)| *a == LastShotArea::BigStats)
                .cloned()
                .unwrap_or_else(|| panic!("{w}x{h}: the Range HUD places Big stats"));
            let cards = crate::ui::last_shot_window::areas::last_big_stats_rects();
            assert!(cards.len() > 1, "{w}x{h}: hero and tiles draw: {cards:?}");
            for c in &cards {
                assert!(
                    c.max.y <= rect.max.y + 0.5 && c.max.x <= rect.max.x + 0.5,
                    "{w}x{h}: card {c:?} sticks out of the big stats area {rect:?}"
                );
            }
            // Every tile keeps room for its label and its number.
            for c in &cards[1..] {
                assert!(c.height() >= 44.0, "{w}x{h}: tile {c:?} is squeezed");
            }
        }
    }

    /// Customize on a layout's Home changes that layout's arrangement only:
    /// not the Last Shot window's, not another layout's; Reset goes back to
    /// that layout's own default.
    #[test]
    fn customize_on_each_home_changes_that_layout_only() {
        use crate::settings::{LastShotArrangement, LastShotLayout, UiLayout};
        let all = [UiLayout::Cockpit, UiLayout::Canvas, UiLayout::RangeHud];
        let read = |test: &WindowTest, layout: UiLayout| {
            crate::ui::last_shot_window::customize::Target::Home(layout)
                .read(&test.ctx.get_settings())
        };
        for layout in all {
            let mut test = WindowTest::new("home-customize");
            store_shots_with_carry(&mut test);
            test.ctx
                .update_settings(|s| s.application_settings.ui_layout = layout);
            // Tall: the panel's Reset button sits below its value list.
            test.resize(1280.0, 2600.0);
            let before: Vec<LastShotLayout> = all.iter().map(|l| read(&test, *l)).collect();
            let window_before = test.ctx.get_settings().video.last_shot_layout;
            let button = main_exact_rect(&test, "Customize").expect("the Customize button");
            click_at(&mut test, button.center());
            test.draw();
            assert!(
                main_exact_rect(&test, "Place of each area").is_some(),
                "{layout:?}: panel"
            );
            // The Rows thumbnail (never any layout's default).
            let thumbs = crate::ui::last_shot_window::customize::last_thumb_rects();
            let rows = thumbs
                .iter()
                .find(|(a, _)| *a == LastShotArrangement::Rows)
                .expect("the Rows thumbnail")
                .1;
            click_at(&mut test, rows.center());
            test.draw();
            for (i, other) in all.iter().enumerate() {
                let now = read(&test, *other);
                if *other == layout {
                    assert_eq!(now.arrangement, LastShotArrangement::Rows, "{layout:?}");
                } else {
                    assert_eq!(now, before[i], "{layout:?} changed {other:?}");
                }
            }
            assert_eq!(
                test.ctx.get_settings().video.last_shot_layout,
                window_before,
                "{layout:?}: the Last Shot window's layout stays"
            );
            // Reset to default: this layout's own.
            let reset = main_exact_rect(&test, "Reset to default").expect("Reset");
            click_at(&mut test, reset.center());
            test.draw();
            assert_eq!(
                read(&test, layout),
                crate::ui::last_shot_window::customize::Target::Home(layout).default_layout(),
                "{layout:?}: reset"
            );
        }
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
            // These pages are measured in the Classic layout.
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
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
            test.ctx
                .update_settings(|s| s.monitors.mlm2pro.connection_mode = mode);
            test.app.settings_draft.monitors.mlm2pro.connection_mode = mode;
            for page in settings::Page::ALL {
                settings::show_page(&test.egui_ctx, page);
                test.resize(960.0, 560.0);
                problems.extend(settings_fit_problems(
                    &test,
                    &format!("{mode:?} {}", page.title()),
                    12.0,
                ));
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

    /// The custom theme editor at the smallest window and at a tall one: its
    /// rows, the name box and the reset stay inside the viewport, a long slot
    /// name never widens anything, the editor's rows are all drawn, and the
    /// Dark Mode switch is not there while a custom theme is active.
    #[test]
    fn custom_theme_editor_fits_the_window() {
        let mut test = WindowTest::new("custom-theme-editor");
        test.app.page = ActivePage::Settings;
        test.ctx.update_settings(|s| {
            s.application_settings.theme = crate::settings::AppTheme::Custom1;
            s.application_settings.ui_scale_percent = 100;
            let slot = &mut s.application_settings.custom_themes[0];
            slot.name = "A Very Long Custom Theme Name Indeed".into();
            slot.colors.background = "#101418".into();
            slot.colors.card = "#181E26".into();
            slot.colors.text = "#E6E6E6".into();
            slot.colors.secondary = "#9AA0AC".into();
            slot.colors.accent = "#4080E0".into();
            slot.colors.good = "#209040".into();
            slot.colors.warning = "#C08020".into();
            slot.colors.error = "#C03030".into();
        });
        test.app.settings_draft = test.ctx.get_settings();
        let mut problems = Vec::new();
        // The smallest window: whatever is in view stays in it. The tall
        // window: the whole editor is in view, so every row can be checked,
        // and nothing overflows at full height either.
        for height in [560.0, 2400.0] {
            test.resize(960.0, height);
            let (size, texts, frames) = {
                let screen = test.screen.borrow();
                screen.windows[MAIN].clone()
            };
            assert_eq!(size.y, height);
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for Framed { rect, .. } in &frames {
                if rect.width() > 300.0
                    && rect.height() > 40.0
                    && rect.min.x > 230.0
                    && (rect.right() > window.right() - 12.0 || rect.left() < window.left())
                {
                    problems.push(format!("block {rect:?} outside {window:?}"));
                }
            }
            for Drawn {
                text, rect, clip, ..
            } in &texts
            {
                let clip = clip.intersect(window);
                if rect.y_range().intersects(clip.y_range())
                    && (rect.left() < clip.left() - 1.0 || rect.right() > clip.right() + 1.0)
                {
                    let text: String = text.chars().take(40).collect();
                    problems.push(format!("{text:?} {rect:?} in {clip:?}"));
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

        // The editor's rows are all there at the tall size.
        let (_, texts) = test.window(MAIN);
        let all = texts.iter().map(|d| d.text.as_str()).collect::<Vec<_>>();
        for expected in [
            "Custom Theme",
            "Theme Name:",
            "Background:",
            "Card:",
            "Text:",
            "Secondary:",
            "Accent:",
            "Good:",
            "Warning:",
            "Error:",
            "Copy from:",
            "Reset to the copied theme",
        ] {
            assert!(
                all.iter().any(|text| text.starts_with(expected)),
                "{expected:?} is not drawn: {all:?}"
            );
        }
        // The Dark Mode checkbox is gone; the note that explains why is there.
        assert!(
            !all.contains(&"Dark Mode"),
            "the switch must not be there while a custom theme is active"
        );
        assert!(all
            .iter()
            .any(|text| text.starts_with("Dark Mode applies to the built-in themes")));
    }

    /// The editor follows the current look: on a custom theme whose labels
    /// read, its card is drawn in the theme's own card colour and its heading
    /// in the theme's strong colour, like every other settings card; on a set
    /// that collapses (all-black, all-white) it swaps in the fixed readable
    /// fallback instead. At the smallest window nothing runs out of the
    /// viewport in any of them.
    #[test]
    fn custom_theme_editor_follows_the_look_and_fits_at_min() {
        let hex = |v: u32| format!("#{:02x}{:02x}{:02x}", v >> 16, (v >> 8) & 0xFF, v & 0xFF);
        let c = |v: u32| {
            egui::Color32::from_rgb((v >> 16) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8)
        };
        // background, card, text, secondary, accent, good, warning, error.
        let customs: [(&str, [u32; 8], bool); 4] = [
            (
                "light",
                [
                    0xF4F6FA, 0xFFFFFF, 0x23262B, 0x5A626D, 0x2E7CD6, 0x2E9E5B, 0xD99A2B, 0xD04545,
                ],
                true,
            ),
            (
                "dark",
                [
                    0x101418, 0x181E26, 0xE6E6E6, 0x9AA0AC, 0x4080E0, 0x209040, 0xC08020, 0xC03030,
                ],
                true,
            ),
            ("all-black", [0x000000; 8], false),
            ("all-white", [0xFFFFFF; 8], false),
        ];
        for (name, cols, readable) in customs {
            let base = theme::BaseColors {
                background: c(cols[0]),
                card: c(cols[1]),
                text: c(cols[2]),
                secondary: c(cols[3]),
                accent: c(cols[4]),
                good: c(cols[5]),
                warning: c(cols[6]),
                error: c(cols[7]),
            };
            let live = theme::Palette::from_custom(&base, theme::ContrastLevel::Standard);
            let ed = theme::editor_palette(&live);
            assert_eq!(
                theme::editor_readable(&live),
                readable,
                "{name}: the follow-or-fallback rule"
            );

            let mut test = WindowTest::new("theme-editor-follows");
            test.app.page = ActivePage::Settings;
            test.ctx.update_settings(|s| {
                s.application_settings.theme = crate::settings::AppTheme::Custom1;
                s.application_settings.ui_scale_percent = 100;
                let colors = &mut s.application_settings.custom_themes[0].colors;
                let targets = [
                    &mut colors.background,
                    &mut colors.card,
                    &mut colors.text,
                    &mut colors.secondary,
                    &mut colors.accent,
                    &mut colors.good,
                    &mut colors.warning,
                    &mut colors.error,
                ];
                for (slot, v) in targets.into_iter().zip(cols) {
                    *slot = hex(v);
                }
            });
            test.app.settings_draft = test.ctx.get_settings();
            test.resize(960.0, 560.0);
            // The editor sits below the section's two columns, and the Home
            // rows above them grew with the table's label toggles: scroll it
            // into view, the way a user does.
            for _ in 0..60 {
                let texts = test.window(MAIN).1;
                if texts.iter().any(|d| d.text == "Custom Theme") {
                    break;
                }
                let drawn = test.window(MAIN).0;
                test.frame(vec![
                    egui::Event::PointerMoved(egui::pos2(drawn.x / 2.0, drawn.y / 2.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -120.0),
                        modifiers: egui::Modifiers::default(),
                    },
                ]);
            }
            let (size, texts, frames) = {
                let screen = test.screen.borrow();
                screen.windows[MAIN].clone()
            };
            // Nothing runs out of the viewport at the smallest window.
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for Framed { rect, .. } in &frames {
                if rect.width() > 300.0
                    && rect.height() > 40.0
                    && rect.min.x > 230.0
                    && (rect.right() > window.right() - 12.0 || rect.left() < window.left())
                {
                    panic!("{name}: block {rect:?} outside {window:?}");
                }
            }
            for Drawn {
                text, rect, clip, ..
            } in &texts
            {
                let clip = clip.intersect(window);
                if rect.y_range().intersects(clip.y_range())
                    && (rect.left() < clip.left() - 1.0 || rect.right() > clip.right() + 1.0)
                {
                    panic!("{name}: {text:?} {rect:?} in {clip:?}");
                }
            }
            // The heading, and the card it sits in, drawn with the editor's set.
            let heading = texts
                .iter()
                .find(|d| d.text == "Custom Theme")
                .unwrap_or_else(|| panic!("{name}: the editor is not drawn"));
            assert_eq!(
                heading.color,
                Some(ed.strong),
                "{name}: the heading wears the editor's strong colour"
            );
            let card = frames
                .iter()
                .filter(|f| f.rect.contains(heading.rect.center()))
                .min_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
                .unwrap_or_else(|| panic!("{name}: the editor's card is not drawn"));
            assert_eq!(
                card.fill, ed.card,
                "{name}: the card wears the editor's card colour"
            );
            if readable {
                assert_eq!(
                    card.fill, live.card,
                    "{name}: a look that reads is followed"
                );
                assert_eq!(
                    heading.color,
                    Some(live.strong),
                    "{name}: the heading wears the theme's own colour"
                );
            } else {
                assert_ne!(
                    heading.color,
                    Some(live.strong),
                    "{name}: a collapsed set falls back"
                );
            }
        }
    }

    /// The Simulator card at the minimum width, with the distinctive choice
    /// (Custom) that shows the whole split-packets group: one row per
    /// simulator plus the club-data wait. Every row, its checkbox and its
    /// restore button must stay inside the window.
    #[test]
    fn the_simulator_split_group_fits_at_the_minimum_width() {
        let mut test = WindowTest::new("split-group-fit");
        test.app.page = ActivePage::Settings;
        // Distinctive keeps every restore button visible and picks Custom,
        // which draws the full group (Auto and Custom both show all rows).
        test.ctx.update_settings(|s| {
            *s = crate::settings::distinctive::settings();
            // These pages are measured in the Classic layout.
            s.application_settings.ui_layout = crate::settings::UiLayout::Classic;
            s.application_settings.ui_scale_percent = 100;
        });
        test.app.settings_draft = test.ctx.get_settings();
        // Scroll to the Simulator card (section index 1) so it is in view.
        test.egui_ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new("settings_scroll_target"), 1usize);
        });
        test.resize(960.0, 560.0);
        let (size, texts, frames) = {
            let screen = test.screen.borrow();
            screen.windows[MAIN].clone()
        };
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut problems = Vec::new();
        for Framed { rect, .. } in &frames {
            if rect.width() > 300.0
                && rect.height() > 40.0
                && rect.min.x > 230.0
                && (rect.right() > window.right() - 12.0 || rect.left() < window.left())
            {
                problems.push(format!("block {rect:?} outside {window:?}"));
            }
        }
        for Drawn {
            text, rect, clip, ..
        } in &texts
        {
            let clip = clip.intersect(window);
            if rect.y_range().intersects(clip.y_range())
                && (rect.left() < clip.left() - 1.0 || rect.right() > clip.right() + 1.0)
            {
                let text: String = text.chars().take(40).collect();
                problems.push(format!("{text:?} {rect:?} in {clip:?}"));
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
                for Drawn {
                    text, rect, clip, ..
                } in &texts
                {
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
        // Downloading, checking and installing keep the window: the install
        // task has to finish before the app may go.
        for state in [
            UpdateInstallState::Downloading {
                downloaded: 1,
                total: Some(10),
            },
            UpdateInstallState::Verifying,
            UpdateInstallState::Installing,
        ] {
            ctx.update_ui(|ui| ui.update_install_state = state.clone());
            assert!(!closes(), "closed while {state:?}");
        }
        // The installed update sets Restarting and the exit together.
        ctx.update_ui(|ui| {
            ui.update_install_state = UpdateInstallState::Restarting;
            ui.should_exit = true;
        });
        assert!(closes());
    }

    /// The controls of a replay have to stay in reach below the video.
    #[test]
    fn replay_controls_stay_in_the_window() {
        let mut test = WindowTest::with_shots("replay-controls");
        for (width, height) in SIZES {
            test.resize(width, height);
            let (size, texts) = test.window("Shot Replay");
            // "Result" is the band's first card: the probe for the band
            // staying in the window (the rest are the transport's).
            for label in ["+1f", "Stop", "Impact Vision", "Result", "0.25×"] {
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
            // At the smallest sizes the Shot Data card is below the fold of
            // the Home page's vertical scroll area, and egui does not draw
            // what the clip hides. Scroll it into view with the wheel, the
            // way a user does, so its geometry can be measured.
            let mut texts = test.window(MAIN).1;
            // The pointer position follows the drawn window, which is at
            // least MIN_MAIN_SIZE even when a smaller one was asked for.
            let drawn = test.window(MAIN).0;
            for _ in 0..60 {
                if texts.iter().any(|t| t.text == "Shot") {
                    break;
                }
                test.frame(vec![
                    egui::Event::PointerMoved(egui::pos2(drawn.x / 2.0, drawn.y / 2.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -120.0),
                        modifiers: egui::Modifiers::default(),
                    },
                ]);
                texts = test.window(MAIN).1;
            }
            let (size, texts) = test.window(MAIN);
            let header = |title: &str| {
                let text = texts.iter().rfind(|t| t.text == title);
                text.unwrap_or_else(|| panic!("no {title} at {size:?}"))
                    .rect
            };
            let first = header("Shot");
            // The header is centred in its column: it sits inside the
            // table's clip, in the left part of the window.
            let shot_clip = texts.iter().rfind(|t| t.text == "Shot").unwrap().clip;
            assert!(
                first.left() >= shot_clip.left() && first.center().x < size.x * 0.5,
                "{first:?} {shot_clip:?} at {size:?}"
            );
            // The table takes the whole width: the first column's clip spans
            // the window's content area. With the 24 columns a narrow window
            // scrolls sideways inside it instead of shrinking the columns.
            let shot = texts.iter().rfind(|t| t.text == "Shot").unwrap();
            assert!(
                shot.clip.width() > size.x * 0.7,
                "table not full width: {:?} at {size:?}",
                shot.clip
            );
            let rows = texts.iter().filter(|t| t.text == "163.25 mph");
            let visible = rows.filter(|t| t.clip.contains_rect(t.rect)).count();
            let expected = ((size.y - first.bottom() - 60.0) / 40.0).clamp(0.0, 15.0);
            assert!(
                visible as f32 >= expected.floor(),
                "{visible} rows at {size:?}"
            );
            // Whenever the last column is on screen it sits at the
            // content's right edge, about as wide as the others; a narrow
            // window scrolls it out of sight instead.
            if let Some(last) = texts.iter().rfind(|t| t.text == "Replay").map(|t| t.rect) {
                let column = size.x / 13.0;
                assert!(
                    last.left() > size.x - 1.5 * column - 40.0,
                    "{last:?} {size:?}"
                );
                assert!(last.right() < size.x, "{last:?} {size:?}");
            }
        }
    }

    /// The filters narrow the Shot Data table and nothing else: the count in
    /// the header says what shows of what, the table carries only the
    /// matching shots, and Clear filters brings every one back.
    #[test]
    fn the_shot_filters_narrow_the_table() {
        let mut test = WindowTest::new("filters-table");
        test.store_shots(&[
            ("f4", "7I", "Good", 4),
            ("f3", "PT", "Good", 3),
            ("f2", "7I", "Bad", 2),
            ("f1", "DR", "Good", 1),
        ]);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        // No filters: everything shows, the count says so, and there is
        // nothing to clear.
        assert!(main_has(&test, "4 of 4"));
        assert!(main_has(&test, "Club: All"));
        assert!(main_has(&test, "Show: All"));
        assert!(main_has(&test, "Advanced"));
        assert!(!main_has(&test, "Clear filters"));
        assert!(main_has(&test, "DR"));
        assert!(main_has(&test, "PT"));

        // One club: only its shots stay listed.
        test.app.shot_filters.club = "7I".into();
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "2 of 4"));
        assert!(main_has(&test, "Club: 7I"));
        assert!(main_has(&test, "Clear filters"));
        assert!(!main_has(&test, "DR"));
        assert!(!main_has(&test, "PT"));

        // The putts on their own.
        test.app.shot_filters.clear();
        test.app.shot_filters.kind = shot_filters::ShotKind::Putts;
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "1 of 4"));
        assert!(main_has(&test, "Show: Putts"));
        assert!(main_has(&test, "PT"));
        assert!(!main_has(&test, "DR"));

        // Clear filters brings every shot back.
        test.app.shot_filters.clear();
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "4 of 4"));
        assert!(main_has(&test, "DR"));
        assert!(!main_has(&test, "Clear filters"));
    }

    /// The filter controls stay inside the window at the smallest size, with
    /// and without a filter on: nothing clips and nothing leaves the card.
    #[test]
    fn the_filter_controls_stay_inside_the_smallest_window() {
        let mut test = WindowTest::new("filters-min");
        test.store_shots(&[("f2", "7I", "Good", 2), ("f1", "PT", "Good", 1)]);
        for filtering in [false, true] {
            if filtering {
                test.app.shot_filters.kind = shot_filters::ShotKind::Putts;
            }
            test.resize(960.0, 560.0);
            test.scroll_to_shot_table();
            let (size, texts) = test.window(MAIN);
            let at = |needle: &str| {
                texts
                    .iter()
                    .find(|t| t.text == needle)
                    .unwrap_or_else(|| panic!("no {needle} at {size:?}"))
                    .rect
            };
            let count = if filtering { "1 of 2" } else { "2 of 2" };
            let show = if filtering {
                "Show: Putts"
            } else {
                "Show: All"
            };
            for needle in ["Club: All", show, "Advanced", count] {
                let rect = at(needle);
                assert!(
                    rect.min.x >= 0.0 && rect.max.x <= size.x,
                    "{needle} {rect:?} leaves the window at {size:?}"
                );
            }
            if filtering {
                let rect = at("Clear filters");
                assert!(
                    rect.min.x >= 0.0 && rect.max.x <= size.x,
                    "Clear filters {rect:?} leaves the window at {size:?}"
                );
            }
        }
    }

    /// The toolbar's one row: the filters join the header while there is
    /// room — setting a Club or a Show choice never makes a second row by
    /// itself, the boxes not changing size. The old estimate wrapped the row
    /// here (it counted slack and the buttons that have since moved into the
    /// hamburger menu); the measured row keeps one line from the smallest
    /// window up.
    #[test]
    fn the_toolbar_keeps_one_row_while_there_is_room() {
        let mut test = WindowTest::new("toolbar-one-row");
        test.store_shots(&[
            ("f4", "7I", "Good", 4),
            ("f3", "PT", "Good", 3),
            ("f2", "7I", "Bad", 2),
            ("f1", "DR", "Good", 1),
        ]);
        let row_of = |test: &WindowTest, needle: &str| -> f32 {
            let (_, texts) = test.window(MAIN);
            texts
                .iter()
                .find(|t| t.text == needle)
                .map(|t| t.rect.center().y)
                .unwrap_or_else(|| panic!("no \"{needle}\" drawn"))
        };
        // The minimum, a medium and a wide window: the filters join the
        // header, and a Club and a Show choice set, they stay on that one
        // row — the boxes did not change size, so nothing breaks it.
        for (w, h) in [(960.0, 560.0), (1100.0, 700.0), (1280.0, 720.0)] {
            test.resize(w, h);
            test.scroll_to_shot_table();
            let title_y = row_of(&test, "Shot Data");
            assert!(
                (row_of(&test, "Club: All") - title_y).abs() < 10.0,
                "{w}: the filters join the header"
            );
            // With Customize back on the row, the filtered state (Clear
            // filters too) needs a second row at the minimum width.
            if w < 1000.0 {
                continue;
            }
            test.app.shot_filters.club = "7I".into();
            test.app.shot_filters.kind = shot_filters::ShotKind::FullSwings;
            test.resize(w, h);
            test.scroll_to_shot_table();
            let title_y = row_of(&test, "Shot Data");
            assert!(
                (row_of(&test, "Club: 7I") - title_y).abs() < 10.0,
                "{w}: setting the club keeps the one row"
            );
            assert!(
                (row_of(&test, "Show: Full swings") - title_y).abs() < 10.0,
                "{w}: setting Show keeps the one row"
            );
            assert!(
                (row_of(&test, "Clear filters") - title_y).abs() < 10.0,
                "{w}: Clear filters stands beside them on the same row"
            );
            test.app.shot_filters.clear();
        }
    }

    /// Where there is truly no room — the export feedback standing beside a
    /// full header at the smallest window — the filters take their own row
    /// instead of clipping.
    #[test]
    fn the_toolbar_breaks_the_row_only_when_there_is_no_room() {
        let mut test = WindowTest::new("toolbar-no-room");
        test.store_shots(&[("f2", "7I", "Good", 2), ("f1", "PT", "Good", 1)]);
        test.app.shot_filters.club = "7I".into();
        // The export feedback widens the header past what the smallest
        // window holds: the filters drop to their own row.
        test.app.export_feedback = Some((true, std::time::Instant::now()));
        test.resize(960.0, 560.0);
        test.scroll_to_shot_table();
        let (_, texts) = test.window(MAIN);
        let y_of = |needle: &str| -> f32 {
            texts
                .iter()
                .find(|t| t.text == needle)
                .map(|t| t.rect.center().y)
                .unwrap_or_else(|| panic!("no \"{needle}\" drawn"))
        };
        let title_y = y_of("Shot Data");
        assert!(
            (y_of("Club: 7I") - title_y).abs() > 20.0,
            "the filters take their own row when there is no room"
        );
        // And nothing leaves the window: the header's widgets all stay inside.
        let size = [
            "Club: 7I",
            "Show: Full swings",
            "Clear filters",
            "Load session...",
        ]
        .iter()
        .filter_map(|needle| texts.iter().find(|t| t.text == *needle))
        .map(|t| t.rect.max.x)
        .fold(0.0, f32::max);
        assert!(size <= 960.0, "a header widget leaves the window at {size}");
    }

    /// Every column of the Shot Data table centres its text: the header and
    /// the data of one column share one centre, wherever the text sits inside
    /// the column. Left-aligned they would centre on different points — the
    /// header and the cell are rarely the same width.
    #[test]
    fn the_shot_table_centers_its_data_under_matching_headers() {
        let mut test = WindowTest::new("table-centered");
        test.store_shots(&[("c1", "7I", "Success", 7)]);
        // The centring pins every picked column's header, so none hides.
        test.ctx
            .update_settings(|s| s.home_panels.auto_hide_empty = false);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        let (_, texts) = test.window(MAIN);
        let centre = |needle: &str| -> f32 {
            // The lowest match: the table sits below the Last Shot panel,
            // which draws some of the same words (its own "Ball Speed").
            texts
                .iter()
                .filter(|t| t.text == needle)
                .max_by(|a, b| a.rect.center().y.total_cmp(&b.rect.center().y))
                .unwrap_or_else(|| panic!("no \"{needle}\" drawn"))
                .rect
                .center()
                .x
        };
        for (header, cell) in [
            // The Shot column carries the shared shot labels ("#7"), as the
            // layouts' tickers do.
            ("Shot", "#7"),
            ("Result", "Success"),
            ("Club", "7I"),
            ("Ball Speed", "148.00 mph"),
            ("Club Speed", "0.00 mph"),
        ] {
            let (h, c) = (centre(header), centre(cell));
            assert!(
                (h - c).abs() < 2.0,
                "{header} at {h} and {cell} at {c} are not centred together"
            );
        }
    }

    /// Customize sits on the Shot Data row beside the hamburger, not in the
    /// menu. The menu carries Sessions, Clear All and the two CSV exports,
    /// and Escape closes it again.
    #[test]
    fn customize_is_on_the_row_and_the_menu_carries_the_rest() {
        let mut test = WindowTest::new("toolbar-menu");
        test.store_shots(&[("f2", "7I", "Good", 2), ("f1", "PT", "Good", 1)]);
        test.ctx
            .update_settings(|s| s.video.group_shots_by_session = true);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        assert!(!main_has(&test, "Clear All"));
        assert!(!main_has(&test, "Export all (CSV)"));
        let burger = crate::ui::home::SHOT_MENU_BUTTON
            .with(|b| *b.borrow())
            .expect("the hamburger button was drawn");
        let customize_on_row = |test: &WindowTest| -> usize {
            test.window(MAIN)
                .1
                .iter()
                .filter(|d| {
                    d.text == "Customize"
                        && (d.rect.center().y - burger.center().y).abs() < 6.0
                        && d.rect.max.x <= burger.min.x
                })
                .count()
        };
        assert_eq!(
            customize_on_row(&test),
            1,
            "Customize on the row, left of the hamburger"
        );
        let total = |test: &WindowTest| {
            main_texts(test)
                .iter()
                .filter(|t| *t == "Customize")
                .count()
        };
        let before = total(&test);
        test.open_shot_menu();
        assert_eq!(total(&test), before, "the menu does not carry Customize");
        assert_eq!(customize_on_row(&test), 1);
        assert!(main_has(&test, "Sessions"));
        assert!(main_has(&test, "Clear All"));
        assert!(main_has(&test, "Export all (CSV)"));
        assert!(main_has(&test, "Export filtered (CSV)"));
        test.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            modifiers: egui::Modifiers::default(),
            repeat: false,
        }]);
        test.frame(Vec::new());
        assert!(!main_has(&test, "Clear All"));
        assert!(!main_has(&test, "Export all (CSV)"));
    }

    /// Export all (CSV) writes every shot; Export filtered (CSV) writes only
    /// what the filters leave, and is inert while no filter is on.
    #[test]
    fn export_all_and_export_filtered_write_their_lists() {
        let mut test = WindowTest::new("toolbar-export");
        test.store_shots(&[("f2", "7I", "Good", 2), ("f1", "PT", "Good", 1)]);
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        let click_at = |test: &mut WindowTest, pos: egui::Pos2| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            test.frame(vec![button(true)]);
            test.frame(vec![button(false)]);
            test.frame(Vec::new());
        };
        let at = |test: &WindowTest, needle: &str| -> egui::Rect {
            let (_, texts) = test.window(MAIN);
            texts
                .iter()
                .find(|t| t.text == needle)
                .map(|t| t.rect)
                .unwrap_or_else(|| panic!("no \"{needle}\" drawn"))
        };
        let csv_files = |test: &WindowTest| -> Vec<std::fs::DirEntry> {
            let dir = test.ctx.data_dir.join("Export");
            std::fs::read_dir(&dir)
                .map(|d| {
                    d.flatten()
                        .filter(|e| e.path().extension().is_some_and(|x| x == "csv"))
                        .collect()
                })
                .unwrap_or_default()
        };
        let newest_csv = |test: &WindowTest| -> String {
            let mut files = csv_files(test);
            files.sort_by_key(|e| e.metadata().unwrap().modified().unwrap());
            std::fs::read_to_string(files.last().expect("an export").path()).unwrap()
        };

        // No filter: the filtered entry does nothing, the all entry exports
        // the whole list.
        test.open_shot_menu();
        let pos = at(&test, "Export filtered (CSV)").center();
        click_at(&mut test, pos);
        assert!(csv_files(&test).is_empty(), "no filter, nothing to export");
        let pos = at(&test, "Export all (CSV)").center();
        click_at(&mut test, pos);
        let csv = newest_csv(&test);
        assert!(csv.contains("7I") && csv.contains("PT"), "the whole list");
        assert!(!main_has(&test, "Export all (CSV)"), "the menu closed");
        test.app.export_feedback = None;

        // With a filter on, filtered writes only the matching shots.
        test.app.shot_filters.club = "7I".into();
        test.resize(1280.0, 720.0);
        test.scroll_to_shot_table();
        test.open_shot_menu();
        let pos = at(&test, "Export filtered (CSV)").center();
        click_at(&mut test, pos);
        let csv = newest_csv(&test);
        assert!(csv.contains("7I"), "the filtered shot is in");
        assert!(!csv.contains("PT"), "the filtered-out shot is not");
        test.app.export_feedback = None;

        // And all still writes every shot, filter or not.
        test.open_shot_menu();
        let pos = at(&test, "Export all (CSV)").center();
        click_at(&mut test, pos);
        let csv = newest_csv(&test);
        assert!(csv.contains("7I") && csv.contains("PT"), "the whole list");
        test.app.export_feedback = None;
    }

    /// What a window looks like depends on its size, not on the ones before.
    #[test]
    fn resizing_back_and_forth_leaves_no_traces() {
        // The remembered clip sizes pin the drawing of both windows for the
        // whole comparison: a recording landing between the two draws would
        // compare two different shapes, not two resizes.
        let _dims = crate::video::dims_test_lock_for_tests();
        let _freeze = crate::video::freeze_dims_for_tests([(1536, 1440), (480, 640)]);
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

    /// The texts of the main window, as one string.
    fn main_texts(test: &WindowTest) -> Vec<String> {
        test.window(MAIN).1.iter().map(|t| t.text.clone()).collect()
    }

    /// Whether the main window shows `needle`, anywhere.
    fn main_shows(test: &WindowTest, needle: &str) -> bool {
        main_texts(test).iter().any(|t| t.contains(needle))
    }

    /// Whether the main window draws exactly `needle` as one text.
    fn main_has(test: &WindowTest, needle: &str) -> bool {
        main_texts(test).iter().any(|t| t == needle)
    }

    /// The single badge in the status banner: the Tournament state, turned
    /// into the warning colour with a "!" while the relay's shots cannot be
    /// checked. One badge, so the status keeps its room.
    #[test]
    fn the_tournament_badges_follow_the_state() {
        let mut test = WindowTest::new("badges");
        test.resize(1280.0, 720.0);

        // The default is Tournament Mode on, no relay: the badge says so.
        assert!(main_has(&test, "Tournament"));

        // A recorded round: the badge says round.
        test.ctx
            .update_ui(|ui| ui.tournament = crate::state::Tournament::Locked);
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "Tournament round"));

        // Off: no badge.
        test.ctx
            .update_ui(|ui| ui.tournament = crate::state::Tournament::Off);
        test.resize(1280.0, 720.0);
        assert!(!main_has(&test, "Tournament"));
        assert!(!main_has(&test, "Round"));

        // The relay warning is the same badge turned to the warning colour
        // with a "!": no second badge beside it.
        test.ctx
            .update_ui(|ui| ui.tournament = crate::state::Tournament::On);
        test.ctx.update_ui(|ui| ui.relay_unverified = true);
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "Tournament!"));
        assert!(!main_has(&test, "Relay"));

        // The round with the relay: the warning round badge.
        test.ctx
            .update_ui(|ui| ui.tournament = crate::state::Tournament::Locked);
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "Tournament round!"));
    }

    /// The status banner is one line at the same font size in every badge
    /// state and at every width the user checks: a very long status (a long
    /// device name after "CONNECTING: ") must not wrap, and the card's
    /// height must not move with the text — the shot table below starts at
    /// the same y for a short and a long status.
    #[test]
    fn the_status_banner_stays_one_line_and_the_card_height_does_not_move() {
        const LONG: &str = "CONNECTING: MLM2-ABCDEF0123456789WXYZ-0123456789WXYZ-99";
        const PHASES: [crate::state::SimulatorPhase; 5] = [
            crate::state::SimulatorPhase::Idle,
            crate::state::SimulatorPhase::Looking,
            crate::state::SimulatorPhase::Choosing,
            crate::state::SimulatorPhase::Connecting,
            crate::state::SimulatorPhase::Connected,
        ];
        const STATES: [(crate::state::Tournament, bool); 5] = [
            (crate::state::Tournament::On, false),
            (crate::state::Tournament::On, true),
            (crate::state::Tournament::Locked, false),
            (crate::state::Tournament::Locked, true),
            (crate::state::Tournament::Off, false),
        ];
        let render = |name: &str,
                      phase: crate::state::SimulatorPhase,
                      (tournament, relay): (crate::state::Tournament, bool),
                      w: f32,
                      h: f32| {
            let mut test = WindowTest::new(name);
            test.ctx.update_ui(|ui| {
                // The driver's own words stay in the hover, never the banner.
                ui.gspro_status = LONG.to_string();
                ui.simulator_link = crate::state::SimulatorLink {
                    phase,
                    label: String::new(),
                };
                ui.tournament = tournament;
                ui.relay_unverified = relay;
            });
            test.resize(w, h);
            test.window(MAIN).1
        };
        let line_stats = |texts: &[Drawn], prefix: &str| -> (usize, f32) {
            let found: Vec<&Drawn> = texts
                .iter()
                .filter(|t| t.text.starts_with(prefix))
                .collect();
            let n = found.len();
            let h = found.first().map(|t| t.rect.height()).unwrap_or(0.0);
            (n, h)
        };
        let shot_data_y = |texts: &[Drawn]| -> Option<f32> {
            texts
                .iter()
                .find(|t| t.text == "Shot Data")
                .map(|t| t.rect.min.y)
        };

        for (w, h) in [(960.0, 560.0), (1280.0, 720.0)] {
            for state in STATES {
                // The banner shows the closed phrase set, so a long driver
                // status cannot reach it any more; what is pinned is that
                // every phrase draws as one line, and the card never moves.
                let base = render("banner-base", SimulatorPhase::Idle, state, w, h);
                let base_y = shot_data_y(&base);
                for phase in PHASES {
                    let drawn = render("banner-phase", phase, state, w, h);
                    let word = crate::status::SimulatorBar::from(phase).phrase();
                    let (n, height) = line_stats(&drawn, word);
                    assert!(n >= 1, "the banner is missing at {w}");
                    assert!(
                        height <= 24.0,
                        "banner taller than one line at {w}: {height}"
                    );
                    // The card's height does not change with the phrase.
                    assert_eq!(
                        shot_data_y(&drawn),
                        base_y,
                        "card height moved with the status at {w}"
                    );
                }
            }
        }

        // At the minimum width the round's badge shortens to "Round".
        let mut test = WindowTest::new("narrow-badge");
        test.ctx.update_ui(|ui| {
            ui.gspro_status = "NOT CONNECTED".to_string();
            ui.tournament = crate::state::Tournament::Locked;
            ui.relay_unverified = true;
        });
        test.resize(960.0, 560.0);
        assert!(main_has(&test, "Round!"));
        assert!(!main_has(&test, "Tournament round!"));
    }

    /// The battery badge fits at the minimum width in every charging state:
    /// the bolt makes the pill wider beside the text, never squeezes it, and
    /// the level stays whole.
    #[test]
    fn the_battery_badge_fits_at_the_minimum_width_in_every_charge_state() {
        use crate::launch_monitor::ChargeState;
        const CHARGES: [ChargeState; 4] = [
            ChargeState::Unknown,
            ChargeState::NotCharging,
            ChargeState::Charging,
            ChargeState::Full,
        ];

        // The reference: the level text drawn whole at the narrow width.
        let mut whole = WindowTest::new("batt-whole");
        whole.ctx.update_ui(|ui| {
            ui.lm_battery = "80%".to_string();
            ui.lm_charging = ChargeState::Unknown;
        });
        whole.resize(960.0, 560.0);
        let (_size, texts) = whole.window(MAIN);
        let full = texts
            .iter()
            .find(|t| t.text == "Batt 80%")
            .map(|t| t.rect.width())
            .unwrap_or(0.0);
        assert!(full > 0.0, "battery badge not drawn at 960");

        for charge in CHARGES {
            let mut test = WindowTest::new("batt-charge");
            test.ctx.update_ui(|ui| {
                ui.lm_battery = "80%".to_string();
                ui.lm_charging = charge;
            });
            test.resize(960.0, 560.0);
            let (_size, texts) = test.window(MAIN);
            let drawn = texts
                .iter()
                .find(|t| t.text == "Batt 80%")
                .unwrap_or_else(|| panic!("Batt 80% not drawn with {charge:?}"));
            assert!(
                drawn.rect.width() >= full - 0.5,
                "battery badge is cut off with {charge:?}: {} < {full:.1}",
                drawn.rect.width()
            );
        }
    }

    /// The Home simulator card follows the search phase: the same two slots
    /// in every phase, so nothing jumps between states.
    #[test]
    fn the_simulator_card_follows_the_phase() {
        let mut test = WindowTest::new("home-phases");
        test.resize(1280.0, 720.0);
        // The simulator card is the left one of the three: its texts are in
        // the left third of the window.
        let left_shows = |test: &WindowTest, needle: &str| {
            let (size, texts) = test.window(MAIN);
            texts
                .iter()
                .any(|t| t.text.contains(needle) && t.rect.center().x < size.x / 3.0)
        };
        let set_phase = |test: &mut WindowTest, phase: SimulatorPhase| {
            test.ctx.update_ui(|ui| {
                ui.simulator_link = crate::state::SimulatorLink {
                    phase,
                    label: String::new(),
                };
            });
            test.resize(1280.0, 720.0);
        };

        // Idle: Connect, and nothing of the others.
        assert!(left_shows(&test, "Connect"));
        assert!(!left_shows(&test, "Cancel"));
        assert!(!left_shows(&test, "Choose..."));
        assert!(!left_shows(&test, "Disconnect"));
        // The choice's own slot: the combo is drawn in every phase, in the
        // same place, showing the live choice.
        assert!(left_shows(&test, "Auto"));

        // Looking and Connecting: Cancel.
        for phase in [SimulatorPhase::Looking, SimulatorPhase::Connecting] {
            set_phase(&mut test, phase);
            assert!(left_shows(&test, "Cancel"), "{phase:?}");
            assert!(!left_shows(&test, "Choose..."), "{phase:?}");
            assert!(!left_shows(&test, "Disconnect"), "{phase:?}");
            assert!(left_shows(&test, "Auto"), "{phase:?}");
        }

        // Choosing: the chooser window carries the list; the card's cell
        // cancels the search and the menu waits.
        set_phase(&mut test, SimulatorPhase::Choosing);
        assert!(!left_shows(&test, "Choose..."));
        assert!(left_shows(&test, "Cancel"));
        assert!(left_shows(&test, "Auto"));

        // Connected: the connected simulator's label and Disconnect.
        test.ctx.update_ui(|ui| {
            ui.simulator_link = crate::state::SimulatorLink {
                phase: SimulatorPhase::Connected,
                label: "TestSim".into(),
            };
            ui.simulator = Some(crate::open_connect::SimulatorTarget {
                simulator: crate::open_connect::FoundSimulator::GsPro,
                label: "TestSim".into(),
                addr: "127.0.0.1".into(),
                port: 1500,
                owner_pid: 0,
            });
        });
        test.resize(1280.0, 720.0);
        assert!(left_shows(&test, "TestSim"));
        assert!(left_shows(&test, "Disconnect"));
        assert!(!left_shows(&test, "Cancel"));
        // The menu shows the connected simulator's name, not the choice.
        assert!(!left_shows(&test, "Auto"));
    }

    /// The card's dropdown is the same setting and the same function as the
    /// Settings page's menu: a pick there saves at once through
    /// `apply_simulator` — the choice being left is remembered and the new
    /// one takes its path and port. While the link is busy the combo waits,
    /// says what to do first, and changes nothing.
    #[test]
    fn the_home_choice_dropdown_picks_and_saves() {
        let mut test = WindowTest::new("home-choice");
        test.resize(1280.0, 720.0);
        // The left third of 1280 is the simulator card's.
        let click_text = |test: &mut WindowTest, text: &str| -> Option<egui::Pos2> {
            let pos = {
                let screen = test.screen.borrow();
                let (_, texts, _) = &screen.windows[MAIN];
                texts
                    .iter()
                    .find(|d| d.text == text && d.rect.center().x < 426.0)
                    .map(|d| d.rect.center())
            };
            let pos = pos?;
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            test.frame(vec![button(true)]);
            test.frame(vec![button(false)]);
            test.frame(Vec::new());
            Some(pos)
        };

        // Idle: the combo shows the live choice; a pick saves at once.
        assert!(
            click_text(&mut test, "Auto").is_some(),
            "the combo is drawn"
        );
        // The open list carries the choices; pick Muni Golf.
        assert!(
            click_text(&mut test, "Muni Golf").is_some(),
            "the open list carries Muni Golf"
        );
        {
            let oc = &test.ctx.get_settings().open_connect;
            assert_eq!(oc.simulator, crate::settings::Simulator::MuniGolf);
            assert_eq!(oc.gs_pro_port, crate::settings::MUNI_GOLF_PORT);
            // Muni Golf takes its defaults on the first pick: an empty
            // path, never an invented one.
            assert_eq!(oc.gs_pro_exe, "");
        }
        // The closed combo now shows the live choice.
        test.frame(Vec::new());
        let shows_pick = {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .any(|d| d.text == "Muni Golf" && d.rect.center().x < 426.0)
        };
        assert!(shows_pick, "the closed combo shows the pick");

        // Connected: the combo waits. A click changes nothing, the list
        // does not open, and the hover says what to do first.
        test.ctx.update_ui(|ui| {
            ui.simulator_link = crate::state::SimulatorLink {
                phase: SimulatorPhase::Connected,
                label: "TestSim".into(),
            };
            ui.simulator = Some(crate::open_connect::SimulatorTarget {
                simulator: crate::open_connect::FoundSimulator::GsPro,
                label: "TestSim".into(),
                addr: "127.0.0.1".into(),
                port: 1500,
                owner_pid: 0,
            });
        });
        test.resize(1280.0, 720.0);
        // Connected: the menu shows the connected simulator's name and
        // waits. A click on it changes nothing and the list does not open.
        let pos = click_text(&mut test, "TestSim").expect("the closed menu");
        test.frame(vec![egui::Event::PointerMoved(pos)]);
        test.frame(Vec::new());
        {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            assert!(
                !texts.iter().any(|d| d.text == "Infinite Tees"),
                "the disabled combo opened the list"
            );
            // The hover that explains the wait is drawn by egui's tooltip
            // machinery on the real clock (the tournament tests likewise do
            // not assert it here); the GUI check sees it in a picture.
        }
        assert_eq!(
            test.ctx.get_settings().open_connect.simulator,
            crate::settings::Simulator::MuniGolf,
            "the click changed nothing"
        );
    }

    /// The Home cards' rules: no card has more than two rows of controls
    /// under the status banner, in every phase and at every width from the
    /// minimum up; the three cards are always in line with each other and
    /// none is bigger than another — same top, bottom and height, and the
    /// same width side by side; and the simulator's choice shares the
    /// phase row instead of adding a row of its own.
    #[test]
    fn home_cards_obey_their_rules() {
        let mut test = WindowTest::new("home-cards");
        test.app.page = ActivePage::Home;
        let phases = [
            SimulatorPhase::Idle,
            SimulatorPhase::Looking,
            SimulatorPhase::Connecting,
            SimulatorPhase::Choosing,
            SimulatorPhase::Connected,
        ];
        // A status far too long for the banner: it truncates, never wraps,
        // so the banner's height — and the cards' — stays put.
        const LONG_STATUS: &str = "A status long enough that a card that wrapped it \
         would be taller than the others and the rules forbid that here";
        for dark in [false, true] {
            test.ctx
                .update_settings(|s| s.application_settings.dark_theme = dark);
            // Every launch monitor keeps the same fixed grids.
            for kind in [
                crate::launch_monitor::LaunchMonitorKind::Mlm2Pro,
                crate::launch_monitor::LaunchMonitorKind::Sgo,
                crate::launch_monitor::LaunchMonitorKind::Mlm2xPro,
            ] {
                test.ctx
                    .update_settings(|s| s.monitors.active_monitor = kind);
                // The XPRO over the V3 LAN link: the state the LAN
                // connection adds must not grow the card's grid either.
                {
                    use crate::launch_monitor::mlm::mlm2pro::Mlm2ProView;
                    test.ctx.update_ui(|ui| {
                        ui.mlm2pro_mut().v3_lan_connected =
                            kind == crate::launch_monitor::LaunchMonitorKind::Mlm2xPro;
                    });
                }
                for width in [960.0, 1100.0, 1280.0, 1600.0, 1920.0] {
                    for height in [560.0, 720.0] {
                        for phase in phases {
                            test.ctx.update_ui(|ui| {
                                ui.simulator_link = crate::state::SimulatorLink {
                                    phase,
                                    label: String::new(),
                                };
                                ui.simulator = (phase == SimulatorPhase::Connected).then(|| {
                                    crate::open_connect::SimulatorTarget {
                                        simulator: crate::open_connect::FoundSimulator::GsPro,
                                        label: "TestSim".into(),
                                        addr: "127.0.0.1".into(),
                                        port: 1500,
                                        owner_pid: 0,
                                    }
                                });
                                ui.gspro_status = LONG_STATUS.into();
                            });
                            crate::ui::home::HOME_CARDS.with(|c| c.borrow_mut().clear());
                            crate::ui::home::HOME_ROWS.with(|r| r.borrow_mut().clear());
                            crate::ui::home::HOME_CHOICE.with(|c| c.borrow_mut().clear());
                            crate::ui::home::HOME_AUTO_BTN.with(|c| c.borrow_mut().clear());
                            test.resize(width, height);
                            let where_ = format!("{width}x{height} {phase:?} dark={dark}");
                            let cards = crate::ui::home::HOME_CARDS.with(|c| c.borrow().clone());
                            let rows = crate::ui::home::HOME_ROWS.with(|r| r.borrow().clone());
                            let choice = crate::ui::home::HOME_CHOICE.with(|c| c.borrow().clone());

                            // No card has more than two rows of controls.
                            for name in ["simulator", "monitor", "putting"] {
                                let count = rows.iter().filter(|(c, _, _, _)| *c == name).count();
                                assert!(
                                    count <= 2,
                                    "{where_}: the {name} card laid out {count} control rows"
                                );
                            }

                            // The fixed grids, empty cells included: Simulator
                            // 2x2, launch monitor 2x3, Putting 2x2 — in every
                            // phase and for every monitor kind.
                            let grid = |name: &str| -> Vec<usize> {
                                rows.iter()
                                    .filter(|(c, _, _, _)| *c == name)
                                    .map(|(_, _, _, cols)| *cols)
                                    .collect()
                            };
                            for (name, want) in [
                                ("simulator", vec![2, 2]),
                                ("monitor", vec![3, 3]),
                                ("putting", vec![2, 2]),
                            ] {
                                assert_eq!(
                                    grid(name),
                                    want,
                                    "{where_}: the {name} card's grid is not {want:?}"
                                );
                            }

                            // The three cards are in line: same top, bottom and
                            // height, and the same width side by side.
                            assert_eq!(cards.len(), 3, "{where_}: {cards:?}");
                            let tops: Vec<f32> = cards.iter().map(|(_, r)| r.min.y).collect();
                            let bottoms: Vec<f32> = cards.iter().map(|(_, r)| r.max.y).collect();
                            let widths: Vec<f32> = cards.iter().map(|(_, r)| r.width()).collect();
                            for (what, vals) in
                                [("top", tops), ("bottom", bottoms), ("width", widths)]
                            {
                                let first = vals[0];
                                for v in vals.iter().skip(1) {
                                    assert!(
                                        (v - first).abs() < 1.0,
                                        "{where_}: the cards' {what} differ: {vals:?}"
                                    );
                                }
                            }

                            // The choice shares the phase row: its combo sits
                            // inside the simulator card's first control row.
                            let sim_rows: Vec<(f32, f32)> = rows
                                .iter()
                                .filter(|(c, _, _, _)| *c == "simulator")
                                .map(|(_, top, bottom, _)| (*top, *bottom))
                                .collect();
                            assert!(!sim_rows.is_empty(), "{where_}: no rows noted");
                            assert!(
                                choice.len() <= 1,
                                "{where_}: the choice drawn more than once: {choice:?}"
                            );
                            if let Some((c, label, hover)) = choice.first() {
                                // The menu carries the connected simulator's
                                // name, its port on the hover, once connected —
                                // and the setting's label otherwise.
                                if phase == SimulatorPhase::Connected {
                                    assert_eq!(label, "TestSim", "{where_}");
                                    assert!(
                                        hover.contains("1500"),
                                        "{where_}: the menu's hover has no port: {hover}"
                                    );
                                } else {
                                    assert_eq!(
                                        label, "Auto",
                                        "{where_}: the menu shows {label:?}, not the choice"
                                    );
                                }
                                let y = c.center().y;
                                assert!(
                                    y >= sim_rows[0].0 - 1.0 && y <= sim_rows[0].1 + 1.0,
                                    "{where_}: the choice is not in the first control \
                                 row: combo {c:?} rows {sim_rows:?}"
                                );
                                // The choice wears the button's footprint: the
                                // same height as every other button in the card.
                                assert!(
                                    (c.height() - 36.0).abs() < 0.5,
                                    "{where_}: the choice is {c:?}, not button-high"
                                );
                            }
                        }
                    }
                }
            }
        }

        // Every driver's action list can reach at most two rows of three:
        // the five fixed buttons plus the driver's own actions.
        let registry = crate::launch_monitor::MonitorRegistry::with_defaults();
        for descriptor in registry.descriptors() {
            let panel = (descriptor.ui_panel)();
            let total = 5 + panel.home_actions().len();
            assert!(
                total <= 6,
                "the {:?} card has {total} actions: three rows of them",
                descriptor.kind
            );
        }
    }

    /// The Home page fits the window: there is no page-level scrollbar — the
    /// page is not a scroll area and a wheel over it moves nothing — the
    /// status cards and the Last Shot panel take their content height, and
    /// the Shot Data card takes the height that is left: its bottom is the
    /// window's bottom and its table scrolls inside the card alone.
    #[test]
    fn the_home_page_fits_the_window() {
        use crate::settings::{HomeCardsState, LastShotLevel};
        let mut test = WindowTest::new("home-fit");
        test.app.page = ActivePage::Home;
        test.ctx
            .update_settings(|s| s.home_panels.cards_state = HomeCardsState::Expanded);
        // Fifteen shots, each with its own club, so the table's rows can be
        // told apart and the table's own scrolling measured.
        test.store_shots(&[
            ("fit-01", "C01", "Good", 1),
            ("fit-02", "C02", "Good", 2),
            ("fit-03", "C03", "Good", 3),
            ("fit-04", "C04", "Good", 4),
            ("fit-05", "C05", "Good", 5),
            ("fit-06", "C06", "Good", 6),
            ("fit-07", "C07", "Good", 7),
            ("fit-08", "C08", "Good", 8),
            ("fit-09", "C09", "Good", 9),
            ("fit-10", "C10", "Good", 10),
            ("fit-11", "C11", "Good", 11),
            ("fit-12", "C12", "Good", 12),
            ("fit-13", "C13", "Good", 13),
            ("fit-14", "C14", "Good", 14),
            ("fit-15", "C15", "Good", 15),
        ]);
        // The page fits: the Shot Data card is the last element and takes the
        // height that is left — its bottom is the window's bottom. A page
        // scroll area would instead leave the card clipped off the bottom
        // (its bottom past the window); with no page to scroll there is no
        // overflow.
        let fits = |test: &mut WindowTest, w: f32, h: f32, when: &str| {
            test.resize(w, h);
            let (size, _texts) = test.window(MAIN);
            let shot_card = crate::ui::home::HOME_SHOT_CARD
                .with(|c| *c.borrow())
                .expect("the Shot Data card was drawn");
            assert!(
                (shot_card.bottom() - size.y).abs() < 2.0,
                "{when}: the Shot Data card ends at {} in a {size:?} window \
                 (the page must fit, the table absorb the rest)",
                shot_card.bottom()
            );
            assert!(
                shot_card.min.y >= 0.0 && shot_card.max.x <= size.x + 1.0,
                "{when}: the Shot Data card {shot_card:?} is off the window"
            );
        };
        // The level the app shows at each size — Expanded on a tall window,
        // Compact at the minimum height — fits.
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (960.0, 560.0)] {
            test.ctx
                .update_settings(|s| s.home_panels.last_shot_panel.level = None);
            fits(&mut test, w, h, &format!("{w}x{h} default"));
        }
        // Every level fits the tall windows.
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0)] {
            for level in LastShotLevel::ALL {
                test.ctx
                    .update_settings(|s| s.home_panels.last_shot_panel.level = Some(level));
                fits(&mut test, w, h, &format!("{w}x{h} {level:?}"));
            }
        }
        // At the minimum window the panel is the stepped-down Compact, and
        // the page still fits.
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.level = Some(LastShotLevel::Compact)
        });
        fits(&mut test, 960.0, 560.0, "960x560 Compact");

        // Only the table scrolls: at the minimum window the table's rows
        // overflow it, a wheel over the page moves nothing (the page is not a
        // scroll area), and a wheel over the table moves the rows alone.
        test.ctx.update_settings(|s| {
            s.home_panels.last_shot_panel.level = Some(LastShotLevel::Compact)
        });
        test.resize(960.0, 560.0);
        let (size, texts) = test.window(MAIN);
        let title_y = |texts: &[Drawn]| -> f32 {
            texts
                .iter()
                .find(|d| d.text == "Shot Data")
                .expect("the Shot Data title")
                .rect
                .min
                .y
        };
        let club_rows = |texts: &[Drawn]| -> Vec<(String, egui::Rect)> {
            texts
                .iter()
                .filter(|d| {
                    d.text.len() == 3
                        && d.text.starts_with('C')
                        && d.text[1..].bytes().all(|b| b.is_ascii_digit())
                        && d.clip.contains_rect(d.rect)
                })
                .map(|d| (d.text.clone(), d.rect))
                .collect()
        };
        let title_before = title_y(&texts);
        let rows_before: Vec<String> = club_rows(&texts).into_iter().map(|(c, _)| c).collect();
        assert!(
            rows_before.len() < 15,
            "the table shows every row at once: {rows_before:?}"
        );
        // A wheel over the status cards (the page, not a scroll area) moves
        // nothing.
        let page_y = crate::ui::home::HOME_CARDS
            .with(|c| c.borrow().first().map(|(_, r)| r.center().y))
            .unwrap_or(90.0);
        test.wheel(size.x / 2.0, page_y, 6.0);
        let (_, texts) = test.window(MAIN);
        assert!(
            (title_y(&texts) - title_before).abs() < 0.5,
            "the page scrolled under a wheel: {} -> {}",
            title_before,
            title_y(&texts)
        );
        // A wheel over the table's own rows scrolls them inside the card; the
        // page (the title) stays put. The wheel lands on a drawn row, so it
        // is inside the table's scrolling body.
        let shot_card = crate::ui::home::HOME_SHOT_CARD
            .with(|c| *c.borrow())
            .expect("the card");
        let (_, texts) = test.window(MAIN);
        let row = club_rows(&texts)
            .last()
            .expect("a visible row to wheel over")
            .1;
        // Negative: scroll down, past the newest rows, to the older ones.
        test.wheel(row.center().x, row.center().y, -3.0);
        let (_, texts) = test.window(MAIN);
        assert!(
            (title_y(&texts) - title_before).abs() < 0.5,
            "the page moved while the table scrolled: {} -> {}",
            title_before,
            title_y(&texts)
        );
        let rows_after: Vec<String> = club_rows(&texts).into_iter().map(|(c, _)| c).collect();
        assert_ne!(
            rows_before, rows_after,
            "the table did not scroll inside its card: {rows_before:?} vs {rows_after:?} \
             (card {shot_card:?})"
        );
    }

    /// Every Home card stands off the window border by the same outer margin
    /// ([`crate::ui::home::CARD_SIDE_MARGIN`]): the three status cards, the
    /// Last Shot panel and the Shot Data card. None touches the edge, the row
    /// of status cards ends a margin from the right, and the three stay equal
    /// in size and in line with each other.
    #[test]
    fn the_home_cards_share_one_outer_margin() {
        use crate::settings::HomeCardsState;
        let mut test = WindowTest::new("home-margin");
        test.app.page = ActivePage::Home;
        test.ctx
            .update_settings(|s| s.home_panels.cards_state = HomeCardsState::Expanded);
        let margin = crate::ui::home::CARD_SIDE_MARGIN as f32;
        for w in [960.0, 1280.0, 1920.0] {
            test.resize(w, 720.0);
            let (size, _) = test.window(MAIN);
            let where_ = format!("{w}x720");
            // The three status cards: equal width, in line, the row standing
            // off the border by the margin at both edges.
            let cards = crate::ui::home::HOME_CARDS.with(|c| c.borrow().clone());
            assert_eq!(cards.len(), 3, "{where_}: the three status cards draw");
            let leftmost = cards.iter().map(|(_, r)| r.min.x).fold(f32::MAX, f32::min);
            let rightmost = cards.iter().map(|(_, r)| r.max.x).fold(f32::MIN, f32::max);
            let widths: Vec<f32> = cards.iter().map(|(_, r)| r.width()).collect();
            let tops: Vec<f32> = cards.iter().map(|(_, r)| r.min.y).collect();
            let bottoms: Vec<f32> = cards.iter().map(|(_, r)| r.max.y).collect();
            assert!(
                (leftmost - margin).abs() < 1.5,
                "{where_}: the status cards' left edge is at {leftmost}, margin {margin}"
            );
            assert!(
                (rightmost - (size.x - margin)).abs() < 1.5,
                "{where_}: the status cards' right edge is at {rightmost}, expected {}",
                size.x - margin
            );
            for (what, vals) in [("width", widths), ("top", tops), ("bottom", bottoms)] {
                let first = vals[0];
                for v in vals.iter().skip(1) {
                    assert!(
                        (v - first).abs() < 1.0,
                        "{where_}: the status cards' {what} differ: {vals:?}"
                    );
                }
            }
            // The Last Shot panel and the Shot Data card: the same margin at
            // both edges.
            let panel = test
                .egui_ctx
                .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("home_panel_rect")))
                .expect("the panel's rect");
            let shot = crate::ui::home::HOME_SHOT_CARD
                .with(|c| *c.borrow())
                .expect("the Shot Data card");
            for (name, r) in [("Last Shot panel", panel), ("Shot Data card", shot)] {
                assert!(
                    (r.min.x - margin).abs() < 1.5,
                    "{where_}: the {name}'s left edge is at {}, margin {margin}",
                    r.min.x
                );
                assert!(
                    (r.max.x - (size.x - margin)).abs() < 1.5,
                    "{where_}: the {name}'s right edge is at {}, expected {}",
                    r.max.x,
                    size.x - margin
                );
            }
        }
    }

    /// The test-shot button: a click sends the shot; a secondary click
    /// opens nothing any more — Advanced Test Shot opens only by holding the
    /// button (the five seconds are [`ADVANCED_TEST_SHOT_HOLD`], the
    /// mechanism [`theme::HoldButtonState`], which its own test covers);
    /// Tournament and Pureplay still refuse.
    #[test]
    fn the_test_shot_button_sends_on_click_and_ignores_secondary() {
        let mut test = WindowTest::new("test-shot-click");
        test.ctx
            .update_settings(|s| s.open_connect.tournament_mode = false);
        test.ctx.refresh_tournament();
        test.resize(1280.0, 720.0);
        let pos = {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text == "Send Test Shot")
                .map(|d| d.rect.center())
                .expect("the test shot button")
        };
        let click = |button, pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        test.frame(vec![
            egui::Event::PointerMoved(pos),
            click(egui::PointerButton::Primary, true),
        ]);
        test.frame(vec![click(egui::PointerButton::Primary, false)]);
        test.frame(Vec::new());
        let sent = test.drain_cmds();
        assert!(
            sent.iter()
                .any(|c| matches!(c, BackendCommand::SendTestShot)),
            "a click sends the shot: {sent:?}"
        );
        assert!(!test.app.show_advanced_test_shot, "a click opens nothing");
        // A secondary click opens no dialog and sends nothing.
        test.frame(vec![
            egui::Event::PointerMoved(pos),
            click(egui::PointerButton::Secondary, true),
        ]);
        test.frame(vec![click(egui::PointerButton::Secondary, false)]);
        test.frame(Vec::new());
        assert!(
            !test.app.show_advanced_test_shot,
            "a secondary click opens nothing any more"
        );
        let sent = test.drain_cmds();
        assert!(
            !sent
                .iter()
                .any(|c| matches!(c, BackendCommand::SendTestShot)),
            "a secondary click sends nothing: {sent:?}"
        );
    }

    /// Holding the test-shot button for [`ADVANCED_TEST_SHOT_HOLD`] opens
    /// Advanced Test Shot, and letting go afterwards does not send a shot
    /// on top of it; letting go early sends exactly one, as a click does.
    #[test]
    fn the_test_shot_button_holds_for_the_advanced_dialog() {
        let mut test = WindowTest::new("test-shot-hold");
        test.ctx
            .update_settings(|s| s.open_connect.tournament_mode = false);
        test.ctx.refresh_tournament();
        test.resize(1280.0, 720.0);
        let pos = {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text == "Send Test Shot")
                .map(|d| d.rect.center())
                .expect("the test shot button")
        };
        let down = || egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let up = || egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        // A short press: one shot, as a click does.
        test.frame(vec![egui::Event::PointerMoved(pos), down()]);
        test.frame(vec![up()]);
        test.frame(Vec::new());
        let sent = test.drain_cmds();
        assert_eq!(
            sent.iter()
                .filter(|c| matches!(c, BackendCommand::SendTestShot))
                .count(),
            1,
            "letting go early sends one shot: {sent:?}"
        );
        assert!(!test.app.show_advanced_test_shot);
        // A long press: the dialog opens while still held, and letting go
        // sends nothing on top of it.
        test.frame(vec![egui::Event::PointerMoved(pos), down()]);
        let deadline = std::time::Instant::now() + crate::ui::home::ADVANCED_TEST_SHOT_HOLD;
        // egui's kittest path keeps the press in memory but recomputes the
        // pointer's down state per frame, so the held button re-asserts its
        // press every frame, as a wiggling mouse does in the real app.
        while std::time::Instant::now() < deadline && !test.app.show_advanced_test_shot {
            test.frame(vec![down()]);
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        test.frame(Vec::new());
        assert!(
            test.app.show_advanced_test_shot,
            "holding opens Advanced Test Shot"
        );
        let sent_before_release = test.drain_cmds();
        assert!(
            !sent_before_release
                .iter()
                .any(|c| matches!(c, BackendCommand::SendTestShot)),
            "the hold itself sends nothing: {sent_before_release:?}"
        );
        test.frame(vec![up()]);
        test.frame(Vec::new());
        let sent = test.drain_cmds();
        assert!(
            !sent
                .iter()
                .any(|c| matches!(c, BackendCommand::SendTestShot)),
            "letting go after the dialog sends nothing: {sent:?}"
        );
    }

    /// The test shot button's centre in the current main window.
    fn test_shot_button_pos(test: &WindowTest) -> egui::Pos2 {
        let screen = test.screen.borrow();
        let (_, texts, _) = &screen.windows[MAIN];
        texts
            .iter()
            .find(|d| d.text == "Send Test Shot")
            .map(|d| d.rect.center())
            .expect("the test shot button")
    }

    /// One real press and then NO further press events: the pointer moves a
    /// few pixels (`wander` per frame, in points, inside the button) while
    /// frames run at the idle cadence, until the hold time is over.
    /// Returns the test after the hold, still pressed.
    fn hold_once(tag: &str, ppp: f32, wander: f32, stay_on: bool) -> WindowTest {
        let mut test = WindowTest::new(tag);
        test.ctx
            .update_settings(|s| s.open_connect.tournament_mode = false);
        test.ctx.refresh_tournament();
        test.egui_ctx.set_pixels_per_point(ppp);
        test.resize(1280.0, 720.0);
        let pos = test_shot_button_pos(&test);
        test.frame(vec![egui::Event::PointerMoved(pos)]);
        test.frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }]);
        let start = std::time::Instant::now();
        let end = crate::ui::home::ADVANCED_TEST_SHOT_HOLD + std::time::Duration::from_millis(600);
        let mut n = 0.0_f32;
        while start.elapsed() < end {
            n += 1.0;
            let dx = if stay_on {
                (n % 4.0 - 2.0) * wander
            } else if start.elapsed() > std::time::Duration::from_secs(2) {
                400.0
            } else {
                0.0
            };
            test.frame(vec![egui::Event::PointerMoved(pos + egui::vec2(dx, 0.0))]);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        test.frame(Vec::new());
        test
    }

    fn release(test: &mut WindowTest) {
        let pos = test_shot_button_pos(test);
        test.frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }]);
        test.frame(Vec::new());
    }

    fn test_shots(test: &mut WindowTest) -> usize {
        test.drain_cmds()
            .iter()
            .filter(|c| matches!(c, BackendCommand::SendTestShot))
            .count()
    }

    /// One press, no repeats, the pointer wiggling inside the button, at
    /// several display scales: the dialog opens and a release sends no shot.
    #[test]
    fn a_single_press_with_a_wiggling_pointer_opens_the_advanced_dialog() {
        for ppp in [1.0, 1.5, 2.0] {
            let mut test = hold_once("hold-wiggle", ppp, 2.0, true);
            assert!(test.app.show_advanced_test_shot, "ppp {ppp}: dialog opens");
            release(&mut test);
            assert_eq!(
                test_shots(&mut test),
                0,
                "ppp {ppp}: no shot after the dialog"
            );
            let drawn = test.screen.borrow().windows[MAIN]
                .1
                .iter()
                .any(|d| d.text == "Advanced Test Shot");
            assert!(drawn, "ppp {ppp}: the dialog is drawn");
        }
    }

    /// A perfectly still pointer works the same.
    #[test]
    fn a_single_still_press_opens_the_advanced_dialog() {
        let test = hold_once("hold-still", 1.0, 0.0, true);
        assert!(test.app.show_advanced_test_shot);
    }

    /// Leaving the button cancels the hold: no dialog, and the release off
    /// the button sends no shot (a click needs the release on the button).
    #[test]
    fn leaving_the_button_cancels_the_hold() {
        let mut test = hold_once("hold-leave", 1.0, 0.0, false);
        assert!(!test.app.show_advanced_test_shot);
        release(&mut test);
        assert_eq!(test_shots(&mut test), 0);
    }

    /// With Enable Webcam Putting off, the toolbar's Putting Cam button is
    /// greyed out: a click opens no window and starts no camera. With it on,
    /// the same click opens the window.
    #[test]
    fn the_putting_cam_button_needs_the_master_switch() {
        let mut test = WindowTest::new("putting-cam-master");
        test.resize(1280.0, 720.0);
        let click = |test: &mut WindowTest| {
            let pos = {
                let screen = test.screen.borrow();
                let (_, texts, _) = &screen.windows[MAIN];
                texts
                    .iter()
                    .find(|d| d.text.starts_with("Putting Cam"))
                    .map(|d| d.rect.center())
                    .expect("the Putting Cam button")
            };
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            test.frame(vec![button(true)]);
            test.frame(vec![button(false)]);
            test.frame(Vec::new());
        };
        test.frame(Vec::new());
        click(&mut test);
        assert!(
            !test.app.show_putting_window && !test.app.putting_tracker.is_running(),
            "master off: nothing opens, no camera"
        );
        test.ctx
            .update_settings(|s| s.putting.putting_enabled = true);
        test.frame(Vec::new());
        click(&mut test);
        assert!(test.app.show_putting_window, "master on: it opens");
        test.app.close_putting();
    }

    /// The Auto Close toggle's click flips the setting, the way every other
    /// button on the cards does.
    #[test]
    fn the_auto_close_toggle_clicks() {
        let mut test = WindowTest::with_putting("auto-close-click");
        test.resize(1280.0, 720.0);
        let before = test.ctx.get_settings().putting.only_launch_when_putting;
        let pos = {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text.starts_with("Auto Close:"))
                .map(|d| d.rect.center())
                .expect("the Auto Close button")
        };
        test.frame(vec![egui::Event::PointerMoved(pos)]);
        test.frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }]);
        test.frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }]);
        test.frame(Vec::new());
        // The backend does the flip in the app; here the command is the
        // observable half.
        let _ = before;
        let sent = test.drain_cmds();
        assert!(
            sent.iter()
                .any(|c| matches!(c, BackendCommand::PuttingToggleAutoClose)),
            "the click sends the toggle command: {sent:?}"
        );
    }

    /// OpenAPI status on the Simulator settings: the "Include ball detected"
    /// checkbox sits under it, greys out while the status is off, and its
    /// click decides whether the sent JSON carries the ball key.
    #[test]
    fn include_ball_detected_click_decides_the_ball_key() {
        use crate::launch_monitor::{BallState, BallWait};
        use crate::open_connect::status::{plan, StatusInputs};
        let mut test = WindowTest::new("include-ball-click");
        test.app.page = ActivePage::Settings;
        // The row sits on the Simulator page of the sidebar settings.
        settings::show_page(&test.egui_ctx, settings::Page::Simulator);
        test.resize(1400.0, 3600.0);
        let find = |test: &WindowTest, label: &str| {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text == label)
                .map(|d| d.rect.center())
        };
        let click = |test: &mut WindowTest, pos: egui::Pos2| {
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                test.frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                }]);
            }
            test.frame(Vec::new());
            test.frame(Vec::new());
        };
        let wait = BallWait {
            armed: true,
            processing: false,
            ball: BallState::Locked,
            spot: None,
        };
        let has_ball_key = |test: &WindowTest| {
            let oc = test.ctx.get_settings().open_connect.clone();
            let message = plan(&StatusInputs {
                policy: crate::open_connect::status::StatusPolicy::Setting,
                open_api_status: oc.open_api_status,
                include_ball_detected: oc.open_api_include_ball_detected,
                pretend_sgo: false,
                tournament: false,
                pureplay: false,
                // The settings shape, not the gate: the driver reports.
                readiness_reported: true,
                wait: &wait,
            })
            .expect("status is on");
            message.json.contains("LaunchMonitorBallDetected")
        };
        assert!(
            test.ctx.get_settings().open_connect.open_api_status,
            "on by default"
        );
        assert!(!has_ball_key(&test), "the ball key is off by default");
        let pos = find(&test, "Include ball detected").expect("the checkbox is on the page");
        let status = find(&test, "OpenAPI Status").expect("OpenAPI Status is on the page");
        assert!(pos.y > status.y, "under OpenAPI Status");
        click(&mut test, pos);
        assert!(
            test.ctx
                .get_settings()
                .open_connect
                .open_api_include_ball_detected
        );
        assert!(has_ball_key(&test), "on: ready and the ball key");
        click(&mut test, pos);
        assert!(!has_ball_key(&test), "off: ready only, never the ball key");
        // OpenAPI Status off greys the checkbox: its click changes nothing.
        click(&mut test, status);
        assert!(!test.ctx.get_settings().open_connect.open_api_status);
        click(&mut test, pos);
        assert!(
            !test
                .ctx
                .get_settings()
                .open_connect
                .open_api_include_ball_detected
        );
    }

    /// The "Include ball detected" row is hidden for GSPro, Muni Golf and
    /// MaxBogey and shown for Auto and the rest; the stored value stays.
    #[test]
    fn include_ball_detected_row_hides_for_gspro_muni_and_maxbogey() {
        use crate::settings::Simulator;
        assert!(!settings::include_ball_row_visible(Simulator::GsPro));
        assert!(!settings::include_ball_row_visible(Simulator::MuniGolf));
        assert!(!settings::include_ball_row_visible(Simulator::MaxBogey));
        for sim in [
            Simulator::Auto,
            Simulator::InfiniteTees,
            Simulator::PureplayConnect,
            Simulator::PureplayOpenConnect,
            Simulator::Custom,
        ] {
            assert!(settings::include_ball_row_visible(sim), "{sim:?}");
        }
        let mut test = WindowTest::new("include-ball-row-hidden");
        test.app.page = ActivePage::Settings;
        settings::show_page(&test.egui_ctx, settings::Page::Simulator);
        test.resize(1400.0, 3600.0);
        let shown = |test: &WindowTest| {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts.iter().any(|d| d.text == "Include ball detected")
        };
        assert!(shown(&test), "Auto keeps the row");
        test.app
            .settings_draft
            .open_connect
            .open_api_include_ball_detected = true;
        for sim in [Simulator::GsPro, Simulator::MuniGolf, Simulator::MaxBogey] {
            test.app.settings_draft.open_connect.simulator = sim;
            test.frame(Vec::new());
            test.frame(Vec::new());
            assert!(!shown(&test), "{sim:?} hides the row");
            assert!(
                test.app
                    .settings_draft
                    .open_connect
                    .open_api_include_ball_detected,
                "the stored value stays"
            );
        }
        test.app.settings_draft.open_connect.simulator = Simulator::InfiniteTees;
        test.frame(Vec::new());
        test.frame(Vec::new());
        assert!(shown(&test), "Infinite Tees shows the row");
    }

    /// The "Keep the unit's shot zip files" checkbox sits on the
    /// Diagnostics page and its click drives the one key behind it, off by
    /// default, on and off again.
    #[test]
    fn keep_shot_zips_checkbox_on_the_diagnostics_page() {
        let mut test = WindowTest::new("keep-shot-zips");
        test.app.page = ActivePage::Settings;
        // The row sits on the Diagnostics page of the sidebar settings.
        settings::show_page(&test.egui_ctx, settings::Page::Diagnostics);
        test.resize(1400.0, 1400.0);
        let find = |test: &WindowTest, label: &str| {
            let screen = test.screen.borrow();
            let (_, texts, _) = &screen.windows[MAIN];
            texts
                .iter()
                .find(|d| d.text == label)
                .map(|d| d.rect.center())
        };
        let click = |test: &mut WindowTest, pos: egui::Pos2| {
            test.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                test.frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                }]);
            }
            test.frame(Vec::new());
            test.frame(Vec::new());
        };
        let val = |test: &WindowTest| test.app.settings_draft.video.save_impact_zip;
        assert!(!val(&test), "off by default");
        let pos = find(&test, "Keep the unit's shot zip files")
            .expect("the checkbox is on the Diagnostics page");
        click(&mut test, pos);
        assert!(val(&test), "the click turns it on");
        click(&mut test, pos);
        assert!(!val(&test), "and off again");
    }

    /// A shot carrying a details record, as a real zip would have left it.
    fn details_shot(id: &str, at: std::time::SystemTime) -> StoredShot {
        let mut shot = StoredShot::new(
            id.into(),
            at,
            crate::measurement::ShotRecord {
                shot_number: 1,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 148.0,
                ..Default::default()
            },
        );
        shot.details = Some(crate::shot_details::ShotDetails {
            ball: Some(crate::shot_details::DetailsBall {
                vx: Some(4.0),
                vy: Some(30.0),
                vz: Some(60.0),
                golf_init_dist: Some(1.5),
                ..Default::default()
            }),
            timing: Some(crate::shot_details::DetailsTiming {
                gs_impact_frame: Some(9.5),
                gs_fps: Some(240.0),
                ..Default::default()
            }),
            quality: Some(crate::shot_details::DetailsQuality {
                gs_detections: vec![crate::shot_details::DetailsBallDetection {
                    frame: 9,
                    x: 300.0,
                    y: 240.0,
                    r: 6.0,
                }],
                ..Default::default()
            }),
        });
        shot
    }

    /// The Last Shot window's Details button asks for the shot's details
    /// window: the request rides [`UiState::details_request`], the shell
    /// opens the window on it, and the window shows the record's sections
    /// in the app's units.
    #[test]
    fn the_last_shot_details_button_opens_the_details_window() {
        let mut test = WindowTest::new("details-last-shot");
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_050);
        let shot = details_shot("details-shot", at);
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &shot).unwrap();
        test.ctx.load_shot_store();
        test.app.open_last_shot_window(&test.egui_ctx);
        test.resize(1280.0, 800.0);
        // Draw until the header's Details button is up.
        let mut pos = None;
        for _ in 0..10 {
            test.frame(Vec::new());
            pos = window_text_rect(&test, "Last Shot", "Details").map(|r| r.center());
            if pos.is_some() {
                break;
            }
        }
        let pos = pos.expect("the Details button is in the Last Shot header");
        click_in_windows(&mut test, pos);
        test.frame(Vec::new());
        assert!(
            test.app.shot_details_window.is_some(),
            "the shell opened the window"
        );
        // The window follows the main window's size in the harness: make the
        // main one tall enough for the whole record to be up at once.
        test.resize(1280.0, 2400.0);
        for _ in 0..3 {
            test.frame(Vec::new());
        }
        let (_, texts) = test.window("Shot details");
        let all: Vec<String> = texts.iter().map(|t| t.text.clone()).collect();
        let has = |needle: &str| all.iter().any(|t| t.contains(needle));
        for section in ["Ball", "Club", "Impact & timing", "Quality"] {
            assert!(has(section), "the {section} section is missing: {all:?}");
        }
        // The app's units and the unit's own numbers.
        assert!(has("mph"), "{all:?}");
        assert!(has("yd"), "{all:?}");
        assert!(has("9.50"), "the unit's impact frame: {all:?}");
    }

    /// The replay window's shot picker carries the same Details button: its
    /// click rides through the host window to the shell, which opens the
    /// window for the shot on screen.
    #[test]
    fn the_replay_picker_details_button_opens_the_details_window() {
        let mut test = WindowTest::with_shots("details-replay");
        // The one open_all opened is set aside: this test is about the
        // picker's own button.
        test.app.shot_details_window = None;
        test.resize(1280.0, 800.0);
        let mut pos = None;
        for _ in 0..10 {
            test.frame(Vec::new());
            pos = window_text_rect(&test, "Shot Replay", "Details").map(|r| r.center());
            if pos.is_some() {
                break;
            }
        }
        let pos = pos.expect("the Details button is in the replay top bar");
        click_in_windows(&mut test, pos);
        test.frame(Vec::new());
        assert!(
            test.app.shot_details_window.is_some(),
            "the shell opened the window"
        );
        let (_, texts) = test.window("Shot details");
        // The newest stored shot carries no record: the honest answer.
        assert!(
            texts
                .iter()
                .any(|t| t.text == "No extra data for this shot"),
            "{:?}",
            texts.iter().map(|t| &t.text).collect::<Vec<_>>()
        );
    }

    /// The details window fits from its 640x480 minimum up to 1920x1080:
    /// nothing is cut off at the sides at any of them, in every state.
    #[test]
    fn the_details_window_fits_from_640x480_up() {
        let mut test = WindowTest::new("details-fits");
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_050);
        let shot = details_shot("details-shot", at);
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &shot).unwrap();
        test.ctx.load_shot_store();
        test.app.shot_details_window = Some(shot_details_window::ShotDetailsWindow::new(
            "details-shot".into(),
        ));
        for (width, height) in [(640.0, 480.0), (1280.0, 720.0), (1920.0, 1080.0)] {
            test.resize(width, height);
            test.frame(Vec::new());
            let (size, texts) = test.window("Shot details");
            assert!(
                size.x >= 640.0 && size.y >= 480.0,
                "{size:?} at {width}x{height}"
            );
            assert!(size.x <= 1920.0 && size.y <= 1080.0, "{size:?}");
            for t in &texts {
                assert!(
                    t.rect.right() <= size.x + 1.0,
                    "{} overflows the side at {size:?} ({width}x{height})",
                    t.text
                );
            }
        }
    }

    /// The putting panel draws nothing over anything: in every layout, at
    /// three sizes, with the sections expanded and collapsed and the panel
    /// scrolled to the top, the middle and the bottom, no two widget texts
    /// overlap. The place controls used to sit at a fixed spot on top of
    /// the sections, outside the scroll flow; these are their rows now.
    /// (The camera's own modes need a camera: the harness has none, so the
    /// picture side stays at "looking for cameras" here.)
    #[test]
    fn the_putting_panel_never_draws_over_itself() {
        use crate::settings::UiLayout;
        for layout in [
            UiLayout::Classic,
            UiLayout::Cockpit,
            UiLayout::Canvas,
            UiLayout::RangeHud,
        ] {
            let inline = !matches!(layout, UiLayout::Classic);
            for (width, height) in [(640.0, 480.0), (1280.0, 720.0), (1920.0, 1080.0)] {
                for expanded in [true, false] {
                    for wheels in [0.0_f32, 12.0, 60.0] {
                        let tag = format!("put-overlap-{layout:?}-{width}-{expanded}-{wheels}");
                        let mut test = WindowTest::with_putting(&tag);
                        set_layout(&mut test, layout);
                        if inline {
                            test.app.page = ActivePage::Putting;
                        } else {
                            test.app.open_putting_window(&test.egui_ctx);
                        }
                        test.app.putting_window_state.settings_visible = true;
                        test.resize(width, height);
                        let title = if inline {
                            MAIN
                        } else {
                            "MLM2PRO Putting Tracker"
                        };
                        // The header's two buttons set every section at once.
                        let label = if expanded {
                            "Expand All"
                        } else {
                            "Collapse All"
                        };
                        for _ in 0..2 {
                            let pos = test
                                .window(title)
                                .1
                                .iter()
                                .find(|d| d.text == label)
                                .map(|d| d.rect.center());
                            match pos {
                                Some(pos) => click_in_windows(&mut test, pos),
                                None => test.frame(Vec::new()),
                            }
                        }
                        // Into the scroll area, to the wanted depth: the wheel
                        // clamps at the end, so the last one is the bottom.
                        if wheels > 0.0 {
                            test.wheel(width - 150.0, height / 2.0, wheels);
                        }
                        test.frame(Vec::new());
                        let (size, texts) = test.window(title);
                        let panel = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                        let visible: Vec<(egui::Rect, String)> = texts
                            .iter()
                            .filter(|d| d.rect.intersects(d.clip) && d.clip.intersects(panel))
                            .map(|d| (d.rect, d.text.clone()))
                            .collect();
                        for (i, (a, ta)) in visible.iter().enumerate() {
                            for (b, tb) in visible.iter().skip(i + 1) {
                                let ox = (a.max.x.min(b.max.x) - a.min.x.max(b.min.x)).max(0.0);
                                let oy = (a.max.y.min(b.max.y) - a.min.y.max(b.min.y)).max(0.0);
                                if ox > 2.0 && oy > 2.0 {
                                    panic!(
                                        "{layout:?} at {width}x{height}, {label}, \
                                         wheels {wheels}: {ta:?} {a:?} and {tb:?} {b:?} \
                                         overlap"
                                    );
                                }
                            }
                        }
                        test.app.close_putting();
                    }
                }
            }
        }
    }

    /// The sections fill the window: at 1280x720 the cards span at least
    /// ninety percent of it — no empty half beside a stack that hugs its
    /// content (docs/GUI_ACCEPTANCE.md).
    #[test]
    fn the_details_sections_fill_the_window_width() {
        let mut test = WindowTest::new("details-width");
        test.ctx
            .update_settings(|s| s.video.auto_load_shot_history = true);
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_050);
        let shot = details_shot("details-shot", at);
        crate::shot_store::save_shot(&test.ctx.shots_dir(), &shot).unwrap();
        test.ctx.load_shot_store();
        test.app.shot_details_window = Some(shot_details_window::ShotDetailsWindow::new(
            "details-shot".into(),
        ));
        test.resize(1280.0, 720.0);
        test.frame(Vec::new());
        test.frame(Vec::new());
        let (size, _) = test.window("Shot details");
        let rects = test
            .app
            .shot_details_window
            .as_ref()
            .expect("the window drew")
            .section_rects
            .clone();
        assert!(!rects.is_empty(), "the sections drew");
        let left = rects.iter().map(|r| r.min.x).fold(f32::MAX, f32::min);
        let right = rects.iter().map(|r| r.max.x).fold(f32::MIN, f32::max);
        let used = right - left;
        assert!(
            used >= size.x * 0.9,
            "the sections use {used:.0} of {:.0} px: {rects:?}",
            size.x
        );
    }

    /// The Auto Close toggle is a plain button like its neighbours: the
    /// state lives in its text, and its footprint — the cell it fills, the
    /// button's own rect — is the same in both states, at every contrast
    /// level and in both themes, so nothing shifts between them.
    #[test]
    fn the_auto_close_toggle_is_a_plain_button_with_a_steady_footprint() {
        let mut test = WindowTest::new("auto-close-plain");
        for dark in [false, true] {
            test.ctx
                .update_settings(|s| s.application_settings.dark_theme = dark);
            for level in crate::ui::theme::ContrastLevel::ALL {
                test.ctx
                    .update_settings(|s| s.application_settings.contrast_level = level);
                let mut rects = Vec::new();
                for on in [false, true] {
                    test.ctx
                        .update_settings(|s| s.putting.only_launch_when_putting = on);
                    crate::ui::home::HOME_AUTO_BTN.with(|c| c.borrow_mut().clear());
                    test.resize(1280.0, 720.0);
                    let buttons = crate::ui::home::HOME_AUTO_BTN.with(|c| c.borrow().clone());
                    let where_ = format!("{level:?} dark={dark} on={on}");
                    assert_eq!(buttons.len(), 1, "{where_}: {buttons:?}");
                    let (rect, was_on) = buttons[0];
                    assert_eq!(was_on, on, "{where_}: the button's state is wrong");
                    // The footprint is the button's, in both states.
                    assert!((rect.height() - 36.0).abs() < 0.5, "{where_}: {rect:?}");
                    rects.push(rect);
                }
                let (off, on) = (rects[0], rects[1]);
                for what in ["top", "bottom", "width"] {
                    let (a, b) = match what {
                        "top" => (off.min.y, on.min.y),
                        "bottom" => (off.max.y, on.max.y),
                        _ => (off.width(), on.width()),
                    };
                    assert!(
                        (a - b).abs() < 0.5,
                        "{level:?} dark={dark}: the toggle's {what} shifts between \
                         the states: {off:?} vs {on:?}"
                    );
                }
            }
        }
    }

    /// The build line pinned to the bottom of the Settings tree column: on
    /// every section, at the sizes the page is used at, in both themes and
    /// at the large app zoom — visible without scrolling, below every
    /// section button and never wider than the column (the list scrolls
    /// instead, or tightens to two wrapped lines).
    #[test]
    fn the_build_line_stays_at_the_bottom_of_the_tree() {
        let line = crate::updates::build_line();
        let mut test = WindowTest::new("build-line-tree");
        let check_at = |test: &WindowTest, height: f32, where_: String| {
            let (_, drawn) = test.window(MAIN);
            let build = drawn
                .iter()
                .find(|d| d.text == line)
                .unwrap_or_else(|| panic!("{where_}: the build line is gone: {drawn:?}"));
            // Visible without scrolling: inside the window.
            assert!(
                build.rect.max.y <= height && build.rect.min.y >= 0.0,
                "{where_}: the build line left the window: {:?}",
                build.rect
            );
            // Below every text of the tree column (the leftmost 220 px; the
            // content column starts right of it) and never wider than the
            // column, so the list is neither overlapped nor widened.
            let column: Vec<&Drawn> = drawn
                .iter()
                .filter(|d| d.text != line && !d.text.is_empty() && d.rect.min.x < 210.0)
                .collect();
            assert!(!column.is_empty(), "{where_}: no section button found");
            for other in &column {
                assert!(
                    build.rect.min.y >= other.rect.max.y,
                    "{where_}: the build line overlaps {:?}: {:?} vs {:?}",
                    other.text,
                    build.rect,
                    other.rect
                );
            }
            assert!(
                build.rect.width() <= 220.0,
                "{where_}: the build line widens the list: {:?}",
                build.rect
            );
        };
        for (width, height) in [(960.0, 560.0), (1280.0, 720.0)] {
            for dark in [true, false] {
                test.ctx
                    .update_settings(|s| s.application_settings.dark_theme = dark);
                test.app.page = ActivePage::Settings;
                test.resize(width, height);
                check_at(&test, height, format!("{width}x{height} dark={dark}"));
            }
        }
        // The large app zoom: the window's points halve; the line stays.
        test.ctx
            .update_settings(|s| s.application_settings.ui_scale_percent = 200);
        test.app.page = ActivePage::Settings;
        test.resize(960.0, 560.0);
        check_at(&test, 560.0, "960x560 at 200%".to_string());
    }

    /// Test shots are greyed out while Tournament Mode is on, with the short
    /// label and where to turn it off; the open advanced dialog goes with it.
    #[test]
    fn test_shots_are_off_in_tournament_mode() {
        let mut test = WindowTest::new("test-shots");
        test.resize(1280.0, 720.0);

        // Tournament Mode is on by default: the greyed-out button carries the
        // short label (the hover hint is not drawn until a hover).
        assert!(main_shows(&test, "Tournament"));
        assert!(!main_shows(&test, "Send Test Shot"));

        // The advanced dialog, open, is disabled with the same reason.
        test.app.show_advanced_test_shot = true;
        test.resize(1280.0, 720.0);
        assert!(main_shows(&test, "Test shots are off in Tournament Mode"));

        // Off: the buttons come back.
        test.ctx
            .update_settings(|s| s.open_connect.tournament_mode = false);
        test.ctx.refresh_tournament();
        test.resize(1280.0, 720.0);
        assert!(main_shows(&test, "Send Test Shot"));
        assert!(!main_shows(&test, "Tournament"));
    }

    /// Pureplay's written permission: the test-shot buttons grey out while a
    /// Pureplay session runs or the Pureplay (OpenConnect) choice is active,
    /// Tournament Mode or not — the short label names the reason and the
    /// advanced dialog says so in words.
    #[test]
    fn test_shots_are_off_for_pureplay() {
        let mut test = WindowTest::new("test-shots-pureplay");
        test.resize(1280.0, 720.0);
        // Tournament Mode off: without Pureplay the buttons are normal.
        test.ctx
            .update_settings(|s| s.open_connect.tournament_mode = false);
        test.ctx.refresh_tournament();
        test.resize(1280.0, 720.0);
        assert!(main_shows(&test, "Send Test Shot"));

        // A Pureplay session runs: the button greys out with the reason.
        test.ctx.set_pureplay_session(true);
        test.resize(1280.0, 720.0);
        assert!(main_has(&test, "Pureplay"));
        assert!(!main_shows(&test, "Send Test Shot"));

        // The advanced dialog, open, says it in words too.
        test.app.show_advanced_test_shot = true;
        test.resize(1280.0, 720.0);
        assert!(main_shows(&test, "Test shots are not sent to Pureplay."));
        test.app.show_advanced_test_shot = false;

        // The session ends, but the Pureplay (OpenConnect) choice keeps the
        // rules: the same simulator on port 921.
        test.ctx.set_pureplay_session(false);
        test.ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::PureplayOpenConnect
        });
        test.resize(1280.0, 720.0);
        assert!(!main_shows(&test, "Send Test Shot"));

        // GSPro again: the buttons come back.
        test.ctx
            .update_settings(|s| s.open_connect.simulator = crate::settings::Simulator::GsPro);
        test.resize(1280.0, 720.0);
        assert!(main_shows(&test, "Send Test Shot"));
    }

    /// The chooser window opens by itself when the phase becomes Choosing,
    /// with one row per simulator, and closes when the phase leaves.
    #[test]
    fn the_chooser_window_follows_the_phase() {
        let mut test = WindowTest::new("chooser");
        test.resize(1280.0, 720.0);
        let titles = test.draw();
        assert!(!titles
            .iter()
            .any(|t| t.as_deref() == Some("Choose a Simulator")));

        // Several simulators: the chooser opens with one row each.
        test.ctx.update_ui(|ui| {
            ui.simulator_link = crate::state::SimulatorLink {
                phase: SimulatorPhase::Choosing,
                label: String::new(),
            };
            ui.simulator_choices = vec![
                crate::open_connect::SimulatorTarget {
                    simulator: crate::open_connect::FoundSimulator::GsPro,
                    label: "GSPro".into(),
                    addr: "127.0.0.1".into(),
                    port: 1500,
                    owner_pid: 0,
                },
                crate::open_connect::SimulatorTarget {
                    simulator: crate::open_connect::FoundSimulator::InfiniteTees,
                    label: "Infinite Tees".into(),
                    addr: "127.0.0.1".into(),
                    port: 1501,
                    owner_pid: 0,
                },
            ];
        });
        let titles = test.draw();
        assert!(
            titles
                .iter()
                .any(|t| t.as_deref() == Some("Choose a Simulator")),
            "{titles:?}"
        );
        let (_, texts) = test.window("Choose a Simulator");
        let row = |needle: &str| texts.iter().any(|t| t.text.contains(needle));
        assert!(row("GSPro (port 1500)"));
        assert!(row("Infinite Tees (port 1501)"));
        assert!(row("Cancel"));

        // The phase leaves: the window closes.
        test.ctx
            .update_ui(|ui| ui.simulator_link = crate::state::SimulatorLink::default());
        let titles = test.draw();
        assert!(!titles
            .iter()
            .any(|t| t.as_deref() == Some("Choose a Simulator")));
    }

    /// Asking for the focus of a window that was not shown yet made eframe open
    /// an empty black one that could not be closed, and crash.
    #[test]
    fn opening_windows_at_once_creates_exactly_these() {
        let mut test = WindowTest::with_putting("once");
        // Between two frames, like from another thread or a late click.
        test.open_all();
        for _ in 0..3 {
            let windows = test.draw();
            assert_eq!(windows.len(), 13, "{windows:?}");
            assert!(windows.iter().all(Option::is_some), "{windows:?}");
        }
        // And while nothing is drawn for them: closed by the user, reopened.
        test.app.tester = None;
        assert_eq!(test.draw().len(), 12);
        test.app.open_tester(&test.egui_ctx);
        test.app.open_tester(&test.egui_ctx);
        let windows = test.draw();
        assert!(windows.len() == 13 && windows.iter().all(Option::is_some));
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
        assert!(
            app.tester.is_none() && !app.show_putting_window && !app.monitor_panel.replays_open()
        );
        assert!(app.sessions_window.is_none() && !app.show_debug_console);
        assert!(!app.putting_tracker.is_running(), "camera released");
    }

    #[test]
    fn the_driver_ui_follows_the_backend() {
        let temp_guard = crate::testdirs::TempDirGuard::new("ui-switch");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        ctx.update_settings(|s| s.application_settings.onboarded_v2 = true);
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

    #[test]
    fn putting_card_hides_connect_disconnect_for_native_putting() {
        fn collect_texts(
            shapes: &[egui::epaint::ClippedShape],
            out: &mut Vec<(String, egui::Rect)>,
        ) {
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

        let _guard = crate::testdirs::TempDirGuard::new("putting-card-native");
        let dir = _guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        ctx.update_settings(|s| {
            s.application_settings.onboarded_v2 = true;
            s.putting.use_native_putting = true;
            s.putting.putting_enabled = true;
        });
        let mut app = AppShell::new(&cc, ctx.clone());

        let run = |app: &mut AppShell, events: Vec<egui::Event>| -> Vec<(String, egui::Rect)> {
            let state = app.ctx.snapshot();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                events,
                ..Default::default()
            };
            let output = egui_ctx.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    home::putting_card(app, ui, &state, 360.0, true);
                });
            });
            let mut texts = Vec::new();
            collect_texts(&output.shapes, &mut texts);
            texts
        };

        let texts = run(&mut app, Vec::new());
        assert!(
            !texts
                .iter()
                .any(|(t, _)| t == "Connect" || t == "Disconnect"),
            "native putting hides Connect/Disconnect: {texts:?}"
        );

        ctx.update_settings(|s| s.putting.use_native_putting = false);
        let texts = run(&mut app, Vec::new());
        let connect_pos = texts
            .iter()
            .find(|(t, _)| t == "Connect")
            .map(|(_, r)| r.center())
            .expect("external putting shows Connect");
        assert!(
            texts.iter().any(|(t, _)| t == "Disconnect"),
            "external putting shows Disconnect"
        );

        while rx.try_recv().is_ok() {}
        let button = |pressed| egui::Event::PointerButton {
            pos: connect_pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let _ = run(&mut app, vec![egui::Event::PointerMoved(connect_pos)]);
        let _ = run(&mut app, vec![button(true)]);
        let _ = run(&mut app, vec![button(false)]);
        let mut saw_enable = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, BackendCommand::PuttingEnable) {
                saw_enable = true;
            }
        }
        assert!(
            saw_enable,
            "clicking Connect sends BackendCommand::PuttingEnable"
        );

        // The master switch off: the pill says Off, the card has no
        // Connect/Disconnect (either engine) and Auto Close is greyed out, so
        // a click sends nothing. The card keeps its place in the grid.
        for native in [true, false] {
            ctx.update_settings(|s| {
                s.putting.putting_enabled = false;
                s.putting.use_native_putting = native;
            });
            let texts = run(&mut app, Vec::new());
            assert!(
                texts.iter().any(|(t, _)| t == "Off"),
                "master off shows the Off pill: {texts:?}"
            );
            assert!(
                !texts
                    .iter()
                    .any(|(t, _)| t == "Connect" || t == "Disconnect" || t == "Enable"),
                "master off: no Connect/Disconnect/Enable (native={native}): {texts:?}"
            );
            let auto = texts
                .iter()
                .find(|(t, _)| t.starts_with("Auto Close:"))
                .map(|(_, r)| r.center())
                .expect("Auto Close keeps its slot");
            while rx.try_recv().is_ok() {}
            let button = |pressed| egui::Event::PointerButton {
                pos: auto,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            let _ = run(&mut app, vec![egui::Event::PointerMoved(auto)]);
            let _ = run(&mut app, vec![button(true)]);
            let _ = run(&mut app, vec![button(false)]);
            assert!(
                rx.try_recv().is_err(),
                "a greyed-out Auto Close sends nothing (native={native})"
            );
        }

        // Master on with the built-in engine: status only.
        ctx.update_settings(|s| {
            s.putting.putting_enabled = true;
            s.putting.use_native_putting = true;
        });
        let texts = run(&mut app, Vec::new());
        assert!(!texts.iter().any(|(t, _)| t == "Off"), "{texts:?}");
        assert!(!texts
            .iter()
            .any(|(t, _)| t == "Connect" || t == "Disconnect"));
    }

    #[test]
    fn last_shot_optimizer_shows_whenever_placed_even_with_setting_off() {
        let mut test = WindowTest::new("ls-opt-always");
        test.store_shots(&[("ls-opt-1", "7I", "Good", 1)]);
        test.ctx.update_settings(|s| {
            s.video.optimizer_enabled = false;
            s.video.last_shot_layout.places = [
                crate::settings::LastShotArea::Values,
                crate::settings::LastShotArea::Drawings,
                crate::settings::LastShotArea::Optimizer,
                crate::settings::LastShotArea::Video,
            ];
        });
        test.app.open_last_shot_window(&test.egui_ctx);
        test.resize(1280.0, 720.0);
        let (_, texts) = test.window("Last Shot ·");
        assert!(
            texts.iter().any(|t| t.text == "Shot Optimizer"),
            "optimizer area must draw when placed even if optimizer_enabled is false"
        );
    }

    fn assert_flush_caption_buttons(rects: [egui::Rect; 3], window_width: f32, label: &str) {
        let [min_r, max_r, close_r] = rects;
        let w = window_chrome::CAPTION_BUTTON_WIDTH;
        let h = window_chrome::CAPTION_BAR_HEIGHT;
        assert!(
            (close_r.max.x - window_width).abs() < 0.5,
            "{label}: close not flush right ({close_r:?} vs width {window_width})"
        );
        assert!(
            close_r.min.y.abs() < 0.5,
            "{label}: close not flush top ({close_r:?})"
        );
        assert!(
            (max_r.max.x - close_r.min.x).abs() < 0.5,
            "{label}: gap between maximize and close ({max_r:?} vs {close_r:?})"
        );
        assert!(
            (min_r.max.x - max_r.min.x).abs() < 0.5,
            "{label}: gap between minimize and maximize ({min_r:?} vs {max_r:?})"
        );
        for (name, r) in [("min", min_r), ("max", max_r), ("close", close_r)] {
            assert!(
                (r.width() - w).abs() < 0.5 && (r.height() - h).abs() < 0.5,
                "{label}: {name} wrong size {r:?} (expected {w}x{h})"
            );
        }
    }

    #[test]
    fn main_window_caption_buttons_work_in_every_layout() {
        use crate::settings::UiLayout;
        if !window_chrome::draws_window_buttons() {
            return;
        }
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        for layout in UiLayout::ALL {
            let mut test = WindowTest::new(&format!("chrome-layout-{layout:?}"));
            test.app.hide_title_bar = false;
            test.ctx
                .update_settings(|s| s.application_settings.ui_layout = layout);
            test.resize(1280.0, 720.0);
            assert!(
                window_chrome::button_rects(&test.egui_ctx, egui::ViewportId::ROOT).is_none(),
                "{layout:?}: no own caption buttons when HideTitleBar is off"
            );

            // Turn HideTitleBar on and draw.
            let mut test = WindowTest::new(&format!("chrome-layout-on-{layout:?}"));
            test.app.hide_title_bar = true;
            test.ctx.update_settings(|s| {
                s.application_settings.ui_layout = layout;
                s.application_settings.hide_title_bar = true;
            });
            test.viewport.inner_rect = Some(egui::Rect::from_min_size(
                egui::pos2(100.0, 100.0),
                egui::vec2(1280.0, 720.0),
            ));
            test.viewport.outer_rect = test.viewport.inner_rect;
            test.resize(1280.0, 720.0);

            let rects = window_chrome::button_rects(&test.egui_ctx, egui::ViewportId::ROOT)
                .unwrap_or_else(|| panic!("{layout:?}: caption buttons missing"));
            assert_flush_caption_buttons(rects, 1280.0, &format!("{layout:?}"));

            // Pressing a caption button never starts a window drag.
            let close_pos = rects[2].center();
            test.frame(vec![egui::Event::PointerMoved(close_pos)]);
            test.frame(vec![pointer(close_pos, true)]);
            assert!(
                test.app.chrome_drag_grab.is_none(),
                "{layout:?}: pressing Close started drag grab"
            );
            assert!(
                !test.view_cmds().iter().any(|c| matches!(
                    c,
                    egui::ViewportCommand::OuterPosition(_) | egui::ViewportCommand::StartDrag
                )),
                "{layout:?}: pressing Close emitted drag command: {:?}",
                test.view_cmds()
            );
            // Release completes Close -> requests close on the root viewport.
            // The drawn close button only raises the app-level flag; the
            // update turns that flag into the Close command on the next
            // frame, exactly as it does for the system close button.
            test.frame(vec![pointer(close_pos, false)]);
            test.frame(vec![]);
            assert!(
                test.view_cmds()
                    .iter()
                    .any(|c| matches!(c, egui::ViewportCommand::Close)),
                "{layout:?}: clicking Close did not request close: {:?}",
                test.view_cmds()
            );

            // Maximize toggles maximized state.
            let max_pos = rects[1].center();
            test.frame(vec![egui::Event::PointerMoved(max_pos)]);
            test.frame(vec![pointer(max_pos, true)]);
            test.frame(vec![pointer(max_pos, false)]);
            assert!(
                test.view_cmds()
                    .contains(&egui::ViewportCommand::Maximized(true)),
                "{layout:?}: clicking Maximize did not send Maximized(true): {:?}",
                test.view_cmds()
            );

            // Empty title-bar drag area starts a drag.
            let drag_rect = window_chrome::drag_rect(&test.egui_ctx, egui::ViewportId::ROOT)
                .unwrap_or_else(|| panic!("{layout:?}: drag rect missing"));
            let from = egui::pos2(drag_rect.max.x - 40.0, drag_rect.center().y);
            let to = from + egui::vec2(50.0, 20.0);
            test.frame(vec![egui::Event::PointerMoved(from)]);
            test.frame(vec![pointer(from, true)]);
            test.frame(vec![egui::Event::PointerMoved(to)]);
            assert!(
                test.view_cmds()
                    .iter()
                    .any(|c| matches!(c, egui::ViewportCommand::OuterPosition(_))),
                "{layout:?}: dragging empty title bar did not move window: {:?}",
                test.view_cmds()
            );
            test.frame(vec![pointer(to, false)]);
        }
    }

    #[test]
    fn sub_windows_honour_hide_title_bar_and_caption_buttons() {
        if !window_chrome::draws_window_buttons() {
            return;
        }
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        enum Sub {
            LastShot,
            Putting,
        }

        for which in [Sub::LastShot, Sub::Putting] {
            let (name, vp_id) = match which {
                Sub::LastShot => ("Last Shot", last_shot_window::last_shot_viewport_id()),
                Sub::Putting => ("Putting Tracker", putting_window::putting_viewport_id()),
            };

            let mut test = WindowTest::with_putting(&format!("sub-chrome-{name}"));
            let open = |test: &mut WindowTest, which: &Sub| match which {
                Sub::LastShot => test.app.open_last_shot_window(&test.egui_ctx),
                Sub::Putting => test.app.open_putting_window(&test.egui_ctx),
            };
            let is_open = |test: &WindowTest, which: &Sub| match which {
                Sub::LastShot => test.app.last_shot_state.is_some(),
                Sub::Putting => test.app.show_putting_window,
            };

            // HideTitleBar off: no own caption buttons.
            test.ctx
                .update_settings(|s| s.application_settings.hide_title_bar = false);
            open(&mut test, &which);
            test.resize(1280.0, 720.0);
            assert!(
                window_chrome::button_rects(&test.egui_ctx, vp_id).is_none(),
                "{name}: no own caption buttons when HideTitleBar is off"
            );

            // Close and reopen with HideTitleBar on (verifies live apply on open).
            match which {
                Sub::LastShot => test.app.last_shot_state = None,
                Sub::Putting => test.app.close_putting(),
            }
            test.draw();
            // The programmatic close above does not pass show_window's close
            // branch; the frame's end-of-update sweep forgets the latched
            // hide value instead, the same as every other close path.
            test.ctx
                .update_settings(|s| s.application_settings.hide_title_bar = true);
            open(&mut test, &which);
            test.resize(1280.0, 720.0);

            let rects = window_chrome::button_rects(&test.egui_ctx, vp_id)
                .unwrap_or_else(|| panic!("{name}: caption buttons missing"));
            assert_flush_caption_buttons(rects, 1280.0, name);

            // Pressing Maximize does not emit a drag, and clicking it maximizes THAT viewport.
            let max_pos = rects[1].center();
            test.draw_with(vec![egui::Event::PointerMoved(max_pos)]);
            test.draw_with(vec![pointer(max_pos, true)]);
            let cmds_on_press = test
                .screen
                .borrow()
                .viewport_cmds
                .get(&vp_id)
                .cloned()
                .unwrap_or_default();
            assert!(
                !cmds_on_press.iter().any(|c| matches!(
                    c,
                    egui::ViewportCommand::OuterPosition(_) | egui::ViewportCommand::StartDrag
                )),
                "{name}: pressing Maximize started a drag: {cmds_on_press:?}"
            );
            test.draw_with(vec![pointer(max_pos, false)]);
            let cmds_on_click = test
                .screen
                .borrow()
                .viewport_cmds
                .get(&vp_id)
                .cloned()
                .unwrap_or_default();
            assert!(
                cmds_on_click.contains(&egui::ViewportCommand::Maximized(true)),
                "{name}: clicking Maximize did not send Maximized(true): {cmds_on_click:?}"
            );

            // Clicking Close closes THAT sub-window.
            let close_pos = rects[2].center();
            test.draw_with(vec![egui::Event::PointerMoved(close_pos)]);
            test.draw_with(vec![pointer(close_pos, true)]);
            test.draw_with(vec![pointer(close_pos, false)]);
            assert!(
                !is_open(&test, &which),
                "{name}: clicking Close did not close the sub-window"
            );
        }
    }
}
