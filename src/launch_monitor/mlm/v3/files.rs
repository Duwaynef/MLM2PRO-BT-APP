//! Shot videos of the experimental LAN modes: event 2038 `FileReady` (9055
//! on FW 6.0.9) ->
//! download with the MLM2PRO's chunk code -> shot clips.
//!
//! The unit announces a file with `{FileType, DeviceFilePath, ShotNumber,
//! Data: {Fps, ShotFrame}}`. File types: 1 = RIF, 2 =
//! swing video (Shot Vision), 3 = impact video (Impact Vision). Swing and
//! impact videos become shot clips through the same
//! [`ShotClipSource`](crate::video::ShotClipSource) the MLM2PRO uses, so they
//! land in `shots/` like any other clip. RIF files are logged and left alone:
//! this app does not read them from an MLM2XPRO yet.
//!
//! The download itself runs on the unit's file-transfer channel (the same
//! ports as the MLM2PRO's, `:64646` data and `:64660` seed); that too is
//! unconfirmed on an MLM2XPRO, so every transfer is traced with its name,
//! type, size, duration and checksum result — never chunk by chunk.

use super::identity::V3Identity;
use super::trace::{TraceLog, TAG_FILE};
use crate::launch_monitor::mlm::file_transfer::{self, TransferPorts};
use crate::state::SharedContext;
use crate::video::{ShotClipAnnouncement, ShotClipDownload, ShotClipSource};
use crate::BackendCommand;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// File types of `FileReady`.
pub const FILE_TYPE_RIF: i32 = 1;
pub const FILE_TYPE_SWING_VIDEO: i32 = 2;
pub const FILE_TYPE_IMPACT_VIDEO: i32 = 3;

/// Shot clip angle slots: Shot Vision is the first angle, Impact Vision the
/// second, as in the MLM2PRO.
const SWING_ANGLE: u8 = 1;
const IMPACT_ANGLE: u8 = 2;

/// One file the unit announced.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnouncedFile {
    pub file_type: i32,
    pub device_path: String,
    pub shot_number: Option<u32>,
    pub fps: u32,
    pub shot_frame: u32,
}

/// Parse the `Data` of event 2038 (or FW 6.0.9's 9055). `None` when it
/// carries no file path.
///
/// Field names are taken in PascalCase or camelCase; the path may come as
/// `DeviceFilePath`, `FilePath` or `FileName`. A missing (or zero) file type
/// is inferred from the file name (`swing.mp4`, `impact.mp4`, `riff.zip`).
pub fn parse_file_ready(data: &Value) -> Option<AnnouncedFile> {
    let device_path = ["DeviceFilePath", "FilePath", "FileName"]
        .iter()
        .find_map(|key| {
            let path = field(data, key)?.as_str()?.trim();
            (!path.is_empty()).then_some(path)
        })?;
    let media = field(data, "Data").cloned().unwrap_or(Value::Null);
    let media_number = |key: &str| number_of(&media, key).or_else(|| number_of(data, key));
    let file_type = number_of(data, "FileType")
        .map(|n| n as i32)
        .filter(|n| *n != 0)
        .unwrap_or_else(|| file_type_from_name(device_path));
    Some(AnnouncedFile {
        file_type,
        device_path: device_path.to_string(),
        shot_number: number_of(data, "ShotNumber"),
        fps: media_number("Fps").unwrap_or(0),
        shot_frame: media_number("ShotFrame").unwrap_or(0),
    })
}

/// The file type a name implies, `0` (unknown) when it implies none.
fn file_type_from_name(path: &str) -> i32 {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    if name.contains("swing") && name.ends_with(".mp4") {
        FILE_TYPE_SWING_VIDEO
    } else if name.contains("impact") && name.ends_with(".mp4") {
        FILE_TYPE_IMPACT_VIDEO
    } else if name.ends_with(".zip") || (name.starts_with("rif") && !name.ends_with(".mp4")) {
        FILE_TYPE_RIF
    } else {
        0
    }
}

/// `data[key]`, or its camelCase spelling (`FileType` -> `fileType`).
fn field<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key).or_else(|| {
        let mut chars = key.chars();
        let first = chars.next()?.to_ascii_lowercase();
        data.get(format!("{first}{}", chars.as_str()))
    })
}

fn number_of(data: &Value, key: &str) -> Option<u32> {
    field(data, key).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            .map(|n: u64| n as u32)
    })
}

/// What the file type means, for the log and the UI.
pub fn file_type_name(file_type: i32) -> &'static str {
    match file_type {
        FILE_TYPE_RIF => "RIF (radar info file)",
        FILE_TYPE_SWING_VIDEO => "swing video (Shot Vision)",
        FILE_TYPE_IMPACT_VIDEO => "impact video (Impact Vision)",
        _ => "unknown type",
    }
}

