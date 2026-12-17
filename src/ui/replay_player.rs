//! Shared 2-pump [`ReplayPlayer`] engine for persisted shot clips.
//!
//! * both video angles (Angle 1 / Angle 2 / Side by side), decoded from the
//!   `shots/<id>/angle_*.mp4` clips by `ffmpeg` subprocesses,
//! * **Play / Pause**, a full-width VLC-style seek bar under the video,
//!   frame-step `-1f` / `+1f` buttons for frame-by-frame scrubbing through
//!   impact, and a **playback speed** control (0.1x / 0.25x / 0.5x / 1.0x).
//!
//! Playback comes from the pumps, in the clip's own resolution. Scrubbing and
//! stepping show the frames [`ClipFrames`] holds in memory, so the picture
//! follows the seek bar while it is dragged. If a clip is too large to be held
//! in full resolution, a pump adds the sharp frame once the bar stands still.
//!
//! The standalone replay window and [`crate::ui::replay_browser`] share it, so
//! playback, dual-angle sync, paused stepping, click-seeking, and EOF restart
//! behave identically.

use crate::settings::ReplayLayout;
use crate::shot_store::{self, StoredShot};
use crate::ui::ffmpeg_notice::{self, FfmpegCheck};
use crate::ui::theme;
use crate::ui::video_tiles::{
    dual_tile_size, fit_aspect_inside, paint_tile, truncate_label, upload_texture, DUAL_TILE_MIN_H, DUAL_VIEW_GAP,
    TILE_HEADER_H,
};
use crate::video::{
    ClipFrames, ClipInfo, FramePump, PumpStatus, ReplayTimeline, DEFAULT_HEIGHT, DEFAULT_WIDTH,
    REPLAY_SPEEDS,
};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};

/// Which camera angle(s) a replay shows. Stored by name in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReplayAngle {
    Angle1,
    Angle2,
    #[default]
    SideBySide,
}

impl ReplayAngle {
    pub const ALL: [Self; 3] = [Self::SideBySide, Self::Angle1, Self::Angle2];

    /// As a choice on the Settings page.
    pub fn setting_label(self) -> &'static str {
        match self {
            ReplayAngle::Angle1 => "Video 1 (Down-the-Line)",
            ReplayAngle::Angle2 => "Video 2 (Impact)",
            ReplayAngle::SideBySide => "Both Videos",
        }
    }

    /// This one, or what there is if `shot` does not have it.
    pub fn or_available(self, shot: &StoredShot) -> Self {
        if self.available(shot) {
            self
        } else {
            Self::for_shot(shot)
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReplayAngle::Angle1 => "Angle 1",
            ReplayAngle::Angle2 => "Angle 2",
            ReplayAngle::SideBySide => "Side by side",
        }
    }

    /// Shows every clip of `shot`.
    pub fn for_shot(shot: &StoredShot) -> Self {
        match (&shot.angle1, &shot.angle2) {
            (Some(_), Some(_)) => Self::SideBySide,
            (None, Some(_)) => Self::Angle2,
            _ => Self::Angle1,
        }
    }

    /// Whether `shot` has the clips for this mode. Either one may be missing: the
    /// Impact Vision clip can arrive first, or be the only one.
    pub fn available(self, shot: &StoredShot) -> bool {
        match self {
            ReplayAngle::Angle1 => shot.angle1.is_some(),
            ReplayAngle::Angle2 => shot.angle2.is_some(),
            ReplayAngle::SideBySide => shot.angle1.is_some() && shot.angle2.is_some(),
        }
    }
}

/// Length of the seek bar until the clip's own is known.
pub const NOMINAL_CLIP_SECS: f64 = shot_store::DEFAULT_CLIP_SECS;

/// Transport height assumed before the first frame measures it.
const DEFAULT_TRANSPORT_H: f32 = 72.0;

/// How often to draw while [`ReplayPlayer::needs_repaint`]: fast enough for
/// 60 fps clips, which would stutter otherwise.
pub const REPAINT_INTERVAL: Duration = Duration::from_millis(8);

/// How long the seek bar has to stand still for [`ReplayPlayer::sharpen`].
const SHARPEN_AFTER: Duration = Duration::from_millis(120);

/// Index of the frame a clip with `fps` shows at `seconds`.
fn frame_at(seconds: f64, fps: f64) -> usize {
    // Rounding must not turn the start of a frame into the end of the last one.
    (seconds * fps + 1e-6).floor().max(0.0) as usize
}

/// A replay tile's texture, geometry, and paused-preview gate.
#[derive(Default)]
struct ReplayTile {
    tex: Option<egui::TextureHandle>,
    size: [usize; 2],
    /// When paused and seeking/stepping, allow the newly spawned decoder to
    /// upload one frame at the target timestamp and then pause automatically.
    preview_pending: bool,
}

impl ReplayTile {
    fn clear_texture(&mut self) {
        self.tex = None;
        self.size = [0, 0];
        self.preview_pending = false;
    }

    /// Take the next frame while playing, or the one a paused seek or step
    /// waits for, and then pause again.
    fn next_picture(&mut self, ctx: &egui::Context, id: &str, pump: &FramePump, playing: bool) {
        if !playing && !self.preview_pending {
            return;
        }
        let Some(frame) = pump.next_replay_frame() else {
            return;
        };
        upload_texture(ctx, id, &mut self.tex, &mut self.size, &frame);
        if !playing && self.preview_pending {
            self.preview_pending = false;
            pump.set_paused(true);
        }
    }
}

/// Shared 2-pump replay playback controller used by both the standalone
/// Shot Replay viewport and the inline Shot Replays tab.
pub(crate) struct ReplayPlayer {
    pub angle: ReplayAngle,
    /// What to show of shots that have it.
    preferred: ReplayAngle,
    /// The angle the user has just chosen, see [`Self::take_picked`].
    picked: Option<ReplayAngle>,
    /// A clip arrived that is to be shown, too, once this run has ended.
    joining: bool,
    pub playing: bool,
    /// Play each new clip of the shot by itself.
    autoplay: bool,
    /// Start playing as soon as the clip can be read.
    play_when_ready: bool,
    pub timeline: ReplayTimeline,
    /// Angle 1 (or single-view Angle 2) decoder.
    pump_a: FramePump,
    /// Angle 2 decoder (Side by side).
    pump_b: FramePump,
    tile_a: ReplayTile,
    tile_b: ReplayTile,
    /// The clips of `tile_a` and `tile_b`.
    clip_a: Option<ClipFrames>,
    clip_b: Option<ClipFrames>,
    /// Shot shown last, and whether it had a clip for each angle.
    seen: Option<(String, [bool; 2])>,
    /// What `clip_a` and `clip_b` were opened for: shot id and slots with a clip.
    clips_of: Option<(String, [Option<u8>; 2])>,
    /// Both tiles are to show the frame at the current position as soon as it is
    /// in memory.
    still_wanted: bool,
    /// The seek bar is being dragged. Holds whether to play on afterwards.
    scrubbing: Option<bool>,
    /// When the seek bar last moved, until the frame there was sharpened.
    sharpen_since: Option<Instant>,
    /// Size of a tile on the screen, in pixels.
    tile_px: egui::Vec2,
    /// True once playback ended at EOF (even if the clip finished earlier than
    /// the nominal `timeline.duration`), so the next Play restarts from 0.0.
    reached_eof: bool,
    /// Last repaint stamp while actively running — drives [`ReplayTimeline::advance`].
    last_tick: Option<Instant>,
    /// Height of the transport rows on the last frame (space kept free under
    /// the video).
    transport_h: f32,
    ffmpeg: FfmpegCheck,
}

