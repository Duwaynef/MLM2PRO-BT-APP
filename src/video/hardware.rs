//! Detection of the decode and encode hardware this computer actually has.
//!
//! `-hwaccel auto` is never used: on some drivers it crashes ffmpeg, and its
//! guess is not the app's to make. Instead the app measures with its own
//! `ffmpeg`: a short decode, an impact-size encode and a long re-encode —
//! each against the software baseline and each hardware candidate in turn.
//! A candidate that crashes or fails simply does not answer; hardware is
//! preferred only where it measured no slower than software — slower
//! hardware is never preferred, whatever it is. The "Graphics card" decode
//! choice is the user asking for slower hardware anyway: it uses the best
//! answering candidate however slow it measured, and software takes over
//! when no candidate answered or a clip fails to decode with one.
//!
//! The result is remembered with the context it was measured in (app
//! version, `ffmpeg` path and version): a change of any of them invalidates
//! it, a stored result that found no hardware is re-checked quietly at
//! startup, and a job that fails at runtime gives up its hardware at once,
//! so the next run does not retry a decoder or encoder that broke.
//!
//! The jobs read the current answer without a handle to the settings: the
//! settings funnel ([`SharedContext::update_settings`](crate::state::SharedContext::update_settings))
//! mirrors the choices and the stored result into [`STATE`], and startup
//! registers the context [`note_runtime_failure`] clears the stored result
//! through.

use super::ffmpeg::find_ffmpeg_for_host;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What a detection result is for. The three jobs measure what they cost: a
/// short decode (playback start), an impact-size encode and a long re-encode
/// (the phone's and the swing's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Decode,
    ImpactEncode,
    Reencode,
}

impl Job {
    pub fn label(self) -> &'static str {
        match self {
            Self::Decode => "decode",
            Self::ImpactEncode => "impact encode",
            Self::Reencode => "re-encode",
        }
    }
}

/// One job's measured result: what the software baseline took, what the
/// hardware candidate took, and which one won.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobResult {
    /// The hardware that won the measurement, `None` when software is the
    /// faster choice or no hardware answered.
    pub hardware: Option<String>,
    /// The software baseline in milliseconds.
    pub software_ms: u64,
    /// The winning hardware in milliseconds, when there is one.
    pub hardware_ms: Option<u64>,
    /// The fastest hardware candidate that answered at all, however slow it
    /// measured: what the "Graphics card" decode choice uses. `None` when no
    /// candidate answered. A stored result without this key (measured before
    /// the choice existed) reads as `None`.
    #[serde(default)]
    pub best_responding: Option<String>,
}

impl JobResult {
    /// Software only: the baseline, and nothing that beat it.
    fn software(software_ms: u64) -> Self {
        Self {
            hardware: None,
            software_ms,
            hardware_ms: None,
            best_responding: None,
        }
    }
}

/// What detection found, with the context it was found in. A change of the
/// app version or of the `ffmpeg` it was measured with invalidates it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Detection {
    pub app_version: String,
    pub ffmpeg: String,
    pub ffmpeg_version: String,
    pub decode: JobResult,
    pub impact_encode: JobResult,
    pub reencode: JobResult,
}

impl Detection {
    /// Whether the stored result was measured with this app and this `ffmpeg`.
    fn matches(&self, app_version: &str, ffmpeg: &str, ffmpeg_version: &str) -> bool {
        self.app_version == app_version
            && self.ffmpeg == ffmpeg
            && self.ffmpeg_version == ffmpeg_version
    }

    /// Whether nothing hardware was found for any job: the quiet startup
    /// re-check looks for hardware that appeared since.
    fn software_only(&self) -> bool {
        self.decode.hardware.is_none()
            && self.impact_encode.hardware.is_none()
            && self.reencode.hardware.is_none()
    }
}

/// The decode accelerators, in the order they are tried. A platform without
/// one simply has it fail, and the next is tried.
const DECODE_CANDIDATES: [&str; 4] = ["d3d11va", "videotoolbox", "vaapi", "cuda"];

