//! The Last Shot window's Customize panel: the arrangement thumbnails, the
//! place of each area, the value list with its order and size, the
//! missing-value option, Reset to default and Done. Changes apply at once
//! (the window behind the panel is the preview) except a reorder, which is
//! written when the drag ends. The panel keeps its own width; nothing inside
//! it may widen it.
use crate::settings::{LastShotArea, LastShotArrangement, LastShotLayout};
use crate::state::SharedContext;
use crate::ui::theme;
use eframe::egui;

/// The panel's fixed width.
pub const PANEL_W: f32 = 340.0;

/// Which arrangement the panel edits: the Last Shot window's, or the Home of
/// one of the alternative layouts (each has its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    LastShotWindow,
    Home(crate::settings::UiLayout),
}

impl Target {
    /// The layout in the settings.
    pub fn read(self, s: &crate::settings::AppSettings) -> LastShotLayout {
        match self {
            Self::LastShotWindow => s.video.last_shot_layout.clone(),
            Self::Home(layout) => Self::home_ref(&s.home_panels, layout).clone(),
        }
    }

    fn home_ref(
        h: &crate::settings::HomePanelsSettings,
        layout: crate::settings::UiLayout,
    ) -> &LastShotLayout {
        use crate::settings::UiLayout;
        match layout {
            UiLayout::Canvas => &h.canvas_home,
            UiLayout::RangeHud => &h.range_hud_home,
            _ => &h.cockpit_home,
        }
    }

    /// Store `layout`.
    pub fn write(self, s: &mut crate::settings::AppSettings, layout: LastShotLayout) {
        use crate::settings::UiLayout;
        match self {
            Self::LastShotWindow => s.video.last_shot_layout = layout,
            Self::Home(UiLayout::Canvas) => s.home_panels.canvas_home = layout,
            Self::Home(UiLayout::RangeHud) => s.home_panels.range_hud_home = layout,
            Self::Home(_) => s.home_panels.cockpit_home = layout,
        }
    }

    /// What "Reset to default" goes back to.
    pub fn default_layout(self) -> LastShotLayout {
        use crate::settings::UiLayout;
        match self {
            Self::LastShotWindow => LastShotLayout::default(),
            Self::Home(UiLayout::Canvas) => LastShotLayout::canvas_home(),
            Self::Home(UiLayout::RangeHud) => LastShotLayout::range_hud_home(),
            Self::Home(_) => LastShotLayout::cockpit_home(),
        }
    }

