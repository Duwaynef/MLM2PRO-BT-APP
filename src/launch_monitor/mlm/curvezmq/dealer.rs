//! Post-handshake CurveZMQ DEALER transport (`send`, `recv`, `ping`).

use std::fmt;
use std::time::Duration;

use crypto_box::aead::Aead;
use crypto_box::SalsaBox;

use super::zmtp::{
    build_ping, build_pong, command_plaintext, encode_frame, zmtp_error_reason, ZmtpStream,
    ERROR_NAME, PING_NAME, PING_TTL_DECISEC, PONG_NAME, ZMTP_FLAG_COMMAND, ZMTP_FLAG_LONG,
    ZMTP_FLAG_MORE, ZMTP_MAX_FRAME,
};
use super::{
    box_nonce, curve_error, decode_u64_be, truncated, with_deadline, with_timeout, CurveError,
    BOX_PREFIX_MSG_CLIENT, BOX_PREFIX_MSG_SERVER, MESSAGE_NAME, SHORT_NONCE_LEN,
};

/// Upper bound for a single post-handshake socket write so a wedged peer can
/// never stall [`CurveDealer::send`] or [`CurveDealer::ping`] indefinitely.
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of frames in a single inbound multipart message.
pub(super) const MAX_MULTIPART_FRAMES: usize = 64;
/// Maximum aggregate payload bytes across all frames of one multipart message.
pub(super) const MAX_MULTIPART_BYTES: usize = 4 * ZMTP_MAX_FRAME;

/// Most PING round trips kept between two [`CurveDealer::take_ping_samples`]
/// calls; older ones are dropped, never the newest.
const MAX_PING_SAMPLES: usize = 64;

/// What the keep-alive saw since the last [`CurveDealer::take_ping_samples`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PingSamples {
    /// PINGs sent.
    pub sent: u32,
    /// PINGs that were still unanswered when the next one went out.
    pub missed: u32,
    /// Round trip of every PING whose PONG was matched.
    pub rtts: Vec<Duration>,
}

/// Matches each PONG to the PING in flight. The PING carries no context, so
/// a PONG can only be paired with the one outstanding PING; when a new PING
/// replaces an unanswered one the older is counted as missed and a late PONG
/// then pairs with the newer PING (a too-short sample, never a wrong long
/// one). A PONG with no PING outstanding is dropped.
#[derive(Debug, Default)]
struct PingTracker {
    pending: Option<tokio::time::Instant>,
    samples: PingSamples,
}

impl PingTracker {
    fn on_ping_sent(&mut self, now: tokio::time::Instant) {
        self.samples.sent = self.samples.sent.saturating_add(1);
        if self.pending.replace(now).is_some() {
            self.samples.missed = self.samples.missed.saturating_add(1);
        }
    }

    fn on_pong(&mut self, now: tokio::time::Instant) {
        let Some(sent) = self.pending.take() else {
            return;
        };
        if self.samples.rtts.len() >= MAX_PING_SAMPLES {
            self.samples.rtts.remove(0);
        }
        self.samples.rtts.push(now.saturating_duration_since(sent));
    }

    fn take(&mut self) -> PingSamples {
        std::mem::take(&mut self.samples)
    }
}

/// A CURVE authenticated ZMTP DEALER peer speaking to a ROUTER.
pub struct CurveDealer {
    pub(super) zmtp: ZmtpStream,
    /// `(s', c')` / `(c', s')` box used for every MESSAGE.
    curve_box: SalsaBox,
    /// Next client box nonce ("short nonce"); the HELLO (1) and INITIATE (2)
    /// boxes already consumed the first two values.
    pub(super) short_nonce: u64,
    /// Highest server MESSAGE nonce seen so far (must strictly increase).
    pub(super) last_server_nonce: u64,
    /// `Socket-Type` advertised by the peer in its `READY` command.
    server_socket_type: Option<String>,
    /// Multipart frames accumulated so far while `ZMTP_FLAG_MORE` is set;
    /// kept on the struct so cancelling [`CurveDealer::recv`] never drops
    /// already-unscrambled parts.
    pending_parts: Vec<Vec<u8>>,
    /// Total payload bytes currently buffered in `pending_parts`.
    pending_parts_bytes: usize,
    /// Resumable write buffer for `PONG` frames queued inside `recv()`.
    pong_write_buf: Vec<u8>,
    /// Next byte offset in `pong_write_buf` to write.
    pong_write_pos: usize,
    /// When the last frame of any kind arrived, heartbeats included.
    last_rx: tokio::time::Instant,
    /// PING to PONG timing for the link-health log.
    pings: PingTracker,
}

