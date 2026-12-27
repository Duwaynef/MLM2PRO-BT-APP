//! Pureplay Connect wire format: frame building, parsing and the CRC32C the
//! specification calls for. Pure encoding and decoding, no I/O.
//!
//! Written from the Pureplay Connect specification (see
//! `licenses/THIRD_PARTY_NOTICES.md`); the byte examples of its section 10 are used as
//! expected values in the tests below. No code from the specification
//! repository is used.

/// Frame magic: "P", "L".
pub const MAGIC: [u8; 2] = [0x50, 0x4C];
/// The protocol version this device speaks.
pub const VERSION: u8 = 1;
/// Header bytes before the payload.
pub const HEADER: usize = 7;
/// CRC trailer bytes after the payload.
pub const CRC_LEN: usize = 4;
/// The largest payload the length field can carry.
#[allow(dead_code)] // Tests and the decoder bound use it.
pub const MAX_PAYLOAD: usize = u16::MAX as usize;

// Message types (device to host).
pub const HELLO: u8 = 0x01;
pub const HEARTBEAT: u8 = 0x02;
pub const STRICT_MODE_ACK: u8 = 0x04;
pub const BALL_DATA: u8 = 0x10;
pub const CLUB_DATA: u8 = 0x11;
pub const READY_STATE: u8 = 0x12;
pub const ERROR: u8 = 0x1F;
// Message types (host to device).
pub const HELLO_ACK: u8 = 0x81;
pub const PING: u8 = 0x82;
pub const SET_CLUB_INFO: u8 = 0x90;
pub const SET_DETECT: u8 = 0x91;
pub const SET_BALL_TYPE: u8 = 0x92;
pub const SET_SHOT_CONTEXT: u8 = 0x93;
pub const SET_STRICT_MODE: u8 = 0x94;

/// Device capability bits we never set: no battery, no brand, no serial.
#[allow(dead_code)]
pub const CAP_BATTERY_POWERED: u16 = 1 << 4;
#[allow(dead_code)]
pub const CAP_HAS_BRAND_ID: u16 = 1 << 5;
#[allow(dead_code)]
pub const CAP_HAS_SERIAL_NUMBER: u16 = 1 << 6;

// ConnectionState / ReadyState values.
pub const CONNECTED: u8 = 2;
pub const NOT_READY: u8 = 0;
pub const READY: u8 = 1;

// Handedness.
#[allow(dead_code)] // Protocol vocabulary; the session maps it.
pub const RIGHT_HANDED: u8 = 0;
pub const LEFT_HANDED: u8 = 1;

/// The club value the host uses when it does not know the club.
#[allow(dead_code)] // Protocol vocabulary; tests pin it.
pub const CLUB_UNKNOWN: u8 = 255;
/// Battery 0xFF means unknown; we are on external power.
pub const BATTERY_UNKNOWN: u8 = 0xFF;

// Error codes.
pub const ERR_GENERIC: u16 = 0;
/// The host requires measured data only and we cannot confirm that.
#[allow(dead_code)] // Protocol vocabulary; the session answers with it.
pub const ERR_STRICT_MODE_REQUIRED: u16 = 2;
/// Another launch monitor is selected under the same brand.
pub const ERR_BRAND_REJECTED: u16 = 3;

// BallData validity bits.
pub const BALL_SPEED: u16 = 1 << 0;
pub const BALL_VLA: u16 = 1 << 1;
pub const BALL_HLA: u16 = 1 << 2;
pub const BALL_TOTAL_SPIN: u16 = 1 << 3;
pub const BALL_BACK_SPIN: u16 = 1 << 4;
pub const BALL_SIDE_SPIN: u16 = 1 << 5;
pub const BALL_SPIN_AXIS: u16 = 1 << 6;
// ClubData validity bits. Smash and impact are never sent by this device.
pub const CLUB_SPEED: u16 = 1 << 0;
#[allow(dead_code)]
pub const CLUB_SMASH: u16 = 1 << 1;
pub const CLUB_LOFT: u16 = 1 << 2;
pub const CLUB_FACE: u16 = 1 << 3;
pub const CLUB_PATH: u16 = 1 << 4;
pub const CLUB_ATTACK: u16 = 1 << 5;
#[allow(dead_code)]
pub const CLUB_IMPACT_X: u16 = 1 << 6;
#[allow(dead_code)]
pub const CLUB_IMPACT_Y: u16 = 1 << 7;

/// Payload sizes without the optional EstimatedMask.
pub const BALL_PAYLOAD: usize = 34;
pub const CLUB_PAYLOAD: usize = 38;

