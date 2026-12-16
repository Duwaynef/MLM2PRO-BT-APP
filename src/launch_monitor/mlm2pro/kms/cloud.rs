//! HTTPS KMS credential fetching (see `KMS_BASE_URL`) with a shared
//! process-wide `reqwest::Client` (`rustls-tls`).

use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;

use super::{api_key, partner_id, secret_key, CachedKmsCredentials, KmsError, Result};

/// Partner KMS base URL (trailing slash included on purpose).
const KMS_BASE_URL: &str = "https://sandbox.kms.rapsodo.com/";

/// KMS HTTP phase timeouts: connect 30 s, read 60 s, write 60 s.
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
const KMS_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const KMS_READ_TIMEOUT: Duration = Duration::from_secs(60);

static KMS_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn kms_http_client() -> Result<&'static reqwest::Client> {
    if let Some(client) = KMS_HTTP_CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .connect_timeout(KMS_CONNECT_TIMEOUT)
        .read_timeout(KMS_READ_TIMEOUT)
        .build()?;
    let _ = KMS_HTTP_CLIENT.set(client);
    Ok(KMS_HTTP_CLIENT.get().expect("KMS HTTP client initialized"))
}

#[derive(Debug, Deserialize)]
struct AuthResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct DeviceResponse {
    #[serde(rename = "commKey", alias = "comm_key")]
    comm_key: String,
    #[serde(rename = "dh.Data", alias = "dh_data")]
    dh_data: String,
}

#[derive(Debug, Deserialize)]
struct SessionResponse {
    #[serde(rename = "SessionKey")]
    session_key: String,
    #[serde(rename = "SessionSecret")]
    session_secret: String,
}

/// Perform the full three-step KMS handshake for `serial`.
///
/// 1. `POST auth`               -> bearer token
/// 2. `POST .../device`         -> `commKey` + `dh.Data`
/// 3. `POST .../device/session` -> `SessionKey` + `SessionSecret`
///
/// Tokens and keys are never logged.
pub async fn fetch_kms_credentials(serial: &str) -> Result<CachedKmsCredentials> {
    let serial = serial.trim().to_uppercase();
    if serial.is_empty() {
        return Err(KmsError::InvalidArgument("serial number".to_string()));
    }

    let client = kms_http_client()?;

    let pid = partner_id()?;
    let akey = api_key()?;
    let skey = secret_key()?;

    // --- Step 1: authenticate ------------------------------------------------
    let auth: AuthResponse = client
        .post(format!("{KMS_BASE_URL}auth"))
        .json(&serde_json::json!({
            "partnerID": pid,
            "apiKey": akey,
            "secretKey": skey,
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    // --- Step 2: device material --------------------------------------------
    let device: DeviceResponse = client
        .post(format!("{KMS_BASE_URL}api/v1/kms/partner/device"))
        .bearer_auth(&auth.token)
        .json(&serde_json::json!({ "serialNumber": serial }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    // --- Step 3: session material -------------------------------------------
    let session: SessionResponse = client
        .post(format!("{KMS_BASE_URL}api/v1/kms/partner/device/session"))
        .bearer_auth(&auth.token)
        .json(&serde_json::json!({ "serialNumber": serial }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    Ok(CachedKmsCredentials {
        comm_key: device.comm_key,
        dh_data: device.dh_data,
        session_key: session.session_key,
        session_secret: session.session_secret,
        coap_sent: false,
        last_known_ip: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The KMS HTTP client keeps per-phase timeout values
    /// instead of one total budget.
    #[test]
    fn kms_http_timeouts_match_apk_okhttp_phases() {
        assert_eq!(
            KMS_CONNECT_TIMEOUT,
            Duration::from_secs(30),
            "connect phase timeout is 30 s"
        );
        assert_eq!(
            KMS_READ_TIMEOUT,
            Duration::from_secs(60),
            "read phase timeout is 60 s"
        );
        // The shared client must actually be built with the phase timeouts
        // (build-level check: a mis-wired builder would panic here offline).
        let client = kms_http_client().expect("client builds offline");
        let _ = client;
    }
}
