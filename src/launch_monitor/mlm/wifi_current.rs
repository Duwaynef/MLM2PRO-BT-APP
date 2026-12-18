//! The computer's own Wi-Fi name, best effort and read-only: the MLM2PRO's
//! Wi-Fi setup preselects it, because Home Wi-Fi has to be the same network
//! the unit joins. Every spawn goes through [`spawn`], which tests replace
//! with a fake and test builds never call at all, so no test or GUI run
//! shells out to the real tool.
//!
//! Best effort by design: no tool, no answer or a failing answer simply
//! means "unknown", and nothing is preselected.

use std::io;
use std::process::Command;

type Runner = fn(&[String]) -> io::Result<std::process::Output>;

static RUNNER: std::sync::Mutex<Option<Runner>> = std::sync::Mutex::new(None);
static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<String>)>> =
    std::sync::Mutex::new(None);

/// Tests install a fake runner; test builds without one never spawn.
#[cfg(test)]
pub fn set_runner(f: Option<Runner>) {
    if let Ok(mut guard) = RUNNER.lock() {
        *guard = f;
    }
    if let Ok(mut guard) = CACHE.lock() {
        *guard = None;
    }
}

fn spawn(args: &[String]) -> Option<String> {
    let runner = RUNNER.lock().ok().and_then(|guard| guard.as_ref().copied());
    let out = match runner {
        Some(f) => f(args),
        None => {
            // Test builds never reach the real tool; the fake runner above
            // is the only way a test sees an answer.
            if cfg!(test) {
                return None;
            }
            Command::new(&args[0]).args(&args[1..]).output()
        }
    };
    match out {
        Ok(out) if out.status.success() => Some(String::from_utf8_lossy(&out.stdout).to_string()),
        _ => None,
    }
}

/// The computer's Wi-Fi name, cached for a minute: the setup pages ask every
/// frame and must not shell out every frame.
pub fn cached() -> Option<String> {
    if let Ok(guard) = CACHE.lock() {
        if let Some((when, cached)) = &*guard {
            if when.elapsed() < std::time::Duration::from_secs(60) {
                return cached.clone();
            }
        }
    }
    let found = detect();
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((std::time::Instant::now(), found.clone()));
    }
    found
}

fn detect() -> Option<String> {
    #[cfg(target_os = "linux")]
    let args: Vec<String> = ["nmcli", "-t", "-f", "TYPE,NAME", "dev"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    #[cfg(target_os = "macos")]
    let args: Vec<String> = ["networksetup", "-getairportnetwork", "en0"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    #[cfg(target_os = "windows")]
    let args: Vec<String> = ["netsh", "wlan", "show", "interfaces"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let args: Vec<String> = Vec::new();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    if args.is_empty() {
        return None;
    }
    let text = spawn(&args)?;
    #[cfg(target_os = "linux")]
    {
        parse_nmcli(&text)
    }
    #[cfg(target_os = "macos")]
    {
        parse_networksetup(&text)
    }
    #[cfg(target_os = "windows")]
    {
        parse_netsh(&text)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// `nmcli -t -f TYPE,NAME dev`: the first connected `wifi:` row.
pub fn parse_nmcli(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (kind, name) = line.split_once(':')?;
        (kind == "wifi" && !name.trim().is_empty())
            .then(|| name.trim().to_string())
    })
}

/// `networksetup -getairportnetwork en0`: "Current Wi-Fi Network: NAME".
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn parse_networksetup(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        line.trim()
            .strip_prefix("Current Wi-Fi Network:")
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    })
}

/// `netsh wlan show interfaces`: the "SSID" row, best effort on any locale
/// that keeps the key in ASCII.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn parse_netsh(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case("ssid")
            .then(|| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parsers_take_only_a_real_name() {
        assert_eq!(
            parse_nmcli("ethernet:Wired\nwifi:HomeNet\n"),
            Some("HomeNet".into())
        );
        assert_eq!(parse_nmcli("wifi:\nethernet:Wired\n"), None);
        assert_eq!(
            parse_networksetup("Current Wi-Fi Network: HomeNet\n"),
            Some("HomeNet".into())
        );
        assert_eq!(
            parse_networksetup("Current Wi-Fi Network: \n"),
            None
        );
        assert_eq!(
            parse_netsh("   SSID : HomeNet\n   State : connected\n"),
            Some("HomeNet".into())
        );
        assert_eq!(parse_netsh("SSID :\nState : connected\n"), None);
    }

    #[test]
    fn a_test_build_never_spawns_the_real_tool() {
        set_runner(None);
        assert_eq!(cached(), None, "no fake runner: nothing is asked of the OS");
    }
}