impl Default for ReplayPlayer {
    fn default() -> Self {
        Self::new(shot_store::DEFAULT_CLIP_FPS, ReplayAngle::Angle1)
    }
}

impl ReplayPlayer {
    pub(crate) fn new(fps: u32, angle: ReplayAngle) -> Self {
        Self {
            angle,
            preferred: ReplayAngle::default(),
            picked: None,
            joining: false,
            playing: false,
            autoplay: false,
            play_when_ready: false,
            timeline: ReplayTimeline::new(NOMINAL_CLIP_SECS, fps.max(1) as f64),
            pump_a: FramePump::default(),
            pump_b: FramePump::default(),
            tile_a: ReplayTile::default(),
            tile_b: ReplayTile::default(),
            clip_a: None,
            clip_b: None,
            seen: None,
            clips_of: None,
            still_wanted: false,
            scrubbing: None,
            sharpen_since: None,
            tile_px: egui::Vec2::ZERO,
            reached_eof: false,
            last_tick: None,
            transport_h: DEFAULT_TRANSPORT_H,
            ffmpeg: FfmpegCheck::default(),
        }
    }

    /// No video can be played on this computer, see [`ffmpeg_notice`].
    pub(crate) fn ffmpeg_missing(&mut self) -> bool {
        self.ffmpeg.missing()
    }

    /// Play the shot without being asked to, and again from the start if its
    /// second clip arrives after the first one has ended.
    pub(crate) fn autoplay(&mut self) {
        self.autoplay = true;
        self.play_when_ready = true;
    }

    /// Show `angle` of `shot`, and of those after it, as far as they have it.
    pub(crate) fn prefer(&mut self, angle: ReplayAngle, shot: &StoredShot) {
        self.preferred = angle;
        self.angle = angle.or_available(shot);
    }

    /// The angle the user has chosen since the last call, to be remembered.
    pub(crate) fn take_picked(&mut self) -> Option<ReplayAngle> {
        self.picked.take()
    }

    /// Played to the end, with nothing more to come.
    pub(crate) fn has_ended(&self) -> bool {
        self.reached_eof && !self.playing && !self.play_when_ready && !self.joining
    }

    /// Only the video, filling `area`, for [`crate::ui::replay_popup`].
    pub(crate) fn show_bare(
        &mut self,
        ui: &mut egui::Ui,
        area: egui::Rect,
        shot: &StoredShot,
        shots_dir: &Path,
        layout: ReplayLayout,
    ) {
        self.show_new_clips(shot, shots_dir);
        self.tick(ui.ctx(), shot, shots_dir);
        let both = self.angle == ReplayAngle::SideBySide;
        let [a, b] = match layout {
            _ if !both => [area, area],
            ReplayLayout::SideBySide => {
                let (a, b) = area.split_left_right_at_fraction(0.5);
                [a, b]
            }
            ReplayLayout::Stacked => {
                let (a, b) = area.split_top_bottom_at_fraction(0.5);
                [a, b]
            }
        };
        self.tile_px = a.size() * ui.ctx().pixels_per_point();
        let playing = self.playing;
        let tiles = [
            (&mut self.tile_a, &self.pump_a, a, "popup_a"),
            (&mut self.tile_b, &self.pump_b, b, "popup_b"),
        ];
        for (tile, pump, rect, id) in tiles.into_iter().take(if both { 2 } else { 1 }) {
            tile.next_picture(ui.ctx(), id, pump, playing);
            let Some(tex) = &tile.tex else { continue };
            let [w, h] = tex.size();
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            let rect = fit_aspect_inside(rect, w as f32 / h.max(1) as f32);
            ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
        }
        self.play_if_ready(shot, shots_dir);
        if self.needs_repaint() {
            ui.ctx().request_repaint_after(REPAINT_INTERVAL);
        }
    }

    /// Start what [`Self::autoplay`] asked for.
    fn play_if_ready(&mut self, shot: &StoredShot, shots_dir: &Path) {
        if self.play_when_ready && self.clip_a.as_ref().is_none_or(ClipFrames::is_probed) {
            self.play_when_ready = false;
            self.restart_from_zero(shot, shots_dir);
        }
    }

