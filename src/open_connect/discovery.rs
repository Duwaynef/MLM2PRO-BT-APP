//! Finds which known simulators listen on this computer, without connecting
//! to them: a probe connection would take the single client slot of GSPro.
//!
//! Linux reads `/proc/net/tcp` and `/proc/net/tcp6`, resolves the socket
//! inodes to pids in one pass over `/proc`, and names the program through
//! its `comm`/`cmdline`; Windows reads the TCP listener table with owner
//! pids and maps them to image names; macOS, and any failed table read,
//! falls back to one short loopback connect per known port (refusal is
//! immediate there) and `lsof` for the owner. Parsing is separate from I/O,
//! never allocates per line, and is tested with fixtures; the owner and name
//! lookups are cached, so an unchanged result never repeats one.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::settings::{
    GSPRO_PORT, INFINITE_TEES_PORT, MAXBOGEY_PORT, MUNI_GOLF_PORT, PUREPLAY_CONNECT_PORT,
    SIMULATOR_PORTS,
};

/// What a found listener is, by its owner's name or, when the owner cannot be
/// named, by the port it sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum FoundSimulator {
    GsPro,
    InfiniteTees,
    MuniGolf,
    /// MaxBogey Sim: OpenConnect JSON like GSPro, named by its program.
    MaxBogey,
    PureplayConnect,
    PureplayOpenConnect,
    /// A listener nobody could name: labelled by its port only. The
    /// OpenConnect choices take it on their port; it is never assumed to be
    /// one specific simulator.
    Generic,
    /// The app's own built-in test simulator.
    Tester,
}

/// A listener that may be a simulator, ready to connect to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SimulatorTarget {
    pub simulator: FoundSimulator,
    /// Plain text for the user. Never suggests a partnership, approval,
    /// certification or endorsement.
    pub label: String,
    /// Address to connect to: the listener's own, or loopback for a wildcard.
    pub addr: String,
    pub port: u16,
    /// The owning process when the search could name it (0 when it could
    /// not): the hotkey remote brings this process's window to the front
    /// and checks its elevation before sending keys.
    pub owner_pid: u32,
}

/// The wire protocol a target speaks. All protocol and split-packet decisions
/// come from the connected target, never from the port alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// OpenConnect JSON, as GSPro, Infinite Tees, Muni Golf, Pureplay
    /// OpenConnect and the built-in tester use it.
    OpenConnect,
    /// The Pureplay Connect binary protocol.
    Pureplay,
}

impl SimulatorTarget {
    pub fn wire(&self) -> Wire {
        match self.simulator {
            FoundSimulator::PureplayConnect => Wire::Pureplay,
            _ => Wire::OpenConnect,
        }
    }

    /// The address:port string to connect to.
    pub fn connect_addr(&self) -> String {
        if self.addr.contains(':') {
            format!("[{}]:{}", self.addr, self.port)
        } else {
            format!("{}:{}", self.addr, self.port)
        }
    }

    /// Whether the target sits on this computer.
    #[allow(dead_code)] // The chooser window uses it in the settings UI.
    pub fn is_loopback(&self) -> bool {
        self.addr.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

/// A listening socket as the operating system reports it, before naming it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawListener {
    pub port: u16,
    /// The address it listens on; a wildcard stays one.
    pub address: IpAddr,
    /// Linux socket inode, Windows pid; 0 when unknown.
    pub owner: u64,
}

/// The search's worker: the ports to look at, the simulators found on them.
pub type Scanner = Arc<dyn Fn(&[u16]) -> Vec<SimulatorTarget> + Send + Sync>;

/// The port the built-in test simulator listens on, 0 when it is not.
/// Set by [`crate::open_connect::tester`] so the search can label it.
static TESTER_PORT: AtomicU16 = AtomicU16::new(0);

pub fn tester_port() -> u16 {
    TESTER_PORT.load(Ordering::SeqCst)
}

pub fn note_tester_port(port: u16) {
    TESTER_PORT.store(port, Ordering::SeqCst);
}

/// Cached program file name per `(port, pid)`; `None` is a cached "could not
/// name it", so a failing lookup does not repeat on every scan.
type OwnerCache = HashMap<(u16, u64), Option<String>>;

static OWNER_CACHE: OnceLock<Mutex<OwnerCache>> = OnceLock::new();

fn owner_cache() -> &'static Mutex<OwnerCache> {
    OWNER_CACHE.get_or_init(|| Mutex::new(OwnerCache::new()))
}

fn cache_get(port: u16, owner: u64) -> Option<Option<String>> {
    owner_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(port, owner))
        .cloned()
}

fn cache_put(port: u16, owner: u64, name: Option<String>) {
    if let Ok(mut cache) = owner_cache().lock() {
        cache.insert((port, owner), name);
    }
}

/// Name the program behind a listener, cached. `owner` is a pid; 0 means
/// "cannot name".
fn owner_name(port: u16, owner: u64) -> Option<String> {
    if owner == 0 {
        return None;
    }
    if let Some(cached) = cache_get(port, owner) {
        return cached;
    }
    let name = platform::name_of_owner(owner);
    cache_put(port, owner, name.clone());
    name
}

/// The program's file name: the .exe a Wine command line runs, else the
/// comm name. Arguments never name the program. The command line is the
/// kernel's NUL-separated `/proc/<pid>/cmdline`: one argument per entry, so
/// a name with a space is one argument and keeps its space.
#[cfg(any(target_os = "linux", test))]
fn program_file(comm: &str, cmdline: &str) -> String {
    for arg in cmdline.split('\0') {
        if arg.to_ascii_lowercase().ends_with(".exe") {
            let name = arg.rsplit(['\\', '/']).next().unwrap_or(arg);
            return name.to_string();
        }
    }
    comm.to_string()
}

/// The pid to attribute a socket to when several processes hold it: the
/// first whose name is not a service process. Wine's `wineserver` holds the
/// sockets of every Wine program, and `services.exe`/`explorer.exe` hold
/// what they do not own; attributing the socket to one of them would lump
/// every program into a single anonymous group. An unreadable name is not
/// a service: it may well be the program. Pure — the tests feed it the
/// `(pid, name)` candidates.
#[cfg(any(target_os = "linux", test))]
fn prefer_owner(candidates: &[(u32, Option<String>)]) -> Option<u32> {
    let is_service = |name: &Option<String>| {
        name.as_deref().is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower == "wineserver" || lower == "services.exe" || lower == "explorer.exe"
        })
    };
    candidates
        .iter()
        .find(|(_, name)| !is_service(name))
        .or_else(|| candidates.first())
        .map(|(pid, _)| *pid)
}

