//! Peer, Host and Origin rules. The page is for the home network only, so
//! public peers and foreign Host names are refused before HTTP runs.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::OnceLock;

/// Whether this computer's address may reach the page. Private covers IPv4
/// RFC1918 and IPv6 unique-local; link-local covers 169.254/16 and fe80::/10.
/// One canonical address for a peer: a dual-stack bind can report the same
/// phone as `::ffff:192.168.1.5` or as `192.168.1.5`, and the rules, the
/// log tag, the rate keys and the handoff's address binding must not tell
/// those two forms apart. IPv4-mapped IPv6 is the same phone as its IPv4
/// form; everything else is kept as it is.
pub fn normalize_peer(ip: IpAddr) -> IpAddr {
    if let IpAddr::V6(ip) = ip {
        if let Some(v4) = ip.to_ipv4_mapped() {
            return IpAddr::V4(v4);
        }
    }
    ip
}

/// A dual-stack bind delivers IPv4 peers as IPv4-mapped (`::ffff:a.b.c.d`), so
/// those are unwrapped and held to the same IPv4 rules.
pub fn allowed_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            ip.is_loopback() || ip.is_unicast_link_local() || unique_local_v6(ip)
        }
    }
}

fn unique_local_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00
}

/// Best-first rank for one address: private IPv4, then private IPv6, then the
/// rest. Loopback never ranks.
/// How a peer address may appear in the shared log: home LAN addresses only
/// as "a private address ending <last octet>", never in full. The project
/// rule keeps LAN IPs out of logs that travel with bug reports.
pub fn log_peer_tag(ip: IpAddr) -> String {
    if ip.is_loopback() {
        return "loopback".to_string();
    }
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            if v4.is_private() {
                format!("a private address ending {}", octets[3])
            } else {
                "a non-private address".to_string()
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_unicast_link_local() {
                return "a link-local address".to_string();
            }
            let segs = v6.segments();
            if v6.is_unique_local() {
                format!("a private address ending {:x}", segs[7])
            } else {
                "a non-private address".to_string()
            }
        }
    }
}

fn address_rank(ip: &IpAddr) -> u8 {
    match ip {
        IpAddr::V4(ip) if !ip.is_loopback() && ip.is_private() => 0,
        IpAddr::V6(ip) if !ip.is_loopback() && !ip.is_unicast_link_local() => 1,
        IpAddr::V4(_) => 3,
        IpAddr::V6(_) => 2,
    }
}

/// The adapter names a home network never lives on: containers, bridges,
/// virtual machines, tunnels and VPNs. They come after the real adapters so
/// the QR and the address list prefer a phone's actual way in.
fn virtual_adapter(name: &str) -> bool {
    const VIRTUAL: [&str; 10] = [
        "docker", "br-", "virbr", "veth", "vmnet", "vboxnet", "tun", "tap", "wg", "zt",
    ];
    let lower = name.to_ascii_lowercase();
    VIRTUAL.iter().any(|prefix| lower.starts_with(prefix))
}

/// A value a possibly slow probe refreshes, so no caller ever waits on it:
/// the last cached value is served at once, and when it is missing or the
/// TTL has expired a background thread re-runs the probe — at most one in
/// flight at a time. The default-route reads shell out (`route` on macOS and
/// Windows) and the Settings page asks for them every frame; the window must
/// never freeze on a process start.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
struct BackgroundCache<T> {
    entry: std::sync::Mutex<Option<(std::time::Instant, Option<T>)>>,
    in_flight: std::sync::atomic::AtomicBool,
}

#[cfg(any(target_os = "windows", target_os = "macos", test))]
impl<T: Clone + Send + 'static> BackgroundCache<T> {
    const TTL: std::time::Duration = std::time::Duration::from_secs(30);

    fn get(&'static self, probe: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
        use std::sync::atomic::Ordering;
        let (value, spawn) = {
            let state = self.entry.lock().unwrap_or_else(|e| e.into_inner());
            let expired = match &*state {
                Some((when, _)) => when.elapsed() >= Self::TTL,
                None => true,
            };
            let value = state.as_ref().and_then(|(_, v)| v.clone());
            // Claim the one in-flight slot only when a refresh is due.
            let spawn = expired && !self.in_flight.swap(true, Ordering::SeqCst);
            (value, spawn)
        };
        if spawn {
            let spawned = std::thread::Builder::new()
                .name("default-route".to_string())
                .spawn(move || {
                    let found = probe();
                    let mut state = self.entry.lock().unwrap_or_else(|e| e.into_inner());
                    *state = Some((std::time::Instant::now(), found));
                    self.in_flight.store(false, Ordering::SeqCst);
                });
            if spawned.is_err() {
                self.in_flight.store(false, Ordering::SeqCst);
            }
        }
        value
    }
}

