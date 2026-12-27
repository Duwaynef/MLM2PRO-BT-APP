//! Shows the hitting area, where the ball lies and which way to move it.

use super::clubs::{BallPosition, Model};
use super::protocol::BallStatus;
use super::state::ConnectedUnit;
use crate::launch_monitor::MonitorUiContext;
use crate::ui::theme;
use crate::ui::wait_window::{Linger, WaitWindowRules};
use crate::ui::window_place::{PlacedWindow, SavedPlace};
use eframe::egui;

/// The surroundings are drawn this many times as wide as the hitting area. A
/// ball further out is drawn at their edge.
const SURROUNDINGS: f64 = 2.0;
/// Advise to move the ball this far past the edge, in millimetres.
const MARGIN_MM: f64 = 10.0;
const BALL_RADIUS_MM: f64 = 21.35;
/// Width of the far edge relative to the near one, for a view from behind.
const FAR_WIDTH: f32 = 0.72;
// CONTENT_COLOR: the turf and its surroundings are the physical world, never chrome.
const TURF: egui::Color32 = egui::Color32::from_rgb(74, 122, 66);
const SURROUNDINGS_COLOR: egui::Color32 = egui::Color32::from_rgb(45, 66, 42);
const AREA_COLOR: egui::Color32 = egui::Color32::from_rgb(116, 134, 112);

/// How long the window stays after the ball became ready.
const READY_SECS: f64 = 4.0;
const WINDOW_SIZE: [f32; 2] = [300.0, 350.0];
const MIN_WINDOW_SIZE: [f32; 2] = [60.0, 70.0];
/// Narrower windows show the picture alone, as text would not be readable.
const MIN_TEXT_WIDTH: f32 = 110.0;

#[derive(Default)]
pub struct BallView {
    /// Opened with the toolbar button: only the user closes it.
    pinned: bool,
    /// The user closed a window that had opened by itself: not again until
    /// the ball was ready once.
    dismissed: bool,
    /// The unit waits for the ball to be placed, or did until just now.
    placing: bool,
    /// When the ball became ready.
    ready_at: Option<f64>,
    /// The open window, and whether it was opened by hand.
    window: Option<(PlacedWindow, bool)>,
}

impl BallView {
    pub fn button(&mut self, ui: &mut egui::Ui) {
        let label = if self.pinned {
            "Ball Position (open)"
        } else {
            "Ball Position"
        };
        if ui
            .add(egui::Button::new(egui::RichText::new(label).strong()).corner_radius(14.0))
            .on_hover_text(
                "Shows where the launch monitor sees the ball, in its own window.\n\
                 Opened from here, it stays open until you close it.",
            )
            .clicked()
        {
            self.pinned = !self.pinned;
            // Closing it here also means: not again for this ball.
            self.dismissed = !self.pinned;
        }
    }

