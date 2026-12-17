use crate::launch_monitor::{
    ConnectionSlot, MonitorSettingsSection, MonitorUiContext, SectionPlacement, SectionState,
    SwitchPick,
};
use crate::logger::LogLevel;
use crate::settings::{write_path, AppSettings, AppTheme, ReplayLayout};
use crate::state::{RelayStatus, UiState};
use crate::ui::form::{
    self, changed_count, check_row, combo, note, record_undo, restore_in, setting_row,
    sub_heading, two_columns, u64_drag, i32_drag, valid_address, valid_any, valid_port, TextSection,
};
use crate::ui::log_export_window;
use crate::ui::replay_player::ReplayAngle;
use crate::ui::settings_transfer;
use crate::ui::{replay_popup, theme, AppShell};
use eframe::egui;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Instant;

/// Every section of the page, in the order it is stacked and listed in the
/// navigation tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Application,
    Simulator,
    LaunchMonitor,
    /// Index into the active monitor's `MonitorUiPanel::settings_sections`.
    Monitor(usize),
    Putting,
    Video,
    Debug,
}

impl Section {
    fn all(monitor_sections: &[MonitorSettingsSection]) -> Vec<Self> {
        let placed = |placement: SectionPlacement| {
            let sections = monitor_sections.iter().enumerate();
            sections
                .filter(move |(_, section)| section.placement == placement)
                .map(|(i, _)| Self::Monitor(i))
        };
        let mut all = vec![Self::Application, Self::Simulator, Self::LaunchMonitor];
        all.extend(placed(SectionPlacement::AfterLaunchMonitor));
        all.extend([Self::Putting, Self::Video]);
        all.extend(placed(SectionPlacement::AfterVideo));
        all.push(Self::Debug);
        all
    }

    fn title(self, app: &AppShell) -> &'static str {
        match self {
            Self::Application => "Application",
            Self::Simulator => "Simulator",
            Self::LaunchMonitor => "Launch Monitor",
            Self::Monitor(i) => app.monitor_panel.settings_sections()[i].title,
            Self::Putting => "Putting",
            Self::Video if app.monitor.supports(|c| c.alignment) => "Video & Alignment",
            Self::Video => "Video",
            Self::Debug => "Debug",
        }
    }

    fn render(self, app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
        match self {
            Self::Application => render_application(app, ui, state),
            Self::Simulator => render_simulator(app, ui, state),
            Self::LaunchMonitor => render_launch_monitor(app, ui, state),
            Self::Monitor(i) => {
                let cx = MonitorUiContext {
                    ctx: &app.ctx,
                    state,
                };
                let mut edit = SectionState {
                    edits: &mut app.text_edits,
                    undo: &mut app.undo,
                    json: &mut app.settings_json,
                    pending_switch: &mut app.pending_switch,
                };
                app.settings_dirty |= app
                    .monitor_panel
                    .settings_section(i, ui, &cx, &mut app.settings_draft, &mut edit);
            }
            Self::Putting => render_putting(app, ui, state),
            Self::Video => render_video(app, ui, state),
            Self::Debug => render_debug(app, ui, state),
        }
    }

    /// The settings of this section that have a restore button, for the
    /// "N changed" in its title. The monitor sections declare theirs in
    /// [`MonitorSettingsSection::restore`].
    fn restore_paths(self, app: &AppShell) -> &'static [&'static str] {
        match self {
            Self::Application => APPLICATION_RESTORE,
            Self::Simulator => SIMULATOR_RESTORE,
            Self::LaunchMonitor => LAUNCH_MONITOR_RESTORE,
            Self::Monitor(i) => app.monitor_panel.settings_sections()[i].restore,
            Self::Putting => PUTTING_RESTORE,
            Self::Video => VIDEO_RESTORE,
            Self::Debug => DEBUG_RESTORE,
        }
    }

    /// The text-field section this section is, for the tree dot; `None` when
    /// it has no typed boxes.
    fn text_section(self) -> Option<TextSection> {
        match self {
            Self::Simulator => Some(TextSection::Simulator),
            Self::LaunchMonitor => Some(TextSection::LaunchMonitor),
            Self::Putting => Some(TextSection::Putting),
            Self::Monitor(i) => Some(TextSection::Monitor(i)),
            _ => None,
        }
    }
}

/// The settings of each section that have a restore button, as JSON paths.
pub(super) const APPLICATION_RESTORE: &[&str] = &[
    "/ApplicationSettings/Theme",
    "/ApplicationSettings/DarkTheme",
    "/ApplicationSettings/HighContrast",
    "/ApplicationSettings/UiScalePercent",
];
pub(super) const SIMULATOR_RESTORE: &[&str] = &[
    "/OpenConnect/AutoStartGsPro",
    "/OpenConnect/SkipGsProLauncher",
    "/OpenConnect/SplitPackets",
    "/OpenConnect/EnableApiRelay",
];
pub(super) const LAUNCH_MONITOR_RESTORE: &[&str] = &[
    "/LaunchMonitor/AutoStartLaunchMonitor",
    "/LaunchMonitor/AutoDisarm",
    "/LaunchMonitor/ReconnectInterval",
];
pub(super) const PUTTING_RESTORE: &[&str] = &[
    "/Putting/PuttingEnabled",
    "/Putting/UseNativePutting",
    "/Putting/OnlyLaunchWhenPutting",
    "/Putting/HideConsoleWindow",
    "/Putting/AutoHidePuttingWhenAutoLaunchDisabled",
    "/Putting/KeepPuttingCamOnTop",
    "/Putting/HideExeLogs",
];
pub(super) const VIDEO_RESTORE: &[&str] = &[
    "/Video/AlignmentGateEnabled",
    "/Video/AutoResumeTiltStream",
    "/Video/AutoDownloadShotVideos",
    "/Video/AutoOpenShotReplay",
    "/Video/AutoLoadShotHistory",
    "/Video/GroupShotsBySession",
    "/Video/ReduceLiveVideo",
    "/Video/ReplayAsPopup",
    "/Video/ReplayWaitForBoth",
    "/Video/ReplayView",
    "/Video/PopupView",
    "/Video/PopupLayout",
    "/Video/PopupLingerSecs",
    "/Video/PopupWindow",
];
pub(super) const DEBUG_RESTORE: &[&str] = &[
    "/ApplicationSettings/LogLevel",
    "/ApplicationSettings/RotateLogOnStartup",
    "/ApplicationSettings/BackupLogOnRotate",
];

/// The Settings page's editing state, borrowed for one hook call. A macro
/// because the hooks and the restore buttons alternate, and each call needs
/// the fields afresh.
macro_rules! edit_state {
    ($app:expr) => {
        $crate::launch_monitor::SectionState {
            edits: &mut $app.text_edits,
            undo: &mut $app.undo,
            json: &mut $app.settings_json,
            pending_switch: &mut $app.pending_switch,
        }
    };
}

/// The sections below "Launch Monitor" depend on the active one, so do not
/// leave the navigation pointing at whatever took a section's place.
pub(super) fn monitor_changed(egui_ctx: &egui::Context) {
    let launch_monitor = Section::all(&[])
        .iter()
        .position(|section| matches!(section, Section::LaunchMonitor));
    egui_ctx.data_mut(|d| {
        let active = d.get_temp_mut_or_default::<usize>(egui::Id::new("settings_tree_active"));
        *active = (*active).min(launch_monitor.unwrap_or(0));
    });
}

pub fn render(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The fields drawn below are the ones the page has this frame.
    app.text_edits.begin_frame();
    egui::CentralPanel::default()
        .frame(egui::Frame::new())
        .show_inside(ui, |ui| {
            // ── Left navigation tree ─────────────────────────────────────
            let tree_w = 220.0;
            let active = ui
                .ctx()
                .data(|d| d.get_temp::<usize>(egui::Id::new("settings_tree_active")))
                .unwrap_or(0);
            let sections = Section::all(app.monitor_panel.settings_sections());

            egui::SidePanel::left("settings_tree")
                .exact_width(tree_w)
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel_fill(ui.ctx()))
                        .inner_margin(egui::Margin::symmetric(12, 14)),
                )
                .show_inside(ui, |ui| {
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                        for (i, section) in sections.iter().enumerate() {
                            let label = section.title(app);
                            let resp = theme::pill_tab_button(ui, label, active == i, 36.0);
                            if resp.clicked() {
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(egui::Id::new("settings_tree_active"), i);
                                    d.insert_temp(egui::Id::new("settings_scroll_target"), i);
                                });
                            }
                            // A dot: this section has text still being typed.
                            if let Some(text_section) = section.text_section() {
                                let live = app
                                    .settings_json
                                    .live(&state.settings);
                                if app.text_edits.unsaved_in(live, |s| {
                                    s == text_section
                                }) {
                                    let palette = theme::Palette::of(ui.ctx());
                                    // Readable on the selected entry, whose
                                    // fill is the accent itself.
                                    let dot_color = if active == i {
                                        palette.on_accent
                                    } else {
                                        palette.accent
                                    };
                                    let dot = egui::pos2(
                                        resp.rect.max.x - 12.0,
                                        resp.rect.center().y,
                                    );
                                    ui.painter().circle_filled(dot, 3.5, dot_color);
                                }
                            }
                            ui.add_space(4.0);
                        }
                    });
                });

            // ── Right scrolling column: sections stacked top-down ───────
            // `animated(false)`: a jump to a card from the tree applies at
            // once; an animated scroll only advances while frames keep coming.
            egui::ScrollArea::vertical()
                .id_salt("settings_scroll")
                .auto_shrink([false, false])
                .animated(false)
                .show(ui, |ui| {
                    let target = ui
                        .ctx()
                        .data(|d| d.get_temp::<usize>(egui::Id::new("settings_scroll_target")));
                    ui.ctx().data_mut(|d| {
                        d.remove::<usize>(egui::Id::new("settings_scroll_target"));
                    });

                    // On very wide windows the content stays left-aligned next
                    // to the tree instead of stretching across the screen.
                    ui.set_max_width(ui.available_width().min(form::CONTENT_MAX_WIDTH));

                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: 20,
                            right: 24, // clear of the scroll bar
                            top: 12,
                            bottom: 24,
                        })
                        .show(ui, |ui| {
                            const SECTION_GAP: f32 = 20.0;
                            for (i, section) in sections.iter().enumerate() {
                                if i > 0 {
                                    ui.add_space(SECTION_GAP);
                                }
                                let title = section.title(app);
                                let paths = section.restore_paths(app);
                                let mut changed = changed_count(
                                    &mut app.settings_json,
                                    &state.settings,
                                    paths,
                                );
                                if let Section::LaunchMonitor = section {
                                    // The driver's rows among the generic ones.
                                    changed += changed_count(
                                        &mut app.settings_json,
                                        &state.settings,
                                        app.monitor_panel.connection_restore(),
                                    );
                                }
                                settings_section(ui, i, target, title, changed, |ui| {
                                    section.render(app, ui, state);
                                });
                            }
                        });
                });
        });

    // Everything drawn: save what waits, once no pointer button is held, and
    // show the Undo bar for what was just saved. Fields whose rows are gone
    // (another mode is on) drop out with their texts.
    commit_draft(app, ui.ctx(), false);
    app.text_edits.prune_undrawn();
    render_undo_bar(app, ui);
}

