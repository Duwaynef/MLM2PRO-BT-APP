//! The phone page behind a firewall: read-only detection of ufw and
//! firewalld, and the one-click "allow" the Settings page offers.
//!
//! Nothing here ever runs without a click, never at startup and never in
//! tests: every spawn — pkexec, ufw, firewall-cmd, systemctl — goes through
//! [`spawn`], which tests replace with a fake runner, and GUI runs put fake
//! scripts first in `PATH` so even an accidental call only logs its
//! arguments. The scan test in this file fails the build if any of those
//! programs is spawned from anywhere else.

use std::io;
use std::process::Command;

/// The comment our ufw rule carries, so the Settings page can offer to
/// remove exactly the rule it added and nobody else's.
pub const RULE_COMMENT: &str = "MLM2PRO-BT-APP phone page";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firewall {
    Ufw,
    Firewalld,
}

impl Firewall {
    pub fn name(self) -> &'static str {
        match self {
            Firewall::Ufw => "ufw",
            Firewall::Firewalld => "firewalld",
        }
    }
}

/// What we know about a rule for the page's port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleState {
    /// Our rule is in place.
    Ours,
    /// Some other rule already allows the port.
    Other,
    /// Nothing allows the port.
    Absent,
    /// The firewall hides its rules from us.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub firewall: Option<Firewall>,
    pub rule: RuleState,
}

type Runner = fn(&str, &[String]) -> io::Result<std::process::Output>;

static RUNNER: std::sync::Mutex<Option<Runner>> = std::sync::Mutex::new(None);

/// The detection cache: the last answer, whether a probe is in flight, and
/// a generation [`invalidate`] bumps so a probe that was already running
/// when the rules changed never lands its now-stale answer.
struct DetectCache {
    entry: Option<(std::time::Instant, u16, Status)>,
    in_flight: bool,
    generation: u64,
}

static CACHE: std::sync::Mutex<DetectCache> = std::sync::Mutex::new(DetectCache {
    entry: None,
    in_flight: false,
    generation: 0,
});
/// The last allow/remove outcome, shown on the row until the next click.
static LAST_ACTION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// Set while a worker thread waits for the password prompt, so the row can
/// say so and keep redrawing until the outcome lands.
static PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True while a pkexec call is in flight.
pub fn pending() -> bool {
    PENDING.load(std::sync::atomic::Ordering::SeqCst)
}

/// Tests install a fake runner so no real firewall command ever runs from a
/// test; `None` restores the real one. Only tests use it, so it exists only
/// in test builds.
#[cfg(test)]
pub fn set_runner(f: Option<Runner>) {
    if let Ok(mut guard) = RUNNER.lock() {
        *guard = f;
    }
}

fn spawn(program: &str, args: &[String]) -> io::Result<std::process::Output> {
    let runner = RUNNER.lock().ok().and_then(|guard| guard.as_ref().copied());
    match runner {
        Some(f) => f(program, args),
        None => Command::new(program).args(args).output(),
    }
}

fn output_ok(text: &str) -> bool {
    text.trim() == "active" || text.trim() == "running"
}

/// Is ufw switched on? Both the config file and the service say so.
fn ufw_active() -> bool {
    let conf = match std::fs::read_to_string("/etc/ufw/ufw.conf") {
        Ok(text) => text,
        Err(_) => return false,
    };
    let enabled = conf.lines().any(|line| {
        line.trim_start()
            .strip_prefix("ENABLED=")
            .map(|value| value.trim() == "yes")
            .unwrap_or(false)
    });
    enabled && output_ok(&read("systemctl", &["is-active", "ufw"]))
}

fn read(program: &str, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    match spawn(program, &owned) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
        _ => String::new(),
    }
}

fn firewalld_active() -> bool {
    let out = spawn("firewall-cmd", &[String::from("--state")]);
    match out {
        // The word, not the exit code: `--state` says "running" when
        // firewalld runs; a stub that merely exits 0 is not firewalld.
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim() == "running",
        _ => false,
    }
}

