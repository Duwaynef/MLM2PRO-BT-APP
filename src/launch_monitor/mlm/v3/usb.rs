//! USB link detection for the experimental [`super::mode::ConnectionMode::Usb`].
//!
//! The companion app talks to both units as a network device over USB-C: the
//! unit presents a RNDIS/NCM/ECM gadget and serves the same LAN ports as in
//! Wi-Fi mode. The MLM2PRO is known to serve `192.168.36.0/24` at
//! `192.168.36.1`; the MLM2XPRO's ids and subnet are unknown, so this tries
//! that address first and then, only if nothing answers, looks at the network
//! interfaces that appeared since the app started (or since the last
//! "Connect" press) and probes the gateway-like peer of a small private
//! subnet. The home network is never scanned: at most one peer per new
//! interface, ports `:53560` and `:32501` only.
//!
//! What the OS gives without extra rights is logged (adapter name, own
//! address, peer, subnet, which port answered); on Linux the USB vendor and
//! product id are read from sysfs when the interface has one.

use super::trace::{self, TraceLog};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// The MLM2PRO's USB address, tried first for the MLM2XPRO as well.
pub const FIRST_TRY: Ipv4Addr = crate::launch_monitor::mlm::ids::USB_DEVICE_IP;

/// Ports probed on a candidate peer, in order.
pub const PROBE_PORTS: [u16; 2] = [super::lan::SEED_PORT, super::lan::RDC_PORT];
const PROBE_TIMEOUT: Duration = Duration::from_millis(900);

/// One interface as the detection sees it: its name and its IPv4 addresses
/// with their prefix lengths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub addrs: Vec<(Ipv4Addr, u8)>,
}

/// The prefix length of a netmask address.
fn netmask_prefix(netmask: Ipv4Addr) -> u8 {
    u32::from(netmask).count_ones() as u8
}

/// The current interfaces, empty when the OS cannot be asked.
pub fn current_interfaces() -> Vec<Interface> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    ifaces
        .into_iter()
        .filter_map(|i| {
            let addrs: Vec<(Ipv4Addr, u8)> = match i.addr {
                if_addrs::IfAddr::V4(v4) => vec![(v4.ip, netmask_prefix(v4.netmask))],
                if_addrs::IfAddr::V6(_) => Vec::new(),
            };
            if addrs.is_empty() {
                None
            } else {
                Some(Interface {
                    name: i.name,
                    addrs,
                })
            }
        })
        .collect()
}

/// Whether an address sits on the MLM2PRO's known USB subnet.
fn on_known_subnet(addr: Ipv4Addr) -> bool {
    crate::launch_monitor::mlm::ids::on_usb_subnet(addr)
}

/// Whether a subnet is small and private enough to be a unit's gadget link:
/// `10/8`, `172.16/12` or `192.168/16`, with a prefix of /24 or shorter but
/// longer than /16 (a /8 or /12 would swallow the home network).
fn is_gadget_subnet(ip: Ipv4Addr, prefix: u8) -> bool {
    if !(16..=24).contains(&prefix) {
        return false;
    }
    match ip.octets() {
        [10, ..] => true,
        [172, b, _, _] if (16..=31).contains(&b) => true,
        [192, 168, ..] => true,
        _ => false,
    }
}

/// The gateway-like peer of an interface: the first address of its subnet,
/// unless the interface itself holds it.
fn gateway_peer(addr: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    let own = u32::from(addr);
    let mask = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - u32::from(prefix))
    };
    let peer = Ipv4Addr::from((own & mask) + 1);
    (peer != addr).then_some(peer)
}

/// A detection result: where to talk and what is known about the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbLink {
    /// The unit's address on this link.
    pub peer: Ipv4Addr,
    /// Which of [`PROBE_PORTS`] answered.
    pub answered: Vec<u16>,
    /// The local interface it was found on, when there is one.
    pub iface: Option<String>,
    /// The local address on that interface, when there is one.
    pub local: Option<Ipv4Addr>,
    /// USB vendor:product and driver, when the OS gives it without extra rights.
    pub usb_ids: Option<String>,
    /// How it was found, for the log.
    pub how: &'static str,
}

