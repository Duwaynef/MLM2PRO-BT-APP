//! MLM Auto detection: what the unit says about itself before anything
//! model-specific is sent — its advertised name, and, when the name tells
//! nothing, the characteristics it exposes. The characteristic read is
//! read-only: connect, discover, look, close. Nothing is written to a unit
//! before the decision, and no driver ever handshakes a unit of the other
//! model.
//!
//! Both families advertise the same service UUID and both name schemes start
//! with `MLM2`, so the name is what tells them apart. The characteristic sets
//! are not disjoint — the XPRO offers the MLM2PRO legacy set too (the
//! 2026-12-20 log proves it), and an MLM2PRO on FW 6.0.9 offers exactly the
//! XPRO's table — so characteristics alone never say MLM2XPRO: a nameless
//! unit stays an MLM2PRO unless its GAP Device Name says otherwise.

use crate::launch_monitor::mlm::gatt_table;
use crate::launch_monitor::mlm::mlm2pro::native_ble as native;
use crate::launch_monitor::mlm::v3::filter as v3_filter;
use crate::launch_monitor::mlm2pro::ConnectionMode as Mlm2ProConnectionMode;
use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as Mlm2xProConnectionMode;
use crate::launch_monitor::LaunchMonitorKind;
use crate::logger::AppLogger;
use crate::settings::RapsodoModel;
use crate::state::SharedContext;
use btleplug::api::Peripheral as _;
use std::time::Duration;
use uuid::Uuid;

use crate::launch_monitor::mlm::mlm2pro::filter::{
    MLM2_NAME_FRAGMENTS, MLM2_NAME_PREFIXES, MLM2_REJECTED_NAME_PREFIXES,
};
use crate::launch_monitor::mlm::mlm2xpro::filter::XPRO_NAME_PREFIXES;

/// The model an advertised name says, `None` when the name tells nothing.
pub fn model_from_name(name: &str) -> Option<RapsodoModel> {
    let name = name.trim();
    if name.is_empty() || has_any_prefix(name, &MLM2_REJECTED_NAME_PREFIXES) {
        return None;
    }
    if has_any_prefix(name, &XPRO_NAME_PREFIXES) {
        return Some(RapsodoModel::Mlm2xPro);
    }
    // The MLM2PRO filter's reference: a name that starts with `MLM2` or
    // contains `MLM2-` (as the original C# app matches it).
    if has_any_prefix(name, &MLM2_NAME_PREFIXES)
        || MLM2_NAME_FRAGMENTS
            .iter()
            .any(|f| contains_ignore_ascii_case(name, f))
    {
        return Some(RapsodoModel::Mlm2Pro);
    }
    None
}

/// The characteristics of the MLM2PRO's V2-era firmware, in either mode.
/// Third-party BLE firmware mode first, then Native Wi-Fi / USB.
const MLM2PRO_LEGACY_CHARACTERISTICS: [Uuid; 18] = gatt_table::MLM2PRO_LEGACY;

fn has_legacy_characteristics(discovered: &[Uuid]) -> bool {
    MLM2PRO_LEGACY_CHARACTERISTICS
        .iter()
        .any(|uuid| discovered.contains(uuid))
}

/// A unit on the V3 firmware only: it offers the V3 marker
/// (`a1b2c3d4-0001`) or every required V3 data characteristic, and none of
/// the MLM2PRO's V2-era characteristics. That is how an MLM2PRO updated to
/// the V3 firmware (`MLM2-M2P...`, FW 6.x) looks; it speaks V3, and the
/// MLM2PRO driver runs its V3 engine for it (`mlm::v3::takeover`). An MLM2PRO on
/// the old firmware offers the legacy set and never passes.
pub fn is_v3_only(discovered: &[Uuid]) -> bool {
    let v3 = discovered.contains(&v3_filter::MARKER)
        || v3_filter::REQUIRED
            .iter()
            .all(|uuid| discovered.contains(uuid));
    v3 && !has_v2_native_characteristics(discovered)
}