/// Commit the draft to the settings, once no pointer button is held, so a
/// drag or a typed number saves one time, on release. `force` commits at
/// once, as the unsaved-text question's Save does.
pub(super) fn commit_draft(app: &mut AppShell, egui_ctx: &egui::Context, force: bool) {
    if !app.settings_dirty {
        return;
    }
    if !force && egui_ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    let draft = app.settings_draft.clone();
    let before = app.ctx.get_settings();
    app.ctx.update_settings(|s| merge_settings_draft(s, &draft));
    app.settings_dirty = false;
    let after = app.ctx.get_settings();
    record_undo(&mut app.undo, &before, &after);
}

/// The Undo bar: "Saved: <setting>" with an Undo button, at the bottom edge
/// of the page, for about [`UNDO_SECS`] seconds. It is an overlay; the page
/// does not move.
fn render_undo_bar(app: &mut AppShell, ui: &mut egui::Ui) {
    if app.undo.as_ref().is_some_and(|record| record.expired()) {
        app.undo = None;
    }
    let Some(record) = app.undo.as_ref() else {
        return;
    };
    let left = record.until.saturating_duration_since(Instant::now());
    ui.ctx().request_repaint_after(left);
    let label = format!("Saved: {}", record.label);
    let mut undo_clicked = false;
    egui::Area::new(egui::Id::new("settings_undo_bar"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -14.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            // One line while the window is wide enough: the bar wraps only
            // when the text really does not fit.
            ui.set_width(ui.ctx().screen_rect().width() - 48.0);
            let palette = theme::Palette::of(ui.ctx());
            egui::Frame::new()
                .fill(palette.panel)
                .stroke(palette.border_stroke())
                .corner_radius(theme::CORNER_RADIUS)
                .inner_margin(egui::Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&label);
                        if ui.button("Undo").clicked() {
                            undo_clicked = true;
                        }
                    });
                });
        });
    if undo_clicked {
        apply_undo(app);
    }
}

/// Put back exactly the values the Undo bar recorded. Nothing is recorded
/// for the Undo itself.
fn apply_undo(app: &mut AppShell) {
    let Some(record) = app.undo.take() else {
        return;
    };
    let entries = record.entries;
    // On the current settings: a driver write (link cache, known devices) in
    // between stays.
    let ui_state = app.ctx.snapshot();
    app.ctx.update_settings(|s| {
        for (path, value) in &entries {
            if let Some(updated) = write_path(s, path, value) {
                *s = updated;
            }
        }
    });
    // What the undone change does beyond the settings: the alignment gate.
    for (path, value) in &entries {
        app.monitor_panel
            .settings_side_effect(&app.ctx, path, value, &ui_state);
    }
}

/// Apply a settings change the page makes directly, and remember it for the
/// Undo bar.
fn change_with_undo(app: &mut AppShell, change: impl FnOnce(&mut AppSettings)) {
    let before = app.ctx.get_settings();
    app.ctx.update_settings(change);
    let after = app.ctx.get_settings();
    record_undo(&mut app.undo, &before, &after);
}

fn render_application(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            // Left: appearance. Theme controls apply and save at once.
            sub_heading(left, "Appearance");
            let live = &state.settings.application_settings;
            let mut theme_sel = live.theme;
            let (_, slot) = setting_row(left, "Color Theme:", |ui| {
                combo(ui, "app_theme", theme_sel.name(), form::MENU_WIDTH, |ui| {
                    for option in AppTheme::ALL {
                        ui.selectable_value(&mut theme_sel, option, option.name());
                    }
                });
            });
            if theme_sel != live.theme {
                change_with_undo(app, |s| s.application_settings.theme = theme_sel);
            }
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/ApplicationSettings/Theme"],
                "",
            );
            let dark = live.dark_theme;
            let (_, slot) = check_row(left, |ui| {
                let mut dark = dark;
                if ui.checkbox(&mut dark, "Dark Mode").changed() {
                    change_with_undo(app, |s| s.application_settings.dark_theme = dark);
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/ApplicationSettings/DarkTheme"],
                "",
            );
            let high_contrast = live.high_contrast;
            let (_, slot) = check_row(left, |ui| {
                let mut high_contrast = high_contrast;
                if ui
                    .checkbox(&mut high_contrast, "High Contrast")
                    .on_hover_text(
                        "Black or white backgrounds, full-strength text and bold outlines. \
                         Works with every theme in dark and light mode.",
                    )
                    .changed()
                {
                    change_with_undo(app, |s| {
                        s.application_settings.high_contrast = high_contrast
                    });
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/ApplicationSettings/HighContrast"],
                "",
            );
        },
        |right, app| {
            // Right: zoom, then the export / import / restore block. Log file
            // handling lives in the Debug section.
            render_zoom_row(app, right, state);
            // A tidy block of buttons, left-aligned like the rows above.
            setting_row(right, "", |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    settings_transfer::buttons(app, ui);
                });
            });
            setting_row(right, "", |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    render_restore_defaults(app, ui);
                });
            });
        },
    );
}

/// "Restore Default Settings", in the row with Export and Import: a second
/// confirming click, as it has always been. It keeps the link data and the
/// known devices, and is not undoable.
fn render_restore_defaults(app: &mut AppShell, ui: &mut egui::Ui) {
    if app.confirm_restore_defaults {
        if ui
            .add_sized(
                egui::vec2(200.0, 32.0),
                egui::Button::new(
                    egui::RichText::new("Confirm Restore Defaults")
                        .color(theme::on_status(ui.ctx(), theme::DANGER))
                        .strong(),
                )
                .fill(theme::DANGER),
            )
            .clicked()
        {
            let restored = app.ctx.get_settings().restored_defaults();
            // Again under the lock: the driver may just be storing link data.
            app.ctx.update_settings(|s| *s = s.restored_defaults());
            let next_scale = restored.application_settings.clamped_ui_scale_percent();
            app.settings_draft = restored;
            app.settings_dirty = false;
            theme::sync_zoom_factor(ui.ctx(), next_scale);
            app.confirm_restore_defaults = false;
            app.undo = None;
            app.ctx.show_snackbar(
                "Default settings restored. If you use Wi-Fi, enter your Wi-Fi details again.",
                3,
            );
        }
        if ui
            .add_sized(egui::vec2(80.0, 32.0), egui::Button::new("Cancel"))
            .clicked()
        {
            app.confirm_restore_defaults = false;
        }
    } else if ui
        .add_sized(
            egui::vec2(200.0, 32.0),
            egui::Button::new("Restore Default Settings"),
        )
        .on_hover_text(
            "Reset all settings to defaults while keeping your saved Wi-Fi and account details",
        )
        .clicked()
    {
        app.confirm_restore_defaults = true;
    }
}