/// Classify a program's file name. Plain text only; the labels never suggest
/// an endorsement (see `licenses/THIRD_PARTY_NOTICES.md`). Only the strong names match
/// on the file name; the weak ones (Infinite Tees, Muni Golf) are left to
/// the known port, so a substring of any argument or path cannot name the
/// program.
fn classify(name: &str, ports: &[u16]) -> (FoundSimulator, String) {
    let lower = name.to_ascii_lowercase();
    if lower.contains("pureplay") {
        // The Connect product serves 9760; one without it serves only the
        // OpenConnect-style port 921.
        if ports.contains(&PUREPLAY_CONNECT_PORT) {
            return (FoundSimulator::PureplayConnect, "Pureplay".to_string());
        }
        return (
            FoundSimulator::PureplayOpenConnect,
            "Pureplay (OpenConnect)".to_string(),
        );
    }
    if lower.contains("gspro") {
        return (FoundSimulator::GsPro, "GSPro".to_string());
    }
    // MaxBogey Sim names its own program; on any port.
    if lower.contains("maxbogey") {
        return (FoundSimulator::MaxBogey, "MaxBogey".to_string());
    }
    by_port(ports.first().copied().unwrap_or(GSPRO_PORT))
}

/// A listener we could not name, labelled by its port only: it may be any of
/// the OpenConnect simulators, never one of them by assumption.
pub(crate) fn by_port(port: u16) -> (FoundSimulator, String) {
    match port {
        PUREPLAY_CONNECT_PORT => (
            FoundSimulator::PureplayConnect,
            "Pureplay (port 9760)".into(),
        ),
        INFINITE_TEES_PORT => (
            FoundSimulator::InfiniteTees,
            "Infinite Tees (port 999)".into(),
        ),
        MUNI_GOLF_PORT => (FoundSimulator::MuniGolf, "Muni Golf (port 9210)".into()),
        other => (
            FoundSimulator::Generic,
            format!("Simulator on port {other}"),
        ),
    }
}

/// The named [`Simulator`](crate::settings::Simulator) choice a port belongs
/// to: what a Search Network pick stores beside the address, so the pick is
/// a fixed address like typing it in (the same mapping the version upgrade
/// writes). GSPro names 921 — Pureplay OpenConnect and MaxBogey share that
/// port and speak the same OpenConnect JSON; Pureplay Connect's own
/// protocol is 9760. A port nobody knows is Custom.
pub(crate) fn simulator_choice_for_port(port: u16) -> crate::settings::Simulator {
    match port {
        PUREPLAY_CONNECT_PORT => crate::settings::Simulator::PureplayConnect,
        GSPRO_PORT => crate::settings::Simulator::GsPro,
        INFINITE_TEES_PORT => crate::settings::Simulator::InfiniteTees,
        MUNI_GOLF_PORT => crate::settings::Simulator::MuniGolf,
        _ => crate::settings::Simulator::Custom,
    }
}

/// The port a named simulator is known by: the listener to represent the
/// group with, when the group has one (a Pureplay group with 9760 and 921 is
/// Pureplay Connect on 9760).
fn preferred_port(simulator: FoundSimulator, tester: u16) -> Option<u16> {
    match simulator {
        FoundSimulator::PureplayConnect => Some(PUREPLAY_CONNECT_PORT),
        FoundSimulator::GsPro => Some(GSPRO_PORT),
        FoundSimulator::InfiniteTees => Some(INFINITE_TEES_PORT),
        FoundSimulator::MuniGolf => Some(MUNI_GOLF_PORT),
        FoundSimulator::MaxBogey => Some(MAXBOGEY_PORT),
        FoundSimulator::PureplayOpenConnect => Some(GSPRO_PORT),
        // A generic listener sits on whatever port it was found on.
        FoundSimulator::Generic => None,
        FoundSimulator::Tester => Some(tester),
    }
}

/// All simulators listening on `ports` right now. Blocking I/O: call from a
/// worker thread, never directly on an async worker thread.
///
/// A program on several known ports counts once. Our own process is not
/// skipped: the caller leaves the relay port out, and the built-in tester is
/// found by its port.
pub fn scan(ports: &[u16]) -> Vec<SimulatorTarget> {
    // The table. `None` means it could not be read: probe instead. An empty
    // table is an answer — nothing listens — and must not be probed.
    let raw = match platform::raw_listeners(ports) {
        Some(raw) => raw,
        None => probe(ports),
    };
    // Owners become pids: Linux socket inodes are resolved in one pass over
    // /proc for all of them, Windows already reports pids.
    let resolved = platform::resolve_owners(&raw);
    // macOS has no table to read: `lsof` names the open ports, but only when
    // the set of open ports is new.
    let lsof_names = platform::names_for(&resolved);
    let our_pid = std::process::id() as u64;
    let tester = tester_port();
    targets_from(resolved, &owner_name, &lsof_names, our_pid, tester)
}

/// Group the listeners by their owner pid and name them: pure logic over the
/// raw listeners, so the tests can feed it synthetic ones.
fn targets_from(
    raw: Vec<RawListener>,
    names: &dyn Fn(u16, u64) -> Option<String>,
    lsof_names: &HashMap<u16, String>,
    our_pid: u64,
    tester: u16,
) -> Vec<SimulatorTarget> {
    // Group by owner so one program on several ports counts once. Listeners
    // we cannot attribute to a program (owner 0) stay one group per port.
    #[derive(PartialEq)]
    enum GroupKey {
        Owner(u64),
        Port(u16),
    }
    let mut groups: Vec<(GroupKey, Vec<RawListener>)> = Vec::new();
    for listener in raw {
        let key = if listener.owner == 0 {
            GroupKey::Port(listener.port)
        } else {
            GroupKey::Owner(listener.owner)
        };
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, group)) => group.push(listener),
            None => groups.push((key, vec![listener])),
        }
    }

    let mut targets = Vec::new();
    for (key, group) in groups {
        // Our own listener on the tester's port is the built-in tester.
        if key == GroupKey::Owner(our_pid) && group.iter().any(|l| l.port == tester) {
            let listener = group.iter().find(|l| l.port == tester).expect("tester");
            targets.push(SimulatorTarget {
                simulator: FoundSimulator::Tester,
                label: "Built-in test simulator".to_string(),
                addr: connect_addr(listener),
                port: tester,
                owner_pid: u32::try_from(our_pid).unwrap_or(0),
            });
            continue;
        }
        let representative = best_listener(&group, None);
        let named = match &key {
            GroupKey::Port(port) => lsof_names.get(port).cloned(),
            GroupKey::Owner(owner) => names(representative.port, *owner),
        };
        let ports: Vec<u16> = group.iter().map(|l| l.port).collect();
        let (simulator, label) = match &named {
            Some(name) => classify(name, &ports),
            None => by_port(representative.port),
        };
        // The listener to represent the group: the one on the simulator's
        // known port when the group has one, else the best address.
        let listener = best_listener(&group, preferred_port(simulator, tester));
        let owner_pid = match &key {
            GroupKey::Owner(owner) => u32::try_from(*owner).unwrap_or(0),
            GroupKey::Port(_) => 0,
        };
        targets.push(SimulatorTarget {
            simulator,
            label,
            addr: connect_addr(listener),
            port: listener.port,
            owner_pid,
        });
    }
    targets.sort_by_key(|t| (t.port, t.label.clone()));
    targets
}

