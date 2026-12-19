//! Shared [`ReplayPlayer`] engine for persisted shot clips: the one reading
//! of each clip's file — the [`ClipFrames`] the registry shares between every
//! window that shows it — is the only frame source. A player is a **cursor**
//! over those frames: playback walks the clip's own frame interval through
//! the store, every window that shows the shot draws the same frames from the
//! same decode, and a window that is paused or scrubbed keeps its own
//! playhead without touching the others or starting another process.
//!
//! * both video angles (Shot Vision / Impact Vision / both), read from the
//!   `shots/<id>/angle_*.mp4` clips by one `ffmpeg` subprocess each,
//! * the phone player's controls, in the theme's colours: a round
//!   **Play / Pause** button, a slim seek bar with the played part filled and
//!   a round handle (the whole row is the drag area); the frame number lives
//!   in the readout at the row's end, frame-step `-1f` / `+1f` buttons for
//!   frame-by-frame
//!   scrubbing through impact, the speeds (0.1x / 0.25x / 0.5x / 1.0x) as one
//!   segmented pill, and a round **loop** toggle.
//!
//! Playback starts with the first frame the decode delivers, not with the
//! whole file: while the decoder is still behind the playhead the tile holds
//! its last picture and the clock waits for a clip that has not begun. A clip
//! too large for the store's 512 MiB cap is kept in a lower resolution — the
//! one reading shows it at that resolution — and a window that is paused,
//! stopped, stepped or scrubbed on it gets its one frame again sharp, from a
//! short-lived single-frame decode ([`crate::video::SharpFrame`]).
//!
//! The standalone replay window and [`crate::ui::replay_browser`] share it, so
//! playback, dual-angle sync, paused stepping, click-seeking, and EOF restart
//! behave identically.

use crate::settings::ReplayLayout;
use crate::shot_store::{self, StoredShot, VideoFlag};
use crate::ui::ffmpeg_notice::{self, FfmpegCheck};
use crate::ui::shot_metrics::{self, ShotMetric};
use crate::ui::theme;
use crate::ui::video_tiles::{
    combined_aspect, fit_aspect_inside, pack_two, paint_tile, pick_pack_mode, truncate_label,
    upload_texture, DUAL_TILE_MIN_H, DUAL_VIEW_GAP, PackMode,
    TILE_HEADER_H,
};
use crate::video::{
    ClipFrames, ClipInfo, ClipReading, PumpStatus, ReplayTimeline, REPLAY_SPEEDS, SharpFrame,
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

    /// This one, or what there is if `shot` does not have it. With a shots
    /// directory the record's names are checked against the disk, so a clip
    /// whose file is gone never counts.
    pub fn or_available(self, shot: &StoredShot, shots: Option<&std::path::Path>) -> Self {
        if self.available(shot, shots) {
            self
        } else {
            Self::for_shot(shot, shots)
        }
    }

    /// Whether this slot's clip exists: on disk when a directory is given,
    /// by the record alone otherwise.
    pub(crate) fn slot_present(shot: &StoredShot, shots: Option<&std::path::Path>, slot: u8) -> bool {
        match shots {
            Some(dir) => shot.clip_available(dir, slot),
            None => {
                let name = if slot == 1 { &shot.angle1 } else { &shot.angle2 };
                name.is_some()
            }
        }
    }

    /// The name the phone player gives the angle, on the switch's segments
    /// and above the tiles.
    pub fn label(self) -> &'static str {
        match self {
            ReplayAngle::Angle1 => "Shot Vision",
            ReplayAngle::Angle2 => "Impact Vision",
            ReplayAngle::SideBySide => "Both",
        }
    }

    /// Shows every clip of `shot`. With a shots directory the record's names
    /// are checked against the disk.
    pub fn for_shot(shot: &StoredShot, shots: Option<&std::path::Path>) -> Self {
        let one = Self::slot_present(shot, shots, 1);
        let two = Self::slot_present(shot, shots, 2);
        match (one, two) {
            (true, true) => Self::SideBySide,
            (false, true) => Self::Angle2,
            _ => Self::Angle1,
        }
    }

    /// Whether `shot` has the clips for this mode. Either one may be missing: the
    /// Impact Vision clip can arrive first, or be the only one — or its file may
    /// be gone while the record still names it.
    pub fn available(self, shot: &StoredShot, shots: Option<&std::path::Path>) -> bool {
        match self {
            ReplayAngle::Angle1 => Self::slot_present(shot, shots, 1),
            ReplayAngle::Angle2 => Self::slot_present(shot, shots, 2),
            ReplayAngle::SideBySide => {
                Self::slot_present(shot, shots, 1) && Self::slot_present(shot, shots, 2)
            }
        }
    }
}

/// Length of the seek bar until the clip's own is known.
pub const NOMINAL_CLIP_SECS: f64 = shot_store::DEFAULT_CLIP_SECS;

/// How long a clip that arrived mid-play may take to become readable before
/// its join is given up on: the probe is a short `ffmpeg -i`, and a hang
/// must not hold the pane's join forever.
const PENDING_JOIN_WAIT: Duration = Duration::from_secs(10);

/// Test hook: the pending-join wait a test shortened.
#[cfg(test)]
static PENDING_JOIN_WAIT_OVERRIDE: std::sync::Mutex<Option<Duration>> =
    std::sync::Mutex::new(None);

/// The pending-join wait: [`PENDING_JOIN_WAIT`], or what a test shortened it
/// to.
fn pending_join_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = *PENDING_JOIN_WAIT_OVERRIDE.lock().unwrap() {
        return wait;
    }
    PENDING_JOIN_WAIT
}

/// Test hook: shortens [`PENDING_JOIN_WAIT`] for as long as the guard lives.
#[cfg(test)]
pub(crate) fn shorten_pending_join_for_tests(wait: Duration) -> PendingJoinGuard {
    *PENDING_JOIN_WAIT_OVERRIDE.lock().unwrap() = Some(wait);
    PendingJoinGuard
}

/// Restores [`PENDING_JOIN_WAIT`] on drop.
#[cfg(test)]
pub(crate) struct PendingJoinGuard;

#[cfg(test)]
impl Drop for PendingJoinGuard {
    fn drop(&mut self) {
        *PENDING_JOIN_WAIT_OVERRIDE.lock().unwrap() = None;
    }
}

/// Transport height assumed before the first frame measures it.
const DEFAULT_TRANSPORT_H: f32 = 84.0;

/// Height of the scrub row: the slim track lives inside a generous drag area.
const SCRUB_ROW_H: f32 = 28.0;
/// Thickness of the scrubber's track and the round handle's radius.
const TRACK_H: f32 = 6.0;
const HANDLE_R: f32 = 9.0;
/// Side of the round play and loop buttons.
const ROUND_BTN: f32 = 36.0;

/// The fastest repaint while [`ReplayPlayer::needs_repaint`]: used while a
/// frame is still missing or a preview is pending, so it appears the moment
/// the decoder delivers it. Playing draws at the clip's own frame interval
/// ([`ReplayPlayer::repaint_after`]) instead — one frame per repaint, not
/// several.
const REPAINT_MIN: Duration = Duration::from_millis(8);

/// How long the seek bar has to stand still for [`ReplayPlayer::sharpen`].
const SHARPEN_AFTER: Duration = Duration::from_millis(120);

/// Index of the frame a clip with `fps` shows at `seconds`.
fn frame_at(seconds: f64, fps: f64) -> usize {
    // Rounding must not turn the start of a frame into the end of the last one.
    (seconds * fps + 1e-6).floor().max(0.0) as usize
}

/// A replay tile's texture and geometry.
#[derive(Default)]
struct ReplayTile {
    tex: Option<egui::TextureHandle>,
    size: [usize; 2],
}

impl ReplayTile {
    fn clear_texture(&mut self) {
        self.tex = None;
        self.size = [0, 0];
    }

    /// Put the frame of `clip` at `seconds` on the tile, when the reading has
    /// it. The one reading of the file is the tile's only source: playback
    /// and scrubbing alike walk its frames. Returns whether the frame was
    /// missing, so the caller can wait for it.
    fn show_frame(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        clip: Option<&ClipFrames>,
        seconds: f64,
        fallback_fps: f64,
    ) -> bool {
        let Some(clip) = clip else {
            return true;
        };
        // The two clips have different frame rates: 40 and 3 fps.
        let fps = clip.info().map_or(fallback_fps, |info| info.fps as f64);
        match clip.frame(frame_at(seconds, fps)) {
            Some(frame) => {
                upload_texture(ctx, id, &mut self.tex, &mut self.size, &frame);
                false
            }
            None => true,
        }
    }
}

/// The tile's status line, in the pump's words: what the clip's reading is
/// doing until the first picture is up.
fn tile_status(clip: Option<&ClipFrames>) -> PumpStatus {
    match clip.map(ClipFrames::reading) {
        Some(ClipReading::Failed) => PumpStatus::Failed("the clip could not be read".into()),
        Some(ClipReading::Read) | Some(ClipReading::Reading) => PumpStatus::Running,
        Some(ClipReading::Starting) => PumpStatus::Starting,
        None => PumpStatus::Stopped,
    }
}

/// Shared replay playback controller used by both the standalone Shot Replay
/// viewport and the inline Shot Replays tab: a cursor over the one reading of
/// each clip's file.
pub(crate) struct ReplayPlayer {
    pub angle: ReplayAngle,
    /// What to show of shots that have it.
    preferred: ReplayAngle,
    /// The angle the user has just chosen, see [`Self::take_picked`].
    picked: Option<ReplayAngle>,
    /// The slot of a clip that arrived while the shot is playing, as soon as
    /// its properties are read: the store reads it by itself from the moment
    /// it opens, so joining is only a matter of waiting for that reading.
    pending_join: Option<u8>,
    /// When [`Self::pending_join`] was asked for: the probe is a short
    /// `ffmpeg -i`, and a hang must not hold the join forever.
    pending_join_since: Option<Instant>,
    pub playing: bool,
    /// The round loop toggle: at the end the clip starts over instead of
    /// stopping (off, as it always was, until asked for).
    looping: bool,
    /// Play each new clip of the shot by itself.
    autoplay: bool,
    /// Start playing as soon as the clip can be read.
    play_when_ready: bool,
    pub timeline: ReplayTimeline,
    tile_a: ReplayTile,
    tile_b: ReplayTile,
    /// The clips of `tile_a` and `tile_b`: the shared readings of their files.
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
    /// The one-shot sharp decodes of the tiles' frames, while they run: the
    /// sharp picture of a clip too large for the store to hold at full
    /// resolution.
    sharp: [Option<SharpFrame>; 2],
    /// Set when the window paused out of sight (the alignment window's tab
    /// switch): the sharp frame is due the next time the player renders.
    sharpen_on_render: bool,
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
            pending_join: None,
            pending_join_since: None,
            playing: false,
            looping: false,
            autoplay: false,
            play_when_ready: false,
            timeline: ReplayTimeline::new(NOMINAL_CLIP_SECS, fps.max(1) as f64),
            tile_a: ReplayTile::default(),
            tile_b: ReplayTile::default(),
            clip_a: None,
            clip_b: None,
            seen: None,
            clips_of: None,
            still_wanted: false,
            scrubbing: None,
            sharpen_since: None,
            sharp: [None, None],
            sharpen_on_render: false,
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

    /// The angle to open with. A single video choice is that video, or the
    /// no-video state — never the other one, which the user did not ask to
    /// see. Both videos stays what it is when the record still expects the
    /// missing clip, so both panes are laid out from the start and a clip
    /// that arrives late joins in its own pane instead of switching the view
    /// mid-playback; otherwise it opens with what there is.
    fn opening_angle(&self, wanted: ReplayAngle, shot: &StoredShot) -> ReplayAngle {
        match wanted {
            ReplayAngle::SideBySide => {
                if shot.video == VideoFlag::Expected {
                    ReplayAngle::SideBySide
                } else {
                    wanted.or_available(shot, None)
                }
            }
            one => one,
        }
    }

    /// Show `angle` of `shot`, and of those after it: both videos as far as
    /// they are there, a single video only if the shot has that one.
    pub(crate) fn prefer(&mut self, angle: ReplayAngle, shot: &StoredShot) {
        self.preferred = angle;
        self.angle = self.opening_angle(angle, shot);
    }

