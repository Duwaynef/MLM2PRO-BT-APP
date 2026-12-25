use super::*;
use crate::launch_monitor::{MonitorCommand, MonitorHandle, MonitorRegistry};
use crate::open_connect::OpenConnectApiMessage;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

struct Fixture {
    dir: PathBuf,
    /// Keeps the temp folder alive; its own Drop removes it.
    #[allow(dead_code)]
    temp_keep: crate::testdirs::TempDirGuard,
    ctx: SharedContext,
    monitor: MonitorHandle,
    commands: UnboundedReceiver<BackendCommand>,
    events: UnboundedReceiver<MonitorEvent>,
}

impl Fixture {
    fn new(tag: &str, mode: ConnectionMode) -> Self {
        let temp_keep = crate::testdirs::TempDirGuard::new(&format!("monitor-{tag}"));
        let dir = temp_keep.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (cmd_tx, mut commands) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = mode;
            s.launch_monitor.auto_start_launch_monitor = false;
        });
        while commands.try_recv().is_ok() {}
        let (event_tx, events) = mpsc::unbounded_channel();
        let services = MonitorServices {
            ctx: ctx.clone(),
            event_tx,
        };
        let monitor = MonitorRegistry::with_defaults()
            .create(LaunchMonitorKind::Mlm2Pro, services)
            .expect("registered");
        Self {
            dir,
            temp_keep,
            ctx,
            monitor,
            commands,
            events,
        }
    }

    fn driver(&self) -> &Mlm2ProMonitor {
        self.monitor.downcast_ref().expect("concrete driver")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn recv<T>(rx: &mut UnboundedReceiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out")
        .expect("channel open")
}

#[tokio::test]
async fn manager_shots_become_events_and_other_commands_reach_the_backend() {
    let mut f = Fixture::new("shots", ConnectionMode::ThirdPartyBle);
    let manager_ctx = f.driver().manager_ctx.clone();

    manager_ctx.send(BackendCommand::SendShot(Box::new(
        OpenConnectApiMessage::random_test_shot(42, false),
    )));
    manager_ctx.send(BackendCommand::StartPutting);

    match recv(&mut f.events).await {
        MonitorEvent::Shot(msg) => assert_eq!(msg.shot_number, 42),
        other => panic!("unexpected event {other:?}"),
    }
    let forwarded = recv(&mut f.commands).await;
    assert!(
        matches!(forwarded, BackendCommand::StartPutting),
        "{forwarded:?}"
    );
    assert!(
        f.commands.try_recv().is_err(),
        "the shot must not arrive twice"
    );
}

/// The emitter turns what the V2 managers wrote into the driver's
/// reports: the ball wait (never a ball state on FW 4.x, so the ball key
/// stays out) and a status change, once per change. The V3 engine reports
/// for itself: while it drives, the emitter stays out.
#[tokio::test]
async fn the_emitter_reports_the_v2_readiness() {
    use crate::launch_monitor::{simulator_fields, StatusFields};
    let mut f = Fixture::new("readiness", ConnectionMode::NativeWifi);
    // An owned clone: the driver does not borrow the fixture, so its event
    // channel stays reachable.
    let driver = f.driver().clone();
    // Nothing connected: the first report says so, once.
    driver.publish_readiness();
    match recv(&mut f.events).await {
        MonitorEvent::StatusChanged(status) => assert!(!status.armed),
        other => panic!("expected StatusChanged, got {other:?}"),
    }
    driver.publish_readiness();
    assert!(f.events.try_recv().is_err(), "nothing repeats");

    // 2007: armed and ready; the ball key stays out in both modes.
    f.ctx.set_native_armed(true);
    f.ctx.set_native_processing(false);
    driver.publish_readiness();
    match recv(&mut f.events).await {
        MonitorEvent::StatusChanged(status) => assert!(status.armed),
        other => panic!("expected StatusChanged, got {other:?}"),
    }
    let wait = f.ctx.snapshot().ball_wait;
    assert!(wait.waiting());
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyAndBall),
        (true, None)
    );
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyOnly),
        (true, None)
    );
    assert!(
        f.ctx.readiness_reported(),
        "the report opens the status gate"
    );

    // 9043: the shot processes; not ready.
    f.ctx.set_native_armed(false);
    f.ctx.set_native_processing(true);
    driver.publish_readiness();
    match recv(&mut f.events).await {
        MonitorEvent::StatusChanged(status) => assert!(!status.armed),
        other => panic!("expected StatusChanged, got {other:?}"),
    }
    let wait = f.ctx.snapshot().ball_wait;
    assert!(!wait.waiting());
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyAndBall),
        (false, None)
    );

    // The V3 engine drives: the emitter stays out entirely.
    driver.v3_active.store(true, Ordering::SeqCst);
    f.ctx.set_native_armed(true);
    f.ctx.set_native_processing(false);
    driver.publish_readiness();
    assert!(f.events.try_recv().is_err(), "V3 reports its own");
    assert!(
        f.ctx.snapshot().ball_wait.processing,
        "the V2 state stays untouched"
    );
}

