//! Rapsodo Auto detection: what the unit says about itself before anything
//! model-specific is sent — its advertised name, and, when the name tells
//! nothing, the characteristics it exposes. The characteristic read is
//! read-only: connect, discover, look, close. Nothing is written to a unit
//! before the decision, and no driver ever handshakes a unit of the other
//! model.
//!
//! Both families advertise the same service UUID and both name schemes start
//! with `MLM2`, so the name is what tells them apart. The characteristic sets
//! are not disjoint — the XPRO offers the MLM2PRO legacy set too (the
//! 2026-12-20 log proves it) — so the tie-breaker for names that say nothing
//! is order: a unit offering every required V3 characteristic is an XPRO
//! first, and only a unit without them can fall through to the MLM2PRO set.

use crate::launch_monitor::mlm::mlm2pro::bluetooth as third_party;
use crate::launch_monitor::mlm::mlm2pro::native_ble as native;
use crate::launch_monitor::mlm::mlm2xpro::filter as xpro_filter;
use crate::settings::RapsodoModel;
use crate::state::SharedContext;
use btleplug::api::Peripheral as _;
use std::time::Duration;
use uuid::Uuid;

/// The MLM2XPRO name prefixes — the same ones [`xpro_filter`] matches — case
/// insensitively.
const XPRO_NAME_PREFIXES: [&str; 5] = ["MLM2-M2X", "MLM2_M2X", "MLM2X", "MLM-M2X", "M2X"];
/// The Classic Bluetooth endpoint: never the radar unit.
const REJECTED_NAME_PREFIXES: [&str; 1] = ["MLM2_BT"];

/// The model an advertised name says, `None` when the name tells nothing.
pub fn model_from_name(name: &str) -> Option<RapsodoModel> {
    let name = name.trim();
    if name.is_empty() || has_any_prefix(name, &REJECTED_NAME_PREFIXES) {
        return None;
    }
    if has_any_prefix(name, &XPRO_NAME_PREFIXES) {
        return Some(RapsodoModel::Mlm2xPro);
    }
    // The MLM2PRO filter's reference: a name that starts with `MLM2` or
    // contains `MLM2-` (as the original C# app matches it).
    if starts_with_ignore_ascii_case(name, "MLM2") || contains_ignore_ascii_case(name, "MLM2-") {
        return Some(RapsodoModel::Mlm2Pro);
    }
    None
}

/// The model a read-only GATT characteristic list confirms: every XPRO
/// characteristic present says MLM2XPRO (an MLM2PRO lacks them all); any
/// characteristic of either MLM2PRO firmware mode says MLM2PRO. A list that
/// says neither — or nothing at all — is `None`, never "not XPRO".
pub fn model_from_characteristics(discovered: &[Uuid]) -> Option<RapsodoModel> {
    if xpro_filter::REQUIRED
        .iter()
        .all(|uuid| discovered.contains(uuid))
    {
        return Some(RapsodoModel::Mlm2xPro);
    }
    let mlm2pro_characteristics = [
        // Third-party BLE firmware mode.
        third_party::HANDSHAKE_REQUEST_UUID,
        third_party::COMMAND_UUID,
        third_party::CONFIGURE_UUID,
        third_party::EVENTS_UUID,
        third_party::HEARTBEAT_UUID,
        third_party::MEASUREMENT_UUID,
        third_party::WRITE_RESPONSE_UUID,
        // Native Wi-Fi / USB firmware mode.
        native::NATIVE_SESSION_UUID,
        native::NATIVE_ACTIVATION_UUID,
        native::NATIVE_CONNECT_NETWORK_UUID,
        native::NATIVE_CHANGE_DEV_CONN_UUID,
        native::NATIVE_AVAILABLE_NETS_UUID,
        native::NATIVE_SIGNAL_STRENGTH_UUID,
        native::NATIVE_INFO_ALERTS_UUID,
        native::NATIVE_CLIENT_IP_UUID,
        native::NATIVE_VERSION_BATTERY_UUID,
        native::NATIVE_SERIAL_UUID,
        native::NATIVE_DEV_CONN_UUID,
    ];
    mlm2pro_characteristics
        .iter()
        .any(|uuid| discovered.contains(uuid))
        .then_some(RapsodoModel::Mlm2Pro)
}

