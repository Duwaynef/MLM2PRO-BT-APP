//! The BLE bond/trust policy: `NoTrust` by default; the other values are a
//! TEST knob, not a setting.
//!
//! The app trusts a unit in BlueZ on every link open and, on Windows, pairs it
//! on demand. A trusted, bonded unit is auto-reconnected by the system whenever
//! it advertises, which can hide it from the vendor's phone app. This module is
//! the one place that decides what the app may do about trust and bonds; every
//! BLE connect, disconnect and pairing path only asks it. The winning policy of
//! the tests becomes the official behaviour and this knob goes away.
//!
//! The policy is chosen once at startup (`--ble-bond-policy` or
//! `MLM2PRO_BLE_BOND_POLICY`, see [`resolve`]) and never appears in
//! `Settings.json` or the Settings page.

use crate::logger::{redact_value, AppLogger};
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Environment variable with the same values as the CLI flag.
pub const ENV_VAR: &str = "MLM2PRO_BLE_BOND_POLICY";

/// What the app may do about trusting and bonding a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BondPolicy {
    /// The earlier behaviour: trust in BlueZ on every link open, pair on
    /// demand. A trusted, bonded unit is auto-reconnected by BlueZ, which can
    /// hide it from the vendor's phone app.
    Current,
    /// Never trust and never start pairing or bonding.
    NoBond,
    /// Never trust; pairing works as in `Current`. The official behaviour: a
    /// bond without trust is harmless (the unit's own app still connects,
    /// and later connects re-encrypt silently from the bond).
    #[default]
    NoTrust,
    /// As `Current`, but trust and bond are undone on every disconnect and at
    /// app exit.
    UndoAfter,
}

impl BondPolicy {
    /// The values the flag and the variable take.
    pub const VALUES: &'static str = "current|no-bond|no-trust|undo-after";

    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "current" => Ok(Self::Current),
            "no-bond" | "nobond" => Ok(Self::NoBond),
            "no-trust" | "notrust" => Ok(Self::NoTrust),
            "undo-after" | "undoafter" => Ok(Self::UndoAfter),
            other => Err(format!(
                "unknown BLE bond policy '{other}' (expected {})",
                Self::VALUES
            )),
        }
    }

    /// The name as logged.
    pub fn name(self) -> &'static str {
        match self {
            Self::Current => "Current",
            Self::NoBond => "NoBond",
            Self::NoTrust => "NoTrust",
            Self::UndoAfter => "UndoAfter",
        }
    }

    /// Whether `bluetoothctl trust` may run.
    pub fn allows_trust(self) -> bool {
        matches!(self, Self::Current | Self::UndoAfter)
    }

    /// Whether the app may start pairing (Windows WinRT pairing).
    pub fn allows_pairing(self) -> bool {
        !matches!(self, Self::NoBond)
    }

    /// Whether trust and bond are undone on disconnect and at exit.
    pub fn undoes_after(self) -> bool {
        matches!(self, Self::UndoAfter)
    }
}

/// The policy from the CLI flag and the environment; the flag wins. An unset
/// knob gives `Current`; a bad value is an error naming the source.
pub fn resolve(cli: Option<&str>, env: Option<&str>) -> Result<BondPolicy, String> {
    if let Some(value) = cli {
        return BondPolicy::parse(value).map_err(|e| format!("--ble-bond-policy: {e}"));
    }
    match env.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => BondPolicy::parse(value).map_err(|e| format!("{ENV_VAR}: {e}")),
        None => Ok(BondPolicy::default()),
    }
}

static POLICY: OnceLock<BondPolicy> = OnceLock::new();

/// Set the process-wide policy; only the first call counts.
pub fn set_policy(policy: BondPolicy) -> bool {
    POLICY.set(policy).is_ok()
}

/// The active policy (`Current` until set).
pub fn policy() -> BondPolicy {
    POLICY.get().copied().unwrap_or_default()
}

/// Log the active policy once, at startup.
pub fn log_active(logger: &AppLogger) {
    let policy = policy();
    if policy == BondPolicy::default() {
        logger.info(format!("BLE bond policy: {} (default)", policy.name()));
    } else {
        logger.info(format!("BLE bond policy: {} (test option)", policy.name()));
    }
}

