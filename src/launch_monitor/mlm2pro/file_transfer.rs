//! Chunked shot video/file transfer over CurveZMQ.
//!
//! Wire framing:
//!
//! * Transfer channel **TCP `:64646`**; the CurveZMQ server key for it comes
//!   from **TCP `:64660`** using the same ZMTP mask/XOR bootstrap as the
//!   `:53560` command key.
//! * The device binds a ROUTER socket and the client connects a DEALER socket.
//! * Download chunk size **65536 B**, upload **1048576 B**.
//! * Messages are JSON text:
//!   `InitFileTransfer {filename,is_send,chunk_size}`,
//!   `RequestChunk {chunk_index,stop_transfer}`,
//!   `ChunkInfo {chunk_index,crc32_checksum,last_chunk}`.
//! * A chunk reply is a **2-frame multipart**: frame 0 = `ChunkInfo` JSON,
//!   frame 1 = the raw blob (no header, no magic).
//! * Per-chunk checksum is **CRC-32/ISO-HDLC** (zlib/IEEE 802.3: reflected
//!   polynomial `0xEDB88320`, init/xorout `0xFFFFFFFF`, check value
//!   `0xCBF43926`) over **the blob frame only**.
//! * Aborting sends `RequestChunk {chunk_index, stop_transfer:true}`.
//!
//! Shot videos are announced on the `:32501` event channel by `9012
//! MLMFileReady` carrying `{"FileName","Fps","ShotFrame"}`. There is **no
//! angle discriminator** in the announcement — one file per shot event — so
//! the replay window shows whichever angles the device produced.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::launch_monitor::mlm2pro::curvezmq::{generate_curve_client_keys, CurveDealer};
use crate::logger::{AppLogger, LogLevel};
use crate::state::SharedContext;
use crate::video::{ShotClipDownload, ShotClipSource, VideoFuture};

/// Default TCP port for the chunked file transfer channel.
pub const FILE_TRANSFER_PORT: u16 = 64646;
/// CurveZMQ key bootstrap port for the file transfer channel.
pub const FILE_TRANSFER_KEY_PORT: u16 = 64660;
/// Download chunk size (`64 KiB`).
pub const DOWNLOAD_CHUNK_SIZE: u64 = 65_536;
/// Upload chunk size (`1 MiB`). The bridge only downloads, so this documented
/// protocol constant is compiled for unit tests.
#[cfg(test)]
pub const UPLOAD_CHUNK_SIZE: u64 = 1_048_576;
/// Per-chunk receive deadline; a ~13 MB clip is ~200 chunks.
pub const CHUNK_TIMEOUT_SECS: u64 = 20;
/// How many downloaded clips the cache keeps before rotating the oldest away.
pub const CACHE_KEEP: usize = 12;
/// Hard cap on total downloaded bytes for a single transfer (`256 MiB`).
pub const MAX_TRANSFER_BYTES: u64 = 256 * 1024 * 1024;
/// Hard cap on total chunks in a single transfer.
pub const MAX_CHUNKS: u64 = 8_192;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_SEND_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_CACHE_FILE_NAME_CHARS: usize = 200;
/// Longest chunk header prefix dumped to the trace log.
const MAX_TRACE_HEADER_BYTES: usize = 256;

/// `InitFileTransfer` message payload (test-only wire-shape verification).
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct InitFileTransfer {
    pub filename: String,
    pub is_send: bool,
    pub chunk_size: u64,
}

/// `RequestChunk` message payload (also used as upload ack; test-only).
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RequestChunk {
    pub chunk_index: u64,
    pub stop_transfer: bool,
}

/// `ChunkInfo` metadata frame.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ChunkInfo {
    pub chunk_index: u64,
    pub crc32_checksum: u32,
    pub last_chunk: bool,
}

/// Shot video announcement payload from `9012 MLMFileReady`; `file_name` is the
/// `DeviceFilePath` of `DownloadFileCommandData`.
pub use crate::video::ShotClipAnnouncement as ShotVideoAnnouncement;

// ---------------------------------------------------------------------------
// CRC-32 (ISO-HDLC / zlib / IEEE 802.3)
// ---------------------------------------------------------------------------

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut k = 0;
        while k < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            k += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Compile-time CRC-32 lookup table (reflected polynomial `0xEDB88320`).
const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// CRC-32/ISO-HDLC over `data` — the exact checksum the device puts in
/// `ChunkInfo.crc32_checksum` and verifies with `crc32_fast(blob, size, 0)`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = CRC32_TABLE[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

// ---------------------------------------------------------------------------
// Message codec (pure)
// ---------------------------------------------------------------------------