/// The macOS default-route read: `route -n get 0.0.0.0` names the interface
/// a phone's traffic would come back on.
#[cfg(target_os = "macos")]
fn macos_default_route_interface() -> Option<String> {
    std::process::Command::new("route")
        .args(["-n", "get", "0.0.0.0"])
        .output()
        .ok()
        .and_then(|out| {
            String::from_utf8(out.stdout).ok().and_then(|text| {
                text.lines().find_map(|line| {
                    line.trim()
                        .strip_prefix("interface: ")
                        .map(|name| name.to_string())
                })
            })
        })
}

/// The interface of the default route, best effort and cached: a phone can
/// only reach the page the way the computer itself sends traffic out. None
/// where the route cannot be read; the ranking then falls back to the
/// adapter names. The macOS read shells out, so it refreshes in the
/// background and never blocks the caller; the Linux read is a plain
/// `/proc` file.
fn default_route_interface() -> Option<String> {
    #[cfg(target_os = "macos")]
    let found = {
        static CACHE: BackgroundCache<String> = BackgroundCache {
            entry: std::sync::Mutex::new(None),
            in_flight: std::sync::atomic::AtomicBool::new(false),
        };
        CACHE.get(macos_default_route_interface)
    };
    #[cfg(target_os = "linux")]
    let found = {
        static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<String>)>> =
            std::sync::Mutex::new(None);
        if let Ok(guard) = CACHE.lock() {
            if let Some((when, cached)) = &*guard {
                if when.elapsed() < std::time::Duration::from_secs(30) {
                    return cached.clone();
                }
            }
        }
        let found = std::fs::read_to_string("/proc/net/route")
            .ok()
            .and_then(|table| {
                table.lines().skip(1).find_map(|line| {
                    let mut parts = line.split_whitespace();
                    let iface = parts.next()?;
                    let destination = parts.next()?;
                    (destination == "00000000").then(|| iface.to_string())
                })
            });
        if let Ok(mut guard) = CACHE.lock() {
            *guard = Some((std::time::Instant::now(), found.clone()));
        }
        found
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let found: Option<String> = None;
    found
}

/// Parse `route print -4 0.0.0.0` output on Windows and return the local
/// IPv4 address of the lowest-metric active default route (`0.0.0.0/0`).
/// Matches purely on the 5-column numeric row shape so it works on any
/// Windows display language.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn parse_windows_route_print(text: &str) -> Option<IpAddr> {
    let mut best: Option<(u32, std::net::Ipv4Addr)> = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(dest), Some(mask), Some(_gateway), Some(iface), Some(metric), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if dest != "0.0.0.0" || mask != "0.0.0.0" {
            continue;
        }
        // Persistent routes only have 4 columns so they never match a valid
        // IPv4 `iface` + integer `metric`.
        let Ok(ip) = iface.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if ip.is_loopback() || ip.is_unspecified() {
            continue;
        }
        let Ok(metric) = metric.parse::<u32>() else {
            continue;
        };
        let is_better = match best {
            None => true,
            Some((m, _)) => metric < m,
        };
        if is_better {
            best = Some((metric, ip));
        }
    }
    best.map(|(_, ip)| IpAddr::V4(ip))
}

