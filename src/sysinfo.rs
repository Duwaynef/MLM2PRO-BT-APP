//! The one startup line of hardware identity for log bundles: OS, CPU name,
//! core/thread count, total RAM and GPU names — never a hostname, user name,
//! serial or path. Every section falls back to "unknown"; the callers build it
//! off the startup path (a thread) because a GPU enumeration or an `lspci`
//! run can be slow and the line must never delay the app.
//!
//! No new dependency: Linux and macOS read their own files and sysctls
//! through `libc` (already a dependency there), Windows reads the registry
//! and two system-information calls through `windows-sys` (already a
//! dependency there), and everything else comes from `std`.

/// Log the one-line system summary. Call from a background thread at startup.
pub fn log_once(logger: &crate::logger::AppLogger) {
    logger.info(format!("System: {}", system_info_line()));
}

/// The summary: `OS | CPU: name | cores / threads | RAM: size | GPU: names`.
/// Each section falls back to "unknown"; nothing here carries a hostname,
/// user name, serial or path.
pub fn system_info_line() -> String {
    format!(
        "{} | CPU: {} | {} | RAM: {} | GPU: {}",
        os_name(),
        cpu_name(),
        core_thread_summary(),
        total_ram(),
        gpu_summary(),
    )
}

/// One monitor as the display line shows it: physical pixels, OS scale
/// factor, refresh rate when known, and whether it is the primary one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub refresh_hz: Option<f32>,
    pub primary: bool,
}

/// The display summary: the monitor count, then per monitor
/// `WxH px, scale S, N Hz` (`refresh unknown` when not available) with
/// `, primary` on the primary one. Sizes only: no monitor name, serial or
/// EDID data ever goes in.
pub fn format_display_line(monitors: &[DisplayInfo]) -> String {
    if monitors.is_empty() {
        return "no monitor information".to_string();
    }
    let list: Vec<String> = monitors
        .iter()
        .map(|m| {
            let hz = match m.refresh_hz {
                Some(hz) if hz > 0.0 => format!("{hz:.0} Hz"),
                _ => "refresh unknown".to_string(),
            };
            let primary = if m.primary { ", primary" } else { "" };
            format!(
                "{}x{} px, scale {:.2}, {hz}{primary}",
                m.width, m.height, m.scale
            )
        })
        .collect();
    format!(
        "{} monitor{} | {}",
        monitors.len(),
        if monitors.len() == 1 { "" } else { "s" },
        list.join(" | ")
    )
}

/// `MONITORINFOF_PRIMARY` of the Win32 `MONITORINFO.dwFlags`.
#[cfg_attr(not(windows), allow(dead_code))]
const MONITOR_PRIMARY_FLAG: u32 = 1;

/// One monitor from what Windows reports, as plain numbers (kept apart from
/// the Win32 calls so it is tested on every OS): `pels` is the panel's
/// current mode in physical pixels, `rect` the monitor rectangle the window
/// system uses (it is the same size as `pels` for a DPI-aware process), `dpi`
/// the effective DPI (96 = 100 %), `hz` the mode's refresh rate (0 =
/// unknown), `flags` `MONITORINFO.dwFlags`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn monitor_from_raw(
    pels: (u32, u32),
    rect: (i32, i32),
    dpi: Option<u32>,
    hz: u32,
    flags: u32,
) -> DisplayInfo {
    let scale = match dpi {
        Some(dpi) if dpi > 0 => dpi as f32 / 96.0,
        _ if rect.0 > 0 && pels.0 > 0 => pels.0 as f32 / rect.0 as f32,
        _ => 1.0,
    };
    DisplayInfo {
        width: pels.0,
        height: pels.1,
        scale,
        // 0 and 1 are the "hardware default" values of dmDisplayFrequency.
        refresh_hz: (hz > 1).then_some(hz as f32),
        primary: flags & MONITOR_PRIMARY_FLAG != 0,
    }
}

