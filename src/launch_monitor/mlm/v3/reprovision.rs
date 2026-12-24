//! The re-provision test knob (`--reprovision`, `MLM2PRO_REPROVISION`): how
//! far the V3 LAN link may go after an authentication refusal. Not a setting:
//! it is chosen once at startup and never stored.
//!
//! The vendor's own app may have just re-paired the unit and rotated its keys;
//! the app's re-provision (cloud fetch + CoAP `/cert` and `/dh`) could un-pair
//! it again, so a tester can hold the app back.

use std::sync::atomic::{AtomicU8, Ordering};

/// Environment variable with the same values as the CLI flag.
pub const ENV_VAR: &str = "MLM2PRO_REPROVISION";

/// How far a refusal may re-provision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReprovisionMode {
    /// Today's behaviour: cloud fetch where it applies, then CoAP.
    #[default]
    Full,
    /// Neither the cloud fetch nor CoAP: the attempt ends cleanly.
    Never,
    /// The cloud fetch and a retry with its keys; never CoAP `/cert`, `/dh`.
    FetchOnly,
}

impl ReprovisionMode {
    pub const VALUES: &'static str = "never|fetch-only|full";

    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "full" => Ok(Self::Full),
            "never" => Ok(Self::Never),
            "fetch-only" | "fetchonly" => Ok(Self::FetchOnly),
            other => Err(format!(
                "unknown re-provision mode '{other}' (expected {})",
                Self::VALUES
            )),
        }
    }

    /// The name as logged.
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Never => "never",
            Self::FetchOnly => "fetch-only",
        }
    }
}

/// The mode from the CLI flag and the environment; the flag wins.
pub fn resolve(cli: Option<&str>, env: Option<&str>) -> Result<ReprovisionMode, String> {
    if let Some(value) = cli {
        return ReprovisionMode::parse(value).map_err(|e| format!("--reprovision: {e}"));
    }
    match env.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => ReprovisionMode::parse(value).map_err(|e| format!("{ENV_VAR}: {e}")),
        None => Ok(ReprovisionMode::Full),
    }
}

static MODE: AtomicU8 = AtomicU8::new(0);

/// Set the process-wide mode (once, at startup).
pub fn set_mode(mode: ReprovisionMode) {
    MODE.store(
        match mode {
            ReprovisionMode::Full => 0,
            ReprovisionMode::Never => 1,
            ReprovisionMode::FetchOnly => 2,
        },
        Ordering::SeqCst,
    );
}

/// The active mode (`Full` until set).
pub fn mode() -> ReprovisionMode {
    match MODE.load(Ordering::SeqCst) {
        1 => ReprovisionMode::Never,
        2 => ReprovisionMode::FetchOnly,
        _ => ReprovisionMode::Full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_parse_and_bad_ones_are_refused() {
        assert_eq!(ReprovisionMode::parse("full"), Ok(ReprovisionMode::Full));
        assert_eq!(ReprovisionMode::parse("Never"), Ok(ReprovisionMode::Never));
        assert_eq!(
            ReprovisionMode::parse(" fetch-only "),
            Ok(ReprovisionMode::FetchOnly)
        );
        assert!(ReprovisionMode::parse("fetch").is_err());
        assert!(ReprovisionMode::parse("").is_err());
    }

    #[test]
    fn the_flag_wins_over_the_environment() {
        assert_eq!(resolve(None, None), Ok(ReprovisionMode::Full));
        assert_eq!(resolve(None, Some("never")), Ok(ReprovisionMode::Never));
        assert_eq!(
            resolve(Some("fetch-only"), Some("never")),
            Ok(ReprovisionMode::FetchOnly)
        );
        assert_eq!(
            resolve(Some("full"), Some("junk")),
            Ok(ReprovisionMode::Full)
        );
        assert!(resolve(None, Some("junk")).unwrap_err().contains(ENV_VAR));
        assert!(resolve(Some("junk"), None)
            .unwrap_err()
            .contains("--reprovision"));
    }

    #[test]
    fn the_unset_mode_is_full() {
        // Tests never call `set_mode`.
        assert_eq!(mode(), ReprovisionMode::Full);
    }
}