/// `{"filename":...,"is_send":false,"chunk_size":65536}` for a download.
pub fn encode_init_download(filename: &str, chunk_size: u64) -> String {
    json!({
        "filename": filename,
        "is_send": false,
        "chunk_size": chunk_size,
    })
    .to_string()
}

/// `{"filename":...,"is_send":true,"chunk_size":1048576}` for an upload.
#[cfg(test)]
pub fn encode_init_upload(filename: &str, chunk_size: u64) -> String {
    json!({
        "filename": filename,
        "is_send": true,
        "chunk_size": chunk_size,
    })
    .to_string()
}

/// `{"chunk_index":N,"stop_transfer":false}`.
pub fn encode_request_chunk(chunk_index: u64) -> String {
    json!({ "chunk_index": chunk_index, "stop_transfer": false }).to_string()
}

/// `{"chunk_index":N,"stop_transfer":true}` — the documented abort frame.
pub fn encode_stop_transfer(chunk_index: u64) -> String {
    json!({ "chunk_index": chunk_index, "stop_transfer": true }).to_string()
}

/// Parse the metadata frame of a chunk reply.
pub fn parse_chunk_info(frame: &[u8]) -> Result<ChunkInfo, String> {
    let text = std::str::from_utf8(frame).map_err(|e| format!("chunk info is not utf-8: {e}"))?;
    serde_json::from_str(text).map_err(|e| format!("chunk info parse failed: {e}"))
}

/// Parse a `RequestChunk` ack (upload direction).
#[cfg(test)]
pub fn parse_request_chunk(frame: &[u8]) -> Result<RequestChunk, String> {
    let text =
        std::str::from_utf8(frame).map_err(|e| format!("request chunk is not utf-8: {e}"))?;
    serde_json::from_str(text).map_err(|e| format!("request chunk parse failed: {e}"))
}

/// Validate multipart frame count and extract `(ChunkInfo, blob)` from a chunk
/// reply.
///
/// The native host reads `ChunkInfo` from frame 0 and the blob from frame 1 of
/// every reply and terminates the transfer if it cannot
/// (`04-session-arm-shots-and-files.md` §3.5). A missing
/// blob is therefore an error, not an empty chunk: an empty blob has CRC 0, so
/// a header claiming CRC 0 would otherwise pass and leave a hole in a clip that
/// is then saved as complete. The one exception is an empty terminal chunk
/// (`last_chunk`, CRC 0), where there is no data to lose.
fn extract_chunk_parts(parts: &[Vec<u8>]) -> Result<(ChunkInfo, &[u8]), String> {
    if parts.is_empty() {
        return Err("device sent an empty message".to_string());
    }
    if parts.len() > 2 {
        return Err(format!(
            "expected 2 multipart frames (ChunkInfo + blob), received {}",
            parts.len()
        ));
    }
    let info = parse_chunk_info(&parts[0])?;
    let blob = match parts.len() {
        2 => parts[1].as_slice(),
        _ if info.last_chunk && info.crc32_checksum == 0 => &[],
        _ => {
            return Err(format!(
                "chunk {} arrived without its blob frame",
                info.chunk_index
            ))
        }
    };
    Ok((info, blob))
}

/// What to do after validating one chunk reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkOutcome {
    /// Index and CRC32 both check out; keep requesting.
    Continue,
    /// `last_chunk` was set — the file is complete.
    Finish,
    /// Index mismatch or CRC32 mismatch (the device logs
    /// `"{} Chunk index mismatch…"` / `"{} CRC32 checksum mismatch…"` and
    /// terminates the transfer).
    Abort(String),
}

/// Validate one `[ChunkInfo][blob]` reply against the index we asked for.
pub fn accept_chunk(requested_index: u64, info: &ChunkInfo, blob: &[u8]) -> ChunkOutcome {
    if info.chunk_index != requested_index {
        return ChunkOutcome::Abort(format!(
            "chunk index mismatch: expected {requested_index}, received {}",
            info.chunk_index
        ));
    }
    let actual = crc32(blob);
    if actual != info.crc32_checksum {
        return ChunkOutcome::Abort(format!(
            "CRC32 checksum mismatch on chunk {requested_index}: expected {:08X}, received {actual:08X}",
            info.crc32_checksum
        ));
    }
    if info.last_chunk {
        ChunkOutcome::Finish
    } else {
        ChunkOutcome::Continue
    }
}

