//! Persistent shot storage — the `shots/` folder next to `Settings.json`.
//!
//! A session is one run of the app. Shots are stored in one of two layouts,
//! chosen by `Video.GroupShotsBySession`; both are always read:
//!
//! ```text
//! shots/session-20261215-170151/          grouped (default)
//!     shots.csv                           <- every shot of the session
//!     <shot-id>.json                      <- StoredShot
//!     <shot-id>_angle_1.mp4, _angle_2.mp4 <- its clips
//!
//! shots/<shot-id>/                        separate, and all older versions
//!     meta.json, angle_1.mp4, angle_2.mp4
//! shots/session-20261215-170151.csv       <- every shot of the session
//! ```
//!
//! Files in `shots/` are only deleted when the user asks: explicitly
//! ([`delete_shots`], from the shot list or the Sessions window) or through
//! the retention settings ([`apply_retention`], [`remove_all_videos`]),
//! which all default to keeping everything.

use crate::ball_flight::estimate_carry_yards;
use crate::measurement::{format_shots_csv, ShotRecord};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Folder name (under the data dir) that holds every persisted shot.
pub const SHOTS_DIR_NAME: &str = "shots";
/// Metadata file inside the directory of a shot stored on its own.
pub const SHOT_META_FILE: &str = "meta.json";
/// The numbers of all shots of a session, inside its folder.
pub const SESSION_CSV_FILE: &str = "shots.csv";
const SESSION_PREFIX: &str = "session-";
/// Nominal clip length used by the replay timeline until the clip was probed.
pub const DEFAULT_CLIP_SECS: f64 = 8.0;
/// Fallback clip frame rate when the `9012` announcement carried none.
pub const DEFAULT_CLIP_FPS: u32 = 15;
/// How many shots [`SessionSummary::longest`] lists.
const LONGEST_HITS: usize = 3;

/// Whether a shot is expected to bring a clip. Stored per shot so a later
/// mode switch can never turn an old shot into a "downloading" one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VideoFlag {
    /// The recording mode never delivers a clip (Bluetooth, Square, test,
    /// relay, external putting, webcam putts, auto-download off), or the
    /// shot is from before this key existed.
    #[default]
    None,
    /// The unit may still deliver the clip during this run.
    Expected,
    /// The download gave up, or the session ended before the clip arrived.
    Failed,
}

/// One persisted shot: the metrics plus the device file names of the
/// attached angle videos (empty when no clip was downloaded).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredShot {
    /// File or folder name in the store — also the stable identity of the shot.
    pub id: String,
    /// Unix seconds when the shot was recorded (orders the shot lists).
    pub created_at: i64,
    /// The live metrics shown in the Recent Shots table / replay window.
    pub shot: ShotRecord,
    /// Frame rate of the attached clips (for frame-accurate scrubbing).
    pub clip_fps: u32,
    /// The second angle clip's own frame rate, when one is saved: the
    /// Impact Vision clip is not the swing clip's rate, and a page that
    /// shows it counts its frames with the rate it really has. Older files
    /// carry no such key and read as `None`; the shot's one rate stands in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle2_clip_fps: Option<u32>,
    /// First angle clip (file name inside the shot's directory).
    pub angle1: Option<String>,
    /// Second angle clip, when the device produced one.
    pub angle2: Option<String>,
    /// Session the shot belongs to; empty for shots of older versions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
    /// Whether a clip is expected for this shot. Set when the shot is
    /// recorded, from the mode that produced it: `None` for the modes that
    /// never deliver one, `Expected` for the modes whose unit may still
    /// deliver, `Failed` when the download gave up or the session ended
    /// without a clip. Older files carry no such key and read as `None`.
    #[serde(default)]
    pub video: VideoFlag,
    /// The swing video's impact frame, as the unit announced it with the
    /// clip (`9012` ShotFrame): a 0-based index into the stored clip's own
    /// frames — the stored clip is the announced file, copied verbatim, and
    /// on every checked shot the announced frame sits within a few frames of
    /// the clip's middle. The compare view lines two shots' Shot Vision up
    /// at this frame instead of guessing the middle; `None` for shots
    /// without one — older files, clips announced without it, other
    /// sources — and those keep the middle-frame estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swing_impact_frame: Option<u32>,
    /// Impact data zip (`<shot-id>_impact.zip` grouped, `impact.zip` ungrouped),
    /// saved when `Video.SaveImpactZip` is on. Older files carry no such key
    /// and read as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact_zip: Option<String>,
    /// The shot's compact extras from its RIFF zip — the exit velocity
    /// components, the unit's own impact frame on the Impact Vision burst,
    /// the per-frame capture times, the ball and clubhead detections and
    /// the quality flags ([`crate::shot_details::ShotDetails`]). `None` for
    /// shots without a zip, whose zip never arrived, and for files saved
    /// before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<crate::shot_details::ShotDetails>,
    /// The shot lies in the folder of its session. Follows from where it was
    /// found, so it is not stored.
    #[serde(skip)]
    pub grouped: bool,
}

impl StoredShot {
    /// A fresh record for `shot` recorded `at`, with no clips attached yet.
    pub fn new(id: String, at: SystemTime, shot: ShotRecord) -> Self {
        Self {
            id,
            created_at: at
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            shot,
            clip_fps: DEFAULT_CLIP_FPS,
            angle2_clip_fps: None,
            angle1: None,
            angle2: None,
            session: String::new(),
            grouped: false,
            video: VideoFlag::None,
            swing_impact_frame: None,
            impact_zip: None,
            details: None,
        }
    }

    /// Make the shot part of `session`, stored in its folder if `grouped`.
    pub fn in_session(mut self, session: &str, grouped: bool) -> Self {
        self.session = session.to_string();
        self.grouped = grouped;
        self
    }

    /// Number of angle clips attached to this shot.
    pub fn video_count(&self) -> usize {
        self.angle1.is_some() as usize + self.angle2.is_some() as usize
    }

    /// Whether the clip of this slot is really on disk. A name the record
    /// still lists whose file is gone counts as not available, so no window
    /// ever reserves half a picture for a clip that will never arrive.
    pub fn clip_available(&self, shots: &Path, slot: u8) -> bool {
        shot_video_path(shots, self, slot).is_some()
    }

    fn local_time(&self) -> DateTime<Local> {
        DateTime::from_timestamp(self.created_at, 0)
            .unwrap_or_default()
            .with_timezone(&Local)
    }

    /// The shot in one line, for the user.
    pub fn label(&self) -> String {
        let time = self.local_time().format("%Y-%m-%d %H:%M");
        let (shot, club) = (&self.shot, self.shot.club.as_str());
        let club = if club.is_empty() { "?" } else { club };
        format!(
            "{time}  -  #{} {club} {:.1} mph",
            shot.shot_number, shot.ball_speed
        )
    }

    /// What [`SessionSummary::id`] this shot is listed under. Shots of older
    /// versions know no session and are put together by day.
    pub fn session_key(&self) -> String {
        if self.session.is_empty() {
            self.local_time().format("day-%Y%m%d").to_string()
        } else {
            self.session.clone()
        }
    }

    /// Directory the files of this shot are in.
    pub(crate) fn dir(&self, shots: &Path) -> PathBuf {
        shot_dir(
            shots,
            if self.grouped {
                &self.session
            } else {
                &self.id
            },
        )
    }

    fn meta_path(&self, shots: &Path) -> PathBuf {
        let name = if self.grouped {
            format!("{}.json", self.id)
        } else {
            SHOT_META_FILE.to_string()
        };
        self.dir(shots).join(name)
    }

    pub fn csv_path(&self, shots: &Path) -> Option<PathBuf> {
        is_session_name(&self.session).then(|| session_csv_path(shots, &self.session, self.grouped))
    }
}

/// `<data_dir>/shots` — the dedicated persistence folder.
pub fn shots_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SHOTS_DIR_NAME)
}

/// A shot's or session's own directory inside `shots/`.
pub fn shot_dir(shots: &Path, id: &str) -> PathBuf {
    shots.join(id)
}

