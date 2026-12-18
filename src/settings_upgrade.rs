//! Brings settings documents of older versions into the current layout.
//!
//! Every file carries the version of its layout as `SettingsVersion`. Files
//! without one count as version 0: those of the original C# app, which has no
//! `NativeWifi`, `Video` and `Monitors` sections, and those of the first Rust
//! versions.
//!
//! When a change to the layout needs more than a default for a new key, raise
//! [`CURRENT_VERSION`] and add a step to [`upgrade`]. Removing a setting needs
//! neither: keys nobody reads are dropped by the next save.

use serde_json::{Map, Value};

pub const VERSION_KEY: &str = "SettingsVersion";
pub const CURRENT_VERSION: u64 = 3;

type Document = Map<String, Value>;

pub fn version(document: &Document) -> u64 {
    document
        .get(VERSION_KEY)
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// Change `document` to the layout of [`CURRENT_VERSION`].
pub fn upgrade(document: &mut Document) {
    let version = version(document);
    if version < 1 {
        fix_key_case(document);
        keep_external_putting(document);
        move_mlm2pro_settings(document);
    }
    if version < 2 {
        reset_alignment_gate(document);
    }
    if version < 3 {
        set_simulator_choice(document);
    }
}

/// Version 3 added `OpenConnect/Simulator`. Older files say nothing about the
/// simulator: a stock GSPro setup (a loopback or missing address and port 921
/// or none) becomes [`Simulator::Auto`](crate::settings::Simulator::Auto),
/// which is written as no key at all. Anything else keeps the user's address
/// and port, with the simulator that port belongs to.
fn set_simulator_choice(document: &mut Document) {
    let Some(Value::Object(open_connect)) = document.get_mut("OpenConnect") else {
        return;
    };
    let address = open_connect
        .get("GsProIp")
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1");
    let port = open_connect.get("GsProPort").and_then(Value::as_u64);
    let loopback = address == "127.0.0.1" || address.eq_ignore_ascii_case("localhost");
    if loopback && port.is_none_or(|port| port == 921) {
        return; // Auto finds it; write nothing.
    }
    let simulator = match port {
        Some(921) => "GsPro",
        Some(999) => "InfiniteTees",
        Some(9210) => "MuniGolf",
        _ => "Custom",
    };
    open_connect.insert("Simulator".to_string(), Value::String(simulator.to_string()));
}

/// "Require Alignment Before Session" used to be off by default, and every file
/// has all settings in it, so an old `false` says nothing about the user's
/// wish. Give it the new default once; turning it off again is kept.
fn reset_alignment_gate(document: &mut Document) {
    if let Some(Value::Object(video)) = document.get_mut("Video") {
        if video.get("AlignmentGateEnabled") == Some(&Value::Bool(false)) {
            video.remove("AlignmentGateEnabled");
        }
    }
}

/// Every key version 0 can have in a section that still matters.
const V0_KEYS: [(&str, &[&str]); 6] = [
    (
        "ApplicationSettings",
        &[
            "DarkTheme",
            "Theme",
            "HighContrast",
            "DebugConsole",
            "RotateLogOnStartup",
            "BackupLogOnRotate",
            "LogLevel",
            "UiScalePercent",
        ],
    ),
    (
        "OpenConnect",
        &[
            "AutoStartGsPro",
            "SkipGsProLauncher",
            "GsProIp",
            "GsProPort",
            "GsProExe",
            "EnableApiRelay",
            "ApiRelayPort",
            "PretendSquareGolf",
        ],
    ),
    (
        "LaunchMonitor",
        &[
            "AutoStartLaunchMonitor",
            "ReconnectInterval",
            "AutoDisarm",
            "CustomExportPath",
            "ConnectionMode",
            "BluetoothDeviceName",
            "AutoWake",
            "KnownBluetoothIDs",
        ],
    ),
    (
        "NativeWifi",
        &[
            "WifiSsid",
            "WifiPassword",
            "AlgoMode",
            "AutoProvisionWifi",
            "KmsCache",
        ],
    ),
    (
        "WebApiSettings",
        &[
            "WebApiUrl",
            "WebApiToken",
            "WebApiUserId",
            "WebApiExpireDate",
            "WebApiDeviceId",
        ],
    ),
    (
        "Putting",
        &[
            "PuttingEnabled",
            "AutoStartPutting",
            "HideConsoleWindow",
            "PuttingPort",
            "LaunchBallTracker",
            "OnlyLaunchWhenPutting",
            "AutoHidePuttingWhenAutoLaunchDisabled",
            "KeepPuttingCamOnTop",
            "WebcamIndex",
            "BallColor",
            "CamPreviewWidth",
            "ExePath",
            "AdditionalExeArgs",
            "HideExeLogs",
            "UseNativePutting",
        ],
    ),
];

/// The settings that moved to `Monitors.Mlm2Pro`, by their former section.
const MLM2PRO_KEYS: [(&str, &[&str]); 3] = [
    (
        "LaunchMonitor",
        &[
            "ConnectionMode",
            "BluetoothDeviceName",
            "AutoWake",
            "KnownBluetoothIDs",
        ],
    ),
    (V0_KEYS[3].0, V0_KEYS[3].1),
    (V0_KEYS[4].0, V0_KEYS[4].1),
];

/// The C# app did not care about upper and lower case, and earlier releases of
/// it wrote `GSProEXE` or `WebApiURL`.
fn fix_key_case(document: &mut Document) {
    for (section, keys) in V0_KEYS {
        let Some(Value::Object(values)) = document.get_mut(section) else {
            continue;
        };
        for &key in keys {
            if values.contains_key(key) {
                continue;
            }
            let other = values.keys().find(|k| k.eq_ignore_ascii_case(key)).cloned();
            if let Some(value) = other.and_then(|other| values.remove(&other)) {
                values.insert(key.to_string(), value);
            }
        }
    }
}

/// The C# app only knew the external tracker. Whoever used it keeps it; the
/// built-in one is the default for everybody else.
fn keep_external_putting(document: &mut Document) {
    if let Some(Value::Object(putting)) = document.get_mut("Putting") {
        if putting.get("PuttingEnabled") == Some(&Value::Bool(true)) {
            putting
                .entry("UseNativePutting")
                .or_insert(Value::Bool(false));
        }
    }
}

/// The last version 0 files have both layouts. `Monitors` wins there.
fn move_mlm2pro_settings(document: &mut Document) {
    let object = |value: Option<Value>| match value {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    };
    let mut monitors = object(document.remove("Monitors"));
    let mut mlm2pro = object(monitors.remove("Mlm2Pro"));
    mlm2pro.retain(|_, value| !value.is_null());
    for (section, keys) in MLM2PRO_KEYS {
        let Some(Value::Object(old)) = document.get_mut(section) else {
            continue;
        };
        for &key in keys {
            if let Some(value) = old.remove(key) {
                mlm2pro.entry(key).or_insert(value);
            }
        }
    }
    document.remove("NativeWifi");
    document.remove("WebApiSettings");
    monitors.insert("Mlm2Pro".to_string(), Value::Object(mlm2pro));
    document.insert("Monitors".to_string(), Value::Object(monitors));
}

#[cfg(test)]
mod tests {
    use crate::launch_monitor::mlm2pro::ConnectionMode;
    use crate::settings::{load_settings_with_warning, read_exported_settings, AppSettings};
    use serde_json::{json, Value};
    use std::path::PathBuf;

    /// What the last C# release (.NET 9) writes: every property of its settings
    /// classes in order, here with values changed from their defaults.
    const DOTNET: &str = r#"{
  "ApplicationSettings": {
    "DarkTheme": false,
    "Accent": "Blue",
    "DebugConsole": false
  },
  "OpenConnect": {
    "AutoStartGsPro": true,
    "SkipGsProLauncher": true,
    "GsProIp": "192.0.2.50",
    "GsProPort": 999,
    "GsProExe": "D:\\GSPro\\GSPro.exe",
    "EnableApiRelay": true,
    "ApiRelayPort": 1951,
    "PretendSquareGolf": false,
    "LogSquareGolfHeartbeatMessages": true
  },
  "WebApiSettings": {
    "WebApiUrl": "https://mlm.rapsodo.com/api/simulator/user/",
    "WebApiToken": "plain-code",
    "WebApiUserId": 42,
    "WebApiExpireDate": 1900000000,
    "WebApiDeviceId": 7
  },
  "LaunchMonitor": {
    "AutoStartLaunchMonitor": false,
    "BluetoothDeviceName": "MLM2-TEST",
    "ReconnectInterval": 25,
    "UseBackupManager": false,
    "AutoWake": false,
    "AutoDisarm": true,
    "CustomExportPath": "MyExport",
    "KnownBluetoothIDs": [
      "test-id-1"
    ]
  },
  "Putting": {
    "PuttingEnabled": true,
    "AutoStartPutting": true,
    "HideConsoleWindow": false,
    "PuttingPort": 8888,
    "LaunchBallTracker": true,
    "OnlyLaunchWhenPutting": false,
    "AutoHidePuttingWhenAutoLaunchDisabled": false,
    "KeepPuttingCamOnTop": false,
    "WebcamIndex": 2,
    "BallColor": "orange",
    "CamPreviewWidth": 640,
    "ExePath": "./ball_tracking/ball_tracking.exe",
    "AdditionalExeArgs": "--extra",
    "HideExeLogs": false
  }
}"#;

    fn temp_file(tag: &str) -> PathBuf {
        let name = format!("settings-upgrade-{tag}-{}", rand::random::<u64>());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("Settings.json")
    }

    fn assert_has_dotnet_values(s: &AppSettings) {
        let mut expected = AppSettings::default();
        expected.application_settings.dark_theme = false;
        let oc = &mut expected.open_connect;
        // A remote address on port 999 is Infinite Tees, kept as it is.
        oc.simulator = crate::settings::Simulator::InfiniteTees;
        oc.auto_start_gs_pro = true;
        oc.skip_gs_pro_launcher = true;
        oc.gs_pro_ip = "192.0.2.50".into();
        oc.gs_pro_port = 999;
        oc.gs_pro_exe = r"D:\GSPro\GSPro.exe".into();
        oc.enable_api_relay = true;
        oc.api_relay_port = 1951;
        let lm = &mut expected.launch_monitor;
        lm.auto_start_launch_monitor = false;
        lm.reconnect_interval = 25;
        lm.auto_disarm = true;
        lm.custom_export_path = "MyExport".into();
        // The file names no model: it keeps the unit its active monitor is.
        expected.monitors.rapsodo_model = crate::settings::RapsodoModel::Mlm2Pro;
        let mlm2pro = &mut expected.monitors.mlm2pro;
        mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle;
        mlm2pro.bluetooth_device_name = "MLM2-TEST".into();
        mlm2pro.auto_wake = false;
        mlm2pro.known_bluetooth_ids = vec!["test-id-1".into()];
        mlm2pro.web_api.web_api_code = "plain-code".into();
        mlm2pro.web_api.web_api_user_id = 42;
        mlm2pro.web_api.web_api_expire_date = 1_900_000_000;
        mlm2pro.web_api.web_api_device_id = 7;
        let putting = &mut expected.putting;
        putting.putting_enabled = true;
        putting.use_native_putting = false;
        putting.hide_console_window = false;
        putting.only_launch_when_putting = false;
        putting.auto_hide_putting_when_auto_launch_disabled = false;
        putting.keep_putting_cam_on_top = false;
        putting.webcam_index = 2;
        putting.ball_color = "orange".into();
        putting.cam_preview_width = 640;
        putting.additional_exe_args = "--extra".into();
        putting.hide_exe_logs = false;
        assert_eq!(*s, expected);
    }

    #[test]
    fn a_dotnet_file_is_taken_over_cleaned_and_saved_in_the_new_format() {
        let path = temp_file("dotnet");
        // Windows line ends, and the mark Notepad may add.
        let file = format!("\u{feff}{}", DOTNET.replace('\n', "\r\n"));
        std::fs::write(&path, &file).unwrap();

        // Importing it leaves the file alone.
        let (imported, note) = read_exported_settings(&path).unwrap();
        assert_has_dotnet_values(&imported);
        assert_eq!(note, None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file);

        // Starting the app in the old folder replaces it.
        let (loaded, warning) = load_settings_with_warning(&path);
        assert_has_dotnet_values(&loaded);
        assert_eq!(warning, None);
        let text = std::fs::read_to_string(&path).unwrap();
        let saved: Value = serde_json::from_str(&text).unwrap();
        let sections: Vec<&String> = saved.as_object().unwrap().keys().collect();
        assert_eq!(
            sections,
            [
                "ApplicationSettings",
                "LaunchMonitor",
                "Monitors",
                "OpenConnect",
                "Putting",
                "SettingsVersion",
                "Video",
                "Web"
            ]
        );
        assert!(text.starts_with("{\n  \"SettingsVersion\": 3,"), "{text}");
        for gone in [
            "Accent",
            "UseBackupManager",
            "LogSquareGolfHeartbeatMessages",
            "plain-code",
        ] {
            assert!(!text.contains(gone), "{gone}");
        }
        assert_eq!(text.matches("\"WebApiToken\": \"enc:").count(), 1);
        assert_eq!(load_settings_with_warning(&path), (loaded, None));

        let backup = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| Some(e.ok()?.path()))
            .find(|p| p.to_string_lossy().contains("before-upgrade"))
            .expect("the old file is kept");
        assert!(!std::fs::read_to_string(&backup)
            .unwrap()
            .contains("plain-code"));
        assert_has_dotnet_values(&read_exported_settings(&backup).unwrap().0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn key_names_of_earlier_dotnet_releases_are_understood() {
        let path = temp_file("names");
        let old = json!({
            "OpenConnect": { "GSProEXE": "D:\\x.exe", "GSProPort": 999, "APIRelayPort": 1951 },
            "WebApiSettings": { "WebApiURL": "https://example.invalid/", "WebApiSecret": "x" },
            "LaunchMonitor": { "DebugLogging": true, "Altitude": 0, "Battery": null }
        });
        std::fs::write(&path, old.to_string()).unwrap();
        let (settings, note) = read_exported_settings(&path).unwrap();
        assert_eq!(note, None);
        assert_eq!(settings.open_connect.gs_pro_exe, r"D:\x.exe");
        assert_eq!(settings.open_connect.gs_pro_port, 999);
        assert_eq!(settings.open_connect.api_relay_port, 1951);
        let url = &settings.monitors.mlm2pro.web_api.web_api_url;
        assert_eq!(url, "https://example.invalid/");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_old_default_of_the_alignment_gate_is_replaced_once() {
        let path = temp_file("gate");
        let gate_of = |version: u64, gate: bool| {
            let file = json!({
                "SettingsVersion": version,
                "LaunchMonitor": {},
                "Video": { "AlignmentGateEnabled": gate, "ReduceLiveVideo": true }
            });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!((settings.video.reduce_live_video, warning), (true, None));
            settings.video.alignment_gate_enabled
        };
        assert!(AppSettings::default().video.alignment_gate_enabled);
        assert!(gate_of(1, false), "nobody chose that");
        assert!(gate_of(1, true));
        assert!(!gate_of(super::CURRENT_VERSION, false), "turned off since");
        // Also after the upgrade has rewritten the file.
        assert!(gate_of(1, false));
        let (mut settings, _) = load_settings_with_warning(&path);
        settings.video.alignment_gate_enabled = false;
        crate::settings::save_settings(&path, &settings).unwrap();
        assert!(!load_settings_with_warning(&path).0.video.alignment_gate_enabled);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn only_users_of_the_external_tracker_stay_with_it() {
        let native = |putting: Value| {
            let path = temp_file("putting");
            let file = json!({ "OpenConnect": {}, "Putting": putting });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, _) = read_exported_settings(&path).unwrap();
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            settings.putting.use_native_putting
        };
        assert!(!native(json!({ "PuttingEnabled": true })));
        assert!(native(json!({ "PuttingEnabled": false })));
        assert!(native(
            json!({ "PuttingEnabled": true, "UseNativePutting": true })
        ));
    }

    /// Version 3 gave the simulator a choice of its own. Old files only had
    /// an address and a port: a stock GSPro setup becomes Auto (no key), the
    /// rest keeps its address and port with the simulator that port belongs
    /// to. A file already in version 3 is never touched by this step.
    #[test]
    fn the_simulator_choice_is_guessed_once_from_address_and_port() {
        let choice = |version: u64, open_connect: Value| {
            let path = temp_file("sim");
            let file = json!({ "SettingsVersion": version, "OpenConnect": open_connect });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!(warning, None);
            let simulator = settings.open_connect.simulator;
            let (ip, port) = (
                settings.open_connect.gs_pro_ip.clone(),
                settings.open_connect.gs_pro_port,
            );
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            (simulator, ip, port)
        };
        use crate::settings::Simulator;

        // Stock GSPro setups: nothing is written, Auto applies.
        for file in [
            json!({}),
            json!({ "GsProIp": "127.0.0.1" }),
            json!({ "GsProIp": "localhost", "GsProPort": 921 }),
            json!({ "GsProIp": "127.0.0.1", "GsProPort": 921 }),
        ] {
            let (simulator, _, port) = choice(2, file.clone());
            assert_eq!(simulator, Simulator::Auto, "{file}");
            let _ = port;
        }
        // No OpenConnect section at all.
        let path = temp_file("sim-missing");
        std::fs::write(&path, json!({ "SettingsVersion": 2 }).to_string()).unwrap();
        assert_eq!(
            load_settings_with_warning(&path).0.open_connect.simulator,
            Simulator::Auto
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        // Known ports keep their simulator; the address and port stay.
        let (simulator, ip, port) = choice(1, json!({ "GsProIp": "192.0.2.50", "GsProPort": 921 }));
        assert_eq!((simulator, ip.as_str(), port), (Simulator::GsPro, "192.0.2.50", 921));
        let (simulator, _, port) = choice(2, json!({ "GsProPort": 999 }));
        assert_eq!((simulator, port), (Simulator::InfiniteTees, 999));
        let (simulator, _, port) = choice(2, json!({ "GsProIp": "localhost", "GsProPort": 9210 }));
        assert_eq!((simulator, port), (Simulator::MuniGolf, 9210));
        // Anything else is the user's own setup.
        let (simulator, _, port) = choice(0, json!({ "GsProPort": 1921 }));
        assert_eq!((simulator, port), (Simulator::Custom, 1921));
        let (simulator, ip, _) = choice(2, json!({ "GsProIp": "192.0.2.7" }));
        assert_eq!((simulator, ip.as_str()), (Simulator::Custom, "192.0.2.7"));

        // Version 3 files are left alone, including a bad value that falls
        // back to Auto on its own.
        let (simulator, _, _) = choice(3, json!({ "GsProPort": 921, "Simulator": "MuniGolf" }));
        assert_eq!(simulator, Simulator::MuniGolf);
        let (simulator, _, _) = choice(3, json!({ "GsProPort": 999, "Simulator": "Neon" }));
        assert_eq!(simulator, Simulator::Auto);
    }
}
