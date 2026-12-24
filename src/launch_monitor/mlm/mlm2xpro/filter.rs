//! How to recognise an MLM2XPRO.
//!
//! Its service UUID is the MLM2PRO's too, so only the name picks it out of a
//! scan. After connecting, the V3 characteristics (`v3::filter`) confirm it.

use crate::ble::DeviceFilter;
use crate::launch_monitor::mlm::mlm2pro::filter::MLM2_NAME_PREFIXES;
use crate::launch_monitor::mlm::v3::filter::REQUIRED;

/// The MLM2XPRO name prefixes, matched case-insensitively. Both the driver's
/// scan and MLM Auto's name decision (`mlm::auto`) use them.
pub const XPRO_NAME_PREFIXES: [&str; 5] = ["MLM2-M2X", "MLM2_M2X", "MLM2X", "MLM-M2X", "M2X"];

/// MLM Auto's scan names: both families, the MLM2XPRO's first.
const AUTO_NAME_PREFIXES: [&str; 6] = {
    let x = XPRO_NAME_PREFIXES;
    [x[0], x[1], x[2], x[3], x[4], MLM2_NAME_PREFIXES[0]]
};

/// `extra_name` is the user's, for units that advertise something else.
pub fn filter(extra_name: &str) -> DeviceFilter {
    DeviceFilter {
        characteristic_uuids: &REQUIRED,
        name_prefixes: &XPRO_NAME_PREFIXES,
        user_name_filter: extra_name.to_string(),
        ..DeviceFilter::default()
    }
}

/// The filter MLM Auto scans with: the MLM2PRO service UUID and both
/// name families, so the driver sees what model the unit in range is — the
/// service UUID is the MLM2PRO's too, which is what makes Auto possible at
/// all. The decision by name or by characteristics is `mlm::auto`'s.
pub fn auto_filter(extra_name: &str) -> DeviceFilter {
    DeviceFilter {
        characteristic_uuids: &REQUIRED,
        service_uuids: &[crate::launch_monitor::mlm::ids::SERVICE_UUID],
        name_prefixes: &AUTO_NAME_PREFIXES,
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
        assert_eq!(
            auto.classify(&advert(""), "id"),
            Some(MatchStrength::ServiceUuid)
        );
        // A non-MLM advertisement does not.
        let square = PeripheralProperties {
            local_name: Some("SquareGolf(AB12)".to_string()),
            services: vec![],
            ..PeripheralProperties::default()
        };
        assert_eq!(auto.classify(&square, "id"), None);
    }
}