/// The hardware encoders, in the order they are tried.
const ENCODE_CANDIDATES: [&str; 4] = ["h264_nvenc", "h264_qsv", "h264_amf", "h264_videotoolbox"];

/// The software baseline, in the order the app encodes with them: the first
/// that answers is the baseline the hardware is measured against, and both
/// stay the fallback of every encode job.
const SOFTWARE_ENCODERS: [&str; 2] = ["libopenh264", "libx264"];

/// What the decode accelerator is now. [`DecodeAccel::Undetected`] stands
/// for "nothing measured yet": the platform's own default stands in until
/// detection answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeAccel {
    Undetected,
    Software,
    Hardware(&'static str),
}

#[derive(Default)]
struct State {
    decode_choice: crate::settings::HwAccelChoice,
    encode_choice: crate::settings::HwAccelChoice,
    detection: Option<Detection>,
    running: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    decode_choice: crate::settings::HwAccelChoice::Auto,
    encode_choice: crate::settings::HwAccelChoice::Auto,
    detection: None,
    running: false,
});

/// The context runtime failures are cleared through, registered at startup.
/// unset in tests, where [`note_runtime_failure`] then only updates the run.
static CTX: OnceLock<crate::state::SharedContext> = OnceLock::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Mirror the settings into the detection state: the choices the user made
/// and the stored result. Called whenever the settings change, so the jobs
/// read the current answer without a handle to the settings.
pub fn sync_settings(video: &crate::settings::VideoSettings) {
    #[cfg(test)]
    {
        // Tests that read the mirrored state hold [`state_lock_for_tests`],
        // so a settings funnel write cannot land inside their critical
        // section. Holders of that lock call [`sync_settings_inner`]
        // directly. This is deliberately NOT the failure-flag lock
        // (`ffmpeg::lock_for_tests`): a stub test holds that one while its
        // own reading thread mirrors a settings write through the funnel,
        // and one lock for both would deadlock the thread against its own
        // test.
        let _guard = state_lock_for_tests();
        sync_settings_inner(video);
    }
    #[cfg(not(test))]
    {
        sync_settings_inner(video);
    }
}

/// Test hook: the lock keeping the settings funnel's mirror out of a test's
/// critical section — the detection state's counterpart of
/// [`ffmpeg::lock_for_tests`], which keeps the global failure flag's watchers
/// out of theirs. The two are separate locks on purpose; see
/// [`sync_settings`].
#[cfg(test)]
pub(crate) fn state_lock_for_tests() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn sync_settings_inner(video: &crate::settings::VideoSettings) {
    let mut state = state();
    state.decode_choice = video.decode_hardware;
    state.encode_choice = video.encode_hardware;
    state.detection = video.hw_detection.clone();
}

/// Register the context the runtime failures and the detection results are
/// written through. The first registration stands; startup calls it once.
pub fn register_context(ctx: crate::state::SharedContext) {
    let _ = CTX.set(ctx);
}