    fn is_open(&mut self, unit: Option<&ConnectedUnit>, auto: bool, now: f64) -> bool {
        // The rules are shared with the MLM2PRO's ball video.
        let mut rules = WaitWindowRules {
            pinned: self.pinned,
            dismissed: self.dismissed,
            placing: self.placing,
            ready_at: self.ready_at,
        };
        let open = rules.is_open(
            unit.is_some_and(|unit| unit.waiting),
            unit.is_some_and(|unit| unit.ball == BallStatus::Ready),
            auto,
            now,
            Linger::Secs(READY_SECS),
        );
        self.dismissed = rules.dismissed;
        self.placing = rules.placing;
        self.ready_at = rules.ready_at;
        open
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        cx: &MonitorUiContext<'_>,
        unit: Option<&ConnectedUnit>,
    ) {
        let settings = &cx.state.settings;
        let scale_percent = settings.application_settings.clamped_ui_scale_percent();
        let settings = &settings.monitors.sgo;
        let save = |place: Option<SavedPlace>| {
            if let Some(place) = place {
                cx.ctx
                    .update_settings(|s| s.monitors.sgo.ball_window = place);
            }
        };
        let now = ctx.input(|i| i.time);
        let open = self.is_open(unit, settings.show_ball_position, now);
        let mut place = settings.ball_window.clone();
        // Not every desktop keeps the window on top. Opening it by hand makes
        // a new one, which appears in front.
        if let Some((mut old, _)) = self.window.take_if(|w| !open || w.1 != self.pinned) {
            if let Some(changed) = old.close() {
                place = changed.clone();
                save(Some(changed));
            }
        }
        if !open {
            return;
        }
        // A screen or corner was picked in the settings: go there.
        self.window.take_if(|(window, _)| !window.follows(&place));
        let pinned = self.pinned;
        // Visible over the simulator. One that opens by itself does not take the
        // keyboard from it.
        let (window, _) = self.window.get_or_insert_with(|| {
            let window = PlacedWindow::open(
                ctx,
                "Ball Position",
                pinned,
                place,
                WINDOW_SIZE,
                MIN_WINDOW_SIZE,
            );
            (window, pinned)
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let builder = window
            .configure(theme::viewport_builder())
            .with_min_inner_size(MIN_WINDOW_SIZE);
        let id = egui::ViewportId::from_hash_of(("sgo_ball_position", pinned));
        let still_open = theme::show_window(ctx, id, builder, scale_percent, |ctx, ui| {
            save(window.track(ctx));
            contents(ui, unit);
        });
        if !still_open {
            save(window.close());
            self.window = None;
            self.pinned = false;
            self.dismissed = true;
        }
    }
}

/// Text and color of the indicator on the Home page, in the active theme's
/// state colours.
pub fn indicator(
    unit: Option<&ConnectedUnit>,
    palette: &theme::Palette,
) -> (&'static str, egui::Color32) {
    match unit.map(|unit| unit.ball) {
        None => ("Ball --", theme::idle(palette)),
        Some(BallStatus::Missing) => ("No Ball", theme::idle(palette)),
        Some(BallStatus::Found) => ("Move Ball", palette.warning),
        Some(BallStatus::Ready) => ("Ball Ready", palette.good),
    }
}

fn contents(ui: &mut egui::Ui, unit: Option<&ConnectedUnit>) {
    let status = unit.map(|u| u.ball);
    let position = unit.and_then(|u| u.ball_position);
    let half = unit
        .map_or(Model::default(), |u| u.model)
        .hitting_area_half();
    ui.vertical_centered(|ui| {
        // The text grows with the window, to be readable from the tee.
        let font = (13.0 * ui.available_width() / WINDOW_SIZE[0]).clamp(10.0, 60.0);
        // Leaves room for two lines of it.
        let with_text = ui.available_width() >= MIN_TEXT_WIDTH;
        let text_height = if with_text { 2.8 * font + 10.0 } else { 0.0 };
        let side = ui
            .available_width()
            .min(ui.available_height() - text_height)
            .max(30.0);
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::CORNER_RADIUS, TURF);
        let view = View {
            rect: rect.shrink(side * 0.05),
            edge: half * SURROUNDINGS,
        };
        for (half, color) in [(view.edge, SURROUNDINGS_COLOR), (half, AREA_COLOR)] {
            painter.add(egui::Shape::convex_polygon(
                view.square(half),
                color,
                egui::Stroke::NONE,
            ));
        }
        if let Some(position) = position {
            let (at, radius) = view.ball(position);
            painter.add(egui::epaint::EllipseShape::filled(
                at + egui::vec2(0.0, radius),
                egui::vec2(1.1 * radius, 0.3 * radius),
                egui::Color32::from_black_alpha(150),
            ));
            painter.circle_filled(at, radius, egui::Color32::WHITE);
        }
        if !with_text {
            return;
        }
        ui.add_space(6.0);
        let text = egui::RichText::new(advice(status, position, half, side >= 180.0))
            .size(font)
            .strong();
        ui.label(if status == Some(BallStatus::Ready) {
            text.color(theme::good(ui.ctx()))
        } else {
            text
        });
    });
}

/// The ground seen from behind the ball, with the target at the top.
struct View {
    rect: egui::Rect,
    /// From the middle to the edge of the drawn ground, in millimetres.
    edge: f64,
}

impl View {
    fn at(&self, position: BallPosition) -> egui::Pos2 {
        let part = |mm: f64| (mm / self.edge).clamp(-1.0, 1.0) as f32;
        let (forward, right) = (part(position.forward), part(position.right));
        let width = egui::lerp(1.0..=FAR_WIDTH, (forward + 1.0) / 2.0);
        self.rect.center() + egui::vec2(right * width, -forward) * self.rect.size() / 2.0
    }

    fn square(&self, half: f64) -> Vec<egui::Pos2> {
        [(1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)]
            .map(|(forward, right)| {
                self.at(BallPosition {
                    forward: forward * half,
                    right: right * half,
                })
            })
            .to_vec()
    }

