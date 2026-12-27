//! Shared 2-pump [`ReplayPlayer`] engine for persisted shot clips.
//!
//! * both video angles (Shot Vision / Impact Vision / both), decoded from the
//!   `shots/<id>/angle_*.mp4` clips by `ffmpeg` subprocesses,
//! * the phone player's controls, in the theme's colours: a round
//!   **Play / Pause** button, a slim seek bar with the played part filled and
//!   a round handle (the whole row is the drag area); the frame number lives
//!   in the readout at the row's end, frame-step `-1f` / `+1f` buttons for
//!   frame-by-frame
//!   scrubbing through impact, the speeds (0.1x / 0.25x / 0.5x / 1.0x) as one
//!   segmented pill, and a round **loop** toggle.
//!
//! Playback comes from the pumps, in the clip's own resolution. Scrubbing and
//! stepping show the frames [`ClipFrames`] holds in memory, so the picture
//! follows the seek bar while it is dragged. If a clip is too large to be held
//! in full resolution, a pump adds the sharp frame once the bar stands still.
//!
//! **Compare** puts a second shot beside the first — [`Self::set_compare_shot`]:
//! the same angle of both shots, shot A left and shot B right, one set of
//! controls moving both, lined up at their impacts as closely as the saved
//! data allows (see [`impact_secs`]: the swing video lines up at the frame
//! the unit announced for it when the shot stores one, the middle frame for
//! the shots that have none; the Impact Vision clip lines up at the unit's
//! own impact frame on the burst when the shot's details record carries it,
//! the standing frame-9 assumption for the shots that have none; and the
//! nudge buttons shift shot B off either). Both is off while comparing; the
//! stats band shows both shots' values and their difference.
//!
//! The standalone replay window and [`crate::ui::replay_browser`] share it, so
//! playback, dual-angle sync, paused stepping, click-seeking, and EOF restart
//! behave identically.