/// The BLE mode reports from the manager's arm and shot atoms, following the
/// events of the 2026-12-16 run: `5/0` arm confirmed + `2` ready, `0` shot +
/// `1` processing, `2` ready again. The ball key stays out.
#[tokio::test]
async fn the_emitter_reports_the_ble_readiness() {
    use crate::launch_monitor::{simulator_fields, StatusFields};
    let mut f = Fixture::new("readiness-ble", ConnectionMode::ThirdPartyBle);
    let driver = f.driver().clone();
    // 5/0 + 2: armed, ready for the next shot.
    driver.bluetooth.set_link_state_for_test(true, false);
    driver.publish_readiness();
    match recv(&mut f.events).await {
        MonitorEvent::StatusChanged(status) => assert!(status.armed),
        other => panic!("expected StatusChanged, got {other:?}"),
    }
    let wait = f.ctx.snapshot().ball_wait;
    assert!(wait.waiting());
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyAndBall),
        (true, None)
    );
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyOnly),
        (true, None)
    );

    // 0 + 1: the shot processes; not ready.
    driver.bluetooth.set_link_state_for_test(true, true);
    driver.publish_readiness();
    let wait = f.ctx.snapshot().ball_wait;
    assert!(!wait.waiting());
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyAndBall),
        (false, None)
    );

    // 2 again: ready for the next shot.
    driver.bluetooth.set_link_state_for_test(true, false);
    driver.publish_readiness();
    let wait = f.ctx.snapshot().ball_wait;
    assert!(wait.waiting());
    assert_eq!(
        simulator_fields(&wait, StatusFields::ReadyAndBall),
        (true, None)
    );
}

#[tokio::test]
async fn capabilities_gate_commands_by_mode() {
    let ble = Fixture::new("caps-ble", ConnectionMode::ThirdPartyBle);
    assert!(!ble.monitor.capabilities().live_video);
    assert!(ble.monitor.live_video().is_none());
    for cmd in [
        MonitorCommand::StartCameraStream { camera_id: 0 },
        MonitorCommand::Extension(MonitorExtension::new("not for the MLM2PRO")),
    ] {
        assert!(ble.monitor.execute(cmd.clone()).is_err(), "{cmd:?}");
    }
    for cmd in [
        MonitorCommand::StopAllCameraStreams,
        MonitorCommand::ScanWifiNetworks,
        Mlm2ProCommand::TestWebApi.into(),
    ] {
        assert!(ble.monitor.execute(cmd.clone()).is_ok(), "{cmd:?}");
    }

    let wifi = Fixture::new("caps-wifi", ConnectionMode::NativeWifi);
    assert_eq!(wifi.monitor.live_video().unwrap().cameras().len(), 2);
    assert!(wifi
        .monitor
        .execute(MonitorCommand::ScanWifiNetworks)
        .is_ok());
    assert!(wifi.monitor.shot_clips().is_none(), "no device address yet");
    wifi.ctx.set_native_wifi_ip("192.0.2.44");
    assert!(wifi.monitor.shot_clips().is_some());

    // USB carries the same data-plane features, minus Wi-Fi provisioning.
    let usb = Fixture::new("caps-usb", ConnectionMode::Usb);
    assert!(!usb.monitor.capabilities().wifi_provisioning);
    assert!(usb.monitor.capabilities().live_video);
    assert!(usb.monitor.capabilities().alignment);
    assert_eq!(usb.monitor.live_video().unwrap().cameras().len(), 2);
    assert!(usb.monitor.shot_clips().is_none(), "no device address yet");
    usb.ctx.set_native_wifi_ip("192.168.36.1");
    assert!(usb.monitor.shot_clips().is_some());
}