    /// Everything about a shot: its numbers, the angles, the video and its
    /// controls. All replay windows show this.
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
        id_prefix: &str,
    ) {
        if self.ffmpeg_missing() {
            // Clips opened now would stay unreadable after FFmpeg is installed.
            let play = self.play_when_ready || self.playing;
            self.close();
            self.play_when_ready = play;
            render_metrics(ui, shot);
            ui.separator();
            ffmpeg_notice::show(ui);
            return;
        }
        self.show_new_clips(shot, shots_dir);
        self.tick(ui.ctx(), shot, shots_dir);
        render_metrics(ui, shot);
        ui.add_space(6.0);
        self.render_angle_bar(ui, shot, shots_dir);
        ui.separator();
        if self.render_tiles(ui, shot, id_prefix) {
            self.toggle_play(shot, shots_dir);
        }
        self.render_transport(ui, shot, shots_dir, id_prefix);
        // Now that the size of the video is known.
        self.play_if_ready(shot, shots_dir);
        // Only while playing or awaiting a paused preview frame.
        if self.needs_repaint() {
            ui.ctx().request_repaint_after(REPAINT_INTERVAL);
        }
    }

    /// The clips of a shot arrive one after the other. Show the second one as
    /// well, unless only the first is wanted: at the position of the first, or,
    /// while a new shot plays by itself, after that has ended. Both then play
    /// from the start, instead of the picture freezing halfway.
    fn show_new_clips(&mut self, shot: &StoredShot, shots_dir: &Path) {
        let clips = [shot.angle1.is_some(), shot.angle2.is_some()];
        let seen = self.seen.replace((shot.id.clone(), clips));
        let same = seen.as_ref().is_some_and(|(id, _)| *id == shot.id);
        let arrived = same && seen.is_some_and(|(_, before)| before != clips);
        self.joining = arrived || (same && self.joining);
        if !self.joining || (self.autoplay && self.playing) {
            return;
        }
        self.joining = false;
        let angle = self.preferred.or_available(shot);
        if self.angle == angle {
            return;
        }
        self.angle = angle;
        self.tile_a.clear_texture();
        self.tile_b.clear_texture();
        if self.playing {
            self.start_pumps(shot, shots_dir);
        } else {
            self.pump_a.stop();
            self.pump_b.stop();
            self.still_wanted = true;
            self.play_when_ready |= self.autoplay && self.reached_eof;
        }
    }

    /// Re-initialize timeline and angle for a newly selected shot while
    /// preserving the user's chosen playback speed.
    pub(crate) fn configure_for_shot(&mut self, shot: &StoredShot) {
        self.stop();
        self.tile_a.clear_texture();
        self.tile_b.clear_texture();
        let speed = self.timeline.speed;
        self.timeline = ReplayTimeline::new(NOMINAL_CLIP_SECS, shot.clip_fps.max(1) as f64);
        self.timeline.set_speed(speed);
        self.angle = self.preferred.or_available(shot);
    }

    /// Pause playback without tearing down decoders or losing the timeline position.
    pub(crate) fn pause(&mut self) {
        self.playing = false;
        self.timeline.playing = false;
        self.tile_a.preview_pending = false;
        self.tile_b.preview_pending = false;
        self.pump_a.set_paused(true);
        self.pump_b.set_paused(true);
        self.last_tick = None;
    }

    /// Stop both decoders and reset playback position to `0.0`.
    pub(crate) fn stop(&mut self) {
        self.pump_a.stop();
        self.pump_b.stop();
        self.playing = false;
        self.timeline.playing = false;
        self.tile_a.preview_pending = false;
        self.tile_b.preview_pending = false;
        self.still_wanted = false;
        self.play_when_ready = false;
        self.scrubbing = None;
        self.sharpen_since = None;
        self.reached_eof = false;
        self.last_tick = None;
        self.timeline.seek(0.0);
    }

    /// [`Self::stop`], and free the clips' frames.
    pub(crate) fn close(&mut self) {
        self.stop();
        (self.clip_a, self.clip_b, self.clips_of) = (None, None, None);
    }

    /// Open the clips the current angle shows, unless they are.
    fn open_clips(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: Option<&egui::Context>) {
        let slots = match self.angle {
            ReplayAngle::Angle1 => [Some(1), None],
            ReplayAngle::Angle2 => [Some(2), None],
            ReplayAngle::SideBySide => [Some(1), Some(2)],
        };
        let stored = [&shot.angle1, &shot.angle2];
        let slots = slots
            .map(|slot: Option<u8>| slot.filter(|slot| stored[usize::from(slot - 1)].is_some()));
        let wanted = (shot.id.clone(), slots);
        if self.clips_of.as_ref() == Some(&wanted) {
            return;
        }
        let open = |slot: Option<u8>| {
            let path = shot_store::shot_video_path(shots_dir, shot, slot?)?;
            let ctx = ctx.cloned();
            Some(ClipFrames::open(&path, move || {
                if let Some(ctx) = &ctx {
                    ctx.request_repaint();
                }
            }))
        };
        (self.clip_a, self.clip_b) = (open(slots[0]), open(slots[1]));
        self.clips_of = Some(wanted);
    }

    /// Give the timeline the clips' real length and frame rate. Side by side ends
    /// with the shorter clip.
    fn sync_timeline(&mut self) {
        let clips = [&self.clip_a, &self.clip_b].into_iter().flatten();
        let durations = clips.filter_map(ClipFrames::duration);
        let Some(duration) = durations.reduce(f64::min) else {
            return;
        };
        if let Some(info) = self.clip_a.as_ref().and_then(ClipFrames::info) {
            self.timeline.fps = info.fps as f64;
        }
        if self.timeline.duration != duration {
            self.timeline.duration = duration;
            self.timeline.seek(self.timeline.position);
        }
    }

    /// Index of the frame at the current position.
    fn frame_index(&self) -> usize {
        let last = (self.timeline.frame_count() - 1).max(0);
        self.timeline.frame_index().clamp(0, last) as usize
    }

    /// Put the frames at the current position on the tiles, if they are in memory.
    fn show_still(&mut self, ctx: &egui::Context) {
        let index = self.frame_index();
        let seconds = index as f64 / self.timeline.fps;
        let mut missing = false;
        for (clip, tile, id) in [
            (&self.clip_a, &mut self.tile_a, "replay_still_a"),
            (&self.clip_b, &mut self.tile_b, "replay_still_b"),
        ] {
            let Some(clip) = clip else { continue };
            // The two clips have different frame rates: 40 and 3 fps.
            let fps = clip.info().map_or(self.timeline.fps, |info| info.fps as f64);
            match clip.frame(frame_at(seconds, fps)) {
                Some(frame) => {
                    upload_texture(ctx, id, &mut tile.tex, &mut tile.size, &frame);
                }
                None => missing = true,
            }
        }
        self.still_wanted = missing;
    }

    /// The position was changed by the user and stays there for now.
    fn settle(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: &egui::Context) {
        self.reached_eof = false;
        if self.playing {
            self.start_pumps(shot, shots_dir);
            return;
        }
        self.open_clips(shot, shots_dir, Some(ctx));
        self.pump_a.stop();
        self.pump_b.stop();
        self.show_still(ctx);
        self.sharpen(shot, shots_dir);
    }

    /// Let a decoder show the current frame if the one in memory is too small.
    fn sharpen(&mut self, shot: &StoredShot, shots_dir: &Path) {
        self.sharpen_since = None;
        let width = self.shown_width();
        let clips = [&self.clip_a, &self.clip_b];
        if !clips.into_iter().flatten().all(|c| c.is_sharp(width)) {
            self.start_pumps(shot, shots_dir);
        }
    }

    /// Pixels a clip's width takes on the screen, at most.
    fn shown_width(&self) -> u32 {
        match self.tile_px.x {
            x if x >= 1.0 => x.ceil() as u32,
            _ => u32::MAX,
        }
    }

    /// Size to decode a clip in: its own, or what the window shows of it. 1080p
    /// at least, so that enlarging the window does no harm.
    fn decode_size(&self, info: ClipInfo) -> (u32, u32) {
        let (w, h) = (info.width as f32, info.height as f32);
        let shown = (self.tile_px.x / w).min(self.tile_px.y / h);
        let scale = shown.max((1920.0 * 1080.0 / (w * h)).sqrt());
        if scale >= 1.0 {
            return (info.width, info.height);
        }
        let even = |side: f32| ((side * scale / 2.0).round() as u32 * 2).max(2);
        (even(w), even(h))
    }

    /// `true` when the next Play press should rewind to `0.0` before launching
    /// decoders (nominal end, pump `Finished`, or an earlier clip EOF).
    pub(crate) fn should_restart_from_zero(&self) -> bool {
        self.reached_eof
            || self.timeline.position >= self.timeline.duration
            || matches!(self.pump_a.status(), PumpStatus::Finished)
            || (self.angle == ReplayAngle::SideBySide
                && matches!(self.pump_b.status(), PumpStatus::Finished))
    }

    /// `true` while decoders are actively producing frames or waiting for a
    /// paused seek/step preview frame.
    pub(crate) fn needs_repaint(&self) -> bool {
        self.playing
            || self.play_when_ready
            || self.still_wanted
            || self.sharpen_since.is_some()
            || self.tile_a.preview_pending
            || self.tile_b.preview_pending
            || (self.pump_a.is_running() && !self.pump_a.is_paused())
            || (self.pump_b.is_running() && !self.pump_b.is_paused())
    }

    /// Record EOF so playback pauses cleanly and the next Play restarts at `0.0`.
    fn mark_eof(&mut self) {
        self.playing = false;
        self.timeline.playing = false;
        self.reached_eof = true;
        self.tile_a.preview_pending = false;
        self.tile_b.preview_pending = false;
        self.pump_a.set_paused(true);
        self.pump_b.set_paused(true);
        self.last_tick = None;
    }

    /// Pure timeline advancement helper: advances only when playing AND
    /// `pump_a` has delivered at least one frame (`PumpStatus::Running`).
    fn advance_timeline_if_running(&mut self, dt: f64, pump_a_running: bool) -> bool {
        if !self.playing || !pump_a_running {
            return false;
        }
        self.timeline.playing = true;
        self.timeline.advance(dt)
    }

    /// Arm paused-preview state for newly spawned decoders when seeking or
    /// stepping while paused.
    fn arm_paused_preview(&mut self, started_a: bool, started_b: bool) {
        self.tile_a.preview_pending = started_a;
        self.tile_b.preview_pending = started_b;
        if !started_a {
            self.pump_a.set_paused(true);
        }
        if !started_b {
            self.pump_b.set_paused(true);
        }
    }

    /// (Re)start decoders for the current angle at `self.timeline.position`.
    pub(crate) fn start_pumps(&mut self, shot: &StoredShot, shots_dir: &Path) {
        self.open_clips(shot, shots_dir, None);
        let infos =
            [&self.clip_a, &self.clip_b].map(|c| c.as_ref().and_then(ClipFrames::wait_info));
        let sizes = infos.map(|info| info.map(|info| self.decode_size(info)));
        self.sync_timeline();
        self.still_wanted = false;
        // A little early, so that rounding cannot skip the frame.
        let start = ((self.frame_index() as f64 - 0.25) / self.timeline.fps).max(0.0);

        let slots: [Option<u8>; 2] = match self.angle {
            ReplayAngle::Angle1 => [Some(1), None],
            ReplayAngle::Angle2 => [Some(2), None],
            ReplayAngle::SideBySide => [Some(1), Some(2)],
        };
        let pumps = [&mut self.pump_a, &mut self.pump_b];
        let mut started = [false; 2];
        for (i, pump) in pumps.into_iter().enumerate() {
            let path = slots[i].and_then(|slot| shot_store::shot_video_path(shots_dir, shot, slot));
            let Some(path) = path else {
                pump.stop();
                continue;
            };
            let (width, height, fps) = infos[i].map_or(
                (DEFAULT_WIDTH, DEFAULT_HEIGHT, shot.clip_fps.max(1)),
                |info| {
                    let (width, height) = sizes[i].unwrap_or((info.width, info.height));
                    (width, height, info.fps)
                },
            );
            started[i] = pump
                .start_file(&path.to_string_lossy(), start, width, height, fps)
                .is_ok();
        }
        let [started_a, started_b] = started;

        self.pump_a.set_speed(self.timeline.speed);
        self.pump_b.set_speed(self.timeline.speed);

        if self.playing {
            self.tile_a.preview_pending = false;
            self.tile_b.preview_pending = false;
            self.pump_a.set_paused(false);
            self.pump_b.set_paused(false);
        } else {
            self.arm_paused_preview(started_a, started_b);
        }

        self.reached_eof = false;
        self.last_tick = None;
    }

    /// Jump to `0.0` and start playing immediately.
    pub(crate) fn restart_from_zero(&mut self, shot: &StoredShot, shots_dir: &Path) {
        self.timeline.seek(0.0);
        self.playing = true;
        self.timeline.playing = true;
        self.reached_eof = false;
        self.last_tick = None;
        self.start_pumps(shot, shots_dir);
    }

    /// Toggle Play/Pause, restarting from `0.0` if at EOF or relaunching if
    /// decoders are not yet running.
    pub(crate) fn toggle_play(&mut self, shot: &StoredShot, shots_dir: &Path) {
        if self.playing {
            self.pause();
            return;
        }
        let restart_zero = self.should_restart_from_zero();
        self.playing = true;
        self.timeline.playing = true;
        self.tile_a.preview_pending = false;
        self.tile_b.preview_pending = false;
        self.last_tick = None;

        if restart_zero {
            self.timeline.seek(0.0);
            self.reached_eof = false;
            self.start_pumps(shot, shots_dir);
            return;
        }

        let need_b = self.angle == ReplayAngle::SideBySide && shot.video_count() >= 2;
        if !self.pump_a.is_running() || (need_b && !self.pump_b.is_running()) {
            self.start_pumps(shot, shots_dir);
        } else {
            self.pump_a.set_paused(false);
            self.pump_b.set_paused(false);
        }
    }

    /// Advance timeline bookkeeping, handle EOF, clear exhausted previews, and
    /// keep both pumps' pause gates synchronized with `self.playing`.
    pub(crate) fn tick(&mut self, ctx: &egui::Context, shot: &StoredShot, shots_dir: &Path) {
        self.open_clips(shot, shots_dir, Some(ctx));
        self.sync_timeline();
        if self.still_wanted {
            self.show_still(ctx);
        }
        let now = Instant::now();
        let pump_a_running = matches!(self.pump_a.status(), PumpStatus::Running);
        let reached_end = if self.playing && pump_a_running {
            let dt = self
                .last_tick
                .map(|t| now.saturating_duration_since(t).as_secs_f64())
                .unwrap_or(0.0);
            self.last_tick = Some(now);
            self.advance_timeline_if_running(dt, true)
        } else {
            // Do not advance while paused or while ffmpeg is still Starting.
            self.last_tick = None;
            false
        };
        if reached_end {
            self.mark_eof();
        }

        let eof_a =
            matches!(self.pump_a.status(), PumpStatus::Finished) && self.pump_a.buffered().0 == 0;
        let eof_b = self.angle == ReplayAngle::SideBySide
            && matches!(self.pump_b.status(), PumpStatus::Finished)
            && self.pump_b.buffered().0 == 0;
        if (eof_a || eof_b) && self.playing {
            self.mark_eof();
        }

        // If a paused preview seek landed past real clip EOF (or failed) with
        // no frame left to drain, stop waiting so the UI stops spinning.
        if self.tile_a.preview_pending && !self.pump_a.is_running() && self.pump_a.buffered().0 == 0
        {
            self.tile_a.preview_pending = false;
            self.pump_a.set_paused(true);
        }
        if self.tile_b.preview_pending && !self.pump_b.is_running() && self.pump_b.buffered().0 == 0
        {
            self.tile_b.preview_pending = false;
            self.pump_b.set_paused(true);
        }

        // Self-heal pause gate for BOTH pump_a and pump_b (without fighting an
        // in-flight paused preview frame).
        let want_paused_a = !self.playing && !self.tile_a.preview_pending;
        if self.pump_a.produced() > 0 && self.pump_a.is_paused() != want_paused_a {
            self.pump_a.set_paused(want_paused_a);
        }
        let want_paused_b = !self.playing && !self.tile_b.preview_pending;
        if self.pump_b.produced() > 0 && self.pump_b.is_paused() != want_paused_b {
            self.pump_b.set_paused(want_paused_b);
        }
    }

    /// Angle selection bar (`Angle 1` / `Angle 2` / `Side by side`).
    pub(crate) fn render_angle_bar(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Angle:").strong());
            for angle in [
                ReplayAngle::Angle1,
                ReplayAngle::Angle2,
                ReplayAngle::SideBySide,
            ] {
                let available = angle.available(shot);
                let selected = self.angle == angle;
                let resp = ui
                    .add_enabled_ui(available, |ui| {
                        theme::pill_tab_button(ui, angle.label(), selected, 30.0)
                    })
                    .inner;
                let clicked = resp.clicked();
                if !available {
                    resp.on_disabled_hover_text(format!(
                        "This shot has no clip for {}",
                        angle.label()
                    ));
                }
                if clicked && self.angle != angle {
                    self.angle = angle;
                    self.preferred = angle;
                    self.picked = Some(angle);
                    self.joining = false;
                    self.tile_a.clear_texture();
                    self.tile_b.clear_texture();
                    self.start_pumps(shot, shots_dir);
                }
            }
            ui.separator();
            ui.label(
                egui::RichText::new(format!(
                    "{} clip(s) stored · {} fps",
                    shot.video_count(),
                    self.timeline.fps
                ))
                .weak(),
            );
        });
    }

    /// Single or side-by-side equal-width video tiles filling the available
    /// width, leaving room below for [`Self::render_transport`]. Returns whether
    /// a video was clicked.
    pub(crate) fn render_tiles(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        id_prefix: &str,
    ) -> bool {
        let mut clicked = false;
        let frame = ui.available_size();
        let two_up = self.angle == ReplayAngle::SideBySide && shot.video_count() >= 2;
        // The video gives way, so that the controls below stay in the window.
        let spacing = ui.spacing().item_spacing.y;
        let avail_h = (frame.y - self.transport_h - spacing).max(DUAL_TILE_MIN_H);
        let tiles = if two_up { 2.0 } else { 1.0 };
        self.tile_px = egui::vec2(frame.x / tiles, avail_h) * ui.ctx().pixels_per_point();
        if two_up {
            let tile = dual_tile_size(egui::vec2(frame.x, avail_h), DUAL_VIEW_GAP);
            let id_a = format!("{id_prefix}_angle1");
            let id_b = format!("{id_prefix}_angle2");
            ui.horizontal(|ui| {
                // Only the explicit gap between the tiles, so the row is
                // exactly as wide as the seek bar below it.
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(tile, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    clicked |= replay_tile_ui(
                        ui,
                        &id_a,
                        &mut self.tile_a,
                        &self.pump_a,
                        self.playing,
                        "Angle 1",
                        tile,
                    );
                });
                ui.add_space(DUAL_VIEW_GAP);
                ui.allocate_ui_with_layout(tile, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    clicked |= replay_tile_ui(
                        ui,
                        &id_b,
                        &mut self.tile_b,
                        &self.pump_b,
                        self.playing,
                        "Angle 2",
                        tile,
                    );
                });
            });
        } else {
            let label = if self.angle == ReplayAngle::Angle2 {
                "Angle 2"
            } else {
                "Angle 1"
            };
            let id_a = format!("{id_prefix}_angle1");
            clicked = replay_tile_ui(
                ui,
                &id_a,
                &mut self.tile_a,
                &self.pump_a,
                self.playing,
                label,
                egui::vec2(frame.x.max(200.0), avail_h),
            );
        }
        clicked
    }

    /// VLC-style transport: a full-width seek bar directly under the video,
    /// then Play/Pause, frame steps, speed and the `current / total` readout.
    /// Records its own height so [`Self::render_tiles`] leaves exactly enough
    /// room for it.
    pub(crate) fn render_transport(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
        id_salt: &str,
    ) {
        let top = ui.cursor().min.y;
        let _ = self.render_seek_bar(ui, shot, shots_dir);
        ui.horizontal_wrapped(|ui| {
            let playing = self.scrubbing.unwrap_or(self.playing);
            let play_btn = ui.add(
                egui::Button::new(
                    egui::RichText::new(if playing { "Pause" } else { "Play" }).strong(),
                )
                .min_size(egui::vec2(84.0, 30.0)),
            );
            if play_btn.clicked() {
                self.toggle_play(shot, shots_dir);
            }

            if ui.button("|<").on_hover_text("Replay from start").clicked() {
                self.restart_from_zero(shot, shots_dir);
            }

            if ui
                .button("-1f")
                .on_hover_text("Step one frame back")
                .clicked()
            {
                self.timeline
                    .seek(self.frame_index() as f64 / self.timeline.fps);
                self.timeline.step_frames(-1);
                self.settle(shot, shots_dir, ui.ctx());
            }

            if ui
                .button("+1f")
                .on_hover_text("Step one frame forward")
                .clicked()
            {
                self.timeline
                    .seek(self.frame_index() as f64 / self.timeline.fps);
                self.timeline.step_frames(1);
                self.settle(shot, shots_dir, ui.ctx());
            }

            if ui.button("Stop").clicked() {
                self.stop();
            }

            ui.separator();

            ui.label(egui::RichText::new("Speed:").strong());
            let mut speed = self.timeline.speed;
            egui::ComboBox::from_id_salt((id_salt, "replay_speed"))
                .selected_text(format!("{speed:.2}x"))
                .width(80.0)
                .show_ui(ui, |ui| {
                    for s in REPLAY_SPEEDS {
                        if ui
                            .selectable_value(&mut speed, s, format!("{s:.2}x"))
                            .clicked()
                        {
                            self.timeline.set_speed(s);
                            self.pump_a.set_speed(s);
                            self.pump_b.set_speed(s);
                        }
                    }
                });

            ui.separator();
            ui.label(
                egui::RichText::new(self.timeline.label())
                    .monospace()
                    .strong(),
            );
            ui.label(egui::RichText::new(self.timeline.frame_label()).weak());
        });
        let height = (ui.cursor().min.y - top).max(0.0);
        if (height - self.transport_h).abs() > 0.5 {
            // The video still has the size for the old one.
            ui.ctx().request_repaint();
        }
        self.transport_h = height;
    }

    /// Seek bar spanning the full width of the video area. The picture follows it
    /// while it is dragged; playback goes on when it is released.
    fn render_seek_bar(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
    ) -> egui::Rect {
        let mut pos = self.timeline.position;
        let resp = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = ui.available_width().max(40.0);
                ui.add(
                    egui::Slider::new(&mut pos, 0.0..=self.timeline.duration.max(0.001))
                        .show_value(false)
                        .smart_aim(false)
                        .trailing_fill(true),
                )
            })
            .inner;
        if resp.changed() {
            self.scrub_to(pos, ui.ctx());
        }
        if self
            .sharpen_since
            .is_some_and(|t| t.elapsed() >= SHARPEN_AFTER)
        {
            self.sharpen(shot, shots_dir);
        }
        if self.scrubbing.is_some() && !resp.is_pointer_button_down_on() {
            self.end_scrub(shot, shots_dir, ui.ctx());
        }
        resp.rect
    }

    fn scrub_to(&mut self, secs: f64, ctx: &egui::Context) {
        if self.scrubbing.is_none() {
            self.scrubbing = Some(self.playing);
            self.pause();
        }
        self.pump_a.stop();
        self.pump_b.stop();
        self.tile_a.preview_pending = false;
        self.tile_b.preview_pending = false;
        self.sharpen_since = Some(Instant::now());
        self.reached_eof = false;
        self.timeline.seek(secs);
        self.show_still(ctx);
    }

    fn end_scrub(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: &egui::Context) {
        let resume = self.scrubbing.take() == Some(true);
        // Nothing left to play at the end.
        self.playing = resume && self.timeline.position < self.timeline.duration;
        self.settle(shot, shots_dir, ctx);
    }
}