/// ufw keeps its rules in a file we can read; a missing or unreadable file
/// means "unknown", which the UI words as "may be blocking".
fn ufw_rule_state(port: u16) -> RuleState {
    let Ok(text) = std::fs::read_to_string("/etc/ufw/user.rules") else {
        return RuleState::Unknown;
    };
    let dport = format!("--dport {port}");
    let mut any = false;
    for line in text.lines() {
        if !line.starts_with("-A") || !line.contains(&dport) || !line.contains("-j ACCEPT") {
            continue;
        }
        if line.contains(RULE_COMMENT) {
            return RuleState::Ours;
        }
        any = true;
    }
    if any {
        RuleState::Other
    } else {
        RuleState::Absent
    }
}

fn firewalld_rule_state(port: u16, subnet: Option<&str>) -> RuleState {
    let rich = read("firewall-cmd", &["--list-rich-rules"]);
    let ports = read("firewall-cmd", &["--list-ports"]);
    if rich.is_empty() && ports.is_empty() {
        return RuleState::Unknown;
    }
    let port_token = format!("port=\"{port}\"");
    for line in rich.lines() {
        if !line.contains("tcp") {
            continue;
        }
        let has_port = line.contains(&port_token);
        if !has_port {
            continue;
        }
        if let Some(subnet) = subnet {
            if line.contains(&format!("address=\"{subnet}/")) {
                return RuleState::Ours;
            }
        }
    }
    if rich.lines().any(|line| line.contains(&port_token))
        || ports
            .lines()
            .any(|line| line.trim() == format!("{port}/tcp"))
    {
        return RuleState::Other;
    }
    RuleState::Absent
}

/// The cached detection: read-only, and never more often than every 30
/// seconds, because the Settings page redraws often. It never blocks the
/// caller either — the probes (`systemctl`, `firewall-cmd`) can take a
/// moment and the Settings page runs on the window's thread: the last
/// answer for this port is served at once, and a missing or stale one
/// starts a background re-detection, at most one in flight at a time.
/// `None` means "no answer yet"; [`detecting`] says whether one is running.
pub fn status(port: u16, subnet: Option<&str>) -> Option<Status> {
    let subnet = subnet.map(str::to_string);
    let (value, gen) = {
        let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = match &state.entry {
            Some((when, cached_port, _)) => {
                *cached_port == port && when.elapsed() < std::time::Duration::from_secs(30)
            }
            None => false,
        };
        let value = state
            .entry
            .as_ref()
            .filter(|(_, cached_port, _)| *cached_port == port)
            .map(|(_, _, status)| status.clone());
        // Claim the one in-flight slot only when a re-detection is due.
        let gen = if !fresh && !state.in_flight {
            state.in_flight = true;
            Some(state.generation)
        } else {
            None
        };
        (value, gen)
    };
    if let Some(gen) = gen {
        spawn_detect(port, subnet, gen);
    }
    value
}

fn spawn_detect(port: u16, subnet: Option<String>, gen: u64) {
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
        .name("firewall-detect".to_string())
        .spawn(move || {
            // Drops last on every path, unwind included: the row never
            // stops redrawing for a detection that cannot land.
            let _clear = ClearInFlight(gen);
            let found = detect_now(port, subnet.as_deref());
            let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if state.generation == gen {
                state.entry = Some((std::time::Instant::now(), port, found));
            }
        });
    if spawned.is_err() {
        let mut state = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation == gen {
            state.in_flight = false;
        }
    }
}

/// True while a background detection is in flight, so the Settings row can
/// keep redrawing until the answer lands.
pub fn detecting() -> bool {
    CACHE.lock().map(|state| state.in_flight).unwrap_or(false)
}