/// A stored name that is not one of the fixed candidates: it answers nothing,
/// so software stands in.
fn static_name(name: &str, candidates: &[&'static str]) -> Option<&'static str> {
    candidates
        .iter()
        .copied()
        .find(|candidate| *candidate == name)
}

/// What the decode accelerator is now: the user's choice over what detection
/// found. The run-scoped failure flag is applied by the callers, as before.
///
/// "Graphics card" asks for hardware even where detection measured it slower:
/// it uses the best working decoder detection found (`best_responding`), with
/// the winner standing in for a stored result measured before that field
/// existed. Detection that found no working decoder answers software, and
/// until something was measured the platform default stands in.
pub fn decode_accel() -> DecodeAccel {
    let state = state();
    if state.decode_choice == crate::settings::HwAccelChoice::Software {
        return DecodeAccel::Software;
    }
    let detection = state.detection.as_ref();
    let measured = match state.decode_choice {
        crate::settings::HwAccelChoice::GraphicsCard => detection.and_then(|d| {
            d.decode
                .best_responding
                .as_deref()
                .or(d.decode.hardware.as_deref())
        }),
        _ => detection.and_then(|d| d.decode.hardware.as_deref()),
    };
    match measured {
        Some(hw) => {
            static_name(hw, &DECODE_CANDIDATES).map_or(DecodeAccel::Software, DecodeAccel::Hardware)
        }
        None if detection.is_some() => DecodeAccel::Software,
        None => DecodeAccel::Undetected,
    }
}

/// The hardware encoder an encode job starts with, before the software
/// fallbacks — `None` for software or while nothing was measured.
pub fn encode_front(job: Job) -> Option<&'static str> {
    let state = state();
    if state.encode_choice == crate::settings::HwAccelChoice::Software {
        return None;
    }
    let stored = state.detection.as_ref()?;
    let result = match job {
        Job::Decode => &stored.decode,
        Job::ImpactEncode => &stored.impact_encode,
        Job::Reencode => &stored.reencode,
    };
    let hw = result.hardware.as_deref()?;
    static_name(hw, &ENCODE_CANDIDATES)
}

/// The encode candidates a job tries: the hardware detection found for it
/// first, when the choice allows it, and the software baseline always after.
pub fn encode_candidates(job: Job) -> Vec<&'static str> {
    let mut candidates = Vec::with_capacity(3);
    if let Some(hw) = encode_front(job) {
        candidates.push(hw);
    }
    candidates.extend(SOFTWARE_ENCODERS);
    candidates
}

/// A hardware job failed at runtime: software takes over for this run, the
/// stored result forgets the hardware, and the log says so. Without a
/// registered context (the tests') it only updates the run.
///
/// A decode failure forgets the stored decoder both ways — the winner and
/// the best answering one the "Graphics card" choice reads — so the next run
/// does not retry a decoder that broke.
pub fn note_runtime_failure(job: Job) {
    let Some(ctx) = CTX.get() else {
        return;
    };
    let had = {
        let stored = ctx.get_settings().video.hw_detection.clone();
        let Some(mut stored) = stored else {
            return;
        };
        let result = match job {
            Job::Decode => &mut stored.decode,
            Job::ImpactEncode => &mut stored.impact_encode,
            Job::Reencode => &mut stored.reencode,
        };
        let had = result.hardware.take().is_some();
        let had_slow = job == Job::Decode && result.best_responding.take().is_some();
        had || had_slow
    };
    if !had {
        return;
    }
    ctx.update_settings(|s| {
        if let Some(stored) = s.video.hw_detection.as_mut() {
            match job {
                Job::Decode => {
                    stored.decode.hardware = None;
                    stored.decode.best_responding = None;
                }
                Job::ImpactEncode => stored.impact_encode.hardware = None,
                Job::Reencode => stored.reencode.hardware = None,
            }
        }
    });
    ctx.logger.info(format!(
        "Video hardware: the {} hardware failed at runtime; software takes over \
         and the stored result forgets it",
        job.label()
    ));
}

/// Start detection if it is due, on its own thread: no stored result, a
/// stored result that no longer matches this app or `ffmpeg`, or — quietly —
/// a stored result that found no hardware at all, in case hardware appeared
/// since. `force` runs it whatever the stored result says (the "Check
/// Again" button).
pub fn ensure_detection(ctx: crate::state::SharedContext, force: bool) {
    register_context(ctx.clone());
    let mut state = state();
    if state.running {
        return;
    }
    state.running = true;
    drop(state);
    std::thread::spawn(move || detect(ctx, force));
}

/// The `ffmpeg` version's first line, the identity the stored result carries.
fn ffmpeg_version(exe: &Path) -> String {
    let mut cmd = std::process::Command::new(exe);
    crate::process::no_console(&mut cmd);
    let output = cmd
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();
    output
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8(out.stdout)
                .ok()
                .and_then(|text| text.lines().next().map(str::to_string))
        })
        .unwrap_or_default()
}

