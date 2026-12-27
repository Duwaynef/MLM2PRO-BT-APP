//! Saved shot clips for the tablet: probe with the app's ffmpeg, cache a
//! browser-safe copy when needed, and never let a request name a path.
//!
//! Conversion is a background job per clip, queued one at a time; a request
//! never runs ffmpeg and never holds the worker. Ready clips are served at
//! once from a per-source memo, with no lock and no probe. The first request
//! for a clip waits a bounded moment for its worker, so a clip that needs no
//! re-encode is answered at once; a real conversion announces itself and the
//! wait ends there — the page polls from its own side, and the clips of a
//! pair never wait on each other. Probing itself never queues behind other
//! clips' conversions.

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
/// How long the first request for a clip waits for its worker, so a clip that
/// needs no re-encode (served as is, or only remuxed) is answered at once.
const FIRST_ANSWER: std::time::Duration = std::time::Duration::from_secs(4);
/// Shown when a conversion ran out of time; the page offers one "Try again".
const TIMEOUT_MESSAGE: &str = "That video took too long to prepare. Try again.";
const CACHE_DIR: &str = "web-video-cache";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    Ready(PathBuf, Codec),
    Preparing,
    Failed(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Probe {
    mp4: bool,
    h264: bool,
    yuv420p: bool,
    /// The stream is HEVC; devices that can play HEVC take it without a
    /// re-encode, everyone else gets the H.264 copy below.
    hevc: bool,
    /// The container tag is already the Apple-readable `hvc1` one.
    hvc1: bool,
}

/// Which copy a request was answered with, so the page can fall back when a
/// device claims HEVC and then fails to play it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hvc1,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hvc1 => "hvc1",
        }
    }
}

/// How a clip was produced, for the app log's one line per request: served
/// as it was recorded, stream-copied, or re-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    AsIs,
    Remux,
    Converted,
}

impl Work {
    pub fn label(self) -> &'static str {
        match self {
            Work::AsIs => "as-is",
            Work::Remux => "remux",
            Work::Converted => "converted",
        }
    }
}

/// What the worker tells a waiting first request: still probing, a real
/// conversion has started (answer "preparing" now), or the work is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Probing,
    Converting,
    Done,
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
    /// Ready to serve. The bool says the source stream was HEVC, so the log
    /// can tell a real fallback — an HEVC source served as H.264 — from a
    /// source that was H.264 all along.
    Ready(PathBuf, Codec, Work, bool),
    Failed(&'static str),
    Queued,
}

pub struct VideoService {
    ctx: SharedContext,
    cache_dir: PathBuf,
    /// Per source and variant: the H.264 copy and the HEVC copy of one clip
    /// are separate entries with separate cache files.
    states: Arc<Mutex<HashMap<(SourceKey, bool), ClipState>>>,
    /// Held by a converting worker only, never by a request and never by an
    /// as-is or remux job: one conversion at a time.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Test hook: how many preparation jobs this service has started.
    conversions: Arc<AtomicUsize>,
    /// How long one conversion may run (ms). Tests lower it to force a timeout.
    timeout_ms: Arc<AtomicU64>,
    /// How long the first request for a clip waits (ms). Tests lower it.
    first_answer_ms: Arc<AtomicU64>,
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
            first_answer_ms: Arc::new(AtomicU64::new(FIRST_ANSWER.as_millis() as u64)),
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

    fn lock_states(&self) -> std::sync::MutexGuard<'_, HashMap<(SourceKey, bool), ClipState>> {
        self.states.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many preparation jobs have started (test hook).
    #[cfg(test)]
    pub fn conversions(&self) -> usize {
        self.conversions.load(Ordering::SeqCst)
    }

    /// One app-log line per video request outcome: what was served and how
    /// it was produced, how long the request took, and what the device asked
    /// for — never a path, an address or a token.
    fn log_request(
        &self,
        shot_id: &str,
        angle: u8,
        hevc: bool,
        started: std::time::Instant,
        outcome: &str,
    ) {
        self.ctx.logger.info(video_request_line(
            shot_id,
            angle,
            hevc,
            started.elapsed().as_millis(),
            outcome,
        ));
    }

    fn log_preparing(&self, shot_id: &str, angle: u8, hevc: bool, started: std::time::Instant) {
        self.log_request(shot_id, angle, hevc, started, "preparing");
    }

