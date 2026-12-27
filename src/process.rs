//! Starting the programs the app runs on the user's behalf.
//!
//! The app itself is a windowed program (`windows_subsystem = "windows"` in
//! `main.rs`), so on Windows every child it starts would bring up a console
//! window of its own unless it is told otherwise. The helper programs —
//! `netsh`, `route`, `ffmpeg -version`, … — must not flash one at the user.

use std::process::Command;

/// The Windows `CREATE_NO_WINDOW` creation flag: the child gets no console
/// window of its own.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Start `cmd` without the console window Windows would otherwise give it.
///
/// A `#[cfg(windows)]` wrapper: on Windows it sets [`CREATE_NO_WINDOW`]
/// through `std::os::windows::process::CommandExt`; on every other platform
/// it changes nothing and hands the command straight back. Apply it to every
/// program the app spawns that owes the user no window of its own — the scan
/// test below fails the build on a spawn that forgot it, unless the site is
/// on the allow-list with its reason.
///
/// The replay children are the exception:
/// `crate::video::ffmpeg::spawn_replay_child` owns their creation flags (and
/// their priority), so a caller must not set them twice.
pub fn no_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The helper hands back the very command it was given — on every
    /// platform; on Windows the flag is set by the time it returns.
    #[test]
    fn no_console_returns_the_same_command() {
        let mut cmd = Command::new("true");
        let returned = no_console(&mut cmd);
        assert!(std::ptr::eq(
            returned as *const Command,
            &cmd as *const Command
        ));
    }

    /// Files whose spawns are intentional or platform-bound, with the reason
    /// the failure message carries. Paths are relative to `src/`; a directory
    /// entry covers everything under it.
    const ALLOWED: &[(&str, &str)] = &[
        (
            "backend.rs",
            "the simulator launch is intentional: the simulator owns its window",
        ),
        (
            "updates.rs",
            "the update relaunch is intentional; the /bin/sh bundle helper is macOS/Unix-only",
        ),
        (
            "web/firewall.rs",
            "the firewall tools are Unix/macOS; netsh is never spawned here",
        ),
        (
            "open_connect/discovery.rs",
            "the lsof probes sit in #[cfg(target_os = \"macos\")] mod platform",
        ),
        (
            "ble/bond_policy.rs",
            "bluetoothctl is the Linux-only BlueZ tool",
        ),
        (
            "launch_monitor/mlm/mlm2pro/native_ble/direct_wifi.rs",
            "tokio::process::Command, flagged in the netsh investigation; left alone on purpose",
        ),
        (
            "bin/mlm2pro_usb_bridge",
            "the macOS-only USB bridge binary (ifconfig/ipconfig)",
        ),
    ];

    /// The markers that say a spawn knows about the console window: the
    /// shared helper, an inline creation flag, or the replay-child helper
    /// that owns both.
    const MARKERS: &[&str] = &[
        "no_console(",
        "creation_flags(",
        "CREATE_NO_WINDOW",
        "spawn_replay_child",
    ];

    /// Every `Command::new` in `src/` outside a test, an allow-listed file
    /// and a `#[cfg]` that excludes Windows must carry a marker near it (the
    /// helper, an inline flag, or `spawn_replay_child`): a new spawn that
    /// forgot the console flag fails here, with the file and the line.
    #[test]
    fn every_spawn_knows_about_the_console_window() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&root, &mut files);
        let test_only = test_only_files(&files);
        let mut offenders: Vec<String> = Vec::new();
        for path in &files {
            if test_only.contains(path) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let lines = prod_lines(&text);
            for (i, line) in lines.iter().enumerate() {
                if !line.contains("Command::new") || line.trim_start().starts_with("//") {
                    continue;
                }
                if ALLOWED
                    .iter()
                    .any(|(p, _)| rel == *p || rel.starts_with(&format!("{p}/")))
                {
                    continue;
                }
                let from = i.saturating_sub(25);
                let window = &lines[from..(i + 21).min(lines.len())];
                if window.iter().any(|l| MARKERS.iter().any(|m| l.contains(m))) {
                    continue;
                }
                // A `#[cfg(...)]` above the spawn that names a non-Windows
                // platform and not Windows exempts the site.
                if lines[from..i]
                    .iter()
                    .rev()
                    .find(|l| l.contains("#[cfg("))
                    .is_some_and(|l| excludes_windows(l))
                {
                    continue;
                }
                offenders.push(format!("{}:{}: {}", rel, i + 1, line.trim()));
            }
        }
        assert!(
            offenders.is_empty(),
            "spawns without the no-console treatment (use crate::process::no_console, \
             or add the file to the scan's allow-list with its reason): {}",
            offenders.join("; ")
        );
    }

    /// The files the tree declares test-only (`#[cfg(test)] mod NAME;`):
    /// their whole content is test code, so the spawn scan skips them.
    fn test_only_files(files: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
        let mut set = Vec::new();
        for path in files {
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if line.trim() != "#[cfg(test)]" {
                    continue;
                }
                let mut j = i + 1;
                while j < lines.len() && lines[j].trim_start().starts_with("#[") {
                    j += 1;
                }
                let mut decl = lines.get(j).copied().unwrap_or("").trim();
                for prefix in ["pub(crate) ", "pub(super) ", "pub "] {
                    if let Some(rest) = decl.strip_prefix(prefix) {
                        decl = rest.trim_start();
                    }
                }
                if let Some(name) = decl
                    .strip_prefix("mod ")
                    .and_then(|s| s.strip_suffix(';'))
                    .map(str::trim)
                {
                    if let Some(dir) = path.parent() {
                        set.push(dir.join(format!("{name}.rs")));
                    }
                }
            }
        }
        set
    }

    /// Whether a `#[cfg(...)]` line names a non-Windows platform and not
    /// Windows at all (`#[cfg(unix)]`, `#[cfg(target_os = \"linux\")]`, …).
    fn excludes_windows(cfg_line: &str) -> bool {
        let unixy = ["macos", "linux", "unix", "darwin"]
            .iter()
            .any(|p| cfg_line.contains(p));
        unixy && !cfg_line.contains("windows")
    }

    /// Every `.rs` file under `dir`, recursively.
    fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    /// The file's lines with every `#[cfg(test)] mod ... { ... }` block
    /// blanked out — the lines stay, empty, so the line numbers in a failure
    /// message stay true. A top-level test module closes with a `}` at
    /// column 0 (the rustfmt shape every one here has); `#[cfg(test)]` items
    /// that are not modules stay in, so their spawns are still scanned.
    fn prod_lines(text: &str) -> Vec<String> {
        let lines: Vec<&str> = text.lines().collect();
        let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        let mut i = 0;
        while i < lines.len() {
            if lines[i].trim() != "#[cfg(test)]" {
                i += 1;
                continue;
            }
            // Past the attribute (and any further attribute lines) to the
            // item declaration.
            let mut j = i + 1;
            while j < lines.len()
                && (lines[j].trim_start().starts_with("#[") || lines[j].trim().is_empty())
            {
                j += 1;
            }
            let decl = lines.get(j).copied().unwrap_or("").trim_start();
            let is_mod = ["mod ", "pub mod ", "pub(crate) mod ", "pub(super) mod "]
                .iter()
                .any(|p| decl.starts_with(p));
            if !is_mod {
                // A plain cfg(test) item: leave it scanned.
                i += 1;
                continue;
            }
            if !decl.contains('{') {
                // A file module (`mod x;`): just the declaration line.
                out[j] = String::new();
                i = j + 1;
                continue;
            }
            // Blank the module: its declaration line to its closing brace,
            // the one at column 0 (every line inside a rustfmt-shaped module
            // is indented, so only the module's own closer sits there).
            while j < lines.len() {
                out[j] = String::new();
                let closes = lines[j] == "}";
                j += 1;
                if closes {
                    break;
                }
            }
            i = j;
        }
        out
    }
}