/// The OpenConnect club codes the drivers understand, by Pureplay club value
/// (0 Driver, 1-8 Wood2-9, 9-16 Hybrid2-9, 17-25 Iron1-9, 26-29 wedges,
/// 30 Putter). `None` for unknown values, including 255: no club change.
const CLUB_CODES: [&str; 31] = [
    "DR", "2W", "3W", "4W", "5W", "6W", "7W", "8W", "9W", "2H", "3H", "4H", "5H", "6H", "7H", "8H",
    "9H", "1I", "2I", "3I", "4I", "5I", "6I", "7I", "8I", "9I", "PW", "GW", "SW", "LW", "PT",
];

pub fn club_to_code(club: u8) -> Option<&'static str> {
    CLUB_CODES.get(club as usize).copied()
}

/// CRC-32C (Castagnoli), as the specification describes it: a const table,
/// reflected polynomial, initial and final XOR, stored little endian.
const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// A decoded ball flight reading. Fields with a clear validity bit are 0.
#[derive(Debug, Clone, PartialEq)]
pub struct BallData {
    pub shot_id: u32,
    pub valid: u16,
    /// `Some` when the device marks estimated values (test shots).
    pub estimated: Option<u16>,
    pub speed_ms: f32,
    pub vla: f32,
    pub hla: f32,
    pub total_spin: f32,
    pub back_spin: f32,
    pub side_spin: f32,
    pub spin_axis: f32,
}

/// A decoded club reading.
#[derive(Debug, Clone, PartialEq)]
pub struct ClubData {
    pub shot_id: u32,
    pub valid: u16,
    pub estimated: Option<u16>,
    pub speed_ms: f32,
    pub smash: f32,
    pub dynamic_loft: f32,
    pub face_angle: f32,
    pub club_path: f32,
    pub attack_angle: f32,
    pub impact_x: f32,
    pub impact_y: f32,
}

/// A decoded frame. The device only sends the first few; the rest keep the
/// door open for what a host may send later.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Hello {
        version: u8,
        caps: u16,
        name: String,
        firmware: String,
    },
    Heartbeat {
        connection: u8,
        ready: u8,
        battery: u8,
    },
    StrictModeAck {
        accepted: bool,
        reason: String,
    },
    BallData(Box<BallData>),
    ClubData(Box<ClubData>),
    ReadyState(u8),
    Error {
        code: u16,
        message: String,
    },
    HelloAck {
        version: u8,
    },
    Ping,
    SetClubInfo {
        handed: u8,
        club: u8,
    },
    SetDetect(u8),
    SetBallType(u8),
    SetShotContext(f32),
    SetStrictMode(bool),
    /// A type this version does not know: answer with an Error and carry on.
    Unknown(u8),
}

/// A payload too short or broken for its type. Longer payloads are fine: the
/// fields appended after the known ones are read as a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

fn need(payload: &[u8], size: usize, what: &'static str) -> Result<(), Malformed> {
    if payload.len() < size {
        return Err(Malformed(what));
    }
    Ok(())
}

fn f32_at(payload: &[u8], offset: usize) -> Result<f32, Malformed> {
    need(payload, offset + 4, "float beyond payload")?;
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&payload[offset..offset + 4]);
    Ok(f32::from_le_bytes(bytes))
}

fn string_at(payload: &[u8], offset: usize) -> Result<(String, usize), Malformed> {
    need(payload, offset + 1, "string length beyond payload")?;
    let len = payload[offset] as usize;
    need(payload, offset + 1 + len, "string beyond payload")?;
    let text = std::str::from_utf8(&payload[offset + 1..offset + 1 + len])
        .map_err(|_| Malformed("invalid UTF-8 string"))?;
    Ok((text.to_string(), offset + 1 + len))
}