/// UI scale control: the current percentage is a button that opens a small
/// popup with a 5%-step slider (70..=200); Apply sets and saves it live.
fn render_zoom_row(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let open_id = egui::Id::new("settings_zoom_popup_open");
    let pending_id = egui::Id::new("settings_zoom_popup_pending");
    let ctx = ui.ctx().clone();
    let scale = state
        .settings
        .application_settings
        .clamped_ui_scale_percent();

    let (btn_resp, slot) = setting_row(ui, "App Zoom:", |ui| {
        ui.add(
            egui::Button::new(egui::RichText::new(format!("{scale}%")).strong())
                .min_size(egui::vec2(64.0, form::ROW_HEIGHT)),
        )
        .on_hover_text("Open the UI scale slider")
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/ApplicationSettings/UiScalePercent"],
        "%",
    );
    let btn_rect = btn_resp.rect;
    if btn_resp.clicked() {
        let was_open = ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
        ctx.data_mut(|d| {
            d.insert_temp(open_id, !was_open);
            if !was_open {
                d.insert_temp(pending_id, scale as f32);
            }
        });
    }

    if !ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false) {
        return;
    }
    let mut pending = ctx
        .data(|d| d.get_temp::<f32>(pending_id))
        .unwrap_or(scale as f32);
    let mut close_popup = false;
    let popup_w = 290.0;
    let screen = ctx.screen_rect();
    let anchor_x = btn_rect.min.x.clamp(
        screen.min.x + 8.0,
        (screen.max.x - popup_w - 8.0).max(screen.min.x + 8.0),
    );
    let win = egui::Window::new("UI Scale")
        .id(egui::Id::new("settings_zoom_scale_popup"))
        .anchor(
            egui::Align2::LEFT_TOP,
            egui::vec2(anchor_x, btn_rect.max.y + 6.0),
        )
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .show(&ctx, |ui| {
            ui.set_width(popup_w - 24.0);
            ui.add(
                egui::Slider::new(&mut pending, 70.0..=200.0)
                    .step_by(5.0)
                    .fixed_decimals(0)
                    .suffix("%")
                    .text("UI scale"),
            );
            ui.horizontal_wrapped(|ui| {
                ui.add_space(2.0);
                if ui.button("Cancel").clicked() {
                    close_popup = true;
                }
                if ui
                    .button("Reset (100%)")
                    .on_hover_text("Set the slider back to 100%")
                    .clicked()
                {
                    pending = 100.0;
                }
                ui.add_space(10.0);
                if ui.add(theme::accent_button(&ctx, "Apply")).clicked() {
                    let next = (pending.round() as u32).clamp(70, 200);
                    change_with_undo(app, |s| s.application_settings.ui_scale_percent = next);
                    theme::sync_zoom_factor(&ctx, next);
                    close_popup = true;
                }
            });
        });
    ctx.data_mut(|d| d.insert_temp(pending_id, pending));

    // Close on any press outside the popup (and outside the trigger button).
    let popup_rect = win.as_ref().map(|ir| ir.response.rect);
    if ctx.input(|i| i.pointer.any_pressed()) {
        let ptr = ctx
            .pointer_interact_pos()
            .unwrap_or_else(|| egui::pos2(f32::NEG_INFINITY, 0.0));
        let inside_popup = popup_rect.is_some_and(|r| r.contains(ptr));
        if !inside_popup && !btn_rect.contains(ptr) {
            close_popup = true;
        }
    }
    if close_popup {
        ctx.data_mut(|d| d.insert_temp(open_id, false));
    }
}

fn render_debug(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            // Left: log level and file handling.
            let level_label = format!("{:?}", app.settings_draft.application_settings.log_level);
            let (_, slot) = setting_row(left, "Log Level:", |ui| {
                combo(ui, "log_level", &level_label, form::MENU_WIDTH, |ui| {
                    for option in [
                        LogLevel::Error,
                        LogLevel::Warning,
                        LogLevel::Info,
                        LogLevel::Debug,
                        LogLevel::Trace,
                    ] {
                        let level = &mut app.settings_draft.application_settings.log_level;
                        if ui
                            .selectable_value(level, option, format!("{option:?}"))
                            .changed()
                        {
                            app.settings_dirty = true;
                        }
                    }
                });
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/ApplicationSettings/LogLevel"],
                "",
            );
            let rotate = app.settings_draft.application_settings.rotate_log_on_startup;
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.application_settings.rotate_log_on_startup,
                        "Clear Log File on Startup",
                    )
                    .on_hover_text(
                        "Starts a clean log file each time you open the app. If Backup is \
                         enabled below, the previous log is archived first.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/ApplicationSettings/RotateLogOnStartup"],
                "",
            );
            left.add_enabled_ui(rotate, |ui| {
                let (_, slot) = check_row(ui, |ui| {
                    if ui
                        .checkbox(
                            &mut app.settings_draft.application_settings.backup_log_on_rotate,
                            "Keep Backup of Previous Log File",
                        )
                        .on_hover_text(
                            "Saves a timestamped copy of your previous log file instead of \
                             deleting it.",
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                });
                restore_in(
                    ui,
                    slot,
                    &app.ctx,
                    &state.settings,
                    &mut app.settings_json,
                    &mut app.settings_draft,
                    &mut app.undo,
                    &["/ApplicationSettings/BackupLogOnRotate"],
                    "",
                );
            });
            note(left, "Applies when the app starts");
        },
        |right, app| {
            // Right: Debug Console window (same window the top bar used to open).
            let debug_label = if app.show_debug_console {
                "Close Debug Console"
            } else {
                "Open Debug Console"
            };
            let mut debug_resp = None;
            setting_row(right, "", |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    debug_resp = Some(
                        ui.add(
                            egui::Button::new(egui::RichText::new(debug_label).strong())
                                .min_size(egui::vec2(0.0, form::ROW_HEIGHT)),
                        )
                        .on_hover_text(
                            "Click to toggle the Debug Console window;\n\
                             hold 1s or right-click for Advanced Debug",
                        ),
                    );
                });
            });
            let debug_resp = debug_resp.expect("the row ran");
            let primary_down = right.input(|i| i.pointer.primary_down());
            if (primary_down || !debug_resp.is_pointer_button_down_on())
                && app
                    .debug_hold
                    .update(&debug_resp, std::time::Duration::from_secs(1))
            {
                app.debug_hold_suppress_click = true;
                if let Some(open) = app.monitor_panel.debug_tool_open() {
                    *open = true;
                }
            }
            if debug_resp.clicked() {
                if !std::mem::take(&mut app.debug_hold_suppress_click) {
                    app.show_debug_console = !app.show_debug_console;
                }
            } else if !debug_resp.is_pointer_button_down_on() {
                app.debug_hold_suppress_click = false;
            }
            if debug_resp.secondary_clicked() {
                if let Some(open) = app.monitor_panel.debug_tool_open() {
                    *open = !*open;
                }
            }
            note(right, "Opens the live app log in its own window.");
            setting_row(right, "", |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    log_export_window::button(app, ui);
                });
            });
            let tester = setting_row(right, "", |ui| {
                let mut clicked = false;
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    clicked = ui
                        .add(
                            egui::Button::new(egui::RichText::new("Open OpenConnect Tester").strong())
                                .min_size(egui::vec2(0.0, form::ROW_HEIGHT)),
                        )
                        .clicked();
                });
                clicked
            })
            .0;
            if tester {
                app.open_tester(right.ctx());
            }
            note(
                right,
                "Stand-in for the simulator in its own window: pick a club and see every \
                 shot the app sends.",
            );
            let popup = setting_row(right, "", |ui| {
                let mut clicked = false;
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    clicked = ui
                        .add(
                            egui::Button::new(egui::RichText::new("Test Last Shot as Popup").strong())
                                .min_size(egui::vec2(0.0, form::ROW_HEIGHT)),
                        )
                        .clicked();
                });
                clicked
            })
            .0;
            if popup {
                let mut shots = state.shot_store.iter();
                match shots.find(|shot| shot.video_count() > 0) {
                    Some(shot) => app.open_replay_popup(shot, state),
                    None => app.ctx.show_snackbar("There is no shot with a video yet.", 3),
                }
            }
            note(right, "Plays the newest shot video in the popup, as after a real shot.");
        },
    );
}

const SPLIT_PACKETS_HINT: &str =
    "Sends the ball data right away, so the ball flies without delay. The club data follows in a \
     second packet with the same shot number as soon as the launch monitor has it. Off: the shot \
     waits up to 3.5 seconds for the club data. GSPro only; applies to the MLM2PRO over Native Wi-Fi.";

