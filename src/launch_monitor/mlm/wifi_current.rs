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
use std::sync::Mutex;

type Runner = fn(&[String]) -> io::Result<std::process::Output>;

struct CacheState {
    /// The last read's answer: `None` means never read, `Some(None)` means
    /// read and the computer is on no Wi-Fi. A read happens when
    /// [`cached`] finds nothing or [`refresh`] is asked for — never on a
    /// timer.
    entry: Option<Option<String>>,
    in_flight: bool,
    generation: u64,
}

static RUNNER: Mutex<Option<Runner>> = Mutex::new(None);
static CACHE: Mutex<CacheState> = Mutex::new(CacheState {
    entry: None,
    in_flight: false,
    generation: 0,
});

/// The one lock every test that installs a fake runner or renders code that
/// reads the cache holds for its whole life, in every module: the runner and
/// the cache are process-wide statics, and a background probe reads the
/// runner when it runs, not when it is spawned — two tests overlapping on
/// them see each other's fakes. (`wifi_prompt`'s test harness takes it too.)
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Tests install a fake runner; test builds without one never spawn.
#[cfg(test)]
pub fn set_runner(f: Option<Runner>) {
    if let Ok(mut guard) = RUNNER.lock() {
        *guard = f;
    }
    let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    state.entry = None;
    state.in_flight = false;
    state.generation = state.generation.wrapping_add(1);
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
            let mut cmd = Command::new(&args[0]);
            crate::process::no_console(&mut cmd);
            cmd.args(&args[1..]).output()
        }
    };
    match out {
        Ok(out) if out.status.success() => Some(String::from_utf8_lossy(&out.stdout).to_string()),
        _ => None,
    }
}

/// The computer's Wi-Fi name, read once and never on a timer: the answer
/// is served immediately (`None` until the first read completes) and one
/// background read starts when nothing was read yet. [`refresh`] reads
/// again. Never blocks the caller.
pub fn cached() -> Option<String> {
    let (value, spawn_gen) = {
        let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let value = state.entry.as_ref().and_then(|v| v.clone());
        let spawn_gen = if state.entry.is_none() && !state.in_flight {
            state.in_flight = true;
            Some(state.generation)
        } else {
            None
        };
        (value, spawn_gen)
    };
    if let Some(gen) = spawn_gen {
        spawn_refresh(gen);
    }
    value
}

/// Read the computer's network again: the answer drops, the read generation
/// bumps — so a read still in flight can neither write the slot nor free it —
/// and one background read starts. The next [`cached`] serves `None` until
/// the new answer lands.
pub fn refresh() {
    let gen = {
        let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.entry = None;
        state.in_flight = true;
        state.generation
    };
    spawn_refresh(gen);
}

fn spawn_refresh(gen: u64) {
    struct ClearInFlight(u64);
    impl Drop for ClearInFlight {
        fn drop(&mut self) {
            let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if state.generation == self.0 {
                state.in_flight = false;
            }
        }
    }

    let spawned = std::thread::Builder::new()
        .name("wifi-current-detect".to_string())
        .spawn(move || {
            let _clear = ClearInFlight(gen);
            let found = detect();
            let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if state.generation == gen {
                state.entry = Some(found);
            }
        });
    if spawned.is_err() {
        let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation == gen {
            state.in_flight = false;
        }
    }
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
#[cfg(any(target_os = "linux", test))]
pub fn parse_nmcli(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (kind, name) = line.split_once(':')?;
        (kind == "wifi" && !name.trim().is_empty()).then(|| name.trim().to_string())
    })
}

