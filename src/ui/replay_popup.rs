//! The shot video popup: only the video, without a title bar, above the
//! simulator. It opens after a shot and closes by itself.
//!
//! Its place is on the Settings page. From there it can also be opened to be
//! moved and resized by hand ([`ReplayPopup::adjust`]).

use crate::settings::VideoSettings;
use crate::shot_store::StoredShot;
use crate::state::{SharedContext, UiState};
use crate::ui::place_controls::WindowOptions;
use crate::ui::replay_player::ReplayPlayer;
use crate::ui::theme;
use crate::ui::window_place::{PlacedWindow, SavedPlace};
use eframe::egui;
use std::time::{Duration, Instant};

pub const PLACE: WindowOptions = WindowOptions {
    name: "Shot Video Popup",
    get: |settings| &settings.video.popup_window,
    get_mut: |settings| &mut settings.video.popup_window,
};

const DEFAULT_SIZE: [f32; 2] = [640.0, 360.0];
const MIN_SIZE: [f32; 2] = [160.0, 90.0];
/// Side of the corner that resizes the window.
const GRIP: f32 = 28.0;
/// Closes by then even if the video never played, unless the user is at it.
const MAX_OPEN: Duration = Duration::from_secs(60);

pub struct ReplayPopup {
    /// `None` while there is only the place to choose.
    shot_id: Option<String>,
    player: ReplayPlayer,
    /// The user is choosing the place.
    adjusting: bool,
    window: Option<PlacedWindow>,
    /// The setting the window was opened with.
    opened_for: SavedPlace,
    /// The place chosen so far.
    chosen: Option<SavedPlace>,
    opened_at: Instant,
    ended_at: Option<Instant>,
    /// The user clicked the video, so it stays until the end or a click on x.
    touched: bool,
    /// The mouse was moved over the video and is still there.
    pointed_at: bool,
}

impl ReplayPopup {
    fn new(shot: Option<&StoredShot>, adjusting: bool, settings: &VideoSettings) -> Self {
        let mut player = ReplayPlayer::default();
        if let Some(shot) = shot {
            player.prefer(settings.popup_view, shot);
            player.autoplay();
        }
        Self {
            shot_id: shot.map(|shot| shot.id.clone()),
            player,
            adjusting,
            window: None,
            opened_for: settings.popup_window.clone(),
            chosen: None,
            opened_at: Instant::now(),
            ended_at: None,
            touched: false,
            pointed_at: false,
        }
    }

    /// Play a shot once.
    pub fn play(shot: &StoredShot, settings: &VideoSettings) -> Self {
        Self::new(Some(shot), false, settings)
    }

    /// Let the user choose place and size, with the video of `shot` in it.
    pub fn adjust(shot: Option<&StoredShot>, settings: &VideoSettings) -> Self {
        Self::new(shot, true, settings)
    }

    pub fn is_adjusting(&self) -> bool {
        self.adjusting
    }

    pub fn stop(&mut self) {
        self.player.close();
    }

    /// Draw the window. Returns `false` once it is done with.
    pub fn render(
        &mut self,
        ctx: &SharedContext,
        state: &UiState,
        egui_ctx: &egui::Context,
    ) -> bool {
        let settings = &state.settings.video;
        let scale_percent = state
            .settings
            .application_settings
            .clamped_ui_scale_percent();
        let shot = self.shot_id.as_ref().and_then(|id| {
            let mut shots = state.shot_store.iter();
            shots.find(|shot| shot.id == *id).cloned()
        });
        if shot.is_none() && !self.adjusting {
            return false;
        }
        // Another place was picked in the settings: go there.
        if self.opened_for != settings.popup_window {
            self.opened_for = settings.popup_window.clone();
            self.window = None;
            self.chosen = None;
        }
        let adjusting = self.adjusting;
        let mut window = self.window.take().unwrap_or_else(|| {
            PlacedWindow::open_borderless(
                egui_ctx,
                "MLM2PRO Shot Video",
                adjusting,
                self.opened_for.clone(),
                DEFAULT_SIZE,
                MIN_SIZE,
            )
        });
        let builder = window
            .configure(theme::viewport_builder())
            .with_min_inner_size(MIN_SIZE);
        let id = egui::ViewportId::from_hash_of(("mlm2pro_shot_popup", adjusting));
        let mut done = false;
        let still_open = theme::show_window(egui_ctx, id, builder, scale_percent, |vp_ctx, ui| {
            let moved = window.track(vp_ctx);
            if adjusting {
                self.chosen = moved.or(self.chosen.take());
            }
            // Up to the edges of the window, past the margin of its panel.
            let area = vp_ctx.screen_rect();
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
            ui.set_clip_rect(area);
            ui.painter().rect_filled(area, 0.0, egui::Color32::BLACK);
            if let Some(shot) = &shot {
                let dir = ctx.shots_dir();
                self.player
                    .show_bare(&mut ui, area, shot, &dir, settings.popup_layout);
            }
            done = if adjusting {
                self.adjust_controls(&mut ui, area, ctx, &mut window)
            } else {
                self.play_controls(&mut ui, area, shot.as_ref(), ctx)
            };
        });
        self.window = Some(window);
        let linger = Duration::from_secs(settings.popup_linger_secs.into());
        still_open && !done && (adjusting || !self.is_over(linger, egui_ctx))
    }

