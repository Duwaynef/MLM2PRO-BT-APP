//! Shared RFC 6762 mDNS wire encoder/decoder and bounded multicast UDP query
//! helper used by both `v3::wifi_dns` (PTR -> SRV -> A service browse) and
//! `mlm2pro::native_ble::mdns` (A-record LAN IP recovery).

use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::UdpSocket;

/// RFC 6762 mDNS multicast group (port 5353).
pub const MDNS_MULTICAST_ADDR: &str = "224.0.0.251:5353";
/// Standard mDNS port; responses from the multicast group must come from it.
pub const MDNS_PORT: u16 = 5353;
/// DNS record types used by the MLM mDNS helpers.
pub const TYPE_A: u16 = 1;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_SRV: u16 = 33;
/// RFC 1035 §2.3.4 limits.
pub const MAX_DNS_LABEL_LEN: usize = 63;
pub const MAX_DNS_NAME_LEN: usize = 255;
/// Hard bound on DNS compression pointer hops to prevent malformed pointer loops.
pub const MAX_DNS_POINTER_HOPS: usize = 16;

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

/// Behavioural differences kept explicit between the two callers of
/// [`decode_name_with`] / [`parse_records_with`].
#[derive(Debug, Clone, Copy)]
pub struct DecodeOptions {
    /// Append a trailing `.` to decoded names (`v3::wifi_dns` expects it;
    /// `mlm2pro::native_ble::mdns` compares without it).
    pub trailing_dot: bool,
    /// Return `None` for the empty root name (`v3::wifi_dns` rejects it;
    /// `mlm2pro::native_ble::mdns` returns `""`).
    pub reject_empty: bool,
    /// Enforce `wire_len < MAX_DNS_NAME_LEN` while decoding labels
    /// (`mlm2pro::native_ble::mdns` enforces it; `v3::wifi_dns` does not).
    pub enforce_name_len: bool,
}

/// Encode a DNS query name: length-prefixed labels, ending at the root.
///
/// When `check_wire_len` is `true`, the encoded wire length (including length
/// octets and the trailing root `0x00`) must be `<= MAX_DNS_NAME_LEN`; when
/// `false`, the trimmed string length is checked against `MAX_DNS_NAME_LEN`
/// (preserving the original `v3::wifi_dns` check).
pub fn encode_name_with_limit(name: &str, check_wire_len: bool) -> Option<Vec<u8>> {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() || (!check_wire_len && trimmed.len() > MAX_DNS_NAME_LEN) {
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
    out.push(0x00);
    if check_wire_len && out.len() > MAX_DNS_NAME_LEN {
        return None;
    }
    Some(out)
}

/// Encode a DNS query name using the `v3::wifi_dns` trimmed-length check.
/// Only the `v3::wifi_dns` tests build their packets with it.
#[cfg(test)]
pub fn encode_name(name: &str) -> Option<Vec<u8>> {
    encode_name_with_limit(name, false)
}

/// Build a standard DNS query packet (RD=0) with one IN question.
pub fn build_query(id: u16, name: &str, qtype: u16, check_wire_len: bool) -> Option<Vec<u8>> {
    let qname = encode_name_with_limit(name, check_wire_len)?;
    let mut out = Vec::with_capacity(12 + qname.len() + 4);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]); // flags: standard query, RD=0
    out.extend_from_slice(&[0x00, 0x01]); // QDCOUNT = 1
    out.extend_from_slice(&[0x00; 6]); // ANCOUNT = NSCOUNT = ARCOUNT = 0
    out.extend_from_slice(&qname);
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
    Some(out)
}

/// Decode one DNS name starting at `start`, following RFC 1035 §4.1.4
/// compression pointers with bounds and hop-count checks.
pub fn decode_name_with(buf: &[u8], start: usize, opts: DecodeOptions) -> Option<(String, usize)> {
    let mut pos = start;
    let mut end_pos: Option<usize> = None;
    let mut hops = 0usize;
    let mut wire_len = 0usize;
    let mut labels: Vec<String> = Vec::new();

    loop {
        let len = usize::from(*buf.get(pos)?);
        if len == 0 {
            let next = end_pos.unwrap_or(pos + 1);
            if opts.reject_empty && labels.is_empty() {
                return None;
            }
            let name = if opts.trailing_dot {
                format!("{}.", labels.join("."))
            } else {
                labels.join(".")
            };
            return Some((name, next));
        }
        if len & 0xC0 == 0xC0 {
            let b2 = usize::from(*buf.get(pos + 1)?);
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
            continue;
        }
        if len & 0xC0 != 0 {
            // Reserved label type bits (0x40 / 0x80) are invalid in standard DNS names.
            return None;
        }
        let label_start = pos + 1;
        let label_end = label_start.checked_add(len)?;
        if len > MAX_DNS_LABEL_LEN || label_end > buf.len() {
            return None;
        }
        if opts.enforce_name_len {
            wire_len += 1 + len;
            if wire_len >= MAX_DNS_NAME_LEN {
                return None;
            }
        }
        let label = std::str::from_utf8(&buf[label_start..label_end]).ok()?;
        labels.push(label.to_ascii_lowercase());
        pos = label_end;
    }
}