/// Whether a port on `addr` is open. A refusal means the address is reached
/// but the port is closed; only an open port counts as answered.
fn port_open(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).is_ok()
}

/// Probe one peer and keep it when a known port answers.
fn probe_with(
    peer: Ipv4Addr,
    iface: Option<String>,
    local: Option<Ipv4Addr>,
    mut port_open: impl FnMut(SocketAddr) -> bool,
) -> Option<UsbLink> {
    let mut answered = Vec::new();
    for port in PROBE_PORTS {
        if port_open(SocketAddr::from((peer, port))) {
            answered.push(port);
        }
    }
    if answered.is_empty() {
        None
    } else {
        Some(UsbLink {
            peer,
            answered,
            iface,
            local,
            usb_ids: None,
            how: "a known port answered on the candidate peer",
        })
    }
}

/// Find the unit's USB link, tracing what was seen and tried.
///
/// `baseline` holds the interfaces from when the app started: only
/// interfaces that appeared since, or whose addresses changed since, are
/// candidates for the subnet search, so a settled home network is never
/// probed. The known `192.168.36.x` subnet is tried first, wherever it shows
/// up.
pub fn detect(
    baseline: &BTreeMap<String, Vec<(Ipv4Addr, u8)>>,
    trace: &TraceLog,
) -> Option<UsbLink> {
    detect_in(&current_interfaces(), baseline, &port_open, trace)
}

/// The testable core of [`detect`]: the interfaces and the port check come
/// from outside, so the offline tests never touch a real network.
pub fn detect_in(
    interfaces: &[Interface],
    baseline: &BTreeMap<String, Vec<(Ipv4Addr, u8)>>,
    mut port_open: impl FnMut(SocketAddr) -> bool,
    trace: &TraceLog,
) -> Option<UsbLink> {
    // 1. The known subnet, wherever it appears.
    if let Some(iface) = interfaces
        .iter()
        .find(|i| i.addrs.iter().any(|(addr, _)| on_known_subnet(*addr)))
    {
        let local = iface
            .addrs
            .iter()
            .find(|(addr, _)| on_known_subnet(*addr))
            .map(|(addr, _)| *addr);
        trace.note(&format!(
            "USB: local {} on {}, probing {} (the MLM2PRO's address) on ports {}",
            local.map_or("?".to_string(), |a| trace::loggable_ip(&a.into())),
            iface.name,
            trace::loggable_ip(&FIRST_TRY.into()),
            PROBE_PORTS
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join("/")
        ));
        if let Some(mut link) =
            probe_with(FIRST_TRY, Some(iface.name.clone()), local, &mut port_open)
        {
            link.usb_ids = usb_ids_of(&iface.name);
            link.how = "a local address sits on the 192.168.36.x link and the unit answered";
            return Some(link);
        }
        trace.note(&format!(
            "USB: {} did not answer on the known ports",
            trace::loggable_ip(&FIRST_TRY.into())
        ));
    }
    // 2. Interfaces that appeared or changed since the baseline, one peer each.
    for iface in interfaces
        .iter()
        .filter(|i| changed_since(&i.name, &i.addrs, baseline))
    {
        for (addr, prefix) in &iface.addrs {
            if !is_gadget_subnet(*addr, *prefix) {
                continue;
            }
            let Some(peer) = gateway_peer(*addr, *prefix) else {
                continue;
            };
            let ids = usb_ids_of(&iface.name);
            trace.note(&format!(
                "USB: new interface {} (own {}, /{}{}) - probing its peer {}",
                iface.name,
                trace::loggable_ip(&(*addr).into()),
                prefix,
                ids.as_ref().map(|s| format!(", {s}")).unwrap_or_default(),
                trace::loggable_ip(&peer.into())
            ));
            if let Some(mut link) =
                probe_with(peer, Some(iface.name.clone()), Some(*addr), &mut port_open)
            {
                link.usb_ids = ids;
                return Some(link);
            }
        }
    }
    if interfaces.iter().any(|i| {
        changed_since(&i.name, &i.addrs, baseline)
            && i.addrs.iter().any(|(a, p)| is_gadget_subnet(*a, *p))
    }) {
        trace.note(
            "USB: a new interface is there but no peer answered on :53560/:32501; \
             the MLM2XPRO's USB subnet is unknown (open question for testers)",
        );
    }
    None
}

