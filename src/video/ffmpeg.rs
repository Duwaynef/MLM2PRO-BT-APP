//! `ffmpeg` binary discovery and CLI argument builders for live RTSP and file
//! replay decoding.

use std::path::{Path, PathBuf};

/// Executable filename(s) probed when locating `ffmpeg`.
const FFMPEG_BIN_NAMES: &[&str] = if cfg!(windows) {
    &["ffmpeg.exe"]
} else {
    &["ffmpeg"]
};

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    // One expression per platform: an `if` guard followed by a trailing bool
    // literal is `clippy::needless_bool` on the platform whose tail is one.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn find_ffmpeg_in_dir(dir: &Path) -> Option<PathBuf> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    for name in FFMPEG_BIN_NAMES {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Standard OS fallback directories searched if `ffmpeg` is neither next to
/// the app executable nor on `PATH`.
///
/// * **macOS**: GUI `.app` bundles launched from Finder only receive
///   `/usr/bin:/bin:/usr/sbin:/sbin` in `PATH`, so Homebrew (`/opt/homebrew/bin`,
///   `/usr/local/bin`) and MacPorts (`/opt/local/bin`) are checked explicitly.
/// * **Windows**: checks WinGet links, Scoop shims, Chocolatey, and standard
///   `C:\ffmpeg\bin` / `C:\Program Files\ffmpeg\bin` so a newly installed
///   `ffmpeg` works even before a shell/Explorer `PATH` refresh.
/// * **Linux / other Unix**: checks `/usr/local/bin` and `/usr/bin` in case a
///   desktop launcher provides a minimal `PATH`.
pub fn default_ffmpeg_fallback_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/opt/local/bin"),
        ]
    }
    #[cfg(windows)]
    {
        let mut dirs = Vec::new();
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local_app_data)
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links"),
            );
        }
        if let Some(user_profile) = std::env::var_os("USERPROFILE") {
            dirs.push(PathBuf::from(user_profile).join("scoop").join("shims"));
        }
        dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
        dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
        dirs.push(PathBuf::from(r"C:\Program Files\ffmpeg\bin"));
        dirs
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        vec![PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")]
    }
}

/// Locate an `ffmpeg` executable in precedence order:
/// 1. `exe_dir` (alongside the application binary),
/// 2. every entry in `path_env` using OS-native `std::env::split_paths`
///    (`;` + quote handling on Windows, `:` on Unix),
/// 3. `fallback_dirs` (OS-specific standard install directories).
///
/// Pure so every tier can be unit tested without mutating the real environment.
pub fn resolve_ffmpeg<S: AsRef<std::ffi::OsStr>>(
    exe_dir: Option<&Path>,
    path_env: Option<S>,
    fallback_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(dir) = exe_dir {
        if let Some(found) = find_ffmpeg_in_dir(dir) {
            return Some(found);
        }
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths.as_ref()) {
            if let Some(found) = find_ffmpeg_in_dir(&dir) {
                return Some(found);
            }
        }
    }
    for dir in fallback_dirs {
        if let Some(found) = find_ffmpeg_in_dir(dir) {
            return Some(found);
        }
    }
    None
}

/// Locate `ffmpeg` on the current host (app directory -> `PATH` -> OS fallbacks).
pub(crate) fn find_ffmpeg_for_host() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let fallbacks = default_ffmpeg_fallback_dirs();
    resolve_ffmpeg(exe_dir.as_deref(), std::env::var_os("PATH"), &fallbacks)
}

/// The nice value a Unix replay child runs at: mild enough that replay work
/// still gets plenty of CPU when nothing else needs it, but it yields to
/// audio, the UI and the shot path.
#[cfg(unix)]
pub(crate) const REPLAY_NICE: i32 = 10;

