//! The shot video popup: only the video, without a title bar, above the
//! simulator. It opens after a shot and closes by itself.
//!
//! Its place is on the Settings page. From there it can also be opened to be
//! moved and resized by hand ([`ReplayPopup::adjust`]).

use crate::settings::VideoSettings;
use crate::shot_store::{StoredShot, VideoFlag};
use crate::state::{SharedContext, UiState};
use crate::ui::place_controls::WindowOptions;
use crate::ui::replay_player::{ReplayAngle, ReplayPlayer};
use crate::ui::theme;
use crate::ui::window_place::{PlacedWindow, SavedPlace};
use eframe::egui;
use std::path::Path;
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
/// It never cuts off playback: a video that is playing, or a clip the
/// record still expects on its way, keeps the popup open.
const MAX_OPEN: Duration = Duration::from_secs(60);
/// After the last video ended, a clip the record still expects is waited
/// for this long before the popup gives up on it and counts its linger.
const EXPECTED_WAIT: Duration = Duration::from_secs(10);

impl ReplayPopup {
    /// The shot the popup is showing, while it shows one.
    pub(crate) fn shot_id(&self) -> Option<&str> {
        self.shot_id.as_deref()
    }
}
/// A popup whose picture stopped and stayed stopped closes by then, touched
/// or not: nothing comes back into a frozen window.
const SILENT_CLOSE: Duration = Duration::from_secs(30);

/// Test hook: the silent-close bound a test shortened.
#[cfg(test)]
static SILENT_CLOSE_OVERRIDE: std::sync::Mutex<Option<Duration>> = std::sync::Mutex::new(None);

/// The silent-close bound: [`SILENT_CLOSE`], or what a test shortened it to.
fn silent_close() -> Duration {
    #[cfg(test)]
    if let Some(bound) = *SILENT_CLOSE_OVERRIDE.lock().unwrap() {
        return bound;
    }
    SILENT_CLOSE
}

/// Test hook: shortens [`SILENT_CLOSE`] for as long as the guard lives.
#[cfg(test)]
pub(crate) fn shorten_silent_close_for_tests(bound: Duration) -> SilentCloseGuard {
    *SILENT_CLOSE_OVERRIDE.lock().unwrap() = Some(bound);
    SilentCloseGuard
}

/// Restores [`SILENT_CLOSE`] on drop.
#[cfg(test)]
pub(crate) struct SilentCloseGuard;

#[cfg(test)]
impl Drop for SilentCloseGuard {
    fn drop(&mut self) {
        *SILENT_CLOSE_OVERRIDE.lock().unwrap() = None;
    }
}

/// Test hook: the expected-clip wait a test shortened.
#[cfg(test)]
static EXPECTED_WAIT_OVERRIDE: std::sync::Mutex<Option<Duration>> = std::sync::Mutex::new(None);

/// The expected-clip wait: [`EXPECTED_WAIT`], or what a test shortened it to.
fn expected_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = *EXPECTED_WAIT_OVERRIDE.lock().unwrap() {
        return wait;
    }
    EXPECTED_WAIT
}

/// Test hook: shortens [`EXPECTED_WAIT`] for as long as the guard lives.
#[cfg(test)]
pub(crate) fn shorten_expected_wait_for_tests(wait: Duration) -> ExpectedWaitGuard {
    *EXPECTED_WAIT_OVERRIDE.lock().unwrap() = Some(wait);
    ExpectedWaitGuard
}

/// Restores [`EXPECTED_WAIT`] on drop.
#[cfg(test)]
pub(crate) struct ExpectedWaitGuard;

#[cfg(test)]
impl Drop for ExpectedWaitGuard {
    fn drop(&mut self) {
        *EXPECTED_WAIT_OVERRIDE.lock().unwrap() = None;
    }
}

