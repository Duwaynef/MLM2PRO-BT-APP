//! The desktop's three alternative layouts (Cockpit, Canvas, Range HUD) and
//! the widgets they share. `Classic` is drawn by the shell itself; every
//! layout here reuses the shell's state and actions (`AppShell`, `UiState`,
//! the Home page's connect/disconnect commands, the shot store and the
//! replay windows) and every colour comes from [`theme::Palette`] and the
//! shape from [`theme::StyleTokens`], so all six design styles and every
//! theme apply to them as they do to Classic.

use super::{nav_item, theme, window_chrome, ActivePage, AppShell, NavIcon};
use crate::launch_monitor::{EmbeddedPage, MonitorUiContext};
use crate::measurement::ShotRecord;
use crate::settings::UiLayout;
use crate::shot_store::StoredShot;
use crate::state::UiState;
use crate::status::MonitorBar;
use eframe::egui;

mod canvas;
mod cockpit;
mod range_hud;

#[cfg(test)]
pub(super) use cockpit::RAIL_TOGGLE;

/// What the Range HUD's slide-over drawer shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Drawer {
    #[default]
    Closed,
    History,
}

/// The state the layouts keep between frames: UI only, never a setting.
#[derive(Debug, Default)]
pub(super) struct LayoutState {
    /// The shot picked in a list, by its key (see [`Entry::key`]).
    pub selected: Option<String>,
    /// The Range HUD's drawer.
    pub drawer: Drawer,
}

/// Draw the shell of a layout other than Classic: its bars, its Home page,
/// and the Settings and Help pages inside its frame.
pub(super) fn show(app: &mut AppShell, ctx: &egui::Context, state: &UiState, layout: UiLayout) {
    // The frameless top strip, the rail and the content margins leave parts
    // of the window to no panel: paint the page colour under everything so
    // no unpainted band or seam shows between them, in any theme.
    if matches!(layout, UiLayout::Cockpit | UiLayout::Canvas) {
        ctx.layer_painter(egui::LayerId::background()).rect_filled(
            ctx.screen_rect(),
            0.0,
            theme::Palette::of(ctx).surface,
        );
    }
    match layout {
        UiLayout::Classic => {}
        UiLayout::Cockpit => cockpit::show(app, ctx, state),
        UiLayout::Canvas => canvas::show(app, ctx, state),
        UiLayout::RangeHud => range_hud::show(app, ctx, state),
    }
}

// ── Shots ───────────────────────────────────────────────────────────────

/// One shot of the lists, newest first.
pub(super) struct Entry<'a> {
    /// Stable identity: the store id, or the live shot's number.
    pub key: String,
    pub shot: &'a ShotRecord,
    /// The stored shot, when it is in the store (replays need it).
    pub stored: Option<&'a StoredShot>,
}

/// The shots to list: the stored ones, else the live session's.
pub(super) fn entries(state: &UiState) -> Vec<Entry<'_>> {
    if !state.shot_store.is_empty() {
        state
            .shot_store
            .iter()
            .map(|s| Entry {
                key: s.id.clone(),
                shot: &s.shot,
                stored: Some(s),
            })
            .collect()
    } else {
        state
            .shots
            .iter()
            .map(|s| Entry {
                key: format!("live-{}", s.shot_number),
                shot: s,
                stored: None,
            })
            .collect()
    }
}

/// The index of the shot the layouts show: the picked one, else the newest.
pub(super) fn selected_index(entries: &[Entry<'_>], picked: &Option<String>) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    Some(
        picked
            .as_ref()
            .and_then(|key| entries.iter().position(|e| &e.key == key))
            .unwrap_or(0),
    )
}

/// The monitor's status state, for the tray's view.
pub(super) fn monitor_bar(app: &AppShell, state: &UiState) -> MonitorBar {
    let status = app.ctx.monitor_status();
    MonitorBar::from(
        state.monitor_link.or_else(|| status.as_ref().map(|s| s.link)),
        status.as_ref().map(|s| s.armed).unwrap_or(false),
        state.arm_unconfirmed,
    )
}