    /// The areas a place can hold. The Home has no video area: its videos
    /// are the Shot Replays page's.
    fn areas(self) -> &'static [LastShotArea] {
        const ALL: [LastShotArea; 6] = [
            LastShotArea::Values,
            LastShotArea::Drawings,
            LastShotArea::Video,
            LastShotArea::Optimizer,
            LastShotArea::DistributionGrid,
            LastShotArea::BigStats,
        ];
        match self {
            Self::LastShotWindow => &ALL,
            Self::Home(_) => &[
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Optimizer,
                LastShotArea::DistributionGrid,
                LastShotArea::BigStats,
            ],
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Each arrangement thumbnail's rect from the last Customize panel draw.
    static THUMB_RECTS: std::cell::RefCell<Vec<(LastShotArrangement, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub fn last_thumb_rects() -> Vec<(LastShotArrangement, egui::Rect)> {
    THUMB_RECTS.with(|r| r.borrow().clone())
}

fn area_name(area: LastShotArea) -> &'static str {
    match area {
        LastShotArea::Values => "Values",
        LastShotArea::Drawings => "Drawings",
        LastShotArea::Video => "Video",
        LastShotArea::Optimizer => "Optimizer",
        LastShotArea::DistributionGrid => "Distribution grid",
        LastShotArea::BigStats => "Big stats",
    }
}

/// One arrangement thumbnail: a fixed schematic of the shape — never the
/// saved ratios, which belong to another arrangement — with the area that
/// sits in each slot named by a short mark and the full names on hover.
fn thumbnail(
    ui: &mut egui::Ui,
    arrangement: LastShotArrangement,
    places: [LastShotArea; 4],
    selected: bool,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(74.0, 48.0), egui::Sense::hover());
    #[cfg(test)]
    THUMB_RECTS.with(|r| r.borrow_mut().push((arrangement, rect)));
    let response = ui.interact(
        rect,
        egui::Id::new(("ls_thumb", arrangement)),
        egui::Sense::click(),
    );
    let palette = theme::Palette::of(ui.ctx());
    let painter = ui.painter();
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(6),
        if selected {
            egui::Stroke::new(2.0_f32, palette.accent)
        } else {
            theme::tile_stroke(&palette)
        },
        egui::StrokeKind::Middle,
    );
    let inner = rect.shrink(5.0);
    let mark = |slot: usize| -> &'static str {
        match places[slot] {
            LastShotArea::Values => "V",
            LastShotArea::Drawings => "D",
            LastShotArea::Video => "Vid",
            LastShotArea::Optimizer => "Opt",
            LastShotArea::DistributionGrid => "Grid",
            LastShotArea::BigStats => "Big",
        }
    };
    let bar = |slot: usize, r: egui::Rect| {
        let fill = match places[slot] {
            LastShotArea::Values => palette.accent.linear_multiply(0.40),
            LastShotArea::Drawings => palette.accent.linear_multiply(0.20),
            LastShotArea::Video => palette.muted.linear_multiply(0.30),
            LastShotArea::Optimizer => palette.accent.linear_multiply(0.10),
            LastShotArea::DistributionGrid => palette.muted.linear_multiply(0.20),
            LastShotArea::BigStats => palette.accent.linear_multiply(0.30),
        };
        painter.rect_filled(r, egui::CornerRadius::same(2), fill);
        if r.width() >= 12.0 && r.height() >= 10.0 {
            painter.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                mark(slot),
                egui::FontId::proportional(8.0),
                palette.strong,
            );
        }
    };
    // The fixed schematics: three equal bands, or a large band with two
    // stacked beside it, or four quadrants.
    let split3 = |a: egui::Rect, vertical: bool| -> [egui::Rect; 3] {
        let gap = 2.0;
        let each = if vertical {
            (a.width() - gap * 2.0) / 3.0
        } else {
            (a.height() - gap * 2.0) / 3.0
        };
        let mut out = [egui::Rect::ZERO; 3];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = if vertical {
                egui::Rect::from_min_size(
                    egui::pos2(a.min.x + i as f32 * (each + gap), a.min.y),
                    egui::vec2(each, a.height()),
                )
            } else {
                egui::Rect::from_min_size(
                    egui::pos2(a.min.x, a.min.y + i as f32 * (each + gap)),
                    egui::vec2(a.width(), each),
                )
            };
        }
        out
    };
    match arrangement {
        LastShotArrangement::Auto => {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Auto",
                egui::FontId::proportional(10.0),
                palette.strong,
            );
        }
        LastShotArrangement::Columns | LastShotArrangement::Rows => {
            let vertical = arrangement == LastShotArrangement::Columns;
            let bands = split3(inner, vertical);
            for (slot, r) in bands.iter().enumerate() {
                bar(slot, *r);
            }
        }
        LastShotArrangement::LargeLeft | LastShotArrangement::LargeRight => {
            let left_first = arrangement == LastShotArrangement::LargeLeft;
            let wide = (inner.width() * 0.62).max(20.0);
            let large = if left_first {
                egui::Rect::from_min_size(inner.min, egui::vec2(wide, inner.height()))
            } else {
                egui::Rect::from_min_max(egui::pos2(inner.max.x - wide, inner.min.y), inner.max)
            };
            bar(0, large);
            let x0 = if left_first {
                inner.min.x + wide + 2.0
            } else {
                inner.min.x
            };
            let w = inner.width() - wide - 2.0;
            let h = (inner.height() - 2.0) / 2.0;
            bar(
                1,
                egui::Rect::from_min_size(egui::pos2(x0, inner.min.y), egui::vec2(w, h)),
            );
            bar(
                2,
                egui::Rect::from_min_size(egui::pos2(x0, inner.min.y + h + 2.0), egui::vec2(w, h)),
            );
        }
        LastShotArrangement::LargeTop | LastShotArrangement::LargeBottom => {
            let top_first = arrangement == LastShotArrangement::LargeTop;
            let high = (inner.height() * 0.62).max(16.0);
            let large = if top_first {
                egui::Rect::from_min_size(inner.min, egui::vec2(inner.width(), high))
            } else {
                egui::Rect::from_min_max(egui::pos2(inner.min.x, inner.max.y - high), inner.max)
            };
            bar(0, large);
            let y0 = if top_first {
                inner.min.y + high + 2.0
            } else {
                inner.min.y
            };
            let h = inner.height() - high - 2.0;
            let w = (inner.width() - 2.0) / 2.0;
            bar(
                1,
                egui::Rect::from_min_size(egui::pos2(inner.min.x, y0), egui::vec2(w, h)),
            );
            bar(
                2,
                egui::Rect::from_min_size(egui::pos2(inner.min.x + w + 2.0, y0), egui::vec2(w, h)),
            );
        }
        LastShotArrangement::TwoByTwo => {
            let w = (inner.width() - 2.0) / 2.0;
            let h = (inner.height() - 2.0) / 2.0;
            for (slot, pos) in [
                egui::pos2(inner.min.x, inner.min.y),
                egui::pos2(inner.min.x + w + 2.0, inner.min.y),
                egui::pos2(inner.min.x, inner.min.y + h + 2.0),
                egui::pos2(inner.min.x + w + 2.0, inner.min.y + h + 2.0),
            ]
            .into_iter()
            .enumerate()
            {
                bar(slot, egui::Rect::from_min_size(pos, egui::vec2(w, h)));
            }
        }
    }
    let hover = match arrangement {
        LastShotArrangement::Auto => {
            "Automatic — picks from the window's shape and the numbers it can show".to_string()
        }
        LastShotArrangement::Columns => "Columns — the three areas side by side".to_string(),
        LastShotArrangement::Rows => "Rows — the three areas stacked".to_string(),
        LastShotArrangement::LargeLeft => {
            "Large left — the large area left, two stacked right".to_string()
        }
        LastShotArrangement::LargeRight => {
            "Large right — two stacked left, the large area right".to_string()
        }
        LastShotArrangement::LargeTop => "Large top — the large area on top, two below".to_string(),
        LastShotArrangement::LargeBottom => {
            "Large bottom — two on top, the large area below".to_string()
        }
        LastShotArrangement::TwoByTwo => {
            "2 by 2 grid — with the optimizer off it shows three quadrants".to_string()
        }
    };
    response.on_hover_text(hover).clicked()
}

