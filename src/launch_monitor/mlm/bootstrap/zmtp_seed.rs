//! ZMTP 3.0 (`NULL` mechanism) CurveZMQ server-key bootstrap over TCP
//! (`:53560` command channel, `:64660` file-transfer channel).

use std::future::Future;
use std::time::Duration;

use rand::Rng;

use super::super::curvezmq::zmtp::{self, ZmtpStream};
use super::super::curvezmq::CurveError;

use super::{BootstrapError, Result};

/// CurveZMQ server-key bootstrap port.
pub const ZMTP_PORT: u16 = 53560;

/// Length of the XOR mask used to obfuscate the ZMTP reply.
const ZMTP_MASK_LEN: usize = 100;

/// Length of the decoded CurveZMQ server key (Z85-encoded curve key).
const ZMTP_SERVER_SEED_LEN: usize = 40;

/// Stride of the masked CurveZMQ reply: 40 Z85 key bytes + 1 NUL terminator.
const ZMTP_CURVE_STRIDE: usize = 41;

const ZMTP_TIMEOUT: Duration = Duration::from_secs(5);

/// What the seed exchange showed beyond the key. Public data only: never a
/// key byte, only lengths, frame counts and the peer's greeting.
#[derive(Debug, Clone)]
pub struct SeedExchange {
    /// The decoded 40-character Z85 server key.
    pub seed: String,
    /// Bytes of the unit's reply behind the mask.
    pub reply_len: usize,
    /// Frames the reply arrived in.
    pub reply_frames: usize,
    /// The mechanism the peer's ZMTP greeting advertised, e.g. "NULL".
    pub peer_mechanism: String,
    /// The peer's ZMTP version, major and minor.
    pub peer_version: (u8, u8),
}

/// The reply-length policy of one fetch. The MLM2PRO units answer with the
/// whole 100-byte mask; the XPRO units, per the vendor library, need only
/// the 41-byte key stride.
enum ReplyLen {
    Exact(usize),
    AtLeast(usize),
}

/// What one fetch saw, for the diagnostics above.
struct SeedFacts {
    reply_len: usize,
    reply_frames: usize,
    peer_mechanism: String,
    peer_version: (u8, u8),
}

/// The mechanism and version a ZMTP greeting advertises: the 20-byte
/// mechanism field, NUL-terminated, and the major/minor bytes.
fn greeting_facts(greeting: &[u8]) -> (String, (u8, u8)) {
    let mechanism = greeting
        .get(12..32)
        .map(|slot| {
            let end = slot.iter().position(|b| *b == 0).unwrap_or(slot.len());
            String::from_utf8_lossy(&slot[..end]).trim().to_string()
        })
        .unwrap_or_default();
    let version = (
        greeting.get(10).copied().unwrap_or_default(),
        greeting.get(11).copied().unwrap_or_default(),
    );
    (mechanism, version)
}

/// Build the READY command body announcing a `REQ` socket.
fn build_ready_req_body() -> Vec<u8> {
    let prop = zmtp::zmtp_property(b"Socket-Type", b"REQ");
    let mut body = Vec::with_capacity(zmtp::READY_NAME.len() + prop.len());
    body.extend_from_slice(zmtp::READY_NAME);
    body.extend_from_slice(&prop);
    body
}

/// Random printable ASCII (`0x21..=0x7E`) mask without modulo
/// bias.
fn random_printable_mask(len: usize) -> Vec<u8> {
    let mut rng = rand::rngs::OsRng;
    (0..len).map(|_| rng.gen_range(0x21u8..=0x7Eu8)).collect()
}

/// Human-readable reason carried by a ZMTP `ERROR` command.
///
/// Only printable ASCII is emitted (and truncated), so nothing sensitive can
/// end up inside an error string.
fn zmtp_reason_text(body: &[u8]) -> String {
    let raw = zmtp::zmtp_error_reason(body);
    let sanitized: String = raw
        .bytes()
        .map(|b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                ' '
            }
        })
        .collect();
    let text = sanitized.trim();
    if text.is_empty() {
        format!("{:02x?}", &body[..body.len().min(16)])
    } else {
        text.chars().take(120).collect()
    }
}