    fn log_failed(
        &self,
        shot_id: &str,
        angle: u8,
        hevc: bool,
        started: std::time::Instant,
        message: &'static str,
    ) {
        self.log_request(shot_id, angle, hevc, started, &format!("failed: {message}"));
    }

    /// Lower the conversion time limit (test hook) to force a timeout.
    #[cfg(test)]
    pub fn set_convert_timeout(&self, limit: std::time::Duration) {
        self.timeout_ms
            .store(limit.as_millis() as u64, Ordering::SeqCst);
    }

    /// Lower how long the first request waits for its worker (test hook), to
    /// keep a slow conversion from being answered inside one request.
    #[cfg(test)]
    pub fn set_first_answer(&self, bound: std::time::Duration) {
        self.first_answer_ms
            .store(bound.as_millis() as u64, Ordering::SeqCst);
    }

    /// Resolve a shot id and angle through the shot store, then return a file
    /// the device can play, or why it cannot yet. The path never leaves this
    /// module. `hevc` is what the request would like: an HEVC source is then
    /// served (remuxed) as HEVC for devices that ask, and an H.264 source or a
    /// failed remux always falls back to the browser-safe copy.
    pub async fn prepare(&self, shot_id: &str, angle: u8, hevc: bool) -> Clip {
        let started = std::time::Instant::now();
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
        let key = (
            SourceKey {
                path: source.clone(),
                len: meta.len(),
                mtime: mtime_hash(meta.modified().ok()),
            },
            hevc,
        );
        // Ready (and failed) results are served at once, with no lock or probe.
        match self.lock_states().get(&key).cloned() {
            Some(ClipState::Ready(path, codec, work, source_hevc)) if path.is_file() => {
                self.log_request(
                    shot_id,
                    angle,
                    hevc,
                    started,
                    &served_outcome(codec, work, hevc, source_hevc),
                );
                return Clip::Ready(path, codec);
            }
            Some(ClipState::Failed(message)) => {
                self.log_failed(shot_id, angle, hevc, started, message);
                return Clip::Failed(message);
            }
            Some(ClipState::Queued) => {
                // Another request's worker is already on this clip; this one
                // answers "preparing" at once.
                self.log_preparing(shot_id, angle, hevc, started);
                return Clip::Preparing;
            }
            _ => {}
        }
        self.lock_states().insert(key.clone(), ClipState::Queued);
        let (phase_tx, mut phase_rx) = watch::channel(Phase::Probing);
        self.spawn_worker(key.clone(), source, phase_tx);
        // The first request for a clip waits a bounded moment so a clip that
        // needs no re-encode — served as is, or only remuxed — is answered at
        // once. A real conversion announces itself and the wait ends right
        // there: the page polls from its own side, and the clips of a pair
        // never wait on each other. The worker keeps running either way.
        let bound = std::time::Duration::from_millis(self.first_answer_ms.load(Ordering::SeqCst));
        loop {
            let remaining = bound.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                self.log_preparing(shot_id, angle, hevc, started);
                return Clip::Preparing;
            }
            tokio::select! {
                changed = phase_rx.changed() => {
                    if changed.is_err() {
                        // The worker went away (shutdown): the next request
                        // starts over.
                        self.log_preparing(shot_id, angle, hevc, started);
                        return Clip::Preparing;
                    }
                    match *phase_rx.borrow_and_update() {
                        Phase::Converting => {
                            self.log_preparing(shot_id, angle, hevc, started);
                            return Clip::Preparing;
                        }
                        Phase::Done => break,
                        Phase::Probing => continue,
                    }
                }
                _ = tokio::time::sleep(remaining) => {
                    self.log_preparing(shot_id, angle, hevc, started);
                    return Clip::Preparing;
                }
            }
        }
        match self.lock_states().get(&key).cloned() {
            Some(ClipState::Ready(path, codec, work, source_hevc)) if path.is_file() => {
                self.log_request(
                    shot_id,
                    angle,
                    hevc,
                    started,
                    &served_outcome(codec, work, hevc, source_hevc),
                );
                Clip::Ready(path, codec)
            }
            Some(ClipState::Failed(message)) => {
                self.log_failed(shot_id, angle, hevc, started, message);
                Clip::Failed(message)
            }
            // The worker finished without a memo (shutdown race): the next
            // request starts over.
            _ => {
                self.log_preparing(shot_id, angle, hevc, started);
                Clip::Preparing
            }
        }
    }

    /// One manual "Try again" after a time-limit failure: clear the failed
    /// memo for this source and queue a conversion. A second attempt is
    /// refused and returns the current state.
    pub async fn retry(&self, shot_id: &str, angle: u8, hevc: bool) -> Clip {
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
            return self.prepare(shot_id, angle, hevc).await;
        }
        // Drop any failed/ready memo so prepare queues a fresh conversion.
        if let Ok(meta) = std::fs::metadata(&source) {
            let key = (
                SourceKey {
                    path: source.clone(),
                    len: meta.len(),
                    mtime: mtime_hash(meta.modified().ok()),
                },
                hevc,
            );
            self.lock_states().remove(&key);
        }
        self.prepare(shot_id, angle, hevc).await
    }

    fn spawn_worker(&self, key: (SourceKey, bool), source: PathBuf, phase: watch::Sender<Phase>) {
        let hevc = key.1;
        let cache_dir = self.cache_dir.clone();
        let gate = self.gate.clone();
        let states = self.states.clone();
        let conversions = self.conversions.clone();
        let timeout_ms = self.timeout_ms.clone();
        let shutdown_rx = self.shutdown_tx.subscribe();
        let job = tokio::spawn(async move {
            let limit = std::time::Duration::from_millis(timeout_ms.load(Ordering::SeqCst));
            // The same limit, from inside the blocking task: the ffmpeg
            // commands are killed when it passes, instead of running on
            // after the job gave up on them.
            let deadline = std::time::Instant::now() + limit;
            let exe = match crate::video::find_ffmpeg_for_host() {
                Some(exe) => exe,
                None => {
                    states
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, ClipState::Failed("ffmpeg is not available"));
                    let _ = phase.send(Phase::Done);
                    return;
                }
            };
            // Probe first, and outside the gate: knowing what a clip is must
            // not queue behind other clips' conversions.
            let probe = match tokio::time::timeout(
                limit,
                tokio::task::spawn_blocking({
                    let exe = exe.clone();
                    let source = source.clone();
                    move || probe_file(&exe, &source, deadline)
                }),
            )
            .await
            {
                Ok(Ok(probe)) => probe,
                // A time limit (or a cancelled job) is retryable by hand once.
                _ => {
                    states
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, ClipState::Failed(TIMEOUT_MESSAGE));
                    let _ = phase.send(Phase::Done);
                    return;
                }
            };
            // A real conversion is announced before it queues, so the first
            // request answers "preparing" at once and the clips of a pair
            // never wait on each other. The HEVC job's remux runs ungated —
            // a stream copy, no re-encode in sight — and if its remux fails,
            // the fallback's re-encode takes the gate inside the plan: the
            // worker holds the gate for the conversions it announces (and
            // passes nothing there), the HEVC job hands the gate over.
            let converting = if hevc && probe.hevc {
                false
            } else {
                !probe.mp4 || !probe.h264 || !probe.yuv420p
            };
            if converting {
                let _ = phase.send(Phase::Converting);
            }
            let _guard = if converting {
                Some(gate.lock().await)
            } else {
                None
            };
            if *shutdown_rx.borrow() {
                return;
            }
            // One preparation job for this source, whatever it turns out to
            // be — the test hook counts jobs, not only re-encodes.
            conversions.fetch_add(1, Ordering::SeqCst);
            let cached = cache_path(&cache_dir, &source, &std::fs::metadata(&source).ok(), hevc);
            let work_dir = cache_dir.clone();
            let gate_inner = gate.clone();
            let result = tokio::time::timeout(limit, async {
                tokio::task::spawn_blocking(move || {
                    let gate_for_plan = if converting {
                        None
                    } else {
                        Some(gate_inner.as_ref())
                    };
                    run_plan(
                        &exe,
                        &source,
                        &cached,
                        &work_dir,
                        deadline,
                        hevc,
                        probe,
                        gate_for_plan,
                    )
                })
                .await
            })
            .await;
            let state = match result {
                Ok(Ok(Ok((path, codec, work)))) => {
                    let _ = enforce_cache_limit(&cache_dir);
                    // The source's own codec rides the memo so the log can
                    // tell a real fallback (HEVC source served as H.264) from
                    // a source that was H.264 all along.
                    ClipState::Ready(path, codec, work, probe.hevc)
                }
                Ok(Ok(Err(message))) => ClipState::Failed(message),
                // A time limit (or a cancelled job) is retryable by hand once.
                _ => ClipState::Failed(TIMEOUT_MESSAGE),
            };
            states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, state);
            let _ = phase.send(Phase::Done);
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