/// FW 6.0.9 dropped the V2 native Wi-Fi characteristics but kept the
/// third-party BLE ones, so only the native activation/session pair says a
/// unit still speaks V2 native.
fn has_v2_native_characteristics(discovered: &[Uuid]) -> bool {
    discovered.contains(&native::NATIVE_ACTIVATION_UUID)
        || discovered.contains(&native::NATIVE_SESSION_UUID)
}

/// The model a read-only GATT characteristic list confirms, for a unit whose
/// name told nothing. An MLM2PRO on the V3 firmware (FW 6.0.9) offers the
/// very same table an MLM2XPRO does, so a V3 set never says MLM2XPRO on its
/// own: it stays an MLM2PRO, whose driver runs a V3 unit on its V3 engine
/// (`mlm::v3::takeover`). Only a name — advertised, or the GAP Device Name
/// read during the confirmation ([`model_from_gap_and_characteristics`]) —
/// says MLM2XPRO. Any characteristic of either MLM2PRO firmware mode says
/// MLM2PRO too. A list that says neither — or nothing at all — is `None`.
pub fn model_from_characteristics(discovered: &[Uuid]) -> Option<RapsodoModel> {
    let v3 = v3_filter::REQUIRED
        .iter()
        .all(|uuid| discovered.contains(uuid))
        || is_v3_only(discovered);
    (v3 || has_legacy_characteristics(discovered)).then_some(RapsodoModel::Mlm2Pro)
}

/// [`model_from_characteristics`], with the GAP Device Name the unit
/// answered (if any) first: a name that identifies a family wins, so an
/// MLM2XPRO that advertised no name is still found by the name it holds.
pub fn model_from_gap_and_characteristics(
    gap_name: Option<&str>,
    discovered: &[Uuid],
) -> Option<RapsodoModel> {
    gap_name
        .and_then(model_from_name)
        .or_else(|| model_from_characteristics(discovered))
}

/// The V3 transport the MLM2PRO driver runs an MLM2PRO on the V3 firmware
/// over, for the mode the user chose for the MLM2PRO: Wi-Fi stays Wi-Fi.
pub fn v3_mode_for(mode: Mlm2ProConnectionMode) -> Mlm2xProConnectionMode {
    match mode {
        Mlm2ProConnectionMode::ThirdPartyBle => Mlm2xProConnectionMode::Bluetooth,
        Mlm2ProConnectionMode::NativeWifi => Mlm2xProConnectionMode::Wifi,
        Mlm2ProConnectionMode::Usb => Mlm2xProConnectionMode::Usb,
    }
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
                // The only unit in range is an MLM2PRO — on either firmware:
                // the MLM2PRO driver runs a V3 one itself. A remembered other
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
    // The MLM2PRO driver gives its attempt up here: its banner must leave
    // LOOKING FOR / CONNECTING (a link that is still coming up), or the shell
    // never takes the request. The MLM2XPRO driver sets its own status.
    if ctx.read_ui(|ui| ui.active_monitor) == LaunchMonitorKind::Mlm2Pro {
        ctx.set_lm_status("NOT CONNECTED");
    }
    // Detection only runs inside a connection attempt, so the driver Auto
    // switches to carries that attempt on: it connects once it is up, even
    // with Auto-Connect off (the 2026-12-21 log: the switch happened and the
    // new driver then sat idle until the app was restarted).
    ctx.request_rapsodo_switch_and_connect(kind);
    ctx.logger.info(format!(
        "Auto: {} ({}); switching driver",
        model.label(),
        reason.text()
    ));
}

/// The read-only look: any list at all, 10 s to connect, 10 s to discover.
const CONFIRM_LINK: crate::ble::LinkSpec<'static> = crate::ble::LinkSpec {
    needed: crate::ble::Needed::Anything,
    connect_timeout: Duration::from_secs(10),
    discover_timeout: Duration::from_secs(10),
};

