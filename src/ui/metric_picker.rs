//! The value picker the Last Shot window's Customize panel uses, and that
//! the Home page's panel and table reuse (round 5, item D): one list of every
//! metric with a checkbox, a drag handle and up/down buttons to reorder and a
//! Normal/Big choice per value. Shared so the three places cannot drift: the
//! ids, the order and the tolerant loading live in [`crate::settings::LastShotLayout`]
//! and [`crate::ui::shot_metrics::MetricId`].
use crate::settings::{LastShotLayout, LastShotValuePick};
use crate::ui::shot_metrics::MetricId;
use crate::ui::theme;
use eframe::egui;

pub fn metric_name(id: MetricId) -> &'static str {
    use MetricId as M;
    match id {
        M::BallSpeed => "Ball Speed",
        M::ClubSpeed => "Club Speed",
        M::Smash => "Smash",
        M::Carry => "Carry (LM)",
        M::Total => "Total (LM)",
        M::SideCarry => "Side Carry (LM)",
        M::Apex => "Apex (LM)",
        M::Descent => "Descent Angle",
        M::SpinRate => "Spin Rate",
        M::SpinAxis => "Spin Axis",
        M::BackSpin => "Back Spin",
        M::SideSpin => "Side Spin",
        M::LaunchH => "Launch H",
        M::LaunchV => "Launch V",
        M::Attack => "Attack",
        M::ClubPath => "Club Path",
        M::FaceAngle => "Face Angle",
        M::DynamicLoft => "Dynamic Loft",
        M::ImpactH => "Impact H",
        M::ImpactV => "Impact V",
    }
}

/// A 32 px row: the controls in a child ui of the row's own width, so content
/// never sets the caller's width.
pub fn row(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::hover());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        body(ui);
    });
}