/// The listener to represent a group: the one on `preferred` when there is
/// one, else a specific address beats a wildcard and IPv4 beats IPv6.
fn best_listener(group: &[RawListener], preferred: Option<u16>) -> &RawListener {
    let score = |l: &RawListener| {
        let wildcard = u8::from(l.address.is_unspecified());
        let v6 = u8::from(l.address.is_ipv6());
        wildcard * 2 + v6
    };
    if let Some(preferred) = preferred {
        if let Some(listener) = group.iter().find(|l| l.port == preferred) {
            return listener;
        }
    }
    group.iter().min_by_key(|l| score(l)).unwrap_or(&group[0])
}

/// The address to connect a listener to: its own, or loopback when it listens
/// on a wildcard (`::1` for an IPv6-only listener).
fn connect_addr(listener: &RawListener) -> String {
    match listener.address {
        IpAddr::V4(_) if listener.address.is_unspecified() => Ipv4Addr::LOCALHOST.to_string(),
        IpAddr::V6(_) if listener.address.is_unspecified() => Ipv6Addr::LOCALHOST.to_string(),
        other => other.to_string(),
    }
}

/// One short loopback connect per port, dropped again. Used on macOS and when
/// a listener table cannot be read; a refusal is immediate there.
fn probe(ports: &[u16]) -> Vec<RawListener> {
    #[cfg(test)]
    PROBE_COUNT.fetch_add(1, Ordering::SeqCst);
    let mut out = Vec::new();
    for &port in ports {
        for ip in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ] {
            let addr = SocketAddr::new(ip, port);
            let Ok(stream) =
                std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250))
            else {
                continue;
            };
            drop(stream);
            out.push(RawListener {
                port,
                address: ip,
                owner: 0,
            });
            break;
        }
    }
    out
}

/// How many times [`probe`] ran: the idle case must never connect.
#[cfg(test)]
static PROBE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Parse `lsof -nP -sTCP:LISTEN` output into the listeners on `ports`, with
/// their owning pids. Pure: the tests feed it sample output. NAME looks like
/// `127.0.0.1:921 (LISTEN)`, `*:999` or `[::1]:9210`; a wildcard stands for
/// the unspecified address of its family.
#[cfg(any(target_os = "macos", test))]
fn parse_lsof_listeners(text: &str, ports: &[u16]) -> Vec<RawListener> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        // COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 9 {
            continue;
        }
        let Ok(owner) = fields[1].parse::<u64>() else {
            continue;
        };
        // NAME is the ninth column; the `(LISTEN)` tag after it is its own
        // field, so the last field is not the endpoint.
        let endpoint = fields[8].split('(').next().unwrap_or("");
        let Some((address_text, port_text)) = endpoint.rsplit_once(':') else {
            continue;
        };
        let Ok(port) = port_text.parse::<u16>() else {
            continue;
        };
        if !ports.contains(&port) {
            continue;
        }
        let address = {
            let text = address_text
                .trim()
                .trim_start_matches('*')
                .trim_start_matches('[')
                .trim_end_matches(']');
            match text {
                "" => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                other => other
                    .parse::<IpAddr>()
                    .unwrap_or(Ipv4Addr::UNSPECIFIED.into()),
            }
        };
        out.push(RawListener {
            port,
            address,
            owner,
        });
    }
    out
}

/// Parse a `/proc/net/tcp` or `/proc/net/tcp6` listing into `out`. Returns
/// the data rows examined; the header and unusable lines are skipped. Pure
/// parsing: no I/O and no per-line allocation.
#[cfg(any(target_os = "linux", test))]
pub fn parse_listener_table(text: &str, v6: bool, out: &mut Vec<RawListener>) -> usize {
    let mut read = 0;
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        // sl local rem st tx_rx tr retrnsmt uid timeout inode ...
        let Some(sl) = fields.next() else { continue };
        if !sl.ends_with(':') {
            continue; // The header ("sl") and broken lines are not rows.
        }
        read += 1;
        let Some(local) = fields.next() else { continue };
        fields.next(); // rem
        let Some(state) = fields.next().and_then(|s| hex_byte(s.as_bytes())) else {
            continue;
        };
        if state != 0x0A {
            continue; // Not listening: skip before parsing the endpoint.
        }
        for _ in 0..5 {
            // tx_queue rx_queue tr tm->when retrnsmt uid timeout
            fields.next();
        }
        let Some(inode) = fields.next().and_then(|text| text.parse::<u64>().ok()) else {
            continue;
        };
        let Some((address, port)) = split_endpoint(local, v6) else {
            continue;
        };
        out.push(RawListener {
            port,
            address,
            owner: inode,
        });
    }
    read
}

/// `0100007F:0399` (IPv4) or 32 hex digits plus `:port` (IPv6), in the host
/// byte order `/proc` uses. `None` for a malformed endpoint.
#[cfg(any(target_os = "linux", test))]
fn split_endpoint(text: &str, v6: bool) -> Option<(IpAddr, u16)> {
    let (ip_text, port_text) = text.split_once(':')?;
    let want = if v6 { 32 } else { 8 };
    if ip_text.len() != want || !ip_text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let port = hex_u16(port_text.as_bytes())?;
    let mut bytes = [0u8; 16];
    for (i, pair) in ip_text.as_bytes().chunks(2).enumerate() {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        bytes[i] = ((hi << 4) | lo) as u8;
    }
    let address = if v6 {
        // Each 32-bit word is stored in host (little-endian) byte order.
        let mut words = [0u32; 4];
        for (i, word) in words.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                bytes[i * 4],
                bytes[i * 4 + 1],
                bytes[i * 4 + 2],
                bytes[i * 4 + 3],
            ]);
        }
        IpAddr::V6(Ipv6Addr::from(
            u128::from(words[0]) << 96
                | u128::from(words[1]) << 64
                | u128::from(words[2]) << 32
                | u128::from(words[3]),
        ))
    } else {
        IpAddr::V4(Ipv4Addr::from(u32::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ])))
    };
    Some((address, port))
}

