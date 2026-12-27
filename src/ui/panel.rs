//! Building blocks of settings side panels: collapsible cards, and rows whose
//! labels and controls line up.

use crate::ui::theme;
use eframe::egui;
use egui::collapsing_header::{paint_default_icon, CollapsingState};
use std::ops::RangeInclusive;

const HEADER_HEIGHT: f32 = 30.0;
const ROW_HEIGHT: f32 = 28.0;
const LABEL_WIDTH: f32 = 134.0;
const VALUE_WIDTH: f32 = 72.0;

/// Small heading above a group of sections.
pub fn group(ui: &mut egui::Ui, title: &str) {
    ui.add_space(6.0);
    let color = theme::Palette::of(ui.ctx()).muted;
    let text = egui::RichText::new(title.to_uppercase());
    ui.label(text.size(12.0).strong().color(color));
}

/// What a closed section says about its settings.
#[derive(Default)]
pub struct Summary {
    pub text: String,
    /// Something in it needs attention: why, shown when pointing at it. Warnings
    /// that come and go belong here, as they would push the settings around if
    /// they were among them.
    pub warning: Option<String>,
}

impl From<String> for Summary {
    fn from(text: String) -> Self {
        Self {
            text,
            warning: None,
        }
    }
}

impl From<&str> for Summary {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

fn section_id(id: &str) -> egui::Id {
    egui::Id::new(("panel_section", id))
}

/// Open or close every section in `ids`.
pub fn set_all_open(ctx: &egui::Context, ids: &[&str], open: bool) {
    for id in ids {
        let mut state = CollapsingState::load_with_default_open(ctx, section_id(id), open);
        state.set_open(open);
        state.store(ctx);
    }
}

/// A card that opens and closes with a click on its header.
///
/// egui tells widgets apart by how many came before them. If a row appears above
/// the one that is being dragged or typed in, the next one gets the input. So put
/// whatever comes and goes into a `ui.scope`, which always counts as one.
pub fn section(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    summary: impl Into<Summary>,
    default_open: bool,
    contents: impl FnOnce(&mut egui::Ui),
) {
    let summary = summary.into();
    let palette = theme::Palette::of(ui.ctx());
    let frame = egui::Frame::new()
        .fill(palette.card)
        .stroke(palette.border_stroke())
        .corner_radius(theme::CORNER_RADIUS)
        .inner_margin(egui::Margin::symmetric(10, 3));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let mut state =
            CollapsingState::load_with_default_open(ui.ctx(), section_id(id), default_open);
        let size = egui::vec2(ui.available_width(), HEADER_HEIGHT);
        let (rect, header) = ui.allocate_exact_size(size, egui::Sense::click());
        let open = state.is_open();
        header.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title)
        });
        if header.clicked() {
            state.toggle(ui);
        }
        let title_color = if header.hovered() || header.has_focus() {
            palette.accent
        } else {
            palette.strong
        };

        let icon = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 6.0, rect.center().y),
            egui::vec2(12.0, 12.0),
        );
        let openness = state.openness(ui.ctx());
        paint_default_icon(ui, openness, &header.clone().with_new_rect(icon));
        let title_at = egui::pos2(rect.left() + 20.0, rect.center().y);
        let font = egui::FontId::proportional(15.5);
        let title = ui.painter().text(
            title_at,
            egui::Align2::LEFT_CENTER,
            title,
            font,
            title_color,
        );
        // Open, the settings speak for themselves.
        if !summary.text.is_empty() && (!open || summary.warning.is_some()) {
            let room = egui::Rect::from_min_max(
                egui::pos2(title.right() + 12.0, rect.top()),
                rect.right_bottom(),
            );
            let color = if summary.warning.is_some() {
                palette.readable(palette.warning)
            } else {
                palette.muted
            };
            let text = ui.painter_at(room).text(
                room.right_center(),
                egui::Align2::RIGHT_CENTER,
                &summary.text,
                egui::FontId::proportional(13.0),
                color,
            );
            if let Some(why) = &summary.warning {
                let mark = egui::pos2(text.left() - 14.0, room.center().y);
                warning_mark(&ui.painter_at(room), mark);
                let area = text.union(egui::Rect::from_center_size(mark, egui::Vec2::splat(18.0)));
                ui.interact(
                    area.expand(3.0),
                    section_id(id).with("why"),
                    egui::Sense::hover(),
                )
                .on_hover_text(why);
            }
        }
        state.show_body_unindented(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            ui.add_space(2.0);
            contents(ui);
            ui.add_space(6.0);
        });
    });
}

