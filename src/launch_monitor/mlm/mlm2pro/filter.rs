//! How to recognise an MLM2PRO among BLE advertisements.

use crate::ble::DeviceFilter;
use crate::launch_monitor::mlm::gatt_table;
use crate::launch_monitor::mlm2pro::settings::Mlm2ProSettings;
use crate::launch_monitor::mlm::v3::filter::REQUIRED;
use uuid::Uuid;

/// Primary MLM2PRO GATT service UUID shared across 3rd-party and
/// Native Wi-Fi firmware modes.
pub const MLM2_SERVICE_UUID: Uuid = crate::launch_monitor::mlm::ids::SERVICE_UUID;

/// Filter for the 3rd-party BLE mode.
pub fn third_party_ble_filter(settings: &Mlm2ProSettings) -> DeviceFilter {
    mlm2pro_filter(settings, &gatt_table::third_party::ALL)
}

/// Filter for the Native Wi-Fi mode's BLE provisioning link.
pub fn native_wifi_filter(settings: &Mlm2ProSettings) -> DeviceFilter {
    mlm2pro_filter(settings, &gatt_table::native::ALL)
}

/// The reference filter is records whose *advertised* name starts with `MLM2`.
/// A `BlueZ` GAP name is not a scan rule: it can replace the advertised name
/// only after connecting. Deviations from that filter, all of them wider:
///
/// * the service UUID and `KnownBluetoothIDs` identify a device by themselves;
/// * `MLM2` is matched case-insensitively, and `MLM2-` anywhere in the name, as
///   in the original C# app (`mlm2pro.md:52-59`);
/// * `BlueZ*` is kept as a last resort. The MLM2PRO has been seen using
///   `BlueZ 5.50`, but so does every Linux host.
///
/// `MLM2_BT*` is the Classic Bluetooth endpoint. It never exposes the radar
/// service, so it is rejected unless the primary service UUID is advertised
/// (`01-constants-and-schemas.md` §1).
/// The MLM2PRO family name prefix (`MLM2...`), matched case-insensitively.
pub const MLM2_NAME_PREFIXES: [&str; 1] = ["MLM2"];
/// A name containing this anywhere is an MLM2PRO too.
pub const MLM2_NAME_FRAGMENTS: [&str; 1] = ["MLM2-"];
/// The Classic Bluetooth endpoint (`MLM2_BT...`): never the radar unit.
pub const MLM2_REJECTED_NAME_PREFIXES: [&str; 1] = ["MLM2_BT"];

fn mlm2pro_filter(
    settings: &Mlm2ProSettings,
    characteristic_uuids: &'static [Uuid],
) -> DeviceFilter {
    DeviceFilter {
        service_uuids: &[MLM2_SERVICE_UUID],
        characteristic_uuids,
        // Name starts with `MLM2` (or contains `MLM2-`).
        name_prefixes: &MLM2_NAME_PREFIXES,
        name_fragments: &MLM2_NAME_FRAGMENTS,
        rejected_name_prefixes: &MLM2_REJECTED_NAME_PREFIXES,
        // GAP name starts with `BlueZ` and nothing else identifies the device.
        // The MLM2PRO has been seen using `BlueZ 5.50`, but so does every Linux
        // host, so this is only worth trying once a scan found nothing better.
        fallback_name_prefixes: &["BlueZ"],
        // None is known for the MLM2PRO.
        manufacturer_data: &[],
        // Name contains the user-configured `BluetoothDeviceName` filter.
        user_name_filter: settings.bluetooth_device_name.clone(),
        // Platform id is listed in `KnownBluetoothIDs`.
        known_ids: settings.known_bluetooth_ids.clone(),
    }
}

/// The MLM2PRO name prefixes (`MLM2-M2P...`): what the MLM2PRO driver's V3
/// engine scans for. An MLM2PRO on the V3 firmware offers the same V3
/// characteristics as an MLM2XPRO, so the name is the only thing that keeps
/// an MLM2XPRO in range out of the MLM2PRO's scan.
pub const MLM2PRO_NAME_PREFIXES: [&str; 3] = ["MLM2-M2P", "MLM2_M2P", "M2P"];