/// Decode one frame payload. `kind` is the type byte.
pub fn decode(kind: u8, payload: &[u8]) -> Result<Message, Malformed> {
    match kind {
        HELLO => {
            need(payload, 3, "Hello payload too short")?;
            let (name, at) = string_at(payload, 3)?;
            let (firmware, _) = string_at(payload, at)?;
            Ok(Message::Hello {
                version: payload[0],
                caps: u16::from_le_bytes([payload[1], payload[2]]),
                name,
                firmware,
            })
        }
        HEARTBEAT => {
            need(payload, 3, "Heartbeat payload too short")?;
            Ok(Message::Heartbeat {
                connection: payload[0],
                ready: payload[1],
                battery: payload[2],
            })
        }
        STRICT_MODE_ACK => {
            let (reason, _) = string_at(payload, 1)?;
            Ok(Message::StrictModeAck {
                accepted: payload[0] != 0,
                reason,
            })
        }
        BALL_DATA => {
            need(payload, BALL_PAYLOAD, "BallData payload too short")?;
            let estimated = if payload.len() >= BALL_PAYLOAD + 2 {
                Some(u16::from_le_bytes([payload[34], payload[35]]))
            } else {
                None
            };
            Ok(Message::BallData(Box::new(BallData {
                shot_id: u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
                valid: u16::from_le_bytes([payload[4], payload[5]]),
                estimated,
                speed_ms: f32_at(payload, 6)?,
                vla: f32_at(payload, 10)?,
                hla: f32_at(payload, 14)?,
                total_spin: f32_at(payload, 18)?,
                back_spin: f32_at(payload, 22)?,
                side_spin: f32_at(payload, 26)?,
                spin_axis: f32_at(payload, 30)?,
            })))
        }
        CLUB_DATA => {
            need(payload, CLUB_PAYLOAD, "ClubData payload too short")?;
            let estimated = if payload.len() >= CLUB_PAYLOAD + 2 {
                Some(u16::from_le_bytes([payload[38], payload[39]]))
            } else {
                None
            };
            Ok(Message::ClubData(Box::new(ClubData {
                shot_id: u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
                valid: u16::from_le_bytes([payload[4], payload[5]]),
                estimated,
                speed_ms: f32_at(payload, 6)?,
                smash: f32_at(payload, 10)?,
                dynamic_loft: f32_at(payload, 14)?,
                face_angle: f32_at(payload, 18)?,
                club_path: f32_at(payload, 22)?,
                attack_angle: f32_at(payload, 26)?,
                impact_x: f32_at(payload, 30)?,
                impact_y: f32_at(payload, 34)?,
            })))
        }
        READY_STATE => {
            need(payload, 1, "ReadyState payload too short")?;
            Ok(Message::ReadyState(payload[0]))
        }
        ERROR => {
            need(payload, 2, "Error payload too short")?;
            let (message, _) = string_at(payload, 2)?;
            Ok(Message::Error {
                code: u16::from_le_bytes([payload[0], payload[1]]),
                message,
            })
        }
        HELLO_ACK => {
            need(payload, 1, "HelloAck payload too short")?;
            Ok(Message::HelloAck {
                version: payload[0],
            })
        }
        PING => Ok(Message::Ping),
        SET_CLUB_INFO => {
            need(payload, 2, "SetClubInfo payload too short")?;
            Ok(Message::SetClubInfo {
                handed: payload[0],
                club: payload[1],
            })
        }
        SET_DETECT => {
            need(payload, 1, "SetDetect payload too short")?;
            Ok(Message::SetDetect(payload[0]))
        }
        SET_BALL_TYPE => {
            need(payload, 1, "SetBallType payload too short")?;
            Ok(Message::SetBallType(payload[0]))
        }
        SET_SHOT_CONTEXT => Ok(Message::SetShotContext(f32_at(payload, 0)?)),
        SET_STRICT_MODE => {
            need(payload, 1, "SetStrictMode payload too short")?;
            Ok(Message::SetStrictMode(payload[0] != 0))
        }
        other => Ok(Message::Unknown(other)),
    }
}

/// One full frame, CRC included.
pub fn encode(message: &Message) -> Vec<u8> {
    let payload = payload_of(message);
    let kind = kind_of(message);
    let mut frame = Vec::with_capacity(HEADER + payload.len() + CRC_LEN);
    frame.extend_from_slice(&MAGIC);
    frame.push(VERSION);
    frame.push(0); // Reserved.
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    frame.extend_from_slice(&payload);
    frame.extend_from_slice(&crc32c(&frame).to_le_bytes());
    frame
}

fn kind_of(message: &Message) -> u8 {
    match message {
        Message::Hello { .. } => HELLO,
        Message::Heartbeat { .. } => HEARTBEAT,
        Message::StrictModeAck { .. } => STRICT_MODE_ACK,
        Message::BallData(_) => BALL_DATA,
        Message::ClubData(_) => CLUB_DATA,
        Message::ReadyState(_) => READY_STATE,
        Message::Error { .. } => ERROR,
        Message::HelloAck { .. } => HELLO_ACK,
        Message::Ping => PING,
        Message::SetClubInfo { .. } => SET_CLUB_INFO,
        Message::SetDetect(_) => SET_DETECT,
        Message::SetBallType(_) => SET_BALL_TYPE,
        Message::SetShotContext(_) => SET_SHOT_CONTEXT,
        Message::SetStrictMode(_) => SET_STRICT_MODE,
        Message::Unknown(kind) => *kind,
    }
}