/// Decode every resource record of a response packet (answer, authority, and
/// additional sections). Malformed headers/questions yield nothing; a malformed
/// trailing record stops decoding and returns the records decoded so far.
pub fn parse_records_with(buf: &[u8], opts: DecodeOptions) -> Vec<Record> {
    if buf.len() < 12 || buf[2] & 0x80 == 0 {
        return Vec::new(); // Not a response.
    }
    let counts = |a: usize, b: usize| u16::from_be_bytes([buf[a], buf[b]]) as usize;
    let qdcount = counts(4, 5);
    let total = counts(6, 7) + counts(8, 9) + counts(10, 11);
    let mut pos = 12usize;
    let mut records = Vec::new();
    for _ in 0..qdcount {
        let (_, after) = match decode_name_with(buf, pos, opts) {
            Some(pair) => pair,
            None => return Vec::new(),
        };
        pos = match after.checked_add(4) {
            Some(next) if next <= buf.len() => next,
            _ => return Vec::new(),
        };
    }
    for _ in 0..total {
        let (owner, after) = match decode_name_with(buf, pos, opts) {
            Some(pair) => pair,
            None => break,
        };
        let rdata_start = match after.checked_add(10) {
            Some(start) if start <= buf.len() => start,
            _ => break,
        };
        let rtype = u16::from_be_bytes([buf[after], buf[after + 1]]);
        let rdlength = u16::from_be_bytes([buf[after + 8], buf[after + 9]]) as usize;
        let next_pos = match rdata_start.checked_add(rdlength) {
            Some(end) if end <= buf.len() => end,
            _ => break,
        };
        let target = if rtype == TYPE_SRV && rdlength >= 7 {
            decode_name_with(buf, rdata_start + 6, opts)
                .map(|(name, _)| name)
                .filter(|name| name != "." && !name.is_empty())
        } else {
            None
        };
        records.push(Record {
            owner,
            rtype,
            rdata: buf[rdata_start..next_pos].to_vec(),
            target,
        });
        pos = next_pos;
    }
    records
}

/// Extract an IPv4 address from a 4-byte A-record payload.
pub fn a_record(rdata: &[u8]) -> Option<Ipv4Addr> {
    if rdata.len() != 4 {
        return None;
    }
    Some(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]))
}

/// Filter out loopback, unspecified, multicast, and optionally link-local IPv4
/// addresses (`v3::wifi_dns` rejects link-local; `mlm2pro::native_ble::mdns`
/// keeps it).
pub fn is_usable_ipv4(ip: Ipv4Addr, reject_link_local: bool) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !(reject_link_local && ip.is_link_local())
}

/// Send `queries` to [`MDNS_MULTICAST_ADDR`] and listen for `window` using a
/// receive buffer of `buf_size` bytes. Responses not coming from [`MDNS_PORT`]
/// are ignored; `on_packet` returns `Some(T)` as soon as a match is found.
pub async fn query_multicast<T, F>(
    queries: &[Vec<u8>],
    window: Duration,
    buf_size: usize,
    mut on_packet: F,
) -> Option<T>
where
    F: FnMut(&[u8]) -> Option<T>,
{
    if queries.is_empty() {
        return None;
    }
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let _ = socket.set_broadcast(true);
    for query in queries {
        let _ = socket.send_to(query, MDNS_MULTICAST_ADDR).await;
    }
    let deadline = tokio::time::Instant::now() + window;
    let mut buf = vec![0u8; buf_size];
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                if src.port() != MDNS_PORT {
                    continue;
                }
                if let Some(hit) = on_packet(&buf[..len]) {
                    return Some(hit);
                }
            }
            Ok(Err(_)) | Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_loops_are_bounded() {
        // A name pointing at itself.
        let buf = [0xC0, 0x00];
        let opts = DecodeOptions {
            trailing_dot: true,
            reject_empty: true,
            enforce_name_len: false,
        };
        assert!(decode_name_with(&buf, 0, opts).is_none());
    }
}