#[tokio::test]
async fn arm_intents_respect_the_alignment_hold() {
    let f = Fixture::new("arm", ConnectionMode::NativeWifi);
    f.ctx.begin_alignment_hold();
    f.ctx.mark_user_disarmed();
    assert_eq!(
        f.ctx.snapshot().lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT
    );

    f.monitor.arm(ArmIntent::Simulator).await;
    assert!(f.ctx.awaiting_alignment());
    assert_eq!(
        f.ctx.snapshot().lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT,
        "a simulator ARM keeps the hold and its status"
    );

    f.ctx.mark_user_disarmed();
    f.monitor.arm(ArmIntent::AlignmentPreview).await;
    assert!(f.ctx.awaiting_alignment());
    assert!(!f.ctx.snapshot().mlm2pro().user_disarmed);
    assert_eq!(
        f.ctx.snapshot().lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT,
        "a preview ARM keeps the hold and its status"
    );

    // Bookkeeping happens at once, even if the device I/O is delayed.
    f.ctx.mark_user_disarmed();
    let io = f.monitor.arm(ArmIntent::User);
    assert!(!f.ctx.awaiting_alignment());
    assert!(!f.ctx.snapshot().mlm2pro().user_disarmed);
    // The user ARM ended the hold: the status must stop saying ALIGN
    // YOUR MLM2PRO here, because Start Session later finds no hold to
    // take and would never rewrite it.
    assert_eq!(
        f.ctx.snapshot().lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_CONNECTED
    );
    drop(io);

    drop(f.monitor.disarm());
    assert!(f.ctx.snapshot().mlm2pro().user_disarmed);
}

/// The ARM-unconfirmed warning clears on a disarm the user asked for and on
/// a disconnect: both end the sequence that raised it.
#[tokio::test]
async fn disarm_and_disconnect_clear_the_arm_unconfirmed_warning() {
    let f = Fixture::new("arm-warn", ConnectionMode::NativeWifi);

    f.ctx.set_arm_unconfirmed(true);
    assert!(f.ctx.snapshot().arm_unconfirmed);
    drop(f.monitor.disarm());
    assert!(
        !f.ctx.snapshot().arm_unconfirmed,
        "a disarm ends the warning"
    );

    f.ctx.set_native_rhost_connected(true);
    f.ctx.set_arm_unconfirmed(true);
    f.ctx.set_native_rhost_connected(false);
    assert!(
        !f.ctx.snapshot().arm_unconfirmed,
        "a disconnect ends it too"
    );
}

#[tokio::test]
async fn settings_change_disconnects_before_switching_mode() {
    let f = Fixture::new("switch", ConnectionMode::ThirdPartyBle);
    f.ctx
        .update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi);
    assert!(
        !f.monitor.capabilities().live_video,
        "the old mode stays active until it was disconnected"
    );
    f.monitor.settings_changed().await;
    assert!(f.monitor.capabilities().live_video);
    assert_eq!(f.monitor.status().link, MonitorLinkState::Disconnected);
}

