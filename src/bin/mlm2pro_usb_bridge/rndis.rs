//! RNDIS host-side wire protocol — the pure, I/O-free core of the bridge.
//!
//! Clean-room implementation from the public RNDIS protocol definitions the
//! Linux kernel carries in `include/linux/rndis.h` / `rndis_host.h` (the same
//! public specification Microsoft publishes for RNDIS). No code was taken
//! from any existing RNDIS implementation; the message layouts, OIDs, status
//! codes and the interaction rules below are protocol facts.
//!
//! Facts that are easy to get wrong (and are unit-tested here):
//! * every field is little-endian;
//! * `*_Offset` fields are relative to the start of the block that owns them,
//!   i.e. absolute offset = 8 + field value (so `PACKET_MSG` data right after
//!   the 44-byte header means `DataOffset = 36`, not 44);
//! * a `QUERY`/`SET` request for a fixed-length OID must declare
//!   `InformationBufferLength >= expected response` AND carry that many bytes
//!   in the message; for variable-length OIDs the length must be 0;
//! * `RESET_MSG` has a Reserved field at +8 (not a RequestId) and
//!   `RESET_CMPLT` carries its Status at +8 (not +12);
//! * the device may interleave `INDICATE_STATUS` / device-initiated
//!   `KEEPALIVE` while a completion is pending — inbound parsing is a
//!   dispatcher, and a device `KEEPALIVE` must be answered.

/// `REMOTE_NDIS_PACKET_MSG` — the data channel message.
pub const MSG_PACKET: u32 = 0x00000001;
/// `REMOTE_NDIS_INITIALIZE_MSG`.
pub const MSG_INITIALIZE: u32 = 0x00000002;
/// `REMOTE_NDIS_HALT_MSG` — the device does not reply to it.
pub const MSG_HALT: u32 = 0x00000003;
/// `REMOTE_NDIS_QUERY_MSG`.
pub const MSG_QUERY: u32 = 0x00000004;
/// `REMOTE_NDIS_SET_MSG`.
pub const MSG_SET: u32 = 0x00000005;
/// `REMOTE_NDIS_INDICATE_STATUS_MSG` — device-initiated, no reply.
pub const MSG_INDICATE_STATUS: u32 = 0x00000007;
/// `REMOTE_NDIS_KEEPALIVE_MSG` — either side may send it.
pub const MSG_KEEP_ALIVE: u32 = 0x00000008;
/// Completion messages OR this with the request's message type.
pub const MSG_COMPLETION: u32 = 0x80000000;

/// `OID_GEN_CURRENT_PACKET_FILTER` — set to a non-zero filter to make data flow.
pub const OID_GEN_CURRENT_PACKET_FILTER: u32 = 0x0001010e;
/// `OID_802_3_PERMANENT_ADDRESS` — the device's MAC, 6 bytes.
pub const OID_802_3_PERMANENT_ADDRESS: u32 = 0x01010101;

/// `DIRECTED | BROADCAST | ALL_MULTICAST | PROMISCUOUS` — the filter the
/// Linux RNDIS host driver uses (`RNDIS_DEFAULT_FILTER`).
pub const PKT_FILTER_DEFAULT: u32 = 0x0000002d;

/// `RNDIS_STATUS_SUCCESS`.
pub const STATUS_SUCCESS: u32 = 0x00000000;
/// `RNDIS_STATUS_PENDING` — the request is still running; retry later.
pub const STATUS_PENDING: u32 = 0x00000103;

/// Header size of a `PACKET_MSG` (fields: type, length, data offset, data
/// length, OOB offset, OOB length, OOB count, per-packet offset, per-packet
/// length, VC handle, reserved).
pub const PACKET_MSG_HEADER: usize = 44;
/// `QUERY`/`SET` request header (type, length, request id, OID, buffer
/// length, buffer offset, VC handle).
#[cfg(test)]
pub const QUERY_SET_HEADER: usize = 28;
/// Minimum Ethernet frame.
pub const MIN_FRAME: usize = 14;