// ── Frames and chrome ───────────────────────────────────────────────────

/// A fixed-size card: the active style's card frame around `add`, never
/// bigger or smaller than `size` whatever the content wants. The content is
/// laid out top-down on its own: a child ui without a layout of its own
/// inherits the caller's, and a caller laying cards side by side would then
/// lay the card's own content beside its heading — whose minimum width then
/// grows the surrounding scroll area past the window.
pub(super) fn tile(ui: &mut egui::Ui, size: egui::Vec2, add: impl FnOnce(&mut egui::Ui)) {
    let tokens = theme::StyleTokens::of(ui.ctx());
    let palette = theme::Palette::of(ui.ctx());
    let pad = theme::card_chrome(ui.ctx());
    let inner = (size - egui::vec2(pad, pad)).max(egui::vec2(40.0, 40.0));
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let mut outer = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    outer.set_clip_rect(rect);
    tokens.card_frame(&palette).show(&mut outer, |ui| {
        ui.set_min_size(inner);
        ui.set_max_size(inner);
        ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
        add(ui);
    });
}

/// The frame of a top bar: the panel colour with the margin the frameless
/// window's drag and buttons expect.
pub(super) fn bar_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::new()
        .fill(theme::panel_fill(ctx))
        .inner_margin(egui::Margin::symmetric(
            window_chrome::BAR_MARGIN.left,
            window_chrome::BAR_MARGIN.top,
        ))
}

/// The frame of a dedicated 32 px frameless title-bar strip (Cockpit, Canvas):
/// zero margin so the Windows 11 caption buttons sit flush at the top-right.
pub(super) fn chrome_bar_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::new()
        .fill(theme::panel_fill(ctx))
        .inner_margin(egui::Margin::ZERO)
}

/// The frameless window's bar: the empty space drags the window. Call first
/// in the bar, before any widget.
pub(super) fn bar_drag(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui) {
    if app.hide_title_bar && window_chrome::draws_window_buttons() {
        window_chrome::bar_interactions(app, ctx, ui);
    }
}

/// The frameless window's drag/double-click region for an explicit `bar_rect`
/// (zero-margin 32 px bars).
pub(super) fn bar_drag_rect(
    app: &mut AppShell,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    bar_rect: egui::Rect,
) {
    if app.hide_title_bar && window_chrome::draws_window_buttons() {
        window_chrome::bar_interactions_rect(app, ctx, ui, bar_rect);
    }
}

/// The frameless window's own buttons, flush in the top-right corner of a
/// 32 px zero-margin bar (Cockpit, Canvas).
pub(super) fn bar_window_buttons(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui) {
    if app.hide_title_bar && window_chrome::draws_window_buttons() {
        window_chrome::window_buttons(app, ctx, ui);
    }
}

/// Reserve room for the flush top-right caption buttons inside a taller
/// padded toolbar (Range HUD).
pub(super) fn bar_window_buttons_reserve(app: &AppShell, ui: &mut egui::Ui) {
    if app.hide_title_bar && window_chrome::draws_window_buttons() {
        ui.add_space(
            (window_chrome::CAPTION_BUTTONS_WIDTH - window_chrome::BAR_MARGIN.right as f32)
                .max(0.0),
        );
    }
}

/// Draw the frameless window's flush top-right caption buttons over a taller
/// padded toolbar (Range HUD).
pub(super) fn bar_window_buttons_area(app: &mut AppShell, ctx: &egui::Context) {
    if app.hide_title_bar && window_chrome::draws_window_buttons() {
        window_chrome::caption_buttons_area(app, ctx);
    }
}

