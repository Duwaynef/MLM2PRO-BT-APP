//! DEBUG-level memory accounting around the video stores: how much the app
//! itself uses, how much its running `ffmpeg` readers use, and how much of
//! that is the clips' stored frames. Every figure is only gathered when the
//! log level is Debug or finer — the measurements read process memory and would cost
//! something at Info level for nothing. No C libraries: Linux reads `/proc`,
//! Windows and macOS ask their own system libraries through a couple of
//! `extern "system"` declarations.

use crate::crash;

/// What an `ffmpeg` child was started for, named as the log gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// The short `ffmpeg -i` that reads a clip's properties.
    Probe,
    /// The reading that fills a clip's preload store.
    StoreRead,
    /// A playback stream: the file decoded while the clip plays.
    Playback,
    /// A sharp frame: the paused decode that shows the wanted position at
    /// full quality once the scrubber stands still.
    Sharp,
    /// A one-shot drag or step frame: the single full-quality picture a step
    /// button or a drag's rest asks for.
    OneShot,
    /// An encode: the hardware detection's timed encode runs.
    Encode,
}

impl Job {
    fn label(self) -> &'static str {
        match self {
            Job::Probe => "probe",
            Job::StoreRead => "preload/store read",
            Job::Playback => "playback stream",
            Job::Sharp => "sharp frame",
            Job::OneShot => "one-shot drag frame",
            Job::Encode => "encode",
        }
    }
}

/// One running or just-finished `ffmpeg` child, as the log records it.
struct Track {
    pid: u32,
    job: Job,
    clip: String,
    started: std::time::Instant,
    /// The most the process was seen to use, in bytes.
    peak: u64,
}

/// Every tracked child, spawned ones first. Only ever filled while Debug is
/// on: with Debug off nothing is recorded and nothing costs.
static TRACK: Mutex<Vec<Track>> = Mutex::new(Vec::new());

use std::sync::Mutex;

/// Record an `ffmpeg` child's start: its job, the clip it works on and its
/// pid. Nothing happens at all unless Debug is on.
pub fn track_spawn(pid: u32, job: Job, clip: &str) {
    if !crash::debug_enabled() {
        return;
    }
    let mut tracks = TRACK.lock().unwrap_or_else(|e| e.into_inner());
    // Children of a long session are pruned by age: one that somehow never
    // reaches its end must not pile up.
    tracks.retain(|t| t.started.elapsed() < std::time::Duration::from_secs(3600));
    tracks.push(Track {
        pid,
        job,
        clip: clip.to_string(),
        started: std::time::Instant::now(),
        peak: 0,
    });
}

/// The most the process has used so far, in bytes: the kernel's own peak on
/// Linux (`VmHWM`) and Windows (`PeakWorkingSetSize`), the current footprint
/// on macOS, which keeps no per-process peak. Cheap; call it while the
/// process still exists.
pub fn peak_memory(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        status
            .lines()
            .find(|line| line.starts_with("VmHWM:"))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<u64>().ok())
            .map(|kb| kb * 1024)
    }
    #[cfg(windows)]
    {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut counters = ProcessMemoryCounters {
                cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
                ..Default::default()
            };
            let ok = GetProcessMemoryInfo(
                handle,
                &mut counters,
                std::mem::size_of::<ProcessMemoryCounters>() as u32,
            );
            CloseHandle(handle);
            (ok != 0).then(|| counters.peak_working_set as u64)
        }
    }
    #[cfg(target_os = "macos")]
    {
        macos_footprint(pid as i32)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Note a child's peak right before it is reaped, so a short-lived one's
/// high-water mark is not lost with the process.
pub fn track_reaping(pid: u32) {
    if !crash::debug_enabled() {
        return;
    }
    let Some(peak) = peak_memory(pid) else {
        return;
    };
    let mut tracks = TRACK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(track) = tracks.iter_mut().find(|t| t.pid == pid) {
        track.peak = track.peak.max(peak);
    }
}

/// A child ended: log what it was, for which clip, the most it used and how
/// long it lived, and give up its place.
pub fn track_done(pid: u32) {
    if !crash::debug_enabled() {
        return;
    }
    track_reaping(pid);
    let track = {
        let mut tracks = TRACK.lock().unwrap_or_else(|e| e.into_inner());
        let pos = tracks.iter().position(|t| t.pid == pid);
        pos.map(|pos| tracks.remove(pos))
    };
    let Some(track) = track else { return };
    crash::log_debug(&format!(
        "Video mem: {} ({}) ended: peak {:.1} MB, lived {} ms",
        track.job.label(),
        track.clip,
        track.peak as f64 / (1024.0 * 1024.0),
        track.started.elapsed().as_millis()
    ));
}

/// The app process's memory in bytes: the resident set on Linux, the working
/// set plus private bytes on Windows, the physical footprint on macOS.
/// `None` where the platform gives nothing.
pub fn app_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status
            .lines()
            .find(|line| line.starts_with("VmRSS:"))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<u64>().ok())
            .map(|kb| kb * 1024)
    }
    #[cfg(windows)]
    {
        windows_process_memory(windows_current_process()).map(|(ws, private)| ws + private)
    }
    #[cfg(target_os = "macos")]
    {
        macos_footprint(libc_pid()).map(|footprint| footprint)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        None
    }
}

