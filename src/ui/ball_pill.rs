//! The ball status pill: the one place that says what a launch monitor
//! reports about the ball ([`pill_for`]) and how that is drawn
//! ([`paint_pill`]), and the small floating window that shows only the pill
//! ([`BallPill`]).
//!
//! The FW 6 ball position video paints the same pill over its picture, so
//! both read the generic [`BallWait`] and run the same code. The window is
//! generic: it reads the monitor-level ball state, never a driver's own
//! data. A driver gets the pill by reporting that state
//! (`SharedContext::set_ball_wait`) and by setting
//! `MonitorCapabilities::ball_status`.
//!
//! It is off by default, one set of settings for every monitor
//! (`Video.BallPillEnabled`, `Video.BallPillWhen`, `Video.BallPillWindow`).

use crate::launch_monitor::{BallState, BallWait, MonitorLinkState, MonitorUiContext};
use crate::settings::BallPillWhen;
use crate::ui::place_controls::WindowOptions;
use crate::ui::theme;
use crate::ui::window_place::PlacedWindow;
use eframe::egui;

const TITLE: &str = "Ball Status Pill";
const WINDOW_SIZE: [f32; 2] = [300.0, 64.0];
/// Wide enough for the longest text at the smallest font.
const MIN_WINDOW_SIZE: [f32; 2] = [170.0, 44.0];

/// Where the Settings page's place controls read and write this window.
pub const PLACE: WindowOptions = WindowOptions {
    name: TITLE,
    get: |settings| &settings.video.ball_pill_window,
    get_mut: |settings| &mut settings.video.ball_pill_window,
};

/// What the pill says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PillTone {
    Error,
    Warning,
    Good,
}

/// The pill for the unit's ball state; nothing while the unit cannot tell.
pub(crate) fn pill_for(ball: BallState) -> Option<(&'static str, PillTone)> {
    match ball {
        BallState::Unknown => None,
        BallState::Missing => Some(("BALL NOT FOUND", PillTone::Error)),
        BallState::Found => Some(("OUT OF HITTING AREA", PillTone::Warning)),
        BallState::Locked => Some(("READY", PillTone::Good)),
    }
}

/// Where the pill sits in its stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PillAnchor {
    /// Near the top edge, over a video.
    Top,
    /// In the middle: the floating window.
    Center,
}

pub(crate) fn paint_pill(
    ui: &egui::Ui,
    stage: egui::Rect,
    text: &str,
    tone: PillTone,
    palette: &theme::Palette,
    anchor: PillAnchor,
) {
    let fill = match tone {
        PillTone::Error => palette.error,
        PillTone::Warning => palette.warning,
        PillTone::Good => palette.good,
    };
    let (galley, rect) = pill_layout(ui.painter(), stage, text, fill, anchor);
    ui.painter().rect_filled(rect, rect.height() * 0.5, fill);
    ui.painter().galley(
        rect.center() - galley.size() * 0.5,
        galley,
        theme::text_on(fill),
    );
}

/// The text and the rounded rectangle behind it. The font grows with the
/// window, to be readable from the tee. In the floating window (`Center`) it
/// also shrinks until the whole pill fits the stage, both ways; over a video
/// (`Top`) only the width rule applies, as before.
fn pill_layout(
    painter: &egui::Painter,
    stage: egui::Rect,
    text: &str,
    fill: egui::Color32,
    anchor: PillAnchor,
) -> (std::sync::Arc<egui::Galley>, egui::Rect) {
    let layout = |font: f32| {
        painter.layout_no_wrap(
            text.to_string(),
            egui::FontId::proportional(font),
            theme::text_on(fill),
        )
    };
    let mut font = (stage.width() * 0.07).clamp(11.0, 40.0);
    let mut galley = layout(font);
    if anchor == PillAnchor::Center {
        let full = galley.size() + egui::vec2(font * 1.6, font * 0.7);
        let fit = (stage.width() / full.x).min(stage.height() / full.y);
        if fit < 1.0 {
            // Sizes are linear in the font; the floor keeps it legible.
            font = (font * fit * 0.98).max(6.0);
            galley = layout(font);
        }
    }
    let pad = egui::vec2(font * 0.8, font * 0.35);
    let center_y = match anchor {
        PillAnchor::Top => stage.top() + pad.y + galley.size().y * 0.5 + font * 0.4,
        PillAnchor::Center => stage.center().y,
    };
    let rect = egui::Rect::from_center_size(
        egui::pos2(stage.center().x, center_y),
        galley.size() + pad * 2.0,
    );
    (galley, rect)
}

/// Whether the ball video popup is open, as that popup reports it each frame.
/// While it is, the pill stays below it.
fn video_popup_flag() -> egui::Id {
    egui::Id::new("ball_video_popup_open")
}