/// macOS keeps its native traffic lights inside the bar.
pub(super) fn bar_leading_space(app: &AppShell, ui: &mut egui::Ui) {
    if app.hide_title_bar && cfg!(target_os = "macos") {
        ui.add_space(window_chrome::MACOS_TRAFFIC_LIGHTS);
    }
}

/// The layouts' central area: the page's frame, with Home drawn by `home`
/// and Settings and Help by the shell as they are in every layout.
pub(super) fn central(
    app: &mut AppShell,
    ctx: &egui::Context,
    state: &UiState,
    margin: egui::Margin,
    dock_room: i8,
    home: impl FnOnce(&mut AppShell, &mut egui::Ui, &UiState),
) {
    // Settings and Help bring their own section list and page layout: they
    // sit flush against the bar or rail, as Classic's pages do (the same
    // 8 px under the bar), instead of floating inside Home's margin. Only
    // the Canvas dock keeps its room at the bottom.
    let flush = matches!(app.page, ActivePage::Settings | ActivePage::Help);
    let margin = if flush {
        egui::Margin {
            left: 0,
            right: 0,
            top: 8,
            bottom: dock_room,
        }
    } else {
        margin
    };
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::Palette::of(ctx).surface)
                .inner_margin(margin),
        )
        .show(ctx, |ui| {
            if app.page == ActivePage::Home {
                home(app, ui, state);
            } else {
                app.show_page(ui, state);
            }
        });
}

/// The Trace warning, as the Classic bar shows it; a click opens Settings at
/// the Log Level.
pub(super) fn trace_warning(app: &mut AppShell, ctx: &egui::Context, ui: &mut egui::Ui, state: &UiState) {
    if !super::trace_logging_active(&app.ctx) {
        return;
    }
    let warn = theme::warn(ctx);
    let resp = ui
        .add(
            egui::Button::new(
                egui::RichText::new("\u{26A0} Trace Log")
                    .color(theme::on_status(ctx, warn))
                    .strong(),
            )
            .fill(warn)
            .corner_radius(theme::StyleTokens::of(ctx).pill_radius),
        )
        .on_hover_text(super::TRACE_WARNING_HOVER);
    if resp.clicked() {
        app.goto_page(ActivePage::Settings, state);
        if app.page == ActivePage::Settings {
            super::settings::show_log_level(app, ctx);
        }
    }
}

/// Open the Shot Replay window on the picked shot, or the newest.
pub(super) fn open_replays(app: &mut AppShell, ctx: &egui::Context, state: &UiState) {
    let list = entries(state);
    let target = selected_index(&list, &app.layout.selected)
        .and_then(|i| list[i].stored)
        .cloned();
    match target {
        Some(shot) => app.open_shot_replay(&shot, ctx),
        None => app.open_last_shot_replay(ctx),
    }
}

// ── Navigation ──────────────────────────────────────────────────────────

/// How the navigation entries are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NavStyle {
    /// Icon and label, stretched over the row (the Cockpit rail).
    Wide,
    /// Icon and label at their own width (the Canvas dock).
    Compact,
    /// The icon alone, the label on the hover (the collapsed rail).
    Icons,
}