/// The expected-clip wait override is process-wide: a test that shortens the
/// wait and a test that relies on its length must not run at once — the
/// short wait would end the other's wait early. Both take this lock.
#[cfg(test)]
static EXPECTED_WAIT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    /// When the player ended with a clip the record still expects missing;
    /// the wait for that clip starts here and lasts [`EXPECTED_WAIT`].
    waited_since: Option<Instant>,
    /// The user clicked the video, so it stays until the end or a click on x.
    touched: bool,
    /// The mouse was moved over the video and is still there.
    pointed_at: bool,
    /// When the picture last stopped producing frames with nothing more
    /// expected: a popup frozen this long closes, touched or not.
    silent_since: Option<Instant>,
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
            waited_since: None,
            touched: false,
            pointed_at: false,
            silent_since: None,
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

    /// The place the user has dragged the window to, as a test sets it.
    #[cfg(test)]
    pub fn set_chosen_for_test(&mut self, place: SavedPlace) {
        self.chosen = Some(place);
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
        // The popup takes the shape of what it shows once the clips are
        // known, before the first picture: after that — playback started or
        // not — the size stays. While the user chooses the place, the size
        // they pick stays.
        if !adjusting {
            let base = window.base_size();
            if let Some(aspect) = self.player.content_aspect(settings.popup_layout, base) {
                if self.player.may_take_shape() {
                    window.take_shape(egui_ctx, aspect);
                }
            }
        }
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
            ui.painter()
                .rect_filled(area, 0.0, theme::video_bg(&theme::Palette::of(vp_ctx)));
            if let Some(shot) = &shot {
                let dir = ctx.shots_dir();
                // The popup carries neither borders nor labels: the video
                // fills its window.
                // The popup only plays (click to pause, x to close) and
                // never scrubs: playback comes from the display pumps, so a
                // RAM store would only start decoding the whole clip once
                // the playback ended — hundreds of MB for a window about to
                // close. No preload holds nothing; the replay window and
                // the browser keep the chosen preload for their scrubbing.
                self.player.preload = crate::settings::PreloadMode::NoPreload;
                self.player.lossless = settings.lossless_compression;
                self.player.set_overlays(settings.overlay_toggles());
                self.player
                    .show_bare(&mut ui, area, shot, &dir, settings.popup_layout, false);
            }
            done = if adjusting {
                let done = self.adjust_controls(&mut ui, area, ctx, &mut window);
                // The borderless window resizes from every edge and corner,
                // as the main window without its title bar does.
                crate::ui::window_chrome::edge_resize_zones(vp_ctx);
                done
            } else {
                self.play_controls(&mut ui, area, shot.as_ref(), ctx)
            };
        });
        self.window = Some(window);
        let linger = Duration::from_secs(settings.popup_linger_secs.into());
        let shots_dir = ctx.shots_dir();
        still_open
            && !done
            && (adjusting || !self.is_over(linger, shot.as_ref(), &shots_dir, egui_ctx))
    }

    /// Whether the popup is done with: the linger has run. The linger counts
    /// the setting's seconds from the moment **every video that will play has
    /// played** — both of them, not just the first — so a clip still on its
    /// way is waited for, and the safety cap never cuts off a video that is
    /// playing or one that is about to start. Returns whether it is over.
    fn is_over(
        &mut self,
        linger: Duration,
        shot: Option<&StoredShot>,
        shots_dir: &Path,
        egui_ctx: &egui::Context,
    ) -> bool {
        // A clip the record still expects keeps the wait going.
        let more = self.more_clips_coming(shot, shots_dir);
        // The picture stopped with nothing more expected: note when. A popup
        // frozen this long closes, touched or not — nothing comes back into
        // a window that stopped showing a picture.
        if self.player.playing_frames() || self.player.has_ended() || more {
            self.silent_since = None;
        } else {
            self.silent_since.get_or_insert_with(Instant::now);
        }
        if !self.player.has_ended() || more {
            self.ended_at = None;
            // The safety cap: a popup nobody is at, with no video playing or
            // starting and nothing more expected, closes even if nothing ever
            // played. It never applies while a video is playing.
            let idle = !self.player.playing_frames();
            let frozen = self
                .silent_since
                .is_some_and(|since| since.elapsed() > silent_close());
            if self.touched && frozen {
                let id = self.shot_id.as_deref().unwrap_or("the shot");
                crate::crash::log_info(&format!(
                    "Shot Replay: popup gave up on {id} — no picture for {} s",
                    silent_close().as_secs()
                ));
            }
            return (self.touched && frozen)
                || (!self.touched && idle && self.opened_at.elapsed() > MAX_OPEN + linger);
        }
        egui_ctx.request_repaint_after(Duration::from_millis(100));
        if self.pointed_at {
            return false;
        }
        let ended_at = *self.ended_at.get_or_insert_with(Instant::now);
        ended_at.elapsed() >= linger
    }

    /// A clip the record still expects but the disk does not have, waited for
    /// [`EXPECTED_WAIT`] after the last video ended. The wait's start is kept
    /// while there is something to wait for — even once the wait ran out — so
    /// it cannot re-arm from `None` on the next frame; only `false` says there
    /// is nothing more coming.
    fn more_clips_coming(&mut self, shot: Option<&StoredShot>, shots_dir: &Path) -> bool {
        let now = Instant::now();
        let (waited, waiting) = waiting_for_expected(
            shot,
            shots_dir,
            // Only a view that shows both videos waits for the one that is
            // missing; a single video's close timer counts from its own end.
            self.player.angle == ReplayAngle::SideBySide,
            self.player.reached_eof(),
            self.waited_since,
            now,
        );
        self.waited_since = waited;
        waiting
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
        painter.rect_filled(corner, 6.0, theme::video_scrim(170));
        let cross = corner.shrink(8.0);
        let stroke = egui::Stroke::new(2.0_f32, theme::video_text());
        painter.line_segment([cross.left_top(), cross.right_bottom()], stroke);
        painter.line_segment([cross.right_top(), cross.left_bottom()], stroke);
        close.clicked()
    }

    /// Drag to move, drag an edge or corner to resize, then save. Returns whether the
    /// user is done.
    fn adjust_controls(
        &mut self,
        ui: &mut egui::Ui,
        area: egui::Rect,
        ctx: &SharedContext,
        window: &mut PlacedWindow,
    ) -> bool {
        let panel = egui::Rect::from_center_size(
            area.center(),
            egui::vec2((area.width() - 16.0).min(300.0), 64.0),
        );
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
            // The system takes the mouse from the press on: a press that
            // starts the window's move over the buttons would swallow the
            // release, and the click on Save or Cancel would never happen.
            let origin = ui.input(|i| i.pointer.press_origin());
            if origin.is_some_and(|at| press_moves_window(at, area, panel)) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }

        let stroke = egui::Stroke::new(2.0_f32, theme::video_text());
        let painter = ui.painter();
        painter.rect_stroke(area, 0.0, stroke, egui::StrokeKind::Inside);
        for step in [8.0, 14.0, 20.0] {
            let (x, y) = (area.right() - 4.0, area.bottom() - 4.0);
            painter.line_segment([egui::pos2(x - step, y), egui::pos2(x, y - step)], stroke);
        }

        let mut done = false;
        let mut ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(panel)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        ui.painter()
            .rect_filled(panel, 8.0, theme::video_scrim(190));
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new("Drag to move, drag an edge or corner to resize")
                    .color(theme::video_text())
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