impl fmt::Debug for CurveDealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CurveDealer")
            .field("socket_type", &self.server_socket_type)
            .field("next_client_nonce", &self.short_nonce)
            .field("last_server_nonce", &self.last_server_nonce)
            .finish()
    }
}

/// Wrap a MESSAGE box body in a plain ZMTP data frame using a single
/// pre-sized allocation.
fn encode_message_frame(nonce: u64, sealed: &[u8]) -> Vec<u8> {
    let body_len = MESSAGE_NAME.len() + SHORT_NONCE_LEN + sealed.len();
    let header_len = if body_len <= 0xFF { 2 } else { 9 };
    let mut out = Vec::with_capacity(header_len + body_len);
    if body_len <= 0xFF {
        out.push(0x00);
        out.push(body_len as u8);
    } else {
        out.push(ZMTP_FLAG_LONG);
        out.extend_from_slice(&(body_len as u64).to_be_bytes());
    }
    out.extend_from_slice(MESSAGE_NAME);
    out.extend_from_slice(&nonce.to_be_bytes());
    out.extend_from_slice(sealed);
    out
}

impl CurveDealer {
    pub(super) fn from_handshake(
        zmtp: ZmtpStream,
        curve_box: SalsaBox,
        short_nonce: u64,
        server_socket_type: Option<String>,
    ) -> Self {
        Self {
            zmtp,
            curve_box,
            short_nonce,
            last_server_nonce: 0,
            server_socket_type,
            pending_parts: Vec::new(),
            pending_parts_bytes: 0,
            pong_write_buf: Vec::new(),
            pong_write_pos: 0,
            last_rx: tokio::time::Instant::now(),
            pings: PingTracker::default(),
        }
    }

    /// The PING round trips seen since the last call (and clears them).
    pub fn take_ping_samples(&mut self) -> PingSamples {
        self.pings.take()
    }

    /// How long nothing has arrived from the peer, not even a heartbeat.
    pub fn silent_for(&self) -> Duration {
        self.last_rx.elapsed()
    }

    /// `Socket-Type` advertised by the peer in its `READY` command.
    pub fn server_socket_type(&self) -> Option<&str> {
        self.server_socket_type.as_deref()
    }

    /// Send one multipart message; the final part clears the MORE flag.
    pub async fn send(&mut self, parts: &[&[u8]]) -> Result<(), CurveError> {
        let deadline = tokio::time::Instant::now() + DEFAULT_WRITE_TIMEOUT;
        with_deadline(deadline, self.flush_pong_buf()).await??;
        let last = parts.len().saturating_sub(1);
        for (idx, part) in parts.iter().enumerate() {
            let mut plain = Vec::with_capacity(part.len() + 1);
            plain.push(if idx == last { 0u8 } else { ZMTP_FLAG_MORE });
            plain.extend_from_slice(part);
            with_deadline(deadline, self.write_message(&plain)).await??;
        }
        Ok(())
    }

