//! Cockpit Command: a slim navigation rail on the left with the device and
//! simulator pills pinned at its bottom, and a two-column Home page: the
//! hero shot, its numbers and the live ticker on the left, the picked shot's
//! detail stage on the right.

use super::*;

/// The rail's width.
const RAIL_WIDTH: f32 = 188.0;

pub(super) fn show(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    if app.hide_title_bar {
        egui::TopBottomPanel::top("cockpit_chrome")
            .exact_height(window_chrome::CAPTION_BAR_HEIGHT)
            .show_separator_line(false)
            .frame(chrome_bar_frame(ctx))
            .show(ctx, |ui| {
                let bar_rect = ui.max_rect();
                bar_drag_rect(app, ctx, ui, bar_rect);
                bar_leading_space(app, ui);
                bar_window_buttons(app, ctx, ui);
            });
    }
    let palette = theme::Palette::of(ctx);
    egui::SidePanel::left("cockpit_rail")
        .exact_width(RAIL_WIDTH)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(palette.panel)
                .inner_margin(egui::Margin::same(10)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(
                egui::RichText::new("MLM2PRO")
                    .strong()
                    .size(18.0)
                    .color(palette.strong),
            );
            ui.add_space(8.0);
            nav_items(app, ctx, ui, state, true);
            // The pills stay pinned at the rail's bottom: a bottom panel
            // inside the rail takes the strip off the bottom of what the
            // navigation leaves, and its rows stack downwards in it — a
            // bottom-up child ui here collapsed to its content and laid the
            // two pills on top of each other.
            egui::TopBottomPanel::bottom("cockpit_rail_bottom")
                .frame(egui::Frame::new().fill(egui::Color32::TRANSPARENT))
                .show_inside(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    super::super::home::status_chips(
                        app,
                        ctx,
                        ui,
                        state,
                        super::super::home::ChipPlacement::SideRail,
                        None,
                    );
                    trace_warning(app, ctx, ui, state);
                    super::super::update_button(&app.ctx, ui, state);
                    super::super::welcome_button(app, ctx, ui, state);
                });
        });
    central(app, ctx, state, egui::Margin::same(12), home);
}

/// The two columns. Each scrolls on its own, so the ticker never pushes the
/// stage out of the window.
fn home(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The unstable-link warning leads the page here too, as on Classic's
    // cards: full width above the two columns, dismissed like there.
    if let Some(warning) = &state.link_warning {
        super::super::home::render_link_warning(ui, &app.ctx, warning);
        ui.add_space(6.0);
    }
    let list = entries(state);
    let selected = selected_index(&list, &app.layout.selected);
    let shot = selected.map(|i| list[i].shot);
    let stored = selected.and_then(|i| list[i].stored).cloned();
    let palette = theme::Palette::of(ui.ctx());
    ui.columns(2, |cols| {
        cols[0].push_id("cockpit_left", |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("Last Shot").strong().size(18.0));
                    theme::card(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        hero_telemetry(ui, shot, HeroSize::Hero);
                    });
                    ui.add_space(8.0);
                    kpi_grid(ui, shot, 3, 9, 20.0);
                    ui.label(egui::RichText::new("Shot Ticker").strong().size(16.0));
                    ui.add_space(4.0);
                    shot_ticker(
                                ui,
                                &list,
                                selected,
                                &mut app.layout.selected,
                                40,
                                state.settings.home_panels.show_date,
                            );
                });
        });
        cols[1].push_id("cockpit_right", |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Shot Detail").strong().size(18.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let button = ui
                                .add_enabled(
                                    stored.is_some() || !list.is_empty(),
                                    egui::Button::new(egui::RichText::new("Open Shot Replays").strong()),
                                )
                                .on_hover_text("Watch this shot's videos in the Shot Replays window");
                            if button.clicked() {
                                open_replays(app, ui.ctx(), state);
                            }
                        });
                    });
                    theme::card(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let width = ui.available_width();
                        trajectory_arc(ui, egui::vec2(width, (width * 0.5).clamp(120.0, 260.0)), shot);
                        ui.add_space(6.0);
                        let videos = stored.as_ref().map(|s| s.video_count()).unwrap_or(0);
                        ui.label(
                            egui::RichText::new(match videos {
                                0 => "No video for this shot".to_string(),
                                1 => "1 video".to_string(),
                                n => format!("{n} videos"),
                            })
                            .color(palette.muted),
                        );
                    });
                    ui.add_space(8.0);
                    let points = dispersion_points(&list, 30);
                    let width = ui.available_width();
                    dispersion_plot(ui, egui::vec2(width, (width * 0.7).clamp(140.0, 300.0)), &points, selected);
                });
        });
    });
}