/// USB is a data-plane mode like Native Wi-Fi: switching to it tears the
/// previous mode down and brings the full feature set up.
#[tokio::test]
async fn switching_to_usb_mode_rebuilds_the_session() {
    let f = Fixture::new("switch-usb", ConnectionMode::ThirdPartyBle);
    f.ctx
        .update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::Usb);
    assert!(
        !f.monitor.capabilities().live_video,
        "the old mode stays active until it was disconnected"
    );
    f.monitor.settings_changed().await;
    assert!(f.monitor.capabilities().live_video);
    assert!(!f.monitor.capabilities().wifi_provisioning);
    assert_eq!(f.monitor.status().link, MonitorLinkState::Disconnected);
    assert_eq!(f.monitor.status().text, "DISCONNECTED");
}

/// A mode switch must not overtake a user disconnect that is still running.
#[tokio::test]
async fn mode_switch_waits_for_a_running_teardown() {
    let f = Fixture::new("teardown", ConnectionMode::NativeWifi);
    let running = f.driver().teardown.clone().lock_owned().await;
    f.ctx
        .update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle);
    let mut switch = f.monitor.settings_changed();
    tokio::time::timeout(Duration::from_millis(100), &mut switch)
        .await
        .expect_err("still waiting");
    assert!(f.monitor.capabilities().live_video, "old mode until then");
    drop(running);
    switch.await;
    assert!(!f.monitor.capabilities().live_video);
}

#[tokio::test]
async fn wifi_mode_switch_rebuilds_the_native_session() {
    let f = Fixture::new("wifi-mode", ConnectionMode::NativeWifi);
    f.ctx.set_lm_status("CONNECTED, READY");
    f.ctx.update_settings(|s| {
        s.monitors.mlm2pro.native_wifi.wifi_mode = WifiMode::DirectAp;
    });
    f.monitor.settings_changed().await;
    assert_eq!(
        f.monitor.status().text,
        "DISCONNECTED",
        "the unit has to be asked again which network it joins"
    );

    // A save that changes nothing leaves the link alone.
    f.ctx.set_lm_status("CONNECTED, READY");
    f.monitor.settings_changed().await;
    assert_eq!(f.monitor.status().text, "CONNECTED, READY");
}