/// Home, the driver's pages (Shot Replays, Alignment), Putting Cam,
/// Settings and Help: every one a page of the main window. Every click acts
/// through the shell's own methods.
pub(super) fn nav_items(
    app: &mut AppShell,
    _ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &UiState,
    style: NavStyle,
) {
    let item = |ui: &mut egui::Ui, icon: NavIcon, label: &str, selected: bool| match style {
        NavStyle::Icons => super::nav_icon_item(ui, icon, label, selected),
        NavStyle::Wide => nav_item(ui, icon, label, selected, true),
        NavStyle::Compact => nav_item(ui, icon, label, selected, false),
    };
    if item(ui, NavIcon::Home, "Home", app.page == ActivePage::Home).clicked() {
        app.goto_page(ActivePage::Home, state);
    }
    let pages = app.monitor_panel.embedded_pages();
    if pages.is_empty() {
        let cx = MonitorUiContext {
            ctx: &app.ctx,
            state,
        };
        app.monitor_panel
            .nav_toolbar(ui, &cx, style == NavStyle::Wide);
    }
    // The driver's pages are pages of the main window here; each has its
    // pop-out button on the page itself.
    for &page in pages {
        let target = ActivePage::of_embedded(page);
        let icon = match page {
            EmbeddedPage::Replays => NavIcon::Replay,
            EmbeddedPage::Alignment => NavIcon::Alignment,
        };
        if item(ui, icon, page.label(), app.page == target).clicked() {
            app.goto_page(target, state);
        }
    }
    if item(ui, NavIcon::Putting, "Putting Cam", app.page == ActivePage::Putting).clicked() {
        app.goto_page(ActivePage::Putting, state);
    }
    if item(ui, NavIcon::Settings, "Settings", app.page == ActivePage::Settings).clicked() {
        app.goto_page(ActivePage::Settings, state);
    }
    if item(ui, NavIcon::Help, "Help", app.page == ActivePage::Help).clicked() {
        app.goto_page(ActivePage::Help, state);
    }
}

// ── Pages inside the main window ────────────────────────────────────────

/// Where the last frame drew the page's pop-out button (tests click it).
pub(super) const POP_OUT_BUTTON: &str = "page_pop_out_button";

/// The pop-out button: two windows and an arrow, drawn in the text colour,
/// with the tooltip every layout shares.
fn pop_out_button(ui: &mut egui::Ui) -> egui::Response {
    let resp = ui.add(
        theme::toolbar_button("", None).min_size(egui::vec2(32.0, theme::TOOLBAR_HEIGHT)),
    );
    let color = ui.ctx().style().visuals.strong_text_color();
    let stroke = egui::Stroke::new(1.5_f32, color);
    let c = resp.rect.center();
    let back = egui::Rect::from_center_size(c + egui::vec2(-2.0, 2.0), egui::vec2(10.0, 9.0));
    let front = egui::Rect::from_center_size(c + egui::vec2(2.0, -2.0), egui::vec2(10.0, 9.0));
    let painter = ui.painter();
    painter.rect_stroke(back, 1.5, stroke, egui::StrokeKind::Inside);
    painter.rect_stroke(front, 1.5, stroke, egui::StrokeKind::Inside);
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::new(POP_OUT_BUTTON), resp.rect));
    resp.on_hover_text("Open in its own window")
}

/// What a page shows in the main window while its content is in a window of
/// its own. `true` when "Bring back" was pressed.
fn popped_out_placeholder(ui: &mut egui::Ui, what: &str) -> bool {
    let mut back = false;
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.label(format!("{what} is open in its own window."));
            ui.add_space(8.0);
            if ui
                .button("Bring back")
                .on_hover_text("Close the window and show it here again")
                .clicked()
            {
                back = true;
            }
            ui.add_space(24.0);
        });
    });
    back
}