/// The Windows default-route read: `route print -4 0.0.0.0` names the local
/// IPv4 address of the lowest-metric active default route.
#[cfg(target_os = "windows")]
fn windows_default_route_ip() -> Option<IpAddr> {
    let mut cmd = std::process::Command::new("route");
    crate::process::no_console(&mut cmd);
    cmd.args(["print", "-4", "0.0.0.0"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| parse_windows_route_print(&String::from_utf8_lossy(&out.stdout)))
}

/// The local IPv4 address of the default route on Windows. The read shells
/// out, so it never blocks the caller: the last value is served at once and
/// the probe refreshes in the background, at most every
/// [`BackgroundCache::TTL`]. None on other platforms (which use
/// [`default_route_interface`] by name).
#[cfg(target_os = "windows")]
fn default_route_ip() -> Option<IpAddr> {
    static CACHE: BackgroundCache<IpAddr> = BackgroundCache {
        entry: std::sync::Mutex::new(None),
        in_flight: std::sync::atomic::AtomicBool::new(false),
    };
    CACHE.get(windows_default_route_ip)
}

#[cfg(not(target_os = "windows"))]
fn default_route_ip() -> Option<IpAddr> {
    None
}

/// The addresses another device on the home network can use, best first, each
/// with its adapter name. Loopback is out; IPv6 appears only when there is no
/// IPv4 at all; link-local has no meaning across machines and is out. The
/// default route's adapter comes first, then the real LAN adapters, then the
/// virtual and link-local ones.
pub fn usable_addresses(raw: &[(String, IpAddr)]) -> Vec<(String, IpAddr)> {
    rank_addresses(
        raw,
        default_route_interface().as_deref(),
        default_route_ip(),
    )
}

/// Pure ranking helper behind [`usable_addresses`], testable with sample
/// default-route data on any platform.
fn rank_addresses(
    raw: &[(String, IpAddr)],
    default_iface: Option<&str>,
    default_ip: Option<IpAddr>,
) -> Vec<(String, IpAddr)> {
    let mut out: Vec<(String, IpAddr)> = raw
        .iter()
        .filter(|(_, ip)| {
            !ip.is_loopback() && !matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local())
        })
        .cloned()
        .collect();
    if out.iter().any(|(_, ip)| ip.is_ipv4()) {
        out.retain(|(_, ip)| ip.is_ipv4());
    }
    let rank = |name: &str, ip: &IpAddr| -> (u8, u8, u8, u8, String) {
        let link_local = match ip {
            IpAddr::V4(ip) if ip.is_link_local() => 1,
            IpAddr::V6(ip) if ip.is_unicast_link_local() => 1,
            _ => 0,
        };
        let is_default = default_ip == Some(*ip) || default_iface == Some(name);
        (
            u8::from(!is_default),
            u8::from(virtual_adapter(name)),
            link_local,
            address_rank(ip),
            name.to_string(),
        )
    };
    out.sort_by_key(|(name, ip)| rank(name, ip));
    out
}

/// Every local address of an allowed family, with the adapter name it came
/// from. The same address on two interfaces appears once, under its first name.
pub fn local_interfaces() -> Vec<(String, IpAddr)> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for interface in interfaces {
        let ip = interface.ip();
        if allowed_peer(ip) && seen.insert(ip) {
            out.push((interface.name.clone(), ip));
        }
    }
    out
}

/// The network of a local IPv4 address and its prefix length, taken from
/// the interface's own netmask: the scope a firewall rule should cover, so
/// only the home network is allowed, not the whole world. None when the
/// address is not a local IPv4 or the prefix is outside 16..=30.
// The firewall row that asks for it is Linux-only; Windows and macOS ask
// the user themselves (settings.rs), so the helper exists there only too.
#[cfg(target_os = "linux")]
pub fn subnet_of(host: &str) -> Option<(String, u8)> {
    let want: std::net::Ipv4Addr = host.parse().ok()?;
    let interfaces = if_addrs::get_if_addrs().ok()?;
    for interface in interfaces {
        if let if_addrs::IfAddr::V4(v4) = &interface.addr {
            if v4.ip == want {
                let prefix = v4.netmask.to_bits().count_ones();
                if (16..=30).contains(&prefix) {
                    let subnet =
                        std::net::Ipv4Addr::from_bits(v4.ip.to_bits() & v4.netmask.to_bits());
                    return Some((subnet.to_string(), prefix as u8));
                }
            }
        }
    }
    None
}

/// The address as it appears in a URL or Host header.
pub fn url_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    }
}

/// Test-only: the UI builds URLs from the host text it already renders.
#[cfg(test)]
pub fn pair_url(ip: IpAddr, port: u16, code: &str) -> String {
    format!("http://{}:{port}/#{code}", url_host(ip))
}

