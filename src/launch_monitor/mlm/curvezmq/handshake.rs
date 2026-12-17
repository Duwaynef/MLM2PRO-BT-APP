//! CurveZMQ client handshake (`HELLO` / `WELCOME` / `INITIATE` / `VOUCH` / `READY`)
//! and [`CurveClientPair`] identity management.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use crypto_box::aead::Aead;
use crypto_box::{PublicKey, SalsaBox, SecretKey};
use tokio::net::TcpStream;

use super::zmtp::{
    build_greeting, parse_properties, validate_greeting, zmtp_error_reason, zmtp_property,
    ZmtpStream, ERROR_NAME, READY_NAME, ZMTP_FLAG_COMMAND,
};
use super::{
    box_nonce, curve_error, generate_keypair, random_bytes, truncated, with_deadline, z85_decode,
    z85_encode, CurveDealer, CurveError, CURVE_KEY_LEN, SHORT_NONCE_LEN,
};

// ---------------------------------------------------------------------------
// Handshake constants
// ---------------------------------------------------------------------------

pub(super) const HELLO_NAME: &[u8] = b"\x05HELLO";
pub(super) const WELCOME_NAME: &[u8] = b"\x07WELCOME";
pub(super) const INITIATE_NAME: &[u8] = b"\x08INITIATE";

pub(super) const BOX_PREFIX_HELLO: &[u8] = b"CurveZMQHELLO---";
pub(super) const BOX_PREFIX_WELCOME: &[u8] = b"WELCOME-";
pub(super) const BOX_PREFIX_INITIATE: &[u8] = b"CurveZMQINITIATE";
pub(super) const BOX_PREFIX_VOUCH: &[u8] = b"VOUCH---";
pub(super) const BOX_PREFIX_READY: &[u8] = b"CurveZMQREADY---";

pub(super) const LONG_NONCE_LEN: usize = 16;
const VOUCH_NONCE_LEN: usize = 16;
pub(super) const COOKIE_LEN: usize = 96;

/// Cap non-matching frames skipped while waiting for `WELCOME` or `READY` so a
/// misbehaving peer cannot livelock the handshake loop.
const MAX_SKIPPED_HANDSHAKE_FRAMES: usize = 8;

// ---------------------------------------------------------------------------
// CurveClientPair
// ---------------------------------------------------------------------------

/// A caller-supplied CurveZMQ client identity.
///
/// Generated *before* the CURVE handshake so the same public key can first be
/// registered with the device (CoAP `POST /dh`) and then used as the DEALER
/// identity on `:32501`.
#[derive(Clone)]
pub struct CurveClientPair {
    private_half: SecretKey,
    public_bytes: [u8; CURVE_KEY_LEN],
    public_z85: String,
}

impl fmt::Debug for CurveClientPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never expose the private_half half; the public key is not sensitive.
        f.debug_struct("CurveClientPair")
            .field("public_z85", &self.public_z85)
            .finish_non_exhaustive()
    }
}

impl CurveClientPair {
    /// The Z85 encoded (RFC 32, 40 character) CurveZMQ public key.
    pub fn public_z85(&self) -> &str {
        &self.public_z85
    }
}

/// Generate a fresh CurveZMQ client keypair.
pub fn generate_curve_client_pair() -> Result<CurveClientPair, CurveError> {
    let (private_half, _public, public_bytes) = generate_keypair()?;
    Ok(CurveClientPair {
        private_half,
        public_z85: z85_encode(&public_bytes),
        public_bytes,
    })
}

// ---------------------------------------------------------------------------
// Handshake builders / parsers
// ---------------------------------------------------------------------------

/// `HELLO` body: name, version, 72 reserved octets, `C'`, short nonce, box.
fn build_hello(client_transient_public: &[u8], short_nonce: u64, sealed: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(200);
    body.extend_from_slice(HELLO_NAME);
    body.push(0x01); // HELLO version
    body.push(0x00);
    body.extend_from_slice(&[0u8; 72]);
    body.extend_from_slice(client_transient_public);
    body.extend_from_slice(&short_nonce.to_be_bytes());
    body.extend_from_slice(sealed);
    body
}