pub(crate) fn report_video_popup(ctx: &egui::Context, open: bool) {
    ctx.data_mut(|d| d.insert_temp(video_popup_flag(), open));
}

fn video_popup_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(video_popup_flag()))
        .unwrap_or(false)
}

/// Whether a user close keeps holding: it ends only when a new ARM was asked
/// for (`UiState::arm_requests` moved since the close), by the user or the
/// simulator. The unit's own re-arm after a shot is not counted there.
fn still_dismissed(dismissed: bool, requests_at_close: u32, requests_now: u32) -> bool {
    dismissed && requests_at_close == requests_now
}

/// What decides whether the floating pill shows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PillWants {
    pub enabled: bool,
    pub when: BallPillWhen,
    /// The active monitor reports a ball state at all.
    pub has_ball_status: bool,
    pub connected: bool,
    pub wait: BallWait,
}

/// The pill to show, or `None` while the window stays closed: off, a monitor
/// without ball info, no link, a unit that cannot tell, or (in the waiting
/// choice) a unit that is not waiting for a ball.
pub(crate) fn visible_pill(wants: &PillWants) -> Option<(&'static str, PillTone)> {
    if !wants.enabled || !wants.has_ball_status || !wants.connected {
        return None;
    }
    if wants.when == BallPillWhen::Waiting && !wants.wait.waiting() {
        return None;
    }
    pill_for(wants.wait.ball)
}

/// The floating window that holds only the pill.
#[derive(Default)]
pub struct BallPill {
    window: Option<PlacedWindow>,
    /// The user closed the window: it stays shut until they (or the
    /// simulator) ask for an ARM again.
    dismissed: bool,
    /// `UiState::arm_requests` when it was closed.
    requests_at_close: u32,
    /// The level the open window was given: below the ball video popup.
    below_video: bool,
}