/// Shot Replays, Alignment and Putting Cam as pages of the main window:
/// the page's header with the pop-out button, then the content (or the
/// placeholder while the content is in its own window). One live instance:
/// the content is drawn here or in the window, never both.
pub(super) fn embedded_page(app: &mut AppShell, ui: &mut egui::Ui, state: &UiState) {
    let embedded = app.page.embedded();
    let title = embedded.map_or("Putting Cam", EmbeddedPage::label);
    let popped_out = |app: &AppShell| match embedded {
        Some(page) => app.monitor_panel.embedded_popped_out(page),
        None => app.putting_popped_out,
    };
    let mut pop_out = false;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).strong().size(18.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !popped_out(app) && pop_out_button(ui).clicked() {
                pop_out = true;
            }
        });
    });
    ui.add_space(6.0);
    if pop_out {
        match embedded {
            Some(page) => app.monitor_panel.embedded_pop_out(ui.ctx(), page),
            None => app.pop_out_putting(ui.ctx()),
        }
    }
    if popped_out(app) {
        if popped_out_placeholder(ui, title) {
            match embedded {
                Some(_) => {
                    let cx = MonitorUiContext {
                        ctx: &app.ctx,
                        state,
                    };
                    app.monitor_panel.embedded_bring_back(&cx);
                }
                None => app.putting_popped_out = false,
            }
        }
        return;
    }
    match embedded {
        Some(page) => {
            app.embedded_drawn = true;
            let cx = MonitorUiContext {
                ctx: &app.ctx,
                state,
            };
            app.monitor_panel.draw_embedded(ui, &cx, page);
        }
        None => {
            // Entering the page starts the camera, as opening the window does.
            if !app.putting_page_seen {
                app.putting_page_seen = true;
                if !app.show_putting_window {
                    app.show_putting();
                }
            }
            let egui_ctx = ui.ctx().clone();
            super::putting_window::draw_content(
                &app.ctx,
                &app.putting_tracker,
                &mut app.putting_window_state,
                &egui_ctx,
                ui,
            );
        }
    }
}

// ── Hero telemetry ──────────────────────────────────────────────────────

/// How big the hero numbers are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeroSize {
    /// The Cockpit's left column.
    Hero,
    /// A Canvas Bento tile.
    Tile,
    /// The Range HUD: readable from the hitting position.
    Giant,
}

/// The two headline numbers of a shot: Carry and Total, or, for a shot the
/// unit measured without distances, Ball Speed and Club Speed. Only measured
/// values appear.
fn headline(shot: &ShotRecord) -> Vec<(&'static str, String, &'static str)> {
    let mut out = Vec::new();
    if let Some(c) = shot.carry.filter(|v| *v > 0.0) {
        out.push(("Carry", format!("{c:.0}"), "yd"));
        if let Some(t) = shot.total.filter(|v| *v > 0.0) {
            out.push(("Total", format!("{t:.0}"), "yd"));
        }
    } else {
        if shot.ball_speed > 0.0 {
            out.push(("Ball Speed", format!("{:.1}", shot.ball_speed), "mph"));
        }
        if shot.club_speed > 0.0 {
            out.push(("Club Speed", format!("{:.1}", shot.club_speed), "mph"));
        }
    }
    out
}

/// The shot's headline numbers at one of the sizes. Without a shot it says
/// so, in the same space.
pub(super) fn hero_telemetry(ui: &mut egui::Ui, shot: Option<&ShotRecord>, size: HeroSize) {
    let palette = theme::Palette::of(ui.ctx());
    let width = ui.available_width();
    let (big, small, label) = match size {
        HeroSize::Hero => ((width / 6.0).clamp(36.0, 64.0), 18.0, 14.0),
        HeroSize::Tile => ((width / 7.0).clamp(30.0, 52.0), 16.0, 13.0),
        HeroSize::Giant => ((width / 7.5).clamp(60.0, 170.0), 34.0, 22.0),
    };
    let Some(shot) = shot else {
        ui.label(
            egui::RichText::new("No shots yet -- connect and swing!")
                .color(palette.muted)
                .size(label + 2.0),
        );
        return;
    };
    let mut title = String::new();
    if !shot.club.is_empty() {
        title.push_str(&shot.club);
    }
    if shot.shot_number > 0 {
        if !title.is_empty() {
            title.push_str("  ");
        }
        title.push_str(&format!("Shot {}", shot.shot_number));
    }
    if !shot.result.is_empty() {
        if !title.is_empty() {
            title.push_str("  ·  ");
        }
        title.push_str(&shot.result);
    }
    if !title.is_empty() {
        ui.add(
            egui::Label::new(egui::RichText::new(title).color(palette.muted).size(label))
                .truncate(),
        );
    }
    let numbers = headline(shot);
    if numbers.is_empty() {
        ui.label(egui::RichText::new("--").size(big).color(palette.muted));
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = big * 0.5;
        for (i, (name, value, unit)) in numbers.iter().enumerate() {
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(*name).color(palette.muted).size(label));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let color = if i == 0 { palette.accent } else { palette.strong };
                    ui.label(egui::RichText::new(value).size(big).strong().color(color));
                    ui.label(egui::RichText::new(*unit).size(small).color(palette.muted));
                });
            });
        }
    });
}