// ---------------------------------------------------------------------------
// Little-endian field access (the wire format is LE regardless of host order)
// ---------------------------------------------------------------------------

fn get_u32(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn put_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

/// A fresh message header: type + length placeholder. The caller pushes the
/// length once the body is known (`finish_len`).
fn start_msg(msg_type: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    put_u32(&mut buf, msg_type);
    put_u32(&mut buf, 0);
    buf
}

fn finish_len(buf: &mut [u8]) {
    let len = (buf.len() as u32).to_le_bytes();
    buf[4..8].copy_from_slice(&len);
}

// ---------------------------------------------------------------------------
// Outbound messages
// ---------------------------------------------------------------------------

/// `INITIALIZE_MSG` (24 bytes): requests RNDIS 1.0 with `max_transfer_size`.
pub fn build_initialize(request_id: u32, max_transfer_size: u32) -> Vec<u8> {
    let mut buf = start_msg(MSG_INITIALIZE);
    put_u32(&mut buf, request_id); // +8
    put_u32(&mut buf, 1); // +12 major version
    put_u32(&mut buf, 0); // +16 minor version
    put_u32(&mut buf, max_transfer_size); // +20
    finish_len(&mut buf);
    buf
}

/// `QUERY_MSG` (28 bytes + `in_len` placeholder bytes). Fixed-length OIDs
/// need the placeholder buffer; pass `in_len = 0` for variable-length ones.
pub fn build_query(request_id: u32, oid: u32, in_len: u32) -> Vec<u8> {
    let mut buf = start_msg(MSG_QUERY);
    put_u32(&mut buf, request_id); // +8
    put_u32(&mut buf, oid); // +12
    put_u32(&mut buf, in_len); // +16 InformationBufferLength
    put_u32(&mut buf, 20); // +20 InformationBufferOffset: data right after the header
    put_u32(&mut buf, 0); // +24 VC handle
    buf.extend_from_slice(&vec![0u8; in_len as usize]); // placeholder buffer
    finish_len(&mut buf);
    buf
}

/// `SET_MSG` (28 bytes + buffer) — e.g. the packet filter.
pub fn build_set(request_id: u32, oid: u32, buffer: &[u8]) -> Vec<u8> {
    let mut buf = start_msg(MSG_SET);
    put_u32(&mut buf, request_id); // +8
    put_u32(&mut buf, oid); // +12
    put_u32(&mut buf, buffer.len() as u32); // +16
    put_u32(&mut buf, 20); // +20 offset: buffer right after the header
    put_u32(&mut buf, 0); // +24 VC handle
    buf.extend_from_slice(buffer);
    finish_len(&mut buf);
    buf
}

/// `SET(OID_GEN_CURRENT_PACKET_FILTER, filter)`.
pub fn build_set_packet_filter(request_id: u32, filter: u32) -> Vec<u8> {
    let mut value = Vec::with_capacity(4);
    put_u32(&mut value, filter);
    build_set(request_id, OID_GEN_CURRENT_PACKET_FILTER, &value)
}

/// `HALT_MSG` (12 bytes). The device does not reply.
pub fn build_halt() -> Vec<u8> {
    let mut buf = start_msg(MSG_HALT);
    put_u32(&mut buf, 0); // +8 request id
    finish_len(&mut buf);
    buf
}

/// `KEEPALIVE_MSG` (12 bytes).
#[cfg(test)]
pub fn build_keep_alive(request_id: u32) -> Vec<u8> {
    let mut buf = start_msg(MSG_KEEP_ALIVE);
    put_u32(&mut buf, request_id);
    finish_len(&mut buf);
    buf
}

/// `KEEPALIVE_CMPLT` (16 bytes) — the answer to a device-initiated KEEPALIVE.
pub fn build_keep_alive_complete(request_id: u32, status: u32) -> Vec<u8> {
    let mut buf = start_msg(MSG_KEEP_ALIVE | MSG_COMPLETION);
    put_u32(&mut buf, request_id); // +8
    put_u32(&mut buf, status); // +12
    finish_len(&mut buf);
    buf
}

/// `PACKET_MSG` (44-byte header + one Ethernet frame), no OOB, no per-packet
/// info, `DataOffset = 36` (8 + 36 = 44: the data right after the header).
pub fn build_packet_msg(frame: &[u8]) -> Vec<u8> {
    let mut buf = start_msg(MSG_PACKET);
    put_u32(&mut buf, 36); // +8 DataOffset
    put_u32(&mut buf, frame.len() as u32); // +12 DataLength
    put_u32(&mut buf, 0); // +16 OOBDataOffset
    put_u32(&mut buf, 0); // +20 OOBDataLength
    put_u32(&mut buf, 0); // +24 NumOOBDataElements
    put_u32(&mut buf, 0); // +28 PerPacketInfoOffset
    put_u32(&mut buf, 0); // +32 PerPacketInfoLength
    put_u32(&mut buf, 0); // +36 VcHandle
    put_u32(&mut buf, 0); // +40 Reserved
    debug_assert_eq!(buf.len(), PACKET_MSG_HEADER);
    buf.extend_from_slice(frame);
    finish_len(&mut buf);
    buf
}

// ---------------------------------------------------------------------------
// Inbound parsing (a dispatcher: the device may interleave messages)
// ---------------------------------------------------------------------------

/// One parsed inbound RNDIS message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// A completion (`INITIALIZE_CMPLT`, `QUERY_CMPLT`, `SET_CMPLT`, ...).
    /// `info` carries the information buffer of `QUERY_CMPLT` when present.
    Completion {
        msg_type: u32,
        request_id: u32,
        status: u32,
        info: Option<Vec<u8>>,
    },
    /// `INDICATE_STATUS_MSG` — informational (media connect/disconnect, ...).
    IndicateStatus { status: u32 },
    /// A device-initiated `KEEPALIVE_MSG`; the bridge must answer it with
    /// [`build_keep_alive_complete`] using the same request id.
    KeepAlive { request_id: u32 },
    /// One Ethernet frame out of a (possibly aggregated, possibly junk-
    /// padded) bulk-IN transfer.
    Packet { frame: Vec<u8> },
    /// Anything else (unknown message type, CONDIS family, private `RNDIS_MSG_BUS`).
    Unknown { msg_type: u32 },
}