/// What one scan saw, by name: each family with the strongest signal it gave.
/// The name is what identifies a family; the RSSI only ranks.
#[derive(Debug, Default)]
pub struct Sightings {
    pro: Seen,
    xpro: Seen,
}

#[derive(Debug, Default)]
struct Seen {
    any: bool,
    best_rssi: Option<i16>,
}

impl Sightings {
    /// Record one advertisement the scanning driver's filter accepted.
    pub fn offer(&mut self, name: &str, rssi: Option<i16>) {
        let slot = match model_from_name(name) {
            Some(RapsodoModel::Mlm2Pro) => &mut self.pro,
            Some(RapsodoModel::Mlm2xPro) => &mut self.xpro,
            _ => return,
        };
        slot.any = true;
        if let Some(rssi) = rssi {
            slot.best_rssi = Some(slot.best_rssi.map_or(rssi, |best| best.max(rssi)));
        }
    }

    /// Was this family seen at all in this scan?
    pub fn saw(&self, model: RapsodoModel) -> bool {
        match model {
            RapsodoModel::Mlm2Pro => self.pro.any,
            RapsodoModel::Mlm2xPro => self.xpro.any,
            RapsodoModel::Auto => false,
        }
    }

    fn strongest(&self, model: RapsodoModel) -> Option<i16> {
        match model {
            RapsodoModel::Mlm2Pro => self.pro.best_rssi,
            RapsodoModel::Mlm2xPro => self.xpro.best_rssi,
            RapsodoModel::Auto => None,
        }
    }
}

/// Why Auto decided to run the other driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The unit in range named itself.
    Name,
    /// Its characteristics said it, read without writing anything.
    Characteristics,
    /// Both families were in range: the strongest signal.
    StrongestSignal,
    /// Both families were in range: the last-detected model.
    LastUsed,
}

impl Reason {
    fn text(self) -> &'static str {
        match self {
            Self::Name => "found by name",
            Self::Characteristics => "read-only characteristics",
            Self::StrongestSignal => "strongest signal of both units in range",
            Self::LastUsed => "last used of both units in range",
        }
    }
}

/// What Auto concludes at the end of a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Proceed with the unit the scan found.
    Connect,
    /// Both families are in range and the last-used one is there: stay with
    /// the driver already running.
    KeepLastUsed,
    /// The unit in range is the other model: remember it and switch.
    Switch(RapsodoModel, Reason),
    /// Nothing in range named itself: confirm by characteristics before
    /// anything model-specific is sent.
    Confirm,
}