    /// The angle the user has chosen since the last call, to be remembered.
    pub(crate) fn take_picked(&mut self) -> Option<ReplayAngle> {
        self.picked.take()
    }

    /// Played to the end, with nothing more to come.
    pub(crate) fn has_ended(&self) -> bool {
        self.reached_eof && !self.playing && !self.play_when_ready
    }

    /// The clip ran to its end (the popup waits for a clip the record still
    /// expects once this is so).
    pub(crate) fn reached_eof(&self) -> bool {
        self.reached_eof
    }

    /// A decoder is producing frames or is about to: the popup's safety cap
    /// never cuts this off, however long the popup has been open. A clip the
    /// reading failed on never comes back, so it does not hold the cap off.
    pub(crate) fn playing_frames(&self) -> bool {
        self.playing
            && [&self.clip_a, &self.clip_b]
                .into_iter()
                .flatten()
                .any(|clip| clip.reading() != ClipReading::Failed)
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
        // The angle stays what the user or the record picked; the readings
        // themselves only ever open clips whose files are really there
        // (open_clips), so a lost file shows as a missing picture, not as a
        // silently switched mode.
        self.tick(ui.ctx(), shot, shots_dir);
        let both = self.angle == ReplayAngle::SideBySide;
        let [a, b] = if both {
            // Pack by the real clip aspects, so the bars are as small as the
            // window allows; Automatic picks the orientation by the window's
            // shape, the stored picks stay what they say.
            let aspects = self.dual_aspects();
            let mode = match layout {
                ReplayLayout::Automatic => pick_pack_mode(area, aspects[0], aspects[1]),
                ReplayLayout::SideBySide => PackMode::SideBySide,
                ReplayLayout::Stacked => PackMode::Stacked,
            };
            pack_two(area, aspects[0], aspects[1], DUAL_VIEW_GAP, mode)
        } else {
            [area, area]
        };
        self.tile_px = a.size() * ui.ctx().pixels_per_point();
        let playing = self.playing;
        let seconds = self.timeline.position;
        let fps = self.timeline.fps;
        let tiles = [
            (&mut self.tile_a, self.clip_a.as_ref(), a, "popup_a"),
            (&mut self.tile_b, self.clip_b.as_ref(), b, "popup_b"),
        ];
        for (tile, clip, rect, id) in tiles.into_iter().take(if both { 2 } else { 1 }) {
            if playing {
                tile.show_frame(ui.ctx(), id, clip, seconds, fps);
            }
            let Some(tex) = &tile.tex else { continue };
            let [w, h] = tex.size();
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            let rect = fit_aspect_inside(rect, w as f32 / h.max(1) as f32);
            ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
        }
        self.play_if_ready(shot, shots_dir);
        if self.needs_repaint() {
            ui.ctx().request_repaint_after(self.repaint_after());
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
        // The angle stays what the user or the record picked; the readings
        // themselves only ever open clips whose files are really there
        // (open_clips), so a lost file shows as a missing picture, not as a
        // silently switched mode.
        self.tick(ui.ctx(), shot, shots_dir);
        render_metrics(ui, shot);
        ui.add_space(6.0);
        self.render_angle_bar(ui, shot, shots_dir);
        ui.separator();
        if self.render_tiles(ui, id_prefix) {
            self.toggle_play(shot, shots_dir);
        }
        self.render_transport(ui, shot, shots_dir);
        // Now that the size of the video is known.
        self.play_if_ready(shot, shots_dir);
        // Only while playing or awaiting a paused preview frame.
        if self.needs_repaint() {
            ui.ctx().request_repaint_after(self.repaint_after());
        }
    }

    /// The clips of a shot arrive one after the other. The first play lays
    /// both panes out from the start when the record still expects the second
    /// clip ([`Self::opening_angle`]), so the one that arrives late starts in
    /// its own pane — from its own start, without restarting or blanking the
    /// clip that is playing. A clip that arrives while nothing plays is shown
    /// at once, and one that arrives after the end replays the shot from the
    /// start, as a new shot's autoplay does.
    fn show_new_clips(&mut self, shot: &StoredShot, shots_dir: &Path) {
        let clips = [
            shot.clip_available(shots_dir, 1),
            shot.clip_available(shots_dir, 2),
        ];
        let seen = self.seen.replace((shot.id.clone(), clips));
        let same = seen.as_ref().is_some_and(|(id, _)| *id == shot.id);
        let before = seen.as_ref().map(|(_, b)| *b).unwrap_or([false, false]);
        let arrived = same && before != clips;
        if !arrived {
            return;
        }
        // A single video choice is that video, whatever else arrives: the
        // other clip does not switch the view, and a missing pick stays the
        // no-video state until its own clip is there.
        let angle = if self.preferred == ReplayAngle::SideBySide {
            self.preferred.or_available(shot, Some(shots_dir))
        } else {
            self.preferred
        };
        if self.angle != angle {
            self.angle = angle;
            if !self.playing {
                self.tile_a.clear_texture();
                self.tile_b.clear_texture();
                self.still_wanted = true;
                self.play_when_ready |= self.autoplay && self.reached_eof;
                return;
            }
            // Playing: the picture goes on and the panes re-pack around it;
            // nothing is cleared and the running reading is not restarted.
        }
        if !self.playing {
            // A clip that arrives after the end replays the shot from the
            // start, as a new shot's autoplay does.
            self.play_when_ready |= self.autoplay && self.reached_eof;
            return;
        }
        // Playing: the clip that just arrived starts in its own pane, from
        // its own start, as soon as its properties are read.
        if self.angle == ReplayAngle::SideBySide {
            if let Some(slot) = (0..2).find(|&i| clips[i] && !before[i]) {
                self.pending_join = Some(slot as u8 + 1);
                self.pending_join_since = Some(Instant::now());
            }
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
        self.angle = self.opening_angle(self.preferred, shot);
    }

    /// Pause playback without tearing down the reading or losing the timeline
    /// position: the one decode of each file goes on for the other windows,
    /// and this window keeps its playhead where it is.
    pub(crate) fn pause(&mut self) {
        self.playing = false;
        self.timeline.playing = false;
        self.last_tick = None;
    }

    /// Pause while out of sight — the alignment window's tab switch: no
    /// decode for a window nobody sees; the sharp frame is due the next time
    /// the player renders.
    pub(crate) fn pause_hidden(&mut self) {
        self.pause();
        self.sharpen_on_render = true;
    }

    /// Stop playback and reset the position to `0.0`. The readings stay open
    /// for the other windows that show the same files.
    pub(crate) fn stop(&mut self) {
        self.playing = false;
        self.pending_join = None;
        self.pending_join_since = None;
        self.cancel_sharp();
        self.sharpen_on_render = false;
        self.timeline.playing = false;
        self.still_wanted = false;
        self.play_when_ready = false;
        self.scrubbing = None;
        self.reached_eof = false;
        self.last_tick = None;
        self.timeline.seek(0.0);
    }

    /// [`Self::stop`], and free the clips' frames.
    pub(crate) fn close(&mut self) {
        self.stop();
        (self.clip_a, self.clip_b, self.clips_of) = (None, None, None);
    }

    /// The clip slot each tile shows for the current angle.
    fn slots_for_angle(&self) -> [Option<u8>; 2] {
        match self.angle {
            ReplayAngle::Angle1 => [Some(1), None],
            ReplayAngle::Angle2 => [Some(2), None],
            ReplayAngle::SideBySide => [Some(1), Some(2)],
        }
    }

    /// How the reading of every clip the current angle shows stands: a slot
    /// whose clip file is not there shows nothing and is not a reading.
    fn shown_readings(&self, shot: &StoredShot, shots_dir: &Path) -> Vec<ClipReading> {
        self.slots_for_angle()
            .into_iter()
            .zip([&self.clip_a, &self.clip_b])
            .filter(|(slot, _)| slot.is_some_and(|slot| shot.clip_available(shots_dir, slot)))
            .filter_map(|(_, clip)| clip.as_ref().map(ClipFrames::reading))
            .collect()
    }

    /// Whether the clock runs: any clip the angle shows can still put a
    /// picture up — reading or read. A clip that has not started yet holds
    /// the clock, as a pump that was still Starting did; a failed one never
    /// lets it run. Side by side keeps going after the shorter clip has
    /// ended: the one that ended first holds its last frame.
    fn clock_runs(&self, shot: &StoredShot, shots_dir: &Path) -> bool {
        self.shown_readings(shot, shots_dir)
            .iter()
            .any(|r| matches!(r, ClipReading::Reading | ClipReading::Read))
    }

    /// Whether playback has ended: every clip of the angle has settled and
    /// the position is at the end of the longest clip that can still show
    /// picture — or every clip of the angle failed. A failed clip holds no
    /// frames, and the playback does not wait for its nominal end: as the
    /// pumps' ended set did, a failed one was done at once while the healthy
    /// clip went on to its own end. A decoder still behind the playhead holds
    /// the end back, as a pump that had not finished did.
    fn playback_ended(&self, shot: &StoredShot, shots_dir: &Path) -> bool {
        let shown: Vec<&ClipFrames> = self
            .slots_for_angle()
            .into_iter()
            .zip([&self.clip_a, &self.clip_b])
            .filter(|(slot, _)| slot.is_some_and(|slot| shot.clip_available(shots_dir, slot)))
            .filter_map(|(_, clip)| clip.as_ref())
            .collect();
        if shown.is_empty() {
            // Nothing shown: as before, the playback ends at once.
            return true;
        }
        if shown.iter().all(|c| c.reading() == ClipReading::Failed) {
            return true;
        }
        let settled = shown
            .iter()
            .all(|c| matches!(c.reading(), ClipReading::Read | ClipReading::Failed));
        if !settled {
            return false;
        }
        // The end is the longest clip that can show picture.
        let end = shown
            .iter()
            .filter(|c| c.reading() != ClipReading::Failed)
            .filter_map(|c| c.duration())
            .reduce(f64::max);
        match end {
            Some(end) => self.timeline.position >= end,
            // A settled, non-failed clip always has a length; without one
            // there is no picture to hold the end.
            None => true,
        }
    }

    /// Open the clips the current angle shows, unless they are.
    fn open_clips(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: Option<&egui::Context>) {
        let slots = self.slots_for_angle().map(|slot: Option<u8>| {
            slot.filter(|slot| shot_store::shot_video_path(shots_dir, shot, *slot).is_some())
        });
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

    /// Give the timeline the clips' real length and frame rate. Side by side
    /// plays both clips to the end, so the timeline runs to the longer clip;
    /// the one that finished first holds its last frame until then.
    fn sync_timeline(&mut self) {
        let clips = [&self.clip_a, &self.clip_b].into_iter().flatten();
        let durations = clips.filter_map(ClipFrames::duration);
        let Some(duration) = durations.reduce(f64::max) else {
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

    /// The position was changed by the user and stays there for now: the
    /// still at it comes from the store, and playing goes on from there. A
    /// clip too large for the store gets its frame sharp, from a short-lived
    /// single-frame decode.
    fn settle(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: &egui::Context) {
        self.reached_eof = false;
        if self.playing {
            self.start_playback(shot, shots_dir);
            return;
        }
        self.cancel_sharp();
        self.open_clips(shot, shots_dir, Some(ctx));
        self.show_still(ctx);
        self.sharpen(shot, shots_dir, Some(ctx));
    }

    /// Stop the sharp decodes that run: the position or the playback moved
    /// on, and the store's frame stands in until the next settle.
    fn cancel_sharp(&mut self) {
        self.sharp = [None, None];
        self.sharpen_since = None;
    }

    /// Pixels a clip's width takes on the screen, at most.
    fn shown_width(&self) -> u32 {
        match self.tile_px.x {
            x if x >= 1.0 => x.ceil() as u32,
            _ => u32::MAX,
        }
    }

    /// Size to decode a clip in: its own, or what the window shows of it.
    /// 1080p at least, so that enlarging the window does no harm.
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

    /// Let a one-shot decode show the current frame when the one in memory is
    /// too small: the sharp picture a paused, stopped, stepped or scrubbed
    /// window shows for a clip too large for the store. The bar's own debounce
    /// lives in [`Self::render_transport`]; a settle sharpens at once.
    fn sharpen(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: Option<&egui::Context>) {
        self.sharpen_since = None;
        let shown = self.shown_width();
        for (i, slot) in self.slots_for_angle().into_iter().enumerate() {
            // A decode of this tile already runs: its frame is on its way.
            if self.sharp[i].is_some() {
                continue;
            }
            let Some(slot) = slot else { continue };
            let held = if i == 0 { &self.clip_a } else { &self.clip_b };
            let Some(clip) = held.as_ref() else { continue };
            // The store's frame is sharp enough for the tile: nothing to add.
            if clip.is_sharp(shown) {
                continue;
            }
            let Some(info) = clip.info() else { continue };
            let Some(path) = shot_store::shot_video_path(shots_dir, shot, slot) else {
                continue;
            };
            let (width, height) = self.decode_size(info);
            let fps = info.fps;
            let index = frame_at(self.timeline.position, fps as f64);
            let ctx = ctx.cloned();
            let preview = SharpFrame::open(&path, index, width, height, fps, move || {
                if let Some(ctx) = &ctx {
                    ctx.request_repaint();
                }
            });
            if i == 0 {
                self.sharp[0] = preview;
            } else {
                self.sharp[1] = preview;
            }
        }
    }

    /// `true` when the next Play press should rewind to `0.0` before starting
    /// (nominal end, or an earlier end the playback reached).
    pub(crate) fn should_restart_from_zero(&self) -> bool {
        self.reached_eof || self.timeline.position >= self.timeline.duration
    }

    /// `true` while the playback can still change the picture: playing,
    /// waiting to start, waiting for a frame the reading has not reached, or
    /// waiting for a sharp frame or a settled seek bar.
    pub(crate) fn needs_repaint(&self) -> bool {
        self.playing
            || self.play_when_ready
            || self.still_wanted
            || self.sharpen_since.is_some()
            || self.sharp.iter().any(Option::is_some)
    }

    /// How long to wait before the next repaint while [`Self::needs_repaint`]:
    /// the clip's own frame interval while it plays, and the fast minimum
    /// while a frame is still missing or a sharp frame is on its way — those
    /// appear the moment the decoder delivers them, not one frame later.
    fn repaint_after(&self) -> Duration {
        if self.still_wanted
            || self.sharpen_since.is_some()
            || self.sharp.iter().any(Option::is_some)
        {
            return REPAINT_MIN;
        }
        let fps = self.timeline.fps.max(1.0);
        Duration::from_secs_f64(1.0 / fps).max(REPAINT_MIN)
    }

    /// Record EOF so playback pauses cleanly and the next Play restarts at `0.0`.
    fn mark_eof(&mut self) {
        self.playing = false;
        self.timeline.playing = false;
        self.reached_eof = true;
        self.last_tick = None;
    }

    /// Pure timeline advancement helper: the caller decides whether the clock
    /// runs (a clip of the angle can show a picture), the timeline plays.
    fn advance_timeline(&mut self, dt: f64) {
        self.timeline.playing = true;
        self.timeline.advance(dt);
    }

    /// Set up playback of the current angle at `self.timeline.position`: the
    /// clips open — the one reading of each file is already running or starts
    /// now — and the timeline takes their real length. There is nothing to
    /// launch: the picture walks the frames the reading fills. Playback walks
    /// the store: the sharp decodes of a paused window end, and a reading
    /// that failed starts over, as the pump did when Play found it not
    /// running.
    pub(crate) fn start_playback(&mut self, shot: &StoredShot, shots_dir: &Path) {
        self.cancel_sharp();
        self.retry_failed_readings(shot, shots_dir);
        self.open_clips(shot, shots_dir, None);
        self.sync_timeline();
        self.still_wanted = false;
        // A full restart covers any clip that was waiting to join.
        self.pending_join = None;
        self.pending_join_since = None;
        self.reached_eof = false;
        self.last_tick = None;
    }

    /// A reading that failed is terminal for the handles holding it; playback
    /// starts the file again, as the pump did: the failed handles give way to
    /// fresh readings, the working ones stay.
    fn retry_failed_readings(&mut self, shot: &StoredShot, shots_dir: &Path) {
        let failed = |clip: &Option<ClipFrames>| {
            clip.as_ref().is_some_and(|c| c.reading() == ClipReading::Failed)
        };
        if !(failed(&self.clip_a) || failed(&self.clip_b)) {
            return;
        }
        for (i, slot) in self.slots_for_angle().into_iter().enumerate() {
            let held = if i == 0 { &self.clip_a } else { &self.clip_b };
            if !failed(held) {
                continue;
            }
            let Some(slot) = slot else { continue };
            let Some(path) = shot_store::shot_video_path(shots_dir, shot, slot) else {
                continue;
            };
            // open starts the file again: a failed reading is never adopted.
            let fresh = ClipFrames::open(&path, || {});
            if i == 0 {
                self.clip_a = Some(fresh);
            } else {
                self.clip_b = Some(fresh);
            }
        }
    }

    /// The loop toggle sent the clip to its end: start it over and go on. The
    /// frames are all in the store; nothing is re-decoded.
    fn loop_from_start(&mut self, shot: &StoredShot, shots_dir: &Path) {
        self.timeline.seek(0.0);
        self.reached_eof = false;
        self.last_tick = None;
        self.start_playback(shot, shots_dir);
    }

    /// Jump to `0.0` and start playing immediately.
    pub(crate) fn restart_from_zero(&mut self, shot: &StoredShot, shots_dir: &Path) {
        self.timeline.seek(0.0);
        self.playing = true;
        self.timeline.playing = true;
        self.reached_eof = false;
        self.last_tick = None;
        self.start_playback(shot, shots_dir);
    }

    /// Toggle Play/Pause, restarting from `0.0` if at EOF. Pausing leaves the
    /// reading alone: it goes on for the other windows, and this window keeps
    /// its playhead — with the frame sharp, when the store's is not.
    pub(crate) fn toggle_play(&mut self, shot: &StoredShot, shots_dir: &Path) {
        if self.playing {
            self.pause();
            self.sharpen(shot, shots_dir, None);
            return;
        }
        if self.should_restart_from_zero() {
            self.timeline.seek(0.0);
            self.reached_eof = false;
        }
        self.playing = true;
        self.timeline.playing = true;
        self.last_tick = None;
        self.start_playback(shot, shots_dir);
    }

    /// Advance timeline bookkeeping, handle EOF, and keep a clip that arrived
    /// mid-play joining within its bounded wait.
    pub(crate) fn tick(&mut self, ctx: &egui::Context, shot: &StoredShot, shots_dir: &Path) {
        self.open_clips(shot, shots_dir, Some(ctx));
        self.sync_timeline();
        self.remember_clip_dims();
        // A clip that arrived while the shot plays is open in its own handle
        // and its one reading starts filling frames at once; the join only
        // waits for its properties to be read. Until then the running clip
        // goes on, and the probe is a short `ffmpeg -i`, not a decode. A
        // probe that hangs does not hold the join: the pane stays empty.
        if let Some(since) = self.pending_join_since {
            if since.elapsed() > pending_join_wait() {
                self.pending_join = None;
                self.pending_join_since = None;
                crate::crash::log_info(&format!(
                    "Shot replay: a clip did not become readable within {}s; its pane stays empty",
                    pending_join_wait().as_secs()
                ));
            }
        }
        if let Some(slot) = self.pending_join {
            let clip = if slot == 1 { &self.clip_a } else { &self.clip_b };
            if clip.as_ref().is_some_and(ClipFrames::is_probed) {
                // The clip's reading is already filling its frames: nothing
                // to start, its pane fills as the reading delivers.
                self.pending_join = None;
                self.pending_join_since = None;
            }
        }
        if self.still_wanted {
            self.show_still(ctx);
        }
        // The sharp frame of a paused window, when the one-shot decode has
        // it: it replaces the store's still until the position or the
        // playback moves on. A decode that ends without one leaves the
        // store's still standing.
        for i in 0..2 {
            let Some(preview) = self.sharp[i].take() else {
                continue;
            };
            if let Some(frame) = preview.frame() {
                let (tile, id) = if i == 0 {
                    (&mut self.tile_a, "replay_still_a")
                } else {
                    (&mut self.tile_b, "replay_still_b")
                };
                upload_texture(ctx, id, &mut tile.tex, &mut tile.size, &frame);
            } else if !preview.done() {
                // Still decoding: it stays for the next repaint.
                self.sharp[i] = Some(preview);
            }
        }
        let now = Instant::now();
        // The clock runs while any clip of the angle can show a picture:
        // side by side keeps going after the shorter one has ended. A clip
        // that has not started yet, or one that failed, does not run it.
        if self.playing && self.clock_runs(shot, shots_dir) {
            let dt = self
                .last_tick
                .map(|t| now.saturating_duration_since(t).as_secs_f64())
                .unwrap_or(0.0);
            self.last_tick = Some(now);
            self.advance_timeline(dt);
        } else {
            // Do not advance while paused, while the reading has not begun,
            // or while every clip of the angle has failed.
            self.last_tick = None;
        }
        // Playback ends when every clip of the angle has settled — or when
        // every one of them failed: the playback then ends with what played
        // instead of freezing on a picture that is not coming. A reading
        // still behind the playhead holds the end back, as a pump that had
        // not finished did.
        if self.playing && self.playback_ended(shot, shots_dir) {
            if self.looping {
                self.loop_from_start(shot, shots_dir);
            } else {
                self.mark_eof();
            }
        }
    }

    /// Angle switch: the phone player's full-rounded segment, `Shot Vision` /
    /// `Impact Vision` / `Both`.
    pub(crate) fn render_angle_bar(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
    ) {
        let palette = theme::Palette::of(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            let mut picked = None;
            segmented_pill(ui, &palette, |ui| {
                for angle in [
                    ReplayAngle::Angle1,
                    ReplayAngle::Angle2,
                    ReplayAngle::SideBySide,
                ] {
                    let available = angle.available(shot, Some(shots_dir));
                    let selected = self.angle == angle;
                    let resp = ui
                        .add_enabled_ui(available, |ui| {
                            segment_button(ui, &palette, angle.label(), selected, 28.0)
                        })
                        .inner;
                    let clicked = resp.clicked();
                    if !available {
                        resp.on_disabled_hover_text(format!(
                            "This shot has no clip for {}",
                            angle.label()
                        ));
                    }
                    if clicked && !selected {
                        picked = Some(angle);
                    }
                }
            });
            if let Some(angle) = picked {
                self.angle = angle;
                self.preferred = angle;
                self.picked = Some(angle);
                self.tile_a.clear_texture();
                self.tile_b.clear_texture();
                // The new angle's clips open and their readings fill; the
                // picture comes from the store at the current position.
                self.open_clips(shot, shots_dir, Some(ui.ctx()));
                if !self.playing {
                    self.show_still(ui.ctx());
                }
            }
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

    /// The real aspect of each tile: what its clip measured — the clip's own
    /// properties once it is open, else this run's memory of the slot's
    /// earlier clips — or its texture once there is one. NaN until none is
    /// known, so the packers fall back to 16:9.
    pub(crate) fn dual_aspects(&self) -> [f32; 2] {
        let slots = self.slots_for_angle();
        let aspect =
            |slot: Option<u8>,
             clip: &Option<ClipFrames>,
             tex: &Option<egui::TextureHandle>| {
                if let Some(info) = clip.as_ref().and_then(ClipFrames::info) {
                    if info.height > 0 {
                        return info.width as f32 / info.height as f32;
                    }
                }
                if let Some((w, h)) = slot.and_then(crate::video::known_dims) {
                    if h > 0 {
                        return w as f32 / h as f32;
                    }
                }
                match tex {
                    Some(t) => {
                        let [w, h] = t.size();
                        if h > 0 {
                            w as f32 / h as f32
                        } else {
                            f32::NAN
                        }
                    }
                    None => f32::NAN,
                }
            };
        [
            aspect(slots[0], &self.clip_a, &self.tile_a.tex),
            aspect(slots[1], &self.clip_b, &self.tile_b.tex),
        ]
    }

    /// Remember what the clips measured, so a window can size itself to them
    /// before their first frame is decoded.
    fn remember_clip_dims(&self) {
        #[cfg(test)]
        if crate::video::dims_recording_paused_for_tests() {
            return;
        }
        let Some((_, slots)) = self.clips_of.as_ref() else {
            return;
        };
        for (i, clip) in [&self.clip_a, &self.clip_b].into_iter().enumerate() {
            if let (Some(info), Some(slot)) = (clip.as_ref().and_then(ClipFrames::info), slots[i])
            {
                crate::video::remember_dims(slot, info.width, info.height);
            }
        }
    }

    /// Whether the window may still take the shape of its content: only
    /// before the first picture. Once a video is playing or has been shown,
    /// the window keeps its size — it never resizes mid-playback.
    pub(crate) fn may_take_shape(&self) -> bool {
        !self.playing && self.tile_a.tex.is_none() && self.tile_b.tex.is_none()
    }

    /// The shape (width / height) of everything [`Self::show_bare`] shows, once
    /// the pictures are known. Automatic arranges two videos as they fit best
    /// into a window of size `base`.
    pub(crate) fn content_aspect(&self, layout: ReplayLayout, base: egui::Vec2) -> Option<f32> {
        let [a, b] = self.dual_aspects();
        if self.angle != ReplayAngle::SideBySide {
            return a.is_finite().then_some(a);
        }
        if !(a.is_finite() && b.is_finite()) {
            return None;
        }
        let mode = match layout {
            ReplayLayout::Automatic => {
                pick_pack_mode(egui::Rect::from_min_size(egui::Pos2::ZERO, base), a, b)
            }
            ReplayLayout::SideBySide => PackMode::SideBySide,
            ReplayLayout::Stacked => PackMode::Stacked,
        };
        Some(combined_aspect(mode, a, b))
    }

    /// Single or side-by-side video tiles filling the available width, packed
    /// by the real clip aspects, leaving room below for
    /// [`Self::render_transport`]. Returns whether a video was clicked.
    pub(crate) fn render_tiles(&mut self, ui: &mut egui::Ui, id_prefix: &str) -> bool {
        let mut clicked = false;
        let frame = ui.available_size();
        // Both panes whenever the angle shows both, even while the second
        // clip is still on its way: the layout is laid out from the start.
        let two_up = self.angle == ReplayAngle::SideBySide;
        // The video gives way, so that the controls below stay in the window.
        let spacing = ui.spacing().item_spacing.y;
        let avail_h = (frame.y - self.transport_h - spacing).max(DUAL_TILE_MIN_H);
        let tiles = if two_up { 2.0 } else { 1.0 };
        self.tile_px = egui::vec2(frame.x / tiles, avail_h) * ui.ctx().pixels_per_point();
        let playing = self.playing;
        let seconds = self.timeline.position;
        let fps = self.timeline.fps;
        if two_up {
            let id_a = format!("{id_prefix}_angle1");
            let id_b = format!("{id_prefix}_angle2");
            // Pack the two clips by their real aspects: equal heights and
            // proportional widths side by side, or equal widths and
            // proportional heights stacked, whichever fills the room better.
            let area =
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(frame.x, avail_h));
            let aspects = self.dual_aspects();
            let mode = pick_pack_mode(area, aspects[0], aspects[1]);
            let [ra, rb] = pack_two(area, aspects[0], aspects[1], DUAL_VIEW_GAP, mode);
            self.tile_px = ra.size() * ui.ctx().pixels_per_point();
            if mode == PackMode::SideBySide {
                let gap = (rb.min.x - ra.max.x).max(0.0);
                ui.horizontal(|ui| {
                    // Only the explicit gap between the tiles.
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // The pack centres the pair; the layout must keep that
                    // centre instead of pinning the pair to the left edge.
                    ui.add_space(ra.min.x.max(0.0));
                    let (size_a, size_b) = (ra.size(), rb.size());
                    ui.allocate_ui_with_layout(size_a, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        clicked |= replay_tile_ui(
                            ui,
                            &id_a,
                            &mut self.tile_a,
                            self.clip_a.as_ref(),
                            playing,
                            seconds,
                            fps,
                            ReplayAngle::Angle1.label(),
                            size_a,
                        );
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(size_b, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        clicked |= replay_tile_ui(
                            ui,
                            &id_b,
                            &mut self.tile_b,
                            self.clip_b.as_ref(),
                            playing,
                            seconds,
                            fps,
                            ReplayAngle::Angle2.label(),
                            size_b,
                        );
                    });
                });
            } else {
                let gap = (rb.min.y - ra.max.y).max(0.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    // As above: the pack's centre, not the top edge.
                    ui.add_space(ra.min.y.max(0.0));
                    let (size_a, size_b) = (ra.size(), rb.size());
                    ui.allocate_ui_with_layout(size_a, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        clicked |= replay_tile_ui(
                            ui,
                            &id_a,
                            &mut self.tile_a,
                            self.clip_a.as_ref(),
                            playing,
                            seconds,
                            fps,
                            ReplayAngle::Angle1.label(),
                            size_a,
                        );
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(size_b, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        clicked |= replay_tile_ui(
                            ui,
                            &id_b,
                            &mut self.tile_b,
                            self.clip_b.as_ref(),
                            playing,
                            seconds,
                            fps,
                            ReplayAngle::Angle2.label(),
                            size_b,
                        );
                    });
                });
            }
        } else {
            let label = if self.angle == ReplayAngle::Angle2 {
                ReplayAngle::Angle2.label()
            } else {
                ReplayAngle::Angle1.label()
            };
            let id_a = format!("{id_prefix}_angle1");
            clicked = replay_tile_ui(
                ui,
                &id_a,
                &mut self.tile_a,
                self.clip_a.as_ref(),
                playing,
                seconds,
                fps,
                label,
                egui::vec2(frame.x.max(200.0), avail_h),
            );
        }
        clicked
    }

    /// The phone player's transport: the slim scrubber across the video's
    /// width, then the round Play / Pause, the frame steps, the speeds as one
    /// segmented pill, the round loop toggle and the readout — whose frame
    /// number is the only one on screen.
    /// Records its own height so [`Self::render_tiles`] leaves exactly enough
    /// room for it.
    pub(crate) fn render_transport(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
    ) {
        let top = ui.cursor().min.y;
        let _ = self.render_seek_bar(ui, shot, shots_dir);
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
            let palette = theme::Palette::of(ui.ctx());
            let playing = self.scrubbing.unwrap_or(self.playing);
            // The round play / pause button.
            let play = round_icon_button(
                ui,
                &palette,
                true,
                if playing {
                    theme::draw_pause_icon
                } else {
                    theme::draw_play_icon
                },
                if playing { "Pause" } else { "Play" },
            );
            if play.clicked() {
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
                // Stopped at the start: the still at 0.0, sharp for a clip
                // too large for the store.
                self.settle(shot, shots_dir, ui.ctx());
            }

            ui.separator();

            // The speeds as one segmented pill.
            let mut picked = None;
            let current = self.timeline.speed;
            segmented_pill(ui, &palette, |ui| {
                for s in REPLAY_SPEEDS {
                    let resp = segment_button(ui, &palette, &speed_label(s), (s - current).abs() < 1e-9, 26.0);
                    if resp.clicked() {
                        picked = Some(s);
                    }
                }
            });
            if let Some(s) = picked {
                self.timeline.set_speed(s);
            }

            // The round loop toggle.
            let looping = self.looping;
            let loop_btn = round_icon_button(
                ui,
                &palette,
                looping,
                theme::draw_loop_icon,
                if looping {
                    "Looping: the clip starts over at the end"
                } else {
                    "Loop: play the clip again at the end"
                },
            );
            if loop_btn.clicked() {
                self.looping = !looping;
            }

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

    /// The phone player's slim scrubber: a thin track with the played part
    /// filled in the accent and the rest in the stripe, a round handle with a
    /// ring around it, and the whole row a generous drag area. The bar spans
    /// the video's full width; the frame number lives in the readout below
    /// the transport, not beside the bar. The picture follows while it is
    /// dragged; playback goes on when it is released.
    fn render_seek_bar(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
    ) -> egui::Rect {
        let palette = theme::Palette::of(ui.ctx());
        let mut seek = egui::Rect::NOTHING;
        let mut pressed = false;
        ui.horizontal(|ui| {
            let width = ui.available_width().max(40.0);
            let (rect, resp) = ui.allocate_exact_size(
                egui::vec2(width, SCRUB_ROW_H),
                egui::Sense::click_and_drag(),
            );
            seek = rect;
            pressed = resp.is_pointer_button_down_on();
            let track =
                egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width(), TRACK_H));
            ui.painter().rect_filled(track, TRACK_H / 2.0, palette.stripe);
            let duration = self.timeline.duration.max(0.001);
            let frac = (self.timeline.position / duration).clamp(0.0, 1.0) as f32;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(track.min, egui::vec2(track.width() * frac, TRACK_H)),
                TRACK_H / 2.0,
                palette.accent,
            );
            let handle = egui::pos2(track.min.x + track.width() * frac, rect.center().y);
            ui.painter().circle_stroke(
                handle,
                HANDLE_R,
                egui::Stroke::new(3.0_f32, palette.on_accent),
            );
            ui.painter().circle_filled(handle, HANDLE_R - 1.5, palette.accent);
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            // Drag or click moves the position; the picture follows at once.
            if resp.dragged() || resp.drag_started() || resp.clicked() {
                if let Some(at) = resp.interact_pointer_pos() {
                    let f = ((at.x - track.min.x) / track.width()).clamp(0.0, 1.0);
                    self.scrub_to(f as f64 * duration, ui.ctx());
                }
            }
        });
        // A window that paused out of sight owes its sharp frame now.
        if std::mem::take(&mut self.sharpen_on_render) && !self.playing {
            self.sharpen(shot, shots_dir, Some(ui.ctx()));
        }
        // The bar has stood still long enough: the frame there goes sharp.
        if self
            .sharpen_since
            .is_some_and(|t| t.elapsed() >= SHARPEN_AFTER)
        {
            self.sharpen(shot, shots_dir, Some(ui.ctx()));
        }
        if self.scrubbing.is_some() && !pressed {
            self.end_scrub(shot, shots_dir, ui.ctx());
        }
        seek
    }

    /// The picture follows the bar from the store: the frames the one reading
    /// of the file holds are already there, so the drag shows them at once
    /// and no decoder is started or stopped for it. Once the bar stands still,
    /// a clip too large for the store gets its frame sharp.
    fn scrub_to(&mut self, secs: f64, ctx: &egui::Context) {
        if self.scrubbing.is_none() {
            self.scrubbing = Some(self.playing);
            self.pause();
        }
        // The position moved: the sharp decode of the old one ends.
        self.cancel_sharp();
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

/// A fully rounded pill container around one row of [`segment_button`]s,
/// like the phone player's speed and angle switches.
fn segmented_pill(ui: &mut egui::Ui, palette: &theme::Palette, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(palette.border_stroke())
        .corner_radius(999.0)
        .inner_margin(egui::Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                add(ui);
            });
        });
}

/// One fully rounded segment inside a [`segmented_pill`]: the picked one is
/// filled with the accent and reads in the accent's own text, the others stay
/// clear until hovered.
fn segment_button(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    text: &str,
    selected: bool,
    min_height: f32,
) -> egui::Response {
    let font = egui::FontId::proportional(14.0);
    let color = if selected {
        palette.on_accent
    } else {
        palette.strong
    };
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_owned(), font.clone(), color));
    let (width, height) = (galley.size().x, galley.size().y);
    let size = egui::vec2((width + 28.0).max(56.0), (height + 12.0).max(min_height));
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            palette.accent
        } else if response.hovered() {
            palette.hover
        } else {
            egui::Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, rect.height() / 2.0, fill);
        ui.painter()
            .galley(rect.center() - egui::vec2(width / 2.0, height / 2.0), galley, color);
    }
    response
}