/// The two readings of the moment an announced file's shot name marks.
///
/// The app sets the unit's clock with a UTC epoch (`SetDeviceTime`), so the
/// unit names a shot's files `<model>_<yymmdd>_<hhmmss>` in UTC (an MLM2XPRO
/// log at UTC-6 showed `191258` for a shot hit at 13:12:58 local). A unit
/// whose clock was never set may still show local time, so both readings are
/// kept and the stored shot decides which one fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShotMoments {
    utc: std::time::SystemTime,
    local: std::time::SystemTime,
}

/// `None` when the path carries no unit shot name or its time cannot be read.
fn announced_moments(device_path: &str) -> Option<ShotMoments> {
    announced_moments_in(device_path, &chrono::Local)
}

/// [`announced_moments`] with the local zone given (a test injects a fixed
/// offset instead of relying on the process's `TZ`).
fn announced_moments_in<Tz: chrono::TimeZone>(
    device_path: &str,
    local: &Tz,
) -> Option<ShotMoments> {
    let name = announced_shot_name(device_path)?;
    let parts: Vec<&str> = name.split('_').collect();
    let date = *parts.get(1)?;
    let time = *parts.get(2)?;
    let num = |s: &str| s.parse::<u32>().ok();
    let year = (2000 + num(&date[..2])?) as i32;
    let month = num(&date[2..4])?;
    let day = num(&date[4..6])?;
    let hour = num(&time[..2])?;
    let minute = num(&time[2..4])?;
    let second = num(&time[4..6])?;
    let naive =
        chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)?;
    let utc = std::time::SystemTime::from(naive.and_utc());
    let local = std::time::SystemTime::from(naive.and_local_timezone(local.clone()).single()?);
    Some(ShotMoments { utc, local })
}

/// How a file was tied to a stored shot, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchedBy {
    /// The name's time, read as UTC, sits within the window of the shot.
    Utc,
    /// The name's time, read as local time, does.
    Local,
    /// The unit's shot number, mapped to the app's shot number.
    Number,
    /// A sibling file of the same unit shot was matched seconds ago.
    Sibling,
}

impl MatchedBy {
    fn word(self) -> &'static str {
        match self {
            MatchedBy::Utc => "the name's time as UTC",
            MatchedBy::Local => "the name's time as local time",
            MatchedBy::Number => "the unit's shot number",
            MatchedBy::Sibling => "a sibling file's shot",
        }
    }
}

/// What the last matches of one session taught: the offset between the
/// unit's shot numbers and the app's (`unit - app`; the unit counts over its
/// whole life, the app per run), and the shot the last file went to.
#[derive(Clone, Debug)]
struct Learned {
    session: String,
    offset: Option<i64>,
    last: Option<(u32, String, Instant)>,
}

static LEARNED: std::sync::Mutex<Vec<Learned>> = std::sync::Mutex::new(Vec::new());

/// A file arriving this soon after a sibling of the same unit shot belongs
/// to the same shot, whatever its name says.
const SIBLING_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// Tie an announced file to a stored shot of this session, in order: the
/// name's time (UTC and local reading, the closer one wins), the unit's shot
/// number, a sibling file matched seconds ago. `Err` carries the signed
/// seconds to the closest shot from the nearer of the name's two readings,
/// and which reading it was — for the log of a file that could not be
/// matched.
fn resolve_shot(
    ctx: &SharedContext,
    moments: Option<ShotMoments>,
    unit_number: Option<u32>,
) -> Result<(String, MatchedBy), Option<(i64, bool)>> {
    let mut found: Option<(String, MatchedBy)> = None;
    if let Some(m) = moments {
        let utc = ctx.find_shot_near_gap(m.utc);
        let local = ctx.find_shot_near_gap(m.local);
        found = match (utc, local) {
            (Some((u, ug)), Some((_, lg))) if ug <= lg => Some((u, MatchedBy::Utc)),
            (Some(_), Some((l, _))) => Some((l, MatchedBy::Local)),
            (Some((u, _)), None) => Some((u, MatchedBy::Utc)),
            (None, Some((l, _))) => Some((l, MatchedBy::Local)),
            (None, None) => None,
        };
    }
    let mut learned_all = LEARNED.lock().unwrap_or_else(|e| e.into_inner());
    let session = ctx.session_key();
    let idx = match learned_all.iter().position(|l| l.session == session) {
        Some(i) => i,
        None => {
            if learned_all.len() >= 8 {
                learned_all.remove(0);
            }
            learned_all.push(Learned {
                session,
                offset: None,
                last: None,
            });
            learned_all.len() - 1
        }
    };
    let learned = &mut learned_all[idx];
    if found.is_none() {
        if let Some(n) = unit_number {
            // Only the learned offset speaks for the unit's numbers: a bare
            // unit number colliding with an app one means nothing until a
            // match has taught what the unit counts.
            let by_offset = learned
                .offset
                .and_then(|o| i32::try_from(n as i64 - o).ok())
                .and_then(|app| ctx.find_shot_by_number(app));
            found = by_offset.map(|id| (id, MatchedBy::Number));
        }
    }
    if found.is_none() {
        if let (Some(n), Some((last_n, id, at))) = (unit_number, learned.last.clone()) {
            if n == last_n && at.elapsed() <= SIBLING_WINDOW {
                found = Some((id, MatchedBy::Sibling));
            }
        }
    }
    match found {
        Some((id, how)) => {
            if let (Some(n), Some(app)) = (unit_number, ctx.shot_number_of(&id)) {
                if matches!(how, MatchedBy::Utc | MatchedBy::Local) {
                    learned.offset = Some(n as i64 - app as i64);
                }
                learned.last = Some((n, id.clone(), Instant::now()));
            }
            Ok((id, how))
        }
        None => Err(moments.and_then(|m| ctx.nearest_shot_offset_secs_between(m.utc, m.local))),
    }
}