/// The decision for the best candidate of one scan. `running` is the model of
/// the driver doing the scan; `detected_last` is what Auto detected before.
///
/// With both families in range the last-used model stays, whoever is running;
/// without a memory the strongest signal decides, and an exact tie (or no
/// signal at all) stays with the running driver rather than flip between two
/// units. A remembered model that is not in range corrects itself.
pub fn decide(
    sightings: &Sightings,
    best_name: &str,
    detected_last: Option<RapsodoModel>,
    running: RapsodoModel,
) -> Decision {
    let pro = sightings.saw(RapsodoModel::Mlm2Pro);
    let xpro = sightings.saw(RapsodoModel::Mlm2xPro);
    match (pro, xpro) {
        (true, true) => match detected_last {
            Some(model) if model == running => Decision::KeepLastUsed,
            Some(model) => Decision::Switch(model, Reason::LastUsed),
            None => {
                let winner = match (
                    sightings.strongest(RapsodoModel::Mlm2Pro),
                    sightings.strongest(RapsodoModel::Mlm2xPro),
                ) {
                    (Some(a), Some(b)) if a > b => Some(RapsodoModel::Mlm2Pro),
                    (Some(a), Some(b)) if b > a => Some(RapsodoModel::Mlm2xPro),
                    _ => None,
                };
                match winner {
                    Some(model) if model != running => {
                        Decision::Switch(model, Reason::StrongestSignal)
                    }
                    _ => Decision::KeepLastUsed,
                }
            }
        },
        (true, false) => {
            if running == RapsodoModel::Mlm2Pro {
                Decision::Connect
            } else {
                // The only unit in range is an MLM2PRO; a remembered other
                // model corrects itself.
                Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name)
            }
        }
        (false, true) => {
            if running == RapsodoModel::Mlm2xPro {
                Decision::Connect
            } else {
                Decision::Switch(RapsodoModel::Mlm2xPro, Reason::Name)
            }
        }
        (false, false) => {
            // Nothing named itself in the scan's sightings; the best
            // candidate's name (which may have arrived late) still stands.
            match model_from_name(best_name) {
                Some(model) if model != running => Decision::Switch(model, Reason::Name),
                Some(_) => Decision::Connect,
                None => Decision::Confirm,
            }
        }
    }
}

/// Remember what Auto detected and ask the shell to run that model's driver.
/// The log names the model only — never a serial, an address or a unit name.
pub fn remember_and_request(ctx: &SharedContext, model: RapsodoModel, reason: Reason) {
    let Some(kind) = model.kind() else {
        return; // Auto names no driver; nothing to remember or switch to.
    };
    if ctx.get_settings().monitors.rapsodo_detected != Some(model) {
        ctx.update_settings(|s| s.monitors.rapsodo_detected = Some(model));
    }
    ctx.request_rapsodo_switch(kind);
    ctx.logger
        .info(format!("Auto: {} ({}); switching driver", model.label(), reason.text()));
}

/// Connect, discover, look, close: the characteristics say the model, and
/// nothing is written before the decision. `None` when the unit cannot be
/// read or says nothing either driver knows.
pub async fn confirm_by_characteristics(p: &btleplug::platform::Peripheral) -> Option<RapsodoModel> {
    // A failed connect call can still have brought the link up (BlueZ does
    // that), so the discovery below is the real check either way.
    let _ = tokio::time::timeout(Duration::from_secs(10), p.connect()).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), p.discover_services()).await;
    let uuids: Vec<Uuid> = p.characteristics().iter().map(|c| c.uuid).collect();
    let model = model_from_characteristics(&uuids);
    crate::ble::close_link(p).await;
    model
}

/// Rapsodo Auto for a known/paired peripheral: `true` when the device is the
/// other model — it is detected and remembered, and the caller skips it
/// instead of handshaking it. A name that tells nothing is confirmed by
/// characteristics read without writing anything.
pub async fn screen_known(
    ctx: &SharedContext,
    p: &btleplug::platform::Peripheral,
    name: &str,
    running: RapsodoModel,
) -> bool {
    let (model, reason) = match model_from_name(name) {
        Some(model) => (Some(model), Reason::Name),
        None => (confirm_by_characteristics(p).await, Reason::Characteristics),
    };
    match model {
        Some(model) if model != running => {
            remember_and_request(ctx, model, reason);
            true
        }
        _ => false,
    }
}

/// Rapsodo Auto for a scan's best candidate: `true` when the other model is
/// what is in range — the detection is remembered and the shell asked to
/// switch. The log names the model only, never a serial or an address.
pub async fn screen_best(
    ctx: &SharedContext,
    p: &btleplug::platform::Peripheral,
    name: &str,
    sightings: &Sightings,
    running: RapsodoModel,
) -> bool {
    let detected = ctx.get_settings().monitors.rapsodo_detected;
    match decide(sightings, name, detected, running) {
        Decision::Switch(model, reason) => {
            remember_and_request(ctx, model, reason);
            true
        }
        Decision::KeepLastUsed => {
            ctx.logger
                .debug("Auto: both units in range; keeping the last-used model");
            false
        }
        Decision::Confirm => match confirm_by_characteristics(p).await {
            Some(model) if model != running => {
                remember_and_request(ctx, model, Reason::Characteristics);
                true
            }
            // This driver's own model, or nothing conclusive: as far as
            // anything read says, the connection proceeds.
            _ => false,
        },
        Decision::Connect => false,
    }
}