/// Name of a session that starts `at`.
pub fn new_session_id(at: DateTime<Local>) -> String {
    format!("{SESSION_PREFIX}{}", at.format("%Y%m%d-%H%M%S"))
}

/// Whether `name`, possibly read from a file, can be a session's. Guards every
/// path built from it.
fn is_session_name(name: &str) -> bool {
    name.starts_with(SESSION_PREFIX) && sanitize_shot_id(name) == name
}

pub fn session_csv_path(shots: &Path, session: &str, grouped: bool) -> PathBuf {
    if grouped {
        shot_dir(shots, session).join(SESSION_CSV_FILE)
    } else {
        shots.join(format!("{session}.csv"))
    }
}

/// Append `records` to a session's CSV, which starts with a header.
pub fn append_session_csv(path: &Path, records: &[ShotRecord]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let csv = format_shots_csv(records);
    let rows = if file.metadata()?.len() == 0 {
        csv.as_str()
    } else {
        csv.split_once('\n').map_or("", |(_, rows)| rows)
    };
    file.write_all(rows.as_bytes())
}

/// Replace the row of `old` in a session's CSV by that of `new`. Returns whether
/// there was one.
pub fn replace_session_csv_row(
    path: &Path,
    old: &ShotRecord,
    new: &ShotRecord,
) -> Result<bool, String> {
    let row = |shot| {
        let csv = format_shots_csv(std::slice::from_ref(shot));
        csv.split_once('\n')
            .map_or(String::new(), |(_, row)| row.to_string())
    };
    let old = row(old);
    let mut csv = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let Some((at, _)) = csv
        .rmatch_indices(&old)
        .find(|(at, _)| *at == 0 || csv.as_bytes()[at - 1] == b'\n')
    else {
        return Ok(false);
    };
    csv.replace_range(at..at + old.len(), &row(new));
    crate::settings::write_file_atomic(path, csv.as_bytes(), false)
        .map_err(|e| format!("{e:#}"))?;
    Ok(true)
}

/// Build a filesystem-safe shot id: `shot-<date>-<time>-<shot_number>`, local
/// time like the sessions, such as `shot-20261216-200719-1`. Nothing reads it
/// back: older versions used seconds since 1970, and those shots keep their ids.
///
/// Device/user supplied text never reaches the path directly — only the
/// sanitized result is used (no separators, no `..`, no control chars).
pub fn new_shot_id(shot_number: i32, at: SystemTime) -> String {
    let time = DateTime::<Local>::from(at).format("%Y%m%d-%H%M%S");
    sanitize_shot_id(&format!("shot-{time}-{}", shot_number.max(0)))
}

/// Keep only `[A-Za-z0-9._-]`; anything else becomes `_`. Empty input (or a
/// traversal attempt) collapses to a fixed placeholder so a path can never
/// escape the shots folder.
pub fn sanitize_shot_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "shot".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Write the shot's metadata atomically (creating the directory). Returns its
/// path. Video files are attached separately via [`attach_shot_video`].
pub fn save_shot(shots: &Path, stored: &StoredShot) -> Result<PathBuf, String> {
    let json = serde_json::to_string_pretty(stored)
        .map_err(|e| format!("shot meta serialize failed: {e}"))?;
    let meta = stored.meta_path(shots);
    crate::settings::write_file_atomic(&meta, json.as_bytes(), false)
        .map_err(|e| format!("cannot write {}: {e:#}", meta.display()))?;
    Ok(meta)
}

pub(crate) fn read_shot(path: &Path) -> Option<StoredShot> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Whether a shot id carries this number: ids are
/// `shot-<date>-<time>-<number>`, plus `-k` when two shots share the second.
/// Anything else (legacy ids, clip names) answers `false`.
pub fn id_carries_number(id: &str, shot_number: i32) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    // shot, <date>, <time>, <number>, [<suffix>]
    if parts.len() != 4 && parts.len() != 5 {
        return false;
    }
    parts[0] == "shot"
        && parts[3] == shot_number.to_string()
        && (parts.len() == 4 || parts[4].chars().all(|c| c.is_ascii_digit()))
}

/// Load every persisted shot of both layouts, newest first. Corrupt or
/// unreadable entries are skipped (never fatal): one bad file must not hide the
/// rest. So are shots whose id disagrees with their file or folder name, which
/// guards against a hand-edited file pointing somewhere else.
pub fn load_shots(shots: &Path) -> Vec<StoredShot> {
    let mut out: Vec<StoredShot> = Vec::new();
    for entry in std::fs::read_dir(shots).into_iter().flatten().flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_session_name(&name) {
            let files = std::fs::read_dir(&path).into_iter().flatten().flatten();
            out.extend(files.filter_map(|file| {
                let path = file.path();
                if path.extension()? != "json" {
                    return None;
                }
                let stored = read_shot(&path)?;
                (path.file_stem()?.to_str()? == stored.id).then(|| stored.in_session(&name, true))
            }));
        } else {
            out.extend(read_shot(&path.join(SHOT_META_FILE)).filter(|s| s.id == name));
        }
    }
    sort_shots_newest_first(&mut out);
    out
}

/// Newest-first ordering: `created_at` descending, ties broken by id
/// descending.
pub fn sort_shots_newest_first(shots: &mut [StoredShot]) {
    shots.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// Delete `victims` with their clips. The CSV and folder of a session go with
/// its last shot. Returns how many were removed completely.
///
/// Only an explicit user delete reaches this (emptying the shot list with
/// "delete files", or deleting a session); nothing removes `shots/` content
/// automatically.
pub fn delete_shots(shots: &Path, victims: &[StoredShot]) -> usize {
    let mut removed = 0;
    for shot in victims {
        // The metadata last, so that a shot stays listed until its clips are gone.
        let gone = if shot.grouped {
            let dir = shot.dir(shots);
            let files = [&shot.angle1, &shot.angle2, &shot.impact_zip]
                .into_iter()
                .flatten()
                .filter(|name| is_safe_clip_name(name))
                .map(|name| dir.join(name))
                .chain(std::iter::once(crate::impact_overlay::side_car_path(
                    shots, shot,
                )));
            files
                .filter(|path| path.exists())
                .all(|path| std::fs::remove_file(path).is_ok())
                && std::fs::remove_file(shot.meta_path(shots)).is_ok()
        } else {
            std::fs::remove_dir_all(shot.dir(shots)).is_ok()
        };
        removed += usize::from(gone);
    }
    if removed > 0 {
        let left: BTreeSet<String> = load_shots(shots).into_iter().map(|s| s.session).collect();
        for shot in victims.iter().filter(|s| !left.contains(&s.session)) {
            if let Some(csv) = shot.csv_path(shots) {
                let _ = std::fs::remove_file(csv);
            }
            if shot.grouped {
                // Only succeeds if nothing else is in there.
                let _ = std::fs::remove_dir(shot.dir(shots));
            }
        }
    }
    removed
}

/// What one retention run removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// Rounds (sessions) deleted completely.
    pub rounds_removed: usize,
    /// Shots deleted with them.
    pub shots_removed: Vec<String>,
    /// Shots whose clips were deleted but whose numbers stay.
    pub videos_removed: usize,
    /// The ids of those shots, so the lists in memory can drop the clips too.
    pub videos_stripped: Vec<String>,
}

impl RetentionReport {
    pub fn is_empty(&self) -> bool {
        self.rounds_removed == 0 && self.shots_removed.is_empty() && self.videos_removed == 0
    }
}

/// Delete the clips of every shot (the numbers, CSV and metadata stay) —
/// the "play videos without keeping them" cleanup. Shots of `keep_session`
/// are left alone (used while that session may still wait for a clip).
/// Never panics: a file that cannot be deleted is skipped.
#[cfg(test)]
pub fn remove_all_videos(shots: &Path, keep_session: Option<&str>) -> usize {
    remove_all_videos_ids(shots, keep_session).len()
}

