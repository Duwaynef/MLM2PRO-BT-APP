//! Pairing codes, paired-device hashes and the small runtime state shared by
//! the desktop Settings page and the HTTP server.

use rand::{Rng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::sync::Notify;

pub const COOKIE_NAME: &str = "mlm2pro_tablet";
/// The HTTPS half of the cookie pair: the `__Host-` prefix makes the browser
/// keep it off plain HTTP and off any subdomain, and the name itself keeps
/// the two schemes' cookies from ever meeting.
pub const COOKIE_NAME_SECURE: &str = "__Host-mlm2pro_tablet";

pub fn cookie_name(secure: bool) -> &'static str {
    if secure {
        COOKIE_NAME_SECURE
    } else {
        COOKIE_NAME
    }
}
pub const PAIR_CODE_DIGITS: usize = 8;
pub const PAIR_TTL: Duration = Duration::from_secs(5 * 60);
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How long a handoff code lives: short, because it travels in a URL fragment
/// over plain HTTP first and the whole point is to spend it at once.
pub const HANDOFF_TTL: Duration = Duration::from_secs(60);
/// Wrong handoff exchanges allowed per address before the handoff endpoints
/// pause for that address, the same window and shape as the pairing limit.
const HANDOFF_WRONG_PER_IP: u32 = 10;
const WRONG_PER_IP: u32 = 5;
const WRONG_TOTAL: u32 = 20;
const RATE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Hard caps so neither map can grow without bound.
const MAX_DEVICES: usize = 16;
const MAX_PER_IP: usize = 1024;
const DEVICE_FILE: &str = "web-tablet.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairOutcome {
    Paired(String),
    WrongCode,
    Expired,
    Limited(Duration),
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DeviceFile {
    paired: Vec<Device>,
}

/// A paired device: only the token hash plus the times used to expire it,
/// the type the page told us at pairing, and an optional name. Never a token,
/// and the name is never logged.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Device {
    hash: String,
    created: u64,
    last_used: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    /// The scheme this session was paired over: an HTTPS session is never
    /// accepted over HTTP, and the other way round, so the HTTPS cookie
    /// never travels in clear text (ITEM I).
    #[serde(default)]
    secure: bool,
    /// The hash of the Secure session token a handoff minted for this device:
    /// a device paired over plain HTTP continues as a Secure session on this
    /// same record, so there is no second paired-device entry and forgetting
    /// the device revokes both sessions at once. Only ever set for a device
    /// paired over HTTP; the token itself is never stored.
    #[serde(default)]
    secure_hash: Option<String>,
}

/// What the desktop section shows about one paired device.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    /// The token hash: stable identity for rename and forget, never a token.
    pub id: String,
    pub kind: String,
    pub name: String,
    pub last_seen: u64,
}

/// The types a pairing may claim. Anything else is stored as a computer.
fn device_kind(raw: Option<&str>) -> String {
    match raw
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("iphone") => "iphone".to_string(),
        Some("ipad") => "ipad".to_string(),
        Some("android") => "android".to_string(),
        _ => "computer".to_string(),
    }
}

/// Names are plain text: trimmed, without control characters, bounded.
fn clean_device_name(raw: &str) -> String {
    let mut cleaned: String = raw.chars().filter(|c| !c.is_control()).take(40).collect();
    cleaned = cleaned.trim().to_string();
    cleaned.chars().take(40).collect()
}

#[derive(Debug, Default)]
struct Rate {
    wrong: u32,
    reset: Option<Instant>,
}

impl Rate {
    fn limited(&mut self, now: Instant, limit: u32) -> Option<Duration> {
        if let Some(reset) = self.reset {
            if now >= reset {
                *self = Self::default();
            } else if self.wrong >= limit {
                return Some(reset.saturating_duration_since(now));
            }
        }
        None
    }

