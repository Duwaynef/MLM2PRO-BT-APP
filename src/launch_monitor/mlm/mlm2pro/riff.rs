//! `9002 MLMRiffReady` Impact Vision archives.
//!
//! Per shot the MLM2PRO (FW 4.x) produces two artifacts autonomously — there
//! is no capture-control command and no `SetSessionInfo`/`StartSession` flag:
//!
//! * the Down-The-Line swing video, announced by `9012 MLMFileReady` as
//!   `/userdata/riff/videos/RIFF_<ts>.mp4` (downloaded as-is);
//! * the Impact Vision high-speed frames, announced by `9002 MLMRiffReady` as
//!   `/userdata/riff/RIFF_<ts>.zip` — the same `RIFF_<ts>` stem ties both to
//!   the same shot.
//!
//! The zip holds the GS camera's impact frames, in no particular order, as
//! `RIFF_<ts>/gscamOuts/frame_<N>_exp_<E>_gain_<G>.png`, plus `algoResult.json`
//! and other data. The official Android app downloads it over the same
//! `ZMQFileTransfer` channel, renames the frames to `%02d.png` and generates the
//! Impact Vision mp4 **on the phone** (it is never a video file on the device):
//!
//! ```text
//! ffmpeg -y -framerate 3 -i <extracted>/%02d.png -c:v libx264 \
//!        -pix_fmt yuv420p -vf transpose=3 <stem>_impact.mp4
//! ```
//!
//! This module does the same: a minimal ZIP reader (stored + deflate, the
//! only methods the device uses) and the ffmpeg command above, with
//! `libopenh264` before `libx264` as everywhere in this app: the bundled LGPL
//! build only has the former.
//!
//! Legacy FW 3.x `4023 MLMGSStreamEnable` / `2014 VideoFile` are a different
//! (RHost) mechanism and play no part here.

use flate2::read::DeflateDecoder;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

/// Frame rate of the generated Impact Vision video (the official app's
/// `-framerate 3`).
pub const IMPACT_VIDEO_FPS: u32 = 3;

const END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;
const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIRECTORY_SIG: u32 = 0x0201_4b50;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
/// Most bytes one entry may unpack to; a frame is well below 1 MiB.
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// Most entries an archive may have.
const MAX_ENTRIES: usize = 512;
/// Largest ZIP comment the end-of-central-directory scan tolerates.
const MAX_COMMENT_LEN: u64 = 0xFFFF;

/// One central-directory entry.
struct Entry {
    name: String,
    method: u16,
    /// Compressed size, from the central directory (robust against the
    /// data-descriptor variant where the local header carries zeros).
    comp_size: u64,
    crc32: u32,
    local_offset: u64,
}

/// The `RIFF_<timestamp>` stem shared by a shot's swing mp4 and RIFF zip,
/// used to log that both artifacts belong to the same shot.
pub fn riff_stem(file_name: &str) -> String {
    let base = file_name
        .split(['/', '\\'])
        .rfind(|s| !s.is_empty())
        .unwrap_or(file_name);
    match base.rfind('.') {
        Some(dot) if dot > 0 => base[..dot].to_string(),
        _ => base.to_string(),
    }
}

/// Number of an impact frame: `7` for `…/frame_7_exp_8_gain_1.png` and `07.png`.
fn frame_number(name: &str) -> Option<u32> {
    let base = name.rsplit(['/', '\\']).next()?;
    let stem = base.strip_suffix(".png")?;
    let number = stem.strip_prefix("frame_").unwrap_or(stem);
    number.split('_').next()?.parse().ok()
}

/// The impact frames among `entries`, in the order they were taken.
fn impact_frames(entries: &[Entry]) -> Vec<&Entry> {
    let of_gs_camera = |e: &&Entry| e.name.split(['/', '\\']).any(|dir| dir == "gscamOuts");
    let mut frames: Vec<_> = entries
        .iter()
        .filter_map(|e| Some((frame_number(&e.name)?, e)))
        .collect();
    if frames.iter().any(|(_, e)| of_gs_camera(e)) {
        frames.retain(|(_, e)| of_gs_camera(e));
    }
    frames.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.name.cmp(&y.name)));
    frames.into_iter().map(|(_, e)| e).collect()
}

/// Extract the impact frames of a RIFF zip into `out_dir` as `00.png`, `01.png`
/// and so on without gaps, as ffmpeg wants them, and return how many there are.
///
/// No name from the archive is used for a file, so a crafted one cannot escape
/// `out_dir`. Deflate entries are inflated and verified against their central
/// directory CRC-32; stored entries are copied as-is. Anything else — a bad
/// signature, ZIP64, a CRC mismatch — is an error, never a partial extract
/// the caller could mistake for a complete one.
pub fn extract_riff_zip(zip: &Path, out_dir: &Path) -> Result<usize, String> {
    let data = std::fs::read(zip).map_err(|e| format!("cannot read {}: {e}", zip.display()))?;
    let entries = read_central_directory(&data)?;
    if entries.is_empty() {
        return Err("RIFF zip holds no entries".to_string());
    }

    let frames = impact_frames(&entries);
    if frames.is_empty() {
        let names: Vec<_> = entries.iter().take(40).map(|e| e.name.as_str()).collect();
        return Err(format!("RIFF zip holds no impact frames, only {names:?}"));
    }

    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
    for (index, entry) in frames.iter().enumerate() {
        let name = format!("{index:02}.png");
        let payload = read_entry_data(&data, entry)?;
        let mut file = File::create(out_dir.join(&name))
            .map_err(|e| format!("cannot write {name}: {e}"))?;
        file.write_all(&payload)
            .map_err(|e| format!("cannot write {name}: {e}"))?;
    }
    Ok(frames.len())
}