/// [`remove_all_videos`], returning the ids of the shots that ended without
/// clips.
pub fn remove_all_videos_ids(shots: &Path, keep_session: Option<&str>) -> Vec<String> {
    let mut removed = Vec::new();
    for mut shot in load_shots(shots) {
        if (shot.video_count() == 0 && shot.impact_zip.is_none())
            || keep_session.is_some_and(|k| shot.session == k)
        {
            continue;
        }
        if strip_videos(shots, &mut shot) {
            removed.push(shot.id.clone());
        }
    }
    removed
}

/// Delete one shot's clip files and impact zip, and forget their names.
/// Returns whether the shot ended without clips.
fn strip_videos(shots: &Path, shot: &mut StoredShot) -> bool {
    let dir = shot.dir(shots);
    let mut all_gone = true;
    for name in [&shot.angle1, &shot.angle2, &shot.impact_zip]
        .into_iter()
        .flatten()
    {
        if !is_safe_clip_name(name) {
            continue;
        }
        let path = dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => all_gone = false,
        }
    }
    if !all_gone {
        return false;
    }
    shot.angle1 = None;
    shot.angle2 = None;
    shot.impact_zip = None;
    shot.swing_impact_frame = None;
    shot.angle2_clip_fps = None;
    if shot.video == VideoFlag::Expected {
        shot.video = VideoFlag::None;
    }
    save_shot(shots, shot).is_ok()
}

/// Bytes of everything below `path` (a file counts as itself).
fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| tree_size(&e.path()))
        .sum()
}

/// Delete the oldest rounds beyond the limits. `max_rounds == 0` and
/// `max_bytes == 0` mean unlimited. The round of `active` (the session
/// still being played) is never deleted and is not counted against
/// `max_rounds`; the newest `max_rounds` other rounds stay. Then the oldest
/// other rounds go until the folder is within `max_bytes`; if the active
/// round alone is over the cap, that is logged by the caller, not fixed.
/// With `videos_only`, those rounds lose only their clip files; the shot
/// data, CSV and metadata stay.
pub fn apply_retention(
    shots: &Path,
    max_rounds: u32,
    max_bytes: u64,
    active: Option<&str>,
    videos_only: bool,
) -> RetentionReport {
    let mut report = RetentionReport::default();
    if max_rounds == 0 && max_bytes == 0 {
        return report;
    }
    // Rounds, newest first, each with all its shots.
    let mut rounds: BTreeMap<String, Vec<StoredShot>> = BTreeMap::new();
    for shot in load_shots(shots) {
        rounds.entry(shot.session_key()).or_default().push(shot);
    }
    let mut ordered: Vec<(i64, String, Vec<StoredShot>)> = rounds
        .into_iter()
        .filter(|(key, _)| Some(key.as_str()) != active)
        .map(|(key, list)| {
            (
                list.iter().map(|s| s.created_at).max().unwrap_or(0),
                key,
                list,
            )
        })
        .collect();
    ordered.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut doomed: Vec<(String, Vec<StoredShot>)> = Vec::new();
    let mut kept: Vec<(String, Vec<StoredShot>)> = Vec::new();
    for (i, (_, key, list)) in ordered.into_iter().enumerate() {
        if max_rounds > 0 && i >= max_rounds as usize {
            doomed.push((key, list));
        } else {
            kept.push((key, list));
        }
    }
    if max_bytes > 0 {
        let mut total = tree_size(shots);
        let gone: u64 = doomed
            .iter()
            .map(|(_, list)| {
                if videos_only {
                    video_bytes(shots, list)
                } else {
                    round_bytes(shots, list)
                }
            })
            .sum();
        total = total.saturating_sub(gone);
        // Oldest kept rounds go first; `kept` is newest first.
        while total > max_bytes {
            let Some((key, list)) = kept.pop() else { break };
            let freed = if videos_only {
                video_bytes(shots, &list)
            } else {
                round_bytes(shots, &list)
            };
            total = total.saturating_sub(freed);
            doomed.push((key, list));
        }
    }
    for (_, mut list) in doomed {
        if videos_only {
            for shot in list.iter_mut() {
                if (shot.video_count() > 0 || shot.impact_zip.is_some())
                    && strip_videos(shots, shot)
                {
                    report.videos_removed += 1;
                    report.videos_stripped.push(shot.id.clone());
                }
            }
            continue;
        }
        let removed = delete_shots(shots, &list);
        if removed > 0 {
            report.rounds_removed += 1;
            report
                .shots_removed
                .extend(list.iter().map(|s| s.id.clone()));
        }
    }
    report
}

/// Bytes of the clip files (and impact zip) alone of these shots.
fn video_bytes(shots: &Path, list: &[StoredShot]) -> u64 {
    list.iter()
        .flat_map(|s| {
            [1, 2]
                .into_iter()
                .filter_map(|slot| shot_video_path(shots, s, slot))
                .chain(shot_impact_zip_path(shots, s))
        })
        .map(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
        .sum()
}

fn round_bytes(shots: &Path, list: &[StoredShot]) -> u64 {
    let size = |path: PathBuf| std::fs::metadata(path).map_or(0, |m| m.len());
    let mut csvs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut total = 0;
    for s in list {
        if s.grouped {
            // Clips, impact zip, overlay sidecar and metadata inside the session folder.
            total += [1, 2]
                .into_iter()
                .filter_map(|slot| shot_video_path(shots, s, slot))
                .chain(shot_impact_zip_path(shots, s))
                .map(size)
                .sum::<u64>()
                + size(crate::impact_overlay::side_car_path(shots, s))
                + size(s.meta_path(shots));
        } else {
            total += tree_size(&s.dir(shots));
        }
        if let Some(csv) = s.csv_path(shots) {
            csvs.insert(csv);
        }
    }
    total + csvs.into_iter().map(size).sum::<u64>()
}

/// A full shot with its estimated carry.
#[derive(Debug, Clone, PartialEq)]
pub struct LongHit {
    pub club: String,
    pub carry_yards: f64,
}

/// One line of the list of sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    /// See [`StoredShot::session_key`].
    pub id: String,
    /// When it started, for the user.
    pub label: String,
    pub shots: usize,
    pub videos: usize,
    /// Size of its shots and clips on disk.
    pub bytes: u64,
    /// The longest shots, longest first. Empty if there were only putts.
    pub longest: Vec<LongHit>,
    /// Where its files are.
    pub folder: PathBuf,
}

/// All sessions that have shots, newest first.
pub fn list_sessions(shots: &Path) -> Vec<SessionSummary> {
    let mut sessions: BTreeMap<String, Vec<StoredShot>> = BTreeMap::new();
    for shot in load_shots(shots) {
        sessions.entry(shot.session_key()).or_default().push(shot);
    }
    let mut out: Vec<(i64, SessionSummary)> = sessions
        .into_iter()
        .map(|(id, stored)| summarize(shots, id, &stored))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.id.cmp(&a.1.id)));
    out.into_iter().map(|(_, summary)| summary).collect()
}

/// `stored` is newest first and not empty. Also returns when it started.
fn summarize(shots: &Path, id: String, stored: &[StoredShot]) -> (i64, SessionSummary) {
    let size = |path: PathBuf| std::fs::metadata(path).map_or(0, |m| m.len());
    let mut longest: Vec<LongHit> = stored
        .iter()
        // Test shots fly with any club.
        .filter(|s| s.shot.club != "PT")
        .filter_map(|s| {
            let carry_yards =
                estimate_carry_yards(s.shot.ball_speed, s.shot.vla, s.shot.spin_rate)?;
            let club = s.shot.club.clone();
            Some(LongHit { club, carry_yards })
        })
        .collect();
    longest.sort_by(|a, b| b.carry_yards.total_cmp(&a.carry_yards));
    longest.truncate(LONGEST_HITS);

    let first = &stored[stored.len() - 1];
    let grouped = stored.iter().find(|s| s.grouped);
    let csvs: BTreeSet<PathBuf> = stored.iter().filter_map(|s| s.csv_path(shots)).collect();
    let files = stored.iter().flat_map(|s| {
        let clips = [1, 2].into_iter();
        let clips = clips.filter_map(|slot| shot_video_path(shots, s, slot));
        clips.chain(shot_impact_zip_path(shots, s)).chain([
            crate::impact_overlay::side_car_path(shots, s),
            s.meta_path(shots),
        ])
    });
    let summary = SessionSummary {
        label: if first.session.is_empty() {
            first.local_time().format("%Y-%m-%d (all day)").to_string()
        } else {
            first.local_time().format("%Y-%m-%d %H:%M").to_string()
        },
        shots: stored.len(),
        videos: stored.iter().map(StoredShot::video_count).sum(),
        bytes: files.chain(csvs).map(size).sum(),
        longest,
        folder: grouped.map_or_else(|| shots.to_path_buf(), |s| s.dir(shots)),
        id,
    };
    (first.created_at, summary)
}

