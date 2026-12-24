//! Recognising a unit that speaks V3: the characteristics it must offer.
//!
//! The name prefixes that pick the model are each device's own
//! (`mlm2xpro::filter`, `mlm2pro::filter`).

use super::protocol;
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
pub const REQUIRED: [Uuid; 3] = crate::launch_monitor::mlm::gatt_table::v3::REQUIRED;

/// The V3 marker (`a1b2c3d4-0001`). Not required for an MLM2XPRO (see
/// [`REQUIRED`]); with the V3 data characteristics and no V2 native ones it
/// marks an MLM2PRO on the V3 firmware (`mlm::auto::is_v3_only`), which the
/// MLM2PRO driver runs on this driver's V3 engine (`mlm::v3::takeover`).
pub const MARKER: Uuid = protocol::MARKER;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::DeviceFilter;
    use crate::launch_monitor::mlm::ids::SERVICE_UUID;

    fn filter(extra: &str) -> DeviceFilter {
        crate::launch_monitor::mlm::mlm2xpro::filter::filter(extra)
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
            filter("")
                .missing_characteristics(without_marker)
                .is_empty(),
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