/// Every monitor the system has. Only Windows lists them (Win32); elsewhere
/// the window's own monitor is all the app knows (`None`). Never a name, a
/// serial or any EDID data: the device name Windows hands back is used only
/// to ask for that monitor's mode and is dropped.
pub fn all_monitors() -> Option<Vec<DisplayInfo>> {
    #[cfg(windows)]
    {
        windows_monitors()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn windows_monitors() -> Option<Vec<DisplayInfo>> {
    use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW,
        ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = &mut *(data as *mut Vec<DisplayInfo>);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut _) == 0 {
            return 1;
        }
        let rc = info.monitorInfo.rcMonitor;
        let rect = (rc.right - rc.left, rc.bottom - rc.top);
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        let have_mode =
            EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0;
        let (pels, hz) = if have_mode {
            (
                (mode.dmPelsWidth, mode.dmPelsHeight),
                mode.dmDisplayFrequency,
            )
        } else {
            ((rect.0.max(0) as u32, rect.1.max(0) as u32), 0)
        };
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        let dpi = (GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0)
            .then_some(dpi_x);
        list.push(monitor_from_raw(
            pels,
            rect,
            dpi,
            hz,
            info.monitorInfo.dwFlags,
        ));
        1
    }

    let mut list: Vec<DisplayInfo> = Vec::new();
    // SAFETY: `collect` only runs inside this call and `list` outlives it.
    let ok = unsafe {
        EnumDisplayMonitors(
            0, // HDC is an isize in windows-sys 0.52: 0 = the whole virtual screen
            std::ptr::null(),
            Some(collect),
            &mut list as *mut Vec<DisplayInfo> as LPARAM,
        )
    };
    (ok != 0 && !list.is_empty()).then_some(list)
}

fn unknown_or(value: String) -> String {
    if value.trim().is_empty() {
        "unknown".to_string()
    } else {
        value
    }
}

/// Human-readable total RAM, e.g. "16.0 GB".
fn total_ram() -> String {
    match total_ram_bytes() {
        Some(bytes) if bytes > 0 => format_bytes(bytes),
        _ => "unknown".to_string(),
    }
}

fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let gib = bytes as f64 / GIB;
    if gib >= 1.0 {
        format!("{gib:.1} GB")
    } else {
        format!(
            "{} MB",
            ((bytes as f64) / (1024.0 * 1024.0)).max(1.0) as u64
        )
    }
}

fn core_thread_summary() -> String {
    let threads = std::thread::available_parallelism()
        .ok()
        .map(|n| n.get())
        .filter(|n| *n > 0);
    let cores = physical_cores().filter(|n| *n > 0);
    match (cores, threads) {
        (Some(cores), Some(threads)) => format!("{cores} cores / {threads} threads"),
        (None, Some(threads)) => format!("{threads} threads"),
        (Some(cores), None) => format!("{cores} cores"),
        (None, None) => "unknown".to_string(),
    }
}

fn gpu_summary() -> String {
    let names = gpu_names();
    if names.is_empty() {
        "unknown".to_string()
    } else {
        names.join(" + ")
    }
}

/// Display-adapter names, best effort; empty when nothing is known.
fn gpu_names() -> Vec<String> {
    platform_gpu_names()
}

#[cfg(target_os = "linux")]
fn platform_gpu_names() -> Vec<String> {
    // `lspci` names the display controllers; when it is not installed (or
    // fails) the section reads "unknown", which is fine.
    let output = std::process::Command::new("lspci")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_lspci_gpus(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(windows)]
fn platform_gpu_names() -> Vec<String> {
    win::display_gpu_names()
}

#[cfg(target_os = "macos")]
fn platform_gpu_names() -> Vec<String> {
    // No cheap GPU name without IOKit or a slow `system_profiler` run; the
    // section reads "unknown".
    Vec::new()
}

/// Display-controller lines from `lspci`, names only, in order:
/// "01:00.0 VGA compatible controller: NVIDIA ... (rev a1)" -> "NVIDIA ...".
#[cfg(any(target_os = "linux", test))]
/// The "(rev ...)" suffix goes, duplicates go, everything else stays.
fn parse_lspci_gpus(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let is_gpu = line.contains("VGA compatible controller")
            || line.contains("3D controller")
            || line.contains("Display controller");
        if !is_gpu {
            continue;
        }
        // Everything after the last ": " is the device name; the slot and
        // the controller type come before it.
        let Some((_, name)) = line.rsplit_once(": ") else {
            continue;
        };
        let name = name.split(" (rev ").next().unwrap_or(name).trim();
        if !name.is_empty() && !names.iter().any(|seen| seen == name) {
            names.push(name.to_string());
        }
    }
    names
}

