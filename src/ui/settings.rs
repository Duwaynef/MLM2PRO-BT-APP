use crate::launch_monitor::{
    ConnectionSlot, MonitorSettingsSection, MonitorUiContext, SectionPlacement,
};
use crate::logger::LogLevel;
use crate::settings::{AppSettings, AppTheme};
use crate::state::{RelayStatus, UiState};
use crate::ui::form::{
    labeled_i32_drag, labeled_text_edit, labeled_u16_drag, labeled_u64_drag, two_columns,
};
use crate::ui::log_export_window;
use crate::ui::settings_transfer;
use crate::ui::{theme, AppShell};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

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
                app.settings_dirty |=
                    app.monitor_panel
                        .settings_section(i, ui, &cx, &mut app.settings_draft);
            }
            Self::Putting => render_putting(app, ui),
            Self::Video => render_video(app, ui, state),
            Self::Debug => render_debug(app, ui),
        }
    }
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
    // Sticky bottom action bar, rendered before the central scroll area.
    render_footer(app, ui);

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
                            if theme::pill_tab_button(ui, label, active == i, 36.0).clicked() {
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(egui::Id::new("settings_tree_active"), i);
                                    d.insert_temp(egui::Id::new("settings_scroll_target"), i);
                                });
                            }
                            ui.add_space(4.0);
                        }
                    });
                });

            // ── Right scrolling column: sections stacked top-down ───────
            egui::ScrollArea::vertical()
                .id_salt("settings_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let target = ui
                        .ctx()
                        .data(|d| d.get_temp::<usize>(egui::Id::new("settings_scroll_target")));
                    ui.ctx().data_mut(|d| {
                        d.remove::<usize>(egui::Id::new("settings_scroll_target"));
                    });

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
                                settings_section(ui, i, target, title, |ui| {
                                    section.render(app, ui, state);
                                });
                            }
                        });
                });
        });
}