fn map_curve_err(e: CurveError) -> BootstrapError {
    match e {
        CurveError::Io(m) => BootstrapError::Io(m),
        CurveError::Timeout => BootstrapError::Timeout,
        CurveError::Protocol(m) | CurveError::Seal(m) => BootstrapError::UnexpectedResponse(m),
    }
}

async fn with_zmtp_timeout<T, F>(fut: F) -> Result<T>
where
    F: Future<Output = std::result::Result<T, CurveError>>,
{
    match tokio::time::timeout(ZMTP_TIMEOUT, fut).await {
        Ok(res) => res.map_err(map_curve_err),
        Err(_) => Err(BootstrapError::Timeout),
    }
}

/// Decode the XOR-obfuscated CurveZMQ server key from a ZMTP reply.
///
/// Pure helper (unit testable without a socket): the reply must carry at
/// least [`ZMTP_CURVE_STRIDE`] bytes (40 Z85 key bytes + 1 NUL terminator),
/// `reply[40] ^ mask[40]` must be `0x00` (NUL terminated), and all 40 decoded
/// key bytes must be printable ASCII (`0x21..=0x7E`).
pub(crate) fn decode_server_seed_reply(reply: &[u8], mask: &[u8]) -> Result<String> {
    if reply.len() < ZMTP_CURVE_STRIDE || mask.len() < ZMTP_CURVE_STRIDE {
        return Err(BootstrapError::UnexpectedResponse(format!(
            "zmtp reply len {}",
            reply.len().min(mask.len())
        )));
    }

    if (reply[ZMTP_SERVER_SEED_LEN] ^ mask[ZMTP_SERVER_SEED_LEN]) != 0x00 {
        return Err(BootstrapError::UnexpectedResponse(
            "zmtp server seed not nul terminated".to_string(),
        ));
    }

    let mut seed = [0u8; ZMTP_SERVER_SEED_LEN];
    for (out, (reply_byte, mask_byte)) in seed.iter_mut().zip(reply.iter().zip(mask.iter())) {
        *out = reply_byte ^ mask_byte;
    }

    if !seed.iter().all(|b| (0x21..=0x7E).contains(b)) {
        return Err(BootstrapError::UnexpectedResponse(
            "zmtp server seed charset".to_string(),
        ));
    }

    String::from_utf8(seed.to_vec()).map_err(|e| BootstrapError::Utf8(e.to_string()))
}

/// Perform the ZMTP 3.0 handshake against `ip:53560` and return the (XOR
/// de-obfuscated) 40-byte Z85 CurveZMQ server key.
///
/// Implemented purely with `tokio` — no libzmq / czmq linkage required.
/// Same ZMTP 3.0 key bootstrap against an arbitrary port.
///
/// The file transfer channel keys itself from `:64660` using the same
/// mechanism as the `:53560` command-channel key, so this is a thin port
/// parameterisation rather than a second implementation.
pub async fn fetch_server_seed_on_port(ip: &str, port: u16) -> Result<String> {
    let (seed, _facts) = fetch_seed(ip, port, ReplyLen::Exact(ZMTP_MASK_LEN)).await?;
    Ok(seed)
}

/// The XPRO units' seed exchange. The vendor library (`libV3Lib.so`,
/// `ZMQKeyManager::getServerKey`) reads only the first 41 reply bytes — the
/// key stride — so a reply as short as the stride is accepted here too.
///
/// The exchange's public facts (reply length and frame count, the peer's
/// ZMTP mechanism and version) come back for the trace; no key byte ever
/// leaves this module except as the decoded seed.
pub async fn fetch_server_seed_v3(ip: &str, port: u16) -> Result<SeedExchange> {
    let (seed, facts) = fetch_seed(ip, port, ReplyLen::AtLeast(ZMTP_CURVE_STRIDE)).await?;
    Ok(SeedExchange {
        seed,
        reply_len: facts.reply_len,
        reply_frames: facts.reply_frames,
        peer_mechanism: facts.peer_mechanism,
        peer_version: facts.peer_version,
    })
}