/// Whether a press at `at` starts moving the window: anywhere in the window
/// but on the Save/Cancel panel (the buttons need their release), the corner
/// grip and the edge strips (which resize).
fn press_moves_window(at: egui::Pos2, area: egui::Rect, panel: egui::Rect) -> bool {
    let grip = egui::Rect::from_min_max(area.max - egui::Vec2::splat(GRIP), area.max);
    let on_edge = crate::ui::window_chrome::Edge::ALL
        .iter()
        .any(|edge| edge.rect(area).contains(at));
    area.contains(at) && !panel.contains(at) && !grip.contains(at) && !on_edge
}

/// Whether a clip the record still expects but the disk does not have is
/// waited for: the wait starts once the last video ended with it missing and
/// lasts [`EXPECTED_WAIT`], so a clip on its way still plays instead of
/// ending the popup early, and one that never comes does not keep it open
/// for ever. Only a view that shows both videos waits for a missing one — a
/// single video's close timer counts from its own end, and the clip it does
/// not show is no business of the popup.
///
/// Returns the wait's start and whether the wait still runs. The start is
/// kept while the clip is still expected, missing and the videos ended —
/// even once the wait ran out — so the caller cannot start a new one from
/// `None` on the next frame and re-arm the wait for ever; it drops only when
/// there is nothing left to wait for.
fn waiting_for_expected(
    shot: Option<&StoredShot>,
    shots_dir: &Path,
    shows_both: bool,
    ended: bool,
    mut since: Option<Instant>,
    now: Instant,
) -> (Option<Instant>, bool) {
    let Some(shot) = shot else {
        return (None, false);
    };
    if !shows_both {
        return (None, false);
    }
    let expected = shot.video == VideoFlag::Expected;
    let missing = !shot.clip_available(shots_dir, 1) || !shot.clip_available(shots_dir, 2);
    if !expected || !missing || !ended {
        return (None, false);
    }
    let since = *since.get_or_insert(now);
    (
        Some(since),
        now.saturating_duration_since(since) < expected_wait(),
    )
}

