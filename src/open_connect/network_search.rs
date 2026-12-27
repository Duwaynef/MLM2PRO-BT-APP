//! Search Network: a user-started search for simulators on the computer's own
//! private networks.
//!
//! Started only by a click (the button in the Simulator settings section or
//! the chooser window), it walks the
//! private IPv4 networks of the computer's own real adapters — at most each
//! adapter's own /24 — connects plain TCP to the known simulator ports with a
//! short timeout, and keeps every connection that succeeded: GSPro accepts
//! exactly one connection, so the socket the scan made is the socket the user
//! chooses with. Nothing is ever sent to a port. Addresses that answered are
//! named afterwards (system resolver, mDNS reverse PTR, NetBIOS node status)
//! under a one-second budget; the whole scan is a few seconds at most.
//!
//! The ports come from `crate::settings::SIMULATOR_PORTS`, the wording from
//! `open_connect::discovery::by_port`, the adapter list from `if-addrs`,
//! already in the tree for the USB link detection.
//!
//! Nothing but `log::debug!` ever sees an address or a name.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Semaphore};

/// One connect attempt per host:port. Refused or silent hosts cost this much.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
/// At most this many connects in flight for the whole search.
const MAX_IN_FLIGHT: usize = 64;
/// The naming phase in total; the scan itself is a few seconds.
const NAME_BUDGET: Duration = Duration::from_secs(1);
/// The launch monitor's own USB link (RNDIS); never a simulator network.
const USB_NETWORK: Ipv4Addr = Ipv4Addr::new(192, 168, 36, 0);
/// Names that are never a real adapter on the home network.
const VIRTUAL_NAMES: [&str; 18] = [
    "docker",
    "br-",
    "veth",
    "virbr",
    "tun",
    "tap",
    "wg",
    "utun",
    "ppp",
    "vmnet",
    "vboxnet",
    "tailscale",
    "zerotier",
    "awdl",
    "llw",
    "bridge",
    "loopback",
    "zt",
];

/// One adapter's own private slice: a /24 at most, never wider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    pub network: Ipv4Addr,
    pub len: u8,
}

/// What the search answers with, per host that took a connection.
#[derive(Debug)]
pub struct Found {
    pub addr: Ipv4Addr,
    /// The port that answered; the caller's connection runs on it.
    pub port: u16,
    /// The port's wording, exactly as `open_connect::discovery::by_port`
    /// phrases a listener it could not name by program.
    pub label: String,
    /// Cleaned device name, when one of the three lookups answered.
    pub name: Option<String>,
    /// The connection the scan made, kept open for the caller to choose with.
    /// `None` once taken or closed.
    pub stream: Option<TcpStream>,
}

impl Found {
    /// "DeviceName (192.168.1.4)", or the address alone without a name.
    pub fn display(&self) -> String {
        match &self.name {
            Some(name) => format!("{name} ({})", self.addr),
            None => self.addr.to_string(),
        }
    }
}

#[derive(Debug)]
pub enum Event {
    /// One more host of the whole scan done.
    Progress { done: usize, total: usize },
    /// A host answered and its connection is kept open.
    Answered(Found),
    /// The search ended; `cancelled` when the user cancelled or dropped.
    Finished { cancelled: bool },
}

/// The injectable half: a test (or any caller) hands the search the adapters
/// and ports to look at instead of the computer's own.
#[derive(Clone, Debug)]
pub struct Adapter {
    pub name: String,
    pub slices: Vec<Slice>,
}

pub struct Search {
    cancel: Arc<AtomicBool>,
}