/// Parse the end-of-central-directory record and the central directory that
/// precedes it.
fn read_central_directory(data: &[u8]) -> Result<Vec<Entry>, String> {
    let eocd = find_end_of_central_directory(data)?;
    // 22-byte minimum record: sig, disk numbers, entry counts, cd size/offset,
    // comment length.
    let u16_at = |at: usize| -> Result<u16, String> {
        data.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or_else(|| "truncated end-of-central-directory record".to_string())
    };
    let u32_at = |at: usize| -> Result<u32, String> {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| "truncated end-of-central-directory record".to_string())
    };
    let total = u16_at(eocd + 10)? as usize;
    let cd_size = u32_at(eocd + 12)? as u64;
    let cd_offset = u32_at(eocd + 16)? as u64;
    if total > MAX_ENTRIES && total != u16::MAX as usize {
        return Err(format!("RIFF zip holds too many entries ({total})"));
    }
    if total == u16::MAX as usize || cd_offset == u32::MAX as u64 || cd_size == u32::MAX as u64 {
        return Err("ZIP64 RIFF archives are not supported".to_string());
    }
    let cd = data
        .get(cd_offset as usize..cd_offset.checked_add(cd_size).ok_or("bad cd size")? as usize)
        .ok_or_else(|| "central directory beyond end of file".to_string())?;

    let mut entries = Vec::with_capacity(total);
    let mut pos = 0;
    for _ in 0..total {
        if pos + 46 > cd.len() {
            return Err("truncated central directory".to_string());
        }
        let u16_at = |at: usize| {
            u16::from_le_bytes([cd[at], cd[at + 1]])
        };
        let sig = u32::from_le_bytes([cd[pos], cd[pos + 1], cd[pos + 2], cd[pos + 3]]);
        if sig != CENTRAL_DIRECTORY_SIG {
            return Err(format!(
                "bad central directory signature {sig:08X} at {pos}"
            ));
        }
        let method = u16_at(pos + 10);
        let crc32 = u32::from_le_bytes([cd[pos + 16], cd[pos + 17], cd[pos + 18], cd[pos + 19]]);
        let comp_size =
            u32::from_le_bytes([cd[pos + 20], cd[pos + 21], cd[pos + 22], cd[pos + 23]]) as u64;
        let name_len = u16_at(pos + 28) as usize;
        let extra_len = u16_at(pos + 30) as usize;
        let comment_len = u16_at(pos + 32) as usize;
        let local_offset =
            u32::from_le_bytes([cd[pos + 42], cd[pos + 43], cd[pos + 44], cd[pos + 45]]) as u64;
        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| "bad central directory name length".to_string())?;
        if name_end > cd.len() {
            return Err("central directory name beyond end of file".to_string());
        }
        let name = String::from_utf8_lossy(&cd[name_start..name_end]).into_owned();
        entries.push(Entry {
            name,
            method,
            comp_size,
            crc32,
            local_offset,
        });
        pos = name_end
            .checked_add(extra_len)
            .and_then(|p| p.checked_add(comment_len))
            .ok_or_else(|| "bad central directory record length".to_string())?;
    }
    Ok(entries)
}

/// Locate the end-of-central-directory record by scanning backwards for its
/// signature (the comment can be up to 64 KiB).
fn find_end_of_central_directory(data: &[u8]) -> Result<usize, String> {
    if data.len() < 22 {
        return Err("file too small to be a zip".to_string());
    }
    let highest = data.len() - 22;
    let lowest = highest.saturating_sub(MAX_COMMENT_LEN as usize);
    for start in (lowest..=highest).rev() {
        let sig = u32::from_le_bytes([
            data[start],
            data[start + 1],
            data[start + 2],
            data[start + 3],
        ]);
        if sig == END_OF_CENTRAL_DIR_SIG {
            return Ok(start);
        }
    }
    Err("end-of-central-directory record not found".to_string())
}