/// `INITIATE` body: name, cookie, short nonce, sealed
/// (`C` ++ vouch nonce ++ `VOUCH` box ++ metadata).
#[allow(clippy::too_many_arguments)]
fn build_initiate(
    initiate_box: &SalsaBox,
    vouch_box: &SalsaBox,
    client_public: &[u8],
    client_transient_public: &[u8],
    server_public: &[u8],
    cookie: &[u8],
    short_nonce: u64,
    metadata: &[u8],
) -> Result<Vec<u8>, CurveError> {
    if cookie.len() != COOKIE_LEN {
        return Err(CurveError::Protocol(format!(
            "curve cookie is {} bytes, expected {COOKIE_LEN}",
            cookie.len()
        )));
    }

    let vouch_nonce = random_bytes(VOUCH_NONCE_LEN);
    let mut vouch_plain = Vec::with_capacity(CURVE_KEY_LEN * 2);
    vouch_plain.extend_from_slice(client_transient_public);
    vouch_plain.extend_from_slice(server_public);
    let vouch_sealed = vouch_box
        .encrypt(
            &box_nonce(BOX_PREFIX_VOUCH, &vouch_nonce)?,
            &vouch_plain[..],
        )
        .map_err(curve_error)?;

    let mut plain =
        Vec::with_capacity(CURVE_KEY_LEN + VOUCH_NONCE_LEN + vouch_sealed.len() + metadata.len());
    plain.extend_from_slice(client_public);
    plain.extend_from_slice(&vouch_nonce);
    plain.extend_from_slice(&vouch_sealed);
    plain.extend_from_slice(metadata);

    let sealed = initiate_box
        .encrypt(
            &box_nonce(BOX_PREFIX_INITIATE, &short_nonce.to_be_bytes())?,
            &plain[..],
        )
        .map_err(curve_error)?;

    let mut body =
        Vec::with_capacity(INITIATE_NAME.len() + cookie.len() + SHORT_NONCE_LEN + sealed.len());
    body.extend_from_slice(INITIATE_NAME);
    body.extend_from_slice(cookie);
    body.extend_from_slice(&short_nonce.to_be_bytes());
    body.extend_from_slice(&sealed);
    Ok(body)
}

/// Client side ZMTP metadata for the `INITIATE` command.
fn build_client_metadata() -> Vec<u8> {
    let mut metadata = zmtp_property(b"Socket-Type", b"DEALER");
    metadata.extend_from_slice(&zmtp_property(b"Identity", b""));
    metadata
}

/// Open a `WELCOME` box: `(S' ++ cookie)`, sealed to `(s, C')`.
fn parse_welcome(body: &[u8], hello_box: &SalsaBox) -> Result<(PublicKey, Vec<u8>), CurveError> {
    let rest = body
        .strip_prefix(WELCOME_NAME)
        .ok_or_else(|| CurveError::Protocol("frame is not a WELCOME".to_string()))?;
    if rest.len() < LONG_NONCE_LEN {
        return Err(truncated());
    }
    let (nonce, sealed) = rest.split_at(LONG_NONCE_LEN);
    let plain = hello_box
        .decrypt(&box_nonce(BOX_PREFIX_WELCOME, nonce)?, sealed)
        .map_err(curve_error)?;
    if plain.len() != CURVE_KEY_LEN + COOKIE_LEN {
        return Err(CurveError::Protocol(format!(
            "WELCOME plain is {} bytes, expected {}",
            plain.len(),
            CURVE_KEY_LEN + COOKIE_LEN
        )));
    }
    let (s_prime, cookie) = plain.split_at(CURVE_KEY_LEN);
    let s_prime = PublicKey::from_slice(s_prime)
        .map_err(|_| CurveError::Seal("malformed S' in WELCOME".to_string()))?;
    Ok((s_prime, cookie.to_vec()))
}

/// Open a `READY` box and return the peer ZMTP properties.
pub(super) fn parse_ready(
    body: &[u8],
    curve_box: &SalsaBox,
) -> Result<Vec<(String, Vec<u8>)>, CurveError> {
    let rest = body
        .strip_prefix(READY_NAME)
        .ok_or_else(|| CurveError::Protocol("frame is not a READY".to_string()))?;
    if rest.len() < SHORT_NONCE_LEN {
        return Err(truncated());
    }
    let (nonce, sealed) = rest.split_at(SHORT_NONCE_LEN);
    let plain = curve_box
        .decrypt(&box_nonce(BOX_PREFIX_READY, nonce)?, sealed)
        .map_err(curve_error)?;
    parse_properties(&plain)
}

/// Next ZMTP command whose name is `name`; `ERROR` aborts the handshake.
///
/// Bounded by both the shared handshake `deadline` and
/// [`MAX_SKIPPED_HANDSHAKE_FRAMES`] so a noisy/hostile peer cannot livelock
/// the handshake.
async fn recv_command_matching(
    zmtp: &mut ZmtpStream,
    name: &[u8],
    deadline: tokio::time::Instant,
) -> Result<Vec<u8>, CurveError> {
    let mut skipped = 0usize;
    loop {
        let frame = with_deadline(deadline, zmtp.read_frame()).await??;
        let command = frame.flags & ZMTP_FLAG_COMMAND != 0;
        if command && frame.body.starts_with(ERROR_NAME) {
            return Err(CurveError::Protocol(format!(
                "peer ERROR: {}",
                zmtp_error_reason(&frame.body)
            )));
        }
        if command && frame.body.starts_with(name) {
            return Ok(frame.body);
        }
        skipped += 1;
        if skipped > MAX_SKIPPED_HANDSHAKE_FRAMES {
            return Err(CurveError::Protocol(format!(
                "exceeded {MAX_SKIPPED_HANDSHAKE_FRAMES} unexpected frames during handshake"
            )));
        }
    }
}