/// Connect, discover, look, close: the characteristics say the model, and
/// nothing is written before the decision. `None` when the unit cannot be
/// read or says nothing either driver knows.
pub async fn confirm_by_characteristics(
    p: &btleplug::platform::Peripheral,
    logger: &AppLogger,
) -> Option<RapsodoModel> {
    // The shared connect-and-discover, waiting for nothing in particular:
    // whatever the unit lists is the answer. A failed connect call that
    // still brought the link up (BlueZ does that) counts as connected.
    let _ = crate::ble::open_link_with(p, &CONFIRM_LINK, logger).await;
    let characteristics = p.characteristics();
    let uuids: Vec<Uuid> = characteristics.iter().map(|c| c.uuid).collect();
    // The GAP Device Name, read-only, when the platform exposes it (some
    // stacks hide the GAP service): it can still name a nameless advert.
    let gap_name = crate::ble::read_gap_name(p).await;
    let model = model_from_gap_and_characteristics(gap_name.as_deref(), &uuids);
    crate::ble::close_link(p).await;
    model
}

/// MLM Auto for a known/paired peripheral: `true` when the device is the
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
        None => (
            confirm_by_characteristics(p, &ctx.logger).await,
            Reason::Characteristics,
        ),
    };
    match model {
        Some(model) if model != running => {
            remember_and_request(ctx, model, reason);
            true
        }
        _ => false,
    }
}

