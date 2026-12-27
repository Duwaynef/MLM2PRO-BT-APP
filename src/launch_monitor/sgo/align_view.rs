//! Measures where the alignment stick points, so that shots can be corrected for
//! a unit that does not point exactly at the target.
//!
//! The correction is made here and not in the unit (see [`super::shot::aim`]).

use super::clubs::Model;
use super::monitor::Align;
use super::settings::MAX_TARGET_ANGLE;
use super::state::ConnectedUnit;
use crate::launch_monitor::{MonitorCommand, MonitorExtension, MonitorUiContext};
use crate::ui::theme;
use crate::ui::window_place::{PlacedWindow, SavedPlace};
use eframe::egui;
use std::time::Duration;

const WINDOW_SIZE: [f32; 2] = [540.0, 705.0];
/// Still shows the buttons.
const MIN_WINDOW_SIZE: [f32; 2] = [200.0, 260.0];
/// The unit sends a reading every 1.5 s while the stick lies still.
const FRESH: Duration = Duration::from_secs(4);
/// As good as straight, in degrees.
const STRAIGHT: f64 = 0.5;

#[derive(Default)]
pub struct AlignView {
    open: bool,
    window: Option<PlacedWindow>,
}

impl AlignView {
    pub fn button(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        unit: Option<&ConnectedUnit>,
    ) {
        if unit.is_some_and(|unit| unit.model != Model::Home) {
            return;
        }
        // Reminds of a correction in use: it is wrong once the unit has moved.
        let saved = cx.state.settings.monitors.sgo.target_angle();
        let label = if saved == 0.0 {
            "Alignment".to_string()
        } else {
            format!("Alignment ({})", angle_text(saved))
        };
        let button = egui::Button::new(egui::RichText::new(label).strong());
        if ui
            .add_enabled(unit.is_some() || self.open, button.corner_radius(14.0))
            .on_hover_text(
                "Measures an alignment stick that points at the target, and corrects \
                 your shots if the launch monitor points elsewhere.",
            )
            .on_disabled_hover_text("Connect the launch monitor first.")
            .clicked()
        {
            self.set_open(!self.open, cx);
        }
    }

    fn set_open(&mut self, open: bool, cx: &MonitorUiContext<'_>) {
        self.open = open;
        let command = MonitorExtension::new(Align(open));
        cx.ctx.send(MonitorCommand::Extension(command));
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        cx: &MonitorUiContext<'_>,
        unit: Option<&ConnectedUnit>,
    ) {
        let save = |place: Option<SavedPlace>| {
            if let Some(place) = place {
                cx.ctx
                    .update_settings(|s| s.monitors.sgo.alignment_window = place);
            }
        };
        if !self.open {
            // Closed with the toolbar button.
            if let Some(mut window) = self.window.take() {
                save(window.close());
            }
            return;
        }
        let settings = &cx.state.settings;
        let place = &settings.monitors.sgo.alignment_window;
        // Another place was picked in the settings: go there.
        self.window.take_if(|window| !window.follows(place));
        let window = self.window.get_or_insert_with(|| {
            let place = place.clone();
            PlacedWindow::open(ctx, "Alignment", true, place, WINDOW_SIZE, MIN_WINDOW_SIZE)
        });
        // The age of a reading changes without any message.
        ctx.request_repaint_after(Duration::from_millis(250));
        let builder = window
            .configure(theme::viewport_builder())
            .with_min_inner_size(MIN_WINDOW_SIZE);
        let id = egui::ViewportId::from_hash_of("sgo_alignment");
        let mut done = false;
        let scale = settings.application_settings.clamped_ui_scale_percent();
        let still_open = theme::show_window(ctx, id, builder, scale, |ctx, ui| {
            save(window.track(ctx));
            done |= contents(ui, cx, unit);
        });
        if done || !still_open {
            save(window.close());
            self.window = None;
            self.set_open(false, cx);
        }
    }
}

/// `1.2\u{b0} R`, as the number is shown everywhere.
fn angle_text(angle: f64) -> String {
    let side = match angle {
        a if a >= 0.05 => " R",
        a if a <= -0.05 => " L",
        _ => "",
    };
    format!("{:.1}\u{b0}{side}", angle.abs())
}

/// What to do about a stick at `angle`, in the active theme's state colours.
fn advice(angle: f64, palette: &theme::Palette) -> (String, egui::Color32) {
    let (stick, unit) = if angle > 0.0 {
        ("right", "left")
    } else {
        ("left", "right")
    };
    if angle.abs() <= STRAIGHT {
        (
            "The launch monitor points at the target.".into(),
            palette.good,
        )
    } else if angle.abs() <= MAX_TARGET_ANGLE {
        let text = format!(
            "The launch monitor points {unit} of the target. Turn it to the {stick}, or save \
             and the app corrects your shots."
        );
        (text, palette.warning)
    } else {
        let text = format!("Too far off. Turn the launch monitor to the {stick}.");
        (text, palette.error)
    }
}