fn detect_now(port: u16, subnet: Option<&str>) -> Status {
    if ufw_active() {
        return Status {
            firewall: Some(Firewall::Ufw),
            rule: ufw_rule_state(port),
        };
    }
    if firewalld_active() {
        return Status {
            firewall: Some(Firewall::Firewalld),
            rule: firewalld_rule_state(port, subnet),
        };
    }
    Status {
        firewall: None,
        rule: RuleState::Absent,
    }
}

/// Forget the cache after a change, so the row re-detects: a probe that was
/// already running when this lands never writes its now-stale answer.
pub fn invalidate() {
    if let Ok(mut state) = CACHE.lock() {
        state.entry = None;
        state.in_flight = false;
        state.generation = state.generation.wrapping_add(1);
    }
}

/// The pkexec argument lists for allowing the port from the home network,
/// and the command line shown next to the Copy button. Nothing is built
/// without validation: a private IPv4 subnet, a prefix of 16..=30 and a
/// registered port, or there is no command.
pub fn allow_commands(
    firewall: Firewall,
    subnet: &str,
    prefix: u8,
    port: u16,
) -> Option<Vec<(Vec<String>, String)>> {
    let subnet: std::net::Ipv4Addr = subnet.parse().ok()?;
    if !subnet.is_private() || !(16..=30).contains(&prefix) || port < 1024 {
        return None;
    }
    let scoped = format!("{subnet}/{prefix}");
    match firewall {
        Firewall::Ufw => Some(vec![(
            vec![
                "ufw".into(),
                "allow".into(),
                "from".into(),
                scoped.clone(),
                "to".into(),
                "any".into(),
                "port".into(),
                port.to_string(),
                "proto".into(),
                "tcp".into(),
                "comment".into(),
                RULE_COMMENT.into(),
            ],
            format!("pkexec ufw allow from {scoped} to any port {port} proto tcp comment \"{RULE_COMMENT}\""),
        )]),
        Firewall::Firewalld => Some(vec![
            (
                vec![
                    "firewall-cmd".into(),
                    "--permanent".into(),
                    format!(
                        "--add-rich-rule=rule family=\"ipv4\" source address=\"{scoped}\" port port=\"{port}\" protocol=\"tcp\" accept"
                    ),
                ],
                format!(
                    "pkexec firewall-cmd --permanent --add-rich-rule=rule family=\"ipv4\" source address=\"{scoped}\" port port=\"{port}\" protocol=\"tcp\" accept"
                ),
            ),
            (
                vec!["firewall-cmd".into(), "--reload".into()],
                "pkexec firewall-cmd --reload".into(),
            ),
        ]),
    }
}

/// The pkexec argument lists for removing our rule again.
pub fn remove_commands(
    firewall: Firewall,
    subnet: &str,
    prefix: u8,
    port: u16,
) -> Option<Vec<(Vec<String>, String)>> {
    let subnet: std::net::Ipv4Addr = subnet.parse().ok()?;
    if !subnet.is_private() || !(16..=30).contains(&prefix) || port < 1024 {
        return None;
    }
    let scoped = format!("{subnet}/{prefix}");
    match firewall {
        Firewall::Ufw => Some(vec![(
            vec![
                "ufw".into(),
                "delete".into(),
                "allow".into(),
                "from".into(),
                scoped.clone(),
                "to".into(),
                "any".into(),
                "port".into(),
                port.to_string(),
                "proto".into(),
                "tcp".into(),
            ],
            format!("pkexec ufw delete allow from {scoped} to any port {port} proto tcp"),
        )]),
        Firewall::Firewalld => Some(vec![
            (
                vec![
                    "firewall-cmd".into(),
                    "--permanent".into(),
                    format!(
                        "--remove-rich-rule=rule family=\"ipv4\" source address=\"{scoped}\" port port=\"{port}\" protocol=\"tcp\" accept"
                    ),
                ],
                format!(
                    "pkexec firewall-cmd --permanent --remove-rich-rule=rule family=\"ipv4\" source address=\"{scoped}\" port port=\"{port}\" protocol=\"tcp\" accept"
                ),
            ),
            (
                vec!["firewall-cmd".into(), "--reload".into()],
                "pkexec firewall-cmd --reload".into(),
            ),
        ]),
    }
}