fn detect(ctx: crate::state::SharedContext, force: bool) {
    let Some(exe) = find_ffmpeg_for_host() else {
        ctx.logger
            .info("Video hardware: no ffmpeg found; nothing to detect");
        state().running = false;
        return;
    };
    let version = ffmpeg_version(&exe);
    let stored = ctx.get_settings().video.hw_detection.clone();
    if !force {
        if let Some(stored) = &stored {
            let current = stored.matches(
                env!("CARGO_PKG_VERSION"),
                &exe.display().to_string(),
                &version,
            );
            if current && !stored.software_only() {
                // The stored answer stands: nothing changed under it.
                state().running = false;
                return;
            }
            if current {
                ctx.logger
                    .info("Video hardware: the stored result found no hardware; checking again");
            }
        }
    }
    let Some(result) = run_detection(&exe, &ctx.data_dir, &ctx.logger) else {
        ctx.logger
            .info("Video hardware: detection could not run; the app keeps its defaults");
        state().running = false;
        return;
    };
    ctx.logger.info(format!(
        "Video hardware: decode {} (software {} ms{}); impact encode {} (software {} ms{}); \
         re-encode {} (software {} ms{})",
        result.decode.hardware.as_deref().unwrap_or("software"),
        result.decode.software_ms,
        ms_note(result.decode.hardware_ms),
        result
            .impact_encode
            .hardware
            .as_deref()
            .unwrap_or("software"),
        result.impact_encode.software_ms,
        ms_note(result.impact_encode.hardware_ms),
        result.reencode.hardware.as_deref().unwrap_or("software"),
        result.reencode.software_ms,
        ms_note(result.reencode.hardware_ms),
    ));
    ctx.update_settings(|s| s.video.hw_detection = Some(result));
    state().running = false;
}

fn ms_note(hardware_ms: Option<u64>) -> String {
    hardware_ms.map_or_else(String::new, |ms| format!(", hardware {ms} ms"))
}

/// The measurement itself: a test clip, then the three jobs. `None` when no
/// test clip could be made — without one there is nothing to measure.
fn run_detection(
    exe: &Path,
    data_dir: &Path,
    logger: &crate::logger::AppLogger,
) -> Option<Detection> {
    let dir = data_dir.join("hw-detect");
    std::fs::create_dir_all(&dir).ok()?;
    let clip = dir.join("test.mp4");
    // 6 s at 10 fps: 60 frames, small enough to measure quickly. mpeg4 is
    // in every ffmpeg build; the bundled Windows ffmpeg has no libx264.
    let made = run_timed(
        exe,
        &[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10",
            "-t",
            "6",
            "-c:v",
            "mpeg4",
            "-q:v",
            "8",
            clip.to_str()?,
        ],
        crate::video::memtrace::Job::Encode,
        "test.mp4",
    );
    if made.is_none() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let clip_str = clip.to_string_lossy().to_string();
    let decode = measure_decode(exe, &clip_str, logger);
    let impact_encode = measure_encode(exe, &clip_str, Some(30), logger);
    let reencode = measure_encode(exe, &clip_str, None, logger);
    let _ = std::fs::remove_dir_all(&dir);
    Some(Detection {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        ffmpeg: exe.display().to_string(),
        ffmpeg_version: ffmpeg_version(exe),
        decode,
        impact_encode,
        reencode,
    })
}

/// One timed run: `None` when it failed, crashed or hung past the limit.
/// `job` and `clip` name the run in the memory log's per-process entries.
///
/// Detection children keep the normal priority on purpose: hardware and
/// software are measured through this one path, so the two stay comparable,
/// and the probes are short enough not to matter. Replay work that runs at
/// below-normal priority (see [`crate::video::ffmpeg::spawn_replay_child`])
/// must never come through here.
fn run_timed(
    exe: &Path,
    args: &[&str],
    job: crate::video::memtrace::Job,
    clip: &str,
) -> Option<Duration> {
    let mut command = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().ok()?;
    let pid = child.id();
    crate::video::memtrace::track_spawn(pid, job, clip);
    // A hung ffmpeg must not hold the detection thread: the wait polls, and
    // the limit kills the child and ends the run.
    let started = Instant::now();
    loop {
        // The peak is noted while the process still lives: the poll's own
        // last look before the exit is near enough to the high-water mark.
        crate::video::memtrace::track_reaping(pid);
        match child.try_wait() {
            Ok(Some(status)) => {
                crate::video::memtrace::track_done(pid);
                if !status.success() {
                    return None;
                }
                return Some(started.elapsed());
            }
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(60) {
                    let _ = child.kill();
                    let _ = child.wait();
                    crate::video::memtrace::track_done(pid);
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                crate::video::memtrace::track_done(pid);
                return None;
            }
        }
    }
}