/// Heading inside a section, optionally with the color it has in the picture.
pub fn subheading(ui: &mut egui::Ui, title: &str, color: Option<egui::Color32>) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if let Some(color) = color {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 2.0, color);
            // Footage-lifted colours can match a light card: an outline in
            // the theme's border keeps the swatch visible.
            let border = theme::Palette::of(ui.ctx()).border;
            ui.painter().rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(1.0_f32, border),
                egui::StrokeKind::Inside,
            );
        }
        ui.strong(title);
    });
}

/// Explanation below a setting.
pub fn note(ui: &mut egui::Ui, text: impl Into<String>) {
    let text = egui::RichText::new(text).weak().small();
    ui.add(egui::Label::new(text).wrap());
}

pub fn warning(ui: &mut egui::Ui, text: impl Into<String>) {
    colored_note(ui, text, theme::warn(ui.ctx()));
}

pub fn error(ui: &mut egui::Ui, text: impl Into<String>) {
    colored_note(ui, text, theme::error(ui.ctx()));
}

fn colored_note(ui: &mut egui::Ui, text: impl Into<String>, color: egui::Color32) {
    let color = theme::Palette::of(ui.ctx()).readable(color);
    let text = egui::RichText::new(text).color(color).size(13.0);
    ui.add(egui::Label::new(text).wrap());
}

/// Between the boxes of [`Row::limits`].
const DASH_WIDTH: f32 = 12.0;

/// Width of each box of [`Row::limits`].
fn limit_width(ui: &egui::Ui) -> f32 {
    let gaps = 2.0 * ui.spacing().item_spacing.x;
    ((ui.available_width() - DASH_WIDTH - gaps) / 2.0).max(30.0)
}

/// A yellow exclamation mark.
fn warning_mark(painter: &egui::Painter, center: egui::Pos2) {
    painter.circle_filled(center, 8.0, theme::warn(painter.ctx()));
    let dark = theme::on_warn(theme::warn(painter.ctx()));
    let at = |y: f32| center + egui::vec2(0.0, y);
    painter.line_segment([at(-4.5), at(1.0)], egui::Stroke::new(2.0_f32, dark));
    painter.circle_filled(at(4.0), 1.2, dark);
}

/// Name and explanation of a setting.
#[derive(Clone, Copy)]
pub struct Row<'a> {
    pub label: &'a str,
    pub hover: &'a str,
    pub enabled: bool,
}

