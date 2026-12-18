use crate::launch_monitor::{ArmIntent, MonitorAction, MonitorCommand, MonitorUiContext};
use crate::measurement::{format_shots_csv, ShotRecord};
use crate::state::{BackendCommand, SimulatorPhase, Tournament, UiState};
use crate::ui::{sessions, shot_metrics, theme};
use crate::ui::{status_banner, status_banner_with, AppShell};
use chrono::Local;
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Why a test-shot button is greyed out, and where to turn it off.
const TOURNAMENT_OFF_HINT: &str =
    "Test shots are off in Tournament Mode. Turn it off in Settings, Simulator section.";

/// Why a test-shot button is greyed out under Pureplay's written permission.
const PUREPLAY_OFF_HINT: &str = "Not sent to Pureplay.";

/// A banner narrower than this is the minimum-width card: the round's badge
/// shortens so the one-line status keeps as much of itself as it can. The
/// status font never steps down and the banner never wraps: a status that
/// does not fit truncates with an ellipsis, its hover carries the whole
/// text, and the card's height stays put whatever the status says.
pub(crate) const NARROW_BANNER_WIDTH: f32 = 320.0;
/// The status banner's text size: the same on every card's banner.
pub(crate) const STATUS_FONT: f32 = 16.0;
/// The relay's half of the badge's hover when the relay is on.
const RELAY_HOVER: &str =
    "Tournament Mode is on and the relay is on: shots from the relay cannot be checked.";