fn push_string(frame: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    frame.push(bytes.len().min(255) as u8);
    frame.extend_from_slice(&bytes[..bytes.len().min(255)]);
}

fn payload_of(message: &Message) -> Vec<u8> {
    let mut payload = Vec::new();
    match message {
        Message::Hello {
            version,
            caps,
            name,
            firmware,
        } => {
            payload.push(*version);
            payload.extend_from_slice(&caps.to_le_bytes());
            push_string(&mut payload, name);
            push_string(&mut payload, firmware);
        }
        Message::Heartbeat {
            connection,
            ready,
            battery,
        } => {
            payload.push(*connection);
            payload.push(*ready);
            payload.push(*battery);
        }
        Message::StrictModeAck { accepted, reason } => {
            payload.push(u8::from(*accepted));
            push_string(&mut payload, reason);
        }
        Message::BallData(b) => {
            payload.extend_from_slice(&b.shot_id.to_le_bytes());
            payload.extend_from_slice(&b.valid.to_le_bytes());
            for value in [
                b.speed_ms,
                b.vla,
                b.hla,
                b.total_spin,
                b.back_spin,
                b.side_spin,
                b.spin_axis,
            ] {
                payload.extend_from_slice(&value.to_le_bytes());
            }
            if let Some(estimated) = b.estimated {
                payload.extend_from_slice(&estimated.to_le_bytes());
            }
        }
        Message::ClubData(c) => {
            payload.extend_from_slice(&c.shot_id.to_le_bytes());
            payload.extend_from_slice(&c.valid.to_le_bytes());
            for value in [
                c.speed_ms,
                c.smash,
                c.dynamic_loft,
                c.face_angle,
                c.club_path,
                c.attack_angle,
                c.impact_x,
                c.impact_y,
            ] {
                payload.extend_from_slice(&value.to_le_bytes());
            }
            if let Some(estimated) = c.estimated {
                payload.extend_from_slice(&estimated.to_le_bytes());
            }
        }
        Message::ReadyState(ready) => payload.push(*ready),
        Message::Error { code, message } => {
            payload.extend_from_slice(&code.to_le_bytes());
            push_string(&mut payload, message);
        }
        Message::HelloAck { version } => {
            payload.push(*version);
            payload.extend_from_slice(&0u16.to_le_bytes()); // HostCaps, reserved.
            payload.push(0); // Reserved.
        }
        Message::Ping => {}
        Message::SetClubInfo { handed, club } => {
            payload.push(*handed);
            payload.push(*club);
        }
        Message::SetDetect(mode) => payload.push(*mode),
        Message::SetBallType(kind) => payload.push(*kind),
        Message::SetShotContext(distance) => {
            payload.extend_from_slice(&distance.to_le_bytes());
        }
        Message::SetStrictMode(strict) => payload.push(u8::from(*strict)),
        Message::Unknown(_) => {}
    }
    payload
}

/// What the streaming decoder got out of some bytes: a complete frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// A complete frame: its type byte and payload.
    Frame(u8, Vec<u8>),
}