#[cfg(any(target_os = "linux", test))]
fn hex_nibble(c: u8) -> Option<u32> {
    match c {
        b'0'..=b'9' => Some((c - b'0') as u32),
        b'a'..=b'f' => Some((c - b'a' + 10) as u32),
        b'A'..=b'F' => Some((c - b'A' + 10) as u32),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn hex_u16(text: &[u8]) -> Option<u16> {
    if text.len() != 4 {
        return None;
    }
    let hi = hex_nibble(text[0])? << 12 | hex_nibble(text[1])? << 8;
    let lo = hex_nibble(text[2])? << 4 | hex_nibble(text[3])?;
    Some((hi | lo) as u16)
}

/// Two hex digits, as the state field of `/proc/net/tcp` uses them.
#[cfg(any(target_os = "linux", test))]
fn hex_byte(text: &[u8]) -> Option<u8> {
    if text.len() != 2 {
        return None;
    }
    let hi = hex_nibble(text[0])?;
    let lo = hex_nibble(text[1])?;
    Some((hi << 4 | lo) as u8)
}

/// Whether the `lsof` lookup must run: only when a port is open and the set
/// of open ports is new. macOS only: the other platforms read the listener
/// table and never need `lsof`.
#[cfg(any(target_os = "macos", test))]
fn set_is_new(open: &HashSet<u16>, last: &Option<HashSet<u16>>) -> bool {
    !open.is_empty() && last.as_ref() != Some(open)
}

/// Everything platform specific lives here.
#[cfg(target_os = "linux")]
mod platform {
    use super::{connect_addr, HashSet, RawListener};
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};

    /// Cached socket inode to pid.
    static INODE_CACHE: OnceLock<Mutex<HashMap<u64, Option<u32>>>> = OnceLock::new();

    fn inode_cache() -> &'static Mutex<HashMap<u64, Option<u32>>> {
        INODE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// The listeners on `ports`, from `/proc/net/tcp{,6}`. `None` when the
    /// files cannot be read at all; an empty vector means nothing listens.
    pub fn raw_listeners(ports: &[u16]) -> Option<Vec<RawListener>> {
        let mut out = Vec::new();
        let mut readable = false;
        for (path, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            readable = true;
            let mut parsed = Vec::new();
            super::parse_listener_table(&text, v6, &mut parsed);
            out.extend(parsed.into_iter().filter(|l| ports.contains(&l.port)));
        }
        readable.then_some(out)
    }

    /// The owners become pids: one pass over `/proc/<pid>/fd` for all socket
    /// inodes at once, cached. Permission errors are ignored.
    pub fn resolve_owners(listeners: &[RawListener]) -> Vec<RawListener> {
        let inodes: Vec<u64> = listeners
            .iter()
            .filter(|l| l.owner != 0)
            .map(|l| l.owner)
            .collect();
        if inodes.is_empty() {
            return listeners.to_vec();
        }
        let map = inode_to_pid(&inodes);
        listeners
            .iter()
            .map(|l| {
                let pid = map.get(&l.owner).copied().unwrap_or(0);
                RawListener {
                    port: l.port,
                    address: l.address,
                    owner: u64::from(pid),
                }
            })
            .collect()
    }

    fn inode_to_pid(inodes: &[u64]) -> HashMap<u64, u32> {
        let mut out = HashMap::new();
        let mut missing = Vec::new();
        for &inode in inodes {
            match inode_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&inode)
                .copied()
            {
                Some(Some(pid)) => {
                    out.insert(inode, pid);
                }
                Some(None) => {} // Known to have no pid.
                None => missing.push(inode),
            }
        }
        if !missing.is_empty() {
            let found = scan_proc_for_inodes(&missing);
            for &inode in &missing {
                let candidates = found.get(&inode).cloned().unwrap_or_default();
                // Several processes can hold one socket: Wine's wineserver
                // holds every Wine program's. Pick the program, not the
                // service that holds it for everyone.
                let pid = if candidates.len() > 1 {
                    let named: Vec<(u32, Option<String>)> = candidates
                        .iter()
                        .map(|pid| (*pid, name_of_owner(u64::from(*pid))))
                        .collect();
                    super::prefer_owner(&named)
                } else {
                    candidates.first().copied()
                };
                if let Ok(mut cache) = inode_cache().lock() {
                    cache.insert(inode, pid);
                }
                if let Some(pid) = pid {
                    out.insert(inode, pid);
                }
            }
        }
        out
    }

    /// One pass over every process's file descriptors for the wanted inodes:
    /// every pid that holds an inode, in scan order.
    fn scan_proc_for_inodes(wanted: &[u64]) -> HashMap<u64, Vec<u32>> {
        let wanted: HashSet<u64> = wanted.iter().copied().collect();
        let mut out: HashMap<u64, Vec<u32>> = HashMap::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return out;
        };
        for entry in entries.flatten() {
            let pid = entry.file_name();
            let Some(pid) = pid.to_str().and_then(|p| p.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                let Ok(target) = std::fs::read_link(fd.path()) else {
                    continue;
                };
                let Some(inode) = inode_of_link(&target) else {
                    continue;
                };
                if wanted.contains(&inode) {
                    out.entry(inode).or_default().push(pid);
                }
            }
            if out.len() == wanted.len() {
                break;
            }
        }
        out
    }

    /// "socket:[12345]" -> 12345.
    fn inode_of_link(target: &Path) -> Option<u64> {
        let text = target.to_str()?;
        let text = text.strip_prefix("socket:[")?.strip_suffix(']')?;
        text.parse().ok()
    }

    /// The program's file name behind a pid: the .exe a Wine command line
    /// runs, else its `comm`. Permission errors are ignored.
    pub fn name_of_owner(owner: u64) -> Option<String> {
        let base = Path::new("/proc").join(owner.to_string());
        let comm = std::fs::read_to_string(base.join("comm")).unwrap_or_default();
        // The command line stays NUL-separated: the arguments are one
        // entry each, and a program name may contain a space.
        let cmdline = std::fs::read(base.join("cmdline"))
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default();
        let name = super::program_file(comm.trim(), &cmdline);
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }

    /// No `lsof` needed: the pid table names everything on Linux.
    pub fn names_for(_resolved: &[RawListener]) -> HashMap<u16, String> {
        HashMap::new()
    }

    // Keep the import used on other platforms quiet.
    const _: fn() = || {
        let _ = connect_addr;
    };
}

#[cfg(windows)]
mod platform {
    use super::{HashSet, RawListener};
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCP_STATE_LISTEN,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    /// The listeners on `ports`, from the TCP listener table with owner pids.
    /// `None` only when BOTH families could not be read; whatever was read
    /// is kept.
    pub fn raw_listeners(ports: &[u16]) -> Option<Vec<RawListener>> {
        let mut out = Vec::new();
        let mut any = false;
        for family in [AF_INET, AF_INET6] {
            if let Some(rows) = listener_table(family) {
                any = true;
                out.extend(rows.into_iter().filter(|l| ports.contains(&l.port)));
            }
        }
        any.then_some(out)
    }