// ---------------------------------------------------------------------------
// CurveDealer::connect / connect_with_keys
// ---------------------------------------------------------------------------

impl CurveDealer {
    /// CURVE handshake against the peer listening on `addr`, generating a
    /// fresh transient client keypair.
    pub async fn connect(
        addr: SocketAddr,
        server_seed_z85: &str,
        timeout: Duration,
    ) -> Result<Self, CurveError> {
        let keys = generate_curve_client_pair()?;
        Self::connect_with_keys(addr, server_seed_z85, timeout, keys).await
    }

    /// CURVE handshake using a caller-supplied [`CurveClientPair`] identity so
    /// the peer already knows this exact public key (e.g. registered via the
    /// KMS/CoAP `POST /dh` exchange before connecting).
    pub async fn connect_with_keys(
        addr: SocketAddr,
        server_seed_z85: &str,
        timeout: Duration,
        keys: CurveClientPair,
    ) -> Result<Self, CurveError> {
        let server_key = z85_decode(server_seed_z85)?;
        let server_public = PublicKey::from_slice(&server_key)
            .map_err(|_| CurveError::Seal("malformed ZMQ_CURVE_SERVERKEY".to_string()))?;

        // Single overall deadline for the entire TCP connect + CURVE handshake.
        let deadline = tokio::time::Instant::now() + timeout;

        // `c` is permanent (identity), `cp` is the transient HELLO key.
        let c_private = keys.private_half;
        let c_bytes = keys.public_bytes;
        let (cp_private, _cp_public, cp_bytes) = generate_keypair()?;

        let stream = match with_deadline(deadline, TcpStream::connect(addr)).await? {
            Ok(stream) => stream,
            Err(e) => return Err(CurveError::from(e)),
        };
        // GAP-13: disable Nagle (interactive command latency) and arm an
        // aggressive TCP keepalive so half-open links are reaped promptly.
        stream.set_nodelay(true)?;
        let ka = socket2::TcpKeepalive::new()
            .with_time(Duration::from_secs(1))
            .with_interval(Duration::from_secs(1));
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "freebsd"
        ))]
        let ka = ka.with_retries(3);
        socket2::SockRef::from(&stream).set_tcp_keepalive(&ka)?;
        let mut zmtp = ZmtpStream::new(stream);

        with_deadline(deadline, zmtp.write_all(&build_greeting())).await??;
        let greeting = with_deadline(deadline, zmtp.read_greeting()).await??;
        validate_greeting(&greeting)?;

        let mut nonce: u64 = 1;

        // --- HELLO: C' + 64 zero bytes, sealed to (s, C') ---------------
        let hello_box = SalsaBox::new(&server_public, &cp_private);
        let hello_sealed = hello_box
            .encrypt(
                &box_nonce(BOX_PREFIX_HELLO, &nonce.to_be_bytes())?,
                &[0u8; 64][..],
            )
            .map_err(curve_error)?;
        with_deadline(
            deadline,
            zmtp.write_frame(
                ZMTP_FLAG_COMMAND,
                &build_hello(&cp_bytes, nonce, &hello_sealed),
            ),
        )
        .await??;
        nonce += 1;

        // --- WELCOME: S' + cookie, sealed to (s, C') --------------------
        let welcome = recv_command_matching(&mut zmtp, WELCOME_NAME, deadline).await?;
        let (s_prime, cookie) = parse_welcome(&welcome, &hello_box)?;

        // --- INITIATE: cookie + C + VOUCH, sealed to (s', c') -----------
        let curve_box = SalsaBox::new(&s_prime, &cp_private);
        let vouch_box = SalsaBox::new(&s_prime, &c_private);
        let initiate = build_initiate(
            &curve_box,
            &vouch_box,
            &c_bytes,
            &cp_bytes,
            &server_key,
            &cookie,
            nonce,
            &build_client_metadata(),
        )?;
        with_deadline(deadline, zmtp.write_frame(ZMTP_FLAG_COMMAND, &initiate)).await??;
        nonce += 1;

        // --- READY: peer properties, sealed to (s', c') -----------------
        let ready = recv_command_matching(&mut zmtp, READY_NAME, deadline).await?;
        let props = parse_ready(&ready, &curve_box)?;
        let socket_type = props
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("Socket-Type"))
            .map(|(_, value)| String::from_utf8_lossy(value).into_owned());

        Ok(CurveDealer::from_handshake(
            zmtp,
            curve_box,
            nonce,
            socket_type,
        ))
    }
}