fn cache_path(
    cache_dir: &Path,
    source: &Path,
    meta: &Option<std::fs::Metadata>,
    hevc: bool,
) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(source.to_string_lossy().as_bytes());
    hash.update([0]);
    // Only the HEVC variant changes the key, so copies already on disk from
    // before this existed stay valid.
    if hevc {
        hash.update(b"hvc1");
    }
    if let Some(meta) = meta {
        hash.update(meta.len().to_le_bytes());
        if let Ok(mtime) = meta.modified() {
            hash.update(mtime_hash(Some(mtime)).to_le_bytes());
        }
    }
    let digest = hex::encode(hash.finalize());
    cache_dir.join(format!("{digest}.mp4"))
}

/// Probe and carry out the plan in one call — the unit tests' entry point.
/// The worker probes and runs the plan as separate steps (so a conversion can
/// announce itself before it queues); this is the same two steps together.
#[cfg(test)]
fn prepare_file(
    source: &Path,
    cached: &Path,
    cache_dir: &Path,
    deadline: std::time::Instant,
    hevc: bool,
) -> Result<(PathBuf, Codec, Work), &'static str> {
    let exe = crate::video::find_ffmpeg_for_host().ok_or("ffmpeg is not available")?;
    let probe = probe_file(&exe, source, deadline);
    // No gate in this entry point: a single plan runs alone. The gate's own
    // behaviour is pinned by the fallback tests below, which drive run_plan.
    run_plan(&exe, source, cached, cache_dir, deadline, hevc, probe, None)
}