pub fn render(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let total_width = ui.available_width();
    let spacing = 8.0;
    // Exact one-third of the available width (no min floor) so the three
    // cards always fit inside the window, even when maximized or narrow.
    let card_width = (total_width - spacing * 2.0) / 3.0;
    let ctx = ui.ctx().clone();

    // Single shared open/closed state for all three panels, driven by one
    // global toggle (no per-card minimize buttons).
    let cards_open = ctx
        .data(|d| d.get_temp::<bool>(egui::Id::new("home_cards_open")))
        .unwrap_or(true);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = spacing;

        // ── Simulator Software card ─────────────────────────────────────
        collapsible_card(
            ui,
            card_width,
            cards_open,
            |ui| {
                card_header_row(ui, "Simulator", |ui| {
                    theme::pill(ui, &state.gspro_handed, egui::Color32::DARK_GREEN);
                    ui.strong("HAND:");
                    ui.add_space(8.0);
                    theme::pill(ui, &state.gspro_club, egui::Color32::DARK_GREEN);
                    ui.strong("CLUB:");
                });
                ui.add_space(6.0);
                // ONE badge in the status banner's row, directly under the
                // heading: the Tournament Mode state, turned into the warning
                // colour with a "!" while the relay's shots cannot be
                // checked (its hover then says both things). One badge leaves
                // the status as much room as it can; the round's text
                // shortens to "Round" on a narrow banner and a status that
                // still does not fit truncates — one line, hover carries the
                // rest, the card never grows.
                let palette = theme::Palette::of(ui.ctx());
                let narrow = ui.available_width() < NARROW_BANNER_WIDTH;
                let relay = state.relay_unverified;
                // The same status font as the other cards' banners at every
                // width; a long status truncates (its hover carries the rest)
                // instead of shrinking below them.
                let size = STATUS_FONT;
                status_banner_with(ui, &state.gspro_status, size, |ui, banner_bg| {
                    let (base_text, base_hover, fill) = match state.tournament {
                        Tournament::Locked => (
                            if narrow { "Round" } else { "Tournament round" },
                            "A recorded Pureplay round is running: only \
                             measured shots can go out, and test shots and \
                             relay shots are refused.",
                            palette.readable(theme::OK),
                        ),
                        Tournament::On => (
                            "Tournament",
                            "Tournament Mode is on: test shots are off, and \
                             values the app makes up are not sent. Launch \
                             monitor estimates are still sent outside \
                             recorded Pureplay rounds.",
                            palette.accent,
                        ),
                        // A relay warning without a tournament is not a state
                        // the app can reach; nothing shows.
                        Tournament::Off => ("", "", theme::WARN),
                    };
                    if !base_text.is_empty() {
                        let (text, hover, fill) = if relay {
                            (
                                format!("{base_text}!"),
                                format!("{base_hover} {RELAY_HOVER}"),
                                palette.readable(theme::WARN),
                            )
                        } else {
                            (base_text.to_string(), base_hover.to_string(), fill)
                        };
                        theme::small_badge(ui, &text, fill, &hover, banner_bg);
                    }
                    ui.add_space(4.0);
                });
            },
            |ui| {
                ui.add_space(8.0);

                // One button row that follows the search: the same two
                // slots in every phase, so nothing jumps between states.
                // Cancel and Disconnect stop the search.
                ui.columns(2, |cols| {
                    match state.simulator_link.phase {
                        SimulatorPhase::Idle => {
                            if full_btn(&mut cols[0], "Connect").clicked() {
                                app.ctx.send(BackendCommand::ConnectGsPro);
                            }
                        }
                        SimulatorPhase::Looking | SimulatorPhase::Connecting => {
                            if full_btn(&mut cols[0], "Cancel")
                                .on_hover_text("Stop looking for a simulator")
                                .clicked()
                            {
                                app.ctx.send(BackendCommand::CancelSimulatorChoice);
                            }
                        }
                        SimulatorPhase::Choosing => {
                            if full_btn(&mut cols[0], "Choose...")
                                .on_hover_text("Open the list of simulators")
                                .clicked()
                            {
                                app.open_simulator_chooser(&ctx);
                            }
                            if full_btn(&mut cols[1], "Cancel")
                                .on_hover_text("Stop looking for a simulator")
                                .clicked()
                            {
                                app.ctx.send(BackendCommand::CancelSimulatorChoice);
                            }
                        }
                        SimulatorPhase::Connected => {
                            // The connected simulator's label, in the first
                            // slot; Disconnect in the second.
                            let label = state
                                .simulator
                                .as_ref()
                                .map(|t| t.label.as_str())
                                .filter(|label| !label.is_empty())
                                .unwrap_or("Simulator");
                            let width = cols[0].available_width();
                            cols[0].allocate_ui_with_layout(
                                egui::vec2(width, 36.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(label).strong())
                                            .truncate(),
                                    );
                                },
                            );
                            if full_btn(&mut cols[1], "Disconnect").clicked() {
                                app.ctx.send(BackendCommand::DisconnectGsPro);
                            }
                        }
                    }
                });
                ui.add_space(6.0);

                ui.columns(2, |cols| {
                    // Test shots: greyed out while Tournament Mode is on or
                    // while a Pureplay simulator is the one connected —
                    // Pureplay's written permission keeps them out of the
                    // app whatever the mode says. The backend refuses them
                    // too; this is the visible half.
                    let tournament_on = state.tournament.active();
                    let pureplay = state.pureplay_simulator_active();
                    let test_resp = if tournament_on {
                        disabled_btn(&mut cols[0], "Tournament")
                            .on_disabled_hover_text(TOURNAMENT_OFF_HINT)
                    } else if pureplay {
                        // Pureplay's written permission: the short label
                        // names the reason, like the tournament one.
                        disabled_btn(&mut cols[0], "Pureplay")
                            .on_disabled_hover_text(PUREPLAY_OFF_HINT)
                    } else {
                        full_btn(&mut cols[0], "Send Test Shot").on_hover_text(
                            "Click for random test shot; hold 2s or right-click for Advanced Test Shot",
                        )
                    };
                    if !tournament_on && !pureplay {
                        let primary_down = cols[0].input(|i| i.pointer.primary_down());
                        if (primary_down || !test_resp.is_pointer_button_down_on())
                            && app
                                .test_shot_hold
                                .update(&test_resp, Duration::from_secs(2))
                        {
                            app.test_shot_hold_suppress_click = true;
                            app.show_advanced_test_shot = true;
                        }
                        if test_resp.clicked() {
                            if !std::mem::take(&mut app.test_shot_hold_suppress_click) {
                                app.ctx.send(BackendCommand::SendTestShot);
                            }
                        } else if !test_resp.is_pointer_button_down_on() {
                            app.test_shot_hold_suppress_click = false;
                        }
                        if test_resp.secondary_clicked() {
                            app.show_advanced_test_shot = true;
                        }
                    } else {
                        // A disabled button takes no press: forget any hold.
                        app.test_shot_hold_suppress_click = false;
                    }

                    if full_btn(&mut cols[1], "Start Simulator").clicked() {
                        app.ctx.send(BackendCommand::StartGsPro);
                    }
                });
            },
        );

        // ── Launch monitor card ────────────────────────────────────────────
        let mut clicked = None;
        collapsible_card(
            ui,
            card_width,
            cards_open,
            |ui| {
                card_header_row(ui, app.monitor.short_name, |ui| {
                    let rssi_text = if state.lm_rssi.is_empty() {
                        "Signal --".to_string()
                    } else {
                        format!("Signal {} dBm", state.lm_rssi)
                    };
                    let rssi_bg = if state.lm_rssi.is_empty() {
                        theme::MUTED
                    } else {
                        theme::rssi_color(&state.lm_rssi)
                    };
                    theme::pill(ui, &rssi_text, rssi_bg);

                    let batt_text = if state.lm_battery.is_empty() {
                        "Batt --".to_string()
                    } else {
                        format!("Batt {}", state.lm_battery)
                    };
                    let batt_bg = if state.lm_battery.is_empty() {
                        theme::MUTED
                    } else {
                        theme::battery_color(&state.lm_battery)
                    };
                    theme::battery_pill(ui, &batt_text, batt_bg, state.lm_charging);
                    let cx = MonitorUiContext {
                        ctx: &app.ctx,
                        state,
                    };
                    app.monitor_panel.home_pills(ui, &cx);
                });
                ui.add_space(6.0);
                status_banner(ui, &state.lm_status);
            },
            |ui| {
                ui.add_space(8.0);

                let generic = |label, hover, command| MonitorAction {
                    label,
                    hover,
                    command,
                };
                let before = [
                    generic("Connect", "", || MonitorCommand::Connect),
                    generic("Disconnect", "", || MonitorCommand::Disconnect),
                    generic("ARM", "", || MonitorCommand::Arm(ArmIntent::User)),
                    generic("DISARM", "", || MonitorCommand::Disarm),
                ];
                let after = [generic(
                    "Refresh",
                    "Use this if the light is green but your shots do not show up",
                    || MonitorCommand::Resubscribe,
                )];
                let actions: Vec<&MonitorAction> = before
                    .iter()
                    .chain(app.monitor_panel.home_actions())
                    .chain(&after)
                    .collect();
                for (row, actions) in actions.chunks(3).enumerate() {
                    if row > 0 {
                        ui.add_space(6.0);
                    }
                    ui.columns(3, |cols| {
                        for (col, action) in cols.iter_mut().zip(actions) {
                            let mut button = full_btn(col, action.label);
                            if !action.hover.is_empty() {
                                button = button.on_hover_text(action.hover);
                            }
                            if button.clicked() {
                                clicked = Some((action.command)());
                            }
                        }
                    });
                }
            },
        );
        if let Some(command) = clicked {
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            let held_back = matches!(command, MonitorCommand::Connect)
                && app.monitor_panel.intercept_connect(&ctx, &cx);
            if !held_back {
                app.ctx.send(command);
            }
        }

        // ── Putting card ────────────────────────────────────────────────
        collapsible_card(
            ui,
            card_width,
            cards_open,
            |ui| {
                card_header_row(ui, "Putting", |ui| {
                    let (label, color) = if state.putting_enabled {
                        ("Enabled", theme::OK)
                    } else {
                        ("Disabled", theme::MUTED)
                    };
                    theme::pill(ui, label, color);
                });
                ui.add_space(6.0);
                status_banner(ui, &state.putting_status);
            },
            |ui| {
                ui.add_space(8.0);

                ui.columns(2, |cols| {
                    if full_btn(&mut cols[0], "Connect").clicked() {
                        app.ctx.send(BackendCommand::PuttingEnable);
                    }
                    if full_btn(&mut cols[1], "Disconnect").clicked() {
                        app.ctx.send(BackendCommand::PuttingDisable);
                    }
                });
                ui.add_space(6.0);

                ui.columns(2, |cols| {
                    let auto_close = state.settings.putting.only_launch_when_putting;
                    let label = if auto_close {
                        "Auto Close: On"
                    } else {
                        "Auto Close: Off"
                    };
                    if full_btn(&mut cols[0], label)
                        .on_hover_text(
                            "When on, putting opens with the camera as soon as the simulator \
                             selects the putter, and closes for every other club",
                        )
                        .clicked()
                    {
                        app.ctx.send(BackendCommand::PuttingToggleAutoClose);
                    }
                    // The advanced dialog is a test-shot entry too: greyed
                    // out while Tournament Mode is on, or under Pureplay's
                    // written permission.
                    if state.tournament.active() {
                        disabled_btn(&mut cols[1], "Advanced Test Shot")
                            .on_disabled_hover_text(TOURNAMENT_OFF_HINT);
                    } else if state.pureplay_simulator_active() {
                        disabled_btn(&mut cols[1], "Advanced Test Shot")
                            .on_disabled_hover_text(PUREPLAY_OFF_HINT);
                    } else if full_btn(&mut cols[1], "Advanced Test Shot").clicked() {
                        app.show_advanced_test_shot = true;
                    }
                });
            },
        );
    });

    ui.add_space(12.0);

    // ── Hero metrics + Shot Data ────────────────────────────────────────
    render_hero_metrics(app, ui, state);
    ui.add_space(12.0);
    render_shot_card(app, ui, state);
}