/// Bounded streaming frame decoder.
///
/// On a bad magic, version or CRC it drops one byte and resynchronises, as
/// the specification requires: the length field may be the corrupt part, or
/// the magic a false match inside other data, so skipping a whole frame can
/// swallow the start of the next good one. Incomplete frames wait; the buffer
/// never grows past one frame.
#[derive(Debug)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    resynced: usize,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            resynced: 0,
        }
    }

    /// Bytes dropped since the last [`take_resync_count`](Self::take_resync_count).
    pub fn take_resync_count(&mut self) -> usize {
        std::mem::take(&mut self.resynced)
    }

    /// Feed bytes in; complete frames and resync notes go to `out`, in order.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<Decoded>) {
        self.buf.extend_from_slice(chunk);
        loop {
            if self.buf.len() < MAGIC.len() {
                // At most one byte can start a magic; keep it and wait.
                if self.buf.len() == 1 && self.buf[0] != MAGIC[0] {
                    self.buf.clear();
                    self.resynced += 1;
                }
                return;
            }
            if self.buf[0] != MAGIC[0] || self.buf[1] != MAGIC[1] {
                self.buf.drain(0..1);
                self.resynced += 1;
                continue;
            }
            if self.buf.len() >= 3 && self.buf[2] != VERSION {
                // Bad version: this is not a frame of ours.
                self.buf.drain(0..1);
                self.resynced += 1;
                continue;
            }
            if self.buf.len() < 4 {
                return; // The version or reserved byte has not arrived.
            }
            if self.buf[3] != 0 {
                self.buf.drain(0..1);
                self.resynced += 1;
                continue;
            }
            if self.buf.len() < HEADER {
                return; // The length has not arrived yet.
            }
            let len = u16::from_le_bytes([self.buf[5], self.buf[6]]) as usize;
            let total = HEADER + len + CRC_LEN;
            if self.buf.len() < total {
                return; // Incomplete: wait for the rest.
            }
            let want = u32::from_le_bytes([
                self.buf[total - 4],
                self.buf[total - 3],
                self.buf[total - 2],
                self.buf[total - 1],
            ]);
            if crc32c(&self.buf[..total - CRC_LEN]) != want {
                self.buf.drain(0..1);
                self.resynced += 1;
                continue;
            }
            let kind = self.buf[4];
            let payload = self.buf[HEADER..total - CRC_LEN].to_vec();
            self.buf.drain(0..total);
            out.push(Decoded::Frame(kind, payload));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The byte examples of specification section 10, verbatim: one frame
    /// per non-empty line.
    fn frames(text: &str) -> Vec<Vec<u8>> {
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                line.split_whitespace()
                    .map(|hex| u8::from_str_radix(hex, 16).expect("hex byte"))
                    .collect::<Vec<u8>>()
            })
            .collect()
    }

    /// The single example frame of `text`.
    fn frame(text: &str) -> Vec<u8> {
        frames(text).remove(0)
    }

    #[test]
    fn crc_matches_the_specification() {
        // The Ping frame of section 10 carries its CRC.
        let ping = frame("50 4C 01 00 82 00 00 D0 A9 7C 7D");
        assert_eq!(
            crc32c(&ping[..7]),
            u32::from_le_bytes([0xD0, 0xA9, 0x7C, 0x7D])
        );
    }

    #[test]
    fn spec_examples_decode() {
        // BallData: ShotId 1, all valid, 64 m/s, 12.5, -1.5, 2500, 2450, -300, -6.98.
        let ball = frame(
            "50 4C 01 00 10 22 00 01 00 00 00 7F 00 00 00 80 42 00 00 48 41 \
             00 00 C0 BF 00 40 1C 45 00 20 19 45 00 00 96 C3 29 5C DF C0 72 2F 20 B3",
        );
        let mut out = Vec::new();
        FrameDecoder::new().push(&ball, &mut out);
        let Decoded::Frame(BALL_DATA, payload) = &out[0] else {
            panic!("not a BallData frame: {out:?}")
        };
        assert_eq!(payload.len(), BALL_PAYLOAD);
        let Message::BallData(b) = decode(BALL_DATA, payload).unwrap() else {
            panic!("wrong message")
        };
        assert_eq!(
            *b,
            BallData {
                shot_id: 1,
                valid: 0x007F,
                estimated: None,
                speed_ms: 64.0,
                vla: 12.5,
                hla: -1.5,
                total_spin: 2500.0,
                back_spin: 2450.0,
                side_spin: -300.0,
                spin_axis: -6.98,
            }
        );
        assert!((b.spin_axis - (-6.98_f32)).abs() < 1e-4);

        // ClubData: ShotId 1, all valid, 47.5 m/s, 1.347, 14.2, -0.8, 2.1, -3.4, 5, -2.
        let club = frame(
            "50 4C 01 00 11 26 00 01 00 00 00 FF 00 00 00 3E 42 7F 6A AC 3F \
             33 33 63 41 CD CC 4C BF 66 66 06 40 9A 99 59 C0 00 00 A0 40 00 00 00 C0 5D D2 D9 F1",
        );
        let mut out = Vec::new();
        FrameDecoder::new().push(&club, &mut out);
        let Decoded::Frame(CLUB_DATA, payload) = &out[0] else {
            panic!("not a ClubData frame: {out:?}")
        };
        let Message::ClubData(c) = decode(CLUB_DATA, payload).unwrap() else {
            panic!("wrong message")
        };
        assert_eq!(c.shot_id, 1);
        assert_eq!(c.valid, 0x00FF);
        assert_eq!(c.estimated, None);
        assert!((c.speed_ms - 47.5).abs() < 1e-4);
        assert!((c.smash - 1.347).abs() < 1e-3);
        assert!((c.dynamic_loft - 14.2).abs() < 1e-4);
        assert!((c.face_angle - (-0.8)).abs() < 1e-4);
        assert!((c.club_path - 2.1).abs() < 1e-4);
        assert!((c.attack_angle - (-3.4)).abs() < 1e-4);
        assert_eq!(c.impact_x, 5.0);
        assert_eq!(c.impact_y, -2.0);

        // Hello, HelloAck, Ping, SetShotContext, SetStrictMode, StrictModeAck, Error.
        let hello =
            frame("50 4C 01 00 01 0F 00 01 10 00 07 41 43 4D 45 20 4C 4D 03 31 2E 30 C0 C9 B1 D0");
        let mut out = Vec::new();
        FrameDecoder::new().push(&hello, &mut out);
        let Decoded::Frame(HELLO, payload) = &out[0] else {
            panic!("not Hello")
        };
        assert_eq!(
            decode(HELLO, payload).unwrap(),
            Message::Hello {
                version: 1,
                caps: 0x0010,
                name: "ACME LM".into(),
                firmware: "1.0".into(),
            }
        );

        let hello_ack = frame("50 4C 01 00 81 04 00 01 00 00 00 64 CA B4 DA");
        let mut out = Vec::new();
        FrameDecoder::new().push(&hello_ack, &mut out);
        let Decoded::Frame(HELLO_ACK, payload) = &out[0] else {
            panic!("not HelloAck")
        };
        assert_eq!(
            decode(HELLO_ACK, payload).unwrap(),
            Message::HelloAck { version: 1 }
        );

        let ping = frame("50 4C 01 00 82 00 00 D0 A9 7C 7D");
        let mut out = Vec::new();
        FrameDecoder::new().push(&ping, &mut out);
        let Decoded::Frame(PING, payload) = &out[0] else {
            panic!("not Ping")
        };
        assert!(payload.is_empty());
        assert_eq!(decode(PING, payload).unwrap(), Message::Ping);

        let contexts = frames(
            "50 4C 01 00 93 04 00 00 80 0E 43 6B C8 7B 66\n\
             50 4C 01 00 93 04 00 00 00 00 00 EA C3 AC 4B",
        );
        let mut out = Vec::new();
        let mut decoder = FrameDecoder::new();
        for frame in &contexts {
            decoder.push(frame, &mut out);
        }
        assert_eq!(out.len(), 2, "both SetShotContext frames");
        let Decoded::Frame(_, payload) = &out[0];
        let Message::SetShotContext(first) = decode(SET_SHOT_CONTEXT, payload).unwrap() else {
            panic!()
        };
        assert!((first - 142.5).abs() < 1e-3);
        let Decoded::Frame(_, payload) = &out[1];
        assert_eq!(
            decode(SET_SHOT_CONTEXT, payload).unwrap(),
            Message::SetShotContext(0.0)
        );

        let strict = frames(
            "50 4C 01 00 94 01 00 01 61 7C D8 FB\n\
             50 4C 01 00 94 01 00 00 62 FF B3 09",
        );
        let mut out = Vec::new();
        let mut decoder = FrameDecoder::new();
        for frame in &strict {
            decoder.push(frame, &mut out);
        }
        assert_eq!(out.len(), 2);
        let Decoded::Frame(_, payload) = &out[0];
        assert_eq!(
            decode(SET_STRICT_MODE, payload).unwrap(),
            Message::SetStrictMode(true)
        );
        let Decoded::Frame(_, payload) = &out[1];
        assert_eq!(
            decode(SET_STRICT_MODE, payload).unwrap(),
            Message::SetStrictMode(false)
        );

        let acks = frames(
            "50 4C 01 00 04 02 00 01 00 FA A6 89 42\n\
             50 4C 01 00 04 0F 00 00 0D 4E 6F 74 20 73 75 70 70 6F 72 74 65 64 1B 9D FD 27",
        );
        let mut out = Vec::new();
        let mut decoder = FrameDecoder::new();
        for frame in &acks {
            decoder.push(frame, &mut out);
        }
        let Decoded::Frame(_, payload) = &out[0];
        assert_eq!(
            decode(STRICT_MODE_ACK, payload).unwrap(),
            Message::StrictModeAck {
                accepted: true,
                reason: String::new()
            }
        );
        let Decoded::Frame(_, payload) = &out[1];
        assert_eq!(
            decode(STRICT_MODE_ACK, payload).unwrap(),
            Message::StrictModeAck {
                accepted: false,
                reason: "Not supported".into()
            }
        );

        let error = frame(
            "50 4C 01 00 1F 17 00 02 00 14 53 74 72 69 63 74 20 6D 6F 64 65 20 72 65 71 \
             75 69 72 65 64 31 B3 14 C5",
        );
        let mut out = Vec::new();
        FrameDecoder::new().push(&error, &mut out);
        let Decoded::Frame(ERROR, payload) = &out[0] else {
            panic!("not Error")
        };
        assert_eq!(
            decode(ERROR, payload).unwrap(),
            Message::Error {
                code: ERR_STRICT_MODE_REQUIRED,
                message: "Strict mode required".into()
            }
        );
    }

    #[test]
    fn spec_examples_encode_back_to_the_same_bytes() {
        // Every example decodes and encodes back to its exact bytes.
        let examples = [
            (
                "50 4C 01 00 10 22 00 01 00 00 00 7F 00 00 00 80 42 00 00 48 41 \
              00 00 C0 BF 00 40 1C 45 00 20 19 45 00 00 96 C3 29 5C DF C0 72 2F 20 B3",
            ),
            (
                "50 4C 01 00 11 26 00 01 00 00 00 FF 00 00 00 3E 42 7F 6A AC 3F \
              33 33 63 41 CD CC 4C BF 66 66 06 40 9A 99 59 C0 00 00 A0 40 00 00 00 C0 5D D2 D9 F1",
            ),
            ("50 4C 01 00 01 0F 00 01 10 00 07 41 43 4D 45 20 4C 4D 03 31 2E 30 C0 C9 B1 D0",),
            ("50 4C 01 00 81 04 00 01 00 00 00 64 CA B4 DA",),
            ("50 4C 01 00 82 00 00 D0 A9 7C 7D",),
            ("50 4C 01 00 93 04 00 00 80 0E 43 6B C8 7B 66",),
            ("50 4C 01 00 93 04 00 00 00 00 00 EA C3 AC 4B",),
            ("50 4C 01 00 94 01 00 01 61 7C D8 FB",),
            ("50 4C 01 00 94 01 00 00 62 FF B3 09",),
            ("50 4C 01 00 04 02 00 01 00 FA A6 89 42",),
            ("50 4C 01 00 04 0F 00 00 0D 4E 6F 74 20 73 75 70 70 6F 72 74 65 64 1B 9D FD 27",),
            (
                "50 4C 01 00 1F 17 00 02 00 14 53 74 72 69 63 74 20 6D 6F 64 65 20 72 65 71 \
              75 69 72 65 64 31 B3 14 C5",
            ),
        ];
        for (text,) in examples {
            let want = frame(text);
            let mut out = Vec::new();
            FrameDecoder::new().push(&want, &mut out);
            let [Decoded::Frame(kind, payload)] = out.as_slice() else {
                panic!("not one frame: {text}")
            };
            let message = decode(*kind, payload).unwrap_or_else(|e| panic!("{e:?}"));
            let got = encode(&message);
            assert_eq!(got, want, "round trip of {text}");
        }
    }

    #[test]
    fn decoder_resyncs_after_garbage_and_corruption() {
        let good = encode(&Message::SetDetect(1));
        let mut out = Vec::new();
        let mut decoder = FrameDecoder::new();

        // Garbage in front, one byte at a time: the frame still arrives.
        let mut stream = vec![0xDE, 0xAD, 0x50, 0x50, 0x4C, 0x02]; // bad version too
        stream.extend_from_slice(&good);
        decoder.push(&stream, &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(decoder.take_resync_count() >= 4);

        // A corrupt length makes the frame end in the wrong place: its CRC
        // fails, one byte is dropped, and the frame behind it is still found.
        let mut corrupt = good.clone();
        corrupt[5] = 0x03; // length too small for this payload
        corrupt[6] = 0x00;
        let mut stream = corrupt;
        stream.extend_from_slice(&good);
        let mut out = Vec::new();
        decoder.push(&stream, &mut out);
        assert!(
            out.iter()
                .any(|d| matches!(d, Decoded::Frame(SET_DETECT, _))),
            "{out:?}"
        );
        assert!(decoder.take_resync_count() > 0);

        // A flipped CRC byte drops one byte and finds the frame again.
        let mut broken = encode(&Message::SetDetect(0));
        let last = broken.len() - 1;
        broken[last] ^= 0xFF;
        let mut stream = broken;
        stream.extend_from_slice(&good);
        let mut out = Vec::new();
        decoder.push(&stream, &mut out);
        assert!(
            out.iter()
                .any(|d| matches!(d, Decoded::Frame(t, _) if *t == SET_DETECT)),
            "{out:?}"
        );
    }

    #[test]
    fn decoder_waits_for_split_frames_and_stays_bounded() {
        let frame = encode(&Message::SetClubInfo {
            handed: RIGHT_HANDED,
            club: 0,
        });
        let mut out = Vec::new();
        let mut decoder = FrameDecoder::new();
        // One byte at a time: nothing until the whole frame is there.
        for (i, byte) in frame.iter().enumerate() {
            decoder.push(&[*byte], &mut out);
            if i + 1 < frame.len() {
                assert!(out.is_empty(), "early frame at byte {i}");
            }
        }
        assert_eq!(out.len(), 1);
        let Decoded::Frame(SET_CLUB_INFO, payload) = &out[0] else {
            panic!()
        };
        assert_eq!(
            decode(SET_CLUB_INFO, payload).unwrap(),
            Message::SetClubInfo {
                handed: RIGHT_HANDED,
                club: 0
            }
        );

        // A huge claimed length waits, but the buffer stays bounded.
        out.clear();
        let mut huge = Vec::new();
        huge.extend_from_slice(&MAGIC);
        huge.push(VERSION);
        huge.push(0);
        huge.push(SET_DETECT);
        huge.extend_from_slice(&0xFFFFu16.to_le_bytes());
        decoder.push(&huge, &mut out);
        assert!(out.is_empty());
        assert!(decoder.buf.len() <= HEADER + MAX_PAYLOAD + CRC_LEN);
        // Feed the rest: the frame completes. The CRC covers the header and
        // the payload.
        let mut rest = vec![0u8; MAX_PAYLOAD + CRC_LEN];
        let mut covered = huge.clone();
        covered.extend_from_slice(&rest[..MAX_PAYLOAD]);
        let crc = crc32c(&covered).to_le_bytes();
        rest[MAX_PAYLOAD..].copy_from_slice(&crc);
        decoder.push(&rest, &mut out);
        assert!(out
            .iter()
            .any(|d| matches!(d, Decoded::Frame(SET_DETECT, _))));
    }

    #[test]
    fn longer_payloads_are_accepted_and_short_ones_rejected() {
        // BallData with two extra bytes (a field appended later): prefix read.
        let mut long = vec![0u8; BALL_PAYLOAD + 2];
        long[0] = 7; // ShotId 7
        long[4] = 0x01; // speed valid
        let msg = decode(BALL_DATA, &long).unwrap();
        let Message::BallData(b) = msg else { panic!() };
        assert_eq!(b.shot_id, 7);
        assert_eq!(b.estimated, Some(0));

        // One byte short: rejected.
        assert!(decode(BALL_DATA, &long[..BALL_PAYLOAD - 1]).is_err());
        assert!(decode(CLUB_DATA, &[0u8; CLUB_PAYLOAD - 1]).is_err());
        assert!(decode(SET_CLUB_INFO, &[0u8; 1]).is_err());
        assert!(decode(ERROR, &[0u8; 1]).is_err());
    }

    #[test]
    fn club_codes_cover_every_value() {
        // 0 Driver, 1-8 Wood2-9, 9-16 Hybrid2-9, 17-25 Iron1-9, wedges, putter.
        let expected = [
            "DR", "2W", "3W", "4W", "5W", "6W", "7W", "8W", "9W", "2H", "3H", "4H", "5H", "6H",
            "7H", "8H", "9H", "1I", "2I", "3I", "4I", "5I", "6I", "7I", "8I", "9I", "PW", "GW",
            "SW", "LW", "PT",
        ];
        assert_eq!(expected.len(), 31);
        for (club, code) in expected.iter().enumerate() {
            assert_eq!(club_to_code(club as u8).unwrap(), *code, "club {club}");
        }
        // 255 and everything beyond 30: unknown, no club change.
        assert_eq!(club_to_code(CLUB_UNKNOWN), None);
        assert_eq!(club_to_code(31), None);
        assert_eq!(club_to_code(200), None);
    }

    /// One scan of the decoder over a large stream stays linear and bounded.
    #[test]
    fn decoder_never_grows_without_bound() {
        let frame = encode(&Message::Heartbeat {
            connection: CONNECTED,
            ready: NOT_READY,
            battery: BATTERY_UNKNOWN,
        });
        let mut decoder = FrameDecoder::new();
        let mut out = Vec::new();
        // 1000 frames with garbage between them.
        for i in (0..1000u32).map(|i| i as u8) {
            let mut chunk = vec![i, !i, 0x50];
            chunk.extend_from_slice(&frame);
            decoder.push(&chunk, &mut out);
            assert!(decoder.buf.len() <= frame.len() + 4);
        }
        let frames = out
            .iter()
            .filter(|d| matches!(d, Decoded::Frame(HEARTBEAT, _)))
            .count();
        assert_eq!(frames, 1000, "{frames}");
    }
}