#[cfg(test)]
mod tests {
    /// While placing by hand a press moves the window everywhere except on
    /// the Save/Cancel panel (its release must reach the buttons), the corner
    /// grip and the edge strips — and every one of the four sides and the
    /// four corners has a resize strip.
    #[test]
    fn a_press_on_the_buttons_never_starts_the_window_move() {
        use crate::ui::window_chrome::Edge;
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 360.0));
        let panel = egui::Rect::from_center_size(area.center(), egui::vec2(300.0, 64.0));
        assert!(
            !press_moves_window(panel.center(), area, panel),
            "Save / Cancel"
        );
        assert!(
            press_moves_window(egui::pos2(100.0, 100.0), area, panel),
            "the video"
        );
        assert!(
            !press_moves_window(area.max - egui::vec2(3.0, 3.0), area, panel),
            "grip"
        );
        for edge in Edge::ALL {
            let at = edge.rect(area).center();
            assert!(!press_moves_window(at, area, panel), "{edge:?} resizes");
        }
        // Each of the four sides has a zone that reaches its whole length.
        let sides = [
            (Edge::North, egui::pos2(320.0, 1.0)),
            (Edge::South, egui::pos2(320.0, 359.0)),
            (Edge::West, egui::pos2(1.0, 180.0)),
            (Edge::East, egui::pos2(639.0, 180.0)),
        ];
        for (edge, at) in sides {
            assert!(edge.rect(area).contains(at), "{edge:?}");
        }
    }

    use super::*;
    use crate::measurement::ShotRecord;
    use std::time::SystemTime;

    fn shot_with(video: VideoFlag, angles: usize) -> StoredShot {
        let mut shot = StoredShot::new(
            "shot-1".into(),
            SystemTime::UNIX_EPOCH,
            ShotRecord::default(),
        );
        shot.video = video;
        if angles >= 1 {
            shot.angle1 = Some("angle_1.mp4".into());
        }
        if angles >= 2 {
            shot.angle2 = Some("angle_2.mp4".into());
        }
        shot
    }

    /// A popup whose picture stopped closes even when the user touched it:
    /// nothing comes back into a frozen window.
    #[test]
    fn a_frozen_popup_closes_even_when_touched() {
        let _bound = shorten_silent_close_for_tests(Duration::from_millis(50));
        let guard = crate::testdirs::TempDirGuard::new("popup-frozen");
        let dir = guard.path().to_path_buf();
        let shot = shot_with(VideoFlag::None, 0);
        let settings = VideoSettings::default();
        let mut popup = ReplayPopup::play(&shot, &settings);
        popup.touched = true;
        // Playing, but no decoder is producing frames: the picture is frozen.
        popup.player.playing = true;
        let ctx = egui::Context::default();
        let linger = Duration::from_secs(3);
        std::thread::sleep(Duration::from_millis(20));
        assert!(
            !popup.is_over(linger, Some(&shot), &dir, &ctx),
            "not frozen for long yet"
        );
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            popup.is_over(linger, Some(&shot), &dir, &ctx),
            "a frozen popup closes, touched or not"
        );
    }

    /// The close-after timer counts from the end of every video that will
    /// play: a clip the record still expects is waited for a bounded time
    /// after the last video ended, and the wait only starts once they have.
    /// A single video's timer counts from its own end — the clip it does not
    /// show is no business of the wait.
    #[test]
    fn a_clip_still_on_its_way_keeps_the_popup_open_for_a_while() {
        // The wait's length is process-wide overridable: the re-arm test
        // shortens it and must not run at the same time, or the five seconds
        // below would be past its wait.
        let _wait = EXPECTED_WAIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let guard = crate::testdirs::TempDirGuard::new("popup-linger");
        let dir = guard.path();
        // The clips of a shot live in the shot's own folder.
        let shot_dir = dir.join("shot-1");
        std::fs::create_dir_all(&shot_dir).unwrap();
        let now = Instant::now();
        // Nothing to wait for: no shot, nothing expected.
        assert_eq!(
            waiting_for_expected(None, dir, true, true, None, now),
            (None, false)
        );
        let plain = shot_with(VideoFlag::None, 1);
        assert_eq!(
            waiting_for_expected(Some(&plain), dir, true, true, None, now),
            (None, false),
            "no clip expected"
        );
        // Slot 1 is on disk, slot 2 is the one still expected.
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let expected = shot_with(VideoFlag::Expected, 1);
        // The videos have not ended: the wait has not started.
        assert_eq!(
            waiting_for_expected(Some(&expected), dir, true, false, None, now),
            (None, false)
        );
        // The last video ended with the clip missing: the wait starts now.
        let started = waiting_for_expected(Some(&expected), dir, true, true, None, now);
        assert_eq!(started, (Some(now), true));
        // Still within the wait: the popup stays.
        let later = now + Duration::from_secs(5);
        assert_eq!(
            waiting_for_expected(Some(&expected), dir, true, true, started.0, later),
            (Some(now), true)
        );
        // Past it: given up on — the wait's start is kept, so the next frame
        // cannot start a new one from None and re-arm the wait for ever, and
        // the linger counts.
        let later = now + expected_wait() + Duration::from_millis(1);
        assert_eq!(
            waiting_for_expected(Some(&expected), dir, true, true, started.0, later),
            (Some(now), false)
        );
        // Both clips there: nothing to wait for, whatever the flag says.
        std::fs::write(shot_dir.join("angle_2.mp4"), b"clip").unwrap();
        let both = shot_with(VideoFlag::Expected, 2);
        assert_eq!(
            waiting_for_expected(Some(&both), dir, true, true, started.0, now),
            (None, false)
        );
        // A single video's view: its own end is the end of the wait, even
        // with a clip expected and missing.
        std::fs::remove_file(shot_dir.join("angle_2.mp4")).unwrap();
        assert_eq!(
            waiting_for_expected(Some(&expected), dir, false, true, None, now),
            (None, false),
            "one video does not wait for the other"
        );
    }

    /// C5-4: the expected-clip wait must not re-arm itself. Once the wait ran
    /// out, its start used to drop to `None`, and the next frame started a new
    /// one: `more` flipped back true, `ended_at` reset, and the linger never
    /// counted — a touched popup stayed open for ever, an untouched one only
    /// until the 60 s + linger safety cap. The wait's start is kept now, so
    /// the linger counts and the popup closes.
    #[test]
    fn the_expected_wait_does_not_re_arm_and_the_popup_closes() {
        // The wait's length is process-wide overridable: the still-on-its-way
        // test relies on the full wait and must not run at the same time.
        let _hold = EXPECTED_WAIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _wait = shorten_expected_wait_for_tests(Duration::from_millis(80));
        let guard = crate::testdirs::TempDirGuard::new("popup-rearm");
        let dir = guard.path();
        // A shot whose record still expects the second video, and no clip on
        // disk at all: the player ends with the clip missing.
        let shot = shot_with(VideoFlag::Expected, 1);
        let settings = VideoSettings::default();
        let mut popup = ReplayPopup::play(&shot, &settings);
        popup.touched = true;
        popup.player.prefer(ReplayAngle::SideBySide, &shot);
        let ctx = egui::Context::default();
        // The playback ends: no clip is there to play, so every pump is
        // done. stop() clears the autoplay's wait-to-start flag, as the
        // first drawn frame's play_if_ready does.
        popup.player.stop();
        popup.player.playing = true;
        popup.player.tick(&ctx, &shot, dir);
        assert!(popup.player.has_ended(), "the playback ended");
        // The wait runs out, then the linger counts: the popup is over.
        let linger = Duration::from_millis(150);
        let until = Instant::now() + Duration::from_secs(10);
        let mut over = false;
        while Instant::now() < until {
            if popup.is_over(linger, Some(&shot), dir, &ctx) {
                over = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            over,
            "the touched popup closed after the wait ran out and the linger counted"
        );
    }
}