fn render_hero_metrics(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // Not the one of an earlier session that is merely being looked at.
    let latest_shot = state
        .shots
        .first()
        .or_else(|| state.shot_store.first().map(|s| &s.shot));

    theme::card(ui).show(ui, |ui| {
        // At the minimum window height there is no room for both tile rows
        // and the shot table's rows, so the card starts collapsed there and
        // the chevron opens it; everywhere else it starts open.
        let default_open = ui.ctx().screen_rect().height() >= 640.0;
        let open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(egui::Id::new("home_last_shot_open")))
            .unwrap_or(default_open);
        ui.horizontal(|ui| {
            if ui
                .small_button(if open { "v" } else { "^" })
                .on_hover_text(if open { "Collapse" } else { "Expand" })
                .clicked()
            {
                ui.ctx()
                    .data_mut(|d| d.insert_temp(egui::Id::new("home_last_shot_open"), !open));
            }
            theme::section_title(ui, "Last Shot");
            if ui
                .button("Open in window")
                .on_hover_text(
                    "Open the Last Shot window: the newest shot's numbers big \
                     enough to read from the hitting position, drawings of what \
                     the unit measured, and the shot's videos.",
                )
                .clicked()
            {
                app.open_last_shot_window(ui.ctx());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(match latest_shot {
                    Some(_) => "most recent measurement",
                    None => "no shots yet -- connect and swing!",
                });
            });
        });
        if !open {
            return;
        }
        ui.add_space(8.0);

        // Every measured value of the shot — the same list the replay player
        // and the Last Shot window show. A value that was not measured gets
        // no tile; a shot without any says so instead of filling the card.
        let metrics: Vec<shot_metrics::ShotMetric> =
            latest_shot.map(shot_metrics::tiles).unwrap_or_default();
        if metrics.is_empty() {
            if latest_shot.is_some() {
                ui.weak("No measured values for this shot.");
            }
            return;
        }

        let available = ui.available_width();
        // About 150 px per tile and more columns as the width allows (8 at
        // 1280, 6 at 960). The tile grid never grows past three rows of its
        // own: the shot table below keeps its rows, so anything past the cap
        // scrolls inside this card and no value is lost.
        let cols = ((available / 152.0).round() as usize).clamp(4, 10);
        let cell_w = (((available - 8.0 * (cols as f32 - 1.0)) / cols as f32)
            - theme::tile_chrome(ui.ctx()))
        .max(40.0);
        let rows = metrics.len().div_ceil(cols);
        // The shot card keeps at least this many table rows visible: five on
        // a normal window, three on the minimum height.
        let table_rows = if ui.ctx().screen_rect().height() >= 640.0 {
            5.0
        } else {
            3.0
        };
        let reserve = 36.0 + table_rows * 32.0 + 28.0 + 6.0;
        let max_h = (ui.available_height() - reserve).max(96.0);
        let tile_grid = |ui: &mut egui::Ui, count: usize| {
            for (row, chunk) in metrics.chunks(cols).take(count).enumerate() {
                if row > 0 {
                    ui.add_space(6.0);
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for metric in chunk {
                        let response = theme::metric_tile(
                            ui,
                            metric.label,
                            &metric.value,
                            metric.unit,
                            cell_w,
                        );
                        if let Some(hover) = metric.hover {
                            response.on_hover_text(hover);
                        }
                    }
                });
            }
        };
        // A tile row costs 52 px: the ~46 px tile plus the 6 px gap. Only
        // whole rows fit the cap — the clip must never show half a tile —
        // and the rows past the cap stay behind "Show all", so no value is
        // lost and the shot table keeps its rows.
        let whole = (((max_h + 6.0) / 52.0).floor() as usize).clamp(1, rows);
        let show_all = ui.ctx().data_mut(|d| {
            *d.get_temp::<bool>(egui::Id::new("home_tiles_show_all"))
                .get_or_insert(false)
        });
        let visible = if show_all { rows } else { whole };
        tile_grid(ui, visible);
        if rows > visible {
            let hidden = metrics.len() - visible * cols;
            let label = if show_all {
                "Show fewer values".to_string()
            } else {
                format!("Show all {hidden} more values")
            };
            if ui.button(label).clicked() {
                ui.ctx()
                    .data_mut(|d| d.insert_temp(egui::Id::new("home_tiles_show_all"), !show_all));
            }
        }
    });
}