/// The one line for an encrypted characteristic that fails because the link
/// is not paired, while the policy forbids pairing.
pub fn no_bond_line(purpose: &str) -> String {
    format!("the unit requires pairing for {purpose}; bond policy NoBond forbids it")
}

/// `Some(line)` when `policy` forbids the pairing the unit needs for `purpose`.
pub fn pairing_refusal(policy: BondPolicy, purpose: &str) -> Option<String> {
    (!policy.allows_pairing()).then(|| no_bond_line(purpose))
}

/// Log [`no_bond_line`] when `error` says the link needs encryption and the
/// active policy forbids pairing. Returns whether it logged.
pub fn note_encryption_refusal(error: &str, purpose: &str, logger: &AppLogger) -> bool {
    if !policy().allows_pairing() && super::requires_encryption(error) {
        logger.warn(no_bond_line(purpose));
        return true;
    }
    false
}

// --- the system's bond tool ------------------------------------------------

/// Runs one `bluetoothctl` command. A small trait so the tests record the
/// calls instead of touching BlueZ.
pub trait Ctl: Send + Sync {
    /// `Ok(true)` when the command ran and succeeded.
    fn run(&self, args: &[&str], limit: Duration) -> Result<bool, String>;
}

/// The real `bluetoothctl`.
pub struct BluetoothCtl;

impl Ctl for BluetoothCtl {
    fn run(&self, args: &[&str], limit: Duration) -> Result<bool, String> {
        let mut child = std::process::Command::new("bluetoothctl")
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("bluetoothctl is not available: {e}"))?;
        let deadline = Instant::now() + limit;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status.success()),
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("bluetoothctl {} timed out", args[0]));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => return Err(format!("bluetoothctl: {e}")),
            }
        }
    }
}

fn log_run(logger: Option<&AppLogger>, what: &str, result: Result<bool, String>) {
    let Some(logger) = logger else { return };
    match result {
        Ok(true) => {}
        Ok(false) => logger.debug(format!("bluetoothctl {what}: failed")),
        Err(e) => logger.debug(e),
    }
}

/// Addresses this process trusted (Linux), for the undo at exit.
fn touched() -> &'static Mutex<BTreeSet<String>> {
    static SET: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

/// Addresses the app itself paired (Windows), so only those are unpaired.
fn paired_by_app() -> &'static Mutex<BTreeSet<[u8; 6]>> {
    static SET: OnceLock<Mutex<BTreeSet<[u8; 6]>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

/// Remember that the app paired `mac` (Windows pairing succeeded).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn record_paired(mac: [u8; 6]) {
    paired_by_app()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(mac);
}

/// `AA:BB:CC:DD:EE:FF` as bytes, most significant first.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = text.trim().split([':', '-']);
    for byte in &mut out {
        *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Before a link opens: trust the device in BlueZ, when `policy` allows it.
pub fn trust_before_connect(policy: BondPolicy, ctl: &dyn Ctl, mac: &str, logger: &AppLogger) {
    if !policy.allows_trust() {
        return;
    }
    touched()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(mac.to_string());
    log_run(
        Some(logger),
        "trust",
        ctl.run(&["trust", mac], Duration::from_secs(3)),
    );
}

/// After a disconnect: undo trust and bond, when `policy` says so.
/// BlueZ only; elsewhere just the tests call it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn undo_after_disconnect(
    policy: BondPolicy,
    ctl: &dyn Ctl,
    mac: &str,
    logger: Option<&AppLogger>,
) {
    if !policy.undoes_after() {
        return;
    }
    log_run(
        logger,
        "untrust",
        ctl.run(&["untrust", mac], Duration::from_secs(3)),
    );
    log_run(
        logger,
        "remove",
        ctl.run(&["remove", mac], Duration::from_secs(5)),
    );
    if let Some(logger) = logger {
        logger.info(format!(
            "BLE bond policy UndoAfter: untrusted and removed {} (BlueZ)",
            redact_value(mac)
        ));
    }
}

/// The stale-bond recovery's removal. Every policy allows it: it removes a
/// bond, it never adds one.
pub fn remove_for_stale_bond(ctl: &dyn Ctl, mac: &str, logger: &AppLogger) {
    log_run(
        Some(logger),
        "remove",
        ctl.run(&["remove", mac], Duration::from_secs(5)),
    );
}

// --- the platform wrappers every connect path calls -----------------------