fn has_any_prefix(name: &str, prefixes: &[&str]) -> bool {
    prefixes
        .iter()
        .any(|p| starts_with_ignore_ascii_case(name, p))
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    let prefix_bytes = prefix.as_bytes();
    haystack
        .as_bytes()
        .get(..prefix_bytes.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix_bytes))
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let needle_bytes = needle.as_bytes();
    haystack
        .as_bytes()
        .windows(needle_bytes.len())
        .any(|window| window.eq_ignore_ascii_case(needle_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm::mlm2pro::bluetooth as tp;
    use crate::launch_monitor::mlm::mlm2pro::native_ble as nb;

    #[test]
    fn names_tell_the_families_apart() {
        // XPRO: every prefix, in any case.
        for name in [
            "MLM2-M2X001",
            "mlm2-m2x001",
            "MLM2_M2X7",
            "MLM2X123",
            "mlm2x-abc",
            "MLM-M2X9",
            "M2X12345",
            "m2x9",
        ] {
            assert_eq!(
                model_from_name(name),
                Some(RapsodoModel::Mlm2xPro),
                "{name}"
            );
        }
        // MLM2PRO: the reference name and the documented pattern.
        for name in [
            "MLM2-M2P001",
            "mlm2-m2p1",
            "MLM2-ABC123",
            "MLM2 5.50",
            "my MLM2- unit",
        ] {
            assert_eq!(model_from_name(name), Some(RapsodoModel::Mlm2Pro), "{name}");
        }
        // Never the radar unit, and never a claim from nothing.
        for name in [
            "MLM2_BT01",
            "mlm2_bt01",
            "",
            "   ",
            "BlueZ 5.50",
            "SquareGolf(AB12)",
            "something else",
        ] {
            assert_eq!(model_from_name(name), None, "{name}");
        }
    }

    #[test]
    fn characteristics_confirm_what_the_name_could_not() {
        // All required XPRO characteristics: MLM2XPRO.
        let xpro: Vec<Uuid> = xpro_filter::REQUIRED.to_vec();
        assert_eq!(model_from_characteristics(&xpro), Some(RapsodoModel::Mlm2xPro));
        // Two of the three is not enough — the MLM2PRO lacks them all.
        assert_eq!(
            model_from_characteristics(&xpro[..2]),
            None,
            "a partial set claims nothing"
        );
        // Either firmware mode of the MLM2PRO says MLM2PRO.
        assert_eq!(
            model_from_characteristics(&[tp::HANDSHAKE_REQUEST_UUID]),
            Some(RapsodoModel::Mlm2Pro)
        );
        assert_eq!(
            model_from_characteristics(&[nb::NATIVE_SESSION_UUID, tp::COMMAND_UUID]),
            Some(RapsodoModel::Mlm2Pro)
        );
        // An XPRO unit also offers the service; its list has no MLM2PRO one.
        let mixed = [xpro.clone(), vec![nb::NATIVE_SERIAL_UUID]].concat();
        assert_eq!(model_from_characteristics(&mixed), Some(RapsodoModel::Mlm2xPro));
        // Nothing known: unknown, never "not XPRO" and never "MLM2PRO".
        assert_eq!(model_from_characteristics(&[]), None);
        assert_eq!(
            model_from_characteristics(&[Uuid::from_u128(42)]),
            None
        );
    }

    #[test]
    fn the_testers_unit_is_an_xpro_not_an_mlm2pro() {
        // The 2026-12-20 log, exactly: the six standard characteristics, the
        // whole MLM2PRO legacy set, and the V3 command/event/heartbeat/unpair
        // the unit offers — but never the marker. Before the marker left the
        // required list this classified as an MLM2PRO, because the legacy set
        // matched; the XPRO check must stay first. The UUIDs are pinned here
        // as literals, not imported from the driver: this test records what
        // the unit offered, not what the driver believes.
        use uuid::uuid;
        let observed: Vec<Uuid> = [
            // Standard SIG characteristics.
            uuid!("00002a00-0000-1000-8000-00805f9b34fb"),
            uuid!("00002a01-0000-1000-8000-00805f9b34fb"),
            uuid!("00002a05-0000-1000-8000-00805f9b34fb"),
            uuid!("00002a50-0000-1000-8000-00805f9b34fb"),
            uuid!("00002aa6-0000-1000-8000-00805f9b34fb"),
            uuid!("00002b29-0000-1000-8000-00805f9b34fb"),
            // The MLM2PRO legacy third-party set.
            tp::HANDSHAKE_REQUEST_UUID,
            tp::COMMAND_UUID,
            tp::CONFIGURE_UUID,
            tp::EVENTS_UUID,
            tp::HEARTBEAT_UUID,
            tp::MEASUREMENT_UUID,
            tp::WRITE_RESPONSE_UUID,
            // The V3 set the unit offers: no marker (a1b2c3d4-0001).
            uuid!("a1b2c3d4-0002-4000-8000-00805f9b34fb"),
            uuid!("a1b2c3d4-0003-4000-8000-00805f9b34fb"),
            uuid!("a1b2c3d4-0004-4000-8000-00805f9b34fb"),
            uuid!("a1b2c3d4-0005-4000-8000-00805f9b34fb"),
        ]
        .to_vec();
        assert_eq!(
            model_from_characteristics(&observed),
            Some(RapsodoModel::Mlm2xPro)
        );
        // A pure MLM2PRO list — the whole legacy set, no V3 one — still says
        // MLM2PRO: the XPRO check only wins when its characteristics are all
        // there.
        let legacy_only: Vec<Uuid> = vec![
            tp::HANDSHAKE_REQUEST_UUID,
            tp::COMMAND_UUID,
            tp::CONFIGURE_UUID,
            tp::EVENTS_UUID,
            tp::HEARTBEAT_UUID,
            tp::MEASUREMENT_UUID,
            tp::WRITE_RESPONSE_UUID,
        ];
        assert_eq!(
            model_from_characteristics(&legacy_only),
            Some(RapsodoModel::Mlm2Pro)
        );
    }

    fn sightings(entries: &[(&str, Option<i16>)]) -> Sightings {
        let mut sightings = Sightings::default();
        for (name, rssi) in entries {
            sightings.offer(name, *rssi);
        }
        sightings
    }

    #[test]
    fn a_single_family_connects_or_switches_to_it() {
        let pro_only = sightings(&[("MLM2-M2P1", Some(-40))]);
        assert_eq!(
            decide(&pro_only, "MLM2-M2P1", None, RapsodoModel::Mlm2Pro),
            Decision::Connect
        );
        assert_eq!(
            decide(&pro_only, "MLM2-M2P1", Some(RapsodoModel::Mlm2xPro), RapsodoModel::Mlm2xPro),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name),
            "the only unit in range corrects a wrong memory"
        );

        let xpro_only = sightings(&[("MLM2-M2X1", Some(-70))]);
        assert_eq!(
            decide(&xpro_only, "MLM2-M2X1", None, RapsodoModel::Mlm2xPro),
            Decision::Connect
        );
        assert_eq!(
            decide(&xpro_only, "MLM2-M2X1", Some(RapsodoModel::Mlm2Pro), RapsodoModel::Mlm2Pro),
            Decision::Switch(RapsodoModel::Mlm2xPro, Reason::Name)
        );
    }

    #[test]
    fn both_in_range_keeps_the_last_used_and_falls_back_to_signal() {
        let both = sightings(&[("MLM2-M2P1", Some(-60)), ("MLM2-M2X1", Some(-40))]);

        // The last-used model stays, whoever is running.
        assert_eq!(
            decide(&both, "MLM2-M2X1", Some(RapsodoModel::Mlm2Pro), RapsodoModel::Mlm2Pro),
            Decision::KeepLastUsed
        );
        assert_eq!(
            decide(&both, "MLM2-M2P1", Some(RapsodoModel::Mlm2Pro), RapsodoModel::Mlm2xPro),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::LastUsed)
        );

        // No memory: the strongest signal.
        assert_eq!(
            decide(&both, "MLM2-M2X1", None, RapsodoModel::Mlm2Pro),
            Decision::Switch(RapsodoModel::Mlm2xPro, Reason::StrongestSignal)
        );
        // No memory: the strongest signal. Here the strongest is the
        // running driver's own family, so the app stays — the best
        // candidate's name does not override the sightings.
        assert_eq!(
            decide(&both, "MLM2-M2P1", None, RapsodoModel::Mlm2xPro),
            Decision::KeepLastUsed
        );
        // The strongest signal belongs to the running driver: stay.
        assert_eq!(
            decide(&both, "MLM2-M2X1", None, RapsodoModel::Mlm2xPro),
            Decision::KeepLastUsed
        );

        // No signal at all: stay rather than flip.
        let silent = {
            let mut s = Sightings::default();
            s.offer("MLM2-M2P1", None);
            s.offer("MLM2-M2X1", None);
            s
        };
        assert_eq!(
            decide(&silent, "", None, RapsodoModel::Mlm2Pro),
            Decision::KeepLastUsed
        );
    }

    #[test]
    fn the_xpro_driver_runs_the_same_both_families_policy() {
        // The XPRO driver screens with the same decide() the MLM2PRO
        // driver uses (mlm2xpro/monitor.rs::auto_screen): with both
        // families in range the last-used model stays, whoever runs;
        // without a memory the strongest signal decides.
        let both = sightings(&[("MLM2-M2P1", Some(-60)), ("MLM2-M2X1", Some(-40))]);
        assert_eq!(
            decide(&both, "MLM2-M2X1", Some(RapsodoModel::Mlm2Pro), RapsodoModel::Mlm2xPro),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::LastUsed)
        );
        let both = sightings(&[("MLM2-M2P1", Some(-40)), ("MLM2-M2X1", Some(-60))]);
        assert_eq!(
            decide(&both, "MLM2-M2X1", None, RapsodoModel::Mlm2xPro),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::StrongestSignal),
            "the XPRO driver gives way to the stronger other family"
        );
    }

    #[test]
    fn nothing_named_is_confirmed_before_anything_is_sent() {
        let silent = sightings(&[("BlueZ 5.50", Some(-30))]);
        assert_eq!(
            decide(&silent, "BlueZ 5.50", None, RapsodoModel::Mlm2Pro),
            Decision::Confirm
        );
    }

    #[test]
    fn sightings_track_the_strongest_signal_per_family() {
        let mut s = Sightings::default();
        assert!(!s.saw(RapsodoModel::Mlm2Pro));
        s.offer("MLM2-M2P1", Some(-70));
        s.offer("MLM2-M2P2", Some(-40));
        s.offer("MLM2-M2P3", None);
        s.offer("BlueZ 5.50", Some(-10));
        assert!(s.saw(RapsodoModel::Mlm2Pro));
        assert!(!s.saw(RapsodoModel::Mlm2xPro));
        assert_eq!(s.strongest(RapsodoModel::Mlm2Pro), Some(-40));
        assert_eq!(s.strongest(RapsodoModel::Mlm2xPro), None);
    }
}