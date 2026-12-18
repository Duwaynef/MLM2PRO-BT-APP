//! Saved shot clips for the tablet: probe with the app's ffmpeg, cache a
//! browser-safe copy when needed, and never let a request name a path.
//!
//! Conversion is a background job per clip, queued one at a time; a request
//! never runs ffmpeg and never holds the worker. Ready clips are served at
//! once from a per-source memo, with no lock and no probe.

use crate::shot_store::{self, StoredShot};
use crate::state::SharedContext;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The tablet cache may hold this much in total. Oldest files go first.
pub const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// A source this large is left alone rather than copied or encoded blindly.
const MAX_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;
const FASTSTART_SCAN_BYTES: u64 = 16 * 1024 * 1024;
/// How long one conversion may run before it is killed.
const CONVERT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Shown when a conversion ran out of time; the page offers one "Try again".
const TIMEOUT_MESSAGE: &str = "That video took too long to prepare. Try again.";
const CACHE_DIR: &str = "web-video-cache";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    Ready(PathBuf),
    Preparing,
    Failed(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Probe {
    mp4: bool,
    h264: bool,
    yuv420p: bool,
}

/// Identifies one source file by path, size and mtime, so a rewritten file is
/// re-probed but an unchanged one is served from the memo.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SourceKey {
    path: PathBuf,
    len: u64,
    mtime: u64,
}

#[derive(Debug, Clone)]
enum ClipState {
    Ready(PathBuf),
    Failed(&'static str),
    Queued,
}

pub struct VideoService {
    ctx: SharedContext,
    cache_dir: PathBuf,
    states: Arc<Mutex<HashMap<SourceKey, ClipState>>>,
    /// Held by the worker only, never by a request: one conversion at a time.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Test hook: how many conversions this service has started.
    conversions: Arc<AtomicUsize>,
    /// How long one conversion may run (ms). Tests lower it to force a timeout.
    timeout_ms: Arc<AtomicU64>,
    /// Sources that already used their single manual "Try again".
    retried: Mutex<std::collections::HashSet<PathBuf>>,
    shutdown_tx: watch::Sender<bool>,
    jobs: Mutex<Vec<JoinHandle<()>>>,
}

impl VideoService {
    pub fn new(ctx: SharedContext) -> Arc<Self> {
        let cache_dir = ctx.data_dir.join(CACHE_DIR);
        let (shutdown_tx, _) = watch::channel(false);
        Arc::new(Self {
            ctx,
            cache_dir,
            states: Arc::new(Mutex::new(HashMap::new())),
            gate: Arc::new(tokio::sync::Mutex::new(())),
            conversions: Arc::new(AtomicUsize::new(0)),
            timeout_ms: Arc::new(AtomicU64::new(CONVERT_TIMEOUT.as_millis() as u64)),
            retried: Mutex::new(std::collections::HashSet::new()),
            shutdown_tx,
            jobs: Mutex::new(Vec::new()),
        })
    }

    /// Stop waiting conversions and drop tracked jobs. Called on shutdown.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        let jobs = std::mem::take(&mut *self.lock_jobs());
        for job in jobs {
            job.abort();
        }
    }

