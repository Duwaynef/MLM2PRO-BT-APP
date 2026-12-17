//! mDNS LAN IP recovery for FW 4.x Client-mode reconnects: OS resolver first,
//! then a minimal RFC 6762 IPv4 A-record multicast query.

use std::net::{IpAddr, Ipv4Addr};
use tokio::net::{lookup_host, UdpSocket};
use tokio::time::Duration;

/// RFC 6762 mDNS multicast group (port 5353).
const MDNS_MULTICAST_ADDR: &str = "224.0.0.251:5353";
/// Standard mDNS port; responses from the multicast group must come from it.
const MDNS_PORT: u16 = 5353;
/// DNS record type for IPv4 A records (RFC 1035 §3.2.2).
const DNS_TYPE_A: u16 = 1;
/// RFC 1035 §2.3.4 maximum label length (63 octets; top 2 bits reserved for pointers).
const MAX_DNS_LABEL_LEN: usize = 63;
/// RFC 1035 §2.3.4 maximum total domain name wire length.
const MAX_DNS_NAME_LEN: usize = 255;
/// Hard bound on DNS compression pointer hops to prevent malformed pointer loops.
const MAX_DNS_POINTER_HOPS: usize = 16;

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
}

/// Resolve the device LAN IP for `serial` via mDNS: first the OS resolver
/// (`avahi`/`systemd-resolved`/`mDNSResponder`) for `<serial>.local` and
/// `MLM2-<serial>.local` (1.5 s timeout each), then a minimal RFC 6762
/// A-record multicast query (2 s window) when the OS lookup fails.
pub(super) async fn resolve_mdns_device_ip(serial: &str) -> Option<String> {
    if let Some(ip) = os_mdns_lookup(serial).await {
        return Some(ip);
    }

    let fqdns = [format!("{serial}.local."), format!("MLM2-{serial}.local.")];
    mdns_udp_a_query(&fqdns).await.map(|ip| ip.to_string())
}

/// OS mDNS resolution for `<serial>.local:53560` and `MLM2-<serial>.local:53560`;
/// returns the first usable LAN IPv4 answer.
async fn os_mdns_lookup(serial: &str) -> Option<String> {
    let hosts = [
        format!(
            "{serial}.local:{}",
            crate::launch_monitor::mlm2pro::bootstrap::ZMTP_PORT
        ),
        format!(
            "MLM2-{serial}.local:{}",
            crate::launch_monitor::mlm2pro::bootstrap::ZMTP_PORT
        ),
    ];
    for host in hosts {
        let addrs =
            match tokio::time::timeout(Duration::from_millis(1500), lookup_host(&host)).await {
                Ok(Ok(addrs)) => addrs,
                _ => continue,
            };
        for addr in addrs {
            if let IpAddr::V4(v4) = addr.ip() {
                if is_usable_lan_ipv4(v4) {
                    return Some(v4.to_string());
                }
            }
        }
    }
    None
}

/// Encode a minimal RFC 6762 mDNS query: standard header (RD=0), one A
/// question for `fqdn` (QTYPE=1, QCLASS=IN). Returns `None` if `fqdn` is empty,
/// contains an empty label, has any label exceeding 63 octets, or exceeds the
/// 255-octet DNS name limit.
fn build_mdns_a_query(id: u16, fqdn: &str) -> Option<Vec<u8>> {
    let trimmed = fqdn.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return None;
    }

    let mut qname = Vec::with_capacity(trimmed.len() + 2);
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > MAX_DNS_LABEL_LEN {
            return None;
        }
        qname.push(label.len() as u8);
        qname.extend_from_slice(label.as_bytes());
    }
    qname.push(0x00); // root label
    if qname.len() > MAX_DNS_NAME_LEN {
        return None;
    }

    let mut msg = Vec::with_capacity(12 + qname.len() + 4);
    msg.extend_from_slice(&id.to_be_bytes()); // ID
    msg.extend_from_slice(&[0x00, 0x00]); // flags: standard query, RD=0
    msg.extend_from_slice(&[0x00, 0x01]); // QDCOUNT = 1
    msg.extend_from_slice(&[0x00; 6]); // ANCOUNT = NSCOUNT = ARCOUNT = 0
    msg.extend_from_slice(&qname);
    msg.extend_from_slice(&DNS_TYPE_A.to_be_bytes()); // QTYPE = A
    msg.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
    Some(msg)
}