/// Impact and flight numbers of the shot.
fn render_metrics(ui: &mut egui::Ui, shot: &StoredShot) {
    let s = &shot.shot;
    let ball_speed = format!("{:.1}", s.ball_speed);
    let club_speed = format!("{:.1}", s.club_speed);
    let smash = format!("{:.2}", s.smash_factor);
    let spin_rate = format!("{:.0}", s.spin_rate);
    let spin_axis = format!("{:.1}", s.spin_axis);
    let back_spin = format!("{:.0}", s.back_spin);
    let side_spin = format!("{:.0}", s.side_spin);
    let hla = format!("{:.1}", s.hla);
    let vla = format!("{:.1}", s.vla);
    let attack = s.attack_angle.map(|a| format!("{a:.1}"));
    let path = s.club_path.map(|a| format!("{a:.1}"));
    let mut metrics: Vec<(&str, &str, &str)> = vec![
        ("Result", s.result.as_str(), ""),
        ("Club", s.club.as_str(), ""),
        ("Ball Speed", ball_speed.as_str(), "mph"),
        ("Club Speed", club_speed.as_str(), "mph"),
        ("Smash", smash.as_str(), ""),
        ("Spin Rate", spin_rate.as_str(), "rpm"),
        ("Spin Axis", spin_axis.as_str(), "°"),
        ("Back Spin", back_spin.as_str(), "rpm"),
        ("Side Spin", side_spin.as_str(), "rpm"),
        ("Launch H", hla.as_str(), "°"),
        ("Launch V", vla.as_str(), "°"),
    ];
    for (label, angle) in [("Attack", &attack), ("Club Path", &path)] {
        metrics.extend(angle.as_ref().map(|a| (label, a.as_str(), "°")));
    }
    // One row, or two if they would get too narrow. Tiles do not wrap by
    // themselves: they would make the window's content wider than the window.
    const GAP: f32 = 8.0;
    const MIN_WIDTH: f32 = 84.0;
    const MIN_TWO_ROWS: f32 = 74.0;
    let chrome = theme::tile_chrome(ui.ctx());
    let available = ui.available_width();
    let inner = |columns: usize| {
        let columns = columns as f32;
        ((available - GAP * (columns - 1.0)) / columns - chrome).floor()
    };
    // In the smallest windows even two rows are too narrow for all of them.
    if inner(metrics.len().div_ceil(2)) < MIN_TWO_ROWS {
        metrics.retain(|(label, ..)| !["Result", "Back Spin"].contains(label));
    }
    let one_row = inner(metrics.len()) >= MIN_WIDTH;
    let columns = if one_row {
        metrics.len()
    } else {
        metrics.len().div_ceil(2)
    };
    for (row, metrics) in metrics.chunks(columns).enumerate() {
        if row > 0 {
            ui.add_space(6.0);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (label, value, unit) in metrics {
                theme::metric_tile(ui, label, value, unit, inner(columns).max(40.0));
            }
        });
    }
}