/// A round button with a drawn icon, like the phone player's play and loop
/// buttons. `on` fills it with the accent and draws the icon in the accent's
/// own text; off leaves the theme's button fill and a border, the icon in the
/// strong text.
fn round_icon_button(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    on: bool,
    icon: fn(&egui::Painter, egui::Rect, egui::Color32),
    tooltip: &str,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ROUND_BTN, ROUND_BTN), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if on { palette.accent } else { palette.button };
        ui.painter().circle_filled(rect.center(), ROUND_BTN / 2.0, fill);
        if !on {
            let stroke = palette.border_stroke();
            ui.painter()
                .circle_stroke(rect.center(), ROUND_BTN / 2.0 - stroke.width / 2.0, stroke);
        }
        let icon_color = if on { palette.on_accent } else { palette.strong };
        icon(ui.painter(), rect, icon_color);
    }
    response.on_hover_text(tooltip)
}

/// `0.25×` style speed labels without trailing zeroes, as the phone's pill.
fn speed_label(s: f64) -> String {
    let t = format!("{s:.2}");
    let t = t.trim_end_matches('0').trim_end_matches('.');
    format!("{t}×")
}

/// Impact and flight numbers of the shot: the same measured values,
/// labelled and explained the same way, as Home's Last Shot and the Last
/// Shot window show.
/// The shot's numbers as compact tiles. Returns each tile's rect, so a test
/// can hold the tiles inside the window at every size.
fn render_metrics(ui: &mut egui::Ui, shot: &StoredShot) -> Vec<egui::Rect> {
    let s = &shot.shot;
    let mut metrics: Vec<ShotMetric> = vec![
        ShotMetric {
            id: None,
            label: "Result",
            value: s.result.clone(),
            unit: "",
            hover: None,
        },
        ShotMetric {
            id: None,
            label: "Club",
            value: s.club.clone(),
            unit: "",
            hover: None,
        },
    ];
    metrics.extend(shot_metrics::tiles(s));
    // One row per packing of the tiles at their measured widths: a fixed
    // row of content-sized tiles ran past the window's edge in the small
    // windows and its last labels were cut off. Packed greedily against the
    // room there is, the tiles fall to a further row instead, at every
    // width, and no metric is dropped to make the rows fit.
    const GAP: f32 = 8.0;
    const MIN_WIDTH: f32 = 84.0;
    let chrome = theme::tile_chrome(ui.ctx());
    let available = ui.available_width();
    let inner = |columns: usize| {
        let columns = columns as f32;
        ((available - GAP * (columns - 1.0)) / columns - chrome).floor()
    };
    let one_row = inner(metrics.len()) >= MIN_WIDTH;
    let columns = if one_row {
        metrics.len()
    } else {
        metrics.len().div_ceil(2)
    };
    let floor = inner(columns).max(40.0);
    // The width each tile will take: its floor, or its label and value at
    // their fonts, whichever is wider. A few points of slack so rounding in
    // the galley never pushes a tile over the edge.
    let text_width = |text: &str, size: f32| -> f32 {
        ui.fonts(|fonts| {
            fonts
                .layout(
                    text.to_owned(),
                    egui::FontId::proportional(size),
                    egui::Color32::WHITE,
                    f32::INFINITY,
                )
                .rect
                .width()
        })
    };
    let widths: Vec<f32> = metrics
        .iter()
        .map(|metric| {
            let content = text_width(metric.label, 11.0)
                .max(text_width(&metric.value, 16.0) + 3.0 + text_width(metric.unit, 11.0));
            // The tile takes the floor or its content, whichever is wider,
            // plus its margins and stroke.
            (content + 10.0).max(floor) + chrome
        })
        .collect();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut row: Vec<usize> = Vec::new();
    let mut row_w = 0.0;
    for (index, width) in widths.iter().enumerate() {
        if !row.is_empty() && row_w + GAP + width > available {
            rows.push(std::mem::take(&mut row));
            row_w = 0.0;
        }
        row_w += if row.is_empty() { *width } else { GAP + width };
        row.push(index);
    }
    if !row.is_empty() {
        rows.push(row);
    }
    let mut rects = Vec::with_capacity(metrics.len());
    for (row_index, row) in rows.iter().enumerate() {
        if row_index > 0 {
            ui.add_space(6.0);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for index in row {
                let metric = &metrics[*index];
                let response =
                    theme::metric_tile(ui, metric.label, &metric.value, metric.unit, floor, 1.0);
                rects.push(response.rect);
                if let Some(hover) = metric.hover {
                    response.on_hover_text(hover);
                }
            }
        });
    }
    rects
}

