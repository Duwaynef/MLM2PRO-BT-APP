//! ZMTP 3.0 framing, greeting, metadata properties, heartbeats, and
//! cursor-buffered [`ZmtpStream`].

use std::io::ErrorKind;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{overflow, truncated, CurveError};

// ---------------------------------------------------------------------------
// Protocol constants
// ---------------------------------------------------------------------------

/// ZMTP 3.0 frame flags.
pub(crate) const ZMTP_FLAG_MORE: u8 = 0x01;
pub(crate) const ZMTP_FLAG_LONG: u8 = 0x02;
pub(crate) const ZMTP_FLAG_COMMAND: u8 = 0x04;

/// First byte of a ZMTP 3.0 greeting.
pub(crate) const ZMTP_SIGNATURE: u8 = 0xFF;
pub(crate) const ZMTP_GREETING_LEN: usize = 64;
pub(crate) const ZMTP_MAJOR_VERSION: u8 = 3;
/// Guard against a hostile/buggy peer allocating unbounded buffers.
pub(crate) const ZMTP_MAX_FRAME: usize = 1024 * 1024;
/// Read granularity of the socket reader.
const RECV_CHUNK: usize = 8 * 1024;

/// ZMTP command names (leading octet is the name length).
pub(crate) const ERROR_NAME: &[u8] = b"\x05ERROR";
pub(crate) const READY_NAME: &[u8] = b"\x05READY";
pub(crate) const PING_NAME: &[u8] = b"\x04PING";
pub(crate) const PONG_NAME: &[u8] = b"\x04PONG";

/// Heartbeat TTL in deciseconds (50 ds == 5000 ms).
pub(crate) const PING_TTL_DECISEC: u16 = 50;

// ---------------------------------------------------------------------------
// Properties & heartbeats
// ---------------------------------------------------------------------------

/// One ZMTP property: `name_len u8` + name + `value_len u32` (big endian) + value.
pub(crate) fn zmtp_property(name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + name.len() + 4 + value.len());
    out.push(name.len() as u8);
    out.extend_from_slice(name);
    out.extend_from_slice(&(value.len() as u32).to_be_bytes());
    out.extend_from_slice(value);
    out
}

/// Parse the property list carried by a ZMTP `READY` command.
pub(crate) fn parse_properties(buf: &[u8]) -> Result<Vec<(String, Vec<u8>)>, CurveError> {
    let mut props = Vec::new();
    let mut i = 0usize;

    while i < buf.len() {
        let name_len = usize::from(*buf.get(i).ok_or_else(truncated)?);
        i += 1;

        let name_end = i.checked_add(name_len).ok_or_else(overflow)?;
        let name = buf.get(i..name_end).ok_or_else(truncated)?.to_vec();
        i = name_end;

        let len_end = i.checked_add(4).ok_or_else(overflow)?;
        let len_bytes: [u8; 4] = buf
            .get(i..len_end)
            .ok_or_else(truncated)?
            .try_into()
            .map_err(|_| truncated())?;
        i = len_end;
        let value_len = u32::from_be_bytes(len_bytes) as usize;

        let value_end = i.checked_add(value_len).ok_or_else(overflow)?;
        let value = buf.get(i..value_end).ok_or_else(truncated)?.to_vec();
        i = value_end;

        props.push((String::from_utf8_lossy(&name).into_owned(), value));
    }

    Ok(props)
}

/// `\x04PING` + TTL (deciseconds, big endian) + context.
///
/// This is only the *command body*: it must be handed to
/// [`command_plaintext`] so the MESSAGE plaintext starts with the flag octet.
pub(crate) fn build_ping(ttl_deciseconds: u16, context: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PING_NAME.len() + 2 + context.len());
    out.extend_from_slice(PING_NAME);
    out.extend_from_slice(&ttl_deciseconds.to_be_bytes());
    out.extend_from_slice(context);
    out
}

/// `\x04PONG` + the context echoed from the matching PING.
///
/// Like [`build_ping`] this is only the *command body*; wrap it with
/// [`command_plaintext`] before encrypting.
pub(crate) fn build_pong(context: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PONG_NAME.len() + context.len());
    out.extend_from_slice(PONG_NAME);
    out.extend_from_slice(context);
    out
}

/// Wrap a ZMTP command body into a complete MESSAGE plaintext.
///
/// Inside a CurveZMQ `MESSAGE` box the plaintext is *always*
/// `flags (0x00 data / 0x01 MORE / 0x04 COMMAND) || payload`. Dropping the
/// leading octet would make the peer read the command name length prefix
/// (`0x04` of `\x04PING` / `\x04PONG`) as the flags byte, so every command
/// (heartbeats included) is prefixed here instead of at the call sites.
pub(crate) fn command_plaintext(command: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(command.len() + 1);
    out.push(ZMTP_FLAG_COMMAND);
    out.extend_from_slice(command);
    out
}

