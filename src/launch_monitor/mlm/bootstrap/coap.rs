//! Device-side CoAP (RFC 7252 subset) bootstrap over UDP `:5683` (`/cert` and `/dh`).

use std::time::Duration;

use super::{BootstrapError, Result};

/// Device CoAP port.
pub const COAP_PORT: u16 = 5683;

/// Maximum number of `/cert` + `/dh` upload attempts before giving up.
const COAP_UPLOAD_MAX_ATTEMPTS: usize = 10;

/// Pause between failed upload attempts.
const COAP_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Pause after a successful upload so the device can settle.
const COAP_POST_SUCCESS_SETTLE: Duration = Duration::from_secs(1);

/// Per-attempt UDP reply timeout.
///
/// The device contract is a 15 s socket timeout: slow but valid
/// replies on lossy Wi-Fi must not be cut short.
///
/// With 10 attempts this makes the full ladder last ~160 s against a peer that
/// never answers. The 60 s handover budget is real
/// (`01-constants-and-schemas.md` §8), but the ladder is not part of it: it
/// belongs to the later handshake repair step. Callers on a
/// connect path must therefore bound the ladder themselves rather than shorten
/// this window (see `native_ble/handover.rs`).
const COAP_TIMEOUT: Duration = Duration::from_secs(15);
const COAP_MAX_RESPONSE: usize = 2048;

/// Build a CON POST request carrying a single `Uri-Path` option and a payload.
///
/// Validates that `path` is 1..=12 bytes with no `'/'` (single-nibble option
/// delta `11`, length `0..=12`).
fn encode_coap_post(path: &str, payload: &str, msg_id: u16) -> Result<Vec<u8>> {
    if path.is_empty() || path.len() > 12 || path.contains('/') {
        return Err(BootstrapError::InvalidArgument(format!(
            "coap path must be 1..=12 bytes without '/': len={}",
            path.len()
        )));
    }

    let path_len = path.len();
    let mut out = Vec::with_capacity(6 + path_len + payload.len());

    out.push(0x40); // ver 1, CON, TKL = 0
    out.push(0x02); // POST
    out.extend_from_slice(&msg_id.to_be_bytes());

    out.push(0xB0 | (path_len as u8)); // delta 11 (Uri-Path), length = path_len
    out.extend_from_slice(path.as_bytes());

    out.push(0xFF); // marker
    out.extend_from_slice(payload.as_bytes());

    Ok(out)
}

/// Locate the payload of a CoAP datagram (RFC 7252 §3): skip the 4-byte header
/// and token, walk the options, and return the bytes after the `0xFF` payload
/// marker — or an empty slice when the datagram carries no marker.
///
/// Validates version 1, `tkl <= 8` fitting inside the datagram, and the option
/// walking rules, including the 13/14 nibble extended delta/length encodings
/// (nibble 15 is only legal as the `0xFF` payload marker). Returns `None` for
/// truncated packets, out-of-range token lengths, and options that run past
/// the end of the datagram. Message type and code are deliberately NOT
/// inspected, so this also locates the payload of request datagrams.
fn coap_payload_slice(packet: &[u8]) -> Option<&[u8]> {
    if packet.len() < 4 {
        return None;
    }

    // CoAP version must be 1 (top two bits of the first octet).
    if (packet[0] >> 6) != 1 {
        return None;
    }

    let tkl = (packet[0] & 0x0F) as usize;
    if tkl > 8 || 4 + tkl > packet.len() {
        return None;
    }

    let mut i = 4 + tkl;
    while i < packet.len() {
        if packet[i] == 0xFF {
            return Some(&packet[i + 1..]);
        }

        let delta_nib = packet[i] >> 4;
        let len_nib = packet[i] & 0x0F;
        i += 1;

        if delta_nib == 15 || len_nib == 15 {
            return None;
        }

        // Extended delta nibbles (RFC 7252 3.1).
        match delta_nib {
            13 => {
                if i + 1 > packet.len() {
                    return None;
                }
                i += 1;
            }
            14 => {
                if i + 2 > packet.len() {
                    return None;
                }
                i += 2;
            }
            _ => {}
        }

        // Option length (possibly extended by one or two further bytes).
        let opt_len = match len_nib {
            0..=12 => len_nib as usize,
            13 => {
                let ext = *packet.get(i)? as usize;
                i += 1;
                13 + ext
            }
            14 => {
                let hi = *packet.get(i)? as usize;
                let lo = *packet.get(i + 1)? as usize;
                i += 2;
                269 + ((hi << 8) | lo)
            }
            _ => return None,
        };

        i = i.checked_add(opt_len)?;
        if i > packet.len() {
            return None;
        }
    }

    // No payload marker: the datagram carries an empty body.
    Some(&[])
}