/// Clears [`PENDING`] on every exit path of the worker, panics included: a
/// wedge would leave the Settings row on "Asking for the password…" for the
/// whole run.
struct PendingClear;

impl Drop for PendingClear {
    fn drop(&mut self) {
        PENDING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Run the commands on a worker thread (the Settings row calls this from a
/// click); each pkexec call asks for the password itself. The outcome lands
/// in [`LAST_ACTION`] for the row's weak line.
pub fn run_on_worker(commands: Vec<(Vec<String>, String)>) {
    PENDING.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        // Drops last on every path, unwind included: the row never wedges.
        let _pending = PendingClear;
        let mut outcome = Ok(String::new());
        for (args, _display) in &commands {
            match spawn("pkexec", args) {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let text = String::from_utf8_lossy(&out.stderr).to_string();
                    outcome = Err(
                        if text.contains("ancelled") || out.status.code() == Some(126) {
                            "Cancelled at the password prompt.".to_string()
                        } else {
                            "The firewall refused the change.".to_string()
                        },
                    );
                    break;
                }
                Err(e) => {
                    outcome = Err(format!("Could not run the firewall: {e}"));
                    break;
                }
            }
        }
        let message = match outcome {
            Ok(_) => "Allowed on the firewall.".to_string(),
            Err(e) => e,
        };
        if let Ok(mut guard) = LAST_ACTION.lock() {
            *guard = Some(message);
        }
        invalidate();
    });
}

