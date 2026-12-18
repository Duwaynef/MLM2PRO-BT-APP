//! A minimal mDNS service browse for the MLM2XPRO's `_rapsodo._tcp` service.
//!
//! The vendor app announces the unit under this service (the MLM2PRO's is
//! `_RapsodoDevice._tcp`). One PTR query goes to the multicast group; the
//! answers and extra records are collected for a bounded window and matched
//! PTR -> SRV -> A. Nothing is scanned beyond that one query: the home network
//! is never probed.

use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::UdpSocket;

/// RFC 6762 mDNS multicast group (port 5353).
const MDNS_MULTICAST_ADDR: &str = "224.0.0.251:5353";
const MDNS_PORT: u16 = 5353;
/// DNS record types used here.
const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_SRV: u16 = 33;
/// RFC 1035 §2.3.4 limits.
const MAX_DNS_LABEL_LEN: usize = 63;
const MAX_DNS_NAME_LEN: usize = 255;
const MAX_DNS_POINTER_HOPS: usize = 16;

/// Why a browse ended without an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoAnswer;

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no unit answered the service query")
    }
}

/// Encode a DNS query name: length-prefixed labels, ending at the root.
pub fn encode_name(name: &str) -> Option<Vec<u8>> {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > MAX_DNS_NAME_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() + 2);
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > MAX_DNS_LABEL_LEN {
            return None;
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    Some(out)
}

/// A standard header with RD=0 and one question.
fn build_query(id: u16, name: &str, qtype: u16) -> Option<Vec<u8>> {
    let qname = encode_name(name)?;
    let mut out = Vec::with_capacity(12 + qname.len() + 4);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]); // flags: standard query
    out.extend_from_slice(&[0x00, 0x01]); // QDCOUNT = 1
    out.extend_from_slice(&[0x00, 0x00]); // ANCOUNT
    out.extend_from_slice(&[0x00, 0x00]); // NSCOUNT
    out.extend_from_slice(&[0x00, 0x00]); // ARCOUNT
    out.extend_from_slice(&qname);
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
    Some(out)
}

/// One decoded resource record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub owner: String,
    pub rtype: u16,
    pub rdata: Vec<u8>,
    /// SRV only: the target name, decoded against the whole packet so
    /// compression pointers inside it work.
    pub target: Option<String>,
}

/// Decode one DNS name, following compression pointers. Returns the name and
/// the position after it in the packet.
pub fn decode_name(buf: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut hops = 0;
    let mut jumped = false;
    let mut after = pos;
    loop {
        if pos >= buf.len() {
            return None;
        }
        let len = usize::from(buf[pos]);
        if len == 0 {
            if !jumped {
                after = pos + 1;
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            // A compression pointer: the next 14 bits are the offset.
            if pos + 1 >= buf.len() {
                return None;
            }
            let offset = ((len & 0x3F) << 8) | usize::from(buf[pos + 1]);
            if !jumped {
                after = pos + 2;
                jumped = true;
            }
            hops += 1;
            if hops > MAX_DNS_POINTER_HOPS {
                return None;
            }
            pos = offset;
            continue;
        }
        if len & 0xC0 != 0 {
            return None; // Reserved label types.
        }
        if len > MAX_DNS_LABEL_LEN || pos + 1 + len > buf.len() {
            return None;
        }
        labels.push(
            std::str::from_utf8(&buf[pos + 1..pos + 1 + len])
                .ok()?
                .to_ascii_lowercase(),
        );
        pos += 1 + len;
    }
    if labels.is_empty() {
        return None;
    }
    Some((format!("{}.", labels.join(".")), after))
}

/// Decode every record of a response packet (answer, authority and extra
/// sections). Malformed packets yield nothing.
pub fn parse_records(buf: &[u8]) -> Vec<Record> {
    if buf.len() < 12 || buf[2] & 0x80 == 0 {
        return Vec::new(); // Not a response.
    }
    let counts = |a: usize, b: usize| u16::from_be_bytes([buf[a], buf[b]]) as usize;
    let qdcount = counts(4, 5);
    let total = counts(6, 7) + counts(8, 9) + counts(10, 11);
    let mut pos = 12usize;
    let mut records = Vec::new();
    for _ in 0..qdcount {
        let (_, after) = match decode_name(buf, pos) {
            Some(pair) => pair,
            None => return Vec::new(),
        };
        pos = after + 4;
        if pos > buf.len() {
            return Vec::new();
        }
    }
    for _ in 0..total {
        let (owner, after) = match decode_name(buf, pos) {
            Some(pair) => pair,
            None => break,
        };
        if after + 10 > buf.len() {
            break;
        }
        let rtype = u16::from_be_bytes([buf[after], buf[after + 1]]);
        let rdlength = u16::from_be_bytes([buf[after + 8], buf[after + 9]]) as usize;
        let rdata_start = after + 10;
        if rdata_start + rdlength > buf.len() {
            break;
        }
        let target = if rtype == TYPE_SRV && rdlength >= 7 {
            decode_name(buf, rdata_start + 6)
                .map(|(name, _)| name)
                .filter(|name| name != ".")
        } else {
            None
        };
        records.push(Record {
            owner,
            rtype,
            rdata: buf[rdata_start..rdata_start + rdlength].to_vec(),
            target,
        });
        pos = rdata_start + rdlength;
    }
    records
}

/// An A record's address.
fn a_record(rdata: &[u8]) -> Option<Ipv4Addr> {
    if rdata.len() != 4 {
        return None;
    }
    Some(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]))
}