    /// Next application message (heartbeats are answered and skipped).
    ///
    /// Cancellation safe: partial frames, in-progress multipart messages, and
    /// queued `PONG` replies are all persisted on `self` across `.await` points.
    pub async fn recv(&mut self) -> Result<Vec<Vec<u8>>, CurveError> {
        // Finish flushing any PONG left partially written by a previously
        // cancelled `recv()` before reading further frames.
        with_timeout(DEFAULT_WRITE_TIMEOUT, self.flush_pong_buf()).await??;

        loop {
            let frame = self.zmtp.read_frame().await?;
            self.last_rx = tokio::time::Instant::now();
            if frame.flags & ZMTP_FLAG_COMMAND != 0 && frame.body.starts_with(ERROR_NAME) {
                return Err(CurveError::Protocol(format!(
                    "peer ERROR: {}",
                    zmtp_error_reason(&frame.body)
                )));
            }
            // Plaintext ZMTP 3.1 heartbeats: some peers ping the
            // DEALER *outside* MESSAGE boxes with a bare command frame
            // (`04 "PING" <ttl_hi> <ttl_lo> [ctx...]`). Answer immediately
            // with a plain PONG carrying the same context via the
            // resumable write buffer so cancellation cannot corrupt the stream.
            if frame.flags & ZMTP_FLAG_COMMAND != 0
                && frame.body.starts_with(PING_NAME)
                && frame.body.len() >= PING_NAME.len() + 2
            {
                let context = &frame.body[PING_NAME.len() + 2..];
                let pong = encode_frame(ZMTP_FLAG_COMMAND, &build_pong(context));
                self.pong_write_buf.extend_from_slice(&pong);
                with_timeout(DEFAULT_WRITE_TIMEOUT, self.flush_pong_buf()).await??;
                continue;
            }
            if frame.flags & ZMTP_FLAG_COMMAND != 0 && frame.body.starts_with(PONG_NAME) {
                self.pings.on_pong(self.last_rx);
                continue;
            }
            if !frame.body.starts_with(MESSAGE_NAME) {
                continue;
            }

            let plain = self.unseal_message(&frame.body)?;
            let Some((&flags, payload)) = plain.split_first() else {
                return Err(truncated());
            };
            if flags & ZMTP_FLAG_COMMAND != 0 {
                self.handle_heartbeat(payload).await?;
                continue;
            }
            // FW 4.1.19 wraps its ZMTP heartbeats in MESSAGE boxes with the
            // *data* flags octet (`0x00`) instead of COMMAND (`0x04`). Intercept
            // standalone PING/PONG frames when not in the middle of a multipart
            // message so they never leak to the application.
            if self.pending_parts.is_empty()
                && flags & ZMTP_FLAG_MORE == 0
                && ((payload.starts_with(PING_NAME) && payload.len() >= PING_NAME.len() + 2)
                    || payload.starts_with(PONG_NAME))
            {
                self.handle_heartbeat(payload).await?;
                continue;
            }

            if self.pending_parts.len() >= MAX_MULTIPART_FRAMES {
                self.pending_parts.clear();
                self.pending_parts_bytes = 0;
                return Err(CurveError::Protocol(format!(
                    "multipart message exceeded {MAX_MULTIPART_FRAMES} frames"
                )));
            }
            let Some(next_bytes) = self
                .pending_parts_bytes
                .checked_add(payload.len())
                .filter(|&total| total <= MAX_MULTIPART_BYTES)
            else {
                self.pending_parts.clear();
                self.pending_parts_bytes = 0;
                return Err(CurveError::Protocol(format!(
                    "multipart message exceeded {MAX_MULTIPART_BYTES} bytes"
                )));
            };

            self.pending_parts.push(payload.to_vec());
            self.pending_parts_bytes = next_bytes;
            if flags & ZMTP_FLAG_MORE == 0 {
                self.pending_parts_bytes = 0;
                return Ok(std::mem::take(&mut self.pending_parts));
            }
        }
    }

    /// Send an scrambled ZMTP `PING` (the peer's `PONG` is consumed later).
    pub async fn ping(&mut self) -> Result<(), CurveError> {
        let deadline = tokio::time::Instant::now() + DEFAULT_WRITE_TIMEOUT;
        with_deadline(deadline, self.flush_pong_buf()).await??;
        let plain = command_plaintext(&build_ping(PING_TTL_DECISEC, &[]));
        with_deadline(deadline, self.write_message(&plain)).await??;
        self.pings.on_ping_sent(tokio::time::Instant::now());
        Ok(())
    }

    // -- internals -------------------------------------------------------

    /// Drain `pong_write_buf` using single-step `write_some` calls so dropping
    /// the future mid-flush preserves the exact byte offset.
    async fn flush_pong_buf(&mut self) -> Result<(), CurveError> {
        while self.pong_write_pos < self.pong_write_buf.len() {
            let n = self
                .zmtp
                .write_some(&self.pong_write_buf[self.pong_write_pos..])
                .await?;
            self.pong_write_pos += n;
        }
        if !self.pong_write_buf.is_empty() {
            self.pong_write_buf.clear();
            self.pong_write_pos = 0;
        }
        Ok(())
    }

    /// Answer an scrambled `PING` with a `PONG` queued through the cancel-safe
    /// write buffer; a `PONG` only closes the PING round-trip sample.
    async fn handle_heartbeat(&mut self, payload: &[u8]) -> Result<(), CurveError> {
        if payload.starts_with(PING_NAME) && payload.len() >= PING_NAME.len() + 2 {
            let context = &payload[PING_NAME.len() + 2..];
            let frame = self.seal_message_frame(&command_plaintext(&build_pong(context)))?;
            self.pong_write_buf.extend_from_slice(&frame);
            with_timeout(DEFAULT_WRITE_TIMEOUT, self.flush_pong_buf()).await??;
        } else if payload.starts_with(PONG_NAME) {
            self.pings.on_pong(self.last_rx);
        }
        Ok(())
    }

