//! Driver-provided description of which BLE advertisements belong to a device.

use btleplug::api::PeripheralProperties;
use uuid::Uuid;

/// How strongly an advertisement identifies the wanted device, weakest first.
///
/// The names, ids and UUIDs behind each level are documented where a driver
/// fills in its [`DeviceFilter`], e.g. `launch_monitor::mlm2pro::filter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchStrength {
    /// The GAP name starts with a generic platform name
    /// ([`DeviceFilter::fallback_name_prefixes`]) and nothing else identifies
    /// the device. Unrelated hosts use such names too, so this is only worth
    /// trying once a scan found nothing better.
    PlatformFallback,
    /// Name contains the user-configured [`DeviceFilter::user_name_filter`].
    NameFilter,
    /// Name starts with one of [`DeviceFilter::name_prefixes`] (or contains one
    /// of [`DeviceFilter::name_fragments`]).
    VendorName,
    /// Vendor manufacturer data is advertised.
    ManufacturerData,
    /// Platform id is listed in [`DeviceFilter::known_ids`].
    KnownId,
    /// The vendor's GATT service is advertised.
    ServiceUuid,
}

impl MatchStrength {
    /// Good enough to connect to directly, as opposed to a last resort.
    pub fn is_confident(self) -> bool {
        self > Self::PlatformFallback
    }

    /// Nothing seen later in the scan could be a better choice.
    pub(super) fn is_conclusive(self) -> bool {
        self >= Self::KnownId
    }
}

/// Matches manufacturer data by company id and leading payload bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManufacturerDataMatch {
    pub company_id: u16,
    /// Required start of the payload; empty accepts any payload.
    pub data_prefix: &'static [u8],
}

/// Everything the shared BLE layer needs to know about one kind of device.
///
/// All name comparisons ignore ASCII case. Empty fields match nothing, so
/// `DeviceFilter::default()` rejects every advertisement.
#[derive(Debug, Clone, Default)]
pub struct DeviceFilter {
    /// Advertised primary services that identify the device by themselves.
    pub service_uuids: &'static [Uuid],
    /// Characteristics the driver uses. They are never advertised, so they
    /// play no part in [`classify`](Self::classify); see
    /// [`missing_characteristics`](Self::missing_characteristics).
    pub characteristic_uuids: &'static [Uuid],
    /// Vendor names, matched at the start of the advertised name.
    pub name_prefixes: &'static [&'static str],
    /// Vendor names, matched anywhere in the advertised name.
    pub name_fragments: &'static [&'static str],
    /// Names to reject unless a service UUID matches, even for known ids.
    pub rejected_name_prefixes: &'static [&'static str],
    /// Generic names yielding [`MatchStrength::PlatformFallback`].
    pub fallback_name_prefixes: &'static [&'static str],
    pub manufacturer_data: &'static [ManufacturerDataMatch],
    /// User-configured name filter, matched anywhere in the name.
    pub user_name_filter: String,
    /// Platform ids of devices the user connected to before.
    pub known_ids: Vec<String>,
}

impl DeviceFilter {
    /// Classify an advertisement, or `None` if it is not a candidate.
    pub fn classify(
        &self,
        props: &PeripheralProperties,
        platform_id: &str,
    ) -> Option<MatchStrength> {
        if self
            .service_uuids
            .iter()
            .any(|uuid| props.services.contains(uuid))
        {
            return Some(MatchStrength::ServiceUuid);
        }

        let name = props.local_name.as_deref().unwrap_or("");
        if has_any_prefix(name, self.rejected_name_prefixes) {
            return None;
        }

        let id = platform_id.trim();
        if !id.is_empty()
            && self
                .known_ids
                .iter()
                .any(|k| k.trim().eq_ignore_ascii_case(id))
        {
            return Some(MatchStrength::KnownId);
        }
        if self.manufacturer_data.iter().any(|m| {
            props
                .manufacturer_data
                .get(&m.company_id)
                .is_some_and(|data| data.starts_with(m.data_prefix))
        }) {
            return Some(MatchStrength::ManufacturerData);
        }
        if has_any_prefix(name, self.name_prefixes)
            || self
                .name_fragments
                .iter()
                .any(|f| contains_ignore_ascii_case(name, f))
        {
            return Some(MatchStrength::VendorName);
        }
        let user_filter = self.user_name_filter.trim();
        if !user_filter.is_empty() && contains_ignore_ascii_case(name, user_filter) {
            return Some(MatchStrength::NameFilter);
        }
        has_any_prefix(name, self.fallback_name_prefixes).then_some(MatchStrength::PlatformFallback)
    }