impl BallPill {
    /// Whether the window is open now.
    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.window.is_some()
    }

    /// Call every frame, before the monitor's own windows so the ball video
    /// popup opens after it and stays above it.
    pub fn show(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        let state = cx.state;
        let video = &state.settings.video;
        let link = cx
            .ctx
            .monitor_status()
            .map(|status| status.link)
            .or(state.monitor_link);
        let wants = PillWants {
            enabled: video.ball_pill_enabled,
            when: video.ball_pill_when,
            has_ball_status: state.monitor_capabilities.ball_status,
            connected: link == Some(MonitorLinkState::Connected),
            wait: state.ball_wait,
        };
        let save = |place: Option<crate::ui::window_place::SavedPlace>| {
            if let Some(place) = place {
                cx.ctx.update_settings(|s| s.video.ball_pill_window = place);
            }
        };
        self.dismissed =
            still_dismissed(self.dismissed, self.requests_at_close, state.arm_requests);
        let shown = visible_pill(&wants).filter(|_| !self.dismissed);
        let Some((text, tone)) = shown else {
            if let Some(mut old) = self.window.take() {
                save(old.close());
            }
            return;
        };
        let mut place = video.ball_pill_window.clone();
        self.window.take_if(|window| !window.follows(&place));
        let window = self.window.get_or_insert_with(|| {
            PlacedWindow::open_borderless(
                egui_ctx,
                TITLE,
                false,
                std::mem::take(&mut place),
                WINDOW_SIZE,
                MIN_WINDOW_SIZE,
            )
        });
        // `PlacedWindow::track` keeps the repaints coming while it is open.
        let scale_percent = state
            .settings
            .application_settings
            .clamped_ui_scale_percent();
        let below = video_popup_open(egui_ctx);
        let level_changed = std::mem::replace(&mut self.below_video, below) != below;
        window.set_on_top(!below);
        let builder = window
            .configure(theme::viewport_builder())
            .with_min_inner_size(MIN_WINDOW_SIZE);
        let id = egui::ViewportId::from_hash_of("ball_status_pill");
        let still_open = theme::show_window(egui_ctx, id, builder, scale_percent, |ctx, ui| {
            save(window.track(ctx));
            if level_changed {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if below {
                    egui::WindowLevel::Normal
                } else {
                    egui::WindowLevel::AlwaysOnTop
                }));
            }
            let area = ctx.screen_rect();
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
            ui.set_clip_rect(area);
            let palette = theme::Palette::of(ctx);
            ui.painter()
                .rect_filled(area, 0.0, theme::video_bg(&palette));
            ui.allocate_rect(area, egui::Sense::hover());
            paint_pill(&ui, area, text, tone, &palette, PillAnchor::Center);
            // Drag it anywhere to move it; the edges and corners resize it.
            let body = ui.interact(area, ui.id().with("move"), egui::Sense::drag());
            if body.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::Move);
            }
            if body.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            crate::ui::window_chrome::edge_resize_zones(ctx);
        });
        if !still_open {
            // Closed by the user (OS close, Alt+F4): stay closed until the
            // next ARM. The saved setting is not touched.
            self.dismissed = true;
            self.requests_at_close = state.arm_requests;
            if let Some(mut closed) = self.window.take() {
                save(closed.close());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wants(when: BallPillWhen, armed: bool, ball: BallState) -> PillWants {
        PillWants {
            enabled: true,
            when,
            has_ball_status: true,
            connected: true,
            wait: BallWait {
                armed,
                processing: false,
                ball,
                spot: None,
            },
        }
    }

    #[test]
    fn the_pill_states_are_the_video_popups() {
        assert_eq!(pill_for(BallState::Unknown), None);
        assert_eq!(
            pill_for(BallState::Missing),
            Some(("BALL NOT FOUND", PillTone::Error))
        );
        assert_eq!(
            pill_for(BallState::Found),
            Some(("OUT OF HITTING AREA", PillTone::Warning))
        );
        assert_eq!(pill_for(BallState::Locked), Some(("READY", PillTone::Good)));
        // One code path: the video popup's names are these.
        assert_eq!(
            crate::launch_monitor::mlm::fw6::ball_video::pill_for(BallState::Locked),
            pill_for(BallState::Locked)
        );
    }

    #[test]
    fn the_video_popup_flag_is_read_back() {
        let ctx = egui::Context::default();
        assert!(!video_popup_open(&ctx));
        report_video_popup(&ctx, true);
        assert!(video_popup_open(&ctx), "pill drops below the popup");
        report_video_popup(&ctx, false);
        assert!(!video_popup_open(&ctx));
    }

    #[test]
    fn a_user_close_holds_until_the_next_arm() {
        // Closed after 3 ARM requests. A shot and the unit's own re-arm do
        // not count as a request: still shut, however often it toggles.
        assert!(still_dismissed(true, 3, 3));
        // Disarm (not counted), then the user's ARM: it may show again.
        assert!(still_dismissed(true, 3, 3));
        assert!(!still_dismissed(true, 3, 4));
        // A simulator-ready trigger counts the same way (wrapping too).
        assert!(!still_dismissed(true, u32::MAX, 0));
        assert!(!still_dismissed(false, 3, 3));
    }

    #[test]
    fn the_pill_fits_its_stage_at_every_size() {
        let ctx = egui::Context::default();
        let sizes = [
            (170.0, 44.0),
            (500.0, 44.0),
            (300.0, 64.0),
            (170.0, 300.0),
            (900.0, 200.0),
            (1400.0, 90.0),
        ];
        let mut checked = 0;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                for (w, h) in sizes {
                    let stage = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                    for text in ["BALL NOT FOUND", "OUT OF HITTING AREA", "READY"] {
                        let (_, rect) = pill_layout(
                            ui.painter(),
                            stage,
                            text,
                            egui::Color32::RED,
                            PillAnchor::Center,
                        );
                        assert!(
                            rect.width() <= w + 0.5 && rect.height() <= h + 0.5,
                            "{text} at {w}x{h}: {:?}",
                            rect.size()
                        );
                        checked += 1;
                    }
                }
            });
        });
        assert_eq!(checked, sizes.len() * 3);
    }

    #[test]
    fn off_shows_nothing() {
        let mut w = wants(BallPillWhen::Connected, true, BallState::Locked);
        w.enabled = false;
        assert_eq!(visible_pill(&w), None);
    }

    #[test]
    fn whole_time_shows_while_connected_whatever_the_arming() {
        let w = wants(BallPillWhen::Connected, false, BallState::Missing);
        assert_eq!(visible_pill(&w), Some(("BALL NOT FOUND", PillTone::Error)));
        let mut off = w;
        off.connected = false;
        assert_eq!(visible_pill(&off), None, "no link, no pill");
    }

    #[test]
    fn waiting_only_needs_an_armed_unit_that_is_not_busy() {
        let idle = wants(BallPillWhen::Waiting, false, BallState::Missing);
        assert_eq!(visible_pill(&idle), None);
        let mut waiting = wants(BallPillWhen::Waiting, true, BallState::Found);
        assert_eq!(
            visible_pill(&waiting),
            Some(("OUT OF HITTING AREA", PillTone::Warning))
        );
        waiting.wait.processing = true;
        assert_eq!(visible_pill(&waiting), None, "a shot is being processed");
    }

    #[test]
    fn a_monitor_without_ball_info_never_shows_it() {
        let mut w = wants(BallPillWhen::Connected, true, BallState::Locked);
        w.has_ball_status = false;
        assert_eq!(visible_pill(&w), None);
        // And a unit that cannot tell has nothing to say.
        let unknown = wants(BallPillWhen::Connected, true, BallState::Unknown);
        assert_eq!(visible_pill(&unknown), None);
    }
}