/// The memory of the `ffmpeg` child processes running now, in bytes, as one
/// figure: the same measure as [`app_memory_bytes`] per child, added up.
pub fn ffmpeg_children_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let mut total = 0_u64;
        let entries = std::fs::read_dir("/proc").ok()?;
        let parent = std::process::id().to_string();
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_string_lossy().parse::<u32>().ok() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // The command name comes first and may hold spaces: the fields
            // after the closing bracket count, the parent pid is field 1.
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
            let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
                continue;
            };
            if let Some(kb) = status
                .lines()
                .find(|line| line.starts_with("VmRSS:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
            {
                total += kb * 1024;
            }
        }
        Some(total)
    }
    #[cfg(windows)]
    {
        Some(windows_ffmpeg_children_bytes())
    }
    #[cfg(target_os = "macos")]
    {
        Some(macos_ffmpeg_children_bytes())
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        None
    }
}

/// One TRACE line about the video stores, with every figure the choice is
/// judged by. `held` is what this clip's stored frames take, `detail` names
/// the clip and the mode; nothing is gathered unless Debug is on.
pub fn log_store(stage: &str, held_bytes: usize, detail: &str) {
    if !crash::debug_enabled() {
        return;
    }
    let stores = crate::video::clip::stores_total_bytes();
    let app = app_memory_bytes();
    let ffmpeg = ffmpeg_children_bytes();
    crash::log_debug(&format!(
        "Video mem: {stage}: {detail}, this clip holds {:.1} MB, all stores {:.1} MB, app {:.1} MB, ffmpeg children {:.1} MB",
        held_bytes as f64 / (1024.0 * 1024.0),
        stores as f64 / (1024.0 * 1024.0),
        app.map_or(-1.0, |b| b as f64 / (1024.0 * 1024.0)),
        ffmpeg.map_or(-1.0, |b| b as f64 / (1024.0 * 1024.0)),
    ));
}

// ---------------------------------------------------------------------------
// Windows: the process counters come from kernel32's own GetProcessMemoryInfo,
// the child list from its snapshot of the running processes. No crate, no C
// library beyond the ones Windows always has.
// ---------------------------------------------------------------------------

#[cfg(windows)]
type Handle = *mut std::os::raw::c_void;

/// The exact `PROCESS_MEMORY_COUNTERS` (psapi.h): two `DWORD`s, then nine
/// `SIZE_T`s — no extra padding, no widened fields, so every field lands on
/// the offset `GetProcessMemoryInfo` writes it to. The old shape (a `_pad`
/// after `cb` and a `u64` `PageFaultCount`) shifted every field past it by
/// four bytes and dropped the two peak-quota fields, so the code read
/// `WorkingSetSize` as `QuotaPeakPagedPoolUsage`, `PeakPagefileUsage` as
/// `PrivateUsage`, and asked the API for a buffer smaller than the struct it
/// fills — the Windows memory log was wrong by construction.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_nonpaged_pool_usage: usize,
    quota_nonpaged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[cfg(windows)]