/// Copy a freshly downloaded clip into the shot's folder as `angle_<n>.mp4`
/// (n = 1 or 2), after its id in a session folder. Returns the stored file
/// name.
///
/// `angle` names the slot the clip belongs to (`1` = Down-The-Line,
/// `2` = Impact Vision); `None` fills the first free slot. One shot's `9012`
/// swing video and `9002` Impact Vision clip carry the two angles; a clip
/// whose slot is already taken is ignored (`Ok(None)`), never overwritten.
///
/// `impact_frame` is the swing video's announced impact frame (the `9012`
/// `ShotFrame`): stored with the shot when the swing clip attaches, for the
/// compare view's alignment. `None` — no announcement, a putt, another
/// source — leaves the shot without one, and the compare keeps its
/// middle-frame estimate.
pub fn attach_shot_video(
    shots: &Path,
    stored: &mut StoredShot,
    clip_fps: u32,
    cache_clip: &Path,
    angle: Option<u8>,
    impact_frame: Option<u32>,
) -> Result<Option<String>, String> {
    if stored.angle1.is_some() && stored.angle2.is_some() {
        return Ok(None);
    }
    if !cache_clip.is_file() {
        return Err(format!("{} is not a file", cache_clip.display()));
    }
    let slot: u8 = match angle {
        Some(2) if stored.angle2.is_none() => 2,
        Some(1) if stored.angle1.is_none() => 1,
        None if stored.angle1.is_none() => 1,
        None if stored.angle2.is_none() => 2,
        _ => return Ok(None),
    };
    let dir = stored.dir(shots);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let ext = cache_clip
        .extension()
        .map(|e| {
            let clean: String = e
                .to_string_lossy()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            if clean.is_empty() {
                "mp4".to_string()
            } else {
                clean
            }
        })
        .unwrap_or_else(|| "mp4".to_string());
    let prefix = if stored.grouped {
        format!("{}_", stored.id)
    } else {
        String::new()
    };
    let file_name = format!("{prefix}angle_{slot}.{ext}");
    let dest_path = dir.join(&file_name);
    // Copy to a temp name and rename, so a still-growing file never carries
    // the final name (and is never offered as complete) mid-write.
    let temp_path = dir.join(format!("{file_name}.part"));
    std::fs::copy(cache_clip, &temp_path)
        .map_err(|e| format!("copy into {} failed: {e}", dir.display()))?;
    std::fs::rename(&temp_path, &dest_path)
        .map_err(|e| format!("rename into {} failed: {e}", dir.display()))?;
    let mut updated = stored.clone();
    // One value for both: that of the swing video, which the Impact Vision clip
    // must not replace, whichever comes first.
    if slot == 1 || updated.angle1.is_none() {
        updated.clip_fps = clip_fps.max(1);
    }
    // The second angle clip's own rate, kept beside it: a view that shows
    // that clip counts its frames with the rate it really has.
    if slot == 2 {
        updated.angle2_clip_fps = Some(clip_fps.max(1));
    }
    match slot {
        1 => updated.angle1 = Some(file_name.clone()),
        _ => updated.angle2 = Some(file_name.clone()),
    }
    // The swing clip's announced impact frame, when it has one: the compare
    // view lines the shots up at it. The Impact Vision clip's impact rests
    // on its own assumption, never on this.
    if slot == 1 {
        updated.swing_impact_frame = impact_frame;
    }
    if let Err(e) = save_shot(shots, &updated) {
        let _ = std::fs::remove_file(&dest_path);
        let _ = std::fs::remove_file(&temp_path);
        return Err(e);
    }
    *stored = updated;
    Ok(Some(file_name))
}

/// Ensure a clip file name stored in `meta.json` is a single normal path
/// component (no separators, `..`, or drive prefixes).
fn is_safe_clip_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// Copy a shot's impact data zip into the shot's folder as `impact.zip`
/// (or `<shot-id>_impact.zip` in a session folder), atomically via `.part`.
/// Returns the stored file name, or `Ok(None)` if one is already attached.
/// The `.part` file is removed on every failure path: nothing of a failed
/// attach is left in `shots/`.
pub fn attach_shot_impact_zip(
    shots: &Path,
    stored: &mut StoredShot,
    cache_zip: &Path,
) -> Result<Option<String>, String> {
    if stored.impact_zip.is_some() {
        return Ok(None);
    }
    if !cache_zip.is_file() {
        return Err(format!("{} is not a file", cache_zip.display()));
    }
    let dir = stored.dir(shots);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let file_name = if stored.grouped {
        format!("{}_impact.zip", stored.id)
    } else {
        "impact.zip".to_string()
    };
    let dest_path = dir.join(&file_name);
    let temp_path = dir.join(format!("{file_name}.part"));
    let copied = std::fs::copy(cache_zip, &temp_path);
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("copy into {} failed: {e}", dir.display()));
    }
    if let Err(e) = std::fs::rename(&temp_path, &dest_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("rename into {} failed: {e}", dir.display()));
    }
    let mut updated = stored.clone();
    updated.impact_zip = Some(file_name.clone());
    if let Err(e) = save_shot(shots, &updated) {
        let _ = std::fs::remove_file(&dest_path);
        let _ = std::fs::remove_file(&temp_path);
        return Err(e);
    }
    *stored = updated;
    Ok(Some(file_name))
}

/// Resolve the local path of one attached angle clip.
pub fn shot_video_path(shots: &Path, stored: &StoredShot, slot: u8) -> Option<PathBuf> {
    let name = match slot {
        1 => stored.angle1.as_deref()?,
        2 => stored.angle2.as_deref()?,
        _ => return None,
    };
    if !is_safe_clip_name(name) {
        return None;
    }
    let path = stored.dir(shots).join(name);
    path.is_file().then_some(path)
}

