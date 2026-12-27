//! The areas the Last Shot window's arrangement engine places, drawn by one
//! set of functions: the window and the alternative layouts' Home both call
//! them. The Range HUD's big card and the layouts' dispersion plot keep their
//! one implementation in `ui::layouts`; these are the thin area wrappers
//! (what the area shows in a rectangle) and the shared dividers.
use super::layout::{self as layout, Resolved};
use crate::measurement::ShotRecord;
use crate::settings::LastShotArrangement;
use crate::state::UiState;
use crate::ui::layouts::{self, HeroSize};
use crate::ui::theme;
use eframe::egui;

#[cfg(test)]
thread_local! {
    /// cfg(test): the rectangles the last big stats draw allocated — the
    /// hero block and every tile — so the fill tests can measure them.
    static BIG_STATS_RECTS: std::cell::RefCell<Vec<egui::Rect>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// cfg(test): the rectangles of the last big stats draw.
#[cfg(test)]
pub(in crate::ui) fn last_big_stats_rects() -> Vec<egui::Rect> {
    BIG_STATS_RECTS.with(|r| r.borrow().clone())
}

/// The room one row of metric tiles needs under the heroes.
const TILE_ROW_MIN_H: f32 = 56.0;
/// The smallest the hero block shrinks to in a short area.
const MIN_HERO_H: f32 = 56.0;

/// The big stats area, drawn from the layout's own Values list — the very
/// list the Values area next to it picks: the "Big"-marked values as the
/// hero numbers on top (with none marked, the first two of the list stand
/// in) and the rest as tiles below. The numbers grow with the rectangle (the
/// hero at a column's width, the giant at a stage's); the tiles take as many
/// columns as the width holds and share the height left after the heroes, so
/// the area is filled to its bottom instead of leaving an empty band. A value
/// the shot lacks is left out while the auto-hide-empty option is on and
/// stays as a dash when it is off; unticked values never draw.
pub fn big_stats(
    ui: &mut egui::Ui,
    shot: Option<&ShotRecord>,
    rect: egui::Rect,
    layout: &crate::settings::LastShotLayout,
    hide_empty: bool,
) {
    use crate::ui::shot_metrics::{label_of, tiles};
    let tiles = shot.map(tiles).unwrap_or_default();
    let width = rect.width();
    let size = if width >= 700.0 && rect.height() >= 300.0 {
        HeroSize::Giant
    } else if width >= 420.0 {
        HeroSize::Hero
    } else {
        HeroSize::Tile
    };
    let (heroes, rest) = layouts::big_stats_groups(layout, &tiles, hide_empty);
    let Some(shot) = shot else {
        ui.weak("No shots yet -- connect and swing!");
        return;
    };
    let nominal_h: f32 = match size {
        HeroSize::Giant => 230.0,
        HeroSize::Hero => 120.0,
        HeroSize::Tile => 100.0,
    };
    // The tiles keep one row (the smallest tile plus the gaps) in a short
    // area; the hero block gives way, never the tiles past the area's edge.
    let hero_h = if rest.is_empty() {
        nominal_h
    } else {
        nominal_h.min((rect.height() - 6.0 - TILE_ROW_MIN_H).max(MIN_HERO_H))
    };
    let inner_w = (width - 12.0).max(40.0);
    let (hero_rect, _) = ui.allocate_exact_size(egui::vec2(inner_w, hero_h), egui::Sense::hover());
    let mut hero_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(hero_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    layouts::hero_numbers(&mut hero_ui, shot, &heroes, &tiles, size);
    #[cfg(test)]
    BIG_STATS_RECTS.with(|r| r.borrow_mut().clear());
    #[cfg(test)]
    BIG_STATS_RECTS.with(|r| r.borrow_mut().push(hero_rect));
    if rest.is_empty() {
        return;
    }
    // The tiles fill the height left after the heroes; kpi_tiles picks the
    // one equal width from the widest tile and the rows that follow from it.
    let remaining = (rect.height() - hero_h - 6.0).max(0.0);
    let value_size = if size == HeroSize::Giant { 30.0 } else { 20.0 };
    let items: Vec<(&str, String, String)> = rest
        .iter()
        .map(|id| {
            tiles
                .iter()
                .find(|t| t.id == Some(*id))
                .map(|m| (label_of(*id), m.value.clone(), m.unit.to_string()))
                .unwrap_or_else(|| (label_of(*id), "--".into(), String::new()))
        })
        .collect();
    let borrowed: Vec<(&str, &str, &str)> = items
        .iter()
        .map(|(l, v, u)| (*l, v.as_str(), u.as_str()))
        .collect();
    let rects = layouts::kpi_tiles(ui, &borrowed, value_size, remaining);
    #[cfg(test)]
    BIG_STATS_RECTS.with(|r| r.borrow_mut().extend(rects));
    #[cfg(not(test))]
    drop(rects);
}

/// The shots' landing grid: the recent shots as dots, the shown one ringed.
/// `key` is the shown shot's store key (or live key); without one the newest
/// is ringed.
pub fn distribution(ui: &mut egui::Ui, ui_state: &UiState, key: Option<&str>, rect: egui::Rect) {
    let list = layouts::entries(ui_state);
    let selected = key
        .and_then(|k| list.iter().position(|e| e.key == k))
        .or(if list.is_empty() { None } else { Some(0) });
    let points = layouts::dispersion_points(&list, 30);
    layouts::dispersion_plot(ui, rect.size(), &points, selected);
}

/// The dividers between the resolved slots: a hairline in the gap, the
/// accent bar under the pointer or mid-drag. A drag holds its ratio in
/// `pending` and `commit` gets the final one on release. `region` is the
/// rectangle the ratios are measured in; `base` the ratios in force.
pub fn dividers(
    ui: &mut egui::Ui,
    resolved: &Resolved,
    region: egui::Rect,
    id: egui::Id,
    pending: &mut Option<[f32; 2]>,
    base: [f32; 2],
    commit: impl FnOnce([f32; 2]),
) {
    let palette = theme::Palette::of(ui.ctx());
    let mut commit = Some(commit);
    for (index, divider) in resolved.dividers.iter().enumerate() {
        let Some(rect) = (*divider).filter(|r| r.is_finite() && r.is_positive()) else {
            continue;
        };
        // The whole band is the grab zone; what is drawn is a hairline, and
        // only under the pointer or mid-drag does it become the accent bar.
        let response = ui.interact(
            rect,
            id.with((resolved.arrangement, index)),
            egui::Sense::drag(),
        );
        let vertical = rect.height() > rect.width();
        let live = response.hovered() || response.dragged();
        let thickness = if live { 3.0 } else { 1.0 };
        let color = if live {
            palette.accent
        } else {
            palette
                .muted
                .linear_multiply(if theme::is_dark(ui.ctx()) { 0.45 } else { 0.30 })
        };
        let line = if vertical {
            egui::Rect::from_center_size(rect.center(), egui::vec2(thickness, rect.height()))
        } else {
            egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width(), thickness))
        };
        ui.painter()
            .rect_filled(line, egui::CornerRadius::same(1), color);
        if response.dragged() {
            let pointer = ui
                .input(|i| i.pointer.interact_pos())
                .unwrap_or(rect.center());
            let mut held = pending.unwrap_or(base);
            let (start, len, pos) = if vertical {
                (region.min.x, region.width(), pointer.x)
            } else {
                (region.min.y, region.height(), pointer.y)
            };
            // Columns/Rows hold their second split as a fraction of what is
            // left after the first cut; the other arrangements as a fraction
            // of the whole region.
            let ratio = if index == 1
                && matches!(
                    resolved.arrangement,
                    LastShotArrangement::Columns | LastShotArrangement::Rows
                ) {
                layout::second_split_fraction(start, len, held[0], pos)
            } else {
                (pos - start) / len
            };
            held[index] = crate::settings::LastShotLayout::clamp_split(ratio);
            *pending = Some(held);
        }
        if response.drag_stopped() {
            if let Some(held) = pending.take() {
                if let Some(commit) = commit.take() {
                    commit(held);
                }
            }
        }
    }
}