impl Search {
    /// Stop now: kept connections close and the search reports itself
    /// cancelled.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        // Dropping the handle is a cancel: no connection may stay open behind
        // the caller's back.
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// The computer's own private networks, one /24 per real adapter.
pub fn real_adapters() -> Vec<Adapter> {
    let mut out = Vec::new();
    let Ok(list) = if_addrs::get_if_addrs() else {
        return out;
    };
    for interface in list {
        let name = interface.name.to_lowercase();
        // Virtual and VPN adapters never sit on the home network; the name
        // list is the portable part of that judgement.
        if VIRTUAL_NAMES.iter().any(|hint| name.contains(hint)) {
            continue;
        }
        if interface.is_loopback() {
            continue;
        }
        let IpAddr::V4(v4) = interface.addr.ip() else {
            continue;
        };
        if !private(v4) || in_usb_network(v4) {
            continue;
        }
        out.push(Adapter {
            name: interface.name.clone(),
            // At most the adapter's own /24, whatever its mask is.
            slices: vec![Slice {
                network: slice_of(v4),
                len: 24,
            }],
        });
    }
    out
}

/// Starts the search on its own task; `on_event` receives progress, answers
/// and the finish, in order. The returned handle cancels on drop.
pub fn start(on_event: impl Fn(Event) + Send + 'static) -> Search {
    start_with(
        real_adapters(),
        crate::settings::SIMULATOR_PORTS.to_vec(),
        on_event,
    )
}

/// The injectable entry point: tests and anything else pass their own
/// adapters and ports.
pub fn start_with(
    adapters: Vec<Adapter>,
    ports: Vec<u16>,
    on_event: impl Fn(Event) + Send + 'static,
) -> Search {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::channel::<Event>(64);
    let worker_cancel = cancel.clone();
    tokio::spawn(async move {
        run(adapters, ports, worker_cancel, tx).await;
    });
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let finished = matches!(event, Event::Finished { .. });
            on_event(event);
            if finished {
                break;
            }
        }
    });
    Search { cancel }
}

async fn run(
    adapters: Vec<Adapter>,
    ports: Vec<u16>,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<Event>,
) {
    let started = Instant::now();
    let mut ports = ports;
    ports.sort_unstable();
    ports.dedup();
    // The adapters' own names go to the debug log only, like every name.
    for adapter in &adapters {
        log::debug!("search network: adapter {}", adapter.name);
    }
    let mut hosts: Vec<(Ipv4Addr, u16)> = adapters
        .iter()
        .flat_map(|adapter| adapter.slices.iter())
        .flat_map(|slice| hosts_of(*slice))
        .flat_map(|host| ports.iter().map(move |port| (host, *port)))
        .collect();
    // Two adapters can see the same host (a shared subnet, overlapping
    // slices): every (addr, port) is scanned and answered once.
    hosts.sort_unstable();
    hosts.dedup();
    let total = hosts.len();
    let queue = Arc::new(Mutex::new(hosts.into_iter().peekable()));
    let permit = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    let answers: Arc<tokio::sync::Mutex<Vec<Found>>> = Default::default();
    let done = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..MAX_IN_FLIGHT {
        let queue = queue.clone();
        let permit = permit.clone();
        let answers = answers.clone();
        let done = done.clone();
        let cancel = cancel.clone();
        let tx = tx.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                let Some((addr, port)) = next else { return };
                let _permit = permit
                    .acquire()
                    .await
                    .expect("the semaphore is never closed");
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(stream) = connect(addr, port).await {
                    let found = Found {
                        addr,
                        port,
                        label: label_for_port(port),
                        name: None,
                        stream: Some(stream),
                    };
                    answers.lock().await.push(found);
                }
                let count = done.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = tx.send(Event::Progress { done: count, total }).await;
            }
        }));
    }
    for task in tasks {
        let _ = task.await;
    }
    let cancelled = cancel.load(Ordering::SeqCst);
    let mut found = answers.lock().await;
    if cancelled {
        // A cancelled search keeps nothing open.
        found.clear();
    } else {
        name_them(&mut found, started).await;
        for answer in found.drain(..) {
            log::debug!("search network answered {:?}", answer.addr);
            let _ = tx.send(Event::Answered(answer)).await;
        }
    }
    let _ = tx.send(Event::Finished { cancelled }).await;
}

/// A plain TCP connect, no byte ever sent; the socket is kept on success.
async fn connect(addr: Ipv4Addr, port: u16) -> Option<TcpStream> {
    let target = SocketAddr::V4(SocketAddrV4::new(addr, port));
    match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target)).await {
        Ok(Ok(stream)) => {
            stream.set_nodelay(true).ok();
            Some(stream)
        }
        _ => None,
    }
}