#[tokio::test]
async fn status_reports_the_link_per_mode() {
    let ble = Fixture::new("status-ble", ConnectionMode::ThirdPartyBle);
    for (text, link) in [
        ("NOT CONNECTED", MonitorLinkState::Disconnected),
        ("DISCONNECTED", MonitorLinkState::Disconnected),
        ("LOOKING FOR DEVICES", MonitorLinkState::Connecting),
        (
            "SEARCHING, 3RD PARTY TOKEN MAY HAVE EXPIRED",
            MonitorLinkState::Connecting,
        ),
        ("CONNECTING: MLM2-X", MonitorLinkState::Connecting),
        ("SETTING UP CONNECTION", MonitorLinkState::Connecting),
        ("SENDING WI-FI DETAILS...", MonitorLinkState::Connecting),
        ("JOINING WI-FI...", MonitorLinkState::Connecting),
        ("CONNECTING OVER WI-FI...", MonitorLinkState::Connecting),
        (
            "DIRECT CONNECT: STARTING HOTSPOT...",
            MonitorLinkState::Connecting,
        ),
        (
            "DIRECT CONNECT: JOINING HOTSPOT...",
            MonitorLinkState::Connecting,
        ),
        (
            "DIRECT CONNECT: PLEASE JOIN THE HOTSPOT",
            MonitorLinkState::Disconnected,
        ),
        (
            "CONNECT TO YOUR MLM2PRO ONCE FIRST",
            MonitorLinkState::Disconnected,
        ),
        (
            "CONNECTION FAILED, RETRYING",
            MonitorLinkState::Disconnected,
        ),
        (
            "3RD PARTY TOKEN EXPIRED, REFRESH IN RAPSODO APP",
            MonitorLinkState::Disconnected,
        ),
        (
            "UNPLUG THE USB CABLE TO USE BLUETOOTH",
            MonitorLinkState::Disconnected,
        ),
        ("CONNECTED, READY", MonitorLinkState::Connected),
    ] {
        ble.ctx.set_lm_status(text);
        let status = ble.monitor.status();
        assert_eq!(status.link, link, "{text}");
        assert_eq!(status.text, text);
        assert!(!status.armed);
    }

    let wifi = Fixture::new("status-wifi", ConnectionMode::NativeWifi);
    wifi.ctx.set_lm_status("CONNECTED, READY");
    wifi.ctx.set_native_rhost_connected(true);
    wifi.ctx.set_native_armed(true);
    let status = wifi.monitor.status();
    assert_eq!(status.link, MonitorLinkState::Connected);
    assert!(status.armed);

    // USB rides the same data plane: the link follows the RDC connection.
    let usb = Fixture::new("status-usb", ConnectionMode::Usb);
    for (text, link) in [
        ("DISCONNECTED", MonitorLinkState::Disconnected),
        ("USB NOT DETECTED", MonitorLinkState::Disconnected),
        ("LOOKING FOR USB DEVICE", MonitorLinkState::Connecting),
        ("USB CONNECTION FAILED", MonitorLinkState::Disconnected),
    ] {
        usb.ctx.set_native_rhost_connected(false);
        usb.ctx.set_lm_status(text);
        assert_eq!(usb.monitor.status().link, link, "{text}");
    }
    usb.ctx.set_lm_status("CONNECTED, READY");
    usb.ctx.set_native_rhost_connected(true);
    usb.ctx.set_native_armed(true);
    let status = usb.monitor.status();
    assert_eq!(status.link, MonitorLinkState::Connected);
    assert!(status.armed);
}

/// The GUI can draw before the backend has created the driver, so the context
/// must know the capabilities from the start.
#[tokio::test]
async fn capabilities_are_known_before_the_driver_exists() {
    for (tag, mode) in [
        ("caps-ble", ConnectionMode::ThirdPartyBle),
        ("caps-wifi", ConnectionMode::NativeWifi),
    ] {
        let f = Fixture::new(tag, mode);
        let (tx, _rx) = mpsc::unbounded_channel();
        let restarted = SharedContext::new_in_dir(f.dir.clone(), tx);
        assert!(restarted.monitor_status().is_none(), "no driver yet");
        let seeded = restarted.snapshot().monitor_capabilities;
        assert_eq!(seeded, *f.monitor.capabilities());
        assert!(seeded.wifi_provisioning);
    }
}

#[tokio::test]
async fn a_monitor_that_was_shut_down_never_connects_again() {
    for mode in [
        ConnectionMode::ThirdPartyBle,
        ConnectionMode::NativeWifi,
        ConnectionMode::Usb,
    ] {
        let f = Fixture::new("retired", mode);
        tokio::time::timeout(Duration::from_secs(10), f.monitor.shutdown())
            .await
            .expect("nothing to wait for");
        // The reconnect loop would run again with these settings.
        f.ctx
            .update_settings(|s| s.launch_monitor.auto_start_launch_monitor = true);
        f.ctx.set_lm_status("SOMEONE ELSE");
        f.monitor.connect().await;
        assert_eq!(f.ctx.snapshot().lm_status, "SOMEONE ELSE", "{mode:?}");
    }
}

