//! Pure-Rust, async (`tokio`) ZMTP 3.0 **CURVE** (CurveZMQ / RFC 26) DEALER
//! transport for the MLM2PRO RDC channel on `tcp://<device>:32501`.
//!
//! Everything in this module is implemented from scratch on top of `tokio`
//! plus `crypto_box` (XSalsa20-Poly1305 `SalsaBox`); there is no libzmq,
//! czmq or CurveZMQ C linkage anywhere in the crate.
//!
//! ## Wire summary
//!
//! * A 64 byte greeting advertising the `CURVE` mechanism is exchanged in
//!   both directions before anything else.
//! * `HELLO` (client) carries the *transient* curve public key `C'` plus a
//!   sealed 64 byte filler; `WELCOME` (server) answers with its *transient*
//!   public key `S'` and a 96 byte cookie, both sealed to `(s, C')`.
//! * `INITIATE` (client) carries the cookie, the *permanent* public key `C`
//!   and a `VOUCH` box sealed to `(c, S)` that re-confirms `C'`/`S`.
//! * `READY` (server) is sealed to `(s', c')` and carries ZMTP metadata
//!   (`Socket-Type`).
//! * `MESSAGE` boxes wrap every application frame in both directions. The
//!   ZMTP level MORE/COMMAND flags live *inside* the encrypted payload, so
//!   heartbeats (`PING`/`PONG`) travel through the same crypto path and are
//!   handled transparently by [`CurveDealer::recv`].
//!
//! Every box nonce is a 16 byte ASCII prefix followed by an 8 byte big endian
//! counter (`CurveZMQHELLO---`, `CurveZMQINITIATE`, `CurveZMQMESSAGEC`, ...).
//! The counter is a per connection `u64` starting at 1 and is incremented
//! after each use.
//!
//! ## Notes
//!
//! * [`CurveDealer::recv`] is cancellation safe: partial ZMTP frames,
//!   in-progress multipart messages, and half-flushed `PONG` replies all stay
//!   buffered on [`CurveDealer`], so wrapping `recv` in `tokio::select!` or
//!   `tokio::time::timeout` can never desynchronise the stream.
//! * Inbound frames are capped at 1 MiB and server short nonces must
//!   strictly increase (updated only after AEAD verification succeeds);
//!   anything else is reported as [`CurveError::Protocol`] or
//!   [`CurveError::Crypto`].
//! * The peer's `Socket-Type` (expected `ROUTER`) is exposed through
//!   [`CurveDealer::server_socket_type`] so the caller can log/verify it.

use std::fmt;
use std::time::Duration;

use crypto_box::{PublicKey, SecretKey};
use rand::rngs::OsRng;

mod dealer;
mod handshake;
mod z85;
pub(crate) mod zmtp;

// Test-only harness module. `pub(crate)` so the offline RDC end-to-end tests
// (`rdc_zmq/e2e_tests.rs`) can reuse the loopback mock CurveZMQ server
// helpers; it is compiled out of every non-test build.
#[cfg(test)]
pub(crate) mod tests;

pub use dealer::CurveDealer;
pub use handshake::{generate_curve_client_keys, CurveClientKeys};
pub use z85::{z85_decode, z85_encode};

// ---------------------------------------------------------------------------
// Shared CurveZMQ constants & types
// ---------------------------------------------------------------------------

const CURVE_KEY_LEN: usize = 32;
const SHORT_NONCE_LEN: usize = 8;

/// ZMTP MESSAGE command name (leading octet is the name length).
const MESSAGE_NAME: &[u8] = b"\x07MESSAGE";

/// 16 byte MESSAGE box prefixes, each followed by an 8 byte big-endian counter.
pub(crate) const BOX_PREFIX_MSG_CLIENT: &[u8] = b"CurveZMQMESSAGEC";
const BOX_PREFIX_MSG_SERVER: &[u8] = b"CurveZMQMESSAGES";