fn render_shot_card(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    theme::card(ui).show(ui, |ui| {
        ui.horizontal(|ui| {
            theme::section_title(ui, "Shot Data");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let export_label = match app.export_feedback {
                    Some((true, _)) => "Exported!",
                    Some((false, _)) => "Export Failed",
                    None => "Export CSV",
                };
                if ui
                    .button(export_label)
                    .on_hover_text("Export displayed shots to CSV")
                    .clicked()
                {
                    match export_shots_csv(app, state) {
                        Ok(path) => {
                            app.export_feedback = Some((true, Instant::now()));
                            app.ctx.show_snackbar(
                                format!("Saved successfully to {}", path.display()),
                                3,
                            );
                        }
                        Err(e) => {
                            app.export_feedback = Some((false, Instant::now()));
                            app.ctx.show_snackbar(format!("Export failed: {e}"), 3);
                        }
                    }
                }
                let listed = state.shot_store.len();
                if ui
                    .add_enabled(listed > 0, egui::Button::new("Clear All"))
                    .on_hover_text("Empty this list, or delete its shots")
                    .clicked()
                {
                    app.confirm_clear_shots = match app.confirm_clear_shots.take() {
                        Some(_) => None,
                        None => Some(state.shot_store.clone()),
                    };
                }
                if state.settings.video.group_shots_by_session
                    && ui
                        .button("Sessions")
                        .on_hover_text("All saved sessions with their shots, size and longest hits")
                        .clicked()
                {
                    app.open_sessions(ui.ctx());
                }
                sessions::picker(ui, &app.ctx, state);
            });
        });
        let asked_for = app.confirm_clear_shots.as_ref();
        if asked_for.is_some_and(|list| !Arc::ptr_eq(list, &state.shot_store)) {
            app.confirm_clear_shots = None;
        }
        if app.confirm_clear_shots.is_some() {
            render_clear_choice(app, ui, state);
        }

        ui.add_space(8.0);
        // Themed striped-row color for the table (egui uses faint_bg_color).
        ui.visuals_mut().faint_bg_color = theme::stripe(ui.ctx());
        // The columns follow the window. At high UI scales, or after the user
        // widened some, they can still need more room than there is.
        egui::ScrollArea::horizontal()
            .id_salt("shot_table_hscroll")
            .show(ui, |ui| {
                render_shot_table(app, ui, state);
            });
    });
}