/// Auto-Connect is for links that get lost. After Disconnect the unit is left
/// alone until Connect, also if the user changes the mode meanwhile.
#[tokio::test]
async fn a_user_disconnect_outlives_a_mode_switch_until_connect() {
    use ConnectionMode::{NativeWifi, ThirdPartyBle};
    for (from, to) in [(ThirdPartyBle, NativeWifi), (NativeWifi, ThirdPartyBle)] {
        let f = Fixture::new("stay", from);
        let driver = f.driver();
        let suppressed = || {
            [
                !driver.bluetooth.may_auto_connect(true),
                driver.native_wifi.is_user_disconnected(),
            ]
        };
        f.monitor.disconnect().await;
        assert_eq!(f.monitor.status().text, "DISCONNECTED");
        assert_eq!(suppressed(), [from == ThirdPartyBle, from == NativeWifi]);

        f.ctx.update_settings(|s| {
            s.launch_monitor.auto_start_launch_monitor = true;
            s.monitors.mlm2pro.connection_mode = to;
        });
        f.monitor.settings_changed().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(f.monitor.status().text, "DISCONNECTED", "{from:?}");
        assert_eq!(suppressed(), [true, true]);

        // Bookkeeping only: nobody runs the connection attempt.
        drop(f.monitor.connect());
        assert!(!driver.user_disconnected.load(Ordering::SeqCst));
    }
}

/// The session sync only goes when the ball or the hand changed since the
/// last one sent for this session; the first one always goes, and a new
/// session is told everything again.
#[test]
fn session_sync_gate_only_sends_changed_ball_or_hand() {
    use crate::launch_monitor::mlm2pro::settings::BallType;
    let mut gate = SessionSyncGate::default();
    let ball = BallType::default();

    // The first sync of a session always goes.
    assert!(gate.should_sync(ball, "RH"));
    // An unrelated settings change does not.
    assert!(!gate.should_sync(ball, "RH"));
    // A ball change goes exactly once.
    assert!(gate.should_sync(BallType::Premium, "RH"));
    assert!(!gate.should_sync(BallType::Premium, "RH"));
    // A hand change goes once.
    assert!(gate.should_sync(BallType::Premium, "LH"));
    assert!(!gate.should_sync(BallType::Premium, "LH"));

    // What went out by another route counts as sent.
    gate.record(BallType::Premium, "LH");
    assert!(!gate.should_sync(BallType::Premium, "LH"));

    // A new session is told everything again.
    gate.reset();
    assert!(gate.should_sync(BallType::Premium, "LH"));
}

/// Without a Disconnect before it, the switch itself suppresses nothing.
#[tokio::test]
async fn a_mode_switch_leaves_auto_connect_working() {
    let f = Fixture::new("resume", ConnectionMode::ThirdPartyBle);
    for mode in [
        ConnectionMode::NativeWifi,
        ConnectionMode::Usb,
        ConnectionMode::ThirdPartyBle,
    ] {
        f.ctx
            .update_settings(|s| s.monitors.mlm2pro.connection_mode = mode);
        f.monitor.settings_changed().await;
        assert!(f.driver().bluetooth.may_auto_connect(true));
        assert!(!f.driver().native_wifi.is_user_disconnected());
    }
}

/// An MLM2PRO on the V3 firmware (FW 6.0.9) stays an MLM2PRO: the takeover
/// runs the V3 engine inside this driver, so the active monitor, its name
/// and its capabilities — Alignment and Shot Replays included — stay the
/// MLM2PRO's, and the status is the engine's. Without a request (an
/// old-firmware unit) nothing changes; a mode change stands the engine down.
#[tokio::test]
async fn a_fw_6_0_9_mlm2pro_runs_on_the_v3_engine_and_stays_an_mlm2pro() {
    let f = Fixture::new("v3-takeover", ConnectionMode::NativeWifi);
    let driver = f.driver();
    // The user's Disconnect keeps the engine from scanning in this test.
    driver.user_disconnected.store(true, Ordering::SeqCst);
    f.ctx.set_lm_status("NATIVE STATUS");

    // An old-firmware unit raises no request: the legacy path stays.
    driver.take_v3_request();
    assert!(!driver.v3_active());
    assert_eq!(f.monitor.status().text, "NATIVE STATUS");

    driver.v3_takeover.request();
    driver.take_v3_request();
    assert!(driver.v3_active());
    assert_eq!(
        f.monitor.kind(),
        LaunchMonitorKind::Mlm2Pro,
        "never MLM2XPRO"
    );
    let caps = f.monitor.capabilities();
    assert!(caps.alignment, "the Alignment button stays");
    assert!(caps.shot_video_download, "Shot Replays stay");
    assert_eq!(
        f.monitor.status(),
        driver.v3.status(),
        "the engine's status"
    );
    // Wi-Fi: the engine's LAN session carries both cameras.
    assert_eq!(
        f.monitor
            .live_video()
            .expect("camera streams over V3 Wi-Fi")
            .cameras()
            .len(),
        2
    );
    assert!(
        f.monitor.shot_clips().is_none(),
        "the engine downloads its own clips"
    );
    // A second request changes nothing.
    driver.v3_takeover.request();
    driver.take_v3_request();
    assert!(driver.v3_active());

    // A mode change stands the engine down; the next connect probes anew.
    f.ctx
        .update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle);
    f.monitor.settings_changed().await;
    assert!(!driver.v3_active());
}