/// Measured values as small tiles, `cols` to a row, at most `max`; the
/// headline numbers (Carry and Total) are not repeated. `value_size` is the
/// number's size.
pub(super) fn kpi_grid(
    ui: &mut egui::Ui,
    shot: Option<&ShotRecord>,
    cols: usize,
    max: usize,
    value_size: f32,
) {
    use crate::ui::shot_metrics::{tiles, MetricId};
    let Some(shot) = shot else { return };
    let headline_ids = if shot.carry.filter(|v| *v > 0.0).is_some() {
        [Some(MetricId::Carry), Some(MetricId::Total)]
    } else {
        [Some(MetricId::BallSpeed), Some(MetricId::ClubSpeed)]
    };
    let metrics: Vec<_> = tiles(shot)
        .into_iter()
        .filter(|m| !headline_ids.contains(&m.id))
        .take(max)
        .collect();
    let palette = theme::Palette::of(ui.ctx());
    let gap = 8.0;
    let cols = cols.max(1);
    let width = ((ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
    // One fixed rect per tile, and the card painted on that exact rect: a
    // frame drawn around content-sized minimums steps every tile of a row to
    // its own top and height (the content decides them), while these two make
    // a row a grid — same top, same height, at every window size. The height
    // leaves room for the label and the number's full galley, descenders
    // included, inside the card's margin.
    let height = value_size + 40.0;
    let frame = theme::card(ui).inner_margin(egui::Margin::symmetric(8, 5));
    for row in metrics.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for metric in row {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
                let inner = rect.shrink2(egui::vec2(8.0, 5.0));
                ui.painter().add(frame.paint(inner));
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(inner);
                child.add(
                    egui::Label::new(
                        egui::RichText::new(metric.label)
                            .color(palette.muted)
                            .size(12.0),
                    )
                    .truncate(),
                );
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(
                        egui::RichText::new(&metric.value)
                            .strong()
                            .size(value_size)
                            .color(palette.strong),
                    );
                    ui.label(
                        egui::RichText::new(metric.unit)
                            .color(palette.muted)
                            .size(12.0),
                    );
                });
            }
        });
        ui.add_space(gap);
    }
}

// ── Shot ticker ─────────────────────────────────────────────────────────

/// The one-line summary of a shot in the lists: the shot's label from
/// [`crate::ui::shot_metrics::list_labels`] — the same label the Shot Data
/// table's Shot column shows — then what tells the shots apart.
fn ticker_text(label: &str, shot: &ShotRecord) -> String {
    let mut parts = vec![label.to_string()];
    if !shot.club.is_empty() {
        parts.push(shot.club.clone());
    }
    if let Some(c) = shot.carry.filter(|v| *v > 0.0) {
        parts.push(format!("{c:.0} yd"));
    }
    if shot.ball_speed > 0.0 {
        parts.push(format!("{:.0} mph", shot.ball_speed));
    }
    parts.join("   ")
}