/// What "Clear All" is to clear. Deleting takes this second click.
fn render_clear_choice(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let listed = state.shot_store.len();
    let mut choice = None;
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Clear List Only")
            .on_hover_text("The shots stay saved and can be loaded again as a session")
            .clicked()
        {
            choice = Some(false);
        }
        let text = format!(
            "Delete {} and Videos From Disk",
            sessions::count(listed, "Shot")
        );
        if ui
            .add(theme::danger_button(ui.ctx(), &text))
            .on_hover_text("Deletes every shot in this list for good")
            .clicked()
        {
            choice = Some(true);
        }
        if ui.button("Cancel").clicked() {
            app.confirm_clear_shots = None;
        }
    });
    if let Some(delete_files) = choice {
        app.ctx.send(BackendCommand::ClearShots { delete_files });
        app.confirm_clear_shots = None;
    }
}

/// Renders a card header as one single non-wrapping row: the title pinned
/// to the LEFT edge of the card and the status pills pinned to the RIGHT
/// edge (e.g. battery and signal).
///
/// The `pills` closure is added first so the pills land flush with the
/// right edge; the title then claims every remaining pixel up to the left
/// edge and is painted as a direct widget (galley + accent bar, matching
/// [`theme::section_title`]). The header never wraps to a second line: if
/// the space left over is too narrow, the title font steps down (18->11px)
/// and, only as a last resort, ellipsizes.
fn card_header_row(ui: &mut egui::Ui, title: &str, pills: impl FnOnce(&mut egui::Ui)) {
    let row = egui::Layout::right_to_left(egui::Align::Center);
    ui.with_layout(row, |ui| {
        // Added first -> flush with the right edge of the card.
        pills(ui);
        ui.add_space(10.0);

        // Everything from the (now-advanced) cursor to the card's left
        // edge belongs to the title.
        let title_area = ui.available_size_before_wrap().x;
        let bar_w = 3.5;
        let gap = 4.0;
        // Reserve the accent bar's strip so it can never spill past the card.
        let max_text_w = (title_area - bar_w - gap).max(0.0);

        // One title size for every card; a title too long for its room
        // truncates instead of shrinking below the other cards.
        let layout_title = |size: f32, mode: egui::TextWrapMode| {
            egui::WidgetText::from(egui::RichText::new(title).size(size).strong()).into_galley(
                ui,
                Some(mode),
                max_text_w,
                egui::FontSelection::Default,
            )
        };
        let mut galley = layout_title(18.0, egui::TextWrapMode::Extend);
        if galley.size().x > max_text_w {
            galley = layout_title(18.0, egui::TextWrapMode::Truncate);
        }

        // Allocate the full title area so the accent bar sits exactly at the
        // card's left edge (RTL placement: the rect's right edge is the cursor).
        let desired = egui::vec2(title_area.max(0.0), galley.size().y.max(20.0));
        let (rect, _) = ui.allocate_at_least(desired, egui::Sense::hover());

        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x, rect.center().y - 9.0),
                egui::vec2(bar_w, 18.0),
            ),
            2.0,
            theme::Palette::of(ui.ctx()).accent,
        );
        ui.painter().galley(
            egui::pos2(
                rect.min.x + bar_w + gap,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            ui.visuals().text_color(),
        );
    });
}