/// The fastest of two runs, so one noisy start does not decide.
fn best_of_two(
    exe: &Path,
    args: &[&str],
    job: crate::video::memtrace::Job,
    clip: &str,
) -> Option<Duration> {
    let first = run_timed(exe, args, job, clip)?;
    let second = run_timed(exe, args, job, clip).unwrap_or(first);
    Some(first.min(second))
}

fn measure_decode(exe: &Path, clip: &str, logger: &crate::logger::AppLogger) -> JobResult {
    let plain = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        clip,
        "-f",
        "null",
        "-",
    ];
    let Some(software) = best_of_two(exe, &plain, crate::video::memtrace::Job::Probe, clip) else {
        // The baseline itself fails: the decode jobs fall back to the
        // platform default, and there is nothing to measure against.
        return JobResult::software(0);
    };
    let software_ms = software.as_millis() as u64;
    let mut best: Option<(&'static str, Duration)> = None;
    for candidate in DECODE_CANDIDATES {
        let args = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-hwaccel",
            candidate,
            "-i",
            clip,
            "-f",
            "null",
            "-",
        ];
        match best_of_two(exe, &args, crate::video::memtrace::Job::Probe, clip) {
            Some(duration) => {
                let better = best.is_none_or(|(_, best_so_far)| duration < best_so_far);
                if better {
                    best = Some((candidate, duration));
                }
            }
            None => logger.debug(format!(
                "Video hardware: decode candidate {candidate} did not answer"
            )),
        }
    }
    finish(
        JobResult::software(software_ms),
        software,
        best,
        logger,
        "decode",
    )
}