#[cfg(any(target_os = "linux", test))]
/// The first "model name" (x86) or "Model" (some ARM) value of `/proc/cpuinfo`.
fn parse_cpuinfo_model(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if matches!(key.trim(), "model name" | "Model") {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Physical cores of `/proc/cpuinfo`: the unique (physical id, core id)
/// pairs — SMT siblings of one core share a pair. `None` when the file
#[cfg(any(target_os = "linux", test))]
/// carries neither (some ARM builds), and the summary says threads only.
fn parse_cpuinfo_cores(text: &str) -> Option<usize> {
    let mut pairs: std::collections::BTreeSet<(String, String)> = std::collections::BTreeSet::new();
    let mut phys: Option<String> = None;
    let mut core: Option<String> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            // A blank line ends one processor's block.
            if let (Some(p), Some(c)) = (phys.take(), core.take()) {
                pairs.insert((p, c));
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "physical id" => phys = Some(value.trim().to_string()),
            "core id" => core = Some(value.trim().to_string()),
            _ => {}
        }
    }
    // The last block has no trailing blank line.
    if let (Some(p), Some(c)) = (phys, core) {
        pairs.insert((p, c));
    }
    if pairs.is_empty() {
        None
    } else {
        Some(pairs.len())
    }
}

#[cfg(any(target_os = "linux", test))]
/// The `PRETTY_NAME` of `/etc/os-release`, quotes removed.
fn parse_os_release(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
            let name = rest.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Total RAM in bytes; `None` when it cannot be read.
fn total_ram_bytes() -> Option<u64> {
    platform_total_ram_bytes()
}

#[cfg(target_os = "linux")]
fn platform_total_ram_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn platform_total_ram_bytes() -> Option<u64> {
    sysctl_u64("hw.memsize")
}

#[cfg(windows)]
fn platform_total_ram_bytes() -> Option<u64> {
    unsafe {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) == 0 {
            return None;
        }
        Some(status.ullTotalPhys)
    }
}

/// Physical cores, best effort; `None` when the platform does not answer.
fn physical_cores() -> Option<usize> {
    platform_physical_cores()
}

#[cfg(target_os = "linux")]
fn platform_physical_cores() -> Option<usize> {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| parse_cpuinfo_cores(&text))
}

#[cfg(target_os = "macos")]
fn platform_physical_cores() -> Option<usize> {
    sysctl_u64("hw.physicalcpu").map(|n| n as usize)
}

#[cfg(windows)]
fn platform_physical_cores() -> Option<usize> {
    unsafe {
        use windows_sys::Win32::System::SystemInformation::{
            GetLogicalProcessorInformationEx, RelationProcessorCore,
        };
        let mut len = 0u32;
        // The first call fails and reports the needed size.
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len);
        if len == 0 || len > 16 * 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            buf.as_mut_ptr().cast(),
            &mut len,
        ) == 0
        {
            return None;
        }
        // With RelationProcessorCore every record is one physical core and
        // carries its own size in the second field (Relationship, then Size);
        // walking by that size needs no assumption about the union behind
        // it — the plain GetLogicalProcessorInformation record orders its
        // fields differently across SDK generations.
        let mut cores = 0usize;
        let mut offset = 0usize;
        while offset + 8 <= len as usize {
            let size = u32::from_ne_bytes([
                buf[offset + 4],
                buf[offset + 5],
                buf[offset + 6],
                buf[offset + 7],
            ]);
            if size < 8 || offset + size as usize > len as usize {
                break;
            }
            cores += 1;
            offset += size as usize;
        }
        if cores == 0 {
            None
        } else {
            Some(cores)
        }
    }
}

/// The OS name and version, e.g. "Windows 11 Pro 24H2 (build 26100)",
/// "Ubuntu 24.04.2 LTS" or "macOS 15.2".
fn os_name() -> String {
    unknown_or(platform_os_name())
}

