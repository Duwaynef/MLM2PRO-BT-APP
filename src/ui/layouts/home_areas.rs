//! The Home of Cockpit, Canvas and Range HUD: the Last Shot window's
//! arrangement engine on the page, with an arrangement of its own per layout
//! (`HomePanels.CockpitHome` / `CanvasHome` / `RangeHudHome`) and the same
//! Customize panel, bound to that setting. The areas are the window's:
//! values, drawings, optimizer, the distribution grid and the big stats, drawn
//! by the same functions; the Home has no video area (the videos are the Shot
//! Replays page's).

use super::*;
use crate::settings::{LastShotArea, UiLayout};
use crate::ui::last_shot_window::{areas, cards, customize, drawings, layout as engine, optimizer};

#[cfg(test)]
thread_local! {
    /// cfg(test): the areas the last Home draw placed, with their rectangles.
    static HOME_AREAS: std::cell::RefCell<Vec<(LastShotArea, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// cfg(test): the areas of the last Home draw.
#[cfg(test)]
pub(in crate::ui) fn last_home_areas() -> Vec<(LastShotArea, egui::Rect)> {
    HOME_AREAS.with(|a| a.borrow().clone())
}

/// What a layout's Home keeps besides the arrangement.
pub(super) struct HomeOpts {
    /// The title row's text; `None` for no title (the Range HUD).
    pub title: Option<&'static str>,
    /// The height of the shot ticker under the areas; `None` for none.
    pub ticker_height: Option<f32>,
    /// A button in the title row that opens the Shot Replays page.
    pub replays_button: bool,
}

/// Paint a card of the active style exactly on `rect` and return the room
/// inside it for the content: a frame paints its margin and stroke outside
/// the rectangle it is given, so the content rectangle is the card's inset.
fn paint_card(ui: &mut egui::Ui, rect: egui::Rect) -> egui::Rect {
    const PAD: i8 = 8;
    let stroke = theme::StyleTokens::of(ui.ctx()).card_stroke.width;
    let inner = rect.shrink(f32::from(PAD) + stroke);
    let frame = theme::card(ui).inner_margin(egui::Margin::same(PAD));
    ui.painter().add(frame.paint(inner));
    inner
}

/// Draw the Home page of `layout` in `ui`.
pub(super) fn show(
    app: &mut AppShell,
    ui: &mut egui::Ui,
    state: &UiState,
    layout: UiLayout,
    opts: HomeOpts,
) {
    let target = customize::Target::Home(layout);
    let cfg = target.read(&state.settings);
    let palette = theme::Palette::of(ui.ctx());
    // The unstable-link warning leads the page, full width, dismissed as on
    // Classic's cards.
    if let Some(warning) = &state.link_warning {
        super::super::home::render_link_warning(ui, &app.ctx, warning);
        ui.add_space(6.0);
    }
    let list = entries(state);
    let selected = selected_index(&list, &app.layout.selected);
    let shot = selected.map(|i| list[i].shot);
    let stored = selected.and_then(|i| list[i].stored);
    let key = selected.map(|i| list[i].key.clone());

    // The title row: the page's name, Open Shot Replays, Customize.
    let mut open_replays_clicked = false;
    ui.horizontal(|ui| {
        if let Some(title) = opts.title {
            ui.label(egui::RichText::new(title).strong().size(18.0));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("Customize")
                .on_hover_text("Choose the areas, their places and the values of this Home")
                .clicked()
            {
                app.layout.home_customize = !app.layout.home_customize;
            }
            if opts.replays_button {
                let enabled = stored.is_some() || !list.is_empty();
                open_replays_clicked = ui
                    .add_enabled(
                        enabled,
                        egui::Button::new(egui::RichText::new("Open Shot Replays").strong()),
                    )
                    .on_hover_text("Watch this shot's videos on the Shot Replays page")
                    .clicked();
            }
        });
    });
    if open_replays_clicked {
        open_replays(app, ui.ctx(), state);
    }
    ui.add_space(4.0);

    let body = ui.available_rect_before_wrap();
    let (main, panel) = if app.layout.home_customize {
        let panel_x = (body.max.x - customize::PANEL_W).max(body.min.x + 150.0);
        let main_right = (panel_x - 12.0).max(body.min.x + 60.0);
        (
            egui::Rect::from_min_max(body.min, egui::pos2(main_right, body.max.y)),
            Some(egui::Rect::from_min_max(
                egui::pos2(panel_x, body.min.y),
                body.max,
            )),
        )
    } else {
        (body, None)
    };
    // The ticker takes its strip off the bottom of the main part.
    let (areas_rect, ticker_rect) = match opts.ticker_height {
        Some(h) if main.height() > h + 160.0 => (
            egui::Rect::from_min_max(main.min, egui::pos2(main.max.x, main.max.y - h - 8.0)),
            Some(egui::Rect::from_min_max(
                egui::pos2(main.min.x, main.max.y - h),
                main.max,
            )),
        ),
        _ => (main, None),
    };

    let drawings_count = shot.map(drawings::drawing_count).unwrap_or(0);
    // The optimizer needs a stored shot (its club and session); it shows
    // only where a visible area holds it (the engine gates the slot count).
    let optimizer_present = stored.is_some() && cfg.places.contains(&LastShotArea::Optimizer);
    let splits = app.layout.home_pending_splits.unwrap_or(cfg.splits);
    let resolved = engine::resolve(
        areas_rect,
        &cfg,
        false,
        drawings_count,
        optimizer_present,
        splits,
    );
    #[cfg(test)]
    HOME_AREAS.with(|a| a.borrow_mut().clear());
    let tiles = shot.map(crate::ui::shot_metrics::tiles).unwrap_or_default();
    for slot in 0..4 {
        let Some(rect) = resolved.slots[slot].filter(|r| r.is_finite() && r.is_positive()) else {
            continue;
        };
        let area = cfg.places[slot];
        #[cfg(test)]
        HOME_AREAS.with(|a| a.borrow_mut().push((area, rect)));
        // Each area on a card of the active style, its content inside.
        let inner = paint_card(ui, rect);
        if !(inner.is_finite() && inner.is_positive()) {
            continue;
        }
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(inner.intersect(ui.clip_rect()));
        match area {
            LastShotArea::Values => {
                if tiles.is_empty() {
                    child.weak("No measured values for this shot.");
                } else {
                    cards::render(&mut child, &cfg, &tiles);
                }
            }
            LastShotArea::Drawings => {
                if let Some(s) = shot.filter(|_| drawings_count > 0) {
                    drawings::render_area(
                        &mut child,
                        s,
                        inner,
                        state.settings.video.last_shot_flight_line,
                    );
                }
            }
            LastShotArea::Optimizer => {
                if let Some(stored) = stored {
                    optimizer::render_area(
                        &mut child,
                        state,
                        stored,
                        &mut app.layout.optimizer_mode,
                    );
                }
            }
            LastShotArea::DistributionGrid => {
                areas::distribution(&mut child, state, key.as_deref(), inner);
            }
            LastShotArea::BigStats => areas::big_stats(
                &mut child,
                shot,
                inner,
                &cfg,
                state.settings.home_panels.auto_hide_empty,
            ),
            // The Home has no video area: a place left holding one is empty.
            LastShotArea::Video => {}
        }
    }
    areas::dividers(
        ui,
        &resolved,
        areas_rect,
        egui::Id::new(("home_divider", layout)),
        &mut app.layout.home_pending_splits,
        splits,
        |held| {
            app.ctx.update_settings(|s| {
                let mut updated = target.read(s);
                updated.splits = held;
                target.write(s, updated);
            })
        },
    );

    if let Some(rect) = ticker_rect {
        let inner = paint_card(ui, rect);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(inner.intersect(ui.clip_rect()));
        child.label(egui::RichText::new("Shot Ticker").strong().size(14.0));
        egui::ScrollArea::vertical()
            .id_salt(("home_ticker", layout))
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                shot_ticker(
                    ui,
                    &list,
                    selected,
                    &mut app.layout.selected,
                    40,
                    state.settings.home_panels.show_date,
                );
            });
    }

    if let Some(panel_rect) = panel {
        let frame = egui::Frame::new()
            .fill(palette.card)
            .inner_margin(egui::Margin::same(6));
        let mut panel_child = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect));
        let mut close = false;
        frame.show(&mut panel_child, |ui| {
            close = customize::panel(
                ui,
                &app.ctx,
                &cfg,
                &mut app.layout.home_reorder,
                resolved.arrangement,
                target,
            );
        });
        if close {
            app.layout.home_customize = false;
        }
    }
    // The page fills its rectangle; nothing below it to flow.
    ui.allocate_rect(body, egui::Sense::hover());
}
