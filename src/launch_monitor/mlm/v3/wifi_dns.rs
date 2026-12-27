//! A minimal mDNS service browse for the MLM2XPRO's `_rapsodo._tcp` service.
//!
//! The vendor app announces the unit under this service (the MLM2PRO's is
//! `_RapsodoDevice._tcp`). One PTR query goes to the multicast group; the
//! answers and extra records are collected for a bounded window and matched
//! PTR -> SRV -> A. Nothing is scanned beyond that one query: the home network
//! is never probed.

use std::net::Ipv4Addr;
use std::time::Duration;

/// The tests build their packets with the v3 trimmed-length encoder.
#[cfg(test)]
use crate::launch_monitor::mlm::mdns::encode_name;
pub use crate::launch_monitor::mlm::mdns::Record;
use crate::launch_monitor::mlm::mdns::{self, DecodeOptions, TYPE_A, TYPE_PTR, TYPE_SRV};

/// `v3::wifi_dns` expects trailing dots on decoded names, rejects empty root
/// names, and does not enforce the total wire-length limit while decoding.
const DECODE_OPTS: DecodeOptions = DecodeOptions {
    trailing_dot: true,
    reject_empty: true,
    enforce_name_len: false,
};

/// Why a browse ended without an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoAnswer;

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no unit answered the service query")
    }
}

/// A standard header with RD=0 and one question.
fn build_query(id: u16, name: &str, qtype: u16) -> Option<Vec<u8>> {
    mdns::build_query(id, name, qtype, false)
}

/// Decode every record of a response packet (answer, authority and extra
/// sections). Malformed packets yield nothing.
pub fn parse_records(buf: &[u8]) -> Vec<Record> {
    mdns::parse_records_with(buf, DECODE_OPTS)
}

/// An A record's address.
fn a_record(rdata: &[u8]) -> Option<Ipv4Addr> {
    mdns::a_record(rdata)
}

fn usable(ip: Ipv4Addr) -> bool {
    mdns::is_usable_ipv4(ip, true)
}

/// Pick the best instance out of the records: it must belong to `service`
/// (its SRV owner ends with `.<service>.`), identify the unit (starts with
/// `mlm2` or contains `serial`), and prefer one carrying `serial`. Instance
/// and service names are compared lowercase, as the decoder lowercases them.
fn pick(records: &[Record], service: &str, serial: &str) -> Option<Ipv4Addr> {
    let serial = serial.trim().to_ascii_lowercase();
    let service = service.trim().trim_end_matches('.').to_ascii_lowercase();
    let service_suffix = format!(".{service}.");
    // instance name -> SRV target
    let mut targets: Vec<(String, String)> = Vec::new();
    for rec in records {
        if rec.rtype == TYPE_SRV {
            if let Some(target) = rec.target.clone() {
                targets.push((rec.owner.clone(), target));
            }
        }
    }
    let mut addrs: Vec<(String, Ipv4Addr)> = Vec::new();
    for rec in records {
        if rec.rtype == TYPE_A {
            if let Some(ip) = a_record(&rec.rdata).filter(|ip| usable(*ip)) {
                addrs.push((rec.owner.clone(), ip));
            }
        }
    }
    let mut best: Option<(i32, Ipv4Addr)> = None;
    for (instance, target) in &targets {
        if !instance.ends_with(&service_suffix) {
            continue;
        }
        let matches_prefix = instance.starts_with("mlm2");
        let matches_serial = !serial.is_empty() && instance.contains(&serial);
        if !matches_prefix && !matches_serial {
            continue;
        }
        let Some((_, ip)) = addrs.iter().find(|(name, _)| name == target) else {
            continue;
        };
        let mut score = 0;
        if matches_prefix {
            score += 2;
        }
        if matches_serial {
            score += 4;
        }
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, *ip));
        }
    }
    best.map(|(_, ip)| ip)
}