// ---------------------------------------------------------------------------
// ZMTP 3.0 framing
// ---------------------------------------------------------------------------

/// A decoded ZMTP frame.
#[derive(Debug, Clone)]
pub(crate) struct RawFrame {
    pub(crate) flags: u8,
    pub(crate) body: Vec<u8>,
    /// Total number of bytes consumed from the stream (header + body).
    pub(crate) total: usize,
}

/// Encode one ZMTP frame. Bodies of 255 octets or less use the short form.
pub(crate) fn encode_frame(flags: u8, body: &[u8]) -> Vec<u8> {
    if body.len() <= 0xFF {
        let mut out = Vec::with_capacity(body.len() + 2);
        out.push(flags);
        out.push(body.len() as u8);
        out.extend_from_slice(body);
        out
    } else {
        let mut out = Vec::with_capacity(body.len() + 9);
        out.push(flags | ZMTP_FLAG_LONG);
        out.extend_from_slice(&(body.len() as u64).to_be_bytes());
        out.extend_from_slice(body);
        out
    }
}

/// Try to decode one frame from `buf`; `Ok(None)` means "need more bytes".
pub(crate) fn decode_frame(buf: &[u8]) -> Result<Option<RawFrame>, CurveError> {
    if buf.is_empty() {
        return Ok(None);
    }

    let flags = buf[0];
    let long = flags & ZMTP_FLAG_LONG != 0;
    let header_len = if long { 9 } else { 2 };
    if buf.len() < header_len {
        return Ok(None);
    }

    let size = if long {
        let mut eight = [0u8; 8];
        eight.copy_from_slice(&buf[1..9]);
        u64::from_be_bytes(eight)
    } else {
        u64::from(buf[1])
    };

    if size > ZMTP_MAX_FRAME as u64 {
        return Err(CurveError::Protocol(format!(
            "zmtp frame of {size} bytes exceeds the {ZMTP_MAX_FRAME} byte limit"
        )));
    }

    let size = size as usize;
    if buf.len() < header_len + size {
        return Ok(None);
    }

    Ok(Some(RawFrame {
        flags,
        body: buf[header_len..header_len + size].to_vec(),
        total: header_len + size,
    }))
}

// ---------------------------------------------------------------------------
// Greeting & ERROR
// ---------------------------------------------------------------------------

/// Build a 64 byte ZMTP 3.0 greeting advertising `mechanism` (e.g. `b"CURVE"`
/// or `b"NULL"`).
pub(crate) fn build_greeting_for(mechanism: &[u8]) -> [u8; ZMTP_GREETING_LEN] {
    let mut g = [0u8; ZMTP_GREETING_LEN];
    g[0] = ZMTP_SIGNATURE;
    // g[1..9] stays zero (reserved).
    g[9] = 0x7F; // as-used version marker
    g[10] = ZMTP_MAJOR_VERSION;
    g[11] = 0; // minor
    let mech_len = mechanism.len().min(20);
    g[12..12 + mech_len].copy_from_slice(&mechanism[..mech_len]);
    // g[12 + mech_len..32] stays zero (mechanism padding), g[32] = 0 (not "as server"),
    // g[33..] stays zero (filler).
    g
}

/// The 64 byte ZMTP 3.0 greeting advertising `CURVE`.
pub(crate) fn build_greeting() -> [u8; ZMTP_GREETING_LEN] {
    build_greeting_for(b"CURVE")
}

/// Validate a 64 byte ZMTP 3.x peer greeting expecting `mechanism`.
pub(crate) fn validate_greeting_for(g: &[u8], mechanism: &[u8]) -> Result<(), CurveError> {
    if g.len() != ZMTP_GREETING_LEN {
        return Err(CurveError::Protocol(format!(
            "zmtp greeting is {} bytes, expected {ZMTP_GREETING_LEN}",
            g.len()
        )));
    }
    if g[0] != ZMTP_SIGNATURE {
        return Err(CurveError::Protocol(
            "peer greeting has a bad signature".to_string(),
        ));
    }
    if g[9] & 0x01 == 0 {
        return Err(CurveError::Protocol(
            "peer does not speak ZMTP 3.x".to_string(),
        ));
    }
    if g[10] < ZMTP_MAJOR_VERSION {
        return Err(CurveError::Protocol(format!(
            "peer offers ZMTP {}.{}, need >= 3.0",
            g[10], g[11]
        )));
    }
    if !g[12..32].starts_with(mechanism) {
        return Err(CurveError::Protocol(format!(
            "peer greeting does not advertise {}",
            String::from_utf8_lossy(mechanism)
        )));
    }
    Ok(())
}

