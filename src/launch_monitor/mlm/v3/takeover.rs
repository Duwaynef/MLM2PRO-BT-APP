//! An MLM2PRO on the V3 firmware (`MLM2-M2P...`, FW 6.0.9 and later).
//!
//! The unit dropped the V2 native activation/session characteristics and
//! speaks the V3 API instead, but it is still an MLM2PRO: the MLM2PRO driver
//! keeps it, shows it as MLM2PRO with its Alignment and Shot Replays
//! buttons, and runs the shared V3 engine ([`super`]'s transports, with the
//! MLM2PRO's settings and link cache: [`V3Identity::Mlm2Pro`]) inside
//! itself. Nothing switches the active monitor to the MLM2XPRO driver, and
//! an MLM2PRO on the old firmware never gets here: its V2 characteristics
//! keep it on the legacy path, untouched.
//!
//! The V2 managers find the unit deep inside their connect; they raise a
//! [`V3Takeover`] request, close their link and stop, and the driver
//! (`mlm2pro::monitor::Mlm2ProMonitor`) starts the V3 engine at once — the
//! user's Connect carries on, no second click and no monitor switch.
//!
//! [`V3Identity::Mlm2Pro`]: crate::launch_monitor::mlm::v3::V3Identity::Mlm2Pro

use crate::launch_monitor::mlm::auto;
use crate::settings::RapsodoModel;
use crate::state::SharedContext;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use uuid::Uuid;

/// The status line while the driver moves from the V2 probe to its V3
/// engine: still connecting, never a red NOT CONNECTED in between.
pub const LM_STATUS_V3_FIRMWARE: &str = "CONNECTING: V3 FIRMWARE";

/// A V2 manager found an MLM2PRO on the V3 firmware: the driver takes the
/// request and runs its V3 engine. A request never gets lost: it stays set
/// until taken, and the waiter is woken even if it was not waiting yet.
#[derive(Debug, Default)]
pub struct V3Takeover {
    requested: AtomicBool,
    notify: Notify,
}

impl V3Takeover {
    /// Ask the driver to run its V3 engine.
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// Whether a request waits, without taking it.
    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Take the request, once: `true` when there was one.
    pub fn take(&self) -> bool {
        self.requested.swap(false, Ordering::SeqCst)
    }

    /// Wait until [`Self::request`] or [`Self::wake`] is called.
    pub async fn wait(&self) {
        self.notify.notified().await;
    }

    /// Wake the waiter without a request (the driver is shutting down).
    pub fn wake(&self) {
        self.notify.notify_one();
    }
}

/// A V2 manager found a unit without its own characteristics: is it an
/// MLM2PRO on the V3 firmware ([`auto::is_v3_only`])? Then the takeover is
/// requested (`true`: the caller closes its link and stops; nothing was
/// written to the unit). The unit stays an MLM2PRO: under MLM Auto that
/// is what is remembered, and the active monitor never changes.
pub fn adopt_v3_unit(ctx: &SharedContext, discovered: &[Uuid], takeover: &V3Takeover) -> bool {
    if !auto::is_v3_only(discovered) {
        return false;
    }
    ctx.logger
        .info("This MLM2PRO runs the V3 firmware; the MLM2PRO driver runs its V3 transport");
    request_takeover(ctx, takeover);
    true
}

/// Which engine drives an MLM2PRO the 3rd-party Bluetooth manager opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleEngine {
    /// The 3rd-party BLE protocol (service `daf9b2a4`), exactly as before.
    Legacy,
    /// The shared V3 engine over the unit's V3 Bluetooth service.
    V3,
}

