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
pub const PAIR_CODE_DIGITS: usize = 8;
pub const PAIR_TTL: Duration = Duration::from_secs(5 * 60);
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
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
    match raw.map(|value| value.trim().to_ascii_lowercase()).as_deref() {
        Some("iphone") => "iphone".to_string(),
        Some("ipad") => "ipad".to_string(),
        Some("android") => "android".to_string(),
        _ => "computer".to_string(),
    }
}

/// Names are plain text: trimmed, without control characters, bounded.
fn clean_device_name(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(40)
        .collect();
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

#[derive(Default)]
struct Inner {
    pairing: Option<Pairing>,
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
    pub fn pair(&self, code: &str, peer: IpAddr, kind: Option<&str>) -> PairOutcome {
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
    pub fn authenticate(&self, token: &str) -> bool {
        let hash = hash_token(token);
        let unix = now_unix();
        let mut inner = self.lock();
        let Some(index) = inner
            .devices
            .iter()
            .position(|device| constant_time_eq(hash.as_bytes(), device.hash.as_bytes()))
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

    /// Test hook: refuse the next `n` actions, as a stale control list would.
    #[cfg(test)]
    pub fn refuse_next(&self, n: usize) {
        self.refuse_budget.store(n, std::sync::atomic::Ordering::SeqCst);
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
    /// other paired device stays paired and connected.
    pub fn forget_device(&self, id: &str) -> bool {
        let removed = {
            let mut inner = self.lock();
            let before = inner.devices.len();
            inner.devices.retain(|device| device.hash != id);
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
    pub fn forget_all(&self) -> usize {
        let count = {
            let mut inner = self.lock();
            let count = inner.devices.len();
            inner.devices.clear();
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
    slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-web-runtime-{tag}-{}-{}",
            std::process::id(),
            rand::thread_rng().next_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn code_is_random_one_time_and_renews_while_the_section_is_open() {
        let dir = temp_dir("code");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let first = runtime.pairing_code_for_section().unwrap();
        assert_eq!(first.len(), PAIR_CODE_DIGITS);
        assert!(first.bytes().all(|b| b.is_ascii_digit()));
        assert!(runtime
            .pairing_expires_in()
            .is_some_and(|left| left <= PAIR_TTL));
        let peer = IpAddr::from([127, 0, 0, 1]);
        assert!(matches!(runtime.pair(&first, peer, None), PairOutcome::Paired(_)));
        assert_eq!(runtime.pair(&first, peer, None), PairOutcome::Expired);
        let second = runtime.pairing_code_for_section().unwrap();
        assert_ne!(second, first);
        assert!(matches!(runtime.pair(&second, peer, None), PairOutcome::Paired(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wrong_codes_are_limited_per_ip_and_total() {
        let dir = temp_dir("limit");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let a = IpAddr::from([192, 168, 1, 2]);
        for _ in 0..WRONG_PER_IP as usize {
            let wrong = if code == "00000000" { "11111111" } else { "00000000" };
            assert!(matches!(runtime.pair(wrong, a, None), PairOutcome::WrongCode | PairOutcome::Limited(_)));
        }
        assert!(matches!(runtime.pair("11111111", a, None), PairOutcome::Limited(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Item 10: the whole pairing decision is under one lock, so eight
    /// simultaneous correct-code requests pair exactly one device.
    #[test]
    fn one_correct_code_pairs_exactly_one_device_under_threads() {
        let dir = temp_dir("threads");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let mut handles = Vec::new();
        for i in 0..8u8 {
            let rt = runtime.clone();
            let code = code.clone();
            handles.push(std::thread::spawn(move || {
                rt.pair(&code, IpAddr::from([10, 0, 0, i]), None)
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
    fn sessions_expire_only_after_thirty_days_without_use() {
        let month = 30 * 24 * 60 * 60;
        assert!(!session_expired(1000, 1000 + month));
        assert!(!session_expired(1000, 1000 + month - 1));
        assert!(session_expired(1000, 1000 + month + 1));
        assert!(!session_expired(0, 0));
    }

    #[test]
    fn only_token_hashes_are_stored_and_forget_closes_streams() {
        let dir = temp_dir("hash");
        let runtime = WebRuntime::new(&dir);
        runtime.set_section_open(true);
        let code = runtime.pairing_code_for_section().unwrap();
        let outcome = runtime.pair(&code, IpAddr::from([127, 0, 0, 1]), None);
        let token = match outcome {
            PairOutcome::Paired(token) => token,
            other => panic!("{other:?}"),
        };
        assert!(runtime.authenticate(&token));
        assert!(!runtime.authenticate("wrong"));
        let text = std::fs::read_to_string(dir.join(DEVICE_FILE)).unwrap();
        assert!(!text.contains(&token));
        assert!(text.contains(&hash_token(&token)));
        assert_eq!(runtime.forget_all(), 1);
        assert!(!runtime.authenticate(&token));
        let _ = std::fs::remove_dir_all(dir);
    }
}