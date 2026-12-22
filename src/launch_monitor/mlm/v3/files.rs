//! Shot videos of the experimental LAN modes: event 2038 `FileReady` (9055
//! on FW 6.0.9) ->
//! download with the MLM2PRO's chunk code -> shot clips.
//!
//! The unit announces a file with `{FileType, DeviceFilePath, ShotNumber,
//! Data: {Fps, ShotFrame}}`. File types are the vendor app's: 1 = RIF, 2 =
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
    /// Whose unit announced it: names the temporary clip.
    identity: V3Identity,
    /// Optional hook called on each chunk receive timeout.
    on_chunk_timeout: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

/// Numbers the announced files of a run, one each, so the trace can tell
/// them apart ("file 1", "file 2", ...) without borrowing the attempt's
/// step numbers. Process-wide, like the download queue itself.
static FILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The download queue. One worker runs it, one download at a time and in the
/// order they were announced: the unit serves a single client on the file
/// channel, and a second connection restarts the first transfer.
static QUEUE: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<DownloadJob>> =
    std::sync::OnceLock::new();

/// The queue's worker runs on its own runtime, for the whole process. The
/// offline tests each have a short-lived runtime, and a worker spawned on
/// one of them would die with it, stranding the next test's jobs; in the
/// app this is one extra thread that only downloads ever wake.
static WORKER_RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();

fn queue() -> &'static tokio::sync::mpsc::UnboundedSender<DownloadJob> {
    QUEUE.get_or_init(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let rt = WORKER_RT.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("the download worker runtime")
        });
        rt.spawn(async move {
            while let Some(job) = rx.recv().await {
                run_download(job).await;
            }
        });
        tx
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
    match file.file_type {
        FILE_TYPE_SWING_VIDEO | FILE_TYPE_IMPACT_VIDEO => {}
        FILE_TYPE_RIF => {
            step.ok_with(format!(
                "{about}; RIF files are not downloaded by this app yet"
            ));
            return;
        }
        other => {
            step.ok_with(format!(
                "{about}; unknown file type {other}; left on the unit"
            ));
            return;
        }
    }
    if !ctx.get_settings().video.auto_download_shot_videos {
        step.skip_with(format!("{about}; automatic shot video downloads are disabled"));
        return;
    }
    if ip.trim().is_empty() {
        step.fail(format!("{about}; no unit address is known"));
        return;
    }
    step.ok_with(format!(
        "{about}; {} fps, shot frame {}, shot number {:?}",
        file.fps, file.shot_frame, file.shot_number
    ));
    download(ctx, identity, &trace, ip, &file, ports, number, on_chunk_timeout);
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
        identity,
        on_chunk_timeout,
    };
    if queue().send(job).is_err() {
        trace.note("the file queue is closed; the download was dropped");
    }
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
        identity,
        on_chunk_timeout,
    } = job;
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
            step.ok_with(format!(
                "{} bytes in {elapsed} ms, checksum verified",
                download.bytes
            ));
            ctx.send(BackendCommand::ShotClipReady(ShotClipDownload {
                // Shot Vision is the swing video, Impact Vision the impact
                // video; the shot store attaches them to the newest shot.
                angle: Some(match file.file_type {
                    FILE_TYPE_SWING_VIDEO => SWING_ANGLE,
                    _ => IMPACT_ANGLE,
                }),
                shot_id: None,
                ..download
            }));
        }
        Err(e) => {
            step.fail(format!("after {elapsed} ms: {e:#}"));
            // The clip will not arrive after all: the shot reads as not
            // received instead of waiting for ever.
            ctx.mark_shot_video_failed_by_number(number);
        }
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!((file.file_type, file.device_path.as_str()), (3, "swing.mp4"));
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
}