/// The scan of the MLM2PRO driver's V3 engine: MLM2PRO names only, never an
/// MLM2XPRO's.
pub fn mlm2pro_v3_filter() -> DeviceFilter {
    DeviceFilter {
        characteristic_uuids: &REQUIRED,
        name_prefixes: &MLM2PRO_NAME_PREFIXES,
        ..DeviceFilter::default()
    }
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::{MatchStrength, ScanCandidates, NAME_MATCH_GRACE};
    use btleplug::api::PeripheralProperties;
    use tokio::time::{Duration, Instant};

    fn props_with(local_name: Option<&str>, services: Vec<Uuid>) -> PeripheralProperties {
        PeripheralProperties {
            local_name: local_name.map(str::to_string),
            services,
            ..PeripheralProperties::default()
        }
    }

    fn named(name: &str) -> PeripheralProperties {
        props_with(Some(name), vec![])
    }

    fn classify_mlm2_props(
        props: &PeripheralProperties,
        name_filter: &str,
        known_ids: &[String],
        id: &str,
    ) -> Option<MatchStrength> {
        let settings = Mlm2ProSettings {
            bluetooth_device_name: name_filter.to_string(),
            known_bluetooth_ids: known_ids.to_vec(),
            ..Mlm2ProSettings::default()
        };
        let strength = third_party_ble_filter(&settings).classify(props, id);
        assert_eq!(native_wifi_filter(&settings).classify(props, id), strength);
        strength
    }

    #[test]
    fn rejects_mlm2_bt_name_without_primary_service() {
        let known = vec!["hci0/dev_AA_BB".to_string()];
        // Neither a known id nor a matching filter resurrects the Classic endpoint.
        for name in ["MLM2_BT_123456", "MLM2_BTaudio", "mlm2_bt_9"] {
            assert_eq!(
                classify_mlm2_props(&named(name), "MLM2", &known, "hci0/dev_AA_BB"),
                None,
                "{name}"
            );
        }
        let with_svc = props_with(Some("MLM2_BT_123456"), vec![MLM2_SERVICE_UUID]);
        assert_eq!(
            classify_mlm2_props(&with_svc, "", &[], "dev1"),
            Some(MatchStrength::ServiceUuid)
        );
    }

    #[test]
    fn classifies_each_kind_of_match() {
        let known = vec![" dev-42 ".to_string(), "  ".to_string()];
        let classify = |p: &PeripheralProperties, filter: &str, id: &str| {
            classify_mlm2_props(p, filter, &known, id)
        };

        let by_uuid = props_with(None, vec![MLM2_SERVICE_UUID]);
        assert_eq!(classify(&by_uuid, "", ""), Some(MatchStrength::ServiceUuid));
        assert_eq!(
            classify(&named("Unnamed"), "", "DEV-42"),
            Some(MatchStrength::KnownId)
        );
        assert_eq!(classify(&named("Unnamed"), "", ""), None);
        for name in ["MLM2-ABC123", "MLM2XYZ", "mlm2-abc", "My MLM2-ABC"] {
            assert_eq!(
                classify(&named(name), "", "dev1"),
                Some(MatchStrength::VendorName),
                "{name}"
            );
        }
        let custom = named("CustomVendorUnit");
        assert_eq!(
            classify(&custom, "  vendor ", "dev1"),
            Some(MatchStrength::NameFilter)
        );
        assert_eq!(classify(&custom, "   ", "dev1"), None);
        for name in ["BlueZ 5.79", "BlueZ", "bluez 5.50"] {
            assert_eq!(
                classify(&named(name), "MLM2-", "dev1"),
                Some(MatchStrength::PlatformFallback),
                "{name}"
            );
        }
        // A paired/known MLM2PRO hiding behind its BlueZ GAP name is trusted.
        assert_eq!(
            classify(&named("BlueZ 5.50"), "MLM2-", "dev-42"),
            Some(MatchStrength::KnownId)
        );
        assert_eq!(classify(&named("MyBlueZ Speaker"), "MLM2-", "dev1"), None);
    }

    #[test]
    fn match_strength_order_is_service_then_known_then_name_then_bluez() {
        use MatchStrength::*;
        assert!(ServiceUuid > KnownId);
        assert!(KnownId > VendorName);
        assert!(VendorName > NameFilter);
        assert!(NameFilter > PlatformFallback);
        assert!(!PlatformFallback.is_confident());
        assert!(NameFilter.is_confident());
    }

    #[test]
    fn nearby_bluez_host_cannot_preempt_an_mlm2_device() {
        let t0 = Instant::now();
        let window = Duration::from_secs(12);
        let mut scan = ScanCandidates::new(t0, window);
        let offer = |scan: &mut ScanCandidates<&'static str>, at: Duration, name: &'static str| {
            let strength =
                classify_mlm2_props(&named(name), "MLM2-", &[], "dev").expect("candidate");
            scan.offer(t0 + at, strength, name);
        };

        // The Linux laptop answers first: the scan must keep going.
        offer(&mut scan, Duration::from_millis(10), "BlueZ 5.79");
        assert!(!scan.is_done(t0 + Duration::from_secs(11)));

        // The launch monitor shows up later and wins, shortly afterwards.
        let seen = Duration::from_secs(4);
        offer(&mut scan, seen, "MLM2-ABC123");
        offer(&mut scan, seen, "BlueZ 5.50");
        assert!(!scan.is_done(t0 + seen));
        assert!(scan.is_done(t0 + seen + NAME_MATCH_GRACE));
        assert_eq!(
            scan.into_best(),
            Some((MatchStrength::VendorName, "MLM2-ABC123"))
        );
    }
}

#[cfg(test)]
mod v3_scan_tests {
    use super::*;
    use crate::ble::MatchStrength;
    use crate::launch_monitor::mlm::ids::SERVICE_UUID;
    use btleplug::api::PeripheralProperties;

    fn advert(name: &str) -> PeripheralProperties {
        PeripheralProperties {
            local_name: Some(name.to_string()),
            services: vec![SERVICE_UUID],
            ..PeripheralProperties::default()
        }
    }

    #[test]
    fn the_mlm2pro_v3_scan_takes_mlm2pro_names_only() {
        let pro = mlm2pro_v3_filter();
        for name in ["MLM2-M2P130000001", "mlm2-m2p1", "MLM2_M2P7"] {
            assert_eq!(
                pro.classify(&advert(name), "id"),
                Some(MatchStrength::VendorName),
                "{name}"
            );
        }
        for name in ["MLM2-M2X001", "M2X12345", "MLM2X1", "SquareGolf(AB12)"] {
            assert_eq!(pro.classify(&advert(name), "id"), None, "{name}");
        }
    }
}