/// Returns whether the user is done.
fn contents(ui: &mut egui::Ui, cx: &MonitorUiContext<'_>, unit: Option<&ConnectedUnit>) -> bool {
    let saved = cx.state.settings.monitors.sgo.target_angle();
    let save = |angle: f64| {
        cx.ctx
            .update_settings(|s| s.monitors.sgo.target_angle = angle);
    };
    let reading = unit.and_then(|unit| unit.stick);
    let angle = reading
        .filter(|stick| stick.at.elapsed() < FRESH)
        .map(|stick| stick.angle);
    let mut done = false;
    // Everything grows with the window, to be readable from the tee.
    let size = ui.available_size() / egui::Vec2::from(WINDOW_SIZE);
    let zoom = size.min_elem();
    let font = (19.0 * zoom).clamp(10.0, 80.0);
    for style in [egui::TextStyle::Body, egui::TextStyle::Button] {
        let font = egui::FontId::proportional(font);
        ui.style_mut().text_styles.insert(style, font);
    }
    ui.vertical_centered(|ui| {
        // The number, up to three lines of advice, the buttons and the line
        // below them.
        let side = ui
            .available_width()
            .min(ui.available_height() - 12.5 * font - 30.0)
            .max(50.0);
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::hover());
        picture(
            &ui.painter_at(rect),
            rect,
            reading.map(|s| s.angle),
            angle.is_some(),
        );
        ui.add_space(6.0);
        let palette = theme::Palette::of(ui.ctx());
        let (text, color) = match (unit, angle) {
            (None, _) => ("Not connected.".to_string(), palette.muted),
            (Some(_), Some(angle)) => advice(angle, &palette),
            (Some(_), None) => (
                "Lay the alignment stick on the floor straight in front of the launch monitor, \
                 42 cm (16.5 in) away, pointing at the target. Then leave it still."
                    .to_string(),
                palette.muted,
            ),
        };
        let readable = palette.readable(color);
        let number = angle.map_or_else(|| "--".to_string(), angle_text);
        ui.label(
            egui::RichText::new(number)
                .size(3.2 * font)
                .strong()
                .color(readable),
        );
        ui.label(text);
        ui.add_space(8.0);
        ui.columns(2, |cols| {
            let wide = |ui: &mut egui::Ui, enabled, text: &str| {
                let size = egui::vec2(ui.available_width(), 2.0 * font);
                ui.add_enabled_ui(enabled, |ui| ui.add_sized(size, egui::Button::new(text)))
                    .inner
            };
            let usable = angle.filter(|angle| angle.abs() <= MAX_TARGET_ANGLE);
            if wide(&mut cols[0], usable.is_some(), "Save")
                .on_hover_text("Corrects the direction of all shots and putts by this angle.")
                .clicked()
            {
                if let Some(angle) = usable {
                    // In the steps it is shown in; 0 is no correction.
                    let angle = (angle * 10.0).round() / 10.0;
                    save(angle);
                    cx.ctx
                        .show_snackbar(format!("Alignment saved: {}", angle_text(angle)), 4);
                    done = true;
                }
            }
            done |= wide(&mut cols[1], true, "Cancel").clicked();
        });
        ui.add_space(4.0);
        if saved == 0.0 {
            ui.weak("No correction is saved.");
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("Saved: {}", angle_text(saved)));
                if ui
                    .button("Remove")
                    .on_hover_text("Align again whenever the launch monitor was moved.")
                    .clicked()
                {
                    save(0.0);
                }
            });
        }
    });
    done
}

/// The stick seen from above, with the direction of the unit straight up.
fn picture(painter: &egui::Painter, rect: egui::Rect, angle: Option<f64>, fresh: bool) {
    // CONTENT_COLOR: turf and centre line are the physical world, never chrome.
    const TURF: egui::Color32 = egui::Color32::from_rgb(45, 66, 42);
    const CENTER_LINE: egui::Color32 = egui::Color32::from_rgb(120, 130, 120);
    painter.rect_filled(rect, theme::CORNER_RADIUS, TURF);
    let side = rect.height();
    let line = |degrees: f64, length: f32, width: f32, color| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let end = 0.5 * length * side * egui::vec2(sin as f32, -cos as f32);
        let ends = [rect.center() - end, rect.center() + end];
        painter.line_segment(ends, (width * side, color));
    };
    line(0.0, 0.94, 0.008, CENTER_LINE);
    if let Some(angle) = angle {
        let faded = if fresh { 1.0 } else { 0.35 };
        line(
            angle,
            0.86,
            0.062,
            egui::Color32::BLACK.gamma_multiply(faded),
        );
        let palette = theme::Palette::of(painter.ctx());
        line(
            angle,
            0.845,
            0.045,
            advice(angle, &palette).1.gamma_multiply(faded),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_which_way_to_turn_the_unit() {
        assert_eq!(angle_text(9.38), "9.4\u{b0} R");
        assert_eq!(angle_text(-5.76), "5.8\u{b0} L");
        assert_eq!(angle_text(-0.03), "0.0\u{b0}");
        let palette = theme::Palette::new(
            crate::settings::AppTheme::Default,
            true,
            crate::ui::theme::ContrastLevel::Standard,
        );
        assert_eq!(advice(0.03, &palette).1, theme::OK);
        let (text, color) = advice(2.0, &palette);
        assert!(text.contains("points left") && text.contains("Turn it to the right"));
        assert_eq!(color, theme::WARN);
        let (text, color) = advice(-5.76, &palette);
        assert!(text.ends_with("to the left."), "{text}");
        assert_eq!(color, theme::DANGER);
    }
}