/// Parse a `9012 MLMFileReady` shot video announcement.
///
/// Accepts both the bare `{"FileName","Fps","ShotFrame"}` payload and the
/// `{"Data":{…}}` event envelope. `Fps`/`ShotFrame` default to 40 / 120 when
/// absent.
pub fn parse_shot_video_announcement(value: &Value) -> Option<ShotVideoAnnouncement> {
    let data = value.get("Data").unwrap_or(value);
    let file_name = data
        .get("FileName")
        .or_else(|| data.get("fileName"))
        .and_then(Value::as_str)?
        .trim();
    if file_name.is_empty() {
        return None;
    }
    let num = |key: &str, default: u32| {
        data.get(key)
            .and_then(Value::as_u64)
            .map(|v| v as u32)
            .unwrap_or(default)
    };
    Some(ShotVideoAnnouncement {
        file_name: file_name.to_string(),
        fps: num("Fps", 40),
        shot_frame: num("ShotFrame", 120),
    })
}

// ---------------------------------------------------------------------------
// Local cache
// ---------------------------------------------------------------------------

/// `<data_dir>/shot_videos` — where downloaded clips land.
pub fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("shot_videos")
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitise a device-supplied file name into a safe local file name.
///
/// Splits on both `/` and `\` (taking the last non-empty segment), replaces
/// unsafe characters, prefixes Windows reserved device stems, and clamps the
/// result to 200 characters.
pub fn safe_cache_file_name(raw: &str) -> String {
    let base = raw
        .split(['/', '\\'])
        .rfind(|s| !s.is_empty())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        return "shot_video.bin".to_string();
    }

    let stem = trimmed.split('.').next().unwrap_or("");
    let prefixed = if is_windows_reserved_stem(stem) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    };

    let clamped: String = prefixed.chars().take(MAX_CACHE_FILE_NAME_CHARS).collect();
    let final_name = clamped.trim_end_matches('.');
    if final_name.is_empty() {
        "shot_video.bin".to_string()
    } else {
        final_name.to_string()
    }
}

/// Rotate the cache so at most [`CACHE_KEEP`] clips survive.
///
/// Pure over a directory listing: returns the paths to delete, oldest first
/// (by modification time, falling back to name order).
pub fn rotation_victims(entries: &[(PathBuf, std::time::SystemTime)]) -> Vec<PathBuf> {
    if entries.len() <= CACHE_KEEP {
        return Vec::new();
    }
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    sorted.truncate(entries.len() - CACHE_KEEP);
    sorted.into_iter().map(|(p, _)| p).collect()
}

/// Best-effort rotation of `dir`; skips symlinks and `.part.` temp files,
/// logs nothing, never fails the caller.
pub fn rotate_cache(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries = Vec::new();
    for entry in read.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        // `DirEntry::file_type()` does not follow symlinks, so `is_file()` is
        // true only for regular files.
        if !ft.is_file() {
            continue;
        }
        if entry.file_name().to_string_lossy().contains(".part.") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        entries.push((entry.path(), modified));
    }
    for victim in rotation_victims(&entries) {
        let _ = std::fs::remove_file(victim);
    }
}

// ---------------------------------------------------------------------------
// Temp-file RAII guard
// ---------------------------------------------------------------------------

static PART_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_part_path(dest: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut os = dest.as_os_str().to_os_string();
    os.push(format!(".part.{pid}.{seq}"));
    PathBuf::from(os)
}

/// Deletes the temporary `.part` file on any error, timeout, cancellation, or
/// early return unless explicitly [`TempFileGuard::disarm`]ed after rename.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Errors from a `ZMQFileTransfer` download. Never contains key material.
#[derive(Debug)]
pub enum TransferError {
    /// The CurveZMQ key bootstrap on `:64660` failed.
    Key(String),
    /// The `:64646` DEALER handshake failed.
    Handshake(String),
    /// The device answered with something unusable.
    Protocol(String),
    /// Local I/O failed.
    Io(String),
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransferError::Key(e) => write!(f, "file-transfer key bootstrap failed: {e}"),
            TransferError::Handshake(e) => write!(f, "file-transfer handshake failed: {e}"),
            TransferError::Protocol(e) => write!(f, "file-transfer protocol error: {e}"),
            TransferError::Io(e) => write!(f, "file-transfer i/o error: {e}"),
        }
    }
}

impl std::error::Error for TransferError {}

async fn best_effort_stop(logger: &AppLogger, dealer: &mut CurveDealer, chunk_index: u64) {
    let stop = encode_stop_transfer(chunk_index);
    logger.debug(format!("FileTransfer: sending abort {stop}"));
    match tokio::time::timeout(STOP_SEND_TIMEOUT, dealer.send(&[stop.as_bytes()])).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => logger.warn(format!(
            "FileTransfer: abort at chunk {chunk_index} not sent: {e}"
        )),
        Err(_) => logger.warn(format!(
            "FileTransfer: abort at chunk {chunk_index} timed out"
        )),
    }
}