/// The unit's shot name in an announced device path, if it carries one: the
/// first `<word>_<yymmdd>_<hhmmss>` token of the file name, then of its
/// folder — e.g. `M2X_261222_161526` in `/userdata/riff/M2X_261222_161526.zip`.
/// A file-kind suffix after the time (`_swing`, `_impact`) still matches.
fn announced_shot_name(device_path: &str) -> Option<String> {
    let mut segments = device_path.split(['/', '\\']).filter(|s| !s.is_empty());
    // The file name first (its extension simply ends the token), then the
    // folder the file sits in.
    if let Some(name) = segments.next_back().and_then(shot_name_token) {
        return Some(name);
    }
    segments.next_back().and_then(shot_name_token)
}

/// The first `<word>_<six digits>_<six digits>[_<word>...]` token of a path
/// segment. V2's `RIFF_<dd>_<mm>_<yyyy>...` stems and unit names without a
/// shot time carry no such token, so they answer `None`.
fn shot_name_token(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        let token = &segment[start..i];
        if is_unit_shot_name(token) {
            return Some(token.to_string());
        }
    }
    None
}

/// Whether a path token is a unit shot name: a word, the shot date, the shot
/// time, and any number of further non-empty suffix words.
fn is_unit_shot_name(token: &str) -> bool {
    let parts: Vec<&str> = token.split('_').collect();
    let six_digits = |s: &str| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit());
    parts.len() >= 3
        && !parts[0].is_empty()
        && six_digits(parts[1])
        && six_digits(parts[2])
        && parts[3..].iter().all(|p| !p.is_empty())
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// One announced download, as the queue worker takes it.
struct DownloadJob {
    ctx: SharedContext,
    trace: TraceLog,
    ip: String,
    file: AnnouncedFile,
    ports: TransferPorts,
    /// This file's number in the run, for the trace ("file 3", ...).
    number: u64,
    /// The moment the announced file's shot name marks (`M2X_261222_161526`
    /// style names carry the unit's shot time). Resolved to the stored shot
    /// when the download lands, so a zip that arrives after a later shot
    /// still attaches to the shot its own name marks — never the newest one.
    shot_at: Option<ShotMoments>,
    /// Whose unit announced it: names the temporary clip.
    identity: V3Identity,
    /// Optional hook called on each chunk receive timeout.
    on_chunk_timeout: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

/// Numbers the announced files of a run, one each, so the trace can tell
/// them apart ("file 1", "file 2", ...) without borrowing the attempt's
/// step numbers. Process-wide, like the download queue itself.
static FILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many video jobs a pending zip may wait through before it runs anyway:
/// videos always win the lane, but a zip must not starve while shots keep
/// coming. Two videos per shot, so the wait spans at most four shots.
const ZIP_AGE_LIMIT: usize = 8;

/// Two-lane download queue: videos run before RIF impact zips, so a pending
/// zip never delays the current shot's or the next shot's videos. FIFO order
/// is preserved within each lane. A zip's wait is counted from its arrival
/// and capped at [`ZIP_AGE_LIMIT`] video jobs, so it cannot starve while
/// shots keep coming.
struct QueueState<T> {
    videos: std::collections::VecDeque<T>,
    zips: std::collections::VecDeque<T>,
    /// Video jobs served since the newest pending zip arrived.
    videos_since_zip: usize,
}

impl<T> Default for QueueState<T> {
    fn default() -> Self {
        Self {
            videos: std::collections::VecDeque::new(),
            zips: std::collections::VecDeque::new(),
            videos_since_zip: 0,
        }
    }
}

impl<T> QueueState<T> {
    fn push(&mut self, item: T, is_zip: bool) {
        if is_zip {
            self.zips.push_back(item);
            // The zip's wait runs from its arrival: a zip never overtakes a
            // video that was queued before it.
            self.videos_since_zip = 0;
        } else {
            self.videos.push_back(item);
        }
    }