/// The routing decision of the 3rd-party Bluetooth manager, taken right after
/// GATT discovery and before anything is written: the V3 engine only when
/// the table is positive evidence of the V3 firmware ([`auto::is_v3_only`]:
/// the `a1b2c3d4` marker or every required V3 characteristic, and no V2
/// native pair) and the advertised name does not say MLM2XPRO (only a name
/// does; an MLM2XPRO is never taken over by the MLM2PRO driver). Anything
/// else (FW 4.x / 3.x, a partial or unknown table, an XPRO name) is
/// [`BleEngine::Legacy`], unchanged. The text is the one-line reason for the
/// log (no serial).
pub fn choose_ble_engine(name: &str, discovered: &[Uuid]) -> (BleEngine, &'static str) {
    if auto::model_from_name(name) == Some(RapsodoModel::Mlm2xPro) {
        return (BleEngine::Legacy, "the name says MLM2XPRO");
    }
    if auto::is_v3_only(discovered) {
        (
            BleEngine::V3,
            "V3 service present and no V2 native characteristics",
        )
    } else {
        (
            BleEngine::Legacy,
            "no V3 firmware evidence in the GATT table",
        )
    }
}

/// USB mode has no characteristics to read: the V2 USB attempt opened the
/// unit's data channel, heard no V2 session announcement and saw the V3
/// link telemetry instead ([`is_v3_usb_unit`]). Then the takeover is
/// requested exactly as for [`adopt_v3_unit`] (`true`: the caller has
/// closed its connection and stops; nothing else was written to the unit).
pub fn adopt_v3_usb_unit(
    ctx: &SharedContext,
    announced: bool,
    v3_telemetry: bool,
    takeover: &V3Takeover,
) -> bool {
    if !is_v3_usb_unit(announced, v3_telemetry) {
        return false;
    }
    ctx.logger.info(
        "USB: this MLM2PRO runs the V3 firmware; the MLM2PRO driver runs its V3 USB transport",
    );
    request_takeover(ctx, takeover);
    true
}

/// Whether a unit reached over USB runs the V3 firmware: it never announced
/// a V2 session (`EventID 0`) on the open channel, and its device telemetry
/// carried the V3 link block. A V2 unit announces itself at once, and one
/// that only holds an old session sends no V3 telemetry, so both stay on
/// the legacy path.
pub fn is_v3_usb_unit(announced: bool, v3_telemetry: bool) -> bool {
    !announced && v3_telemetry
}

/// Whether a device-telemetry payload (`DeviceParams` / `2020`) carries the
/// link block only the V3 firmware sends: `LinkQuality` with a `Links` list.
pub fn has_v3_link_telemetry(value: &serde_json::Value) -> bool {
    let data = value.get("Data").unwrap_or(value);
    data.get("LinkQuality")
        .and_then(|q| q.get("Links"))
        .is_some_and(serde_json::Value::is_array)
}