/// Called by the shared link open before connecting.
pub async fn on_connect(mac: String, logger: &AppLogger) {
    if !cfg!(target_os = "linux") || !policy().allows_trust() {
        return;
    }
    let logger = logger.clone();
    let _ = tokio::task::spawn_blocking(move || {
        trust_before_connect(policy(), &BluetoothCtl, &mac, &logger);
    })
    .await;
}

/// Run a link open with the pairing agent the policy allows: on Linux, for an
/// MLM2 unit, a BlueZ agent answers the unit's pairing request for that one
/// device (never setting trust) and goes away when the open ends.
pub async fn guard_link<T>(
    mac: &str,
    name: Option<&str>,
    logger: &AppLogger,
    work: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    super::pair_agent::guard_link(mac, name, policy(), logger, work).await
}

/// A write with response went through: the link is encrypted, and its
/// pairing agent may go after a margin.
pub fn note_link_encrypted(mac: &str) {
    super::pair_agent::note_encrypted(mac);
}

/// Called by every disconnect/teardown after the link is closed.
pub async fn on_disconnect(mac: String, logger: Option<&AppLogger>) {
    // The link is gone: so is its pairing agent.
    super::pair_agent::end_session(&mac).await;
    if !policy().undoes_after() {
        return;
    }
    let logger = logger.cloned();
    let _ = tokio::task::spawn_blocking(move || undo_platform(&mac, logger.as_ref())).await;
}

/// Called by the stale-bond recovery (Linux only).
pub async fn on_stale_bond(mac: String, logger: &AppLogger) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let logger = logger.clone();
    let _ = tokio::task::spawn_blocking(move || {
        remove_for_stale_bond(&BluetoothCtl, &mac, &logger);
    })
    .await;
}

/// At app exit: undo everything the process trusted or paired.
pub fn undo_all_at_exit(logger: &AppLogger) {
    if !policy().undoes_after() {
        return;
    }
    let linux: Vec<String> =
        std::mem::take(&mut *touched().lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .collect();
    let windows: Vec<String> = paired_by_app()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|m| format_mac(*m))
        .collect();
    for mac in linux.into_iter().chain(windows) {
        undo_platform(&mac, Some(logger));
    }
}

fn format_mac(mac: [u8; 6]) -> String {
    mac.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(target_os = "linux")]
fn undo_platform(mac: &str, logger: Option<&AppLogger>) {
    undo_after_disconnect(policy(), &BluetoothCtl, mac, logger);
    touched()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(mac);
}

#[cfg(target_os = "windows")]
fn undo_platform(mac: &str, logger: Option<&AppLogger>) {
    let Some(bytes) = parse_mac(mac) else { return };
    let owned = paired_by_app()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&bytes);
    if !owned {
        return;
    }
    let result = super::bond::unpair_ble_device_blocking(bytes);
    if let Some(logger) = logger {
        match result {
            Ok(true) => logger.info(format!(
                "BLE bond policy UndoAfter: unpaired {} (Windows)",
                redact_value(mac)
            )),
            Ok(false) => logger.debug("BLE bond policy UndoAfter: nothing to unpair"),
            Err(e) => logger.warn(format!("BLE bond policy UndoAfter: unpairing failed: {e}")),
        }
    }
}

