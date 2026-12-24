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
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::hover());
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
    // The render index of the row whose handle is held, if any: the drag is
    // resolved after every row is drawn, so a pointer over a lower row
    // matches too — before the fix the rows below the dragged one were not
    // drawn yet, a pointer over one never matched, and only upward drags
    // moved.
    let mut handle_down: Option<usize> = None;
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
            let (rect, _) = ui
                .allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::hover());
            row_rects.push(rect);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let handle = drag_handle(ui);
                if handle.is_pointer_button_down_on() {
                    handle_down = Some(index);
                }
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
                let mut g = ui.painter().layout_no_wrap(
                    label.clone(),
                    name_font.clone(),
                    theme::measure_text(),
                );
                let room = (ui.available_width() - reserve).max(20.0);
                while g.size().x > room {
                    label.pop();
                    g = ui.painter().layout_no_wrap(
                        format!("{label}…"),
                        name_font.clone(),
                        theme::measure_text(),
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
                    let mut order = pending_order
                        .take()
                        .unwrap_or_else(|| layout.values.clone());
                    let pos = order.iter().position(|v| v.id == *id).unwrap_or(index);
                    order.swap(pos, pos - 1);
                    pending_order = Some(order);
                }
                if down && index + 1 < selected.len() {
                    let mut order = pending_order
                        .take()
                        .unwrap_or_else(|| layout.values.clone());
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
            });
        });
    }
    // The drag, with every row's rectangle known: the row under the pointer
    // is the new home. The dragged item is the held handle's own row — the
    // handles are id-keyed, so the flag follows the item wherever the order
    // moves it — and its place in the order is found by id, not by a
    // render-order index into the possibly-shifted pending order.
    if let Some(drag_index) = handle_down {
        *reorder = Some(drag_index);
        let pointer = ui
            .input(|i| i.pointer.interact_pos())
            .unwrap_or_else(|| row_rects[drag_index].center());
        let target = row_rects
            .iter()
            .position(|r| r.contains(pointer))
            .unwrap_or(drag_index);
        let id = selected[drag_index];
        let mut order = pending_order
            .take()
            .unwrap_or_else(|| layout.values.clone());
        let pos = order.iter().position(|v| v.id == id).unwrap_or(drag_index);
        if pos != target {
            let item = order.remove(pos);
            order.insert(target.clamp(0, order.len()), item);
        }
        pending_order = Some(order);
    } else if reorder.is_some() {
        // The drag ends when the handle lets go; the order as it stands is
        // the final one.
        *reorder = None;
    }
    if let Some(order) = pending_order.take() {
        let mut updated = layout.clone();
        updated.values = order;
        *changed = Some(updated);
    }
    for id in unselected {
        ui.push_id(("ls_unpicked", id), |ui| {
            row(ui, |ui| {
                let mut off = false;
                let checked = ui.checkbox(&mut off, metric_name(id)).changed() && off;
                if checked {
                    let mut updated = layout.clone();
                    updated.values.push(LastShotValuePick { id, big: false });
                    *changed = Some(updated);
                }
            })
        });
    }
}

/// The value list without the big/normal choice: the Home cards' own
/// Customize popups use it — which values show, in which order. The caller
/// keeps the list and commits it; the drag ends when the handle lets go.
pub fn pick_rows(
    ui: &mut egui::Ui,
    values: &mut Vec<MetricId>,
    reorder: &mut Option<usize>,
    note: &dyn Fn(&MetricId) -> Option<&'static str>,
) {
    pick_rows_generic(
        ui,
        values,
        reorder,
        MetricId::ALL,
        &|id: &MetricId| metric_name(*id),
        &mut |_, _| {},
        note,
    );
}