    fn listener_table(family: u32) -> Option<Vec<RawListener>> {
        let mut size: u32 = 0;
        let code = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if code != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        // The table may grow between the two calls: retry once.
        let mut code = unsafe {
            GetExtendedTcpTable(
                buffer.as_mut_ptr() as *mut std::ffi::c_void,
                &mut size,
                0,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if code == ERROR_INSUFFICIENT_BUFFER {
            buffer = vec![0u8; size as usize];
            code = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr() as *mut std::ffi::c_void,
                    &mut size,
                    0,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
        }
        if code != 0 {
            return None;
        }
        let entries = u32::from_ne_bytes(buffer[0..4].try_into().ok()?) as usize;
        let row_size = if family == AF_INET {
            std::mem::size_of::<MIB_TCPROW_OWNER_PID>()
        } else {
            std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>()
        };
        let needed = 4 + entries.saturating_mul(row_size);
        if buffer.len() < needed {
            return None;
        }
        let mut out = Vec::new();
        for i in 0..entries {
            let row = &buffer[4 + i * row_size..4 + (i + 1) * row_size];
            if family == AF_INET {
                let row = unsafe {
                    std::ptr::read_unaligned(row.as_ptr().cast::<MIB_TCPROW_OWNER_PID>())
                };
                if row.dwState != MIB_TCP_STATE_LISTEN as u32 {
                    continue;
                }
                let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
                let address = IpAddr::V4(Ipv4Addr::from(u32::from_be(row.dwLocalAddr)));
                out.push(RawListener {
                    port,
                    address,
                    owner: u64::from(row.dwOwningPid),
                });
            } else {
                let row = unsafe {
                    std::ptr::read_unaligned(row.as_ptr().cast::<MIB_TCP6ROW_OWNER_PID>())
                };
                if row.dwState != MIB_TCP_STATE_LISTEN as u32 {
                    continue;
                }
                let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
                let address = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
                out.push(RawListener {
                    port,
                    address,
                    owner: u64::from(row.dwOwningPid),
                });
            }
        }
        Some(out)
    }

    /// The owners are already pids.
    pub fn resolve_owners(listeners: &[RawListener]) -> Vec<RawListener> {
        listeners.to_vec()
    }

    /// The image name of a pid, with limited rights only.
    pub fn name_of_owner(owner: u64) -> Option<String> {
        let pid = u32::try_from(owner).ok()?;
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            // windows-sys 0.52 has HANDLE = isize: no is_null() on it.
            if handle == 0 {
                return None;
            }
            let mut size = 32_768u32;
            let mut buffer = vec![0u16; size as usize];
            let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok == 0 || size == 0 {
                return None;
            }
            let path = String::from_utf16_lossy(&buffer[..size as usize]);
            Some(
                path.rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(path.as_str())
                    .to_string(),
            )
        }
    }

    /// No `lsof` needed: the pid table names everything on Windows.
    pub fn names_for(_resolved: &[RawListener]) -> HashMap<u16, String> {
        HashMap::new()
    }

    const _: fn() = || {
        let _ = (connect_addr_helper(), HashSet::<u16>::new());
    };

    fn connect_addr_helper() -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{connect_addr, set_is_new, HashSet, RawListener};
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    /// The last open-port set `lsof` ran for, with its names.
    static LAST_NAMES: OnceLock<Mutex<Option<(HashSet<u16>, HashMap<u16, String>)>>> =
        OnceLock::new();

    fn last_names() -> &'static Mutex<Option<(HashSet<u16>, HashMap<u16, String>)>> {
        LAST_NAMES.get_or_init(|| Mutex::new(None))
    }

    /// macOS has no listener table to read: one `lsof` enumerates the
    /// listeners on the ports asked for, without connecting to anything.
    /// Probing is only the fallback when `lsof` cannot answer: a probe
    /// connects to the ports, which a test's own listener would take for the
    /// simulator's connection.
    pub fn raw_listeners(ports: &[u16]) -> Option<Vec<RawListener>> {
        let text = lsof_text()?;
        Some(super::parse_lsof_listeners(&text, ports))
    }

    /// `lsof` over every listening socket, with a time limit: a wedged or
    /// missing `lsof` answers `None` and the caller falls back to probing.
    fn lsof_text() -> Option<String> {
        let mut command = std::process::Command::new("lsof");
        command.args(["-nP", "-sTCP:LISTEN"]);
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return None;
        };
        let stdout = child.stdout.take();
        let reader = std::thread::spawn(move || {
            use std::io::Read;
            let mut buffer = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = stdout.read_to_end(&mut buffer);
            }
            buffer
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut reaped = false;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    reaped = true;
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        if !reaped {
            let _ = child.wait();
        }
        let output = reader.join().unwrap_or_default();
        if output.is_empty() && !reaped {
            return None;
        }
        Some(String::from_utf8_lossy(&output).to_string())
    }

    /// The owners are not available on macOS; the port label stands in.
    pub fn resolve_owners(listeners: &[RawListener]) -> Vec<RawListener> {
        listeners.to_vec()
    }

    pub fn name_of_owner(_owner: u64) -> Option<String> {
        None
    }

    /// `lsof` names the open ports — but only when the set of open ports is
    /// new; an unchanged set reuses the last names.
    pub fn names_for(resolved: &[RawListener]) -> HashMap<u16, String> {
        let open: HashSet<u16> = resolved.iter().map(|l| l.port).collect();
        let cached = last_names()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((last_open, names)) = &cached {
            if !set_is_new(&open, &Some(last_open.clone())) {
                return names.clone();
            }
        }
        if open.is_empty() {
            return HashMap::new();
        }
        let mut ports: Vec<u16> = open.iter().copied().collect();
        ports.sort_unstable();
        let names = lsof_names(&ports);
        if let Ok(mut cache) = last_names().lock() {
            *cache = Some((open, names.clone()));
        }
        names
    }

    /// Port to program name from one `lsof` call with a time limit. Empty
    /// when `lsof` is missing, slow or fails.
    fn lsof_names(ports: &[u16]) -> HashMap<u16, String> {
        let mut command = std::process::Command::new("lsof");
        command.args(["-nP", "-sTCP:LISTEN"]);
        for port in ports {
            command.arg(format!("-iTCP:{port}"));
        }
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return HashMap::new();
        };
        let stdout = child.stdout.take();
        let reader = std::thread::spawn(move || {
            use std::io::Read;
            let mut buffer = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = stdout.read_to_end(&mut buffer);
            }
            buffer
        });
        // A time limit: a wedged `lsof` must not stall the search.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut reaped = false;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    reaped = true;
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        if !reaped {
            let _ = child.wait();
        }
        let output = reader.join().unwrap_or_default();
        let text = String::from_utf8_lossy(&output);
        let mut names = HashMap::new();
        for line in text.lines().skip(1) {
            // COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 9 {
                continue;
            }
            let name = fields[0].to_string();
            // NAME is like `127.0.0.1:921 (LISTEN)`, `*:999` or `[::1]:921`;
            // the `(LISTEN)` tag is a field of its own, so NAME is the ninth.
            let endpoint = fields[8].split('(').next().unwrap_or("");
            let endpoint = endpoint.trim_start_matches('*').trim_start_matches('[');
            let Some((_, port_text)) = endpoint.rsplit_once(':') else {
                continue;
            };
            let Ok(port) = port_text.parse::<u16>() else {
                continue;
            };
            names.entry(port).or_insert(name);
        }
        names
    }

    const _: fn() = || {
        let _ = connect_addr;
    };
}

