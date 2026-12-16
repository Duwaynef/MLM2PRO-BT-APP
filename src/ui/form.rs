//! Form layout and fields of the Settings page, shared with the sections that
//! launch monitor drivers add to it.

use crate::ui::theme;
use eframe::egui;

/// Horizontal gap between the two columns of a settings card.
const COLUMN_GAP: f32 = 32.0;

/// Split `ui` into two equal columns with a generous gutter. Widgets inside
/// each column keep the normal horizontal item spacing.
pub fn two_columns<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui, &mut egui::Ui) -> R) -> R {
    let item_x = ui.spacing().item_spacing.x;
    ui.spacing_mut().item_spacing.x = COLUMN_GAP;
    let out = ui.columns(2, |cols| {
        for col in cols.iter_mut() {
            col.spacing_mut().item_spacing.x = item_x;
        }
        match cols {
            [left, right] => add(left, right),
            _ => unreachable!("ui.columns(2) yields exactly two columns"),
        }
    });
    ui.spacing_mut().item_spacing.x = item_x;
    out
}

/// Label stacked above a full-width text field, so long labels never clip in
/// narrow columns.
pub fn labeled_text_edit(ui: &mut egui::Ui, label: &str, val: &mut String, dirty: &mut bool) {
    ui.label(format!("{label}:"));
    if ui
        .add(theme::text_input(val).desired_width(f32::INFINITY))
        .changed()
    {
        *dirty = true;
    }
}

/// Disabled (read-only) stacked label + full-width field.
pub fn read_only_field(ui: &mut egui::Ui, label: &str, val: &mut String) {
    ui.label(format!("{label}:"));
    ui.add_enabled(false, theme::text_input(val).desired_width(f32::INFINITY));
}

pub fn labeled_u16_drag(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut u16,
    range: std::ops::RangeInclusive<u16>,
    dirty: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        if ui
            .add(egui::DragValue::new(val).range(range).speed(1.0))
            .changed()
        {
            *dirty = true;
        }
    });
}

pub fn labeled_u64_drag(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut u64,
    range: std::ops::RangeInclusive<u64>,
    suffix: &str,
    dirty: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        let mut drag = egui::DragValue::new(val).range(range).speed(1.0);
        if !suffix.is_empty() {
            drag = drag.suffix(suffix);
        }
        if ui.add(drag).changed() {
            *dirty = true;
        }
    });
}

pub fn labeled_i32_drag(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut i32,
    range: std::ops::RangeInclusive<i32>,
    suffix: &str,
    dirty: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        let mut drag = egui::DragValue::new(val).range(range).speed(1.0);
        if !suffix.is_empty() {
            drag = drag.suffix(suffix);
        }
        if ui.add(drag).changed() {
            *dirty = true;
        }
    });
}