/// The 24 byte AEAD nonce used by every CurveZMQ box.
type CurveNonce = crypto_box::Nonce;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors produced by the ZMTP/CurveZMQ transport.
///
/// None of the variants ever embed key material, so they are safe to surface
/// to a user or to a log file.
#[derive(Debug)]
pub enum CurveError {
    /// Socket failure.
    Io(String),
    /// A step did not complete within the configured timeout.
    Timeout,
    /// The peer violated the ZMTP 3.0 / CurveZMQ state machine.
    Protocol(String),
    /// Key material, nonce or AEAD verification failure.
    Crypto(String),
}

impl fmt::Display for CurveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CurveError::Io(m) => write!(f, "curve io error: {m}"),
            CurveError::Timeout => write!(f, "curve operation timed out"),
            CurveError::Protocol(m) => write!(f, "curve protocol error: {m}"),
            CurveError::Crypto(m) => write!(f, "curve crypto error: {m}"),
        }
    }
}

impl std::error::Error for CurveError {}

impl From<std::io::Error> for CurveError {
    fn from(e: std::io::Error) -> Self {
        CurveError::Io(e.to_string())
    }
}

/// Wrap an AEAD/curve error without ever naming the concrete error type.
fn curve_error<E: fmt::Display>(e: E) -> CurveError {
    CurveError::Crypto(e.to_string())
}

fn truncated() -> CurveError {
    CurveError::Protocol("truncated ZMTP data".to_string())
}

fn overflow() -> CurveError {
    CurveError::Protocol("ZMTP length overflow".to_string())
}

// ---------------------------------------------------------------------------
// Shared crypto & timing helpers
// ---------------------------------------------------------------------------

/// `len` cryptographically random bytes.
fn random_bytes(len: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; len];
    OsRng.fill_bytes(&mut buf);
    buf
}

/// 32 raw wire bytes of a curve key.
///
/// Written generically so it keeps compiling whether the crypto crate exposes
/// `as_bytes()` as `[u8; 32]` or as `&[u8; 32]`.
fn key_bytes<T: AsRef<[u8]>>(key: T) -> [u8; CURVE_KEY_LEN] {
    let mut out = [0u8; CURVE_KEY_LEN];
    out.copy_from_slice(key.as_ref());
    out
}

/// Generate a fresh permanent/transient curve keypair.
fn generate_keypair() -> Result<(SecretKey, PublicKey, [u8; CURVE_KEY_LEN]), CurveError> {
    let mut rng = OsRng;
    let secret = SecretKey::generate(&mut rng);
    let public = secret.public_key();
    // Snapshot the wire bytes *before* `public` is moved into the result.
    let public_bytes = key_bytes(public.as_bytes());
    Ok((secret, public, public_bytes))
}

fn decode_u64_be(bytes: &[u8]) -> Result<u64, CurveError> {
    let buf: [u8; 8] = bytes.try_into().map_err(|_| truncated())?;
    Ok(u64::from_be_bytes(buf))
}

/// Build a 24 byte CurveZMQ nonce on the stack: ASCII box prefix ++ nonce suffix.
fn box_nonce(prefix: &[u8], suffix: &[u8]) -> Result<CurveNonce, CurveError> {
    let total = prefix.len().saturating_add(suffix.len());
    if total != 24 {
        return Err(CurveError::Crypto(format!(
            "curve nonce must be 24 bytes, got {total}"
        )));
    }
    let mut buf = [0u8; 24];
    buf[..prefix.len()].copy_from_slice(prefix);
    buf[prefix.len()..].copy_from_slice(suffix);
    Ok(*CurveNonce::from_slice(&buf))
}

async fn with_timeout<F>(timeout: Duration, future: F) -> Result<F::Output, CurveError>
where
    F: std::future::Future,
{
    match tokio::time::timeout(timeout, future).await {
        Ok(value) => Ok(value),
        Err(_) => Err(CurveError::Timeout),
    }
}

async fn with_deadline<F>(
    deadline: tokio::time::Instant,
    future: F,
) -> Result<F::Output, CurveError>
where
    F: std::future::Future,
{
    match tokio::time::timeout_at(deadline, future).await {
        Ok(value) => Ok(value),
        Err(_) => Err(CurveError::Timeout),
    }
}
