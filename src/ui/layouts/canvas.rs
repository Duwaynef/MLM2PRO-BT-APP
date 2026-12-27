//! Canvas Studio: a minimal top bar (only for the frameless window), a
//! floating pill dock at the bottom and a Bento grid Home page.

use super::*;

/// Room the dock takes at the bottom of the page.
const DOCK_ROOM: i8 = 72;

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

/// The Home: the Last Shot window's arrangement engine with the Canvas's
/// own arrangement (the hero tile left, the grid and the picture right) and
/// the shot feed under it.
fn home(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    home_areas::show(
        app,
        ui,
        state,
        UiLayout::Canvas,
        home_areas::HomeOpts {
            title: Some("Last Shot"),
            ticker_height: Some(170.0),
            replays_button: false,
        },
    );
}
