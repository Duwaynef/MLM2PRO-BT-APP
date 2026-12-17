//! The generic app shell: pages, toolbar and windows every launch monitor
//! shares. Whatever only one of them needs comes from its [`MonitorUiPanel`].

use crate::launch_monitor::{
    LaunchMonitorKind, MonitorDescriptor, MonitorRegistry, MonitorUiContext, MonitorUiPanel,
};
use eframe::egui;

pub mod form;
pub mod replay_browser;
pub mod theme;
pub mod video_tiles;
pub mod window_place;
pub use theme::status_banner;

mod about;
mod ball_picker;
mod camera_controls;
mod debug;
mod home;
mod log_export_window;
mod panel;
mod putting_settings;
mod putting_window;
pub mod replay_player;
mod replay_window;
mod sessions;
mod settings;
mod settings_transfer;
mod test_shot;
mod tester_window;

use crate::shot_store::StoredShot;
use crate::state::{BackendCommand, SharedContext, UiState, UpdateInstallState};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KOFI_BLUE: egui::Color32 = egui::Color32::from_rgb(41, 171, 226);
/// The main window cannot be made smaller.
pub const MIN_MAIN_SIZE: [f32; 2] = [960.0, 560.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePage {
    Home,
    Settings,
    Help,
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
    confirm_restore_defaults: bool,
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
    /// Last [`UiState::replay_prompt_seq`] this shell has acted on.
    last_replay_prompt: u64,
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
            confirm_restore_defaults: false,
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
            last_replay_prompt,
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
        let next = replay_window::ShotReplayWindowState::open(shot);
        if let Some(mut previous) = self.shot_replay_state.replace(next) {
            previous.stop_all(&self.ctx);
        }
        self.show_shot_replay = true;
        // Raise the new window: on Wayland it would otherwise map behind the
        // main window.
        theme::focus_window(egui_ctx, replay_window::replay_viewport_id());
    }

    /// Act on [`UiState::replay_prompt_seq`]: the backend attached a fresh
    /// shot video and "Open Shot Replay After Each Shot" is on. Open (or
    /// focus) the window for that shot and play it; an already open player shows a
    /// later-attached second angle side by side with the first on its own.
    fn sync_shot_replay_prompt(&mut self, egui_ctx: &egui::Context, ui_state: &UiState) {
        if ui_state.replay_prompt_seq == self.last_replay_prompt {
            return;
        }
        self.last_replay_prompt = ui_state.replay_prompt_seq;
        let Some(shot_id) = ui_state.replay_prompt_shot.clone() else {
            return;
        };
        let open_for_same = self.show_shot_replay
            && self
                .shot_replay_state
                .as_ref()
                .is_some_and(|state| state.shot_id == shot_id);
        if open_for_same {
            theme::focus_window(egui_ctx, replay_window::replay_viewport_id());
            return;
        }
        let Some(shot) = ui_state
            .shot_store
            .iter()
            .find(|s| s.id == shot_id)
            .cloned()
        else {
            return;
        };
        self.open_shot_replay(&shot, egui_ctx);
        if let Some(state) = self.shot_replay_state.as_mut() {
            state.autoplay();
        }
    }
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
        if ui_state.should_exit {
            egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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
        log_export_window::update(self, egui_ctx, scale_percent);

        settings::sync_live_settings(&mut self.settings_draft, &ui_state.settings);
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
                            if exit_resp.on_hover_text("Shut down and exit").clicked() {
                                self.ctx.send(BackendCommand::Shutdown);
                                egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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

                            // Pill tab group
                            if theme::pill_tab_button(
                                ui,
                                "Home",
                                self.page == ActivePage::Home,
                                theme::TOOLBAR_HEIGHT,
                            )
                            .clicked()
                            {
                                self.page = ActivePage::Home;
                                self.confirm_restore_defaults = false;
                            }
                            if theme::pill_tab_button(
                                ui,
                                "Settings",
                                self.page == ActivePage::Settings,
                                theme::TOOLBAR_HEIGHT,
                            )
                            .clicked()
                            {
                                if !self.settings_dirty {
                                    self.settings_draft = (*ui_state.settings).clone();
                                }
                                self.page = ActivePage::Settings;
                            }
                            if theme::pill_tab_button(
                                ui,
                                "Help",
                                self.page == ActivePage::Help,
                                theme::TOOLBAR_HEIGHT,
                            )
                            .clicked()
                            {
                                self.page = ActivePage::Help;
                                self.confirm_restore_defaults = false;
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
                replay_window::render(&self.ctx, state, &ui_state, egui_ctx)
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

    /// A text on the screen, and the part of the window it may be seen in.
    #[derive(Debug, Clone)]
    struct Drawn {
        text: String,
        rect: egui::Rect,
        clip: egui::Rect,
    }

    impl Drawn {
        fn all(output: &egui::FullOutput) -> Vec<Self> {
            fn add(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Drawn>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, clip, out)),
                    egui::Shape::Text(text) => out.push(Drawn {
                        text: text.galley.text().to_string(),
                        rect: text.visual_bounding_rect(),
                        clip,
                    }),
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
        windows: std::collections::BTreeMap<String, (egui::Vec2, Vec<Drawn>)>,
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
                let drawn = (size, Drawn::all(&output));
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
                let drawn = (size, Drawn::all(&output));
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

        /// Texts of the window whose title contains `title`, and its size.
        fn window(&self, title: &str) -> (egui::Vec2, Vec<Drawn>) {
            let screen = self.screen.borrow();
            let mut windows = screen.windows.iter();
            let found = windows.find(|(name, _)| name.contains(title));
            found.unwrap_or_else(|| panic!("no {title}")).1.clone()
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

    /// Nothing may be cut off at the sides of any window, whatever its size.
    #[test]
    fn every_window_fits_its_content_at_any_size() {
        let mut test = WindowTest::with_shots("fits");
        let mut problems = Vec::new();
        for page in [ActivePage::Home, ActivePage::Settings, ActivePage::Help] {
            test.app.page = page;
            // The Settings page grows a Direct Connect hotspot panel; draw it
            // both with and without join data read from the unit, plus the
            // USB mode (which has no Wi-Fi join panel at all).
            for (mode, direct_ap) in [
                (ConnectionMode::NativeWifi, false),
                (ConnectionMode::NativeWifi, true),
                (ConnectionMode::Usb, false),
            ] {
                test.app.settings_draft.monitors.mlm2pro.connection_mode = mode;
                test.app.settings_draft.monitors.mlm2pro.native_wifi.wifi_mode = if direct_ap {
                    WifiMode::DirectAp
                } else {
                    WifiMode::LocalNetwork
                };
                test.ctx.set_direct_ap_info(
                    "MLM2PRO-AP_12345678901234567890",
                    "hotspot-phrase-1234567890",
                );
                test.ctx.set_direct_ap_status("Joined through 192.168.35.100.");
                for (width, height) in SIZES {
                    test.resize(width, height);
                    let screen = test.screen.borrow();
                    assert!(screen.windows.len() >= 7, "{:?}", screen.windows.keys());
                    for (title, (size, texts)) in &screen.windows {
                        // Log lines may be longer than the window.
                        if title.contains("Debug") {
                            continue;
                        }
                        for Drawn { text, rect, clip } in texts {
                            let clip =
                                clip.intersect(egui::Rect::from_min_size(egui::Pos2::ZERO, *size));
                            let in_rows = rect.y_range().intersects(clip.y_range());
                            if in_rows
                                && (rect.left() < clip.left() - 1.0
                                    || rect.right() > clip.right() + 1.0)
                            {
                                let text: String = text.chars().take(40).collect();
                                problems.push(format!(
                                    "{page:?} {mode:?} direct_ap={direct_ap} {title} {size:?}: {text:?} {rect:?} in {clip:?}"
                                ));
                            }
                        }
                    }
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