fn collapsible_card(
    ui: &mut egui::Ui,
    width: f32,
    open: bool,
    header: impl FnOnce(&mut egui::Ui),
    body: impl FnOnce(&mut egui::Ui),
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            theme::card(ui).show(ui, |ui| {
                // Clamp to the card's fixed width minus frame margins so no
                // content can spill outside the card or the window.
                let inner_w = (width - theme::card_chrome(ui.ctx())).max(1.0);
                ui.set_width(inner_w);
                header(ui);
                if open {
                    body(ui);
                }
            });
        },
    );
}

/// Columns of the shot table, and the widest text each usually has.
const SHOT_COLUMNS: [(&str, &str); 24] = [
    ("Shot", "000"),
    ("Result", "Invalid"),
    ("Club", "PT"),
    ("Smash", "0.00 ×"),
    ("Club Speed", "000.00 mph"),
    ("Ball Speed", "000.00 mph"),
    ("Spin Axis", "-00.0 °"),
    ("Spin Rate", "00000 rpm"),
    ("HLaunch", "-00.0 °"),
    ("VLaunch", "-00.0 °"),
    ("Back Spin", "00000 rpm"),
    ("Side Spin", "-0000 rpm"),
    ("Attack", "-00.0 °"),
    ("Path", "-00.0 °"),
    ("Carry", "000 yd"),
    ("Total", "000 yd"),
    ("Side Carry", "-00 yd"),
    ("Apex", "00 yd"),
    ("Descent", "-00.0 °"),
    ("Face", "-00.0 °"),
    ("Loft", "00.0 °"),
    ("Impact H", "-0.00 in"),
    ("Impact V", "-0.00 in"),
    ("Replay", ""),
];

/// Widths of the columns of the shot table.
///
/// A resizable table keeps its widths whatever happens to the window. This gives
/// it new ones when the room changes, in the proportions the user chose.
#[derive(Default)]
pub struct ShotColumns {
    /// Each column's part of the table. Empty until they were first shown.
    shares: Vec<f32>,
    /// What the table was last given, for this much room.
    widths: Vec<f32>,
    room: f32,
    /// What the table last had, and for how many frames with the same room.
    shown: Vec<f32>,
    frames: u32,
}

impl ShotColumns {
    /// Returns whether the table has to take new [`Self::widths`].
    fn fit(&mut self, room: f32, smallest: impl FnOnce() -> Vec<f32>) -> bool {
        if !self.widths.is_empty() && (self.room - room).abs() < 0.5 {
            return false;
        }
        let smallest = smallest();
        if self.shares.len() != smallest.len() {
            self.shares = vec![1.0; smallest.len()];
        }
        self.widths = share_out(room, &self.shares, &smallest);
        self.room = room;
        self.frames = 0;
        true
    }

    /// Call with the widths the table has. Remembers what the user did to them.
    fn track(&mut self, widths: &[f32]) {
        // The table takes a moment to settle after it got new widths.
        const SETTLE_FRAMES: u32 = 3;
        let same = self.shown.len() == widths.len()
            && (self.shown.iter().zip(widths)).all(|(a, b)| (a - b).abs() < 0.5);
        if self.frames >= SETTLE_FRAMES && !same {
            self.shares = widths.to_vec();
        }
        self.shown = widths.to_vec();
        self.frames = self.frames.saturating_add(1);
    }
}

/// Split `room` in proportion to `shares`, but give each at least its `smallest`.
fn share_out(room: f32, shares: &[f32], smallest: &[f32]) -> Vec<f32> {
    let mut widths = smallest.to_vec();
    let mut flexible = vec![true; shares.len()];
    loop {
        let (mut left, mut total) = (room, 0.0);
        for i in 0..shares.len() {
            if flexible[i] {
                total += shares[i];
            } else {
                left -= smallest[i];
            }
        }
        let mut done = true;
        for i in 0..shares.len() {
            if flexible[i] {
                widths[i] = left * shares[i] / total;
                if widths[i] < smallest[i] {
                    (widths[i], flexible[i], done) = (smallest[i], false, false);
                }
            }
        }
        if done {
            return widths;
        }
    }
}

/// Width each column needs to show its texts on one line.
fn smallest_shot_columns(ui: &egui::Ui) -> Vec<f32> {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let width = |text: &str| {
        let text = text.to_owned();
        ui.fonts(|f| f.layout_no_wrap(text, font.clone(), egui::Color32::WHITE))
            .size()
            .x
    };
    SHOT_COLUMNS
        .iter()
        .map(|(title, text)| width(title).max(width(text)).max(36.0).ceil() + 1.0)
        .collect()
}