#[cfg(target_os = "linux")]
fn platform_os_name() -> String {
    if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
        if let Some(name) = parse_os_release(&text) {
            return name;
        }
    }
    // Fall back to the kernel's own name and release.
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } == 0 {
        let release = c_chars_to_string(&uts.release);
        if !release.is_empty() {
            return format!("Linux {release}");
        }
    }
    "unknown".to_string()
}

#[cfg(target_os = "macos")]
fn platform_os_name() -> String {
    match sysctl_string("kern.osproductversion") {
        Some(version) => format!("macOS {version}"),
        None => "macOS".to_string(),
    }
}

#[cfg(windows)]
fn platform_os_name() -> String {
    const BASE: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    windows_os_line(
        win::read_string(BASE, "ProductName"),
        win::read_string(BASE, "DisplayVersion"),
        win::read_string(BASE, "CurrentBuild"),
    )
}

/// First build number of Windows 11.
#[cfg(any(windows, test))]
const WINDOWS_11_FIRST_BUILD: u32 = 22000;

/// Builds the Windows OS line from the registry values. Windows 11 still
/// stores "Windows 10 ..." as `ProductName`, so the build number decides.
#[cfg(any(windows, test))]
fn windows_os_line(
    product: Option<String>,
    display: Option<String>,
    build: Option<String>,
) -> String {
    let mut line = product.unwrap_or_else(|| "Windows".to_string());
    let is_11 = build
        .as_deref()
        .and_then(|b| b.trim().parse::<u32>().ok())
        .is_some_and(|b| b >= WINDOWS_11_FIRST_BUILD);
    if is_11 {
        if let Some(rest) = line.strip_prefix("Windows 10") {
            line = format!("Windows 11{rest}");
        }
    }
    if let Some(version) = display {
        line.push(' ');
        line.push_str(&version);
    }
    if let Some(build) = build {
        line.push_str(&format!(" (build {build})"));
    }
    line
}

#[cfg(test)]
mod windows_os_line_tests {
    use super::windows_os_line;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn windows_11_builds_are_named_windows_11() {
        assert_eq!(
            windows_os_line(s("Windows 10 Home"), s("26H2"), s("26300")),
            "Windows 11 Home 26H2 (build 26300)"
        );
        assert_eq!(
            windows_os_line(s("Windows 10 Pro"), s("21H2"), s("22000")),
            "Windows 11 Pro 21H2 (build 22000)"
        );
    }

    #[test]
    fn windows_10_builds_stay_windows_10() {
        assert_eq!(
            windows_os_line(s("Windows 10 Pro"), s("22H2"), s("19045")),
            "Windows 10 Pro 22H2 (build 19045)"
        );
    }

    #[test]
    fn missing_or_odd_values_do_not_rename() {
        assert_eq!(windows_os_line(None, None, None), "Windows");
        assert_eq!(
            windows_os_line(s("Windows 10 Home"), None, s("x")),
            "Windows 10 Home (build x)"
        );
        assert_eq!(
            windows_os_line(s("Windows 11 Home"), None, s("26100")),
            "Windows 11 Home (build 26100)"
        );
    }
}

/// The CPU's own name, e.g. "Intel(R) Core(TM) i7-..." — never a serial.
fn cpu_name() -> String {
    unknown_or(platform_cpu_name())
}

#[cfg(target_os = "linux")]
fn platform_cpu_name() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| parse_cpuinfo_model(&text))
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(target_os = "macos")]
fn platform_cpu_name() -> String {
    sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|| "unknown".to_string())
}

#[cfg(windows)]
fn platform_cpu_name() -> String {
    win::read_string(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    )
    .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(target_os = "linux")]
fn c_chars_to_string(chars: &[std::os::raw::c_char]) -> String {
    let mut bytes: Vec<u8> = Vec::new();
    for &c in chars {
        if c == 0 {
            break;
        }
        bytes.push(c as u8);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_os = "macos")]
fn sysctl_bytes(name: &str) -> Option<Vec<u8>> {
    let c_name = std::ffi::CString::new(name).ok()?;
    let mut len = 0usize;
    if unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || len == 0
    {
        return None;
    }
    let mut buf = vec![0u8; len];
    if unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    Some(buf)
}