fn render_simulator(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Presets:");
        if ui
            .add(egui::Button::new("GSPro"))
            .on_hover_text("Load the default GSPro settings")
            .clicked()
        {
            app.settings_draft.apply_gspro_preset();
            app.settings_dirty = true;
        }
        if ui
            .add(egui::Button::new("Infinite Tees"))
            .on_hover_text("Load the default Infinite Tees settings")
            .clicked()
        {
            app.settings_draft.apply_infinite_tees_preset();
            app.settings_dirty = true;
        }
        if ui
            .add(egui::Button::new("Muni Golf"))
            .on_hover_text("Load the default Muni Golf settings")
            .clicked()
        {
            app.settings_draft.apply_muni_golf_preset();
            app.settings_dirty = true;
        }
    });
    ui.add_space(6.0);

    two_columns(
        ui,
        &mut *app,
        |left, app| {
            // Left: connection — the endpoints and the relay.
            sub_heading(left, "Connection");
            let (ip, relay_port) = {
                let oc = &app.settings_draft.open_connect;
                (oc.gs_pro_ip.clone(), oc.api_relay_port)
            };
            app.text_edits.field(
                left,
                "sim_ip",
                "Simulator IP Address",
                TextSection::Simulator,
                &ip,
                Some("simulator"),
                "/OpenConnect/GsProIp",
                valid_address,
                false,
                false,
                true,
                None,
                None,
                &mut app.settings_draft,
                &mut app.settings_dirty,
            );
            let port = app.settings_draft.open_connect.gs_pro_port;
            app.text_edits.field(
                left,
                "sim_port",
                "Simulator Port",
                TextSection::Simulator,
                &port.to_string(),
                Some("simulator"),
                "/OpenConnect/GsProPort",
                valid_port,
                false,
                false,
                true,
                None,
                None,
                &mut app.settings_draft,
                &mut app.settings_dirty,
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.open_connect.enable_api_relay,
                        "Enable Connector Relay",
                    )
                    .on_hover_text(
                        "Forward simulator data to another connector app on the relay port.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/OpenConnect/EnableApiRelay"],
                "",
            );
            app.text_edits.field(
                left,
                "relay_port",
                "Connector Relay Port",
                TextSection::Simulator,
                &relay_port.to_string(),
                None,
                "/OpenConnect/ApiRelayPort",
                valid_port,
                false,
                false,
                true,
                None,
                None,
                &mut app.settings_draft,
                &mut app.settings_dirty,
            );
            let palette = theme::Palette::of(left.ctx());
            match &state.relay_status {
                RelayStatus::Stopped => {}
                RelayStatus::Starting(port) => {
                    note(left, &format!("Relay starting on port {port}..."));
                }
                RelayStatus::Listening(port) => {
                    let text = format!("Relay running on port {port}");
                    left.colored_label(palette.readable(theme::OK), text);
                }
                RelayStatus::Failed(reason) => {
                    let text = format!("Relay not running: {reason}");
                    left.add(
                        egui::Label::new(
                            egui::RichText::new(text).color(palette.readable(theme::DANGER)),
                        )
                        .wrap(),
                    );
                }
            }
        },
        |right, app| {
            // Right: launch behaviour.
            sub_heading(right, "Behaviour");
            let (_, slot) = check_row(right, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.open_connect.auto_start_gs_pro,
                        "Launch Simulator Automatically",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/OpenConnect/AutoStartGsPro"],
                "",
            );
            let (_, slot) = check_row(right, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.open_connect.skip_gs_pro_launcher,
                        "Skip Simulator Launcher",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/OpenConnect/SkipGsProLauncher"],
                "",
            );
            note(right, "Applies when the app starts");
            let supported = app.settings_draft.open_connect.supports_split_packets();
            let (_, slot) = check_row(right, |ui| {
                let mut split = app.settings_draft.open_connect.split_packets && supported;
                if ui
                    .add_enabled(
                        supported,
                        egui::Checkbox::new(&mut split, "OpenConnect Split Packets (GSPro)"),
                    )
                    .on_hover_text(SPLIT_PACKETS_HINT)
                    .on_disabled_hover_text(SPLIT_PACKETS_HINT)
                    .changed()
                {
                    app.settings_draft.open_connect.split_packets = split;
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/OpenConnect/SplitPackets"],
                "",
            );
            if !supported {
                note(
                    right,
                    if app.settings_draft.open_connect.pretend_sgo {
                        "Split packets are not available while pretending to be SquareGolf."
                    } else {
                        "Split packets need GSPro (port 921). Other simulators get one packet \
                         per shot, once the club data is there."
                    },
                );
            }
        },
    );

    // Full width: program path + Browse, which saves at once.
    ui.add_space(6.0);
    let exe = app.settings_draft.open_connect.gs_pro_exe.clone();
    let browse = app.text_edits.field(
        ui,
        "sim_exe",
        "Simulator Program Path",
        TextSection::Simulator,
        &exe,
        None,
        "/OpenConnect/GsProExe",
        valid_any,
        false,
        app.exe_picker.is_none(),
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
    if browse {
        let current = app.settings_draft.open_connect.gs_pro_exe.clone();
        app.exe_picker = open_exe_picker(&current, ui.ctx());
        if app.exe_picker.is_none() {
            app.ctx.show_snackbar("Could not open the file dialog.", 3);
        }
    }
}

fn render_launch_monitor(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let before = app.settings_draft.monitors.active_monitor;
    let name = app
        .monitors
        .descriptor(before)
        .map_or("", |d| d.display_name)
        .to_string();
    let mut selected = before;
    // One two-column row: the monitor on the left, the driver's connection
    // row (mode, model, ...) on the right.
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            setting_row(left, "Launch Monitor:", |ui| {
                combo(ui, "active_launch_monitor", &name, form::MENU_WIDTH, |ui| {
                    for monitor in app.monitors.descriptors() {
                        ui.selectable_value(&mut selected, monitor.kind, monitor.display_name);
                    }
                });
            });
        },
        |right, app| {
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            app.settings_dirty |= app
                .monitor_panel
                .connection_mode(right, &cx, &mut app.settings_draft, &mut edit_state!(app));
        },
    );
    if selected != before {
        // The switch may hide the old monitor's text fields: every
        // monitor change goes through the shell, which asks about the
        // unsaved text and applies it at once while the unit is down.
        app.pending_switch = Some(SwitchPick {
            path: "/Monitors/ActiveMonitor",
            value: json!(selected),
        });
    }
    if app.settings_draft.monitors.active_monitor != app.monitor_panel.kind() {
        // The backend is shutting the old one down and starting this one.
        note(ui, "Switching...");
    }
    if let Some(hint) = app.monitor_panel.connection_mode_hint(&app.settings_draft) {
        note(ui, hint);
    }
    ui.add_space(6.0);

    two_columns(
        ui,
        &mut *app,
        |left, app| {
            // Left: connection behaviour.
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app
                            .settings_draft
                            .launch_monitor
                            .auto_start_launch_monitor,
                        "Auto-Connect Launch Monitor",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/LaunchMonitor/AutoStartLaunchMonitor"],
                "",
            );
            app.settings_dirty |= app.monitor_panel.connection_options(
                ConnectionSlot::AfterAutoConnect,
                left,
                &cx,
                &mut app.settings_draft,
                &mut edit_state!(app),
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.launch_monitor.auto_disarm,
                        "Auto-Disarm Between Shots (Not for Driving Range)",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/LaunchMonitor/AutoDisarm"],
                "",
            );
        },
        |right, app| {
            // Right: device identity + timing.
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            app.settings_dirty |= app.monitor_panel.connection_options(
                ConnectionSlot::BeforeReconnectWait,
                right,
                &cx,
                &mut app.settings_draft,
                &mut edit_state!(app),
            );
            if !app.monitor_panel.connection_mode_shows_reconnect() {
                let (_, slot) = setting_row(right, "Reconnect Wait Time:", |ui| {
                    u64_drag(
                        ui,
                        &mut app.settings_draft.launch_monitor.reconnect_interval,
                        1..=3600,
                        " s",
                        &mut app.settings_dirty,
                    );
                });
                restore_in(
                    right,
                    slot,
                    &app.ctx,
                    &state.settings,
                    &mut app.settings_json,
                    &mut app.settings_draft,
                    &mut app.undo,
                    &["/LaunchMonitor/ReconnectInterval"],
                    " s",
                );
            }
        },
    );

    let cx = MonitorUiContext {
        ctx: &app.ctx,
        state,
    };
    app.settings_dirty |= app.monitor_panel.connection_extras(
        ui,
        &cx,
        &mut app.settings_draft,
        &mut edit_state!(app),
    );

    ui.add_space(6.0);
    let export = app.settings_draft.launch_monitor.custom_export_path.clone();
    app.text_edits.field(
        ui,
        "export_folder",
        "Shot Export Folder",
        TextSection::LaunchMonitor,
        &export,
        None,
        "/LaunchMonitor/CustomExportPath",
        valid_any,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
}

fn render_putting(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.putting_enabled,
                        "Enable Putting",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/PuttingEnabled"],
                "",
            );
            if app.settings_draft.putting.use_native_putting {
                sub_heading(left, "Built-in Tracker");
                let (_, slot) = check_row(left, |ui| {
                    if ui
                        .checkbox(
                            &mut app.settings_draft.putting.only_launch_when_putting,
                            "Open and Close Putting Window With the Putter",
                        )
                        .on_hover_text(
                            "Opens the putting window and starts the camera when your \
                             simulator selects the putter, and closes it for every other \
                             club (Auto Close on the Home page).",
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                });
                restore_in(
                    left,
                    slot,
                    &app.ctx,
                    &state.settings,
                    &mut app.settings_json,
                    &mut app.settings_draft,
                    &mut app.undo,
                    &["/Putting/OnlyLaunchWhenPutting"],
                    "",
                );
            }
        },
        |right, app| {
            let (_, slot) = check_row(right, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.use_native_putting,
                        "Use Built-in Putting",
                    )
                    .on_hover_text(
                        "Use the app's built-in webcam putting tracker instead of an \
                         external putting app.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/UseNativePutting"],
                "",
            );
            let open_window = setting_row(right, "", |ui| {
                ui.button("Open Putting").on_hover_text(
                    "Open or focus the built-in putting tracker window (same as the Putting \
                     Cam button in the top bar)",
                )
            })
            .0
            .clicked();
            if open_window {
                app.open_putting_window(right.ctx());
            }
        },
    );

    // The external ball_tracking / webcam script settings only apply when
    // the built-in tracker is off.
    if app.settings_draft.putting.use_native_putting {
        return;
    }

    ui.add_space(6.0);
    sub_heading(ui, "External Putting App");
    note(ui, "These apply when putting is turned on again.");
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.only_launch_when_putting,
                        "Only Run When Putter Is Selected",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/OnlyLaunchWhenPutting"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.hide_console_window,
                        "Hide External App Console Window",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/HideConsoleWindow"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app
                            .settings_draft
                            .putting
                            .auto_hide_putting_when_auto_launch_disabled,
                        "Auto-Hide Camera Window",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/AutoHidePuttingWhenAutoLaunchDisabled"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.keep_putting_cam_on_top,
                        "Keep Camera Window on Top",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/KeepPuttingCamOnTop"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.putting.hide_exe_logs,
                        "Hide External App Logs",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Putting/HideExeLogs"],
                "",
            );
        },
        |right, app| {
            let putting_port = app.settings_draft.putting.putting_port;
            setting_row(right, "Putting Port:", |ui| {
                ui.add_enabled(
                    false,
                    theme::text_input(&mut putting_port.to_string())
                        .desired_width(form::NUMBER_WIDTH),
                );
            });
            setting_row(right, "Camera Number:", |ui| {
                i32_drag(
                    ui,
                    &mut app.settings_draft.putting.webcam_index,
                    0..=64,
                    "",
                    &mut app.settings_dirty,
                );
            });
            setting_row(right, "Camera Preview Width:", |ui| {
                i32_drag(
                    ui,
                    &mut app.settings_draft.putting.cam_preview_width,
                    64..=3840,
                    " px",
                    &mut app.settings_dirty,
                );
            });
            let ball_color = app.settings_draft.putting.ball_color.clone();
            app.text_edits.field(
                right,
                "ball_color",
                "Ball Color",
                TextSection::Putting,
                &ball_color,
                None,
                "/Putting/BallColor",
                valid_any,
                false,
                false,
                true,
                None,
                None,
                &mut app.settings_draft,
                &mut app.settings_dirty,
            );
        },
    );

    ui.add_space(6.0);
    let (exe_path, exe_args) = (
        app.settings_draft.putting.exe_path.clone(),
        app.settings_draft.putting.additional_exe_args.clone(),
    );
    app.text_edits.field(
        ui,
        "putting_exe",
        "External Putting App Path",
        TextSection::Putting,
        &exe_path,
        None,
        "/Putting/ExePath",
        valid_any,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
    app.text_edits.field(
        ui,
        "putting_args",
        "Extra Startup Options (External App)",
        TextSection::Putting,
        &exe_args,
        None,
        "/Putting/AdditionalExeArgs",
        valid_any,
        false,
        false,
        true,
        None,
        None,
        &mut app.settings_draft,
        &mut app.settings_dirty,
    );
}