    fn pop(&mut self) -> Option<T> {
        if !self.videos.is_empty() {
            if !self.zips.is_empty() && self.videos_since_zip >= ZIP_AGE_LIMIT {
                // The zip has waited long enough: it runs between the videos
                // it waited through and the ones still to come.
                self.videos_since_zip = 0;
                return self.zips.pop_front();
            }
            self.videos_since_zip = self.videos_since_zip.saturating_add(1);
            return self.videos.pop_front();
        }
        // No video waiting: a zip runs at once.
        if let Some(item) = self.zips.pop_front() {
            self.videos_since_zip = 0;
            return Some(item);
        }
        None
    }
}

struct PriorityQueue {
    inner: std::sync::Mutex<QueueState<DownloadJob>>,
    notify: tokio::sync::Notify,
}

impl PriorityQueue {
    fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(QueueState::default()),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn push(&self, job: DownloadJob) {
        let is_zip = job.file.file_type == FILE_TYPE_RIF;
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(job, is_zip);
        self.notify.notify_one();
    }

    fn take_next(&self) -> Option<DownloadJob> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    async fn pop(&self) -> DownloadJob {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(job) = self.take_next() {
                return job;
            }
            notified.await;
        }
    }
}

/// The download queue. One worker runs it, one download at a time: the unit
/// serves a single client on the file channel, and a second connection
/// restarts the first transfer.
static QUEUE: std::sync::OnceLock<std::sync::Arc<PriorityQueue>> = std::sync::OnceLock::new();

/// The queue's worker runs on its own runtime, for the whole process. The
/// offline tests each have a short-lived runtime, and a worker spawned on
/// one of them would die with it, stranding the next test's jobs; in the
/// app this is one extra thread that only downloads ever wake.
static WORKER_RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();

fn queue() -> &'static std::sync::Arc<PriorityQueue> {
    QUEUE.get_or_init(|| {
        let q = std::sync::Arc::new(PriorityQueue::new());
        let worker_q = std::sync::Arc::clone(&q);
        let rt = WORKER_RT.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("the download worker runtime")
        });
        rt.spawn(async move {
            loop {
                let job = worker_q.pop().await;
                run_download(job).await;
            }
        });
        q
    })
}

/// A unique temporary path for one download, named after `identity`'s unit
/// (`mlm2pro-shot-...` or `mlm2xpro-shot-...`). The shot store moves it into
/// `shots/` and deletes it on every failure path.
fn temp_clip_path(identity: V3Identity, file_name: &str) -> std::path::PathBuf {
    let safe = file_transfer::safe_file_name(file_name);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "{prefix}{pid}-{seq}-{safe}",
        prefix = identity.clip_prefix(),
        pid = std::process::id()
    ))
}

/// Handle one `FileReady`: trace it, and when it is a video and the user
/// allows automatic downloads, fetch it on a bounded background task and hand
/// it to the backend as [`BackendCommand::ShotClipReady`].
pub fn handle_file_ready(
    ctx: &SharedContext,
    identity: V3Identity,
    trace: &TraceLog,
    ip: &str,
    data: &Value,
    ports: TransferPorts,
    on_chunk_timeout: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) {
    let trace = trace.with_tag(TAG_FILE);
    let Some(file) = parse_file_ready(data) else {
        trace.note("FileReady (2038/9055) carries no file path - ignored");
        return;
    };
    // Each announced file carries its own number, so the trace tells the
    // files apart whatever the attempt's steps are doing.
    let number = FILE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let about = format!("{} ({})", file.device_path, file_type_name(file.file_type));
    let step = trace.step(&format!("file {number}"));
    let settings = ctx.get_settings();
    let is_rif = file.file_type == FILE_TYPE_RIF;
    match file.file_type {
        FILE_TYPE_SWING_VIDEO | FILE_TYPE_IMPACT_VIDEO => {
            if !settings.video.auto_download_shot_videos {
                step.skip_with(format!(
                    "{about}; automatic shot video downloads are disabled"
                ));
                return;
            }
        }
        FILE_TYPE_RIF => {
            if !settings.video.save_impact_zip {
                step.ok_with(format!(
                    "{about}; skipped: \"Keep the unit's shot zip files\" is off"
                ));
                return;
            }
        }
        other => {
            step.ok_with(format!(
                "{about}; unknown file type {other}; left on the unit"
            ));
            return;
        }
    }
    if ip.trim().is_empty() {
        step.fail(format!("{about}; no unit address is known"));
        return;
    }
    if is_rif {
        step.ok_with(format!(
            "{about}; queued after shot videos, shot number {:?}",
            file.shot_number
        ));
    } else {
        step.ok_with(format!(
            "{about}; {} fps, shot frame {}, shot number {:?}",
            file.fps, file.shot_frame, file.shot_number
        ));
    }
    // The shot identity of this very announcement: the moment its shot name
    // marks. Resolved to the stored shot when the download lands — a zip or
    // video announced for an earlier shot must not attach to a shot that was
    // hit in the meantime, so nothing here guesses the newest one.
    let shot_at = announced_moments(&file.device_path);
    download(
        ctx,
        identity,
        &trace,
        ip,
        &file,
        ports,
        number,
        shot_at,
        on_chunk_timeout,
    );
}

