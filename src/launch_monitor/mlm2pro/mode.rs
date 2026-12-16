//! Which of the MLM2PRO's two transports is in use.

use serde::{Deserialize, Serialize};

/// Stored as `ConnectionMode` in `Settings.json`, so renaming a
/// variant breaks saved settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    #[default]
    ThirdPartyBle,
    NativeWifi,
}