pub(crate) fn validate_greeting(g: &[u8]) -> Result<(), CurveError> {
    validate_greeting_for(g, b"CURVE")
}

/// Readable reason carried by a ZMTP `ERROR` command.
pub(crate) fn zmtp_error_reason(body: &[u8]) -> String {
    let rest = body.get(ERROR_NAME.len()..).unwrap_or(&[]);
    if rest.is_empty() {
        return "unspecified".to_string();
    }
    let len = rest[0] as usize;
    let reason = if len < rest.len() {
        &rest[1..1 + len]
    } else {
        &rest[1..]
    };
    let text = String::from_utf8_lossy(reason).trim().to_string();
    if text.is_empty() {
        "unspecified".to_string()
    } else {
        text
    }
}

// ---------------------------------------------------------------------------
// Cursor-buffered socket reader/writer
// ---------------------------------------------------------------------------

/// Owned TCP connection plus its *unparsed* receive buffer.
///
/// The cursor `offset` is only advanced once a whole frame (or full greeting)
/// has been parsed, which keeps [`ZmtpStream::read_frame`] and
/// [`ZmtpStream::read_greeting`] cancellation safe while avoiding O(n)
/// `Vec::drain(..)` shifts on every frame.
pub(crate) struct ZmtpStream {
    pub(super) stream: TcpStream,
    buf: Vec<u8>,
    offset: usize,
}

impl ZmtpStream {
    pub(crate) fn new(stream: TcpStream) -> Self {
        ZmtpStream {
            stream,
            buf: Vec::with_capacity(RECV_CHUNK),
            offset: 0,
        }
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.offset..]
    }

    /// Advance the read cursor by `n` bytes, compacting only when empty or at
    /// least half consumed.
    fn consume(&mut self, n: usize) {
        self.offset += n;
        if self.offset == self.buf.len() {
            self.buf.clear();
            self.offset = 0;
        } else if self.offset >= self.buf.len() / 2 {
            let remaining = self.buf.len() - self.offset;
            self.buf.copy_within(self.offset.., 0);
            self.buf.truncate(remaining);
            self.offset = 0;
        }
    }

    pub(crate) async fn write_all(&mut self, data: &[u8]) -> Result<(), CurveError> {
        self.stream
            .write_all(data)
            .await
            .map_err(|e| CurveError::Io(e.to_string()))
    }

    /// Perform a single cancel-safe `poll_write` syscall, returning the exact
    /// number of bytes written (retries `EINTR`).
    pub(crate) async fn write_some(&mut self, data: &[u8]) -> Result<usize, CurveError> {
        loop {
            match self.stream.write(data).await {
                Ok(0) => {
                    return Err(CurveError::Io("socket closed while writing".to_string()));
                }
                Ok(n) => return Ok(n),
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(CurveError::Io(e.to_string())),
            }
        }
    }

    pub(crate) async fn write_frame(&mut self, flags: u8, body: &[u8]) -> Result<(), CurveError> {
        self.write_all(&encode_frame(flags, body)).await
    }

    /// Read whatever the socket has into the buffer (never consumes frames).
    async fn fill(&mut self) -> Result<(), CurveError> {
        let mut staging = [0u8; RECV_CHUNK];
        loop {
            match self.stream.read(&mut staging).await {
                Ok(0) => {
                    return Err(CurveError::Protocol(
                        "peer closed the connection".to_string(),
                    ))
                }
                Ok(n) => {
                    self.buf.extend_from_slice(&staging[..n]);
                    return Ok(());
                }
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(CurveError::Io(e.to_string())),
            }
        }
    }

    /// Read exactly one frame (cancellation safe).
    pub(crate) async fn read_frame(&mut self) -> Result<RawFrame, CurveError> {
        loop {
            if let Some(frame) = decode_frame(self.unread())? {
                self.consume(frame.total);
                return Ok(frame);
            }
            self.fill().await?;
        }
    }

    /// Read the 64 byte peer greeting (cancellation safe).
    pub(crate) async fn read_greeting(&mut self) -> Result<[u8; ZMTP_GREETING_LEN], CurveError> {
        while self.unread().len() < ZMTP_GREETING_LEN {
            self.fill().await?;
        }
        let mut out = [0u8; ZMTP_GREETING_LEN];
        out.copy_from_slice(&self.unread()[..ZMTP_GREETING_LEN]);
        self.consume(ZMTP_GREETING_LEN);
        Ok(out)
    }
}