/// Browse `service` (e.g. `_rapsodo._tcp.local`) for `window`: one PTR query,
/// then collect PTR/SRV/A records. Returns the unit's address, preferring an
/// instance named like the unit and carrying `serial`.
pub async fn browse_service_ip(
    service: &str,
    window: Duration,
    serial: &str,
) -> Result<Ipv4Addr, NoAnswer> {
    let query = build_query(rand::random::<u16>(), service, TYPE_PTR).ok_or(NoAnswer)?;
    let queries = [query.clone(), query];
    let mut records: Vec<Record> = Vec::new();
    // Accumulate records across packets so PTR/SRV/A can arrive separately.
    mdns::query_multicast(&queries, window, 65535, |pkt| {
        records.extend(parse_records(pkt));
        pick(&records, service, serial)
    })
    .await
    .ok_or(NoAnswer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response with PTR -> SRV -> A for an arbitrary `service`.
    fn sample_service_response(
        service: &str,
        instance: &str,
        target: &str,
        ip: [u8; 4],
    ) -> Vec<u8> {
        let instance_fqdn = format!("{instance}.{service}");
        let target_fqdn = format!("{target}.local");
        let mut out = Vec::new();
        // Header: response, 1 question, 3 records.
        out.extend_from_slice(&[0x12, 0x34]);
        out.extend_from_slice(&[0x84, 0x00]);
        out.extend_from_slice(&[0x00, 0x01]);
        out.extend_from_slice(&[0x00, 0x01]);
        out.extend_from_slice(&[0x00, 0x01]);
        out.extend_from_slice(&[0x00, 0x01]);
        // Question: service, PTR.
        out.extend_from_slice(&encode_name(service).unwrap());
        out.extend_from_slice(&TYPE_PTR.to_be_bytes());
        out.extend_from_slice(&[0x00, 0x01]);
        // Answer: PTR service -> the instance.
        out.extend_from_slice(&encode_name(service).unwrap());
        out.extend_from_slice(&TYPE_PTR.to_be_bytes());
        out.extend_from_slice(&[0x00, 0x80]); // class IN with cache-flush
        out.extend_from_slice(&[0x00, 0x00, 0x2A, 0xF0]); // TTL
        let instance = encode_name(&instance_fqdn).unwrap();
        out.extend_from_slice(&(instance.len() as u16).to_be_bytes());
        out.extend_from_slice(&instance);
        // Extra: SRV for the instance -> the target, port 53560.
        out.extend_from_slice(&encode_name(&instance_fqdn).unwrap());
        out.extend_from_slice(&TYPE_SRV.to_be_bytes());
        out.extend_from_slice(&[0x00, 0x80]);
        out.extend_from_slice(&[0x00, 0x00, 0x2A, 0xF0]);
        let mut srv = Vec::new();
        srv.extend_from_slice(&[0x00, 0x00]); // priority
        srv.extend_from_slice(&[0x00, 0x00]); // weight
        srv.extend_from_slice(&53560u16.to_be_bytes());
        let target_name = encode_name(&target_fqdn).unwrap();
        srv.extend_from_slice(&target_name);
        out.extend_from_slice(&(srv.len() as u16).to_be_bytes());
        out.extend_from_slice(&srv);
        // Extra: A for the target.
        out.extend_from_slice(&encode_name(&target_fqdn).unwrap());
        out.extend_from_slice(&TYPE_A.to_be_bytes());
        out.extend_from_slice(&[0x00, 0x80]);
        out.extend_from_slice(&[0x00, 0x00, 0x2A, 0xF0]);
        out.extend_from_slice(&[0x00, 0x04]);
        out.extend_from_slice(&ip);
        out
    }

    /// A response with PTR -> SRV -> A. `instance` is the announced name,
    /// `target` the host name and `ip` its address.
    fn sample_response_with(instance: &str, target: &str, ip: [u8; 4]) -> Vec<u8> {
        sample_service_response("_rapsodo._tcp.local", instance, target, ip)
    }

    fn sample_response() -> Vec<u8> {
        sample_response_with("MLM2-M2X001", "mlm2x001", [192, 168, 1, 42])
    }

    #[test]
    fn the_query_has_the_exact_shape() {
        let q = build_query(0xABCD, "_rapsodo._tcp.local", TYPE_PTR).unwrap();
        assert_eq!(&q[0..2], &[0xAB, 0xCD]);
        assert_eq!(&q[4..6], &[0x00, 0x01], "one question");
        assert!(q.ends_with(&[0x00, 0x0C, 0x00, 0x01]), "PTR, class IN");
        assert!(build_query(1, "", TYPE_PTR).is_none(), "empty name");
        assert!(build_query(1, "a..b", TYPE_PTR).is_none(), "empty label");
    }

    #[test]
    fn records_decode_and_pick_finds_the_unit() {
        let records = parse_records(&sample_response());
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].rtype, TYPE_PTR);
        assert_eq!(records[0].owner, "_rapsodo._tcp.local.");
        assert_eq!(records[0].rdata.len(), 33, "instance name wire form");
        let ip = pick(&records, "_rapsodo._tcp.local", "").expect("found");
        assert_eq!(ip, Ipv4Addr::new(192, 168, 1, 42));
        // The serial picks the same unit here; a different one changes nothing.
        assert_eq!(pick(&records, "_rapsodo._tcp.local", "M2X001"), Some(ip));
        assert_eq!(
            pick(&records, "_rapsodo._tcp.local", "m2x001"),
            Some(ip),
            "case does not matter"
        );
    }

    #[test]
    fn the_serial_prefers_the_matching_unit() {
        let mut records = parse_records(&sample_response());
        // A second unit, announced after the first, with the serial.
        let second = sample_response_with("MLM2-M2X999", "mlm2x999", [10, 0, 0, 9]);
        records.extend(parse_records(&second));
        assert_eq!(
            pick(&records, "_rapsodo._tcp.local", ""),
            Some(Ipv4Addr::new(192, 168, 1, 42)),
            "first by default"
        );
        assert_eq!(
            pick(&records, "_rapsodo._tcp.local", "M2X999"),
            Some(Ipv4Addr::new(10, 0, 0, 9)),
            "serial wins"
        );
    }

    #[test]
    fn unrelated_services_and_unknown_instances_are_ignored() {
        let other_service = sample_service_response(
            "_http._tcp.local",
            "MLM2-M2X001",
            "printer",
            [192, 168, 1, 9],
        );
        let unknown_instance =
            sample_response_with("LivingRoomSpeaker", "speaker", [192, 168, 1, 10]);
        let mut records = parse_records(&other_service);
        records.extend(parse_records(&unknown_instance));
        assert_eq!(
            pick(&records, "_rapsodo._tcp.local", "M2X001"),
            None,
            "neither matches the queried service and identifies the unit"
        );
        // Once the real unit answers, it is selected over the earlier noise.
        records.extend(parse_records(&sample_response()));
        assert_eq!(
            pick(&records, "_rapsodo._tcp.local", ""),
            Some(Ipv4Addr::new(192, 168, 1, 42))
        );
    }

    #[test]
    fn serial_match_accepts_unit_without_mlm2_prefix() {
        let records = parse_records(&sample_response_with("M2X001", "unit", [192, 168, 1, 55]));
        assert_eq!(pick(&records, "_rapsodo._tcp.local", ""), None);
        assert_eq!(
            pick(&records, "_rapsodo._tcp.local", "M2X001"),
            Some(Ipv4Addr::new(192, 168, 1, 55))
        );
    }

    #[test]
    fn garbage_yields_nothing() {
        assert!(parse_records(&[]).is_empty());
        assert!(parse_records(&[0; 20]).is_empty(), "not a response");
        let mut q = sample_response();
        q[2] &= 0x7F; // QR = 0: a query, ignored.
        assert!(parse_records(&q).is_empty());
        // Truncated rdata.
        let mut short = sample_response();
        short.truncate(short.len() - 2);
        let _ = parse_records(&short);
    }
}