/// Extract the payload of a CoAP response (everything after the `0xFF` marker).
///
/// Strictly validates the RFC 7252 response header: version 1, non-RST message
/// type (`type != 3`), token length `0..=8` fitting inside the datagram, and a
/// `2.xx` Success response code (`0.xx` requests and `4.xx`/`5.xx` errors are
/// rejected). Implements the option walking rules, including the 13/14 nibble
/// extended delta/length encodings (nibble 15 is only legal as the `0xFF`
/// payload marker).
///
/// Returns `None` for truncated packets, RST packets, packets whose token
/// length is out of range, options that run past the end of the datagram, or
/// payloads that are not valid UTF-8. A `2.xx` response *without* a payload
/// marker yields `Some(String::new())`.
fn decode_coap_payload(packet: &[u8]) -> Option<String> {
    if packet.len() < 4 {
        return None;
    }

    // CoAP version must be 1 (top two bits of the first octet).
    if (packet[0] >> 6) != 1 {
        return None;
    }

    // Reject CoAP RST (type == 3, bits 5..=4).
    if ((packet[0] >> 4) & 0x03) == 3 {
        return None;
    }

    // Response code class must be 2 (2.xx Success); reject 0.xx requests and
    // 4.xx / 5.xx errors.
    if (packet[1] >> 5) != 2 {
        return None;
    }

    // Token bounds and option walking are delegated to the shared locator.
    std::str::from_utf8(coap_payload_slice(packet)?)
        .ok()
        .map(str::to_owned)
}

/// Random, non-zero CoAP message id.
fn random_u16() -> u16 {
    let v = rand::random::<u16>();
    if v == 0 {
        1
    } else {
        v
    }
}

/// Send one CON POST against `dest` (`ip:port`) and wait until `COAP_TIMEOUT`
/// for a matching `msg_id` reply from that connected peer.
async fn coap_request_to(dest: &str, path: &str, payload: &str) -> Result<String> {
    let msg_id = random_u16();
    let packet = encode_coap_post(path, payload, msg_id)?;

    let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    // Connect the UDP socket to `dest` so the kernel filters out stray
    // datagrams from unrelated peers.
    socket.connect(dest).await?;
    socket.send(&packet).await?;

    let deadline = tokio::time::Instant::now() + COAP_TIMEOUT;
    let mut buf = [0u8; COAP_MAX_RESPONSE];

    loop {
        let n = match tokio::time::timeout_at(deadline, socket.recv(&mut buf)).await {
            Ok(res) => res?,
            Err(_) => return Err(BootstrapError::Timeout),
        };
        let resp = &buf[..n];
        if resp.len() < 4 {
            continue;
        }
        let echoed = u16::from_be_bytes([resp[2], resp[3]]);
        if echoed != msg_id {
            // Ignore stale/reordered datagrams for other message ids.
            continue;
        }

        return decode_coap_payload(resp)
            .ok_or_else(|| BootstrapError::UnexpectedResponse(format!("coap /{path}")));
    }
}