use crate::impact_overlay::{ImpactOverlay, Toggles};
use crate::launch_monitor::mlm2pro::riff;
use crate::settings::{PreloadMode, ReplayLayout};
use crate::shot_store::{self, StoredShot, VideoFlag};
use crate::ui::ffmpeg_notice::{self, FfmpegCheck};
use crate::ui::quality_badge;
use crate::ui::theme;
use crate::ui::video_tiles::{
    combined_aspect, fit_aspect_inside, pack_two, paint_tile, pick_pack_mode, upload_texture,
    PackMode, DUAL_TILE_MIN_H, DUAL_VIEW_GAP,
};
use crate::video::memtrace::Job;
use crate::video::{
    ClipFrames, ClipInfo, FramePump, PumpStatus, ReplayTimeline, DEFAULT_HEIGHT, DEFAULT_WIDTH,
    REPLAY_SPEEDS,
};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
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
    pub(crate) fn slot_present(
        shot: &StoredShot,
        shots: Option<&std::path::Path>,
        slot: u8,
    ) -> bool {
        match shots {
            Some(dir) => shot.clip_available(dir, slot),
            None => {
                let name = if slot == 1 {
                    &shot.angle1
                } else {
                    &shot.angle2
                };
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

/// The frame the Impact Vision clip's impact is assumed at, for the shots
/// whose record does not carry the unit's own: the GS camera's 30-frame
/// burst puts the impact at frames 7 to 12 on the saved clips (measured on
/// the bright spike of the struck ball), and frame 9 stands for all of
/// them. The unit's own sub-frame estimate (`gsImpactFrame`, stored in the
/// shot's details record) wins whenever the shot has one. The swing video
/// does not need an assumption: the unit announces the frame its impact is
/// on, and the shot stores it ([`StoredShot::swing_impact_frame`]) when the
/// clip arrives with one — the middle frame is the estimate for the shots
/// that have none, and the nudge buttons shift shot B off either.
pub const IMPACT_VISION_IMPACT_FRAME: f64 = 9.0;

/// Seconds from the start of a clip of this slot to its impact: the swing
/// video at the frame the unit announced for it when the shot stores one —
/// a 0-based index into the stored clip's own frames (the stored clip is the
/// announced file, copied verbatim; checked on 49 stored clips, the announced
/// frame is always inside the clip and within a few frames of its middle) —
/// else at the clip's middle frame; the Impact Vision clip at the unit's own
/// impact frame on the burst ([`gs_impact_frame`], a frame index on the
/// 240 fps scale the clip's 30 frames come from — the very index the clip
/// plays) and [`IMPACT_VISION_IMPACT_FRAME`] for the shots whose record
/// carries none; never past the clip's own end.
fn impact_secs(
    slot: u8,
    fps: f64,
    duration: f64,
    impact_frame: Option<u32>,
    gs_impact_frame: Option<f32>,
) -> f64 {
    match slot {
        1 => match impact_frame {
            Some(frame) => ((frame as f64) / fps.max(1.0)).min(duration),
            None => duration / 2.0,
        },
        _ => {
            let frame = gs_impact_frame.map_or(IMPACT_VISION_IMPACT_FRAME, |f| f as f64);
            // The clip's own rate turns the unit's frame index into
            // seconds — the one helper every view of the burst uses.
            (riff::impact_vision_secs(frame, fps)).min(duration)
        }
    }
}

/// The second shot of the compare mode, and the alignment nudge for it.
pub(crate) struct CompareState {
    /// Shot B, as the host read it this frame.
    shot: StoredShot,
    /// The angle showing when the comparing started, for "Stop comparing"
    /// to restore.
    angle_before: ReplayAngle,
    /// Whether the user changed the angle while comparing: that choice is
    /// kept when the comparing ends.
    angle_changed: bool,
    /// Frames shot B's video is shifted by (the nudge buttons), in B's clip
    /// frames for the slot both shots show.
    nudge_frames: i64,
}

/// How long a clip that arrived mid-play may take to become readable before
/// its join is given up on: the probe is a short `ffmpeg -i`, and a hang
/// must not hold the pane's join forever.
const PENDING_JOIN_WAIT: Duration = Duration::from_secs(10);

/// Test hook: the pending-join wait a test shortened.
#[cfg(test)]
static PENDING_JOIN_WAIT_OVERRIDE: std::sync::Mutex<Option<Duration>> = std::sync::Mutex::new(None);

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

/// The pending-join wait override is process-wide, and the late-clip test
/// relies on the full wait: run at once, the give-up test's short wait gives
/// up the late clip's join before its probe finishes and its pump never
/// starts. Both tests take this lock.
#[cfg(test)]
static PENDING_JOIN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Transport height assumed before the first frame measures it.
const DEFAULT_TRANSPORT_H: f32 = 84.0;

/// Height of the scrub row: the slim track lives inside a generous drag area.
const SCRUB_ROW_H: f32 = 28.0;
/// Thickness of the scrubber's track and the round handle's radius.
const TRACK_H: f32 = 6.0;
const HANDLE_R: f32 = 9.0;
/// Side of the round play and loop buttons.
const ROUND_BTN: f32 = 36.0;

/// Which form of the replay readout fits the space left on the transport
/// row: everything, the frame counter gone, or the current time alone. The
/// readout must stay on one line — the fixed transport band cuts off a
/// wrapped second line — so on a narrow row it gives way piece by piece
/// instead of wrapping.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Readout {
    /// `0:00.0 / 0:08.0 frame 0/120` — everything on the line.
    Full,
    /// `0:00.0 / 0:08.0` — the frame counter gave way.
    TimeOnly,
    /// `0:00.0` — only the current time fits.
    Compact,
}

/// The choice for measured widths and the room left. The frame counter is
/// the first to go (the agreed narrow-window fix), then the total; the
/// current time is the last thing standing.
fn readout_choice(room: f32, spacing: f32, time_w: f32, frame_w: f32, compact_w: f32) -> Readout {
    if time_w <= room && time_w + spacing + frame_w <= room {
        Readout::Full
    } else if time_w <= room {
        Readout::TimeOnly
    } else {
        // The total does not fit either; the compact form (or, below the
        // window's own minimum, nothing) is all the row can hold.
        let _ = compact_w;
        Readout::Compact
    }
}

/// The rendered width of one readout piece, measured with the same galley
/// the label itself uses: monospace + strong for the times, weak for the
/// frame counter.
fn readout_width(ui: &egui::Ui, text: &str, time_style: bool) -> f32 {
    let rich = if time_style {
        egui::RichText::new(text).monospace().strong()
    } else {
        egui::RichText::new(text).weak()
    };
    egui::WidgetText::from(rich)
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::FontSelection::Default,
        )
        .size()
        .x
}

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

/// What `clip_a` and `clip_b` were opened for: shot A's id, shot B's id
/// while comparing, the slots with a clip, the preload mode and the lossless
/// choice their stores were read with.
type ClipsOf = (String, Option<String>, [Option<u8>; 2], PreloadMode, bool);

/// Shared 2-pump replay playback controller used by both the standalone
/// Shot Replay viewport and the inline Shot Replays tab.
pub(crate) struct ReplayPlayer {
    pub angle: ReplayAngle,
    /// What to show of shots that have it.
    preferred: ReplayAngle,
    /// The angle the user has just chosen, see [`Self::take_picked`].
    picked: Option<ReplayAngle>,
    /// How much of the video scrubbing holds in memory, from the settings;
    /// the drop-down in [`Self::render_transport`] changes it and
    /// [`Self::take_picked_preload`] hands the choice to the window, which
    /// saves it. The next [`Self::open_clips`] then reloads the open clips'
    /// stores at once.
    pub preload: PreloadMode,
    /// Whether the stores hold their frames compressed, from the settings;
    /// the check box beside the drop-down changes it,
    /// [`Self::take_picked_lossless`] hands the choice to the window.
    pub lossless: bool,
    /// The preload mode the user has just chosen, see
    /// [`Self::take_picked_preload`].
    picked_preload: Option<PreloadMode>,
    /// The lossless choice the user has just made, see
    /// [`Self::take_picked_lossless`].
    picked_lossless: Option<bool>,
    /// The slot of a clip that arrived while the shot is playing and whose
    /// pump is to start in its own pane, as soon as its properties are read.
    pending_join: Option<u8>,
    /// When [`Self::pending_join`] was asked for: the probe is a short
    /// `ffmpeg -i`, and a hang must not hold the join forever.
    pending_join_since: Option<Instant>,
    /// How often each pump has been restarted from its position after a
    /// stall; past two the pump fails and the playback ends cleanly.
    stall_restarts: [u8; 2],
    pub playing: bool,
    /// The round loop toggle: at the end the clip starts over instead of
    /// stopping (off, as it always was, until asked for).
    looping: bool,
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
    /// The last reason `play_if_ready` logged for waiting, so a wait is one
    /// log line and not one per frame.
    autoplay_note: Option<&'static str>,
    /// What `clip_a` and `clip_b` were opened for: shot A's id, shot B's id
    /// while comparing, the slots with a clip, the preload mode and the
    /// lossless choice their stores were read with.
    clips_of: Option<ClipsOf>,
    /// The shot being compared against, see [`Self::set_compare_shot`].
    compare: Option<CompareState>,
    /// The swing impact frame shot A's stored record carries, for the
    /// compare alignment ([`impact_secs`]); kept up to date by
    /// [`Self::open_clips`], which runs with the shot every frame. `None`
    /// while the shot has none: the middle frame stands in.
    impact_frame_a: Option<u32>,
    /// The unit's own impact frame on the GS burst that shot A's details
    /// record carries, for the compare alignment; kept up to date by
    /// [`Self::open_clips`]. `None` while the shot has no details record:
    /// the standing frame-9 assumption stands in.
    gs_impact_frame_a: Option<f32>,
    /// The aligned start is to be sought as soon as the clips are measured:
    /// set when the comparing starts, shot B changes or shot A changes.
    compare_start_pending: bool,
    /// Whether a compared side's clip is missing on disk: its tile reads
    /// "No video" instead of the decoder's status.
    tile_empty: [bool; 2],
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
    /// The three overlay toggles, folded from the settings by the window
    /// before every draw ([`Self::set_overlays`]); all off shows exactly what
    /// the app showed before the overlays existed.
    overlays_on: Toggles,
    /// The shot A side car of the shot's Impact extras (the quality badge's
    /// flags), loaded once per open shot pair in [`Self::open_clips`]; `None`
    /// for a shot without one.
    overlay_a: Option<std::sync::Arc<ImpactOverlay>>,
    /// The compared shot's side car while comparing, else shot A's: the
    /// side car of the shot tile B belongs to.
    overlay_b: Option<std::sync::Arc<ImpactOverlay>>,
    ffmpeg: FfmpegCheck,
    /// Test hook: the tile rectangles the last [`Self::render_tiles`] or
    /// [`Self::show_bare`] call laid out, in pane order — the layout must be
    /// identical before a clip arrives and after it lands.
    #[cfg(test)]
    tile_rects_for_tests: Vec<egui::Rect>,
    /// Test hook: the painted rect of every drawn "No video" label of the
    /// last draw, paired with the index of the tile it belongs to; the fit
    /// test asserts each sits inside its own tile. A tile whose label does
    /// not fit carries none.
    #[cfg(test)]
    no_video_labels_for_tests: Vec<(usize, egui::Rect)>,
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
            preload: PreloadMode::default(),
            lossless: false,
            picked_preload: None,
            picked_lossless: None,
            pending_join: None,
            pending_join_since: None,
            stall_restarts: [0, 0],
            playing: false,
            looping: false,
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
            autoplay_note: None,
            clips_of: None,
            compare: None,
            impact_frame_a: None,
            gs_impact_frame_a: None,
            compare_start_pending: false,
            tile_empty: [false, false],
            still_wanted: false,
            scrubbing: None,
            sharpen_since: None,
            tile_px: egui::Vec2::ZERO,
            reached_eof: false,
            last_tick: None,
            overlays_on: Toggles::default(),
            overlay_a: None,
            overlay_b: None,
            ffmpeg: FfmpegCheck::default(),
            #[cfg(test)]
            tile_rects_for_tests: Vec::new(),
            #[cfg(test)]
            no_video_labels_for_tests: Vec::new(),
        }
    }

    /// Test hook: the tile rectangles and the painted "No video" label
    /// rectangles (each with its tile's index) of the last draw.
    #[cfg(test)]
    pub(crate) fn tiles_and_labels_for_tests(&self) -> (Vec<egui::Rect>, Vec<(usize, egui::Rect)>) {
        (
            self.tile_rects_for_tests.clone(),
            self.no_video_labels_for_tests.clone(),
        )
    }

    /// No video can be played on this computer, see [`ffmpeg_notice`].
    pub(crate) fn ffmpeg_missing(&mut self) -> bool {
        self.ffmpeg.missing()
    }

    /// The three overlay toggles, folded from the settings by the window
    /// before every draw. Toggling a setting applies to the shots already
    /// saved at once: the overlays are drawn from the shot's stored data at
    /// display time, never baked into the clips.
    pub(crate) fn set_overlays(&mut self, toggles: Toggles) {
        self.overlays_on = toggles;
    }

    /// The Impact Vision overlay data for one tile: the shot's side car and
    /// the clip frame index at the playhead — when that tile shows the
    /// Impact clip, a toggle is on and the shot carries the data. The frame
    /// index comes from the tile's own clip's rate (the Impact clip is 3 fps
    /// whatever the timeline runs at), the very mapping the paused stills
    /// use, so the trail follows play, scrubbing and stepping alike.
    fn tile_impact(&self, idx: usize) -> Option<(std::sync::Arc<ImpactOverlay>, usize)> {
        let slot: Option<u8> = match &self.compare {
            Some(_) => Some(self.compare_slot()),
            None => self.slots_for_angle()[idx],
        };
        if slot != Some(2) || !(self.overlays_on.ball_tracer || self.overlays_on.clubhead) {
            return None;
        }
        let overlay = if idx == 0 {
            self.overlay_a.clone()?
        } else {
            self.overlay_b.clone()?
        };
        if overlay.frames.is_empty() {
            return None;
        }
        let clip = if idx == 0 { &self.clip_a } else { &self.clip_b };
        let fps = clip
            .as_ref()
            .and_then(ClipFrames::info)
            .map_or(riff::IMPACT_VIDEO_FPS as f64, |info| info.fps as f64)
            .max(1.0);
        let secs = match &self.compare {
            Some(_) => {
                let t_a = self.timeline.position + self.compare_zero();
                if idx == 0 {
                    t_a
                } else {
                    self.compare_b_time(t_a)
                }
            }
            None => self.timeline.position,
        };
        Some((overlay, frame_at(secs, fps)))
    }

    /// Play the shot without being asked to, and again from the start if its
    /// second clip arrives after the first one has ended.
    pub(crate) fn autoplay(&mut self) {
        self.autoplay = true;
        self.play_when_ready = true;
        self.autoplay_note = None;
        crate::crash::log_info("Shot replay: autoplay requested");
    }

    /// The angle to open with. A single video choice is that video, or the
    /// no-video state — never the other one, which the user did not ask to
    /// see. Both videos stays what it is when the record still expects the
    /// missing clip, so both panes are laid out from the start and a clip
    /// that arrives late joins in its own pane instead of switching the view
    /// mid-playback; and when the shot has no video at all it keeps the
    /// choice too — the empty pair is the shot's shape, the same rectangles
    /// a loading or a loaded shot lays out. Otherwise it opens with what
    /// there is.
    fn opening_angle(&self, wanted: ReplayAngle, shot: &StoredShot) -> ReplayAngle {
        match wanted {
            ReplayAngle::SideBySide => {
                if shot.video == VideoFlag::Expected || shot.video_count() == 0 {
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
        self.angle = self.single_view_angle(self.opening_angle(angle, shot));
    }

    /// The angle to show: comparing shows one angle of both shots, so Both
    /// never shows while comparing.
    fn single_view_angle(&self, angle: ReplayAngle) -> ReplayAngle {
        if self.compare.is_some() && angle == ReplayAngle::SideBySide {
            ReplayAngle::Angle1
        } else {
            angle
        }
    }

    /// The angle the user has chosen since the last call, to be remembered.
    pub(crate) fn take_picked(&mut self) -> Option<ReplayAngle> {
        self.picked.take()
    }

    /// The preload mode the drop-down has just chosen, for the window to save.
    pub(crate) fn take_picked_preload(&mut self) -> Option<PreloadMode> {
        self.picked_preload.take()
    }

    /// The lossless choice the check box has just made, for the window to save.
    pub(crate) fn take_picked_lossless(&mut self) -> Option<bool> {
        self.picked_lossless.take()
    }

    /// Whether the player is comparing two shots, see [`Self::set_compare_shot`].
    pub(crate) fn comparing(&self) -> bool {
        self.compare.is_some()
    }

    /// The shot compared against, as the host reads it: `Some` to compare
    /// against it, `None` to stop. The host calls this every frame with the
    /// shot its control has picked; the entry and the exit happen once.
    ///
    /// Entering remembers the angle showing — coming in from **Both** shows
    /// Shot Vision, since Both is off while comparing — and leaving restores
    /// it, unless the user picked another angle while comparing. The clips of
    /// both shots open with the same preload mode and lossless choice, so
    /// the memory holds roughly twice what a single shot held.
    pub(crate) fn set_compare_shot(&mut self, other: Option<&StoredShot>) {
        let wanted = other.map(|s| s.id.clone());
        let switching = self
            .compare
            .as_ref()
            .is_some_and(|c| wanted.as_deref() != Some(c.shot.id.as_str()));
        match (&mut self.compare, other) {
            // Entering the compare: remember the angle, lay the panes out
            // for the slot both shots show.
            (None, Some(b)) => {
                let angle_before = self.angle;
                self.pause();
                // The decoders show the one shot's slots; the compare wants
                // the same slot of both shots. Stop them here: paused pumps
                // a later Play would merely unpause would show shot A's
                // clips in both panes — and a Play whose pane B never ran
                // left it frozen on the one shot's picture.
                self.pump_a.stop();
                self.pump_b.stop();
                self.compare = Some(CompareState {
                    shot: b.clone(),
                    angle_before,
                    angle_changed: false,
                    nudge_frames: 0,
                });
                self.compare_start_pending = true;
                if self.angle == ReplayAngle::SideBySide {
                    // Both is off while comparing: Shot Vision takes over.
                    self.angle = ReplayAngle::Angle1;
                    self.tile_a.clear_texture();
                    self.tile_b.clear_texture();
                }
            }
            // A different shot: the alignment starts over for it.
            (Some(c), Some(b)) if switching => {
                c.shot = b.clone();
                c.nudge_frames = 0;
                self.compare_start_pending = true;
                // The old compare's clips are not the new one's: the decoders
                // stop, so a Play starts them fresh for the new shot instead
                // of unpausing the old one's.
                self.pump_a.stop();
                self.pump_b.stop();
                self.tile_a.clear_texture();
                self.tile_b.clear_texture();
            }
            // The same shot: keep it fresh — a clip may have arrived.
            (Some(c), Some(b)) => {
                c.shot = b.clone();
            }
            // Stopping: back to the one shot, the angle as it was. The
            // timeline keeps shot A's rate; its length goes back to the
            // nominal until the clips are measured again.
            (Some(c), None) => {
                let angle_before = c.angle_before;
                let angle_changed = c.angle_changed;
                self.compare = None;
                self.compare_start_pending = false;
                self.stop();
                self.tile_a.clear_texture();
                self.tile_b.clear_texture();
                self.timeline.duration = NOMINAL_CLIP_SECS;
                self.timeline.seek(0.0);
                if !angle_changed {
                    self.angle = angle_before;
                }
                self.still_wanted = true;
            }
            (None, None) => {}
        }
    }

    /// The nudge buttons: shift shot B's video by `frames` of its clip —
    /// `+1` one frame ahead, `-1` one frame behind — clamped so shot B's
    /// impact stays inside its clip. The position stays and both sides are
    /// re-shown at the new alignment.
    pub(crate) fn nudge_compare(
        &mut self,
        shot: &StoredShot,
        shots_dir: &Path,
        ctx: &egui::Context,
        frames: i64,
    ) {
        if self.compare.is_none() {
            return;
        }
        let fps_b = self
            .clip_b
            .as_ref()
            .and_then(ClipFrames::info)
            .map_or(self.timeline.fps, |i| i.fps as f64)
            .max(1.0);
        let (_, impact_b) = self.compare_impacts(self.compare_slot());
        let dur_b = self.clip_b.as_ref().and_then(ClipFrames::duration);
        let impact_b = impact_b.unwrap_or(0.0);
        let min_frames = -(impact_b * fps_b) as i64;
        let max_frames = dur_b.map_or(i64::MAX, |d| ((d - impact_b) * fps_b) as i64);
        if let Some(c) = self.compare.as_mut() {
            c.nudge_frames = (c.nudge_frames + frames).clamp(min_frames, max_frames);
        }
        self.settle(shot, shots_dir, ctx, Job::OneShot);
    }

    /// The slot both shots show while comparing: the single angle's.
    fn compare_slot(&self) -> u8 {
        match self.angle {
            ReplayAngle::Angle2 => 2,
            _ => 1,
        }
    }

    /// Where each side's impact sits in its clip, in seconds, for the slot
    /// both shots show — [`impact_secs`] at each side's announced swing
    /// frame and the unit's own impact frame on the burst, or the standing
    /// estimates for the side that has neither. `None` while a clip is not
    /// probed yet.
    fn compare_impacts(&self, slot: u8) -> (Option<f64>, Option<f64>) {
        let frame_b = self
            .compare
            .as_ref()
            .and_then(|c| c.shot.swing_impact_frame);
        let gs_b = self
            .compare
            .as_ref()
            .and_then(|c| c.shot.details.as_ref())
            .and_then(|d| d.timing.as_ref())
            .and_then(|t| t.gs_impact_frame);
        let side = |clip: &Option<ClipFrames>, frame: Option<u32>, gs: Option<f32>| {
            let clip = clip.as_ref()?;
            let info = clip.info()?;
            let duration = clip.duration()?;
            Some(impact_secs(slot, info.fps as f64, duration, frame, gs))
        };
        (
            side(&self.clip_a, self.impact_frame_a, self.gs_impact_frame_a),
            side(&self.clip_b, frame_b, gs_b),
        )
    }

    /// The seconds shot B's video is shifted by: the nudge buttons in frames
    /// of B's clip.
    fn compare_nudge_secs(&self) -> f64 {
        let Some(c) = &self.compare else {
            return 0.0;
        };
        let fps = self
            .clip_b
            .as_ref()
            .and_then(ClipFrames::info)
            .map_or(self.timeline.fps, |i| i.fps as f64)
            .max(1.0);
        c.nudge_frames as f64 / fps
    }

    /// The timeline's zero in compare mode: the position from where both
    /// clips have content — shot A's time `p` shows shot B at
    /// `p - (impact_a - impact_b) + nudge`, which is at or after B's start
    /// only from here on. Before it, shot B would hold its first frame and a
    /// decoder started there would run ahead of the alignment. Until both
    /// impacts are known there is no alignment to line up with: the zero
    /// stays at the top of the clips.
    fn compare_zero(&self) -> f64 {
        let (impact_a, impact_b) = self.compare_impacts(self.compare_slot());
        let (Some(impact_a), Some(impact_b)) = (impact_a, impact_b) else {
            return 0.0;
        };
        (impact_a - impact_b - self.compare_nudge_secs()).max(0.0)
    }

    /// The timeline position that puts both shots at their impact: shot A at
    /// its impact, shot B at its own plus the nudge.
    fn compare_playback_start(&self) -> f64 {
        let (impact_a, _) = self.compare_impacts(self.compare_slot());
        impact_a
            .map_or(0.0, |ia| (ia - self.compare_zero()).max(0.0))
            .min(self.timeline.duration)
    }

    /// Shot B's time in its clip at the timeline position `p` (shot A's time
    /// from [`Self::compare_zero`]): the two lined up at their impacts, plus
    /// the nudge. Until both impacts are known, shot B runs from its own top.
    fn compare_b_time(&self, p: f64) -> f64 {
        let (impact_a, impact_b) = self.compare_impacts(self.compare_slot());
        let shift = match (impact_a, impact_b) {
            (Some(a), Some(b)) => a - b,
            _ => 0.0,
        };
        p - shift + self.compare_nudge_secs()
    }

    /// The clip each pump shows: its slot and the file's path, `None` when
    /// the file is not there. Comparing puts the same slot of both shots side
    /// by side; the single view puts the angle's slots of the one shot.
    fn clip_targets(
        &self,
        shot: &StoredShot,
        shots_dir: &Path,
    ) -> [(Option<u8>, Option<PathBuf>); 2] {
        if let Some(c) = &self.compare {
            let slot = self.compare_slot();
            let path = |s: &StoredShot| shot_store::shot_video_path(shots_dir, s, slot);
            return [(Some(slot), path(shot)), (Some(slot), path(&c.shot))];
        }
        let slots = self.slots_for_angle();
        let paths = slots
            .map(|slot| slot.and_then(|slot| shot_store::shot_video_path(shots_dir, shot, slot)));
        let [path_a, path_b] = paths;
        [(slots[0], path_a), (slots[1], path_b)]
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
    /// never cuts this off, however long the popup has been open.
    pub(crate) fn playing_frames(&self) -> bool {
        self.playing
            && (self.pump_a.status().is_live()
                || ((self.angle == ReplayAngle::SideBySide || self.compare.is_some())
                    && self.pump_b.status().is_live()))
    }

    /// Only the video, filling `area`, for [`crate::ui::replay_popup`].
    /// Only the video, filling `area`, for the Last Shot window and the shot
    /// popup. `framed` is the held-space styling the Last Shot window asks
    /// for and the popup does not: an empty or still-loading pane keeps a
    /// soft frame, and a shot with no video reads "No video" in every pane —
    /// the very rectangles a loading or a loaded shot lays out. No label
    /// above any pane: the picture gets the whole space. The layout is the
    /// slots' preset space — final from the first frame, whatever the clips'
    /// real sizes turn out to be.
    pub(crate) fn show_bare(
        &mut self,
        ui: &mut egui::Ui,
        area: egui::Rect,
        shot: &StoredShot,
        shots_dir: &Path,
        layout: ReplayLayout,
        framed: bool,
    ) {
        self.show_new_clips(shot, shots_dir);
        // The angle stays what the user or the record picked; the pumps
        // themselves only ever open clips whose files are really there
        // (open_clips), so a lost file shows as a missing picture, not as a
        // silently switched mode.
        self.tick(ui.ctx(), shot, shots_dir);
        let both = self.angle == ReplayAngle::SideBySide;
        let [a, b] = if both {
            // Pack by the slots' preset aspects, so the bars are as small as
            // the window allows and the pack never changes when a clip
            // arrives; Automatic picks the orientation by the window's shape,
            // the stored picks stay what they say.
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
        #[cfg(test)]
        {
            self.tile_rects_for_tests = if both { vec![a, b] } else { vec![a] };
        }
        // The shot's own video state: a clip attached or still expected makes
        // an empty pane a loading one; nothing at all makes it "No video".
        let has_video = shot.video_count() > 0 || shot.video == VideoFlag::Expected;
        let playing = self.playing;
        // The Impact Vision overlays' data per tile, computed up front: the
        // panes below borrow the player's tiles mutably while they draw.
        let impact = [self.tile_impact(0), self.tile_impact(1)];
        #[cfg(test)]
        let mut label_rects: Vec<(usize, egui::Rect)> = Vec::new();
        let tiles = [
            (&mut self.tile_a, &self.pump_a, a, "popup_a"),
            (&mut self.tile_b, &self.pump_b, b, "popup_b"),
        ];
        for (index, (tile, pump, rect, id)) in
            tiles.into_iter().take(if both { 2 } else { 1 }).enumerate()
        {
            tile.next_picture(ui.ctx(), id, pump, playing);
            // The picture fills the pane's whole space: no label band above
            // it, in any window.
            let video_rect = rect;
            let has_picture = tile
                .tex
                .as_ref()
                .is_some_and(|t| t.size()[0] > 0 && t.size()[1] > 0);
            if framed && !has_picture {
                let palette = theme::Palette::of(ui.ctx());
                // The soft frame reads as held video space while the pane
                // has no picture yet, in the theme's own colours.
                ui.painter().rect_stroke(
                    rect,
                    6.0,
                    egui::Stroke::new(1.0_f32, palette.border),
                    egui::StrokeKind::Inside,
                );
                if !has_video {
                    // The label shrinks to the pane and hides when even the
                    // smallest size does not fit: a label clipped at a tile's
                    // edge is worse than none, and a tile too small for it
                    // keeps its frame and its picture space either way.
                    let center = video_rect.center();
                    let size_that_fits = [15.0_f32, 12.0, 10.0].into_iter().find(|size| {
                        let g = ui.painter().layout_no_wrap(
                            "No video".to_string(),
                            egui::FontId::proportional(*size),
                            palette.muted,
                        );
                        g.size().x <= video_rect.width() - 4.0
                            && g.size().y <= video_rect.height() - 4.0
                    });
                    if let Some(size) = size_that_fits {
                        ui.painter().text(
                            center,
                            egui::Align2::CENTER_CENTER,
                            "No video",
                            egui::FontId::proportional(size),
                            palette.muted,
                        );
                        #[cfg(test)]
                        {
                            let g = ui.painter().layout_no_wrap(
                                "No video".to_string(),
                                egui::FontId::proportional(size),
                                palette.muted,
                            );
                            label_rects
                                .push((index, egui::Rect::from_center_size(center, g.size())));
                        }
                    }
                }
            }
            let Some(tex) = &tile.tex else {
                continue;
            };
            let [w, h] = tex.size();
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            let rect = fit_aspect_inside(video_rect, w as f32 / h.max(1) as f32);
            ui.painter().image(tex.id(), rect, uv, theme::image_tint());
            // The Impact Vision overlays over the picture itself.
            if let Some((overlay, frame)) = &impact[index] {
                crate::impact_overlay::draw_tile(
                    ui.painter(),
                    rect,
                    overlay,
                    *frame,
                    self.overlays_on,
                    &theme::ImpactMarks::of(ui.ctx()),
                );
            }
        }
        #[cfg(test)]
        {
            self.no_video_labels_for_tests = label_rects;
        }
        self.play_if_ready(shot, shots_dir);
        if self.needs_repaint() {
            ui.ctx().request_repaint_after(self.repaint_after());
        }
    }

    /// Start what [`Self::autoplay`] asked for.
    ///
    /// Playing needs a clip to play: with none on disk yet the request waits
    /// (the clip's arrival is picked up here on a later frame) instead of
    /// marking the player as playing with no decoder behind it, which nothing
    /// would ever start (the Alignment-window "video only plays after
    /// switching the angle" hole). A shot that will never have a clip drops
    /// the request.
    fn play_if_ready(&mut self, shot: &StoredShot, shots_dir: &Path) {
        if !self.play_when_ready {
            return;
        }
        let have_clip = self
            .clip_targets(shot, shots_dir)
            .iter()
            .any(|(_, path)| path.is_some());
        if !have_clip {
            if shot.video == VideoFlag::Expected {
                self.note_autoplay("autoplay waits: the clip has not arrived yet");
            } else {
                self.play_when_ready = false;
                self.note_autoplay("autoplay skipped: the shot has no clip for this angle");
            }
            return;
        }
        if !self.clip_a.as_ref().is_none_or(ClipFrames::is_probed) {
            self.note_autoplay("autoplay waits: the clip is not probed yet");
            return;
        }
        self.play_when_ready = false;
        self.autoplay_note = None;
        crate::crash::log_info(&format!(
            "Shot replay: autoplay started ({})",
            self.angle.label()
        ));
        self.restart_from_zero(shot, shots_dir);
    }

    /// One INFO line per change of the reason `play_if_ready` is not playing.
    fn note_autoplay(&mut self, reason: &'static str) {
        if self.autoplay_note != Some(reason) {
            self.autoplay_note = Some(reason);
            crate::crash::log_info(&format!("Shot replay: {reason}"));
        }
    }

    /// Everything about a shot: its numbers, the angles, the video and its
    /// controls. All replay windows show this. `stats` is the shared stats
    /// band setting of both replay windows.
    #[cfg(test)]
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
        id_prefix: &str,
        stats: &crate::settings::ReplayStatsSettings,
    ) {
        self.show_with(ui, shot, shots_dir, id_prefix, stats, None);
    }

    /// [`Self::show`] with a host control (the Compare button) drawn at the
    /// right end of the angle row.
    pub(crate) fn show_with(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
        id_prefix: &str,
        stats: &crate::settings::ReplayStatsSettings,
        angle_row_extra: Option<&mut dyn FnMut(&mut egui::Ui)>,
    ) {
        let badge = self
            .overlays_on
            .badge
            .then(|| quality_badge::lines(&shot.shot, self.overlay_a.as_deref()));
        if self.ffmpeg_missing() {
            // Clips opened now would stay unreadable after FFmpeg is installed.
            let play = self.play_when_ready || self.playing;
            self.close();
            self.play_when_ready = play;
            crate::ui::replay_stats::render_band_with_badge(ui, shot, stats, badge.as_deref());
            ui.separator();
            ffmpeg_notice::show(ui);
            return;
        }
        self.show_new_clips(shot, shots_dir);
        // The angle stays what the user or the record picked; the pumps
        // themselves only ever open clips whose files are really there
        // (open_clips), so a lost file shows as a missing picture, not as a
        // silently switched mode.
        self.tick(ui.ctx(), shot, shots_dir);
        // The compare band shows both shots' values and their difference;
        // the single band the one shot's (plus the quality badge when on).
        if let Some(c) = self.compare.as_ref() {
            crate::ui::replay_stats::render_compare_band(ui, shot, &c.shot, stats);
        } else {
            crate::ui::replay_stats::render_band_with_badge(ui, shot, stats, badge.as_deref());
        }
        ui.add_space(6.0);
        self.render_angle_bar(ui, shot, shots_dir, id_prefix, angle_row_extra);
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
        for slot in (0..2).filter(|&i| clips[i] && !before[i]) {
            crate::crash::log_info(&format!(
                "Shot replay: clip attached (slot {}, {})",
                slot + 1,
                if self
                    .clip_for_slot(slot as u8 + 1)
                    .is_some_and(ClipFrames::is_probed)
                {
                    "probed"
                } else {
                    "not probed yet"
                }
            ));
        }
        if self.compare.is_some() {
            // Comparing: a clip that arrives or goes is picked up by the
            // open clips' key at the next open, and nothing switches the
            // angle — Both stays off while comparing. A clip that arrives
            // while paused is shown at once at the current position.
            if !self.playing {
                self.still_wanted = true;
            }
            return;
        }
        // A single video choice is that video, whatever else arrives: the
        // other clip does not switch the view, and a missing pick stays the
        // no-video state until its own clip is there. Both videos stay laid
        // out while the record can still deliver the missing clip — a clip
        // that arrives late joins its own pane instead of moving the layout
        // — and only fall back to what is there once nothing more is coming.
        let angle =
            if self.preferred == ReplayAngle::SideBySide && shot.video != VideoFlag::Expected {
                self.preferred.or_available(shot, Some(shots_dir))
            } else {
                self.preferred
            };
        if self.angle != angle {
            self.angle = angle;
            if !self.playing {
                self.tile_a.clear_texture();
                self.tile_b.clear_texture();
                self.pump_a.stop();
                self.pump_b.stop();
                self.still_wanted = true;
                self.play_when_ready |= self.autoplay && self.reached_eof;
                return;
            }
            // Playing: the picture goes on and the panes re-pack around it;
            // nothing is cleared and the running pump is not restarted.
        }
        if !self.playing {
            // A clip that arrives after the end replays the shot from the
            // start, as a new shot's autoplay does.
            self.play_when_ready |= self.autoplay && self.reached_eof;
            return;
        }
        // Playing with no decoder running for the shown angle (the player
        // was told to play before this clip existed): the arriving clip is
        // the one to play, from the start.
        if self.angle != ReplayAngle::SideBySide && !self.pump_a.is_running() {
            let shown = self.slots_for_angle()[0];
            if shown
                .is_some_and(|slot| clips[usize::from(slot) - 1] && !before[usize::from(slot) - 1])
            {
                crate::crash::log_info(
                    "Shot replay: the shown clip arrived while playing without a decoder; starting it",
                );
                self.restart_from_zero(shot, shots_dir);
                return;
            }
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

    /// The opened clip of `slot` (1 or 2) while it is open for the angle shown.
    fn clip_for_slot(&self, slot: u8) -> Option<&ClipFrames> {
        let [a, b] = self.slots_for_angle();
        if a == Some(slot) {
            self.clip_a.as_ref()
        } else if b == Some(slot) {
            self.clip_b.as_ref()
        } else {
            None
        }
    }

    /// Re-initialize timeline and angle for a newly selected shot while
    /// preserving the user's chosen playback speed. Comparing keeps its
    /// second shot: a new shot A lines the alignment up anew for it.
    pub(crate) fn configure_for_shot(&mut self, shot: &StoredShot) {
        self.stop();
        self.tile_a.clear_texture();
        self.tile_b.clear_texture();
        // The new shot's own extras load with its clips in `open_clips`;
        // until then it carries none, never the previous shot's.
        self.overlay_a = None;
        self.overlay_b = None;
        let speed = self.timeline.speed;
        self.timeline = ReplayTimeline::new(NOMINAL_CLIP_SECS, shot.clip_fps.max(1) as f64);
        self.timeline.set_speed(speed);
        self.angle = self.single_view_angle(self.opening_angle(self.preferred, shot));
        if self.compare.is_some() {
            if let Some(c) = &mut self.compare {
                c.nudge_frames = 0;
            }
            self.compare_start_pending = true;
        }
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
        self.pending_join = None;
        self.pending_join_since = None;
        self.stall_restarts = [0, 0];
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

    /// The clip slot each pump shows for the current angle.
    fn slots_for_angle(&self) -> [Option<u8>; 2] {
        match self.angle {
            ReplayAngle::Angle1 => [Some(1), None],
            ReplayAngle::Angle2 => [Some(2), None],
            ReplayAngle::SideBySide => [Some(1), Some(2)],
        }
    }

    /// Whether every clip the current angle shows has ended: a pump that
    /// finished (or can no longer produce frames) with nothing buffered, or a
    /// slot whose clip file is not there. Side by side — and comparing — ends
    /// with the longer clip; the one that finished first holds its last frame
    /// until then.
    fn all_pumps_done(&self, shot: &StoredShot, shots_dir: &Path) -> bool {
        let pumps = [&self.pump_a, &self.pump_b];
        self.clip_targets(shot, shots_dir)
            .into_iter()
            .zip(pumps)
            .all(|((_slot, path), pump)| {
                let present = path.is_some();
                !present
                    || (matches!(
                        pump.status(),
                        PumpStatus::Finished | PumpStatus::Failed(_) | PumpStatus::FfmpegMissing
                    ) && pump.buffered().0 == 0)
            })
    }

    /// Whether every clip the current angle shows ended by finishing: a pump
    /// that can no longer produce frames — failed, ffmpeg missing, file gone —
    /// ends the playback like a finished one, but only `Finished` clips may
    /// loop: looping over a failure respawns it for as long as the window is
    /// open.
    fn all_pumps_finished(&self, shot: &StoredShot, shots_dir: &Path) -> bool {
        let pumps = [&self.pump_a, &self.pump_b];
        self.clip_targets(shot, shots_dir)
            .into_iter()
            .zip(pumps)
            .all(|((_slot, path), pump)| {
                !path.is_some()
                    || (matches!(pump.status(), PumpStatus::Finished) && pump.buffered().0 == 0)
            })
    }

    /// Open the clips the current angle shows, unless they are. The preload
    /// mode and the lossless choice are part of what they are opened for:
    /// changing either reloads the open clips' stores at once, the old
    /// reading ending with the last handle that held it. Comparing opens the
    /// same slot of both shots with the one choice, so both shots are held
    /// the same way.
    fn open_clips(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: Option<&egui::Context>) {
        // The shot's announced swing impact frame and the unit's own impact
        // frame on the burst, for the compare alignment (shot B's ride in
        // its own record). Set before the early return: they are the current
        // shot's, whether or not anything below changes.
        self.impact_frame_a = shot.swing_impact_frame;
        self.gs_impact_frame_a = shot
            .details
            .as_ref()
            .and_then(|d| d.timing.as_ref())
            .and_then(|t| t.gs_impact_frame);
        let targets = self.clip_targets(shot, shots_dir);
        // A slot counts only while its file is really there, as before: a
        // lost file shows as a missing picture, not as an open clip.
        let slots: [Option<u8>; 2] =
            std::array::from_fn(|i| targets[i].0.filter(|_| targets[i].1.is_some()));
        let compare_id = self.compare.as_ref().map(|c| c.shot.id.clone());
        let wanted = (
            shot.id.clone(),
            compare_id,
            slots,
            self.preload,
            self.lossless,
        );
        if self.clips_of.as_ref() == Some(&wanted) {
            return;
        }
        // The drop-down or the check box changed the choice under an open
        // clip: the stores reload, and the log says what they were and what
        // they become.
        if let Some((_, _, _, old_mode, old_lossless)) = self.clips_of.as_ref() {
            if old_mode != &self.preload || old_lossless != &self.lossless {
                crate::video::memtrace::log_store(
                    "choice changed",
                    0,
                    &format!(
                        "{}: {} preload lossless {} → {} preload lossless {}",
                        shot.id,
                        old_mode.label(),
                        if *old_lossless { "on" } else { "off" },
                        self.preload.label(),
                        if self.lossless { "on" } else { "off" }
                    ),
                );
            }
        }
        // While comparing, a side whose clip is not there reads "No video".
        self.tile_empty = if self.compare.is_some() {
            std::array::from_fn(|i| targets[i].0.is_some() && targets[i].1.is_none())
        } else {
            [false, false]
        };
        let mode = self.preload;
        let lossless = self.lossless;
        let open = |path: Option<PathBuf>| {
            let path = path?;
            let ctx = ctx.cloned();
            Some(ClipFrames::open(&path, mode, lossless, move || {
                if let Some(ctx) = &ctx {
                    ctx.request_repaint();
                }
            }))
        };
        let [(_, path_a), (_, path_b)] = targets;
        (self.clip_a, self.clip_b) = (open(path_a), open(path_b));
        self.clips_of = Some(wanted);
        // The shots' Impact extras, loaded once per open shot pair: the
        // quality badge's warning flags come from here (the tracers will).
        // Tile B belongs to the compared shot while comparing, and to this
        // shot otherwise; a shot without a side car carries `None`, and
        // shows nothing extra.
        self.overlay_a = crate::impact_overlay::load(shots_dir, shot);
        self.overlay_b = match &self.compare {
            Some(c) => crate::impact_overlay::load(shots_dir, &c.shot),
            None => self.overlay_a.clone(),
        };
        // A clip opened while the shot plays is held from its first frame:
        // the pump shows it, and the cache must not decode the same file a
        // second time at once.
        let decoding = !self.playing && !self.play_when_ready;
        for clip in [&self.clip_a, &self.clip_b].into_iter().flatten() {
            clip.set_decoding(decoding);
        }
    }

    /// Give the timeline the clips' real length and frame rate. Side by side
    /// plays both clips to the end, so the timeline runs to the longer clip;
    /// the one that finished first holds its last frame until then.
    fn sync_timeline(&mut self) {
        if self.compare.is_some() {
            self.sync_timeline_compare();
            return;
        }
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

    /// The compare timeline: its zero is the position from where both clips
    /// have content ([`Self::compare_zero`]) and its length runs to the
    /// longer side's end in shot A's time, so a side that finishes first
    /// holds its last frame until then. The aligned start — both shots at
    /// their impact — is sought as soon as the clips are measured.
    fn sync_timeline_compare(&mut self) {
        let duration = |clip: &Option<ClipFrames>| clip.as_ref().and_then(ClipFrames::duration);
        let (dur_a, dur_b) = (duration(&self.clip_a), duration(&self.clip_b));
        let (Some(dur_a), Some(dur_b)) = (dur_a, dur_b) else {
            if let Some(dur) = dur_a.or(dur_b) {
                if self.timeline.duration != dur {
                    self.timeline.duration = dur;
                    self.timeline.seek(self.timeline.position);
                }
            }
            if let Some(info) = self
                .clip_a
                .as_ref()
                .or(self.clip_b.as_ref())
                .and_then(ClipFrames::info)
            {
                self.timeline.fps = info.fps as f64;
            }
            return;
        };
        if let Some(info) = self.clip_a.as_ref().and_then(ClipFrames::info) {
            self.timeline.fps = info.fps as f64;
        }
        let zero = self.compare_zero();
        let (impact_a, impact_b) = self.compare_impacts(self.compare_slot());
        // The nudge stays inside shot B's clip: its impact never leaves it,
        // whatever the clips measured since the last nudge press.
        let fps_b = self
            .clip_b
            .as_ref()
            .and_then(ClipFrames::info)
            .map_or(self.timeline.fps, |i| i.fps as f64)
            .max(1.0);
        let impact_b = impact_b.unwrap_or(0.0);
        let min_frames = -(impact_b * fps_b) as i64;
        let max_frames = ((dur_b - impact_b) * fps_b) as i64;
        if let Some(c) = self.compare.as_mut() {
            c.nudge_frames = c.nudge_frames.clamp(min_frames, max_frames);
        }
        let shift = impact_a.unwrap_or(0.0) - impact_b;
        let end = dur_a.max(dur_b + shift - self.compare_nudge_secs());
        let duration = (end - zero).max(0.0);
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
        if self.compare.is_some() {
            self.show_still_compare(ctx);
            return;
        }
        let index = self.frame_index();
        let seconds = index as f64 / self.timeline.fps;
        let mut missing = false;
        for (clip, tile, id) in [
            (&self.clip_a, &mut self.tile_a, "replay_still_a"),
            (&self.clip_b, &mut self.tile_b, "replay_still_b"),
        ] {
            let Some(clip) = clip else { continue };
            // The two clips have different frame rates: 40 and 3 fps.
            let fps = clip
                .info()
                .map_or(self.timeline.fps, |info| info.fps as f64);
            match clip.frame(frame_at(seconds, fps)) {
                Some(frame) => {
                    upload_texture(ctx, id, &mut tile.tex, &mut tile.size, &frame);
                }
                // A reading that holds nothing (the no-preload mode) never
                // delivers a frame: the last picture stays and the decoder
                // shows the wanted one, instead of waiting for a cache that
                // would never fill.
                None => missing |= clip.has_store(),
            }
        }
        self.still_wanted = missing;
    }

    /// The compare stills: shot A at the timeline position, shot B at its own
    /// time — the two lined up at their impacts, plus the nudge. A side
    /// outside its clip holds its first or last frame, as
    /// [`ClipFrames::frame`] and [`frame_at`] give it.
    fn show_still_compare(&mut self, ctx: &egui::Context) {
        let zero = self.compare_zero();
        let t_a = self.timeline.position + zero;
        let t_b = self.compare_b_time(t_a);
        let mut missing = false;
        for (clip, tile, id, secs) in [
            (&self.clip_a, &mut self.tile_a, "replay_still_a", t_a),
            (&self.clip_b, &mut self.tile_b, "replay_still_b", t_b),
        ] {
            let Some(clip) = clip else { continue };
            // The two clips have their own frame rates, as in the single view.
            let fps = clip
                .info()
                .map_or(self.timeline.fps, |info| info.fps as f64);
            match clip.frame(frame_at(secs, fps)) {
                Some(frame) => {
                    upload_texture(ctx, id, &mut tile.tex, &mut tile.size, &frame);
                }
                None => missing |= clip.has_store(),
            }
        }
        self.still_wanted = missing;
    }

    /// The position was changed by the user and stays there for now. `job`
    /// names the decode the rest of the position asks for: a step's one-shot
    /// frame, or the sharp frame a scrub's rest shows.
    fn settle(&mut self, shot: &StoredShot, shots_dir: &Path, ctx: &egui::Context, job: Job) {
        self.reached_eof = false;
        if self.playing {
            self.start_pumps(shot, shots_dir, Job::Playback);
            return;
        }
        self.open_clips(shot, shots_dir, Some(ctx));
        self.pump_a.stop();
        self.pump_b.stop();
        self.show_still(ctx);
        self.sharpen(shot, shots_dir, job);
    }

    /// Let a decoder show the current frame if the one in memory is too small.
    fn sharpen(&mut self, shot: &StoredShot, shots_dir: &Path, job: Job) {
        self.sharpen_since = None;
        let width = self.shown_width();
        let clips = [&self.clip_a, &self.clip_b];
        if !clips.into_iter().flatten().all(|c| c.is_sharp(width)) {
            self.start_pumps(shot, shots_dir, job);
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
        let dual = self.angle == ReplayAngle::SideBySide || self.compare.is_some();
        let pumps_done = pumps_done(dual, &self.pump_a.status(), &self.pump_b.status());
        self.reached_eof || self.timeline.position >= self.timeline.duration || pumps_done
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

    /// How long to wait before the next repaint while [`Self::needs_repaint`]:
    /// the clip's own frame interval while it plays or waits for a picture,
    /// and the fast minimum while a frame is still missing, a preview is
    /// pending or a sharpen is due — those appear the moment the decoder
    /// delivers them, not one frame later.
    fn repaint_after(&self) -> Duration {
        if self.still_wanted
            || self.sharpen_since.is_some()
            || self.tile_a.preview_pending
            || self.tile_b.preview_pending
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
        self.tile_a.preview_pending = false;
        self.tile_b.preview_pending = false;
        self.pump_a.set_paused(true);
        self.pump_b.set_paused(true);
        self.last_tick = None;
    }

    /// Pure timeline advancement helper: advances only when playing AND a
    /// pump of the angle has delivered at least one frame (`PumpStatus::Running`).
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
    /// Comparing starts the two shots' pumps at their own times there — the
    /// two lined up at their impacts, plus the nudge — so both run in step
    /// from the first frame.
    pub(crate) fn start_pumps(&mut self, shot: &StoredShot, shots_dir: &Path, job: Job) {
        self.open_clips(shot, shots_dir, None);
        let infos =
            [&self.clip_a, &self.clip_b].map(|c| c.as_ref().and_then(ClipFrames::wait_info));
        let sizes = infos.map(|info| info.map(|info| self.decode_size(info)));
        self.sync_timeline();
        self.still_wanted = false;
        // A little early, so that rounding cannot skip the frame.
        let start = ((self.frame_index() as f64 - 0.25) / self.timeline.fps).max(0.0);
        // The timeline's position is shot A's time from the compare zero;
        // each pump starts at its clip's own time there.
        let comparing = self.compare.is_some();
        let start_a = if comparing {
            start + self.compare_zero()
        } else {
            start
        };
        let starts = [
            start_a,
            if comparing {
                self.compare_b_time(start_a)
            } else {
                start
            },
        ];

        let targets = self.clip_targets(shot, shots_dir);
        let pumps = [&mut self.pump_a, &mut self.pump_b];
        let mut started = [false; 2];
        for (i, pump) in pumps.into_iter().enumerate() {
            let path = targets[i].1.as_ref();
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
                .start_file(
                    &path.to_string_lossy(),
                    starts[i].max(0.0),
                    width,
                    height,
                    fps,
                    job,
                )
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

        // A full restart covers any clip that was waiting to join, and the
        // stall restarts start over with the new run.
        self.pending_join = None;
        self.pending_join_since = None;
        self.stall_restarts = [0, 0];
        self.reached_eof = false;
        self.last_tick = None;
    }

    /// Start the pump of a clip that arrived while the shot was playing, in
    /// the pane the side-by-side layout gives its slot, from its own start:
    /// the pump that is running is not touched, so the picture goes on. A
    /// clip that cannot be read fails into the ended set, and the playback
    /// ends with the clip that can.
    /// The geometry the pump `index` (0 = `clip_a`, 1 = `clip_b`) starts
    /// with: what the clip measured, else this run's defaults and the shot's
    /// rate. Comparing puts shot A's clip in `clip_a` and shot B's in
    /// `clip_b`, whichever slot both show.
    fn pump_geometry(&self, shot: &StoredShot, index: usize) -> (u32, u32, u32) {
        (if index == 0 {
            &self.clip_a
        } else {
            &self.clip_b
        })
        .as_ref()
        .and_then(ClipFrames::info)
        .map_or(
            (DEFAULT_WIDTH, DEFAULT_HEIGHT, shot.clip_fps.max(1)),
            |info| {
                let (width, height) = self.decode_size(info);
                (width, height, info.fps)
            },
        )
    }

    fn start_join_pump(&mut self, shot: &StoredShot, shots_dir: &Path, slot: u8) {
        let Some(path) = shot_store::shot_video_path(shots_dir, shot, slot) else {
            return;
        };
        let running = if slot == 1 {
            self.pump_a.is_running()
        } else {
            self.pump_b.is_running()
        };
        if running {
            // Its pane is already showing a clip: the running picture is
            // never blanked for a late one.
            return;
        }
        let (width, height, fps) = self.pump_geometry(shot, (slot - 1) as usize);
        let pump = if slot == 1 {
            &mut self.pump_a
        } else {
            &mut self.pump_b
        };
        if pump
            .start_file(
                &path.to_string_lossy(),
                0.0,
                width,
                height,
                fps,
                Job::Playback,
            )
            .is_err()
        {
            return;
        }
        pump.set_speed(self.timeline.speed);
        if self.playing {
            pump.set_paused(false);
        }
        self.stall_restarts[(slot - 1) as usize] = 0;
        self.reached_eof = false;
        self.last_tick = None;
    }

    /// Where Play, the loop and the restart begin: the top of the clip, or —
    /// comparing — the position that puts both shots at their impact.
    fn playback_start(&self) -> f64 {
        if self.compare.is_some() {
            self.compare_playback_start()
        } else {
            0.0
        }
    }

    /// The loop toggle sent the clip to its end: start it over and go on.
    fn loop_from_start(&mut self, shot: &StoredShot, shots_dir: &Path) {
        let start = self.playback_start();
        self.timeline.seek(start);
        self.reached_eof = false;
        self.last_tick = None;
        self.start_pumps(shot, shots_dir, Job::Playback);
    }

    /// Jump to the start — the top of the clip, or the impact-aligned start
    /// while comparing — and play immediately.
    pub(crate) fn restart_from_zero(&mut self, shot: &StoredShot, shots_dir: &Path) {
        let start = self.playback_start();
        self.timeline.seek(start);
        self.playing = true;
        self.timeline.playing = true;
        self.reached_eof = false;
        self.last_tick = None;
        self.start_pumps(shot, shots_dir, Job::Playback);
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
            let start = self.playback_start();
            self.timeline.seek(start);
            self.reached_eof = false;
            self.start_pumps(shot, shots_dir, Job::Playback);
            return;
        }

        // A clip waiting to join starts in its own pane from the tick; it
        // must not trigger a full restart of the picture that is playing.
        // What each pump must show is what its pane wants: the compare puts
        // the same slot of both shots side by side, so pane B is needed for
        // it as well as for Side by side — gating pane B on the angle left
        // it frozen on the one shot's picture while comparing.
        let targets = self.clip_targets(shot, shots_dir);
        let need_a = targets[0].1.is_some();
        let need_b = targets[1].1.is_some() && self.pending_join.is_none();
        if (need_a && !self.pump_a.is_running()) || (need_b && !self.pump_b.is_running()) {
            self.start_pumps(shot, shots_dir, Job::Playback);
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
        self.remember_clip_dims();
        // The aligned start of a comparing — both shots at their impact — is
        // sought as soon as the clips are measured: the pumps start there,
        // or the stills show it. A re-seek while playing restarts the pumps
        // at the new position, so the picture never runs ahead of the bar.
        if self.compare.is_some() && self.compare_start_pending {
            let a_measured = self.clip_a.as_ref().is_some_and(ClipFrames::is_probed);
            let b_resolved =
                self.clip_b.is_none() || self.clip_b.as_ref().is_some_and(ClipFrames::is_probed);
            if a_measured && b_resolved {
                self.compare_start_pending = false;
                let start = self.compare_playback_start();
                self.timeline.seek(start);
                if self.playing {
                    self.start_pumps(shot, shots_dir, Job::Playback);
                } else {
                    self.still_wanted = true;
                }
            }
        }
        // The cache reads only while no pump shows the clip: the same file
        // is not decoded twice at once. The first play starts with the pump;
        // the cache catches up when playback is paused or done.
        let decoding = !self.playing && !self.play_when_ready;
        for clip in [&self.clip_a, &self.clip_b].into_iter().flatten() {
            clip.set_decoding(decoding);
        }
        // A clip that arrived while the shot plays starts in its own pane as
        // soon as its properties are read; until then the running clip goes
        // on, and the probe is a short `ffmpeg -i`, not a decode. A probe that
        // hangs does not hold the join: the pane stays empty.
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
            let clip = if slot == 1 {
                &self.clip_a
            } else {
                &self.clip_b
            };
            if clip.as_ref().is_some_and(ClipFrames::is_probed) {
                self.pending_join = None;
                self.pending_join_since = None;
                self.start_join_pump(shot, shots_dir, slot);
            }
        }
        // Silent starts and stalls: a decoder that starts silent fails, and a
        // decoder that goes quiet mid-play is restarted from its position
        // twice before it fails — the playback then ends with what played
        // instead of freezing on a picture that is not coming.
        if self.playing {
            let now = Instant::now();
            let targets = self.clip_targets(shot, shots_dir);
            let comparing = self.compare.is_some();
            for i in 0..2 {
                let paused = if i == 0 {
                    self.pump_a.is_paused()
                } else {
                    self.pump_b.is_paused()
                };
                if !paused {
                    if i == 0 {
                        self.pump_a.fail_if_silent_start(now);
                    } else {
                        self.pump_b.fail_if_silent_start(now);
                    }
                }
                let stalled = if i == 0 {
                    matches!(self.pump_a.status(), PumpStatus::Stalled)
                } else {
                    matches!(self.pump_b.status(), PumpStatus::Stalled)
                };
                // A pump whose clip file is gone is not restarted: it ends
                // with the clip that can, as before.
                let Some(path) = targets[i].1.clone() else {
                    continue;
                };
                if !stalled {
                    continue;
                }
                if self.stall_restarts[i] < 2 {
                    self.stall_restarts[i] += 1;
                    let (width, height, fps) = self.pump_geometry(shot, i);
                    let speed = self.timeline.speed;
                    // The pump restarts at its clip's own time at the
                    // position: comparing lines the two shots up at their
                    // impacts, so each starts where its alignment puts it.
                    let position = {
                        let t = self.timeline.position;
                        if comparing {
                            let t = t + self.compare_zero();
                            if i == 0 {
                                t
                            } else {
                                self.compare_b_time(t)
                            }
                        } else {
                            t
                        }
                    };
                    let pump = if i == 0 {
                        &mut self.pump_a
                    } else {
                        &mut self.pump_b
                    };
                    let _ = pump.start_file(
                        &path.to_string_lossy(),
                        position.max(0.0),
                        width,
                        height,
                        fps,
                        Job::Playback,
                    );
                    pump.set_speed(speed);
                    pump.set_paused(false);
                    crate::crash::log_info(&format!(
                        "Shot replay: the picture went silent; restarted from {}s (attempt {} of 2)",
                        position, self.stall_restarts[i]
                    ));
                } else {
                    let pump = if i == 0 {
                        &mut self.pump_a
                    } else {
                        &mut self.pump_b
                    };
                    pump.fail_now("the picture went silent and stayed silent");
                }
            }
        }
        if self.still_wanted {
            self.show_still(ctx);
        }
        let now = Instant::now();
        // The clock runs while any clip of the angle is producing frames:
        // side by side keeps going after the shorter one has ended.
        let any_running = matches!(self.pump_a.status(), PumpStatus::Running)
            || ((self.angle == ReplayAngle::SideBySide || self.compare.is_some())
                && matches!(self.pump_b.status(), PumpStatus::Running));
        if self.playing && any_running {
            let dt = self
                .last_tick
                .map(|t| now.saturating_duration_since(t).as_secs_f64())
                .unwrap_or(0.0);
            self.last_tick = Some(now);
            self.advance_timeline_if_running(dt, true);
        } else {
            // Do not advance while paused or while ffmpeg is still Starting.
            self.last_tick = None;
        }
        // Playback ends when every clip of the angle has ended, not when the
        // first one does; the finished one holds its last frame until then.
        // Looping restarts only a playback that genuinely finished: a pump
        // that failed, has no ffmpeg or whose file is gone also counts as
        // done, and looping over those respawned them for as long as the
        // window was open — an endless fail/restart cycle on a corrupt clip.
        if self.playing && self.all_pumps_done(shot, shots_dir) {
            if self.looping && self.all_pumps_finished(shot, shots_dir) {
                self.loop_from_start(shot, shots_dir);
            } else {
                self.mark_eof();
            }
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

    /// Angle switch: the phone player's full-rounded segment, `Shot Vision` /
    /// `Impact Vision` / `Both`.
    pub(crate) fn render_angle_bar(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
        id_prefix: &str,
        extra: Option<&mut dyn FnMut(&mut egui::Ui)>,
    ) {
        let _ = id_prefix;
        let palette = theme::Palette::of(ui.ctx());
        let comparing = self.compare.is_some();
        ui.horizontal(|ui| {
            ui.horizontal_wrapped(|ui| {
                let mut picked = None;
                segmented_pill(ui, &palette, |ui| {
                    for angle in [
                        ReplayAngle::Angle1,
                        ReplayAngle::Angle2,
                        ReplayAngle::SideBySide,
                    ] {
                        // Both is off while comparing: the two shots show one
                        // angle side by side, not one shot's two angles.
                        let available = angle.available(shot, Some(shots_dir))
                            && !(comparing && angle == ReplayAngle::SideBySide);
                        let selected = self.angle == angle;
                        let resp = ui
                            .add_enabled_ui(available, |ui| {
                                segment_button(ui, &palette, angle.label(), selected, 28.0)
                            })
                            .inner;
                        let clicked = resp.clicked();
                        if !available {
                            resp.on_disabled_hover_text(
                                if comparing && angle == ReplayAngle::SideBySide {
                                    "Both is off while comparing".to_string()
                                } else {
                                    format!("This shot has no clip for {}", angle.label())
                                },
                            );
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
                    if self.compare.is_some() {
                        // The user's own angle choice while comparing: it is
                        // kept when the comparing ends.
                        if let Some(c) = &mut self.compare {
                            c.angle_changed = true;
                        }
                    }
                    self.tile_a.clear_texture();
                    self.tile_b.clear_texture();
                    self.start_pumps(shot, shots_dir, Job::Playback);
                }
                // Which side is which shot, beside the controls and never above
                // the pictures: the compare band's cards mark their values A and
                // B in the same order, and the nudge buttons name B.
                if let Some(c) = self.compare.as_ref() {
                    ui.label(
                        egui::RichText::new(format!(
                            "A {} · B {}",
                            shot_short(shot),
                            shot_short(&c.shot)
                        ))
                        .weak(),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} clip(s) stored · {} fps",
                            shot.video_count(),
                            self.timeline.fps
                        ))
                        .weak(),
                    );
                }
                // The alignment nudges: shot B's video a frame of its clip at a
                // time against shot A, the two lined up at their impacts.
                if self.compare.is_some() {
                    ui.add_space(6.0);
                    let b_name = self
                        .compare
                        .as_ref()
                        .map(|c| shot_short(&c.shot))
                        .unwrap_or_default();
                    if ui
                        .small_button("B −1f")
                        .on_hover_text(format!(
                            "Shot B ({b_name}) one frame of its clip behind shot A"
                        ))
                        .clicked()
                    {
                        self.nudge_compare(shot, shots_dir, ui.ctx(), -1);
                    }
                    if ui
                        .small_button("B +1f")
                        .on_hover_text(format!(
                            "Shot B ({b_name}) one frame of its clip ahead of shot A"
                        ))
                        .clicked()
                    {
                        self.nudge_compare(shot, shots_dir, ui.ctx(), 1);
                    }
                }
            });
            // The host's own control (the Compare button) sits at the row's
            // far right: the angle buttons and the clip info stay on the
            // left, the scrub bar and the transport keep their whole space.
            if let Some(extra) = extra {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    extra(ui);
                });
            }
        });
    }

    /// The playback hamburger menu of the replay top bars: the hamburger
    /// button and, under it, the video RAM / scrub preload choice and the
    /// **Lossless** switch — the two controls that used to sit on the angle
    /// row. The picks reach the window through [`Self::take_picked_preload`]
    /// and [`Self::take_picked_lossless`]. The menu floats in an Area (the
    /// Compare list's own pattern): Escape or a press that completes outside
    /// it closes it.
    pub(crate) fn render_playback_menu(&mut self, ui: &mut egui::Ui, menu_id: &str) {
        let resp = ui.add(egui::Button::new("").min_size(egui::vec2(PLAYBACK_MENU_BUTTON_W, 0.0)));
        theme::draw_menu_icon(
            ui.painter(),
            resp.rect,
            ui.ctx().style().visuals.strong_text_color(),
        );
        let resp = resp.on_hover_text("Video memory (scrub preload) and Lossless compression");
        let key = egui::Id::new(menu_id);
        if resp.clicked() {
            ui.ctx().data_mut(|d| {
                if d.get_temp::<egui::Rect>(key).is_some() {
                    d.remove::<egui::Rect>(key);
                } else {
                    d.insert_temp(key, resp.rect);
                }
            });
        }
        let Some(anchor) = ui.ctx().data(|d| d.get_temp::<egui::Rect>(key)) else {
            return;
        };
        let screen = ui.ctx().screen_rect();
        let pos = egui::pos2(
            anchor
                .min
                .x
                .min(screen.max.x - PLAYBACK_MENU_W - 8.0)
                .max(screen.min.x + 8.0),
            anchor.max.y + 4.0,
        );
        let mut menu_rect = egui::Rect::NOTHING;
        egui::Area::new(key.with("area"))
            .fixed_pos(pos)
            .order(egui::Order::Tooltip)
            .show(ui.ctx(), |ui| {
                menu_rect = egui::Frame::popup(&ui.ctx().style())
                    .show(ui, |ui| {
                        ui.set_width(PLAYBACK_MENU_W);
                        ui.weak("Video memory (scrub preload)")
                            .on_hover_text("How scrubbing preloads frames. Playback always streams the file at full quality.");
                        for mode in PreloadMode::ALL {
                            if ui
                                .selectable_label(mode == self.preload, mode.label())
                                .on_hover_text(mode.hint())
                                .clicked()
                            {
                                self.picked_preload = Some(mode);
                            }
                        }
                        ui.separator();
                        // Nothing to compress with no preload: the switch
                        // stands still.
                        let mut lossless_on = self.lossless;
                        let check = ui
                            .add_enabled(
                                self.preload != PreloadMode::NoPreload,
                                egui::Checkbox::new(&mut lossless_on, "Lossless"),
                            )
                            .on_hover_text(
                                "Lossless compression: the held frames are stored compressed — the same pictures in less memory, decompressed for the frame shown.",
                            );
                        if check.clicked() && lossless_on != self.lossless {
                            self.picked_lossless = Some(lossless_on);
                        }
                    })
                    .response
                    .rect;
            });
        // Close only when the click completes outside, never on the press.
        let outside = ui.ctx().input(|i| {
            let at = i.pointer.interact_pos().unwrap_or(egui::pos2(-99.0, -99.0));
            i.key_pressed(egui::Key::Escape)
                || (i.pointer.any_released() && !anchor.contains(at) && !menu_rect.contains(at))
        });
        if outside {
            ui.ctx().data_mut(|d| d.remove::<egui::Rect>(key));
        }
    }

    /// The shape (width / height) each pane is laid out with: the slot's
    /// preset size — what the slot's earlier clips measured, else the built-in
    /// default ([`crate::video::preset_dims`]) — never a clip that is still on
    /// its way. The layout is therefore final from the first frame the window
    /// is drawn, and a clip that arrives later lands in the space already
    /// reserved for it instead of moving it.
    pub(crate) fn dual_aspects(&self) -> [f32; 2] {
        // Comparing shows the same slot of both shots: the two panes take
        // the slot's shape, side by side.
        let slots = if self.compare.is_some() {
            let slot = self.compare_slot();
            [Some(slot), Some(slot)]
        } else {
            self.slots_for_angle()
        };
        let aspect = |slot: Option<u8>| match slot {
            Some(slot) => {
                let (w, h) = crate::video::preset_dims(slot);
                w as f32 / h as f32
            }
            // The unused pane of a single view: no shape of its own.
            None => f32::NAN,
        };
        [aspect(slots[0]), aspect(slots[1])]
    }

    /// Remember what the clips measured, so a window can size itself to them
    /// before their first frame is decoded.
    fn remember_clip_dims(&self) {
        #[cfg(test)]
        if crate::video::dims_recording_paused_for_tests() {
            return;
        }
        let Some((_, _, slots, _, _)) = self.clips_of.as_ref() else {
            return;
        };
        for (i, clip) in [&self.clip_a, &self.clip_b].into_iter().enumerate() {
            if let (Some(info), Some(slot)) = (clip.as_ref().and_then(ClipFrames::info), slots[i]) {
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

    /// The shape (width / height) everything [`Self::show_bare`] shows, from
    /// the slots' preset sizes — final from the first frame, so the popup
    /// window takes its shape once and keeps it. Automatic arranges two
    /// videos as they fit best into a window of size `base`.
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
    /// by the slots' preset aspects, leaving room below for
    /// [`Self::render_transport`]. Returns whether a video was clicked.
    pub(crate) fn render_tiles(&mut self, ui: &mut egui::Ui, id_prefix: &str) -> bool {
        let mut clicked = false;
        let frame = ui.available_size();
        // Both panes whenever the angle shows both or the two shots are
        // compared, even while a clip is still on its way: the layout is
        // laid out from the start.
        let two_up = self.angle == ReplayAngle::SideBySide || self.compare.is_some();
        // The Impact Vision overlays' data per tile, computed up front: the
        // tiles below borrow the player mutably while they draw.
        let impact = [self.tile_impact(0), self.tile_impact(1)];
        let toggles = self.overlays_on;
        // The video gives way to a fixed band for the controls below, so the
        // tiles' space is final from the first frame and the transport never
        // moves them (it is drawn within the same band).
        let spacing = ui.spacing().item_spacing.y;
        let avail_h = (frame.y - DEFAULT_TRANSPORT_H - spacing).max(DUAL_TILE_MIN_H);
        let tiles = if two_up { 2.0 } else { 1.0 };
        self.tile_px = egui::vec2(frame.x / tiles, avail_h) * ui.ctx().pixels_per_point();
        if two_up {
            let id_a = format!("{id_prefix}_angle1");
            let id_b = format!("{id_prefix}_angle2");
            // Pack the two clips by their slots' preset aspects: equal heights
            // and
            // proportional widths side by side, or equal widths and
            // proportional heights stacked, whichever fills the room better.
            let area =
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(frame.x, avail_h));
            let aspects = self.dual_aspects();
            let mode = pick_pack_mode(area, aspects[0], aspects[1]);
            let [ra, rb] = pack_two(area, aspects[0], aspects[1], DUAL_VIEW_GAP, mode);
            self.tile_px = ra.size() * ui.ctx().pixels_per_point();
            #[cfg(test)]
            {
                self.tile_rects_for_tests = vec![ra, rb];
            }
            if mode == PackMode::SideBySide {
                let gap = (rb.min.x - ra.max.x).max(0.0);
                ui.horizontal(|ui| {
                    // Only the explicit gap between the tiles.
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // The pack centres the pair; the layout must keep that
                    // centre instead of pinning the pair to the left edge.
                    ui.add_space(ra.min.x.max(0.0));
                    let (size_a, size_b) = (ra.size(), rb.size());
                    ui.allocate_ui_with_layout(
                        size_a,
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            clicked |= replay_tile_ui(
                                ui,
                                &id_a,
                                &mut self.tile_a,
                                &self.pump_a,
                                self.playing,
                                size_a,
                                TileExtras {
                                    missing: self.tile_empty[0],
                                    impact: impact[0].clone(),
                                    toggles,
                                },
                            );
                        },
                    );
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(
                        size_b,
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            clicked |= replay_tile_ui(
                                ui,
                                &id_b,
                                &mut self.tile_b,
                                &self.pump_b,
                                self.playing,
                                size_b,
                                TileExtras {
                                    missing: self.tile_empty[1],
                                    impact: impact[1].clone(),
                                    toggles,
                                },
                            );
                        },
                    );
                });
            } else {
                let gap = (rb.min.y - ra.max.y).max(0.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    // As above: the pack's centre, not the top edge.
                    ui.add_space(ra.min.y.max(0.0));
                    let (size_a, size_b) = (ra.size(), rb.size());
                    ui.allocate_ui_with_layout(
                        size_a,
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            clicked |= replay_tile_ui(
                                ui,
                                &id_a,
                                &mut self.tile_a,
                                &self.pump_a,
                                self.playing,
                                size_a,
                                TileExtras {
                                    missing: self.tile_empty[0],
                                    impact: impact[0].clone(),
                                    toggles,
                                },
                            );
                        },
                    );
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(
                        size_b,
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            clicked |= replay_tile_ui(
                                ui,
                                &id_b,
                                &mut self.tile_b,
                                &self.pump_b,
                                self.playing,
                                size_b,
                                TileExtras {
                                    missing: self.tile_empty[1],
                                    impact: impact[1].clone(),
                                    toggles,
                                },
                            );
                        },
                    );
                });
            }
        } else {
            let id_a = format!("{id_prefix}_angle1");
            #[cfg(test)]
            {
                self.tile_rects_for_tests = vec![egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(frame.x.max(200.0), avail_h),
                )];
            }
            clicked = replay_tile_ui(
                ui,
                &id_a,
                &mut self.tile_a,
                &self.pump_a,
                self.playing,
                egui::vec2(frame.x.max(200.0), avail_h),
                TileExtras {
                    missing: self.tile_empty[0],
                    impact: impact[0].clone(),
                    toggles,
                },
            );
        }
        clicked
    }

    /// The phone player's transport: the slim scrubber across the video's
    /// width, then the round Play / Pause, the frame steps, the speeds as one
    /// segmented pill, the round loop toggle and the readout — whose frame
    /// number is the only one on screen. It is drawn within the fixed band
    /// [`Self::render_tiles`] reserves ([`DEFAULT_TRANSPORT_H`]), so the
    /// controls never move the video's space.
    pub(crate) fn render_transport(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        shots_dir: &Path,
    ) {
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
                self.settle(shot, shots_dir, ui.ctx(), Job::OneShot);
            }

            if ui
                .button("+1f")
                .on_hover_text("Step one frame forward")
                .clicked()
            {
                self.timeline
                    .seek(self.frame_index() as f64 / self.timeline.fps);
                self.timeline.step_frames(1);
                self.settle(shot, shots_dir, ui.ctx(), Job::OneShot);
            }

            if ui.button("Stop").clicked() {
                self.stop();
            }

            ui.separator();

            // The speeds as one segmented pill.
            let mut picked = None;
            let current = self.timeline.speed;
            segmented_pill(ui, &palette, |ui| {
                for s in REPLAY_SPEEDS {
                    let resp = segment_button(
                        ui,
                        &palette,
                        &speed_label(s),
                        (s - current).abs() < 1e-9,
                        26.0,
                    );
                    if resp.clicked() {
                        picked = Some(s);
                    }
                }
            });
            if let Some(s) = picked {
                self.timeline.set_speed(s);
                self.pump_a.set_speed(s);
                self.pump_b.set_speed(s);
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
            // The readout gives way before the band does, and the choice is
            // made before anything is placed: a label that wraps hands the
            // next widget a full fresh line — a false "room" that would put
            // the frame counter back on the second line the band cuts off.
            // First to go is the frame counter, then the total; the current
            // time is the last thing standing, so the readout never wraps.
            let room = ui.available_rect_before_wrap().width();
            let spacing = ui.spacing().item_spacing.x;
            let time_text = self.timeline.label();
            let frame_text = self.timeline.frame_label();
            let compact_text = self.timeline.compact_label();
            let time_w = readout_width(ui, &time_text, true);
            let frame_w = readout_width(ui, &frame_text, false);
            let compact_w = readout_width(ui, &compact_text, true);
            match readout_choice(room, spacing, time_w, frame_w, compact_w) {
                Readout::Full => {
                    ui.label(egui::RichText::new(&time_text).monospace().strong());
                    ui.label(egui::RichText::new(&frame_text).weak());
                }
                Readout::TimeOnly => {
                    ui.label(egui::RichText::new(&time_text).monospace().strong());
                }
                Readout::Compact => {
                    ui.label(egui::RichText::new(&compact_text).monospace().strong());
                }
            }
        });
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
            ui.painter()
                .rect_filled(track, TRACK_H / 2.0, palette.stripe);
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
            ui.painter()
                .circle_filled(handle, HANDLE_R - 1.5, palette.accent);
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
        if self
            .sharpen_since
            .is_some_and(|t| t.elapsed() >= SHARPEN_AFTER)
        {
            self.sharpen(shot, shots_dir, Job::Sharp);
        }
        if self.scrubbing.is_some() && !pressed {
            self.end_scrub(shot, shots_dir, ui.ctx());
        }
        seek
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
        self.settle(shot, shots_dir, ctx, Job::Sharp);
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
            theme::transparent()
        };
        ui.painter().rect_filled(rect, rect.height() / 2.0, fill);
        ui.painter().galley(
            rect.center() - egui::vec2(width / 2.0, height / 2.0),
            galley,
            color,
        );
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
        ui.painter()
            .circle_filled(rect.center(), ROUND_BTN / 2.0, fill);
        if !on {
            let stroke = palette.border_stroke();
            ui.painter()
                .circle_stroke(rect.center(), ROUND_BTN / 2.0 - stroke.width / 2.0, stroke);
        }
        let icon_color = if on {
            palette.on_accent
        } else {
            palette.strong
        };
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

/// The short name the compare controls give a shot: its number, club and
/// ball speed — enough to tell the two sides apart beside the controls,
/// without a label above the pictures.
fn shot_short(shot: &StoredShot) -> String {
    let club = shot.shot.club.trim();
    if club.is_empty() {
        format!("#{} {:.0}", shot.shot.shot_number, shot.shot.ball_speed)
    } else {
        format!(
            "#{} {} {:.0}",
            shot.shot.shot_number, club, shot.shot.ball_speed
        )
    }
}

/// Width of the playback hamburger button, and of its menu.
const PLAYBACK_MENU_BUTTON_W: f32 = 34.0;
const PLAYBACK_MENU_W: f32 = 230.0;

/// What the top bar's Compare control asks for: the shot the user just
/// picked to compare against, or whether to stop comparing.
pub(crate) enum ComparePick {
    /// Nothing happened this frame.
    None,
    /// Compare against the shot with this id.
    Start(String),
    /// Stop comparing.
    Stop,
}

/// The top bar's Compare control, beside the stats controls': **Compare**
/// opens the saved shots that have clips and picks the second one from the
/// list; while comparing it reads **Stop comparing** and ends it. The list
/// is an Area under the button — the stats menu's own pattern, Escape or a
/// press outside closes it — so the top bar's row never grows.
pub(crate) fn render_compare_button(
    ui: &mut egui::Ui,
    candidates: &[&StoredShot],
    comparing_with: Option<&str>,
    menu_id: &str,
) -> ComparePick {
    let comparing = comparing_with.is_some();
    let mut pick = ComparePick::None;
    let resp = ui
        .button(if comparing {
            "Stop comparing"
        } else {
            "Compare"
        })
        .on_hover_text(if comparing {
            "Back to the one shot"
        } else {
            "Compare this shot with another saved shot"
        });
    if resp.clicked() {
        if comparing {
            pick = ComparePick::Stop;
        } else {
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::new(menu_id), resp.rect));
        }
    }
    if let Some(anchor) = ui
        .ctx()
        .data(|d| d.get_temp::<egui::Rect>(egui::Id::new(menu_id)))
    {
        let mut chosen = None;
        let mut close = false;
        let mut menu_rect = egui::Rect::NOTHING;
        egui::Area::new(egui::Id::new(menu_id))
            .fixed_pos(egui::pos2(anchor.min.x, anchor.max.y + 4.0))
            .order(egui::Order::Tooltip)
            .show(ui.ctx(), |ui| {
                menu_rect = egui::Frame::popup(&ui.ctx().style())
                    .show(ui, |ui| {
                        ui.set_width(330.0);
                        ui.weak("Compare with:");
                        if candidates.is_empty() {
                            ui.weak("No other saved shot has a video.");
                        }
                        egui::ScrollArea::vertical()
                            .id_salt(format!("compare_list_{menu_id}"))
                            .max_height(300.0)
                            .show(ui, |ui| {
                                for shot in candidates {
                                    let row = ui.selectable_label(
                                        comparing_with == Some(shot.id.as_str()),
                                        shot.label(),
                                    );
                                    if row.on_hover_text(&shot.id).clicked() {
                                        chosen = Some(shot.id.clone());
                                        close = true;
                                    }
                                }
                            });
                    })
                    .response
                    .rect
            });
        // Close only when the click *completes* outside the menu. Closing on
        // the press frame would swallow every row click: a row is clicked on
        // release, a frame or two after its press.
        let outside = ui.ctx().input(|i| {
            i.key_pressed(egui::Key::Escape)
                || (i.pointer.any_released()
                    && !anchor
                        .contains(i.pointer.interact_pos().unwrap_or(egui::pos2(-99.0, -99.0)))
                    && !menu_rect
                        .contains(i.pointer.interact_pos().unwrap_or(egui::pos2(-99.0, -99.0))))
        });
        if close || outside {
            if let Some(id) = chosen {
                pick = ComparePick::Start(id);
            }
            ui.ctx()
                .data_mut(|d| d.remove::<egui::Rect>(egui::Id::new(menu_id)));
        }
    }
    pick
}

/// What one tile's drawing needs beyond the pump: whether its clip is
/// missing and the Impact Vision overlays (the tile showing the Impact clip).
struct TileExtras {
    /// The clip is not on disk: the tile reads "No video".
    missing: bool,
    /// The shot's side car and the clip frame index at the playhead.
    impact: Option<(std::sync::Arc<ImpactOverlay>, usize)>,
    /// The three overlay toggles.
    toggles: Toggles,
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
    max_size: egui::Vec2,
    extras: TileExtras,
) -> bool {
    let mut clicked = false;
    ui.push_id(id, |ui| {
        let _ =
            ui.allocate_ui_with_layout(max_size, egui::Layout::top_down(egui::Align::LEFT), |ui| {
                // No label band: the picture gets the tile's whole space.
                let area = ui.available_size();
                tile.next_picture(ui.ctx(), id, pump, playing);
                let idle = !playing && !tile.preview_pending && pump.produced() == 0;
                let resp = paint_tile(ui, &tile.tex, pump, area, idle, extras.missing);
                clicked = resp.clicked();
                let has_picture = tile
                    .tex
                    .as_ref()
                    .is_some_and(|t| t.size()[0] > 0 && t.size()[1] > 0);
                if !has_picture {
                    return;
                }
                // The picture's own rect inside the tile: the overlays are
                // mapped to the video, which the tile letterboxes.
                let picture = match tile.tex.as_ref() {
                    Some(t) => {
                        let [tw, th] = t.size();
                        fit_aspect_inside(resp.rect, tw as f32 / th.max(1) as f32)
                    }
                    None => resp.rect,
                };
                // The Impact Vision overlays over the picture itself.
                if let Some((overlay, frame)) = &extras.impact {
                    crate::impact_overlay::draw_tile(
                        ui.painter(),
                        picture,
                        overlay,
                        *frame,
                        extras.toggles,
                        &theme::ImpactMarks::of(ui.ctx()),
                    );
                }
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

/// Whether the present clip(s) finished. A pump with no clip is stopped,
/// never started (`start_pumps` stops it): `Stopped` is "not present". A
/// single clip looks at pump A only; dual waits for every present pump.
fn pumps_done(dual: bool, a: &PumpStatus, b: &PumpStatus) -> bool {
    let a_done = matches!(a, PumpStatus::Finished);
    let b_done = matches!(b, PumpStatus::Finished);
    if dual {
        let a_present = !matches!(a, PumpStatus::Stopped);
        let b_present = !matches!(b, PumpStatus::Stopped);
        (a_present || b_present) && (!a_present || a_done) && (!b_present || b_done)
    } else {
        a_done
    }
}

#[cfg(test)]
mod tests {
    /// R7: a single clip restarts when pump A finished (a stopped pump B is
    /// "not present"); dual waits for every present pump.
    #[test]
    fn pumps_done_follows_the_present_clips() {
        use PumpStatus::{Finished, Running, Stopped};
        // Single clip (Compare/SideBySide with only one clip present).
        assert!(pumps_done(true, &Finished, &Stopped));
        assert!(pumps_done(true, &Stopped, &Finished));
        assert!(!pumps_done(true, &Running, &Stopped));
        assert!(!pumps_done(true, &Stopped, &Stopped));
        // Two clips: both must be finished.
        assert!(!pumps_done(true, &Finished, &Running));
        assert!(!pumps_done(true, &Running, &Finished));
        assert!(pumps_done(true, &Finished, &Finished));
        // Not dual: pump A alone.
        assert!(pumps_done(false, &Finished, &Running));
        assert!(!pumps_done(false, &Running, &Finished));
    }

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
        assert_eq!(
            ReplayAngle::for_shot(&shot, Some(&dir)),
            ReplayAngle::Angle1
        );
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
        shot_store::attach_shot_video(&dir, &mut shot, 25, &swing, Some(1), None).unwrap();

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
        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2), None).unwrap();
        player.show_new_clips(&shot, &dir);
        assert_eq!(player.angle, ReplayAngle::Angle2, "no switch, no join");
        assert_eq!(player.pending_join, None);

        // Both videos still show what there is, as far as it goes: a shot
        // with one clip on disk, nothing expected, opens as the single one.
        let mut one = sample_shot("single-1", 0);
        let only = dir.join("only.mp4");
        std::fs::write(&only, b"clip").unwrap();
        shot_store::attach_shot_video(&dir, &mut one, 25, &only, Some(1), None).unwrap();
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::SideBySide, &one);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        let _ = std::fs::remove_dir_all(&dir);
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

    /// The popup's safety cap never cuts off a video that is playing: a pump
    /// producing frames (or about to) counts as playing, and a paused or
    /// stopped one does not.
    #[test]
    #[cfg(unix)]
    fn playing_frames_counts_a_pump_that_is_producing() {
        use crate::video::{lock_for_tests, reset_hwaccel_failed_for_tests, stub_ffmpeg_script};
        let _hw = lock_for_tests();
        reset_hwaccel_failed_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("player-frames");
        let dir = guard.path().to_path_buf();
        let stub = stub_ffmpeg_script(&dir, "stub", 3, 6, 1, 0, false, &dir.join("log.txt"));
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        assert!(!player.playing_frames(), "nothing started");
        player.playing = true;
        assert!(!player.playing_frames(), "no pump started yet");
        player.pump_a.set_ffmpeg_for_tests(stub);
        player
            .pump_a
            .start_file("/fake.mp4", 0.0, 2, 2, 10, Job::Playback)
            .expect("stub spawns");
        let until = Instant::now() + Duration::from_secs(5);
        while !matches!(player.pump_a.status(), PumpStatus::Running) {
            assert!(Instant::now() < until, "the pump never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            player.playing_frames(),
            "a pump producing frames is playing"
        );
        player.playing = false;
        assert!(!player.playing_frames(), "paused is not playing");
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
            // The scrubber takes the video's whole width again: the preload
            // choice moved to the angle row, and the transport keeps its
            // previous layout and size.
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

    /// A decoder that starts and then goes silent: the pump is restarted from
    /// its position twice and then fails, so the playback ends with what
    /// played instead of freezing on a picture that is not coming.
    #[test]
    #[cfg(unix)]
    fn a_silent_pump_is_restarted_twice_and_then_fails() {
        use crate::video::lock_for_tests;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let _hw = lock_for_tests();
        let _timeouts = crate::video::shorten_timeouts_for_tests(
            Duration::from_millis(300),
            Duration::from_secs(8),
        );
        let guard = crate::testdirs::TempDirGuard::new("player-stall");
        let dir = guard.path().to_path_buf();
        // A real clip so the cache measures it, and a stub that delivers two
        // frames of that size and then hangs.
        let Some(clip) = crate::video::clip_tests::sample_clip(&dir, "stall", "320x240", 20, 25)
        else {
            return;
        };
        let stub = dir.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" pipe:1 \"*)\n\
             head -c 460800 /dev/zero\n\
             exec sleep 60\n\
             ;;\n\
             *)\n\
             echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
             echo \"  Stream #0:0: Video: h264, yuv420p, 320x240, 25 fps\" >&2\n\
             ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut shot = sample_shot("stall", 0);
        shot_store::attach_shot_video(&dir, &mut shot, 25, &clip, Some(1), None).unwrap();
        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        player.pump_a.set_ffmpeg_for_tests(stub);
        player.prefer(ReplayAngle::Angle1, &shot);
        player.restart_from_zero(&shot, &dir);
        assert!(player.playing);
        let until = Instant::now() + Duration::from_secs(10);
        while player.playing {
            assert!(Instant::now() < until, "the playback never ended");
            player.tick(&ctx, &shot, &dir);
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(player.stall_restarts, [2, 0], "restarted twice, then not");
        assert!(
            matches!(player.pump_a.status(), PumpStatus::Failed(_)),
            "{:?}",
            player.pump_a.status()
        );
    }

    /// A decoder that starts silent is failed instead of hanging the playback
    /// in "Starting": the shot ends with what played.
    #[test]
    #[cfg(unix)]
    fn a_decoder_that_starts_silent_fails_the_playback() {
        use crate::video::lock_for_tests;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let _hw = lock_for_tests();
        let _timeouts = crate::video::shorten_timeouts_for_tests(
            Duration::from_secs(6),
            Duration::from_millis(150),
        );
        let guard = crate::testdirs::TempDirGuard::new("player-silent");
        let dir = guard.path().to_path_buf();
        // A stub that never delivers a frame.
        let stub = dir.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" pipe:1 \"*)\n\
             exec sleep 60\n\
             ;;\n\
             *)\n\
             echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
             echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
             ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shot_dir = dir.join("silent");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut shot = sample_shot("silent", 1);
        shot.clip_fps = 10;
        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        player.pump_a.set_ffmpeg_for_tests(stub);
        player.prefer(ReplayAngle::Angle1, &shot);
        player.restart_from_zero(&shot, &dir);
        let until = Instant::now() + Duration::from_secs(5);
        while player.playing {
            assert!(Instant::now() < until, "the playback never ended");
            player.tick(&ctx, &shot, &dir);
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(
            player.stall_restarts,
            [0, 0],
            "a silent start is not a stall"
        );
        assert!(
            matches!(player.pump_a.status(), PumpStatus::Failed(_)),
            "{:?}",
            player.pump_a.status()
        );
    }

    /// C5-2: Loop restarts only a playback that genuinely finished. A failing
    /// clip counts as done too (all_pumps_done), and the old loop respawned
    /// it for as long as the window was open — an endless fail/restart cycle.
    /// The playback ends cleanly at EOF instead.
    #[test]
    #[cfg(unix)]
    fn a_failing_clip_ends_the_playback_instead_of_looping_forever() {
        use crate::video::lock_for_tests;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let _hw = lock_for_tests();
        let _timeouts = crate::video::shorten_timeouts_for_tests(
            Duration::from_secs(6),
            Duration::from_millis(150),
        );
        let guard = crate::testdirs::TempDirGuard::new("player-loop-fail");
        let dir = guard.path().to_path_buf();
        // A stub whose decode branch fails at once.
        let stub = dir.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" pipe:1 \"*)\n\
             exit 3\n\
             ;;\n\
             *)\n\
             echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
             echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
             ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shot_dir = dir.join("loopfail");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut shot = sample_shot("loopfail", 1);
        shot.clip_fps = 10;
        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        player.pump_a.set_ffmpeg_for_tests(stub);
        player.looping = true;
        player.prefer(ReplayAngle::Angle1, &shot);
        player.restart_from_zero(&shot, &dir);
        assert!(player.playing);
        // Before the fix the loop kept respawning the failed pump: playing
        // never ended and this deadline fired instead of the clean EOF.
        let until = Instant::now() + Duration::from_secs(10);
        while player.playing {
            assert!(Instant::now() < until, "the looping playback never ended");
            player.tick(&ctx, &shot, &dir);
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(
            matches!(player.pump_a.status(), PumpStatus::Failed(_)),
            "{:?}",
            player.pump_a.status()
        );
        assert!(player.reached_eof, "the playback ended at EOF");
    }

    /// C5-3: entering the compare must not leave the one shot's decoders
    /// behind. It used to only pause them, and Play then merely unpaused:
    /// from Both, pane B kept showing shot A's clip, and from a single angle
    /// pane B stayed frozen while the compare wanted shot B's clip. Entering
    /// and switching now stop both decoders, and Play starts what the panes
    /// want — both shots' same slot.
    #[test]
    #[cfg(unix)]
    fn entering_compare_starts_fresh_decoders_for_both_shots() {
        use crate::video::lock_for_tests;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let _hw = lock_for_tests();
        let guard = crate::testdirs::TempDirGuard::new("player-compare");
        let dir = guard.path().to_path_buf();
        // A stub whose decode branch hangs: the pump stays live without
        // frames, so the test never races a real decode.
        let stub = dir.join("stub");
        std::fs::write(
            &stub,
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" pipe:1 \"*)\n\
             exec sleep 60\n\
             ;;\n\
             *)\n\
             echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
             echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
             ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Both shots have an angle 1 clip file.
        for id in ["cmp-a", "cmp-b"] {
            let d = dir.join(id);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("angle_1.mp4"), b"clip").unwrap();
        }
        let shot_a = sample_shot("cmp-a", 1);
        let shot_b = sample_shot("cmp-b", 1);
        let mut player = ReplayPlayer::new(10, ReplayAngle::Angle1);
        player.pump_a.set_ffmpeg_for_tests(stub.clone());
        player.pump_b.set_ffmpeg_for_tests(stub);
        player.prefer(ReplayAngle::Angle1, &shot_a);
        player.restart_from_zero(&shot_a, &dir);
        let until = Instant::now() + Duration::from_secs(5);
        while !player.pump_a.is_running() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(player.pump_a.is_running(), "the shot plays");
        // Entering the compare stops the decoders: no stale one-shot pump.
        player.set_compare_shot(Some(&shot_b));
        assert!(
            !player.pump_a.is_running(),
            "entering the compare stopped the decoders"
        );
        assert!(!player.pump_b.is_running());
        // Play starts what the panes want: both shots' same slot. Before the
        // fix pane B was gated on Side by side and stayed dead here.
        player.toggle_play(&shot_a, &dir);
        let mut a_live = false;
        let mut b_live = false;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            a_live |= player.pump_a.is_running();
            b_live |= player.pump_b.is_running();
            if a_live && b_live {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(a_live, "pane A plays");
        assert!(
            b_live,
            "pane B plays shot B's clip, not a frozen still of shot A"
        );
    }

    /// A clip that arrived mid-play but never becomes readable does not hold
    /// its join: the pane stays empty and the join is given up on.
    #[test]
    fn a_join_that_never_becomes_readable_is_given_up_on() {
        // The short wait below is process-wide: the late-clip test relies on
        // the full wait and must not run at the same time.
        let _join = PENDING_JOIN_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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

    /// The hole behind "the video only plays after switching the angle": the
    /// player is told to autoplay before its clip exists. It must wait, not
    /// mark itself as playing with no decoder, and play once the clip is
    /// there.
    #[test]
    fn autoplay_before_the_clip_exists_waits_and_then_plays() {
        let guard = crate::testdirs::TempDirGuard::new("autoplay-late");
        let dir = guard.path().to_path_buf();
        let shot_dir = dir.join("autoplay-late");
        std::fs::create_dir_all(&shot_dir).unwrap();
        let mut shot = sample_shot("autoplay-late", 1);
        shot.video = VideoFlag::Expected;
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle1, &shot);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        player.show_new_clips(&shot, &dir);
        player.autoplay();
        player.play_if_ready(&shot, &dir);
        assert!(
            !player.playing,
            "nothing to play yet: not marked as playing"
        );
        assert!(player.play_when_ready, "the request waits for the clip");

        // The clip arrives: the request is still there and now plays.
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        player.show_new_clips(&shot, &dir);
        player.play_if_ready(&shot, &dir);
        assert!(!player.play_when_ready, "the request was served");
        assert!(player.playing, "playing from the clip's start");
    }

    /// A shot that will never have a clip drops the request: no endless wait
    /// and no repaint loop.
    #[test]
    fn autoplay_for_a_shot_without_video_is_dropped() {
        let guard = crate::testdirs::TempDirGuard::new("autoplay-none");
        let dir = guard.path().to_path_buf();
        let shot = sample_shot("autoplay-none", 1); // video: None
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.autoplay();
        player.play_if_ready(&shot, &dir);
        assert!(!player.play_when_ready);
        assert!(!player.playing);
    }

    /// A player already marked as playing with no decoder (as the old flow
    /// left it) starts when the shown angle's clip arrives.
    #[test]
    fn a_clip_arriving_for_a_playing_player_without_a_decoder_starts_it() {
        let guard = crate::testdirs::TempDirGuard::new("playing-nodecoder");
        let dir = guard.path().to_path_buf();
        let shot_dir = dir.join("playing-nodecoder");
        std::fs::create_dir_all(&shot_dir).unwrap();
        let mut shot = sample_shot("playing-nodecoder", 1);
        shot.video = VideoFlag::Expected;
        let mut player = ReplayPlayer::new(40, ReplayAngle::Angle1);
        player.prefer(ReplayAngle::Angle1, &shot);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        player.show_new_clips(&shot, &dir);
        player.playing = true;
        player.timeline.position = 0.9;
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        player.show_new_clips(&shot, &dir);
        assert_eq!(player.angle, ReplayAngle::Angle1);
        assert!(player.playing);
        assert_eq!(
            player.timeline.position,
            player.playback_start(),
            "from the start"
        );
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
        shot_store::attach_shot_video(&dir, &mut shot, 25, &clip, Some(1), None).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(30, ReplayAngle::Angle1);
        // The byte comparison below needs the store's pixels in the same
        // packing as the pump's rgb24 decode, so the mode is pinned here
        // instead of following the app-wide default.
        player.preload = PreloadMode::Preload512;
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
        shot_store::attach_shot_video(&dir, &mut shot, 40, &swing, Some(1), None).unwrap();

        let ctx = egui::Context::default();
        let draw = |player: &mut ReplayPlayer, shot: &StoredShot| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    player.show(
                        ui,
                        shot,
                        &dir,
                        "auto",
                        &crate::settings::ReplayStatsSettings::default(),
                    );
                });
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
        assert!(
            !player.playing && !player.play_when_ready,
            "only if asked to"
        );

        player.autoplay();
        play_through(&mut player, &shot);
        draw(&mut player, &shot);
        assert!(!player.playing, "once");

        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2), None).unwrap();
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
        // The join's wait is process-wide overridable: the give-up test's
        // short wait must not run at the same time, or it gives this clip's
        // join up before its probe finishes.
        let _join = PENDING_JOIN_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let temp_guard = crate::testdirs::TempDirGuard::new("late-join");
        let dir = temp_guard.path().to_path_buf();
        let (Some(swing), Some(impact)) = (
            // Long clips (4 s and 5 s): the first must still be playing, and
            // the second's pump still running, when a loaded runner finally
            // reports the late attach. 0.8 s / 2 s clips ended first.
            sample_clip(&dir, "join-swing", "320x240", 100, 25),
            sample_clip(&dir, "join-impact", "240x320", 15, 3),
        ) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let mut shot = sample_shot("shot-0001-1", 0);
        shot.video = VideoFlag::Expected;
        shot_store::attach_shot_video(&dir, &mut shot, 25, &swing, Some(1), None).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        // The second clip is expected: both panes from the start.
        player.prefer(ReplayAngle::SideBySide, &shot);
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        player.autoplay();
        let draw = |player: &mut ReplayPlayer, shot: &StoredShot| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    player.show(
                        ui,
                        shot,
                        &dir,
                        "join",
                        &crate::settings::ReplayStatsSettings::default(),
                    );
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
        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2), None).unwrap();
        draw(&mut player, &shot);
        assert!(player.playing, "the first clip goes on");
        // Its pump starts in its own pane, from its own start...
        let until = Instant::now() + Duration::from_secs(10);
        while !player.pump_b.is_running() {
            assert!(Instant::now() < until, "the late clip's pump never started");
            assert!(
                !matches!(player.pump_b.status(), PumpStatus::Failed(_)),
                "{:?}",
                player.pump_b.status()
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
        assert!(
            player.tile_a.tex.is_some(),
            "the first clip's last frame stays"
        );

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
        shot_store::attach_shot_video(&dir, &mut shot, 25, &swing, Some(1), None).unwrap();
        shot_store::attach_shot_video(&dir, &mut shot, 3, &impact, Some(2), None).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::SideBySide);
        player.autoplay();
        let draw = |player: &mut ReplayPlayer| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    player.show(
                        ui,
                        &shot,
                        &dir,
                        "dual",
                        &crate::settings::ReplayStatsSettings::default(),
                    );
                });
            });
            std::thread::sleep(Duration::from_millis(5));
        };
        let until = Instant::now() + Duration::from_secs(20);
        while !player.playing {
            assert!(Instant::now() < until, "playback never started");
            draw(&mut player);
        }
        // The shorter clip ends first, drained, and the playback goes on.
        while !(matches!(player.pump_a.status(), PumpStatus::Finished)
            && player.pump_a.buffered().0 == 0)
        {
            assert!(Instant::now() < until, "the swing clip never ended");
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
        // Expanded draws every turned-on stat, wrapped in rows: the worst
        // case for the window's width.
        let stats = crate::settings::ReplayStatsSettings {
            size: crate::settings::ReplayStatsSize::Expanded,
            ..crate::settings::ReplayStatsSettings::default()
        };
        let expected = stats.stats.len();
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
                    rects = crate::ui::replay_stats::render_band(ui, &shot, &stats);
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

    /// A shot with every value the unit can measure.
    fn every_value_shot(id: &str, angles: usize) -> StoredShot {
        let mut shot = sample_shot(id, angles);
        shot.shot = ShotRecord {
            shot_number: 1,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        shot
    }

    /// The stats band's height depends only on the size, the window and the
    /// turned-on list — never on the shot: a full shot and a shot with few
    /// values place every card at exactly the same place, and the space the
    /// band takes (what the videos below sit at) is identical.
    #[test]
    fn the_stats_band_takes_the_same_space_for_every_shot() {
        use crate::settings::{ReplayStatsSettings, ReplayStatsSize};
        use crate::ui::replay_stats::render_band;
        let full = every_value_shot("band-full", 0);
        let few = sample_shot("band-few", 0);
        // The whole default list: every measured value is turned on.
        let stats = ReplayStatsSettings::default();
        let ctx = egui::Context::default();
        /// The rects of the band plus the probe below it: where the videos
        /// sit after the band, for the same window at every size.
        fn band_probe(
            ctx: &egui::Context,
            width: f64,
            height: f64,
            shot: &StoredShot,
            stats: &ReplayStatsSettings,
        ) -> (Vec<egui::Rect>, egui::Rect) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(width as f32, height as f32),
                )),
                ..Default::default()
            };
            let mut rects: Vec<egui::Rect> = Vec::new();
            let mut probe = egui::Rect::NOTHING;
            let _full = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    rects = render_band(ui, shot, stats);
                    probe = ui
                        .allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover())
                        .0;
                });
            });
            (rects, probe)
        }
        for size in ReplayStatsSize::ALL {
            let stats = ReplayStatsSettings {
                size,
                stats: stats.stats.clone(),
            };
            for (width, height) in [(660.0f64, 520.0), (960.0, 700.0), (1280.0, 900.0)] {
                let (full_rects, full_probe) = band_probe(&ctx, width, height, &full, &stats);
                let (few_rects, few_probe) = band_probe(&ctx, width, height, &few, &stats);
                assert_eq!(
                    full_rects, few_rects,
                    "the cards moved between shots at {size:?} {width}x{height}"
                );
                assert_eq!(
                    full_probe, few_probe,
                    "the videos moved between shots at {size:?} {width}x{height}"
                );
                // Every turned-on stat keeps its place, inside the window:
                // Expanded draws them all, the single-row sizes a prefix
                // (the rest is what the "+N" counts).
                if size == ReplayStatsSize::Expanded {
                    assert_eq!(full_rects.len(), stats.stats.len(), "{size:?} {width}px");
                } else {
                    assert!(
                        !full_rects.is_empty() && full_rects.len() < stats.stats.len(),
                        "{size:?} {width}px draws one row of the list"
                    );
                }
                for rect in &full_rects {
                    assert!(
                        rect.min.x >= 0.0 && rect.max.x <= width as f32 + 0.5,
                        "a card ran past the {width}px window at {size:?}: {rect:?}"
                    );
                }
            }
        }
    }

    /// The band draws exactly the turned-on stats, in the user's order: a
    /// list turned down to Result and Club stays two cards however many
    /// values the shot carries, and a reordering moves the cards with it.
    #[test]
    fn the_stats_band_draws_exactly_the_turned_on_stats() {
        use crate::settings::{ReplayStat, ReplayStatsSettings, ReplayStatsSize};
        use crate::ui::replay_stats::render_band;
        let full = every_value_shot("band-order", 0);
        let stats = ReplayStatsSettings::default();
        let ctx = egui::Context::default();
        fn count(
            ctx: &egui::Context,
            width: f64,
            shot: &StoredShot,
            stats: &ReplayStatsSettings,
        ) -> usize {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(width as f32, 700.0),
                )),
                ..Default::default()
            };
            let mut n = 0;
            let _full = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    n = render_band(ui, shot, stats).len();
                });
            });
            n
        }
        // The default Comfortable row only holds the first cards at this
        // width: the overflow is what the "+N" counts, and the two single-row
        // sizes never draw more than one row.
        for size in [ReplayStatsSize::Slim, ReplayStatsSize::Compact] {
            let narrow = count(
                &ctx,
                660.0,
                &full,
                &ReplayStatsSettings {
                    size,
                    stats: stats.stats.clone(),
                },
            );
            assert!(
                narrow >= 1 && narrow < stats.stats.len(),
                "one row at {size:?}"
            );
        }
        // Expanded draws every turned-on stat.
        let all = count(
            &ctx,
            1280.0,
            &full,
            &ReplayStatsSettings {
                size: ReplayStatsSize::Expanded,
                stats: stats.stats.clone(),
            },
        );
        assert_eq!(all, stats.stats.len());
        // Turned down to the two rows that are not measurements: two cards,
        // whatever the shot carries.
        let only_two = ReplayStatsSettings {
            size: ReplayStatsSize::Compact,
            stats: vec![ReplayStat::Result, ReplayStat::Club],
        };
        assert_eq!(count(&ctx, 660.0, &full, &only_two), 2);
        assert_eq!(count(&ctx, 660.0, &full, &only_two), 2);
        // The user's order is the card order: reverse the two, the cards
        // reverse with them (same two rects, swapped ends).
        let swapped = ReplayStatsSettings {
            size: ReplayStatsSize::Compact,
            stats: vec![ReplayStat::Club, ReplayStat::Result],
        };
        assert_eq!(count(&ctx, 660.0, &full, &swapped), 2);
    }

    /// The band's cards are packed at the widest value each stat can carry,
    /// so a shot with small values never changes the packing: the videos'
    /// position is the same for the full shot and for a shot with few
    /// values at every size.
    #[test]
    fn the_videos_never_move_when_the_shot_has_many_or_few_values() {
        use crate::settings::ReplayStatsSettings;
        use crate::ui::replay_stats::render_band;
        let full = every_value_shot("shift-full", 0);
        let few = sample_shot("shift-few", 0);
        let ctx = egui::Context::default();
        /// The position below the band: where the videos and the transport
        /// start. Identical for every shot and every size.
        fn below(
            ctx: &egui::Context,
            width: f64,
            height: f64,
            shot: &StoredShot,
            stats: &ReplayStatsSettings,
        ) -> f32 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(width as f32, height as f32),
                )),
                ..Default::default()
            };
            let mut y = 0.0;
            let _full = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = render_band(ui, shot, stats);
                    y = ui.cursor().min.y;
                });
            });
            y
        }
        for size in crate::settings::ReplayStatsSize::ALL {
            let stats = ReplayStatsSettings {
                size,
                stats: ReplayStatsSettings::default().stats,
            };
            for (width, height) in [(660.0f64, 520.0), (960.0, 700.0), (1280.0, 900.0)] {
                let y_full = below(&ctx, width, height, &full, &stats);
                let y_few = below(&ctx, width, height, &few, &stats);
                assert_eq!(
                    y_full, y_few,
                    "the videos moved between shots at {size:?} {width}x{height}"
                );
                assert!(y_full > 0.0, "the band is laid out at {size:?}");
            }
        }
    }

    /// The `ffmpeg` children of this process: pid, resident memory in KiB
    /// and CPU ticks (user + system). Measurement runs only.
    #[cfg(unix)]
    fn ffmpeg_children() -> Vec<(u32, u64, u64)> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return out;
        };
        let parent = std::process::id().to_string();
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

    /// One measured phase: keep ticking the players for a second while the
    /// children are sampled twice, then print what they cost.
    #[cfg(unix)]
    fn report_phase(
        label: &str,
        players: &mut [&mut ReplayPlayer],
        shot: &StoredShot,
        dir: &std::path::Path,
        ctx: &egui::Context,
    ) {
        tick_players(players, shot, dir, ctx, 0.3);
        let before = ffmpeg_children();
        tick_players(players, shot, dir, ctx, 1.0);
        let after = ffmpeg_children();
        let rss: u64 = after.iter().map(|(_, rss, _)| rss).sum();
        let cpu_before: u64 = before.iter().map(|(_, _, cpu)| cpu).sum();
        let cpu_after: u64 = after.iter().map(|(_, _, cpu)| cpu).sum();
        // 100 ticks per second per core on Linux.
        let cpu_pct = (cpu_after.saturating_sub(cpu_before)) as f64;
        eprintln!(
            "{label:<30} processes: {}  memory: {:>7.1} MiB  cpu: {:>4.0}% of one core",
            after.len(),
            rss as f64 / 1024.0,
            cpu_pct
        );
    }

    /// Measures what showing one shot's videos costs while the windows show
    /// it: how many `ffmpeg` processes run, the memory they hold and the
    /// CPU they take — with every window still, one playing and all three
    /// playing — and how much an impact-size encode slows down while the
    /// decoders run. Run with `MLM2PRO_MEASURE_DIR` pointing at a `shots/`
    /// folder (a copy of the test shots); ignored by default so the suite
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
        // the clip's rate, 4 Mbit) while the decoders run, then again with
        // every window closed. Three runs each: the first encode after a
        // decode phase warms the page cache and the CPU clocks, and a single
        // run in each state would read as an order effect, not a cost.
        let clip = crate::shot_store::shot_video_path(&dir, &shot, 1).expect("the clip");
        let encode = |label: &str| {
            for run in 1..=3 {
                let start = Instant::now();
                let ok = std::process::Command::new(
                    crate::video::find_ffmpeg_for_host().expect("ffmpeg"),
                )
                .args(["-hide_banner", "-loglevel", "error", "-i"])
                .arg(&clip)
                .args([
                    "-t", "0.75", "-an", "-c:v", "libx264", "-b:v", "4M", "-f", "null", "-",
                ])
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
    }

    /// The video space is preset and held: every window lays its tiles out
    /// from the slots' preset sizes — the built-in ones on a first run, the
    /// shapes earlier clips measured after — and the rectangles are identical
    /// before a clip arrives, after the first and after the second, in every
    /// angle, at several window sizes, through both views: the tiled one the
    /// replay window and the browser draw and the bare one the Last Shot
    /// window and the popup draw. A single choice reserves just that one.
    #[test]
    fn the_video_space_never_moves_when_a_clip_arrives() {
        let _dims = crate::video::dims_test_lock_for_tests();
        let temp_guard = crate::testdirs::TempDirGuard::new("player-preset-space");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // The whole matrix for one remembered-state: every size, every angle,
        // both views, each drawn before the first clip and after each arrival.
        let matrix = |dir: &Path, tag: &str| -> Vec<(ReplayAngle, Vec<egui::Rect>)> {
            let mut out = Vec::new();
            for &(width, height) in &[(1280.0f32, 720.0f32), (900.0, 1400.0), (1920.0, 1080.0)] {
                for preferred in ReplayAngle::ALL {
                    let mut shot = sample_shot(&format!("preset-{tag}-{preferred:?}"), 0);
                    // No video at all yet: the empty pair (or single) is the
                    // shot's shape from the first frame.
                    let mut player = ReplayPlayer::new(40, preferred);
                    player.prefer(preferred, &shot);
                    player.configure_for_shot(&shot);
                    assert_eq!(player.angle, preferred, "the opening layout");
                    let mk_input = || egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, height),
                        )),
                        ..Default::default()
                    };
                    let draw_tiled =
                        |player: &mut ReplayPlayer, _shot: &StoredShot| -> Vec<egui::Rect> {
                            let ctx = egui::Context::default();
                            let mut rects = Vec::new();
                            let _ = ctx.run(mk_input(), |ctx| {
                                egui::CentralPanel::default().show(ctx, |ui| {
                                    player.render_tiles(ui, "preset");
                                });
                                rects = player.tile_rects_for_tests.clone();
                            });
                            rects
                        };
                    let draw_bare =
                        |player: &mut ReplayPlayer, shot: &StoredShot, layout: ReplayLayout| {
                            let ctx = egui::Context::default();
                            let mut rects = Vec::new();
                            let _ = ctx.run(mk_input(), |ctx| {
                                egui::CentralPanel::default().show(ctx, |ui| {
                                    let area = ui.available_rect_before_wrap();
                                    player.show_bare(ui, area, shot, dir, layout, true);
                                });
                                rects = player.tile_rects_for_tests.clone();
                            });
                            rects
                        };
                    let layouts = [
                        ReplayLayout::Automatic,
                        ReplayLayout::SideBySide,
                        ReplayLayout::Stacked,
                    ];

                    // Before any clip: the layout is already final.
                    let tiled = draw_tiled(&mut player, &shot);
                    let bare: Vec<Vec<egui::Rect>> = layouts
                        .iter()
                        .map(|l| draw_bare(&mut player, &shot, *l))
                        .collect();

                    // The record starts expecting the clips: the very same
                    // rectangles — loading lays out like no-video, and like
                    // loaded.
                    shot.video = VideoFlag::Expected;
                    assert_eq!(
                        draw_tiled(&mut player, &shot),
                        tiled,
                        "{width}x{height} {preferred:?} {tag}: loading moved the tiles"
                    );
                    for (i, l) in layouts.iter().enumerate() {
                        assert_eq!(
                            draw_bare(&mut player, &shot, *l), bare[i],
                            "{width}x{height} {preferred:?} {tag} {l:?}: loading moved the bare panes"
                        );
                    }

                    // The first clip arrives, then the second: nothing moves.
                    for slot in [1u8, 2] {
                        let file = dir.join(format!("clip{slot}-{tag}-{preferred:?}.mp4"));
                        std::fs::write(&file, b"clip").unwrap();
                        crate::shot_store::attach_shot_video(
                            dir,
                            &mut shot,
                            25,
                            &file,
                            Some(slot),
                            None,
                        )
                        .unwrap();
                        player.show_new_clips(&shot, dir);
                        assert_eq!(
                            player.angle, preferred,
                            "{width}x{height} {preferred:?} {tag}: a clip arriving switched the view"
                        );
                        assert_eq!(
                            draw_tiled(&mut player, &shot), tiled,
                            "{width}x{height} {preferred:?} {tag}: the tiles moved when clip {slot} arrived"
                        );
                        for (i, l) in layouts.iter().enumerate() {
                            assert_eq!(
                                draw_bare(&mut player, &shot, *l), bare[i],
                                "{width}x{height} {preferred:?} {tag} {l:?}: the bare panes moved when clip {slot} arrived"
                            );
                        }
                    }
                    out.push((preferred, tiled));
                }
            }
            out
        };

        // A first run of the app: nothing remembered, the built-in sizes.
        let first_run = crate::video::first_run_dims_for_tests();
        let fresh = matrix(&dir, "fresh");
        drop(first_run);
        // A later run: the shapes earlier clips measured.
        let frozen = crate::video::freeze_dims_for_tests([(1920, 1080), (720, 480)]);
        let remembered = matrix(&dir, "remembered");
        drop(frozen);

        // The preset sizes are what the layout is built from: the two runs
        // lay the both-videos view out differently...
        let side = |runs: &[(ReplayAngle, Vec<egui::Rect>)]| {
            runs.iter()
                .find(|(a, _)| *a == ReplayAngle::SideBySide)
                .map(|(_, r)| r.clone())
                .unwrap_or_default()
        };
        assert_ne!(
            side(&fresh),
            side(&remembered),
            "the remembered sizes did not reach the layout"
        );
        // ...and a single choice reserves just the one video: one rectangle.
        assert_eq!(
            fresh
                .iter()
                .find(|(a, _)| *a == ReplayAngle::Angle1)
                .map(|(_, r)| r.len())
                .unwrap_or(0),
            1,
            "a single choice reserves one tile"
        );
    }

    /// The readout gives way in the agreed order on a narrow row: the frame
    /// counter first, then the total, the current time last — never a wrap.
    #[test]
    fn the_readout_gives_way_in_the_right_order() {
        // Everything on the line, including exactly-full.
        assert_eq!(readout_choice(200.0, 8.0, 110.0, 70.0, 50.0), Readout::Full);
        assert_eq!(readout_choice(188.0, 8.0, 110.0, 70.0, 50.0), Readout::Full);
        // The counter is the first to go.
        assert_eq!(
            readout_choice(150.0, 8.0, 110.0, 70.0, 50.0),
            Readout::TimeOnly
        );
        // Then the total; the current time is the last thing standing.
        assert_eq!(
            readout_choice(100.0, 8.0, 110.0, 70.0, 50.0),
            Readout::Compact
        );
        assert_eq!(
            readout_choice(40.0, 8.0, 110.0, 70.0, 50.0),
            Readout::Compact
        );
    }

    /// The transport is drawn within the band the tiles reserve: at every
    /// window width its rows fit [`DEFAULT_TRANSPORT_H`], so the fixed space
    /// is enough and the video never gives or takes room for it. The narrow
    /// end is the readout's: the frame counter hides itself when the row is
    /// too narrow for it, so the row never wraps out of the band.
    #[test]
    fn the_transport_fits_the_space_the_tiles_reserve() {
        let temp_guard = crate::testdirs::TempDirGuard::new("player-transport-fit");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shot = sample_shot("transport-fit", 1);
        // 640 is the replay window's own minimum width; the frame counter is
        // what gives way first on the way down to it.
        for width in [
            640.0f32, 660.0, 800.0, 1100.0, 1280.0, 1920.0, 2560.0, 3840.0,
        ] {
            let mut player = ReplayPlayer::new(40, ReplayAngle::SideBySide);
            player.prefer(ReplayAngle::SideBySide, &shot);
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 900.0),
                )),
                ..Default::default()
            };
            let mut used = 0.0;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    player.render_tiles(ui, "fit");
                    let top = ui.cursor().min.y;
                    player.render_transport(ui, &shot, &dir);
                    used = (ui.cursor().min.y - top).max(0.0);
                });
            });
            assert!(
                used <= DEFAULT_TRANSPORT_H + 0.5,
                "{width} pt wide: the transport needs {used} pt, the tiles reserve {DEFAULT_TRANSPORT_H}"
            );
        }
    }

    /// The bare view — the Last Shot window and the shot popup: where it is
    /// asked for, every empty pane keeps a soft frame and a shot with no
    /// video reads "No video" in it; the popup asks for no borders at all.
    #[test]
    fn the_bare_view_frames_empty_space_only_where_asked() {
        let _dims = crate::video::dims_test_lock_for_tests();
        let _first = crate::video::first_run_dims_for_tests();
        let temp_guard = crate::testdirs::TempDirGuard::new("player-bare-borders");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A shot with no video at all: the area is held, nothing plays.
        let shot = sample_shot("bare-borders", 0);

        // What the run paints: framed outlines (a transparent-filled
        // rectangle with a stroke) and whether "No video" is among them.
        let painted = |borders: bool| -> (usize, bool) {
            let mut player = ReplayPlayer::new(40, ReplayAngle::SideBySide);
            player.prefer(ReplayAngle::SideBySide, &shot);
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let area = ui.available_rect_before_wrap();
                    player.show_bare(ui, area, &shot, &dir, ReplayLayout::Automatic, borders);
                });
            });
            fn walk(shape: &egui::Shape, frames: &mut usize, no_video: &mut bool) {
                match shape {
                    egui::Shape::Vec(shapes) => {
                        shapes.iter().for_each(|s| walk(s, frames, no_video))
                    }
                    egui::Shape::Rect(r) if r.fill == egui::Color32::TRANSPARENT => {
                        if r.stroke.width > 0.0 {
                            *frames += 1;
                        }
                    }
                    egui::Shape::Text(t) if t.galley.text().contains("No video") => {
                        *no_video = true;
                    }
                    _ => {}
                }
            }
            let mut frames = 0;
            let mut no_video = false;
            for shape in &output.shapes {
                walk(&shape.shape, &mut frames, &mut no_video);
            }
            (frames, no_video)
        };

        // The Last Shot window asks for the frames: every empty pane of the
        // no-video state keeps its frame, its label and its "No video" — the
        // pair the choice picks, laid out like loading and loaded.
        let (frames, no_video) = painted(true);
        assert_eq!(frames, 2, "the empty panes keep their frames");
        assert!(no_video, "a shot with no video reads it");
        // The popup asks for no borders: the same space, nothing drawn on it.
        let (frames, no_video) = painted(false);
        assert_eq!(frames, 0, "the popup has no borders");
        assert!(!no_video);
    }

    /// The impact assumptions: the swing video's impact at the clip's middle
    /// frame — the unit's announced impact frame sits within a few frames of
    /// it on the saved clips — and the Impact Vision burst's at frame 9 when
    /// the shot's record carries no better, never past the clip's own end.
    #[test]
    fn the_impact_assumptions_put_the_swing_at_its_middle_and_the_burst_at_frame_nine() {
        // 6.2 s of swing without an announced frame: impact at the middle,
        // 3.1 s in.
        assert!((impact_secs(1, 40.0, 6.2, None, None) - 3.1).abs() < 1e-9);
        // The 30-frame Impact Vision burst at 3 fps: frame 9, 3.0 s in.
        assert!((impact_secs(2, 3.0, 10.0, None, None) - 3.0).abs() < 1e-9);
        // Never past the clip's own end.
        assert!((impact_secs(2, 3.0, 2.0, None, None) - 2.0).abs() < 1e-9);
        assert!((impact_secs(1, 40.0, 0.0, None, None)).abs() < 1e-9);
    }

    /// The swing video's announced impact frame: a 0-based index into the
    /// stored clip's own frames, so its time is the frame over the clip's
    /// rate — the middle-frame estimate only for the shots without one.
    #[test]
    fn the_announced_swing_frame_beats_the_middle_estimate() {
        // Frame 121 of a 40 fps clip: 3.025 s in — a frame short of the
        // middle of the 6.1 s clip the unit announced it on.
        assert!((impact_secs(1, 40.0, 6.1, Some(121), None) - 3.025).abs() < 1e-9);
        // Frame 0 is the clip's first frame.
        assert!((impact_secs(1, 40.0, 6.1, Some(0), None)).abs() < 1e-9);
        // Never past the clip's own end, whatever the frame says.
        assert!((impact_secs(1, 40.0, 2.0, Some(500), None) - 2.0).abs() < 1e-9);
        // A zero-rate clip cannot divide by zero.
        assert!((impact_secs(1, 0.0, 2.0, Some(80), None) - 2.0).abs() < 1e-9);
        // The Impact Vision slot keeps its own frame-9 assumption, announced
        // frame or not.
        assert!((impact_secs(2, 3.0, 10.0, Some(121), None) - 3.0).abs() < 1e-9);
    }

    /// The burst lines up at the clip's own rate: the generated clip at
    /// 3 fps and the unit's impact.mp4 at the rate it announces both put
    /// the unit's frame index where the clip really has it.
    #[test]
    fn the_burst_lines_up_at_the_clip_own_rate() {
        // The record's frame is an f32; the seconds follow the f32's value.
        let gs = 9.52f32 as f64;
        assert!((impact_secs(2, 3.0, 10.0, None, Some(9.52)) - gs / 3.0).abs() < 1e-9);
        assert!((impact_secs(2, 30.0, 10.0, None, Some(9.52)) - gs / 30.0).abs() < 1e-9);
    }

    /// The unit's own impact frame on the burst — the zip's `gsImpactFrame`,
    /// a frame index on the 240 fps scale the clip's 30 frames come from —
    /// puts the Impact Vision clip's impact where the unit measured it, and
    /// wins over the standing frame-9 assumption; the swing slot ignores it.
    #[test]
    fn the_unit_own_impact_frame_puts_the_burst_where_it_saw_the_impact() {
        // Frame 7.5 of the burst: 2.5 s into the 3 fps clip.
        assert!((impact_secs(2, 3.0, 10.0, None, Some(7.5)) - 2.5).abs() < 1e-9);
        // The observed extremes of the 33-shot dataset: 4.00 and 11.03.
        assert!((impact_secs(2, 3.0, 10.0, None, Some(4.0)) - 4.0 / 3.0).abs() < 1e-9);
        // 11.03 through the record's f32, then over the rate.
        assert!(
            (impact_secs(2, 3.0, 10.0, None, Some(11.03)) - (11.03f32 as f64) / 3.0).abs() < 1e-9
        );
        // Never past the clip's own end, whatever the frame says.
        assert!((impact_secs(2, 3.0, 2.0, None, Some(9.0)) - 2.0).abs() < 1e-9);
        // The swing slot keeps its own frame: the burst's frame is not it.
        assert!((impact_secs(1, 40.0, 6.1, Some(121), Some(7.5)) - 3.025).abs() < 1e-9);
        // Without one, the standing assumption stands.
        assert!((impact_secs(2, 3.0, 10.0, None, None) - 3.0).abs() < 1e-9);
    }

    /// A shot without the compared slot's clip leaves that side empty: its
    /// tile reads "No video", and the side with the clip is untouched.
    #[test]
    fn a_compared_shot_without_its_clip_reads_no_video() {
        let temp_guard = crate::testdirs::TempDirGuard::new("compare-empty");
        let dir = temp_guard.path().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("shot-a")).unwrap();
        std::fs::write(dir.join("shot-a").join("angle_1.mp4"), b"clip").unwrap();
        let shot_a = sample_shot("shot-a", 1);
        // Shot B: a record that names no clip at all.
        let shot_b = sample_shot("shot-b", 0);

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        player.set_compare_shot(Some(&shot_b));
        assert!(player.comparing());
        let _ = ctx.run(Default::default(), |ctx| player.tick(ctx, &shot_a, &dir));
        assert_eq!(player.tile_empty, [false, true], "B's side is empty");
        assert!(player.clip_a.is_some(), "A's clip is on disk");
        assert!(player.clip_b.is_none(), "B has no clip to open");
        player.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Runs the real ffmpeg; skipped where it is missing. Comparing lines the
    /// two shots up at their impacts: the timeline starts where both clips
    /// have content and shot A stands at its impact, the nudge shifts shot B
    /// by frames of its clip, and Both never shows while comparing.
    #[test]
    fn comparing_lines_the_two_shots_up_at_their_impacts() {
        use crate::video::clip_tests::sample_clip;
        let temp_guard = crate::testdirs::TempDirGuard::new("compare-align");
        let dir = temp_guard.path().to_path_buf();
        // 0.8 s of A against 1.2 s of B, like two swings of different length.
        let (Some(swing_a), Some(swing_b)) = (
            sample_clip(&dir, "cmp-a", "320x240", 20, 25),
            sample_clip(&dir, "cmp-b", "320x240", 30, 25),
        ) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        // Shot A has both of its clips, so Both really shows for it.
        let Some(swing_a2) = sample_clip(&dir, "cmp-a2", "240x320", 10, 25) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let mut shot_a = sample_shot("shot-a", 0);
        shot_store::attach_shot_video(&dir, &mut shot_a, 25, &swing_a, Some(1), None).unwrap();
        shot_store::attach_shot_video(&dir, &mut shot_a, 25, &swing_a2, Some(2), None).unwrap();
        let mut shot_b = sample_shot("shot-b", 0);
        shot_store::attach_shot_video(&dir, &mut shot_b, 25, &swing_b, Some(1), None).unwrap();

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::SideBySide);
        player.prefer(ReplayAngle::SideBySide, &shot_a);
        assert_eq!(player.angle, ReplayAngle::SideBySide);

        // Entering from Both shows Shot Vision: Both is off while comparing.
        player.set_compare_shot(Some(&shot_b));
        assert!(player.comparing());
        assert_eq!(player.angle, ReplayAngle::Angle1);
        assert_eq!(
            player.compare.as_ref().map(|c| c.shot.id.as_str()),
            Some("shot-b")
        );
        // A setting change cannot put Both back while comparing.
        player.prefer(ReplayAngle::SideBySide, &shot_a);
        assert_eq!(player.angle, ReplayAngle::Angle1);

        // Both clips are measured: the timeline starts where both have
        // content, at shot A's impact (its middle, 0.4 s in), and runs to
        // the longer side's end in that alignment (1.2 s of B minus the
        // 0.2 s B's impact sits deeper).
        player.open_clips(&shot_a, &dir, None);
        crate::video::clip_tests::wait_done(player.clip_a.as_ref().unwrap());
        crate::video::clip_tests::wait_done(player.clip_b.as_ref().unwrap());
        let _ = ctx.run(Default::default(), |ctx| player.tick(ctx, &shot_a, &dir));
        assert!(
            (player.timeline.position - 0.4).abs() < 1e-6,
            "at A's impact"
        );
        assert!(
            (player.timeline.duration - 1.0).abs() < 1e-6,
            "to the longer side's end: {}",
            player.timeline.duration
        );
        assert_eq!(player.tile_empty, [false, false]);
        // Shot B stands at its own impact: 0.4 s of the timeline plus the
        // 0.2 s B's impact sits deeper than A's.
        let t_b = player.compare_b_time(player.timeline.position + player.compare_zero());
        assert!((t_b - 0.6).abs() < 1e-6, "{t_b}");

        // The nudge shifts shot B by a frame of its clip, and stays inside
        // it: a thousand frames back ends at B's first frame.
        player.nudge_compare(&shot_a, &dir, &ctx, 1);
        assert_eq!(player.compare.as_ref().unwrap().nudge_frames, 1);
        let t_b = player.compare_b_time(player.timeline.position + player.compare_zero());
        assert!((t_b - (0.6 + 1.0 / 25.0)).abs() < 1e-6, "{t_b}");
        player.nudge_compare(&shot_a, &dir, &ctx, -1000);
        assert_eq!(
            player.compare.as_ref().unwrap().nudge_frames,
            -15,
            "clamped"
        );

        // Stopping restores the angle Both was, and the single shot.
        player.set_compare_shot(None);
        assert!(!player.comparing());
        assert_eq!(player.angle, ReplayAngle::SideBySide);
        assert!(player.compare.is_none());

        player.close();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&swing_a);
        let _ = std::fs::remove_file(&swing_b);
        let _ = std::fs::remove_file(&swing_a2);
    }

    /// Runs the real ffmpeg; skipped where it is missing. A shot that stores
    /// its swing video's announced impact frame lines the compare up at that
    /// frame, not the middle: shot A's timeline start sits at frame 15 of 20
    /// (0.6 s in, its middle would be 0.4 s), shot B without a frame keeps
    /// the middle estimate, and each side stands at its own impact.
    #[test]
    fn the_compare_lines_up_at_the_announced_frame_when_the_shot_has_one() {
        use crate::video::clip_tests::sample_clip;
        let temp_guard = crate::testdirs::TempDirGuard::new("compare-announced");
        let dir = temp_guard.path().to_path_buf();
        // 0.8 s of A against 1.2 s of B, like two swings of different length.
        let (Some(swing_a), Some(swing_b)) = (
            sample_clip(&dir, "ann-a", "320x240", 20, 25),
            sample_clip(&dir, "ann-b", "320x240", 30, 25),
        ) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        // Shot A announces its impact at frame 15 of the 25 fps clip: 0.6 s
        // in — its middle would be 0.4 s.
        let mut shot_a = sample_shot("shot-a", 0);
        shot_store::attach_shot_video(&dir, &mut shot_a, 25, &swing_a, Some(1), Some(15)).unwrap();
        assert_eq!(shot_a.swing_impact_frame, Some(15));
        // Shot B stores no frame: the middle estimate stands for it.
        let mut shot_b = sample_shot("shot-b", 0);
        shot_store::attach_shot_video(&dir, &mut shot_b, 25, &swing_b, Some(1), None).unwrap();
        assert_eq!(shot_b.swing_impact_frame, None);

        let ctx = egui::Context::default();
        let mut player = ReplayPlayer::new(25, ReplayAngle::Angle1);
        player.set_compare_shot(Some(&shot_b));
        player.open_clips(&shot_a, &dir, None);
        crate::video::clip_tests::wait_done(player.clip_a.as_ref().unwrap());
        crate::video::clip_tests::wait_done(player.clip_b.as_ref().unwrap());
        let _ = ctx.run(Default::default(), |ctx| player.tick(ctx, &shot_a, &dir));
        // The aligned start: shot A at its announced frame (0.6 s), not its
        // middle; shot B at its own middle impact (0.6 s), so the timeline's
        // zero is 0 and its length runs to B's end.
        assert!(
            (player.timeline.position - 0.6).abs() < 1e-6,
            "at A's announced impact: {}",
            player.timeline.position
        );
        assert!(
            (player.timeline.duration - 1.2).abs() < 1e-6,
            "to the longer side's end: {}",
            player.timeline.duration
        );
        let t_b = player.compare_b_time(player.timeline.position + player.compare_zero());
        assert!((t_b - 0.6).abs() < 1e-6, "B at its own impact: {t_b}");

        // Shot B with a frame of its own: frame 10 of 25 fps is 0.4 s in,
        // 0.2 s before A's — the zero shifts back and B stands at 0.4.
        player.close();
        let mut shot_b2 = sample_shot("shot-b2", 0);
        shot_store::attach_shot_video(&dir, &mut shot_b2, 25, &swing_b, Some(1), Some(10)).unwrap();
        let mut player2 = ReplayPlayer::new(25, ReplayAngle::Angle1);
        player2.set_compare_shot(Some(&shot_b2));
        player2.open_clips(&shot_a, &dir, None);
        crate::video::clip_tests::wait_done(player2.clip_a.as_ref().unwrap());
        crate::video::clip_tests::wait_done(player2.clip_b.as_ref().unwrap());
        let _ = ctx.run(Default::default(), |ctx| player2.tick(ctx, &shot_a, &dir));
        assert!(
            (player2.compare_zero() - 0.2).abs() < 1e-6,
            "zero at A's impact minus B's: {}",
            player2.compare_zero()
        );
        let t_b = player2.compare_b_time(player2.timeline.position + player2.compare_zero());
        assert!((t_b - 0.4).abs() < 1e-6, "B at its announced impact: {t_b}");

        player2.close();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&swing_a);
        let _ = std::fs::remove_file(&swing_b);
    }

    /// The compare band draws the turned-on stats of both shots with their
    /// difference, at every size, inside the window — the same space for
    /// every pair of shots, as the single band's is.
    #[test]
    fn the_compare_band_draws_both_shots_inside_the_window() {
        use crate::settings::{ReplayStatsSettings, ReplayStatsSize};
        use crate::ui::replay_stats::render_compare_band;
        let a = every_value_shot("cmp-band-a", 0);
        let b = every_value_shot("cmp-band-b", 0);
        let ctx = egui::Context::default();
        for size in ReplayStatsSize::ALL {
            let stats = ReplayStatsSettings {
                size,
                stats: ReplayStatsSettings::default().stats,
            };
            for width in [640.0f32, 960.0, 1280.0] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 500.0),
                    )),
                    ..Default::default()
                };
                let mut rects: Vec<egui::Rect> = Vec::new();
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        rects = render_compare_band(ui, &a, &b, &stats);
                    });
                });
                if size == ReplayStatsSize::Expanded {
                    assert_eq!(rects.len(), stats.stats.len(), "{size:?} {width}px");
                } else {
                    assert!(
                        !rects.is_empty() && rects.len() < stats.stats.len(),
                        "{size:?} {width}px draws one row of the list"
                    );
                }
                for rect in &rects {
                    assert!(
                        rect.min.x >= 0.0 && rect.max.x <= width + 0.5,
                        "a card ran past the {width}px window at {size:?}: {rect:?}"
                    );
                }
            }
        }
    }
}