    /// Seal `plain` into a wire-ready MESSAGE frame and advance the client
    /// short nonce (guarding against `u64` overflow).
    fn seal_message_frame(&mut self, plain: &[u8]) -> Result<Vec<u8>, CurveError> {
        let nonce = self.short_nonce;
        let next_nonce = nonce
            .checked_add(1)
            .ok_or_else(|| CurveError::Seal("client nonce exhausted".into()))?;
        let sealed = self
            .curve_box
            .encrypt(
                &box_nonce(BOX_PREFIX_MSG_CLIENT, &nonce.to_be_bytes())?,
                plain,
            )
            .map_err(curve_error)?;
        self.short_nonce = next_nonce;
        Ok(encode_message_frame(nonce, &sealed))
    }

    /// Seal `plain` in a MESSAGE box and push it onto the wire.
    async fn write_message(&mut self, plain: &[u8]) -> Result<(), CurveError> {
        let frame = self.seal_message_frame(plain)?;
        self.zmtp.write_all(&frame).await
    }

    /// Open a MESSAGE box, rejecting replayed/regressed server nonces.
    ///
    /// `last_server_nonce` is updated only after seal verification succeeds
    /// so a tampered frame cannot poison the nonce window.
    fn unseal_message(&mut self, body: &[u8]) -> Result<Vec<u8>, CurveError> {
        let rest = body
            .strip_prefix(MESSAGE_NAME)
            .ok_or_else(|| CurveError::Protocol("frame is not a MESSAGE".to_string()))?;
        if rest.len() < SHORT_NONCE_LEN {
            return Err(truncated());
        }
        let (nonce_bytes, sealed) = rest.split_at(SHORT_NONCE_LEN);
        let nonce = decode_u64_be(nonce_bytes)?;
        if nonce <= self.last_server_nonce {
            return Err(CurveError::Protocol(format!(
                "server nonce {nonce} does not advance past {}",
                self.last_server_nonce
            )));
        }
        let plain = self
            .curve_box
            .decrypt(&box_nonce(BOX_PREFIX_MSG_SERVER, nonce_bytes)?, sealed)
            .map_err(curve_error)?;
        self.last_server_nonce = nonce;
        Ok(plain)
    }
}

#[cfg(test)]
mod ping_tests {
    use super::*;

    fn at(base: tokio::time::Instant, ms: u64) -> tokio::time::Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn a_pong_closes_the_ping_in_flight() {
        let t0 = tokio::time::Instant::now();
        let mut t = PingTracker::default();
        t.on_ping_sent(t0);
        t.on_pong(at(t0, 4));
        let s = t.take();
        assert_eq!((s.sent, s.missed), (1, 0));
        assert_eq!(s.rtts, vec![Duration::from_millis(4)]);
        assert_eq!(t.take(), PingSamples::default(), "take clears");
    }

    #[test]
    fn a_pong_without_a_ping_is_dropped() {
        let t0 = tokio::time::Instant::now();
        let mut t = PingTracker::default();
        t.on_pong(t0);
        t.on_ping_sent(t0);
        t.on_pong(at(t0, 2));
        t.on_pong(at(t0, 3)); // a second PONG for one PING
        assert_eq!(t.take().rtts, vec![Duration::from_millis(2)]);
    }

    #[test]
    fn an_unanswered_ping_counts_as_missed_when_the_next_goes_out() {
        let t0 = tokio::time::Instant::now();
        let mut t = PingTracker::default();
        t.on_ping_sent(t0);
        t.on_ping_sent(at(t0, 1000));
        t.on_pong(at(t0, 1005));
        let s = t.take();
        assert_eq!((s.sent, s.missed), (2, 1));
        assert_eq!(s.rtts, vec![Duration::from_millis(5)]);
    }

    #[test]
    fn the_sample_list_is_bounded_and_keeps_the_newest() {
        let t0 = tokio::time::Instant::now();
        let mut t = PingTracker::default();
        for i in 0..(MAX_PING_SAMPLES as u64 + 5) {
            t.on_ping_sent(at(t0, i * 10));
            t.on_pong(at(t0, i * 10 + i));
        }
        let s = t.take();
        assert_eq!(s.rtts.len(), MAX_PING_SAMPLES);
        assert_eq!(
            *s.rtts.last().unwrap(),
            Duration::from_millis(MAX_PING_SAMPLES as u64 + 4)
        );
    }
}