/// Whether an interface appeared since the baseline or its addresses changed.
fn changed_since(
    name: &str,
    addrs: &[(Ipv4Addr, u8)],
    baseline: &BTreeMap<String, Vec<(Ipv4Addr, u8)>>,
) -> bool {
    match baseline.get(name) {
        None => true,
        Some(old) => old != addrs,
    }
}

/// The USB vendor:product and driver of a network interface, from sysfs on
/// Linux. `None` elsewhere or without the rights to read it.
pub fn usb_ids_of(iface_name: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let base = format!("/sys/class/net/{iface_name}/device");
        let read = |path: String| {
            std::fs::read_to_string(&path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        // The ids sit on the USB device; the interface directory is one level
        // below it, but some kernels also expose them on the interface.
        let vendor = ["idVendor", "../../idVendor"]
            .iter()
            .find_map(|file| read(format!("{base}/{file}")));
        let vendor = vendor?;
        let product = ["idProduct", "../../idProduct"]
            .iter()
            .find_map(|file| read(format!("{base}/{file}")))
            .unwrap_or_default();
        let driver = std::fs::read_link(format!("{base}/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        Some(match driver {
            Some(driver) => format!("{vendor}:{product} (driver {driver})"),
            None => format!("{vendor}:{product}"),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = iface_name;
        // Windows and macOS do not expose the gadget ids without extra
        // rights or tools; the tester guide asks for them by hand.
        None
    }
}

/// The advice when no link was found.
pub fn missing_link_advice() -> &'static str {
    "is the unit plugged in with a data-capable USB cable? On macOS the \
     OS has no RNDIS driver: start a USB bridge first (the built-in one \
     under Settings -> USB Bridge Setup, or TetherKit). The trace log \
     lists every interface that appeared since the app started."
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The advice is neutral to the unit and names both macOS bridges.
    #[test]
    fn the_missing_link_advice_names_both_bridges() {
        let advice = missing_link_advice();
        assert!(advice.contains("USB Bridge Setup"), "{advice}");
        assert!(advice.contains("TetherKit"), "{advice}");
        assert!(
            !advice.contains("MLM2XPRO") && !advice.contains("MLM2PRO"),
            "{advice}"
        );
    }

    #[test]
    fn gadget_subnets_are_small_private_ones() {
        assert!(is_gadget_subnet(Ipv4Addr::new(192, 168, 36, 15), 24));
        assert!(is_gadget_subnet(Ipv4Addr::new(10, 0, 0, 5), 24));
        assert!(is_gadget_subnet(Ipv4Addr::new(172, 20, 0, 5), 24));
        assert!(
            is_gadget_subnet(Ipv4Addr::new(192, 168, 1, 20), 24),
            "a new /24 is a candidate; the baseline keeps the home LAN out"
        );
        // Not gadget links.
        assert!(!is_gadget_subnet(Ipv4Addr::new(8, 8, 8, 8), 24));
        assert!(
            !is_gadget_subnet(Ipv4Addr::new(10, 0, 0, 5), 8),
            "a /8 is too big"
        );
        assert!(
            !is_gadget_subnet(Ipv4Addr::new(172, 32, 0, 5), 24),
            "172.32 is not private"
        );
        assert!(
            !is_gadget_subnet(Ipv4Addr::new(169, 254, 1, 2), 24),
            "link-local is not it"
        );
    }

    #[test]
    fn the_peer_is_the_first_address_of_the_subnet() {
        assert_eq!(
            gateway_peer(Ipv4Addr::new(192, 168, 36, 15), 24),
            Some(Ipv4Addr::new(192, 168, 36, 1))
        );
        // The interface holding the gateway address looks elsewhere.
        assert_eq!(gateway_peer(Ipv4Addr::new(192, 168, 36, 1), 24), None);
        assert_eq!(
            gateway_peer(Ipv4Addr::new(10, 1, 2, 200), 24),
            Some(Ipv4Addr::new(10, 1, 2, 1))
        );
    }

    #[test]
    fn the_known_subnet_is_recognised() {
        assert!(on_known_subnet(Ipv4Addr::new(192, 168, 36, 15)));
        assert!(!on_known_subnet(Ipv4Addr::new(192, 168, 35, 1)));
        assert!(!on_known_subnet(Ipv4Addr::new(192, 168, 1, 15)));
    }

    #[test]
    fn changed_interfaces_are_the_candidates() {
        let mut baseline = BTreeMap::new();
        baseline.insert(
            "eth0".to_string(),
            vec![(Ipv4Addr::new(192, 168, 1, 20), 24u8)],
        );
        let same = vec![(Ipv4Addr::new(192, 168, 1, 20), 24u8)];
        assert!(!changed_since("eth0", &same, &baseline), "unchanged");
        let moved = vec![(Ipv4Addr::new(192, 168, 1, 21), 24u8)];
        assert!(changed_since("eth0", &moved, &baseline), "renewed lease");
        assert!(changed_since("usb0", &same, &baseline), "new adapter");
    }

    #[test]
    fn nothing_answers_on_a_dead_address_fast() {
        // 192.0.2.0/24 (TEST-NET-1) has no route on most machines; the probe
        // must not hang: the timeout bounds it.
        let start = std::time::Instant::now();
        let _ = port_open(SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 53560)));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the probe is bounded"
        );
    }

    fn test_trace() -> (TraceLog, crate::testdirs::TempDirGuard) {
        let guard = crate::testdirs::TempDirGuard::new("usb-test");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(guard.path().to_path_buf(), tx);
        (
            TraceLog::new(ctx.logger.clone(), super::super::trace::TAG_USB, 1, "test"),
            guard,
        )
    }

    #[test]
    fn detect_in_finds_a_new_gadget_interface_and_nothing_else() {
        let mut baseline = BTreeMap::new();
        baseline.insert(
            "eth0".to_string(),
            vec![(Ipv4Addr::new(192, 168, 1, 20), 24u8)],
        );
        let interfaces = vec![
            Interface {
                name: "eth0".to_string(),
                addrs: vec![(Ipv4Addr::new(192, 168, 1, 20), 24)],
            },
            Interface {
                name: "usb0".to_string(),
                addrs: vec![(Ipv4Addr::new(192, 168, 60, 15), 24)],
            },
        ];
        let (trace, _guard) = test_trace();
        // Nothing answers: no link.
        assert!(detect_in(&interfaces, &baseline, |_| false, &trace).is_none());
        // The new interface's peer answers on the RDC port.
        let link = detect_in(
            &interfaces,
            &baseline,
            |addr| addr.port() == super::super::lan::RDC_PORT,
            &trace,
        )
        .expect("found");
        assert_eq!(link.peer, Ipv4Addr::new(192, 168, 60, 1));
        assert_eq!(link.iface.as_deref(), Some("usb0"));
        assert_eq!(link.answered, vec![super::super::lan::RDC_PORT]);
        // The unchanged home interface is never a candidate even when every
        // port would answer: only the known subnet is tried without a change.
        let only_home = vec![Interface {
            name: "eth0".to_string(),
            addrs: vec![(Ipv4Addr::new(192, 168, 1, 20), 24)],
        }];
        assert!(detect_in(&only_home, &baseline, |_| true, &trace).is_none());
    }

    #[test]
    fn the_known_subnet_is_tried_first() {
        let baseline = BTreeMap::new();
        let interfaces = vec![Interface {
            name: "en5".to_string(),
            addrs: vec![(Ipv4Addr::new(192, 168, 36, 15), 24)],
        }];
        let (trace, _guard) = test_trace();
        let link = detect_in(
            &interfaces,
            &baseline,
            |addr| addr.ip() == FIRST_TRY && addr.port() == super::super::lan::SEED_PORT,
            &trace,
        )
        .expect("found");
        assert_eq!(link.peer, FIRST_TRY);
        assert_eq!(link.answered, vec![super::super::lan::SEED_PORT]);
    }
}
