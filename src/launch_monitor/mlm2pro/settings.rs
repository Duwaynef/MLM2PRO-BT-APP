//! MLM2PRO settings, stored as `Monitors.Mlm2Pro` in `Settings.json`.

use crate::launch_monitor::mlm2pro::{ConnectionMode, WifiMode};
use crate::settings::{decrypt_setting_value, deserialize_null_default, encrypt_setting_value};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Mlm2ProSettings {
    pub connection_mode: ConnectionMode,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub bluetooth_device_name: String,
    pub auto_wake: bool,
    #[serde(
        rename = "KnownBluetoothIDs",
        deserialize_with = "deserialize_null_default"
    )]
    pub known_bluetooth_ids: Vec<String>,
    #[serde(flatten)]
    pub native_wifi: NativeWifiSettings,
    #[serde(flatten)]
    pub web_api: WebApiSettings,
}

impl Default for Mlm2ProSettings {
    fn default() -> Self {
        Self {
            connection_mode: ConnectionMode::ThirdPartyBle,
            bluetooth_device_name: "MLM2-".to_string(),
            auto_wake: true,
            known_bluetooth_ids: Vec::new(),
            native_wifi: NativeWifiSettings::default(),
            web_api: WebApiSettings::default(),
        }
    }
}

impl Mlm2ProSettings {
    /// Take over what the user can edit on the Settings page. The device name,
    /// known ids, KMS cache and web API account belong to the driver.
    ///
    /// The draft is a copy from when the page was opened, while the driver
    /// keeps storing fresh credentials during a session. Never copy a whole
    /// section from it: that would roll them back.
    pub fn merge_draft(&mut self, draft: &Self) {
        // LaunchMonitor (preserve bluetooth_device_name & known_bluetooth_ids)
        self.connection_mode = draft.connection_mode;
        self.auto_wake = draft.auto_wake;
        // Native Wi-Fi (preserve kms_cache)
        self.native_wifi.wifi_mode = draft.native_wifi.wifi_mode;
        self.native_wifi.wifi_ssid = draft.native_wifi.wifi_ssid.clone();
        self.native_wifi.wifi_password = draft.native_wifi.wifi_password.clone();
        self.native_wifi.algo_mode = draft.native_wifi.algo_mode;
        self.native_wifi.auto_provision_wifi = draft.native_wifi.auto_provision_wifi;
    }

    /// Defaults, except for the credentials and the known devices.
    pub fn restored_defaults(&self) -> Self {
        Self {
            known_bluetooth_ids: self.known_bluetooth_ids.clone(),
            native_wifi: NativeWifiSettings {
                kms_cache: self.native_wifi.kms_cache.clone(),
                ..NativeWifiSettings::default()
            },
            web_api: self.web_api.clone(),
            ..Self::default()
        }
    }

    fn secrets_mut(&mut self) -> impl Iterator<Item = &mut String> {
        [
            &mut self.native_wifi.wifi_password,
            &mut self.web_api.web_api_token,
        ]
        .into_iter()
        .chain(self.native_wifi.kms_cache.values_mut().flat_map(|creds| {
            [
                &mut creds.comm_key,
                &mut creds.dh_data,
                &mut creds.session_key,
                &mut creds.session_secret,
            ]
        }))
    }

    /// Turn every secret into its on-disk `enc:<hex>` form.
    pub fn encrypt_secrets(&mut self) -> Result<()> {
        for secret in self.secrets_mut() {
            *secret = encrypt_setting_value(secret)?;
        }
        Ok(())
    }

    /// Undo [`encrypt_secrets`](Self::encrypt_secrets). Returns whether any
    /// secret was stored as plaintext, so the file has to be saved again.
    pub fn decrypt_secrets(&mut self) -> bool {
        let mut had_plaintext = false;
        for secret in self.secrets_mut() {
            let (plain, was_plaintext) = decrypt_setting_value(secret);
            *secret = plain;
            had_plaintext |= was_plaintext;
        }
        had_plaintext
    }
}

/// Account for the 3rd-party Bluetooth authorization, maintained by the driver.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct WebApiSettings {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub web_api_url: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub web_api_token: String,
    pub web_api_user_id: i32,
    pub web_api_expire_date: i64,
    pub web_api_device_id: i32,
}

impl Default for WebApiSettings {
    fn default() -> Self {
        Self {
            web_api_url: "https://mlm.rapsodo.com/api/simulator/user/".to_string(),
            web_api_token: String::new(),
            web_api_user_id: 0,
            web_api_expire_date: 0,
            web_api_device_id: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct CachedKmsCredentials {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub comm_key: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub dh_data: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub session_key: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub session_secret: String,
    pub coap_sent: bool,
    /// Internal-only: last successfully decrypted LAN IP for this serial.
    /// Used for reconnect IP recovery when `ClientIpAddress` (0x0034) fails
    /// with a stale-key Unpad Error on FW 4.1.19 (Client mode). Deliberately
    /// has no UI field — it is never user-editable.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub last_known_ip: String,
}

impl CachedKmsCredentials {
    pub fn is_complete(&self) -> bool {
        !self.comm_key.is_empty()
            && !self.dh_data.is_empty()
            && !self.session_key.is_empty()
            && !self.session_secret.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct NativeWifiSettings {
    /// Which network the unit joins. Missing in files written before this
    /// setting existed, which therefore keep [`WifiMode::LocalNetwork`].
    #[serde(default)]
    pub wifi_mode: WifiMode,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub wifi_ssid: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub wifi_password: String,
    pub algo_mode: i32,
    pub auto_provision_wifi: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub kms_cache: BTreeMap<String, CachedKmsCredentials>,
}

impl NativeWifiSettings {
    /// Whether the user has chosen how the unit gets onto Wi-Fi: its own
    /// hotspot, or a home network by name. A new installation has neither.
    pub fn is_configured(&self) -> bool {
        match self.wifi_mode {
            WifiMode::DirectAp => true,
            WifiMode::LocalNetwork => !self.wifi_ssid.trim().is_empty(),
        }
    }
}