impl<'a> Row<'a> {
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            hover: "",
            enabled: true,
        }
    }

    pub fn hover(self, hover: &'a str) -> Self {
        Self { hover, ..self }
    }

    pub fn enabled(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }

    /// The label on the left, `control` in what is left of the row.
    pub fn show<R>(self, ui: &mut egui::Ui, control: impl FnOnce(&mut egui::Ui) -> R) -> R {
        let row = ui.add_enabled_ui(self.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = ROW_HEIGHT;
                ui.spacing_mut().button_padding.y = 2.0;
                let (rect, label) = ui
                    .allocate_exact_size(egui::vec2(LABEL_WIDTH, ROW_HEIGHT), egui::Sense::hover());
                let text = egui::Label::new(self.label).truncate().selectable(false);
                let layout = egui::Layout::left_to_right(egui::Align::Center);
                ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout))
                    .add(text);
                if !self.hover.is_empty() {
                    label.on_hover_text(self.hover);
                }
                control(ui)
            })
            .inner
        });
        if !self.enabled && !self.hover.is_empty() {
            row.response.on_hover_text(self.hover);
        }
        row.inner
    }

    /// An on/off switch at the right edge. Returns whether it was changed.
    pub fn toggle(self, ui: &mut egui::Ui, on: &mut bool) -> bool {
        let response = ui.add_enabled_ui(self.enabled, |ui| {
            let size = egui::vec2(ui.available_width(), ROW_HEIGHT);
            let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
            if response.clicked() {
                *on = !*on;
                response.mark_changed();
            }
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::Checkbox,
                    ui.is_enabled(),
                    *on,
                    self.label,
                )
            });
            paint_switch(ui, rect, &response, *on);
            let text = egui::Rect::from_min_max(
                rect.min,
                egui::pos2(rect.right() - SWITCH_SIZE.x - 8.0, rect.bottom()),
            );
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            let label = egui::Label::new(self.label).truncate().selectable(false);
            ui.new_child(egui::UiBuilder::new().max_rect(text).layout(layout))
                .add(label.sense(egui::Sense::empty()));
            response
        });
        let changed = response.inner.changed();
        if !self.hover.is_empty() {
            response.inner.on_hover_text(self.hover);
        }
        changed
    }

    /// Choice from a list, as wide as the row.
    pub fn combo(
        self,
        ui: &mut egui::Ui,
        id: impl std::hash::Hash,
        selected: &str,
        options: impl FnOnce(&mut egui::Ui),
    ) {
        self.show(ui, |ui| {
            egui::ComboBox::from_id_salt(id)
                .width(ui.available_width())
                .height(420.0)
                .truncate()
                .selected_text(selected)
                .show_ui(ui, options);
        });
    }

    /// Slider with its value to type in. Returns whether it was changed.
    pub fn slider(self, ui: &mut egui::Ui, value: &mut f64, scale: &Scale) -> bool {
        self.show(ui, |ui| {
            let before = *value;
            let gap = ui.spacing().item_spacing.x;
            ui.spacing_mut().slider_width = (ui.available_width() - VALUE_WIDTH - gap).max(40.0);
            ui.add(
                egui::Slider::new(value, scale.range.clone())
                    .step_by(scale.step)
                    .show_value(false),
            );
            let value_box = egui::DragValue::new(value)
                .range(scale.range.clone())
                .speed(
                    scale
                        .step
                        .max((scale.range.end() - scale.range.start()) / 500.0),
                )
                .update_while_editing(false)
                .custom_formatter(|v, _| scale.format(v))
                .custom_parser(|text| scale.parse(text));
            ui.add_sized(egui::vec2(VALUE_WIDTH, ROW_HEIGHT), value_box);
            *value != before
        })
    }

    /// Names for the two boxes of [`Self::limits`], to go above them.
    pub fn limit_names(ui: &mut egui::Ui, low: &str, high: &str) {
        const HEIGHT: f32 = 14.0;
        let color = theme::Palette::of(ui.ctx()).muted;
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = HEIGHT;
            ui.allocate_space(egui::vec2(LABEL_WIDTH, HEIGHT));
            let size = egui::vec2(limit_width(ui), HEIGHT);
            for (name, gap) in [(low, true), (high, false)] {
                let text = egui::RichText::new(name).size(12.5).color(color);
                ui.add_sized(size, egui::Label::new(text).truncate().selectable(false));
                if gap {
                    ui.allocate_space(egui::vec2(DASH_WIDTH, HEIGHT));
                }
            }
        });
        // They belong to the boxes below.
        ui.add_space(-3.0);
    }

    /// Lower and upper limit side by side. Returns whether one was changed.
    pub fn limits(
        self,
        ui: &mut egui::Ui,
        (low, high): (&mut f64, &mut f64),
        scale: &Scale,
    ) -> bool {
        self.show(ui, |ui| {
            let width = limit_width(ui);
            let before = (*low, *high);
            let limit = |ui: &mut egui::Ui, value: &mut f64| {
                let value_box = egui::DragValue::new(value)
                    .range(scale.range.clone())
                    // Slow, so that a careless drag does not change much.
                    .speed(scale.step * 0.2)
                    // Typing 14 must not set 1 on the way.
                    .update_while_editing(false)
                    .custom_formatter(|v, _| scale.format(v))
                    .custom_parser(|text| scale.parse(text));
                ui.add_sized(egui::vec2(width, ROW_HEIGHT), value_box);
            };
            limit(ui, low);
            ui.add_sized(egui::vec2(DASH_WIDTH, ROW_HEIGHT), egui::Label::new("–"));
            limit(ui, high);
            (*low, *high) != before
        })
    }
}