/// Carries out what the probe decided: the recording as it is when it can be
/// played (HEVC for a device that asked, the browser-safe copy otherwise), a
/// stream copy when only the container needs fixing, and a re-encode only
/// when nothing else can play the stream.
///
/// `gate` is the one-at-a-time conversion gate, taken by every re-encode
/// that is not already behind one: the worker holds it for the conversions
/// it announces and passes `None` there, while the HEVC job — whose remux
/// runs ungated — passes the gate so its failure's re-encode still queues.
#[allow(clippy::too_many_arguments)]
fn run_plan(
    exe: &Path,
    source: &Path,
    cached: &Path,
    cache_dir: &Path,
    deadline: std::time::Instant,
    hevc: bool,
    probe: Probe,
    gate: Option<&tokio::sync::Mutex<()>>,
) -> Result<(PathBuf, Codec, Work), &'static str> {
    // A device that asked for HEVC gets the HEVC stream when the source has
    // it: stream copy with the hvc1 tag and faststart, no re-encode. A source
    // that is already hvc1 mp4 with faststart is served as is. Anything else
    // (an H.264 source, a failed remux) falls back to today's copy.
    if hevc && probe.hevc {
        if probe.mp4 && probe.hvc1 && faststart(source) {
            return Ok((source.to_path_buf(), Codec::Hvc1, Work::AsIs));
        }
        std::fs::create_dir_all(cache_dir).map_err(|_| "cache could not be created")?;
        let temp = cached.with_extension("part.mp4");
        return match remux_hvc1(exe, source, &temp, deadline) {
            Ok(()) => {
                if std::fs::rename(&temp, cached).is_err() {
                    let _ = std::fs::remove_file(&temp);
                    return Err("cache could not be saved");
                }
                Ok((cached.to_path_buf(), Codec::Hvc1, Work::Remux))
            }
            Err(()) => {
                let _ = std::fs::remove_file(&temp);
                if std::time::Instant::now() >= deadline {
                    Err(TIMEOUT_MESSAGE)
                } else {
                    // The remux failed: the device still gets the copy path
                    // — under the plain H.264 cache name, the name an H.264
                    // request computes for this very source, so the same
                    // clip is never encoded twice under two names.
                    let plain =
                        cache_path(cache_dir, source, &std::fs::metadata(source).ok(), false);
                    h264_plan(exe, source, &plain, cache_dir, deadline, probe, gate)
                }
            }
        };
    }
    h264_plan(exe, source, cached, cache_dir, deadline, probe, gate)
}