/// Decode a DNS name at `start`, following RFC 1035 §4.1.4 compression pointers
/// with bounds and hop-count checks. Returns `(lowercase_name_without_trailing_dot,
/// next_offset_in_packet)` or `None` on malformed/truncated/looping input.
fn decode_dns_name(buf: &[u8], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    let mut end_pos: Option<usize> = None;
    let mut hops = 0usize;
    let mut wire_len = 0usize;
    let mut labels: Vec<String> = Vec::new();

    loop {
        let len = *buf.get(pos)? as usize;
        if len == 0 {
            let next = end_pos.unwrap_or(pos + 1);
            return Some((labels.join("."), next));
        }
        if len & 0xC0 == 0xC0 {
            let b2 = *buf.get(pos + 1)? as usize;
            let ptr = ((len & 0x3F) << 8) | b2;
            if ptr >= buf.len() || ptr == pos {
                return None;
            }
            hops += 1;
            if hops > MAX_DNS_POINTER_HOPS {
                return None;
            }
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            pos = ptr;
        } else if len & 0xC0 != 0 {
            // Reserved label type bits (0x40 / 0x80) are invalid in standard DNS names.
            return None;
        } else {
            let label_start = pos + 1;
            let label_end = label_start.checked_add(len)?;
            if label_end > buf.len() {
                return None;
            }
            wire_len += 1 + len;
            if wire_len >= MAX_DNS_NAME_LEN {
                return None;
            }
            let label = std::str::from_utf8(&buf[label_start..label_end]).ok()?;
            labels.push(label.to_ascii_lowercase());
            pos = label_end;
        }
    }
}