async fn send_coap_cert_to(dest: &str, peer_id: &str) -> Result<String> {
    if peer_id.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument("partner id".to_string()));
    }
    let payload = format!("partner;{peer_id}");
    coap_request_to(dest, "cert", &payload).await
}

async fn send_coap_dh_to(
    dest: &str,
    client_public_key: &str,
    exchange_blob: &str,
    peer_id: &str,
) -> Result<bool> {
    if client_public_key.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument(
            "client public key".to_string(),
        ));
    }
    if exchange_blob.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument("dh data".to_string()));
    }
    if peer_id.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument("partner id".to_string()));
    }

    let payload = format!("{client_public_key};{exchange_blob};{peer_id}");
    let resp = coap_request_to(dest, "dh", &payload).await?;

    Ok(resp.trim() == "ok")
}

/// Upload the device `/cert` + `/dh` exchange with retries.
///
/// Runs up to [`COAP_UPLOAD_MAX_ATTEMPTS`] attempts of `POST /cert` followed
/// by `POST /dh`; on success sleeps [`COAP_POST_SUCCESS_SETTLE`] and returns
/// `Ok(true)`, otherwise sleeps [`COAP_RETRY_DELAY`] between attempts and
/// returns `Ok(false)` once the budget is exhausted. Non-retryable
/// [`BootstrapError::InvalidArgument`] and [`BootstrapError::Scramble`] errors fail
/// immediately. `comm_seed` is used as the CoAP `<client_public_key>` field of
/// the `/dh` payload. `port` is [`COAP_PORT`] outside tests.
pub async fn upload_exchange_blob(
    ip: &str,
    port: u16,
    comm_seed: &str,
    exchange_blob: &str,
    peer_id: &str,
) -> Result<bool> {
    upload_dh_data_to_dest(
        &format!("{ip}:{port}"),
        comm_seed,
        exchange_blob,
        peer_id,
        COAP_UPLOAD_MAX_ATTEMPTS,
        COAP_RETRY_DELAY,
        COAP_POST_SUCCESS_SETTLE,
    )
    .await
}

/// The MLM2XPRO's `/cert` + `/dh` attempt limits: 5 attempts,
/// 8 s for one whole attempt, 1 s between attempts and 1 s after a success.
/// The MLM2PRO keeps its own constants above, untouched.
pub const XPRO_COAP_MAX_ATTEMPTS: usize = 5;
pub const XPRO_COAP_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);
pub const XPRO_COAP_RETRY_DELAY: Duration = Duration::from_secs(1);
pub const XPRO_COAP_POST_SUCCESS_SETTLE: Duration = Duration::from_secs(1);

/// The longest the XPRO ladder can run against a peer that never answers:
/// every attempt hits its timeout, with the delay between attempts and the
/// settle after a late success. Callers bound the ladder above this.
pub const XPRO_COAP_LADDER_MAX: Duration = Duration::from_secs(
    XPRO_COAP_ATTEMPT_TIMEOUT.as_secs() * XPRO_COAP_MAX_ATTEMPTS as u64
        + XPRO_COAP_RETRY_DELAY.as_secs() * (XPRO_COAP_MAX_ATTEMPTS as u64 - 1)
        + XPRO_COAP_POST_SUCCESS_SETTLE.as_secs(),
);

/// The MLM2XPRO's upload: [`upload_exchange_blob`] under the XPRO limits.
pub async fn upload_exchange_blob_xpro(
    ip: &str,
    port: u16,
    comm_seed: &str,
    exchange_blob: &str,
    peer_id: &str,
    on_attempt: &(dyn Fn(&str) + Sync),
) -> Result<bool> {
    upload_dh_data_limited(
        &format!("{ip}:{port}"),
        comm_seed,
        exchange_blob,
        peer_id,
        XPRO_COAP_MAX_ATTEMPTS,
        Some(XPRO_COAP_ATTEMPT_TIMEOUT),
        XPRO_COAP_RETRY_DELAY,
        XPRO_COAP_POST_SUCCESS_SETTLE,
        on_attempt,
    )
    .await
}