/// Trace the raw `ChunkInfo` header bytes and frame sizes of a chunk reply.
fn trace_chunk_reply(logger: &AppLogger, index: u64, parts: &[Vec<u8>]) {
    // Skip the hex formatting entirely unless trace logging is on.
    if logger.level() < LogLevel::Trace {
        return;
    }
    let sizes: Vec<usize> = parts.iter().map(Vec::len).collect();
    let header = parts.first().map(Vec::as_slice).unwrap_or_default();
    let shown = &header[..header.len().min(MAX_TRACE_HEADER_BYTES)];
    logger.trace(format!(
        "FileTransfer: chunk {index} reply frames={sizes:?} header={shown:02X?}"
    ));
}

/// Download one device file over `:64646` into `dest`.
///
/// Writes into a sibling `.part.<pid>.<seq>` temporary file guarded by an RAII
/// cleanup guard and atomically renames to `dest` only after `last_chunk` is
/// verified and flushed. Runs entirely on the calling Tokio task — callers
/// spawn it so the shot / GSPro loop is never blocked.
pub async fn download_file(
    ctx: &SharedContext,
    ip: &str,
    device_path: &str,
    dest: &Path,
) -> Result<u64, TransferError> {
    let started = Instant::now();
    let result = run_download(&ctx.logger, ip, device_path, dest).await;
    if let Err(e) = &result {
        ctx.logger.error(format!(
            "FileTransfer: {device_path} from {ip} failed after {} ms: {e}",
            started.elapsed().as_millis()
        ));
    }
    result
}

/// [`ShotClipSource`] fetching clips from one MLM2PRO over `ZMQFileTransfer`.
pub struct ZmqClipSource {
    ctx: SharedContext,
    ip: String,
}

impl ZmqClipSource {
    pub fn new(ctx: SharedContext, ip: impl Into<String>) -> Self {
        Self { ctx, ip: ip.into() }
    }
}

impl ShotClipSource for ZmqClipSource {
    fn fetch_clip(
        &self,
        clip: ShotVideoAnnouncement,
        dest: PathBuf,
    ) -> VideoFuture<anyhow::Result<ShotClipDownload>> {
        let (ctx, ip) = (self.ctx.clone(), self.ip.clone());
        Box::pin(async move {
            let bytes = download_file(&ctx, &ip, &clip.file_name, &dest).await?;
            Ok(ShotClipDownload {
                path: dest,
                bytes,
                fps: clip.fps,
            })
        })
    }
}

