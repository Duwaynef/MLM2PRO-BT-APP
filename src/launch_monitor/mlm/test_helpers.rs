//! Shared `#[cfg(test)]` helpers for the MLM launch monitor drivers and tests.

use btleplug::api::PeripheralProperties;
use serde_json::Value;
use tokio::net::UdpSocket;

use crate::launch_monitor::mlm::ids::SERVICE_UUID;

/// A BLE advertisement carrying `name` and the shared MLM [`SERVICE_UUID`].
pub(crate) fn advert(name: &str) -> PeripheralProperties {
    PeripheralProperties {
        local_name: Some(name.to_string()),
        services: vec![SERVICE_UUID],
        ..PeripheralProperties::default()
    }
}

/// Wrap an event envelope into the MESSAGE plain the client `recv()` expects:
/// `[inner flags octet = 0 (final frame)][payload]`.
pub(crate) fn event_plain(event: &Value) -> Vec<u8> {
    let mut plain = vec![0u8];
    plain.extend_from_slice(event.to_string().as_bytes());
    plain
}

/// Wire options for [`run_coap_mock`], preserving the exact reply shapes of
/// the V3 and FW 4.x RDC e2e tests.
#[derive(Clone, Copy)]
pub(crate) struct CoapMockConfig {
    /// First CoAP header byte (`0x60` ACK in V3 tests, `0x40` CON in RDC tests).
    pub header_byte: u8,
    /// Answer `/cert` (`0xB4 "cert"`) with an empty `2.04 Changed` response.
    pub empty_204_for_cert: bool,
    /// Echo the request token bytes in the response.
    pub echo_token: bool,
}

/// Minimal loopback CoAP server (RFC 7252 subset). Calls `on_request` with
/// every packet of at least 4 bytes before replying according to `config`.
pub(crate) async fn run_coap_mock<F>(socket: UdpSocket, config: CoapMockConfig, mut on_request: F)
where
    F: FnMut(&[u8]),
{
    let mut buf = [0u8; 2048];
    loop {
        let Ok((n, peer)) = socket.recv_from(&mut buf).await else {
            return;
        };
        let req = &buf[..n];
        if req.len() < 4 {
            continue;
        }
        on_request(req);
        let is_cert = config.empty_204_for_cert && req.get(4..9) == Some(&b"\xB4cert"[..]);
        let reply = if is_cert {
            vec![config.header_byte, 0x44, req[2], req[3]]
        } else {
            let mut resp = vec![config.header_byte, 0x45, req[2], req[3]];
            if config.echo_token {
                let tkl = (req[0] & 0x0F) as usize;
                let token_end = (4 + tkl).min(req.len());
                resp.extend_from_slice(&req[4..token_end]);
            }
            resp.push(0xFF);
            resp.extend_from_slice(b"ok");
            resp
        };
        if socket.send_to(&reply, peer).await.is_err() {
            return;
        }
    }
}