fn render_shot_table(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    const HEADER_HEIGHT: f32 = 32.0;

    // Down to the bottom of the window, if that is not too little.
    let body_height =
        (ui.available_height() - HEADER_HEIGHT - ui.spacing().item_spacing.y).max(240.0);
    let palette = theme::Palette::of(ui.ctx());
    let header_text = palette.button_text;

    let gaps = (SHOT_COLUMNS.len() - 1) as f32 * ui.spacing().item_spacing.x;
    let room = ui.available_width() - ui.spacing().scroll.allocated_width() - gaps;
    let columns = &mut app.shot_columns;
    let refit = columns.fit(room, || smallest_shot_columns(ui));

    let mut table = TableBuilder::new(ui)
        .id_salt("shot_table")
        .striped(true)
        .resizable(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .auto_shrink([true, false])
        .min_scrolled_height(body_height)
        .max_scroll_height(body_height);
    if refit {
        table.reset();
    }
    let (_, others) = columns.widths.split_last().expect("there are columns");
    for width in others {
        table = table.column(Column::initial(*width).at_least(36.0));
    }
    table = table.column(Column::remainder().at_least(36.0));

    // Which row pressed its replay button (handled after the table so the
    // `app` borrow stays clean).
    let mut replay_row: Option<usize> = None;

    table
        .header(HEADER_HEIGHT, |mut header| {
            for (title, _) in SHOT_COLUMNS {
                header.col(|ui| {
                    ui.label(egui::RichText::new(title).strong().color(header_text));
                });
            }
        })
        .body(|body| {
            columns.track(body.widths());
            // Rows come from the persistent shot store (newest first), so
            // previous sessions' shots stay listed across restarts.
            body.rows(32.0, state.shot_store.len(), |mut row| {
                let idx = row.index();
                let stored = &state.shot_store[idx];
                let s = &stored.shot;
                row.col(|ui| {
                    ui.label(s.shot_number.to_string());
                });
                row.col(|ui| {
                    let color = match s.result.as_str() {
                        "Good" => palette.readable(theme::OK),
                        "Bad" | "Invalid" => palette.readable(theme::DANGER),
                        _ => ui.visuals().text_color(),
                    };
                    ui.label(egui::RichText::new(&s.result).color(color).strong());
                });
                row.col(|ui| {
                    ui.label(&s.club);
                });
                row.col(|ui| {
                    ui.label(format!("{:.2} ×", s.smash_factor));
                });
                row.col(|ui| {
                    ui.label(format!("{:.2} mph", s.club_speed));
                });
                row.col(|ui| {
                    ui.label(egui::RichText::new(format!("{:.2} mph", s.ball_speed)).strong());
                });
                row.col(|ui| {
                    ui.label(format!("{:.1} °", s.spin_axis));
                });
                row.col(|ui| {
                    ui.label(format!("{:.0} rpm", s.spin_rate));
                });
                row.col(|ui| {
                    ui.label(format!("{:.1} °", s.hla));
                });
                row.col(|ui| {
                    ui.label(format!("{:.1} °", s.vla));
                });
                row.col(|ui| {
                    ui.label(format!("{:.0} rpm", s.back_spin));
                });
                row.col(|ui| {
                    ui.label(format!("{:.0} rpm", s.side_spin));
                });
                for angle in [s.attack_angle, s.club_path] {
                    row.col(|ui| {
                        ui.label(angle.map_or("--".to_string(), |a| format!("{a:.1} °")));
                    });
                }
                // The launch monitor's own values; an absent one reads "--",
                // never a 0. The table scrolls sideways when these do not
                // fit; the page itself never grows wider.
                for value in [
                    s.carry.map(|v| format!("{v:.0} yd")),
                    s.total.map(|v| format!("{v:.0} yd")),
                    s.side_carry.map(|v| format!("{v:.0} yd")),
                    s.apex.map(|v| format!("{v:.0} yd")),
                    s.descent_angle.map(|v| format!("{v:.1} °")),
                    s.face_angle.map(|v| format!("{v:.1} °")),
                    s.dynamic_loft.map(|v| format!("{v:.1} °")),
                    s.impact_horizontal.map(|v| format!("{v:.2} in")),
                    s.impact_vertical.map(|v| format!("{v:.2} in")),
                ] {
                    row.col(|ui| {
                        ui.label(value.as_deref().unwrap_or("--"));
                    });
                }
                row.col(|ui| {
                    // Per-shot replay: opens that shot in a dedicated OS
                    // window (metrics + both angles + scrub + speed).
                    let videos = stored.video_count();
                    // Less vertical padding, so the button fits the row.
                    ui.spacing_mut().button_padding.y = 3.0;
                    let btn = ui.add(
                        // ASCII-only glyph: the bundled egui font has no
                        // U+25B6 (renders as a tofu box).
                        egui::Button::new(egui::RichText::new(">").strong())
                            .min_size(egui::vec2(34.0, 24.0)),
                    );
                    let hover = if videos > 0 {
                        format!("Replay this shot in its own window ({videos} clip(s))")
                    } else {
                        "Replay this shot in its own window (no video clips stored)".to_string()
                    };
                    if btn.on_hover_text(hover).clicked() {
                        replay_row = Some(idx);
                    }
                });
            });
        });

    if let Some(idx) = replay_row {
        if let Some(stored) = state.shot_store.get(idx) {
            app.open_shot_replay(stored, ui.ctx());
        }
    }
}

fn export_shots_csv(app: &AppShell, state: &UiState) -> anyhow::Result<PathBuf> {
    let custom = state.settings.launch_monitor.custom_export_path.trim();
    let folder = if custom.is_empty() {
        app.ctx.data_dir.join("Export")
    } else {
        let p = Path::new(custom);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            app.ctx.data_dir.join(p)
        }
    };
    fs::create_dir_all(&folder)?;
    let filename = format!("ShotData_{}.csv", Local::now().format("%Y%m%d_%H%M%S"));
    let full_path = folder.join(filename);
    // Match the Shot Data table: export persisted shot_store when present,
    // falling back to in-memory session shots otherwise.
    let csv = if !state.shot_store.is_empty() {
        let records: Vec<ShotRecord> = state.shot_store.iter().map(|s| s.shot.clone()).collect();
        format_shots_csv(&records)
    } else {
        format_shots_csv(&state.shots)
    };
    fs::write(&full_path, csv)?;
    Ok(full_path)
}