    /// Center and radius. The ball always stays completely visible.
    fn ball(&self, position: BallPosition) -> (egui::Pos2, f32) {
        let limit = self.edge - BALL_RADIUS_MM;
        let at = self.at(BallPosition {
            forward: position.forward.clamp(-limit, limit),
            right: position.right.clamp(-limit, limit),
        });
        let radius = (BALL_RADIUS_MM / self.edge) as f32 * self.rect.width() / 2.0;
        (at, radius)
    }
}

/// `half` is that of the hitting area. Without `inches` the text is shorter.
fn advice(
    status: Option<BallStatus>,
    position: Option<BallPosition>,
    half: f64,
    inches: bool,
) -> String {
    match (status, position) {
        (None, _) => "Not connected".to_string(),
        (Some(BallStatus::Ready), _) => "Ready".to_string(),
        (Some(BallStatus::Found), Some(position)) => {
            let part = |mm: f64, positive: &str, negative: &str| {
                let way = if mm > 0.0 { negative } else { positive };
                let distance = mm.abs() - half + MARGIN_MM;
                let cm = distance / 10.0;
                let inches = if inches {
                    format!(" ({:.1} in)", distance / 25.4)
                } else {
                    String::new()
                };
                (mm.abs() > half).then(|| format!("{cm:.0} cm{inches} {way}"))
            };
            let parts: Vec<_> = [
                part(position.forward, "forward", "back"),
                part(position.right, "right", "left"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if parts.is_empty() {
                "Hold still...".to_string()
            } else {
                format!("Move the ball {}", parts.join("\nand "))
            }
        }
        _ => "No ball found".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::{RawPosition, SpinMode};
    use super::*;

    fn unit(ball: BallStatus) -> ConnectedUnit {
        ConnectedUnit {
            model: Model::Home,
            firmware: String::new(),
            os_version: String::new(),
            spin: SpinMode::Measured,
            waiting: true,
            ball,
            ball_position: None,
            aligning: false,
            stick: None,
        }
    }

    #[test]
    fn advice_points_back_to_the_hitting_area() {
        let at = |model: Model, forward, right| {
            let position = BallPosition { forward, right };
            let half = model.hitting_area_half();
            advice(Some(BallStatus::Found), Some(position), half, true)
        };
        assert_eq!(
            at(Model::Home, 115.0, 70.0),
            "Move the ball 5 cm (2.0 in) back"
        );
        assert_eq!(
            at(Model::Home, -85.0, -95.0),
            "Move the ball 2 cm (0.8 in) forward\nand 3 cm (1.2 in) right"
        );
        assert_eq!(at(Model::Home, 60.0, -70.0), "Hold still...");
        let far = BallPosition {
            forward: 115.0,
            right: 0.0,
        };
        assert_eq!(
            advice(Some(BallStatus::Found), Some(far), 75.0, false),
            "Move the ball 5 cm back"
        );
        assert_eq!(at(Model::Omni, 115.0, 70.0), "Hold still...");
    }

    #[test]
    fn the_target_is_up_and_far_balls_stay_visible() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(220.0));
        let view = View { rect, edge: 150.0 };
        let at = |forward, right| view.ball(BallPosition { forward, right }).0;
        assert!(at(50.0, 0.0).y < rect.center().y);
        assert!(at(0.0, 50.0).x > rect.center().x);
        assert!(at(100.0, 50.0).x < at(-100.0, 50.0).x, "perspective");
        for far in [-900.0, 900.0] {
            let (center, radius) = view.ball(BallPosition {
                forward: far,
                right: far,
            });
            let ball = egui::Rect::from_center_size(center, egui::Vec2::splat(2.0 * radius));
            assert!(rect.expand(0.01).contains_rect(ball));
        }
    }

    /// Where a real Home accepted the ball, and where it did not.
    #[test]
    fn the_home_area_agrees_with_the_recording() {
        let inside = |(x, y)| {
            let at = Model::Home.ball_position(RawPosition { x, y });
            let half = Model::Home.hitting_area_half();
            at.forward.abs() <= half && at.right.abs() <= half
        };
        let accepted = [(-0.14, -19.99), (-5.07, -13.41), (-23.89, -3.67)];
        assert!(accepted.into_iter().all(inside));
        let refused = [(-113.04, 26.11), (91.0, -32.43), (-232.55, -39.22)];
        assert!(!refused.into_iter().any(inside));
    }

    #[test]
    fn open_while_the_unit_waits_for_the_ball() {
        let mut view = BallView::default();
        let [missing, found, ready] =
            [BallStatus::Missing, BallStatus::Found, BallStatus::Ready].map(unit);
        assert!(!view.is_open(None, true, 0.0));
        assert!(view.is_open(Some(&missing), true, 1.0));
        assert!(!view.is_open(Some(&missing), false, 1.0), "turned off");
        assert!(view.is_open(Some(&missing), true, 500.0));
        assert!(view.is_open(Some(&found), true, 501.0));
        assert!(view.is_open(Some(&ready), true, 502.0));
        assert!(view.is_open(Some(&ready), true, 505.0));
        assert!(!view.is_open(Some(&ready), true, 506.5));
        assert!(view.is_open(Some(&found), true, 507.0), "nudged away");

        let disarmed = ConnectedUnit {
            waiting: false,
            ..unit(BallStatus::Missing)
        };
        assert!(!view.is_open(Some(&disarmed), true, 508.0));
        assert!(!view.is_open(Some(&ready), true, 509.0), "ready at once");
    }

    #[test]
    fn closing_it_by_hand_lasts_until_the_next_ball() {
        let mut view = BallView::default();
        assert!(view.is_open(Some(&unit(BallStatus::Missing)), true, 1.0));
        view.dismissed = true;
        assert!(!view.is_open(Some(&unit(BallStatus::Found)), true, 2.0));
        view.is_open(Some(&unit(BallStatus::Ready)), true, 3.0);
        assert!(view.is_open(Some(&unit(BallStatus::Missing)), true, 9.0));
    }

    #[test]
    fn opened_by_hand_it_stays_open() {
        let mut view = BallView {
            pinned: true,
            ..BallView::default()
        };
        let ready = unit(BallStatus::Ready);
        for (at, unit) in [(1.0, None), (2.0, Some(&ready)), (60.0, Some(&ready))] {
            assert!(view.is_open(unit, true, at) && view.is_open(unit, false, at));
        }
    }
}