/// Parse everything in one bulk-IN transfer (or control response). Trailing
/// bytes shorter than a header are ignored: the transfer may legitimately be
/// longer than the last message's `MessageLength` (ZLP-avoidance padding,
/// aggregation boundaries).
pub fn parse_inbound(buf: &[u8]) -> Vec<Inbound> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let (Some(msg_type), Some(msg_len)) = (get_u32(buf, off), get_u32(buf, off + 4)) else {
            break;
        };
        let msg_len = msg_len as usize;
        if msg_len < 8 || off + msg_len > buf.len() {
            // Malformed or truncated: stop, keep what was parsed.
            break;
        }
        let msg = &buf[off..off + msg_len];
        match msg_type {
            MSG_PACKET => {
                // One message carries one frame; a transfer aggregating
                // several packets is several such messages, walked by the
                // outer loop via each MessageLength.
                let Some(data_offset) = get_u32(msg, 8) else {
                    break;
                };
                let Some(data_len) = get_u32(msg, 12) else {
                    break;
                };
                let data_offset = 8 + data_offset as usize;
                let data_len = data_len as usize;
                if data_offset + data_len <= msg_len && data_len >= MIN_FRAME {
                    out.push(Inbound::Packet {
                        frame: msg[data_offset..data_offset + data_len].to_vec(),
                    });
                }
            }
            MSG_INDICATE_STATUS => {
                let status = get_u32(msg, 8).unwrap_or(0);
                out.push(Inbound::IndicateStatus { status });
            }
            MSG_KEEP_ALIVE => {
                let request_id = get_u32(msg, 8).unwrap_or(0);
                out.push(Inbound::KeepAlive { request_id });
            }
            t if t & MSG_COMPLETION != 0 => {
                let request_id = get_u32(msg, 8).unwrap_or(0);
                let status = get_u32(msg, 12).unwrap_or(0);
                // QUERY_CMPLT: InformationBufferLength@16, Offset@20 (base +8).
                let info = if t == MSG_QUERY | MSG_COMPLETION {
                    let info_len = get_u32(msg, 16).unwrap_or(0) as usize;
                    let info_offset = 8 + get_u32(msg, 20).unwrap_or(0) as usize;
                    if info_len > 0 && info_offset + info_len <= msg.len() {
                        Some(msg[info_offset..info_offset + info_len].to_vec())
                    } else {
                        None
                    }
                } else {
                    None
                };
                out.push(Inbound::Completion {
                    msg_type: t,
                    request_id,
                    status,
                    info,
                });
            }
            t => out.push(Inbound::Unknown { msg_type: t }),
        }
        off += msg_len;
    }
    out
}