#[allow(clippy::too_many_arguments)]
fn download(
    ctx: &SharedContext,
    identity: V3Identity,
    trace: &TraceLog,
    ip: &str,
    file: &AnnouncedFile,
    ports: TransferPorts,
    number: u64,
    shot_at: Option<ShotMoments>,
    on_chunk_timeout: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) {
    // The download runs through the shared MLM2PRO chunk code. Its own lines
    // go to the sink in `run_download`: the attempt's trace, so the unit's
    // file path and address - which carry the unit's name and, on Wi-Fi, a
    // home address - are scrubbed like every other line. What the chunk code
    // can print: the device path, the temp path, the unit's address, chunk
    // counts, sizes, CRCs and timings.
    let job = DownloadJob {
        ctx: ctx.clone(),
        trace: trace.clone(),
        ip: ip.to_string(),
        file: file.clone(),
        ports,
        number,
        shot_at,
        identity,
        on_chunk_timeout,
    };
    queue().push(job);
}

/// The attempt's trace as the chunk code's line sink: every line the shared
/// code writes is scrubbed, tagged and numbered like the rest of the attempt.
struct TraceSink {
    trace: TraceLog,
    on_chunk_timeout: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl file_transfer::ChunkLog for TraceSink {
    fn log(&self, level: crate::logger::LogLevel, text: &str) {
        self.trace.log(level, text);
    }

    fn level(&self) -> crate::logger::LogLevel {
        self.trace.level()
    }

    fn on_chunk_timeout(&self) {
        if let Some(cb) = &self.on_chunk_timeout {
            cb();
        }
    }
}

async fn run_download(job: DownloadJob) {
    let DownloadJob {
        ctx,
        trace,
        ip,
        file,
        ports,
        number,
        shot_at,
        identity,
        on_chunk_timeout,
    } = job;
    let is_rif = file.file_type == FILE_TYPE_RIF;
    let step = trace.step(&format!("file {number} download"));
    let started = Instant::now();
    let dest = temp_clip_path(identity, &file.device_path);
    let announcement = ShotClipAnnouncement {
        file_name: file.device_path.clone(),
        fps: file.fps,
        shot_frame: file.shot_frame,
    };
    // The chunk code's own lines go through the attempt's trace (see the
    // note in `download`): scrubbed, tagged and numbered like the rest.
    let source = file_transfer::ZmqClipSource::new(ctx.clone(), ip.clone())
        .with_ports(ports)
        .with_log(std::sync::Arc::new(TraceSink {
            trace: trace.clone(),
            on_chunk_timeout,
        }));
    let fetched = source.fetch_clip(announcement, dest).await;
    let elapsed = started.elapsed().as_millis();
    match fetched {
        Ok(download) => {
            let kbps = if elapsed > 0 {
                (download.bytes as f64 / 1024.0) / (elapsed as f64 / 1000.0)
            } else {
                0.0
            };
            step.ok_with(format!(
                "{} bytes in {elapsed} ms ({kbps:.1} KB/s), checksum verified",
                download.bytes
            ));
            // The identity of this very announcement - its shot name's
            // moment, else the unit's shot number - resolved to the stored
            // shot now, not guessed from whichever shot is newest.
            let kind = file_type_name(file.file_type);
            let shot_id = match resolve_shot(&ctx, shot_at, file.shot_number) {
                Ok((id, how)) => {
                    trace.log(
                        crate::logger::LogLevel::Info,
                        &format!("file {number} ({kind}) matched shot {id} by {}", how.word()),
                    );
                    Some(id)
                }
                Err(offset) => {
                    let near = match offset {
                        Some((s, was_utc)) => format!(
                            "the closest shot is {s} s from the name's time read as {} \
                             (window 90 s)",
                            if was_utc {
                                "UTC"
                            } else {
                                "the unit's local clock"
                            }
                        ),
                        None => "no shot of this session to compare with".to_string(),
                    };
                    let outcome = if is_rif {
                        "the zip is dropped"
                    } else {
                        "the clip goes to the newest shot"
                    };
                    trace.log(
                        crate::logger::LogLevel::Warning,
                        &format!("file {number} ({kind}) matched no shot: {near}; {outcome}"),
                    );
                    None
                }
            };
            if is_rif {
                // A zip with no shot to attach to is never attached to the
                // newest one: the backend logs it and deletes the temp file.
                ctx.send(BackendCommand::ShotImpactZipReady {
                    shot_id,
                    path: download.path,
                });
            } else {
                ctx.send(BackendCommand::ShotClipReady(ShotClipDownload {
                    // Shot Vision is the swing video, Impact Vision the impact
                    // video. `None` (no shot name to resolve) keeps the old
                    // behaviour: the store attaches them to the newest shot.
                    angle: Some(match file.file_type {
                        FILE_TYPE_SWING_VIDEO => SWING_ANGLE,
                        _ => IMPACT_ANGLE,
                    }),
                    shot_id,
                    ..download
                }));
            }
        }
        Err(e) => {
            step.fail(format!("after {elapsed} ms: {e:#}"));
            // A failed RIF zip must never mark the shot's videos failed or
            // touch its clips.
            if !is_rif {
                // The clip will not arrive after all: the shot reads as not
                // received instead of waiting for ever.
                ctx.mark_shot_video_failed_by_number(number);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The learned-number table is process-wide and capped at eight
    /// sessions: the matching tests run one at a time, or an eviction
    /// could drop another test's entry mid-match.
    fn match_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn the_announced_file_parses() {
        let data = json!({
            "FileType": 2,
            "DeviceFilePath": "/userdata/riff/videos/RIFF_1.mp4",
            "ShotNumber": 4,
            "Data": {"Fps": 30, "ShotFrame": 12},
        });
        let file = parse_file_ready(&data).unwrap();
        assert_eq!(file.file_type, FILE_TYPE_SWING_VIDEO);
        assert_eq!(file.device_path, "/userdata/riff/videos/RIFF_1.mp4");
        assert_eq!(file.shot_number, Some(4));
        assert_eq!((file.fps, file.shot_frame), (30, 12));
        // Strings work too, as the unit sometimes sends them.
        let data = json!({
            "FileType": "3", "DeviceFilePath": "/a.zip", "Data": {"Fps": "15"},
        });
        let file = parse_file_ready(&data).unwrap();
        assert_eq!((file.file_type, file.fps), (3, 15));
        assert_eq!(parse_file_ready(&json!({"Data": {}})), None);
        assert_eq!(parse_file_ready(&json!({"DeviceFilePath": "  "})), None);
    }

    /// FW 6.0.9's `9055` announces `swing.mp4`, `impact.mp4` and
    /// `riff.zip`; camelCase fields and a missing type still parse.
    #[test]
    fn fw_6_0_9_file_ready_parses_with_inferred_types() {
        let typed = |name: &str| {
            parse_file_ready(&json!({
                "deviceFilePath": format!("/userdata/shots/7/{name}"),
                "shotNumber": 7, "fps": 40, "shotFrame": 120,
            }))
            .unwrap()
        };
        let swing = typed("swing.mp4");
        assert_eq!(swing.file_type, FILE_TYPE_SWING_VIDEO);
        assert_eq!(swing.shot_number, Some(7));
        assert_eq!((swing.fps, swing.shot_frame), (40, 120));
        assert_eq!(typed("impact.mp4").file_type, FILE_TYPE_IMPACT_VIDEO);
        assert_eq!(typed("riff.zip").file_type, FILE_TYPE_RIF);
        assert_eq!(typed("other.bin").file_type, 0);
        // An explicit type wins over the name; FileName works as the path.
        let file = parse_file_ready(&json!({"FileType": 3, "FileName": "swing.mp4"})).unwrap();
        assert_eq!(
            (file.file_type, file.device_path.as_str()),
            (3, "swing.mp4")
        );
    }

    #[test]
    fn the_type_names_match_the_vendor_app() {
        assert!(file_type_name(FILE_TYPE_RIF).contains("RIF"));
        assert!(file_type_name(FILE_TYPE_SWING_VIDEO).contains("Shot Vision"));
        assert!(file_type_name(FILE_TYPE_IMPACT_VIDEO).contains("Impact Vision"));
        assert!(file_type_name(9).contains("unknown"));
    }

    #[test]
    fn temp_paths_are_unique_and_safe() {
        let a = temp_clip_path(V3Identity::Mlm2xPro, "/userdata/../evil name.mp4");
        let b = temp_clip_path(V3Identity::Mlm2xPro, "/userdata/../evil name.mp4");
        assert_ne!(a, b);
        let safe = file_transfer::safe_file_name("/x/../y");
        assert!(!safe.is_empty());
        assert!(!safe.contains('/'), "{safe}");
        assert!(!safe.contains(".."), "{safe}");
    }

    #[test]
    fn clip_names_follow_the_unit() {
        let name = |identity| {
            temp_clip_path(identity, "/userdata/shot.mp4")
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        let pro = name(V3Identity::Mlm2Pro);
        let xpro = name(V3Identity::Mlm2xPro);
        assert!(pro.starts_with("mlm2pro-shot-"), "{pro}");
        assert!(xpro.starts_with("mlm2xpro-shot-"), "{xpro}");
    }

    #[test]
    fn priority_queue_serves_videos_before_pending_zips() {
        let mut q = QueueState::default();
        // Shot 1 zip queued before shot 2's videos arrive.
        q.push("shot1-zip", true);
        q.push("shot2-swing", false);
        q.push("shot2-impact", false);
        q.push("shot2-zip", true);
        q.push("shot3-swing", false);

        let mut order = Vec::new();
        while let Some(item) = q.pop() {
            order.push(item);
        }
        assert_eq!(
            order,
            vec![
                "shot2-swing",
                "shot2-impact",
                "shot3-swing",
                "shot1-zip",
                "shot2-zip",
            ]
        );
    }

    /// A pending zip never overtakes a video that is already queued — but it
    /// also cannot starve while shots keep coming: after [`ZIP_AGE_LIMIT`]
    /// video jobs since its arrival it runs anyway.
    #[test]
    fn a_pending_zip_waits_for_videos_but_cannot_starve() {
        let mut q = QueueState::default();
        // Videos already queued keep their place ahead of the zip.
        q.push(String::from("v1"), false);
        q.push(String::from("v2"), false);
        q.push(String::from("the-zip"), true);
        // Twelve more videos keep coming while the zip waits.
        for i in 0..12 {
            q.push(format!("w{i}"), false);
        }
        let mut order = Vec::new();
        while let Some(item) = q.pop() {
            order.push(item);
        }
        assert_eq!(order[0], "v1", "queued videos keep their place: {order:?}");
        assert_eq!(order[1], "v2", "queued videos keep their place: {order:?}");
        let zip_at = order
            .iter()
            .position(|item| *item == "the-zip")
            .expect("the zip runs");
        assert_eq!(
            zip_at, ZIP_AGE_LIMIT,
            "the zip runs after {ZIP_AGE_LIMIT} videos of its own wait: {order:?}"
        );
        assert_eq!(
            order.iter().filter(|item| item.starts_with('w')).count(),
            12,
            "every video still runs: {order:?}"
        );
    }

    fn utc_moment(y: i32, mo: u32, d: u32, h: u32, mi: u32, sec: u32) -> std::time::SystemTime {
        std::time::SystemTime::from(
            chrono::NaiveDate::from_ymd_opt(y, mo, d)
                .unwrap()
                .and_hms_opt(h, mi, sec)
                .unwrap()
                .and_utc(),
        )
    }

    /// The unit's shot name in an announced path, and the moment it marks.
    #[test]
    fn the_announced_shot_name_maps_to_its_moment() {
        // A zone six hours behind UTC, injected: the test never depends on
        // the process's TZ.
        let west = chrono::FixedOffset::west_opt(6 * 3600).unwrap();
        let at = |p: &str| announced_moments_in(p, &west);
        let utc_of = |p: &str| at(p).map(|m| m.utc);
        let want = Some(utc_moment(2026, 12, 22, 16, 15, 26));
        // The RIF zip of a shot: the name is the file stem, read as UTC...
        assert_eq!(utc_of("/userdata/riff/M2X_261222_161526.zip"), want);
        // ...and the local reading is six hours later in absolute time.
        assert_eq!(
            at("/userdata/riff/M2X_261222_161526.zip").unwrap().local,
            utc_moment(2026, 12, 22, 22, 15, 26)
        );
        // The same shot's video carries the name as a prefix.
        assert_eq!(utc_of("/userdata/riff/M2P_261222_161526_swing.mp4"), want);
        // A shot folder names its files too.
        assert_eq!(utc_of("/userdata/shots/M2X_261222_161526/impact.mp4"), want);
        // The real file names of an MLM2XPRO.
        assert_eq!(
            utc_of("/userdata/riff/M2X_261223_191258_03_00000000_000000A0.zip"),
            Some(utc_moment(2026, 12, 23, 19, 12, 58))
        );
        // V2's RIFF stems and plain unit names carry no shot time.
        assert_eq!(utc_of("/userdata/riff/RIFF_18_12_2026_23_10_31.zip"), None);
        assert_eq!(
            utc_of("/userdata/videos/MLM2-M2X00E2ETEST01_swing.mp4"),
            None
        );
        assert_eq!(utc_of("/userdata/riff/riff.zip"), None);
        // A name whose time cannot be read marks nothing: month 13, hour 25.
        assert_eq!(utc_of("/userdata/riff/M2X_261322_161526.zip"), None);
        assert_eq!(utc_of("/userdata/riff/M2X_261222_251526.zip"), None);
    }

    fn record(number: i32) -> crate::measurement::ShotRecord {
        crate::measurement::ShotRecord {
            shot_number: number,
            result: "Good".into(),
            club: "7I".into(),
            ball_speed: 100.0,
            ..Default::default()
        }
    }

    fn ctx_with_shots(
        tag: &str,
        shots: &[i32],
    ) -> (crate::testdirs::TempDirGuard, SharedContext, Vec<String>) {
        let guard = crate::testdirs::TempDirGuard::new(&format!("v3-files-{tag}"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
        let mut ids = Vec::new();
        for n in shots {
            ctx.record_shot(record(*n));
            ctx.drain_shot_store();
            ids.push(ctx.latest_shot_id().expect("recorded"));
        }
        (guard, ctx, ids)
    }

    fn name_now(offset: chrono::FixedOffset, shift_secs: i64) -> String {
        let at = chrono::Utc::now() + chrono::Duration::seconds(shift_secs);
        format!(
            "/userdata/riff/M2X_{}_03_00000000_0000000A.zip",
            at.with_timezone(&offset).format("%y%m%d_%H%M%S")
        )
    }

    /// At UTC-6 the unit's UTC file name is six hours away from the shot as a
    /// local reading, but exact as a UTC one: the file lands on its shot,
    /// whichever zone the PC is in.
    #[test]
    fn a_utc_name_matches_the_shot_in_a_non_utc_zone() {
        let _lock = match_lock();
        let (_g, ctx, ids) = ctx_with_shots("utc", &[1]);
        let west = chrono::FixedOffset::west_opt(6 * 3600).unwrap();
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        let m = announced_moments_in(&name_now(utc, 0), &west);
        assert_eq!(
            resolve_shot(&ctx, m, Some(81)),
            Ok((ids[0].clone(), MatchedBy::Utc))
        );
    }

    /// A unit whose clock shows local time still matches, by the local reading.
    #[test]
    fn a_local_name_still_matches() {
        let _lock = match_lock();
        let (_g, ctx, ids) = ctx_with_shots("local", &[1]);
        let west = chrono::FixedOffset::west_opt(6 * 3600).unwrap();
        let m = announced_moments_in(&name_now(west, 0), &west);
        assert_eq!(
            resolve_shot(&ctx, m, Some(5)),
            Ok((ids[0].clone(), MatchedBy::Local))
        );
    }

    /// Nothing near in time: the unit's shot number, learned from an earlier
    /// match (unit 81 was app shot 1), finds the shot; an unknown one stays
    /// unmatched and reports the offset.
    #[test]
    fn the_shot_number_is_the_fallback_and_unknown_is_dropped() {
        let _lock = match_lock();
        let (_g, ctx, ids) = ctx_with_shots("number", &[1, 2]);
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        // Shot 2 matches by time and teaches: unit number 82 = app number 2.
        let m = announced_moments_in(&name_now(utc, -1), &utc);
        assert!(resolve_shot(&ctx, m, Some(82)).is_ok());
        // A name an hour away marks no shot, but unit shot 81 is app shot 1.
        let far = announced_moments_in(&name_now(utc, 3600), &utc);
        assert_eq!(
            resolve_shot(&ctx, far, Some(81)),
            Ok((ids[0].clone(), MatchedBy::Number))
        );
        // Unit shot 90 maps to app shot 10: none. No sibling (other number),
        // so nothing matches and the offset to the closest shot is reported.
        let (secs, _was_utc) = resolve_shot(&ctx, far, Some(90))
            .unwrap_err()
            .expect("a shot to compare with");
        assert!(
            (3590..=3610).contains(&secs.abs()),
            "about an hour off, got {secs}"
        );
    }

    /// A unit number that collides with an app one means nothing on its
    /// own: with no learned offset and no sibling to follow, the file is
    /// dropped and the offset to the closest shot is reported.
    #[test]
    fn a_colliding_number_without_a_learned_offset_drops_the_file() {
        let _lock = match_lock();
        let (_g, ctx, _ids) = ctx_with_shots("collide", &[3]);
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        // An hour away: no time match; the unit's shot 3 collides with app
        // shot 3, but nothing has taught the app what the unit's numbers
        // mean, and there is no sibling.
        let far = announced_moments_in(&name_now(utc, 3600), &utc);
        let (secs, _was_utc) = resolve_shot(&ctx, far, Some(3))
            .unwrap_err()
            .expect("a shot to compare with");
        assert!(
            (3590..=3610).contains(&secs.abs()),
            "about an hour off, got {secs}"
        );
    }

    /// The drop reports the closer reading and says which one: the name's
    /// local reading an hour from the shot while its UTC reading is five
    /// hours — the report carries the hour and the unit's local clock.
    #[test]
    fn the_drop_reports_the_closer_reading_and_says_which() {
        let _lock = match_lock();
        let (_g, ctx, _ids) = ctx_with_shots("closer", &[1]);
        let west = chrono::FixedOffset::west_opt(6 * 3600).unwrap();
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        // The name's wall clock is five hours back: as UTC it is five hours
        // from the shot, as the unit's local reading one hour.
        let m = announced_moments_in(&name_now(utc, -5 * 3600), &west);
        let (secs, was_utc) = resolve_shot(&ctx, m, Some(77))
            .unwrap_err()
            .expect("a shot to compare with");
        assert!(!was_utc, "the local reading was the closer one");
        assert!(
            (3590..=3610).contains(&secs.abs()),
            "an hour off, got {secs}"
        );
    }

    /// A file of the same unit shot arriving seconds after its sibling goes
    /// to the sibling's shot, even when its own name matches nothing.
    #[test]
    fn a_file_right_after_its_sibling_follows_it() {
        let _lock = match_lock();
        let (_g, ctx, ids) = ctx_with_shots("sibling", &[7]);
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        let m = announced_moments_in(&name_now(utc, 0), &utc);
        assert!(resolve_shot(&ctx, m, Some(333)).is_ok());
        // Forget the learned number offset: only the sibling is left.
        let key = ctx.session_key();
        for l in LEARNED
            .lock()
            .unwrap()
            .iter_mut()
            .filter(|l| l.session == key)
        {
            l.offset = None;
        }
        let far = announced_moments_in(&name_now(utc, 7200), &utc);
        assert_eq!(
            resolve_shot(&ctx, far, Some(333)),
            Ok((ids[0].clone(), MatchedBy::Sibling))
        );
    }
}