/// Read the peer's ZMTP greeting from `ip:port` without starting any
/// handshake. The mechanism name and version are public data; a remote
/// debugger needs them when the CURVE handshake fails. Only the greeting is
/// read, then the connection is dropped.
pub async fn probe_peer_greeting(ip: &str, port: u16) -> Result<(String, (u8, u8))> {
    let addr = format!("{ip}:{port}");
    let stream =
        match tokio::time::timeout(ZMTP_TIMEOUT, tokio::net::TcpStream::connect(&addr)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(BootstrapError::Io(e.to_string())),
            Err(_) => return Err(BootstrapError::Timeout),
        };
    let _ = stream.set_nodelay(true);
    let mut zmtp_stream = ZmtpStream::new(stream);
    // The peer may wait for our greeting before answering.
    let _ = with_zmtp_timeout(zmtp_stream.write_all(&zmtp::build_greeting_for(b"NULL"))).await;
    let peer_greeting = with_zmtp_timeout(zmtp_stream.read_greeting()).await?;
    Ok(greeting_facts(&peer_greeting))
}

async fn fetch_seed(ip: &str, port: u16, len: ReplyLen) -> Result<(String, SeedFacts)> {
    let addr = format!("{ip}:{port}");

    let stream =
        match tokio::time::timeout(ZMTP_TIMEOUT, tokio::net::TcpStream::connect(&addr)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(BootstrapError::Io(e.to_string())),
            Err(_) => return Err(BootstrapError::Timeout),
        };
    let _ = stream.set_nodelay(true);
    let mut zmtp_stream = ZmtpStream::new(stream);

    // Give the device's ZMTP acceptor a moment before the greeting.
    tokio::time::sleep(Duration::from_millis(10)).await;

    // --- Greetings ----------------------------------------------------------
    let greeting = zmtp::build_greeting_for(b"NULL");
    with_zmtp_timeout(zmtp_stream.write_all(&greeting)).await?;

    let peer_greeting = with_zmtp_timeout(zmtp_stream.read_greeting()).await?;
    zmtp::validate_greeting_for(&peer_greeting, b"NULL").map_err(map_curve_err)?;
    let (peer_mechanism, peer_version) = greeting_facts(&peer_greeting);

    // --- READY --------------------------------------------------------------
    let ready_body = build_ready_req_body();
    with_zmtp_timeout(zmtp_stream.write_frame(zmtp::ZMTP_FLAG_COMMAND, &ready_body)).await?;

    let ready_frame = with_zmtp_timeout(zmtp_stream.read_frame()).await?;
    if ready_frame.flags & zmtp::ZMTP_FLAG_COMMAND == 0 {
        return Err(BootstrapError::UnexpectedResponse(
            "expected zmtp command frame during READY".to_string(),
        ));
    }
    if ready_frame.body.starts_with(zmtp::ERROR_NAME) {
        let reason = zmtp_reason_text(&ready_frame.body);
        return Err(BootstrapError::UnexpectedResponse(format!(
            "zmtp error from peer: {reason}"
        )));
    }
    if !ready_frame.body.starts_with(zmtp::READY_NAME) {
        return Err(BootstrapError::UnexpectedResponse(format!(
            "zmtp ready (got {:02x?})",
            &ready_frame.body[..ready_frame.body.len().min(16)]
        )));
    }

    // --- Masked CurveZMQ server key -----------------------------------------
    let mask = random_printable_mask(ZMTP_MASK_LEN);

    // Combine empty MORE delimiter ([0x01, 0x00]) + 102-byte mask frame into a
    // single 104-byte write so both frames travel in one TCP segment.
    let mut req = [0u8; 4 + ZMTP_MASK_LEN];
    req[0] = zmtp::ZMTP_FLAG_MORE;
    req[1] = 0x00;
    req[2] = 0x00;
    req[3] = ZMTP_MASK_LEN as u8;
    req[4..].copy_from_slice(&mask);
    with_zmtp_timeout(zmtp_stream.write_all(&req)).await?;

    let mut reply: Vec<u8> = Vec::with_capacity(ZMTP_MASK_LEN);
    let mut reply_frames = 0;
    loop {
        let frame = with_zmtp_timeout(zmtp_stream.read_frame()).await?;
        if frame.flags & zmtp::ZMTP_FLAG_COMMAND != 0 {
            if frame.body.starts_with(zmtp::ERROR_NAME) {
                let reason = zmtp_reason_text(&frame.body);
                return Err(BootstrapError::UnexpectedResponse(format!(
                    "zmtp error from peer: {reason}"
                )));
            }
            if frame.body.starts_with(zmtp::PING_NAME) {
                let ctx = frame.body.get(zmtp::PING_NAME.len() + 2..).unwrap_or(&[]);
                let pong = zmtp::build_pong(ctx);
                with_zmtp_timeout(zmtp_stream.write_frame(zmtp::ZMTP_FLAG_COMMAND, &pong)).await?;
            }
            // Skip any ZMTP command frame (PING/PONG/etc.) instead of mixing
            // command bytes into the masked key payload.
            continue;
        }
        reply_frames += usize::from(!frame.body.is_empty());
        reply.extend_from_slice(&frame.body);
        if reply.len() > ZMTP_MASK_LEN * 4 {
            return Err(BootstrapError::UnexpectedResponse("zmtp reply size".to_string()));
        }
        if frame.flags & zmtp::ZMTP_FLAG_MORE == 0 {
            break; // final frame of the message
        }
    }

    let too_short = match len {
        ReplyLen::Exact(want) => reply.len() != want,
        ReplyLen::AtLeast(min) => reply.len() < min,
    };
    if too_short {
        return Err(BootstrapError::UnexpectedResponse(format!(
            "zmtp reply len {}",
            reply.len()
        )));
    }

    let seed = decode_server_seed_reply(&reply, &mask)?;
    Ok((
        seed,
        SeedFacts {
            reply_len: reply.len(),
            reply_frames,
            peer_mechanism,
            peer_version,
        },
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn zmtp_frame_shapes() {
        let greeting = zmtp::build_greeting_for(b"NULL");
        assert_eq!(greeting.len(), zmtp::ZMTP_GREETING_LEN);
        assert_eq!(greeting[0], 0xFF);
        assert_eq!(&greeting[12..16], b"NULL");

        let ready_body = build_ready_req_body();
        let frame = zmtp::encode_frame(zmtp::ZMTP_FLAG_COMMAND, &ready_body);
        assert_eq!(frame[0], 0x04);
        assert_eq!(frame[1] as usize, ready_body.len());
        assert_eq!(&frame[2..], ready_body.as_slice());

        let mask = random_printable_mask(ZMTP_MASK_LEN);
        assert_eq!(mask.len(), ZMTP_MASK_LEN);
        assert!(mask.iter().all(|b| (0x21..=0x7E).contains(b)));
    }

    #[test]
    fn zmtp_ready_body_has_exact_socket_type_key() {
        let ready_body = build_ready_req_body();
        assert!(
            ready_body.windows(11).any(|w| w == b"Socket-Type"),
            "READY body must announce Socket-Type"
        );
        assert!(
            !ready_body.windows(11).any(|w| w == b"SoCket-Type"),
            "READY body must not contain the misspelled SoCket-Type"
        );
    }

    #[test]
    fn decode_server_key_reply_checks_41_byte_nul_stride() {
        let mask = random_printable_mask(ZMTP_CURVE_STRIDE + 16);
        let key = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcd";
        assert_eq!(key.len(), ZMTP_SERVER_SEED_LEN);

        // Well-formed: 40 XORed printable key bytes + NUL terminator.
        let mut reply = vec![0u8; ZMTP_CURVE_STRIDE];
        for i in 0..ZMTP_SERVER_SEED_LEN {
            reply[i] = key[i] ^ mask[i];
        }
        reply[ZMTP_SERVER_SEED_LEN] = mask[ZMTP_SERVER_SEED_LEN]; // XOR -> 0x00
        assert_eq!(
            decode_server_seed_reply(&reply, &mask).unwrap(),
            String::from_utf8_lossy(key)
        );

        // Non-zero terminator byte -> error.
        let mut bad_term = reply.clone();
        bad_term[ZMTP_SERVER_SEED_LEN] ^= 0x01;
        assert!(decode_server_seed_reply(&bad_term, &mask).is_err());

        // Non-printable decoded key byte -> error.
        let mut bad_charset = reply.clone();
        bad_charset[0] = mask[0]; // decodes to 0x00 (not printable)
        assert!(decode_server_seed_reply(&bad_charset, &mask).is_err());

        // Short reply / short mask -> error.
        assert!(decode_server_seed_reply(&reply[..40], &mask).is_err());
        assert!(decode_server_seed_reply(&reply, &mask[..40]).is_err());
    }

    /// Accept one client up to its mask.
    async fn accept_key_request(
        listener: &tokio::net::TcpListener,
    ) -> (ZmtpStream, Vec<u8>) {
        let (sock, _) = listener.accept().await.unwrap();
        let mut peer = ZmtpStream::new(sock);

        let client_g = peer.read_greeting().await.unwrap();
        zmtp::validate_greeting_for(&client_g, b"NULL").unwrap();
        peer.write_all(&zmtp::build_greeting_for(b"NULL"))
            .await
            .unwrap();

        let ready = peer.read_frame().await.unwrap();
        assert_eq!(
            ready.flags & zmtp::ZMTP_FLAG_COMMAND,
            zmtp::ZMTP_FLAG_COMMAND
        );
        assert!(ready.body.starts_with(zmtp::READY_NAME));

        let mut srv_ready = zmtp::READY_NAME.to_vec();
        srv_ready.extend_from_slice(&zmtp::zmtp_property(b"Socket-Type", b"REP"));
        peer.write_frame(zmtp::ZMTP_FLAG_COMMAND, &srv_ready)
            .await
            .unwrap();

        // Client sends empty MORE delimiter + 100-byte mask frame.
        let delim = peer.read_frame().await.unwrap();
        assert_eq!(delim.flags, zmtp::ZMTP_FLAG_MORE);
        assert!(delim.body.is_empty());
        let mask_frame = peer.read_frame().await.unwrap();
        assert_eq!(mask_frame.flags, 0x00);
        assert_eq!(mask_frame.body.len(), ZMTP_MASK_LEN);
        (peer, mask_frame.body)
    }

    /// Send `key` behind an empty delimiter, hidden by `mask`.
    async fn send_key(peer: &mut ZmtpStream, mask: &[u8], key: &str) {
        let mut masked = vec![0u8; ZMTP_MASK_LEN];
        for (i, b) in key.bytes().enumerate() {
            masked[i] = b ^ mask[i];
        }
        masked[ZMTP_SERVER_SEED_LEN] = mask[ZMTP_SERVER_SEED_LEN];
        peer.write_frame(zmtp::ZMTP_FLAG_MORE, &[]).await.unwrap();
        peer.write_frame(0x00, &masked).await.unwrap();
    }

    /// Answer one request for the CurveZMQ server key, for tests of the
    /// channels that start with it.
    pub(crate) async fn serve_server_seed(listener: &tokio::net::TcpListener, key: &str) {
        let (mut peer, mask) = accept_key_request(listener).await;
        send_key(&mut peer, &mask, key).await;
    }

    #[tokio::test]
    async fn fetch_curve_server_key_answers_ping_and_decodes_reply() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_key = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcd";

        let server = tokio::spawn(async move {
            let (mut peer, mask) = accept_key_request(&listener).await;

            // Interleave a PING command before replying; client must answer PONG.
            let ping = zmtp::build_ping(50, b"ctx1");
            peer.write_frame(zmtp::ZMTP_FLAG_COMMAND, &ping)
                .await
                .unwrap();
            let pong = peer.read_frame().await.unwrap();
            assert_eq!(
                pong.flags & zmtp::ZMTP_FLAG_COMMAND,
                zmtp::ZMTP_FLAG_COMMAND
            );
            assert_eq!(pong.body, zmtp::build_pong(b"ctx1"));

            send_key(&mut peer, &mask, expected_key).await;
        });

        let got = fetch_server_seed_on_port("127.0.0.1", port)
            .await
            .unwrap();
        assert_eq!(got, expected_key);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_curve_server_key_reports_error_command_in_reply_loop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut peer = ZmtpStream::new(sock);

            let _ = peer.read_greeting().await.unwrap();
            peer.write_all(&zmtp::build_greeting_for(b"NULL"))
                .await
                .unwrap();
            let _ = peer.read_frame().await.unwrap();

            let mut srv_ready = zmtp::READY_NAME.to_vec();
            srv_ready.extend_from_slice(&zmtp::zmtp_property(b"Socket-Type", b"REP"));
            peer.write_frame(zmtp::ZMTP_FLAG_COMMAND, &srv_ready)
                .await
                .unwrap();

            let _ = peer.read_frame().await.unwrap();
            let _ = peer.read_frame().await.unwrap();

            let reason = b"busy";
            let mut err_body = zmtp::ERROR_NAME.to_vec();
            err_body.push(reason.len() as u8);
            err_body.extend_from_slice(reason);
            peer.write_frame(zmtp::ZMTP_FLAG_COMMAND, &err_body)
                .await
                .unwrap();
        });

        let err = fetch_server_seed_on_port("127.0.0.1", port)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("busy"), "expected ERROR reason in {msg}");
        server.await.unwrap();
    }

    /// A unit that answers with only the 41-byte key stride, as the vendor
    /// library's `getServerKey` reads it.
    #[tokio::test]
    async fn the_v3_fetch_accepts_a_41_byte_reply() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_key = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcd";

        let server = tokio::spawn(async move {
            let (mut peer, mask) = accept_key_request(&listener).await;
            // Only the key stride: 40 masked key bytes + the NUL terminator.
            let mut reply = vec![0u8; ZMTP_CURVE_STRIDE];
            for i in 0..ZMTP_SERVER_SEED_LEN {
                reply[i] = expected_key.as_bytes()[i] ^ mask[i];
            }
            reply[ZMTP_SERVER_SEED_LEN] = mask[ZMTP_SERVER_SEED_LEN];
            peer.write_frame(zmtp::ZMTP_FLAG_MORE, &[]).await.unwrap();
            peer.write_frame(0x00, &reply).await.unwrap();
        });

        let exchange = fetch_server_seed_v3("127.0.0.1", port).await.unwrap();
        assert_eq!(exchange.seed, expected_key);
        assert_eq!(exchange.reply_len, ZMTP_CURVE_STRIDE);
        assert_eq!(exchange.reply_frames, 1);
        assert_eq!(exchange.peer_mechanism, "NULL");
        assert_eq!(exchange.peer_version, (3, 0));
        server.await.unwrap();
    }

    /// The MLM2PRO fetch is unchanged: it still needs the whole 100-byte
    /// mask, so a stride-only answer fails there.
    #[tokio::test]
    async fn the_mlm2pro_fetch_still_needs_the_whole_mask() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcd";

        let server = tokio::spawn(async move {
            let (mut peer, mask) = accept_key_request(&listener).await;
            let mut reply = vec![0u8; ZMTP_CURVE_STRIDE];
            for i in 0..ZMTP_SERVER_SEED_LEN {
                reply[i] = key.as_bytes()[i] ^ mask[i];
            }
            reply[ZMTP_SERVER_SEED_LEN] = mask[ZMTP_SERVER_SEED_LEN];
            peer.write_frame(zmtp::ZMTP_FLAG_MORE, &[]).await.unwrap();
            peer.write_frame(0x00, &reply).await.unwrap();
        });

        let err = fetch_server_seed_on_port("127.0.0.1", port).await.unwrap_err();
        assert!(err.to_string().contains("zmtp reply len 41"), "{err}");
        server.await.unwrap();
    }

    /// The greeting probe reads the peer's ZMTP greeting and nothing else.
    #[tokio::test]
    async fn the_greeting_probe_reads_only_the_greeting() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut peer = ZmtpStream::new(sock);
            // Our NULL greeting may arrive first; the probe does not wait
            // for it to be answered.
            let _ = peer.read_greeting().await;
            peer.write_all(&zmtp::build_greeting_for(b"NULL")).await.unwrap();
        });

        let (mechanism, version) = probe_peer_greeting("127.0.0.1", port).await.unwrap();
        assert_eq!(mechanism, "NULL");
        assert_eq!(version, (3, 0));
        server.await.unwrap();
    }
}