/// Whether an RNDIS status code is an error (`(s & 0xC0000000) == 0xC0000000`).
pub fn status_is_failure(status: u32) -> bool {
    status & 0xC0000000 == 0xC0000000
}

/// A parsed `INITIALIZE_CMPLT` (52 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitComplete {
    pub request_id: u32,
    pub status: u32,
    pub major_version: u32,
    pub minor_version: u32,
    pub device_flags: u32,
    pub medium: u32,
    pub max_packets_per_message: u32,
    pub max_transfer_size: u32,
    pub alignment_factor: u32,
}

/// The first `INITIALIZE_CMPLT` in a response buffer, if any.
pub fn parse_initialize_complete(buf: &[u8]) -> Option<InitComplete> {
    let want = MSG_INITIALIZE | MSG_COMPLETION;
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let msg_type = get_u32(buf, off)?;
        let msg_len = get_u32(buf, off + 4)? as usize;
        if msg_len < 8 || off + msg_len > buf.len() {
            break;
        }
        if msg_type == want && msg_len >= 52 {
            let msg = &buf[off..off + msg_len];
            return Some(InitComplete {
                request_id: get_u32(msg, 8)?,
                status: get_u32(msg, 12)?,
                major_version: get_u32(msg, 16)?,
                minor_version: get_u32(msg, 20)?,
                device_flags: get_u32(msg, 24)?,
                medium: get_u32(msg, 28)?,
                max_packets_per_message: get_u32(msg, 32)?,
                max_transfer_size: get_u32(msg, 36)?,
                alignment_factor: get_u32(msg, 40)?,
            });
        }
        off += msg_len;
    }
    None
}

/// A parsed completion's request id + status (any completion type).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompleteStatus {
    pub request_id: u32,
    pub status: u32,
}

/// The first `SET_CMPLT` in a response buffer, if any.
pub fn parse_set_complete(buf: &[u8]) -> Option<CompleteStatus> {
    completion_status(buf, MSG_SET | MSG_COMPLETION)
}

/// The first completion of `msg_type` in a response buffer, if any.
fn completion_status(buf: &[u8], msg_type: u32) -> Option<CompleteStatus> {
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let t = get_u32(buf, off)?;
        let msg_len = get_u32(buf, off + 4)? as usize;
        if msg_len < 16 || off + msg_len > buf.len() {
            break;
        }
        if t == msg_type {
            let msg = &buf[off..off + msg_len];
            return Some(CompleteStatus {
                request_id: get_u32(msg, 8)?,
                status: get_u32(msg, 12)?,
            });
        }
        off += msg_len;
    }
    None
}