/// [`pick_rows`] with a "Bold" box on every listed row, for the Shot Data
/// table's Customize popup: `bold` holds the ids drawn in bold.
pub fn pick_rows_bold(
    ui: &mut egui::Ui,
    values: &mut Vec<MetricId>,
    bold: &mut Vec<MetricId>,
    reorder: &mut Option<usize>,
    note: &dyn Fn(&MetricId) -> Option<&'static str>,
) {
    pick_rows_generic(
        ui,
        values,
        reorder,
        MetricId::ALL,
        &|id: &MetricId| metric_name(*id),
        &mut |ui, id| {
            let mut on = bold.contains(id);
            if ui
                .checkbox(&mut on, "Bold")
                .on_hover_text("Draw this column's numbers in bold")
                .changed()
            {
                bold.retain(|b| b != id);
                if on {
                    bold.push(*id);
                }
            }
        },
        note,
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
    extra: &mut dyn FnMut(&mut egui::Ui, &T),
    note: &dyn Fn(&T) -> Option<&'static str>,
) where
    T: PartialEq + Clone,
{
    let mut row_rects: Vec<egui::Rect> = Vec::new();
    // The render index of the row whose handle is held, if any: the drag is
    // resolved after every row is drawn, so a pointer over a lower row
    // matches too — before the fix the rows below the dragged one were not
    // drawn yet and only upward drags moved.
    let mut handle_down: Option<usize> = None;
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
            let (rect, _) = ui
                .allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::hover());
            row_rects.push(rect);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let handle = drag_handle(ui);
                if handle.is_pointer_button_down_on() {
                    handle_down = Some(index);
                }
                let up = arrow_button(ui, true);
                let down = arrow_button(ui, false);
                let mut on = true;
                let unchecked = ui.checkbox(&mut on, name(&id)).changed() && !on;
                if unchecked {
                    values.retain(|v| *v != id);
                }
                extra(ui, &id);
                // The draw-time hide's own footnote, at the row's right:
                // subtle, and only while the option leaves it hidden.
                if let Some(n) = note(&id) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak(egui::RichText::new(n).size(11.0));
                    });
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
            });
        });
    }
    // The drag, with every row's rectangle known: the row under the pointer
    // is the new home, and the dragged item is the held handle's own row —
    // the handles are id-keyed, so the flag follows the item wherever the
    // order moves it — its place in the order found by value, not by a
    // render-order index into the possibly-shifted pending order.
    if let Some(drag_index) = handle_down {
        *reorder = Some(drag_index);
        let pointer = ui
            .input(|i| i.pointer.interact_pos())
            .unwrap_or_else(|| row_rects[drag_index].center());
        let target = row_rects
            .iter()
            .position(|r| r.contains(pointer))
            .unwrap_or(drag_index);
        let id = selected[drag_index].clone();
        let mut order = pending_order.take().unwrap_or_else(|| values.clone());
        let pos = order.iter().position(|v| *v == id).unwrap_or(drag_index);
        if pos != target {
            let item = order.remove(pos);
            order.insert(target.clamp(0, order.len()), item);
        }
        pending_order = Some(order);
    } else if reorder.is_some() {
        // The drag ends when the handle lets go; the order as it stands is
        // the final one.
        *reorder = None;
    }
    if let Some(order) = pending_order.take() {
        *values = order;
    }
    for id in unselected {
        ui.push_id(("pick_unpicked", name(&id)), |ui| {
            row(ui, |ui| {
                let mut off = false;
                let checked = ui.checkbox(&mut off, name(&id)).changed() && off;
                if checked {
                    values.push(id);
                }
            })
        });
    }
}

/// The drag handle: three drawn lines — the bundled font has no ≡ glyph, so
/// the text version showed an empty box.
pub fn drag_handle(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::drag());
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
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::click());
    let palette = theme::Palette::of(ui.ctx());
    let c = rect.center();
    // The screen's y grows down: the tip of an up arrow has the smaller y.
    let d = if up { 1.0 } else { -1.0 };
    let tri = vec![
        egui::pos2(c.x, c.y - 4.0 * d),
        egui::pos2(c.x - 4.0, c.y + 3.0 * d),
        egui::pos2(c.x + 4.0, c.y + 3.0 * d),
    ];
    ui.painter().add(egui::Shape::convex_polygon(
        tri,
        palette.muted,
        egui::Stroke::NONE,
    ));
    response
        .on_hover_text(if up { "Move up" } else { "Move down" })
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::shot_metrics::MetricId as M;

    fn layout_with(ids: &[M]) -> LastShotLayout {
        LastShotLayout {
            values: ids
                .iter()
                .map(|&id| LastShotValuePick { id, big: false })
                .collect(),
            ..LastShotLayout::default()
        }
    }

    /// C5-6: dragging a row **down** must move it. Before the fix the drag
    /// was resolved while the rows were still being drawn, so the rows below
    /// the dragged one were not in the list yet: a pointer over one never
    /// matched, it fell back to the row's own index, and only upward drags
    /// moved. Every row is drawn before the drag is resolved now, so a
    /// downward drag lands on the row under the pointer, keyed by the dragged
    /// item's own id.
    #[test]
    fn dragging_a_row_down_moves_it_to_the_row_under_the_pointer() {
        let layout = layout_with(&[M::Carry, M::Total, M::BallSpeed]);
        let egui_ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        let mut reorder: Option<usize> = None;
        let mut changed: Option<LastShotLayout> = None;
        let run = |events: Vec<egui::Event>,
                   reorder: &mut Option<usize>,
                   changed: &mut Option<LastShotLayout>| {
            let _ = egui_ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            value_rows(ui, &layout, reorder, changed);
                        });
                },
            );
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Row 0's handle: the first widget of the 32 px row, vertically
        // centred, at its left edge. Row 2's centre is two rows down.
        let handle0 = egui::pos2(8.0, 16.0);
        let row2 = egui::pos2(8.0, 2.0 * 32.0 + 16.0);
        // Hover, then press the handle: the drag starts.
        run(
            vec![egui::Event::PointerMoved(handle0)],
            &mut reorder,
            &mut changed,
        );
        run(vec![button(handle0, true)], &mut reorder, &mut changed);
        assert!(
            reorder.is_some(),
            "the press did not grab the handle at {handle0:?}"
        );
        // Drag down to row 2, still holding: the row under the pointer is the
        // new home.
        run(
            vec![egui::Event::PointerMoved(row2)],
            &mut reorder,
            &mut changed,
        );
        let order: Vec<M> = changed
            .as_ref()
            .map(|l| l.values.iter().map(|v| v.id).collect())
            .unwrap_or_default();
        assert_eq!(
            order,
            vec![M::Total, M::BallSpeed, M::Carry],
            "the dragged row did not move down to the row under the pointer"
        );
        // Let go: the drag ends, the order stands.
        run(vec![button(row2, false)], &mut reorder, &mut changed);
        assert!(reorder.is_none(), "the drag ended when the handle let go");
    }
}