    /// Characteristics the driver uses that a connected device does not offer.
    pub fn missing_characteristics(&self, discovered: impl IntoIterator<Item = Uuid>) -> Vec<Uuid> {
        let discovered: Vec<Uuid> = discovered.into_iter().collect();
        self.characteristic_uuids
            .iter()
            .copied()
            .filter(|uuid| !discovered.contains(uuid))
            .collect()
    }
}

fn has_any_prefix(name: &str, prefixes: &[&str]) -> bool {
    prefixes
        .iter()
        .any(|p| starts_with_ignore_ascii_case(name, p))
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needle_bytes = needle.as_bytes();
    haystack
        .as_bytes()
        .windows(needle_bytes.len())
        .any(|window| window.eq_ignore_ascii_case(needle_bytes))
}

/// Case-insensitive `starts_with`.
fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    let prefix_bytes = prefix.as_bytes();
    haystack
        .as_bytes()
        .get(..prefix_bytes.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICE: Uuid = Uuid::from_u128(0x1);
    const CHAR_A: Uuid = Uuid::from_u128(0xA);
    const CHAR_B: Uuid = Uuid::from_u128(0xB);

    fn acme() -> DeviceFilter {
        DeviceFilter {
            service_uuids: &[SERVICE],
            characteristic_uuids: &[CHAR_A, CHAR_B],
            name_prefixes: &["ACME"],
            manufacturer_data: &[ManufacturerDataMatch {
                company_id: 0x1234,
                data_prefix: &[0xCA, 0xFE],
            }],
            ..DeviceFilter::default()
        }
    }

    fn named(name: &str) -> PeripheralProperties {
        PeripheralProperties {
            local_name: Some(name.to_string()),
            ..PeripheralProperties::default()
        }
    }

    #[test]
    fn another_vendor_can_be_described_without_touching_this_module() {
        let filter = acme();
        assert_eq!(
            filter.classify(&named("acme radar"), "id"),
            Some(MatchStrength::VendorName)
        );
        assert_eq!(filter.classify(&named("MLM2-ABC123"), "id"), None);
        assert_eq!(filter.classify(&named("BlueZ 5.79"), "id"), None);
        let mut by_service = named("whatever");
        by_service.services = vec![SERVICE];
        assert_eq!(
            filter.classify(&by_service, "id"),
            Some(MatchStrength::ServiceUuid)
        );
    }

    #[test]
    fn manufacturer_data_needs_company_id_and_payload_prefix() {
        let filter = acme();
        let with_data = |company: u16, data: &[u8]| {
            let mut props = named("unnamed");
            props.manufacturer_data.insert(company, data.to_vec());
            props
        };
        assert_eq!(
            filter.classify(&with_data(0x1234, &[0xCA, 0xFE, 1]), "id"),
            Some(MatchStrength::ManufacturerData)
        );
        assert_eq!(filter.classify(&with_data(0x1234, &[0xCA]), "id"), None);
        assert_eq!(
            filter.classify(&with_data(0x4321, &[0xCA, 0xFE]), "id"),
            None
        );
    }

    #[test]
    fn default_filter_rejects_everything() {
        let filter = DeviceFilter::default();
        assert_eq!(filter.classify(&named("MLM2-ABC123"), "id"), None);
        assert_eq!(filter.classify(&PeripheralProperties::default(), ""), None);
    }

    #[test]
    fn missing_characteristics_lists_only_the_absent_ones() {
        let filter = acme();
        assert_eq!(filter.missing_characteristics([CHAR_A]), vec![CHAR_B]);
        assert!(filter.missing_characteristics([CHAR_B, CHAR_A]).is_empty());
    }
}