/// Alignment on a V3-firmware MLM2PRO: over Wi-Fi or USB the Alignment
/// window's preview arm and its camera requests go to the V3 engine (the
/// preview arm never ends the alignment hold; the user's ARM does), while
/// over Bluetooth there is no live video and the preview arm is a no-op.
#[tokio::test]
async fn alignment_on_a_v3_mlm2pro_routes_to_the_v3_engine() {
    for mode in [ConnectionMode::NativeWifi, ConnectionMode::Usb] {
        let f = Fixture::new("v3-align", mode);
        let driver = f.driver();
        driver.user_disconnected.store(true, Ordering::SeqCst);
        driver.v3_takeover.request();
        driver.take_v3_request();
        assert!(driver.v3_active());
        let shared = driver.v3.shared();
        assert!(!shared.desired().armed);

        f.ctx.begin_alignment_hold();
        f.ctx.mark_user_disarmed();
        f.monitor.arm(ArmIntent::AlignmentPreview).await;
        assert!(
            !shared.desired().armed,
            "{mode:?}: on V3 the preview arm never arms the unit"
        );
        assert!(
            f.ctx.snapshot().awaiting_alignment(),
            "the preview keeps the hold"
        );
        assert!(!f.ctx.snapshot().mlm2pro().user_disarmed);

        // Camera requests go through the engine's live video source.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        shared.set_commands(Some(tx));
        f.monitor
            .execute(MonitorCommand::StartCameraStream {
                camera_id: CAMERA_GS,
            })
            .expect("live video over V3")
            .await;
        let mut seen = Vec::new();
        while let Ok(command) = rx.try_recv() {
            if let crate::launch_monitor::mlm::v3::link::LinkCommand::Camera { start, camera_id } =
                command
            {
                seen.push((start, camera_id));
            }
        }
        assert_eq!(seen, [(true, CAMERA_GS)], "{mode:?}");
        shared.set_commands(None);

        // The user's ARM ends the hold.
        f.monitor.arm(ArmIntent::User).await;
        assert!(!f.ctx.snapshot().awaiting_alignment());
    }

    let f = Fixture::new("v3-align-ble", ConnectionMode::ThirdPartyBle);
    let driver = f.driver();
    driver.user_disconnected.store(true, Ordering::SeqCst);
    driver.v3_takeover.request();
    driver.take_v3_request();
    assert!(
        f.monitor.live_video().is_none(),
        "Bluetooth carries no video"
    );
    f.monitor.arm(ArmIntent::AlignmentPreview).await;
    assert!(
        !driver.v3.shared().desired().armed,
        "no preview arm over Bluetooth"
    );
}