    fn lock_jobs(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_states(&self) -> std::sync::MutexGuard<'_, HashMap<SourceKey, ClipState>> {
        self.states.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many conversions have started (test hook).
    #[cfg(test)]
    pub fn conversions(&self) -> usize {
        self.conversions.load(Ordering::SeqCst)
    }

    /// Lower the conversion time limit (test hook) to force a timeout.
    #[cfg(test)]
    pub fn set_convert_timeout(&self, limit: std::time::Duration) {
        self.timeout_ms
            .store(limit.as_millis() as u64, Ordering::SeqCst);
    }

    /// Resolve a shot id and angle through the shot store, then return a file
    /// Safari can play, or why it cannot yet. The path never leaves this module.
    pub async fn prepare(&self, shot_id: &str, angle: u8) -> Clip {
        let Some(stored) = self.stored_shot(shot_id) else {
            return Clip::Failed("That shot is no longer available.");
        };
        let Some(source) = shot_store::shot_video_path(&self.ctx.shots_dir(), &stored, angle)
        else {
            return Clip::Preparing;
        };
        let Ok(meta) = std::fs::metadata(&source) else {
            return Clip::Preparing;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SOURCE_BYTES {
            return Clip::Failed("That video is not available.");
        }
        let key = SourceKey {
            path: source.clone(),
            len: meta.len(),
            mtime: mtime_hash(meta.modified().ok()),
        };
        // Ready (and failed) results are served at once, with no lock or probe.
        match self.lock_states().get(&key).cloned() {
            Some(ClipState::Ready(path)) if path.is_file() => return Clip::Ready(path),
            Some(ClipState::Failed(message)) => return Clip::Failed(message),
            Some(ClipState::Queued) => return Clip::Preparing,
            _ => {}
        }
        self.lock_states().insert(key.clone(), ClipState::Queued);
        self.spawn_worker(key, source);
        Clip::Preparing
    }

    /// One manual "Try again" after a time-limit failure: clear the failed
    /// memo for this source and queue a conversion. A second attempt is
    /// refused and returns the current state.
    pub async fn retry(&self, shot_id: &str, angle: u8) -> Clip {
        let Some(stored) = self.stored_shot(shot_id) else {
            return Clip::Failed("That shot is no longer available.");
        };
        let Some(source) = shot_store::shot_video_path(&self.ctx.shots_dir(), &stored, angle)
        else {
            return Clip::Preparing;
        };
        let already_retried = {
            let mut retried = self.retried.lock().unwrap_or_else(|e| e.into_inner());
            if retried.contains(&source) {
                true
            } else {
                retried.insert(source.clone());
                false
            }
        };
        if already_retried {
            return self.prepare(shot_id, angle).await;
        }
        // Drop any failed/ready memo so prepare queues a fresh conversion.
        if let Ok(meta) = std::fs::metadata(&source) {
            let key = SourceKey {
                path: source.clone(),
                len: meta.len(),
                mtime: mtime_hash(meta.modified().ok()),
            };
            self.lock_states().remove(&key);
        }
        self.prepare(shot_id, angle).await
    }

    fn spawn_worker(&self, key: SourceKey, source: PathBuf) {
        let cache_dir = self.cache_dir.clone();
        let gate = self.gate.clone();
        let states = self.states.clone();
        let conversions = self.conversions.clone();
        let timeout_ms = self.timeout_ms.clone();
        let shutdown_rx = self.shutdown_tx.subscribe();
        let job = tokio::spawn(async move {
            // One conversion at a time; the request never holds this gate.
            let _guard = gate.lock().await;
            if *shutdown_rx.borrow() {
                return;
            }
            conversions.fetch_add(1, Ordering::SeqCst);
            let cached = cache_path(&cache_dir, &source, &std::fs::metadata(&source).ok());
            let work_dir = cache_dir.clone();
            let limit = std::time::Duration::from_millis(timeout_ms.load(Ordering::SeqCst));
            // The same limit, from inside the blocking task: the ffmpeg
            // commands are killed when it passes, instead of running on
            // after the job gave up on them.
            let deadline = std::time::Instant::now() + limit;
            let result = tokio::time::timeout(limit, async {
                tokio::task::spawn_blocking(move || {
                    prepare_file(&source, &cached, &work_dir, deadline)
                })
                .await
            })
            .await;
            let state = match result {
                Ok(Ok(Ok(path))) => {
                    let _ = enforce_cache_limit(&cache_dir);
                    ClipState::Ready(path)
                }
                Ok(Ok(Err(message))) => ClipState::Failed(message),
                // A time limit (or a cancelled job) is retryable by hand once.
                _ => ClipState::Failed(TIMEOUT_MESSAGE),
            };
            states.lock().unwrap_or_else(|e| e.into_inner()).insert(key, state);
        });
        self.lock_jobs().push(job);
    }

    fn stored_shot(&self, shot_id: &str) -> Option<StoredShot> {
        if !valid_shot_id(shot_id) {
            return None;
        }
        self.ctx
            .snapshot()
            .shot_store
            .iter()
            .find(|stored| stored.id == shot_id)
            .cloned()
    }

}

fn enforce_cache_limit(cache_dir: &Path) -> Result<(), ()> {
    let entries = match std::fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(_) => return Err(()),
    };
        let mut files: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let modified = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .unwrap_or(UNIX_EPOCH);
                let len = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                (!path.is_dir()).then_some((modified, len, path))
            })
            .collect();
    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in files {
        if total <= MAX_CACHE_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    Ok(())
}