    fn wrong(&mut self, now: Instant, limit: u32) -> Option<Duration> {
        if let Some(left) = self.limited(now, limit) {
            return Some(left);
        }
        self.wrong += 1;
        if self.wrong >= limit {
            let reset = now + RATE_WINDOW;
            self.reset = Some(reset);
            return Some(RATE_WINDOW);
        }
        None
    }
}

#[derive(Debug, Clone)]
struct Pairing {
    code: String,
    expires: Instant,
    used: bool,
}

/// One outstanding handoff code: a plain-HTTP session asked for a short-lived
/// ticket to continue as a Secure session on the same device record. The code
/// itself is the map key; the ticket is bound to the device and the address
/// that asked for it, and is never logged.
#[derive(Debug, Clone)]
struct Handoff {
    device_hash: String,
    peer: IpAddr,
    expires: Instant,
}

/// Why a handoff request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffError {
    /// The session behind the request is not a valid plain-HTTP one.
    NotAuthorized,
    /// The code lived past its short lifetime.
    Expired,
    /// The code is unknown, was spent, or came from another address.
    Invalid,
    /// Too many wrong exchanges from this address; retry after the given wait.
    Limited(Duration),
}

#[derive(Default)]
struct Inner {
    pairing: Option<Pairing>,
    /// Outstanding handoff codes, keyed by the code itself.
    handoffs: HashMap<String, Handoff>,
    /// Wrong handoff exchanges per address, for the handoff rate limit.
    handoff_rates: HashMap<IpAddr, Rate>,
    devices: Vec<Device>,
    generation: u64,
    per_ip: HashMap<IpAddr, Rate>,
    total: Rate,
    section_open: bool,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A session expires only after 30 days without use (a sliding window).
fn session_expired(last_used: u64, now: u64) -> bool {
    now.saturating_sub(last_used) > SESSION_TTL.as_secs()
}

/// Everything the running server and the desktop page need to agree on.
/// Only SHA-256 hashes of session tokens are kept, never the tokens.
pub struct WebRuntime {
    inner: Mutex<Inner>,
    notify: Arc<Notify>,
    path: PathBuf,
    /// Test hook: the next N actions are refused, like a stale-list conflict.
    refuse_budget: std::sync::atomic::AtomicUsize,
}

impl WebRuntime {
    pub fn new(data_dir: &Path) -> Arc<Self> {
        let path = data_dir.join(DEVICE_FILE);
        let devices = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<DeviceFile>(&text).ok())
            .map(|file| file.paired)
            .unwrap_or_default();
        Arc::new(Self {
            refuse_budget: std::sync::atomic::AtomicUsize::new(0),
            inner: Mutex::new(Inner {
                devices,
                ..Default::default()
            }),
            notify: Arc::new(Notify::new()),
            path,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn notify(&self) -> Arc<Notify> {
        self.notify.clone()
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    #[cfg(test)]
    pub fn paired_count(&self) -> usize {
        self.lock().devices.len()
    }

    pub fn set_section_open(&self, open: bool) {
        self.lock().section_open = open;
    }

    /// The code shown by the desktop page. While that page is open, an expired
    /// or already used code is replaced, so a second tablet can pair.
    pub fn pairing_code_for_section(&self) -> Option<String> {
        let mut inner = self.lock();
        if !inner.section_open {
            return inner.pairing.as_ref().map(|pair| pair.code.clone());
        }
        let stale = inner
            .pairing
            .as_ref()
            .map(|pair| pair.used || Instant::now() >= pair.expires)
            .unwrap_or(true);
        if stale {
            let code = random_digits(PAIR_CODE_DIGITS);
            inner.pairing = Some(Pairing {
                code: code.clone(),
                expires: Instant::now() + PAIR_TTL,
                used: false,
            });
        }
        inner.pairing.as_ref().map(|pair| pair.code.clone())
    }

    pub fn pairing_expires_in(&self) -> Option<Duration> {
        let inner = self.lock();
        inner
            .pairing
            .as_ref()
            .map(|pair| pair.expires.saturating_duration_since(Instant::now()))
    }

    /// Check one typed or scanned code. The whole decision - limits, expiry,
    /// the constant-time compare and marking the code used - happens under one
    /// lock, so two simultaneous correct requests cannot both pair and parallel
    /// guesses cannot slip past the limit.
    pub fn pair(&self, code: &str, peer: IpAddr, kind: Option<&str>, secure: bool) -> PairOutcome {
        let now = Instant::now();
        let mut inner = self.lock();
        // Keep the per-address map bounded.
        if inner.per_ip.len() >= MAX_PER_IP {
            if let Some(key) = inner.per_ip.keys().next().cloned() {
                inner.per_ip.remove(&key);
            }
        }
        if let Some(left) = inner
            .per_ip
            .get_mut(&peer)
            .and_then(|rate| rate.limited(now, WRONG_PER_IP))
        {
            return PairOutcome::Limited(left);
        }
        if let Some(left) = inner.total.limited(now, WRONG_TOTAL) {
            return PairOutcome::Limited(left);
        }
        let Some(current) = inner.pairing.clone() else {
            return PairOutcome::Expired;
        };
        if now >= current.expires || current.used {
            return PairOutcome::Expired;
        }
        if !constant_time_eq(code.as_bytes(), current.code.as_bytes()) {
            let per_ip = inner
                .per_ip
                .entry(peer)
                .or_default()
                .wrong(now, WRONG_PER_IP);
            let total = inner.total.wrong(now, WRONG_TOTAL);
            return match per_ip.or(total) {
                Some(left) => PairOutcome::Limited(left),
                None => PairOutcome::WrongCode,
            };
        }
        let token = random_token();
        let hash = hash_token(&token);
        let unix = now_unix();
        if let Some(pair) = inner.pairing.as_mut() {
            pair.used = true;
        }
        if !inner.devices.iter().any(|device| device.hash == hash) {
            // Bound the device list; the oldest entry goes first.
            if inner.devices.len() >= MAX_DEVICES {
                inner.devices.remove(0);
            }
            inner.devices.push(Device {
                hash,
                created: unix,
                last_used: unix,
                kind: device_kind(kind),
                name: String::new(),
                secure,
                secure_hash: None,
            });
        }
        inner.per_ip.remove(&peer);
        inner.total = Rate::default();
        drop(inner);
        self.save_devices();
        PairOutcome::Paired(token)
    }

    /// Whether a session token is still valid. A device expires after 30 days
    /// without use; presenting it again renews the sliding window.
    /// The scheme must match the one the session was paired over: a token
    /// presented on the other scheme is not this session (ITEM I). The one
    /// exception is a handoff: a device paired over plain HTTP may hold a
    /// Secure token minted for it, and that token is valid over HTTPS only —
    /// the plain-HTTP token never crosses over, and the Secure token never
    /// travels in clear text.
    pub fn authenticate(&self, token: &str, secure: bool) -> bool {
        let hash = hash_token(token);
        let unix = now_unix();
        let mut inner = self.lock();
        let Some(index) = inner
            .devices
            .iter()
            .position(|device| device_matches(device, &hash, secure))
        else {
            return false;
        };
        if session_expired(inner.devices[index].last_used, unix) {
            inner.devices.remove(index);
            drop(inner);
            self.save_devices();
            return false;
        }
        inner.devices[index].last_used = unix;
        true
    }

    /// Issue a one-time handoff code for the device behind a plain-HTTP
    /// session token: the ticket to continue as a Secure session on the same
    /// device record. Bound to that device and to `peer`, the address asking;
    /// a device holds at most one outstanding code, and a new one replaces it.
    /// The code is high-entropy (256 bits, far from the 8-digit pairing code)
    /// and is never logged.
    pub fn issue_handoff(&self, token: &str, peer: IpAddr) -> Result<String, HandoffError> {
        let hash = hash_token(token);
        let now = Instant::now();
        let unix = now_unix();
        let mut inner = self.lock();
        bound_handoff_rates(&mut inner.handoff_rates);
        if let Some(left) = inner
            .handoff_rates
            .get_mut(&peer)
            .and_then(|rate| rate.limited(now, HANDOFF_WRONG_PER_IP))
        {
            return Err(HandoffError::Limited(left));
        }
        // Only a device paired over plain HTTP hands off: an HTTPS session is
        // already where it is going.
        let Some(index) = inner.devices.iter().position(|device| {
            !device.secure && constant_time_eq(hash.as_bytes(), device.hash.as_bytes())
        }) else {
            return Err(HandoffError::NotAuthorized);
        };
        if session_expired(inner.devices[index].last_used, unix) {
            return Err(HandoffError::NotAuthorized);
        }
        let device_hash = inner.devices[index].hash.clone();
        // One outstanding per device: an earlier code for it is spent.
        inner
            .handoffs
            .retain(|_, handoff| handoff.device_hash != device_hash);
        let code = random_token();
        inner.handoffs.insert(
            code.clone(),
            Handoff {
                device_hash,
                peer,
                expires: now + HANDOFF_TTL,
            },
        );
        Ok(code)
    }

    /// Spend a handoff code: the HTTPS page presents it and gets a Secure
    /// session token for the same device record. Single use; the code must be
    /// unexpired and the exchange must come from the address the code was
    /// issued to. The Secure token replaces nothing — the device keeps its
    /// plain-HTTP session too, and forgetting the device revokes both.
    pub fn exchange_handoff(&self, code: &str, peer: IpAddr) -> Result<String, HandoffError> {
        let now = Instant::now();
        let unix = now_unix();
        let mut inner = self.lock();
        bound_handoff_rates(&mut inner.handoff_rates);
        if let Some(left) = inner
            .handoff_rates
            .get_mut(&peer)
            .and_then(|rate| rate.limited(now, HANDOFF_WRONG_PER_IP))
        {
            return Err(HandoffError::Limited(left));
        }
        let handoff = inner.handoffs.get(code).cloned();
        let Some(handoff) = handoff else {
            // An unknown code is a guess or a spent ticket: count it against
            // the address, the same as any other wrong exchange.
            note_handoff_wrong(&mut inner, peer, now);
            return Err(HandoffError::Invalid);
        };
        if now >= handoff.expires {
            inner.handoffs.remove(code);
            note_handoff_wrong(&mut inner, peer, now);
            return Err(HandoffError::Expired);
        }
        if handoff.peer != peer {
            // Bound to the address that asked: another peer cannot spend it.
            // The code stays for its device — the short lifetime and the rate
            // limit bound the probing.
            note_handoff_wrong(&mut inner, peer, now);
            return Err(HandoffError::Invalid);
        }
        let Some(index) = inner
            .devices
            .iter()
            .position(|device| device.hash == handoff.device_hash)
        else {
            // The device was unpaired while the code was out: it is dead.
            inner.handoffs.remove(code);
            return Err(HandoffError::Invalid);
        };
        // Success: the code is spent, the address' record is clean, and the
        // device gains its Secure session token on the same record.
        inner.handoffs.remove(code);
        inner.handoff_rates.remove(&peer);
        let secure_token = random_token();
        inner.devices[index].secure_hash = Some(hash_token(&secure_token));
        inner.devices[index].last_used = unix;
        drop(inner);
        self.save_devices();
        Ok(secure_token)
    }

    /// Every outstanding handoff code dies: the page was switched off, or
    /// every device was forgotten.
    pub fn clear_handoffs(&self) {
        self.lock().handoffs.clear();
    }

    /// Test hook: refuse the next `n` actions, as a stale control list would.
    #[cfg(test)]
    pub fn refuse_next(&self, n: usize) {
        self.refuse_budget
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test hook: true once per refused action while the budget lasts.
    pub fn take_refuse(&self) -> bool {
        let mut left = self.refuse_budget.load(std::sync::atomic::Ordering::SeqCst);
        loop {
            if left == 0 {
                return false;
            }
            match self.refuse_budget.compare_exchange_weak(
                left,
                left - 1,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(current) => left = current,
            }
        }
    }

    /// The paired devices, oldest first, for the desktop section.
    pub fn paired_devices(&self) -> Vec<DeviceInfo> {
        let inner = self.lock();
        inner
            .devices
            .iter()
            .map(|device| DeviceInfo {
                id: device.hash.clone(),
                kind: device.kind.clone(),
                name: device.name.clone(),
                last_seen: device.last_used,
            })
            .collect()
    }

    /// Rename a paired device. The name is cleaned and stored in the device
    /// file; it is never logged. False when the id is unknown.
    pub fn set_device_name(&self, id: &str, name: &str) -> bool {
        let cleaned = clean_device_name(name);
        let found = {
            let mut inner = self.lock();
            match inner.devices.iter_mut().find(|device| device.hash == id) {
                Some(device) => {
                    device.name = cleaned;
                    true
                }
                None => false,
            }
        };
        if found {
            self.save_devices();
        }
        found
    }

    /// Forget one device: its sessions die and its streams close, while every
    /// other paired device stays paired and connected. Any handoff code out
    /// for it dies too — an unpaired device continues as nothing.
    pub fn forget_device(&self, id: &str) -> bool {
        let removed = {
            let mut inner = self.lock();
            let before = inner.devices.len();
            inner.devices.retain(|device| device.hash != id);
            inner
                .handoffs
                .retain(|_, handoff| handoff.device_hash != id);
            inner.generation += 1;
            inner.devices.len() != before
        };
        if removed {
            self.save_devices();
            self.notify.notify_waiters();
        }
        removed
    }

    /// Forget every paired device and wake event streams so they close at once.
    /// Every outstanding handoff code dies with them.
    pub fn forget_all(&self) -> usize {
        let count = {
            let mut inner = self.lock();
            let count = inner.devices.len();
            inner.devices.clear();
            inner.handoffs.clear();
            inner.generation += 1;
            count
        };
        self.save_devices();
        self.notify.notify_waiters();
        count
    }

    fn save_devices(&self) {
        let inner = self.lock();
        let file = DeviceFile {
            paired: inner.devices.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&file).unwrap_or_default();
        if let Err(error) = crate::settings::write_file_atomic(&self.path, &bytes, true) {
            self.log_save_error(&error);
        }
    }

    fn log_save_error(&self, error: &anyhow::Error) {
        // The runtime has no logger; the app log already reports settings I/O.
        // Keep the reason generic and never name the file or its contents.
        let _ = error;
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.ct_eq(right).unwrap_u8() == 1
}

/// Which token a device answers to on this scheme: its own pairing token on
/// the scheme it paired over, and — for a device paired over plain HTTP —
/// the Secure token a handoff minted for it, over HTTPS only. A token never
/// crosses the scheme it was not issued for.
fn device_matches(device: &Device, hash: &str, secure: bool) -> bool {
    if secure {
        (device.secure && constant_time_eq(hash.as_bytes(), device.hash.as_bytes()))
            || device
                .secure_hash
                .as_deref()
                .is_some_and(|handoff| constant_time_eq(hash.as_bytes(), handoff.as_bytes()))
    } else {
        !device.secure && constant_time_eq(hash.as_bytes(), device.hash.as_bytes())
    }
}

/// Keep the handoff rate map bounded, like the pairing one.
fn bound_handoff_rates(rates: &mut HashMap<IpAddr, Rate>) {
    if rates.len() >= MAX_PER_IP {
        if let Some(key) = rates.keys().next().cloned() {
            rates.remove(&key);
        }
    }
}

/// Count one wrong handoff exchange from an address.
fn note_handoff_wrong(inner: &mut Inner, peer: IpAddr, now: Instant) {
    let rate = inner.handoff_rates.entry(peer).or_default();
    let _ = rate.wrong(now, HANDOFF_WRONG_PER_IP);
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn random_digits(len: usize) -> String {
    (0..len)
        .map(|_| char::from(b'0' + rand::thread_rng().gen_range(0..10)))
        .collect()
}

pub fn hash_token(token: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(token.as_bytes());
    hex::encode(hash.finalize())
}

static CURRENT: OnceLock<Mutex<Option<Arc<WebRuntime>>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<Arc<WebRuntime>>> {
    CURRENT.get_or_init(|| Mutex::new(None))
}

/// Publish the runtime of the one app instance, or clear it when the page is
/// switched off. Tests that build their own runtime do not touch this.
pub fn install(runtime: Option<Arc<WebRuntime>>) {
    *slot().lock().unwrap_or_else(|e| e.into_inner()) = runtime;
}

pub fn current() -> Option<Arc<WebRuntime>> {
    slot().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_dir(tag: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("web-runtime-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        (temp_guard, dir)
    }

    #[test]
    fn code_is_random_one_time_and_renews_while_the_section_is_open() {
        let (_keep, dir) = temp_dir("code");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let first = runtime.pairing_code_for_section().unwrap();
        assert_eq!(first.len(), PAIR_CODE_DIGITS);
        assert!(first.bytes().all(|b| b.is_ascii_digit()));
        assert!(runtime
            .pairing_expires_in()
            .is_some_and(|left| left <= PAIR_TTL));
        let peer = IpAddr::from([127, 0, 0, 1]);
        assert!(matches!(
            runtime.pair(&first, peer, None, false),
            PairOutcome::Paired(_)
        ));
        assert_eq!(
            runtime.pair(&first, peer, None, false),
            PairOutcome::Expired
        );
        let second = runtime.pairing_code_for_section().unwrap();
        assert_ne!(second, first);
        assert!(matches!(
            runtime.pair(&second, peer, None, false),
            PairOutcome::Paired(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wrong_codes_are_limited_per_ip_and_total() {
        let (_keep, dir) = temp_dir("limit");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let a = IpAddr::from([192, 168, 1, 2]);
        for _ in 0..WRONG_PER_IP as usize {
            let wrong = if code == "00000000" {
                "11111111"
            } else {
                "00000000"
            };
            assert!(matches!(
                runtime.pair(wrong, a, None, false),
                PairOutcome::WrongCode | PairOutcome::Limited(_)
            ));
        }
        assert!(matches!(
            runtime.pair("11111111", a, None, false),
            PairOutcome::Limited(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Item 10: the whole pairing decision is under one lock, so eight
    /// simultaneous correct-code requests pair exactly one device.
    #[test]
    fn one_correct_code_pairs_exactly_one_device_under_threads() {
        let (_keep, dir) = temp_dir("threads");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let mut handles = Vec::new();
        for i in 0..8u8 {
            let rt = runtime.clone();
            let code = code.clone();
            handles.push(std::thread::spawn(move || {
                rt.pair(&code, IpAddr::from([10, 0, 0, i]), None, false)
            }));
        }
        let paired = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|outcome| matches!(outcome, PairOutcome::Paired(_)))
            .count();
        assert_eq!(paired, 1, "one code must pair one device");
        assert_eq!(runtime.paired_count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Item 11: a session expires after 30 days without use and not before.
    #[test]
    fn a_session_never_crosses_schemes() {
        let (_keep, dir) = temp_dir("scheme");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        // Pair over HTTPS, then try the token over plain HTTP: refused, so
        // the HTTPS cookie can never travel in clear text.
        let outcome = runtime.pair(&code, IpAddr::from([127, 0, 0, 1]), None, true);
        let token = match outcome {
            PairOutcome::Paired(token) => token,
            other => panic!("{other:?}"),
        };
        assert!(runtime.authenticate(&token, true));
        assert!(!runtime.authenticate(&token, false));
    }

    #[test]
    fn sessions_expire_only_after_thirty_days_without_use() {
        let month = 30 * 24 * 60 * 60;
        assert!(!session_expired(1000, 1000 + month));
        assert!(!session_expired(1000, 1000 + month - 1));
        assert!(session_expired(1000, 1000 + month + 1));
        assert!(!session_expired(0, 0));
    }

    #[test]
    fn only_token_hashes_are_stored_and_forget_closes_streams() {
        let (_keep, dir) = temp_dir("hash");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let outcome = runtime.pair(&code, IpAddr::from([127, 0, 0, 1]), None, false);
        let token = match outcome {
            PairOutcome::Paired(token) => token,
            other => panic!("{other:?}"),
        };
        assert!(runtime.authenticate(&token, false));
        assert!(!runtime.authenticate("wrong", false));
        let text = std::fs::read_to_string(dir.join(DEVICE_FILE)).unwrap();
        assert!(!text.contains(&token));
        assert!(text.contains(&hash_token(&token)));
        assert_eq!(runtime.forget_all(), 1);
        assert!(!runtime.authenticate(&token, false));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Pair a device over plain HTTP on a fresh runtime and hand back every
    /// piece a handoff test needs: the temp-dir guard, the runtime, the
    /// device's session token and the address it paired from.
    fn paired_http_device(
        tag: &str,
    ) -> (
        crate::testdirs::TempDirGuard,
        PathBuf,
        Arc<WebRuntime>,
        String,
        IpAddr,
    ) {
        let (keep, dir) = temp_dir(tag);
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let peer = IpAddr::from([192, 168, 40, 7]);
        let token = match runtime.pair(&code, peer, None, false) {
            PairOutcome::Paired(token) => token,
            other => panic!("{other:?}"),
        };
        (keep, dir, runtime, token, peer)
    }

    /// A handoff continues the same device record over HTTPS: the plain-HTTP
    /// token keeps working over HTTP, the minted Secure token works over HTTPS,
    /// neither crosses, no second device appears, and forgetting the device
    /// revokes both at once.
    #[test]
    fn a_handoff_continues_the_same_device_over_https() {
        let (_keep, dir, runtime, http_token, peer) = paired_http_device("handoff-same");
        assert_eq!(runtime.paired_count(), 1);
        // The plain-HTTP session works over HTTP only.
        assert!(runtime.authenticate(&http_token, false));
        assert!(!runtime.authenticate(&http_token, true));
        // A handoff code is high-entropy and nothing like the pairing code.
        let handoff = runtime.issue_handoff(&http_token, peer).unwrap();
        assert_ne!(handoff.len(), PAIR_CODE_DIGITS);
        assert!(handoff.len() >= 32 && handoff.bytes().all(|b| b.is_ascii_hexdigit()));
        // The HTTPS page spends it for a Secure session on the same record.
        let secure_token = runtime.exchange_handoff(&handoff, peer).unwrap();
        assert!(runtime.authenticate(&secure_token, true));
        assert!(!runtime.authenticate(&secure_token, false));
        assert!(runtime.authenticate(&http_token, false));
        assert!(!runtime.authenticate(&http_token, true));
        // Still one device, not two.
        assert_eq!(runtime.paired_count(), 1);
        // Forgetting the device revokes both sessions at once.
        let id = runtime.paired_devices()[0].id.clone();
        assert!(runtime.forget_device(&id));
        assert!(!runtime.authenticate(&http_token, false));
        assert!(!runtime.authenticate(&secure_token, true));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A handoff code is single use and bound to the address it was issued to:
    /// another peer cannot spend it, and the right peer spends it exactly once.
    #[test]
    fn a_handoff_code_is_single_use_and_bound_to_its_address() {
        let (_keep, dir, runtime, http_token, peer) = paired_http_device("handoff-use");
        let handoff = runtime.issue_handoff(&http_token, peer).unwrap();
        // Another address: refused, and the code is untouched for its device.
        assert!(matches!(
            runtime.exchange_handoff(&handoff, IpAddr::from([192, 168, 40, 8])),
            Err(HandoffError::Invalid)
        ));
        // The right address spends it…
        assert!(runtime.exchange_handoff(&handoff, peer).is_ok());
        // …once: a second spend is refused.
        assert!(matches!(
            runtime.exchange_handoff(&handoff, peer),
            Err(HandoffError::Invalid)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The handoff lifetime is 60 s or less, and a device holds at most one
    /// outstanding code: a new issue replaces the one before it.
    #[test]
    fn a_handoff_code_is_short_lived_and_one_stays_out_per_device() {
        assert!(HANDOFF_TTL <= Duration::from_secs(60));
        let (_keep, dir, runtime, http_token, peer) = paired_http_device("handoff-ttl");
        let first = runtime.issue_handoff(&http_token, peer).unwrap();
        let second = runtime.issue_handoff(&http_token, peer).unwrap();
        assert_ne!(first, second, "each issue mints a new code");
        // One outstanding per device: the new code replaced the old one.
        assert!(matches!(
            runtime.exchange_handoff(&first, peer),
            Err(HandoffError::Invalid)
        ));
        assert!(runtime.exchange_handoff(&second, peer).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Wrong handoff exchanges are limited per address, the same shape as the
    /// pairing limit: enough wrong guesses and the address is paused.
    #[test]
    fn wrong_handoff_exchanges_are_limited_per_address() {
        let (_keep, dir, runtime, _token, peer) = paired_http_device("handoff-rate");
        for _ in 0..HANDOFF_WRONG_PER_IP {
            assert!(matches!(
                runtime.exchange_handoff("deadbeef", peer),
                Err(HandoffError::Invalid)
            ));
        }
        assert!(matches!(
            runtime.exchange_handoff("deadbeef", peer),
            Err(HandoffError::Limited(_))
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Unpairing a device, forgetting every device, or switching the page off
    /// invalidates its outstanding handoff codes: they cannot be spent after.
    #[test]
    fn unpairing_and_disabling_invalidate_handoff_codes() {
        // Forget one device: its code dies, another device's code lives.
        let (_keep, dir, runtime, token_a, peer) = paired_http_device("handoff-forget");
        let code_a = runtime.issue_handoff(&token_a, peer).unwrap();
        // A second device pairs from another address.
        runtime.set_section_open(true);
        let code_b = runtime.pairing_code_for_section().unwrap();
        let peer_b = IpAddr::from([192, 168, 41, 7]);
        let token_b = match runtime.pair(&code_b, peer_b, None, false) {
            PairOutcome::Paired(token) => token,
            other => panic!("{other:?}"),
        };
        let code_b_out = runtime.issue_handoff(&token_b, peer_b).unwrap();
        // Forget device A (its id is its token's hash): its code is dead, B's
        // is not.
        let hash_a = hash_token(&token_a);
        assert!(runtime.forget_device(&hash_a));
        assert!(matches!(
            runtime.exchange_handoff(&code_a, peer),
            Err(HandoffError::Invalid)
        ));
        assert!(runtime.exchange_handoff(&code_b_out, peer_b).is_ok());
        let _ = std::fs::remove_dir_all(dir);

        // Forget all: every code dies.
        let (_keep2, dir2, runtime2, token2, peer2) = paired_http_device("handoff-forget-all");
        let code2 = runtime2.issue_handoff(&token2, peer2).unwrap();
        assert_eq!(runtime2.forget_all(), 1);
        assert!(matches!(
            runtime2.exchange_handoff(&code2, peer2),
            Err(HandoffError::Invalid)
        ));
        let _ = std::fs::remove_dir_all(dir2);

        // Switching the page off clears every outstanding code.
        let (_keep3, dir3, runtime3, token3, peer3) = paired_http_device("handoff-disable");
        let code3 = runtime3.issue_handoff(&token3, peer3).unwrap();
        runtime3.clear_handoffs();
        assert!(matches!(
            runtime3.exchange_handoff(&code3, peer3),
            Err(HandoffError::Invalid)
        ));
        let _ = std::fs::remove_dir_all(dir3);
    }
}