#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[cfg(windows)]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn CloseHandle(object: Handle) -> i32;
    fn GetProcessMemoryInfo(process: Handle, counters: *mut ProcessMemoryCounters, size: u32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
    fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
}

#[cfg(windows)]
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
#[cfg(windows)]
const PROCESS_VM_READ: u32 = 0x0010;
#[cfg(windows)]
const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
#[cfg(windows)]
const INVALID_HANDLE_VALUE: Handle = -1_isize as *mut std::os::raw::c_void;

#[cfg(windows)]
fn windows_current_process() -> Handle {
    unsafe { GetCurrentProcess() }
}

#[cfg(windows)]
fn windows_process_memory(handle: Handle) -> Option<(u64, u64)> {
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            handle,
            &mut counters,
            std::mem::size_of::<ProcessMemoryCounters>() as u32,
        )
    };
    (ok != 0).then_some((counters.working_set as u64, counters.private_usage as u64))
}

#[cfg(windows)]
fn windows_pid_memory(pid: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let memory = windows_process_memory(handle);
        CloseHandle(handle);
        memory.map(|(ws, private)| ws + private)
    }
}

/// The executable's name out of a `sz_exe_file` buffer, cut at the first NUL.
/// The buffer comes from a reused snapshot entry: a name shorter than the
/// one before it leaves the older name's tail behind the NUL, and a
/// `trim_matches('\0')` over the whole thing keeps that stale tail, so the
/// `== "ffmpeg.exe"` match would miss every such child.
#[cfg(windows)]
fn exe_file_name(bytes: &[u16]) -> String {
    let end = bytes
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(bytes.len());
    String::from_utf16_lossy(&bytes[..end]).to_lowercase()
}

#[cfg(windows)]
fn windows_ffmpeg_children_bytes() -> u64 {
    let mut total = 0_u64;
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let parent = GetCurrentProcessId();
        let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut first = Process32FirstW(snapshot, &mut entry) != 0;
        while first {
            let name = exe_file_name(&entry.sz_exe_file);
            if entry.th32_parent_process_id == parent && name == "ffmpeg.exe" {
                total += windows_pid_memory(entry.th32_process_id).unwrap_or(0);
            }
            first = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    total
}

// ---------------------------------------------------------------------------
// macOS: libproc's own calls — the process list, each one's path, and the
// footprint the system itself reports for it.
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn proc_listallpids(buffer: *mut i32, bufsize: i32) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut u8, buffersize: u32) -> i32;
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u8) -> i32;
    fn getpid() -> i32;
}

#[cfg(target_os = "macos")]
const RUSAGE_INFO_V0: i32 = 0;
/// The `rusage_info_v0` the kernel writes: a uuid, then the counters. The
/// physical footprint — macOS's own measure of what a process holds — is the
/// eighth counter.
#[cfg(target_os = "macos")]
#[repr(C)]
struct RUsageInfoV0 {
    uuid: [u8; 16],
    counters: [u64; 40],
}

#[cfg(target_os = "macos")]
fn macos_footprint(pid: i32) -> Option<u64> {
    let mut info = RUsageInfoV0 {
        uuid: [0; 16],
        counters: [0; 40],
    };
    let ok = unsafe {
        proc_pid_rusage(
            pid,
            RUSAGE_INFO_V0,
            &mut info as *mut RUsageInfoV0 as *mut u8,
        )
    };
    (ok == 0).then(|| info.counters[7])
}

#[cfg(target_os = "macos")]
fn libc_pid() -> i32 {
    unsafe { getpid() }
}