/// A compact feed of shots, one clickable row each: a click makes it the
/// shot every layout widget shows. `limit` caps the rows.
pub(super) fn shot_ticker(
    ui: &mut egui::Ui,
    entries: &[Entry<'_>],
    selected: Option<usize>,
    selection: &mut Option<String>,
    limit: usize,
) {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    if entries.is_empty() {
        ui.label(egui::RichText::new("No shots yet").color(palette.muted));
        return;
    }
    // The labels of the whole list, not only of the shown rows: two shots
    // sharing a number are told apart by their created time wherever they
    // sit in the list, as in the Shot Data table.
    let labels = crate::ui::shot_metrics::list_labels(
        &entries
            .iter()
            .map(|e| (e.shot.shot_number, e.stored.map(|s| s.created_at)))
            .collect::<Vec<_>>(),
    );
    for (i, entry) in entries.iter().take(limit).enumerate() {
        let is_selected = selected == Some(i);
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), egui::Sense::click());
        let (fill, fg) = if is_selected {
            (palette.accent, palette.on_accent)
        } else if resp.hovered() {
            (palette.hover, palette.button_text)
        } else if i % 2 == 0 {
            (palette.stripe, palette.text)
        } else {
            (egui::Color32::TRANSPARENT, palette.text)
        };
        ui.painter().rect_filled(rect, tokens.button_corner(), fill);
        let clipped = ui.painter().with_clip_rect(rect);
        clipped.text(
            rect.left_center() + egui::vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            ticker_text(&labels[i], entry.shot),
            egui::FontId::proportional(14.0),
            fg,
        );
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *selection = Some(entry.key.clone());
        }
    }
}

// ── Dispersion and trajectory ───────────────────────────────────────────

/// One plotted shot: sideways and forward distance, yards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DispersionPoint {
    pub lateral: f32,
    pub carry: f32,
    /// Index into the entries it came from.
    pub entry: usize,
}

/// The shots with a measured carry, as points. The sideways distance is the
/// unit's own side carry; a shot without one is placed by its start line
/// (the horizontal launch angle over its carry).
pub(super) fn dispersion_points(entries: &[Entry<'_>], limit: usize) -> Vec<DispersionPoint> {
    entries
        .iter()
        .take(limit)
        .enumerate()
        .filter_map(|(entry, e)| {
            let carry = e.shot.carry.filter(|c| *c > 0.0)? as f32;
            let lateral = e
                .shot
                .side_carry
                .map(|s| s as f32)
                .unwrap_or_else(|| carry * (e.shot.hla as f32).to_radians().tan());
            Some(DispersionPoint {
                lateral,
                carry,
                entry,
            })
        })
        .collect()
}

fn round_up(v: f32, step: f32) -> f32 {
    (v / step).ceil().max(1.0) * step
}

/// The top view of where the shots landed: a grid, the centre line, the
/// recent shots as dots, the picked one ringed and the newest in the accent.
pub(super) fn dispersion_plot(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    points: &[DispersionPoint],
    selected: Option<usize>,
) {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(size.max(egui::vec2(60.0, 60.0)), egui::Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, tokens.button_corner(), palette.surface);
    painter.rect_stroke(
        rect,
        tokens.button_corner(),
        tokens.card_stroke,
        egui::StrokeKind::Inside,
    );
    let max_carry = round_up(
        points.iter().map(|p| p.carry).fold(100.0, f32::max),
        50.0,
    );
    let max_side = round_up(
        points.iter().map(|p| p.lateral.abs()).fold(20.0, f32::max),
        10.0,
    );
    let plot = rect.shrink2(egui::vec2(24.0, 18.0));
    let at = |lateral: f32, carry: f32| {
        egui::pos2(
            plot.center().x + lateral / max_side * plot.width() / 2.0,
            plot.max.y - carry / max_carry * plot.height(),
        )
    };
    let grid = egui::Stroke::new(1.0_f32, palette.border.gamma_multiply(0.5));
    let mut yards = 50.0;
    while yards <= max_carry {
        let y = at(0.0, yards).y;
        painter.line_segment([egui::pos2(plot.min.x, y), egui::pos2(plot.max.x, y)], grid);
        painter.text(
            egui::pos2(rect.min.x + 4.0, y),
            egui::Align2::LEFT_CENTER,
            format!("{yards:.0}"),
            egui::FontId::proportional(11.0),
            palette.muted,
        );
        yards += 50.0;
    }
    for side in [-max_side, max_side] {
        let x = at(side, 0.0).x;
        painter.line_segment([egui::pos2(x, plot.min.y), egui::pos2(x, plot.max.y)], grid);
    }
    let axis = egui::Stroke::new(1.5_f32, palette.muted);
    painter.line_segment([at(0.0, 0.0), at(0.0, max_carry)], axis);
    painter.text(
        egui::pos2(plot.center().x, rect.max.y - 2.0),
        egui::Align2::CENTER_BOTTOM,
        format!("± {max_side:.0} yd"),
        egui::FontId::proportional(11.0),
        palette.muted,
    );
    // Oldest first, so the newest lies on top.
    for p in points.iter().rev() {
        let pos = at(p.lateral, p.carry);
        let newest = p.entry == 0;
        if selected == Some(p.entry) {
            painter.circle_stroke(pos, 9.0, egui::Stroke::new(2.0_f32, palette.strong));
        }
        painter.circle_filled(
            pos,
            if newest { 6.0 } else { 4.0 },
            if newest {
                palette.accent
            } else {
                palette.muted
            },
        );
    }
    if points.is_empty() {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "No measured carry yet",
            egui::FontId::proportional(14.0),
            palette.muted,
        );
    }
}