async fn upload_dh_data_to_dest(
    dest: &str,
    comm_seed: &str,
    exchange_blob: &str,
    peer_id: &str,
    max_attempts: usize,
    retry_delay: Duration,
    settle_delay: Duration,
) -> Result<bool> {
    upload_dh_data_limited(
        dest,
        comm_seed,
        exchange_blob,
        peer_id,
        max_attempts,
        None,
        retry_delay,
        settle_delay,
        &|_| {},
    )
    .await
}

/// A short, secret-free description of a failed request.
fn outcome_text(error: &BootstrapError) -> String {
    match error {
        BootstrapError::Timeout => "no reply (timeout)".to_string(),
        BootstrapError::UnexpectedResponse(what) => format!("unexpected reply ({what})"),
        BootstrapError::InvalidArgument(what) => format!("invalid {what}"),
        other => format!("failed: {other}"),
    }
}

/// The shared ladder. `attempt_timeout` bounds one whole `/cert` + `/dh`
/// attempt (`None`: only the per-request [`COAP_TIMEOUT`] applies, the
/// MLM2PRO's behaviour); an attempt that runs out counts as failed.
#[allow(clippy::too_many_arguments)]
async fn upload_dh_data_limited(
    dest: &str,
    comm_seed: &str,
    exchange_blob: &str,
    peer_id: &str,
    max_attempts: usize,
    attempt_timeout: Option<Duration>,
    retry_delay: Duration,
    settle_delay: Duration,
    on_attempt: &(dyn Fn(&str) + Sync),
) -> Result<bool> {
    if comm_seed.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument(
            "client public key".to_string(),
        ));
    }
    if exchange_blob.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument("dh data".to_string()));
    }
    if peer_id.trim().is_empty() {
        return Err(BootstrapError::InvalidArgument("partner id".to_string()));
    }

    for attempt in 0..max_attempts {
        if attempt > 0 {
            tokio::time::sleep(retry_delay).await;
        }

        let n = attempt + 1;
        // Only the outcome of each request is reported: never a key, the
        // exchange blob or the partner id.
        let one_attempt = async {
            let cert = send_coap_cert_to(dest, peer_id).await;
            match &cert {
                Ok(reply) => on_attempt(&format!(
                    "attempt {n}/{max_attempts} /cert: answered ({} chars)",
                    reply.len()
                )),
                Err(e) => on_attempt(&format!(
                    "attempt {n}/{max_attempts} /cert: {}",
                    outcome_text(e)
                )),
            }
            cert?;
            let dh = send_coap_dh_to(dest, comm_seed, exchange_blob, peer_id).await;
            match &dh {
                Ok(true) => on_attempt(&format!("attempt {n}/{max_attempts} /dh: reply ok")),
                Ok(false) => on_attempt(&format!(
                    "attempt {n}/{max_attempts} /dh: reply was not \"ok\""
                )),
                Err(e) => on_attempt(&format!(
                    "attempt {n}/{max_attempts} /dh: {}",
                    outcome_text(e)
                )),
            }
            dh
        };
        let outcome = match attempt_timeout {
            Some(limit) => tokio::time::timeout(limit, one_attempt)
                .await
                .unwrap_or(Err(BootstrapError::Timeout)),
            None => one_attempt.await,
        };
        if matches!(outcome, Err(BootstrapError::Timeout)) {
            on_attempt(&format!("attempt {n}/{max_attempts}: timed out"));
        }
        match outcome {
            Ok(true) => {
                tokio::time::sleep(settle_delay).await;
                return Ok(true);
            }
            Ok(false) => {}
            Err(e @ (BootstrapError::InvalidArgument(_) | BootstrapError::Scramble(_))) => {
                return Err(e)
            }
            Err(_) => {}
        }
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coap_post_roundtrip_encoding() {
        let packet = encode_coap_post("cert", "partner;test", 0x1234).unwrap();

        assert_eq!(packet[0], 0x40, "ver 1 / CON / TKL 0");
        assert_eq!(packet[1], 0x02, "POST code");
        assert_eq!(&packet[2..4], &[0x12, 0x34], "big endian message id");
        assert_eq!(packet[4], 0xB4, "Uri-Path option header");
        assert_eq!(&packet[5..9], b"cert", "uri path");
        assert_eq!(packet[9], 0xFF, "payload marker");
        assert_eq!(&packet[10..], b"partner;test", "payload");

        let mut resp = vec![0x60, 0x45, 0x12, 0x34, 0xFF]; // ver 1 / ACK / 2.05 / msgid / marker
        resp.extend_from_slice(b"partner;test");
        assert_eq!(
            decode_coap_payload(&resp).as_deref(),
            Some("partner;test"),
            "2.05 payload decode"
        );

        // A request packet (0.xx code) is not a valid response.
        assert_eq!(decode_coap_payload(&packet), None);
    }

    #[test]
    fn encode_coap_post_rejects_invalid_paths() {
        assert!(matches!(
            encode_coap_post("", "body", 1),
            Err(BootstrapError::InvalidArgument(_))
        ));
        assert!(matches!(
            encode_coap_post("thirteenchars", "body", 1),
            Err(BootstrapError::InvalidArgument(_))
        ));
        assert!(matches!(
            encode_coap_post("a/b", "body", 1),
            Err(BootstrapError::InvalidArgument(_))
        ));
        assert!(encode_coap_post("twelvecharss", "body", 1).is_ok());
    }

    #[test]
    fn decode_coap_payload_rejects_garbage() {
        assert_eq!(decode_coap_payload(&[]), None);
        assert_eq!(decode_coap_payload(&[0x40, 0x02]), None);
        // 2.05 with a truncated Uri-Path option (claims 4 bytes, has none).
        assert_eq!(decode_coap_payload(&[0x60, 0x45, 0x00, 0x01, 0xB4]), None);
        // 2.05 without any options or payload marker -> empty success body.
        assert_eq!(
            decode_coap_payload(&[0x60, 0x45, 0x00, 0x01]).as_deref(),
            Some("")
        );
    }

    #[test]
    fn decode_coap_payload_rejects_error_status_codes_and_rst() {
        // 4.00 Bad Request
        assert_eq!(decode_coap_payload(&[0x60, 0x80, 0x00, 0x01]), None);
        // 4.04 Not Found
        assert_eq!(decode_coap_payload(&[0x60, 0x84, 0x00, 0x01]), None);
        // 5.00 Internal Server Error
        assert_eq!(decode_coap_payload(&[0x60, 0xA0, 0x00, 0x01]), None);
        // 0.00 request class
        assert_eq!(decode_coap_payload(&[0x40, 0x00, 0x00, 0x01]), None);
        // CoAP RST (ver=1, type=3 -> 0x70) even with 2.05 code
        assert_eq!(decode_coap_payload(&[0x70, 0x45, 0x00, 0x01]), None);
        assert_eq!(decode_coap_payload(&[0x70, 0x00, 0x00, 0x01]), None);
        // CoAP version != 1
        assert_eq!(decode_coap_payload(&[0x00, 0x45, 0x00, 0x01]), None);
        assert_eq!(decode_coap_payload(&[0xC0, 0x45, 0x00, 0x01]), None);
        // Token length 9 (> 8)
        assert_eq!(decode_coap_payload(&[0x69, 0x45, 0x00, 0x01]), None);

        // 2.04 Changed (no payload marker) -> empty success
        assert_eq!(
            decode_coap_payload(&[0x60, 0x41, 0x00, 0x01]).as_deref(),
            Some("")
        );
        // 2.05 Content with payload marker -> payload
        assert_eq!(
            decode_coap_payload(&[0x60, 0x45, 0x00, 0x01, 0xFF, b'o', b'k']).as_deref(),
            Some("ok")
        );
    }

    /// A random message id may contain `0xFF` bytes; a naive scan for the
    /// payload marker would stop inside the header. The locator must skip the
    /// header and walk the options instead.
    #[test]
    fn coap_payload_slice_ignores_0xff_bytes_in_message_id() {
        for msg_id in [0xFF76u16, 0x76FF, 0xFFFF] {
            let packet = encode_coap_post("cert", "partner;test", msg_id).unwrap();
            assert_eq!(
                coap_payload_slice(&packet),
                Some(&b"partner;test"[..]),
                "message id {msg_id:#06x}"
            );
        }
    }

    #[tokio::test]
    async fn coap_dh_retry_helper_succeeds_after_failures_and_passes_partner_id() {
        // Mock device: attempt 1 -> 4.00, attempt 2 -> 5.00, attempt 3 ->
        // stray mismatched msg_id followed by 2.04 (cert) then 2.05 "ok" (dh).
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let mut count = 0u32;
            while count < 4 {
                let (n, peer) = sock.recv_from(&mut buf).await.unwrap();
                count += 1;
                let echo = [buf[2], buf[3]];
                if count <= 3 {
                    // Verify /cert carries the caller's peer_id, not a hardcoded one.
                    let payload = coap_payload_slice(&buf[..n]).expect("valid CoAP request");
                    assert_eq!(payload, &b"partner;custom-partner"[..]);
                }
                if count == 3 {
                    // Send a stale mismatched msg_id first; client must ignore it.
                    let wrong_id = u16::from_be_bytes(echo).wrapping_add(1).to_be_bytes();
                    let stale = [0x60, 0xA0, wrong_id[0], wrong_id[1]];
                    sock.send_to(&stale, peer).await.unwrap();
                }
                let resp = match count {
                    1 => vec![0x60, 0x80, echo[0], echo[1]], // 4.00
                    2 => vec![0x60, 0xA0, echo[0], echo[1]], // 5.00
                    3 => vec![0x60, 0x41, echo[0], echo[1]], // 2.04 cert
                    _ => {
                        let mut r = vec![0x60, 0x45, echo[0], echo[1], 0xFF]; // 2.05 + "ok"
                        r.extend_from_slice(b"ok");
                        r
                    }
                };
                sock.send_to(&resp, peer).await.unwrap();
            }
        });

        let ok = upload_dh_data_to_dest(
            &addr.to_string(),
            "comm-key",
            "dh-data",
            "custom-partner",
            10,
            Duration::ZERO,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(ok, "retry loop must succeed on attempt 3");
        server.await.unwrap();

        // Exhaustion: an always-5.00 peer must yield Ok(false) after the
        // configured attempt budget.
        let sock2 = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr2 = sock2.local_addr().unwrap();
        let server2 = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            for _ in 0..2 {
                let (_, peer) = sock2.recv_from(&mut buf).await.unwrap();
                let resp = [0x60, 0xA0, buf[2], buf[3]]; // 5.00
                sock2.send_to(&resp, peer).await.unwrap();
            }
        });

        let ok = upload_dh_data_to_dest(
            &addr2.to_string(),
            "comm-key",
            "dh-data",
            "custom-partner",
            2,
            Duration::ZERO,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(!ok, "exhausted retry budget must report false");
        server2.await.unwrap();
    }

    #[tokio::test]
    async fn coap_upload_short_circuits_on_invalid_argument() {
        let res = upload_dh_data_to_dest(
            "127.0.0.1:1",
            "",
            "dh-data",
            "partner-id",
            10,
            Duration::from_secs(60),
            Duration::ZERO,
        )
        .await;
        assert!(matches!(res, Err(BootstrapError::InvalidArgument(_))));

        let res = upload_dh_data_to_dest(
            "127.0.0.1:1",
            "comm-key",
            "dh-data",
            "  ",
            10,
            Duration::from_secs(60),
            Duration::ZERO,
        )
        .await;
        assert!(matches!(res, Err(BootstrapError::InvalidArgument(_))));
    }

    #[test]
    fn random_u16_is_never_zero() {
        for _ in 0..64 {
            assert_ne!(random_u16(), 0);
        }
    }

    /// DEF-01 regression: the per-attempt CoAP reply window must match the
    /// device contract of 15 s.
    /// A prior hardening pass cut this to 2.5 s, failing slow-but-valid replies
    /// on lossy Wi-Fi.
    #[test]
    fn coap_timeout_matches_the_15s_contract() {
        assert_eq!(
            COAP_TIMEOUT,
            Duration::from_secs(15),
            "COAP_TIMEOUT must be 15 s (01-constants-and-schemas.md §8)"
        );
    }

    /// DEF-01: the retry ladder must match the protocol's DH upload repair
    /// loop exactly — up to 10 attempts, 1 s pause after each failure, and 1 s
    /// settle after success (`02-prereqs-ble-and-wifi-join.md` §3 CoAP repair,
    /// `03-lan-curvezmq-and-auth.md` §2.4, `01-constants-and-schemas.md` §8).
    #[test]
    fn coap_retry_contract_matches_the_dh_upload_loop() {
        assert_eq!(
            COAP_UPLOAD_MAX_ATTEMPTS, 10,
            "DH upload runs attempt = 1..10 (03-lan-curvezmq-and-auth.md 2.4)"
        );
        assert_eq!(
            COAP_RETRY_DELAY,
            Duration::from_secs(1),
            "1 s pause after each failed attempt"
        );
        assert_eq!(
            COAP_POST_SUCCESS_SETTLE,
            Duration::from_secs(1),
            "1 s settle after a successful upload"
        );
    }

    /// The MLM2XPRO's own limits: 5 attempts, 8 s per attempt, 1 s
    /// delays; the MLM2PRO's 10 x 15 s constants stay as they were.
    #[test]
    fn xpro_coap_limits_are_5_attempts_8s_1s_and_leave_the_pro_alone() {
        assert_eq!(XPRO_COAP_MAX_ATTEMPTS, 5);
        assert_eq!(XPRO_COAP_ATTEMPT_TIMEOUT, Duration::from_secs(8));
        assert_eq!(XPRO_COAP_RETRY_DELAY, Duration::from_secs(1));
        assert_eq!(XPRO_COAP_POST_SUCCESS_SETTLE, Duration::from_secs(1));
        assert_eq!(XPRO_COAP_LADDER_MAX, Duration::from_secs(45));
        assert_eq!(COAP_UPLOAD_MAX_ATTEMPTS, 10);
        assert_eq!(COAP_TIMEOUT, Duration::from_secs(15));
    }

    /// An XPRO attempt that gets no answer in its window counts as failed,
    /// and the ladder ends after the attempt budget with `Ok(false)`.
    #[tokio::test]
    async fn xpro_attempt_timeout_fails_the_attempt_and_the_ladder_ends() {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let mut seen = 0;
            // Never answers; counts the /cert requests the ladder sends.
            while let Ok(Ok(_)) =
                tokio::time::timeout(Duration::from_millis(600), sock.recv_from(&mut buf)).await
            {
                seen += 1;
            }
            seen
        });
        let started = std::time::Instant::now();
        let ok = upload_dh_data_limited(
            &addr.to_string(),
            "comm-key",
            "dh-data",
            "partner",
            3,
            Some(Duration::from_millis(80)),
            Duration::ZERO,
            Duration::ZERO,
            &|_| {},
        )
        .await
        .unwrap();
        assert!(!ok);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the attempt window bounds each try"
        );
        assert_eq!(server.await.unwrap(), 3, "one /cert per attempt");
    }

    /// Parse a CoAP datagram header the way a real stack does (RFC 7252 §3):
    /// version (top 2 bits), type (bits 5..=4), TKL (low 4 bits), code,
    /// big-endian MID, and the token bytes. Returns `None` for truncated
    /// datagrams. Test helper so the mock device echoes the REAL MID/token
    /// instead of asserting fragile hardcoded option byte offsets.
    fn parse_coap_header(packet: &[u8]) -> Option<(u8, u8, u8, u8, u16, Vec<u8>)> {
        if packet.len() < 4 {
            return None;
        }
        let version = packet[0] >> 6;
        let msg_type = (packet[0] >> 4) & 0x03;
        let tkl = (packet[0] & 0x0F) as usize;
        if packet.len() < 4 + tkl {
            return None;
        }
        let code = packet[1];
        let mid = u16::from_be_bytes([packet[2], packet[3]]);
        let token = packet[4..4 + tkl].to_vec();
        Some((version, msg_type, tkl as u8, code, mid, token))
    }

    /// DEF-01 regression: a device that answers a CoAP CON only after a delay
    /// longer than the old 2.5 s window (but well within the 15 s contract)
    /// must still be served. This is the exact lossy-Wi-Fi scenario the 2.5 s
    /// cut broke: with the old window the attempt errored as `Timeout` before
    /// the valid reply arrived.
    ///
    /// The mock device parses the incoming CoAP header (version/type/TKL/MID/
    /// token) and echoes the REAL MID + token in its 2.04 response — no
    /// hardcoded option byte offsets.
    #[tokio::test]
    async fn coap_slow_reply_beyond_old_2_5s_window_still_succeeds() {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let (n, peer) = sock.recv_from(&mut buf).await.unwrap();
            let req = &buf[..n];

            // Parse the request header + Uri-Path option properly.
            let (version, msg_type, tkl, code, mid, token) =
                parse_coap_header(req).expect("valid CoAP header");
            assert_eq!(version, 1, "CoAP version must be 1");
            assert_eq!(msg_type, 0, "request must be CON (type 0)");
            assert_eq!(code, 2, "request code must be POST (2)");
            assert_eq!(
                token.len(),
                tkl as usize,
                "TKL must agree with the token length"
            );

            // Walk the options to the payload marker; the first option must be
            // Uri-Path "cert" (delta 11, length 4) — found structurally, not
            // by fixed offsets.
            let mut i = 4 + tkl as usize;
            let mut uri_path: Option<Vec<u8>> = None;
            let mut payload: Option<Vec<u8>> = None;
            while i < req.len() {
                if req[i] == 0xFF {
                    payload = Some(req[i + 1..].to_vec());
                    break;
                }
                let delta = req[i] >> 4;
                let len = (req[i] & 0x0F) as usize;
                assert_ne!(delta, 15, "delta 15 is the payload marker");
                i += 1;
                assert!(i + len <= req.len(), "option runs past datagram");
                if delta == 11 {
                    uri_path = Some(req[i..i + len].to_vec());
                }
                i += len;
            }
            assert_eq!(uri_path.as_deref(), Some(&b"cert"[..]), "Uri-Path /cert");
            assert_eq!(
                payload.as_deref(),
                Some(&b"partner;partner-id"[..]),
                "/cert payload"
            );

            // Answer only after 3 s — longer than the old 2.5 s timeout, far
            // below the 15 s contract. Echo the REAL MID and token.
            tokio::time::sleep(Duration::from_secs(3)).await;
            let mut resp = vec![0x60, 0x45]; // ver 1 / ACK / 2.04 Changed
            resp.extend_from_slice(&mid.to_be_bytes());
            resp.extend_from_slice(&token); // TKL=0 request -> empty echo
            resp.push(0xFF);
            sock.send_to(&resp, peer).await.unwrap();
        });

        let dest = format!("{addr}");
        let out = send_coap_cert_to(&dest, "partner-id").await;
        assert!(
            out.is_ok(),
            "slow (<15 s) CoAP reply must not be treated as a timeout: {out:?}"
        );
        server.await.unwrap();
    }
}
