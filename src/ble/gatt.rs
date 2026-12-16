//! GATT write and formatting helpers.

use crate::logger::AppLogger;
use btleplug::api::{CharPropFlags, Characteristic, Peripheral as _, WriteType};
use btleplug::platform::Peripheral;
use std::fmt::Write as _;
use tokio::time::Duration;

/// Write `data` to GATT characteristic `ch` with a per-attempt timeout and
/// automatic fallback to the alternate `WriteType` when supported.
///
/// Logs any write error or timeout even when no fallback `WriteType` exists,
/// and logs only the payload byte length (never raw bytes).
pub async fn write_characteristic_with_fallback(
    p: &Peripheral,
    ch: &Characteristic,
    data: &[u8],
    prefer_without_response: bool,
    timeout: Duration,
    logger: &AppLogger,
    label: &str,
) -> bool {
    let has_without = ch
        .properties
        .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE);
    let has_with = ch.properties.contains(CharPropFlags::WRITE);

    let primary = if prefer_without_response && has_without {
        WriteType::WithoutResponse
    } else if has_with {
        WriteType::WithResponse
    } else if has_without || prefer_without_response {
        WriteType::WithoutResponse
    } else {
        WriteType::WithResponse
    };

    let primary_err = match tokio::time::timeout(timeout, p.write(ch, data, primary)).await {
        Ok(Ok(())) => return true,
        Ok(Err(e)) => e.to_string(),
        Err(_) => format!("timed out after {}ms", timeout.as_millis()),
    };

    let fallback = match primary {
        WriteType::WithResponse if has_without => Some(WriteType::WithoutResponse),
        WriteType::WithoutResponse if has_with => Some(WriteType::WithResponse),
        _ => None,
    };

    let Some(fallback) = fallback else {
        logger.error(format!(
            "{label}: failed to write {} ({}B, {:?}, props={:?}): {primary_err}",
            ch.uuid,
            data.len(),
            primary,
            ch.properties
        ));
        return false;
    };

    match tokio::time::timeout(timeout, p.write(ch, data, fallback)).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            logger.error(format!(
                "{label}: failed to write {} ({}B, props={:?}): primary {:?} -> {primary_err}; fallback {:?} -> {e}",
                ch.uuid,
                data.len(),
                ch.properties,
                primary,
                fallback
            ));
            false
        }
        Err(_) => {
            logger.warn(format!(
                "{label}: failed to write {} ({}B, props={:?}): primary {:?} -> {primary_err}; fallback {:?} -> timed out after {}ms",
                ch.uuid,
                data.len(),
                ch.properties,
                primary,
                fallback,
                timeout.as_millis()
            ));
            false
        }
    }
}

/// Format a byte slice as comma-separated unsigned decimals (`"1, 13, 0, 1"`)
/// in a single allocation.
pub fn format_bytes_dec(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(bytes.len() * 5);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{b}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_dec_formats_without_trailing_separator() {
        assert_eq!(format_bytes_dec(&[]), "");
        assert_eq!(format_bytes_dec(&[7]), "7");
        assert_eq!(format_bytes_dec(&[1, 13, 0, 255]), "1, 13, 0, 255");
    }
}