#[cfg(target_os = "macos")]
fn macos_ffmpeg_children_bytes() -> u64 {
    let mut total = 0_u64;
    let mut pids = vec![0_i32; 4096];
    let count = unsafe { proc_listallpids(pids.as_mut_ptr(), (pids.len() * 4) as i32) };
    if count <= 0 {
        return 0;
    }
    for slot in pids.iter().take(count as usize) {
        let pid = *slot;
        if pid <= 0 {
            continue;
        }
        let mut path = [0_u8; 1024];
        let len = unsafe { proc_pidpath(pid, path.as_mut_ptr(), path.len() as u32) };
        if len <= 0 {
            continue;
        }
        let path = String::from_utf8_lossy(&path[..len as usize]).to_lowercase();
        if path.ends_with("/ffmpeg") {
            total += macos_footprint(pid).unwrap_or(0);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_memory_is_a_plausible_figure() {
        // Whatever the platform, an app that is running holds at least a few
        // MB and less than any sane limit; the figure exists everywhere the
        // app builds.
        let bytes = app_memory_bytes().expect("every platform reports one");
        assert!(bytes > 8 * 1024 * 1024, "too small: {bytes}");
        assert!(bytes < 64 * 1024 * 1024 * 1024, "too large: {bytes}");
    }

    #[test]
    fn children_figure_is_nothing_or_a_plausible_figure() {
        if let Some(bytes) = ffmpeg_children_bytes() {
            assert!(bytes < 16 * 1024 * 1024 * 1024, "too large: {bytes}");
        }
    }

    /// C4-7: the counters struct must match `PROCESS_MEMORY_COUNTERS`
    /// (psapi.h) field for field — two `DWORD`s then nine `SIZE_T`s — or
    /// `GetProcessMemoryInfo` writes into the wrong offsets and the buffer
    /// size handed to it is wrong. The old shape (`_pad` + a `u64`
    /// `PageFaultCount`) shifted every field past it.
    #[cfg(windows)]
    #[test]
    fn the_process_memory_counters_match_the_windows_layout() {
        use std::mem::{offset_of, size_of};
        // Two DWORDs then nine SIZE_Ts, with the alignment repr(C) gives.
        assert_eq!(
            size_of::<ProcessMemoryCounters>(),
            2 * size_of::<u32>() + 9 * size_of::<usize>()
        );
        assert_eq!(offset_of!(ProcessMemoryCounters, cb), 0);
        assert_eq!(offset_of!(ProcessMemoryCounters, page_fault_count), 4);
        assert_eq!(
            offset_of!(ProcessMemoryCounters, peak_working_set),
            8
        );
        assert_eq!(
            offset_of!(ProcessMemoryCounters, working_set),
            8 + size_of::<usize>()
        );
        // The ninth SIZE_T: eight sit before it after the two DWORDs.
        assert_eq!(
            offset_of!(ProcessMemoryCounters, private_usage),
            8 + 8 * size_of::<usize>()
        );
    }

    /// C4-7: the name comes out of a reused buffer — a shorter name leaves
    /// the older name's tail behind its NUL, and trimming NULs from both
    /// ends of the whole string keeps that tail, so the `== "ffmpeg.exe"`
    /// match misses the child. Cut at the first NUL instead.
    #[cfg(windows)]
    #[test]
    fn a_stale_tail_after_the_nul_does_not_break_the_name_match() {
        let mut bytes = [0u16; 260];
        for (i, c) in "ffmpeg.exe".encode_utf16().enumerate() {
            bytes[i] = c;
        }
        // The NUL is in place; the older, longer name's tail sits after it.
        assert_eq!(bytes[10], 0);
        for (i, c) in "orer.exe".encode_utf16().enumerate() {
            bytes[11 + i] = c;
        }
        assert_eq!(exe_file_name(&bytes), "ffmpeg.exe");
        // The old trim_matches('\0') over the whole buffer kept the tail.
        let old = String::from_utf16_lossy(&bytes)
            .trim_matches('\0')
            .to_lowercase();
        assert_ne!(old, "ffmpeg.exe", "the old trim would have matched");
    }
}