/// The value list: the picked values in their order — drag ≡ or the arrows to
/// reorder, the checkbox to drop, the button to choose Normal or Big — then
/// the values available but off. Changes go into `changed`; a reorder is
/// held in `reorder` across frames and written when the drag ends.
pub fn value_rows(
    ui: &mut egui::Ui,
    layout: &LastShotLayout,
    reorder: &mut Option<usize>,
    changed: &mut Option<LastShotLayout>,
) {
    // The row rectangles of the list, for the drag reorder.
    let mut row_rects: Vec<egui::Rect> = Vec::new();
    let mut pending_order: Option<Vec<LastShotValuePick>> = None;
    let selected: Vec<MetricId> = layout.values.iter().map(|v| v.id).collect();
    let unselected: Vec<MetricId> = MetricId::ALL
        .iter()
        .copied()
        .filter(|id| !selected.contains(id))
        .collect();
    for (index, id) in selected.iter().enumerate() {
        let pick = layout.values.iter().find(|v| v.id == *id).unwrap();
        ui.push_id(("ls_vrow", id), |ui| {
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), 32.0),
                egui::Sense::hover(),
            );
            row_rects.push(rect);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let handle = drag_handle(ui);
                let up = arrow_button(ui, true);
                let down = arrow_button(ui, false);
                // One 64 px column at the right for both size buttons, so
                // "Big" and "Normal" are the same width and fully inside the
                // window; the name truncates before the column ever does.
                let reserve = 64.0 + 6.0;
                let name_font = ui
                    .style()
                    .text_styles
                    .get(&egui::TextStyle::Body)
                    .cloned()
                    .unwrap_or_else(egui::FontId::default);
                let mut label = metric_name(*id).to_string();
                let mut g = ui
                    .painter()
                    .layout_no_wrap(label.clone(), name_font.clone(), egui::Color32::WHITE);
                let room = (ui.available_width() - reserve).max(20.0);
                while g.size().x > room {
                    label.pop();
                    g = ui.painter().layout_no_wrap(
                        format!("{label}…"),
                        name_font.clone(),
                        egui::Color32::WHITE,
                    );
                }
                let mut on = true;
                let unchecked = ui.checkbox(&mut on, label).changed() && !on;
                ui.add_space((ui.available_width() - 64.0).max(0.0));
                let size_button = ui
                    .add(
                        egui::Button::new(if pick.big { "Big" } else { "Normal" })
                            .small()
                            .frame(true)
                            .min_size(egui::vec2(64.0, 0.0)),
                    )
                    .on_hover_text("Card size");
                if unchecked {
                    let mut updated = layout.clone();
                    updated.values.retain(|v| v.id != *id);
                    *changed = Some(updated);
                }
                if up && index > 0 {
                    let mut order = pending_order.take().unwrap_or_else(|| layout.values.clone());
                    let pos = order.iter().position(|v| v.id == *id).unwrap_or(index);
                    order.swap(pos, pos - 1);
                    pending_order = Some(order);
                }
                if down && index + 1 < selected.len() {
                    let mut order = pending_order.take().unwrap_or_else(|| layout.values.clone());
                    let pos = order.iter().position(|v| v.id == *id).unwrap_or(index);
                    if pos + 1 < order.len() {
                        order.swap(pos, pos + 1);
                    }
                    pending_order = Some(order);
                }
                if size_button.clicked() {
                    let mut updated = layout.clone();
                    if let Some(pick) = updated.values.iter_mut().find(|v| v.id == *id) {
                        pick.big = !pick.big;
                    }
                    *changed = Some(updated);
                }
                // The drag: while the handle is held, the row under the
                // pointer is the new home; on release the order is written.
                if handle.is_pointer_button_down_on() || *reorder == Some(index) {
                    *reorder = Some(index);
                    let pointer = ui
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or(rect.center());
                    let target = row_rects
                        .iter()
                        .position(|r| r.contains(pointer))
                        .unwrap_or(index);
                    let mut order = pending_order.take().unwrap_or_else(|| layout.values.clone());
                    let pos = order.iter().position(|v| v.id == *id).unwrap_or(index);
                    if pos != target {
                        let item = order.remove(pos);
                        order.insert(target.clamp(0, order.len()), item);
                    }
                    pending_order = Some(order);
                    // The drag ends when the handle lets go.
                    if !handle.is_pointer_button_down_on() {
                        *reorder = None;
                    }
                }
            });
        });
    }
    if let Some(order) = pending_order.take() {
        let mut updated = layout.clone();
        updated.values = order;
        *changed = Some(updated);
    }
    for id in unselected {
        ui.push_id(("ls_unpicked", id), |ui| row(ui, |ui| {
            let mut off = false;
            let checked = ui.checkbox(&mut off, metric_name(id)).changed() && off;
            if checked {
                let mut updated = layout.clone();
                updated.values.push(LastShotValuePick { id, big: false });
                *changed = Some(updated);
            }
        }));
    }
}


/// The value list without the big/normal choice: the Home cards' own
/// Customize popups use it — which values show, in which order. The caller
/// keeps the list and commits it; the drag ends when the handle lets go.
pub fn pick_rows(
    ui: &mut egui::Ui,
    values: &mut Vec<MetricId>,
    reorder: &mut Option<usize>,
) {
    pick_rows_generic(
        ui,
        values,
        reorder,
        MetricId::ALL,
        &|id: &MetricId| metric_name(*id),
    );
}