fn render_application(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    two_columns(ui, |left, right| {
        // Left: appearance. Theme controls apply and save immediately
        // (see `AppShell::sync_theme`).
        let live = &state.settings.application_settings;
        left.horizontal(|ui| {
            ui.label("Color Theme:");
            let mut selected = live.theme;
            egui::ComboBox::from_id_salt("app_theme")
                .selected_text(selected.name())
                .width(150.0)
                .show_ui(ui, |ui| {
                    for option in AppTheme::ALL {
                        ui.selectable_value(&mut selected, option, option.name());
                    }
                });
            if selected != live.theme {
                app.ctx
                    .update_settings(|s| s.application_settings.theme = selected);
            }
        });
        let mut dark = live.dark_theme;
        if left.checkbox(&mut dark, "Dark Mode").changed() {
            app.ctx
                .update_settings(|s| s.application_settings.dark_theme = dark);
        }
        let mut high_contrast = live.high_contrast;
        if left
            .checkbox(&mut high_contrast, "High Contrast")
            .on_hover_text(
                "Black or white backgrounds, full-strength text and bold outlines. Works \
                     with every theme in dark and light mode.",
            )
            .changed()
        {
            app.ctx
                .update_settings(|s| s.application_settings.high_contrast = high_contrast);
        }

        // Right: zoom. Log file handling lives in the Debug section.
        render_zoom_row(app, right, state);
        right.small("Theme and zoom changes apply and save immediately.");
    });
    ui.add_space(8.0);
    settings_transfer::buttons(app, ui);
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

    let btn_resp = ui
        .horizontal(|ui| {
            ui.label("App Zoom:");
            ui.add(
                egui::Button::new(egui::RichText::new(format!("{scale}%")).strong())
                    .corner_radius(8.0)
                    .min_size(egui::vec2(64.0, theme::TOOLBAR_HEIGHT)),
            )
            .on_hover_text("Open the UI scale slider")
        })
        .inner;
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
            ui.horizontal(|ui| {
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
                    app.ctx
                        .update_settings(|s| s.application_settings.ui_scale_percent = next);
                    app.settings_draft.application_settings.ui_scale_percent = next;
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

fn render_debug(app: &mut AppShell, ui: &mut egui::Ui) {
    two_columns(ui, |left, right| {
        // Left: log level and file handling (saved with the footer Save button).
        left.horizontal(|ui| {
            ui.label("Log Level:");
            let level = &mut app.settings_draft.application_settings.log_level;
            egui::ComboBox::from_id_salt("log_level")
                .selected_text(format!("{level:?}"))
                .width(150.0)
                .show_ui(ui, |ui| {
                    for option in [
                        LogLevel::Error,
                        LogLevel::Warning,
                        LogLevel::Info,
                        LogLevel::Debug,
                        LogLevel::Trace,
                    ] {
                        if ui
                            .selectable_value(level, option, format!("{option:?}"))
                            .changed()
                        {
                            app.settings_dirty = true;
                        }
                    }
                });
        });
        if left
            .checkbox(
                &mut app
                    .settings_draft
                    .application_settings
                    .rotate_log_on_startup,
                "Clear Log File on Startup",
            )
            .on_hover_text(
                "Starts a clean log file each time you open the app. If Backup is enabled \
                     below, the previous log is archived first.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        left.add_enabled_ui(
            app.settings_draft
                .application_settings
                .rotate_log_on_startup,
            |ui| {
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
            },
        );

        // Right: Debug Console window (same window the top bar used to open).
        let debug_label = if app.show_debug_console {
            "Close Debug Console"
        } else {
            "Open Debug Console"
        };
        let debug_resp = right
            .add(
                egui::Button::new(egui::RichText::new(debug_label).strong())
                    .corner_radius(14.0)
                    .min_size(egui::vec2(0.0, theme::TOOLBAR_HEIGHT)),
            )
            .on_hover_text(
                "Click to toggle the Debug Console window;\n\
                     hold 1s or right-click for Advanced Debug",
            );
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
        right.small("Opens the live app log in its own window.");
        right.add_space(6.0);
        log_export_window::button(app, right);
        right.add_space(6.0);
        if right
            .add(
                egui::Button::new(egui::RichText::new("Open OpenConnect Tester").strong())
                    .corner_radius(14.0)
                    .min_size(egui::vec2(0.0, theme::TOOLBAR_HEIGHT)),
            )
            .clicked()
        {
            app.open_tester(right.ctx());
        }
        right.small(
            "Stand-in for the simulator in its own window: pick a club and see every shot \
             the app sends.",
        );
    });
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
            .on_hover_text("Load default GSPro settings (click Save Settings to apply)")
            .clicked()
        {
            app.settings_draft.apply_gspro_preset();
            app.settings_dirty = true;
        }
        if ui
            .add(egui::Button::new("Infinite Tees"))
            .on_hover_text("Load default Infinite Tees settings (click Save Settings to apply)")
            .clicked()
        {
            app.settings_draft.apply_infinite_tees_preset();
            app.settings_dirty = true;
        }
        if ui
            .add(egui::Button::new("Muni Golf"))
            .on_hover_text("Load default Muni Golf settings (click Save Settings to apply)")
            .clicked()
        {
            app.settings_draft.apply_muni_golf_preset();
            app.settings_dirty = true;
        }
    });
    ui.add_space(6.0);

    two_columns(ui, |left, right| {
        let oc = &mut app.settings_draft.open_connect;
        // Left: launch behaviour + relay toggle/status.
        if left
            .checkbox(&mut oc.auto_start_gs_pro, "Launch Simulator Automatically")
            .changed()
        {
            app.settings_dirty = true;
        }
        if left
            .checkbox(&mut oc.skip_gs_pro_launcher, "Skip Simulator Launcher")
            .changed()
        {
            app.settings_dirty = true;
        }
        let supported = oc.supports_split_packets();
        let mut split = oc.split_packets && supported;
        if left
            .add_enabled(
                supported,
                egui::Checkbox::new(&mut split, "OpenConnect Split Packets (GSPro)"),
            )
            .on_hover_text(SPLIT_PACKETS_HINT)
            .on_disabled_hover_text(SPLIT_PACKETS_HINT)
            .changed()
        {
            oc.split_packets = split;
            app.settings_dirty = true;
        }
        if !supported {
            left.weak(if oc.pretend_sgo {
                "Split packets are not available while pretending to be SquareGolf."
            } else {
                "Split packets need GSPro (port 921). Other simulators get one packet per shot, \
                 once the club data is there."
            });
        }
        let mut relay = state.settings.open_connect.enable_api_relay;
        if left
            .checkbox(&mut relay, "Enable Connector Relay")
            .on_hover_text(
                "Forward simulator data to another connector app on the relay port. \
                     Takes effect immediately.",
            )
            .changed()
        {
            // Include the port shown next to it, saved or not, so the relay
            // starts on the port the user sees.
            let port = oc.api_relay_port;
            app.ctx.update_settings(|s| {
                s.open_connect.enable_api_relay = relay;
                s.open_connect.api_relay_port = port;
            });
        }
        let palette = theme::Palette::of(left.ctx());
        match &state.relay_status {
            RelayStatus::Stopped => {}
            RelayStatus::Starting(port) => {
                left.weak(format!("Relay starting on port {port}..."));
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

        // Right: network endpoints.
        labeled_text_edit(
            right,
            "Simulator IP Address",
            &mut oc.gs_pro_ip,
            &mut app.settings_dirty,
        );
        labeled_u16_drag(
            right,
            "Simulator Port",
            &mut oc.gs_pro_port,
            1..=65535,
            &mut app.settings_dirty,
        );
        labeled_u16_drag(
            right,
            "Connector Relay Port",
            &mut oc.api_relay_port,
            1..=65535,
            &mut app.settings_dirty,
        );
    });

    // Full width: program path + Browse.
    ui.add_space(6.0);
    let oc = &mut app.settings_draft.open_connect;
    ui.label("Simulator Program Path:");
    let mut browse = false;
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            browse = ui
                .add_enabled(app.exe_picker.is_none(), egui::Button::new("Browse..."))
                .on_hover_text("Choose the simulator program on this computer")
                .clicked();
            if ui
                .add(theme::text_input(&mut oc.gs_pro_exe).desired_width(f32::INFINITY))
                .changed()
            {
                app.settings_dirty = true;
            }
        });
    });
    if browse {
        app.exe_picker = open_exe_picker(&oc.gs_pro_exe, ui.ctx());
        if app.exe_picker.is_none() {
            app.ctx.show_snackbar("Could not open the file dialog.", 3);
        }
    }
}