/// Remember the model under Auto, keep the banner connecting, and ask the
/// driver to run its V3 engine.
fn request_takeover(ctx: &SharedContext, takeover: &V3Takeover) {
    let settings = ctx.get_settings();
    if settings.monitors.rapsodo_model == RapsodoModel::Auto
        && settings.monitors.rapsodo_detected != Some(RapsodoModel::Mlm2Pro)
    {
        ctx.update_settings(|s| s.monitors.rapsodo_detected = Some(RapsodoModel::Mlm2Pro));
    }
    // Still connecting: the V3 engine takes over this very attempt.
    ctx.set_lm_status(LM_STATUS_V3_FIRMWARE);
    takeover.request();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm::mlm2pro::bluetooth as tp;
    use crate::launch_monitor::mlm::mlm2pro::native_ble as nb;
    use crate::launch_monitor::mlm::v3::filter as v3_filter;
    use crate::launch_monitor::LaunchMonitorKind;

    /// The real FW 6.0.9 MLM2PRO GATT set: V3 0002-0005 and the surviving
    /// third-party characteristics, none of the V2 native ones.
    fn fw_6_0_9() -> Vec<Uuid> {
        [
            v3_filter::REQUIRED.as_slice(),
            &[
                tp::HANDSHAKE_REQUEST_UUID,
                tp::COMMAND_UUID,
                tp::CONFIGURE_UUID,
                tp::EVENTS_UUID,
                tp::HEARTBEAT_UUID,
                tp::MEASUREMENT_UUID,
                tp::WRITE_RESPONSE_UUID,
            ],
        ]
        .concat()
    }

    fn ctx(name: &str) -> (crate::testdirs::TempDirGuard, SharedContext) {
        let dir = crate::testdirs::TempDirGuard::new(name);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        (dir, ctx)
    }

    /// A FW 6.0.9 MLM2PRO stays an MLM2PRO: the takeover is requested, the
    /// active monitor is not switched and no switch is asked for, under
    /// Auto and with the MLM2PRO chosen alike. Auto remembers MLM2PRO.
    #[test]
    fn a_fw_6_0_9_mlm2pro_stays_on_the_mlm2pro_driver() {
        let (_dir, ctx) = ctx("v3-adopt");
        let takeover = V3Takeover::default();
        for model in [RapsodoModel::Auto, RapsodoModel::Mlm2Pro] {
            ctx.update_settings(|s| {
                s.monitors.rapsodo_model = model;
                s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
                s.monitors.rapsodo_detected = None;
            });
            ctx.set_lm_status("CONNECTING: MLM2-M2P1");
            assert!(adopt_v3_unit(&ctx, &fw_6_0_9(), &takeover), "{model:?}");
            assert!(takeover.take(), "the request waits for the driver");
            assert!(!takeover.take(), "taken once");
            let s = ctx.get_settings();
            assert_eq!(s.monitors.active_monitor, LaunchMonitorKind::Mlm2Pro);
            assert_eq!(ctx.read_ui(|ui| ui.auto_switch_request), None, "no switch");
            assert_eq!(
                s.monitors.rapsodo_detected,
                (model == RapsodoModel::Auto).then_some(RapsodoModel::Mlm2Pro)
            );
            // Still connecting: no red NOT CONNECTED in between.
            assert_eq!(
                ctx.read_ui(|ui| ui.lm_status.clone()),
                LM_STATUS_V3_FIRMWARE
            );
        }
    }

    /// An MLM2PRO on the old firmware (the V2 native pair present) is never
    /// adopted: the legacy path stays exactly as it was.
    #[test]
    fn an_old_firmware_mlm2pro_keeps_the_legacy_path() {
        let (_dir, ctx) = ctx("v3-adopt-legacy");
        let takeover = V3Takeover::default();
        let mut old = fw_6_0_9();
        old.extend([nb::NATIVE_ACTIVATION_UUID, nb::NATIVE_SESSION_UUID]);
        assert!(!adopt_v3_unit(&ctx, &old, &takeover));
        assert!(
            !adopt_v3_unit(&ctx, &fw_6_0_9()[3..], &takeover),
            "third-party only"
        );
        assert!(!takeover.take());
        assert_eq!(ctx.get_settings().monitors.rapsodo_detected, None);
    }

    /// The device telemetry a FW 6.0.9 MLM2PRO sends over USB (shape as seen
    /// live, values neutral) carries the V3 link block; V2 telemetry does not.
    #[test]
    fn the_v3_link_block_is_recognised() {
        let v3 = serde_json::json!({
            "EventID": 2006,
            "Data": {
                "BatteryStatus": { "IsCharging": 0, "Level": 4, "Percentage": 97, "evtID": 2020 },
                "LinkQuality": {
                    "Links": [{ "Drops60s": 0, "HeartbeatGapMs": null, "RssiDbm": null,
                                "TransferBps": null, "Transport": "Cable" }],
                    "UpdatedAtMs": 1
                },
            },
        });
        assert!(has_v3_link_telemetry(&v3));
        assert!(has_v3_link_telemetry(&v3["Data"]), "the payload alone");
        let v2 = serde_json::json!({
            "EventID": 2006,
            "Data": { "BatteryStatus": { "Percentage": 80 }, "FwVersion": "4.1.19", "State": 1 },
        });
        assert!(!has_v3_link_telemetry(&v2));
        let odd = serde_json::json!({ "Data": { "LinkQuality": { "Links": 3 } } });
        assert!(!has_v3_link_telemetry(&odd), "no list, no V3 block");
    }

    /// Over USB only a unit that never announced a V2 session and sent V3
    /// telemetry is handed to the V3 engine; a V2 unit (announced) and one
    /// that only holds an old session (no V3 telemetry) keep the legacy path.
    #[test]
    fn only_a_silent_v3_unit_over_usb_is_handed_off() {
        assert!(is_v3_usb_unit(false, true));
        assert!(!is_v3_usb_unit(true, true), "a V2 session was announced");
        assert!(
            !is_v3_usb_unit(false, false),
            "a V2 unit holding an old session"
        );
        assert!(!is_v3_usb_unit(true, false));

        let (_dir, ctx) = ctx("v3-adopt-usb");
        let takeover = V3Takeover::default();
        ctx.update_settings(|s| {
            s.monitors.rapsodo_model = RapsodoModel::Auto;
            s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
            s.monitors.rapsodo_detected = None;
        });
        ctx.set_lm_status("CONNECTED");
        assert!(!adopt_v3_usb_unit(&ctx, true, true, &takeover));
        assert!(!adopt_v3_usb_unit(&ctx, false, false, &takeover));
        assert!(!takeover.is_requested(), "the legacy path stays");
        assert_eq!(ctx.get_settings().monitors.rapsodo_detected, None);

        assert!(adopt_v3_usb_unit(&ctx, false, true, &takeover));
        assert!(takeover.take(), "the request waits for the driver");
        let s = ctx.get_settings();
        assert_eq!(
            s.monitors.active_monitor,
            LaunchMonitorKind::Mlm2Pro,
            "stays an MLM2PRO"
        );
        assert_eq!(s.monitors.rapsodo_detected, Some(RapsodoModel::Mlm2Pro));
        assert_eq!(ctx.read_ui(|ui| ui.auto_switch_request), None, "no switch");
        assert_eq!(
            ctx.read_ui(|ui| ui.lm_status.clone()),
            LM_STATUS_V3_FIRMWARE
        );
    }

    /// FW 4.x MLM2PRO (3rd-party service only, plus the V2 native pair on
    /// 3.x/4.x Wi-Fi units): the legacy engine, whatever the name.
    fn fw_4_x_third_party() -> Vec<Uuid> {
        vec![
            tp::HANDSHAKE_REQUEST_UUID,
            tp::COMMAND_UUID,
            tp::CONFIGURE_UUID,
            tp::EVENTS_UUID,
            tp::HEARTBEAT_UUID,
            tp::MEASUREMENT_UUID,
            tp::WRITE_RESPONSE_UUID,
        ]
    }

    /// Routing pins for the 3rd-party Bluetooth manager. FW 4.x / unknown /
    /// partial tables stay on the legacy path; only a FW 6 table (V3
    /// service, no V2 native pair) goes to the V3 engine, which keeps the
    /// MLM2PRO identity (see the detection pins below).
    #[test]
    fn ble_routing_is_v3_only_on_a_fw6_table() {
        // FW 4.x third-party table: legacy (the old commands are untouched).
        let fw4 = fw_4_x_third_party();
        assert_eq!(choose_ble_engine("MLM2-M2P1", &fw4).0, BleEngine::Legacy);
        // FW 3.x / 4.x with the V2 native pair too: legacy.
        let mut fw4_native = fw4.clone();
        fw4_native.extend([nb::NATIVE_ACTIVATION_UUID, nb::NATIVE_SESSION_UUID]);
        assert_eq!(
            choose_ble_engine("MLM2-M2P1", &fw4_native).0,
            BleEngine::Legacy
        );
        // Even with V3 characteristics next to the native pair: legacy.
        let mut mixed = fw_6_0_9();
        mixed.extend([nb::NATIVE_ACTIVATION_UUID, nb::NATIVE_SESSION_UUID]);
        assert_eq!(choose_ble_engine("MLM2-M2P1", &mixed).0, BleEngine::Legacy);
        // Unknown / empty / partial V3 tables: legacy.
        assert_eq!(choose_ble_engine("MLM2-M2P1", &[]).0, BleEngine::Legacy);
        let partial = &v3_filter::REQUIRED[..v3_filter::REQUIRED.len() - 1];
        assert!(!partial.contains(&v3_filter::MARKER));
        assert_eq!(choose_ble_engine("MLM2-M2P1", partial).0, BleEngine::Legacy);
        let mut partial_plus_tp = fw4.clone();
        partial_plus_tp.extend_from_slice(partial);
        assert_eq!(
            choose_ble_engine("MLM2-M2P1", &partial_plus_tp).0,
            BleEngine::Legacy
        );
        // The FW 6.0.9 table, with or without a name: the V3 engine.
        assert_eq!(choose_ble_engine("MLM2-M2P1", &fw_6_0_9()).0, BleEngine::V3);
        assert_eq!(choose_ble_engine("", &fw_6_0_9()).0, BleEngine::V3);
        // An MLM2XPRO name never goes to the MLM2PRO driver's V3 engine.
        assert_eq!(
            choose_ble_engine("MLM2-M2X1", &fw_6_0_9()).0,
            BleEngine::Legacy
        );
    }

    /// The detection is not touched: a FW 6 MLM2PRO table stays an MLM2PRO
    /// (panel, settings, V3 identity), an MLM2XPRO name stays an MLM2XPRO
    /// whatever its table, FW 4.x stays an MLM2PRO on the legacy path.
    #[test]
    fn detection_of_the_two_units_is_unchanged_over_ble() {
        use crate::launch_monitor::mlm::auto::{
            model_from_gap_and_characteristics, model_from_name,
        };
        use crate::launch_monitor::mlm::v3::V3Identity;
        // FW 6 MLM2PRO: the V3 table says MLM2PRO, its name says MLM2PRO.
        assert_eq!(
            model_from_gap_and_characteristics(None, &fw_6_0_9()),
            Some(RapsodoModel::Mlm2Pro)
        );
        assert_eq!(model_from_name("MLM2-M2P1"), Some(RapsodoModel::Mlm2Pro));
        // MLM2XPRO over BLE: the name (advertised or GAP) says MLM2XPRO
        // even with the very same table.
        assert_eq!(model_from_name("MLM2-M2X1"), Some(RapsodoModel::Mlm2xPro));
        assert_eq!(
            model_from_gap_and_characteristics(Some("MLM2-M2X1"), &fw_6_0_9()),
            Some(RapsodoModel::Mlm2xPro)
        );
        // FW 4.x MLM2PRO.
        assert_eq!(
            model_from_gap_and_characteristics(None, &fw_4_x_third_party()),
            Some(RapsodoModel::Mlm2Pro)
        );
        // The engine started for a taken-over unit is the MLM2PRO identity
        // (its settings, panel and log brand), never the MLM2XPRO's.
        assert_ne!(V3Identity::Mlm2Pro, V3Identity::Mlm2xPro);
        assert!(V3Identity::Mlm2Pro.brand("MLM2XPRO: x").contains("MLM2PRO"));
        assert!(V3Identity::Mlm2xPro
            .brand("MLM2XPRO: x")
            .contains("MLM2XPRO"));
    }

    #[tokio::test]
    async fn a_request_before_the_wait_is_not_lost() {
        let takeover = V3Takeover::default();
        takeover.request();
        tokio::time::timeout(std::time::Duration::from_secs(1), takeover.wait())
            .await
            .expect("the stored wake-up");
        assert!(takeover.take());
    }
}