    fn is_over(&mut self, linger: Duration, egui_ctx: &egui::Context) -> bool {
        if !self.player.has_ended() {
            self.ended_at = None;
            return !self.touched && self.opened_at.elapsed() > MAX_OPEN + linger;
        }
        egui_ctx.request_repaint_after(Duration::from_millis(100));
        if self.pointed_at {
            return false;
        }
        let ended_at = *self.ended_at.get_or_insert_with(Instant::now);
        ended_at.elapsed() >= linger
    }

    /// Click to pause or play, and an x to close. Returns whether it was used.
    fn play_controls(
        &mut self,
        ui: &mut egui::Ui,
        area: egui::Rect,
        shot: Option<&StoredShot>,
        ctx: &SharedContext,
    ) -> bool {
        let video = ui.interact(area, ui.id().with("video"), egui::Sense::click());
        if let Some(shot) = shot.filter(|_| video.clicked()) {
            self.touched = true;
            self.player.toggle_play(shot, &ctx.shots_dir());
        }
        if !ui.rect_contains_pointer(area) {
            self.pointed_at = false;
            return false;
        }
        // It stays while somebody points at it, but not if it only opened under
        // a mouse that lies still.
        self.pointed_at |= ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
        if self.pointed_at {
            self.ended_at = None;
        }
        let size = egui::Vec2::splat(26.0);
        let corner = egui::Rect::from_min_size(
            egui::pos2(area.right() - size.x - 6.0, area.top() + 6.0),
            size,
        );
        let close = ui.interact(corner, ui.id().with("close"), egui::Sense::click());
        let painter = ui.painter();
        painter.rect_filled(corner, 6.0, egui::Color32::from_black_alpha(170));
        let cross = corner.shrink(8.0);
        let stroke = egui::Stroke::new(2.0_f32, egui::Color32::WHITE);
        painter.line_segment([cross.left_top(), cross.right_bottom()], stroke);
        painter.line_segment([cross.right_top(), cross.left_bottom()], stroke);
        close.clicked()
    }

    /// Drag to move, drag the corner to resize, then save. Returns whether the
    /// user is done.
    fn adjust_controls(
        &mut self,
        ui: &mut egui::Ui,
        area: egui::Rect,
        ctx: &SharedContext,
        window: &mut PlacedWindow,
    ) -> bool {
        let body = ui.interact(area, ui.id().with("move"), egui::Sense::drag());
        if body.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
        }
        let grip = egui::Rect::from_min_max(area.max - egui::Vec2::splat(GRIP), area.max);
        let resize = ui.interact(grip, ui.id().with("resize"), egui::Sense::drag());
        if resize.hovered() || resize.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        }
        // By hand, as not every system can resize a window without a frame.
        if let Some(at) = resize.interact_pointer_pos().filter(|_| resize.dragged()) {
            let size = (at - area.min + egui::Vec2::splat(GRIP / 2.0)).max(MIN_SIZE.into());
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        } else if body.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let stroke = egui::Stroke::new(2.0_f32, egui::Color32::WHITE);
        let painter = ui.painter();
        painter.rect_stroke(area, 0.0, stroke, egui::StrokeKind::Inside);
        for step in [8.0, 14.0, 20.0] {
            let (x, y) = (area.right() - 4.0, area.bottom() - 4.0);
            painter.line_segment([egui::pos2(x - step, y), egui::pos2(x, y - step)], stroke);
        }

        let mut done = false;
        let panel = egui::Rect::from_center_size(
            area.center(),
            egui::vec2((area.width() - 16.0).min(300.0), 64.0),
        );
        let mut ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(panel)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        ui.painter()
            .rect_filled(panel, 8.0, egui::Color32::from_black_alpha(190));
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new("Drag to move, drag the corner to resize")
                    .color(egui::Color32::WHITE)
                    .size(13.0),
            )
            .truncate(),
        );
        ui.horizontal(|ui| {
            ui.add_space(((panel.width() - 130.0) / 2.0).max(4.0));
            if ui.add(theme::accent_button(ui.ctx(), "Save")).clicked() {
                // What was changed a moment ago is not in `chosen` yet.
                if let Some(place) = window.close().or(self.chosen.take()) {
                    self.opened_for = place.clone();
                    ctx.update_settings(|s| s.video.popup_window = place);
                }
                done = true;
            }
            done |= ui.button("Cancel").clicked();
        });
        done
    }
}