async fn run_download(
    logger: &AppLogger,
    ip: &str,
    device_path: &str,
    dest: &Path,
) -> Result<u64, TransferError> {
    let started = Instant::now();
    let addr: SocketAddr = ip
        .parse()
        .map(|ip: std::net::IpAddr| SocketAddr::new(ip, FILE_TRANSFER_PORT))
        .map_err(|e| TransferError::Protocol(format!("bad device IP {ip}: {e}")))?;

    logger.info(format!(
        "FileTransfer: started {device_path} from {addr} -> {}",
        dest.display()
    ));

    let server_key = crate::launch_monitor::mlm2pro::kms::fetch_curve_server_key_on_port(
        ip,
        FILE_TRANSFER_KEY_PORT,
    )
    .await
    .map_err(|e| TransferError::Key(e.to_string()))?;
    let keys = generate_curve_client_keys().map_err(|e| TransferError::Key(e.to_string()))?;

    let mut dealer = CurveDealer::connect_with_keys(addr, &server_key, HANDSHAKE_TIMEOUT, keys)
        .await
        .map_err(|e| TransferError::Handshake(e.to_string()))?;

    logger.debug(format!(
        "FileTransfer: connected to {addr} in {} ms",
        started.elapsed().as_millis()
    ));

    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| TransferError::Io(format!("{}: {e}", parent.display())))?;
    }

    let part_path = temp_part_path(dest);
    // Declare the guard BEFORE `file` so on any early return `file` drops
    // (closing its handle) before `temp_guard` removes the file (required on
    // Windows).
    let mut temp_guard = TempFileGuard::new(part_path.clone());
    let mut file = tokio::fs::File::create(&part_path)
        .await
        .map_err(|e| TransferError::Io(format!("{}: {e}", part_path.display())))?;

    let init = encode_init_download(device_path, DOWNLOAD_CHUNK_SIZE);
    logger.debug(format!("FileTransfer: init request {init}"));
    let transfer_started = Instant::now();
    dealer
        .send(&[init.as_bytes()])
        .await
        .map_err(|e| TransferError::Protocol(format!("init send failed: {e}")))?;

    let mut written: u64 = 0;
    let mut index: u64 = 0;
    loop {
        if index >= MAX_CHUNKS {
            best_effort_stop(logger, &mut dealer, index).await;
            return Err(TransferError::Protocol(format!(
                "transfer exceeded maximum chunk limit ({MAX_CHUNKS})"
            )));
        }

        let req = encode_request_chunk(index);
        dealer
            .send(&[req.as_bytes()])
            .await
            .map_err(|e| TransferError::Protocol(format!("chunk {index} request failed: {e}")))?;

        let parts = match tokio::time::timeout(
            Duration::from_secs(CHUNK_TIMEOUT_SECS),
            dealer.recv(),
        )
        .await
        {
            Ok(Ok(parts)) => parts,
            Ok(Err(e)) => {
                best_effort_stop(logger, &mut dealer, index).await;
                return Err(TransferError::Protocol(format!(
                    "chunk {index} recv failed: {e}"
                )));
            }
            Err(_) => {
                best_effort_stop(logger, &mut dealer, index).await;
                return Err(TransferError::Protocol(format!("chunk {index} timed out")));
            }
        };

        trace_chunk_reply(logger, index, &parts);

        let (info, blob) = match extract_chunk_parts(&parts) {
            Ok(parsed) => parsed,
            Err(reason) => {
                logger.warn(format!(
                    "FileTransfer: unexpected reply to chunk {index} ({} frames): {reason}",
                    parts.len()
                ));
                best_effort_stop(logger, &mut dealer, index).await;
                return Err(TransferError::Protocol(format!("chunk {index}: {reason}")));
            }
        };

        let outcome = accept_chunk(index, &info, blob);
        if let ChunkOutcome::Abort(reason) = outcome {
            logger.warn(format!(
                "FileTransfer: rejected chunk {index} ({info:?}, {} blob bytes)",
                blob.len()
            ));
            best_effort_stop(logger, &mut dealer, index).await;
            return Err(TransferError::Protocol(reason));
        }

        let Some(next_written) = written
            .checked_add(blob.len() as u64)
            .filter(|&total| total <= MAX_TRANSFER_BYTES)
        else {
            best_effort_stop(logger, &mut dealer, index).await;
            return Err(TransferError::Protocol(format!(
                "transfer exceeded maximum size limit ({MAX_TRANSFER_BYTES} bytes)"
            )));
        };

        file.write_all(blob)
            .await
            .map_err(|e| TransferError::Io(e.to_string()))?;
        written = next_written;
        if index == 0 {
            logger.debug(format!(
                "FileTransfer: first reply {info:?}, {} blob bytes, after {} ms",
                blob.len(),
                transfer_started.elapsed().as_millis()
            ));
        }
        logger.trace(format!(
            "FileTransfer: chunk {index} ok, {} bytes, {written} total, last={}",
            blob.len(),
            info.last_chunk
        ));

        if outcome == ChunkOutcome::Finish {
            break;
        }
        index += 1;
    }

    file.flush()
        .await
        .map_err(|e| TransferError::Io(e.to_string()))?;
    file.shutdown()
        .await
        .map_err(|e| TransferError::Io(e.to_string()))?;
    drop(file);

    tokio::fs::rename(&part_path, dest).await.map_err(|e| {
        TransferError::Io(format!(
            "rename {} -> {}: {e}",
            part_path.display(),
            dest.display()
        ))
    })?;
    temp_guard.disarm();

    if written == 0 {
        logger.warn(format!("FileTransfer: {device_path} is empty (0 bytes)"));
    }
    logger.debug(format!(
        "FileTransfer: {} chunks, transfer {} ms, total {} ms",
        index + 1,
        transfer_started.elapsed().as_millis(),
        started.elapsed().as_millis()
    ));
    logger.info(format!(
        "FileTransfer: completed {device_path} -> {} ({written} bytes)",
        dest.display()
    ));
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// CRC-32/ISO-HDLC check value: "123456789" -> 0xCBF43926.
    #[test]
    fn crc32_matches_the_iso_hdlc_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
        assert_eq!(crc32(b"abc"), 0x3524_41C2);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    #[test]
    fn crc32_table_head_matches_zlib() {
        // The device's `Crc32Lookup` table starts 0x00000000, 0x77073096, …
        assert_eq!(CRC32_TABLE[0], 0x0000_0000);
        assert_eq!(CRC32_TABLE[1], 0x7707_3096);
        assert_eq!(CRC32_TABLE[2], 0xEE0E_612C);
        assert_eq!(CRC32_TABLE[3], 0x9909_51BA);
        assert_eq!(CRC32_TABLE[255], 0x2D02_EF8D);
    }

    #[test]
    fn init_messages_carry_the_documented_keys() {
        let down: InitFileTransfer =
            serde_json::from_str(&encode_init_download("/dev/clip.mp4", DOWNLOAD_CHUNK_SIZE))
                .expect("json");
        assert_eq!(down.filename, "/dev/clip.mp4");
        assert!(!down.is_send);
        assert_eq!(down.chunk_size, 65_536);

        let up: InitFileTransfer =
            serde_json::from_str(&encode_init_upload("/dev/clip.mp4", UPLOAD_CHUNK_SIZE))
                .expect("json");
        assert_eq!(up.filename, "/dev/clip.mp4");
        assert!(up.is_send);
        assert_eq!(up.chunk_size, 1_048_576);
    }

    #[test]
    fn request_and_stop_frames_round_trip() {
        let req = parse_request_chunk(encode_request_chunk(41).as_bytes()).expect("parse req");
        assert_eq!(req.chunk_index, 41);
        assert!(!req.stop_transfer);

        let stop = parse_request_chunk(encode_stop_transfer(41).as_bytes()).expect("parse stop");
        assert_eq!(stop.chunk_index, 41);
        assert!(stop.stop_transfer);

        let raw = encode_stop_transfer(7);
        assert!(raw.contains("stop_transfer"));
        assert!(raw.contains("true"));
    }

    #[test]
    fn chunk_info_parses_the_documented_frame() {
        let frame = br#"{"chunk_index":12,"crc32_checksum":3421780262,"last_chunk":false}"#;
        let info = parse_chunk_info(frame).expect("must parse");
        assert_eq!(info.chunk_index, 12);
        assert_eq!(info.crc32_checksum, 0xCBF4_3926);
        assert!(!info.last_chunk);

        assert!(parse_chunk_info(b"not json").is_err());
        assert!(parse_chunk_info(b"{}").is_err());
    }

    #[test]
    fn extract_chunk_parts_enforces_frame_count() {
        // Empty message rejected.
        assert!(extract_chunk_parts(&[]).is_err());

        // Standard 2-frame chunk accepted.
        let hdr = br#"{"chunk_index":0,"crc32_checksum":0,"last_chunk":false}"#.to_vec();
        let two_frames = [hdr.clone(), b"abc".to_vec()];
        let (info, blob) = extract_chunk_parts(&two_frames).expect("2 frames");
        assert_eq!(info.chunk_index, 0);
        assert_eq!(blob, b"abc");

        // Extra trailing frames (> 2) rejected (hardening; the device never
        // sends >2 frames per the documented protocol).
        assert!(extract_chunk_parts(&[hdr.clone(), b"abc".to_vec(), b"extra".to_vec()]).is_err());

        // A missing blob frame is an error, whatever CRC the header claims:
        // crc32("") == 0, so a non-final CRC-0 header would pass `accept_chunk`.
        let err = extract_chunk_parts(&[hdr]).expect_err("non-final chunk without blob");
        assert!(err.contains("without its blob frame"), "{err}");
        let last_nonzero = br#"{"chunk_index":1,"crc32_checksum":123,"last_chunk":true}"#.to_vec();
        assert!(extract_chunk_parts(&[last_nonzero]).is_err());
    }

    /// DEF-16: single-frame / final-frame CRC edge cases for the chunked
    /// download path (zero-byte file, exact-multiple file, empty terminal
    /// chunk).
    #[test]
    fn chunk_crc_edge_cases_single_frame_and_final() {
        // Zero-byte file / exact-multiple final chunk, standard 2-frame
        // framing with an EMPTY blob frame and crc32("")==0: Finish.
        let hdr = br#"{"chunk_index":0,"crc32_checksum":0,"last_chunk":true}"#.to_vec();
        let two_frames = [hdr, Vec::new()];
        let (info, blob) = extract_chunk_parts(&two_frames).expect("2-frame empty final");
        assert!(info.last_chunk);
        assert!(blob.is_empty());
        assert_eq!(accept_chunk(0, &info, blob), ChunkOutcome::Finish);

        // Same terminal chunk delivered as a 1-frame reply (no blob frame):
        // accepted (empty blob, crc 0) -> Finish.
        let hdr1 = br#"{"chunk_index":5,"crc32_checksum":0,"last_chunk":true}"#.to_vec();
        let one_frame = [hdr1];
        let (info, blob) = extract_chunk_parts(&one_frame).expect("1-frame empty final");
        assert!(info.last_chunk);
        assert!(blob.is_empty());
        assert_eq!(accept_chunk(5, &info, blob), ChunkOutcome::Finish);

        // Non-empty final chunk (2 frames): data CRC verified, then Finish.
        let data = b"final-bytes";
        let hdr2 = format!(
            "{{\"chunk_index\":7,\"crc32_checksum\":{},\"last_chunk\":true}}",
            crc32(data)
        )
        .into_bytes();
        let two_data = [hdr2, data.to_vec()];
        let (info, blob) = extract_chunk_parts(&two_data).expect("2-frame data final");
        assert_eq!(blob, data);
        assert_eq!(accept_chunk(7, &info, blob), ChunkOutcome::Finish);

        // Corrupted final chunk: CRC mismatch aborts (transfer stops, `.part`
        // never renamed).
        let bad = format!(
            "{{\"chunk_index\":7,\"crc32_checksum\":{},\"last_chunk\":true}}",
            crc32(data) ^ 0xDEAD
        )
        .into_bytes();
        let two_bad = [bad, data.to_vec()];
        let (info, blob) = extract_chunk_parts(&two_bad).expect("2-frame parses");
        assert!(matches!(
            accept_chunk(7, &info, blob),
            ChunkOutcome::Abort(_)
        ));
    }

    #[test]
    fn accept_chunk_validates_index_then_crc_then_last() {
        let blob = b"payload";
        let good = ChunkInfo {
            chunk_index: 3,
            crc32_checksum: crc32(blob),
            last_chunk: false,
        };
        assert_eq!(accept_chunk(3, &good, blob), ChunkOutcome::Continue);

        // Index continuity is checked before the CRC.
        let wrong_index = ChunkInfo {
            chunk_index: 4,
            crc32_checksum: crc32(blob),
            last_chunk: false,
        };
        assert!(matches!(
            accept_chunk(3, &wrong_index, blob),
            ChunkOutcome::Abort(_)
        ));

        // CRC coverage is the blob only.
        let bad_crc = ChunkInfo {
            chunk_index: 3,
            crc32_checksum: crc32(blob) ^ 0xFFFF,
            last_chunk: false,
        };
        match accept_chunk(3, &bad_crc, blob) {
            ChunkOutcome::Abort(msg) => assert!(msg.contains("CRC32"), "{msg}"),
            other => panic!("expected abort, got {other:?}"),
        }

        // `last_chunk` finishes the transfer.
        let last = ChunkInfo {
            chunk_index: 3,
            crc32_checksum: crc32(blob),
            last_chunk: true,
        };
        assert_eq!(accept_chunk(3, &last, blob), ChunkOutcome::Finish);
    }

    #[test]
    fn shot_video_announcement_parses_both_shapes() {
        let bare = json!({ "FileName": "SWING_0001.mp4", "Fps": 30, "ShotFrame": 118 });
        let parsed = parse_shot_video_announcement(&bare).expect("bare model");
        assert_eq!(parsed.file_name, "SWING_0001.mp4");
        assert_eq!(parsed.fps, 30);
        assert_eq!(parsed.shot_frame, 118);

        let enveloped = json!({ "EventID": 9012, "Data": { "FileName": "a.mp4" } });
        let parsed = parse_shot_video_announcement(&enveloped).expect("envelope");
        // Default fps / shot_frame fallback values.
        assert_eq!((parsed.fps, parsed.shot_frame), (40, 120));

        assert!(parse_shot_video_announcement(&json!({"Data":{}})).is_none());
        assert!(parse_shot_video_announcement(&json!({"FileName":"   "})).is_none());
    }

    #[test]
    fn safe_cache_file_name_strips_path_traversal_and_reserved_stems() {
        assert_eq!(safe_cache_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_cache_file_name("/device/dir/clip.mp4"), "clip.mp4");
        assert_eq!(safe_cache_file_name("/device/dir/clip.mp4///"), "clip.mp4");
        assert_eq!(safe_cache_file_name("weird name?.mp4"), "weird_name_.mp4");
        assert_eq!(safe_cache_file_name("..."), "shot_video.bin");
        assert_eq!(safe_cache_file_name(""), "shot_video.bin");
        assert_eq!(safe_cache_file_name("..\\..\\x.mp4"), "x.mp4");
        assert_eq!(safe_cache_file_name("C:\\dir\\sub/clip.mp4"), "clip.mp4");

        // Windows reserved device stems are prefixed.
        assert_eq!(safe_cache_file_name("CON"), "_CON");
        assert_eq!(safe_cache_file_name("con.mp4"), "_con.mp4");
        assert_eq!(safe_cache_file_name("NUL.bin"), "_NUL.bin");
        assert_eq!(safe_cache_file_name("PRN"), "_PRN");
        assert_eq!(safe_cache_file_name("AUX.mp4"), "_AUX.mp4");
        assert_eq!(safe_cache_file_name("COM1.mp4"), "_COM1.mp4");
        assert_eq!(safe_cache_file_name("lpt9.mp4"), "_lpt9.mp4");
        assert_eq!(safe_cache_file_name("COM10.mp4"), "COM10.mp4");

        // Length is clamped to 200 characters.
        let huge = format!("{}.mp4", "a".repeat(250));
        assert_eq!(safe_cache_file_name(&huge).chars().count(), 200);
        let huge_reserved = format!("CON.{}", "a".repeat(250));
        let cleaned_reserved = safe_cache_file_name(&huge_reserved);
        assert!(cleaned_reserved.starts_with("_CON."));
        assert_eq!(cleaned_reserved.chars().count(), 200);
    }

    #[test]
    fn cache_rotation_keeps_the_newest_entries() {
        use std::time::SystemTime;
        let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let entries: Vec<(PathBuf, SystemTime)> = (0..(CACHE_KEEP + 5))
            .map(|i| {
                (
                    PathBuf::from(format!("clip_{i:02}.mp4")),
                    base + std::time::Duration::from_secs(i as u64),
                )
            })
            .collect();
        let victims = rotation_victims(&entries);
        assert_eq!(victims.len(), 5);
        assert_eq!(victims[0], PathBuf::from("clip_00.mp4"));
        assert_eq!(victims[4], PathBuf::from("clip_04.mp4"));

        // At or under the cap nothing is evicted.
        assert!(rotation_victims(&entries[..CACHE_KEEP]).is_empty());
    }

    #[test]
    fn temp_file_guard_cleans_up_unless_disarmed() {
        let dir = std::env::temp_dir().join(format!("mlm2_ft_guard_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let doomed = temp_part_path(&dir.join("clip_a.mp4"));
        std::fs::write(&doomed, b"partial").expect("write doomed");
        {
            let _guard = TempFileGuard::new(doomed.clone());
        }
        assert!(!doomed.exists(), "dropped guard must delete temp file");

        let kept = temp_part_path(&dir.join("clip_b.mp4"));
        std::fs::write(&kept, b"complete").expect("write kept");
        {
            let mut guard = TempFileGuard::new(kept.clone());
            guard.disarm();
        }
        assert!(kept.exists(), "disarmed guard must keep file");

        let _ = std::fs::remove_file(&kept);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn rotate_cache_skips_part_files_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("mlm2_ft_rotate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        // Create CACHE_KEEP + 2 regular clips plus a `.part.` file (and a
        // symlink on Unix); only regular clips beyond CACHE_KEEP may be evicted.
        for i in 0..(CACHE_KEEP + 2) {
            std::fs::write(dir.join(format!("clip_{i:02}.mp4")), b"video").expect("write clip");
        }
        let part_file = dir.join("active.mp4.part.1.0");
        std::fs::write(&part_file, b"in-progress").expect("write part");

        #[cfg(unix)]
        let symlink_path = {
            let link = dir.join("00_oldest_link.mp4");
            std::os::unix::fs::symlink(dir.join("clip_00.mp4"), &link).expect("symlink");
            link
        };

        rotate_cache(&dir);

        assert!(
            part_file.exists(),
            "rotate_cache must not delete .part. temp files"
        );
        #[cfg(unix)]
        assert!(
            symlink_path.symlink_metadata().is_ok(),
            "rotate_cache must ignore symlinks"
        );

        let remaining_clips = std::fs::read_dir(&dir)
            .expect("read_dir")
            .flatten()
            .filter(|e| {
                e.file_type().map(|ft| ft.is_file()).unwrap_or(false)
                    && !e.file_name().to_string_lossy().contains(".part.")
            })
            .count();
        assert_eq!(remaining_clips, CACHE_KEEP);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_dir_lives_under_the_data_dir() {
        let dir = cache_dir(Path::new("/nonexistent/data"));
        assert_eq!(dir, PathBuf::from("/nonexistent/data/shot_videos"));
    }

    #[test]
    fn ports_and_chunk_sizes_match_protocol_constants() {
        assert_eq!(FILE_TRANSFER_PORT, 64646);
        assert_eq!(FILE_TRANSFER_KEY_PORT, 64660);
        assert_eq!(DOWNLOAD_CHUNK_SIZE, 65536);
        assert_eq!(UPLOAD_CHUNK_SIZE, 1_048_576);
        assert_eq!(MAX_TRANSFER_BYTES, 256 * 1024 * 1024);
        assert_eq!(MAX_CHUNKS, 8_192);
    }
}