/// Read (and for deflate entries, inflate + CRC-verify) one entry's payload
/// through its local file header.
fn read_entry_data(data: &[u8], entry: &Entry) -> Result<Vec<u8>, String> {
    let off = entry.local_offset as usize;
    // Local header: 30-byte fixed part, then name + extra.
    if off + 30 > data.len() {
        return Err(format!("local header of {} beyond end of file", entry.name));
    }
    let sig = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
    if sig != LOCAL_FILE_HEADER_SIG {
        return Err(format!(
            "bad local file header signature {sig:08X} for {}",
            entry.name
        ));
    }
    let name_len = u16::from_le_bytes([data[off + 26], data[off + 27]]) as usize;
    let extra_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
    let start = off
        .checked_add(30)
        .and_then(|p| p.checked_add(name_len))
        .and_then(|p| p.checked_add(extra_len))
        .ok_or_else(|| "bad local header length".to_string())?;
    let end = start
        .checked_add(entry.comp_size as usize)
        .ok_or_else(|| "bad compressed size".to_string())?;
    let compressed = data
        .get(start..end)
        .ok_or_else(|| "entry data beyond end of file".to_string())?;

    let mut payload: Vec<u8> = match entry.method {
        METHOD_STORED => compressed.to_vec(),
        METHOD_DEFLATE => {
            let mut out = Vec::new();
            DeflateDecoder::new(compressed)
                .take(MAX_ENTRY_BYTES + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("inflate of {} failed: {e}", entry.name))?;
            if out.len() as u64 > MAX_ENTRY_BYTES {
                return Err(format!("{} unpacks to too much data", entry.name));
            }
            out
        }
        other => {
            return Err(format!(
                "unsupported zip compression method {other} for {}",
                entry.name
            ))
        }
    };
    let actual = crate::launch_monitor::mlm2pro::file_transfer::crc32(&payload);
    if actual != entry.crc32 {
        return Err(format!(
            "CRC mismatch in {}: expected {:08X}, got {actual:08X}",
            entry.name, entry.crc32
        ));
    }
    payload.shrink_to_fit();
    Ok(payload)
}

/// Read the shot's Impact extras out of the RIFF zip's `algoResult.json`:
/// the unit's own `IsRadarInterfered` and `isSpinConfident` flags, the
/// per-frame ball detections and the per-frame clubhead poses — all mapped
/// into the Impact Vision video's pixel space
/// ([`crate::impact_overlay::logical_to_video`] for the mirrored
/// detections, [`crate::impact_overlay::image_to_video`] for the contour,
/// which is in true image space) and onto the video's frame indexes, so a
/// view never has to know the coordinate traps again.
///
/// The frame mapping is the video assembly's own: [`extract_riff_zip`]
/// sorts the `gscamOuts` frames by their number and renames them `00.png`
/// upwards, so the video's frame `i` is the `i`-th frame number in order. A
/// detection whose frame number is not among the frames the zip holds is
/// dropped — it maps to nothing.
///
/// The device id and serial that `algoResult.json` also carries are never
/// read out, logged or stored. A zip without a readable `algoResult.json`
/// is an error; the caller treats it as "no extras for this shot".
pub fn parse_riff_overlay(zip: &Path) -> Result<crate::impact_overlay::ImpactOverlay, String> {
    use crate::impact_overlay::{
        image_to_video, logical_to_video, BallDot, ClubPose, ImpactOverlay, OverlayFrame,
    };
    use std::collections::BTreeMap;

    let data = std::fs::read(zip).map_err(|e| format!("cannot read {}: {e}", zip.display()))?;
    let entries = read_central_directory(&data)?;
    let entry = entries
        .iter()
        .find(|e| e.name.rsplit(['/', '\\']).next() == Some("algoResult.json"))
        .ok_or_else(|| "RIFF zip holds no algoResult.json".to_string())?;
    let payload = read_entry_data(&data, entry)?;
    let value: serde_json::Value = serde_json::from_slice(&payload)
        .map_err(|e| format!("algoResult.json does not parse: {e}"))?;
    let summary = value.get("ShotSummary").unwrap_or(&value);

    // The zip's frame numbers in the order the video was assembled from.
    let numbers: Vec<u32> = impact_frames(&entries)
        .iter()
        .filter_map(|e| frame_number(&e.name))
        .collect();
    // A detection's frame number to the video's frame index: the position
    // of that number in the sorted list. A number the zip does not hold
    // maps to nothing.
    let video_index = |num: u64| numbers.iter().position(|&n| n == num as u32);
    // One detection result's frame number, when it carries one.
    let frame_of = |dr: &serde_json::Value| {
        dr.get("frame")
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
    };

    let mut by_index: BTreeMap<u32, OverlayFrame> = BTreeMap::new();
    // The frame's entry, made when a detection first names it.
    fn frame_at(by_index: &mut BTreeMap<u32, OverlayFrame>, index: u32) -> &mut OverlayFrame {
        by_index.entry(index).or_insert_with(|| OverlayFrame {
            frame: index,
            ball: None,
            club: None,
        })
    }

    // The ball detections, from the ShotSummary's own list.
    if let Some(dets) = summary.get("gs Detections").and_then(|v| v.as_array()) {
        for det in dets {
            let Some(dr) = det.get("DetectionResult") else {
                continue;
            };
            let (Some(x), Some(y), Some(r)) = (
                dr.get("x").and_then(|v| v.as_f64()),
                dr.get("y").and_then(|v| v.as_f64()),
                dr.get("r").and_then(|v| v.as_f64()),
            ) else {
                continue;
            };
            let Some(num) = frame_of(dr) else { continue };
            let Some(index) = video_index(num) else { continue };
            let [u, v] = logical_to_video(x, y);
            frame_at(&mut by_index, index as u32).ball = Some(BallDot {
                u,
                v,
                r: r as f32,
            });
        }
    }

    // The clubhead poses, from the ClubDataSummary's own list. The three
    // keypoints are mirrored logical space; the contour is true image
    // space. A keypoint at -1 is the detector's "not seen".
    if let Some(dets) = value
        .get("ClubDataSummary")
        .and_then(|c| c.get("gs Detections"))
        .and_then(|v| v.as_array())
    {
        for det in dets {
            let Some(dr) = det.get("DetectionResult") else {
                continue;
            };
            let Some(num) = frame_of(dr) else { continue };
            let Some(index) = video_index(num) else { continue };
            let keypoint = |x_name: &str, y_name: &str| -> Option<[f32; 2]> {
                let x = dr.get(x_name)?.as_f64()?;
                let y = dr.get(y_name)?.as_f64()?;
                (x >= 0.0 && y >= 0.0).then(|| logical_to_video(x, y))
            };
            let mut contour = Vec::new();
            if let Some(pts) = dr.get("BoundaryPts").and_then(|v| v.as_array()) {
                for p in pts {
                    if let (Some(x), Some(y)) = (
                        p.get("BoundaryPt")
                            .and_then(|b| b.get("x"))
                            .and_then(|v| v.as_f64()),
                        p.get("BoundaryPt")
                            .and_then(|b| b.get("y"))
                            .and_then(|v| v.as_f64()),
                    ) {
                        contour.push(image_to_video(x, y));
                    }
                }
            }
            let club = ClubPose {
                head: keypoint("HeadCenterKpntX", "HeadCenterKpntY"),
                toe: keypoint("headToeKpntX", "headToeKpntY"),
                joint: keypoint("ShaftHeadJointKpntX", "ShaftHeadJointKpntY"),
                contour,
            };
            // An empty pose carries nothing: drop it rather than store it.
            if club.head.is_some() || club.toe.is_some() || club.joint.is_some() || !club.contour.is_empty() {
                frame_at(&mut by_index, index as u32).club = Some(club);
            }
        }
    }

    Ok(ImpactOverlay {
        version: crate::impact_overlay::VERSION,
        radar_interfered: summary.get("IsRadarInterfered").and_then(|v| v.as_bool()),
        spin_confident: summary.get("isSpinConfident").and_then(|v| v.as_bool()),
        frames: by_index.into_values().collect(),
    })
}