/// One replay tile: draws the frame the shared reading holds at this
/// window's playhead. Returns whether the video was clicked.
#[allow(clippy::too_many_arguments)]
fn replay_tile_ui(
    ui: &mut egui::Ui,
    id: &str,
    tile: &mut ReplayTile,
    clip: Option<&ClipFrames>,
    playing: bool,
    seconds: f64,
    fps: f64,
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
                if playing {
                    tile.show_frame(ui.ctx(), id, clip, seconds, fps);
                }
                let idle = !playing && tile.tex.is_none();
                clicked = paint_tile(ui, &tile.tex, &tile_status(clip), area, idle).clicked();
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

    /// Test hook: put these handles in the player's slots, as if they were
    /// opened for the shot's angles, so a test can stand a reading of its own
    /// — stubbed or real — under the playback state machine.
    pub(crate) fn set_clips_for_tests(
        &mut self,
        shot: &StoredShot,
        shots_dir: &Path,
        a: ClipFrames,
        b: Option<ClipFrames>,
    ) {
        let slots = self.slots_for_angle().map(|slot: Option<u8>| {
            slot.filter(|slot| shot_store::shot_video_path(shots_dir, shot, *slot).is_some())
        });
        self.clip_a = Some(a);
        self.clip_b = b;
        self.clips_of = Some((shot.id.clone(), slots));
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
                ..Default::default()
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

    /// D1: a clip the record still names but the disk has lost is not
    /// available, so the windows fall back to what is really there instead of
    /// reserving half a picture for it.
    #[test]
    fn a_listed_clip_whose_file_is_gone_is_not_available() {
        let temp_guard = crate::testdirs::TempDirGuard::new("player-shots");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("gone")).unwrap();
        std::fs::write(dir.join("gone").join("angle_1.mp4"), b"clip").unwrap();

        let shot = sample_shot("gone", 2);
        // By the record alone both angles look present...
        assert!(ReplayAngle::SideBySide.available(&shot, None));
        // ...on disk only one is, so the mode falls back to the single one.
        assert!(!ReplayAngle::SideBySide.available(&shot, Some(&dir)));
        assert!(ReplayAngle::Angle1.available(&shot, Some(&dir)));
        assert!(!ReplayAngle::Angle2.available(&shot, Some(&dir)));
        assert_eq!(ReplayAngle::for_shot(&shot, Some(&dir)), ReplayAngle::Angle1);
        assert_eq!(
            ReplayAngle::SideBySide.or_available(&shot, Some(&dir)),
            ReplayAngle::Angle1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A single video choice never falls back to the other video: a shot
    /// without the picked clip stays in the no-video state of that choice —
    /// set, re-set, or with the other clip arriving late. Both videos still
    /// show what there is, as far as it goes.
    #[test]
    fn a_single_choice_never_falls_back_to_the_other_video() {
        let temp_guard = crate::testdirs::TempDirGuard::new("single-choice");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut shot = sample_shot("single", 0);
        let swing = dir.join("swing.mp4");
        std::fs::write(&swing, b"clip").unwrap();
        shot_store::attach_shot_video(&dir, &mut shot, 25, &swing, Some(1)).unwrap();

        // Impact only, a shot with only the down-the-line clip: the view
        // stays on the picked video's no-video state.
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle2, &shot);
        assert_eq!(player.angle, ReplayAngle::Angle2);
        player.configure_for_shot(&shot);
        assert_eq!(player.angle, ReplayAngle::Angle2);

        // The other clip arriving late does not switch the single view,
        // and nothing waits to join it: that was it.
        player.show_new_clips(&shot, &dir);
        player.playing = true;
        let impact = dir.join("impact.mp4");
        std::fs::write(&impact, b"clip").unwrap();
        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2)).unwrap();
        player.show_new_clips(&shot, &dir);
        assert_eq!(player.angle, ReplayAngle::Angle2, "no switch, no join");
        assert_eq!(player.pending_join, None);

        // Both videos still show what there is, as far as it goes: a shot
        // with one clip on disk, nothing expected, opens as the single one.
        let mut one = sample_shot("single-1", 0);
        let only = dir.join("only.mp4");
        std::fs::write(&only, b"clip").unwrap();
        shot_store::attach_shot_video(&dir, &mut one, 25, &only, Some(1)).unwrap();
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::SideBySide, &one);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Repaint waits while the playback can still change the picture: it is
    /// playing, it is about to start, or it waits for a frame the reading has
    /// not reached; a settled still needs nothing.
    #[test]
    fn repaint_waits_while_the_picture_can_still_change() {
        let mut player = ReplayPlayer::new(30, ReplayAngle::SideBySide);
        assert!(!player.playing);
        assert!(!player.needs_repaint());

        player.playing = true;
        assert!(player.needs_repaint(), "playing repaints");
        player.playing = false;

        // A still the reading has not delivered yet keeps the fast repaint.
        player.still_wanted = true;
        assert!(player.needs_repaint(), "a missing still repaints");
        assert_eq!(player.repaint_after(), Duration::from_millis(8));
        player.still_wanted = false;
        assert!(!player.needs_repaint(), "a settled still is idle");

        // Playing waits for the clip's own frame interval, not the minimum.
        player.timeline.fps = 25.0;
        player.playing = true;
        assert_eq!(player.repaint_after(), Duration::from_secs_f64(1.0 / 25.0));
    }

    /// A stub `ffmpeg` for the player tests: the probe branch always reports
    /// a 2x2 clip at 10 fps; the decode branch does what `decode` says.
    #[cfg(unix)]
    fn player_test_stub(dir: &std::path::Path, name: &str, decode: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let stub = dir.join(name);
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\n\
                 case \" $* \" in\n\
                 *\" pipe:1 \"*)\n\
                 {decode}\n\
                 ;;\n\
                 *)\n\
                 echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
                 echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
                 ;;\n\
                 esac\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        stub
    }

    /// The clock and the end follow the readings: a clip that has not begun
    /// holds the clock, as a pump that was still Starting did; a reading that
    /// fills or filled frames runs it to the end; a clip that failed ends the
    /// playback with what played instead of freezing on a picture that is not
    /// coming.
    #[test]
    #[cfg(unix)]
    fn the_clock_and_the_end_follow_the_readings() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        // The stub's 2x2 must not land in the process-wide dims cache under
        // a test of the layout that sizes itself from it.
        let _pause = crate::video::pause_dims_recording_for_tests();
        let _timeouts = crate::video::shorten_timeouts_for_tests(
            Duration::from_secs(6),
            Duration::from_secs(3),
        );
        let guard = crate::testdirs::TempDirGuard::new("player-clock");
        let dir = guard.path().to_path_buf();
        let silent = player_test_stub(&dir, "silent", "exec sleep 60");
        let dead = player_test_stub(&dir, "dead", "exit 1");
        let full = player_test_stub(
            &dir,
            "full",
            &format!("{}exit 0", "printf 'AAAAAAAAAAAA'; ".repeat(20)),
        );
        let ctx = egui::Context::default();

        // A clip that has not begun holds the clock.
        let shot = sample_shot("clock", 1);
        // The clip file is there for the shot record; the reading itself is
        // the stub's, whatever the file holds.
        let shot_dir = dir.join("clock");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        let starting = ClipFrames::open_shared_with_ffmpeg(
            std::path::Path::new("/fake-starting.mp4"),
            || {},
            &silent,
        );
        player.set_clips_for_tests(&shot, &dir, starting, None);
        player.playing = true;
        player.tick(&ctx, &shot, &dir);
        assert!(
            !player.clock_runs(&shot, &dir),
            "a clip that has not begun holds the clock"
        );
        assert_eq!(player.timeline.position, 0.0);
        player.close();

        // A clip that fails ends the playback, once its reading has failed.
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        let broken = ClipFrames::open_shared_with_ffmpeg(
            std::path::Path::new("/fake-broken.mp4"),
            || {},
            &dead,
        );
        player.set_clips_for_tests(&shot, &dir, broken, None);
        player.playing = true;
        let until = Instant::now() + Duration::from_secs(5);
        while player.playing {
            assert!(Instant::now() < until, "the playback never ended");
            player.tick(&ctx, &shot, &dir);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(player.reached_eof, "a failed clip ends the playback");
        player.close();

        // A clip that fills runs the clock to the end, then ends it.
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        let whole = ClipFrames::open_shared_with_ffmpeg(
            std::path::Path::new("/fake-whole.mp4"),
            || {},
            &full,
        );
        player.set_clips_for_tests(&shot, &dir, whole, None);
        player.playing = true;
        let mut saw_position = false;
        let until = Instant::now() + Duration::from_secs(10);
        while player.playing {
            assert!(Instant::now() < until, "the playback never ended");
            player.tick(&ctx, &shot, &dir);
            saw_position |= player.timeline.position > 0.0;
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_position, "the clock never ran");
        assert!(player.reached_eof);
        // The whole clip is 20 frames at 10 fps: the timeline ran its length.
        assert!((player.timeline.duration - 2.0).abs() < 1e-9);
        player.close();
    }

    /// Side by side, a clip that failed does not end the playback while the
    /// other still has picture to give: playback goes on with the healthy
    /// clip to its length, then ends — as the pump's ended-set did, where a
    /// failed pump was done but a running one held the end back.
    #[test]
    #[cfg(unix)]
    fn a_partial_failure_ends_with_the_healthy_clip() {
        use crate::video::lock_for_tests;
        let _hw = lock_for_tests();
        let _pause = crate::video::pause_dims_recording_for_tests();
        let _timeouts = crate::video::shorten_timeouts_for_tests(
            Duration::from_secs(6),
            Duration::from_secs(3),
        );
        let guard = crate::testdirs::TempDirGuard::new("player-partial-eof");
        let dir = guard.path().to_path_buf();
        let dead = player_test_stub(&dir, "dead", "exit 1");
        let full = player_test_stub(
            &dir,
            "full",
            &format!("{}exit 0", "printf 'AAAAAAAAAAAA'; ".repeat(20)),
        );
        let ctx = egui::Context::default();
        // Both clip files are there; the readings are the stubs'.
        let shot = sample_shot("partial", 2);
        let shot_dir = dir.join("partial");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        std::fs::write(shot_dir.join("angle_2.mp4"), b"clip").unwrap();

        let mut player = ReplayPlayer::new(10, ReplayAngle::SideBySide);
        let healthy = ClipFrames::open_shared_with_ffmpeg(
            std::path::Path::new("/fake-healthy.mp4"),
            || {},
            &full,
        );
        let broken = ClipFrames::open_shared_with_ffmpeg(
            std::path::Path::new("/fake-broken2.mp4"),
            || {},
            &dead,
        );
        player.set_clips_for_tests(&shot, &dir, healthy, Some(broken));
        player.playing = true;

        // Wait for both readings to settle: the healthy one read, the broken
        // one failed.
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let settled = player
                .clip_a
                .as_ref()
                .is_some_and(|c| c.reading() == ClipReading::Read)
                && player
                    .clip_b
                    .as_ref()
                    .is_some_and(|c| c.reading() == ClipReading::Failed);
            if settled || Instant::now() > until {
                break;
            }
            player.tick(&ctx, &shot, &dir);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(player.playing, "a failed clip must not end the playback");
        assert!(
            !player.reached_eof,
            "the healthy clip still has picture to give"
        );

        // Playback goes on with the healthy clip to its length, then ends.
        let until = Instant::now() + Duration::from_secs(10);
        while player.playing {
            assert!(Instant::now() < until, "the playback never ended");
            player.tick(&ctx, &shot, &dir);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(player.reached_eof, "the healthy clip ends the playback");
        // The playback ended with the healthy clip — 20 frames at 10 fps —
        // not at the broken clip's nominal end: the timeline's length is the
        // longer of the two (the seek bar runs to it, as the pumps' did), but
        // the end is the picture's.
        assert!((player.timeline.duration - 9.0).abs() < 1e-9);
        assert!(
            player.timeline.position < 3.0,
            "the playback ran on to the broken clip's nominal end"
        );
        player.close();
    }

    /// A clip too large for the store shows its paused frame sharp: the
    /// one-shot decode starts when the store's frame is too small for the
    /// tile, and playback ends it — the store's frames are the playback.
    #[test]
    #[cfg(unix)]
    fn the_paused_window_gets_its_frame_sharp() {
        use crate::video::clip_tests::sample_clip;
        let _hw = crate::video::lock_for_tests();
        let _pause = crate::video::pause_dims_recording_for_tests();
        if crate::video::find_ffmpeg_for_host().is_none() {
            return;
        }
        let guard = crate::testdirs::TempDirGuard::new("sharp-pause");
        let dir = guard.path().to_path_buf();
        let ctx = egui::Context::default();

        // A small clip is sharp at any window size: the store's frame is the
        // picture, and no decode is started for it.
        let Some(clip) = sample_clip(&dir, "sharp", "320x240", 20, 25) else {
            return;
        };
        let mut shot = sample_shot("sharp", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &clip, Some(1)).unwrap();
        let real = ClipFrames::open(&shot_store::shot_video_path(&dir, &shot, 1).unwrap(), || {});
        crate::video::clip_tests::wait_done(&real);
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle1, &shot);
        player.set_clips_for_tests(&shot, &dir, real, None);
        player.tile_px = egui::vec2(640.0, 480.0);
        player.settle(&shot, &dir, &ctx);
        assert!(
            player.sharp[0].is_none(),
            "a small clip needs no sharp decode"
        );
        player.close();

        // A clip whose frames are not sharp enough — read to nothing, as a
        // capped clip's store is small — gets the one-shot decode; playback
        // ends it, the store's frames are the playback.
        let shot_dir = dir.join("notsharp");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut shot = sample_shot("notsharp", 0);
        shot.angle1 = Some("angle_1.mp4".to_string());
        let empty = player_test_stub(&dir, "empty", "exit 0");
        let stubbed = ClipFrames::open_shared_with_ffmpeg(
            &shot_store::shot_video_path(&dir, &shot, 1).unwrap(),
            || {},
            &empty,
        );
        // The reading ends with nothing to show: the store's frame at any
        // position is missing, and the tile owes a sharp one.
        let until = Instant::now() + Duration::from_secs(10);
        while stubbed.reading() == ClipReading::Starting && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle1, &shot);
        player.set_clips_for_tests(&shot, &dir, stubbed, None);
        player.tile_px = egui::vec2(640.0, 480.0);
        player.settle(&shot, &dir, &ctx);
        assert!(
            player.sharp[0].is_some(),
            "a clip too small for the tile gets the one-shot decode"
        );
        player.restart_from_zero(&shot, &dir);
        assert!(
            player.sharp[0].is_none(),
            "playback ends the sharp decode"
        );
        player.close();
    }

    /// Play starts a file whose reading failed again, as the pump did when it
    /// found the decoder not running: the failed handle gives way to a fresh
    /// reading of the file.
    #[test]
    #[cfg(unix)]
    fn play_starts_a_failed_reading_again() {
        use crate::video::clip_tests::sample_clip;
        let _hw = crate::video::lock_for_tests();
        let _pause = crate::video::pause_dims_recording_for_tests();
        if crate::video::find_ffmpeg_for_host().is_none() {
            return;
        }
        let guard = crate::testdirs::TempDirGuard::new("sharp-retry");
        let dir = guard.path().to_path_buf();
        let Some(clip) = sample_clip(&dir, "retry", "320x240", 20, 25) else {
            return;
        };
        let mut shot = sample_shot("retry", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &clip, Some(1)).unwrap();
        let path = shot_store::shot_video_path(&dir, &shot, 1).unwrap();

        // The registered reading of the file fails, as a broken decode does.
        let dead = player_test_stub(&dir, "dead", "exit 1");
        let failed = ClipFrames::open_shared_with_ffmpeg(&path, || {}, &dead);
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle1, &shot);
        player.set_clips_for_tests(&shot, &dir, failed, None);
        let until = Instant::now() + Duration::from_secs(10);
        while player
            .clip_a
            .as_ref()
            .is_none_or(|clip| clip.reading() != ClipReading::Failed)
        {
            assert!(Instant::now() < until, "the stub reading never failed");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Play starts the file again: a fresh reading takes the handle over.
        player.toggle_play(&shot, &dir);
        assert!(player.playing);
        let until = Instant::now() + Duration::from_secs(10);
        while player
            .clip_a
            .as_ref()
            .is_none_or(|clip| clip.reading() == ClipReading::Failed)
        {
            assert!(
                Instant::now() < until,
                "Play did not start the failed reading again"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        player.close();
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
    fn the_scrub_sits_directly_under_the_video_and_spans_its_width() {
        let shot = sample_shot("shot-0003-3", 2);
        let temp_guard = crate::testdirs::TempDirGuard::new("player-tail");
        let dir = temp_guard.path().to_path_buf();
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
                    player.render_tiles(ui, "test_replay");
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
            // The scrubber takes the video's whole width: the frame number
            // moved to the readout below the transport, not beside the bar.
            assert!((seek.width() - width).abs() < 0.5, "{angle:?}: {seek:?}");
            assert!((seek.min.x - video.min.x).abs() < 0.5, "{angle:?}");
            assert!(seek.min.y >= video.max.y - 0.5, "below the video");
            assert!(seek.min.y - video.max.y < 12.0, "directly under it");
        }
    }

    /// The swing video opens the window, the impact video follows.
    #[test]
    fn a_second_clip_joins_the_first_once_it_arrives() {
        let temp_guard = crate::testdirs::TempDirGuard::new("join-clip");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (first, second) in [(1, 2), (2, 1)] {
            let clip = |shot: &mut StoredShot, slot: i32| match slot {
                1 => shot.angle1 = Some("angle_1.mp4".into()),
                _ => shot.angle2 = Some("angle_2.mp4".into()),
            };
            let mut shot = sample_shot("shot-0001-1", 0);
            clip(&mut shot, first);
            let put = |shot: &StoredShot, root: &std::path::Path| {
                for name in [&shot.angle1, &shot.angle2].into_iter().flatten() {
                    let d = root.join(&shot.id);
                    let _ = std::fs::create_dir_all(&d);
                    let _ = std::fs::write(d.join(name), b"clip");
                }
            };
            put(&shot, &dir);
            let mut player = ReplayPlayer::new(40, ReplayAngle::for_shot(&shot, None));
            player.show_new_clips(&shot, &dir);
            assert_ne!(player.angle, ReplayAngle::SideBySide);
            player.timeline.seek(0.5);

            clip(&mut shot, second);
            put(&shot, &dir);
            player.show_new_clips(&shot, &dir);
            assert_eq!(player.angle, ReplayAngle::SideBySide);
            assert!(player.still_wanted, "both get a picture");
            assert_eq!(player.timeline.position, 0.5);

            // From now on it is the user's choice, as it is for other shots.
            player.angle = ReplayAngle::Angle1;
            player.show_new_clips(&shot, &dir);
            let two = sample_shot("shot-0002-2", 2);
            put(&two, &dir);
            player.show_new_clips(&two, &dir);
            assert_eq!(player.angle, ReplayAngle::Angle1);
        }
    }

    /// A clip that arrived mid-play but never becomes readable does not hold
    /// its join: the pane stays empty and the join is given up on.
    #[test]
    fn a_join_that_never_becomes_readable_is_given_up_on() {
        let _wait = shorten_pending_join_for_tests(Duration::from_millis(10));
        let guard = crate::testdirs::TempDirGuard::new("player-join");
        let dir = guard.path().to_path_buf();
        let shot = sample_shot("join", 1);
        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(10, ReplayAngle::SideBySide);
        player.pending_join = Some(2);
        player.pending_join_since = Some(Instant::now());
        player.playing = true;
        player.tick(&ctx, &shot, &dir);
        std::thread::sleep(Duration::from_millis(30));
        player.tick(&ctx, &shot, &dir);
        assert_eq!(player.pending_join, None, "the join is given up on");
        assert_eq!(player.pending_join_since, None);
    }

    /// A new shot lays both panes out from the start when its second clip is
    /// still expected; the clip that arrives while the first plays joins in
    /// its own pane without interrupting it, and one that arrives after the
    /// end replays both from the start. Only the first wanted: that was it.
    #[test]
    fn a_late_clip_joins_without_interrupting_the_first() {
        let temp_guard = crate::testdirs::TempDirGuard::new("late-clip");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shot_dir = dir.join("shot-0001-1");
        std::fs::create_dir_all(&shot_dir).unwrap();
        let mut one = sample_shot("shot-0001-1", 1);
        one.video = VideoFlag::Expected;
        let two = sample_shot("shot-0001-1", 2);
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();

        // The second clip is expected: both panes are laid out from the
        // start, while only the first is on disk.
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::SideBySide, &one);
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        player.autoplay();
        player.play_when_ready = false;
        player.show_new_clips(&one, &dir);
        player.playing = true;

        // The clip arrives while the first plays: it joins in its own pane,
        // and the first goes on — nothing is restarted or blanked.
        std::fs::write(shot_dir.join("angle_2.mp4"), b"clip").unwrap();
        player.show_new_clips(&two, &dir);
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        assert!(player.playing, "the first clip goes on");
        assert_eq!(player.pending_join, Some(2));

        // A clip that arrives after the end replays both from the start.
        std::fs::remove_file(shot_dir.join("angle_2.mp4")).unwrap();
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::SideBySide, &one);
        player.autoplay();
        player.play_when_ready = false;
        player.show_new_clips(&one, &dir);
        player.playing = true;
        player.mark_eof();
        std::fs::write(shot_dir.join("angle_2.mp4"), b"clip").unwrap();
        player.show_new_clips(&two, &dir);
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        assert!(player.play_when_ready, "both from the start");

        // Only the first is wanted: a second clip does not change that.
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle1, &one);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        player.show_new_clips(&one, &dir);
        player.playing = true;
        player.show_new_clips(&two, &dir);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        assert_eq!(player.pending_join, None);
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
        let temp_guard = crate::testdirs::TempDirGuard::new("scrub");
        let dir = temp_guard.path().to_path_buf();
        // 4:3 like a webcam, and much shorter than the nominal length.
        let Some(clip) = sample_clip(&dir, "scrub", "320x240", 20, 25) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let mut shot = sample_shot("shot-0001-1", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &clip, Some(1)).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(30, ReplayAngle::Angle1);
        player.open_clips(&shot, &dir, None);
        crate::video::clip_tests::wait_done(player.clip_a.as_ref().unwrap());
        let _ = ctx.run(Default::default(), |ctx| player.tick(ctx, &shot, &dir));
        assert!((player.timeline.duration - 0.8).abs() < 1e-9);
        assert_eq!(player.timeline.fps, 25.0);

        // While dragging: the frame is there at once, from the store, with no
        // decoder started or stopped for it.
        player.playing = true;
        let _ = ctx.run(Default::default(), |ctx| player.scrub_to(0.4, ctx));
        assert_eq!(player.tile_a.size, [320, 240], "in the clip's own size");
        assert!(!player.still_wanted && !player.playing);
        assert_eq!(player.frame_index(), 10);

        // Released: goes on playing from there, from the very same frame —
        // the clock runs on the store, no pump is launched.
        player.end_scrub(&shot, &dir, &ctx);
        assert!(player.playing);
        let before = player.timeline.position;
        let until = Instant::now() + Duration::from_secs(2);
        while player.timeline.position <= before {
            assert!(Instant::now() < until, "playback never moved on");
            let _ = ctx.run(Default::default(), |ctx| player.tick(ctx, &shot, &dir));
            std::thread::sleep(Duration::from_millis(10));
        }
        let shown = player.clip_a.as_ref().unwrap().frame(player.frame_index()).unwrap();
        assert_eq!((shown.width, shown.height), (320, 240));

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
        let temp_guard = crate::testdirs::TempDirGuard::new("auto");
        let dir = temp_guard.path().to_path_buf();
        let (Some(swing), Some(impact)) = (
            sample_clip(&dir, "auto-swing", "320x240", 20, 25),
            sample_clip(&dir, "auto-impact", "240x320", 6, 3),
        ) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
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

        let mut player = ReplayPlayer::new(40, ReplayAngle::for_shot(&shot, None));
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

    /// Runs the real ffmpeg; skipped where it is missing. The clip that
    /// arrives while the first plays starts in its own pane from its own
    /// start, the first keeps playing beside it, and both play to the end.
    #[test]
    fn a_clip_that_arrives_late_starts_in_its_own_pane() {
        use crate::video::clip_tests::sample_clip;
        let temp_guard = crate::testdirs::TempDirGuard::new("late-join");
        let dir = temp_guard.path().to_path_buf();
        let (Some(swing), Some(impact)) = (
            sample_clip(&dir, "join-swing", "320x240", 20, 25),
            sample_clip(&dir, "join-impact", "240x320", 6, 3),
        ) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let mut shot = sample_shot("shot-0001-1", 0);
        shot.video = VideoFlag::Expected;
        shot_store::attach_shot_video(&dir, &mut shot, 25, &swing, Some(1)).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        // The second clip is expected: both panes from the start.
        player.prefer(ReplayAngle::SideBySide, &shot);
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        player.autoplay();
        let draw = |player: &mut ReplayPlayer, shot: &StoredShot| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    player.show(ui, shot, &dir, "join");
                });
            });
            std::thread::sleep(Duration::from_millis(5));
        };
        let until = Instant::now() + Duration::from_secs(20);
        while !player.playing {
            assert!(Instant::now() < until, "playback never started");
            draw(&mut player, &shot);
        }
        // The second clip arrives while the first plays.
        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2)).unwrap();
        draw(&mut player, &shot);
        assert!(player.playing, "the first clip goes on");
        // Its reading starts in its own pane, from its own start...
        let until = Instant::now() + Duration::from_secs(10);
        while !matches!(
            player.clip_b.as_ref().map(ClipFrames::reading),
            Some(ClipReading::Reading) | Some(ClipReading::Read)
        ) {
            assert!(Instant::now() < until, "the late clip's reading never started");
            assert!(
                player.clip_b.as_ref().map(ClipFrames::reading) != Some(ClipReading::Failed),
                "the late clip's reading failed"
            );
            draw(&mut player, &shot);
        }
        // ...and both play to the end: the longer one last, the shorter one
        // holding its last frame.
        let until = Instant::now() + Duration::from_secs(20);
        while player.playing {
            assert!(Instant::now() < until, "playback never ended");
            draw(&mut player, &shot);
        }
        assert!(player.reached_eof);
        assert!(player.tile_a.tex.is_some(), "the first clip's last frame stays");

        player.close();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&swing);
        let _ = std::fs::remove_file(&impact);
    }

    /// Runs the real ffmpeg; skipped where it is missing. Side by side ends
    /// with the longer clip: the shorter one holds its last frame while the
    /// longer plays on, and the timeline spans both of them.
    #[test]
    fn side_by_side_plays_both_clips_to_the_end() {
        use crate::video::clip_tests::sample_clip;
        let temp_guard = crate::testdirs::TempDirGuard::new("dual-end");
        let dir = temp_guard.path().to_path_buf();
        // 0.8 s of swing against 2.0 s of impact, like the real clips.
        let (Some(swing), Some(impact)) = (
            sample_clip(&dir, "dual-swing", "320x240", 20, 25),
            sample_clip(&dir, "dual-impact", "240x320", 6, 3),
        ) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let mut shot = sample_shot("shot-0001-1", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &swing, Some(1)).unwrap();
        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2)).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::SideBySide);
        player.autoplay();
        let draw = |player: &mut ReplayPlayer| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    player.show(ui, &shot, &dir, "dual");
                });
            });
            std::thread::sleep(Duration::from_millis(5));
        };
        let until = Instant::now() + Duration::from_secs(20);
        while !player.playing {
            assert!(Instant::now() < until, "playback never started");
            draw(&mut player);
        }
        // The shorter clip is fully read first, and the playback goes on.
        while player.clip_a.as_ref().map(ClipFrames::reading) != Some(ClipReading::Read) {
            assert!(Instant::now() < until, "the swing clip never finished reading");
            draw(&mut player);
        }
        assert!(player.playing, "the longer clip keeps playing");
        // The timeline spans the longer clip, once both are measured.
        assert!(
            (player.timeline.duration - 2.0).abs() < 0.15,
            "the timeline runs to the longer clip: {}",
            player.timeline.duration
        );
        while player.playing {
            assert!(Instant::now() < until, "playback never ended");
            draw(&mut player);
        }
        assert!(player.reached_eof);
        assert!(
            player.tile_a.tex.is_some(),
            "the finished clip holds its last frame"
        );

        player.close();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&swing);
        let _ = std::fs::remove_file(&impact);
    }

    /// The content aspect comes from what the clips measured — the run's
    /// memory of the slot's earlier clips, before their files are read — and
    /// the window keeps its size once a video is playing or a picture was
    /// shown: it never resizes mid-playback.
    #[test]
    fn the_window_shape_comes_from_the_measured_clip_sizes() {
        // The dims test lock: the resize test pins the sizes for its whole
        // run, and a write landing inside it would be frozen away — this
        // test waits instead.
        let _dims = crate::video::dims_test_lock_for_tests();
        let _pause = crate::video::pause_dims_recording_for_tests();
        crate::video::remember_dims(1, 1536, 1440);
        crate::video::remember_dims(2, 480, 640);
        let mut player = ReplayPlayer::new(40, ReplayAngle::SideBySide);
        // Before any clip is open: the remembered sizes give the aspects.
        let [a, b] = player.dual_aspects();
        assert!((a - 1536.0 / 1440.0).abs() < 1e-6, "{a}");
        assert!((b - 480.0 / 640.0).abs() < 1e-6, "{b}");
        let aspect = player
            .content_aspect(ReplayLayout::Automatic, egui::vec2(640.0, 360.0))
            .expect("the remembered sizes shape the window");
        assert!(aspect.is_finite() && aspect > 0.0);
        assert!(player.may_take_shape(), "nothing shown yet");
        player.playing = true;
        assert!(!player.may_take_shape(), "playing keeps the size");
        player.playing = false;
        // A texture on a tile stands for a picture that was shown.
        let ctx = egui::Context::default();
        let image = egui::ColorImage::from_rgb([4, 4], &[255u8; 4 * 4 * 3]);
        player.tile_a.tex =
            Some(ctx.load_texture("shape-test-tile", image, egui::TextureOptions::LINEAR));
        assert!(!player.may_take_shape(), "a shown picture keeps the size");
    }

    /// The angles carry the phone player's names and the speeds its pill.
    #[test]
    fn the_controls_read_like_the_phone_player() {
        assert_eq!(ReplayAngle::Angle1.label(), "Shot Vision");
        assert_eq!(ReplayAngle::Angle2.label(), "Impact Vision");
        assert_eq!(ReplayAngle::SideBySide.label(), "Both");
        assert_eq!(speed_label(0.1), "0.1×");
        assert_eq!(speed_label(0.25), "0.25×");
        assert_eq!(speed_label(0.5), "0.5×");
        assert_eq!(speed_label(1.0), "1×");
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

    /// The metric tiles wrap inside the window at every size: a fixed row of
    /// content-sized tiles ran past the window's edge in the small windows
    /// and its last labels were cut off there.
    #[test]
    fn the_metric_tiles_never_run_past_the_window_at_the_smallest_size() {
        let ctx = egui::Context::default();
        let shot = sample_shot("metrics", 0);
        let expected = 2 + crate::ui::shot_metrics::tiles(&shot.shot).len();
        for width in [640.0, 960.0, 1280.0] {
            let mut rects: Vec<egui::Rect> = Vec::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(width, 500.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    rects = render_metrics(ui, &shot);
                });
            });
            assert_eq!(rects.len(), expected, "every metric at {width}px");
            for rect in rects {
                assert!(
                    rect.min.x >= 0.0 && rect.max.x <= width,
                    "a tile ran past the {width}px window: {rect:?}"
                );
            }
        }
    }

    /// Three windows that can show the shot, started together, draw the same
    /// frame index at the same moment: the one reading of each file serves
    /// all of them, and no window costs a decode of its own. The three
    /// timelines are driven with one shared clock, as one repaint of the app
    /// drives the three windows together.
    #[test]
    #[cfg(unix)]
    fn the_three_windows_draw_the_same_frames_together() {
        use crate::video::clip_tests::sample_clip;
        // The stub-to-real dims must not land in the process-wide cache
        // under the tests that compare layouts.
        let _pause = crate::video::pause_dims_recording_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("same-frame");
        let dir = guard.path().to_path_buf();
        // Long enough that the reading is still running while it is watched.
        let Some(cache) = sample_clip(&dir, "same", "320x240", 120, 25) else {
            return;
        };
        let mut shot = sample_shot("same-frame", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &cache, Some(1)).unwrap();
        // The shot's own copy: the file the reading decodes.
        let decoded = shot_store::shot_video_path(&dir, &shot, 1).expect("the shot's copy");

        let ctx = egui::Context::default();
        // Three players stand in for the popup, the Last Shot window and the
        // replay window.
        let mut players = [
            ReplayPlayer::new(25, ReplayAngle::Angle1),
            ReplayPlayer::new(25, ReplayAngle::Angle1),
            ReplayPlayer::new(25, ReplayAngle::Angle1),
        ];
        for player in &mut players {
            player.prefer(ReplayAngle::Angle1, &shot);
            player.restart_from_zero(&shot, &dir);
        }
        // The reading begins; until it does the clock is held, as it is for
        // every window.
        let until = Instant::now() + Duration::from_secs(20);
        while !players[0].clock_runs(&shot, &dir) {
            assert!(Instant::now() < until, "the reading never began");
            for player in &mut players {
                player.tick(&ctx, &shot, &dir);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // One decode serves the three windows, however many there are: the
        // clip's one reading is the only ffmpeg decoding it.
        let children = ffmpeg_children_with(Some(&decoded));
        assert!(
            children.len() <= 1,
            "the three windows cost {} ffmpeg children decoding it: {children:?}",
            children.len()
        );
        // The store is ahead of the playhead before the rounds begin, so the
        // frames they compare are read whatever the machine's speed.
        let rounds = 40;
        let until = Instant::now() + Duration::from_secs(20);
        while players[0]
            .clip_a
            .as_ref()
            .is_none_or(|clip| clip.frames_read() <= rounds)
        {
            assert!(Instant::now() < until, "the reading never got ahead");
            for player in &mut players {
                player.tick(&ctx, &shot, &dir);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // One shared clock, one shared frame: every window is on the same
        // frame of the same reading.
        let frame = 1.0 / 25.0;
        for round in 1..=rounds {
            for player in &mut players {
                player.advance_timeline(frame);
            }
            let index = players[0].frame_index();
            assert_eq!(index, round, "round {round}");
            for player in &players[1..] {
                assert_eq!(
                    player.frame_index(),
                    index,
                    "the windows drifted apart at frame {index}"
                );
            }
            let shown = players[0]
                .clip_a
                .as_ref()
                .and_then(|clip| clip.frame(index))
                .expect("the store has the frame");
            for player in &players[1..] {
                let same = player
                    .clip_a
                    .as_ref()
                    .and_then(|clip| clip.frame(index))
                    .expect("the store has the frame");
                assert_eq!(shown.rgb[0], same.rgb[0], "frame {index} differs");
            }
        }
        for player in &mut players {
            player.close();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The `ffmpeg` children of this process: pid, resident memory in KiB
    /// and CPU ticks (user + system). With a clip path, only the children
    /// decoding that file — one test's own decode, and no other's.
    /// Measurement runs only.
    #[cfg(unix)]
    fn ffmpeg_children_with(path: Option<&std::path::Path>) -> Vec<(u32, u64, u64)> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return out;
        };
        let parent = std::process::id().to_string();
        let needle = path.map(|path| path.to_string_lossy().into_owned());
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_string_lossy().parse::<u32>().ok() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // The command name comes first and may hold spaces and
            // brackets: the fields after the closing bracket count, so
            // state is field 0 here, the parent pid field 1, and utime
            // and stime fields 11 and 12.
            let Some((_, rest)) = stat.rsplit_once(") ") else {
                continue;
            };
            let fields: Vec<&str> = rest.split_whitespace().collect();
            if fields.get(1) != Some(&parent.as_str()) {
                continue;
            }
            let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            if !cmdline.contains("ffmpeg") {
                continue;
            }
            if let Some(needle) = &needle {
                if !cmdline.contains(needle) {
                    continue;
                }
            }
            let rss = std::fs::read_to_string(format!("/proc/{pid}/status"))
                .ok()
                .and_then(|status| {
                    status
                        .lines()
                        .find(|line| line.starts_with("VmRSS:"))
                        .and_then(|line| line.split_whitespace().nth(1)?.parse().ok())
                })
                .unwrap_or(0);
            let cpu = fields
                .get(11)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_add(
                    fields
                        .get(12)
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0),
                );
            out.push((pid, rss, cpu));
        }
        out
    }

    /// Every `ffmpeg` child of this process, whichever file it decodes.
    #[cfg(unix)]
    fn ffmpeg_children() -> Vec<(u32, u64, u64)> {
        ffmpeg_children_with(None)
    }

    /// Ticks the players for `secs`, as the window's repaint loop would.
    #[cfg(unix)]
    fn tick_players(
        players: &mut [&mut ReplayPlayer],
        shot: &StoredShot,
        dir: &std::path::Path,
        ctx: &egui::Context,
        secs: f64,
    ) {
        let until = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < until {
            for player in players.iter_mut() {
                player.tick(ctx, shot, dir);
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    /// The test process's own resident memory in KiB: the read frames live
    /// here now, not only in the children.
    #[cfg(unix)]
    fn app_rss_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find(|line| line.starts_with("VmRSS:"))
                    .and_then(|line| line.split_whitespace().nth(1)?.parse().ok())
            })
            .unwrap_or(0)
    }

    /// One measured phase: keep ticking the players while the children and
    /// this process are sampled twice, then print what they cost at their
    /// peak. A file's one reading decodes when a window first shows it and
    /// ends with the read: the phase's process count is the decode's, and
    /// steady playback from the read frames costs no process — the memory
    /// line carries the frames this process holds.
    #[cfg(unix)]
    fn report_phase(
        label: &str,
        players: &mut [&mut ReplayPlayer],
        shot: &StoredShot,
        dir: &std::path::Path,
        ctx: &egui::Context,
    ) {
        let sample = || {
            let children = ffmpeg_children();
            let rss: u64 = children.iter().map(|(_, rss, _)| rss).sum::<u64>() + app_rss_kib();
            let cpu: u64 = children.iter().map(|(_, _, cpu)| cpu).sum();
            (children.len(), rss, cpu)
        };
        // The first sample comes early: a short clip's one reading can be
        // read and gone within the phase, and the decode is what is measured.
        tick_players(players, shot, dir, ctx, 0.1);
        let before = sample();
        tick_players(players, shot, dir, ctx, 1.0);
        let after = sample();
        let procs = before.0.max(after.0);
        let rss = before.1.max(after.1);
        let cpu_pct = after.2.saturating_sub(before.2) as f64;
        // 100 ticks per second per core on Linux.
        eprintln!(
            "{label:<30} processes: {procs}  memory: {:>7.1} MiB  cpu: {:>4.0}% of one core",
            rss as f64 / 1024.0,
            cpu_pct
        );
    }

    /// Measures what showing one shot's videos costs while the windows show
    /// it: how many `ffmpeg` processes run, the memory they hold and the
    /// CPU they take — with every window still, one playing and all three
    /// playing — and how much an impact-size encode slows down while the
    /// decoders run. Run with `MLM2PRO_MEASURE_DIR` pointing at a `shots/`
    /// folder (a copy of the garage shots); ignored by default so the suite
    /// stays offline and hardware-free.
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn measure_decode_cost_with_the_windows_open() {
        let Some(dir) = std::env::var_os("MLM2PRO_MEASURE_DIR") else {
            eprintln!("MLM2PRO_MEASURE_DIR is not set — nothing measured");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let shot = crate::shot_store::load_shots(&dir)
            .into_iter()
            .find(|shot| shot.angle1.is_some() && shot.angle2.is_some())
            .expect("a shot with both videos in MLM2PRO_MEASURE_DIR");
        let fps = shot.clip_fps.max(1);
        eprintln!(
            "measuring shot {} ({} @ {} fps)",
            shot.id,
            shot.angle1.as_deref().unwrap_or("?"),
            fps
        );

        // Three players stand in for the three windows that can show the
        // shot: the popup, the Last Shot window and the replay window.
        let ctx = egui::Context::default();
        let mut popup = ReplayPlayer::new(fps, ReplayAngle::Angle1);
        let mut last_shot = ReplayPlayer::new(fps, ReplayAngle::Angle1);
        let mut replay_window = ReplayPlayer::new(fps, ReplayAngle::Angle1);
        for player in [&mut popup, &mut last_shot, &mut replay_window] {
            player.prefer(ReplayAngle::Angle1, &shot);
        }

        report_phase(
            "all three windows still",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );

        popup.restart_from_zero(&shot, &dir);
        report_phase(
            "popup playing, others still",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );

        last_shot.restart_from_zero(&shot, &dir);
        report_phase(
            "popup + Last Shot playing",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );

        replay_window.restart_from_zero(&shot, &dir);
        report_phase(
            "all three playing",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );

        // The encode-starvation case: an impact-size encode (30 frames at
        // the clip's rate, 4 Mbit) while a decode runs, then again with
        // every window closed. Three runs each: the first encode after a
        // decode phase warms the page cache and the CPU clocks, and a single
        // run in each state would read as an order effect, not a cost.
        // The read frames are in this process by now, so the windows reopen
        // the file to put a decode back under the encode; the one decode of
        // the file ends as fast as it can, so only the first run competes.
        let clip = crate::shot_store::shot_video_path(&dir, &shot, 1).expect("the clip");
        for player in [&mut popup, &mut last_shot, &mut replay_window] {
            player.close();
        }
        popup.restart_from_zero(&shot, &dir);
        let encode = |label: &str| {
            for run in 1..=3 {
                let start = Instant::now();
                let ok =
                    std::process::Command::new(crate::video::find_ffmpeg_for_host().expect("ffmpeg"))
                        .args(["-hide_banner", "-loglevel", "error", "-i"])
                        .arg(&clip)
                        .args(["-t", "0.75", "-an", "-c:v", "libx264", "-b:v", "4M", "-f", "null", "-"])
                        .status()
                        .is_ok_and(|status| status.success());
                eprintln!(
                    "{label:<30} impact encode {run}: {} in {:.2} s",
                    if ok { "ok" } else { "FAILED" },
                    start.elapsed().as_secs_f64()
                );
            }
        };
        encode("decoders running");
        drop(popup);
        drop(last_shot);
        drop(replay_window);
        std::thread::sleep(Duration::from_millis(500));
        encode("windows closed");

        // The shot's both videos, the same three windows, measured last with
        // the encode case done so nothing else decodes under it. The count
        // the phases print is the criterion: two ffmpeg children between
        // them — one per video, however many windows show it.
        let mut popup = ReplayPlayer::new(fps, ReplayAngle::SideBySide);
        let mut last_shot = ReplayPlayer::new(fps, ReplayAngle::SideBySide);
        let mut replay_window = ReplayPlayer::new(fps, ReplayAngle::SideBySide);
        for player in [&mut popup, &mut last_shot, &mut replay_window] {
            player.prefer(ReplayAngle::SideBySide, &shot);
        }
        report_phase(
            "both videos, all still",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );
        popup.restart_from_zero(&shot, &dir);
        report_phase(
            "both videos, popup playing",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );
        last_shot.restart_from_zero(&shot, &dir);
        replay_window.restart_from_zero(&shot, &dir);
        report_phase(
            "both videos, all three playing",
            &mut [&mut popup, &mut last_shot, &mut replay_window],
            &shot,
            &dir,
            &ctx,
        );
    }
}