/// Card button that fills its column. In narrow columns the label shrinks so it
/// always keeps clear of the button border.
fn full_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    full_btn_state(ui, label, true)
}

/// The greyed-out twin of [`full_btn`]: the same footprint, no click. The
/// hover text is the disabled one, because that is when it is shown.
fn disabled_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    full_btn_state(ui, label, false)
}

fn full_btn_state(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    const SIDE_GAP: f32 = 8.0;
    let width = ui.available_width();
    let font = button_font(ui, label, width - 2.0 * SIDE_GAP);
    ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = SIDE_GAP;
        let button = || {
            egui::Button::new(egui::RichText::new(label).size(font))
                .truncate()
                .corner_radius(6.0)
        };
        if enabled {
            ui.add_sized(egui::vec2(width, 36.0), button())
        } else {
            // The same centred layout as every other button (add_sized wraps
            // in it), with the disabled look: a greyed button whose text
            // lined up left would be the only one off-centre on the page.
            ui.allocate_ui_with_layout(
                egui::vec2(width, 36.0),
                egui::Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| ui.add_enabled(false, button().min_size(egui::vec2(width, 36.0))),
            )
            .inner
        }
    })
    .inner
}

/// The button text size that keeps `label` within `max_width`, shrinking to
/// 9px at the very least.
fn button_font(ui: &mut egui::Ui, label: &str, max_width: f32) -> f32 {
    let mut font = egui::TextStyle::Button.resolve(ui.style());
    ui.fonts(|fonts| {
        let text_width = |font: &egui::FontId| {
            fonts
                .layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        };
        while font.size > 9.0 && text_width(&font) > max_width {
            font.size -= 0.5;
        }
    });
    font.size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_share_the_room_but_stay_readable() {
        assert_eq!(share_out(90.0, &[1.0, 2.0], &[10.0, 10.0]), [30.0, 60.0]);
        assert_eq!(share_out(90.0, &[1.0, 8.0], &[30.0, 10.0]), [30.0, 60.0]);
        assert_eq!(share_out(5.0, &[1.0, 1.0], &[30.0, 10.0]), [30.0, 10.0]);
    }

    #[test]
    fn columns_the_user_changed_keep_their_proportions() {
        let smallest = || vec![10.0, 10.0];
        let mut columns = ShotColumns::default();
        assert!(columns.fit(100.0, smallest));
        assert_eq!(columns.widths, [50.0, 50.0]);
        for _ in 0..5 {
            assert!(!columns.fit(100.0, smallest));
            columns.track(&[50.0, 50.0]);
        }
        // Dragged.
        columns.track(&[60.0, 40.0]);
        columns.track(&[75.0, 25.0]);
        assert!(columns.fit(200.0, smallest));
        assert_eq!(columns.widths, [150.0, 50.0]);
        // Too small for that, and back: what the table does about it is not the
        // user's wish.
        assert!(columns.fit(24.0, smallest));
        columns.track(&[14.0, 10.0]);
        columns.track(&[15.0, 10.0]);
        assert!(columns.fit(100.0, smallest));
        assert_eq!(columns.widths, [75.0, 25.0]);
    }
}
