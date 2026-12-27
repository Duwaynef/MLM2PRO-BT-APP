//! 3rd-party vendor API client for fetching the user's session code.

use crate::launch_monitor::mlm2pro::packets::{hex_to_bytes_lenient, unscramble, APP_SEED};
use crate::logger::AppLogger;
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::sync::OnceLock;

const VENDOR_CODE_HEX: &str =
    "19605BE9BD42E0B3AEB20003847376012404EC9D72BB5586391F01BE03F031163242C34CD55C2C3E77D10D9A43A677A6";

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn http_client() -> Result<&'static reqwest::Client> {
    if let Some(c) = HTTP_CLIENT.get() {
        return Ok(c);
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let _ = HTTP_CLIENT.set(client);
    Ok(HTTP_CLIENT.get().expect("client initialized"))
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebApiUser {
    #[serde(alias = "Id")]
    pub id: i32,
    #[serde(rename = "Token", alias = "token", default)]
    pub code: Option<String>,
    #[serde(alias = "ExpireDate", alias = "expireDate", default)]
    pub expire_date: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiResponse {
    #[serde(alias = "Success")]
    pub success: bool,
    #[serde(alias = "User", default)]
    pub user: Option<WebApiUser>,
}

pub fn decode_vendor_code() -> Result<String> {
    let raw = hex_to_bytes_lenient(VENDOR_CODE_HEX)?;
    let value = unscramble(&raw, &APP_SEED)?;
    String::from_utf8(value).map_err(|e| anyhow!("WebAPI value is not valid UTF-8: {e}"))
}

pub async fn fetch_user_code(
    base_url: &str,
    user_id: i32,
    logger: &AppLogger,
) -> Option<ApiResponse> {
    logger.debug("Sending request to Web API...");
    let trimmed_base = base_url.trim();
    if !trimmed_base.starts_with("https://") {
        logger.warn(
            "Web API base URL must use https:// (refusing to send the vendor header over cleartext).",
        );
        return None;
    }

    let vendor_code = match decode_vendor_code() {
        Ok(s) => s,
        Err(e) => {
            logger.error(format!("Failed to decode WebAPI value: {e}"));
            return None;
        }
    };

    let url = if trimmed_base.ends_with('/') {
        format!("{trimmed_base}{user_id}")
    } else {
        format!("{trimmed_base}/{user_id}")
    };
    logger.debug(format!("UserId: {user_id}, vendor header set"));

    let client = match http_client() {
        Ok(c) => c,
        Err(e) => {
            logger.error(format!("Error building HTTP client: {e}"));
            return None;
        }
    };

    match client.get(&url).header("Secret", vendor_code).send().await {
        Ok(resp) => {
            if !resp.status().is_success() {
                logger.warn(format!(
                    "Web API request failed with status {}",
                    resp.status()
                ));
                return None;
            }
            logger.info("Web API request successful.");
            match resp.json::<ApiResponse>().await {
                Ok(parsed) => Some(parsed),
                Err(e) => {
                    logger.error(format!("Error parsing Web API response: {e}"));
                    None
                }
            }
        }
        Err(e) => {
            logger.error(format!("Error calling Web API: {e}"));
            None
        }
    }
}

/// "5 h 12 min", "14 min", "2 h": a span of seconds as the token messages
/// read it (the authorization lasts 24 hours, so hours and minutes).
fn hours_minutes(secs: i64) -> String {
    let minutes = secs.max(0) / 60;
    let (h, m) = (minutes / 60, minutes % 60);
    match (h, m) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// What the token check tells the user about the authorization's expiry
/// (`expire_epoch`, Unix seconds; 0 or less when unknown). Never the token.
pub fn token_time_left(expire_epoch: i64, now_epoch: i64) -> String {
    if expire_epoch <= 0 {
        return "Token expiry unknown".to_string();
    }
    let left = expire_epoch - now_epoch;
    if left >= 60 {
        format!("Token valid \u{2014} {} left", hours_minutes(left))
    } else if left > 0 {
        "Token valid \u{2014} less than a minute left".to_string()
    } else if left > -60 {
        "Token expired less than a minute ago \u{2014} reconnect over Bluetooth to renew"
            .to_string()
    } else {
        format!(
            "Token expired {} ago \u{2014} reconnect over Bluetooth to renew",
            hours_minutes(-left)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_message_tells_how_long_is_left() {
        let now = 1_800_000_000;
        assert_eq!(
            token_time_left(now + 5 * 3600 + 12 * 60 + 30, now),
            "Token valid \u{2014} 5 h 12 min left"
        );
        assert_eq!(
            token_time_left(now + 14 * 60, now),
            "Token valid \u{2014} 14 min left"
        );
        assert_eq!(
            token_time_left(now + 2 * 3600, now),
            "Token valid \u{2014} 2 h left"
        );
        assert_eq!(
            token_time_left(now + 59, now),
            "Token valid \u{2014} less than a minute left"
        );
        assert_eq!(
            token_time_left(now + 60, now),
            "Token valid \u{2014} 1 min left"
        );
    }

    #[test]
    fn an_expired_or_unknown_token_says_so() {
        let now = 1_800_000_000;
        assert_eq!(
            token_time_left(now - 2 * 3600, now),
            "Token expired 2 h ago \u{2014} reconnect over Bluetooth to renew"
        );
        assert_eq!(
            token_time_left(now - 30, now),
            "Token expired less than a minute ago \u{2014} reconnect over Bluetooth to renew"
        );
        assert_eq!(
            token_time_left(now, now),
            "Token expired less than a minute ago \u{2014} reconnect over Bluetooth to renew",
            "the instant of expiry counts as expired"
        );
        assert_eq!(token_time_left(0, now), "Token expiry unknown");
        assert_eq!(token_time_left(-5, now), "Token expiry unknown");
    }

    #[test]
    fn vendor_code_decodes_cleanly() {
        let value = decode_vendor_code().unwrap();
        assert!(!value.is_empty());
        assert!(value.is_ascii());
    }

    #[test]
    fn api_response_parses_both_casings() {
        let camel = r#"{"success":true,"user":{"id":1,"token":"999","expireDate":1700000000}}"#;
        let pascal = r#"{"Success":true,"User":{"Id":2,"Token":"888","ExpireDate":1700000001}}"#;
        let a: ApiResponse = serde_json::from_str(camel).unwrap();
        let b: ApiResponse = serde_json::from_str(pascal).unwrap();
        assert!(a.success);
        let ua = a.user.unwrap();
        assert_eq!(ua.code.as_deref(), Some("999"));
        assert_eq!(ua.expire_date, 1_700_000_000);
        assert!(b.success);
        let ub = b.user.unwrap();
        assert_eq!(ub.id, 2);
        assert_eq!(ub.expire_date, 1_700_000_001);
    }
}