/// `networksetup -getairportnetwork en0`: "Current Wi-Fi Network: NAME".
#[cfg(any(target_os = "macos", test))]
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
#[cfg(any(target_os = "windows", test))]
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static SLOW_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SLOW_STARTED: AtomicBool = AtomicBool::new(false);
    static SLOW_RELEASE: AtomicBool = AtomicBool::new(false);

    fn slow_runner(_args: &[String]) -> io::Result<std::process::Output> {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
        SLOW_STARTED.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !SLOW_RELEASE.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        #[cfg(target_os = "linux")]
        let stdout = "wifi:SlowNet\n";
        #[cfg(target_os = "macos")]
        let stdout = "Current Wi-Fi Network: SlowNet\n";
        #[cfg(target_os = "windows")]
        let stdout = "    SSID            : SlowNet\n";
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        let stdout = "";

        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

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
        assert_eq!(parse_networksetup("Current Wi-Fi Network: \n"), None);
        assert_eq!(
            parse_netsh("   SSID : HomeNet\n   State : connected\n"),
            Some("HomeNet".into())
        );
        assert_eq!(parse_netsh("SSID :\nState : connected\n"), None);
    }

    #[test]
    fn a_test_build_never_spawns_the_real_tool() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_runner(None);
        assert_eq!(cached(), None, "no fake runner: nothing is asked of the OS");
    }

    /// Wait until no background detection is in flight any more, so a test
    /// that installs its own fake runner starts from a quiet cache: a probe
    /// reads the runner when it runs, not when it was spawned.
    fn wait_for_quiet_cache() {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            let busy = CACHE.lock().map(|state| state.in_flight).unwrap_or(false);
            if !busy {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The Settings page must never wait on the detection. Two halves:
    ///
    /// * the mechanism, pinned directly: an answer with the in-flight slot
    ///   claimed is served at once, and no call — this test's or another
    ///   test's, running in parallel — spawns a second probe while the slot
    ///   is claimed. Every fake probe answers "SlowNet", so a stray probe
    ///   landing meanwhile cannot change the served value.
    /// * the real path: with nothing cached, the first look returns `None`
    ///   at once and one background probe starts; repeated calls while it
    ///   runs return at once; the answer lands and is served from then on —
    ///   read once, with no re-spawn while the answer stands.
    #[test]
    fn cached_returns_immediately_single_inflight_and_updates_on_completion() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A probe a previous test left running reads this test's fake runner
        // when it runs: start from a quiet cache.
        wait_for_quiet_cache();

        // The mechanism, pinned directly. The claim goes in after the fake
        // (set_runner clears it) and bumps the generation, so a probe any
        // other test had in flight can neither write nor free the slot.
        set_runner(Some(slow_runner));
        {
            let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            state.entry = Some(Some("SlowNet".to_string()));
            state.in_flight = true;
            state.generation = state.generation.wrapping_add(1);
        }
        SLOW_CALLS.store(0, Ordering::SeqCst);
        for _ in 0..5 {
            let t = Instant::now();
            assert_eq!(
                cached(),
                Some("SlowNet".into()),
                "the cached answer is served at once while a refresh is claimed"
            );
            assert!(
                t.elapsed() < Duration::from_millis(100),
                "cached() must not block while the slot is claimed"
            );
        }
        assert_eq!(
            SLOW_CALLS.load(Ordering::SeqCst),
            0,
            "nothing may spawn while the in-flight slot is claimed"
        );

        // The real path, end to end.
        set_runner(None);
        SLOW_CALLS.store(0, Ordering::SeqCst);
        SLOW_STARTED.store(false, Ordering::SeqCst);
        SLOW_RELEASE.store(false, Ordering::SeqCst);
        set_runner(Some(slow_runner));

        // First call returns None right away while the slow detector starts.
        let t0 = Instant::now();
        assert_eq!(cached(), None);
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "cached() must not block on detect()"
        );

        let wait_start = Instant::now() + Duration::from_secs(2);
        while !SLOW_STARTED.load(Ordering::SeqCst) && Instant::now() < wait_start {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            SLOW_STARTED.load(Ordering::SeqCst),
            "background refresh never started"
        );

        // Repeated calls while in flight return immediately and spawn no
        // extra refresh: the claimed slot refuses every one of them.
        for _ in 0..5 {
            let t = Instant::now();
            assert_eq!(cached(), None);
            assert!(t.elapsed() < Duration::from_millis(100));
        }
        assert_eq!(
            SLOW_CALLS.load(Ordering::SeqCst),
            1,
            "only one refresh may be in flight at a time"
        );

        // Release the slow detector and wait for the cache to update.
        SLOW_RELEASE.store(true, Ordering::SeqCst);
        let wait_done = Instant::now() + Duration::from_secs(2);
        let mut got = None;
        while Instant::now() < wait_done {
            got = cached();
            if got.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(got, Some("SlowNet".into()));

        // Read once: the answer stands until a refresh asks for another.
        SLOW_CALLS.store(0, Ordering::SeqCst);
        for _ in 0..3 {
            let t = Instant::now();
            assert_eq!(cached(), Some("SlowNet".into()));
            assert!(t.elapsed() < Duration::from_millis(100));
        }
        assert_eq!(
            SLOW_CALLS.load(Ordering::SeqCst),
            0,
            "the answer is read once: no re-spawn while it stands"
        );
        set_runner(None);
    }

    /// [`refresh`] reads again: it drops the answer, the next [`cached`]
    /// serves `None` until exactly one new background read lands.
    #[test]
    fn refresh_reads_again_and_lands_one_answer() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        wait_for_quiet_cache();
        set_runner(Some(slow_runner));

        // One read lands first.
        SLOW_CALLS.store(0, Ordering::SeqCst);
        SLOW_STARTED.store(false, Ordering::SeqCst);
        SLOW_RELEASE.store(false, Ordering::SeqCst);
        assert_eq!(cached(), None, "the first look returns at once");
        let started = Instant::now() + Duration::from_secs(2);
        while !SLOW_STARTED.load(Ordering::SeqCst) && Instant::now() < started {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(SLOW_STARTED.load(Ordering::SeqCst), "the read started");
        SLOW_RELEASE.store(true, Ordering::SeqCst);
        let done = Instant::now() + Duration::from_secs(2);
        while cached().is_none() && Instant::now() < done {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(cached(), Some("SlowNet".into()));
        assert_eq!(SLOW_CALLS.load(Ordering::SeqCst), 1);

        // refresh(): the answer drops, one new read starts and lands.
        SLOW_CALLS.store(0, Ordering::SeqCst);
        SLOW_STARTED.store(false, Ordering::SeqCst);
        SLOW_RELEASE.store(false, Ordering::SeqCst);
        refresh();
        assert_eq!(cached(), None, "the cleared entry serves nothing yet");
        let started = Instant::now() + Duration::from_secs(2);
        while !SLOW_STARTED.load(Ordering::SeqCst) && Instant::now() < started {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(SLOW_STARTED.load(Ordering::SeqCst), "the new read started");
        SLOW_RELEASE.store(true, Ordering::SeqCst);
        let done = Instant::now() + Duration::from_secs(2);
        while cached().is_none() && Instant::now() < done {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(cached(), Some("SlowNet".into()));
        assert_eq!(
            SLOW_CALLS.load(Ordering::SeqCst),
            1,
            "exactly one background read per refresh"
        );
        set_runner(None);
    }
}
