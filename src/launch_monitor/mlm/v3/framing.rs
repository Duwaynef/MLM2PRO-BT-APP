//! V3 Bluetooth packets. The first byte is the type:
//!
//! * `00` - a whole message;
//! * `01 00 00 total_hi total_lo` - first of `total` packets;
//! * `02 index_hi index_lo` - a middle packet, counting from 1;
//! * `03 index_hi index_lo` - the last packet.
//!
//! There is no checksum. A packet out of order drops the whole message.

use anyhow::{bail, Result};
use std::time::{Duration, Instant};

/// Packet size for writing. The real ATT MTU cannot be read through
/// `btleplug`, and the unit accepts smaller packets than it allows.
pub const FRAME_SIZE: usize = 182;
/// Packet size that fits the smallest ATT MTU (23 bytes, minus the 3-byte
/// write header): it never depends on an MTU exchange having happened.
pub const SAFE_FRAME_SIZE: usize = 20;
const MIN_FRAME_SIZE: usize = 6;

/// How V3 messages are written to the command characteristic on one
/// platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WritePlan {
    /// Largest packet, header included.
    pub frame_size: usize,
    /// Prefer write-without-response (the shared writer still falls back to
    /// the other type when the characteristic only offers that one).
    pub without_response: bool,
}

/// The write plan for this build's platform.
pub fn platform_write_plan(properties: btleplug::api::CharPropFlags) -> WritePlan {
    write_plan(cfg!(target_os = "windows"), properties)
}

/// The write plan for `windows` or not, given the command characteristic's
/// `properties`.
///
/// BlueZ negotiates a large MTU before the first write, so 182-byte packets
/// written without response arrive. The Windows stack does not guarantee
/// the MTU exchange before the first write, and it drops an unacknowledged
/// write that does not fit the current MTU without reporting an error — the
/// unit then never sees the command and never answers. On Windows every
/// packet therefore fits the minimum MTU, and is written with response
/// whenever the characteristic offers it, so a lost write shows as an error
/// instead of silence.
pub fn write_plan(windows: bool, properties: btleplug::api::CharPropFlags) -> WritePlan {
    use btleplug::api::CharPropFlags;
    if windows {
        WritePlan {
            frame_size: SAFE_FRAME_SIZE,
            without_response: !properties.contains(CharPropFlags::WRITE),
        }
    } else {
        WritePlan {
            frame_size: FRAME_SIZE,
            without_response: true,
        }
    }
}
/// A message whose packets stop coming is dropped after this long.
const STALE_AFTER: Duration = Duration::from_secs(5);

const SINGLE: u8 = 0x00;
const FIRST: u8 = 0x01;
const MIDDLE: u8 = 0x02;
const LAST: u8 = 0x03;

/// The packets carrying `payload`, each at most `size` bytes long.
pub fn frame(payload: &[u8], size: usize) -> Result<Vec<Vec<u8>>> {
    if size < MIN_FRAME_SIZE {
        bail!("packets of {size} bytes are too small");
    }
    if payload.len() < size {
        return Ok(vec![[&[SINGLE][..], payload].concat()]);
    }
    let (head, rest) = payload.split_at(size - 5);
    let chunks = rest.chunks(size - 3);
    let Ok(total) = u16::try_from(chunks.len() + 1) else {
        bail!("message of {} bytes needs too many packets", payload.len());
    };
    let [high, low] = total.to_be_bytes();
    let mut frames = vec![[&[FIRST, 0, 0, high, low][..], head].concat()];
    for (index, chunk) in (1..total).zip(chunks) {
        let kind = if index + 1 == total { LAST } else { MIDDLE };
        let [high, low] = index.to_be_bytes();
        frames.push([&[kind, high, low][..], chunk].concat());
    }
    Ok(frames)
}

struct Stream {
    total: u16,
    received: u16,
    data: Vec<u8>,
    started: Instant,
}

/// Puts messages back together.
#[derive(Default)]
pub struct Deframer {
    stream: Option<Stream>,
}