/// The same URL for an address already rendered as a host (brackets and
/// all), on the scheme the connection choice asks the page to show.
pub fn pair_url_for_host(host: &str, port: u16, code: &str, scheme: &str) -> String {
    format!("{scheme}://{host}:{port}/#{code}")
}

/// Host headers accepted: a literal allowed IP, or this computer's own name.
/// Anything else is a DNS-rebinding attempt, even when it resolves locally.
pub fn host_allowed(headers: &hyper::HeaderMap) -> bool {
    let Some(host) = headers
        .get(hyper::header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    host_value_allowed(host, &own_hostnames())
}

/// State-changing requests must come from the page itself: same Host, plain
/// HTTP, and no foreign scheme, user info or path in Origin.
pub fn origin_allowed(headers: &hyper::HeaderMap, secure: bool) -> bool {
    let Some(host) = headers
        .get(hyper::header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(origin) = headers
        .get(hyper::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    // The Origin must match the scheme of the connection, so a page served
    // over HTTPS cannot be driven by a plain-HTTP origin and vice versa.
    let scheme = if secure { "https" } else { "http" };
    let expected = format!("{scheme}://{}", host.to_ascii_lowercase());
    origin.eq_ignore_ascii_case(&expected)
}

fn host_value_allowed(host: &str, names: &BTreeSet<String>) -> bool {
    let host = host.trim();
    if host.is_empty() || host.len() > 253 || host.contains(['@', '/', '?', '#', '\\']) {
        return false;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return allowed_peer(ip);
    }
    if let Some(bracketed) = host.strip_prefix('[') {
        let Some((ip, port)) = bracketed.split_once(']') else {
            return false;
        };
        if !port.is_empty() && !port.starts_with(':') {
            return false;
        }
        let ip_text = ip.split('%').next().unwrap_or(ip);
        return ip_text
            .parse::<Ipv6Addr>()
            .is_ok_and(|ip| allowed_peer(IpAddr::V6(ip)));
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) => {
            if name.contains(':') || !port.bytes().all(|b| b.is_ascii_digit()) || port.is_empty() {
                return false;
            }
            name
        }
        None => host,
    };
    // An IPv4 literal with a port, as browsers send it: `192.168.1.2:8099`.
    if let Ok(ip) = name.parse::<IpAddr>() {
        return allowed_peer(ip);
    }
    let name = name.to_ascii_lowercase().trim_end_matches('.').to_string();
    !name.is_empty() && names.contains(&name)
}

pub(crate) fn own_hostnames() -> BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES
        .get_or_init(|| {
            let mut out = BTreeSet::new();
            let mut names: Vec<String> = [
                std::env::var("COMPUTERNAME").ok(),
                std::env::var("HOSTNAME").ok(),
                std::fs::read_to_string("/etc/hostname")
                    .ok()
                    .map(|text| text.trim().to_string()),
                // macOS real host name (Bonjour / .local).
                host_command("scutil", &["--get", "LocalHostName"]),
                host_command("hostname", &[]),
            ]
            .into_iter()
            .flatten()
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty() && name.len() <= 253)
            .collect();
            // The mDNS form of every known name is also ours.
            let mdns: Vec<String> = names.iter().map(|name| format!("{name}.local")).collect();
            names.extend(mdns);
            out.extend(names);
            out.insert("localhost".to_string());
            out
        })
        .clone()
}

