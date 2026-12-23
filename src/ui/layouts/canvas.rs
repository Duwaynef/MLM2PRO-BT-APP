//! Canvas Studio: a minimal top bar (only for the frameless window), a
//! floating pill dock at the bottom and a Bento grid Home page.

use super::*;

/// Room the dock takes at the bottom of the page.
const DOCK_ROOM: i8 = 72;
const GAP: f32 = 12.0;
/// Room kept clear at the grid's right edge for the scroll area's bar.
const SCROLL_RESERVE: f32 = 12.0;

pub(super) fn show(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    if app.hide_title_bar {
        egui::TopBottomPanel::top("canvas_chrome")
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
    central(
        app,
        ctx,
        state,
        egui::Margin {
            left: 12,
            right: 12,
            top: 12,
            bottom: DOCK_ROOM,
        },
        DOCK_ROOM,
        home,
    );
    dock(app, ctx, state);
}

/// The centered floating dock.
fn dock(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    let tokens = theme::StyleTokens::of(ctx);
    let palette = theme::Palette::of(ctx);
    egui::Area::new(egui::Id::new("canvas_dock"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -14.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            tokens.popup_frame(&palette).show(ui, |ui| {
                // The dock is an Area sized by its content: without a bound
                // the row's minimum width — nav, chips and the right buttons
                // together — ran past both window edges at the small sizes.
                // Bounded, the row wraps the chips onto a second line instead.
                ui.set_max_width((ctx.screen_rect().width() - 24.0).max(240.0));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    nav_items(app, ctx, ui, state, NavStyle::Compact);
                    ui.separator();
                    let max_chips_w = (ctx.screen_rect().width() - 580.0).clamp(180.0, 560.0);
                    super::super::home::status_chips(
                        app,
                        ctx,
                        ui,
                        state,
                        super::super::home::ChipPlacement::BottomDock,
                        Some(max_chips_w),
                    );
                    trace_warning(app, ctx, ui, state);
                    super::super::update_button(&app.ctx, ui, state);
                    super::super::welcome_button(app, ctx, ui, state);
                });
            });
        });
}

/// Hero and dispersion on top, the shot feed and the status tile below.
fn home(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The unstable-link warning leads the page here too, as on Classic's
    // cards: full width above the Bento grid, dismissed like there.
    if let Some(warning) = &state.link_warning {
        super::super::home::render_link_warning(ui, &app.ctx, warning);
        ui.add_space(6.0);
    }
    let list = entries(state);
    let selected = selected_index(&list, &app.layout.selected);
    let shot = selected.map(|i| list[i].shot);
    let palette = theme::Palette::of(ui.ctx());
    let avail = ui.available_size();
    let outer_w = avail.x;
    // The top tile holds the hero and two rows of stat tiles: its minimum
    // leaves room for both, or the second row is cut by the card at the
    // smaller window sizes. Below that the page scrolls instead.
    let top_h = (avail.y * 0.5).clamp(340.0, 400.0);
    let bottom_h = (avail.y - top_h - GAP).clamp(220.0, 400.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // The grid's width, measured outside the scroll area and given to
            // its content: measured inside, the content's own minimums grew
            // the inner width past the window and the tiles ran off the right
            // edge. The reserve keeps the tiles clear of the scroll bar when
            // one shows.
            let inner_w = ui.available_width().min(outer_w) - SCROLL_RESERVE;
            let inner_w = inner_w.max(120.0);
            ui.set_width(inner_w);
            let wide = ((inner_w - GAP) * 0.58).floor();
            let narrow = (inner_w - GAP - wide).floor();
            ui.spacing_mut().item_spacing = egui::vec2(GAP, GAP);
            ui.horizontal_top(|ui| {
                tile(ui, egui::vec2(wide, top_h), |ui| {
                    ui.label(egui::RichText::new("Last Shot").strong().size(16.0));
                    hero_telemetry(ui, shot, HeroSize::Tile);
                    ui.add_space(6.0);
                    kpi_grid(ui, shot, 3, 6, 18.0);
                });
                tile(ui, egui::vec2(narrow, top_h), |ui| {
                    ui.label(egui::RichText::new("Dispersion").strong().size(16.0));
                    let points = dispersion_points(&list, 30);
                    let size = ui.available_size();
                    dispersion_plot(ui, size, &points, selected);
                });
            });
            ui.horizontal_top(|ui| {
                tile(ui, egui::vec2(inner_w, bottom_h), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Shot Data").strong().size(16.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} shot{} this session",
                                    list.len(),
                                    if list.len() == 1 { "" } else { "s" }
                                ))
                                .color(palette.muted),
                            );
                        });
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("canvas_feed")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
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
            });
        });
}
