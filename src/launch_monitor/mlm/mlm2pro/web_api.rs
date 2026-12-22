//! 3rd-party vendor API client for fetching the user's session code.

use crate::launch_monitor::mlm2pro::packets::{
    unscramble, hex_to_bytes_lenient, APP_SEED,
};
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

#[cfg(test)]
mod tests {
    use super::*;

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