/// The row's weak line: the last outcome, if any.
pub fn last_action() -> Option<String> {
    LAST_ACTION.lock().ok().and_then(|guard| guard.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn ok(out: &str) -> io::Result<std::process::Output> {
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: out.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    fn fail() -> io::Result<std::process::Output> {
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    // The runner is a fn pointer, so the fake keeps its state in statics the
    // fn reads. Tests that touch the runner hold TEST_LOCK so they cannot
    // race each other inside one test binary, and no test ever lets a real
    // firewall program run.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static FAKE_SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    static FAKE_RULES: std::sync::Mutex<Vec<(String, &'static str, bool)>> =
        std::sync::Mutex::new(Vec::new());

    fn runner(program: &str, args: &[String]) -> io::Result<std::process::Output> {
        FAKE_SEEN
            .lock()
            .unwrap()
            .push(format!("{program} {}", args.join(" ")));
        for (needle, answer, success) in FAKE_RULES.lock().unwrap().iter() {
            if program.contains(needle.as_str()) {
                return if *success { ok(answer) } else { fail() };
            }
        }
        // Nothing registered: the program is not there.
        fail()
    }

    fn reset() {
        FAKE_SEEN.lock().unwrap().clear();
        FAKE_RULES.lock().unwrap().clear();
        set_runner(Some(runner));
        invalidate();
    }

    fn respond(needle: &str, answer: &'static str, success: bool) {
        FAKE_RULES
            .lock()
            .unwrap()
            .push((needle.to_string(), answer, success));
    }

    fn seen() -> Vec<String> {
        FAKE_SEEN.lock().unwrap().clone()
    }

    /// Does this machine really have ufw switched on in its config? The
    /// detection reads the file first, so the tests follow whatever the
    /// machine says instead of assuming.
    fn conf_enables_ufw() -> bool {
        std::fs::read_to_string("/etc/ufw/ufw.conf")
            .map(|text| {
                text.lines().any(|line| {
                    line.trim_start()
                        .strip_prefix("ENABLED=")
                        .map(|v| v.trim() == "yes")
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    }

    #[test]
    fn ufw_detection_reads_the_conf_and_the_service() {
        let _lock = TEST_LOCK.lock().unwrap();
        reset();
        respond("systemctl", "active\n", true);
        let status = detect_now(8090, None);
        // The config file decides first: with the fake service answering
        // "active", a conf that enables ufw means detection says ufw and
        // the service was asked; anything else means no firewall and the
        // service is never even asked.
        if conf_enables_ufw() {
            assert_eq!(status.firewall, Some(Firewall::Ufw));
            assert!(seen().iter().any(|c| c.contains("systemctl is-active ufw")));
        } else {
            assert_eq!(status.firewall, None);
            assert!(!seen().iter().any(|c| c.contains("systemctl")));
        }
        set_runner(None);
        invalidate();
    }

    #[test]
    fn rule_states_come_from_the_files_and_never_from_a_guess() {
        let _lock = TEST_LOCK.lock().unwrap();
        reset();
        // ufw rules file absent -> Unknown, worded as "may be blocking".
        if !std::path::Path::new("/etc/ufw/user.rules").exists() {
            assert_eq!(ufw_rule_state(8090), RuleState::Unknown);
        }
        // firewalld answers nothing -> Unknown.
        assert_eq!(firewalld_rule_state(8090, None), RuleState::Unknown);
        set_runner(None);
        invalidate();
    }

    #[test]
    fn allow_and_remove_commands_validate_before_they_exist() {
        let _lock = TEST_LOCK.lock().unwrap();
        set_runner(None);
        // A public subnet, a short prefix or a system port builds nothing,
        // so no command exists to run by accident.
        assert!(allow_commands(Firewall::Ufw, "8.8.8.8", 24, 8090).is_none());
        assert!(allow_commands(Firewall::Ufw, "192.168.1.0", 12, 8090).is_none());
        assert!(allow_commands(Firewall::Ufw, "192.168.1.0", 24, 80).is_none());
        assert!(allow_commands(Firewall::Firewalld, "8.8.8.8", 24, 8090).is_none());
        assert!(remove_commands(Firewall::Ufw, "192.168.1.0", 24, 80).is_none());
        // Valid inputs build the exact argument lists, and the first entry
        // of each list is the program pkexec runs.
        let ufw = allow_commands(Firewall::Ufw, "192.168.1.0", 24, 8099).unwrap();
        assert_eq!(ufw.len(), 1);
        assert_eq!(ufw[0].0[0], "ufw");
        assert!(ufw[0].0.contains(&"comment".to_string()));
        assert!(ufw[0].1.starts_with("pkexec ufw allow from 192.168.1.0/24"));
        let firewalld = allow_commands(Firewall::Firewalld, "192.168.1.0", 24, 8099).unwrap();
        assert_eq!(firewalld.len(), 2);
        assert_eq!(firewalld[0].0[0], "firewall-cmd");
        assert!(firewalld[0].1.contains("--add-rich-rule"));
        assert_eq!(firewalld[1].1, "pkexec firewall-cmd --reload");
        let removed = remove_commands(Firewall::Ufw, "192.168.1.0", 24, 8099).unwrap();
        assert!(removed[0].0.contains(&"delete".to_string()));
        invalidate();
    }

    #[test]
    fn the_only_spawns_live_here() {
        const NEEDLES: &[&str] = &[
            "Command::new(\"pkexec\"",
            "Command::new(\"ufw\"",
            "Command::new(\"firewall-cmd\"",
            "Command::new(\"systemctl\"",
            "Command::new(\"nmcli\"",
            "Command::new(\"networksetup\"",
            "Command::new(\"netsh\"",
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders: Vec<String> = Vec::new();
        scan(&src, &src, NEEDLES, &mut offenders);
        assert!(
            offenders.is_empty(),
            "firewall or Wi-Fi-name commands outside their one module: {}",
            offenders.join("; ")
        );
    }

    /// A worker that dies by panic still clears the flag: the Settings row
    /// must not wedge on "Asking for the password…" for the whole run.
    #[test]
    fn the_pending_flag_clears_when_the_worker_panics() {
        PENDING.store(true, std::sync::atomic::Ordering::SeqCst);
        let handle = std::thread::spawn(|| {
            let _pending = PendingClear;
            panic!("the worker died mid-prompt");
        });
        // The panic lands here, not in the test thread.
        let _ = handle.join();
        assert!(!pending(), "the drop guard cleared the flag");
    }

    /// Only a `--state` that says "running" is firewalld: a stub that
    /// merely exits 0 — silently, or with any other word — is not. The
    /// assertion holds on any machine: ufw first would also pass it.
    #[test]
    fn only_a_state_that_says_running_is_firewalld() {
        let _lock = TEST_LOCK.lock().unwrap();
        // Exits 0, says nothing.
        reset();
        respond("firewall-cmd", "", true);
        let s = detect_now(8099, None);
        assert_ne!(
            s.firewall,
            Some(Firewall::Firewalld),
            "a silent exit 0 is not firewalld"
        );
        // Exits 0 and says a word --state never prints.
        reset();
        respond("firewall-cmd", "active\n", true);
        let s = detect_now(8099, None);
        assert_ne!(
            s.firewall,
            Some(Firewall::Firewalld),
            "\"active\" is systemctl's word, not --state's"
        );
    }

    /// The Settings page runs on the window's thread and must never wait on
    /// the detection: the first look has no answer yet and starts one
    /// background probe, repeated calls while it runs return at once and
    /// spawn nothing more, and the answer lands in the cache afterwards.
    #[test]
    fn status_never_blocks_and_detects_in_the_background() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        static STARTED: AtomicBool = AtomicBool::new(false);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        // The fake probe holds every call until the test releases it, so
        // "in flight" is deterministic instead of a race with a fast fake.
        fn holding_runner(program: &str, args: &[String]) -> io::Result<std::process::Output> {
            CALLS.fetch_add(1, Ordering::SeqCst);
            STARTED.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !RELEASE.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            runner(program, args)
        }

        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        respond("systemctl", "active\n", true);
        RELEASE.store(false, Ordering::SeqCst);
        STARTED.store(false, Ordering::SeqCst);
        CALLS.store(0, Ordering::SeqCst);
        set_runner(Some(holding_runner));

        let t0 = std::time::Instant::now();
        assert_eq!(
            status(8090, None),
            None,
            "the first look has no answer yet and never blocks"
        );
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(200),
            "the window must not freeze on the detection"
        );
        assert!(detecting(), "a background probe is in flight");

        // Wait for the probe to actually start, then hold: while it runs,
        // repeated calls return at once and spawn nothing more.
        let wait_start = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !STARTED.load(Ordering::SeqCst) && std::time::Instant::now() < wait_start {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(STARTED.load(Ordering::SeqCst), "the probe never started");
        for _ in 0..5 {
            let t = std::time::Instant::now();
            assert_eq!(status(8090, None), None);
            assert!(t.elapsed() < std::time::Duration::from_millis(100));
        }
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "at most one detection in flight at a time"
        );

        // Release: the answer lands and is served at once from then on.
        RELEASE.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut got = None;
        while std::time::Instant::now() < deadline {
            got = status(8090, None);
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(got.is_some(), "the background detection never landed");
        // Still within the 30 s TTL: no second probe.
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        set_runner(None);
        invalidate();
    }

    fn scan(
        dir: &std::path::Path,
        root: &std::path::Path,
        needles: &[&str],
        out: &mut Vec<String>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan(&path, root, needles, out);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            // The two modules allowed to spawn: the firewall and the
            // computer's Wi-Fi name reader.
            let allowed = path == root.join("web").join("firewall.rs")
                || path.ends_with("launch_monitor/mlm/wifi_current.rs");
            if allowed {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for needle in needles {
                if text.contains(needle) {
                    out.push(format!("{}: {needle}", path.display()));
                }
            }
        }
    }
}