fn render_launch_monitor(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let cx = MonitorUiContext {
        ctx: &app.ctx,
        state,
    };
    let draft = &mut app.settings_draft;
    ui.horizontal(|ui| {
        ui.label("Launch Monitor:");
        let before = draft.monitors.active_monitor;
        let mut selected = before;
        let name = app
            .monitors
            .descriptor(selected)
            .map_or("", |d| d.display_name);
        egui::ComboBox::from_id_salt("active_launch_monitor")
            .selected_text(name)
            .show_ui(ui, |ui| {
                for monitor in app.monitors.descriptors() {
                    ui.selectable_value(&mut selected, monitor.kind, monitor.display_name);
                }
            });
        if selected != before {
            draft.monitors.active_monitor = selected;
            app.settings_dirty = true;
        }
        if selected != app.monitor_panel.kind() {
            ui.weak(if selected == state.settings.monitors.active_monitor {
                "Switching..."
            } else {
                "Save to switch."
            });
        }
    });
    app.settings_dirty |= app.monitor_panel.connection_mode(ui, &cx, draft);
    ui.add_space(6.0);

    two_columns(ui, |left, right| {
        // Left: connection behaviour.
        if left
            .checkbox(
                &mut app.settings_draft.launch_monitor.auto_start_launch_monitor,
                "Auto-Connect Launch Monitor",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        app.settings_dirty |= app.monitor_panel.connection_options(
            ConnectionSlot::AfterAutoConnect,
            left,
            &mut app.settings_draft,
        );
        if left
            .checkbox(
                &mut app.settings_draft.launch_monitor.auto_disarm,
                "Auto-Disarm Between Shots (Not for Driving Range)",
            )
            .changed()
        {
            app.settings_dirty = true;
        }

        // Right: device identity + timing.
        app.settings_dirty |= app.monitor_panel.connection_options(
            ConnectionSlot::BeforeReconnectWait,
            right,
            &mut app.settings_draft,
        );
        labeled_u64_drag(
            right,
            "Reconnect Wait Time",
            &mut app.settings_draft.launch_monitor.reconnect_interval,
            1..=3600,
            " s",
            &mut app.settings_dirty,
        );
    });

    app.settings_dirty |= app
        .monitor_panel
        .connection_extras(ui, &cx, &mut app.settings_draft);

    ui.add_space(6.0);
    labeled_text_edit(
        ui,
        "Shot Export Folder",
        &mut app.settings_draft.launch_monitor.custom_export_path,
        &mut app.settings_dirty,
    );
}

fn render_putting(app: &mut AppShell, ui: &mut egui::Ui) {
    two_columns(ui, |left, right| {
        let p = &mut app.settings_draft.putting;
        if left
            .checkbox(&mut p.putting_enabled, "Enable Putting")
            .changed()
        {
            app.settings_dirty = true;
        }
        let mut open_window = false;
        // Checkbox + button share one row so the button always sits right
        // next to the toggle (short label keeps it on one line at 960 px).
        right.horizontal(|ui| {
            if ui
                .checkbox(&mut p.use_native_putting, "Use Built-in Putting")
                .on_hover_text(
                    "Use the app's built-in webcam putting tracker instead of an external \
                         putting app.",
                )
                .changed()
            {
                app.settings_dirty = true;
            }
            open_window = ui
                .button("Open Putting")
                .on_hover_text(
                    "Open or focus the built-in putting tracker window (same as the \
                         Putting Cam button in the top bar)",
                )
                .clicked();
        });
        if open_window {
            app.open_putting_window(right.ctx());
        }
    });

    // The external ball_tracking / webcam script settings only apply when
    // the built-in tracker is off.
    if app.settings_draft.putting.use_native_putting {
        let follow = &mut app.settings_draft.putting.only_launch_when_putting;
        if ui
            .checkbox(follow, "Open and Close Putting Window With the Putter")
            .on_hover_text(
                "Opens the putting window and starts the camera when your simulator selects \
                 the putter, and closes it for every other club (Auto Close on the Home page).",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        return;
    }

    ui.add_space(6.0);
    ui.separator();
    ui.label(egui::RichText::new("External Putting App").strong());
    ui.add_space(2.0);
    two_columns(ui, |left, right| {
        let p = &mut app.settings_draft.putting;
        if left
            .checkbox(
                &mut p.only_launch_when_putting,
                "Only Run When Putter Is Selected",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        if left
            .checkbox(
                &mut p.hide_console_window,
                "Hide External App Console Window",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        if left
            .checkbox(
                &mut p.auto_hide_putting_when_auto_launch_disabled,
                "Auto-Hide Camera Window",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        if left
            .checkbox(&mut p.keep_putting_cam_on_top, "Keep Camera Window on Top")
            .changed()
        {
            app.settings_dirty = true;
        }
        if left
            .checkbox(&mut p.hide_exe_logs, "Hide External App Logs")
            .changed()
        {
            app.settings_dirty = true;
        }

        let mut port_str = p.putting_port.to_string();
        right.horizontal(|ui| {
            ui.label("Putting Port:");
            ui.add_enabled(false, theme::text_input(&mut port_str).desired_width(80.0));
        });
        labeled_i32_drag(
            right,
            "Camera Number",
            &mut p.webcam_index,
            0..=64,
            "",
            &mut app.settings_dirty,
        );
        labeled_i32_drag(
            right,
            "Camera Preview Width",
            &mut p.cam_preview_width,
            64..=3840,
            " px",
            &mut app.settings_dirty,
        );
        labeled_text_edit(
            right,
            "Ball Color",
            &mut p.ball_color,
            &mut app.settings_dirty,
        );
    });

    ui.add_space(6.0);
    let p = &mut app.settings_draft.putting;
    labeled_text_edit(
        ui,
        "External Putting App Path",
        &mut p.exe_path,
        &mut app.settings_dirty,
    );
    labeled_text_edit(
        ui,
        "Extra Startup Options (External App)",
        &mut p.additional_exe_args,
        &mut app.settings_dirty,
    );
}

fn render_video(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let cx = MonitorUiContext {
        ctx: &app.ctx,
        state,
    };
    if app
        .monitor_panel
        .video_settings(ui, &cx, &mut app.settings_draft)
    {
        app.settings_dirty = true;
    }

    two_columns(ui, |left, right| {
        // Left: downloads, retention and sensor keep-alive.
        if left
            .checkbox(
                &mut app.settings_draft.video.auto_download_shot_videos,
                "Automatically Download Shot Videos",
            )
            .on_hover_text(
                "Automatically save each shot's video clip from the launch monitor so you can \
                     watch it in Shot Replay.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        app.settings_dirty |= app
            .monitor_panel
            .video_options(left, &mut app.settings_draft);
        let v = &mut app.settings_draft.video;
        if left
            .checkbox(
                &mut v.auto_open_shot_replay,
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
        if left
            .checkbox(
                &mut v.auto_load_shot_history,
                "Load Previous Shots on Startup",
            )
            .on_hover_text(
                "List the shots of earlier sessions when the app starts. Without this the \
                     list starts empty; earlier sessions can still be loaded from it.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }
        if left
            .checkbox(
                &mut v.group_shots_by_session,
                "Save Each Session in Its Own Folder",
            )
            .on_hover_text(
                "One folder per session with all its shots, videos and a CSV file. Uncheck \
                     to save every shot in a folder of its own. Shots saved so far stay \
                     where they are.",
            )
            .changed()
        {
            app.settings_dirty = true;
        }

        // Right: video stream quality.
        right.horizontal(|ui| {
            ui.label("Video Frame Rate:");
            let mut fps = v.video_fps as i32;
            if ui
                .add(egui::DragValue::new(&mut fps).range(5..=30).suffix(" fps"))
                .on_hover_text("Lower this if the alignment video feels sluggish on your computer.")
                .changed()
            {
                v.video_fps = fps.max(1) as u32;
                app.settings_dirty = true;
            }
        });
        right.horizontal_wrapped(|ui| {
            ui.label("Video Resolution:");
            let mut w = v.video_width as i32;
            let mut h = v.video_height as i32;
            let mut changed = false;
            if ui
                .add(egui::DragValue::new(&mut w).range(64..=1920).suffix(" px"))
                .changed()
            {
                changed = true;
            }
            ui.label("x");
            if ui
                .add(egui::DragValue::new(&mut h).range(64..=1080).suffix(" px"))
                .changed()
            {
                changed = true;
            }
            if changed {
                v.video_width = w.max(16) as u32;
                v.video_height = h.max(16) as u32;
                app.settings_dirty = true;
            }
        });
    });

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

/// Mirror the settings that are saved the moment they are toggled, here or in
/// another window, into the draft. They are never part of the unsaved edits.
pub(super) fn sync_live_settings(draft: &mut AppSettings, live: &AppSettings) {
    draft.video.alignment_gate_enabled = live.video.alignment_gate_enabled;
    draft.open_connect.enable_api_relay = live.open_connect.enable_api_relay;
    let (app, live_app) = (&mut draft.application_settings, &live.application_settings);
    app.dark_theme = live_app.dark_theme;
    app.theme = live_app.theme;
    app.high_contrast = live_app.high_contrast;
    app.check_preview_updates = live_app.check_preview_updates;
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
            app.settings_dirty = true;
        }
        Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {}
    }
    app.exe_picker = None;
}

/// Merge only the user-editable fields owned by the Settings page, preserving
/// backend-owned link data, caches, and secondary-window preferences.
fn merge_settings_draft(target: &mut AppSettings, draft: &AppSettings) {
    // OpenConnect (preserve pretend_sgo; enable_api_relay persists
    // immediately when toggled)
    target.open_connect.auto_start_gs_pro = draft.open_connect.auto_start_gs_pro;
    target.open_connect.skip_gs_pro_launcher = draft.open_connect.skip_gs_pro_launcher;
    target.open_connect.gs_pro_ip = draft.open_connect.gs_pro_ip.clone();
    target.open_connect.gs_pro_port = draft.open_connect.gs_pro_port;
    target.open_connect.gs_pro_exe = draft.open_connect.gs_pro_exe.clone();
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

    // Video (preserve alignment_overlay_enabled; alignment_gate_enabled persists
    // immediately when toggled)
    target.video.auto_download_shot_videos = draft.video.auto_download_shot_videos;
    target.video.auto_open_shot_replay = draft.video.auto_open_shot_replay;
    target.video.auto_load_shot_history = draft.video.auto_load_shot_history;
    target.video.group_shots_by_session = draft.video.group_shots_by_session;
    target.video.auto_resume_tilt_stream = draft.video.auto_resume_tilt_stream;
    target.video.video_fps = draft.video.video_fps;
    target.video.video_width = draft.video.video_width;
    target.video.video_height = draft.video.video_height;

    // Application (preserve debug_console; dark_theme, theme,
    // high_contrast and ui_scale_percent persist immediately when changed)
    target.application_settings.log_level = draft.application_settings.log_level;
    target.application_settings.rotate_log_on_startup =
        draft.application_settings.rotate_log_on_startup;
    target.application_settings.backup_log_on_rotate =
        draft.application_settings.backup_log_on_rotate;
}

/// Sticky bottom action bar with Save / 2-click Restore Defaults.
fn render_footer(app: &mut AppShell, ui: &mut egui::Ui) {
    egui::TopBottomPanel::bottom("settings_bottom_bar")
        .frame(
            egui::Frame::default()
                .fill(theme::panel_fill(ui.ctx()))
                .inner_margin(egui::Margin::symmetric(16, 10)),
        )
        .show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                let save_label = if app.settings_dirty {
                    "Save Settings *"
                } else {
                    "Save Settings"
                };
                if ui
                    .add_sized(egui::vec2(240.0, 36.0), egui::Button::new(save_label))
                    .clicked()
                {
                    let draft = app.settings_draft.clone();
                    app.ctx.update_settings(|s| {
                        merge_settings_draft(s, &draft);
                    });
                    app.settings_dirty = false;
                    app.confirm_restore_defaults = false;
                    app.ctx.show_snackbar("Settings saved.", 2);
                }

                ui.add_space(16.0);

                if app.confirm_restore_defaults {
                    if ui
                        .add_sized(
                            egui::vec2(240.0, 36.0),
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
                        theme::sync_zoom_factor(ui.ctx(), next_scale);
                        app.settings_dirty = false;
                        app.confirm_restore_defaults = false;
                        app.ctx.show_snackbar(
                            "Default settings restored. If you use Wi-Fi, enter your Wi-Fi details again.",
                            3,
                        );
                    }
                    if ui
                        .add_sized(egui::vec2(96.0, 36.0), egui::Button::new("Cancel"))
                        .clicked()
                    {
                        app.confirm_restore_defaults = false;
                    }
                } else if ui
                    .add_sized(
                        egui::vec2(240.0, 36.0),
                        egui::Button::new("Restore Default Settings"),
                    )
                    .on_hover_text(
                        "Reset all settings to defaults while keeping your saved Wi-Fi and account details",
                    )
                    .clicked()
                {
                    app.confirm_restore_defaults = true;
                }
            });
        });
}

/// A full-width stacked settings section card. When `scroll_target` matches
/// `index` (set by a left-tree click) the card is scrolled into view.
fn settings_section(
    ui: &mut egui::Ui,
    index: usize,
    scroll_target: Option<usize>,
    title: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let title_resp = theme::card(ui)
        .inner_margin(egui::Margin::symmetric(20, 18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            let title_resp = theme::section_title(ui, title);
            ui.add_space(8.0);
            add_contents(ui);
            title_resp
        })
        .inner;
    if scroll_target == Some(index) {
        title_resp.scroll_to_me(Some(egui::Align::Min));
    }
}

#[cfg(test)]
mod tests {
    use super::merge_settings_draft;
    use crate::launch_monitor::mlm2pro::settings::{LinkProfile, UsbBridge};
    use crate::launch_monitor::mlm2pro::ConnectionMode;
    use crate::launch_monitor::mlm2pro::WifiMode;
    use crate::launch_monitor::mlm2xpro::settings::{BallType, SessionType};
    use crate::launch_monitor::sgo::settings::{ModelSelection, SpinSource};
    use crate::launch_monitor::LaunchMonitorKind;
    use crate::logger::LogLevel;
    use crate::putting_tracker::NativePuttingConfig;
    use crate::settings::{AppSettings, AppTheme};
    use eframe::egui;
    use std::collections::BTreeSet;

    /// Builds an `AppSettings` where **every** field differs from its default.
    ///
    /// Uses only reserved/documentation-range placeholders (TEST-NET IPs,
    /// `.invalid` domains) — never real LAN IPs, MACs, or link data.
    fn distinctive_settings() -> AppSettings {
        let mut s = AppSettings::default();

        s.application_settings.dark_theme = false;
        s.application_settings.theme = AppTheme::Nordic;
        s.application_settings.high_contrast = true;
        s.application_settings.debug_console = true;
        s.application_settings.log_level = LogLevel::Trace;
        s.application_settings.rotate_log_on_startup = false;
        s.application_settings.backup_log_on_rotate = true;
        s.application_settings.ui_scale_percent = 137;
        s.application_settings.check_preview_updates = true;

        s.open_connect.auto_start_gs_pro = true;
        s.open_connect.skip_gs_pro_launcher = true;
        s.open_connect.gs_pro_ip = "192.0.2.55".to_string(); // TEST-NET-1
        s.open_connect.gs_pro_port = 1921;
        s.open_connect.gs_pro_exe = "distinctive-gspro.exe".to_string();
        s.open_connect.enable_api_relay = true;
        s.open_connect.api_relay_port = 1951;
        s.open_connect.pretend_sgo = true;
        s.open_connect.split_packets = false;

        s.monitors.mlm2pro.web_api.web_api_url = "https://webapi.distinctive.invalid/".to_string();
        s.monitors.mlm2pro.web_api.web_api_code = "distinctive-code".to_string();
        s.monitors.mlm2pro.web_api.web_api_user_id = 4242;
        s.monitors.mlm2pro.web_api.web_api_expire_date = 9_999_999;
        s.monitors.mlm2pro.web_api.web_api_device_id = 7777;

        s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        s.launch_monitor.auto_start_launch_monitor = false;
        s.monitors.mlm2pro.bluetooth_device_name = "DistinctiveName".to_string();
        s.launch_monitor.reconnect_interval = 99;
        s.monitors.mlm2pro.auto_wake = false;
        s.launch_monitor.auto_disarm = true;
        s.launch_monitor.custom_export_path = "DistinctiveExport".to_string();
        s.monitors.mlm2pro.known_bluetooth_ids = vec!["distinctive-id-1".to_string()];

        s.monitors.mlm2pro.native_wifi.wifi_mode = WifiMode::DirectAp;
        s.monitors.mlm2pro.native_wifi.wifi_ssid = "DistinctiveSSID".to_string();
        s.monitors.mlm2pro.native_wifi.wifi_phrase = "DistinctivePass".to_string();
        s.monitors.mlm2pro.native_wifi.algo_mode = 42;
        s.monitors.mlm2pro.native_wifi.auto_provision_wifi = true;
        s.monitors.mlm2pro.usb.usb_bridge = UsbBridge::BuiltIn;
        let mut cache = std::collections::BTreeMap::new();
        cache.insert(
            "distinctive-serial".to_string(),
            LinkProfile {
                comm_seed: "distinctive-comm-key".to_string(),
                exchange_blob: "distinctive-dh".to_string(),
                session_seed_a: "distinctive-session-key".to_string(),
                session_seed_b: "distinctive-session-value".to_string(),
                coap_sent: true,
                last_known_ip: "192.0.2.99".to_string(),
            },
        );
        s.monitors.mlm2pro.native_wifi.link_cache = cache;

        s.monitors.active_monitor = LaunchMonitorKind::Sgo;
        s.monitors.sgo.model = ModelSelection::Omni;
        s.monitors.sgo.spin_source = SpinSource::Calculated;
        s.monitors.sgo.send_club_selection = false;
        s.monitors.sgo.discard_shots_without_spin = true;
        s.monitors.sgo.show_ball_position = false;
        s.monitors.sgo.ball_window.position = Some([10.0, 20.0]);
        s.monitors.sgo.alignment_window.scale = 2.0;
        s.monitors.sgo.target_angle = 1.5;

        s.monitors.mlm2xpro.device_name_filter = "DistinctiveXpro".to_string();
        s.monitors.mlm2xpro.ball_type = BallType::Range;
        s.monitors.mlm2xpro.session_type = SessionType::DrivingRange;
        s.monitors.mlm2xpro.barometer = 990.0;
        s.monitors.mlm2xpro.temperature = 5.0;
        s.monitors.mlm2xpro.send_club_selection = false;
        s.monitors.mlm2xpro.sleep_seconds = 600;
        s.monitors.mlm2xpro.turn_off_seconds = 900;

        s.putting.putting_enabled = true;
        s.putting.auto_start_putting = false;
        s.putting.hide_console_window = false;
        s.putting.putting_port = 9888;
        s.putting.launch_ball_tracker = false;
        s.putting.only_launch_when_putting = false;
        s.putting.auto_hide_putting_when_auto_launch_disabled = false;
        s.putting.keep_putting_cam_on_top = false;
        s.putting.webcam_index = 3;
        s.putting.ball_color = "orange".to_string();
        s.putting.cam_preview_width = 640;
        s.putting.exe_path = "distinctive-exe".to_string();
        s.putting.additional_exe_args = "--distinctive".to_string();
        s.putting.hide_exe_logs = false;
        s.putting.use_native_putting = false;
        let np = NativePuttingConfig {
            camera_index: 99,
            color_preset: "magenta".to_string(),
            ..Default::default()
        };
        s.putting.native_putting = np;

        s.video.alignment_gate_enabled = false;
        s.video.auto_download_shot_videos = false;
        s.video.video_fps = 30;
        s.video.video_width = 1280;
        s.video.video_height = 720;
        s.video.auto_open_shot_replay = false;
        s.video.auto_load_shot_history = false;
        s.video.group_shots_by_session = false;
        s.video.auto_resume_tilt_stream = false;
        s.video.alignment_overlay_enabled = false;

        s
    }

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
        "OpenConnect.EnableApiRelay", // applied live by its checkbox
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
        let draft = distinctive_settings();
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
            "distinctive_settings() must customize every schema field; \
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
        let draft = distinctive_settings();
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
            "Square Golf (Home / Omni)",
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
            "Automatic (main screen)",
            "Bottom Right",
            "Spin:",
            "Send Selected Club to Launch Monitor",
            "Ignore Full Shots Without Spin",
            "Show Ball Position While Placing the Ball",
            "Auto-Connect Launch Monitor",
        ] {
            assert!(shown(label), "{label}: {texts:?}");
        }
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
        let groups: [&[&str]; 4] = [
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
            &["Device Name:", "Reconnect Wait Time:"],
            &[
                "Require Alignment Before Session",
                "Automatically Download Shot Videos",
                "Keep Alignment Level Sensor Active",
                "Open Shot Replay After Each Shot",
                "Load Previous Shots on Startup",
                "Save Each Session in Its Own Folder",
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

    #[test]
    fn draft_always_follows_the_live_toggles() {
        let mut draft = AppSettings::default();
        draft.open_connect.gs_pro_port = 1234;
        let live = distinctive_settings();
        super::sync_live_settings(&mut draft, &live);
        assert!(!draft.video.alignment_gate_enabled);
        assert!(draft.open_connect.enable_api_relay);
        let app = &draft.application_settings;
        assert!(app.high_contrast && !app.dark_theme);
        assert!(app.check_preview_updates);
        assert_eq!(app.theme, AppTheme::Nordic);
        assert_eq!(
            draft.open_connect.gs_pro_port, 1234,
            "unsaved edits are kept"
        );
    }
}