fn usable(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_link_local()
}

/// Pick the best instance out of the records: a name that looks like the
/// unit (`mlm2...`), preferring one carrying `serial`. Instance names are
/// compared lowercase, as `decode_name` lowercases them.
fn pick(records: &[Record], serial: &str) -> Option<Ipv4Addr> {
    let serial = serial.trim().to_ascii_lowercase();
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
        let Some((_, ip)) = addrs.iter().find(|(name, _)| name == target) else {
            continue;
        };
        let mut score = 0;
        if instance.starts_with("mlm2") {
            score += 2;
        }
        if !serial.is_empty() && instance.contains(&serial) {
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
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|_| NoAnswer)?;
    let _ = socket.set_broadcast(true);
    let query = build_query(rand::random::<u16>(), service, TYPE_PTR).ok_or(NoAnswer)?;
    for _ in 0..2 {
        let _ = socket.send_to(&query, MDNS_MULTICAST_ADDR).await;
    }
    let deadline = tokio::time::Instant::now() + window;
    let mut records: Vec<Record> = Vec::new();
    let mut buf = [0u8; 65535];
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                if src.port() != MDNS_PORT {
                    continue;
                }
                records.extend(parse_records(&buf[..len]));
                if let Some(ip) = pick(&records, serial) {
                    return Ok(ip);
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    Err(NoAnswer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response with PTR -> SRV -> A. `instance` is the announced name,
    /// `target` the host name and `ip` its address.
    fn sample_response_with(instance: &str, target: &str, ip: [u8; 4]) -> Vec<u8> {
        let instance_fqdn = format!("{instance}._rapsodo._tcp.local");
        let target_fqdn = format!("{target}.local");
        let mut out = Vec::new();
        // Header: response, 1 question, 3 records.
        out.extend_from_slice(&[0x12, 0x34]);
        out.extend_from_slice(&[0x84, 0x00]);
        out.extend_from_slice(&[0x00, 0x01]);
        out.extend_from_slice(&[0x00, 0x01]);
        out.extend_from_slice(&[0x00, 0x01]);
        out.extend_from_slice(&[0x00, 0x01]);
        // Question: _rapsodo._tcp.local, PTR.
        out.extend_from_slice(&encode_name("_rapsodo._tcp.local").unwrap());
        out.extend_from_slice(&TYPE_PTR.to_be_bytes());
        out.extend_from_slice(&[0x00, 0x01]);
        // Answer: PTR "_rapsodo._tcp.local" -> the instance.
        out.extend_from_slice(&encode_name("_rapsodo._tcp.local").unwrap());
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
        let ip = pick(&records, "").expect("found");
        assert_eq!(ip, Ipv4Addr::new(192, 168, 1, 42));
        // The serial picks the same unit here; a different one changes nothing.
        assert_eq!(pick(&records, "M2X001"), Some(ip));
        assert_eq!(pick(&records, "m2x001"), Some(ip), "case does not matter");
    }

    #[test]
    fn the_serial_prefers_the_matching_unit() {
        let mut records = parse_records(&sample_response());
        // A second unit, announced after the first, with the serial.
        let second = sample_response_with("MLM2-M2X999", "mlm2x999", [10, 0, 0, 9]);
        records.extend(parse_records(&second));
        assert_eq!(
            pick(&records, ""),
            Some(Ipv4Addr::new(192, 168, 1, 42)),
            "first by default"
        );
        assert_eq!(
            pick(&records, "M2X999"),
            Some(Ipv4Addr::new(10, 0, 0, 9)),
            "serial wins"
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

    #[test]
    fn pointer_loops_are_bounded() {
        // A name pointing at itself.
        let buf = [0xC0, 0x00];
        assert!(decode_name(&buf, 0).is_none());
    }
}