fn render_video(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let alignment = app.monitor.supports(|c| c.alignment);
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            // Left: what happens to the shots.
            sub_heading(left, "Shot Videos");
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.video.auto_download_shot_videos,
                        "Automatically Download Shot Videos",
                    )
                    .on_hover_text(
                        "Automatically save each shot's video clip from the launch monitor so \
                         you can watch it in Shot Replay.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/AutoDownloadShotVideos"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.video.group_shots_by_session,
                        "Save Each Session in Its Own Folder",
                    )
                    .on_hover_text(
                        "One folder per session with all its shots, videos and a CSV file. \
                         Uncheck to save every shot in a folder of its own. Shots saved so \
                         far stay where they are.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/GroupShotsBySession"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.video.auto_load_shot_history,
                        "Load Previous Shots on Startup",
                    )
                    .on_hover_text(
                        "List the shots of earlier sessions when the app starts. Without this \
                         the list starts empty; earlier sessions can still be loaded from it.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/AutoLoadShotHistory"],
                "",
            );
            note(left, "Applies when the app starts");
            if alignment {
                shot_replay_row(left, app, state);
            }
        },
        |right, app| {
            // Right: the alignment gate and the live quality, or the replay
            // row and the quality when there is no alignment.
            if alignment {
                sub_heading(right, "Alignment");
            } else {
                shot_replay_row(right, app, state);
            }
            {
                let cx = MonitorUiContext {
                    ctx: &app.ctx,
                    state,
                };
                if app
                    .monitor_panel
                    .video_settings(right, &cx, &mut app.settings_draft, &mut edit_state!(app))
                {
                    app.settings_dirty = true;
                }
            }
            {
                let cx = MonitorUiContext {
                    ctx: &app.ctx,
                    state,
                };
                app.settings_dirty |= app
                    .monitor_panel
                    .video_options(right, &cx, &mut app.settings_draft, &mut edit_state!(app));
            }
            let (_, slot) = check_row(right, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.video.reduce_live_video,
                        "Reduce Live Video Quality (Slow Computers)",
                    )
                    .on_hover_text(
                        "Shows the alignment cameras smaller and with fewer pictures per \
                         second. Shot replays are not affected.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/ReduceLiveVideo"],
                "",
            );
        },
    );

    render_replay(app, ui, state);

    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!(
                "Saved shot data and videos are stored in {}.",
                app.ctx.shots_dir().display()
            ))
            .weak(),
        )
        .wrap(),
    );
}

/// The "Open Shot Replay After Each Shot" row, on either column.
fn shot_replay_row(ui: &mut egui::Ui, app: &mut AppShell, state: &UiState) {
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut app.settings_draft.video.auto_open_shot_replay,
                "Open Shot Replay After Each Shot",
            )
            .on_hover_text(
                "Open the Shot Replay window automatically when a new shot video has been \
                 downloaded, with Angle 1 (Down-The-Line) and Angle 2 (Impact) switches \
                 when both exist.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        &app.ctx,
        &state.settings,
        &mut app.settings_json,
        &mut app.settings_draft,
        &mut app.undo,
        &["/Video/AutoOpenShotReplay"],
        "",
    );
}