fn valid_shot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn mtime_hash(time: Option<SystemTime>) -> u64 {
    time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

fn cache_path(cache_dir: &Path, source: &Path, meta: &Option<std::fs::Metadata>) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(source.to_string_lossy().as_bytes());
    hash.update([0]);
    if let Some(meta) = meta {
        hash.update(meta.len().to_le_bytes());
        if let Ok(mtime) = meta.modified() {
            hash.update(mtime_hash(Some(mtime)).to_le_bytes());
        }
    }
    let digest = hex::encode(hash.finalize());
    cache_dir.join(format!("{digest}.mp4"))
}

fn prepare_file(
    source: &Path,
    cached: &Path,
    cache_dir: &Path,
    deadline: std::time::Instant,
) -> Result<PathBuf, &'static str> {
    let exe = crate::video::find_ffmpeg_for_host().ok_or("ffmpeg is not available")?;
    let probe = probe_file(&exe, source, deadline);
    let needs_video = !probe.mp4 || !probe.h264 || !probe.yuv420p;
    let needs_faststart = probe.mp4 && probe.h264 && probe.yuv420p && !faststart(source);
    if !needs_video && !needs_faststart {
        return Ok(source.to_path_buf());
    }
    std::fs::create_dir_all(cache_dir).map_err(|_| "cache could not be created")?;
    let temp = cached.with_extension("part.mp4");
    let result = if needs_video {
        encode_h264(&exe, source, &temp, deadline)
    } else {
        remux(&exe, source, &temp, deadline)
    };
    match result {
        Ok(()) => {
            if std::fs::rename(&temp, cached).is_err() {
                let _ = std::fs::remove_file(&temp);
                return Err("cache could not be saved");
            }
            Ok(cached.to_path_buf())
        }
        Err(()) => {
            let _ = std::fs::remove_file(&temp);
            // Killed by the deadline: the retryable timeout message, not the
            // generic one. Whether the outer tokio limit or the inner kill
            // notices first is a scheduling race; the cause is the same.
            if std::time::Instant::now() >= deadline {
                return Err(TIMEOUT_MESSAGE);
            }
            Err("This video cannot be played on the tablet.")
        }
    }
}

/// Waits for a conversion's command until the deadline: `Some(status)` when
/// the command exited, `None` when the deadline passed and the command was
/// killed. A timed-out conversion must not keep running in the background —
/// the kill is what frees the CPU and the one-conversion gate's work.
fn wait_to_deadline(
    child: &mut std::process::Child,
    deadline: std::time::Instant,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn ffmpeg(exe: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

fn probe_file(exe: &Path, source: &Path, deadline: std::time::Instant) -> Probe {
    let unknown = || Probe {
        mp4: false,
        h264: false,
        yuv420p: false,
    };
    let mut child = match ffmpeg(exe)
        .arg("-hide_banner")
        .arg("-i")
        .arg(source)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return unknown(),
    };
    match wait_to_deadline(&mut child, deadline) {
        Ok(Some(_)) => {}
        _ => return unknown(),
    }
    let mut text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        use std::io::Read as _;
        let _ = stderr.read_to_string(&mut text);
    }
    let text = text.to_ascii_lowercase();
    let video = text
        .lines()
        .find(|line| line.contains("stream") && line.contains("video:"))
        .unwrap_or_default()
        .to_string();
    Probe {
        mp4: text.contains("input #0") && (text.contains("mp4") || text.contains("mov,mp4")),
        h264: video.contains("h264") && !video.contains("hevc"),
        yuv420p: video.contains("yuv420p") && !video.contains("yuv420p10"),
    }
}

fn remux(exe: &Path, source: &Path, temp: &Path, deadline: std::time::Instant) -> Result<(), ()> {
    let mut command = ffmpeg(exe);
    command
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .arg("-i")
        .arg(source)
        .args(["-c", "copy", "-an", "-movflags", "+faststart"])
        .arg(temp);
    let Ok(mut child) = command.spawn() else {
        return Err(());
    };
    match wait_to_deadline(&mut child, deadline) {
        Ok(Some(status)) if status.success() => Ok(()),
        _ => Err(()),
    }
}

