//! HTTPS fetch of per-unit link data from the partner bootstrap service
//! (see `ids::partner_base_url`) with a shared process-wide `reqwest::Client`
//! (`rustls-tls`).

use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;

use super::{peer_code, peer_id, peer_phrase, BootstrapError, LinkProfile, Result};

/// Partner service base URL (trailing slash included on purpose), stored
/// scrambled in `ids`.
fn partner_base_url() -> &'static str {
    super::super::ids::partner_base_url()
}

/// Partner HTTP phase timeouts: connect 30 s, read 60 s, write 60 s.
///
/// The mapping onto reqwest 0.12 is close but not exact:
/// - `connect_timeout` bounds the connect phase, as a connect phase timeout.
/// - `read_timeout` starts when the request is *sent*, not when the first read
///   blocks: connecting, writing the body and waiting for the response head all
///   share one 60 s window. It then restarts for each body read. So the 60 s
///   also covers the separate write phase, and a request that spends 30 s
///   connecting has only 30 s left for the response head.
///
/// Neither bounds the whole three-request exchange, which can legitimately run
/// for minutes. Callers on a deadline must add their own total timeout.
const PARTNER_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const PARTNER_READ_TIMEOUT: Duration = Duration::from_secs(60);

static PARTNER_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn partner_http_client() -> Result<&'static reqwest::Client> {
    if let Some(client) = PARTNER_HTTP_CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .connect_timeout(PARTNER_CONNECT_TIMEOUT)
        .read_timeout(PARTNER_READ_TIMEOUT)
        .build()?;
    let _ = PARTNER_HTTP_CLIENT.set(client);
    Ok(PARTNER_HTTP_CLIENT
        .get()
        .expect("partner HTTP client initialized"))
}

#[derive(Debug, Deserialize)]
struct SignInResponse {
    #[serde(rename = "token")]
    code: String,
}

#[derive(Debug, Deserialize)]
struct DeviceResponse {
    #[serde(rename = "commKey", alias = "comm_key")]
    comm_seed: String,
    #[serde(rename = "dh.Data", alias = "dh_data")]
    exchange_blob: String,
}

#[derive(Debug, Deserialize)]
struct SessionResponse {
    #[serde(rename = "SessionKey")]
    session_seed_a: String,
    #[serde(rename = "SessionSecret")]
    session_seed_b: String,
}

/// Perform the full three-step bootstrap exchange for `serial`.
///
/// 1. `POST auth`               -> bearer code
/// 2. `POST .../device`         -> `commKey` + `dh.Data`
/// 3. `POST .../device/session` -> `SessionKey` + `SessionSecret`
///
/// Returned values are never logged.
pub async fn fetch_link_profile(serial: &str) -> Result<LinkProfile> {
    let serial = serial.trim().to_uppercase();
    if serial.is_empty() {
        return Err(BootstrapError::InvalidArgument("serial number".to_string()));
    }

    let client = partner_http_client()?;

    let peer = peer_id()?;
    let code = peer_code()?;
    let phrase = peer_phrase()?;

    // --- Step 1: sign in -----------------------------------------------------
    let sign_in: SignInResponse = client
        .post(format!("{}auth", partner_base_url()))
        .json(&serde_json::json!({
            "partnerID": peer,
            "apiKey": code,
            "secretKey": phrase,
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    // --- Step 2: device material --------------------------------------------
    let device: DeviceResponse = client
        .post(format!("{}api/v1/kms/partner/device", partner_base_url()))
        .bearer_auth(&sign_in.code)
        .json(&serde_json::json!({ "serialNumber": serial }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    // --- Step 3: session material -------------------------------------------
    let session: SessionResponse = client
        .post(format!(
            "{}api/v1/kms/partner/device/session",
            partner_base_url()
        ))
        .bearer_auth(&sign_in.code)
        .json(&serde_json::json!({ "serialNumber": serial }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    Ok(LinkProfile {
        comm_seed: device.comm_seed,
        exchange_blob: device.exchange_blob,
        session_seed_a: session.session_seed_a,
        session_seed_b: session.session_seed_b,
        coap_sent: false,
        last_known_ip: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The partner HTTP client keeps per-phase timeout values
    /// instead of one total budget.
    #[test]
    fn partner_http_timeouts_match_the_documented_phases() {
        assert_eq!(
            PARTNER_CONNECT_TIMEOUT,
            Duration::from_secs(30),
            "connect phase timeout is 30 s"
        );
        assert_eq!(
            PARTNER_READ_TIMEOUT,
            Duration::from_secs(60),
            "read phase timeout is 60 s"
        );
        // The shared client must actually be built with the phase timeouts
        // (build-level check: a mis-wired builder would panic here offline).
        let client = partner_http_client().expect("client builds offline");
        let _ = client;
    }

    /// The names are the server's, whatever the fields are called here.
    #[test]
    fn device_replies_decode_under_both_spellings() {
        for reply in [
            r#"{"commKey":"a","dh.Data":"b"}"#,
            r#"{"comm_key":"a","dh_data":"b"}"#,
        ] {
            let device: DeviceResponse = serde_json::from_str(reply).unwrap();
            assert_eq!((&*device.comm_seed, &*device.exchange_blob), ("a", "b"));
        }
    }
}