/// The hosts of one slice: a /32 is the host itself, a /24 loses the network
/// and broadcast addresses, anything else keeps the usable middle. A length
/// outside 24..=32 is clamped to that range: the adapter's own /24 is all a
/// slice can be, and no shape of input may ask for a wider sweep (or a
/// shifting overflow on a length above 32).
fn hosts_of(slice: Slice) -> Vec<Ipv4Addr> {
    let len = slice.len.clamp(24, 32);
    if len == 32 {
        return vec![slice.network];
    }
    let base = u32::from(slice.network);
    let mask = !0u32 << (32 - len);
    let first = (base & mask) + 1;
    let last = ((base & mask) | !mask) - 1;
    (first..=last).map(Ipv4Addr::from).collect()
}

/// Private IPv4 space only: 10/8, 172.16/12, 192.168/16.
pub fn private(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

fn in_usb_network(v4: Ipv4Addr) -> bool {
    (u32::from(v4) & !0xFF) == (u32::from(USB_NETWORK) & !0xFF)
}

/// The adapter's own /24: a wider mask is cut down to it.
fn slice_of(addr: Ipv4Addr) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(addr) & 0xFFFFFF00)
}

/// The port's wording, the same phrases `open_connect::discovery::by_port`
/// uses for a listener it could not name by program.
pub fn label_for_port(port: u16) -> String {
    match port {
        crate::settings::PUREPLAY_CONNECT_PORT => "Pureplay (port 9760)".into(),
        crate::settings::INFINITE_TEES_PORT => "Infinite Tees (port 999)".into(),
        crate::settings::MUNI_GOLF_PORT => "Muni Golf (port 9210)".into(),
        other => format!("Simulator on port {other}"),
    }
}

/// Names the answering hosts within the budget: three lookups per host at
/// once, all best effort — a host that stays nameless keeps its address
/// alone. The mDNS and resolver names come first; NetBIOS names the
/// Windows PCs the other two leave nameless.
async fn name_them(found: &mut [Found], started: Instant) {
    let left = NAME_BUDGET.saturating_sub(started.elapsed());
    if left.is_zero() || found.is_empty() {
        return;
    }
    let deadline = tokio::time::Instant::now() + left;
    let mut tasks = Vec::new();
    for answer in found.iter() {
        let addr = answer.addr;
        tasks.push(tokio::time::timeout_at(deadline, async move {
            let (mdns, resolver, netbios) =
                tokio::join!(mdns_ptr(addr), resolver_name(addr), netbios_name(addr));
            clean_name(mdns.as_deref())
                .or_else(|| clean_name(resolver.as_deref()))
                .or_else(|| clean_name(netbios.as_deref()))
        }));
    }
    for (answer, join) in found.iter_mut().zip(tasks) {
        if let Ok(Some(name)) = join.await {
            answer.name = Some(name);
        }
    }
}

/// Control characters out, padding and overlong input capped: what a device
/// may call itself, nothing more.
pub fn clean_name(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let mut out = String::new();
    for c in raw.chars() {
        if (c as u32) < 0x20 || (c as u32) == 0x7F {
            continue;
        }
        out.push(c);
        if out.len() >= 64 {
            break;
        }
    }
    let out = out
        .trim_matches(|c| c == ' ' || c == '\0')
        .trim()
        .trim_end_matches('.')
        .to_string();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// The system resolver's reverse name where the platform has one
/// (`getnameinfo` on Unix; Windows falls back to the two below).
#[cfg(unix)]
async fn resolver_name(addr: Ipv4Addr) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        sin.sin_family = libc::AF_INET as libc::sa_family_t;
        sin.sin_port = 0u16.to_be();
        sin.sin_addr.s_addr = u32::from(addr).to_be();
        let mut name = [0i8; 256];
        let rc = unsafe {
            libc::getnameinfo(
                &sin as *const libc::sockaddr_in as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                name.as_mut_ptr(),
                name.len() as libc::socklen_t,
                std::ptr::null_mut(),
                0,
                libc::NI_NAMEREQD,
            )
        };
        if rc == 0 {
            Some(
                unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
                    .to_string_lossy()
                    .into_owned(),
            )
        } else {
            None
        }
    })
    .await
    .ok()
    .flatten()
}

