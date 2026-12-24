//! GATT write and formatting helpers.

use crate::logger::AppLogger;
use btleplug::api::{CharPropFlags, Characteristic, Peripheral as _, WriteType};
use btleplug::platform::Peripheral;
use std::fmt::Write as _;
use tokio::time::Duration;

/// How a GATT write ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    Written,
    Failed,
    /// The connection is gone, so no later write can succeed either.
    LinkClosed,
}

impl WriteOutcome {
    pub fn is_ok(self) -> bool {
        self == Self::Written
    }
}

/// Whether `error` says that the connection is gone. Windows closes the GATT
/// objects of a lost device (`RO_E_CLOSED`), and may do so well before it reports
/// the device as disconnected.
pub fn is_link_closed(error: &btleplug::Error) -> bool {
    if matches!(error, btleplug::Error::NotConnected) {
        return true;
    }
    let text = error.to_string();
    text.contains("0x80000013") || text.contains("object has been closed")
}

/// Write `data` to GATT characteristic `ch` with a per-attempt timeout and
/// automatic fallback to the alternate `WriteType` when supported.
///
/// Logs any write error or timeout even when no fallback `WriteType` exists,
/// and logs only the payload byte length (never raw bytes). A closed link is not
/// tried again.
pub async fn write_characteristic_with_fallback(
    p: &Peripheral,
    ch: &Characteristic,
    data: &[u8],
    prefer_without_response: bool,
    timeout: Duration,
    logger: &AppLogger,
    label: &str,
) -> WriteOutcome {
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

    let link_closed = |e: btleplug::Error| {
        logger.warn(format!(
            "{label}: cannot write {} ({}B) - the connection is closed: {e}",
            ch.uuid,
            data.len()
        ));
        WriteOutcome::LinkClosed
    };
    let primary_err = match tokio::time::timeout(timeout, p.write(ch, data, primary)).await {
        Ok(Ok(())) => return WriteOutcome::Written,
        Ok(Err(e)) if is_link_closed(&e) => return link_closed(e),
        Ok(Err(e)) => e.to_string(),
        Err(_) => format!("timed out after {}ms", timeout.as_millis()),
    };

    let fallback = match primary {
        WriteType::WithResponse if has_without => Some(WriteType::WithoutResponse),
        WriteType::WithoutResponse if has_with => Some(WriteType::WithResponse),
        _ => None,
    };

    let Some(fallback) = fallback else {
        super::bond_policy::note_encryption_refusal(&primary_err, label, logger);
        logger.error(format!(
            "{label}: failed to write {} ({}B, {:?}, props={:?}): {primary_err}",
            ch.uuid,
            data.len(),
            primary,
            ch.properties
        ));
        return WriteOutcome::Failed;
    };

    match tokio::time::timeout(timeout, p.write(ch, data, fallback)).await {
        Ok(Ok(())) => WriteOutcome::Written,
        Ok(Err(e)) if is_link_closed(&e) => link_closed(e),
        Ok(Err(e)) => {
            super::bond_policy::note_encryption_refusal(&e.to_string(), label, logger);
            logger.error(format!(
                "{label}: failed to write {} ({}B, props={:?}): primary {:?} -> {primary_err}; fallback {:?} -> {e}",
                ch.uuid,
                data.len(),
                ch.properties,
                primary,
                fallback
            ));
            WriteOutcome::Failed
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
            WriteOutcome::Failed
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
    fn closed_links_are_told_from_failed_writes() {
        let other = |text: &str| btleplug::Error::Other(text.to_string().into());
        // As logged on Windows.
        let closed =
            "Error { code: HRESULT(0x80000013), message: \"The object has been closed.\" }";
        assert!(is_link_closed(&other(closed)));
        assert!(is_link_closed(&other(
            "HRESULT(0x80000013): Das Objekt wurde geschlossen."
        )));
        assert!(is_link_closed(&btleplug::Error::NotConnected));
        assert!(!is_link_closed(&other(
            "GATT Protocol Error: Write Not Permitted"
        )));
        assert!(!is_link_closed(&btleplug::Error::PermissionDenied));
    }

    #[test]
    fn format_bytes_dec_formats_without_trailing_separator() {
        assert_eq!(format_bytes_dec(&[]), "");
        assert_eq!(format_bytes_dec(&[7]), "7");
        assert_eq!(format_bytes_dec(&[1, 13, 0, 255]), "1, 13, 0, 255");
    }
}