/// Resolve the local path of the shot's saved impact zip, if present.
pub fn shot_impact_zip_path(shots: &Path, stored: &StoredShot) -> Option<PathBuf> {
    let name = stored.impact_zip.as_deref()?;
    if !is_safe_clip_name(name) {
        return None;
    }
    let path = stored.dir(shots).join(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_shot(number: i32, secs: u64) -> StoredShot {
        let at = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs);
        StoredShot::new(
            new_shot_id(number, at),
            at,
            ShotRecord {
                shot_number: number,
                result: "Good".into(),
                club: "Driver".into(),
                smash_factor: 1.48,
                club_speed: 110.5,
                ball_speed: 163.2,
                spin_axis: -4.5,
                spin_rate: 2650.0,
                hla: 1.2,
                vla: 13.5,
                back_spin: 2640.0,
                side_spin: 208.0,
                attack_angle: None,
                club_path: None,
                ..Default::default()
            },
        )
    }

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_shots_dir(tag: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("shot-store-test-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).expect("temp dir");
        (temp_guard, dir)
    }

    /// One round of `count` shots with a clip of `clip_bytes` each, starting
    /// at day `day` (so rounds order by day).
    fn make_round(shots: &Path, tmp: &Path, day: u64, count: i32, clip_bytes: usize) -> String {
        let session = format!("session-2026010{day}-100000");
        let clip = tmp.join(format!("clip-{day}.mp4"));
        std::fs::write(&clip, vec![7u8; clip_bytes]).unwrap();
        for n in 1..=count {
            let mut shot = sample_shot(n, 86_400 * day + n as u64).in_session(&session, true);
            save_shot(shots, &shot).unwrap();
            append_session_csv(
                &session_csv_path(shots, &session, true),
                std::slice::from_ref(&shot.shot),
            )
            .unwrap();
            attach_shot_video(shots, &mut shot, 30, &clip, None, None).unwrap();
        }
        session
    }

    fn sessions_left(shots: &Path) -> Vec<String> {
        let mut keys: Vec<String> = load_shots(shots).iter().map(|s| s.session_key()).collect();
        keys.sort();
        keys.dedup();
        keys
    }

    #[test]
    fn dont_keep_videos_removes_clips_but_keeps_the_shots() {
        let (_keep, dir) = temp_shots_dir("retention-videos");
        let shots = shots_dir(&dir);
        let a = make_round(&shots, &dir, 1, 2, 100);
        let b = make_round(&shots, &dir, 2, 1, 100);
        // Plays before the cleanup.
        let before = load_shots(&shots);
        assert!(before.iter().all(|s| s.clip_available(&shots, 1)));
        // The round in progress is spared.
        assert_eq!(remove_all_videos(&shots, Some(&b)), 2);
        assert!(load_shots(&shots)
            .iter()
            .filter(|s| s.session == b)
            .all(|s| s.clip_available(&shots, 1)));
        assert_eq!(remove_all_videos(&shots, None), 1);
        let after = load_shots(&shots);
        assert_eq!(after.len(), 3);
        assert!(after.iter().all(|s| s.video_count() == 0));
        assert!(!std::fs::read_dir(shots.join(&a))
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "mp4")));
        assert!(session_csv_path(&shots, &a, true).is_file());
    }

    #[test]
    fn max_saved_rounds_keeps_the_newest_and_the_active_round() {
        let (_keep, dir) = temp_shots_dir("retention-rounds");
        let shots = shots_dir(&dir);
        let rounds: Vec<String> = (1..=5)
            .map(|d| make_round(&shots, &dir, d, 1, 10))
            .collect();
        // Day 5 is the active round; keep the newest two others.
        let report = apply_retention(&shots, 2, 0, Some(&rounds[4]), false);
        assert_eq!(report.rounds_removed, 2);
        assert_eq!(
            sessions_left(&shots),
            vec![rounds[2].clone(), rounds[3].clone(), rounds[4].clone()]
        );
        assert!(!shots.join(&rounds[0]).exists());
        // Unlimited changes nothing.
        assert!(apply_retention(&shots, 0, 0, None, false).is_empty());
        assert_eq!(sessions_left(&shots).len(), 3);
    }

    #[test]
    fn max_storage_removes_oldest_rounds_until_it_fits() {
        let (_keep, dir) = temp_shots_dir("retention-size");
        let shots = shots_dir(&dir);
        let rounds: Vec<String> = (1..=4)
            .map(|d| make_round(&shots, &dir, d, 1, 400_000))
            .collect();
        let one = round_bytes(&shots, &load_shots(&shots)[..1]);
        assert!(one > 400_000);
        // Room for a bit over two rounds; the clip files in `dir` are outside.
        let cap = one * 5 / 2;
        let report = apply_retention(&shots, 0, cap, Some(&rounds[3]), false);
        assert_eq!(report.rounds_removed, 2);
        assert!(tree_size(&shots) <= cap);
        assert_eq!(
            sessions_left(&shots),
            vec![rounds[2].clone(), rounds[3].clone()]
        );
        // A cap smaller than the active round alone never deletes it.
        apply_retention(&shots, 0, 1, Some(&rounds[3]), false);
        assert_eq!(sessions_left(&shots), vec![rounds[3].clone()]);
    }

    fn assert_round_kept_without_clips(shots: &Path, session: &str) {
        let list: Vec<StoredShot> = load_shots(shots)
            .into_iter()
            .filter(|s| s.session == session)
            .collect();
        assert!(!list.is_empty());
        assert!(list.iter().all(|s| s.video_count() == 0));
        assert!(session_csv_path(shots, session, true).is_file());
        assert!(!std::fs::read_dir(shots.join(session))
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "mp4")));
    }

    #[test]
    fn videos_only_max_saved_rounds_keeps_shot_data() {
        let (_keep, dir) = temp_shots_dir("retention-rounds-videos");
        let shots = shots_dir(&dir);
        let rounds: Vec<String> = (1..=4)
            .map(|d| make_round(&shots, &dir, d, 2, 10))
            .collect();
        let report = apply_retention(&shots, 1, 0, Some(&rounds[3]), true);
        assert_eq!(report.rounds_removed, 0);
        assert_eq!(report.videos_removed, 4);
        assert_eq!(sessions_left(&shots).len(), 4);
        assert_round_kept_without_clips(&shots, &rounds[0]);
        assert_round_kept_without_clips(&shots, &rounds[1]);
        for r in &rounds[2..] {
            assert!(load_shots(&shots)
                .iter()
                .filter(|s| &s.session == r)
                .all(|s| s.clip_available(&shots, 1)));
        }
    }

    #[test]
    fn videos_only_max_storage_keeps_shot_data() {
        let (_keep, dir) = temp_shots_dir("retention-size-videos");
        let shots = shots_dir(&dir);
        let rounds: Vec<String> = (1..=4)
            .map(|d| make_round(&shots, &dir, d, 1, 400_000))
            .collect();
        let one = round_bytes(&shots, &load_shots(&shots)[..1]);
        let cap = one * 5 / 2;
        let report = apply_retention(&shots, 0, cap, Some(&rounds[3]), true);
        assert_eq!(report.rounds_removed, 0);
        assert_eq!(report.videos_removed, 2);
        assert!(tree_size(&shots) <= cap);
        assert_eq!(sessions_left(&shots).len(), 4);
        assert_round_kept_without_clips(&shots, &rounds[0]);
        assert_round_kept_without_clips(&shots, &rounds[1]);
        assert!(load_shots(&shots)
            .iter()
            .filter(|s| s.session == rounds[2])
            .all(|s| s.clip_available(&shots, 1)));
    }

    #[test]
    fn retention_survives_a_missing_folder() {
        let (_keep, dir) = temp_shots_dir("retention-missing");
        let shots = shots_dir(&dir);
        assert!(apply_retention(&shots, 1, 1, None, false).is_empty());
        assert_eq!(remove_all_videos(&shots, None), 0);
    }

    const SESSION: &str = "session-20261215-170151";

    #[test]
    fn grouped_session_keeps_everything_in_one_folder() {
        let (_keep, dir) = temp_shots_dir("grouped");
        let shots = shots_dir(&dir);
        let clip = dir.join("clip.mp4");
        std::fs::write(&clip, b"0123456789").unwrap();

        let mut drive = sample_shot(1, 0).in_session(SESSION, true);
        let mut putt = sample_shot(2, 60).in_session(SESSION, true);
        putt.shot.club = "PT".into();
        for shot in [&mut drive, &mut putt] {
            save_shot(&shots, shot).unwrap();
            let csv = session_csv_path(&shots, SESSION, true);
            append_session_csv(&csv, std::slice::from_ref(&shot.shot)).unwrap();
            let name = attach_shot_video(&shots, shot, 30, &clip, None, None).unwrap();
            assert_eq!(name, Some(format!("{}_angle_1.mp4", shot.id)));
        }
        let legacy = sample_shot(9, 86_400 * 3);
        save_shot(&shots, &legacy).unwrap();

        // Exactly one folder, with the CSV and two files per shot.
        let folder = shots.join(SESSION);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 5);
        let csv = std::fs::read_to_string(folder.join(SESSION_CSV_FILE)).unwrap();
        assert_eq!(
            csv,
            format_shots_csv(&[drive.shot.clone(), putt.shot.clone()])
        );

        let loaded = load_shots(&shots);
        assert_eq!(loaded, [legacy.clone(), putt.clone(), drive.clone()]);
        let path = shot_video_path(&shots, &loaded[1], 1).expect("clip resolves");
        assert_eq!(path.parent(), Some(folder.as_path()));

        let sessions = list_sessions(&shots);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, legacy.session_key());
        let s = &sessions[1];
        assert_eq!((s.id.as_str(), s.shots, s.videos), (SESSION, 2, 2));
        assert_eq!(s.longest.len(), 1, "a putt is no long hit");
        assert_eq!(s.longest[0].club, "Driver");
        assert_eq!(s.folder, folder);
        let on_disk: u64 = std::fs::read_dir(&folder)
            .unwrap()
            .map(|f| f.unwrap().metadata().unwrap().len())
            .sum();
        assert_eq!(s.bytes, on_disk);

        // The folder goes with its last shot, and only then.
        assert_eq!(delete_shots(&shots, &[drive]), 1);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
        assert_eq!(delete_shots(&shots, &[putt]), 1);
        assert!(!folder.exists());
        assert_eq!(load_shots(&shots), [legacy]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn separate_shots_remember_their_session() {
        let (_keep, dir) = temp_shots_dir("separate");
        let shots = shots_dir(&dir);
        let a = sample_shot(1, 0).in_session(SESSION, false);
        let b = sample_shot(2, 5).in_session(SESSION, true);
        for shot in [&a, &b] {
            save_shot(&shots, shot).unwrap();
            let csv = shot.csv_path(&shots).unwrap();
            append_session_csv(&csv, std::slice::from_ref(&shot.shot)).unwrap();
        }
        assert!(shots.join(&a.id).join(SHOT_META_FILE).is_file());
        assert!(shots.join(format!("{SESSION}.csv")).is_file());
        let sessions = list_sessions(&shots);
        assert_eq!(sessions.len(), 1, "one session whatever the layout");
        assert_eq!(sessions[0].shots, 2);
        assert_eq!(delete_shots(&shots, &[a, b]), 2);
        assert_eq!(std::fs::read_dir(&shots).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_csv_row_is_replaced_in_place() {
        let (_keep, dir) = temp_shots_dir("csv-row");
        let csv = dir.join("shots.csv");
        // The row of shot 1 is also the end of the one of shot 11.
        let shots = [11, 1, 2].map(|n| sample_shot(n, 0).shot);
        append_session_csv(&csv, &shots).unwrap();
        let mut new = shots[1].clone();
        new.attack_angle = Some(-4.5);
        assert_eq!(replace_session_csv_row(&csv, &shots[1], &new), Ok(true));
        let expected = format_shots_csv(&[shots[0].clone(), new.clone(), shots[2].clone()]);
        assert_eq!(std::fs::read_to_string(&csv).unwrap(), expected);
        assert_eq!(replace_session_csv_row(&csv, &shots[1], &new), Ok(false));
        std::fs::remove_file(&csv).unwrap();
        assert!(replace_session_csv_row(&csv, &new, &shots[1]).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn foreign_session_names_never_become_paths() {
        assert!(is_session_name(SESSION));
        for name in [
            "",
            "session-/../..",
            "shot-1",
            "../session-1",
            "session-a b",
        ] {
            assert!(!is_session_name(name), "{name}");
            assert_eq!(
                sample_shot(1, 0)
                    .in_session(name, false)
                    .csv_path(Path::new("x")),
                None
            );
        }
    }

    #[test]
    fn shot_ids_are_filesystem_safe() {
        let at = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123);
        let id = new_shot_id(7, at);
        let time = DateTime::<Local>::from(at).format("%Y%m%d-%H%M%S");
        assert_eq!(id, format!("shot-{time}-7"));
        assert!(id.starts_with("shot-202311"), "{id}");
        assert!(!id.contains('/') && !id.contains('\\') && !id.contains(".."));

        assert_eq!(sanitize_shot_id("../../etc/passwd"), "_.._etc_passwd");
        // No separator can survive, and the result is never a bare traversal.
        assert!(!sanitize_shot_id("../../etc/passwd").contains('/'));
        assert_eq!(sanitize_shot_id("..."), "shot");
        assert_eq!(sanitize_shot_id(""), "shot");
        assert_eq!(sanitize_shot_id("a b\tc"), "a_b_c");
        // Negative shot numbers clamp instead of leaking a '-' prefix only.
        let neg = new_shot_id(-3, at);
        assert!(neg.ends_with("-0"));
    }

    #[test]
    fn shots_dir_lives_under_the_data_dir() {
        assert_eq!(shots_dir(Path::new("/data")), PathBuf::from("/data/shots"));
        assert_eq!(
            shot_dir(Path::new("/data/shots"), "shot-1"),
            PathBuf::from("/data/shots/shot-1")
        );
    }

    #[test]
    fn save_and_load_roundtrip_newest_first() {
        let (_keep, dir) = temp_shots_dir("roundtrip");
        let shots = shots_dir(&dir);

        let older = sample_shot(1, 10);
        let newer = sample_shot(2, 900);
        save_shot(&shots, &older).expect("save older");
        save_shot(&shots, &newer).expect("save newer");

        let loaded = load_shots(&shots);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, newer.id, "newest first");
        assert_eq!(loaded[1].id, older.id);
        assert_eq!(loaded[0].shot, newer.shot);
        assert!((loaded[0].shot.ball_speed - 163.2).abs() < f64::EPSILON);
        assert_eq!(loaded[0].clip_fps, DEFAULT_CLIP_FPS);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The measured flight path is stored with the shot and comes back; a
    /// shot without one writes no key at all, and a file from before the key
    /// existed loads as "no measured path" — old shots and other monitors
    /// read exactly as before.
    #[test]
    fn the_measured_flight_path_is_stored_and_old_files_load_without_it() {
        let (_keep, dir) = temp_shots_dir("flight-path");
        let shots = shots_dir(&dir);

        let mut with_path = sample_shot(1, 10);
        with_path.shot.flight_path = Some(crate::flight_path::FlightPath {
            x: [0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            y: [0.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            z: [2.35, 20.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            duration_secs: 1.375,
        });
        let without = sample_shot(2, 900);
        save_shot(&shots, &with_path).expect("save with path");
        save_shot(&shots, &without).expect("save without");

        let loaded = load_shots(&shots);
        assert_eq!(loaded.len(), 2);
        // Newest first: the shot without a path is the newer one.
        assert_eq!(loaded[0].shot.flight_path, None);
        assert_eq!(loaded[1].shot.flight_path, with_path.shot.flight_path);

        // The file of a shot without a path carries no key; the one with it
        // carries the full path.
        let plain_json =
            std::fs::read_to_string(shots.join(&without.id).join(SHOT_META_FILE)).unwrap();
        assert!(!plain_json.contains("flight_path"), "{plain_json}");
        let path_json =
            std::fs::read_to_string(shots.join(&with_path.id).join(SHOT_META_FILE)).unwrap();
        assert!(path_json.contains("\"flight_path\""), "{path_json}");

        // A hand-written file from before the key existed: it loads, and the
        // shot reads as having no measured path.
        let legacy_dir = shots.join("shot-20200101-000000-3");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy = serde_json::json!({
            "id": "shot-20200101-000000-3",
            "created_at": 1_577_836_800_i64,
            "shot": {
                "shot_number": 3,
                "result": "Good",
                "club": "7I",
                "smash_factor": 1.2,
                "club_speed": 90.0,
                "ball_speed": 108.0,
                "spin_axis": 5.0,
                "spin_rate": 2900.0,
                "hla": -1.0,
                "vla": 15.0,
                "back_spin": 2890.0,
                "side_spin": 253.0,
            },
            "clip_fps": 40,
            "angle1": null,
            "angle2": null,
            "session": "",
            "video": "none",
        });
        std::fs::write(
            legacy_dir.join(SHOT_META_FILE),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();
        let all = load_shots(&shots);
        let legacy = all
            .iter()
            .find(|s| s.id == "shot-20200101-000000-3")
            .expect("the old file loads");
        assert_eq!(legacy.shot.flight_path, None);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_shots_skips_corrupt_entries() {
        let (_keep, dir) = temp_shots_dir("corrupt");
        let shots = shots_dir(&dir);
        let good = sample_shot(5, 42);
        save_shot(&shots, &good).expect("save");

        // A directory without meta.json and one with broken JSON are ignored.
        std::fs::create_dir_all(shots.join("no-meta")).ok();
        std::fs::create_dir_all(shots.join("broken")).ok();
        std::fs::write(shots.join("broken").join(SHOT_META_FILE), "{not json").ok();
        // A meta.json whose id disagrees with the folder name is ignored too.
        std::fs::create_dir_all(shots.join("mismatch")).ok();
        let wrong = StoredShot {
            id: "some-other-id".into(),
            ..sample_shot(6, 43)
        };
        std::fs::write(
            shots.join("mismatch").join(SHOT_META_FILE),
            serde_json::to_string(&wrong).unwrap(),
        )
        .ok();

        let loaded = load_shots(&shots);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, good.id);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn attach_video_fills_angle_slots_in_order() {
        let (_keep, dir) = temp_shots_dir("attach");
        let shots = shots_dir(&dir);
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).ok();

        let mut stored = sample_shot(9, 5);
        save_shot(&shots, &stored).expect("save");

        let clip1 = cache.join("SWING_A.mp4");
        std::fs::write(&clip1, b"fake-clip-one").unwrap();
        let name1 = attach_shot_video(&shots, &mut stored, 30, &clip1, Some(1), None)
            .expect("attach 1")
            .expect("some name");
        assert_eq!(name1, "angle_1.mp4");
        assert_eq!(stored.angle1.as_deref(), Some("angle_1.mp4"));
        assert_eq!(stored.clip_fps, 30);

        let clip2 = cache.join("SWING_B.mp4");
        std::fs::write(&clip2, b"fake-clip-two").unwrap();
        let name2 = attach_shot_video(&shots, &mut stored, 30, &clip2, Some(2), None)
            .expect("attach 2")
            .expect("some name");
        assert_eq!(name2, "angle_2.mp4");

        // A third clip is ignored (two angles max per shot).
        let clip3 = cache.join("SWING_C.mp4");
        std::fs::write(&clip3, b"fake-clip-three").unwrap();
        assert!(
            attach_shot_video(&shots, &mut stored, 30, &clip3, None, None)
                .expect("attach 3")
                .is_none()
        );
        assert_eq!(stored.video_count(), 2);

        // Both clips exist on disk inside the shot folder and resolve.
        let p1 = shot_video_path(&shots, &stored, 1).expect("angle 1 path");
        let p2 = shot_video_path(&shots, &stored, 2).expect("angle 2 path");
        assert_eq!(std::fs::read(&p1).unwrap(), b"fake-clip-one");
        assert_eq!(std::fs::read(&p2).unwrap(), b"fake-clip-two");
        assert!(shot_video_path(&shots, &stored, 3).is_none());

        // The persisted meta.json carries the attachments.
        let reloaded = load_shots(&shots);
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0], stored);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The Impact clip (angle 2) may arrive before the swing clip (angle 1):
    /// each still lands in its own slot, and a clip never overwrites one.
    #[test]
    fn attach_video_honours_the_angle_slot_even_when_it_arrives_first() {
        let (_keep, dir) = temp_shots_dir("attach-reversed");
        let shots = shots_dir(&dir);

        let mut stored = sample_shot(10, 5);
        save_shot(&shots, &stored).expect("save");

        let impact = dir.join("RIFF_x_impact.mp4");
        std::fs::write(&impact, b"impact").unwrap();
        let name = attach_shot_video(&shots, &mut stored, 3, &impact, Some(2), None)
            .expect("attach impact")
            .expect("some name");
        assert_eq!(name, "angle_2.mp4");
        assert_eq!(stored.angle1, None, "angle 1 still free");

        let swing = dir.join("RIFF_x.mp4");
        std::fs::write(&swing, b"swing").unwrap();
        let name = attach_shot_video(&shots, &mut stored, 40, &swing, Some(1), None)
            .expect("attach swing")
            .expect("some name");
        assert_eq!(name, "angle_1.mp4");

        assert_eq!(stored.clip_fps, 40, "the rate of the swing video");

        // A duplicate swing clip is ignored, not written over angle 1.
        assert!(
            attach_shot_video(&shots, &mut stored, 40, &swing, Some(1), None)
                .expect("attach dup")
                .is_none()
        );
        assert_eq!(
            std::fs::read(shot_video_path(&shots, &stored, 1).unwrap()).unwrap(),
            b"swing"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A second swing video must not take the place of the Impact Vision clip
    /// that is still being made, and that clip keeps the swing's frame rate.
    #[test]
    fn a_duplicate_swing_video_leaves_the_impact_slot_free() {
        let (_keep, dir) = temp_shots_dir("attach-duplicate");
        let shots = shots_dir(&dir);
        let mut stored = sample_shot(12, 5);
        save_shot(&shots, &stored).expect("save");
        let clip = dir.join("RIFF_x.mp4");
        std::fs::write(&clip, b"clip").unwrap();
        let mut attach =
            |fps, angle| attach_shot_video(&shots, &mut stored, fps, &clip, angle, None);

        assert!(attach(40, Some(1)).unwrap().is_some());
        assert!(attach(40, Some(1)).unwrap().is_none());
        assert_eq!(attach(3, Some(2)).unwrap().as_deref(), Some("angle_2.mp4"));
        assert_eq!(stored.clip_fps, 40);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The Impact Vision clip keeps its own frame rate beside the swing's:
    /// a view that shows it counts frames at the rate it really has. It
    /// survives the round trip through the file; an older shot that never
    /// saved one reads as none, and the shot's one rate stands in for it.
    #[test]
    fn the_second_clip_keeps_its_own_frame_rate() {
        let (_keep, dir) = temp_shots_dir("attach-own-fps");
        let shots = shots_dir(&dir);
        let mut stored = sample_shot(11, 5);
        save_shot(&shots, &stored).expect("save");
        let clip = dir.join("RIFF_x.mp4");
        std::fs::write(&clip, b"clip").unwrap();
        assert_eq!(stored.angle2_clip_fps, None, "a fresh shot has none");
        let mut attach =
            |fps, angle| attach_shot_video(&shots, &mut stored, fps, &clip, angle, None);

        assert!(attach(40, Some(1)).unwrap().is_some());
        assert!(attach(3, Some(2)).unwrap().is_some());
        assert_eq!(stored.clip_fps, 40, "the swing's rate stays the shot's");
        assert_eq!(stored.angle2_clip_fps, Some(3), "the impact's own rate");

        let loaded = load_shots(&shots)
            .into_iter()
            .find(|s| s.id == stored.id)
            .expect("loaded");
        assert_eq!(loaded.angle2_clip_fps, Some(3), "it survives the file");
        let mut json = serde_json::to_value(&loaded).unwrap();
        json.as_object_mut().unwrap().remove("angle2_clip_fps");
        let old: StoredShot = serde_json::from_value(json).unwrap();
        assert_eq!(old.angle2_clip_fps, None, "an older file reads as none");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn attach_video_rejects_missing_clips() {
        let (_keep, dir) = temp_shots_dir("attach-missing");
        let shots = shots_dir(&dir);
        let mut stored = sample_shot(11, 1);
        save_shot(&shots, &stored).expect("save");
        let err = attach_shot_video(
            &shots,
            &mut stored,
            15,
            Path::new("/nonexistent/x.mp4"),
            None,
            None,
        )
        .expect_err("must fail");
        assert!(err.contains("not a file"), "{err}");
        assert!(stored.angle1.is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The swing clip's announced impact frame is stored with the shot and
    /// survives the round trip through the file; the Impact Vision slot
    /// never takes one, a clip announced without one leaves the shot without
    /// it, and a file from before the key existed reads as none.
    #[test]
    fn the_swing_clip_stores_its_announced_impact_frame() {
        let (_keep, dir) = temp_shots_dir("impact-frame");
        let shots = shots_dir(&dir);
        let mut stored = sample_shot(13, 5);
        save_shot(&shots, &stored).expect("save");
        assert_eq!(stored.swing_impact_frame, None, "a fresh shot has none");

        // The swing clip (slot 1) with its announced frame.
        let swing = dir.join("RIFF_x.mp4");
        std::fs::write(&swing, b"swing").unwrap();
        assert!(
            attach_shot_video(&shots, &mut stored, 40, &swing, Some(1), Some(121))
                .unwrap()
                .is_some()
        );
        assert_eq!(stored.swing_impact_frame, Some(121));

        // It survives the file.
        let loaded = load_shots(&shots)
            .into_iter()
            .find(|s| s.id == stored.id)
            .expect("loaded");
        assert_eq!(loaded.swing_impact_frame, Some(121));

        // A file from before the key existed reads as none.
        let mut json = serde_json::to_value(&loaded).unwrap();
        json.as_object_mut().unwrap().remove("swing_impact_frame");
        let old: StoredShot = serde_json::from_value(json).unwrap();
        assert_eq!(old.swing_impact_frame, None, "an older file reads as none");
        std::fs::remove_dir_all(&dir).ok();

        // Another shot: the Impact Vision slot never takes an announced
        // frame, and a swing clip announced without one leaves none.
        let (_keep2, dir2) = temp_shots_dir("impact-frame-none");
        let shots2 = shots_dir(&dir2);
        let mut stored2 = sample_shot(14, 5);
        save_shot(&shots2, &stored2).expect("save");
        let impact = dir2.join("RIFF_x_impact.mp4");
        std::fs::write(&impact, b"impact").unwrap();
        assert!(
            attach_shot_video(&shots2, &mut stored2, 3, &impact, Some(2), Some(7))
                .unwrap()
                .is_some()
        );
        assert_eq!(stored2.swing_impact_frame, None, "slot 2 takes no frame");
        let swing2 = dir2.join("RIFF_y.mp4");
        std::fs::write(&swing2, b"swing").unwrap();
        assert!(
            attach_shot_video(&shots2, &mut stored2, 40, &swing2, Some(1), None)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            stored2.swing_impact_frame, None,
            "no announcement, no frame"
        );
        std::fs::remove_dir_all(&dir2).ok();
    }

    #[test]
    fn ordering_ties_break_on_id() {
        let mut shots = vec![
            StoredShot {
                id: "shot-5".into(),
                created_at: 100,
                ..sample_shot(1, 0)
            },
            StoredShot {
                id: "shot-9".into(),
                created_at: 100,
                ..sample_shot(2, 0)
            },
            StoredShot {
                id: "shot-1".into(),
                created_at: 50,
                ..sample_shot(3, 0)
            },
        ];
        sort_shots_newest_first(&mut shots);
        let ids: Vec<&str> = shots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["shot-9", "shot-5", "shot-1"]);
    }

    #[test]
    fn shot_id_number_round_trips() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123);
        let id = new_shot_id(7, at);
        assert!(id_carries_number(&id, 7));
        assert!(!id_carries_number(&id, 8));
        // A collision suffix does not change the number the id carries.
        assert!(id_carries_number(&format!("{id}-1"), 7));
    }

    #[test]
    fn impact_zip_and_overlay_delete_strip_and_bytes_grouped_and_ungrouped() {
        for grouped in [true, false] {
            let (_keep, dir) = temp_shots_dir(if grouped {
                "zip-grouped"
            } else {
                "zip-ungrouped"
            });
            let shots = shots_dir(&dir);
            let mut stored = sample_shot(1, 0).in_session("session-20261222-120000", grouped);
            save_shot(&shots, &stored).expect("save");

            let clip_src = dir.join("src.mp4");
            std::fs::write(&clip_src, vec![1u8; 100]).unwrap();
            let zip_src = dir.join("src.zip");
            std::fs::write(&zip_src, vec![2u8; 250]).unwrap();

            attach_shot_video(&shots, &mut stored, 30, &clip_src, Some(1), None)
                .unwrap()
                .expect("clip attached");
            let zip_name = attach_shot_impact_zip(&shots, &mut stored, &zip_src)
                .unwrap()
                .expect("zip attached");
            if grouped {
                assert_eq!(zip_name, format!("{}_impact.zip", stored.id));
            } else {
                assert_eq!(zip_name, "impact.zip");
            }
            let zip_path = shot_impact_zip_path(&shots, &stored).expect("zip path exists");
            assert!(zip_path.is_file());

            // Saving again does not overwrite.
            assert_eq!(
                attach_shot_impact_zip(&shots, &mut stored, &zip_src).unwrap(),
                None
            );

            // Overlay sidecar (impact.json / <id>_impact.json).
            let overlay = crate::impact_overlay::ImpactOverlay::default();
            crate::impact_overlay::save(&shots, &stored, &overlay).expect("overlay save");
            let overlay_path = crate::impact_overlay::side_car_path(&shots, &stored);
            assert!(overlay_path.is_file());
            let overlay_len = std::fs::metadata(&overlay_path).unwrap().len();

            // Accounting includes clip + zip (+ overlay for round_bytes and session summary).
            assert_eq!(
                video_bytes(&shots, std::slice::from_ref(&stored)),
                100 + 250
            );
            let meta_len = std::fs::metadata(stored.meta_path(&shots)).unwrap().len();
            let rb = round_bytes(&shots, std::slice::from_ref(&stored));
            assert_eq!(rb, 100 + 250 + overlay_len + meta_len);

            let sessions = list_sessions(&shots);
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].bytes, 100 + 250 + overlay_len + meta_len);

            // Strip videos removes both clip and impact.zip, keeps metadata.
            assert_eq!(remove_all_videos(&shots, None), 1);
            let reloaded = load_shots(&shots).into_iter().next().unwrap();
            assert!(reloaded.angle1.is_none());
            assert!(reloaded.impact_zip.is_none());
            assert!(!zip_path.exists());

            // Full delete removes overlay sidecar and zip too.
            let mut stored2 = sample_shot(2, 10).in_session("session-20261222-120000", grouped);
            save_shot(&shots, &stored2).expect("save2");
            let zip2 = attach_shot_impact_zip(&shots, &mut stored2, &zip_src)
                .unwrap()
                .expect("zip2");
            let zip2_path = stored2.dir(&shots).join(&zip2);
            crate::impact_overlay::save(&shots, &stored2, &overlay).expect("overlay2");
            let overlay2_path = crate::impact_overlay::side_car_path(&shots, &stored2);
            assert!(zip2_path.is_file() && overlay2_path.is_file());
            assert_eq!(delete_shots(&shots, &[stored2]), 1);
            assert!(!zip2_path.exists());
            assert!(!overlay2_path.exists());
        }
    }

    /// A file saved before `details` existed carries no such key and loads
    /// as `None`; the record round-trips through the shot JSON; and neither
    /// spelling carries the identifiers the zip's JSON also holds.
    #[test]
    fn details_default_for_old_files_and_round_trip_clean() {
        let mut shot = StoredShot::new(
            "s1".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        // The old-file shape: no `details` key at all.
        let old_json = serde_json::to_string(&shot).unwrap();
        assert!(!old_json.contains("details"), "{old_json}");
        let loaded: StoredShot = serde_json::from_str(&old_json).unwrap();
        assert_eq!(loaded.details, None);
        // The record round-trips, and the identifiers stay out.
        shot.details = Some(crate::shot_details::ShotDetails {
            timing: Some(crate::shot_details::DetailsTiming {
                gs_impact_frame: Some(9.5),
                ..Default::default()
            }),
            ..Default::default()
        });
        let json = serde_json::to_string(&shot).unwrap();
        assert!(json.contains("\"details\""), "{json}");
        assert!(!json.contains("deviceId"), "{json}");
        assert!(!json.contains("deviceSerial"), "{json}");
        let back: StoredShot = serde_json::from_str(&json).unwrap();
        assert_eq!(back.details, shot.details);
    }
}
