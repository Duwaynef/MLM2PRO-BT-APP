//! The one saved Wi-Fi network both MLM units use. It lives where the
//! MLM2PRO always kept it (`Monitors.Mlm2Pro.WifiSsid` / `WifiPassword`, the
//! password coded on disk), so existing files keep working; the MLM2XPRO
//! reads and writes the same two values through these helpers.

use crate::settings::AppSettings;

/// What the unit is to join.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedWifi {
    pub ssid: String,
    pub phrase: String,
}

impl SavedWifi {
    pub fn is_set(&self) -> bool {
        !self.ssid.trim().is_empty()
    }
}

/// The saved network, name trimmed.
pub fn load(settings: &AppSettings) -> SavedWifi {
    let wifi = &settings.monitors.mlm2pro.native_wifi;
    SavedWifi {
        ssid: wifi.wifi_ssid.trim().to_string(),
        phrase: wifi.wifi_phrase.clone(),
    }
}

/// Save the network for both units.
pub fn store(settings: &mut AppSettings, ssid: &str, phrase: String) {
    let wifi = &mut settings.monitors.mlm2pro.native_wifi;
    wifi.wifi_ssid = ssid.trim().to_string();
    wifi.wifi_phrase = phrase;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{load_settings, save_settings};

    #[test]
    fn both_units_see_one_network() {
        let mut s = AppSettings::default();
        assert!(!load(&s).is_set());
        store(&mut s, "  HomeNet ", "pw1".into());
        let seen = load(&s);
        assert_eq!(
            seen,
            SavedWifi {
                ssid: "HomeNet".into(),
                phrase: "pw1".into()
            }
        );
        // The MLM2PRO's own fields are the store, under the old keys.
        assert_eq!(s.monitors.mlm2pro.native_wifi.wifi_ssid, "HomeNet");
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["Monitors"]["Mlm2Pro"]["WifiSsid"], "HomeNet");
    }

    #[test]
    fn an_existing_mlm2pro_file_gives_the_xpro_its_network() {
        let keep = crate::testdirs::TempDirGuard::new("shared-wifi");
        let path = keep.path().join("Settings.json");
        let mut s = AppSettings::default();
        store(&mut s, "SimNet", "hunter2".into());
        save_settings(&path, &s).unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("hunter2"), "password is coded on disk");
        let loaded = load_settings(&path);
        assert_eq!(
            load(&loaded),
            SavedWifi {
                ssid: "SimNet".into(),
                phrase: "hunter2".into()
            }
        );
    }
}