#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
    let buf = sysctl_bytes(name)?;
    let text = String::from_utf8_lossy(&buf).trim_matches('\0').to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let buf = sysctl_bytes(name)?;
    if buf.is_empty() || buf.len() > 8 {
        return None;
    }
    let mut padded = [0u8; 8];
    padded[..buf.len()].copy_from_slice(&buf);
    Some(u64::from_le_bytes(padded))
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::*;

    /// The display-adapter class key; its `0000`-style subkeys hold one
    /// adapter each, and `DriverDesc` is the name Windows shows.
    const DISPLAY_CLASS_KEY: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// One REG_SZ value of an open key.
    unsafe fn query_string(key: HKEY, name: &str) -> Option<String> {
        let name_w = wide(name);
        let mut buf = [0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let mut typ = 0u32;
        let status = RegQueryValueExW(
            key,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut typ,
            buf.as_mut_ptr().cast(),
            &mut len,
        );
        if status != ERROR_SUCCESS || typ != REG_SZ {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    /// One REG_SZ value under `sub_key` of HKLM.
    pub fn read_string(sub_key: &str, value: &str) -> Option<String> {
        unsafe {
            // windows-sys names handles `isize`; 0 is the null handle.
            let mut key: HKEY = 0;
            let sub = wide(sub_key);
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.as_ptr(), 0, KEY_READ, &mut key)
                != ERROR_SUCCESS
            {
                return None;
            }
            let text = query_string(key, value);
            RegCloseKey(key);
            text
        }
    }

    /// The `DriverDesc` of every display adapter, in key order, deduplicated:
    /// the GPU names Windows itself reports. Best effort — an enumeration
    /// that fails reads "unknown" in the startup line.
    pub fn display_gpu_names() -> Vec<String> {
        unsafe {
            let mut class_key: HKEY = 0;
            let key = wide(DISPLAY_CLASS_KEY);
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                0,
                KEY_READ,
                &mut class_key,
            ) != ERROR_SUCCESS
            {
                return Vec::new();
            }
            let mut names: Vec<String> = Vec::new();
            let mut index = 0u32;
            loop {
                // Subkey names are short ("0000" …); anything longer is not
                // an adapter key and the buffer simply truncates.
                let mut sub = [0u16; 64];
                let mut sub_len = sub.len() as u32;
                let status = RegEnumKeyExW(
                    class_key,
                    index,
                    sub.as_mut_ptr(),
                    &mut sub_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if status != ERROR_SUCCESS {
                    // ERROR_NO_MORE_FILES (or anything else) ends it.
                    break;
                }
                index += 1;
                let end = sub.iter().position(|&c| c == 0).unwrap_or(sub.len());
                let sub_name = String::from_utf16_lossy(&sub[..end]);
                if let Some(desc) = read_sub_string(class_key, &sub_name, "DriverDesc") {
                    if !names.contains(&desc) {
                        names.push(desc);
                    }
                }
                if names.len() >= 4 {
                    break;
                }
            }
            RegCloseKey(class_key);
            names
        }
    }

    /// One REG_SZ value under `sub_key` of an open key.
    unsafe fn read_sub_string(base: HKEY, sub_key: &str, value: &str) -> Option<String> {
        unsafe {
            let mut key: HKEY = 0;
            let sub = wide(sub_key);
            if RegOpenKeyExW(base, sub.as_ptr(), 0, KEY_READ, &mut key) != ERROR_SUCCESS {
                return None;
            }
            let text = query_string(key, value);
            RegCloseKey(key);
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_parsing() {
        assert_eq!(
            parse_os_release("NAME=Arch Linux\nPRETTY_NAME=\"Arch Linux\"\nID=arch\n"),
            Some("Arch Linux".to_string())
        );
        assert_eq!(
            parse_os_release("PRETTY_NAME=Ubuntu 24.04.2 LTS\n"),
            Some("Ubuntu 24.04.2 LTS".to_string())
        );
        assert_eq!(parse_os_release("NAME=No pretty here\n"), None);
        assert_eq!(parse_os_release("PRETTY_NAME=\"\"\n"), None);
    }

    #[test]
    fn cpuinfo_model_parsing() {
        let text = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz\ncpu MHz\t: 3700.000\n";
        assert_eq!(
            parse_cpuinfo_model(text),
            Some("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz".to_string())
        );
        // Some ARM builds say "Model" instead.
        assert_eq!(
            parse_cpuinfo_model("Model\t: Apple M2\n"),
            Some("Apple M2".to_string())
        );
        assert_eq!(parse_cpuinfo_model("processor\t: 0\n"), None);
    }

    #[test]
    fn cpuinfo_physical_cores_count_pairs_not_siblings() {
        // 2 sockets x 4 cores x 2 threads = 16 processors, 8 physical cores.
        let mut text = String::new();
        for socket in 0..2 {
            for core in 0..4 {
                for thread in 0..2 {
                    text.push_str(&format!(
                        "processor\t: {}\nphysical id\t: {socket}\ncore id\t: {core}\n",
                        socket * 8 + core * 2 + thread
                    ));
                    text.push('\n');
                }
            }
        }
        assert_eq!(parse_cpuinfo_cores(&text), Some(8));
        // No core id at all: nothing to count.
        assert_eq!(
            parse_cpuinfo_cores("processor\t: 0\nmodel name\t: X\n"),
            None
        );
    }

    #[test]
    fn lspci_names_only_the_display_controllers() {
        let text = "\
00:02.0 VGA compatible controller: Intel Corporation UHD Graphics 770 (rev 02)
00:14.0 USB controller: Intel Corporation device
01:00.0 3D controller: NVIDIA Corporation GP107M [GeForce GTX 1050 Mobile] (rev a1)
02:00.0 Display controller: Advanced Micro Devices, Inc. [AMD/ATI] Radeon (rev c4)
";
        assert_eq!(
            parse_lspci_gpus(text),
            vec![
                "Intel Corporation UHD Graphics 770".to_string(),
                "NVIDIA Corporation GP107M [GeForce GTX 1050 Mobile]".to_string(),
                "Advanced Micro Devices, Inc. [AMD/ATI] Radeon".to_string(),
            ]
        );
        assert!(parse_lspci_gpus("00:14.0 USB controller: Intel\n").is_empty());
    }

    fn mon(w: u32, h: u32, scale: f32, hz: Option<f32>, primary: bool) -> DisplayInfo {
        DisplayInfo {
            width: w,
            height: h,
            scale,
            refresh_hz: hz,
            primary,
        }
    }

    #[test]
    fn the_display_line_for_one_monitor() {
        let line = format_display_line(&[mon(2560, 1440, 1.5, Some(144.0), true)]);
        assert_eq!(
            line,
            "1 monitor | 2560x1440 px, scale 1.50, 144 Hz, primary"
        );
    }

    #[test]
    fn the_display_line_for_three_monitors_marks_only_the_primary() {
        let line = format_display_line(&[
            mon(1920, 1080, 1.0, Some(60.0), false),
            mon(3840, 2160, 2.0, Some(59.94), true),
            mon(1280, 720, 1.0, Some(60.0), false),
        ]);
        assert!(line.starts_with("3 monitors | "), "{line}");
        assert_eq!(line.matches("primary").count(), 1, "{line}");
        assert!(
            line.contains("3840x2160 px, scale 2.00, 60 Hz, primary"),
            "{line}"
        );
        assert!(!line.contains('\n'));
    }

    #[test]
    fn a_missing_refresh_rate_is_said_so_and_an_empty_list_too() {
        assert_eq!(
            format_display_line(&[mon(1920, 1080, 1.0, None, false)]),
            "1 monitor | 1920x1080 px, scale 1.00, refresh unknown"
        );
        assert_eq!(
            format_display_line(&[mon(1920, 1080, 1.0, Some(0.0), false)]),
            "1 monitor | 1920x1080 px, scale 1.00, refresh unknown"
        );
        assert_eq!(format_display_line(&[]), "no monitor information");
    }

    #[test]
    fn a_windows_monitor_reading_becomes_a_display_entry() {
        // 4K at 150 %, 60 Hz, primary.
        let m = monitor_from_raw((3840, 2160), (3840, 2160), Some(144), 60, 1);
        assert_eq!(m, mon(3840, 2160, 1.5, Some(60.0), true));
        // Not DPI aware: the rectangle is the scaled size; no DPI answer.
        let m = monitor_from_raw((3840, 2160), (2560, 1440), None, 144, 0);
        assert_eq!(m, mon(3840, 2160, 1.5, Some(144.0), false));
        // "Hardware default" frequencies (0, 1) mean unknown.
        assert_eq!(
            monitor_from_raw((1920, 1080), (1920, 1080), Some(96), 1, 0).refresh_hz,
            None
        );
        assert_eq!(
            monitor_from_raw((1920, 1080), (1920, 1080), Some(96), 0, 0).refresh_hz,
            None
        );
        // Nothing usable: scale 1.
        assert_eq!(monitor_from_raw((0, 0), (0, 0), None, 0, 0).scale, 1.0);
        // The whole line, three monitors, one primary.
        let line = format_display_line(&[
            monitor_from_raw((2560, 1440), (2560, 1440), Some(96), 144, 1),
            monitor_from_raw((1920, 1080), (1920, 1080), Some(96), 60, 0),
            monitor_from_raw((1920, 1080), (1920, 1080), Some(120), 60, 0),
        ]);
        assert!(
            line.starts_with("3 monitors | 2560x1440 px, scale 1.00, 144 Hz, primary"),
            "{line}"
        );
        assert!(line.ends_with("1920x1080 px, scale 1.25, 60 Hz"), "{line}");
    }

    #[cfg(not(windows))]
    #[test]
    fn only_windows_lists_every_monitor() {
        assert!(all_monitors().is_none());
    }

    #[test]
    fn ram_formats_readably() {
        assert_eq!(format_bytes(16 * 1024 * 1024 * 1024), "16.0 GB");
        assert_eq!(
            format_bytes(15 * 1024 * 1024 * 1024 + 512 * 1024 * 1024),
            "15.5 GB"
        );
        assert!(format_bytes(512 * 1024 * 1024).ends_with(" MB"));
    }

    #[test]
    fn the_line_has_every_section_and_no_newline() {
        let line = system_info_line();
        assert!(!line.contains('\n'), "{line}");
        let parts: Vec<&str> = line.split(" | ").collect();
        assert_eq!(parts.len(), 5, "{line}");
        assert!(!parts[0].trim().is_empty(), "{line}");
        assert!(parts[1].starts_with("CPU: "), "{line}");
        assert!(parts[3].starts_with("RAM: "), "{line}");
        assert!(parts[4].starts_with("GPU: "), "{line}");
        assert!(
            parts[2].contains("threads") || parts[2].contains("cores") || parts[2] == "unknown",
            "{line}"
        );
    }

    /// The line never carries a hostname or user name: whatever the machine's
    /// own name or account is called, it stays out of the log.
    #[test]
    fn the_line_carries_no_hostname_or_username() {
        let line = system_info_line();
        for var in ["COMPUTERNAME", "HOSTNAME", "USERNAME", "USER"] {
            if let Ok(value) = std::env::var(var) {
                if value.len() >= 3 {
                    assert!(!line.contains(&value), "the line carries {var}: {line}");
                }
            }
        }
    }

    /// The Windows startup line reads correctly, headless: run on the build
    /// PC's `cargo test`, no GUI involved.
    #[cfg(windows)]
    #[test]
    fn the_windows_line_reads_correctly() {
        let line = system_info_line();
        assert!(line.starts_with("Windows"), "{line}");
        assert!(!line.contains("CPU: unknown"), "{line}");
        // The physical core count comes from the processor-core records; a
        // real machine must show "N cores / M threads", not threads alone.
        assert!(line.contains("cores /"), "{line}");
        assert!(line.contains("threads"), "{line}");
        assert!(!line.contains("RAM: unknown"), "{line}");
        assert!(
            !line.contains("GPU: unknown"),
            "the GPU name should be found: {line}"
        );
        assert!(!line.contains('\\'), "no paths in the line: {line}");
        for var in ["COMPUTERNAME", "USERNAME"] {
            if let Ok(value) = std::env::var(var) {
                if value.len() >= 3 {
                    assert!(!line.contains(&value), "the line carries {var}: {line}");
                }
            }
        }
    }
}