/// Parse the first usable IPv4 A-record matching one of `expected_fqdns` from
/// an mDNS response packet (`QR == 1`). Rejects queries, malformed compression
/// pointers, unrelated RR owner names, and loopback/unspecified/multicast IPs.
fn parse_mdns_a_response(buf: &[u8], expected_fqdns: &[&str]) -> Option<Ipv4Addr> {
    if buf.len() < 12 {
        return None;
    }
    // Verify QR == 1 (response, not a query).
    if buf[2] & 0x80 == 0 {
        return None;
    }

    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    let nscount = u16::from_be_bytes([buf[8], buf[9]]) as usize;
    let arcount = u16::from_be_bytes([buf[10], buf[11]]) as usize;

    let normalized_expected: Vec<String> = expected_fqdns
        .iter()
        .map(|f| f.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .collect();
    if normalized_expected.is_empty() {
        return None;
    }

    let mut pos = 12usize;
    for _ in 0..qdcount {
        let (_, after_qname) = decode_dns_name(buf, pos)?;
        pos = after_qname.checked_add(4)?;
        if pos > buf.len() {
            return None;
        }
    }

    for _ in 0..(ancount + nscount + arcount) {
        let (owner, after_name) = decode_dns_name(buf, pos)?;
        let rdata = after_name.checked_add(10)?;
        if rdata > buf.len() {
            return None; // TYPE(2) + CLASS(2) + TTL(4) + RDLENGTH(2)
        }
        let rtype = u16::from_be_bytes([buf[after_name], buf[after_name + 1]]);
        let rdlength = u16::from_be_bytes([buf[after_name + 8], buf[after_name + 9]]) as usize;
        let next_pos = rdata.checked_add(rdlength)?;
        if next_pos > buf.len() {
            return None;
        }
        if rtype == DNS_TYPE_A && rdlength == 4 {
            let ip = Ipv4Addr::new(buf[rdata], buf[rdata + 1], buf[rdata + 2], buf[rdata + 3]);
            if is_usable_lan_ipv4(ip) && normalized_expected.iter().any(|exp| exp == &owner) {
                return Some(ip);
            }
        }
        pos = next_pos;
    }
    None
}

/// Send one RFC 6762 A-query per `fqdn` to the mDNS multicast group and
/// return the first matching IPv4 A-record received from port 5353 within 2 s.
async fn mdns_udp_a_query(fqdns: &[String]) -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let _ = socket.set_broadcast(true);

    let id = rand::random::<u16>();
    let mut sent_any = false;
    for fqdn in fqdns {
        if let Some(query) = build_mdns_a_query(id, fqdn) {
            let _ = socket.send_to(&query, MDNS_MULTICAST_ADDR).await;
            sent_any = true;
        }
    }
    if !sent_any {
        return None;
    }

    let expected: Vec<&str> = fqdns.iter().map(String::as_str).collect();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut buf = [0u8; 1500];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                if src.port() != MDNS_PORT {
                    continue;
                }
                if let Some(ip) = parse_mdns_a_response(&buf[..len], &expected) {
                    return Some(ip);
                }
            }
            Ok(Err(_)) | Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPECTED: &[&str] = &["M2P12345678.local.", "MLM2-M2P12345678.local."];

    #[test]
    fn mdns_a_query_encoding_and_label_limits() {
        let q = build_mdns_a_query(0xABCD, "M2P12345678.local.").expect("valid query");
        assert_eq!(&q[0..2], &[0xAB, 0xCD]);
        assert_eq!(&q[2..4], &[0x00, 0x00]);
        assert_eq!(&q[4..6], &[0x00, 0x01]);
        assert_eq!(&q[6..12], &[0x00; 6]);
        assert_eq!(q[12], 11);
        assert_eq!(&q[13..24], b"M2P12345678");
        assert_eq!(q[24], 5);
        assert_eq!(&q[25..30], b"local");
        assert_eq!(q[30], 0x00);
        assert_eq!(&q[31..33], &[0x00, 0x01]);
        assert_eq!(&q[33..35], &[0x00, 0x01]);
        assert_eq!(q.len(), 35);

        let q2 = build_mdns_a_query(0x0001, "MLM2-M2P12345678.local.").expect("valid query");
        assert_eq!(q2[12], 16);
        assert_eq!(&q2[13..29], b"MLM2-M2P12345678");
        assert_eq!(q2.len(), 40);

        // Label length boundary: 63 passes, 64 fails.
        let ok_label = format!("{}.local.", "a".repeat(63));
        assert!(build_mdns_a_query(1, &ok_label).is_some());
        let too_long_label = format!("{}.local.", "a".repeat(64));
        assert!(build_mdns_a_query(1, &too_long_label).is_none());
        assert!(build_mdns_a_query(1, "").is_none());
        assert!(build_mdns_a_query(1, "bad..local.").is_none());
    }

    fn mdns_response_with_pointer_answer(rdata: &[u8]) -> Vec<u8> {
        let mut resp: Vec<u8> = Vec::new();
        resp.extend_from_slice(&[0x12, 0x34]); // ID
        resp.extend_from_slice(&[0x84, 0x00]); // flags: QR=1, AA=1
        resp.extend_from_slice(&[0x00, 0x01]); // QDCOUNT
        resp.extend_from_slice(&[0x00, 0x01]); // ANCOUNT
        resp.extend_from_slice(&[0x00, 0x00]); // NSCOUNT
        resp.extend_from_slice(&[0x00, 0x00]); // ARCOUNT
        resp.push(11);
        resp.extend_from_slice(b"M2P12345678");
        resp.push(5);
        resp.extend_from_slice(b"local");
        resp.push(0x00);
        resp.extend_from_slice(&[0x00, 0x01]); // QTYPE A
        resp.extend_from_slice(&[0x00, 0x01]); // QCLASS IN
                                               // Answer NAME: pointer 0xC00C -> question QNAME at offset 12.
        resp.extend_from_slice(&[0xC0, 0x0C]);
        resp.extend_from_slice(&[0x00, 0x01]); // TYPE A
        resp.extend_from_slice(&[0x80, 0x01]); // CLASS IN | cache-flush
        resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x78]); // TTL 120
        resp.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        resp.extend_from_slice(rdata);
        resp
    }

    #[test]
    fn parse_mdns_a_response_handles_compression_pointer_and_case_folding() {
        let resp = mdns_response_with_pointer_answer(&[192, 168, 50, 7]);
        assert_eq!(
            parse_mdns_a_response(&resp, EXPECTED),
            Some(Ipv4Addr::new(192, 168, 50, 7))
        );
        // Case-insensitive match against expected FQDN.
        assert_eq!(
            parse_mdns_a_response(&resp, &["m2p12345678.LOCAL"]),
            Some(Ipv4Addr::new(192, 168, 50, 7))
        );

        // Prefix label + compression pointer to "local" at offset 24.
        let mut split_ptr: Vec<u8> = Vec::new();
        split_ptr.extend_from_slice(&resp[..35]);
        split_ptr.push(16);
        split_ptr.extend_from_slice(b"MLM2-M2P12345678");
        split_ptr.extend_from_slice(&[0xC0, 24]); // -> "local\0"
        split_ptr.extend_from_slice(&[0x00, 0x01, 0x80, 0x01, 0x00, 0x00, 0x00, 0x78]);
        split_ptr.extend_from_slice(&[0x00, 0x04, 10, 0, 0, 42]);
        assert_eq!(
            parse_mdns_a_response(&split_ptr, EXPECTED),
            Some(Ipv4Addr::new(10, 0, 0, 42))
        );
    }

    #[test]
    fn parse_mdns_a_response_rejects_queries_mismatched_names_bad_ips_and_loops() {
        // QR == 0 (query packet, not a response) -> None.
        let mut query_flags = mdns_response_with_pointer_answer(&[192, 168, 50, 7]);
        query_flags[2] = 0x00;
        assert_eq!(parse_mdns_a_response(&query_flags, EXPECTED), None);

        // Unrelated owner name on the LAN -> None.
        let resp = mdns_response_with_pointer_answer(&[192, 168, 50, 7]);
        assert_eq!(
            parse_mdns_a_response(&resp, &["other-printer.local."]),
            None
        );

        // Loopback, unspecified, and multicast IPs -> None.
        assert_eq!(
            parse_mdns_a_response(
                &mdns_response_with_pointer_answer(&[127, 0, 0, 1]),
                EXPECTED
            ),
            None
        );
        assert_eq!(
            parse_mdns_a_response(&mdns_response_with_pointer_answer(&[0, 0, 0, 0]), EXPECTED),
            None
        );
        assert_eq!(
            parse_mdns_a_response(
                &mdns_response_with_pointer_answer(&[224, 0, 0, 251]),
                EXPECTED
            ),
            None
        );

        // Self-referencing compression pointer loop -> None (must not hang).
        let mut looping = mdns_response_with_pointer_answer(&[192, 168, 50, 7]);
        looping[35] = 0xC0;
        looping[36] = 35;
        assert_eq!(parse_mdns_a_response(&looping, EXPECTED), None);

        // Out-of-bounds compression pointer -> None.
        let mut oob = mdns_response_with_pointer_answer(&[192, 168, 50, 7]);
        oob[35] = 0xC0;
        oob[36] = 0xFF;
        assert_eq!(parse_mdns_a_response(&oob, EXPECTED), None);
    }

    #[test]
    fn parse_mdns_a_response_picks_matching_ipv4_only() {
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(&[0x00, 0x01]); // ID
        buf.extend_from_slice(&[0x84, 0x00]); // QR=1, AA=1
        buf.extend_from_slice(&[0x00, 0x01]); // QDCOUNT
        buf.extend_from_slice(&[0x00, 0x01]); // ANCOUNT (AAAA)
        buf.extend_from_slice(&[0x00, 0x00]); // NSCOUNT
        buf.extend_from_slice(&[0x00, 0x01]); // ARCOUNT (A)
        buf.push(11);
        buf.extend_from_slice(b"M2P12345678");
        buf.push(5);
        buf.extend_from_slice(b"local");
        buf.push(0x00);
        buf.extend_from_slice(&[0x00, 0x01]); // QTYPE A
        buf.extend_from_slice(&[0x00, 0x01]); // QCLASS IN
                                              // AAAA answer (TYPE 28, RDLENGTH 16) — skipped.
        buf.extend_from_slice(&[0xC0, 0x0C]);
        buf.extend_from_slice(&[0x00, 0x1C]);
        buf.extend_from_slice(&[0x00, 0x01]);
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x78]);
        buf.extend_from_slice(&[0x00, 0x10]);
        buf.extend_from_slice(&[0u8; 16]);

        let mut aaaa_only = buf.clone();
        aaaa_only[10..12].copy_from_slice(&[0x00, 0x00]);
        assert_eq!(parse_mdns_a_response(&aaaa_only, EXPECTED), None);

        // Matching A record in the additional section.
        buf.extend_from_slice(&[0xC0, 0x0C]);
        buf.extend_from_slice(&[0x00, 0x01]); // TYPE A
        buf.extend_from_slice(&[0x00, 0x01]); // CLASS IN
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x78]);
        buf.extend_from_slice(&[0x00, 0x04]);
        buf.extend_from_slice(&[192, 168, 50, 99]);
        assert_eq!(
            parse_mdns_a_response(&buf, EXPECTED),
            Some(Ipv4Addr::new(192, 168, 50, 99))
        );

        // Truncated header / truncated RDATA / empty records -> None.
        assert_eq!(parse_mdns_a_response(&[0x00; 11], EXPECTED), None);
        let mut truncated = mdns_response_with_pointer_answer(&[192, 168, 50, 7]);
        truncated.truncate(truncated.len() - 2);
        assert_eq!(parse_mdns_a_response(&truncated, EXPECTED), None);
        let empty = [
            0x00, 0x01, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(parse_mdns_a_response(&empty, EXPECTED), None);
    }
}
