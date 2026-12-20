//! How to recognise an MLM2XPRO.
//!
//! Its service UUID is the MLM2PRO's too, so only the name picks it out of a
//! scan. After connecting, the V3 characteristics confirm it.

use super::protocol;
use crate::ble::DeviceFilter;
use uuid::Uuid;

/// The V3 data characteristics a unit must offer: command, event, heartbeat.
/// An MLM2PRO lacks them, so their presence says V3 beyond doubt.
///
/// The marker ([`protocol::MARKER`]) is deliberately *not* required: the
/// tester's real MLM2XPRO (2026-12-20, two full discovery lists) offers
/// command, event, heartbeat and unpair but never the marker, and requiring
/// it refused a working unit. The marker only ever identified a V3 unit; the
/// three data characteristics identify one just as surely, the name prefix
/// picks the model, and unpair stays optional as it always was.
pub const REQUIRED: [Uuid; 3] = [
    protocol::COMMAND,
    protocol::EVENT,
    protocol::HEARTBEAT,
];

/// `extra_name` is the user's, for units that advertise something else.
pub fn filter(extra_name: &str) -> DeviceFilter {
    DeviceFilter {
        characteristic_uuids: &REQUIRED,
        name_prefixes: &["MLM2-M2X", "MLM2_M2X", "MLM2X", "MLM-M2X", "M2X"],
        user_name_filter: extra_name.to_string(),
        ..DeviceFilter::default()
    }
}

/// The filter Rapsodo Auto scans with: the MLM2PRO service UUID and both
/// name families, so the driver sees what model the unit in range is — the
/// service UUID is the MLM2PRO's too, which is what makes Auto possible at
/// all. The decision by name or by characteristics is `mlm::auto`'s.
pub fn auto_filter(extra_name: &str) -> DeviceFilter {
    DeviceFilter {
        characteristic_uuids: &REQUIRED,
        service_uuids: &[crate::launch_monitor::mlm::ids::SERVICE_UUID],
        name_prefixes: &[
            "MLM2-M2X",
            "MLM2_M2X",
            "MLM2X",
            "MLM-M2X",
            "M2X",
            "MLM2",
        ],
        user_name_filter: extra_name.to_string(),
        ..DeviceFilter::default()
    }
}

#[cfg(test)]
mod tests {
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
    fn takes_the_xpro_and_leaves_the_mlm2pro_alone() {
        for name in ["MLM2-M2X001", "mlm2x-abc", "M2X12345"] {
            assert_eq!(
                filter("").classify(&advert(name), "id"),
                Some(MatchStrength::VendorName),
                "{name}"
            );
        }
        for name in ["MLM2-M2P001", "MLM2-ABC123", "SquareGolf(AB12)", ""] {
            assert_eq!(filter("").classify(&advert(name), "id"), None, "{name}");
        }
        assert_eq!(
            filter("Custom").classify(&advert("my custom unit"), "id"),
            Some(MatchStrength::NameFilter)
        );
    }

    #[test]
    fn auto_filter_sees_both_rapsodo_families() {
        let auto = auto_filter("");
        let named = |name: &str| PeripheralProperties {
            local_name: Some(name.to_string()),
            services: vec![],
            ..PeripheralProperties::default()
        };
        // Both families by name, without the service in the advertisement.
        assert_eq!(
            auto.classify(&named("MLM2-M2P001"), "id"),
            Some(MatchStrength::VendorName)
        );
        assert_eq!(
            auto.classify(&named("MLM2-M2X001"), "id"),
            Some(MatchStrength::VendorName)
        );
        // The shared service UUID matches on its own, even a nameless unit.
        assert_eq!(auto.classify(&advert(""), "id"), Some(MatchStrength::ServiceUuid));
        // A non-Rapsodo advertisement does not.
        let square = PeripheralProperties {
            local_name: Some("SquareGolf(AB12)".to_string()),
            services: vec![],
            ..PeripheralProperties::default()
        };
        assert_eq!(auto.classify(&square, "id"), None);
    }

    #[test]
    fn needs_every_v3_characteristic() {
        assert!(filter("").missing_characteristics(REQUIRED).is_empty());
        let legacy = filter("").missing_characteristics([SERVICE_UUID]);
        assert_eq!(legacy, REQUIRED);
    }

    #[test]
    fn the_marker_is_not_required() {
        // The tester's real MLM2XPRO (2026-12-20) offers command, event and
        // heartbeat but never the marker, and without this a working unit is
        // refused. Unpair stays optional, as it always was.
        let without_marker = [protocol::COMMAND, protocol::EVENT, protocol::HEARTBEAT];
        assert!(
            filter("").missing_characteristics(without_marker).is_empty(),
            "a unit without the marker must pass"
        );
        // The full V3 set, marker and unpair included, passes as well.
        let full = [
            protocol::MARKER,
            protocol::COMMAND,
            protocol::EVENT,
            protocol::HEARTBEAT,
            protocol::UNPAIR,
        ];
        assert!(filter("").missing_characteristics(full).is_empty());
        // The marker on its own claims nothing.
        assert_eq!(
            filter("").missing_characteristics([protocol::MARKER]),
            REQUIRED
        );
    }

    #[test]
    fn missing_any_one_of_the_three_still_fails() {
        for drop in [protocol::COMMAND, protocol::EVENT, protocol::HEARTBEAT] {
            let set: Vec<_> = REQUIRED.iter().copied().filter(|u| *u != drop).collect();
            assert_eq!(
                filter("").missing_characteristics(set),
                vec![drop],
                "dropping {drop} must be reported"
            );
        }
    }

    #[test]
    fn an_mlm2pro_style_set_still_fails() {
        // The MLM2PRO legacy third-party BLE set (the XPRO offers it too, but
        // it proves nothing about V3) beside the shared service: not one of
        // the required V3 characteristics is present.
        use crate::launch_monitor::mlm::mlm2pro::bluetooth as legacy;
        let mut discovered: Vec<_> = [
            legacy::HANDSHAKE_REQUEST_UUID,
            legacy::COMMAND_UUID,
            legacy::CONFIGURE_UUID,
            legacy::HEARTBEAT_UUID,
            legacy::EVENTS_UUID,
            legacy::MEASUREMENT_UUID,
            legacy::WRITE_RESPONSE_UUID,
        ]
        .to_vec();
        discovered.push(SERVICE_UUID);
        assert_eq!(
            filter("").missing_characteristics(discovered),
            REQUIRED,
            "the MLM2PRO-style set must not pass"
        );
    }
}