/// macOS keeps no bond the app could undo.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn undo_platform(_mac: &str, _logger: Option<&AppLogger>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdirs::TempDirGuard;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl Ctl for Recorder {
        fn run(&self, args: &[&str], _limit: Duration) -> Result<bool, String> {
            self.0.lock().unwrap().push(args.join(" "));
            Ok(true)
        }
    }

    impl Recorder {
        fn calls(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    fn logger(tag: &str) -> (TempDirGuard, AppLogger) {
        let guard = TempDirGuard::new(tag);
        let logger = AppLogger::new_with_rotation(guard.path().join("appLog.log"), true, false);
        (guard, logger)
    }

    #[test]
    fn values_parse_and_bad_ones_are_refused() {
        assert_eq!(BondPolicy::parse("current"), Ok(BondPolicy::Current));
        assert_eq!(BondPolicy::parse("No-Bond"), Ok(BondPolicy::NoBond));
        assert_eq!(BondPolicy::parse(" no-trust "), Ok(BondPolicy::NoTrust));
        assert_eq!(BondPolicy::parse("undo-after"), Ok(BondPolicy::UndoAfter));
        assert!(BondPolicy::parse("bond").is_err());
        assert!(BondPolicy::parse("").is_err());
    }

    #[test]
    fn the_flag_wins_over_the_environment() {
        assert_eq!(resolve(None, None), Ok(BondPolicy::NoTrust));
        assert_eq!(resolve(None, Some("")), Ok(BondPolicy::NoTrust));
        assert_eq!(resolve(None, Some("no-bond")), Ok(BondPolicy::NoBond));
        assert_eq!(
            resolve(Some("undo-after"), Some("no-bond")),
            Ok(BondPolicy::UndoAfter)
        );
        // A bad environment value is not rescued by nothing; a good flag is
        // not spoiled by a bad environment value.
        assert_eq!(
            resolve(Some("no-trust"), Some("junk")),
            Ok(BondPolicy::NoTrust)
        );
        assert!(resolve(None, Some("junk")).unwrap_err().contains(ENV_VAR));
        assert!(resolve(Some("junk"), None)
            .unwrap_err()
            .contains("--ble-bond-policy"));
    }

    #[test]
    fn the_unset_policy_is_no_trust() {
        // Other tests never call `set_policy`.
        assert_eq!(policy(), BondPolicy::NoTrust);
        assert!(!policy().allows_trust(), "the app never trusts by default");
        assert!(policy().allows_pairing());
    }

    #[test]
    fn current_still_trusts_and_the_other_two_never_do() {
        let (_g, log) = logger("bond-trust");
        for (policy, expected) in [
            (BondPolicy::Current, true),
            (BondPolicy::UndoAfter, true),
            (BondPolicy::NoBond, false),
            (BondPolicy::NoTrust, false),
        ] {
            let ctl = Recorder::default();
            trust_before_connect(policy, &ctl, "AA:BB:CC:DD:EE:01", &log);
            let want: Vec<String> = if expected {
                vec!["trust AA:BB:CC:DD:EE:01".into()]
            } else {
                vec![]
            };
            assert_eq!(ctl.calls(), want, "{policy:?}");
        }
    }

    #[test]
    fn undo_after_untrusts_and_removes_on_disconnect_only_for_undo_after() {
        let (_g, log) = logger("bond-undo");
        let ctl = Recorder::default();
        undo_after_disconnect(BondPolicy::UndoAfter, &ctl, "AA:BB:CC:DD:EE:02", Some(&log));
        assert_eq!(
            ctl.calls(),
            vec!["untrust AA:BB:CC:DD:EE:02", "remove AA:BB:CC:DD:EE:02"]
        );
        for policy in [BondPolicy::Current, BondPolicy::NoBond, BondPolicy::NoTrust] {
            let ctl = Recorder::default();
            undo_after_disconnect(policy, &ctl, "AA:BB:CC:DD:EE:02", Some(&log));
            assert!(ctl.calls().is_empty(), "{policy:?}");
        }
    }

    #[test]
    fn the_stale_bond_removal_is_allowed_by_every_policy() {
        let (_g, log) = logger("bond-stale");
        let ctl = Recorder::default();
        remove_for_stale_bond(&ctl, "AA:BB:CC:DD:EE:03", &log);
        assert_eq!(ctl.calls(), vec!["remove AA:BB:CC:DD:EE:03"]);
    }

    #[test]
    fn only_no_bond_forbids_pairing_and_names_the_purpose() {
        assert!(BondPolicy::Current.allows_pairing());
        assert!(BondPolicy::NoTrust.allows_pairing());
        assert!(BondPolicy::UndoAfter.allows_pairing());
        assert!(!BondPolicy::NoBond.allows_pairing());
        assert_eq!(
            pairing_refusal(BondPolicy::NoBond, "the heartbeat write").as_deref(),
            Some(
                "the unit requires pairing for the heartbeat write; bond policy NoBond forbids it"
            )
        );
        assert_eq!(pairing_refusal(BondPolicy::Current, "x"), None);
    }

    #[test]
    fn mac_addresses_round_trip() {
        let mac = parse_mac("aa:bb:cc:dd:ee:0f").unwrap();
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x0F]);
        assert_eq!(format_mac(mac), "AA:BB:CC:DD:EE:0F");
        assert_eq!(parse_mac("aa:bb"), None);
        assert_eq!(parse_mac("aa:bb:cc:dd:ee:ff:00"), None);
    }
}