/// Every other platform: nothing to read, the caller probes.
#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod platform {
    use super::RawListener;
    use std::collections::HashMap;

    pub fn raw_listeners(_ports: &[u16]) -> Option<Vec<RawListener>> {
        None
    }

    pub fn resolve_owners(listeners: &[RawListener]) -> Vec<RawListener> {
        listeners.to_vec()
    }

    pub fn name_of_owner(_owner: u64) -> Option<String> {
        None
    }

    pub fn names_for(_resolved: &[RawListener]) -> HashMap<u16, String> {
        HashMap::new()
    }
}

/// The ports to look at for these settings: every known simulator port for
/// [`Simulator::Auto`], the user's own port for every other choice — the
/// user's port wins. Our own relay is never one of them.
pub fn scan_ports_settings(oc: &crate::settings::OpenConnectSettings) -> Vec<u16> {
    let mut ports = match oc.simulator {
        crate::settings::Simulator::Auto => SIMULATOR_PORTS.to_vec(),
        _ => vec![oc.gs_pro_port],
    };
    if oc.enable_api_relay {
        ports.retain(|port| *port != oc.api_relay_port);
    }
    ports
}

/// Whether a search is possible at all: Auto always is, a specific choice
/// only with a loopback address (another address gets one attempt, no search).
pub fn searchable(oc: &crate::settings::OpenConnectSettings) -> bool {
    use crate::settings::Simulator;
    if oc.simulator == Simulator::Auto {
        return true;
    }
    let address = oc.gs_pro_ip.trim();
    address.eq_ignore_ascii_case("localhost")
        || address.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The target the settings point at, for choices without a search. The wire
/// follows the choice: only Pureplay Connect speaks its own protocol here.
pub fn settings_target(oc: &crate::settings::OpenConnectSettings) -> SimulatorTarget {
    let simulator = match oc.simulator {
        crate::settings::Simulator::GsPro => FoundSimulator::GsPro,
        crate::settings::Simulator::InfiniteTees => FoundSimulator::InfiniteTees,
        crate::settings::Simulator::MuniGolf => FoundSimulator::MuniGolf,
        crate::settings::Simulator::MaxBogey => FoundSimulator::MaxBogey,
        crate::settings::Simulator::PureplayConnect => FoundSimulator::PureplayConnect,
        crate::settings::Simulator::PureplayOpenConnect => FoundSimulator::PureplayOpenConnect,
        // Auto and Custom: whatever answers, speak OpenConnect JSON to it.
        crate::settings::Simulator::Auto | crate::settings::Simulator::Custom => {
            FoundSimulator::GsPro
        }
    };
    SimulatorTarget {
        simulator,
        label: oc.simulator.label().to_string(),
        addr: oc.gs_pro_ip.trim().to_string(),
        // The user's port wins for every choice.
        port: oc.gs_pro_port,
        // A fixed choice names no process; the search's targets do.
        owner_pid: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(port: u16, address: IpAddr, owner: u64) -> RawListener {
        RawListener {
            port,
            address,
            owner,
        }
    }

    // ---- Parsing the listener tables (fixtures, no I/O) ----

    #[test]
    fn parses_a_v4_listener_table() {
        // Four rows examined: two listening (127.0.0.1:921 and 0.0.0.0:9210),
        // one established, one with a broken inode field.
        let text = "sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:0399 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 111 1 100 0 0 10 0\n\
   1: 00000000:23FA 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 222 1 100 0 0 10 0\n\
   2: 0100007F:C0A9 0100007F:0399 01 00000000:00000000 00:00000000 00000000     0        0 333 1 100 0 0 10 0\n\
   3: 0100007F:0399 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 broken 1 100 0 0 10 0\n";
        let mut out = Vec::new();
        let read = parse_listener_table(text, false, &mut out);
        assert_eq!(
            read, 4,
            "the header is not a row; the broken row was examined"
        );
        assert_eq!(out.len(), 2, "only listening rows with a usable inode");
        assert_eq!(out[0], raw(921, IpAddr::V4(Ipv4Addr::LOCALHOST), 111));
        assert_eq!(out[1], raw(9210, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 222));
    }

    #[test]
    fn parses_a_v6_listener_table() {
        // ::1:9776 and the all-ones wildcard :::981, in the host word order
        // /proc/net/tcp6 uses.
        let text = "sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000000000000000000001000000:2630 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 444 1 100 0 0 10 0\n\
   1: 00000000000000000000000000000000:03D5 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 555 1 100 0 0 10 0\n";
        let mut out = Vec::new();
        let read = parse_listener_table(text, true, &mut out);
        assert_eq!(read, 2);
        assert_eq!(out[0], raw(9776, IpAddr::V6(Ipv6Addr::LOCALHOST), 444));
        assert_eq!(out[1], raw(981, IpAddr::V6(Ipv6Addr::UNSPECIFIED), 555));
    }

    #[test]
    fn a_header_only_table_reads_zero_rows() {
        let text = "sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let mut out = Vec::new();
        assert_eq!(parse_listener_table(text, false, &mut out), 0);
        assert!(out.is_empty());
    }

    // ---- Naming: the program file, not the arguments ----

    #[test]
    fn program_file_takes_the_exe_from_a_wine_command_line() {
        // The real command line is NUL-separated: one argument per entry,
        // so a name with a space is one argument and keeps its space.
        assert_eq!(
            program_file(
                "wine",
                "/home/u/.wine/drive_c/GSPro/GSPro.exe\0--port 921\0"
            ),
            "GSPro.exe"
        );
        assert_eq!(
            program_file(
                "wineserver",
                "wine\0/home/u/.wine/drive_c/GSPro/GS Pro.exe\0\0"
            ),
            "GS Pro.exe"
        );
        // No .exe argument: the comm name stands. Arguments never name the
        // program, so "infinite_tees" in an argument does not make it one.
        assert_eq!(
            program_file("python3", "python3 tee_server.py\0--name infinite_tees\0"),
            "python3"
        );
        assert_eq!(program_file("GSPro", ""), "GSPro");
    }

    /// Wine's wineserver holds every Wine program's sockets, so one inode
    /// can have several pids: the choice prefers the program over the
    /// service processes. Pure, so the tests feed it the candidates.
    #[test]
    fn wineserver_does_not_take_the_sockets_of_the_programs() {
        let candidates = vec![
            (7u32, Some("wineserver".to_string())),
            (9u32, Some("GSPro.exe".to_string())),
        ];
        assert_eq!(prefer_owner(&candidates), Some(9));
        // An unreadable name beats wineserver too: it may well be the program.
        let candidates = vec![(1u32, Some("wineserver".to_string())), (2u32, None)];
        assert_eq!(prefer_owner(&candidates), Some(2));
        // Service names match whatever the case: a program still wins.
        let candidates = vec![
            (3u32, Some("WineServer".to_string())),
            (4u32, Some("gspro.exe".to_string())),
        ];
        assert_eq!(prefer_owner(&candidates), Some(4));
        // All of them are services: the first one stays.
        let candidates = vec![
            (5u32, Some("explorer.exe".to_string())),
            (6u32, Some("services.exe".to_string())),
        ];
        assert_eq!(prefer_owner(&candidates), Some(5));
        // No candidates: no pid.
        assert_eq!(prefer_owner(&[]), None);
    }

    /// The macOS enumeration parses `lsof`: endpoints, owners, and only the
    /// ports asked for. Nothing listening answers with an empty list, which
    /// the caller must read as "nothing is there", never as "probe".
    #[test]
    fn parse_lsof_listeners_reads_endpoints_owners_and_ports() {
        let text = "COMMAND   PID   USER   FD   TYPE             DEVICE SIZE/OFF NODE NAME\n\
            GSPro     101    u    20u  IPv4  0xdeadbeef      0t0     TCP 127.0.0.1:921 (LISTEN)\n\
            node      202    u    21u  IPv6 0xdeadbeef      0t0     TCP [::1]:9760 (LISTEN)\n\
            other     303    u    22u  IPv4  0xdeadbeef      0t0     TCP *:999 (LISTEN)\n\
            noise     404    u    23u  IPv4  0xdeadbeef      0t0     TCP 127.0.0.1:5000 (LISTEN)\n";
        let out = parse_lsof_listeners(text, &[921, 9760, 999]);
        assert_eq!(out.len(), 3);
        let v4 = out.iter().find(|l| l.port == 921).unwrap();
        assert_eq!(v4.owner, 101);
        assert_eq!(v4.address, IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
        let v6 = out.iter().find(|l| l.port == 9760).unwrap();
        assert_eq!(v6.owner, 202);
        assert_eq!(v6.address, IpAddr::V6(Ipv6Addr::LOCALHOST));
        let wild = out.iter().find(|l| l.port == 999).unwrap();
        assert_eq!(wild.owner, 303);
        assert!(wild.address.is_unspecified());
        assert!(parse_lsof_listeners(
            "COMMAND   PID   USER   FD   TYPE             DEVICE SIZE/OFF NODE NAME\n",
            &[921]
        )
        .is_empty());
    }

    #[test]
    fn classify_uses_strong_names_and_falls_back_to_the_port() {
        assert_eq!(
            classify("GSPro.exe", &[921]),
            (FoundSimulator::GsPro, "GSPro".to_string())
        );
        assert_eq!(
            classify("Pureplay Connect.exe", &[9760, 921]),
            (FoundSimulator::PureplayConnect, "Pureplay".to_string())
        );
        // A Pureplay program without the 9760 listener serves only the
        // OpenConnect-style port 921.
        assert_eq!(
            classify("pureplay.exe", &[921]),
            (
                FoundSimulator::PureplayOpenConnect,
                "Pureplay (OpenConnect)".to_string()
            )
        );
        // The weak names are left to the known port.
        assert_eq!(
            classify("server.exe", &[999]),
            (
                FoundSimulator::InfiniteTees,
                "Infinite Tees (port 999)".to_string()
            )
        );
        assert_eq!(
            classify("server.exe", &[9210]),
            (
                FoundSimulator::MuniGolf,
                "Muni Golf (port 9210)".to_string()
            )
        );
        assert_eq!(
            classify("server.exe", &[921]),
            (FoundSimulator::Generic, "Simulator on port 921".to_string())
        );
        assert_eq!(
            classify("server.exe", &[4321]),
            (
                FoundSimulator::Generic,
                "Simulator on port 4321".to_string()
            )
        );
        // MaxBogey names its own program, in any case, on any port.
        assert_eq!(
            classify("MaxBogeySim.exe", &[921]),
            (FoundSimulator::MaxBogey, "MaxBogey".to_string())
        );
        assert_eq!(
            classify("maxbogey.exe", &[5000]),
            (FoundSimulator::MaxBogey, "MaxBogey".to_string())
        );
    }

    // ---- Grouping: one program, one target ----

    #[test]
    fn pureplay_group_represents_the_9760_listener() {
        // One program on 921 (specific) and 9760 (wildcard): the target is
        // the 9760 listener, and a wildcard address connects via loopback.
        let listeners = vec![
            raw(921, IpAddr::V4(Ipv4Addr::LOCALHOST), 100),
            raw(9760, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 100),
        ];
        let names = |_port: u16, _owner: u64| Some("Pureplay Connect.exe".to_string());
        let targets = targets_from(listeners, &names, &HashMap::new(), 999_999, 0);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].simulator, FoundSimulator::PureplayConnect);
        assert_eq!(
            targets[0].port, 9760,
            "the 9760 listener represents the group"
        );
        assert_eq!(targets[0].addr, "127.0.0.1");
        assert_eq!(targets[0].label, "Pureplay");
    }

    #[test]
    fn one_program_on_several_ports_counts_once() {
        let listeners = vec![
            raw(921, IpAddr::V4(Ipv4Addr::LOCALHOST), 200),
            raw(999, IpAddr::V4(Ipv4Addr::LOCALHOST), 200),
        ];
        let names = |_port: u16, _owner: u64| Some("GSPro.exe".to_string());
        let targets = targets_from(listeners, &names, &HashMap::new(), 999_999, 0);
        assert_eq!(targets.len(), 1, "one program on two ports is one target");
        assert_eq!(targets[0].simulator, FoundSimulator::GsPro);
        assert_eq!(targets[0].port, 921, "the known port represents it");

        // Two different programs on the same port stay two targets.
        let listeners = vec![
            raw(921, IpAddr::V4(Ipv4Addr::LOCALHOST), 300),
            raw(921, IpAddr::V4(Ipv4Addr::LOCALHOST), 400),
        ];
        let none = |_port: u16, _owner: u64| None;
        let targets = targets_from(listeners, &none, &HashMap::new(), 999_999, 0);
        assert_eq!(targets.len(), 2);
    }

    #[test]
    fn our_listener_on_the_tester_port_is_the_tester() {
        let listeners = vec![raw(7000, IpAddr::V4(Ipv4Addr::LOCALHOST), 42)];
        let none = |_port: u16, _owner: u64| None;
        let targets = targets_from(listeners, &none, &HashMap::new(), 42, 7000);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].simulator, FoundSimulator::Tester);
        assert_eq!(targets[0].label, "Built-in test simulator");
        assert_eq!(targets[0].port, 7000);
    }

    #[test]
    fn unnamed_listeners_fall_back_to_their_port() {
        let listeners = vec![raw(999, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)];
        let none = |_port: u16, _owner: u64| None;
        // The macOS path: `lsof` names the port.
        let mut lsof = HashMap::new();
        lsof.insert(999u16, "InfiniteTees".to_string());
        let targets = targets_from(listeners.clone(), &none, &lsof, 999_999, 0);
        assert_eq!(targets[0].simulator, FoundSimulator::InfiniteTees);
        assert_eq!(
            targets[0].addr, "127.0.0.1",
            "a wildcard connects via loopback"
        );
        // Without the name the port labels it.
        let targets = targets_from(listeners, &none, &HashMap::new(), 999_999, 0);
        assert_eq!(targets[0].simulator, FoundSimulator::InfiniteTees);
        assert_eq!(targets[0].label, "Infinite Tees (port 999)");
    }

    // ---- The lsof cache ----

    #[test]
    fn lsof_runs_only_on_a_new_port_set() {
        let open: HashSet<u16> = [921].into_iter().collect();
        assert!(
            !set_is_new(&HashSet::new(), &None),
            "nothing open: nothing to run for"
        );
        assert!(set_is_new(&open, &None), "the first open set runs it");
        assert!(
            !set_is_new(&open, &Some(open.clone())),
            "an unchanged set reuses the names"
        );
        let other: HashSet<u16> = [921, 999].into_iter().collect();
        assert!(
            set_is_new(&open, &Some(other)),
            "a changed set runs it again"
        );
    }

    // ---- The scan itself ----

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_scan_never_probes() {
        // An empty listener table is an answer, not a failure: the scan must
        // not fall back to probe connections.
        let before = PROBE_COUNT.load(Ordering::SeqCst);
        let targets = scan(&[]);
        assert!(targets.is_empty());
        assert_eq!(
            PROBE_COUNT.load(Ordering::SeqCst),
            before,
            "an idle scan connected to nothing"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_listener_is_found_and_labelled() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let targets = scan(&[port]);
        assert_eq!(
            targets.len(),
            1,
            "our own listener must be found: {targets:?}"
        );
        assert_eq!(targets[0].port, port);
        assert_eq!(targets[0].addr, "127.0.0.1");
        // The test binary is not a known simulator: the port labels it, and
        // it stays generic rather than assumed to be one simulator.
        assert_eq!(
            targets[0].label,
            format!("Simulator on port {port}"),
            "{}",
            targets[0].label
        );
        assert_eq!(targets[0].simulator, FoundSimulator::Generic);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn our_listener_on_the_tester_port_is_found_as_the_tester() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        note_tester_port(port);
        let targets = scan(&[port]);
        note_tester_port(0);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].simulator, FoundSimulator::Tester);
        assert_eq!(targets[0].port, port);
    }

    // ---- The settings side ----

    #[test]
    fn user_port_wins_for_every_choice() {
        use crate::settings::{OpenConnectSettings, Simulator};
        let mut oc = OpenConnectSettings {
            gs_pro_port: 5555,
            gs_pro_ip: "localhost".to_string(),
            ..Default::default()
        };

        oc.simulator = Simulator::Auto;
        assert_eq!(scan_ports_settings(&oc), SIMULATOR_PORTS.to_vec());
        for sim in Simulator::ALL {
            if sim == Simulator::Auto {
                continue;
            }
            oc.simulator = sim;
            assert_eq!(
                scan_ports_settings(&oc),
                vec![5555],
                "{sim:?} scans only the user port"
            );
            assert_eq!(
                settings_target(&oc).port,
                5555,
                "{sim:?} connects to the user port"
            );
        }

        // The relay's own port is never one of them.
        oc.simulator = Simulator::Auto;
        oc.enable_api_relay = true;
        oc.api_relay_port = GSPRO_PORT;
        assert!(!scan_ports_settings(&oc).contains(&GSPRO_PORT));

        // The wire follows the choice.
        oc.enable_api_relay = false;
        oc.simulator = Simulator::PureplayConnect;
        assert_eq!(settings_target(&oc).wire(), Wire::Pureplay);
        oc.simulator = Simulator::PureplayOpenConnect;
        assert_eq!(settings_target(&oc).wire(), Wire::OpenConnect);

        // A specific choice is searchable only on a loopback address.
        oc.simulator = Simulator::Auto;
        assert!(searchable(&oc));
        oc.simulator = Simulator::GsPro;
        oc.gs_pro_ip = "127.0.0.1".to_string();
        assert!(searchable(&oc));
        oc.gs_pro_ip = "192.168.5.9".to_string();
        assert!(!searchable(&oc));
    }

    /// The Search Network pick names the choice a port belongs to — the same
    /// mapping the version upgrade writes — so the pick is a fixed address.
    #[test]
    fn the_port_names_the_search_pick_choice() {
        use crate::settings::Simulator;
        assert_eq!(simulator_choice_for_port(GSPRO_PORT), Simulator::GsPro);
        assert_eq!(
            simulator_choice_for_port(PUREPLAY_CONNECT_PORT),
            Simulator::PureplayConnect
        );
        assert_eq!(
            simulator_choice_for_port(INFINITE_TEES_PORT),
            Simulator::InfiniteTees
        );
        assert_eq!(
            simulator_choice_for_port(MUNI_GOLF_PORT),
            Simulator::MuniGolf
        );
        // A port nobody knows is Custom; GSPro still names 921, which
        // MaxBogey and Pureplay OpenConnect share (same OpenConnect JSON).
        assert_eq!(simulator_choice_for_port(5555), Simulator::Custom);
        assert_eq!(simulator_choice_for_port(0), Simulator::Custom);
    }

    #[test]
    fn table_parse_stays_fast() {
        // A busy machine's table: 20k rows. Parsing must not allocate per
        // line nor grow beyond a constant factor with the row count.
        let mut text = String::from(
            "sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
        );
        for i in 0..20_000u32 {
            text.push_str(&format!(
                "   {i}: 0100007F:0399 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 {} 1 100 0 0 10 0\n",
                1000 + i
            ));
        }
        let mut out = Vec::new();
        let start = std::time::Instant::now();
        let read = parse_listener_table(&text, false, &mut out);
        let elapsed = start.elapsed();
        assert_eq!(read, 20_000);
        assert_eq!(out.len(), 20_000);
        assert_eq!(out[19_999].port, 921);
        // Generous bound: debug builds are slow; the point is catching a
        // per-line allocation blow-up or an accidental quadratic behaviour.
        assert!(
            elapsed < Duration::from_secs(5),
            "20k rows took {elapsed:?}"
        );
    }
}