/// Start a replay-work child (`ffmpeg` decode or encode) at below-normal
/// priority, so audio, the UI and the shot path take the CPU first.
///
/// Windows starts the child (with `CREATE_NO_WINDOW`, which this function
/// owns — a caller must not set creation flags itself) and sets
/// `BELOW_NORMAL_PRIORITY_CLASS` right away: the loader's few milliseconds at
/// normal priority are far ahead of the heavy decode, which only begins once
/// the child has set itself up. `ResumeThread` cannot finish that job from a
/// process handle — it wants a thread handle — so a suspended start would
/// need thread enumeration for no real gain.
/// Unix applies the mild [`REPLAY_NICE`] right after the spawn for the same
/// reason.
///
/// Only replay work goes through here. Live cameras, putting tracking, shot
/// recording and the hardware-detection probes keep the normal priority —
/// detection in particular measures hardware and software at the same
/// priority, and that comparability must stay.
pub(crate) fn spawn_replay_child(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{
            SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
        };
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        let child = cmd.spawn()?;
        // windows-sys names the Win32 handle `isize`; std hands out a raw
        // pointer, so cast at the boundary.
        let handle = child.as_raw_handle() as _;
        unsafe {
            // Best effort: if the class cannot be set, the child still runs,
            // at normal priority — a slightly louder hiccup beats a missing
            // picture.
            SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS);
        }
        Ok(child)
    }
    #[cfg(unix)]
    {
        let child = cmd.spawn()?;
        // Best effort: a failure here only means the child keeps the
        // priority it inherited.
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, child.id() as libc::id_t, REPLAY_NICE);
        }
        Ok(child)
    }
}

/// Lower the calling thread — the clip-reading thread's pixel work — so
/// replay processing yields to audio and the UI. The Windows half matches
/// [`spawn_replay_child`]; on Unix only Linux takes the mild nice, and
/// equally best effort.
pub(crate) fn lower_current_thread() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    // Linux scopes the mild nice to the reading, and the children inherit it:
    // the yield the file promises.
    #[cfg(target_os = "linux")]
    {
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, 0, REPLAY_NICE);
        }
    }
    // macOS has no thread-scoped nice: setpriority(PRIO_PROCESS, 0, …) would
    // lower the whole app — UI, audio, the live pumps, putting — and every
    // later child would inherit +10, contradicting this file's own promise
    // that the live work keeps the normal priority. Skipping is the safe
    // half: the replay children still get their own nice per pid from
    // spawn_replay_child, and the app's threads keep the normal priority
    // they have everywhere else.
}

/// Start `ffmpeg` once for nothing. Windows scans a new program when it is first
/// started, which took 12 s after an update; better now than when the first
/// picture is wanted. Blocks meanwhile.
pub fn warm_up(logger: &crate::logger::AppLogger) {
    let Some(exe) = find_ffmpeg_for_host() else {
        logger.warn("ffmpeg not found: no camera pictures and shot videos");
        return;
    };
    let started = std::time::Instant::now();
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ms = || started.elapsed().as_millis();
    match cmd.status() {
        Ok(status) if status.success() => logger.info(format!("ffmpeg is ready after {} ms", ms())),
        Ok(status) => logger.warn(format!("ffmpeg does not work: {status}, after {} ms", ms())),
        Err(e) => logger.warn(format!("ffmpeg does not start: {e}, after {} ms", ms())),
    }
}

/// RTP transport for a live RTSP input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtspTransport {
    /// `-rtsp_transport tcp` — interleaved RTP; the default because UDP over
    /// Wi-Fi reorders and the device's server is happy with TCP.
    Tcp,
    /// `-rtsp_transport udp` — fallback when TCP stalls (some FW builds only
    /// answer UDP after the first TCP attempt fails).
    Udp,
}

impl RtspTransport {
    /// The `-rtsp_transport` value for `ffmpeg`.
    pub fn as_str(self) -> &'static str {
        match self {
            RtspTransport::Tcp => "tcp",
            RtspTransport::Udp => "udp",
        }
    }

    /// The other transport — [`super::FramePump::switch_to_fallback_transport`]
    /// restarts a failed TCP pump on UDP (and vice versa).
    pub fn fallback(self) -> Self {
        match self {
            RtspTransport::Tcp => RtspTransport::Udp,
            RtspTransport::Udp => RtspTransport::Tcp,
        }
    }
}

