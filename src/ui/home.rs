use crate::launch_monitor::{ArmIntent, MonitorAction, MonitorCommand, MonitorUiContext};
use crate::measurement::{format_shots_csv, ShotRecord};
use crate::state::{BackendCommand, UiState};
use crate::ui::{sessions, theme};
use crate::ui::{status_banner, AppShell};
use chrono::Local;
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
                card_header_row(ui, "Simulator Software", |ui| {
                    theme::pill(ui, &state.gspro_handed, egui::Color32::DARK_GREEN);
                    ui.strong("HAND:");
                    ui.add_space(8.0);
                    theme::pill(ui, &state.gspro_club, egui::Color32::DARK_GREEN);
                    ui.strong("CLUB:");
                });
                ui.add_space(6.0);
                status_banner(ui, &state.gspro_status);
            },
            |ui| {
                ui.add_space(8.0);

                ui.columns(2, |cols| {
                    if full_btn(&mut cols[0], "Connect").clicked() {
                        app.ctx.send(BackendCommand::ConnectGsPro);
                    }
                    if full_btn(&mut cols[1], "Disconnect").clicked() {
                        app.ctx.send(BackendCommand::DisconnectGsPro);
                    }
                });
                ui.add_space(6.0);

                ui.columns(2, |cols| {
                    let test_resp = full_btn(&mut cols[0], "Send Test Shot").on_hover_text(
                        "Click for random test shot; hold 2s or right-click for Advanced Test Shot",
                    );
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
                    theme::pill(ui, &batt_text, batt_bg);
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
                    if full_btn(&mut cols[1], "Advanced Test Shot").clicked() {
                        app.show_advanced_test_shot = true;
                    }
                });
            },
        );
    });

    ui.add_space(12.0);

    // ── Hero metrics + Shot Data ────────────────────────────────────────
    render_hero_metrics(ui, state);
    ui.add_space(12.0);
    render_shot_card(app, ui, state);
}

fn render_hero_metrics(ui: &mut egui::Ui, state: &UiState) {
    // Not the one of an earlier session that is merely being looked at.
    let latest_shot = state
        .shots
        .first()
        .or_else(|| state.shot_store.first().map(|s| &s.shot));

    theme::card(ui).show(ui, |ui| {
        let open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(egui::Id::new("home_last_shot_open")))
            .unwrap_or(true);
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

        let metrics: [(&str, String, &str); 8] = match latest_shot {
            None => [
                ("Ball Speed", "--".into(), "mph"),
                ("Club Speed", "--".into(), "mph"),
                ("Spin Rate", "--".into(), "rpm"),
                ("Spin Axis", "--".into(), "°"),
                ("Launch H", "--".into(), "°"),
                ("Launch V", "--".into(), "°"),
                ("Back Spin", "--".into(), "rpm"),
                ("Side Spin", "--".into(), "rpm"),
            ],
            Some(s) => [
                ("Ball Speed", format!("{:.1}", s.ball_speed), "mph"),
                ("Club Speed", format!("{:.1}", s.club_speed), "mph"),
                ("Spin Rate", format!("{:.0}", s.spin_rate), "rpm"),
                ("Spin Axis", format!("{:.1}", s.spin_axis), "°"),
                ("Launch H", format!("{:.1}", s.hla), "°"),
                ("Launch V", format!("{:.1}", s.vla), "°"),
                ("Back Spin", format!("{:.0}", s.back_spin), "rpm"),
                ("Side Spin", format!("{:.0}", s.side_spin), "rpm"),
            ],
        };

        let available = ui.available_width();
        let cols = 4usize;
        // Exact quarter width minus per-tile frame chrome and row spacing so
        // the grid always fits the card.
        let cell_w =
            (((available - 8.0 * 3.0) / cols as f32) - theme::tile_chrome(ui.ctx())).max(40.0);
        for (row, chunk) in metrics.chunks(cols).enumerate() {
            if row > 0 {
                ui.add_space(6.0);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (label, value, unit) in chunk {
                    theme::metric_tile(ui, label, value, unit, cell_w);
                }
            });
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

        // Pick the largest font size that still fits on the one row.
        let layout_title = |size: f32, mode: egui::TextWrapMode| {
            egui::WidgetText::from(egui::RichText::new(title).size(size).strong()).into_galley(
                ui,
                Some(mode),
                max_text_w,
                egui::FontSelection::Default,
            )
        };
        let mut galley = layout_title(18.0, egui::TextWrapMode::Extend);
        let mut chosen = 18.0_f32;
        for size in [17.0_f32, 16.0, 15.0, 14.0, 13.0, 12.0, 11.0] {
            if galley.size().x <= max_text_w {
                break;
            }
            chosen = size;
            galley = layout_title(size, egui::TextWrapMode::Extend);
        }
        if galley.size().x > max_text_w {
            galley = layout_title(chosen, egui::TextWrapMode::Truncate);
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
const SHOT_COLUMNS: [(&str, &str); 15] = [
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
    const SIDE_GAP: f32 = 8.0;
    let width = ui.available_width();
    let mut font = egui::TextStyle::Button.resolve(ui.style());
    ui.fonts(|fonts| {
        let text_width = |font: &egui::FontId| {
            fonts
                .layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        };
        while font.size > 9.0 && text_width(&font) > width - 2.0 * SIDE_GAP {
            font.size -= 0.5;
        }
    });
    ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = SIDE_GAP;
        ui.add_sized(
            egui::vec2(width, 36.0),
            egui::Button::new(egui::RichText::new(label).size(font.size))
                .truncate()
                .corner_radius(6.0),
        )
    })
    .inner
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
