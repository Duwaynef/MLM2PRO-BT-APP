//! The areas the Last Shot window's arrangement engine places, drawn by one
//! set of functions: the window and the alternative layouts' Home both call
//! them. The Range HUD's big card and the layouts' dispersion plot keep their
//! one implementation in `ui::layouts`; these are the thin area wrappers
//! (what the area shows in a rectangle) and the shared dividers.
use super::layout::Resolved;
use crate::measurement::ShotRecord;
use crate::state::UiState;
use crate::ui::layouts::{self, HeroSize};
use crate::ui::theme;
use eframe::egui;

/// The big carry / total numbers with the other values as tiles. The numbers
/// grow with the rectangle (the hero at a column's width, the giant at a
/// stage's) and the tiles take as many columns as the width holds; what does
/// not fit scrolls, so no number shrinks below readable.
pub fn big_stats(ui: &mut egui::Ui, shot: Option<&ShotRecord>, rect: egui::Rect) {
    let width = rect.width();
    let size = if width >= 700.0 && rect.height() >= 300.0 {
        HeroSize::Giant
    } else if width >= 420.0 {
        HeroSize::Hero
    } else {
        HeroSize::Tile
    };
    let cols = ((width / 150.0).floor() as usize).clamp(2, 6);
    let value_size = if size == HeroSize::Giant { 30.0 } else { 20.0 };
    egui::ScrollArea::vertical()
        .id_salt("ls_big_stats")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width((width - 12.0).max(40.0));
            layouts::hero_telemetry(ui, shot, size);
            ui.add_space(6.0);
            layouts::kpi_grid(ui, shot, cols, 9, value_size);
        });
}

/// The shots' landing grid: the recent shots as dots, the shown one ringed.
/// `key` is the shown shot's store key (or live key); without one the newest
/// is ringed.
pub fn distribution(
    ui: &mut egui::Ui,
    ui_state: &UiState,
    key: Option<&str>,
    rect: egui::Rect,
) {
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
            let ratio = if vertical {
                (pointer.x - region.min.x) / region.width()
            } else {
                (pointer.y - region.min.y) / region.height()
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