fn measure_encode(
    exe: &Path,
    clip: &str,
    frames: Option<u32>,
    logger: &crate::logger::AppLogger,
) -> JobResult {
    let frames_arg = frames.map(|frames| frames.to_string());
    let mut args: Vec<&str> = vec!["-hide_banner", "-loglevel", "error", "-i", clip];
    if let Some(frames_arg) = &frames_arg {
        args.extend(["-frames:v", frames_arg]);
    }
    args.extend([
        "-vf",
        "transpose=3,scale=trunc(iw/2)*2:trunc(ih/2)*2",
        "-pix_fmt",
        "yuv420p",
    ]);
    // The software baseline: the first of the two that answers, as the
    // encode jobs use it.
    let mut software: Option<(&'static str, Duration)> = None;
    for encoder in SOFTWARE_ENCODERS {
        let mut full = encode_args(&args, encoder);
        full.extend(["-f", "null", "-"]);
        if let Some(duration) = best_of_two(exe, &full, crate::video::memtrace::Job::Encode, clip) {
            software = Some((encoder, duration));
            break;
        }
    }
    let Some((_, software)) = software else {
        return JobResult::software(0);
    };
    let mut best: Option<(&'static str, Duration)> = None;
    for candidate in ENCODE_CANDIDATES {
        let mut full = encode_args(&args, candidate);
        full.extend(["-f", "null", "-"]);
        match best_of_two(exe, &full, crate::video::memtrace::Job::Encode, clip) {
            Some(duration) => {
                let better = best.is_none_or(|(_, best_so_far)| duration < best_so_far);
                if better {
                    best = Some((candidate, duration));
                }
            }
            None => logger.debug(format!(
                "Video hardware: encode candidate {candidate} did not answer"
            )),
        }
    }
    finish(
        JobResult::software(software.as_millis() as u64),
        software,
        best,
        logger,
        "encode",
    )
}

/// The encode arguments for one encoder: the bitrate the app gives
/// `libopenh264`, which has no CRF mode.
fn encode_args<'a>(base: &'a [&'a str], encoder: &'a str) -> Vec<&'a str> {
    let mut args: Vec<&str> = base.to_vec();
    args.extend(["-c:v", encoder]);
    if encoder == "libopenh264" {
        args.extend(["-b:v", "4M"]);
    }
    args
}

/// The measurement's answer: hardware is preferred only where it measured no
/// slower than software — slower hardware is never preferred, whatever it is.
/// The best answering candidate is remembered either way, so the "Graphics
/// card" choice can use hardware that measured slower.
fn finish(
    mut result: JobResult,
    software: Duration,
    best: Option<(&'static str, Duration)>,
    logger: &crate::logger::AppLogger,
    what: &str,
) -> JobResult {
    result.best_responding = best.map(|(name, _)| name.to_string());
    if let Some((name, duration)) = best.filter(|(_, hw)| *hw <= software) {
        result.hardware = Some(name.to_string());
        result.hardware_ms = Some(duration.as_millis() as u64);
    } else if let Some((name, duration)) = best {
        logger.info(format!(
            "Video hardware: {what} candidate {name} measured slower than software \
             ({} ms vs {} ms); software is used",
            duration.as_millis(),
            software.as_millis()
        ));
    }
    result
}

/// Test hook: the detection state a test set, and the guard that restores it.
#[cfg(test)]
pub(crate) struct StateGuard;

/// Test hook: set the choices and the stored result the jobs read. The
/// caller holds [`state_lock_for_tests`] across the set and its reads, so
/// the settings funnel cannot land inside; the returned guard restores the
/// defaults when it drops.
#[cfg(test)]
pub(crate) fn set_state_for_tests(
    decode_choice: crate::settings::HwAccelChoice,
    encode_choice: crate::settings::HwAccelChoice,
    detection: Option<Detection>,
) -> StateGuard {
    let mut state = state();
    state.decode_choice = decode_choice;
    state.encode_choice = encode_choice;
    state.detection = detection;
    state.running = false;
    StateGuard
}

#[cfg(test)]
impl Drop for StateGuard {
    fn drop(&mut self) {
        // The inner call: the guard's holder already holds the state lock
        // the public wrapper would take.
        sync_settings_inner(&crate::settings::VideoSettings::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::HwAccelChoice;

    fn detection(decode: Option<&str>, impact: Option<&str>, reencode: Option<&str>) -> Detection {
        Detection {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            ffmpeg: "/bin/ffmpeg".into(),
            ffmpeg_version: "ffmpeg version test".into(),
            decode: JobResult {
                hardware: decode.map(str::to_string),
                software_ms: 86,
                hardware_ms: decode.map(|_| 315),
                best_responding: None,
            },
            impact_encode: JobResult {
                hardware: impact.map(str::to_string),
                software_ms: 100,
                hardware_ms: impact.map(|_| 260),
                best_responding: None,
            },
            reencode: JobResult {
                hardware: reencode.map(str::to_string),
                software_ms: 2600,
                hardware_ms: reencode.map(|_| 1400),
                best_responding: None,
            },
        }
    }

    /// Runs the full detection on this PC and prints every measurement: run
    /// it with `--ignored` to see what this machine has and what each job
    /// costs.
    #[test]
    #[ignore]
    fn measure_detection_on_this_pc() {
        let Some(exe) = find_ffmpeg_for_host() else {
            eprintln!("no ffmpeg found — nothing to detect");
            return;
        };
        let guard = crate::testdirs::TempDirGuard::new("hw-detect-measure");
        let logger = crate::logger::AppLogger::new_with_rotation(
            guard.path().join("appLog.log"),
            true,
            false,
        );
        let Some(result) = run_detection(&exe, guard.path(), &logger) else {
            eprintln!("detection could not run");
            return;
        };
        for (job, measured) in [
            ("decode", &result.decode),
            ("impact encode", &result.impact_encode),
            ("re-encode", &result.reencode),
        ] {
            eprintln!(
                "{job}: software {} ms, hardware {:?} {}",
                measured.software_ms,
                measured.hardware.as_deref().unwrap_or("none"),
                measured
                    .hardware_ms
                    .map_or_else(String::new, |ms| format!("({ms} ms)")),
            );
        }
    }

    /// Hardware is preferred only where it measured no slower than software:
    /// a faster candidate wins, a slower one never does, and a tie keeps the
    /// hardware. The best answering candidate is remembered either way, for
    /// the "Graphics card" choice.
    #[test]
    fn slower_hardware_is_never_preferred() {
        let guard = crate::testdirs::TempDirGuard::new("hw-pick");
        let logger = crate::logger::AppLogger::new_with_rotation(
            guard.path().join("appLog.log"),
            true,
            false,
        );
        let software = Duration::from_millis(100);
        let faster = finish(
            JobResult::software(100),
            software,
            Some(("h264_nvenc", Duration::from_millis(60))),
            &logger,
            "test",
        );
        assert_eq!(faster.hardware.as_deref(), Some("h264_nvenc"));
        assert_eq!(faster.best_responding.as_deref(), Some("h264_nvenc"));
        let slower = finish(
            JobResult::software(100),
            software,
            Some(("h264_nvenc", Duration::from_millis(315))),
            &logger,
            "test",
        );
        assert_eq!(slower.hardware, None, "slower hardware is not preferred");
        assert_eq!(
            slower.best_responding.as_deref(),
            Some("h264_nvenc"),
            "the answering candidate is remembered for the Graphics card choice"
        );
        let tied = finish(
            JobResult::software(100),
            software,
            Some(("h264_nvenc", Duration::from_millis(100))),
            &logger,
            "test",
        );
        assert_eq!(tied.hardware.as_deref(), Some("h264_nvenc"));
        let nothing = finish(JobResult::software(100), software, None, &logger, "test");
        assert_eq!(nothing.hardware, None);
        assert_eq!(
            nothing.best_responding, None,
            "no candidate answered: nothing to remember"
        );
    }

    /// The choices and the stored result decide what the jobs read: software
    /// only on the user's word, the detected hardware otherwise, and the
    /// platform default until something was measured.
    #[test]
    fn the_choices_and_the_stored_result_decide() {
        let _hw = state_lock_for_tests();
        let stored = detection(Some("d3d11va"), Some("h264_nvenc"), None);
        let _state = set_state_for_tests(HwAccelChoice::Auto, HwAccelChoice::Auto, Some(stored));
        assert_eq!(decode_accel(), DecodeAccel::Hardware("d3d11va"));
        assert_eq!(encode_front(Job::ImpactEncode), Some("h264_nvenc"));
        assert_eq!(
            encode_front(Job::Reencode),
            None,
            "no hardware won the re-encode"
        );
        assert_eq!(
            encode_candidates(Job::ImpactEncode),
            vec!["h264_nvenc", "libopenh264", "libx264"],
            "the software baseline stays after the hardware"
        );

        let _state = set_state_for_tests(
            HwAccelChoice::Software,
            HwAccelChoice::Software,
            Some(detection(Some("d3d11va"), Some("h264_nvenc"), None)),
        );
        assert_eq!(decode_accel(), DecodeAccel::Software);
        assert_eq!(encode_front(Job::ImpactEncode), None);
        assert_eq!(
            encode_candidates(Job::Reencode),
            vec!["libopenh264", "libx264"]
        );

        let _state = set_state_for_tests(HwAccelChoice::Auto, HwAccelChoice::Auto, None);
        assert_eq!(decode_accel(), DecodeAccel::Undetected);
        assert_eq!(encode_front(Job::ImpactEncode), None);
    }

    /// "Graphics card" uses the best working hardware decoder even where
    /// detection measured it slower; with no decoder that answered it takes
    /// software, and until something was measured the platform default stands
    /// in, as with the other choices.
    #[test]
    fn graphics_card_uses_hardware_even_when_it_measured_slower() {
        let _hw = state_lock_for_tests();

        // A decoder that answered but measured slower: the winner stands
        // aside, the answering candidate is what "Graphics card" uses.
        let mut stored = detection(None, Some("h264_nvenc"), None);
        stored.decode.best_responding = Some("d3d11va".to_string());
        let _state = set_state_for_tests(
            HwAccelChoice::GraphicsCard,
            HwAccelChoice::Auto,
            Some(stored),
        );
        assert_eq!(decode_accel(), DecodeAccel::Hardware("d3d11va"));

        // The same measurement under Auto still prefers software: the choice
        // is the only thing that asks for slower hardware.
        let mut stored = detection(None, Some("h264_nvenc"), None);
        stored.decode.best_responding = Some("d3d11va".to_string());
        let _state = set_state_for_tests(HwAccelChoice::Auto, HwAccelChoice::Auto, Some(stored));
        assert_eq!(decode_accel(), DecodeAccel::Software);

        // The winner stands in for a stored result measured before
        // `best_responding` existed, and for a result where the hardware
        // won outright both fields name the same decoder.
        let stored = detection(Some("vaapi"), None, None);
        let _state = set_state_for_tests(
            HwAccelChoice::GraphicsCard,
            HwAccelChoice::Auto,
            Some(stored),
        );
        assert_eq!(decode_accel(), DecodeAccel::Hardware("vaapi"));

        // Detection that found no decoder that answered: software, never
        // blank, whatever the choice.
        let _state = set_state_for_tests(
            HwAccelChoice::GraphicsCard,
            HwAccelChoice::Auto,
            Some(detection(None, None, None)),
        );
        assert_eq!(decode_accel(), DecodeAccel::Software);

        // Nothing measured yet: the platform default stands in, as ever.
        let _state = set_state_for_tests(HwAccelChoice::GraphicsCard, HwAccelChoice::Auto, None);
        assert_eq!(decode_accel(), DecodeAccel::Undetected);

        // "Software" never uses hardware, Graphics card or not.
        let mut stored = detection(Some("d3d11va"), None, None);
        stored.decode.best_responding = Some("d3d11va".to_string());
        let _state =
            set_state_for_tests(HwAccelChoice::Software, HwAccelChoice::Auto, Some(stored));
        assert_eq!(decode_accel(), DecodeAccel::Software);

        // Encode stays on its own choice: "Graphics card" on decode leaves
        // the encode jobs reading the encode choice as before.
        let stored = detection(Some("d3d11va"), Some("h264_nvenc"), None);
        let _state = set_state_for_tests(
            HwAccelChoice::GraphicsCard,
            HwAccelChoice::Auto,
            Some(stored),
        );
        assert_eq!(encode_front(Job::ImpactEncode), Some("h264_nvenc"));
    }

    /// A stored hardware name that is not one of the fixed candidates
    /// answers nothing: software stands in for it.
    #[test]
    fn an_unknown_stored_name_falls_back_to_software() {
        let _hw = state_lock_for_tests();
        let _state = set_state_for_tests(
            HwAccelChoice::Auto,
            HwAccelChoice::Auto,
            Some(detection(Some("h264_nvenc"), None, None)),
        );
        assert_eq!(
            decode_accel(),
            DecodeAccel::Software,
            "an encoder name is not a decode accelerator"
        );
    }

    /// The settings mirror: what the page holds is what the jobs read.
    /// The inner call: the public wrapper takes the lock this test holds.
    #[test]
    fn sync_settings_mirrors_the_choices() {
        let _hw = state_lock_for_tests();
        let video = crate::settings::VideoSettings {
            decode_hardware: HwAccelChoice::Software,
            hw_detection: Some(detection(Some("d3d11va"), None, None)),
            ..Default::default()
        };
        sync_settings_inner(&video);
        assert_eq!(decode_accel(), DecodeAccel::Software);
        let video = crate::settings::VideoSettings {
            hw_detection: Some(detection(Some("d3d11va"), Some("h264_nvenc"), None)),
            ..Default::default()
        };
        sync_settings_inner(&video);
        assert_eq!(decode_accel(), DecodeAccel::Hardware("d3d11va"));
        assert_eq!(encode_front(Job::ImpactEncode), Some("h264_nvenc"));
    }
}