impl Deframer {
    /// Take one packet; the message, once it is complete.
    pub fn push(&mut self, packet: &[u8], now: Instant) -> Option<Vec<u8>> {
        let stream = self.stream.take();
        match *packet {
            [SINGLE, ref data @ ..] => Some(data.to_vec()),
            [FIRST, 0, 0, high, low, ref data @ ..] => {
                let total = u16::from_be_bytes([high, low]);
                self.stream = (total > 1).then(|| Stream {
                    total,
                    received: 1,
                    data: data.to_vec(),
                    started: now,
                });
                None
            }
            [kind @ (MIDDLE | LAST), high, low, ref data @ ..] => {
                let mut stream = stream?;
                let stale = now.saturating_duration_since(stream.started) > STALE_AFTER;
                if stale || u16::from_be_bytes([high, low]) != stream.received {
                    return None;
                }
                stream.data.extend_from_slice(data);
                // Cannot overflow: the index matched and is below `total`.
                stream.received += 1;
                let complete = stream.received == stream.total;
                match (kind, complete) {
                    (LAST, true) => Some(stream.data),
                    (MIDDLE, false) => {
                        self.stream = Some(stream);
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(frames: &[Vec<u8>]) -> Option<Vec<u8>> {
        let mut deframer = Deframer::default();
        let now = Instant::now();
        let (last, rest) = frames.split_last()?;
        for packet in rest {
            assert_eq!(deframer.push(packet, now), None);
        }
        deframer.push(last, now)
    }

    #[test]
    fn a_short_message_is_one_packet() {
        assert_eq!(frame(b"abc", 182).unwrap(), [b"\x00abc".to_vec()]);
        let largest = vec![7; 181];
        assert_eq!(frame(&largest, 182).unwrap().len(), 1);
        assert_eq!(frame(&[7; 182], 182).unwrap().len(), 2);
    }

    #[test]
    fn a_long_message_has_the_exact_headers_and_sizes() {
        let payload: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let frames = frame(&payload, 244).unwrap();
        let sizes: Vec<_> = frames.iter().map(Vec::len).collect();
        assert_eq!(sizes, [244, 244, 244, 244, 41]);
        assert_eq!(frames[0][..5], [0x01, 0, 0, 0, 5]);
        assert_eq!(frames[1][..3], [0x02, 0, 1]);
        assert_eq!(frames[3][..3], [0x02, 0, 3]);
        assert_eq!(frames[4][..3], [0x03, 0, 4]);
        assert_eq!(join(&frames), Some(payload));
    }

    #[test]
    fn every_length_survives_the_round_trip() {
        for length in 0..60 {
            let payload = vec![9; length];
            for size in [6, 8, 23] {
                let frames = frame(&payload, size).unwrap();
                assert!(frames.iter().all(|f| f.len() <= size));
                assert_eq!(join(&frames), Some(payload.clone()), "{length}/{size}");
            }
        }
    }

    #[test]
    fn too_much_data_is_an_error() {
        assert!(frame(b"abc", 5).is_err());
        assert!(frame(&vec![0; 3 * 65_535], 6).is_err());
    }

    #[test]
    fn disorder_drops_the_message_silently() {
        let frames = frame(&[1; 40], 16).unwrap();
        assert!(frames.len() > 2);
        let now = Instant::now();
        let mut deframer = Deframer::default();
        deframer.push(&frames[0], now);
        assert_eq!(deframer.push(&frames[2], now), None);
        assert_eq!(deframer.push(&frames[1], now), None, "dropped");

        // Truncated headers, an unknown type and a reserved field in use.
        for bad in [&[][..], &[1, 0, 0], &[2, 0], &[9, 1], &[1, 0, 1, 0, 2]] {
            assert_eq!(deframer.push(bad, now), None);
        }
        // A new message still works.
        assert_eq!(join(&frames), Some(vec![1; 40]));
    }

    /// Windows: packets fit the minimum MTU and go acknowledged when the
    /// characteristic allows it; elsewhere the plan is unchanged.
    #[test]
    fn the_windows_write_plan_fits_the_minimum_mtu_and_is_acknowledged() {
        use btleplug::api::CharPropFlags;
        let both = CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE;
        assert_eq!(
            write_plan(false, both),
            WritePlan {
                frame_size: FRAME_SIZE,
                without_response: true
            }
        );
        assert_eq!(
            write_plan(true, both),
            WritePlan {
                frame_size: SAFE_FRAME_SIZE,
                without_response: false
            }
        );
        assert_eq!(
            write_plan(true, CharPropFlags::WRITE_WITHOUT_RESPONSE),
            WritePlan {
                frame_size: SAFE_FRAME_SIZE,
                without_response: true
            }
        );
        assert_eq!(
            write_plan(true, CharPropFlags::WRITE),
            WritePlan {
                frame_size: SAFE_FRAME_SIZE,
                without_response: false
            }
        );
        // No write property listed: the packets stay small either way.
        assert_eq!(
            write_plan(true, CharPropFlags::empty()).frame_size,
            SAFE_FRAME_SIZE
        );
        const { assert!(SAFE_FRAME_SIZE + 3 <= 23, "fits the default ATT MTU") };
        // A typical SetDeviceTime / ConnectNetwork sized message survives
        // the small packets intact, every packet within the limit.
        let payload: Vec<u8> = (0..420u32).map(|i| i as u8).collect();
        let frames = frame(&payload, SAFE_FRAME_SIZE).unwrap();
        assert!(frames.iter().all(|f| f.len() <= SAFE_FRAME_SIZE));
        assert_eq!(join(&frames), Some(payload));
        // The plan for this build matches its platform.
        assert_eq!(
            platform_write_plan(both).frame_size,
            if cfg!(target_os = "windows") {
                SAFE_FRAME_SIZE
            } else {
                FRAME_SIZE
            }
        );
    }

    #[test]
    fn an_abandoned_message_expires() {
        let frames = frame(&[1; 20], 16).unwrap();
        let now = Instant::now();
        let mut deframer = Deframer::default();
        deframer.push(&frames[0], now);
        let later = now + STALE_AFTER + Duration::from_secs(1);
        assert_eq!(deframer.push(&frames[1], later), None);
    }
}
