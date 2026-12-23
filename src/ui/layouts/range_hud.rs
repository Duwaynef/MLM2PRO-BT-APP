//! Range HUD: a slim status strip, a giant bay-readable stage and a
//! slide-over drawer for the shot history or a quick jump into Settings.

use super::*;

const DRAWER_WIDTH: f32 = 320.0;

pub(super) fn show(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    // Escape closes the drawer.
    if app.layout.drawer != Drawer::Closed && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.layout.drawer = Drawer::Closed;
    }
    strip(app, ctx, state);
    central(app, ctx, state, egui::Margin::same(14), stage);
    if app.layout.drawer != Drawer::Closed {
        drawer(app, ctx, state);
    }
}

/// The toggle for one drawer: pressing it again closes it.
fn toggle(app: &mut AppShell, ui: &mut egui::Ui, label: &str, which: Drawer) {
    let open = app.layout.drawer == which;
    if theme::pill_tab_button(ui, label, open, theme::TOOLBAR_HEIGHT).clicked() {
        app.layout.drawer = if open { Drawer::Closed } else { which };
    }
}

fn strip(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    let list = entries(state);
    let selected = selected_index(&list, &app.layout.selected);
    let club = selected
        .map(|i| list[i].shot.club.clone())
        .filter(|c| !c.is_empty())
        .or_else(|| Some(state.gspro_club.clone()).filter(|c| !c.is_empty()));
    egui::TopBottomPanel::top("hud_strip")
        .exact_height(54.0)
        .frame(bar_frame(ctx))
        .show(ctx, |ui| {
            bar_drag(app, ctx, ui);
            ui.horizontal(|ui| {
                bar_leading_space(app, ui);
                ui.spacing_mut().item_spacing.x = 8.0;
                let max_chips_w = (ctx.screen_rect().width() - 420.0).clamp(180.0, 560.0);
                super::super::home::status_chips(
                    app,
                    ctx,
                    ui,
                    state,
                    super::super::home::ChipPlacement::TopBar,
                    Some(max_chips_w),
                );
                if let Some(club) = club {
                    ui.label(egui::RichText::new(format!("Club {club}")).strong());
                }
                trace_warning(app, ctx, ui, state);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    bar_window_buttons_reserve(app, ui);
                    toggle(app, ui, "Settings", Drawer::Settings);
                    if ui
                        .add(
                            egui::Button::new(egui::RichText::new("Replays").strong())
                                .corner_radius(theme::StyleTokens::of(ctx).button_corner())
                                .min_size(egui::vec2(0.0, theme::TOOLBAR_HEIGHT)),
                        )
                        .on_hover_text("Open the Shot Replays window on this shot")
                        .clicked()
                    {
                        open_replays(app, ctx, state);
                    }
                    toggle(app, ui, "History", Drawer::History);
                    // Help, as the other layouts carry it: the bar's own pill
                    // button, selected while the Help page is open.
                    if theme::pill_tab_button(
                        ui,
                        "Help",
                        app.page == ActivePage::Help,
                        theme::TOOLBAR_HEIGHT,
                    )
                    .clicked()
                    {
                        app.goto_page(ActivePage::Help, state);
                    }
                    if app.page != ActivePage::Home
                        && theme::pill_tab_button(ui, "HUD", false, theme::TOOLBAR_HEIGHT).clicked()
                    {
                        app.goto_page(ActivePage::Home, state);
                    }
                });
            });
        });
    bar_window_buttons_area(app, ctx);
}

/// The giant numbers, six large stat tiles and the flight arc.
fn stage(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    // The unstable-link warning leads the page here too, as on Classic's
    // cards: full width above the stage, dismissed like there.
    if let Some(warning) = &state.link_warning {
        super::super::home::render_link_warning(ui, &app.ctx, warning);
        ui.add_space(6.0);
    }
    let list = entries(state);
    let selected = selected_index(&list, &app.layout.selected);
    let shot = selected.map(|i| list[i].shot);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            hero_telemetry(ui, shot, HeroSize::Giant);
            ui.add_space(10.0);
            let cols = if ui.available_width() >= 900.0 { 6 } else { 3 };
            kpi_grid(ui, shot, cols, 6, 34.0);
            let width = ui.available_width();
            trajectory_arc(
                ui,
                egui::vec2(width, (ui.available_height()).clamp(160.0, 360.0)),
                shot,
            );
        });
}

/// The slide-over drawer, over the stage's right edge.
fn drawer(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    let tokens = theme::StyleTokens::of(ctx);
    let palette = theme::Palette::of(ctx);
    let height = (ctx.screen_rect().height() - 54.0 - 24.0).max(200.0);
    let which = app.layout.drawer;
    egui::Area::new(egui::Id::new("hud_drawer"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-10.0, 64.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            tokens.popup_frame(&palette).show(ui, |ui| {
                ui.set_width(DRAWER_WIDTH);
                ui.set_height(height);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(match which {
                            Drawer::History => "Shot History",
                            _ => "Settings",
                        })
                        .strong()
                        .size(18.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            app.layout.drawer = Drawer::Closed;
                        }
                    });
                });
                ui.separator();
                match which {
                    Drawer::History => {
                        let list = entries(state);
                        let selected = selected_index(&list, &app.layout.selected);
                        egui::ScrollArea::vertical()
                            .id_salt("hud_history")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                shot_ticker(
                                    ui,
                                    &list,
                                    selected,
                                    &mut app.layout.selected,
                                    100,
                                    state.settings.home_panels.show_date,
                                );
                            });
                    }
                    _ => settings_jump(app, ctx, ui, state),
                }
            });
        });
}

/// The Settings drawer: jumps to the pages and windows, and the layout switch.
fn settings_jump(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui, state: &UiState) {
    ui.spacing_mut().item_spacing.y = 6.0;
    let width = ui.available_width();
    let button = |ui: &mut egui::Ui, label: &str| {
        ui.add(egui::Button::new(label).min_size(egui::vec2(width, 34.0)))
    };
    if button(ui, "Open Settings").clicked() {
        app.goto_page(ActivePage::Settings, state);
        app.layout.drawer = Drawer::Closed;
    }
    if button(ui, "Open Help").clicked() {
        app.goto_page(ActivePage::Help, state);
        app.layout.drawer = Drawer::Closed;
    }
    if button(ui, "Putting Cam").clicked() {
        app.open_putting_window(ctx);
    }
    ui.add_space(8.0);
    ui.label(egui::RichText::new("Layout").strong());
    let current = state.settings.application_settings.ui_layout;
    for layout in crate::settings::UiLayout::ALL {
        if ui.selectable_label(layout == current, layout.label()).clicked() {
            app.ctx
                .update_settings(|s| s.application_settings.ui_layout = layout);
        }
    }
}