/// [`pick_rows`] over any stat list: the replay windows' stats band shares
/// the very same rows — tick on/off, drag or arrows to reorder — for its own
/// list of [`crate::settings::ReplayStat`]. `all` is every stat there is, in
/// the order the off list follows; `name` is the row's label.
pub fn pick_rows_generic<T>(
    ui: &mut egui::Ui,
    values: &mut Vec<T>,
    reorder: &mut Option<usize>,
    all: &[T],
    name: &dyn Fn(&T) -> &'static str,
) where
    T: PartialEq + Clone,
{
    let mut row_rects: Vec<egui::Rect> = Vec::new();
    let mut pending_order: Option<Vec<T>> = None;
    let selected: Vec<T> = values.clone();
    let unselected: Vec<T> = all
        .iter()
        .filter(|id| !selected.contains(*id))
        .cloned()
        .collect();
    for (index, id) in selected.iter().enumerate() {
        let id = id.clone();
        ui.push_id(("pick_vrow", name(&id)), |ui| {
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), 32.0),
                egui::Sense::hover(),
            );
            row_rects.push(rect);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let handle = drag_handle(ui);
                let up = arrow_button(ui, true);
                let down = arrow_button(ui, false);
                let mut on = true;
                let unchecked = ui.checkbox(&mut on, name(&id)).changed() && !on;
                if unchecked {
                    values.retain(|v| *v != id);
                }
                if up && index > 0 {
                    let mut order = pending_order.take().unwrap_or_else(|| values.clone());
                    let pos = order.iter().position(|v| *v == id).unwrap_or(index);
                    order.swap(pos, pos - 1);
                    pending_order = Some(order);
                }
                if down && index + 1 < selected.len() {
                    let mut order = pending_order.take().unwrap_or_else(|| values.clone());
                    let pos = order.iter().position(|v| *v == id).unwrap_or(index);
                    if pos + 1 < order.len() {
                        order.swap(pos, pos + 1);
                    }
                    pending_order = Some(order);
                }
                if handle.is_pointer_button_down_on() || *reorder == Some(index) {
                    *reorder = Some(index);
                    let pointer = ui
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or(rect.center());
                    let target = row_rects
                        .iter()
                        .position(|r| r.contains(pointer))
                        .unwrap_or(index);
                    let mut order = pending_order.take().unwrap_or_else(|| values.clone());
                    let pos = order.iter().position(|v| *v == id).unwrap_or(index);
                    if pos != target {
                        let item = order.remove(pos);
                        order.insert(target.clamp(0, order.len()), item);
                    }
                    pending_order = Some(order);
                    if !handle.is_pointer_button_down_on() {
                        *reorder = None;
                    }
                }
            });
        });
    }
    if let Some(order) = pending_order.take() {
        *values = order;
    }
    for id in unselected {
        ui.push_id(("pick_unpicked", name(&id)), |ui| row(ui, |ui| {
            let mut off = false;
            let checked = ui.checkbox(&mut off, name(&id)).changed() && off;
            if checked {
                values.push(id);
            }
        }));
    }
}

/// The drag handle: three drawn lines — the bundled font has no ≡ glyph, so
/// the text version showed an empty box.
pub fn drag_handle(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::drag());
    let palette = theme::Palette::of(ui.ctx());
    for i in 0..3 {
        let y = rect.min.y + 4.0 + i as f32 * 5.0;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(egui::pos2(rect.min.x + 2.0, y), egui::vec2(12.0, 2.0)),
            egui::CornerRadius::same(1),
            palette.muted,
        );
    }
    response.on_hover_text("Drag to reorder")
}

/// An up/down arrow button: a drawn triangle — the bundled font has no ↑ or
/// ↓ glyph either.
pub fn arrow_button(ui: &mut egui::Ui, up: bool) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::click());
    let palette = theme::Palette::of(ui.ctx());
    let c = rect.center();
    // The screen's y grows down: the tip of an up arrow has the smaller y.
    let d = if up { 1.0 } else { -1.0 };
    let tri = vec![
        egui::pos2(c.x, c.y - 4.0 * d),
        egui::pos2(c.x - 4.0, c.y + 3.0 * d),
        egui::pos2(c.x + 4.0, c.y + 3.0 * d),
    ];
    ui.painter()
        .add(egui::Shape::convex_polygon(tri, palette.muted, egui::Stroke::NONE));
    response
        .on_hover_text(if up { "Move up" } else { "Move down" })
        .clicked()
}