#[cfg(not(unix))]
async fn resolver_name(_addr: Ipv4Addr) -> Option<String> {
    None
}

/// mDNS: a reverse PTR for the address, asked of the address itself.
async fn mdns_ptr(addr: Ipv4Addr) -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let target = SocketAddr::V4(SocketAddrV4::new(addr, 5353));
    socket.send_to(&ptr_query(addr), target).await.ok()?;
    let mut buf = [0u8; 1024];
    let len = match tokio::time::timeout(Duration::from_millis(900), socket.recv(&mut buf)).await {
        Ok(Ok(len)) => len,
        _ => return None,
    };
    parse_ptr(&buf[..len])
}

/// The question: "<reversed>.in-addr.arpa PTR".
fn ptr_query(addr: Ipv4Addr) -> Vec<u8> {
    let [a, b, c, d] = addr.octets();
    let mut out = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for part in [d, c, b, a] {
        out.push(part);
    }
    for label in ["in-addr", "arpa"] {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&[0x00, 0x0C, 0x00, 0x01]);
    out
}

/// The first PTR answer's name, or None.
fn parse_ptr(packet: &[u8]) -> Option<String> {
    if packet.len() < 12 {
        return None;
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let answers = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let mut i = 12;
    for _ in 0..questions {
        // The question's type and class follow the name.
        i = skip_name(packet, i)? + 4;
    }
    for _ in 0..answers {
        i = skip_name(packet, i)?;
        if packet.len() < i + 10 {
            return None;
        }
        let rtype = u16::from_be_bytes([packet[i], packet[i + 1]]);
        let len = u16::from_be_bytes([packet[i + 8], packet[i + 9]]) as usize;
        i += 10;
        if rtype == 0x000C {
            if let Some(name) = parse_ptr_name(packet, i) {
                return Some(name);
            }
        }
        i += len;
    }
    None
}

fn skip_name(packet: &[u8], mut i: usize) -> Option<usize> {
    while i < packet.len() {
        let len = packet[i] as usize;
        if len == 0 {
            return Some(i + 1);
        }
        if len & 0xC0 == 0xC0 {
            return Some(i + 2);
        }
        i += len + 1;
    }
    None
}

fn parse_ptr_name(packet: &[u8], mut i: usize) -> Option<String> {
    let mut out = String::new();
    loop {
        if i >= packet.len() {
            return None;
        }
        let len = packet[i] as usize;
        if len == 0 {
            return Some(out);
        }
        if len & 0xC0 == 0xC0 {
            return Some(out);
        }
        i += 1;
        if i + len > packet.len() {
            return None;
        }
        out.push_str(&String::from_utf8_lossy(&packet[i..i + len]));
        out.push('.');
        i += len;
    }
}

/// NetBIOS node status (RFC 1002 4.2.17/4.2.18): the name a Windows
/// simulator PC answers with when mDNS and the resolver give nothing.
const NETBIOS_PORT: u16 = 137;

/// The node status query: a random transaction id, one question for the
/// "*" name — 0x20, then "CK" + 30 "A" ("*" (0x2A) padded with 0x00 bytes;
/// every nibble is offset by 'A', so 2 and A become C and K, and each zero
/// byte becomes "AA") — type NBSTAT (0x0021), class IN (0x0001). Fifty bytes.
fn netbios_query(id: u16) -> [u8; 50] {
    let mut out = [0u8; 50];
    out[0..2].copy_from_slice(&id.to_be_bytes());
    // The flags stay 0x0000, QDCOUNT is 1 and the three counters 0.
    out[4..6].copy_from_slice(&1u16.to_be_bytes());
    out[12] = 0x20;
    out[13..15].copy_from_slice(b"CK");
    for byte in &mut out[15..45] {
        *byte = b'A';
    }
    // out[45] stays 0x00: the name's end.
    out[46..48].copy_from_slice(&0x0021u16.to_be_bytes());
    out[48..50].copy_from_slice(&0x0001u16.to_be_bytes());
    out
}

/// The device name from a node status reply, or None: the transaction id
/// must be the one asked with, the response bit must be set, every length
/// must hold, and the device name is the first entry with the work-station
/// suffix (0x00) and no group flag (0x8000). The answer's class is taken
/// as it comes — what matters is the type, the lengths and the source.
fn parse_netbios_reply(packet: &[u8], id: u16) -> Option<String> {
    if packet.len() < 12 {
        return None;
    }
    if id != u16::from_be_bytes([packet[0], packet[1]]) {
        return None;
    }
    // The response bit: the flags' highest bit.
    if packet[2] & 0x80 == 0 {
        return None;
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let answers = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let mut i = 12;
    // The question echo: the encoded "*" name or a compression pointer,
    // then its type and class.
    for _ in 0..questions {
        i = skip_netbios_name(packet, i)? + 4;
    }
    for _ in 0..answers {
        i = skip_netbios_name(packet, i)?;
        if packet.len() < i + 10 {
            return None;
        }
        let rtype = u16::from_be_bytes([packet[i], packet[i + 1]]);
        let len = u16::from_be_bytes([packet[i + 8], packet[i + 9]]) as usize;
        i += 10;
        if packet.len() < i + len {
            return None;
        }
        if rtype == 0x0021 {
            if let Some(name) = parse_netbios_names(&packet[i..i + len]) {
                return Some(name);
            }
        }
        i += len;
    }
    None
}

/// Past one name of a node status reply: the encoded "*" name (0x20 + 32
/// bytes, then the 0x00 root) or a two-byte compression pointer. Returns
/// the position after the name's terminator.
fn skip_netbios_name(packet: &[u8], i: usize) -> Option<usize> {
    if i >= packet.len() {
        return None;
    }
    let first = packet[i];
    if first & 0xC0 == 0xC0 {
        return Some(i + 2);
    }
    let len = first as usize;
    // The `len` name bytes sit at i+1 .. i+len+1; the terminator (the root
    // label, 0x00) is the byte right after them.
    let end = i + 1 + len;
    if end >= packet.len() || packet[end] != 0 {
        return None;
    }
    Some(end + 1)
}

/// The answer's data: the number of names, then 18-byte entries — a
/// 15-byte name padded with spaces, a 1-byte suffix and two big-endian
/// flag bytes (0x8000 = group). The device name is the first entry with
/// the work-station suffix and no group flag.
fn parse_netbios_names(data: &[u8]) -> Option<String> {
    if data.is_empty() {
        return None;
    }
    let count = data[0] as usize;
    let needed = 1 + count * 18;
    if data.len() < needed {
        return None;
    }
    for entry in data[1..needed].as_chunks::<18>().0 {
        let suffix = entry[15];
        let flags = u16::from_be_bytes([entry[16], entry[17]]);
        if suffix != 0x00 || flags & 0x8000 != 0 {
            continue;
        }
        let name = String::from_utf8_lossy(&entry[..15]).trim_end().to_string();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// NetBIOS node status: ask the address itself on port 137 and take the
/// first answer that comes back from it — a reply from anywhere else is
/// ignored.
async fn netbios_name(addr: Ipv4Addr) -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let id = rand::random::<u16>();
    let target = SocketAddr::V4(SocketAddrV4::new(addr, NETBIOS_PORT));
    socket.send_to(&netbios_query(id), target).await.ok()?;
    let mut buf = [0u8; 1024];
    let (len, peer) =
        match tokio::time::timeout(Duration::from_millis(900), socket.recv_from(&mut buf)).await {
            Ok(Ok(pair)) => pair,
            _ => return None,
        };
    if peer.ip() != IpAddr::V4(addr) {
        return None;
    }
    parse_netbios_reply(&buf[..len], id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_space_boundaries() {
        assert!(private(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(private(Ipv4Addr::new(172, 16, 0, 1)));
        assert!(private(Ipv4Addr::new(172, 31, 255, 254)));
        assert!(!private(Ipv4Addr::new(172, 15, 0, 1)));
        assert!(!private(Ipv4Addr::new(172, 32, 0, 1)));
        assert!(private(Ipv4Addr::new(192, 168, 1, 7)));
        assert!(!private(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(!private(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(in_usb_network(Ipv4Addr::new(192, 168, 36, 11)));
        assert!(!in_usb_network(Ipv4Addr::new(192, 168, 37, 1)));
        assert_eq!(
            slice_of(Ipv4Addr::new(192, 168, 4, 93)),
            Ipv4Addr::new(192, 168, 4, 0)
        );
    }

    #[test]
    fn labels_match_the_app_wording() {
        // The exact phrases `open_connect::discovery::by_port` uses, so a
        // search row reads like a chooser row.
        for port in [9760, 999, 9210, 921] {
            let (_, phrase) = crate::open_connect::discovery::by_port(port);
            assert_eq!(label_for_port(port), phrase, "port {port}");
        }
        assert_eq!(label_for_port(9760), "Pureplay (port 9760)");
        assert_eq!(label_for_port(999), "Infinite Tees (port 999)");
        assert_eq!(label_for_port(9210), "Muni Golf (port 9210)");
        assert_eq!(label_for_port(921), "Simulator on port 921");
    }

    #[test]
    fn names_are_cleaned_and_capped() {
        assert_eq!(clean_name(Some(" iPad\u{7}\n ")).as_deref(), Some("iPad"));
        assert_eq!(
            clean_name(Some(&"x".repeat(200))).map(|s| s.len()),
            Some(64)
        );
        assert_eq!(clean_name(Some("   ")), None);
        assert_eq!(clean_name(None), None);
    }

    #[test]
    fn hosts_of_slice_shapes() {
        let hosts = hosts_of(Slice {
            network: Ipv4Addr::new(10, 0, 0, 0),
            len: 24,
        });
        assert_eq!(hosts.len(), 254);
        assert_eq!(hosts[0], Ipv4Addr::new(10, 0, 0, 1));
        assert_eq!(hosts[253], Ipv4Addr::new(10, 0, 0, 254));
        let single = hosts_of(Slice {
            network: Ipv4Addr::new(127, 0, 0, 1),
            len: 32,
        });
        assert_eq!(single, vec![Ipv4Addr::new(127, 0, 0, 1)]);
    }

    /// A length outside 24..=32 clamps to the adapter's own /24: no shape of
    /// input sweeps a wider range, and none shifts by more than 32.
    #[test]
    fn hosts_of_clamps_odd_lengths() {
        for len in [0u8, 8, 16, 23] {
            let hosts = hosts_of(Slice {
                network: Ipv4Addr::new(10, 0, 0, 0),
                len,
            });
            assert_eq!(hosts.len(), 254, "len {len} clamps to /24");
            assert_eq!(hosts[0], Ipv4Addr::new(10, 0, 0, 1));
        }
        // Above 32: the host itself, like a /32.
        let over = hosts_of(Slice {
            network: Ipv4Addr::new(10, 0, 0, 7),
            len: 40,
        });
        assert_eq!(over, vec![Ipv4Addr::new(10, 0, 0, 7)]);
    }

    #[test]
    fn ptr_question_and_parse() {
        let query = ptr_query(Ipv4Addr::new(192, 168, 1, 4));
        assert_eq!(&query[12..16], &[4, 1, 168, 192]);
        // A hand-built answer: one question, one PTR for 4.1.168.192.
        let mut answer = vec![0, 0, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        // 4.1.168.192.in-addr.arpa as labels.
        answer.extend_from_slice(&[
            1, 52, 1, 49, 3, 49, 54, 56, 3, 49, 57, 50, 7, 105, 110, 45, 97, 100, 100, 114, 4, 97,
            114, 112, 97, 0,
        ]);
        // The question's type and class, then one PTR answer: compression
        // pointer to the question, type 12, class 1, ttl, rdlen, "myipad".
        answer.extend_from_slice(&[0, 12, 0, 1]);
        answer.extend_from_slice(&[0xC0, 0x0C, 0, 12, 0, 1, 0, 0, 0x02, 0x58, 0, 8]);
        answer.extend_from_slice(&[6, 109, 121, 105, 112, 97, 100, 0]);
        assert_eq!(parse_ptr(&answer).as_deref(), Some("myipad."));
    }

    /// The query is the fifty-byte spec: id, flags 0, one question for the
    /// encoded "*" name ("CK" + 30 "A"), type NBSTAT, class IN.
    #[test]
    fn netbios_question_is_the_fifty_byte_spec() {
        let query = netbios_query(0x1234);
        assert_eq!(query.len(), 50);
        assert_eq!(&query[0..2], &[0x12, 0x34], "the transaction id");
        assert_eq!(&query[2..4], &[0x00, 0x00], "the flags");
        assert_eq!(&query[4..6], &[0x00, 0x01], "QDCOUNT 1");
        assert_eq!(&query[6..12], &[0u8; 6], "the three counters");
        assert_eq!(query[12], 0x20, "the encoded name's length");
        assert_eq!(&query[13..15], b"CK", "'*' -> nibbles 2,A -> 'C','K'");
        // The name "*" is padded with 0x00 bytes; every zero nibble encodes
        // as 'A', so the padding reads as 30 "A".
        assert_eq!(&query[15..45], &[b'A'; 30], "the 0x00 padding, encoded");
        assert_eq!(query[45], 0x00, "the name's end");
        assert_eq!(&query[46..48], &[0x00, 0x21], "type NBSTAT");
        assert_eq!(&query[48..50], &[0x00, 0x01], "class IN");
    }

    /// A built reply: the id, the response bit, the question echo, one
    /// NBSTAT answer with a group and a work-station entry. The device
    /// name is the work station, not the group.
    #[test]
    fn netbios_reply_names_the_work_station() {
        let reply = netbios_reply(0x1234);
        assert_eq!(
            parse_netbios_reply(&reply, 0x1234).as_deref(),
            Some("DESKTOP-PC")
        );
        // A truncated reply names nothing.
        assert_eq!(parse_netbios_reply(&reply[..reply.len() - 5], 0x1234), None);
        // A wrong transaction id names nothing.
        assert_eq!(parse_netbios_reply(&reply, 0x4321), None);
        // Without the response bit it is not a reply.
        let mut query = reply;
        query[2] &= 0x7F;
        assert_eq!(parse_netbios_reply(&query, 0x1234), None);
        // Entries whose suffix or group flag do not match are skipped.
        let mut group_only = netbios_reply(0x1234);
        // The station entry's flags (last two bytes) get the group bit.
        let last = group_only.len() - 2;
        group_only[last] = 0x80;
        assert_eq!(parse_netbios_reply(&group_only, 0x1234), None);
        // A real node status reply usually has QDCOUNT 0: no question echo,
        // the answer follows the header. The parser reads it the same.
        let mut reply = netbios_reply(0x1234);
        let answer = reply.split_off(12 + 38); // past the 12B header + the echo
        reply.truncate(12);
        reply[4] = 0;
        reply[5] = 0; // QDCOUNT 0
        reply[6] = 0;
        reply[7] = 1; // ANCOUNT 1
        reply.extend(answer);
        assert_eq!(
            parse_netbios_reply(&reply, 0x1234).as_deref(),
            Some("DESKTOP-PC")
        );
    }

    /// The hand-built reply the tests share: id, response bit, one question
    /// (the encoded "*" name), one answer — compression pointer, type
    /// NBSTAT, the class the spec names, a TTL, RDLENGTH 37 — and two
    /// entries: the group, then the work station.
    fn netbios_reply(id: u16) -> Vec<u8> {
        let mut reply = vec![
            (id >> 8) as u8,
            id as u8,
            0x85,
            0x80,
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            0,
        ];
        // The question echo: 0x20 + "CK" + 30 "A" + 0x00, type, class.
        reply.push(0x20);
        reply.extend_from_slice(b"CK");
        reply.extend_from_slice(&[b'A'; 30]);
        reply.push(0x00);
        reply.extend_from_slice(&[0x00, 0x21, 0x00, 0x01]);
        // The answer: a compression pointer to the question name, type
        // NBSTAT, class 2, a TTL, RDLENGTH 1 + 2*18 = 37.
        reply.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x21, 0x00, 0x02, 0, 0, 0x02, 0x58, 0, 37]);
        // Two names: the group first, the work station second.
        reply.push(2);
        reply.extend(netbios_entry("WORKGROUP", 0x00, 0x8000));
        reply.extend(netbios_entry("DESKTOP-PC", 0x00, 0x0000));
        reply
    }

    /// One 18-byte entry: the name padded with spaces, the suffix, the
    /// flags big-endian.
    fn netbios_entry(name: &str, suffix: u8, flags: u16) -> [u8; 18] {
        let mut entry = [b' '; 18];
        entry[..name.len().min(15)].copy_from_slice(&name.as_bytes()[..name.len().min(15)]);
        entry[15] = suffix;
        entry[16..18].copy_from_slice(&flags.to_be_bytes());
        entry
    }

    #[tokio::test]
    async fn loopback_answer_keeps_one_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let adapter = Adapter {
            name: "test".into(),
            slices: vec![Slice {
                network: Ipv4Addr::new(127, 0, 0, 1),
                len: 32,
            }],
        };
        let (tx, mut rx) = mpsc::channel(16);
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(run(vec![adapter], vec![port], cancel, tx));
        let mut answer = None;
        while let Some(event) = rx.recv().await {
            match event {
                Event::Answered(found) => answer = Some(found),
                Event::Finished { .. } => break,
                _ => {}
            }
        }
        handle.await.unwrap();
        let mut found = answer.expect("the loopback listener must answer");
        assert_eq!(found.addr, Ipv4Addr::new(127, 0, 0, 1));
        assert_eq!(found.label, format!("Simulator on port {port}"));
        let stream = found.stream.take().expect("one kept connection");
        assert!(found.stream.take().is_none());
        assert!(stream.peer_addr().is_ok());
    }

    /// Two adapters can see the same host (a shared subnet, overlapping
    /// slices): it is scanned and answered once, with one connection.
    #[tokio::test]
    async fn overlapping_adapters_answer_once() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let adapters = vec![
            Adapter {
                name: "one".into(),
                slices: vec![Slice {
                    network: Ipv4Addr::new(127, 0, 0, 1),
                    len: 32,
                }],
            },
            Adapter {
                name: "two".into(),
                slices: vec![Slice {
                    network: Ipv4Addr::new(127, 0, 0, 1),
                    len: 32,
                }],
            },
        ];
        let (tx, mut rx) = mpsc::channel(16);
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(run(adapters, vec![port], cancel, tx));
        let mut answers = 0;
        while let Some(event) = rx.recv().await {
            match event {
                Event::Answered(_) => answers += 1,
                Event::Finished { .. } => break,
                _ => {}
            }
        }
        handle.await.unwrap();
        assert_eq!(answers, 1, "one host, however many adapters see it");
    }

    #[tokio::test]
    async fn cancel_keeps_nothing_open() {
        let adapter = Adapter {
            name: "test".into(),
            slices: vec![Slice {
                network: Ipv4Addr::new(10, 99, 0, 0),
                len: 24,
            }],
        };
        let (tx, mut rx) = mpsc::channel(1024);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let handle = tokio::spawn(run(vec![adapter], vec![1], stop, tx));
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancel.store(true, Ordering::SeqCst);
        let mut cancelled = false;
        let mut answers = 0;
        while let Some(event) = rx.recv().await {
            match event {
                Event::Answered(_) => answers += 1,
                Event::Finished { cancelled: c } => {
                    cancelled = c;
                    break;
                }
                _ => {}
            }
        }
        handle.await.unwrap();
        assert!(cancelled);
        assert_eq!(answers, 0, "a cancelled search keeps no connection");
    }
}