/// The side view of one shot's flight: the ground, the arc from the ball to
/// where it landed, and the apex. The apex is the unit's own when it
/// measured one, else the parabola the launch angle implies.
pub(super) fn trajectory_arc(ui: &mut egui::Ui, size: egui::Vec2, shot: Option<&ShotRecord>) {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(size.max(egui::vec2(60.0, 40.0)), egui::Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, tokens.button_corner(), palette.surface);
    painter.rect_stroke(
        rect,
        tokens.button_corner(),
        tokens.card_stroke,
        egui::StrokeKind::Inside,
    );
    let carry = shot.and_then(|s| s.carry).filter(|c| *c > 0.0);
    let (Some(shot), Some(carry)) = (shot, carry) else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "No flight data",
            egui::FontId::proportional(14.0),
            palette.muted,
        );
        return;
    };
    let carry = carry as f32;
    let apex = shot
        .apex
        .filter(|a| *a > 0.0)
        .map(|a| a as f32)
        .unwrap_or_else(|| (carry * (shot.vla as f32).to_radians().tan() / 4.0).max(1.0));
    let plot = rect.shrink2(egui::vec2(28.0, 28.0));
    let ground = plot.max.y;
    let scale_x = plot.width() / carry;
    let scale_y = plot.height() / apex;
    // One scale both ways would flatten a low shot to a line: the arc is a
    // picture of the shape, the labels carry the numbers.
    let points: Vec<egui::Pos2> = (0..=48)
        .map(|i| {
            let t = i as f32 / 48.0;
            egui::pos2(
                plot.min.x + t * carry * scale_x,
                ground - 4.0 * apex * t * (1.0 - t) * scale_y,
            )
        })
        .collect();
    painter.line_segment(
        [egui::pos2(plot.min.x, ground), egui::pos2(plot.max.x, ground)],
        egui::Stroke::new(1.5_f32, palette.border),
    );
    painter.add(egui::Shape::line(points, egui::Stroke::new(3.5_f32, palette.accent)));
    painter.circle_filled(egui::pos2(plot.min.x, ground), 5.0, palette.strong);
    painter.circle_filled(egui::pos2(plot.max.x, ground), 5.0, palette.strong);
    painter.text(
        egui::pos2(plot.center().x, plot.min.y - 6.0),
        egui::Align2::CENTER_BOTTOM,
        format!("Apex {apex:.0} yd"),
        egui::FontId::proportional(13.0),
        palette.muted,
    );
    painter.text(
        egui::pos2(plot.max.x, ground + 6.0),
        egui::Align2::RIGHT_TOP,
        format!("Carry {carry:.0} yd"),
        egui::FontId::proportional(13.0),
        palette.muted,
    );
}