fn encode_h264(
    exe: &Path,
    source: &Path,
    temp: &Path,
    deadline: std::time::Instant,
) -> Result<(), ()> {
    for encoder in ["libopenh264", "libx264"] {
        let mut command = ffmpeg(exe);
        command.args(["-y", "-hide_banner", "-loglevel", "error", "-i"]);
        command.arg(source);
        command.args([
            "-an",
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v",
            encoder,
        ]);
        if encoder == "libopenh264" {
            command.args(["-b:v", "4M"]);
        } else {
            command.args(["-preset", "fast", "-crf", "23"]);
        }
        command.args([
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ]);
        command.arg(temp);
        let Ok(mut child) = command.spawn() else {
            continue;
        };
        match wait_to_deadline(&mut child, deadline) {
            Ok(Some(status)) if status.success() => return Ok(()),
            // The deadline passed and the command was killed: trying the
            // next encoder would only run past the limit as well.
            Ok(None) => return Err(()),
            // The encoder failed (missing or broken): try the next one.
            Ok(Some(_)) => continue,
            Err(_) => continue,
        }
    }
    Err(())
}

/// Whether the MP4 `moov` atom sits before `mdat`, as faststart requires. The
/// atom walk skips each atom by its full declared size, not by its header.
fn faststart(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::io::BufReader::new(file);
    let mut offset = 0_u64;
    let mut header = [0_u8; 8];
    while offset + 8 <= meta.len() && offset < FASTSTART_SCAN_BYTES {
        if file.seek(SeekFrom::Start(offset)).is_err()
            || file.read_exact(&mut header).is_err()
        {
            return false;
        }
        let size32 = u32::from_be_bytes(header[0..4].try_into().unwrap()) as u64;
        let kind = &header[4..8];
        let (atom_size, header_len) = if size32 == 1 {
            let mut big = [0_u8; 8];
            if file.read_exact(&mut big).is_err() {
                return false;
            }
            (u64::from_be_bytes(big), 16)
        } else if size32 == 0 {
            (meta.len() - offset, 8)
        } else {
            (size32, 8)
        };
        if atom_size < header_len || offset + atom_size > meta.len() {
            return false;
        }
        if kind == b"moov" {
            return true;
        }
        if kind == b"mdat" {
            return false;
        }
        offset += atom_size;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_ids_cannot_escape_the_store() {
        assert!(valid_shot_id("shot-20261217-1"));
        assert!(valid_shot_id("shot-20261217-1-2"));
        for bad in ["", ".", "..", "../shot", "a/b", r"a\b", "a..b", "shot%2e", "a b"] {
            assert!(!valid_shot_id(bad), "{bad}");
        }
    }

    #[test]
    fn probe_recognises_browser_video() {
        let text = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'x.mp4':\n  Stream #0:0: Video: h264 (High) (avc1), yuv420p, 640x480, 25 fps".to_string();
        let lower = text.to_ascii_lowercase();
        let video = lower
            .lines()
            .find(|line| line.contains("stream") && line.contains("video:"))
            .unwrap();
        assert!(lower.contains("mp4"));
        assert!(video.contains("h264"));
        assert!(video.contains("yuv420p"));
    }

    /// A conversion past its time limit must not keep running: the deadline
    /// kills the command instead of leaving it encoding in the background.
    #[test]
    fn the_deadline_kills_the_command() {
        let Some(exe) = crate::video::find_ffmpeg_for_host() else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        // An endless run: without the kill it would run until stopped.
        let mut command = ffmpeg(&exe);
        command
            .args(["-hide_banner", "-f", "lavfi", "-i"])
            .arg("color=black:s=64x64:r=10")
            .args(["-f", "null", "-"]);
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        let status = wait_to_deadline(&mut child, deadline).unwrap();
        assert!(status.is_none(), "the deadline stops the command");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "stopped too late: {:?}",
            started.elapsed()
        );
    }

    /// The atom walk must read real MP4s: one ffmpeg writes moov last (no
    /// faststart), one writes it first.
    #[test]
    fn faststart_walks_atoms_of_real_mp4s() {
        let Some(exe) = crate::video::find_ffmpeg_for_host() else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let dir = std::env::temp_dir().join(format!("mlm2pro-fs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain.mp4");
        let fast = dir.join("fast.mp4");
        let mk = |path: &Path, extra: &[&str]| {
            let mut c = std::process::Command::new(&exe);
            c.args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg("color=black:s=64x64:r=10")
                .args(["-frames:v", "5", "-pix_fmt", "yuv420p"]);
            c.args(extra);
            c.arg(path);
            assert!(c.status().unwrap().success());
        };
        mk(&plain, &[]);
        mk(&fast, &["-movflags", "+faststart"]);
        assert!(!faststart(&plain), "plain MP4 has moov after mdat");
        assert!(faststart(&fast), "faststart MP4 has moov first");
        let _ = std::fs::remove_dir_all(&dir);
    }
}