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
pub const CURRENT_VERSION: u64 = 8;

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
    if version < 4 {
        rename_nordic_theme(document);
        set_contrast_level_from_legacy(document);
    }
    if version < 5 {
        replace_check_preview_updates(document);
        default_wait_for_both(document);
        default_shot_table_columns(document);
    }
    if version < 6 {
        merge_remote_layouts(document);
    }
    if version < 7 {
        ball_video_on_for_everyone(document);
    }
    if version < 8 {
        migrate_mlm2xpro_wifi(document);
    }
}

/// Version 8 removed `Monitors.Mlm2xPro.WifiSsid` / `WifiPassword` so both
/// Rapsodo units share `Monitors.Mlm2Pro`'s saved Wi-Fi credentials. Copy any
/// non-empty XPRO credentials (keeping `WifiPassword`'s `enc:<hex>` value as
/// is) into `Monitors.Mlm2Pro` when `Mlm2Pro.WifiSsid` is empty or absent, and
/// remove the deprecated keys from `Mlm2xPro`.
fn migrate_mlm2xpro_wifi(document: &mut Document) {
    let Some(Value::Object(monitors)) = document.get_mut("Monitors") else {
        return;
    };
    let (xpro_ssid, xpro_pass) = {
        let Some(Value::Object(xpro)) = monitors.get_mut("Mlm2xPro") else {
            return;
        };
        (xpro.remove("WifiSsid"), xpro.remove("WifiPassword"))
    };
    let has_mlm2pro_ssid = monitors
        .get("Mlm2Pro")
        .and_then(|v| v.get("WifiSsid"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let xpro_ssid = xpro_ssid.filter(|v| v.as_str().is_some_and(|s| !s.is_empty()));
    let xpro_pass = xpro_pass.filter(|v| v.as_str().is_some_and(|s| !s.is_empty()));
    if !has_mlm2pro_ssid {
        if let Some(ssid) = xpro_ssid {
            let entry = monitors
                .entry("Mlm2Pro".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(mlm2pro) = entry {
                mlm2pro.insert("WifiSsid".to_string(), ssid);
                match xpro_pass {
                    Some(pass) => {
                        mlm2pro.insert("WifiPassword".to_string(), pass);
                    }
                    None => {
                        mlm2pro.remove("WifiPassword");
                    }
                }
            }
        }
    }
}

/// Version 7 turned the ball position video on for everybody: the popup is
/// borderless, it closes on a shot, a disarm or a disconnect whatever the
/// settings say, so showing it by default is safe. A file below 7 gets the
/// key set on, whatever it held — the switch is the one thing the upgrade
/// decides. A file at 7 or newer keeps whatever the user chose since, and a
/// file without the key takes the new default when it loads.
fn ball_video_on_for_everyone(document: &mut Document) {
    for unit in ["Mlm2Pro", "Mlm2xPro"] {
        let Some(Value::Object(monitors)) = document.get_mut("Monitors") else {
            continue;
        };
        let Some(Value::Object(settings)) = monitors.get_mut(unit) else {
            continue;
        };
        settings.insert("ShowBallPositionVideo".to_string(), Value::Bool(true));
    }
}

/// The simulators in the order a merge falls back through when the user's
/// own pick does not name a stored entry: GSPro first.
const REMOTE_MERGE_ORDER: [&str; 5] = ["gspro", "pureplay", "maxbogey", "munigolf", "infinitetees"];

/// The simulator id an `OpenConnect.Simulator` choice stands for.
fn remote_sim_of_choice(choice: &str) -> Option<&'static str> {
    Some(match choice {
        "GsPro" => "gspro",
        "InfiniteTees" => "infinitetees",
        "MuniGolf" => "munigolf",
        "MaxBogey" => "maxbogey",
        "PureplayConnect" | "PureplayOpenConnect" => "pureplay",
        _ => return None,
    })
}

/// Version 6 made the hotkey remote's layouts one set for every simulator:
/// a built-in is stored under its template (`general`), not `general/<sim>`,
/// and the simulator only picks the keys. A file with changes stored for
/// several simulators keeps ONE entry per template: the one of the simulator
/// the user's last pick in the remote named (`ActiveLayout` = `<template>/<sim>`),
/// else the simulator they chose in Settings, else GSPro, else the first
/// stored one. The other simulators' entries are dropped (the upgrade's
/// backup keeps them). Custom layouts are all kept; only their `From` loses
/// its simulator part, and `ActiveLayout` its. `AutoSelect` no longer exists.
fn merge_remote_layouts(document: &mut Document) {
    let chosen_sim = document
        .get("OpenConnect")
        .and_then(|o| o.get("Simulator"))
        .and_then(Value::as_str)
        .and_then(remote_sim_of_choice);
    let Some(Value::Object(remote)) = document.get_mut("Remote") else {
        return;
    };
    remote.remove("AutoSelect");
    let template_of = |id: &str| id.split('/').next().unwrap_or("").to_string();
    let sim_of = |id: &str| id.split_once('/').map(|(_, sim)| sim.to_string());
    let last_pick = remote
        .get("ActiveLayout")
        .and_then(Value::as_str)
        .and_then(sim_of);
    if let Some(Value::Object(overrides)) = remote.get_mut("Overrides") {
        let old = std::mem::take(overrides);
        let mut templates: Vec<String> = Vec::new();
        for key in old.keys() {
            let template = template_of(key);
            if !templates.contains(&template) {
                templates.push(template);
            }
        }
        for template in templates {
            let entry_of = |sim: &str| old.get(&format!("{template}/{sim}"));
            let usable = |sim: &str| entry_of(sim).is_some_and(|v| v.is_object());
            let pick = last_pick
                .as_deref()
                .into_iter()
                .chain(chosen_sim)
                .chain(REMOTE_MERGE_ORDER)
                .find(|sim| usable(sim))
                .map(str::to_string)
                // An entry of no known simulator, or already merged.
                .or_else(|| old.contains_key(&template).then(String::new));
            let value = match pick.as_deref() {
                Some("") => old.get(&template).cloned(),
                Some(sim) => entry_of(sim).cloned(),
                None => None,
            };
            if let Some(value) = value {
                overrides.insert(template, value);
            }
        }
    }
    if let Some(Value::Array(layouts)) = remote.get_mut("CustomLayouts") {
        for layout in layouts {
            if let Some(Value::String(from)) = layout.get_mut("From") {
                *from = template_of(from);
            }
        }
    }
    if let Some(Value::String(active)) = remote.get_mut("ActiveLayout") {
        if active.contains('/') {
            *active = template_of(active);
        }
    }
}

/// Version 5 turned "Wait for Both Videos" on by default. A file that says
/// nothing about the switch never saved a value and takes the new default —
/// and so does a file that says `false`: preview 8 wrote `false` for every
/// user (the default of the day, checkbox and all), so in an older file
/// `false` is not a choice either and takes the new default like a key that
/// was never saved. A saved `true` stays; files of the current version are
/// never touched by the step — what they carry is what the user saved.
fn default_wait_for_both(document: &mut Document) {
    let Some(Value::Object(video)) = document.get_mut("Video") else {
        return;
    };
    let not_chosen = !matches!(video.get("ReplayWaitForBoth"), Some(Value::Bool(true)));
    if not_chosen {
        video.insert("ReplayWaitForBoth".to_string(), Value::Bool(true));
    }
}

/// Version 5 narrowed the Shot Data table's default columns from all twenty
/// metrics to the nine most used. A file whose saved list is exactly the old
/// default never chose its columns and moves to the new default; a list the
/// user arranged — another order, another subset — is theirs and stays.
/// Files without the section keep whatever the default is as they read it.
fn default_shot_table_columns(document: &mut Document) {
    let list = |ids: &[crate::ui::shot_metrics::MetricId]| {
        ids.iter()
            .map(|id| serde_json::to_value(id).unwrap())
            .collect::<Vec<_>>()
    };
    let old_default = list(&crate::ui::shot_metrics::TABLE_ORDER);
    let new_default = list(&crate::ui::shot_metrics::TABLE_DEFAULT);
    let Some(Value::Object(home)) = document.get_mut("HomePanels") else {
        return;
    };
    let Some(Value::Object(table)) = home.get_mut("ShotsTable") else {
        return;
    };
    if table.get("Values").and_then(Value::as_array) == Some(&old_default) {
        table.insert("Values".to_string(), Value::Array(new_default));
    }
}

/// Version 5 replaced the "Offer preview/test builds" switch with the update
/// channel: a saved `CheckPreviewUpdates: true` becomes `UpdateChannel:
/// "Preview"`; `false` or absent leaves the channel unset — the build's own
/// channel — and the switch itself is dropped from the rewritten file.
/// Version 4 never shipped, so the preview builds that carried the switch are
/// covered by this step too.
fn replace_check_preview_updates(document: &mut Document) {
    let Some(Value::Object(app)) = document.get_mut("ApplicationSettings") else {
        return;
    };
    if app.get("CheckPreviewUpdates") == Some(&Value::Bool(true))
        && !app.contains_key("UpdateChannel")
    {
        app.insert(
            "UpdateChannel".to_string(),
            Value::String("Preview".to_string()),
        );
    }
    app.remove("CheckPreviewUpdates");
}

/// Version 4 replaced the High Contrast switch with the contrast levels:
/// a saved `HighContrast: true` becomes `ContrastLevel: "High"`, `false`
/// (or absent-with-false) "Standard", and the switch itself is dropped from
/// the rewritten file — the level is the one setting now. Files that never
/// had the key keep the default.
fn set_contrast_level_from_legacy(document: &mut Document) {
    let Some(Value::Object(app)) = document.get_mut("ApplicationSettings") else {
        return;
    };
    let Some(high) = app.get("HighContrast").and_then(Value::as_bool) else {
        return;
    };
    let level = if high { "High" } else { "Standard" };
    app.insert(
        "ContrastLevel".to_string(),
        Value::String(level.to_string()),
    );
    app.remove("HighContrast");
}

/// Version 4 renamed the "Nordic" theme to "Glacier": its colours are the
/// MIT-licensed Nord palette, credited in `licenses/THIRD_PARTY_NOTICES.md`, and the
/// name must not imply a trademark. A saved "Nordic" becomes "Glacier" so the
/// user's choice survives the rename; any other value is left alone.
fn rename_nordic_theme(document: &mut Document) {
    let Some(Value::Object(app)) = document.get_mut("ApplicationSettings") else {
        return;
    };
    let is_nordic = app
        .get("Theme")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("nordic"));
    if is_nordic {
        app.insert("Theme".to_string(), Value::String("Glacier".to_string()));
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
    open_connect.insert(
        "Simulator".to_string(),
        Value::String(simulator.to_string()),
    );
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
    "WebApiUrl": "https://webapi.example.invalid/api/simulator/user/",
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

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_file(tag: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("settings-upgrade-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        (temp_guard, dir.join("Settings.json"))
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
        lm.custom_export_path = "MyExport".into();
        // The file names no model: it keeps the unit its active monitor is.
        expected.monitors.rapsodo_model = crate::settings::RapsodoModel::Mlm2Pro;
        let mlm2pro = &mut expected.monitors.mlm2pro;
        mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle;
        mlm2pro.bluetooth_device_name = "MLM2-TEST".into();
        mlm2pro.auto_wake = false;
        mlm2pro.known_bluetooth_ids = vec!["test-id-1".into()];
        mlm2pro.web_api.web_api_url = "https://webapi.example.invalid/api/simulator/user/".into();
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
        let (_keep, path) = temp_file("dotnet");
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
                "HomePanels",
                "LaunchMonitor",
                "Monitors",
                "OpenConnect",
                "Putting",
                "Remote",
                "SettingsVersion",
                "Video",
                "Web"
            ]
        );
        assert!(
            text.starts_with(&format!(
                "{{\n  \"SettingsVersion\": {},",
                super::CURRENT_VERSION
            )),
            "{text}"
        );
        // The old keys are gone from the document. ("Accent" is checked by
        // structure: the custom theme slots legitimately carry a colour of
        // that name under `CustomThemes`.)
        let app_keys = saved["ApplicationSettings"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>();
        assert!(
            !app_keys
                .iter()
                .any(|key| key.eq_ignore_ascii_case("Accent")),
            "{app_keys:?}"
        );
        for gone in [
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
        let (_keep, path) = temp_file("names");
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
        let (_keep, path) = temp_file("gate");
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
        assert!(
            !load_settings_with_warning(&path)
                .0
                .video
                .alignment_gate_enabled
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_ball_position_video_is_on_for_every_existing_file() {
        let loaded = |version: u64, monitors: Value| {
            let (_keep, path) = temp_file("ball-video");
            let file = json!({ "SettingsVersion": version, "Monitors": monitors });
            std::fs::write(&path, file.to_string()).unwrap();
            let settings = load_settings_with_warning(&path).0;
            let pair = (
                settings.monitors.mlm2pro.fw6.show_ball_position_video,
                settings.monitors.mlm2xpro.fw6.show_ball_position_video,
            );
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            pair
        };
        // Every existing file, whoever it said: on for everybody.
        assert_eq!(
            loaded(
                6,
                json!({ "Mlm2Pro": { "ShowBallPositionVideo": false }, "Mlm2xPro": { "ShowBallPositionVideo": false } })
            ),
            (true, true)
        );
        assert_eq!(
            loaded(
                0,
                json!({ "Mlm2Pro": { "ShowBallPositionVideo": true }, "Mlm2xPro": {} })
            ),
            (true, true)
        );
        // A file without the sections takes the new default when it loads.
        assert_eq!(loaded(6, json!({})), (true, true));
        // A file at the new version keeps the user's own choice.
        assert_eq!(
            loaded(
                super::CURRENT_VERSION,
                json!({ "Mlm2Pro": { "ShowBallPositionVideo": false }, "Mlm2xPro": { "ShowBallPositionVideo": true } })
            ),
            (false, true)
        );
        // And a fresh install is on.
        assert!(
            AppSettings::default()
                .monitors
                .mlm2pro
                .fw6
                .show_ball_position_video
        );
        assert!(
            AppSettings::default()
                .monitors
                .mlm2xpro
                .fw6
                .show_ball_position_video
        );
    }

    #[test]
    fn only_users_of_the_external_tracker_stay_with_it() {
        let native = |putting: Value| {
            let (_keep, path) = temp_file("putting");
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

    /// Version 4 renamed "Nordic" to "Glacier". A saved "Nordic" (any case)
    /// loads as Glacier; any other theme is left alone; a file already in
    /// version 4 is never touched.
    #[test]
    fn the_nordic_theme_rename_is_applied_once() {
        let theme = |version: u64, stored: Value| {
            let (_keep, path) = temp_file("theme");
            let file =
                json!({ "SettingsVersion": version, "ApplicationSettings": { "Theme": stored } });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!(warning, None);
            let theme = settings.application_settings.theme;
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            theme
        };
        use crate::settings::AppTheme;
        // An old file that chose Nordic keeps its choice under the new name.
        assert_eq!(theme(3, json!("Nordic")), AppTheme::Glacier);
        assert_eq!(theme(0, json!("nordic")), AppTheme::Glacier);
        // Any other theme is untouched by the rename.
        assert_eq!(theme(3, json!("Sunset")), AppTheme::Sunset);
        assert_eq!(theme(3, json!("Glacier")), AppTheme::Glacier);
        // A version 4 file is never touched by this step.
        assert_eq!(theme(4, json!("Sunset")), AppTheme::Sunset);
    }

    /// Version 4 maps the legacy High Contrast switch onto the contrast
    /// levels: true becomes High, false Standard, and the rewritten file no
    /// longer carries the switch; a file without the key is left at the
    /// default.
    #[test]
    fn the_high_contrast_switch_maps_onto_the_levels_once() {
        let level = |version: u64, hc: Option<Value>| {
            let (_keep, path) = temp_file("contrast");
            let mut app = serde_json::Map::new();
            let had_key = hc.is_some();
            let was_high = hc == Some(json!(true));
            if let Some(hc) = hc {
                app.insert("HighContrast".to_string(), hc);
            }
            let file =
                json!({ "SettingsVersion": version, "ApplicationSettings": Value::Object(app) });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!(warning, None);
            let lvl = settings.application_settings.contrast_level;
            // The switch is converted and dropped: the saved file carries the
            // level and nothing of the old key.
            if had_key {
                let saved: Value =
                    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                assert_eq!(
                    saved["ApplicationSettings"]["ContrastLevel"],
                    json!(if was_high { "High" } else { "Standard" })
                );
                assert!(
                    saved["ApplicationSettings"].get("HighContrast").is_none(),
                    "the rewritten file must drop HighContrast"
                );
            }
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            lvl
        };
        use crate::ui::theme::ContrastLevel;
        assert_eq!(level(3, Some(json!(true))), ContrastLevel::High);
        assert_eq!(level(3, Some(json!(false))), ContrastLevel::Standard);
        assert_eq!(level(3, None), ContrastLevel::Standard);
        // A version 4 file is never touched by the step, whichever level it
        // carries — including the new Strong.
        assert_eq!(level(4, None), ContrastLevel::Standard);
    }

    /// Version 5 replaced the preview switch with the update channel: a saved
    /// `true` becomes "Preview" and the switch is gone; `false` or absent
    /// leaves the channel unset (no key in the rewritten file) and the switch
    /// gone; a file of the current version is never touched by the step.
    #[test]
    fn the_preview_switch_becomes_the_channel_once() {
        use crate::settings::UpdateChannel;
        let migrated = |version: u64, old: Option<Value>| {
            let (_keep, path) = temp_file("channel");
            let mut app = serde_json::Map::new();
            if let Some(old) = old {
                app.insert("CheckPreviewUpdates".to_string(), old);
            }
            let file = json!({
                "SettingsVersion": version,
                "ApplicationSettings": Value::Object(app),
            });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!(warning, None);
            let saved: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let channel = settings.application_settings.update_channel;
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            (channel, saved)
        };
        // The switch on: the channel becomes Preview, the switch is gone.
        let (channel, saved) = migrated(4, Some(json!(true)));
        assert_eq!(channel, Some(UpdateChannel::Preview));
        assert_eq!(
            saved["ApplicationSettings"]["UpdateChannel"],
            json!("Preview")
        );
        assert!(saved["ApplicationSettings"]
            .get("CheckPreviewUpdates")
            .is_none());
        // The switch off: nothing is written, the channel stays unset.
        let (channel, saved) = migrated(4, Some(json!(false)));
        assert_eq!(channel, None);
        assert!(saved["ApplicationSettings"].get("UpdateChannel").is_none());
        assert!(saved["ApplicationSettings"]
            .get("CheckPreviewUpdates")
            .is_none());
        // No switch at all: the channel stays unset.
        let (channel, saved) = migrated(0, None);
        assert_eq!(channel, None);
        assert!(saved["ApplicationSettings"].get("UpdateChannel").is_none());
        // A current-version file is never touched by the step and not
        // rewritten at all: an old key a hand put there is simply unknown,
        // dropped at the next save like any other.
        let (channel, saved) = migrated(super::CURRENT_VERSION, Some(json!(true)));
        assert_eq!(channel, None);
        assert!(saved["ApplicationSettings"].get("UpdateChannel").is_none());
    }

    /// Version 5 turned "Wait for Both Videos" on by default, and older
    /// files take the new default whether the key was never saved or says
    /// `false` — what preview 8 wrote for every user — because that `false`
    /// is the old default, not a choice. A saved `true` stays; a
    /// current-version file is never rewritten by the step and keeps what
    /// it carries.
    #[test]
    fn wait_for_both_takes_the_new_default_from_older_files() {
        let migrated = |version: u64, key: Option<Value>| {
            let (_keep, path) = temp_file("waitboth");
            let mut video = serde_json::Map::new();
            if let Some(key) = key {
                video.insert("ReplayWaitForBoth".to_string(), key);
            }
            let file = json!({
                "SettingsVersion": version,
                "Video": Value::Object(video),
            });
            std::fs::write(&path, file.to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!(warning, None);
            let saved: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let value = settings.video.replay_wait_for_both;
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            (value, saved)
        };
        // Preview 8 wrote false for everyone: the old default, not a choice.
        let (value, saved) = migrated(3, Some(json!(false)));
        assert!(value, "preview 8's false is the old default");
        assert_eq!(saved["Video"]["ReplayWaitForBoth"], json!(true));
        let (value, _) = migrated(4, Some(json!(false)));
        assert!(value, "a version-4 file's false is the old default too");
        // Saved on: stays on.
        let (value, _) = migrated(3, Some(json!(true)));
        assert!(value);
        // A Video section without the key: never saved, takes the default.
        let (value, saved) = migrated(0, None);
        assert!(value, "never saved takes the new default");
        assert_eq!(saved["Video"]["ReplayWaitForBoth"], json!(true));
        // A current-version file is not rewritten by the step: what it
        // carries is what the user saved, off included.
        let (value, saved) = migrated(super::CURRENT_VERSION, Some(json!(false)));
        assert!(!value, "a v5 file stays as saved");
        assert_eq!(saved["Video"]["ReplayWaitForBoth"], json!(false));
        let (value, saved) = migrated(super::CURRENT_VERSION, None);
        assert!(value, "the default of the build reads it on");
        assert!(
            saved["Video"].get("ReplayWaitForBoth").is_none(),
            "the step must not write a current file"
        );
    }

    /// Version 5 narrowed the Shot Data table's default columns: a saved
    /// list exactly the old default moves to the new one; any list the user
    /// arranged stays; a file without the section reads the new default.
    #[test]
    fn the_shot_table_columns_move_only_from_the_old_default() {
        use crate::ui::shot_metrics::MetricId;
        let ids = |list: &[MetricId]| -> Value {
            Value::Array(list.iter().map(|id| json!(id)).collect())
        };
        let migrated = |version: u64, values: Option<Value>| {
            let (_keep, path) = temp_file("tablecols");
            let mut doc = serde_json::Map::new();
            if let Some(values) = values {
                doc.insert(
                    "HomePanels".to_string(),
                    json!({ "ShotsTable": { "Values": values, "Density": "Compact" } }),
                );
            }
            doc.insert("SettingsVersion".to_string(), json!(version));
            std::fs::write(&path, Value::Object(doc).to_string()).unwrap();
            let (settings, warning) = load_settings_with_warning(&path);
            assert_eq!(warning, None);
            let saved: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let values = settings.home_panels.shots_table.values.clone();
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            (values, saved)
        };
        let old_default: Vec<MetricId> = crate::ui::shot_metrics::TABLE_ORDER.to_vec();
        let new_default: Vec<MetricId> = crate::ui::shot_metrics::TABLE_DEFAULT.to_vec();
        // The old default, exactly: moves to the new one, in the file.
        let (values, saved) = migrated(3, Some(ids(&old_default)));
        assert_eq!(values, new_default);
        assert_eq!(
            saved["HomePanels"]["ShotsTable"]["Values"],
            ids(&new_default)
        );
        // A customised list — a subset — stays, even inside the file.
        let custom = vec![MetricId::Carry, MetricId::BallSpeed];
        let (values, saved) = migrated(3, Some(ids(&custom)));
        assert_eq!(values, custom);
        assert_eq!(saved["HomePanels"]["ShotsTable"]["Values"], ids(&custom));
        // All twenty in another order: arranged by the user, stays.
        let mut shuffled = old_default.clone();
        shuffled.rotate_right(1);
        let (values, _) = migrated(3, Some(ids(&shuffled)));
        assert_eq!(values, shuffled);
        // No section at all (preview 8 and earlier): the new default reads.
        let (values, _) = migrated(3, None);
        assert_eq!(values, new_default);
        // A current-version file keeps whatever list it carries.
        let (values, _) = migrated(super::CURRENT_VERSION, Some(ids(&old_default)));
        assert_eq!(values, old_default);
    }

    /// Version 3 gave the simulator a choice of its own. Old files only had
    /// an address and a port: a stock GSPro setup becomes Auto (no key), the
    /// rest keeps its address and port with the simulator that port belongs
    /// to. A file already in version 3 is never touched by this step.
    #[test]
    fn the_simulator_choice_is_guessed_once_from_address_and_port() {
        let choice = |version: u64, open_connect: Value| {
            let (_keep, path) = temp_file("sim");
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
        let (_keep, path) = temp_file("sim-missing");
        std::fs::write(&path, json!({ "SettingsVersion": 2 }).to_string()).unwrap();
        assert_eq!(
            load_settings_with_warning(&path).0.open_connect.simulator,
            Simulator::Auto
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        // Known ports keep their simulator; the address and port stay.
        let (simulator, ip, port) = choice(1, json!({ "GsProIp": "192.0.2.50", "GsProPort": 921 }));
        assert_eq!(
            (simulator, ip.as_str(), port),
            (Simulator::GsPro, "192.0.2.50", 921)
        );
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

    /// The merge (version 6): one entry per template, the user's last pick in
    /// the remote first, then their Settings choice, then GSPro; custom
    /// layouts all stay with a simulator-free `From`.
    #[test]
    fn remote_layouts_merge_into_one_set() {
        use crate::settings_upgrade::{upgrade, Document, VERSION_KEY};
        use serde_json::json;
        let entry = |hidden: &str| json!({ "Hidden": [hidden], "Order": [], "Cards": [] });
        let doc = |active: &str, choice: Option<&str>| {
            let mut doc = json!({
                "SettingsVersion": 5,
                "Remote": {
                    "AutoSelect": true,
                    "ActiveLayout": active,
                    "Overrides": {
                        "general/gspro": entry("from_gspro"),
                        "general/maxbogey": entry("from_maxbogey"),
                        "putting/muni": entry("dropped_unknown_sim"),
                        "putting/munigolf": entry("putting_muni"),
                    },
                    "CustomLayouts": [
                        { "Id": "cl-a", "Name": "A", "From": "general/maxbogey", "Cards": [], "Versions": [] },
                        { "Id": "cl-b", "Name": "B", "From": "putting/gspro", "Cards": [], "Versions": [] }
                    ]
                }
            });
            if let Some(choice) = choice {
                doc["OpenConnect"] = json!({ "Simulator": choice });
            }
            doc.as_object().unwrap().clone()
        };
        let hidden_of = |doc: &Document, key: &str| -> String {
            doc["Remote"]["Overrides"][key]["Hidden"][0]
                .as_str()
                .unwrap_or("")
                .to_string()
        };
        // The last pick in the remote wins.
        let mut d = doc("general/maxbogey", Some("GsPro"));
        upgrade(&mut d);
        assert_eq!(hidden_of(&d, "general"), "from_maxbogey");
        assert_eq!(
            hidden_of(&d, "putting"),
            "putting_muni",
            "the only stored one"
        );
        assert_eq!(d["Remote"]["ActiveLayout"], "general");
        assert!(d["Remote"].get("AutoSelect").is_none());
        assert_eq!(
            d["Remote"]["CustomLayouts"].as_array().unwrap().len(),
            2,
            "no custom layout lost"
        );
        assert_eq!(d["Remote"]["CustomLayouts"][0]["From"], "general");
        assert_eq!(d["Remote"]["CustomLayouts"][1]["From"], "putting");
        // No pick: the simulator chosen in Settings.
        let mut d = doc("", Some("MaxBogey"));
        upgrade(&mut d);
        assert_eq!(hidden_of(&d, "general"), "from_maxbogey");
        // Neither: GSPro's.
        let mut d = doc("", None);
        upgrade(&mut d);
        assert_eq!(hidden_of(&d, "general"), "from_gspro");
        // A file that is already merged is not touched by the step.
        let mut again = d.clone();
        again.insert(VERSION_KEY.to_string(), 6.into());
        let before = again.clone();
        upgrade(&mut again);
        assert_eq!(again, before);
    }

    /// Version 8: deprecated `Monitors.Mlm2xPro.WifiSsid` / `WifiPassword`
    /// migrate to `Monitors.Mlm2Pro` when `Mlm2Pro.WifiSsid` is empty/absent,
    /// keeping `enc:<hex>` untouched, and are removed from `Mlm2xPro`.
    #[test]
    fn mlm2xpro_wifi_migrates_to_mlm2pro_in_version_8() {
        use crate::settings_upgrade::upgrade;
        use serde_json::json;

        // Mlm2Pro absent: created and populated with XPRO credentials.
        let mut d = json!({
            "SettingsVersion": 7,
            "Monitors": {
                "Mlm2xPro": {
                    "WifiSsid": "ClubHouse",
                    "WifiPassword": "enc:deadbeef"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone();
        upgrade(&mut d);
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiSsid"], "ClubHouse");
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiPassword"], "enc:deadbeef");
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiSsid").is_none());
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiPassword").is_none());

        // Mlm2Pro already has a non-empty WifiSsid: kept, XPRO keys removed.
        let mut d = json!({
            "SettingsVersion": 7,
            "Monitors": {
                "Mlm2Pro": {
                    "WifiSsid": "ExistingNet",
                    "WifiPassword": "enc:1122"
                },
                "Mlm2xPro": {
                    "WifiSsid": "OtherNet",
                    "WifiPassword": "enc:3344"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone();
        upgrade(&mut d);
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiSsid"], "ExistingNet");
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiPassword"], "enc:1122");
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiSsid").is_none());
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiPassword").is_none());

        // Open XPRO SSID (no password) clears any stale Mlm2Pro password.
        let mut d = json!({
            "SettingsVersion": 7,
            "Monitors": {
                "Mlm2Pro": {
                    "WifiSsid": "",
                    "WifiPassword": "enc:stale"
                },
                "Mlm2xPro": {
                    "WifiSsid": "OpenClub"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone();
        upgrade(&mut d);
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiSsid"], "OpenClub");
        assert!(d["Monitors"]["Mlm2Pro"].get("WifiPassword").is_none());
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiSsid").is_none());

        // Empty XPRO SSID with a password does not overwrite Mlm2Pro password.
        let mut d = json!({
            "SettingsVersion": 7,
            "Monitors": {
                "Mlm2Pro": {
                    "WifiSsid": "",
                    "WifiPassword": "enc:keep"
                },
                "Mlm2xPro": {
                    "WifiSsid": "",
                    "WifiPassword": "enc:drop"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone();
        upgrade(&mut d);
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiSsid"], "");
        assert_eq!(d["Monitors"]["Mlm2Pro"]["WifiPassword"], "enc:keep");
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiSsid").is_none());
        assert!(d["Monitors"]["Mlm2xPro"].get("WifiPassword").is_none());

        // Version 8 file is left alone.
        let mut v8 = json!({
            "SettingsVersion": 8,
            "Monitors": {
                "Mlm2xPro": {
                    "WifiSsid": "Untouched"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone();
        let before = v8.clone();
        upgrade(&mut v8);
        assert_eq!(v8, before);
    }
}