/// USB mode: a FW 6.0.9 MLM2PRO found on the cable (the V2 attempt saw V3
/// telemetry and no V2 session) runs on the V3 engine's USB transport inside
/// this driver: still the MLM2PRO, the V2 managers idle, every command the
/// engine's, and Disconnect goes to the engine. An old unit raises nothing.
#[tokio::test]
async fn a_fw_6_0_9_mlm2pro_over_usb_runs_on_the_v3_usb_transport() {
    use crate::launch_monitor::mlm::v3::{adopt_v3_usb_unit, V3Identity};
    let f = Fixture::new("v3-takeover-usb", ConnectionMode::Usb);
    let driver = f.driver();
    driver.user_disconnected.store(true, Ordering::SeqCst);

    // An old-firmware unit (a V2 session announced) keeps the legacy path.
    assert!(!adopt_v3_usb_unit(&f.ctx, true, true, &driver.v3_takeover));
    driver.take_v3_request();
    assert!(!driver.v3_active());
    assert_eq!(f.monitor.capabilities().transports, &[TransportKind::Usb]);

    assert!(adopt_v3_usb_unit(&f.ctx, false, true, &driver.v3_takeover));
    driver.take_v3_request();
    assert!(driver.v3_active());
    assert_eq!(
        f.monitor.kind(),
        LaunchMonitorKind::Mlm2Pro,
        "never MLM2XPRO"
    );
    assert_eq!(
        V3Identity::Mlm2Pro.mode(&f.ctx.get_settings()),
        crate::launch_monitor::mlm::v3::mode::ConnectionMode::Usb,
        "the engine runs its USB transport"
    );
    assert!(
        driver.native_wifi.is_user_disconnected(),
        "the V2 USB loop idles"
    );
    assert!(
        f.monitor.capabilities().alignment,
        "the Alignment button stays"
    );
    assert_eq!(
        f.monitor.status(),
        driver.v3.status(),
        "the engine's status"
    );

    // Disconnect goes to the engine and leaves it in charge.
    f.monitor.disconnect().await;
    assert!(driver.v3_active());
    assert!(driver.user_disconnected.load(Ordering::SeqCst));

    // Back to Bluetooth: the engine stands down.
    f.ctx
        .update_settings(|s| s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle);
    f.monitor.settings_changed().await;
    assert!(!driver.v3_active());
}

/// The token check reports in a toast and the log; the connection status
/// banner stays what the link made it.
#[tokio::test]
async fn the_token_check_leaves_the_connection_status_alone() {
    let ble = Fixture::new("token-status", ConnectionMode::ThirdPartyBle);
    ble.ctx.set_lm_status("CONNECTED, READY");
    // No user id yet: the check ends at once, with a toast.
    let check = ble
        .monitor
        .execute(Mlm2ProCommand::TestWebApi.into())
        .expect("the token check is a driver command");
    check.await;
    let state = ble.ctx.snapshot();
    assert_eq!(state.lm_status, "CONNECTED, READY");
    let toast = state.snackbar.map(|(text, _, _)| text).unwrap_or_default();
    assert!(toast.contains("once first"), "{toast}");
}

/// FW 4.x safety: a unit that is not on the V3 engine refuses the ball
/// position video's camera command (the impact camera needs the unit
/// disarmed there; armed it answers error 9034), and nothing of the V3
/// popup state is ever set for it.
#[tokio::test]
async fn fw4_never_takes_the_ball_view_camera_or_the_v3_popup_state() {
    use crate::launch_monitor::MonitorExtension;
    for mode in [ConnectionMode::NativeWifi, ConnectionMode::ThirdPartyBle] {
        let f = Fixture::new("fw4-ball-view", mode);
        f.ctx.set_native_armed(true);
        for start in [true, false] {
            let ext = MonitorExtension::new(Mlm2ProCommand::BallViewCamera { start });
            assert!(
                f.monitor.extension_command(ext).is_err(),
                "{mode:?}: FW 4.x must refuse the ball view camera"
            );
        }
        let state = f.ctx.snapshot();
        assert!(!state.mlm2pro().v3_lan_connected, "{mode:?}");
        assert!(!state.mlm2pro().v3_popup_blocked, "{mode:?}");
    }
}