/// Arguments for the official app's command with `encoder`, run in the directory
/// of the frames: a `%` in its path would be taken for part of the pattern.
fn impact_video_args(encoder: &str, out: &Path) -> Vec<std::ffi::OsString> {
    let fps = IMPACT_VIDEO_FPS.to_string();
    let mut args: Vec<std::ffi::OsString> = [
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-framerate",
        &fps,
        "-i",
        "%02d.png",
        "-c:v",
        encoder,
    ]
    .map(Into::into)
    .to_vec();
    if encoder == "libopenh264" {
        // It has no CRF mode, and its default is meant for video calls.
        args.extend(["-b:v", "4M"].map(Into::into));
    }
    args.extend(
        [
            "-pix_fmt",
            "yuv420p",
            "-vf",
            // yuv420p does not allow odd sizes.
            "transpose=3,scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-movflags",
            "+faststart",
        ]
        .map(Into::into),
    );
    args.push(out.into());
    args
}

/// Generate the Impact Vision mp4 from the extracted GS frames — the official
/// app's command, retried with the next encoder when one is unavailable. `out`
/// has to be absolute. The hardware detection's answer for this job goes
/// first, the software baseline stays the fallback, and a hardware failure is
/// given up at once so the next run does not retry it.
pub fn generate_impact_video(frames: &Path, out: &Path) -> Result<(), String> {
    let exe = crate::video::find_ffmpeg_for_host().ok_or("ffmpeg not found")?;
    let hardware =
        crate::video::hardware::encode_front(crate::video::hardware::Job::ImpactEncode);
    let candidates = crate::video::hardware::encode_candidates(
        crate::video::hardware::Job::ImpactEncode,
    );
    let mut errors = Vec::new();
    for encoder in candidates {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(impact_video_args(encoder, out))
            .current_dir(frames)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        // Replay re-encode: below-normal priority, so audio, the UI and the
        // shot path take the CPU first (the helper owns the Windows flags).
        let output = crate::video::spawn_replay_child(&mut cmd)
            .map_err(|e| format!("failed to spawn ffmpeg: {e}"))?
            .wait_with_output()
            .map_err(|e| format!("failed to run ffmpeg: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        if hardware == Some(encoder) {
            crate::video::hardware::note_runtime_failure(
                crate::video::hardware::Job::ImpactEncode,
            );
        }
        errors.push(format!(
            "{encoder} ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Err(format!("ffmpeg failed: {}", errors.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::file_transfer::crc32;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        // The guard comes first so callers bind it first: it drops last,
        // after everything that uses the folder.
        let guard = crate::testdirs::TempDirGuard::new(&format!("riff-{tag}"));
        let dir = guard.path().to_path_buf();
        (guard, dir)
    }

    /// Build a minimal zip (one stored + one deflate + one json entry) around
    /// `payloads`, with correct sizes, offsets, CRCs and EOCD.
    fn build_zip(dir: &Path, payloads: &[(&str, &[u8], u16)]) -> PathBuf {
        let mut local = Vec::new();
        let mut central = Vec::new();
        let mut entries: Vec<(String, u16, u32, u64, u64)> = Vec::new();
        for (name, payload, method) in payloads {
            let stored: Vec<u8> = match *method {
                METHOD_STORED => payload.to_vec(),
                METHOD_DEFLATE => {
                    let mut encoder =
                        DeflateEncoder::new(Vec::new(), Compression::default());
                    encoder.write_all(payload).unwrap();
                    encoder.finish().unwrap()
                }
                other => panic!("test method {other}"),
            };
            let offset = local.len() as u64;
            local.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
            local.extend_from_slice(&[0u8; 2 + 2]); // version, flags
            local.extend_from_slice(&method.to_le_bytes());
            local.extend_from_slice(&[0u8; 4]); // time, date
            local.extend_from_slice(&crc32(payload).to_le_bytes());
            local.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            local.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            let name_bytes = name.as_bytes();
            local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            local.extend_from_slice(&0u16.to_le_bytes()); // extra len
            local.extend_from_slice(name_bytes);
            local.extend_from_slice(&stored);

            central.extend_from_slice(&CENTRAL_DIRECTORY_SIG.to_le_bytes());
            central.extend_from_slice(&[0u8; 2 + 2]); // made by, version needed
            central.extend_from_slice(&[0u8; 2]); // flags
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&[0u8; 4]); // time, date
            central.extend_from_slice(&crc32(payload).to_le_bytes());
            central.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            central.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0u8; 2 + 2 + 2 + 2]); // extra, comment, disk, internal attrs
            central.extend_from_slice(&[0u8; 4]); // external attrs
            central.extend_from_slice(&(offset as u32).to_le_bytes());
            central.extend_from_slice(name_bytes);
            entries.push((
                name.to_string(),
                *method,
                crc32(payload),
                stored.len() as u64,
                offset,
            ));
        }
        let cd_offset = local.len() as u32;
        let mut zip = local;
        zip.extend_from_slice(&central);
        zip.extend_from_slice(&END_OF_CENTRAL_DIR_SIG.to_le_bytes());
        zip.extend_from_slice(&[0u8; 2 + 2]); // disks
        zip.extend_from_slice(&((entries.len() as u16).to_le_bytes())); // per disk
        zip.extend_from_slice(&((entries.len() as u16).to_le_bytes())); // total
        zip.extend_from_slice(&((central.len() as u32).to_le_bytes()));
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // comment len
        let path = dir.join("RIFF_test.zip");
        std::fs::write(&path, zip).unwrap();
        assert!(!entries.is_empty());
        path
    }

    #[test]
    fn extracts_stored_and_deflate_entries_and_counts_frames() {
        let (_guard, dir) = temp_dir("extract");
        let frames: Vec<u8> = (0u16..300).map(|i| i as u8).collect();
        let zip = build_zip(
            &dir,
            &[
                ("00.png", &frames, METHOD_DEFLATE),
                ("01.png", &frames, METHOD_STORED),
                ("algoResult.json", b"{}", METHOD_DEFLATE),
            ],
        );
        let out = dir.join("frames");
        let count = extract_riff_zip(&zip, &out).expect("extract");
        assert_eq!(count, 2, "two png frames");
        assert_eq!(std::fs::read(out.join("00.png")).unwrap(), frames);
        assert_eq!(std::fs::read(out.join("01.png")).unwrap(), frames);
        assert!(!out.join("algoResult.json").exists());
    }

    /// Names and order as in an archive from the unit.
    #[test]
    fn frames_are_put_in_order_and_renamed_for_ffmpeg() {
        let (_guard, dir) = temp_dir("order");
        let root = "RIFF_14_4_2025_16_17_34";
        let mut names: Vec<(String, String)> = [13, 0, 6, 10, 3, 21, 1, 2]
            .iter()
            .map(|n| (format!("{root}/gscamOuts/frame_{n}_exp_8_gain_1.png"), n.to_string()))
            .collect();
        names.push((format!("{root}/gscamOuts/"), String::new()));
        names.push((format!("{root}/algoResult.json"), "{}".into()));
        names.push((format!("{root}/preview/frame_0.png"), "other".into()));
        let entries: Vec<_> = names
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_bytes(), METHOD_STORED))
            .collect();
        let out = dir.join("frames");
        assert_eq!(extract_riff_zip(&build_zip(&dir, &entries), &out), Ok(8));
        for (index, frame) in ["0", "1", "2", "3", "6", "10", "13", "21"].iter().enumerate() {
            let file = out.join(format!("{index:02}.png"));
            assert_eq!(&std::fs::read_to_string(file).unwrap(), frame);
        }
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 8);

        let zip = build_zip(&dir, &[("a/algoResult.json", b"{}", METHOD_STORED)]);
        let error = extract_riff_zip(&zip, &out).unwrap_err();
        assert!(error.contains("algoResult.json"), "{error}");
    }

    #[test]
    fn entry_names_cannot_escape_the_output_dir() {
        let (_guard, dir) = temp_dir("slip");
        let zip = build_zip(&dir, &[("../7.png", b"x", METHOD_STORED)]);
        let out = dir.join("frames");
        extract_riff_zip(&zip, &out).expect("extract");
        assert!(out.join("00.png").is_file());
        assert!(!dir.join("7.png").exists());
    }

    #[test]
    fn windows_drive_and_stream_names_stay_in_the_output_dir() {
        let (_guard, dir) = temp_dir("drive");
        let entries: [(&str, &[u8], u16); 3] = [
            ("frames/", b"", METHOD_STORED),
            ("C:\\00.png", b"x", METHOD_STORED),
            ("frames/01.png", b"y", METHOD_STORED),
        ];
        let out = dir.join("frames");
        assert_eq!(extract_riff_zip(&build_zip(&dir, &entries), &out), Ok(2));
        let mut names: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["00.png", "01.png"]);
    }

    #[test]
    fn an_entry_that_unpacks_to_too_much_is_refused() {
        let (_guard, dir) = temp_dir("bomb");
        let huge = vec![0u8; MAX_ENTRY_BYTES as usize + 1];
        let zip = build_zip(&dir, &[("00.png", &huge, METHOD_DEFLATE)]);
        let error = extract_riff_zip(&zip, &dir.join("out")).unwrap_err();
        assert!(error.contains("too much data"), "{error}");
    }

    /// A download that broke off anywhere is an error and never a panic.
    #[test]
    fn truncated_and_damaged_archives_never_panic() {
        let (_guard, dir) = temp_dir("truncated");
        let zip = build_zip(
            &dir,
            &[("00.png", b"payload", METHOD_DEFLATE), ("a.json", b"{}", METHOD_STORED)],
        );
        let raw = std::fs::read(&zip).unwrap();
        for len in 0..raw.len() {
            std::fs::write(&zip, &raw[..len]).unwrap();
            assert!(extract_riff_zip(&zip, &dir.join("out")).is_err(), "{len}");
        }
        for at in 0..raw.len() {
            let mut damaged = raw.clone();
            damaged[at] = 0xFF;
            std::fs::write(&zip, &damaged).unwrap();
            let _ = extract_riff_zip(&zip, &dir.join("out"));
        }
    }

    /// Runs the real ffmpeg, in a directory whose name looks like a pattern;
    /// skipped where it or both encoders are missing.
    #[test]
    fn impact_video_is_made_from_the_frames() {
        assert_eq!(
            impact_video_args("libopenh264", Path::new("x"))[8..12],
            ["-c:v", "libopenh264", "-b:v", "4M"]
        );
        let (_guard, dir) = temp_dir("video-%03d");
        for i in 0..4u8 {
            let frame = image::RgbImage::from_pixel(65, 48, image::Rgb([i * 60, 90, 30]));
            frame.save(dir.join(format!("{i:02}.png"))).unwrap();
        }
        let out = dir.join("impact.mp4");
        match generate_impact_video(&dir, &out) {
            Ok(()) => assert!(std::fs::metadata(&out).unwrap().len() > 0),
            Err(e) if e.contains("not found") || e.contains("Unknown encoder") => {
                eprintln!("skipped: {e}");
            }
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn corrupt_crc_and_garbage_are_errors() {
        let (_guard, dir) = temp_dir("corrupt");
        let zip = build_zip(&dir, &[("00.png", b"payload", METHOD_STORED)]);
        // Flip one payload byte: the stored entry's CRC no longer matches.
        let mut raw = std::fs::read(&zip).unwrap();
        let pos = raw.iter().rposition(|b| *b == b'y').expect("payload byte");
        raw[pos] ^= 0xFF;
        std::fs::write(&zip, &raw).unwrap();
        assert!(extract_riff_zip(&zip, &dir.join("out")).is_err());

        std::fs::write(&zip, b"not a zip at all").unwrap();
        assert!(extract_riff_zip(&zip, &dir.join("out")).is_err());
    }

    #[test]
    fn stem_pairs_the_swing_mp4_with_the_riff_zip() {
        assert_eq!(
            riff_stem("/userdata/riff/videos/RIFF_16_12_2026_9_26_12.mp4"),
            "RIFF_16_12_2026_9_26_12"
        );
        assert_eq!(
            riff_stem("/userdata/riff/RIFF_16_12_2026_9_26_12.zip"),
            "RIFF_16_12_2026_9_26_12"
        );
    }

    /// The overlay reader takes only the two quality flags out of
    /// `algoResult.json` — the device id and serial that file also carries
    /// never leave it.
    #[test]
    fn the_overlay_reads_only_the_quality_flags() {
        let (_guard, dir) = temp_dir("overlay");
        let algo = r#"{
            "ShotSummary": {
                "IsRadarInterfered": true,
                "isSpinConfident": false,
                "deviceId": "must-not-appear",
                "deviceSerial": "must-not-appear"
            },
            "ClubDataSummary": { "gsImpactFrame": 9.5 }
        }"#;
        let zip = build_zip(
            &dir,
            &[
                ("RIFF_test/gscamOuts/frame_0_exp_8_gain_1.png", b"png", METHOD_STORED),
                ("RIFF_test/algoResult.json", algo.as_bytes(), METHOD_DEFLATE),
            ],
        );
        let overlay = parse_riff_overlay(&zip).expect("parse");
        assert_eq!(overlay.radar_interfered, Some(true));
        assert_eq!(overlay.spin_confident, Some(false));
        // No detections in this summary: no frames.
        assert!(overlay.frames.is_empty());
        // The serial and device id are stored nowhere: the side car holds
        // only the flags.
        let json = serde_json::to_string(&overlay).unwrap();
        assert!(!json.contains("must-not-appear"), "{json}");
    }

    /// The ball detections map onto the video's own frames and pixel space:
    /// the video's frame `i` is the `i`-th sorted frame number — exactly
    /// what [`extract_riff_zip`] renames them to — and the mirrored logical
    /// coordinates become the video's (`u = 479 − y`, `v = x`). A detection
    /// whose frame number the zip does not hold is dropped.
    #[test]
    fn the_ball_detections_map_onto_the_video() {
        let (_guard, dir) = temp_dir("overlay-ball");
        let algo = r#"{
            "ShotSummary": {
                "gs Detections": [
                    {"DetectionResult": {"frame": 0,  "x": 494.5, "y": 236.5, "r": 25.0}},
                    {"DetectionResult": {"frame": 11, "x": 435.0, "y": 239.0, "r": 25.0}},
                    {"DetectionResult": {"frame": 99, "x": 100.0, "y": 100.0, "r": 5.0}},
                    {"DetectionResult": {"frame": 2,  "x": 460.0, "y": 237.0, "r": 24.0}}
                ]
            }
        }"#;
        // The frames out of archive order, as the device writes them.
        let payloads: Vec<(&str, &[u8], u16)> = vec![
            ("RIFF_test/gscamOuts/frame_11_exp_8_gain_1.png", b"p11", METHOD_STORED),
            ("RIFF_test/algoResult.json", algo.as_bytes(), METHOD_STORED),
            ("RIFF_test/gscamOuts/frame_0_exp_8_gain_1.png", b"p0", METHOD_STORED),
            ("RIFF_test/gscamOuts/frame_2_exp_8_gain_1.png", b"p2", METHOD_STORED),
            ("RIFF_test/gscamOuts/frame_1_exp_8_gain_1.png", b"p1", METHOD_STORED),
        ];
        let zip = build_zip(&dir, &payloads);
        let overlay = parse_riff_overlay(&zip).expect("parse");
        // Sorted frame numbers [0, 1, 2, 11]: the detections land on video
        // indexes 0, 2 and 3; the frame-99 detection maps to nothing.
        assert_eq!(overlay.frames.len(), 3);
        assert_eq!(overlay.frames[0].frame, 0);
        let b = overlay.frames[0].ball.expect("ball at frame 0");
        assert!((b.u - 242.5).abs() < 0.01 && (b.v - 494.5).abs() < 0.01 && (b.r - 25.0).abs() < 0.01, "{b:?}");
        assert_eq!(overlay.frames[1].frame, 2);
        let b = overlay.frames[1].ball.expect("ball at frame 2");
        assert!((b.u - 242.0).abs() < 0.01 && (b.v - 460.0).abs() < 0.01, "{b:?}");
        assert_eq!(overlay.frames[2].frame, 3);
        let b = overlay.frames[2].ball.expect("ball at frame 11");
        assert!((b.u - 240.0).abs() < 0.01 && (b.v - 435.0).abs() < 0.01, "{b:?}");
    }

    /// The clubhead poses map onto the video the same way: the keypoints
    /// are mirrored logical (u = 479 − y, v = x), the contour true image
    /// (u = 479 − y, v = 639 − x), a keypoint at -1 is "not seen", and a
    /// ball and a club detection of one frame share that frame.
    #[test]
    fn the_club_poses_map_onto_the_video() {
        let (_guard, dir) = temp_dir("overlay-club");
        let algo = r#"{
            "ShotSummary": {
                "gs Detections": [
                    {"DetectionResult": {"frame": 2, "x": 460.0, "y": 237.0, "r": 24.0}}
                ]
            },
            "ClubDataSummary": {
                "gs Detections": [
                    {"DetectionResult": {
                        "frame": 2,
                        "time": -0.008,
                        "HeadCenterKpntX": 224.4,
                        "HeadCenterKpntY": 319.2,
                        "headToeKpntX": -1.0,
                        "headToeKpntY": -1.0,
                        "ShaftHeadJointKpntX": 241.0,
                        "ShaftHeadJointKpntY": 380.0,
                        "BoundaryPts": [
                            {"BoundaryPt": {"x": 407.0, "y": 370.0}},
                            {"BoundaryPt": {"x": 411.0, "y": 365.0}},
                            {"BoundaryPt": {"x": 417.0, "y": 359.0}}
                        ]
                    }}
                ]
            }
        }"#;
        let payloads: Vec<(&str, &[u8], u16)> = vec![
            ("RIFF_test/algoResult.json", algo.as_bytes(), METHOD_STORED),
            ("RIFF_test/gscamOuts/frame_0_exp_8_gain_1.png", b"p0", METHOD_STORED),
            ("RIFF_test/gscamOuts/frame_1_exp_8_gain_1.png", b"p1", METHOD_STORED),
            ("RIFF_test/gscamOuts/frame_2_exp_8_gain_1.png", b"p2", METHOD_STORED),
        ];
        let zip = build_zip(&dir, &payloads);
        let overlay = parse_riff_overlay(&zip).expect("parse");
        assert_eq!(overlay.frames.len(), 1);
        let frame = &overlay.frames[0];
        assert_eq!(frame.frame, 2);
        // The ball and the club of frame 2 share the one video frame.
        let b = frame.ball.expect("ball");
        assert!((b.u - 242.0).abs() < 0.01 && (b.v - 460.0).abs() < 0.01, "{b:?}");
        let club = frame.club.as_ref().expect("club");
        // Head: logical (224.4, 319.2) -> video (159.8, 224.4).
        let h = club.head.expect("head");
        assert!((h[0] - 159.8).abs() < 0.01 && (h[1] - 224.4).abs() < 0.01, "{h:?}");
        // A toe at -1 is the detector's "not seen".
        assert_eq!(club.toe, None);
        // Joint: logical (241.0, 380.0) -> video (99.0, 241.0).
        let j = club.joint.expect("joint");
        assert!((j[0] - 99.0).abs() < 0.01 && (j[1] - 241.0).abs() < 0.01, "{j:?}");
        // Contour: image (407.0, 370.0) -> video (109.0, 232.0).
        assert_eq!(club.contour.len(), 3);
        let c0 = club.contour[0];
        assert!((c0[0] - 109.0).abs() < 0.01 && (c0[1] - 232.0).abs() < 0.01, "{c0:?}");
    }

    /// A zip whose `algoResult.json` is missing, damaged or carries no flags
    /// is an error or empty flags — never a panic, and never a wrong flag.
    #[test]
    fn the_overlay_survives_a_zip_without_readable_data() {
        let (_guard, dir) = temp_dir("overlay-missing");
        // No algoResult.json at all.
        let zip = build_zip(
            &dir,
            &[("RIFF_test/gscamOuts/frame_0_exp_8_gain_1.png", b"png", METHOD_STORED)],
        );
        assert!(parse_riff_overlay(&zip).is_err());
        // algoResult.json that does not parse.
        let zip = build_zip(
            &dir,
            &[("RIFF_test/algoResult.json", b"{not json", METHOD_STORED)],
        );
        assert!(parse_riff_overlay(&zip).is_err());
        // A summary without the flags: both read as no flag.
        let zip = build_zip(
            &dir,
            &[(
                "RIFF_test/algoResult.json",
                br#"{"ShotSummary": {"BallSpeed": 20.0}}"#,
                METHOD_STORED,
            )],
        );
        let overlay = parse_riff_overlay(&zip).expect("parse");
        assert_eq!(overlay.radar_interfered, None);
        assert_eq!(overlay.spin_confident, None);
    }

    /// The parser against a **real** RIFF zip — a manual check, never run
    /// in CI: the zip carries the unit's serial, so it never comes near the
    /// repository. Set `MLM2PRO_REAL_RIFF_ZIP` to a zip's path (a copy, the
    /// research ones are read-only) and the test parses it and asserts the
    /// invariants the pixel verification established on real frames: every
    /// mapped detection inside the video's bounds, the frames in order, the
    /// clubhead inside its own contour. With `MLM2PRO_REAL_RIFF_OUT` set,
    /// the parsed side car is written there for a GUI check.
    #[test]
    fn a_real_zip_parses_into_video_space() {
        let Ok(zip) = std::env::var("MLM2PRO_REAL_RIFF_ZIP") else {
            eprintln!("skipped: MLM2PRO_REAL_RIFF_ZIP not set");
            return;
        };
        let overlay = parse_riff_overlay(Path::new(&zip)).expect("a real zip parses");
        assert_eq!(overlay.version, crate::impact_overlay::VERSION);
        assert!(
            !overlay.frames.is_empty(),
            "a real shot carries detections"
        );
        let mut last: Option<u32> = None;
        let mut with_ball = 0;
        let mut with_club = 0;
        for f in &overlay.frames {
            if let Some(l) = last {
                assert!(f.frame > l, "the frames stay in video order");
            }
            last = Some(f.frame);
            if let Some(b) = f.ball {
                with_ball += 1;
                assert!(b.u.is_finite() && b.v.is_finite() && b.r > 0.0, "{b:?}");
                assert!(
                    (0.0..=crate::impact_overlay::VIDEO_WIDTH).contains(&b.u)
                        && (0.0..=crate::impact_overlay::VIDEO_HEIGHT).contains(&b.v),
                    "the ball stays inside the video: {b:?}"
                );
            }
            if let Some(club) = &f.club {
                with_club += 1;
                assert!(!club.contour.is_empty(), "a pose carries a contour");
                for p in &club.contour {
                    assert!(
                        (0.0..=crate::impact_overlay::VIDEO_WIDTH).contains(&p[0])
                            && (0.0..=crate::impact_overlay::VIDEO_HEIGHT).contains(&p[1]),
                        "the contour stays inside the video: {p:?}"
                    );
                }
                // The head centre is the contour's own middle: inside it.
                if let Some(h) = club.head {
                    let xs: Vec<f32> = club.contour.iter().map(|p| p[0]).collect();
                    let ys: Vec<f32> = club.contour.iter().map(|p| p[1]).collect();
                    let (min_x, max_x) = (
                        xs.iter().cloned().fold(f32::INFINITY, f32::min),
                        xs.iter().cloned().fold(f32::NEG_INFINITY, f32::max),
                    );
                    let (min_y, max_y) = (
                        ys.iter().cloned().fold(f32::INFINITY, f32::min),
                        ys.iter().cloned().fold(f32::NEG_INFINITY, f32::max),
                    );
                    assert!(
                        h[0] >= min_x && h[0] <= max_x && h[1] >= min_y && h[1] <= max_y,
                        "the head sits inside its contour: {h:?} in [{min_x},{max_x}]x[{min_y},{max_y}]"
                    );
                }
            }
        }
        assert!(with_ball > 0 || with_club > 0, "the shot carries detections");
        if let Ok(out) = std::env::var("MLM2PRO_REAL_RIFF_OUT") {
            let json = serde_json::to_vec_pretty(&overlay).expect("serialize");
            std::fs::write(&out, json).expect("write the side car for the GUI check");
            eprintln!("side car written to {out}");
        }
    }
}