/// The `ffmpeg` argument vector for a live RTSP input.
///
/// `-rtsp_transport <tcp|udp>` keeps the interleaved RTP ordered (TCP) or
/// works around a TCP-refusing server (UDP fallback); `scale`+`fps` do the
/// decode-side downscale so the pipe only ever carries what we display.
///
/// **No `-rw_timeout`**: ffmpeg 9.x rejects it as an unknown option
/// (`Option rw_timeout not found`) and the child dies before decoding a
/// single frame. Silent streams are bounded pump-side by
/// [`super::START_TIMEOUT`] instead.
pub fn live_args(
    url: &str,
    width: u32,
    height: u32,
    fps: u32,
    transport: RtspTransport,
) -> Vec<String> {
    vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-rtsp_transport".to_string(),
        transport.as_str().to_string(),
        "-i".to_string(),
        url.to_string(),
        "-vf".to_string(),
        format!("scale={width}:{height}"),
        "-r".to_string(),
        fps.to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "rgb24".to_string(),
        "pipe:1".to_string(),
    ]
}

/// Whether hardware decoding failed earlier in this run of the app: once it
/// has, files are decoded without `-hwaccel` for the rest of the run.
static HWACCEL_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `true` once hardware decoding has failed and must stay out.
pub fn hwaccel_failed() -> bool {
    HWACCEL_FAILED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Remember that hardware decoding failed for this run of the app.
pub fn mark_hwaccel_failed() {
    HWACCEL_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Test hook: forget a hardware-decode failure, so another test can try it.
#[cfg(test)]
#[allow(dead_code)]
pub fn reset_hwaccel_failed_for_tests() {
    HWACCEL_FAILED.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Test hook: a lock keeping the tests that watch the global failure flag
/// (and the forced platform name) from running while another one sets it.
/// The detection state's mirror has its own lock —
/// [`hardware::state_lock_for_tests`](crate::video::hardware::state_lock_for_tests) —
/// because a stub test's own reading thread mirrors settings writes through
/// the funnel while this test holds the lock; one lock for both would
/// deadlock the thread against its own test.
#[cfg(test)]
pub fn lock_for_tests() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The hardware decoder this platform names explicitly, so `ffmpeg` never
/// has to probe for one. `-hwaccel auto` walks every decoder it can find and
/// costs about 1.7 s of start-up per process on the garage PC (impact clip
/// first frame 44 ms software against 1774 ms with `auto`, swing 276 against
/// 1729 ms), where the explicit `d3d11va` comes up in about 74 ms. macOS
/// names `videotoolbox` the same way. On Linux the measured fastest reliable
/// start on the development PC is the software decoder (first frame: swing
/// 268-348 ms software against ~660 ms `cuda` and ~1020-1560 ms `auto`;
/// impact 106-127 ms against ~500 and ~1300 ms), so Linux names no decoder
/// and decodes in software. A decoder that starts and then fails is retried
/// without one and remembered for the run ([`hwaccel_failed`]), whatever the
/// platform names.
pub fn hwaccel_name() -> Option<&'static str> {
    #[cfg(test)]
    {
        if let Some(forced) = *HWACCEL_PLATFORM.lock().unwrap_or_else(|e| e.into_inner()) {
            return forced;
        }
    }
    // What detection measured decides first: the user's choice over the
    // measured answer. Until something was measured, the platform's own
    // default stands in, as before.
    match crate::video::hardware::decode_accel() {
        crate::video::hardware::DecodeAccel::Hardware(name) => return Some(name),
        crate::video::hardware::DecodeAccel::Software => return None,
        crate::video::hardware::DecodeAccel::Undetected => {}
    }
    #[cfg(windows)]
    {
        Some("d3d11va")
    }
    #[cfg(target_os = "macos")]
    {
        Some("videotoolbox")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// The platform the tests forced [`hwaccel_name`] to answer, if any.
#[cfg(test)]
static HWACCEL_PLATFORM: std::sync::Mutex<Option<Option<&'static str>>> =
    std::sync::Mutex::new(None);

/// Test hook: force the platform's hardware decoder name (`None`: the
/// platform has none), so the retry mechanism can be exercised on any
/// platform. The returned guard restores the platform's own answer on drop.
#[cfg(test)]
pub fn force_hwaccel_platform_for_tests(name: Option<&'static str>) -> HwaccelPlatformGuard {
    *HWACCEL_PLATFORM.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
    HwaccelPlatformGuard
}

/// See [`force_hwaccel_platform_for_tests`].
#[cfg(test)]
pub struct HwaccelPlatformGuard;

#[cfg(test)]
impl Drop for HwaccelPlatformGuard {
    fn drop(&mut self) {
        *HWACCEL_PLATFORM.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Test hook: a stub `ffmpeg` script. Probe calls (`-i` without `pipe:1`)
/// answer with a clip description; frame calls write `hw` frames of 'A' and
/// fail when asked for hardware decoding, or `plain` frames of 'B' and end
/// well without it. `hw_sleep` pauses before the failure, so a stop can land
/// during the retry window. Every call appends its arguments to `log`.
#[cfg(all(test, unix))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn stub_ffmpeg_script(
    dir: &Path,
    name: &str,
    hw: u32,
    plain: u32,
    hw_exit: i32,
    plain_exit: i32,
    hw_sleep: bool,
    log: &Path,
) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let pad: String = std::iter::repeat_n('A', 12).collect();
    let pad_b: String = std::iter::repeat_n('B', 12).collect();
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> {log}\n\
             case \" $* \" in\n\
             *\" pipe:1 \"*) ;;\n\
             *)\n\
               echo \"  Duration: 00:00:09.00, start: 0.000000\" >&2\n\
               echo \"  Stream #0:0: Video: h264, yuv420p, 2x2, 10 fps\" >&2\n\
               exit 0\n\
               ;;\n\
             esac\n\
             case \" $* \" in\n\
             *\" -hwaccel \"*)\n\
               i=0\n\
               while [ $i -lt {hw} ]; do printf '{pad}'; i=$((i+1)); done\n\
               {sleep}\n\
               exit {hw_exit}\n\
               ;;\n\
             *)\n\
               i=0\n\
               while [ $i -lt {plain} ]; do printf '{pad_b}'; i=$((i+1)); done\n\
               exit {plain_exit}\n\
               ;;\n\
             esac\n",
            log = log.display(),
            pad = pad,
            pad_b = pad_b,
            sleep = if hw_sleep { "sleep 2" } else { "" },
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

/// The `ffmpeg` argument vector for a local file at a seek offset.
///
/// No `-re`: replay pacing lives in the pump reader loop so
/// [`super::FramePump::set_speed`] can play at 0.1x…1.0x exactly — `-re` would
/// pin the child to the container's native rate and make slow motion impossible
/// without dropping frames.
///
/// `hwaccel` asks for the platform's hardware decoder by name (see
/// [`hwaccel_name`]) — never the probing `auto`, whose start-up costs seconds
/// — which 4K needs on slower computers; a machine whose GPU starts and then
/// fails decodes again without it (the pump retries once, see
/// [`super::FramePump::start_file`]).
///
/// The flags keep the color resolution of the clip, which the default converter
/// throws away. Clips of another shape than `width`x`height` (4:3 webcams) get black bars
/// instead of being stretched.
pub fn file_args(
    path: &str,
    start_secs: f64,
    width: u32,
    height: u32,
    fps: u32,
    hwaccel: bool,
    pix_fmt: &str,
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
    ];
    if hwaccel {
        if let Some(name) = hwaccel_name() {
            args.push("-hwaccel".to_string());
            args.push(name.to_string());
        }
    }
    if start_secs.is_finite() && start_secs > 0.0 {
        args.push("-ss".to_string());
        args.push(format!("{start_secs:.3}"));
    }
    args.push("-i".to_string());
    args.push(path.to_string());
    args.push("-vf".to_string());
    args.push(format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease\
         :flags=bicubic+accurate_rnd+full_chroma_int,\
         pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,format={pix_fmt}"
    ));
    args.push("-r".to_string());
    args.push(fps.to_string());
    args.push("-f".to_string());
    args.push("rawvideo".to_string());
    args.push("-pix_fmt".to_string());
    args.push(pix_fmt.to_string());
    args.push("pipe:1".to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn find_ffmpeg<S: AsRef<std::ffi::OsStr>>(path_env: Option<S>) -> Option<PathBuf> {
        resolve_ffmpeg(None, path_env, &[])
    }

    /// Keeps the shared guard — which removes the folder on drop, panic
    /// included — alive for the test's whole duration; `.0` is the folder.
    struct TempDirGuard(PathBuf, #[allow(dead_code)] crate::testdirs::TempDirGuard);

    fn make_ffmpeg_test_root(tag: &str) -> TempDirGuard {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let shared = crate::testdirs::TempDirGuard::new(&format!("ffmpeg-{tag}-{seq}"));
        let root = shared.path().to_path_buf();
        std::fs::create_dir_all(&root).expect("create temp test root");
        TempDirGuard(root, shared)
    }

    fn write_stub_executable(path: &Path, content: &[u8]) {
        std::fs::write(path, content).expect("write stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(path).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms).expect("chmod +x");
        }
    }

    #[test]
    fn live_args_target_rtsp_transport_and_raw_rgb24() {
        let args = live_args(
            "rtsp://192.0.2.10:554/rapsodo/live",
            320,
            180,
            12,
            RtspTransport::Tcp,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-rtsp_transport tcp"), "{joined}");
        assert!(
            joined.contains("-i rtsp://192.0.2.10:554/rapsodo/live"),
            "{joined}"
        );
        assert!(joined.contains("scale=320:180"), "{joined}");
        assert!(joined.contains("-r 12"), "{joined}");
        assert!(joined.ends_with("-pix_fmt rgb24 pipe:1"), "{joined}");
        // The URL must be a single argv element, never shell-split.
        assert!(args.contains(&"rtsp://192.0.2.10:554/rapsodo/live".to_string()));
        // ffmpeg 9.x rejects `-rw_timeout` as an unknown option on RTSP inputs.
        assert!(
            !joined.contains("rw_timeout"),
            "the pump must not pass -rw_timeout: {joined}"
        );

        // The UDP fallback differs only in the transport value.
        let udp = live_args(
            "rtsp://192.0.2.10:554/rapsodo/live",
            320,
            180,
            12,
            RtspTransport::Udp,
        );
        assert!(udp.join(" ").contains("-rtsp_transport udp"));
        assert!(!udp.join(" ").contains("rw_timeout"));
    }

    #[test]
    fn rtsp_transport_fallback_flips() {
        assert_eq!(RtspTransport::Tcp.fallback(), RtspTransport::Udp);
        assert_eq!(RtspTransport::Udp.fallback(), RtspTransport::Tcp);
        assert_eq!(RtspTransport::Tcp.as_str(), "tcp");
        assert_eq!(RtspTransport::Udp.as_str(), "udp");
    }

    #[test]
    fn file_args_seek_without_re_so_the_pump_paces() {
        let args = file_args("/tmp/clip.mp4", 3.5, 160, 90, 10, true, "rgb24");
        assert_eq!(args[0], "-hide_banner");
        // The platform's decoder by name, never the probing `auto`, until a
        // hardware decode has failed once.
        match hwaccel_name() {
            Some(name) => assert!(
                args.windows(2).any(|w| w[0] == "-hwaccel" && w[1] == name),
                "{args:?}"
            ),
            None => assert!(
                !args.windows(2).any(|w| w[0] == "-hwaccel"),
                "the platform decodes in software, the measured fastest reliable start: {args:?}"
            ),
        }
        assert!(
            !args.windows(2).any(|w| w[1] == "auto"),
            "the probing `auto` costs seconds of start-up: {args:?}"
        );
        let without = file_args("/tmp/clip.mp4", 3.5, 160, 90, 10, false, "rgb24");
        assert!(!without.windows(2).any(|w| w[0] == "-hwaccel"));
        let ss = args.windows(2).position(|w| w[0] == "-ss");
        assert!(ss.is_some(), "seek offset must be emitted");
        assert_eq!(args[ss.unwrap() + 1], "3.500");
        assert!(
            args.contains(
                &"scale=160:90:force_original_aspect_ratio=decrease\
                  :flags=bicubic+accurate_rnd+full_chroma_int,\
                  pad=160:90:(ow-iw)/2:(oh-ih)/2,format=rgb24"
                    .to_string()
            ),
            "{args:?}"
        );
        // No `-re`: pump-paced replay is what makes 0.1x…1.0x possible.
        assert!(!args.contains(&"-re".to_string()));
        assert!(args
            .windows(2)
            .any(|w| w[0] == "-i" && w[1] == "/tmp/clip.mp4"));
        assert!(args.ends_with(&["rgb24".to_string(), "pipe:1".to_string()]));
    }

    #[test]
    fn file_args_omits_seek_at_zero_or_non_finite() {
        assert!(!file_args("/tmp/clip.mp4", 0.0, 160, 90, 10, true, "rgb24").contains(&"-ss".to_string()));
        assert!(!file_args("/tmp/clip.mp4", -1.0, 160, 90, 10, true, "rgb24").contains(&"-ss".to_string()));
        assert!(!file_args("/tmp/clip.mp4", f64::NAN, 160, 90, 10, true, "rgb24").contains(&"-ss".to_string()));
        assert!(
            !file_args("/tmp/clip.mp4", f64::INFINITY, 160, 90, 10, true, "rgb24")
                .contains(&"-ss".to_string())
        );
    }

    /// The platform names its decoder explicitly (or has none, and decodes in
    /// software), and the test hook can force either answer.
    #[test]
    fn the_platform_decoder_is_named_without_probing() {
        // Both test locks, in that order: the failure-flag lock against the
        // tests watching the global flag, the state lock against the
        // settings funnel while the precondition stands.
        let _hw = lock_for_tests();
        let _state_lock = crate::video::hardware::state_lock_for_tests();
        // Own the precondition under the lock: nothing measured and the
        // choice Auto — whatever the global detection state holds from
        // another test's settings.
        let _state = crate::video::hardware::set_state_for_tests(
            crate::settings::HwAccelChoice::Auto,
            crate::settings::HwAccelChoice::Auto,
            None,
        );
        #[cfg(windows)]
        assert_eq!(hwaccel_name(), Some("d3d11va"));
        #[cfg(target_os = "macos")]
        assert_eq!(hwaccel_name(), Some("videotoolbox"));
        #[cfg(not(any(windows, target_os = "macos")))]
        assert_eq!(
            hwaccel_name(),
            None,
            "the measured fastest reliable start here is the software decoder"
        );
        let forced = force_hwaccel_platform_for_tests(Some("forced-test-decoder"));
        assert_eq!(hwaccel_name(), Some("forced-test-decoder"));
        drop(forced);
        assert_ne!(
            hwaccel_name(),
            Some("forced-test-decoder"),
            "the guard restores the platform's own answer"
        );
        let none = force_hwaccel_platform_for_tests(None);
        assert_eq!(hwaccel_name(), None);
        drop(none);
    }

    #[test]
    fn find_ffmpeg_scans_path_entries_in_order() {
        let root = make_ffmpeg_test_root("order");
        let bin_name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };

        let empty = root.0.join("empty");
        let with_subdir = root.0.join("has_subdir");
        let first = root.0.join("first dir");
        let second = root.0.join("second");
        std::fs::create_dir_all(&empty).expect("empty dir");
        std::fs::create_dir_all(with_subdir.join(bin_name)).expect("subdir named like binary");
        std::fs::create_dir_all(&first).expect("first dir");
        std::fs::create_dir_all(&second).expect("second dir");

        let first_exe = first.join(bin_name);
        let second_exe = second.join(bin_name);
        write_stub_executable(&first_exe, b"#!/bin/sh\n");
        write_stub_executable(&second_exe, b"#!/bin/sh\n");

        // Multi-entry PATH using OS-native separator (`;` on Windows with drive
        // letters like `C:\...`, `:` on Unix): skips empty dir and directory
        // named `ffmpeg`, and prefers the earlier matching entry.
        let joined =
            std::env::join_paths([&empty, &with_subdir, &first, &second]).expect("join_paths");
        assert_eq!(
            find_ffmpeg(Some(joined.as_os_str())),
            Some(first_exe.clone())
        );
        assert_eq!(
            find_ffmpeg(Some(joined.to_str().expect("utf8 path"))),
            Some(first_exe.clone())
        );

        // Single-entry lookup (including paths with spaces and Windows drive letters).
        assert_eq!(
            find_ffmpeg(Some(first.to_str().expect("utf8 path"))),
            Some(first_exe)
        );

        // A directory with no binary (or only a matching subdirectory) must not match.
        assert_eq!(find_ffmpeg(Some(empty.to_str().expect("utf8"))), None);
        assert_eq!(find_ffmpeg(Some(with_subdir.to_str().expect("utf8"))), None);
        assert_eq!(find_ffmpeg(Some("")), None);
        assert_eq!(find_ffmpeg(None::<&str>), None);
    }

    #[test]
    fn find_ffmpeg_skips_empty_path_segments() {
        let root = make_ffmpeg_test_root("empty_segs");
        let bin_name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        let dir = root.0.join("bin");
        std::fs::create_dir_all(&dir).expect("create bin dir");
        let exe = dir.join(bin_name);
        write_stub_executable(&exe, b"stub");

        let sep = if cfg!(windows) { ';' } else { ':' };
        let padded = format!("{sep}{sep}{}{sep}", dir.to_str().expect("utf8"));
        assert_eq!(find_ffmpeg(Some(&padded)), Some(exe));
    }

    #[cfg(unix)]
    #[test]
    fn find_ffmpeg_skips_non_executable_files_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let root = make_ffmpeg_test_root("non_exec");
        let non_exec_dir = root.0.join("non_exec");
        let exec_dir = root.0.join("exec");
        std::fs::create_dir_all(&non_exec_dir).expect("non_exec dir");
        std::fs::create_dir_all(&exec_dir).expect("exec dir");

        let non_exec = non_exec_dir.join("ffmpeg");
        std::fs::write(&non_exec, b"not executable").expect("write non-exec");
        let mut perms = std::fs::metadata(&non_exec).expect("meta").permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&non_exec, perms).expect("chmod 644");

        let exec_bin = exec_dir.join("ffmpeg");
        write_stub_executable(&exec_bin, b"#!/bin/sh\n");

        assert_eq!(find_ffmpeg(Some(non_exec_dir.as_os_str())), None);
        let joined = std::env::join_paths([&non_exec_dir, &exec_dir]).expect("join_paths");
        assert_eq!(find_ffmpeg(Some(joined.as_os_str())), Some(exec_bin));
    }

    #[cfg(windows)]
    #[test]
    fn find_ffmpeg_handles_quoted_windows_path_entries() {
        let root = make_ffmpeg_test_root("quoted_win");
        let empty = root.0.join("empty dir");
        let bin_dir = root.0.join("ffmpeg bin");
        std::fs::create_dir_all(&empty).expect("empty dir");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let exe = bin_dir.join("ffmpeg.exe");
        write_stub_executable(&exe, b"stub");

        let path_env = format!(
            "\"{}\";\"{}\"",
            empty.to_str().expect("utf8"),
            bin_dir.to_str().expect("utf8")
        );
        assert_eq!(find_ffmpeg(Some(&path_env)), Some(exe));
    }

    /// Static regression guard: `resolve_ffmpeg` must use `std::env::split_paths`
    /// rather than splitting `PATH` on `:` (which breaks Windows drive letters
    /// like `C:\...` and `;`-delimited PATH lists).
    #[test]
    fn find_ffmpeg_uses_os_native_split_paths() {
        let src = include_str!("ffmpeg.rs");
        let prod = src
            .split("\n#[cfg(test)]")
            .next()
            .expect("non-test portion of ffmpeg.rs");
        assert!(
            prod.contains("std::env::split_paths"),
            "ffmpeg.rs must use std::env::split_paths for cross-platform PATH parsing"
        );
        assert!(
            !prod.contains(".split(':')"),
            "hardcoded `.split(':')` breaks Windows PATH entries containing drive letters"
        );
        assert!(
            !prod.contains(".split(\":\")"),
            "hardcoded `.split(\":\")` breaks Windows PATH entries containing drive letters"
        );
    }

    #[test]
    fn resolve_ffmpeg_prefers_exe_dir_then_path_then_fallbacks() {
        let root = make_ffmpeg_test_root("precedence");
        let bin_name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };

        let exe_dir = root.0.join("app_dir");
        let empty_dir = root.0.join("empty");
        let path_dir = root.0.join("path_bin");
        let fallback_dir = root.0.join("fallback_bin");
        let fallback2_dir = root.0.join("fallback2_bin");
        for d in [
            &exe_dir,
            &empty_dir,
            &path_dir,
            &fallback_dir,
            &fallback2_dir,
        ] {
            std::fs::create_dir_all(d).expect("create dir");
        }

        let exe_bin = exe_dir.join(bin_name);
        let path_bin = path_dir.join(bin_name);
        let fb_bin = fallback_dir.join(bin_name);
        let fb2_bin = fallback2_dir.join(bin_name);
        for f in [&exe_bin, &path_bin, &fb_bin, &fb2_bin] {
            write_stub_executable(f, b"stub");
        }

        let fallbacks = vec![
            empty_dir.clone(),
            fallback_dir.clone(),
            fallback2_dir.clone(),
        ];

        // 1. App directory wins over PATH and fallback directories.
        assert_eq!(
            resolve_ffmpeg(Some(&exe_dir), Some(path_dir.as_os_str()), &fallbacks),
            Some(exe_bin)
        );

        // 2. When app directory has no binary, PATH wins over fallbacks.
        assert_eq!(
            resolve_ffmpeg(Some(&empty_dir), Some(path_dir.as_os_str()), &fallbacks),
            Some(path_bin)
        );

        // 3. When neither app dir nor PATH has it (e.g. macOS Finder launch with
        // minimal PATH), fallbacks are scanned in order.
        assert_eq!(
            resolve_ffmpeg(Some(&empty_dir), Some(empty_dir.as_os_str()), &fallbacks),
            Some(fb_bin.clone())
        );
        assert_eq!(resolve_ffmpeg(None, None::<&str>, &fallbacks), Some(fb_bin));

        // 4. Nothing anywhere -> None.
        assert_eq!(
            resolve_ffmpeg(
                Some(&empty_dir),
                Some(empty_dir.as_os_str()),
                std::slice::from_ref(&empty_dir)
            ),
            None
        );
    }

    #[test]
    fn default_ffmpeg_fallback_dirs_include_platform_locations() {
        let dirs = default_ffmpeg_fallback_dirs();
        assert!(!dirs.is_empty());
        #[cfg(target_os = "macos")]
        {
            assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
            assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
        }
        #[cfg(windows)]
        {
            assert!(dirs.contains(&PathBuf::from(r"C:\ProgramData\chocolatey\bin")));
            assert!(dirs.contains(&PathBuf::from(r"C:\ffmpeg\bin")));
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
            assert!(dirs.contains(&PathBuf::from("/usr/bin")));
        }
    }

    /// The replay child starts, runs and finishes: on Windows this walks the
    /// whole start-and-priority path.
    #[test]
    fn spawn_replay_child_runs_the_child() {
        let mut cmd = match find_ffmpeg_for_host() {
            Some(exe) => {
                let mut c = std::process::Command::new(exe);
                c.arg("-version");
                c
            }
            // No ffmpeg on this host (the build PC): this test binary itself,
            // filtered to a test that does not exist, starts, prints nothing
            // and exits — enough to prove the start and the priority set
            // without an opener command (the external-open scan forbids
            // those by name).
            None => {
                let Ok(exe) = std::env::current_exe() else {
                    return;
                };
                let mut c = std::process::Command::new(exe);
                c.arg("--exact").arg("no_such_replay_priority_test");
                c
            }
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = spawn_replay_child(&mut cmd).expect("the replay child starts");
        // A bounded wait: a child that was never resumed would hang here.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match child.try_wait().expect("the child can be polled") {
                Some(status) => {
                    assert!(status.success(), "the replay child failed");
                    break;
                }
                None => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the replay child never finished"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }

    /// The Unix child carries the mild nice while it runs.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_unix_replay_child_runs_at_the_mild_nice() {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("2")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = spawn_replay_child(&mut cmd).expect("sleep starts");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id()))
            .expect("the child is alive");
        // Field 19 of /proc/pid/stat is the nice; the comm field can hold
        // spaces and parentheses, so parse after the last ')'.
        let after = stat
            .rsplit_once(')')
            .map(|(_, rest)| rest)
            .expect("the stat format");
        let nice: i32 = after
            .split_whitespace()
            .nth(16)
            .and_then(|field| field.parse().ok())
            .expect("the nice field");
        assert_eq!(nice, REPLAY_NICE);
        let _ = child.wait();
    }

    /// The lowered thread reports its nice. Linux only: macOS has no
    /// thread-scoped nice and deliberately keeps the normal priority there
    /// (lowering the whole app was the bug), so the old `cfg(unix)` form
    /// pinned the wrong behaviour on that platform.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_lowered_thread_reports_its_nice() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            lower_current_thread();
            let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
            tx.send(nice).expect("the report arrives");
        });
        let nice = rx.recv().expect("the thread reports");
        assert_eq!(nice, REPLAY_NICE);
    }
}