/// MLM Auto for a scan's best candidate: `true` when the other model is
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
        Decision::Confirm => match confirm_by_characteristics(p, &ctx.logger).await {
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
        // All required V3 characteristics: an MLM2PRO on FW 6.0.9 offers
        // them as well, so without a name they stay an MLM2PRO.
        let xpro: Vec<Uuid> = v3_filter::REQUIRED.to_vec();
        assert_eq!(
            model_from_characteristics(&xpro),
            Some(RapsodoModel::Mlm2Pro)
        );
        // Two of the three is not enough.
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
        let mixed = [xpro.clone(), vec![nb::NATIVE_SERIAL_UUID]].concat();
        assert_eq!(
            model_from_characteristics(&mixed),
            Some(RapsodoModel::Mlm2Pro)
        );
        // Nothing known: unknown, never "not XPRO" and never "MLM2PRO".
        assert_eq!(model_from_characteristics(&[]), None);
        assert_eq!(model_from_characteristics(&[Uuid::from_u128(42)]), None);
    }

    #[test]
    fn the_17_characteristic_v3_table_needs_a_name_to_be_an_xpro() {
        // The 2026-12-20 log, exactly: the six standard characteristics, the
        // seven legacy third-party ones, and the V3 command/event/heartbeat/
        // unpair — 17 in all, never the marker. An MLM2PRO on FW 6.0.9
        // offers this very table (the Windows log of a nameless one), so the
        // table alone stays an MLM2PRO; only a name says MLM2XPRO. The UUIDs
        // are pinned here as literals, not imported from the driver: this
        // test records what the unit offered, not what the driver believes.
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
        assert_eq!(observed.len(), 17);
        assert_eq!(
            model_from_characteristics(&observed),
            Some(RapsodoModel::Mlm2Pro)
        );
        // No GAP name, an empty one or one that says nothing: still MLM2PRO.
        for gap in [None, Some(""), Some("Rapsodo")] {
            assert_eq!(
                model_from_gap_and_characteristics(gap, &observed),
                Some(RapsodoModel::Mlm2Pro),
                "{gap:?}"
            );
        }
        // A GAP Device Name that names the family decides it.
        for gap in ["MLM2-M2X001", "MLM2X1", "M2X9"] {
            assert_eq!(
                model_from_gap_and_characteristics(Some(gap), &observed),
                Some(RapsodoModel::Mlm2xPro),
                "{gap}"
            );
        }
        assert_eq!(
            model_from_gap_and_characteristics(Some("MLM2-M2P1"), &observed),
            Some(RapsodoModel::Mlm2Pro)
        );
        // A pure MLM2PRO list — the whole legacy set, no V3 one — still says
        // MLM2PRO.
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

    /// The legacy V2 set an old-firmware MLM2PRO offers (third-party mode and
    /// native mode), pinned from the driver's constants.
    fn legacy_v2_set() -> Vec<Uuid> {
        MLM2PRO_LEGACY_CHARACTERISTICS.to_vec()
    }

    /// An MLM2PRO on the V3 firmware (`MLM2-M2P...`, FW 6.x): the V3 marker
    /// and data characteristics, none of the V2-era ones: V3-only, which the
    /// MLM2PRO driver runs on its V3 engine. Its name keeps it an MLM2PRO
    /// under Auto; an old-firmware MLM2PRO stays on the legacy path.
    #[test]
    fn a_v3_firmware_mlm2pro_stays_an_mlm2pro_by_name() {
        use uuid::uuid;
        let standard = [
            uuid!("00002a00-0000-1000-8000-00805f9b34fb"),
            uuid!("00002a01-0000-1000-8000-00805f9b34fb"),
        ];
        let v3_full: Vec<Uuid> = [
            standard.as_slice(),
            &[
                uuid!("a1b2c3d4-0001-4000-8000-00805f9b34fb"),
                uuid!("a1b2c3d4-0002-4000-8000-00805f9b34fb"),
                uuid!("a1b2c3d4-0003-4000-8000-00805f9b34fb"),
                uuid!("a1b2c3d4-0004-4000-8000-00805f9b34fb"),
                uuid!("a1b2c3d4-0005-4000-8000-00805f9b34fb"),
            ],
        ]
        .concat();
        assert!(is_v3_only(&v3_full));
        assert_eq!(
            model_from_characteristics(&v3_full),
            Some(RapsodoModel::Mlm2Pro)
        );
        // The marker alone, without the V2 set, says V3 as well.
        let marker_only = [standard.as_slice(), &[v3_filter::MARKER]].concat();
        assert!(is_v3_only(&marker_only));
        assert_eq!(
            model_from_characteristics(&marker_only),
            Some(RapsodoModel::Mlm2Pro)
        );

        // An old-firmware MLM2PRO: the whole V2 set, no V3 one. Unchanged.
        let v2 = [standard.as_slice(), &legacy_v2_set()].concat();
        assert!(!is_v3_only(&v2));
        assert_eq!(model_from_characteristics(&v2), Some(RapsodoModel::Mlm2Pro));
        // Either V2 mode alone also stays an MLM2PRO.
        assert_eq!(
            model_from_characteristics(&[tp::HANDSHAKE_REQUEST_UUID, tp::WRITE_RESPONSE_UUID]),
            Some(RapsodoModel::Mlm2Pro)
        );
        assert_eq!(
            model_from_characteristics(&[nb::NATIVE_SESSION_UUID, nb::NATIVE_ACTIVATION_UUID]),
            Some(RapsodoModel::Mlm2Pro)
        );
        // The marker next to V2 characteristics is not "V3 only": the
        // MLM2PRO driver keeps a unit that still speaks V2.
        let marker_and_v2 = [legacy_v2_set(), vec![v3_filter::MARKER]].concat();
        assert!(!is_v3_only(&marker_and_v2));
        assert_eq!(
            model_from_characteristics(&marker_and_v2),
            Some(RapsodoModel::Mlm2Pro)
        );
        // Nothing V3 at all is never V3.
        assert!(!is_v3_only(&standard));
        assert!(!is_v3_only(&[]));

        // The whole route under Auto: the name says MLM2PRO, so the MLM2PRO
        // driver connects — on either firmware, it runs a V3 one itself. The
        // MLM2XPRO driver that the old hand-off left running (Auto
        // remembered MLM2XPRO) gives an `MLM2-M2P...` unit back by its name;
        // the characteristics cannot tell it from an MLM2XPRO.
        let pro_only = sightings(&[("MLM2-M2P1", Some(-50))]);
        assert_eq!(
            decide(&pro_only, "MLM2-M2P1", None, RapsodoModel::Mlm2Pro),
            Decision::Connect
        );
        assert_eq!(
            decide(
                &pro_only,
                "MLM2-M2P1",
                Some(RapsodoModel::Mlm2xPro),
                RapsodoModel::Mlm2xPro
            ),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name)
        );
        assert_eq!(
            decide(
                &Sightings::default(),
                "MLM2-M2P1",
                Some(RapsodoModel::Mlm2xPro),
                RapsodoModel::Mlm2xPro
            ),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name),
            "a late name decides the same way"
        );
        // A real MLM2XPRO still goes to (and stays on) the MLM2XPRO driver.
        assert_eq!(
            decide(
                &Sightings::default(),
                "MLM2-M2X1",
                Some(RapsodoModel::Mlm2xPro),
                RapsodoModel::Mlm2xPro
            ),
            Decision::Connect
        );
        let xpro_only = sightings(&[("MLM2-M2X1", Some(-50))]);
        assert_eq!(
            decide(
                &xpro_only,
                "MLM2-M2X1",
                Some(RapsodoModel::Mlm2Pro),
                RapsodoModel::Mlm2Pro
            ),
            Decision::Switch(RapsodoModel::Mlm2xPro, Reason::Name)
        );
        assert_eq!(
            model_from_characteristics(&legacy_v2_set()),
            Some(RapsodoModel::Mlm2Pro)
        );
    }

    /// An Auto switch carries the attempt that detected it: the driver
    /// switched to connects once it is up (the first-attempt failure of the
    /// 2026-12-21 log), and the model is remembered.
    #[test]
    fn an_auto_switch_asks_the_next_driver_to_connect() {
        let dir = crate::testdirs::TempDirGuard::new("auto-switch-connect");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        ctx.update_settings(|s| s.monitors.rapsodo_model = RapsodoModel::Auto);
        remember_and_request(&ctx, RapsodoModel::Mlm2xPro, Reason::Name);
        assert_eq!(
            ctx.get_settings().monitors.rapsodo_detected,
            Some(RapsodoModel::Mlm2xPro)
        );
        assert_eq!(
            ctx.read_ui(|ui| ui.auto_switch_request),
            RapsodoModel::Mlm2xPro.kind()
        );
        assert!(
            !ctx.take_auto_switch_connect(LaunchMonitorKind::Mlm2Pro),
            "never for another driver"
        );
        remember_and_request(&ctx, RapsodoModel::Mlm2xPro, Reason::Name);
        assert!(ctx.take_auto_switch_connect(LaunchMonitorKind::Mlm2xPro));
        assert!(
            !ctx.take_auto_switch_connect(LaunchMonitorKind::Mlm2xPro),
            "taken once"
        );
    }

    /// The V3 transport follows the mode the user chose for the MLM2PRO: an
    /// MLM2PRO in Wi-Fi mode must not come back up on Bluetooth only.
    #[test]
    fn the_v3_transport_keeps_the_mlm2pro_connection_mode() {
        use crate::launch_monitor::mlm2pro::ConnectionMode as Pro;
        use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as Xpro;
        assert_eq!(v3_mode_for(Pro::NativeWifi), Xpro::Wifi);
        assert_eq!(v3_mode_for(Pro::Usb), Xpro::Usb);
        assert_eq!(v3_mode_for(Pro::ThirdPartyBle), Xpro::Bluetooth);
    }

    /// The real FW 6.0.9 MLM2PRO GATT set: V3 0002-0005, the 7 surviving
    /// third-party characteristics, none of the 10 V2 native ones.
    #[test]
    fn fw_6_0_9_mlm2pro_gatt_set_is_v3_only() {
        use uuid::uuid;
        let fw609: Vec<Uuid> = vec![
            uuid!("a1b2c3d4-0002-4000-8000-00805f9b34fb"),
            uuid!("a1b2c3d4-0003-4000-8000-00805f9b34fb"),
            uuid!("a1b2c3d4-0004-4000-8000-00805f9b34fb"),
            uuid!("a1b2c3d4-0005-4000-8000-00805f9b34fb"),
            tp::HANDSHAKE_REQUEST_UUID,
            tp::COMMAND_UUID,
            tp::CONFIGURE_UUID,
            tp::EVENTS_UUID,
            tp::HEARTBEAT_UUID,
            tp::MEASUREMENT_UUID,
            tp::WRITE_RESPONSE_UUID,
        ];
        assert!(is_v3_only(&fw609));
        // The Windows log: this unit advertised no name. Its table matches an
        // MLM2XPRO's, but without a name it must stay an MLM2PRO.
        assert_eq!(
            model_from_characteristics(&fw609),
            Some(RapsodoModel::Mlm2Pro)
        );
        assert_eq!(
            model_from_gap_and_characteristics(None, &fw609),
            Some(RapsodoModel::Mlm2Pro)
        );
        // Old firmware (native pair present) stays V2, with or without V3.
        let mut old = fw609.clone();
        old.extend([nb::NATIVE_ACTIVATION_UUID, nb::NATIVE_SESSION_UUID]);
        assert!(!is_v3_only(&old));
        // Third-party-only old firmware stays an MLM2PRO.
        assert_eq!(
            model_from_characteristics(&fw609[4..]),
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
            decide(&pro_only, "MLM2-M2P1", None, RapsodoModel::Mlm2xPro),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name),
            "the only unit in range corrects the running driver"
        );
        assert_eq!(
            decide(
                &pro_only,
                "MLM2-M2P1",
                Some(RapsodoModel::Mlm2Pro),
                RapsodoModel::Mlm2xPro
            ),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name)
        );
        // A remembered MLM2XPRO in front of an MLM2PRO name: an MLM2PRO on
        // either firmware is the MLM2PRO driver's, so the name corrects it.
        assert_eq!(
            decide(
                &pro_only,
                "MLM2-M2P1",
                Some(RapsodoModel::Mlm2xPro),
                RapsodoModel::Mlm2xPro
            ),
            Decision::Switch(RapsodoModel::Mlm2Pro, Reason::Name),
        );

        let xpro_only = sightings(&[("MLM2-M2X1", Some(-70))]);
        assert_eq!(
            decide(&xpro_only, "MLM2-M2X1", None, RapsodoModel::Mlm2xPro),
            Decision::Connect
        );
        assert_eq!(
            decide(
                &xpro_only,
                "MLM2-M2X1",
                Some(RapsodoModel::Mlm2Pro),
                RapsodoModel::Mlm2Pro
            ),
            Decision::Switch(RapsodoModel::Mlm2xPro, Reason::Name)
        );
    }

    #[test]
    fn both_in_range_keeps_the_last_used_and_falls_back_to_signal() {
        let both = sightings(&[("MLM2-M2P1", Some(-60)), ("MLM2-M2X1", Some(-40))]);

        // The last-used model stays, whoever is running.
        assert_eq!(
            decide(
                &both,
                "MLM2-M2X1",
                Some(RapsodoModel::Mlm2Pro),
                RapsodoModel::Mlm2Pro
            ),
            Decision::KeepLastUsed
        );
        assert_eq!(
            decide(
                &both,
                "MLM2-M2P1",
                Some(RapsodoModel::Mlm2Pro),
                RapsodoModel::Mlm2xPro
            ),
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
        // driver uses (mlm/v3/monitor.rs::auto_screen): with both
        // families in range the last-used model stays, whoever runs;
        // without a memory the strongest signal decides.
        let both = sightings(&[("MLM2-M2P1", Some(-60)), ("MLM2-M2X1", Some(-40))]);
        assert_eq!(
            decide(
                &both,
                "MLM2-M2X1",
                Some(RapsodoModel::Mlm2Pro),
                RapsodoModel::Mlm2xPro
            ),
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