/// Run a tiny hostname command, returning its first line or nothing.
fn host_command(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(program);
    crate::process::no_console(&mut cmd);
    let output = cmd.args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::HeaderMap;

    fn headers(host: &str, origin: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(hyper::header::HOST, host.parse().unwrap());
        if let Some(origin) = origin {
            headers.insert(hyper::header::ORIGIN, origin.parse().unwrap());
        }
        headers
    }

    #[test]
    fn peers_are_limited_to_home_network_and_loopback() {
        for ip in [
            "127.0.0.1".parse().unwrap(),
            "192.168.1.20".parse().unwrap(),
            "10.0.0.2".parse().unwrap(),
            "172.16.0.2".parse().unwrap(),
            "169.254.10.2".parse().unwrap(),
            "fe80::1".parse().unwrap(),
            "fd00::1".parse().unwrap(),
            "::1".parse().unwrap(),
            // A dual-stack bind delivers IPv4 peers as IPv4-mapped.
            "::ffff:127.0.0.1".parse().unwrap(),
            "::ffff:192.168.1.20".parse().unwrap(),
            "::ffff:10.0.0.2".parse().unwrap(),
            "::ffff:169.254.10.2".parse().unwrap(),
        ] {
            assert!(allowed_peer(ip), "{ip}");
        }
        for ip in [
            "8.8.8.8".parse().unwrap(),
            "172.32.0.2".parse().unwrap(),
            "2001:4860:4860::1".parse().unwrap(),
            "::ffff:8.8.8.8".parse().unwrap(),
            "::ffff:172.32.0.2".parse().unwrap(),
        ] {
            assert!(!allowed_peer(ip), "{ip}");
        }
    }

    #[test]
    fn an_ipv4_mapped_peer_is_the_same_phone_as_its_ipv4_form() {
        let mapped = "::ffff:192.168.1.20".parse::<IpAddr>().unwrap();
        let plain = "192.168.1.20".parse::<IpAddr>().unwrap();
        assert_eq!(normalize_peer(mapped), plain);
        assert_eq!(normalize_peer(plain), plain, "IPv4 stays as it is");
        // Loopback too: the handoff's own-address tests must not tell the
        // two reports of a loopback phone apart.
        let mapped_loop = "::ffff:127.0.0.1".parse::<IpAddr>().unwrap();
        let plain_loop = "127.0.0.1".parse::<IpAddr>().unwrap();
        assert_eq!(normalize_peer(mapped_loop), plain_loop);
        // Genuine IPv6 is left alone, ::1 included.
        for ip in [
            "fe80::1".parse::<IpAddr>().unwrap(),
            "fd00::1".parse::<IpAddr>().unwrap(),
            "::1".parse::<IpAddr>().unwrap(),
            "2001:4860:4860::1".parse::<IpAddr>().unwrap(),
        ] {
            assert_eq!(normalize_peer(ip), ip, "{ip}");
        }
    }

    #[test]
    fn host_must_be_an_allowed_ip_or_this_computers_name() {
        let names = own_hostnames();
        assert!(host_value_allowed("192.168.1.2:8099", &names));
        assert!(host_value_allowed("[fe80::1]:8099", &names));
        assert!(host_value_allowed("localhost:8099", &names));
        assert!(names
            .iter()
            .any(|name| host_value_allowed(&format!("{name}:8099"), &names)));
        assert!(!host_value_allowed("example.com:8099", &names));
        assert!(!host_value_allowed("192.168.1.2.evil.example:8099", &names));
        assert!(!host_value_allowed("8.8.8.8:8099", &names));
        assert!(!host_value_allowed("[2001:4860:4860::1]:8099", &names));
    }

    #[test]
    fn origin_must_match_the_host_on_plain_http() {
        assert!(origin_allowed(
            &headers("192.168.1.2:8099", Some("http://192.168.1.2:8099")),
            false
        ));
        assert!(!origin_allowed(
            &headers("192.168.1.2:8099", Some("http://evil.example")),
            false
        ));
        assert!(!origin_allowed(
            &headers("192.168.1.2:8099", Some("https://192.168.1.2:8099")),
            false
        ));
        assert!(!origin_allowed(&headers("192.168.1.2:8099", None), false));
    }

    #[test]
    fn origin_must_match_the_scheme_of_the_connection() {
        assert!(origin_allowed(
            &headers("192.168.1.2:8099", Some("https://192.168.1.2:8099")),
            true
        ));
        assert!(!origin_allowed(
            &headers("192.168.1.2:8099", Some("http://192.168.1.2:8099")),
            true
        ));
    }

    #[test]
    fn windows_route_print_picks_lowest_metric_default_route() {
        let sample = "\
===========================================================================
Interface List
 12...aa bb cc dd ee ff ......Realtek PCIe GbE Family Controller
  7...11 22 33 44 55 66 ......Intel(R) Wi-Fi 6 AX201 160MHz
  1...........................Software Loopback Interface 1
===========================================================================

IPv4 Route Table
===========================================================================
Active Routes:
Network Destination        Netmask          Gateway       Interface  Metric
          0.0.0.0          0.0.0.0         10.0.0.1       10.0.0.25    281
          0.0.0.0          0.0.0.0      192.168.1.1    192.168.1.50     35
          0.0.0.0          0.0.0.0        127.0.0.1       127.0.0.1      1
===========================================================================
Persistent Routes:
  Network Address          Netmask  Gateway Address  Metric
          0.0.0.0          0.0.0.0      172.16.0.1       1
===========================================================================
";
        assert_eq!(
            parse_windows_route_print(sample),
            Some("192.168.1.50".parse().unwrap())
        );

        let localized = "\
Aktive Routen:
Netzwerkziel    Netzwerkmaske          Gateway    Schnittstelle Metrik
          0.0.0.0          0.0.0.0      192.168.10.1    192.168.10.42     25
";
        assert_eq!(
            parse_windows_route_print(localized),
            Some("192.168.10.42".parse().unwrap())
        );
        assert_eq!(
            parse_windows_route_print("Persistent Routes:\n  None\n"),
            None
        );
    }

    #[test]
    fn rank_addresses_puts_default_route_ip_first() {
        let raw = vec![
            (
                "Ethernet 2".to_string(),
                "172.24.16.1".parse::<IpAddr>().unwrap(),
            ),
            (
                "Wi-Fi".to_string(),
                "192.168.1.50".parse::<IpAddr>().unwrap(),
            ),
            (
                "Loopback".to_string(),
                "127.0.0.1".parse::<IpAddr>().unwrap(),
            ),
        ];
        let ranked = rank_addresses(&raw, None, Some("192.168.1.50".parse().unwrap()));
        assert_eq!(
            ranked.first().map(|(n, ip)| (n.as_str(), *ip)),
            Some(("Wi-Fi", "192.168.1.50".parse().unwrap()))
        );
        assert_eq!(ranked.len(), 2, "loopback excluded");
    }

    /// The Settings page must never wait on the default-route probe: the
    /// first look has no answer yet and starts one background probe, calls
    /// while it run return at once and spawn nothing more, and the answer
    /// lands in the cache afterwards — a stale value keeps being served
    /// while a refresh runs.
    #[test]
    fn the_background_cache_never_blocks_the_caller() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static STARTED: AtomicBool = AtomicBool::new(false);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static CACHE: BackgroundCache<String> = BackgroundCache {
            entry: std::sync::Mutex::new(None),
            in_flight: std::sync::atomic::AtomicBool::new(false),
        };
        let probe = || {
            CALLS.fetch_add(1, Ordering::SeqCst);
            STARTED.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !RELEASE.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Some("default-route".to_string())
        };

        // Nothing cached yet: no answer at once, one probe starts.
        let t0 = std::time::Instant::now();
        assert_eq!(CACHE.get(probe), None, "the first look never blocks");
        assert!(t0.elapsed() < std::time::Duration::from_millis(200));
        let wait = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !STARTED.load(Ordering::SeqCst) && std::time::Instant::now() < wait {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(STARTED.load(Ordering::SeqCst), "the probe never started");

        // While the probe runs: no answer, and no second probe.
        for _ in 0..5 {
            let t = std::time::Instant::now();
            assert_eq!(CACHE.get(probe), None);
            assert!(t.elapsed() < std::time::Duration::from_millis(100));
        }
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "one probe in flight at a time"
        );

        // Release: the answer lands and is served at once from then on.
        RELEASE.store(true, Ordering::SeqCst);
        let wait = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut got: Option<String> = None;
        while std::time::Instant::now() < wait {
            got = CACHE.get(probe);
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(got.as_deref(), Some("default-route"));
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "a fresh cache spawns nothing"
        );

        // After the TTL the stale value is served at once while a refresh
        // runs.
        {
            let mut state = CACHE.entry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((when, _)) = &mut *state {
                *when = std::time::Instant::now()
                    - BackgroundCache::<String>::TTL
                    - std::time::Duration::from_secs(1);
            }
        }
        STARTED.store(false, Ordering::SeqCst);
        RELEASE.store(false, Ordering::SeqCst);
        let t_stale = std::time::Instant::now();
        assert_eq!(CACHE.get(probe).as_deref(), Some("default-route"));
        assert!(t_stale.elapsed() < std::time::Duration::from_millis(100));
        RELEASE.store(true, Ordering::SeqCst);
    }
}