/// The panel. `reorder` carries a drag in progress across frames; the layout
/// is read from `layout` and written through `ctx`. Returns true when Done
/// was pressed.
pub fn panel(
    ui: &mut egui::Ui,
    ctx: &SharedContext,
    layout: &LastShotLayout,
    reorder: &mut Option<usize>,
    resolved: LastShotArrangement,
    target: Target,
) -> bool {
    let mut close = false;
    let mut changed: Option<LastShotLayout> = None;
    #[cfg(test)]
    THUMB_RECTS.with(|r| r.borrow_mut().clear());
    // The frame around this has its own margin: PANEL_W here would push the
    // right column past the window's edge.
    ui.set_width(ui.available_width());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Customize").strong().size(15.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Done").clicked() {
                close = true;
            }
        });
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("ls_customize")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            // The estimated flight line's switch: the same setting is the
            // phone page's row.
            let mut flight_line = ctx.get_settings().video.last_shot_flight_line;
            crate::ui::metric_picker::row(ui, |ui| {
                if ui
                    .checkbox(&mut flight_line, "Estimated Flight Line")
                    .on_hover_text(
                        "Draw the ball flight line in the Last Shot window's drawings: \
                         the path the unit measured when the shot carries one, otherwise \
                         a dashed estimate from the ball along the launch direction, \
                         bending to the side the spin axis points at. The estimate is \
                         named here, never on the drawing; with it off the drawings show \
                         only what was measured.",
                    )
                    .changed()
                {
                    ctx.update_settings(|s| s.video.last_shot_flight_line = flight_line);
                }
            });
            ui.add_space(6.0);
            ui.weak("Arrangement");
            ui.add_space(2.0);
            let mut picked = None;
            let all = [
                LastShotArrangement::Auto,
                LastShotArrangement::Columns,
                LastShotArrangement::Rows,
                LastShotArrangement::LargeLeft,
                LastShotArrangement::LargeRight,
                LastShotArrangement::LargeTop,
                LastShotArrangement::LargeBottom,
                LastShotArrangement::TwoByTwo,
            ];
            // Four per row, so the value list below stays in reach without
            // scrolling the panel.
            for row in all.chunks(4) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for arrangement in row {
                        if thumbnail(
                            ui,
                            *arrangement,
                            layout.places,
                            layout.arrangement == *arrangement,
                        ) {
                            picked = Some(*arrangement);
                        }
                    }
                });
            }
            if let Some(arrangement) = picked {
                let mut updated = layout.clone();
                if arrangement != layout.arrangement {
                    updated.splits = crate::settings::LAST_SHOT_DEFAULT_SPLITS;
                }
                updated.arrangement = arrangement;
                changed = Some(updated);
            }
            ui.add_space(6.0);
            ui.weak("Place of each area");
            // The places the resolved arrangement shows: Auto resolves with
            // the window's shape, so a four-area Auto shows all four places
            // and never hides one that still has an effect.
            let slots = super::layout::slot_count(resolved);
            for slot in 0..slots {
                ui.push_id(("ls_place_row", slot), |ui| {
                    crate::ui::metric_picker::row(ui, |ui| {
                        ui.label(egui::RichText::new(format!("Area {}", slot + 1)).size(12.0));
                        let current = area_name(layout.places[slot]);
                        egui::ComboBox::from_id_salt(("ls_place", slot))
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                for &area in target.areas() {
                                    if ui.button(area_name(area)).clicked()
                                        && area != layout.places[slot]
                                    {
                                        // An area placed elsewhere swaps places with
                                        // this one; one that is off takes the slot and
                                        // the area that was there goes off.
                                        let mut updated = layout.clone();
                                        match updated.places.iter().position(|p| *p == area) {
                                            Some(other) => updated.places.swap(slot, other),
                                            None => updated.places[slot] = area,
                                        }
                                        changed = Some(updated);
                                    }
                                }
                            });
                    })
                });
            }
            ui.add_space(6.0);
            ui.weak("Values — Drag a row or use the arrows to reorder");
            crate::ui::metric_picker::value_rows(ui, layout, reorder, &mut changed);
            ui.add_space(6.0);
            ui.push_id("ls_keep", |ui| {
                crate::ui::metric_picker::row(ui, |ui| {
                    let mut keep = layout.keep_missing;
                    let changed_keep = ui
                        .checkbox(&mut keep, "Keep a place for missing values")
                        .changed();
                    if changed_keep && keep != layout.keep_missing {
                        let mut updated = layout.clone();
                        updated.keep_missing = keep;
                        changed = Some(updated);
                    }
                })
            });
            ui.add_space(6.0);
            crate::ui::metric_picker::row(ui, |ui| {
                if ui.button("Reset to default").clicked() {
                    changed = Some(target.default_layout());
                }
            });
        });
    if let Some(updated) = changed {
        ctx.update_settings(|s| target.write(s, updated));
    }
    close
}