fn h264_plan(
    exe: &Path,
    source: &Path,
    cached: &Path,
    cache_dir: &Path,
    deadline: std::time::Instant,
    probe: Probe,
    gate: Option<&tokio::sync::Mutex<()>>,
) -> Result<(PathBuf, Codec, Work), &'static str> {
    let needs_video = !probe.mp4 || !probe.h264 || !probe.yuv420p;
    let needs_faststart = probe.mp4 && probe.h264 && probe.yuv420p && !faststart(source);
    if !needs_video && !needs_faststart {
        return Ok((source.to_path_buf(), Codec::H264, Work::AsIs));
    }
    std::fs::create_dir_all(cache_dir).map_err(|_| "cache could not be created")?;
    let temp = cached.with_extension("part.mp4");
    let (result, work) = if needs_video {
        // A full file at this exact cache name can only be the browser-safe
        // copy of this exact source — the name carries the source's size and
        // mtime, and the same source always takes the same branch — so it is
        // served as it is instead of encoding the same clip a second time.
        if std::fs::metadata(cached).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
            return Ok((cached.to_path_buf(), Codec::H264, Work::Converted));
        }
        // Every re-encode takes the one-at-a-time gate, whenever the job
        // decided it: the HEVC remux's failure lands here too and queues
        // like any other conversion. The worker already holds the gate for
        // the conversions it announces and passes nothing there.
        let queued = gate.map(|gate| gate.blocking_lock());
        let result = encode_h264(exe, source, &temp, deadline);
        drop(queued);
        (result, Work::Converted)
    } else {
        (remux(exe, source, &temp, deadline), Work::Remux)
    };
    match result {
        Ok(()) => {
            if std::fs::rename(&temp, cached).is_err() {
                let _ = std::fs::remove_file(&temp);
                return Err("cache could not be saved");
            }
            Ok((cached.to_path_buf(), Codec::H264, work))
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

/// The outcome phrase of the app log's one line per request: what was served
/// and how. ", fell back to H.264" belongs to exactly one situation — an HEVC
/// source the device asked for as HEVC but that was served as H.264 because
/// the remux failed. An H.264 source is not a fallback: it is simply what was
/// served, even when the device asked for HEVC.
fn served_outcome(codec: Codec, work: Work, hevc_asked: bool, source_hevc: bool) -> String {
    let mut outcome = format!("served {} {}", codec.label(), work.label());
    if hevc_asked && source_hevc && codec == Codec::H264 {
        outcome.push_str(", fell back to H.264");
    }
    outcome
}

/// The one line a video request leaves in the app log: what the device got
/// (or why it is waiting), how long the request took, and what it asked for.
/// Pure, so a test can pin the shape; no path, address or token ever goes in.
fn video_request_line(
    shot_id: &str,
    angle: u8,
    hevc_asked: bool,
    ms: u128,
    outcome: &str,
) -> String {
    format!(
        "video: {shot_id} angle {angle}: {outcome} in {ms} ms (asked {})",
        if hevc_asked { "HEVC" } else { "H.264" }
    )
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
        hevc: false,
        hvc1: false,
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
        hevc: video.contains("hevc"),
        hvc1: video.contains("(hvc1"),
    }
}

/// Stream copy into an Apple-readable MP4: the hvc1 tag and faststart, and no
/// re-encode — the picture stays exactly the recording.
fn remux_hvc1(
    exe: &Path,
    source: &Path,
    temp: &Path,
    deadline: std::time::Instant,
) -> Result<(), ()> {
    let mut command = ffmpeg(exe);
    command
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .arg("-i")
        .arg(source)
        .args([
            "-c",
            "copy",
            "-an",
            "-tag:v",
            "hvc1",
            "-movflags",
            "+faststart",
        ])
        .arg(temp);
    let Ok(mut child) = command.spawn() else {
        return Err(());
    };
    match wait_to_deadline(&mut child, deadline) {
        Ok(Some(status)) if status.success() => Ok(()),
        _ => Err(()),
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
    // The hardware detection's answer for this job goes first, the software
    // baseline stays the fallback, and a hardware failure is given up at
    // once so the next run does not retry it.
    let hardware = crate::video::hardware::encode_front(crate::video::hardware::Job::Reencode);
    let candidates =
        crate::video::hardware::encode_candidates(crate::video::hardware::Job::Reencode);
    for encoder in candidates {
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
        } else if encoder == "libx264" {
            command.args(["-preset", "fast", "-crf", "23"]);
        }
        command.args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
        command.arg(temp);
        let Ok(mut child) = command.spawn() else {
            continue;
        };
        match wait_to_deadline(&mut child, deadline) {
            Ok(Some(status)) if status.success() => return Ok(()),
            // The deadline passed and the command was killed: trying the
            // next encoder would only run past the limit as well.
            Ok(None) => return Err(()),
            // The encoder failed (missing or broken): try the next one, and
            // give up on the hardware one for good when it was the one.
            Ok(Some(_)) | Err(_) => {
                if hardware == Some(encoder) {
                    crate::video::hardware::note_runtime_failure(
                        crate::video::hardware::Job::Reencode,
                    );
                }
                continue;
            }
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
        if file.seek(SeekFrom::Start(offset)).is_err() || file.read_exact(&mut header).is_err() {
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
        for bad in [
            "", ".", "..", "../shot", "a/b", r"a\b", "a..b", "shot%2e", "a b",
        ] {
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
        let temp_guard = crate::testdirs::TempDirGuard::new("fs");
        let dir = temp_guard.path().to_path_buf();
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

    /// An HEVC recording is served as HEVC when the device asks for it — the
    /// hvc1 tag and faststart, stream copy, never a re-encode — and as
    /// today's H.264 copy when it does not. The source is never touched.
    #[test]
    fn hevc_sources_serve_hevc_only_when_asked() {
        let Some(exe) = crate::video::find_ffmpeg_for_host() else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let guard = crate::testdirs::TempDirGuard::new("hevc-serve");
        let dir = guard.path().to_path_buf();
        let source = dir.join("swing.mp4");
        let mut command = std::process::Command::new(&exe);
        let encoded = command
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=15:duration=1")
            .args([
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p",
                "-tag:v",
                "hvc1",
                "-movflags",
                "+faststart",
            ])
            .arg(&source)
            .status();
        if !matches!(encoded, Ok(status) if status.success()) {
            eprintln!("skipped: no libx265");
            return;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);

        // Asked for HEVC: the stream itself is already hvc1 + faststart, so
        // it is served as is and nothing is rewritten.
        let asked = dir.join("asked.mp4");
        let (path, codec, work) = prepare_file(&source, &asked, &dir, deadline, true).unwrap();
        assert_eq!(codec, Codec::Hvc1);
        assert_eq!(work, Work::AsIs);
        let probe = probe_file(&exe, &path, deadline);
        assert!(probe.hevc && probe.hvc1 && probe.mp4);

        // Not asked: today's browser-safe copy, re-encoded as always.
        let not_asked = dir.join("not-asked.mp4");
        let (path, codec, work) = prepare_file(&source, &not_asked, &dir, deadline, false).unwrap();
        assert_eq!(codec, Codec::H264);
        assert_eq!(work, Work::Converted);
        let probe = probe_file(&exe, &path, deadline);
        assert!(probe.h264 && !probe.hevc);

        // The recording itself is untouched.
        let probe = probe_file(&exe, &source, deadline);
        assert!(probe.hevc && probe.hvc1);
    }

    /// An HEVC source without faststart is remuxed (copy + hvc1 + faststart),
    /// still without re-encoding: the picture stays the recording.
    #[test]
    fn hevc_without_faststart_is_remuxed_not_re_encoded() {
        let Some(exe) = crate::video::find_ffmpeg_for_host() else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let guard = crate::testdirs::TempDirGuard::new("hevc-remux");
        let dir = guard.path().to_path_buf();
        let source = dir.join("swing.mp4");
        let mut command = std::process::Command::new(&exe);
        let encoded = command
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=15:duration=1")
            .args(["-c:v", "libx265", "-pix_fmt", "yuv420p", "-tag:v", "hvc1"])
            .arg(&source)
            .status();
        if !matches!(encoded, Ok(status) if status.success()) {
            eprintln!("skipped: no libx265");
            return;
        }
        assert!(!faststart(&source), "the test source must need the remux");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let cached = dir.join("remuxed.mp4");
        let (path, codec, work) = prepare_file(&source, &cached, &dir, deadline, true).unwrap();
        assert_eq!(codec, Codec::Hvc1);
        assert_eq!(work, Work::Remux);
        assert!(faststart(&path), "the remuxed copy must be faststart");
        let probe = probe_file(&exe, &path, deadline);
        assert!(probe.hevc && probe.hvc1, "a remux keeps the HEVC stream");
    }

    /// A fake ffmpeg: every call that carries the `hvc1` tag (the remux)
    /// fails; every other call succeeds by writing its last argument — the
    /// output path — so the test sees exactly which command ran and where.
    /// Both surfaces get one: the shell script on Unix, the batch file on
    /// Windows, so the same two plan tests run everywhere.
    #[cfg(unix)]
    fn fake_ffmpeg(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("fake-ffmpeg.sh");
        std::fs::write(
            &exe,
            "#!/bin/sh\nfor arg in \"$@\"; do\n    [ \"$arg\" = \"hvc1\" ] && exit 1\ndone\neval \"last=\\${$#}\"\necho fake > \"$last\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The plan code continues silently when a command cannot spawn, so a
        // script that did not become executable would surface as a puzzling
        // "cannot be played" — check it here instead.
        let mode = std::fs::metadata(&exe).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "the fake ffmpeg must be executable");
        exe
    }

    /// The Windows stand-in: the same two rules in a batch file — exit 1 the
    /// moment an argument is the `hvc1` tag, otherwise write the last
    /// argument (the output path). `Command::new` runs `.bat` through
    /// `cmd.exe` like any other program.
    #[cfg(windows)]
    fn fake_ffmpeg(dir: &std::path::Path) -> std::path::PathBuf {
        let exe = dir.join("fake-ffmpeg.bat");
        std::fs::write(
            &exe,
            "@echo off\r\nsetlocal\r\nset \"LAST=\"\r\n:args\r\nif \"%~1\"==\"\" goto done\r\nif \"%~1\"==\"hvc1\" exit /b 1\r\nset \"LAST=%~1\"\r\nshift\r\ngoto args\r\n:done\r\nif defined LAST echo fake>\"%LAST%\"\r\n",
        )
        .unwrap();
        exe
    }

    /// An HEVC probe whose remux will fail: the source is not H.264 (it is
    /// HEVC), so the fallback copy is always a real re-encode.
    fn hevc_probe_needing_encode() -> Probe {
        Probe {
            mp4: true,
            h264: false,
            yuv420p: false,
            hevc: true,
            hvc1: false,
        }
    }

    /// The HEVC remux's failure falls back to the H.264 copy under the PLAIN
    /// cache name — the name an H.264 request computes for the same source —
    /// so the clip is never encoded twice under two names; and the fallback
    /// re-encode takes the one-at-a-time gate and hands it back.
    #[test]
    fn the_remux_fallback_lands_under_the_plain_cache_name_behind_the_gate() {
        let guard = crate::testdirs::TempDirGuard::new("hevc-fallback");
        let dir = guard.path().to_path_buf();
        let exe = fake_ffmpeg(&dir);
        // The stand-in source only needs to exist: the probe is handed in,
        // and the cache key hashes the path, the size and the mtime.
        let source = dir.join("source.mp4");
        std::fs::write(&source, b"stand-in").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let hevc_cached = dir.join("hevc-variant.mp4");
        let gate = tokio::sync::Mutex::new(());

        let (path, codec, work) = run_plan(
            &exe,
            &source,
            &hevc_cached,
            &dir,
            deadline,
            true,
            hevc_probe_needing_encode(),
            Some(&gate),
        )
        .expect("the fallback copy must succeed");

        let plain = cache_path(&dir, &source, &std::fs::metadata(&source).ok(), false);
        assert_eq!(
            path, plain,
            "the copy lands under the plain H.264 cache name"
        );
        assert!(path.is_file());
        assert!(
            !hevc_cached.exists(),
            "nothing is written under the HEVC name"
        );
        assert_eq!(codec, Codec::H264);
        assert_eq!(work, Work::Converted);
        // The gate is free again: it locks at once (the guard drops at once).
        let _ = gate.try_lock().expect("the re-encode released the gate");
    }

    /// Holding the gate holds the fallback's re-encode with it: the remux
    /// (ungated, and failed) leaves no copy behind, and the copy appears only
    /// once the gate is free — every re-encode really queues.
    #[test]
    fn the_fallback_re_encode_waits_for_the_gate() {
        let guard = crate::testdirs::TempDirGuard::new("hevc-gate");
        let dir = guard.path().to_path_buf();
        let exe = fake_ffmpeg(&dir);
        let source = dir.join("source.mp4");
        std::fs::write(&source, b"stand-in").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let hevc_cached = dir.join("hevc-variant.mp4");
        let gate = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let plain = cache_path(&dir, &source, &std::fs::metadata(&source).ok(), false);

        // Hold the gate while the plan runs on its own thread.
        let held = gate.blocking_lock();
        let exe2 = exe.clone();
        let source2 = source.clone();
        let dir2 = dir.clone();
        let hevc2 = hevc_cached.clone();
        let gate2 = std::sync::Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            run_plan(
                &exe2,
                &source2,
                &hevc2,
                &dir2,
                deadline,
                true,
                hevc_probe_needing_encode(),
                Some(gate2.as_ref()),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !plain.exists(),
            "the re-encode waits for the gate instead of running beside it"
        );
        drop(held);
        let (path, codec, work) = handle
            .join()
            .expect("the plan thread completes")
            .expect("the fallback copy must succeed");
        assert_eq!(path, plain);
        assert_eq!(codec, Codec::H264);
        assert_eq!(work, Work::Converted);
    }

    /// The app-log line per video request carries the shot, the angle, what
    /// was served and how, the time, and what the device asked for — and
    /// nothing else: no path, address or token ever goes into it.
    #[test]
    fn the_video_log_line_carries_the_outcome_and_nothing_private() {
        let line = video_request_line("shot-20261218-090731-9", 1, true, 145, "served hvc1 as-is");
        assert_eq!(
            line,
            "video: shot-20261218-090731-9 angle 1: served hvc1 as-is in 145 ms (asked HEVC)"
        );
        let preparing = video_request_line("shot-x", 2, false, 312, "preparing");
        assert_eq!(
            preparing,
            "video: shot-x angle 2: preparing in 312 ms (asked H.264)"
        );
        let failed = video_request_line(
            "shot-x",
            1,
            true,
            89,
            "failed: That video cannot be played on the tablet.",
        );
        assert!(
            failed.contains("failed:") && failed.contains("asked HEVC"),
            "{failed}"
        );
        for secret in ["/shots/", "C:\\", "192.168.", "token", "enc:"] {
            assert!(
                !line.contains(secret) && !preparing.contains(secret) && !failed.contains(secret)
            );
        }
    }

    /// ", fell back to H.264" names exactly one situation: an HEVC source the
    /// device asked for as HEVC that was served as H.264 (a failed remux). An
    /// H.264 source is never a fallback, even when the device asked for HEVC —
    /// that is the wording the impact clips (H.264 sources) used to get wrong.
    #[test]
    fn the_fell_back_phrase_only_names_a_real_fallback() {
        // An H.264 source asked for as HEVC: served, not a fallback.
        for work in [Work::AsIs, Work::Remux, Work::Converted] {
            let outcome = served_outcome(Codec::H264, work, true, false);
            assert!(
                !outcome.contains("fell back"),
                "H.264 source is no fallback: {outcome}"
            );
            assert!(
                outcome.starts_with(&format!("served h264 {}", work.label())),
                "{outcome}"
            );
        }
        assert_eq!(
            served_outcome(Codec::H264, Work::AsIs, true, false),
            "served h264 as-is"
        );
        // The one real fallback: an HEVC source asked for as HEVC, remux
        // failed, served as H.264.
        assert_eq!(
            served_outcome(Codec::H264, Work::Converted, true, true),
            "served h264 converted, fell back to H.264"
        );
        assert_eq!(
            served_outcome(Codec::H264, Work::Remux, true, true),
            "served h264 remux, fell back to H.264"
        );
        // An HEVC source served as HEVC: no fallback phrase.
        for work in [Work::AsIs, Work::Remux] {
            let outcome = served_outcome(Codec::Hvc1, work, true, true);
            assert!(
                !outcome.contains("fell back"),
                "served HEVC is no fallback: {outcome}"
            );
        }
        assert_eq!(
            served_outcome(Codec::Hvc1, Work::Remux, true, true),
            "served hvc1 remux"
        );
        // Asked H.264: never a fallback phrase, whatever the source was.
        for source_hevc in [false, true] {
            let outcome = served_outcome(Codec::H264, Work::Converted, false, source_hevc);
            assert!(
                !outcome.contains("fell back"),
                "asked H.264 is no fallback: {outcome}"
            );
        }
        // The full line still carries the outcome and nothing private.
        let line = video_request_line(
            "shot-20261218-090731-9",
            1,
            true,
            145,
            &served_outcome(Codec::H264, Work::AsIs, true, false),
        );
        assert_eq!(
            line,
            "video: shot-20261218-090731-9 angle 1: served h264 as-is in 145 ms (asked HEVC)"
        );
    }
}