/// How new shots are replayed. Saved with the rest of the page, once no
/// pointer button is held; the replay windows change the same settings, and
/// the draft follows them.
fn render_replay(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let views = ReplayAngle::ALL.map(|view| (view, view.setting_label()));
    let layouts = ReplayLayout::ALL.map(|layout| (layout, layout.label()));

    ui.add_space(10.0);
    two_columns(
        ui,
        &mut *app,
        |left, app| {
            sub_heading(left, "Replay Window");
            let popup = app.settings_draft.video.replay_as_popup;
            let selected = if popup { "Video Popup" } else { "Shot Replay Window" };
            let (_, slot) = setting_row(left, "Show in:", |ui| {
                combo(ui, "replay_kind", selected, form::MENU_WIDTH, |ui| {
                    if ui
                        .selectable_value(
                            &mut app.settings_draft.video.replay_as_popup,
                            false,
                            "Shot Replay Window",
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                    if ui
                        .selectable_value(
                            &mut app.settings_draft.video.replay_as_popup,
                            true,
                            "Video Popup",
                        )
                        .changed()
                    {
                        app.settings_dirty = true;
                    }
                });
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/ReplayAsPopup"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                if ui
                    .checkbox(
                        &mut app.settings_draft.video.replay_wait_for_both,
                        "Wait for Both Videos",
                    )
                    .on_hover_text(
                        "The second video arrives a few seconds after the first. On: both \
                         start together once they are there. Off: the first one plays right \
                         away, then both.",
                    )
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/ReplayWaitForBoth"],
                "",
            );
            let current = views
                .iter()
                .find(|(view, _)| *view == app.settings_draft.video.replay_view)
                .map_or("", |(_, text)| text);
            let (_, slot) = setting_row(left, "Videos:", |ui| {
                combo(ui, "replay_view", current, form::MENU_WIDTH, |ui| {
                    for (option, text) in &views {
                        if ui
                            .selectable_value(
                                &mut app.settings_draft.video.replay_view,
                                *option,
                                *text,
                            )
                            .changed()
                        {
                            app.settings_dirty = true;
                        }
                    }
                });
            });
            restore_in(
                left,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/ReplayView"],
                "",
            );
            note(left, "Also remembers what you choose in the window, and where you put it.");
        },
        |right, app| {
            sub_heading(right, "Popup");
            let current = views
                .iter()
                .find(|(view, _)| *view == app.settings_draft.video.popup_view)
                .map_or("", |(_, text)| text);
            let (_, slot) = setting_row(right, "Videos:", |ui| {
                combo(ui, "popup_view", current, form::MENU_WIDTH, |ui| {
                    for (option, text) in &views {
                        if ui
                            .selectable_value(
                                &mut app.settings_draft.video.popup_view,
                                *option,
                                *text,
                            )
                            .changed()
                        {
                            app.settings_dirty = true;
                        }
                    }
                });
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/PopupView"],
                "",
            );
            let side_by_side = app.settings_draft.video.popup_view == ReplayAngle::SideBySide;
            let current = layouts
                .iter()
                .find(|(layout, _)| *layout == app.settings_draft.video.popup_layout)
                .map_or("", |(_, text)| text);
            let (_, slot) = setting_row(right, "Arrangement:", |ui| {
                ui.add_enabled_ui(side_by_side, |ui| {
                    combo(ui, "popup_layout", current, form::MENU_WIDTH, |ui| {
                        for (option, text) in &layouts {
                            if ui
                                .selectable_value(
                                    &mut app.settings_draft.video.popup_layout,
                                    *option,
                                    *text,
                                )
                                .changed()
                            {
                                app.settings_dirty = true;
                            }
                        }
                    });
                });
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/PopupLayout"],
                "",
            );
            let (_, slot) = setting_row(right, "Closes After:", |ui| {
                if ui
                    .add_sized(
                        egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                        egui::DragValue::new(&mut app.settings_draft.video.popup_linger_secs)
                            .range(0..=60)
                            .suffix(" s")
                            // A typed number commits on Enter or leaving the box.
                            .update_while_editing(false),
                    )
                    .on_hover_text("How long the popup stays after the video has ended.")
                    .changed()
                {
                    app.settings_dirty = true;
                }
            });
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/PopupLingerSecs"],
                " s",
            );
            app.popup_place
                .show(right, &app.ctx, state, &replay_popup::PLACE);
            // One button for the whole place group: screen, position and
            // size; the slot keeps its restore button on the line.
            let (adjust, slot) = setting_row(right, "", |ui| {
                ui.button("Place and Resize by Hand...").on_hover_text(
                    "Opens the popup so that you can drag it where it belongs.",
                )
            });
            let adjust = adjust.clicked();
            restore_in(
                right,
                slot,
                &app.ctx,
                &state.settings,
                &mut app.settings_json,
                &mut app.settings_draft,
                &mut app.undo,
                &["/Video/PopupWindow"],
                "",
            );
            if adjust {
                app.adjust_replay_popup(state);
            }
        },
    );
}

fn open_exe_picker(
    current: &str,
    egui_ctx: &egui::Context,
) -> Option<mpsc::Receiver<Option<PathBuf>>> {
    let start_dir = Path::new(current.trim())
        .parent()
        .filter(|dir| dir.is_dir())
        .map(Path::to_path_buf);
    open_dialog(egui_ctx, move || {
        let mut dialog = rfd::FileDialog::new().set_title("Select Simulator Program");
        if cfg!(windows) {
            dialog = dialog
                .add_filter("Programs", &["exe", "bat", "cmd", "lnk"])
                .add_filter("All Files", &["*"]);
        }
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        dialog.pick_file()
    })
}

/// Run a native file dialog on its own thread so the UI keeps running. The
/// result arrives on the returned channel (`None` inside = cancelled).
pub(super) fn open_dialog(
    egui_ctx: &egui::Context,
    show: impl FnOnce() -> Option<PathBuf> + Send + 'static,
) -> Option<mpsc::Receiver<Option<PathBuf>>> {
    let egui_ctx = egui_ctx.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            // The Linux portal backend talks D-Bus through Tokio.
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build();
            let _guard = runtime.as_ref().ok().map(|rt| rt.enter());
            let _ = tx.send(show());
            egui_ctx.request_repaint();
        })
        .ok()?;
    Some(rx)
}

/// Take the file dialog result, if it has finished, as an unsaved edit.
pub(super) fn poll_exe_picker(app: &mut AppShell) {
    let Some(rx) = &app.exe_picker else {
        return;
    };
    match rx.try_recv() {
        Err(mpsc::TryRecvError::Empty) => return,
        Ok(Some(path)) => {
            app.settings_draft.open_connect.gs_pro_exe = path.to_string_lossy().into_owned();
            // The dialog result is saved at once; any typed text is gone.
            app.text_edits.clear("sim_exe");
            app.settings_dirty = true;
        }
        Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {}
    }
    app.exe_picker = None;
}

/// Merge only the user-editable fields owned by the Settings page, preserving
/// backend-owned link data, caches, and secondary-window preferences.
fn merge_settings_draft(target: &mut AppSettings, draft: &AppSettings) {
    // OpenConnect (preserve pretend_sgo)
    target.open_connect.auto_start_gs_pro = draft.open_connect.auto_start_gs_pro;
    target.open_connect.skip_gs_pro_launcher = draft.open_connect.skip_gs_pro_launcher;
    target.open_connect.gs_pro_ip = draft.open_connect.gs_pro_ip.clone();
    target.open_connect.gs_pro_port = draft.open_connect.gs_pro_port;
    target.open_connect.gs_pro_exe = draft.open_connect.gs_pro_exe.clone();
    target.open_connect.enable_api_relay = draft.open_connect.enable_api_relay;
    target.open_connect.api_relay_port = draft.open_connect.api_relay_port;
    target.open_connect.split_packets = draft.open_connect.split_packets;

    // Launch monitors: each one decides what belongs to its driver (MLM2PRO:
    // preserve bluetooth_device_name, known_bluetooth_ids, link_cache and the
    // web API account, see `Mlm2ProSettings::merge_draft`).
    target.launch_monitor = draft.launch_monitor.clone();
    target.monitors.merge_draft(&draft.monitors);

    // Putting (preserve native_putting, auto_start_putting, putting_port, launch_ball_tracker)
    target.putting.use_native_putting = draft.putting.use_native_putting;
    target.putting.putting_enabled = draft.putting.putting_enabled;
    target.putting.only_launch_when_putting = draft.putting.only_launch_when_putting;
    target.putting.hide_console_window = draft.putting.hide_console_window;
    target.putting.auto_hide_putting_when_auto_launch_disabled =
        draft.putting.auto_hide_putting_when_auto_launch_disabled;
    target.putting.keep_putting_cam_on_top = draft.putting.keep_putting_cam_on_top;
    target.putting.hide_exe_logs = draft.putting.hide_exe_logs;
    target.putting.webcam_index = draft.putting.webcam_index;
    target.putting.ball_color = draft.putting.ball_color.clone();
    target.putting.cam_preview_width = draft.putting.cam_preview_width;
    target.putting.exe_path = draft.putting.exe_path.clone();
    target.putting.additional_exe_args = draft.putting.additional_exe_args.clone();

    // Video (preserve alignment_overlay_enabled; alignment_gate_enabled is
    // applied by the Alignment section as soon as it is toggled)
    target.video.auto_download_shot_videos = draft.video.auto_download_shot_videos;
    target.video.auto_open_shot_replay = draft.video.auto_open_shot_replay;
    target.video.auto_load_shot_history = draft.video.auto_load_shot_history;
    target.video.group_shots_by_session = draft.video.group_shots_by_session;
    target.video.auto_resume_tilt_stream = draft.video.auto_resume_tilt_stream;
    target.video.reduce_live_video = draft.video.reduce_live_video;
    target.video.replay_as_popup = draft.video.replay_as_popup;
    target.video.replay_wait_for_both = draft.video.replay_wait_for_both;
    target.video.replay_view = draft.video.replay_view;
    target.video.popup_view = draft.video.popup_view;
    target.video.popup_layout = draft.video.popup_layout;
    target.video.popup_linger_secs = draft.video.popup_linger_secs;

    // Application (preserve debug_console; dark_theme, theme,
    // high_contrast and ui_scale_percent persist immediately when changed)
    target.application_settings.log_level = draft.application_settings.log_level;
    target.application_settings.rotate_log_on_startup =
        draft.application_settings.rotate_log_on_startup;
    target.application_settings.backup_log_on_rotate =
        draft.application_settings.backup_log_on_rotate;
}

/// A full-width stacked settings section card. When `scroll_target` matches
/// `index` (set by a left-tree click) the card is scrolled into view.
/// `changed` is how many of the section's settings differ from their
/// defaults, shown as a weak "N changed" next to the title.
fn settings_section(
    ui: &mut egui::Ui,
    index: usize,
    scroll_target: Option<usize>,
    title: &str,
    changed: usize,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let title_resp = theme::card(ui)
        .inner_margin(egui::Margin::symmetric(20, 18))
        .show(ui, |ui| {
            let w = ui.available_width();
            ui.set_width(w);
            // The card never grows wider than the column it is in: a row that
            // wants more overflows inside it instead of stretching the card
            // past the window.
            ui.set_max_width(w);
            ui.spacing_mut().item_spacing.y = 6.0;
            let title_resp = ui
                .horizontal_wrapped(|ui| {
                    let title_resp = theme::section_title(ui, title);
                    if changed > 0 {
                        ui.add_space(8.0);
                        ui.weak(format!("{changed} changed"));
                    }
                    title_resp
                })
                .inner;
            ui.add_space(8.0);
            add_contents(ui);
            title_resp
        })
        .inner;
    if scroll_target == Some(index) {
        // The scroll area is not animated, so this jump applies at once.
        title_resp.scroll_to_me(Some(egui::Align::Min));
    }
}

#[cfg(test)]
mod tests {
    use super::merge_settings_draft;
    use crate::launch_monitor::LaunchMonitorKind;
    use crate::settings::AppSettings;
    use eframe::egui;
    use std::collections::BTreeSet;

    /// Fields intentionally NOT merged by `merge_settings_draft` (owned by the
    /// backend, persisted immediately elsewhere, or edited in secondary windows).
    /// This is the documented contract; see the per-section comments in
    /// `merge_settings_draft`. Kept in PascalCase `Section.Field` form.
    const DOCUMENTED_EXCLUSIONS: &[&str] = &[
        // Written by the windows themselves when the user moves them.
        "Monitors.SquareGolf.AlignmentWindow",
        "Monitors.SquareGolf.BallWindow",
        "Monitors.SquareGolf.TargetAngle",
        // Application: theme/scale/console persist immediately on toggle.
        "ApplicationSettings.CheckPreviewUpdates",
        "ApplicationSettings.DarkTheme",
        "ApplicationSettings.Theme",
        "ApplicationSettings.HighContrast",
        "ApplicationSettings.DebugConsole",
        "ApplicationSettings.UiScalePercent",
        // OpenConnect: simulator-identity flags owned by presets / other UI.
        "OpenConnect.PretendSquareGolf",
        // Link data, device name and known IDs, maintained by the driver.
        "Monitors.Mlm2Pro.WebApiUrl",
        "Monitors.Mlm2Pro.WebApiToken",
        "Monitors.Mlm2Pro.WebApiUserId",
        "Monitors.Mlm2Pro.WebApiExpireDate",
        "Monitors.Mlm2Pro.WebApiDeviceId",
        "Monitors.Mlm2Pro.BluetoothDeviceName",
        "Monitors.Mlm2Pro.KnownBluetoothIDs",
        "Monitors.Mlm2Pro.KmsCache",
        // Putting: tracker-launch policy + native tracker config owned elsewhere.
        "Putting.AutoStartPutting",
        "Putting.PuttingPort",
        "Putting.LaunchBallTracker",
        "Putting.NativePutting",
        // Video: overlay toggled from the Video window, gate applied live.
        "Video.AlignmentGateEnabled",
        "Video.AlignmentOverlayEnabled",
        // Replays: the places belong to the windows themselves; the choices
        // are saved with the rest of the page now.
        "Video.ReplayWindow",
        "Video.PopupWindow",
        "ApplicationSettings.MainWindow",
    ];

    /// The settings as JSON, with each monitor lifted to a section of its own
    /// (`Monitors.Mlm2Pro`) so that its fields are compared one by one.
    fn sections(settings: &AppSettings) -> serde_json::Value {
        let mut json = serde_json::to_value(settings).unwrap();
        let monitors = json["Monitors"].as_object_mut().unwrap();
        let active = monitors.remove("ActiveMonitor").unwrap();
        for (kind, fields) in std::mem::take(monitors) {
            json[format!("Monitors.{kind}")] = fields;
        }
        json["Monitors"]["ActiveMonitor"] = active;
        json
    }

    /// Collects `Section.Field` paths (no recursion into nested values) where the
    /// two settings JSON objects differ.
    fn unmerged_paths(draft: &serde_json::Value, target: &serde_json::Value) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let Some(draft_obj) = draft.as_object() else {
            return out;
        };
        let Some(target_obj) = target.as_object() else {
            return out;
        };
        for (section, draft_fields) in draft_obj {
            let Some(target_fields) = target_obj.get(section).and_then(|v| v.as_object()) else {
                // Whole section missing/differing in target.
                if draft_fields != target_obj.get(section).unwrap_or(&serde_json::Value::Null) {
                    out.insert(format!("{section}.*"));
                }
                continue;
            };
            let Some(draft_fields_obj) = draft_fields.as_object() else {
                continue;
            };
            for (field, draft_val) in draft_fields_obj {
                let target_val = target_fields.get(field).unwrap_or(&serde_json::Value::Null);
                if draft_val != target_val {
                    out.insert(format!("{section}.{field}"));
                }
            }
        }
        out
    }

    /// DEF-07 future-proofing: the distinctive draft must actually customize
    /// **every** schema field. If a new field is added to `AppSettings` and this
    /// helper is not updated, the field will equal its default and this test
    /// fails — forcing the author to exercise (and classify) it.
    #[test]
    fn distinctive_draft_covers_every_schema_field() {
        let draft = crate::settings::distinctive::settings();
        let default = AppSettings::default();
        let dj = sections(&draft);
        let defaultj = sections(&default);

        let dj_obj = dj.as_object().expect("draft object");
        let default_obj = defaultj.as_object().expect("default object");
        let mut not_customized = Vec::new();
        for (section, fields) in dj_obj {
            let Some(fields_obj) = fields.as_object() else {
                continue;
            };
            let default_fields = default_obj.get(section).and_then(|v| v.as_object());
            for (field, val) in fields_obj {
                let default_val = default_fields
                    .and_then(|f| f.get(field))
                    .unwrap_or(&serde_json::Value::Null);
                if val == default_val {
                    not_customized.push(format!("{section}.{field}"));
                }
            }
        }
        assert!(
            not_customized.is_empty(),
            "crate::settings::distinctive::settings() must customize every schema field; \
             these still equal their default (add them to the helper): {not_customized:?}"
        );
    }

    /// DEF-07 regression guard: `merge_settings_draft` (the Settings-page Save
    /// path) must propagate every user-editable field and drop **only** the
    /// documented backend-owned/secondary-window fields. A new field added to
    /// the schema but forgotten in the whitelist shows up here as an unmerged
    /// path absent from [`DOCUMENTED_EXCLUSIONS`], failing the test.
    #[test]
    fn merge_settings_draft_matches_documented_contract() {
        let draft = crate::settings::distinctive::settings();
        let mut target = AppSettings::default();
        merge_settings_draft(&mut target, &draft);

        let draftj = sections(&draft);
        let targetj = sections(&target);
        let unmerged = unmerged_paths(&draftj, &targetj);
        let expected: BTreeSet<String> = DOCUMENTED_EXCLUSIONS
            .iter()
            .map(|s| s.to_string())
            .collect();

        assert_eq!(
            unmerged,
            expected,
            "merge_settings_draft whitelist drifted from the documented contract.\n\
             unmerged-but-not-excluded (would be silently dropped on Save): {:?}\n\
             excluded-but-actually-merged (stale exclusion entry): {:?}",
            unmerged.difference(&expected).collect::<Vec<_>>(),
            expected.difference(&unmerged).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn monitor_sections_are_listed_where_the_driver_places_them() {
        use super::Section;
        use crate::launch_monitor::{MonitorSettingsSection, SectionPlacement};
        let section = |placement| MonitorSettingsSection {
            title: "",
            placement,
            restore: &[],
        };
        assert_eq!(
            Section::all(&[
                section(SectionPlacement::AfterVideo),
                section(SectionPlacement::AfterLaunchMonitor),
                section(SectionPlacement::AfterLaunchMonitor),
            ]),
            [
                Section::Application,
                Section::Simulator,
                Section::LaunchMonitor,
                Section::Monitor(1),
                Section::Monitor(2),
                Section::Putting,
                Section::Video,
                Section::Monitor(0),
                Section::Debug,
            ]
        );
        assert_eq!(Section::all(&[]).len(), 6);
    }

    /// Every text of one rendered frame with its position.
    fn rendered_texts(shapes: Vec<egui::epaint::ClippedShape>) -> Vec<(String, egui::Pos2)> {
        fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Text(text) => out.push((text.galley.text().to_string(), text.pos)),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        shapes.iter().for_each(|s| collect(&s.shape, &mut out));
        out
    }

    /// The MLM2PRO's settings keep the order users know, although the shell and
    /// the driver each contribute a part of the rows.
    #[test]
    fn sgo_page_shows_its_own_options_only() {
        let texts = rendered_page(LaunchMonitorKind::Sgo);
        let shown = |label: &str| texts.iter().any(|(text, _)| text == label);
        for label in [
            "Model:",
            "Ball Position Window",
            "Alignment Window",
            "Screen:",
            "Position:",
            "Size:",
            "Center",
            "Default (1x)",
            "Export Settings...",
            "Import Settings...",
            "Bottom Right",
            "Spin:",
            "Send Selected Club to Launch Monitor",
            "Ignore Full Shots Without Spin",
            "Show Ball Position While Placing the Ball",
            "Auto-Connect Launch Monitor",
        ] {
            assert!(shown(label), "{label}: {texts:?}");
        }
        // The place menus are one width: their closed text may be truncated.
        assert!(
            texts.iter().any(|(text, _)| text.starts_with("Automatic (main scre")),
            "{texts:?}"
        );
        // The monitor menu is one width: the closed text may be truncated.
        assert!(
            texts
                .iter()
                .any(|(text, _)| text.starts_with("Square Golf (Home /")),
            "{texts:?}"
        );
        for label in [
            "Connection Mode:",
            "Wi-Fi Setup",
            "Third-Party Authorization",
            "Device Name:",
            "Video & Alignment",
        ] {
            assert!(!shown(label), "{label}");
        }
    }

    #[test]
    fn mlm2xpro_page_shows_its_own_options_only() {
        let texts = rendered_page(LaunchMonitorKind::Mlm2xPro);
        let shown = |label: &str| texts.iter().any(|(text, _)| text == label);
        for label in [
            "Rapsodo MLM2XPRO",
            "MLM2XPRO",
            "Ball:",
            "Session Type:",
            "Extra Device Name:",
            "Air Pressure:",
            "Send Selected Club to Launch Monitor",
            "Auto-Connect Launch Monitor",
        ] {
            assert!(shown(label), "{label}: {texts:?}");
        }
        for label in ["Connection Mode:", "Wi-Fi Setup", "Model:", "Device Name:"] {
            assert!(!shown(label), "{label}");
        }
    }

    /// Every text on the Settings page while `kind` is the active monitor.
    fn rendered_page(kind: LaunchMonitorKind) -> Vec<(String, egui::Pos2)> {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-settings-order-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| s.monitors.active_monitor = kind);
        ctx.update_ui(|ui| ui.active_monitor = kind);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        let state = ctx.snapshot();

        // Tall enough to show the whole page without scrolling.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 6000.0),
            )),
            ..Default::default()
        };
        let mut texts = Vec::new();
        for _ in 0..3 {
            let output = egui_ctx.run(input.clone(), |egui_ctx| {
                egui::CentralPanel::default()
                    .show(egui_ctx, |ui| super::render(&mut app, ui, &state));
            });
            texts = rendered_texts(output.shapes);
        }
        let _ = std::fs::remove_dir_all(&dir);
        texts
    }

    #[test]
    fn mlm2pro_settings_keep_their_order_on_the_page() {
        let texts = rendered_page(LaunchMonitorKind::Mlm2Pro);
        let groups: [&[&str]; 5] = [
            &[
                "Application",
                "Simulator",
                "Launch Monitor",
                "Wi-Fi Setup",
                "Putting",
                "Video & Alignment",
                "Third-Party Authorization",
                "Debug",
            ],
            &[
                "Auto-Connect Launch Monitor",
                "Wake Launch Monitor Automatically",
                "Auto-Disarm Between Shots (Not for Driving Range)",
            ],
            &["Ball:", "Device Name:", "Reconnect Wait Time:"],
            &[
                "Automatically Download Shot Videos",
                "Save Each Session in Its Own Folder",
                "Load Previous Shots on Startup",
                "Open Shot Replay After Each Shot",
            ],
            &[
                "Require Alignment Before Session",
                "Keep Alignment Level Sensor Active",
                "Reduce Live Video Quality (Slow Computers)",
            ],
        ];
        for group in groups {
            // Section names appear twice: in the navigation and as a title.
            let columns = if group[0] == "Application" { 2 } else { 1 };
            let mut last = vec![f32::NEG_INFINITY; columns];
            for label in group {
                let mut found: Vec<egui::Pos2> = texts
                    .iter()
                    .filter(|(text, _)| text == label)
                    .map(|(_, pos)| *pos)
                    .collect();
                assert_eq!(found.len(), columns, "{label}: {texts:?}");
                found.sort_by(|a, b| a.x.total_cmp(&b.x));
                for (pos, last) in found.iter().zip(&mut last) {
                    assert!(pos.y > *last, "{label} is out of order");
                    *last = pos.y;
                }
            }
        }
        assert!(
            texts.iter().any(|(text, _)| text == "Scan Networks"),
            "shown although no backend is running yet"
        );
    }

    /// The restore buttons cover what they must, and never what they must
    /// not: typed boxes, connections, Wi-Fi, the monitor choice and the
    /// like keep no "restore default" of their own.
    #[test]
    fn restore_lists_exclude_what_must_not_be_restored() {
        let all: Vec<&str> = super::APPLICATION_RESTORE
            .iter()
            .chain(super::SIMULATOR_RESTORE)
            .chain(super::LAUNCH_MONITOR_RESTORE)
            .chain(super::PUTTING_RESTORE)
            .chain(super::VIDEO_RESTORE)
            .chain(super::DEBUG_RESTORE)
            .copied()
            .collect();
        for excluded in [
            "/OpenConnect/GsProIp",
            "/OpenConnect/GsProPort",
            "/OpenConnect/GsProExe",
            "/OpenConnect/ApiRelayPort",
            "/Monitors/ActiveMonitor",
            "/Monitors/Mlm2Pro/ConnectionMode",
            "/Monitors/Mlm2Pro/WifiSsid",
            "/Monitors/Mlm2Pro/WifiPassword",
            "/Monitors/Mlm2Pro/WifiMode",
            "/Monitors/Mlm2Pro/UsbBridge",
            "/Monitors/Mlm2Pro/BluetoothDeviceName",
            "/Monitors/Mlm2Pro/AlgoMode",
            "/Monitors/SquareGolf/Model",
            "/Putting/WebcamIndex",
            "/Putting/BallColor",
            "/Putting/CamPreviewWidth",
            "/Putting/PuttingPort",
            "/Putting/ExePath",
            "/Putting/AdditionalExeArgs",
            "/LaunchMonitor/CustomExportPath",
        ] {
            assert!(!all.contains(&excluded), "{excluded} must stay without a button");
        }
        for expected in [
            "/ApplicationSettings/Theme",
            "/ApplicationSettings/DarkTheme",
            "/ApplicationSettings/HighContrast",
            "/ApplicationSettings/UiScalePercent",
            "/ApplicationSettings/LogLevel",
            "/ApplicationSettings/RotateLogOnStartup",
            "/ApplicationSettings/BackupLogOnRotate",
            "/OpenConnect/AutoStartGsPro",
            "/OpenConnect/SkipGsProLauncher",
            "/OpenConnect/SplitPackets",
            "/OpenConnect/EnableApiRelay",
            "/LaunchMonitor/AutoStartLaunchMonitor",
            "/LaunchMonitor/AutoDisarm",
            "/LaunchMonitor/ReconnectInterval",
            "/Putting/PuttingEnabled",
            "/Putting/UseNativePutting",
            "/Putting/OnlyLaunchWhenPutting",
            "/Video/AlignmentGateEnabled",
            "/Video/AutoResumeTiltStream",
            "/Video/AutoDownloadShotVideos",
            "/Video/AutoOpenShotReplay",
            "/Video/AutoLoadShotHistory",
            "/Video/GroupShotsBySession",
            "/Video/ReduceLiveVideo",
            "/Video/ReplayAsPopup",
            "/Video/ReplayWaitForBoth",
            "/Video/ReplayView",
            "/Video/PopupView",
            "/Video/PopupLayout",
            "/Video/PopupLingerSecs",
            "/Video/PopupWindow",
        ] {
            assert!(all.contains(&expected), "{expected} needs a restore button");
        }
    }

    /// The page has no "Save Settings" button and no hint of one any more.
    #[test]
    fn no_save_settings_anywhere_on_the_page() {
        let texts = rendered_page(LaunchMonitorKind::Mlm2Pro);
        for (text, _) in &texts {
            assert!(
                !text.contains("Save Settings") && !text.contains("Save to switch"),
                "{text:?}"
            );
        }
    }

    /// A change waits while a pointer button is held — a slider or a typed
    /// number — and commits once, on release, with an Undo record.
    #[test]
    fn the_draft_commits_once_on_release() {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-commit-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());

        app.settings_draft.open_connect.gs_pro_port = 1234;
        app.settings_dirty = true;
        let press = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(10.0, 10.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        // While the button is held, nothing is committed.
        let _ = egui_ctx.run(
            egui::RawInput {
                events: vec![press(true)],
                ..Default::default()
            },
            |egui_ctx| super::commit_draft(&mut app, egui_ctx, false),
        );
        assert!(app.settings_dirty, "held: not yet");
        assert_eq!(ctx.get_settings().open_connect.gs_pro_port, 921);

        // On release it commits once, and the Undo bar remembers it.
        let _ = egui_ctx.run(
            egui::RawInput {
                events: vec![press(false)],
                ..Default::default()
            },
            |egui_ctx| super::commit_draft(&mut app, egui_ctx, false),
        );
        assert!(!app.settings_dirty);
        assert_eq!(ctx.get_settings().open_connect.gs_pro_port, 1234);
        assert!(app.undo.is_some(), "the Undo bar remembers it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Undo puts back exactly what the change altered, even after the driver
    /// wrote something unrelated in between.
    #[test]
    fn undo_restores_exactly_the_change_after_an_unrelated_driver_write() {
        use crate::launch_monitor::mlm2pro::settings::{BallType, LinkProfile};

        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-undo-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());

        // The user changes the ball type.
        app.settings_draft.monitors.mlm2pro.ball_type = BallType::Premium;
        app.settings_dirty = true;
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            super::commit_draft(&mut app, egui_ctx, false)
        });
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.ball_type,
            BallType::Premium
        );
        assert!(app.undo.is_some());

        // The driver stores link data meanwhile — not undoable, and not
        // touched by the Undo.
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.native_wifi.link_cache.insert(
                "SERIAL".to_string(),
                LinkProfile {
                    comm_seed: "x".to_string(),
                    ..LinkProfile::default()
                },
            );
        });

        super::apply_undo(&mut app);
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.ball_type,
            BallType::default(),
            "the ball is back"
        );
        assert_eq!(
            ctx.get_settings().monitors.mlm2pro.native_wifi.link_cache.len(),
            1,
            "the driver's data stays"
        );
        assert!(app.undo.is_none(), "the bar is gone after the Undo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Boxes of a mode that is gone drop their unsaved texts (A.7): in USB
    /// mode the Wi-Fi boxes are not drawn, so no question may ask about them.
    #[test]
    fn boxes_of_gone_modes_drop_their_unsaved_texts() {
        use crate::launch_monitor::mlm2pro::ConnectionMode;
        use crate::ui::ActivePage;
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-gone-boxes-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());
        app.page = ActivePage::Settings;
        let state = ctx.snapshot();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                super::render(&mut app, ui, &state);
            });
        });
        app.text_edits.fill("wifi_ssid", "HomeNet");
        let live = crate::settings::settings_document(&ctx.get_settings());
        assert!(
            app.text_edits.has_unsaved(&live),
            "the Wi-Fi name is unsaved"
        );
        // USB mode has no Wi-Fi join data: the boxes are gone.
        ctx.update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::Usb);
        app.settings_draft.monitors.mlm2pro.connection_mode = ConnectionMode::Usb;
        let state = ctx.snapshot();
        let _ = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                super::render(&mut app, ui, &state);
            });
        });
        assert!(
            !app.text_edits.has_unsaved(&live),
            "a box nobody can see asks nothing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Undoing the alignment gate has the same effect as the checkbox (A.9):
    /// a session waiting for its alignment is released, not just the value.
    #[test]
    fn undo_of_the_alignment_gate_applies_it() {
        use super::apply_undo;
        use crate::launch_monitor::mlm2pro::Mlm2ProContext;
        use crate::ui::form::UndoRecord;
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-gate-undo-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let mut app = crate::ui::AppShell::new(&cc, ctx.clone());

        // A session waits for its alignment over a connected unit.
        ctx.set_native_rhost_connected(true);
        ctx.begin_alignment_hold();
        assert!(ctx.awaiting_alignment());

        app.undo = Some(UndoRecord::new(
            "Require Alignment Before Session".to_string(),
            vec![(
                "/Video/AlignmentGateEnabled".to_string(),
                serde_json::json!(false),
            )],
        ));
        apply_undo(&mut app);
        assert!(!ctx.get_settings().video.alignment_gate_enabled);
        assert!(
            !ctx.awaiting_alignment(),
            "the waiting session was released"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_settings_draft_keeps_the_backend_owned_fields() {
        // The draft merge is the live-save commit: it takes the user-editable
        // fields over and leaves the driver's link data, caches and window
        // places alone, so a commit can never roll them back.
        let mut live = crate::settings::distinctive::settings();
        let cache = live.monitors.mlm2pro.native_wifi.link_cache.clone();
        let mut draft = AppSettings::default();
        draft.open_connect.gs_pro_port = 1234;
        draft.video.auto_download_shot_videos = false;
        merge_settings_draft(&mut live, &draft);
        assert_eq!(live.open_connect.gs_pro_port, 1234);
        assert!(!live.video.auto_download_shot_videos);
        assert_eq!(
            live.monitors.mlm2pro.native_wifi.link_cache, cache,
            "link data survives the commit"
        );
        assert_eq!(
            live.monitors.mlm2pro.known_bluetooth_ids,
            crate::settings::distinctive::settings().monitors.mlm2pro.known_bluetooth_ids
        );
    }
}