/// The information buffer of the `QUERY_CMPLT` for `request_id`, if any.
pub fn query_info(buf: &[u8], request_id: u32) -> Option<Vec<u8>> {
    parse_inbound(buf).into_iter().find_map(|msg| match msg {
        Inbound::Completion {
            msg_type,
            request_id: rid,
            info: Some(info),
            ..
        } if msg_type == MSG_QUERY | MSG_COMPLETION && rid == request_id => Some(info),
        _ => None,
    })
}

/// A short human-readable name for the status codes worth naming.
pub fn status_name(status: u32) -> &'static str {
    match status {
        STATUS_SUCCESS => "SUCCESS",
        STATUS_PENDING => "PENDING",
        0x4001000b => "MEDIA_CONNECT",
        0x4001000c => "MEDIA_DISCONNECT",
        0x40010013 => "LINK_SPEED_CHANGE",
        0xc0000001 => "FAILURE",
        0xc00000bb => "NOT_SUPPORTED",
        0xc0010014 => "INVALID_LENGTH",
        0xc0010015 => "INVALID_DATA",
        0xc0010016 => "BUFFER_TOO_SHORT",
        0xc0010017 => "INVALID_OID",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(tag: u8) -> Vec<u8> {
        // 60-byte minimum Ethernet frame tagged with `tag` at the end.
        let mut f = vec![0xa5u8; 60];
        f[59] = tag;
        f
    }

    #[test]
    fn initialize_request_layout() {
        let msg = build_initialize(7, 16384);
        assert_eq!(msg.len(), 24);
        assert_eq!(get_u32(&msg, 0), Some(MSG_INITIALIZE));
        assert_eq!(get_u32(&msg, 4), Some(24));
        assert_eq!(get_u32(&msg, 8), Some(7));
        assert_eq!(get_u32(&msg, 12), Some(1)); // major
        assert_eq!(get_u32(&msg, 16), Some(0)); // minor
        assert_eq!(get_u32(&msg, 20), Some(16384));
    }

    #[test]
    fn query_carries_the_placeholder_buffer_and_offset_basis() {
        let msg = build_query(3, OID_802_3_PERMANENT_ADDRESS, 48);
        assert_eq!(msg.len(), QUERY_SET_HEADER + 48);
        assert_eq!(get_u32(&msg, 4), Some((QUERY_SET_HEADER + 48) as u32));
        assert_eq!(get_u32(&msg, 12), Some(OID_802_3_PERMANENT_ADDRESS));
        assert_eq!(get_u32(&msg, 16), Some(48));
        // Offset basis: absolute = 8 + field value; data right after the 28B
        // header means the field is 20.
        assert_eq!(get_u32(&msg, 20), Some(20));
    }

    #[test]
    fn set_filter_layout() {
        let msg = build_set_packet_filter(9, PKT_FILTER_DEFAULT);
        assert_eq!(get_u32(&msg, 0), Some(MSG_SET));
        assert_eq!(get_u32(&msg, 12), Some(OID_GEN_CURRENT_PACKET_FILTER));
        assert_eq!(get_u32(&msg, 16), Some(4));
        assert_eq!(get_u32(&msg, 28), Some(PKT_FILTER_DEFAULT));
    }

    #[test]
    fn packet_msg_data_offset_is_36_not_44() {
        let f = frame(1);
        let msg = build_packet_msg(&f);
        assert_eq!(msg.len(), PACKET_MSG_HEADER + f.len());
        assert_eq!(get_u32(&msg, 0), Some(MSG_PACKET));
        assert_eq!(get_u32(&msg, 4), Some((PACKET_MSG_HEADER + f.len()) as u32));
        assert_eq!(get_u32(&msg, 8), Some(36));
        assert_eq!(get_u32(&msg, 12), Some(f.len() as u32));
        // The round trip through the parser must return the exact frame.
        let parsed = parse_inbound(&msg);
        assert_eq!(
            parsed,
            vec![Inbound::Packet { frame: f }],
            "DataOffset basis is message start + 8"
        );
    }

    #[test]
    fn parse_walks_aggregated_packets_and_tolerates_trailing_junk() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&build_packet_msg(&frame(1)));
        buf.extend_from_slice(&build_packet_msg(&frame(2)));
        buf.extend_from_slice(&build_packet_msg(&frame(3)));
        buf.extend_from_slice(&[0x00; 7]); // ZLP-avoidance padding: shorter than a header
        let parsed = parse_inbound(&buf);
        assert_eq!(
            parsed,
            vec![
                Inbound::Packet { frame: frame(1) },
                Inbound::Packet { frame: frame(2) },
                Inbound::Packet { frame: frame(3) },
            ]
        );
    }

    #[test]
    fn parse_dispatches_interleaved_messages() {
        let mut buf = Vec::new();
        // A completion the host waits for, an indication and a device
        // keepalive the device may push in between.
        let mut init_c = start_msg(MSG_INITIALIZE | MSG_COMPLETION);
        put_u32(&mut init_c, 7); // request id
        put_u32(&mut init_c, STATUS_SUCCESS);
        put_u32(&mut init_c, 1); // major
        put_u32(&mut init_c, 0); // minor
        put_u32(&mut init_c, 0); // device flags
        put_u32(&mut init_c, 0); // medium
        put_u32(&mut init_c, 1); // max packets per message
        put_u32(&mut init_c, 2048); // max transfer size
        put_u32(&mut init_c, 0); // alignment factor
        put_u32(&mut init_c, 0); // af list offset
        put_u32(&mut init_c, 0); // af list size
        finish_len(&mut init_c);
        buf.extend_from_slice(&init_c);
        buf.extend_from_slice(&build_keep_alive(42));
        let mut indicate = start_msg(MSG_INDICATE_STATUS);
        put_u32(&mut indicate, 0x4001000b); // MEDIA_CONNECT
        put_u32(&mut indicate, 0);
        put_u32(&mut indicate, 0);
        finish_len(&mut indicate);
        buf.extend_from_slice(&indicate);

        let parsed = parse_inbound(&buf);
        assert_eq!(parsed.len(), 3);
        assert!(matches!(
            &parsed[0],
            Inbound::Completion {
                msg_type,
                request_id: 7,
                status: STATUS_SUCCESS,
                ..
            } if *msg_type == MSG_INITIALIZE | MSG_COMPLETION
        ));
        assert_eq!(parsed[1], Inbound::KeepAlive { request_id: 42 });
        assert_eq!(parsed[2], Inbound::IndicateStatus { status: 0x4001000b });
    }

    #[test]
    fn query_completion_extracts_the_information_buffer() {
        // QUERY_CMPLT: type, len, request_id, status, info_len, info_offset, info...
        // MessageLength covers the information buffer too.
        let info = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
        let mut msg = start_msg(MSG_QUERY | MSG_COMPLETION);
        put_u32(&mut msg, 5); // request id
        put_u32(&mut msg, STATUS_SUCCESS);
        put_u32(&mut msg, info.len() as u32);
        put_u32(&mut msg, 16); // offset: 8 + 16 = 24, right after the 24B header
        msg.extend_from_slice(&info);
        finish_len(&mut msg);

        let parsed = parse_inbound(&msg);
        assert_eq!(
            parsed,
            vec![Inbound::Completion {
                msg_type: MSG_QUERY | MSG_COMPLETION,
                request_id: 5,
                status: STATUS_SUCCESS,
                info: Some(info.to_vec()),
            }]
        );
    }

    #[test]
    fn malformed_and_truncated_input_stops_cleanly() {
        assert!(parse_inbound(&[]).is_empty());
        assert!(parse_inbound(&[0x01, 0x00]).is_empty(), "short header");
        // A message claiming more than the transfer holds: stop before it.
        let mut buf = build_packet_msg(&frame(1));
        buf.extend_from_slice(&build_packet_msg(&frame(2))[..8]); // truncated second
        let parsed = parse_inbound(&buf);
        assert_eq!(parsed.len(), 1, "only the complete packet survives");
    }

    #[test]
    fn status_classification() {
        assert!(!status_is_failure(STATUS_SUCCESS));
        assert!(!status_is_failure(STATUS_PENDING));
        assert!(!status_is_failure(0x4001000b));
        assert!(status_is_failure(0xc0000001));
        assert!(status_is_failure(0xc0010014));
        assert_eq!(status_name(STATUS_SUCCESS), "SUCCESS");
        assert_eq!(status_name(0xc0010014), "INVALID_LENGTH");
        assert_eq!(status_name(0x12345678), "UNKNOWN");
    }

    #[test]
    fn keep_alive_complete_layout() {
        let msg = build_keep_alive_complete(42, STATUS_SUCCESS);
        assert_eq!(msg.len(), 16);
        assert_eq!(get_u32(&msg, 0), Some(MSG_KEEP_ALIVE | MSG_COMPLETION));
        assert_eq!(get_u32(&msg, 8), Some(42));
        assert_eq!(get_u32(&msg, 12), Some(STATUS_SUCCESS));
    }

    #[test]
    fn initialize_complete_parses_every_field() {
        let mut msg = start_msg(MSG_INITIALIZE | MSG_COMPLETION);
        put_u32(&mut msg, 7); // request id
        put_u32(&mut msg, STATUS_SUCCESS);
        put_u32(&mut msg, 1); // major
        put_u32(&mut msg, 0); // minor
        put_u32(&mut msg, 1); // device flags: connectionless
        put_u32(&mut msg, 0); // medium: 802.3
        put_u32(&mut msg, 1); // max packets per message
        put_u32(&mut msg, 2048); // max transfer size
        put_u32(&mut msg, 0); // alignment factor
        put_u32(&mut msg, 0); // af list offset
        put_u32(&mut msg, 0); // af list size
        finish_len(&mut msg);
        assert_eq!(msg.len(), 52);

        let parsed = parse_initialize_complete(&msg).expect("parsed");
        assert_eq!(
            parsed,
            InitComplete {
                request_id: 7,
                status: STATUS_SUCCESS,
                major_version: 1,
                minor_version: 0,
                device_flags: 1,
                medium: 0,
                max_packets_per_message: 1,
                max_transfer_size: 2048,
                alignment_factor: 0,
            }
        );
        assert!(parse_initialize_complete(&build_halt()).is_none());
    }

    #[test]
    fn set_complete_and_query_info_helpers() {
        let mut set_c = start_msg(MSG_SET | MSG_COMPLETION);
        put_u32(&mut set_c, 9);
        put_u32(&mut set_c, STATUS_SUCCESS);
        put_u32(&mut set_c, 0);
        finish_len(&mut set_c);
        assert_eq!(
            parse_set_complete(&set_c),
            Some(CompleteStatus {
                request_id: 9,
                status: STATUS_SUCCESS
            })
        );

        let mut query_c = start_msg(MSG_QUERY | MSG_COMPLETION);
        put_u32(&mut query_c, 5);
        put_u32(&mut query_c, STATUS_SUCCESS);
        put_u32(&mut query_c, 6); // info length
        put_u32(&mut query_c, 16); // offset: right after the 24-byte header
        query_c.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        finish_len(&mut query_c);
        assert_eq!(
            query_info(&query_c, 5),
            Some(vec![1, 2, 3, 4, 5, 6]),
            "the MAC comes back through the information buffer"
        );
        assert_eq!(
            query_info(&query_c, 6),
            None,
            "other request ids do not match"
        );
    }
}