/// Range of a number, and how it is written.
#[derive(Clone)]
pub struct Scale {
    pub range: RangeInclusive<f64>,
    pub step: f64,
    /// The value is shown multiplied by this.
    pub factor: f64,
    pub decimals: usize,
    pub suffix: &'static str,
    /// Show a plus as well.
    pub signed: bool,
}

impl Scale {
    pub fn new(range: RangeInclusive<f64>, step: f64) -> Self {
        Self {
            range,
            step,
            factor: 1.0,
            decimals: 0,
            suffix: "",
            signed: false,
        }
    }

    fn format(&self, value: f64) -> String {
        let (value, decimals) = (value * self.factor, self.decimals);
        if self.signed {
            format!("{value:+.decimals$}{}", self.suffix)
        } else {
            format!("{value:.decimals$}{}", self.suffix)
        }
    }

    fn parse(&self, text: &str) -> Option<f64> {
        let number = text.trim().trim_end_matches(self.suffix.trim()).trim();
        let value: f64 = number.replace(',', ".").parse().ok()?;
        Some(value / self.factor)
    }
}

const SWITCH_SIZE: egui::Vec2 = egui::vec2(34.0, 18.0);

fn paint_switch(ui: &egui::Ui, row: egui::Rect, response: &egui::Response, on: bool) {
    let palette = theme::Palette::of(ui.ctx());
    let at = egui::pos2(row.right() - SWITCH_SIZE.x / 2.0, row.center().y);
    let rect = egui::Rect::from_center_size(at, SWITCH_SIZE);
    let how_on = ui.ctx().animate_bool_responsive(response.id, on);
    let radius = rect.height() / 2.0;
    let (track, knob) = if on {
        (palette.accent, palette.on_accent)
    } else if response.hovered() {
        (palette.hover, palette.button_text)
    } else {
        (palette.button, palette.button_text)
    };
    let stroke = if response.has_focus() {
        egui::Stroke::new(1.5_f32, palette.strong)
    } else {
        palette.border_stroke()
    };
    ui.painter()
        .rect(rect, radius, track, stroke, egui::StrokeKind::Inside);
    let x = egui::lerp(rect.left() + radius..=rect.right() - radius, how_on);
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), radius - 4.0, knob);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_shown_and_read_in_their_unit() {
        let percent = Scale {
            factor: 100.0,
            suffix: " %",
            ..Scale::new(0.0..=1.0, 0.01)
        };
        assert_eq!(percent.format(0.3), "30 %");
        assert_eq!(percent.parse("45 %"), Some(0.45));
        assert_eq!(percent.parse("45"), Some(0.45));
        assert_eq!(percent.parse("x"), None);
        let stops = Scale {
            factor: 0.1,
            decimals: 1,
            suffix: " EV",
            signed: true,
            ..Scale::new(-30.0..=30.0, 2.0)
        };
        assert_eq!(stops.format(12.0), "+1.2 EV");
        assert!((stops.parse("-1,4 EV").unwrap() + 14.0).abs() < 1e-9);
    }

    #[test]
    fn rows_fit_and_a_closed_section_shows_nothing() {
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(360.0, 600.0),
            )),
            ..Default::default()
        };
        for open in [true, false] {
            let id = if open { "a" } else { "b" };
            let mut inner = None;
            for _ in 0..2 {
                let _ = ctx.run(input(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let width = ui.available_width();
                        let card = ui.scope(|ui| {
                            section(ui, id, "Title", "Summary", open, |ui| {
                                let mut value = 5.0;
                                let scale = Scale::new(0.0..=10.0, 1.0);
                                Row::new("A label that is much too long for its column")
                                    .slider(ui, &mut value, &scale);
                                Row::new("Two").limits(ui, (&mut value, &mut 7.0), &scale);
                                Row::new("Switch").toggle(ui, &mut true);
                                Row::new("List").combo(
                                    ui,
                                    "c",
                                    "A very long selected text",
                                    |_| {},
                                );
                            });
                        });
                        let card = card.response.rect;
                        inner = Some((card.width(), width, card.height()));
                    });
                });
            }
            let (used, width, height) = inner.unwrap();
            assert!(used <= width + 0.5, "{used} > {width}");
            assert_eq!(height > 60.0, open);
        }
    }
}