/// One replay tile: drains FIFO frames while playing OR awaiting a paused
/// seek/step preview frame (auto-pausing right after displaying that 1 frame).
/// Returns whether the video was clicked.
fn replay_tile_ui(
    ui: &mut egui::Ui,
    id: &str,
    tile: &mut ReplayTile,
    pump: &FramePump,
    playing: bool,
    label: &str,
    max_size: egui::Vec2,
) -> bool {
    let mut clicked = false;
    ui.push_id(id, |ui| {
        let _ =
            ui.allocate_ui_with_layout(max_size, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                let (header_rect, _) = ui.allocate_exact_size(
                    egui::vec2(max_size.x.max(1.0), TILE_HEADER_H),
                    egui::Sense::hover(),
                );
                ui.painter().text(
                    header_rect.left_center() + egui::vec2(2.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    truncate_label(label, max_size.x - 8.0),
                    egui::FontId::proportional(14.0),
                    ui.ctx().style().visuals.strong_text_color(),
                );
                let area = ui.available_size();
                tile.next_picture(ui.ctx(), id, pump, playing);
                let idle = !playing && !tile.preview_pending && pump.produced() == 0;
                clicked = paint_tile(ui, &tile.tex, pump, area, idle).clicked();
            });
    });
    clicked
}

#[cfg(test)]
impl ReplayPlayer {
    pub(crate) fn set_ffmpeg_missing(&mut self, missing: bool) {
        self.ffmpeg.missing_in_test = missing;
        self.ffmpeg.recheck();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measurement::ShotRecord;
    use std::time::SystemTime;

    fn sample_shot(id: &str, angles: usize) -> StoredShot {
        let mut shot = StoredShot::new(
            id.to_string(),
            SystemTime::UNIX_EPOCH,
            ShotRecord {
                shot_number: 1,
                result: "Good".into(),
                club: "7I".into(),
                smash_factor: 1.38,
                club_speed: 85.0,
                ball_speed: 117.3,
                spin_axis: 0.0,
                spin_rate: 6500.0,
                hla: 0.5,
                vla: 18.0,
                back_spin: 6500.0,
                side_spin: 0.0,
                attack_angle: None,
                club_path: None,
            },
        );
        if angles >= 1 {
            shot.angle1 = Some("angle_1.mp4".to_string());
        }
        if angles >= 2 {
            shot.angle2 = Some("angle_2.mp4".to_string());
        }
        shot
    }

    #[test]
    fn paused_preview_arms_repaint_and_clears_after_frame_display() {
        let mut player = ReplayPlayer::new(30, ReplayAngle::SideBySide);
        assert!(!player.playing);
        assert!(!player.needs_repaint());

        // Seeking/stepping while paused arms 1-frame preview on both pumps.
        player.arm_paused_preview(true, true);
        assert!(player.tile_a.preview_pending);
        assert!(player.tile_b.preview_pending);
        assert!(player.needs_repaint());

        // Simulating frame arrival on tile A then tile B clears preview & pauses.
        player.tile_a.preview_pending = false;
        player.pump_a.set_paused(true);
        assert!(player.needs_repaint(), "still waiting on tile B preview");

        player.tile_b.preview_pending = false;
        player.pump_b.set_paused(true);
        assert!(
            !player.needs_repaint(),
            "idle once both paused preview frames landed"
        );
    }

    #[test]
    fn timeline_does_not_advance_while_pump_is_starting() {
        let mut player = ReplayPlayer::new(30, ReplayAngle::Angle1);
        player.playing = true;
        player.timeline.playing = true;

        // Pump still Starting -> must NOT advance position.
        assert!(!player.advance_timeline_if_running(1.0, false));
        assert_eq!(player.timeline.position, 0.0);

        // Once Running -> advances normally.
        assert!(!player.advance_timeline_if_running(1.0, true));
        assert!((player.timeline.position - 1.0).abs() < 1e-9);
    }

    #[test]
    fn eof_before_nominal_duration_triggers_restart_from_zero() {
        let mut player = ReplayPlayer::new(30, ReplayAngle::Angle1);
        player.playing = true;
        player.timeline.seek(2.5); // Well below nominal 8.0s duration.
        assert!(!player.should_restart_from_zero());

        // Clip ended early -> mark_eof freezes playback and flags restart.
        player.mark_eof();
        assert!(!player.playing);
        assert!(
            player.should_restart_from_zero(),
            "Play after early clip EOF must reset position to 0.0"
        );

        // Nominal end of timeline also triggers restart from zero.
        let mut p2 = ReplayPlayer::new(30, ReplayAngle::Angle1);
        p2.timeline.seek(p2.timeline.duration);
        assert!(p2.should_restart_from_zero());
    }

    #[test]
    fn seek_bar_spans_the_full_video_width_right_under_it() {
        let shot = sample_shot("shot-0003-3", 2);
        let dir = std::env::temp_dir();
        let egui_ctx = egui::Context::default();
        for angle in [ReplayAngle::Angle1, ReplayAngle::SideBySide] {
            let mut player = ReplayPlayer::new(30, angle);
            let mut rects = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                ..Default::default()
            };
            let _ = egui_ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor().min.y;
                    player.render_tiles(ui, &shot, "test_replay");
                    let video = egui::Rect::from_min_max(
                        egui::pos2(ui.min_rect().min.x, before),
                        egui::pos2(ui.min_rect().max.x, ui.cursor().min.y),
                    );
                    let width = ui.available_width();
                    let seek = player.render_seek_bar(ui, &shot, &dir);
                    rects = Some((video, width, seek));
                });
            });
            let (video, width, seek) = rects.unwrap();
            assert!((seek.width() - width).abs() < 0.5, "{angle:?}: {seek:?}");
            assert!((seek.width() - video.width()).abs() < 0.5, "{angle:?}");
            assert!((seek.min.x - video.min.x).abs() < 0.5, "{angle:?}");
            assert!(seek.min.y >= video.max.y - 0.5, "below the video");
            assert!(seek.min.y - video.max.y < 12.0, "directly under it");
        }
    }

    /// The swing video opens the window, the impact video follows.
    #[test]
    fn a_second_clip_joins_the_first_once_it_arrives() {
        let dir = std::env::temp_dir();
        for (first, second) in [(1, 2), (2, 1)] {
            let clip = |shot: &mut StoredShot, slot: i32| match slot {
                1 => shot.angle1 = Some("angle_1.mp4".into()),
                _ => shot.angle2 = Some("angle_2.mp4".into()),
            };
            let mut shot = sample_shot("shot-0001-1", 0);
            clip(&mut shot, first);
            let mut player = ReplayPlayer::new(40, ReplayAngle::for_shot(&shot));
            player.show_new_clips(&shot, &dir);
            assert_ne!(player.angle, ReplayAngle::SideBySide);
            player.timeline.seek(0.5);

            clip(&mut shot, second);
            player.show_new_clips(&shot, &dir);
            assert_eq!(player.angle, ReplayAngle::SideBySide);
            assert!(player.still_wanted, "both get a picture");
            assert_eq!(player.timeline.position, 0.5);

            // From now on it is the user's choice, as it is for other shots.
            player.angle = ReplayAngle::Angle1;
            player.show_new_clips(&shot, &dir);
            player.show_new_clips(&sample_shot("shot-0002-2", 2), &dir);
            assert_eq!(player.angle, ReplayAngle::Angle1);
        }
    }

    /// A new shot plays its first clip to the end before both play together.
    #[test]
    fn a_late_clip_does_not_interrupt_the_first() {
        let dir = std::env::temp_dir();
        let one = sample_shot("shot-0001-1", 1);
        let two = sample_shot("shot-0001-1", 2);
        let start = |preferred| {
            let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
            player.prefer(preferred, &one);
            player.autoplay();
            player.play_when_ready = false;
            player.show_new_clips(&one, &dir);
            player.playing = true;
            player.show_new_clips(&two, &dir);
            assert_eq!(player.angle, ReplayAngle::Angle1);
            player.show_new_clips(&two, &dir);
            assert!(player.playing, "goes on");
            player.mark_eof();
            assert!(!player.has_ended(), "there is more to show");
            player.show_new_clips(&two, &dir);
            player
        };
        let player = start(ReplayAngle::SideBySide);
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        assert!(player.play_when_ready, "both from the start");
        // Only the first is wanted: that was it.
        let player = start(ReplayAngle::Angle1);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        assert!(player.has_ended());
    }

    /// Side by side, the 3 fps Impact Vision clip has to show the same moment as
    /// the 40 fps swing video, not the frame of the same number.
    #[test]
    fn each_clip_is_asked_for_its_own_frame_number() {
        assert_eq!(frame_at(40.0 / 40.0, 40.0), 40);
        assert_eq!(frame_at(40.0 / 40.0, 3.0), 3);
        assert_eq!(frame_at(39.0 / 40.0, 3.0), 2);
        for frame in 0..500 {
            for fps in [3.0, 25.0, 30.0, 40.0, 60.0] {
                assert_eq!(frame_at(frame as f64 / fps, fps), frame);
            }
        }
    }

    /// Runs the real ffmpeg; skipped where it is missing.
    #[test]
    fn picture_follows_the_seek_bar_while_it_is_dragged() {
        use crate::video::clip_tests::sample_clip;
        // 4:3 like a webcam, and much shorter than the nominal length.
        let Some(clip) = sample_clip("scrub", "320x240", 20, 25) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("mlm2pro-scrub-{}", std::process::id()));
        let mut shot = sample_shot("shot-0001-1", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &clip, Some(1)).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(30, ReplayAngle::Angle1);
        player.open_clips(&shot, &dir, None);
        crate::video::clip_tests::wait_done(player.clip_a.as_ref().unwrap());
        let _ = ctx.run(Default::default(), |ctx| player.tick(ctx, &shot, &dir));
        assert!((player.timeline.duration - 0.8).abs() < 1e-9);
        assert_eq!(player.timeline.fps, 25.0);

        // While dragging: the frame is there at once, without any decoder.
        player.playing = true;
        let _ = ctx.run(Default::default(), |ctx| player.scrub_to(0.4, ctx));
        assert_eq!(player.tile_a.size, [320, 240], "in the clip's own size");
        assert!(!player.still_wanted && !player.playing);
        assert!(!player.pump_a.is_running());
        assert_eq!(player.frame_index(), 10);

        // Released: goes on playing from there, from the very same frame.
        let expected = player.clip_a.as_ref().unwrap().frame(10).unwrap();
        player.end_scrub(&shot, &dir, &ctx);
        assert!(player.playing);
        let first = (0..500).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            player.pump_a.next_replay_frame()
        });
        let first = first.expect("playback starts");
        assert_eq!((first.width, first.height), (320, 240));
        assert_eq!(first.rgb[0], expected.rgb[0]);

        // Paused: no decoder is needed, and Play starts where the bar is even
        // after the clip had ended.
        player.mark_eof();
        let _ = ctx.run(Default::default(), |ctx| player.scrub_to(0.2, ctx));
        player.end_scrub(&shot, &dir, &ctx);
        assert!(!player.playing && !player.needs_repaint());
        assert!(!player.should_restart_from_zero());

        // At the very end there is nothing left to play.
        player.playing = true;
        let _ = ctx.run(Default::default(), |ctx| player.scrub_to(9.0, ctx));
        player.end_scrub(&shot, &dir, &ctx);
        assert!(!player.playing && player.should_restart_from_zero());

        player.close();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&clip);
    }

    /// Runs the real ffmpeg; skipped where it is missing.
    #[test]
    fn a_new_shot_plays_by_itself_and_again_with_its_second_clip() {
        use crate::video::clip_tests::sample_clip;
        let (Some(swing), Some(impact)) = (
            sample_clip("auto-swing", "320x240", 20, 25),
            sample_clip("auto-impact", "240x320", 6, 3),
        ) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("mlm2pro-auto-{}", std::process::id()));
        let mut shot = sample_shot("shot-0001-1", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 40, &swing, Some(1)).unwrap();

        let ctx = egui::Context::default();
        let draw = |player: &mut ReplayPlayer, shot: &StoredShot| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| player.show(ui, shot, &dir, "auto"));
            });
            std::thread::sleep(Duration::from_millis(5));
        };
        let play_through = |player: &mut ReplayPlayer, shot: &StoredShot| {
            for started in [true, false] {
                let until = Instant::now() + Duration::from_secs(20);
                while player.playing != started {
                    assert!(Instant::now() < until, "playing: {}", player.playing);
                    draw(player, shot);
                }
            }
            assert!(player.reached_eof);
        };

        let mut player = ReplayPlayer::new(40, ReplayAngle::for_shot(&shot));
        draw(&mut player, &shot);
        assert!(!player.playing && !player.play_when_ready, "only if asked to");

        player.autoplay();
        play_through(&mut player, &shot);
        draw(&mut player, &shot);
        assert!(!player.playing, "once");

        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2)).unwrap();
        play_through(&mut player, &shot);
        assert_eq!(player.angle, ReplayAngle::SideBySide);

        player.close();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&swing);
        let _ = std::fs::remove_file(&impact);
    }

    #[test]
    fn large_clips_are_decoded_for_the_window() {
        let mut player = ReplayPlayer::default();
        let info = |width, height| ClipInfo {
            width,
            height,
            fps: 60,
            duration: 2.6,
        };
        player.tile_px = egui::vec2(900.0, 600.0);
        assert_eq!(player.decode_size(info(640, 480)), (640, 480));
        assert_eq!(player.decode_size(info(1920, 1080)), (1920, 1080));
        assert_eq!(player.decode_size(info(1080, 1920)), (1080, 1920));
        assert_eq!(player.decode_size(info(3840, 2160)), (1920, 1080));
        player.tile_px = egui::vec2(3000.0, 2000.0);
        assert_eq!(player.decode_size(info(3840, 2160)), (3000, 1688));
        player.tile_px = egui::vec2(3840.0, 2160.0);
        assert_eq!(player.decode_size(info(3840, 2160)), (3840, 2160));
    }

    #[test]
    fn timeline_readout_is_current_over_total() {
        let mut player = ReplayPlayer::new(30, ReplayAngle::Angle1);
        player.timeline.seek(1.5);
        assert_eq!(
            player.timeline.label(),
            format!("0:01.5 / {}", {
                let d = player.timeline.duration;
                format!("{}:{:04.1}", (d / 60.0) as u32, d % 60.0)
            })
        );
    }
}

