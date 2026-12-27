use crate::launch_monitor::mlm2pro::{fw4_ball_wait, Mlm2ProContext, Mlm2ProView};
use crate::launch_monitor::{simulator_fields, StatusFields};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::launch_monitor::mlm2pro::bootstrap::LinkProfile;
use crate::launch_monitor::mlm2pro::native_format::{base64_decode, base64_encode};
use crate::launch_monitor::ChargeState;
use crate::measurement::{map_gspro_club_to_mlm, round1, MS_TO_MPH, M_TO_YD};
use crate::state::{BackendCommand, SharedContext};

use super::camera::{camera_slot, camera_start_plan, CameraStartPlan, CameraState};
use super::chain::{
    apply_cancel_rearm, apply_device_state, apply_mlm_command_failed, apply_power_off_event,
    apply_session_started, apply_sleep_event, arm_disposition, arm_retry_decision,
    can_fire_queued_arm, command_failed_effect, handshake_repair_target, push_wakeup_if_asleep,
    rf1d_auto_rearm, session_sync_ready, stage_timeout, ArmDisposition, ChainStage,
    CommandFailedEffect, HandshakePhase, RdcChain,
};
use super::envelope::{
    comm_seed_from_b64, open_inbound_envelope, rdc_static_comm_seed, scramble_rdc_payload,
    select_chain_seed, unscramble_rdc_payload, RDC_COMM_SEED_LEN, RDC_TS_FORMAT,
};
use super::protocol::{
    build_api_authenticate_packet, build_club_info_packet, build_command_packet,
    build_disconnect_device_packet, build_session_info_packet, build_time_payload,
    classify_event_name, classify_rdc_event, cmd_api_authenticate, cmd_arm_device,
    cmd_disarm_device, cmd_session_info, comm_seed_of, comm_seed_partner_body, event_id_of,
    event_name_of, non_empty, normalize_ball_type, redact_sensitive_str, rejected_command_is_arm,
    response_status_of, ApiEventKind, RdcEvent, SessionInfoParams, ARM_ACK_WINDOW,
    ARM_MAX_ATTEMPTS, ARM_RETRY_PAUSE, CMD_DISCONNECT_DEVICE, CMD_END_SESSION, CMD_GET_COMM_KEY,
    CMD_NAME_API_AUTHENTICATE, CMD_NAME_ARM_DEVICE, CMD_NAME_DISARM_DEVICE,
    CMD_NAME_DISCONNECT_DEVICE, CMD_NAME_END_SESSION, CMD_NAME_GET_COMM_KEY, CMD_NAME_SESSION_INFO,
    CMD_NAME_SET_GOLF_CLUB_TYPE, CMD_NAME_START_SESSION, CMD_NAME_SYNC_SYSTEM_TIME,
    CMD_SET_GOLF_CLUB_TYPE, CMD_START_SESSION, CMD_SYNC_SYSTEM_TIME, CMD_WAKEUP_DEVICE,
    DEFAULT_BAROMETER_HPA, DEFAULT_TEMPERATURE_C, DISARM_TEARDOWN_WAIT, DISCONNECT_FLUSH_DELAY,
    END_SESSION_MAX_ATTEMPTS, END_SESSION_RETRY_PAUSE, END_SESSION_WAIT_PER_ATTEMPT,
    EVT_DEVICE_ARMED, EVT_DEVICE_DISARMED, EVT_DEVICE_PARAMS, EVT_GET_COMM_KEY_RESULT,
    EVT_MLM_COMMAND_FAILED, EVT_READY, EVT_SESSION_STARTED, EVT_TELEMETRY, HANDSHAKE_SETTLE_DELAY,
    HANDSHAKE_TIMEOUT, RDC_SENTINEL_CONNECT, RDC_SENTINEL_DISCONNECT, RDC_ZMQ_PORT,
};
use super::shots::{
    build_rdc_open_connect_shot, compute_smash_factor, is_valid_rdc_shot, rdc_payload_of,
    synthesize_trace_t, RdcClubData, RdcDrySwing, RdcShotParameters, CLUB_MERGE_WAIT,
    SPLIT_CLUB_WAIT,
};
use super::teardown::{
    compute_teardown_steps, end_session_followup, is_session_end_ack_event, is_teardown_ack_event,
    EndSessionFollowup, TeardownStep,
};
use super::telemetry::{
    read_charging, read_snapshot, record_telemetry_change, summarise, TelemetryChange,
    TelemetrySnapshot,
};
use super::RdcZmqClient;

fn test_client() -> (
    crate::testdirs::TempDirGuard,
    RdcZmqClient,
    mpsc::UnboundedReceiver<BackendCommand>,
) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    // The guard is returned first so callers bind it first: it drops last,
    // after the context that uses the folder.
    let guard = crate::testdirs::TempDirGuard::new("rdc-unit");
    let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), cmd_tx);
    (guard, RdcZmqClient::new(ctx), cmd_rx)
}

/// Deterministic 32-byte comm seed, Base64 encoded the way the bootstrap service hands it over.
fn test_comm_seed_b64() -> String {
    let mut seed = [0u8; RDC_COMM_SEED_LEN];
    for (i, byte) in seed.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(7).wrapping_add(3);
    }
    base64_encode(&seed)
}

/// Known-answer vector pinning the exact native `EncDec` IV bytes.
#[test]
fn rdc_offset_matches_native_offset() {
    let seed = comm_seed_from_b64(&test_comm_seed_b64()).expect("test seed");
    let ct = crate::launch_monitor::mlm2pro::native_format::native_scramble_bytes(
        b"mlm2pro-iv-kat",
        &seed,
    )
    .expect("scramble");
    assert_eq!(hex::encode(ct), "f5650d607d363cb5be8b0c1419e5b833");
}

/// RFC 4648 vectors via shared `crate::launch_monitor::mlm2pro::native_format` codec.
#[test]
fn base64_codec_matches_rfc4648() {
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    assert_eq!(base64_encode(b"foobaz"), "Zm9vYmF6");
    assert_eq!(base64_encode(b"foobaza"), "Zm9vYmF6YQ==");
    assert_eq!(base64_encode(b"foobazag"), "Zm9vYmF6YWc=");

    for text in ["", "f", "fo", "foo", "foob", "foobaz", "any raw payload {}"] {
        let decoded = base64_decode(&base64_encode(text.as_bytes())).expect("decode");
        assert_eq!(decoded, text.as_bytes(), "round trip of {text:?}");
    }

    assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
    assert_eq!(base64_decode("Zm9v\n").unwrap(), b"foo");
    assert!(base64_decode("Zm9v@").is_err());
    assert!(base64_decode("Z").is_err(), "a single sextet is truncated");
}

#[test]
fn scramble_unscramble_roundtrip_with_timestamp_injection() {
    let seed = test_comm_seed_b64();
    let payload = json!({ "PartnerId": "PID", "ApiKey": "AKEY", "SecretKey": "PCODE" });

    let scrambled = scramble_rdc_payload(&seed, &payload, true).expect("scramble must succeed");
    assert_ne!(scrambled, payload.to_string());
    assert!(scrambled.is_ascii());

    let plain = unscramble_rdc_payload(&seed, &scrambled).expect("unscramble must succeed");
    let parsed: Value = serde_json::from_str(&plain).expect("plain must be json");

    assert_eq!(parsed.get("PartnerId").and_then(Value::as_str), Some("PID"));
    assert_eq!(parsed.get("ApiKey").and_then(Value::as_str), Some("AKEY"));
    assert_eq!(
        parsed.get("SecretKey").and_then(Value::as_str),
        Some("PCODE")
    );

    let ts = parsed
        .get("TS")
        .and_then(Value::as_str)
        .expect("TS injected");
    let parts: Vec<&str> = ts.split('-').collect();
    assert_eq!(parts.len(), 6, "TS must be dd-mm-yyyy-HH-mm-ss");

    let day: u32 = parts[0].parse().expect("day");
    let month: u32 = parts[1].parse().expect("month");
    let year: u32 = parts[2].parse().expect("year");
    let hour: u32 = parts[3].parse().expect("hour");
    let minute: u32 = parts[4].parse().expect("minute");
    let second: u32 = parts[5].parse().expect("second");

    assert!((1..=31).contains(&day));
    assert!((1..=12).contains(&month));
    assert!(year >= 2024);
    assert!(hour < 24 && minute < 60 && second < 60);
}

#[test]
fn scramble_without_timestamp_leaves_payload_untouched() {
    let seed = test_comm_seed_b64();
    let payload = json!({ "Command": "Ping" });

    let scrambled = scramble_rdc_payload(&seed, &payload, false).expect("scramble must succeed");
    let plain = unscramble_rdc_payload(&seed, &scrambled).expect("unscramble must succeed");
    let parsed: Value = serde_json::from_str(&plain).expect("plain must be json");

    assert_eq!(parsed, payload);
    assert!(parsed.get("TS").is_none(), "no TS field without use_ts");
}

#[test]
fn scramble_rejects_bad_seeds_and_input() {
    let payload = json!({ "A": 1 });
    let short_key = base64_encode(&[1u8; 16]);

    assert!(scramble_rdc_payload("", &payload, false).is_err());
    assert!(scramble_rdc_payload(&short_key, &payload, false).is_err());
    assert!(unscramble_rdc_payload(&short_key, "AAAA").is_err());
    assert!(unscramble_rdc_payload("", "AAAA").is_err());

    let seed = test_comm_seed_b64();
    let scrambled = scramble_rdc_payload(&seed, &payload, false).expect("scramble");
    assert!(unscramble_rdc_payload(&seed, "@@@not-base64@@@").is_err());
    assert!(unscramble_rdc_payload(&seed, "").is_err());
    let other_key = base64_encode(&[9u8; RDC_COMM_SEED_LEN]);
    assert!(unscramble_rdc_payload(&other_key, &scrambled).is_err());
}

#[test]
fn api_authenticate_packet_is_scrambled_with_string_data() {
    let seed = test_comm_seed_b64();
    let packet =
        build_api_authenticate_packet(&seed, "PID", "PCODE", "PWORD", 4, true).expect("build");

    let parsed: Value = serde_json::from_str(&packet).expect("packet must be valid json");
    assert_eq!(
        parsed.get("CommandID"),
        Some(&json!(cmd_api_authenticate()))
    );
    assert_eq!(
        parsed.get("CommandName").and_then(Value::as_str),
        Some("APICommand::APIAuthenticate")
    );
    assert_eq!(parsed.get("IsEncrypted"), Some(&json!(true)));
    assert_eq!(parsed.get("CommandNumber"), Some(&json!(4)));

    let data = parsed
        .get("Data")
        .and_then(Value::as_str)
        .expect("Data must be Base64 scrambled data string");
    assert!(!data.contains("PWORD"));

    let plain = unscramble_rdc_payload(&seed, data).expect("Data must unscramble");
    let inner: Value = serde_json::from_str(&plain).expect("unscrambled payload must be json");
    assert_eq!(inner.get("PartnerId").and_then(Value::as_str), Some("PID"));
    assert_eq!(inner.get("ApiKey").and_then(Value::as_str), Some("PCODE"));
    assert_eq!(
        inner.get("SecretKey").and_then(Value::as_str),
        Some("PWORD")
    );
    assert!(inner.get("TS").is_some());
}

#[test]
fn api_authenticate_packet_plaintext_mode() {
    let packet =
        build_api_authenticate_packet("", "PID", "PCODE", "PWORD", 4, false).expect("build");
    let parsed: Value = serde_json::from_str(&packet).expect("packet must be valid json");
    assert_eq!(parsed.get("IsEncrypted"), Some(&json!(false)));
    let data = parsed.get("Data").expect("Data must be JSON object");
    assert_eq!(data.get("PartnerId").and_then(Value::as_str), Some("PID"));
    assert_eq!(data.get("ApiKey").and_then(Value::as_str), Some("PCODE"));
    assert_eq!(data.get("SecretKey").and_then(Value::as_str), Some("PWORD"));
    assert!(data.get("TS").is_none());
}

#[test]
fn command_ids_match_fw4x_api_commands() {
    assert_eq!(cmd_api_authenticate(), 10001);
    assert_eq!(CMD_START_SESSION, 10002);
    assert_eq!(CMD_END_SESSION, 10003);
    assert_eq!(cmd_arm_device(), 10004);
    assert_eq!(cmd_disarm_device(), 10005);
    assert_eq!(cmd_session_info(), 10008);

    assert_eq!(CMD_NAME_API_AUTHENTICATE, "APICommand::APIAuthenticate");
    assert_eq!(CMD_NAME_START_SESSION, "APICommand::StartSession");
    assert_eq!(CMD_NAME_END_SESSION, "APICommand::EndSession");
    assert_eq!(CMD_NAME_ARM_DEVICE, "APICommand::ArmDevice");
    assert_eq!(CMD_NAME_DISARM_DEVICE, "APICommand::DisarmDevice");
    assert_eq!(CMD_NAME_SESSION_INFO, "APICommand::SetSessionInfo");
}

#[test]
fn event_ids_are_recognised() {
    assert_eq!(EVT_READY, 0);
    assert_eq!(EVT_DEVICE_PARAMS, 2006);
    assert_eq!(EVT_TELEMETRY, 2020);
    assert_eq!(EVT_DEVICE_ARMED, 2007);
    assert_eq!(EVT_DEVICE_DISARMED, 2008);
    assert_eq!(EVT_MLM_COMMAND_FAILED, 9034);
}

#[test]
fn build_command_packet_is_the_make_command_packet_object() {
    let packet = build_command_packet(
        cmd_api_authenticate(),
        CMD_NAME_API_AUTHENTICATE,
        7,
        false,
        json!({ "PartnerId": "P", "ApiKey": "A", "SecretKey": "S" }),
    );

    let parsed: Value = serde_json::from_str(&packet).expect("packet must be valid json");
    let obj = parsed.as_object().expect("packet must be a json object");
    assert_eq!(obj.len(), 5);
    assert_eq!(
        obj.get("CommandName").and_then(Value::as_str),
        Some("APICommand::APIAuthenticate")
    );
    assert_eq!(obj.get("CommandID"), Some(&json!(cmd_api_authenticate())));
    assert_eq!(obj.get("CommandNumber"), Some(&json!(7)));
    assert_eq!(obj.get("IsEncrypted"), Some(&json!(false)));
    assert_eq!(
        obj.get("Data")
            .and_then(|d| d.get("ApiKey"))
            .and_then(Value::as_str),
        Some("A")
    );
    assert_eq!(
        obj.get("Data")
            .and_then(|d| d.get("SecretKey"))
            .and_then(Value::as_str),
        Some("S")
    );
    assert_eq!(
        obj.get("Data")
            .and_then(|d| d.get("PartnerId"))
            .and_then(Value::as_str),
        Some("P")
    );
}

#[test]
fn empty_data_commands_use_an_empty_object() {
    for (id, name) in [
        (CMD_GET_COMM_KEY, CMD_NAME_GET_COMM_KEY),
        (CMD_START_SESSION, CMD_NAME_START_SESSION),
        (CMD_END_SESSION, CMD_NAME_END_SESSION),
        (cmd_arm_device(), CMD_NAME_ARM_DEVICE),
        (cmd_disarm_device(), CMD_NAME_DISARM_DEVICE),
    ] {
        let packet = build_command_packet(id, name, 1, false, json!({}));
        let parsed: Value = serde_json::from_str(&packet).expect("valid json");
        assert_eq!(parsed.get("Data"), Some(&json!({})));
        assert_eq!(parsed.get("CommandID"), Some(&json!(id)));
        assert_eq!(
            parsed.get("CommandName").and_then(Value::as_str),
            Some(name)
        );
        assert_eq!(parsed.get("IsEncrypted"), Some(&json!(false)));
    }
}

#[test]
fn session_info_packet_is_scrambled_with_session_fields() {
    let seed = test_comm_seed_b64();
    let params = SessionInfoParams {
        ball_type: 0,
        session_type: 0,
        barometer: DEFAULT_BAROMETER_HPA,
        temperature: DEFAULT_TEMPERATURE_C,
        handedness: 1,
    };
    let packet = build_session_info_packet(&seed, 9, params, true).expect("build");

    let parsed: Value = serde_json::from_str(&packet).expect("packet must be valid json");
    assert_eq!(parsed.get("CommandID"), Some(&json!(cmd_session_info())));
    assert_eq!(
        parsed.get("CommandName").and_then(Value::as_str),
        Some("APICommand::SetSessionInfo")
    );
    assert_eq!(parsed.get("IsEncrypted"), Some(&json!(true)));
    assert_eq!(parsed.get("CommandNumber"), Some(&json!(9)));

    let data = parsed
        .get("Data")
        .and_then(Value::as_str)
        .expect("scrambled string");
    let plain = unscramble_rdc_payload(&seed, data).expect("Data must unscramble");
    let inner: Value = serde_json::from_str(&plain).expect("unscrambled payload must be json");
    assert_eq!(inner.get("BallType"), Some(&json!(0)));
    assert_eq!(inner.get("SessionType"), Some(&json!(0)));
    assert_eq!(inner.get("Barometer"), Some(&json!(1013.25)));
    assert_eq!(inner.get("Temperature"), Some(&json!(21.0)));
    assert_eq!(inner.get("Handedness"), Some(&json!(1)));
    assert!(inner.get("TS").is_some());
}

#[test]
fn club_info_packet_is_scrambled_with_club_type() {
    let seed = test_comm_seed_b64();
    let packet = build_club_info_packet(&seed, 5, "7I", true).expect("build");

    let parsed: Value = serde_json::from_str(&packet).expect("packet must be valid json");
    assert_eq!(
        parsed.get("CommandID"),
        Some(&json!(CMD_SET_GOLF_CLUB_TYPE))
    );
    assert_eq!(
        parsed.get("CommandName").and_then(Value::as_str),
        Some("APICommand::SetGolfClubType")
    );
    assert_eq!(parsed.get("IsEncrypted"), Some(&json!(true)));

    let data = parsed
        .get("Data")
        .and_then(Value::as_str)
        .expect("scrambled string");
    let plain = unscramble_rdc_payload(&seed, data).expect("Data must unscramble");
    let inner: Value = serde_json::from_str(&plain).expect("unscrambled payload must be json");
    assert_eq!(inner.get("ClubType"), Some(&json!("7I")));
    assert!(inner.get("TS").is_some());
}

#[test]
fn select_chain_key_defaults_to_the_native_pinned_static_key() {
    let ble = || "BLEKEY==".to_string();
    assert_eq!(
        select_chain_seed(
            None,
            rdc_static_comm_seed(),
            ble,
            Some("DEVKEY"),
            Some("BSEED")
        ),
        Some(rdc_static_comm_seed().to_string())
    );
    assert_eq!(
        select_chain_seed(
            Some("static"),
            rdc_static_comm_seed(),
            ble,
            Some("DEVKEY"),
            Some("BSEED")
        ),
        Some(rdc_static_comm_seed().to_string())
    );
    assert_eq!(
        select_chain_seed(Some("ble"), rdc_static_comm_seed(), ble, None, None),
        Some("BLEKEY==".to_string())
    );
    assert_eq!(
        select_chain_seed(
            Some("device"),
            rdc_static_comm_seed(),
            ble,
            Some("DEVKEY"),
            None
        ),
        Some("DEVKEY".to_string())
    );
    assert_eq!(
        select_chain_seed(Some("device"), rdc_static_comm_seed(), ble, None, None),
        None
    );
    assert_eq!(
        select_chain_seed(
            Some("bootstrap"),
            rdc_static_comm_seed(),
            ble,
            None,
            Some("BSEED")
        ),
        Some("BSEED".to_string())
    );
    assert_eq!(
        select_chain_seed(Some("bootstrap"), rdc_static_comm_seed(), ble, None, None),
        None
    );
}

#[test]
fn response_status_of_reads_the_pascal_case_status() {
    assert_eq!(response_status_of(&json!({ "Status": 0 })), Some(0));
    assert_eq!(response_status_of(&json!({ "Status": 4 })), Some(4));
    assert_eq!(response_status_of(&json!({ "Status": 8.0 })), Some(8));
    assert_eq!(response_status_of(&json!({ "status": 0 })), None);
    assert_eq!(response_status_of(&json!({ "Message": "x" })), None);
    assert_eq!(response_status_of(&json!({ "Status": "0" })), None);
}

/// Calls production `RdcZmqClient::next_command_number()`.
#[test]
fn command_numbers_start_at_one_and_increment() {
    let (_guard, client, _rx) = test_client();
    assert_eq!(client.next_command_number(), 1);
    assert_eq!(client.next_command_number(), 2);
    assert_eq!(client.next_command_number(), 3);
}

#[test]
fn chain_starts_idle_and_unqueued() {
    let chain = RdcChain::new();
    assert_eq!(chain.stage, ChainStage::Idle);
    assert_eq!(chain.retries, 0);
    assert!(chain.step_due.is_none());
    assert!(!chain.pending_arm);
    assert!(chain.arm_due.is_none());
    assert!(chain.last_cmd.is_none());
    assert!(chain.comm_seed.is_none());
    assert!(chain.last_status.is_none());
    assert!(!chain.halted);
    assert!(!chain.halt_disconnect);
    assert_eq!(chain.handshake_phase, HandshakePhase::Cached);
    assert!(!chain.handshake_repair_needed);
    assert!(chain.device_serial.is_none());
}

#[test]
fn stage_order_puts_comm_seed_before_handshake() {
    assert!(ChainStage::Idle < ChainStage::CommSeed);
    assert!(ChainStage::CommSeed < ChainStage::Handshake);
    assert!(ChainStage::Handshake < ChainStage::Start);
    assert!(ChainStage::Start < ChainStage::Ready);
    assert_eq!(CMD_GET_COMM_KEY, 4029);
    assert_eq!(CMD_NAME_GET_COMM_KEY, "APICommand::GetCommunicationKey");
    assert_eq!(EVT_GET_COMM_KEY_RESULT, 9040);
}

#[test]
fn comm_seed_of_reads_the_result_payloads() {
    assert_eq!(
        comm_seed_of(&json!({
            "EventID": 9040,
            "Data": { "evtID": 9040, "CommKey": "abc123==" }
        })),
        Some("abc123==".to_string())
    );
    assert_eq!(
        comm_seed_of(&json!({ "EventID": 9040, "CommKey": "xyz" })),
        Some("xyz".to_string())
    );
    assert_eq!(comm_seed_of(&json!({ "EventID": 9040 })), None);
    assert_eq!(comm_seed_of(&json!({ "Data": { "CommKey": "  " } })), None);
    assert_eq!(comm_seed_of(&json!({ "CommKey": 42 })), None);
}

#[test]
fn event_id_of_reads_every_spelling() {
    assert_eq!(event_id_of(&json!({ "EventID": 2006 })), Some(2006));
    assert_eq!(event_id_of(&json!({ "evtID": 2020 })), Some(2020));
    assert_eq!(event_id_of(&json!({ "eventID": 0 })), Some(0));
    assert_eq!(event_id_of(&json!({ "EventId": 1 })), Some(1));
    assert_eq!(event_id_of(&json!({ "EventNumber": 9042 })), Some(9042));
    assert_eq!(event_id_of(&json!({ "eventNumber": 2008 })), Some(2008));
    assert_eq!(event_id_of(&json!({ "EventID": 2006.0 })), Some(2006));
    assert_eq!(event_id_of(&json!({ "CommandNumber": 3 })), None);
}

#[test]
fn event_names_are_classified_and_failure_names_never_match_positive_events() {
    assert_eq!(
        event_name_of(&json!({ "EventName": "APIEvent::DeviceArmed" })),
        Some("APIEvent::DeviceArmed")
    );
    assert_eq!(
        classify_event_name("APIEvent::DeviceArmed"),
        ApiEventKind::DeviceArmed
    );
    assert_eq!(
        classify_event_name("APIEvent::DeviceDisarmed"),
        ApiEventKind::DeviceDisarmed
    );
    assert_eq!(
        classify_event_name("APIEvent::SessionStarted"),
        ApiEventKind::SessionStarted
    );
    assert_eq!(
        classify_event_name("APIEvent::MLMCommandFailed"),
        ApiEventKind::MlmCommandFailed
    );
    assert_eq!(
        classify_event_name("APIEvent::DeviceParams"),
        ApiEventKind::Other
    );
    // Regression: failure/error event names must never match positive transitions.
    assert_eq!(
        classify_event_name("APIEvent::SessionStartFailed"),
        ApiEventKind::Other
    );
    assert_eq!(
        classify_event_name("APIEvent::SessionStartError"),
        ApiEventKind::Other
    );
    assert_eq!(
        classify_event_name("APIEvent::DeviceArmFailed"),
        ApiEventKind::Other
    );
    assert_eq!(event_name_of(&json!({ "CommandNumber": 1 })), None);
    assert_eq!(event_name_of(&json!({ "Event": "  " })), None);
    assert_eq!(
        event_name_of(&json!({ "CommandName": "APICommand::StartSession" })),
        None
    );
    assert_eq!(event_name_of(&json!({ "Name": "DeviceArmed" })), None);
}

#[test]
fn redaction_masks_sensitive_fields() {
    let value = json!({
        "EventID": 9034,
        "Data": {
            "ApiKey": "TOPVALUE",
            "SecretKey": "ALSOVALUE",
            "SessionSecret": "HIDDEN",
            "FwVersion": "4.1.2",
            "Nested": { "CommKey": "K", "State": "Ready" },
        }
    });

    let text = redact_sensitive_str(&value.to_string());
    assert!(text.contains("FwVersion"));
    assert!(text.contains("Ready"));
    assert!(text.contains("***"));
    assert!(!text.contains("TOPVALUE"));
    assert!(!text.contains("ALSOVALUE"));
    assert!(!text.contains("HIDDEN"));
    assert_eq!(redact_sensitive_str("not json at all"), "not json at all");
    assert_eq!(
        redact_sensitive_str(r#"{"ApiKey":"X","B":1}"#),
        r#"{"ApiKey":"***","B":1}"#
    );
}

#[test]
fn reads_nested_device_params_payload() {
    let value = json!({
        "EventID": 2006,
        "CommandNumber": 12,
        "Data": {
            "FwVersion": "4.1.2",
            "BatteryStatus": { "Percentage": 87 },
            "State": "Ready",
            "RemainingShots": 250,
        }
    });

    assert_eq!(
        read_snapshot(&value),
        TelemetrySnapshot {
            fw: Some("4.1.2".to_string()),
            state: Some("Ready".to_string()),
            battery: Some(87),
            remaining: Some(250),
        }
    );
}

#[test]
fn reads_legacy_top_level_telemetry_payload() {
    let value = json!({
        "evtID": 2020,
        "FwVersion": "4.0.0",
        "BatteryLevel": 42,
        "State": 3,
    });

    let snapshot = read_snapshot(&value);
    assert_eq!(snapshot.fw.as_deref(), Some("4.0.0"));
    assert_eq!(snapshot.battery, Some(42));
    assert_eq!(snapshot.state.as_deref(), Some("3"));
    assert_eq!(snapshot.remaining, None);
}

#[test]
fn battery_percentage_is_clamped_to_one_hundred() {
    let value = json!({ "Data": { "BatteryStatus": { "Percentage": 137 } } });
    assert_eq!(read_snapshot(&value).battery, Some(100));
}

/// `BatteryStatus.IsCharging` of event `2006`: a bool or the numbers 0/1.
/// Absence and anything else is unknown — never "not charging".
#[test]
fn charging_state_is_only_read_when_the_unit_says_it() {
    let charging = |payload: Value| read_charging(&payload);
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "IsCharging": true } } })),
        Some(true)
    );
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "IsCharging": false } } })),
        Some(false)
    );
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "IsCharging": 1 } } })),
        Some(true)
    );
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "IsCharging": 0 } } })),
        Some(false)
    );
    // Not a 0/1 flag, or no field at all: unknown.
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "IsCharging": 2 } } })),
        None
    );
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "IsCharging": "yes" } } })),
        None
    );
    assert_eq!(
        charging(json!({ "Data": { "BatteryStatus": { "Percentage": 80 } } })),
        None
    );
    assert_eq!(charging(json!({ "Data": {} })), None);
    // A legacy top-level field is accepted too.
    assert_eq!(charging(json!({ "IsCharging": true })), Some(true));
}

/// Calls production `record_telemetry_change`.
#[test]
fn telemetry_slot_tracks_first_changed_and_steady() {
    let slot: Mutex<Option<TelemetrySnapshot>> = Mutex::new(None);

    let first = read_snapshot(&json!({ "Data": { "FwVersion": "4.1.2" } }));
    assert_eq!(
        record_telemetry_change(&slot, &first),
        TelemetryChange::First
    );
    assert_eq!(
        record_telemetry_change(&slot, &first),
        TelemetryChange::Steady
    );

    let changed = read_snapshot(&json!({ "Data": { "FwVersion": "4.1.3" } }));
    assert_eq!(
        record_telemetry_change(&slot, &changed),
        TelemetryChange::Changed
    );
}

#[test]
fn summary_never_contains_raw_json() {
    let snapshot = TelemetrySnapshot {
        fw: Some("4.1.2".into()),
        state: Some("Ready".into()),
        battery: Some(87),
        remaining: Some(250),
    };
    let line = summarise(&snapshot);
    assert!(line.contains("fw=4.1.2"));
    assert!(line.contains("battery=87%"));
    assert!(line.contains("remaining=250"));
    assert!(!line.contains('{'));
}

#[test]
fn non_empty_rejects_blank_values() {
    assert_eq!(non_empty(""), None);
    assert_eq!(non_empty("x"), Some("x"));
}

#[test]
fn sentinels_and_timing_are_unchanged() {
    assert_eq!(RDC_SENTINEL_CONNECT, b"PIPIPI_DR");
    assert_eq!(RDC_SENTINEL_DISCONNECT, b"POPOPO");
    assert_eq!(RDC_ZMQ_PORT, 32501);
    assert_eq!(
        HANDSHAKE_TIMEOUT,
        Duration::from_secs(10),
        "DEALER ZMQ_HANDSHAKE_IVL = 10000"
    );
    assert_eq!(RDC_TS_FORMAT, "%d-%m-%Y-%H-%M-%S");
    assert_eq!(HANDSHAKE_SETTLE_DELAY, Duration::from_millis(1500));
    assert_eq!(CMD_SET_GOLF_CLUB_TYPE, 10021);
    assert_eq!(CMD_NAME_SET_GOLF_CLUB_TYPE, "APICommand::SetGolfClubType");
    assert_eq!(DEFAULT_BAROMETER_HPA, 1013.25);
    assert_eq!(DEFAULT_TEMPERATURE_C, 21.0);
}

#[test]
fn sync_system_time_pre_step_shape() {
    assert_eq!(CMD_SYNC_SYSTEM_TIME, 6000);
    assert_eq!(CMD_NAME_SYNC_SYSTEM_TIME, "APICommand::SyncSystemTime");

    let payload = build_time_payload();
    let obj = payload.as_object().expect("json object");
    assert_eq!(obj.len(), 6);
    let year = obj.get("year").and_then(Value::as_i64).expect("year");
    let month = obj.get("month").and_then(Value::as_i64).expect("month");
    let day = obj.get("day").and_then(Value::as_i64).expect("day");
    let hour = obj.get("hour").and_then(Value::as_i64).expect("hour");
    let minute = obj.get("minute").and_then(Value::as_i64).expect("minute");
    let second = obj.get("second").and_then(Value::as_i64).expect("second");
    assert!((1970..=2100).contains(&year));
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
    assert!((0..24).contains(&hour));
    assert!((0..60).contains(&minute));
    assert!((0..60).contains(&second));

    let packet = build_command_packet(
        CMD_SYNC_SYSTEM_TIME,
        CMD_NAME_SYNC_SYSTEM_TIME,
        1,
        false,
        payload,
    );
    let parsed: Value = serde_json::from_str(&packet).expect("valid json");
    assert_eq!(parsed.get("IsEncrypted"), Some(&json!(false)));
    assert_eq!(parsed.get("CommandID"), Some(&json!(6000)));
    assert!(parsed.get("Data").and_then(|d| d.get("year")).is_some());
}

#[test]
fn comm_seed_data_uses_static_partner_id_not_demo() {
    let body = comm_seed_partner_body().expect("static partner id must unscramble");
    let static_pid = crate::launch_monitor::mlm2pro::bootstrap::static_peer_id()
        .expect("static pid unscrambles");
    let demo_pid =
        crate::launch_monitor::mlm2pro::bootstrap::peer_id().expect("demo pid unscrambles");
    assert_ne!(static_pid, demo_pid);
    assert_eq!(
        body.get("PartnerId").and_then(Value::as_str),
        Some(static_pid.as_str())
    );
    assert_ne!(
        body.get("PartnerId").and_then(Value::as_str),
        Some(demo_pid.as_str())
    );
}

#[test]
fn open_inbound_envelope_preserves_outer_fields_and_passthrough_null() {
    for is_scrambled in [json!(false), Value::Null] {
        let raw = json!({
            "EventID": 9040,
            "IsEncrypted": is_scrambled,
            "Data": { "CommKey": "x" },
        });
        assert_eq!(
            open_inbound_envelope(raw.clone(), None, None, &[0u8; 32]).unwrap(),
            raw
        );
    }
    let missing = json!({ "EventID": 9040, "Data": { "State": "Ready" } });
    assert_eq!(
        open_inbound_envelope(missing.clone(), None, None, &[0u8; 32]).unwrap(),
        missing
    );

    let seed = test_comm_seed_b64();
    let inner = json!({ "Status": 0, "Message": "ok" });
    let scrambled = scramble_rdc_payload(&seed, &inner, false).expect("scramble");
    let envelope = json!({
        "EventName": "APIEvent::SomeResult",
        "EventNumber": 3,
        "EventID": 9041,
        "DeviceID": "DEV123",
        "IsEncrypted": true,
        "Data": scrambled,
    });
    let out = open_inbound_envelope(envelope.clone(), Some(&seed), None, &[0u8; 32])
        .expect("chain seed must unscramble");
    assert_eq!(out.get("EventName"), envelope.get("EventName"));
    assert_eq!(out.get("EventNumber"), Some(&json!(3)));
    assert_eq!(out.get("EventID"), Some(&json!(9041)));
    assert_eq!(out.get("DeviceID"), Some(&json!("DEV123")));
    assert_eq!(out.get("IsEncrypted"), Some(&json!(false)));
    assert_eq!(out.get("Data"), Some(&inner));
    assert_ne!(out, inner);

    let static_scrambled =
        scramble_rdc_payload(rdc_static_comm_seed(), &inner, false).expect("scramble");
    let static_envelope = json!({ "EventID": 1, "IsEncrypted": true, "Data": static_scrambled });
    let other_key = base64_encode(&[9u8; RDC_COMM_SEED_LEN]);
    let creds = LinkProfile {
        comm_seed: other_key.clone(),
        ..LinkProfile::default()
    };
    let out = open_inbound_envelope(static_envelope, Some(&seed), Some(&creds), &[7u8; 32])
        .expect("static seed must unscramble");
    assert_eq!(out.get("Data"), Some(&inner));

    let chain_only = json!({ "IsEncrypted": true, "Data": scrambled });
    assert!(open_inbound_envelope(chain_only, Some(&other_key), None, &[1u8; 32]).is_err());
}

#[test]
fn mlm_command_failed_by_event_name_or_id_does_not_advance_handshake_and_preserves_armed() {
    assert_eq!(EVT_MLM_COMMAND_FAILED, 9034);
    assert_eq!(
        classify_rdc_event(&json!({ "EventName": "APIEvent::MLMCommandFailed" })),
        Some(RdcEvent::MlmCommandFailed)
    );
    assert_eq!(
        classify_rdc_event(&json!({ "EventID": 9034 })),
        Some(RdcEvent::MlmCommandFailed)
    );
    assert_eq!(
        command_failed_effect(ChainStage::Handshake, false),
        CommandFailedEffect::HandshakeRepair
    );

    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    chain.step_due = Some(tokio::time::Instant::now() + Duration::from_secs(15));
    assert_eq!(
        apply_mlm_command_failed(&mut chain),
        CommandFailedEffect::HandshakeRepair
    );
    assert_eq!(chain.stage, ChainStage::Handshake);
    assert!(chain.handshake_repair_needed);
    assert!(chain.step_due.is_none());

    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    assert_eq!(
        apply_mlm_command_failed(&mut chain),
        CommandFailedEffect::Halt
    );
    assert!(chain.halted);

    let mut halted = RdcChain::new();
    halted.halted = true;
    assert_eq!(
        apply_mlm_command_failed(&mut halted),
        CommandFailedEffect::None
    );

    // Fix 6: non-ARM 9034 must NOT clear `armed`; ARM 9034 DOES clear `armed`.
    let (_guard, client, _rx) = test_client();
    client.set_armed(true);
    let mut ready_chain = RdcChain::new();
    ready_chain.stage = ChainStage::Ready;
    let mut cameras = CameraState::default();
    let non_arm_fail = json!({ "EventID": 9034, "Data": { "CommandID": 10021 } });
    assert!(!rejected_command_is_arm(&non_arm_fail));
    client.handle_mlm_command_failed(&mut ready_chain, &mut cameras, &non_arm_fail);
    assert!(
        client.is_armed(),
        "non-ARM 9034 must not clobber armed state"
    );

    let arm_fail = json!({ "EventID": 9034, "Data": { "CommandID": 10004 } });
    assert!(rejected_command_is_arm(&arm_fail));
    client.handle_mlm_command_failed(&mut ready_chain, &mut cameras, &arm_fail);
    assert!(!client.is_armed(), "ARM 9034 must clear armed state");
}

#[test]
fn session_started_9041_numeric_advances_to_ready() {
    assert_eq!(EVT_SESSION_STARTED, 9041);
    assert_eq!(
        classify_rdc_event(&json!({ "EventName": "APIEvent::SessionStarted" })),
        Some(RdcEvent::SessionStarted)
    );
    assert_eq!(
        classify_rdc_event(&json!({ "EventID": 9041 })),
        Some(RdcEvent::SessionStarted)
    );

    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    chain.step_due = Some(tokio::time::Instant::now() + Duration::from_secs(10));
    assert!(apply_session_started(&mut chain));
    assert_eq!(chain.stage, ChainStage::Ready);
    assert!(chain.step_due.is_none());

    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    assert!(!apply_session_started(&mut chain));
    assert_eq!(chain.stage, ChainStage::Handshake);

    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    chain.halted = true;
    assert!(!apply_session_started(&mut chain));
    assert_eq!(chain.stage, ChainStage::Start);
}

/// The two per-shot media announcements: `9012` (swing video) and `9002`
/// (Impact Vision RIFF zip), classified by their numeric event id.
#[test]
fn shot_media_events_9012_and_9002_are_classified() {
    assert_eq!(
        classify_rdc_event(&json!({ "EventID": 9012 })),
        Some(RdcEvent::FileReady)
    );
    assert_eq!(
        classify_rdc_event(&json!({
            "EventID": 9002,
            "EventName": "APIEvent::MLMRiffReady",
            "Data": { "FileName": "/userdata/riff/RIFF_16_12_2026_9_26_12.zip" }
        })),
        Some(RdcEvent::RiffReady)
    );
    // The Impact Vision clip is generated client-side; see `mlm2pro::riff`.
    assert_eq!(
        crate::launch_monitor::mlm2pro::riff::riff_stem(
            "/userdata/riff/RIFF_16_12_2026_9_26_12.zip"
        ),
        "RIFF_16_12_2026_9_26_12"
    );
}

#[test]
fn request_arm_in_stage_idle_queues_instead_of_sending() {
    assert_eq!(
        arm_disposition(ChainStage::Idle, false),
        ArmDisposition::Queue
    );
    assert_eq!(
        arm_disposition(ChainStage::CommSeed, false),
        ArmDisposition::Queue
    );
    assert_eq!(
        arm_disposition(ChainStage::Handshake, false),
        ArmDisposition::Queue
    );
    assert_eq!(
        arm_disposition(ChainStage::Start, false),
        ArmDisposition::Queue
    );
    assert_eq!(
        arm_disposition(ChainStage::Ready, false),
        ArmDisposition::Send
    );
    assert_eq!(
        arm_disposition(ChainStage::Ready, true),
        ArmDisposition::Refuse
    );
    assert_eq!(
        arm_disposition(ChainStage::Idle, true),
        ArmDisposition::Refuse
    );
}

#[test]
fn stage_timeouts_match_native_spec() {
    assert_eq!(HANDSHAKE_SETTLE_DELAY, Duration::from_millis(1500));
    assert_eq!(stage_timeout(ChainStage::CommSeed), Duration::from_secs(5));
    assert_eq!(
        stage_timeout(ChainStage::Handshake),
        Duration::from_secs(15)
    );
    assert_eq!(stage_timeout(ChainStage::Start), Duration::from_secs(10));
    assert_eq!(stage_timeout(ChainStage::Idle), Duration::from_secs(10));
    assert_eq!(stage_timeout(ChainStage::Ready), Duration::from_secs(10));
}

#[test]
fn handshake_phase_ladder_transitions_in_order() {
    let good = LinkProfile {
        comm_seed: "comm".into(),
        exchange_blob: "dh".into(),
        ..LinkProfile::default()
    };
    let partial = LinkProfile {
        comm_seed: "comm".into(),
        ..LinkProfile::default()
    };

    let first = handshake_repair_target(HandshakePhase::Cached, Some(&good), true);
    assert_eq!(first, HandshakePhase::CachedAfterCoapRepair);
    let second = handshake_repair_target(first, Some(&good), true);
    assert_eq!(second, HandshakePhase::FreshBootstrapAfterCoap);
    let third = handshake_repair_target(second, Some(&good), true);
    assert_eq!(third, HandshakePhase::Exhausted);
    assert_eq!(
        handshake_repair_target(third, None, false),
        HandshakePhase::Exhausted
    );

    assert_eq!(
        handshake_repair_target(HandshakePhase::Cached, None, true),
        HandshakePhase::FreshBootstrapAfterCoap
    );
    assert_eq!(
        handshake_repair_target(HandshakePhase::Cached, Some(&partial), false),
        HandshakePhase::Exhausted
    );
}

#[test]
fn parse_and_convert_fw4_shot_parameters_and_club_merge() {
    let envelope = json!({
        "EventID": 9044,
        "Data": {
            "BallSpeed": 65.0,
            "ClubSpeed": 44.0,
            "LaunchAngle": 13.8,
            "LaunchDirection": -1.4,
            "SpinRate": 2800.0,
            "SpinAxis": 3.5,
            "BackSpin": 0.0,
            "SideSpin": 0.0,
            "AttackAngle": -4.0,
            "ClubAoA": -5.0,
            "TraceLastIndex": 3,
            "TraceLastTime": 0.3,
            "ValidShotParams": true
        }
    });
    let shot: RdcShotParameters =
        serde_json::from_value(rdc_payload_of(&envelope)).expect("object Data parses");
    assert!(is_valid_rdc_shot(&shot));

    let string_envelope = json!({
        "EventName": "APIEvent::ShotParameters",
        "Data": serde_json::to_string(envelope.get("Data").unwrap()).unwrap()
    });
    let from_string: RdcShotParameters =
        serde_json::from_value(rdc_payload_of(&string_envelope)).expect("string Data parses");
    assert_eq!(from_string, shot);

    let msg = build_rdc_open_connect_shot(
        12,
        false,
        &shot,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    let ball = msg.ball_data.as_ref().expect("ball data");
    assert_eq!(ball.speed, round1(65.0 * MS_TO_MPH));
    assert_eq!(ball.speed, 145.4);
    assert_eq!(ball.vla, 13.8);
    assert_eq!(ball.hla, -1.4);
    assert_eq!(ball.spin_axis, 3.5);
    assert_eq!(ball.total_spin, 2800.0);
    assert!(ball.back_spin > 2700.0);
    assert!(ball.side_spin > 0.0);
    let club = msg.club_data.as_ref().expect("club data");
    assert_eq!(club.speed, round1(44.0 * MS_TO_MPH));
    assert_eq!(club.angle_of_attack, Some(-4.0));

    let mut invalid = shot.clone();
    invalid.valid_shot_params = Some(false);
    assert!(!is_valid_rdc_shot(&invalid));
    let mut zero = shot.clone();
    zero.ball_speed = 0.0;
    assert!(!is_valid_rdc_shot(&zero));
    let mut negative = shot.clone();
    negative.ball_speed = -1.0;
    assert!(!is_valid_rdc_shot(&negative));
    let mut nan_shot = shot.clone();
    nan_shot.ball_speed = f64::NAN;
    assert!(!is_valid_rdc_shot(&nan_shot));
    let mut inf_shot = shot.clone();
    inf_shot.ball_speed = f64::INFINITY;
    assert!(!is_valid_rdc_shot(&inf_shot));

    let club_data: RdcClubData = serde_json::from_value(json!({
        "AttackAngle": -2.4,
        "ClubPath": 1.7,
        "ClubDataEstType": 1,
        "ClubSpeed": 45.0
    }))
    .expect("club data parses");
    let merged = build_rdc_open_connect_shot(
        12,
        false,
        &shot,
        Some(&club_data),
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Event,
    );
    let merged_club = merged.club_data.as_ref().expect("club data");
    assert_eq!(merged_club.angle_of_attack, Some(-2.4));
    assert_eq!(merged_club.path, Some(1.7));
    assert_eq!(merged_club.speed, round1(45.0 * MS_TO_MPH));

    let synthesized = synthesize_trace_t(
        shot.trace_t.as_deref(),
        shot.trace_last_index,
        shot.trace_last_time,
    );
    assert_eq!(synthesized.len(), 3);
    for (i, sample) in synthesized.iter().enumerate() {
        assert!((sample - (i as f64) * 0.1).abs() < 1e-9, "sample {i}");
    }
    assert_eq!(
        synthesize_trace_t(Some(&[0.0, 0.05, 0.1]), 3, 0.3),
        vec![0.0, 0.05, 0.1]
    );
    assert!(synthesize_trace_t(None, 0, 0.0).is_empty());
    assert!(synthesize_trace_t(Some(&[]), 0, 0.0).is_empty());
    // Safety cap prevents unbounded allocation on absurd TraceLastIndex.
    assert_eq!(synthesize_trace_t(None, 1_000_000, 10.0).len(), 4096);

    let smash = compute_smash_factor(65.0, 44.0);
    assert!((smash - 1.47727).abs() < 1e-4);
    assert_eq!(compute_smash_factor(65.0, 0.0), 0.0);
}

/// The unit's own distances and descent angle: metres in the payload, yards
/// in the record (unconfirmed on hardware); 0 is absent, never 0.0; and
/// none of it reaches the simulator's JSON.
#[test]
fn the_units_own_distances_are_converted_and_never_sent() {
    let envelope = json!({
        "EventID": 9044,
        "Data": {
            "BallSpeed": 65.0,
            "ClubSpeed": 44.0,
            "LaunchAngle": 13.8,
            "LaunchDirection": -1.4,
            "SpinRate": 2800.0,
            "SpinAxis": 3.5,
            "BackSpin": 0.0,
            "SideSpin": 0.0,
            "AttackAngle": -4.0,
            "ClubAoA": -5.0,
            "Carry": 219.5,
            "CarryTotal": 233.0,
            "SideCarry": 3.7,
            "Apex": 80.6,
            "DecentAngle": 41.2,
            "ValidShotParams": true
        }
    });
    let shot: RdcShotParameters =
        serde_json::from_value(rdc_payload_of(&envelope)).expect("object Data parses");
    let msg = build_rdc_open_connect_shot(
        12,
        false,
        &shot,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    let extras = msg.lm_extras;
    assert_eq!(extras.carry, Some(round1(219.5 * M_TO_YD)));
    assert_eq!(extras.total, Some(round1(233.0 * M_TO_YD)));
    assert_eq!(extras.side_carry, Some(round1(3.7 * M_TO_YD)));
    assert_eq!(extras.apex, Some(round1(80.6 * M_TO_YD)));
    assert_eq!(extras.descent_angle, Some(41.2));

    // A 0 distance is absent, never 0.0; the others stay.
    let mut zero = shot.clone();
    zero.carry = 0.0;
    zero.apex = 0.0;
    let zeroed = build_rdc_open_connect_shot(
        12,
        false,
        &zero,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    assert_eq!(zeroed.lm_extras.carry, None);
    assert_eq!(zeroed.lm_extras.apex, None);
    assert_eq!(zeroed.lm_extras.total, extras.total);

    // The simulator's JSON never sees them.
    let payload = msg.build_payload(false).unwrap();
    assert!(
        !payload.contains("Carry") && !payload.contains("Apex"),
        "{payload}"
    );
}

/// The unit's measured flight trace: when the `9044` event carries
/// `TracePolyCoeffsXYZ` and a valid `TraceLastTime`, the shot's extras hold
/// the measured path — in yards, like every other distance — and none of it
/// reaches the simulator's JSON. Anything malformed, missing or durationless
/// stays "no measured path", and the app draws what it drew before.
#[test]
fn the_measured_flight_trace_rides_along_and_is_never_sent() {
    // A real shot's coefficients (a 7-iron from the 2026-12-18 session
    // logs; the payload carries no device identity).
    let coeffs = json!([
        [
            -0.05474882945418358,
            1.8920297622680664,
            -0.46176019310951233,
            0.11686696857213974,
            -0.03519054129719734,
            0.0070266579277813435,
            -0.0005752862780354917
        ],
        [
            -0.3064577877521515,
            5.563354969024658,
            -4.065065860748291,
            -0.043347783386707306,
            0.06105310097336769,
            -0.01007175538688898,
            0.0004518457571975887
        ],
        [
            2.350374460220337,
            18.62295913696289,
            -1.600282907485962,
            0.3832522928714752,
            -0.07876066863536835,
            0.013290522620081902,
            -0.0010374371195212009
        ]
    ]);
    let envelope = json!({
        "EventID": 9044,
        "Data": {
            "BallSpeed": 19.07605743408203,
            "ClubSpeed": 13.0,
            "LaunchAngle": 16.589488983154297,
            "LaunchDirection": -5.515398025512695,
            "SpinRate": 3997.0,
            "SpinAxis": 13.71433925628662,
            "BackSpin": 3883.0,
            "SideSpin": 947.0,
            "Carry": 23.505056381225582,
            "CarryTotal": 36.60356140136719,
            "SideCarry": -1.9415355920791624,
            "Apex": 1.901486873626709,
            "DecentAngle": 18.948516845703125,
            "TraceLastIndex": 55,
            "TraceLastTime": 1.375,
            "TracePolyCoeffsXYZ": coeffs,
            "ValidShotParams": true
        }
    });
    let shot: RdcShotParameters =
        serde_json::from_value(rdc_payload_of(&envelope)).expect("object Data parses");
    let msg = build_rdc_open_connect_shot(
        12,
        false,
        &shot,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    let path = msg
        .lm_extras
        .flight_path
        .expect("the trace becomes a measured path");
    assert!((path.duration_secs - 1.375).abs() < 1e-12);
    // Yards, not metres: the wire's 2.35 m ball distance is 2.57 yd.
    assert!((path.z[0] - 2.350374460220337 * M_TO_YD).abs() < 1e-9);
    // The path agrees with the same event's own numbers: its landing is the
    // carry, its highest point the apex, its sideways end the side carry
    // (right-positive: the wire's x sign runs opposite the app's).
    let pts = path.points(1024);
    let end = *pts.last().unwrap();
    let apex = pts.iter().fold(0.0_f64, |top, p| top.max(p.1));
    assert!((end.0 - 23.505056381225582 * M_TO_YD).abs() < 0.6 * M_TO_YD);
    assert!((apex - 1.901486873626709 * M_TO_YD).abs() < 0.01 * M_TO_YD);
    assert!((end.2 - (-1.9415355920791624) * M_TO_YD).abs() < 0.05 * M_TO_YD);

    // No trace, no duration, a malformed set: no measured path, and the
    // shot's other values stay.
    let mut no_trace = shot.clone();
    no_trace.trace_poly_coeffs_xyz = None;
    let none = build_rdc_open_connect_shot(
        12,
        false,
        &no_trace,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    assert_eq!(none.lm_extras.flight_path, None);
    assert_eq!(none.lm_extras.carry, msg.lm_extras.carry, "the rest stays");
    let mut no_time = shot.clone();
    no_time.trace_last_time = 0.0;
    let durationless = build_rdc_open_connect_shot(
        12,
        false,
        &no_time,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    assert_eq!(durationless.lm_extras.flight_path, None);
    let mut malformed = shot.clone();
    let two_rows = serde_json::Value::Array(vec![
        serde_json::Value::Array(
            vec![0.0_f64; 7]
                .into_iter()
                .map(serde_json::Value::from)
                .collect(),
        ),
        serde_json::Value::Array(
            vec![0.0_f64; 7]
                .into_iter()
                .map(serde_json::Value::from)
                .collect(),
        ),
    ]);
    malformed.trace_poly_coeffs_xyz = Some(two_rows);
    let broken = build_rdc_open_connect_shot(
        12,
        false,
        &malformed,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    assert_eq!(broken.lm_extras.flight_path, None);

    // The simulator's JSON never sees the coefficients: byte for byte the
    // message of a shot without the trace.
    let payload = msg.build_payload(false).unwrap();
    assert!(
        !payload.contains("Trace") && !payload.contains("Poly"),
        "{payload}"
    );
    assert_eq!(payload, none.build_payload(false).unwrap());
}

/// Calls production `handle_dry_swing`: sets `triggered`, disarms, clears
/// `recent_club`, and never emits `BackendCommand::SendShot`.
#[test]
fn dry_swing_9047_sets_triggered_clears_recent_club_and_never_forwards_shot() {
    let (_guard, client, mut cmd_rx) = test_client();
    let mut chain = RdcChain::new();
    client.set_armed(true);
    {
        let mut guard = client.pending_shot.lock().unwrap();
        guard.recent_club = Some((
            Instant::now(),
            RdcClubData {
                club_speed: Some(42.0),
                ..RdcClubData::default()
            },
        ));
    }

    let envelope = json!({
        "EventID": 9047,
        "Data": { "ClubSpeed": 40.0, "ValidDrySwingParams": true }
    });
    client.handle_dry_swing(&mut chain, &envelope);

    assert!(chain.triggered);
    assert!(!client.is_armed());
    assert!(
        client.pending_shot.lock().unwrap().recent_club.is_none(),
        "dry swing must clear recent_club"
    );
    assert!(
        cmd_rx.try_recv().is_err(),
        "dry swing must never emit SendShot"
    );

    let dry: RdcDrySwing = serde_json::from_value(rdc_payload_of(&envelope)).expect("parses");
    assert_eq!(round1(dry.club_speed * MS_TO_MPH), 89.5);
    assert_eq!(dry.valid_dry_swing_params, Some(true));
    assert!(!is_valid_rdc_shot(&RdcShotParameters::default()));
}

#[test]
fn rf1d_auto_rearm_on_2008_after_shot_and_respects_user_disarm() {
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.in_session = true;
    // The user/simulator asked for the ARM: a post-shot 2008 re-arms it.
    chain.arm_requested = true;

    assert_eq!(apply_device_state(&mut chain, 5), Some(false));
    assert!(chain.triggered);

    let was_triggered = chain.triggered;
    chain.triggered = false;
    assert!(rf1d_auto_rearm(was_triggered, &chain));

    chain.user_disarmed = true;
    assert!(!rf1d_auto_rearm(true, &chain));
    chain.user_disarmed = false;

    assert!(!rf1d_auto_rearm(false, &chain));

    // Never armed on its own: without a user/simulator ARM request a shot
    // leaves the device disarmed.
    let mut unrequested = RdcChain::new();
    unrequested.stage = ChainStage::Ready;
    unrequested.in_session = true;
    unrequested.triggered = true;
    assert!(!rf1d_auto_rearm(true, &unrequested));

    let mut pre_handshake = RdcChain::new();
    pre_handshake.stage = ChainStage::Handshake;
    pre_handshake.in_session = true;
    pre_handshake.arm_requested = true;
    assert!(!rf1d_auto_rearm(true, &pre_handshake));

    chain.halted = true;
    assert!(!rf1d_auto_rearm(true, &chain));
    chain.halted = false;
    chain.in_session = false;
    assert!(!rf1d_auto_rearm(true, &chain));

    chain.in_session = true;
    chain.triggered = true;
    assert_eq!(apply_device_state(&mut chain, 4), Some(true));
    assert!(!chain.triggered);
    assert_eq!(apply_device_state(&mut chain, 2), Some(false));
    assert_eq!(apply_device_state(&mut chain, 9), None);
}

/// The round-ended cancel ([`RdcOutbound::CancelRearm`], sent by 203 and by
/// the simulator-gone / Disconnect disarms): shot, 200, 203, then 2008 — the
/// unit stays disarmed; the next arm request (201 or a manual ARM) arms it
/// again, and a queued or retried ARM goes with the cancel.
#[test]
fn a_round_end_cancel_stops_the_post_shot_rearm_until_the_next_arm() {
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.in_session = true;
    chain.arm_requested = true; // as request_arm(session intent) leaves it
    chain.pending_arm = true; // an ARM queued for Ready
    chain.arm_attempts = 2; // and one being retried
    chain.triggered = true; // the shot went through

    apply_cancel_rearm(&mut chain);
    assert!(!chain.arm_requested);
    assert!(!chain.pending_arm);
    assert_eq!(chain.arm_attempts, 0);

    // The shot's post-shot `2008` no longer re-arms the unit.
    let was_triggered = chain.triggered;
    chain.triggered = false;
    assert!(!rf1d_auto_rearm(was_triggered, &chain));

    // The next 201 (or a manual ARM) is a fresh request: armed again.
    chain.arm_requested = true;
    chain.user_disarmed = false;
    assert!(rf1d_auto_rearm(was_triggered, &chain));
}

#[test]
fn session_and_club_info_stashed_before_ready_and_club_dr_maps_to_d() {
    for stage in [
        ChainStage::Idle,
        ChainStage::CommSeed,
        ChainStage::Handshake,
        ChainStage::Start,
    ] {
        assert!(!session_sync_ready(stage));
    }
    assert!(session_sync_ready(ChainStage::Ready));

    let mut chain = RdcChain::new();
    let params = SessionInfoParams {
        ball_type: 0,
        session_type: 1,
        barometer: 1013.25,
        temperature: 21.0,
        handedness: 1,
    };
    chain.pending_session_info = Some(params);
    chain.pending_club = Some("DR".to_string());
    assert_eq!(chain.pending_session_info, Some(params));
    let pending = chain.pending_club.take().expect("stashed club");
    assert_eq!(map_gspro_club_to_mlm(&pending), "D");
    assert!(chain.pending_club.is_none());

    assert_eq!(map_gspro_club_to_mlm("DR"), "D");
    assert_eq!(map_gspro_club_to_mlm(" dr "), "D");
    assert_eq!(map_gspro_club_to_mlm("7i"), "7I");
    assert_eq!(map_gspro_club_to_mlm("PW"), "PW");
    // The putter never goes to the unit: it rides as the driver.
    assert_eq!(map_gspro_club_to_mlm("PT"), "D");
    assert_eq!(map_gspro_club_to_mlm("pt"), "D");
}

#[test]
fn normalize_ball_type_remaps_6_to_2() {
    assert_eq!(normalize_ball_type(6), 2);
    assert_eq!(normalize_ball_type(0), 0);
    assert_eq!(normalize_ball_type(2), 2);
    assert_eq!(normalize_ball_type(5), 5);

    let params = SessionInfoParams {
        ball_type: 6,
        session_type: 0,
        barometer: 1013.25,
        temperature: 21.0,
        handedness: 1,
    };
    let packet = build_session_info_packet("", 1, params, false).expect("build");
    let parsed: Value = serde_json::from_str(&packet).expect("valid json");
    assert_eq!(
        parsed.get("Data").and_then(|d| d.get("BallType")),
        Some(&json!(2))
    );
}

#[test]
fn sleep_2025_prepends_10006_wakeup_before_10004_arm() {
    let mut chain = RdcChain::new();
    apply_sleep_event(&mut chain);
    assert!(chain.sleeping);

    let mut outbox = Vec::new();
    assert!(push_wakeup_if_asleep(&mut chain, &mut outbox, 7));
    assert!(!chain.sleeping);
    outbox.push(build_command_packet(
        cmd_arm_device(),
        CMD_NAME_ARM_DEVICE,
        8,
        false,
        json!({}),
    ));

    assert_eq!(outbox.len(), 2);
    let wakeup: Value = serde_json::from_str(&outbox[0]).expect("valid json");
    assert_eq!(wakeup.get("CommandID"), Some(&json!(CMD_WAKEUP_DEVICE)));
    assert_eq!(wakeup.get("CommandID"), Some(&json!(10006)));
    assert_eq!(
        wakeup.get("CommandName").and_then(Value::as_str),
        Some("APICommand::WakeupDevice")
    );
    assert_eq!(wakeup.get("Data"), Some(&json!({})));
    assert_eq!(wakeup.get("IsEncrypted"), Some(&json!(false)));
    let arm: Value = serde_json::from_str(&outbox[1]).expect("valid json");
    assert_eq!(arm.get("CommandID"), Some(&json!(10004)));

    let mut outbox2 = Vec::new();
    assert!(!push_wakeup_if_asleep(&mut chain, &mut outbox2, 9));
    assert!(outbox2.is_empty());
}

#[test]
fn power_off_2024_sets_halt_disconnect() {
    let mut chain = RdcChain::new();
    chain.in_session = true;
    chain.triggered = true;
    apply_power_off_event(&mut chain);
    assert!(!chain.in_session);
    assert!(chain.halt_disconnect);

    let mut chain = RdcChain::new();
    apply_sleep_event(&mut chain);
    assert!(chain.sleeping);
    assert!(!chain.halt_disconnect);
}

#[test]
fn teardown_packets_have_exact_ids_and_empty_data() {
    assert_eq!(cmd_disarm_device(), 10005);
    assert_eq!(CMD_NAME_DISARM_DEVICE, "APICommand::DisarmDevice");
    assert_eq!(CMD_END_SESSION, 10003);
    assert_eq!(CMD_NAME_END_SESSION, "APICommand::EndSession");
    assert_eq!(CMD_DISCONNECT_DEVICE, 1003);
    assert_eq!(CMD_NAME_DISCONNECT_DEVICE, "APICommand::DisconnectDevice");

    for (id, name) in [
        (cmd_disarm_device(), CMD_NAME_DISARM_DEVICE),
        (CMD_END_SESSION, CMD_NAME_END_SESSION),
        (CMD_DISCONNECT_DEVICE, CMD_NAME_DISCONNECT_DEVICE),
    ] {
        let packet = build_command_packet(id, name, 1, false, json!({}));
        let parsed: Value = serde_json::from_str(&packet).expect("valid json");
        assert_eq!(parsed.get("CommandID"), Some(&json!(id)));
        assert_eq!(
            parsed.get("CommandName").and_then(Value::as_str),
            Some(name)
        );
        assert_eq!(parsed.get("Data"), Some(&json!({})));
        assert_eq!(parsed.get("IsEncrypted"), Some(&json!(false)));
    }
}

#[test]
fn disconnect_device_packet_carries_the_native_device_id_payload() {
    let packet = build_disconnect_device_packet(9);
    let parsed: Value = serde_json::from_str(&packet).expect("valid json");
    assert_eq!(parsed.get("CommandID"), Some(&json!(1003)));
    assert_eq!(
        parsed.get("CommandName").and_then(Value::as_str),
        Some("APICommand::DisconnectDevice")
    );
    assert_eq!(parsed.get("CommandNumber"), Some(&json!(9)));
    assert_eq!(parsed.get("Data"), Some(&json!({ "DeviceId": 0 })));
    assert_eq!(parsed.get("IsEncrypted"), Some(&json!(false)));
}

#[test]
fn is_teardown_ack_event_matches_9042_and_2008_by_id_or_name() {
    assert_eq!(
        is_teardown_ack_event(&json!({ "EventID": 9042 })),
        Some(9042)
    );
    assert_eq!(
        is_teardown_ack_event(&json!({ "EventNumber": 2008 })),
        Some(2008)
    );
    assert_eq!(
        is_teardown_ack_event(&json!({ "EventName": "APIEvent::SessionEnded" })),
        Some(9042)
    );
    assert_eq!(
        is_teardown_ack_event(&json!({ "EventName": "APIEvent::DeviceDisarmed" })),
        Some(2008)
    );
    assert_eq!(is_teardown_ack_event(&json!({ "EventID": 9041 })), None);
    assert_eq!(is_teardown_ack_event(&json!({ "EventID": 2007 })), None);
    assert_eq!(
        is_teardown_ack_event(&json!({ "EventName": "APIEvent::SessionStarted" })),
        None
    );
    assert_eq!(is_teardown_ack_event(&json!({ "CommandNumber": 3 })), None);
}

#[test]
fn session_end_ack_is_9042_only_never_a_bare_2008() {
    assert_eq!(
        is_session_end_ack_event(&json!({ "EventID": 9042 })),
        Some(9042)
    );
    assert_eq!(
        is_session_end_ack_event(&json!({ "EventNumber": 9042 })),
        Some(9042)
    );
    assert_eq!(
        is_session_end_ack_event(&json!({ "EventName": "APIEvent::SessionEnded" })),
        Some(9042)
    );
    assert_eq!(
        is_session_end_ack_event(&json!({
            "EventID": 9042,
            "EventName": "APIEvent::SessionEnded"
        })),
        Some(9042)
    );
    assert_eq!(is_session_end_ack_event(&json!({ "EventID": 2008 })), None);
    assert_eq!(
        is_session_end_ack_event(&json!({ "EventName": "APIEvent::DeviceDisarmed" })),
        None
    );
    assert_eq!(is_session_end_ack_event(&json!({ "EventID": 9001 })), None);
    assert_eq!(is_session_end_ack_event(&json!({ "EventID": 9053 })), None);
    assert_eq!(is_session_end_ack_event(&json!({ "EventID": 9041 })), None);
    assert_eq!(is_session_end_ack_event(&json!({})), None);
}

#[test]
fn teardown_plan_skips_endsession_on_halt_disconnect_and_orders_normal_exit() {
    assert_eq!(
        compute_teardown_steps(true, true, true),
        vec![TeardownStep::Popopo]
    );
    assert_eq!(
        compute_teardown_steps(false, false, true),
        vec![TeardownStep::Popopo]
    );
    assert_eq!(
        compute_teardown_steps(true, true, false),
        vec![
            TeardownStep::Disarm,
            TeardownStep::EndSession,
            TeardownStep::DisconnectDevice,
            TeardownStep::Popopo,
        ]
    );
    assert_eq!(
        compute_teardown_steps(false, false, false),
        vec![TeardownStep::DisconnectDevice, TeardownStep::Popopo]
    );
    assert_eq!(
        compute_teardown_steps(true, false, false),
        vec![
            TeardownStep::Disarm,
            TeardownStep::DisconnectDevice,
            TeardownStep::Popopo,
        ]
    );
    assert_eq!(
        compute_teardown_steps(false, true, false),
        vec![
            TeardownStep::EndSession,
            TeardownStep::DisconnectDevice,
            TeardownStep::Popopo,
        ]
    );
}

#[test]
fn unacked_endsession_forces_disarm_recovery_before_disconnect_device() {
    assert_eq!(end_session_followup(true), EndSessionFollowup::Done);
    assert_eq!(
        end_session_followup(false),
        EndSessionFollowup::ForceDisarmThenEndSession
    );
}

#[test]
fn teardown_timing_constants_match_the_live_findings() {
    assert_eq!(END_SESSION_MAX_ATTEMPTS, 3);
    assert!(END_SESSION_WAIT_PER_ATTEMPT >= Duration::from_secs(3));
    assert_eq!(END_SESSION_RETRY_PAUSE, Duration::from_secs(1));
    assert!(DISARM_TEARDOWN_WAIT >= Duration::from_secs(2));
    assert!(DISCONNECT_FLUSH_DELAY >= Duration::from_millis(900));
    assert!(DISCONNECT_FLUSH_DELAY <= Duration::from_secs(2));
}

#[test]
fn camera_start_is_gated_on_the_arm_state() {
    assert_eq!(
        camera_start_plan(true, crate::launch_monitor::mlm2pro::alignment::CAMERA_RS),
        CameraStartPlan::SendNow
    );
    assert_eq!(
        camera_start_plan(false, crate::launch_monitor::mlm2pro::alignment::CAMERA_RS),
        CameraStartPlan::QueueAndArmFirst
    );
    assert_eq!(
        camera_start_plan(false, crate::launch_monitor::mlm2pro::alignment::CAMERA_GS),
        CameraStartPlan::SendNow
    );
    assert_eq!(
        camera_start_plan(true, crate::launch_monitor::mlm2pro::alignment::CAMERA_GS),
        CameraStartPlan::DisarmThenStart
    );
}

#[test]
fn camera_slots_cover_rs_and_gs_only() {
    assert_eq!(
        camera_slot(crate::launch_monitor::mlm2pro::alignment::CAMERA_RS),
        Some(0)
    );
    assert_eq!(
        camera_slot(crate::launch_monitor::mlm2pro::alignment::CAMERA_GS),
        Some(1)
    );
    assert_eq!(camera_slot(2), None);
    assert_eq!(camera_slot(255), None);
}

/// Fix 5: `2008 DeviceDisarmed` fires the queued GS alignment start once AND
/// suppresses `rf1d_auto_rearm` in the same outbox.
#[test]
fn device_disarmed_fires_pending_gs_start_once_and_suppresses_rf1d_rearm() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.in_session = true;
    let mut cameras = CameraState::default();

    let mut outbox = Vec::new();
    client.handle_device_disarmed(&mut chain, &mut cameras, &json!({}), &mut outbox);
    assert!(outbox.is_empty());

    // Even when `triggered == true` (post-shot), starting GS alignment must
    // suppress post-shot auto re-arm so we don't emit both 10009(GS) and 10004!
    chain.triggered = true;
    cameras.gs_start_pending = true;
    let mut outbox = Vec::new();
    client.handle_device_disarmed(&mut chain, &mut cameras, &json!({}), &mut outbox);
    assert_eq!(outbox.len(), 1, "2008 fires only GS 10009, not 10004");
    let v: Value = serde_json::from_str(&outbox[0]).unwrap();
    assert_eq!(v["CommandID"], 10009);
    assert_eq!(v["CommandName"], "APICommand::StartCameraStream");
    assert_eq!(v["Data"]["CameraId"], 1);
    assert!(cameras
        .start_pending
        .is_some_and(|(id, _)| id == crate::launch_monitor::mlm2pro::alignment::CAMERA_GS));

    // Consumed: a second disarm without trigger fires nothing.
    let mut outbox = Vec::new();
    client.handle_device_disarmed(&mut chain, &mut cameras, &json!({}), &mut outbox);
    assert!(outbox.is_empty());
}

#[tokio::test]
async fn disconnect_and_wait_returns_immediately_when_not_connected() {
    let (_guard, client, _rx) = test_client();
    assert!(!client.is_connected());

    let result = tokio::time::timeout(
        Duration::from_secs(2),
        client.disconnect_and_wait(Duration::from_millis(50)),
    )
    .await;
    assert!(result.is_ok());
    assert!(!client.is_connected());
}

// ---------------------------------------------------------------------------
// New regression tests for Phase 2 correctness & reliability fixes
// ---------------------------------------------------------------------------

/// Fix 2: deferred-profile handshake repair waits for `2006 DeviceParams` to deliver
/// `Data.Serial` instead of exhausting immediately when entering `Handshake` with
/// `creds = None` and `device_serial = None`.
#[test]
fn deferred_fetch_waits_for_2006_serial_before_exhaustion() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    let mut outbox = Vec::new();

    // Entering Handshake with no creds and no serial arms `step_due` and does NOT
    // trigger `handshake_repair_needed` immediately.
    assert!(!client.send_stage_packet(
        &mut chain,
        ChainStage::Handshake,
        None,
        &[0u8; 32],
        &mut outbox
    ));
    assert!(!chain.handshake_repair_needed);
    assert!(!chain.halted);
    assert!(
        chain.step_due.is_some(),
        "must arm Handshake timeout while waiting for serial"
    );

    // A `2006 DeviceParams` frame WITHOUT a Serial field must keep waiting.
    client.ingest_device_params(
        &json!({ "EventID": 2006, "Data": { "FwVersion": "4.1.19", "State": 2 } }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert!(chain.device_serial.is_none());
    assert!(!chain.handshake_repair_needed);
    assert!(chain.step_due.is_some());

    // Once `2006 DeviceParams` delivers `Data.Serial`, handshake repair triggers!
    client.ingest_device_params(
        &json!({ "EventID": 2006, "Data": { "Serial": "MLM2-UNIT-01", "State": 2 } }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert_eq!(chain.device_serial.as_deref(), Some("MLM2-UNIT-01"));
    assert!(chain.handshake_repair_needed);
    assert!(chain.step_due.is_none());

    // Conversely, if the timeout expires with still no serial, exhaust cleanly.
    let mut timed_out = RdcChain::new();
    timed_out.stage = ChainStage::Handshake;
    let mut outbox2 = Vec::new();
    client.fire_chain_step(&mut timed_out, None, &[0u8; 32], &mut outbox2);
    assert_eq!(timed_out.handshake_phase, HandshakePhase::Exhausted);
    assert!(timed_out.halted);
    assert!(timed_out.step_due.is_none());
}

/// The V3 link block in the device telemetry (as a FW 6.0.9 MLM2PRO sends it
/// over USB) is remembered for the connection; a V2 frame without it is not,
/// and the battery is read from both alike.
#[test]
fn v3_link_telemetry_is_noted_for_the_usb_handoff() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();

    client.ingest_device_params(
        &json!({ "EventID": 2006, "Data": { "BatteryStatus": { "Percentage": 80 }, "State": 1 } }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert!(!client.v3_telemetry_seen(), "a V2 frame");

    client.ingest_device_params(
        &json!({
            "EventID": 2006,
            "Data": {
                "BatteryStatus": { "IsCharging": 0, "Level": 4, "Percentage": 97, "evtID": 2020 },
                "LinkQuality": { "Links": [{ "Drops60s": 0, "Transport": "Cable" }] },
            },
        }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert!(client.v3_telemetry_seen(), "the V3 link block");
    assert_eq!(client.ctx.read_ui(|ui| ui.lm_battery.clone()), "97%");
}

/// Event `2006`'s `BatteryStatus.IsCharging` reaches the shared charging
/// state next to the battery level; a frame that does not mention it changes
/// nothing, so an old unit stays "unknown" instead of claiming "not charging".
#[test]
fn device_params_charging_reaches_the_shared_status() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    let charging = |client: &RdcZmqClient| client.ctx.read_ui(|ui| ui.lm_charging);

    assert_eq!(charging(&client), ChargeState::Unknown);

    client.ingest_device_params(
        &json!({
            "EventID": 2006,
            "Data": { "BatteryStatus": { "Percentage": 80, "IsCharging": 1 } },
        }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert_eq!(charging(&client), ChargeState::Charging);
    assert_eq!(client.ctx.read_ui(|ui| ui.lm_battery.clone()), "80%");

    // Unplugged: the unit says so.
    client.ingest_device_params(
        &json!({
            "EventID": 2006,
            "Data": { "BatteryStatus": { "Percentage": 80, "IsCharging": 0 } },
        }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert_eq!(charging(&client), ChargeState::NotCharging);

    // A frame without the field keeps the last report.
    client.ingest_device_params(
        &json!({ "EventID": 2006, "Data": { "BatteryStatus": { "Percentage": 79 } } }),
        EVT_DEVICE_PARAMS,
        &mut chain,
        None,
    );
    assert_eq!(charging(&client), ChargeState::NotCharging);
    assert_eq!(client.ctx.read_ui(|ui| ui.lm_battery.clone()), "79%");
}

/// Fix 3: `complete_session_ready` sets `in_session = true` and flushes
/// `pending_session_info`, `pending_club` (mapped `DR -> D`), and `pending_arm`
/// via BOTH `handle_session_started` and `advance_chain` from `Start`.
#[test]
fn complete_session_ready_sets_in_session_and_flushes_all_pending_commands() {
    for via_advance_chain in [false, true] {
        let (_guard, client, _rx) = test_client();
        let mut chain = RdcChain::new();
        chain.stage = ChainStage::Start;
        chain.pending_session_info = Some(SessionInfoParams {
            ball_type: 6, // should remap to 2
            session_type: 1,
            barometer: DEFAULT_BAROMETER_HPA,
            temperature: DEFAULT_TEMPERATURE_C,
            handedness: 0,
        });
        chain.pending_club = Some("dr".to_string());
        chain.pending_arm = true;

        let mut outbox = Vec::new();
        if via_advance_chain {
            client.advance_chain(&mut chain, None, &[0u8; 32], &mut outbox, "reply Status=0");
        } else {
            client.handle_session_started(
                &mut chain,
                &mut outbox,
                &json!({ "EventID": 9041 }),
                None,
                &[0u8; 32],
            );
        }

        assert_eq!(chain.stage, ChainStage::Ready);
        assert!(chain.in_session, "in_session must be set on Ready");
        assert!(chain.pending_session_info.is_none());
        assert!(chain.pending_club.is_none());
        assert!(!chain.pending_arm);
        assert_eq!(outbox.len(), 3, "session_info + club_info + arm flushed");

        let p0: Value = serde_json::from_str(&outbox[0]).unwrap();
        assert_eq!(p0["CommandID"], cmd_session_info());
        assert_eq!(p0["Data"]["BallType"], 2);

        let p1: Value = serde_json::from_str(&outbox[1]).unwrap();
        assert_eq!(p1["CommandID"], CMD_SET_GOLF_CLUB_TYPE);
        assert_eq!(p1["Data"]["ClubType"], "D");

        let p2: Value = serde_json::from_str(&outbox[2]).unwrap();
        assert_eq!(p2["CommandID"], cmd_arm_device());
    }
}

/// Fix 4: `fire_queued_arm` never sends pre-handshake; `send_arm` does not clobber
/// `chain.last_cmd` and does not burn a `CommandNumber` when awake.
#[test]
fn arm_grace_never_fires_pre_handshake_and_send_arm_preserves_last_cmd_and_seq() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    chain.last_cmd = Some((10001, CMD_NAME_API_AUTHENTICATE, 2));
    chain.pending_arm = true;

    assert!(!can_fire_queued_arm(ChainStage::Idle, false));
    assert!(!can_fire_queued_arm(ChainStage::CommSeed, false));
    assert!(!can_fire_queued_arm(ChainStage::Handshake, false));
    assert!(can_fire_queued_arm(ChainStage::Start, false));
    assert!(can_fire_queued_arm(ChainStage::Ready, false));
    assert!(!can_fire_queued_arm(ChainStage::Ready, true));

    let mut outbox = Vec::new();
    client.fire_queued_arm(&mut chain, &mut outbox);
    assert!(outbox.is_empty(), "must never send ARM while in Handshake");
    assert!(
        chain.pending_arm,
        "pending_arm stays queued until Start/Ready"
    );

    // Once awake at Ready, `send_arm` consumes exactly ONE CommandNumber (1)
    // and leaves `chain.last_cmd` untouched.
    chain.stage = ChainStage::Ready;
    client.send_arm(&mut chain, &mut outbox);
    assert_eq!(outbox.len(), 1);
    let arm_pkt: Value = serde_json::from_str(&outbox[0]).unwrap();
    assert_eq!(
        arm_pkt["CommandNumber"], 1,
        "awake arm must not burn wakeup seq"
    );
    assert_eq!(
        chain.last_cmd,
        Some((10001, CMD_NAME_API_AUTHENTICATE, 2)),
        "send_arm must not overwrite chain.last_cmd"
    );
}

fn next_shot(
    rx: &mut mpsc::UnboundedReceiver<BackendCommand>,
) -> Option<crate::open_connect::OpenConnectApiMessage> {
    std::iter::from_fn(|| rx.try_recv().ok()).find_map(|cmd| match cmd {
        BackendCommand::SendShot(msg) => Some(*msg),
        _ => None,
    })
}

/// A client with a shot list of its own, which sends split packets or not.
/// `wait` is the club-data wait: the tests that verify the waiting behaviour
/// opt into it, because the setting now defaults to off.
fn shot_client(
    tag: &str,
    split: bool,
    wait: bool,
) -> (
    crate::testdirs::TempDirGuard,
    RdcZmqClient,
    mpsc::UnboundedReceiver<BackendCommand>,
) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    // The guard is returned first so callers bind it first: it drops last,
    // after the context that uses the folder.
    let guard = crate::testdirs::TempDirGuard::new(&format!("rdc-{tag}"));
    let ctx = SharedContext::new_in_dir(guard.path().to_path_buf(), cmd_tx);
    ctx.update_settings(|s| {
        s.open_connect.split_packets = split;
        s.open_connect.wait_for_club_data = wait;
    });
    if split {
        // Split packets follow the simulator that is connected, not the
        // port: stand in for a GSPro session.
        ctx.update_ui(|ui| {
            ui.simulator = Some(crate::open_connect::SimulatorTarget {
                simulator: crate::open_connect::FoundSimulator::GsPro,
                label: "GSPro".to_string(),
                addr: "127.0.0.1".to_string(),
                port: 921,
                owner_pid: 0,
            })
        });
    }
    (guard, RdcZmqClient::new(ctx), cmd_rx)
}

fn ball_event(speed: f64) -> Value {
    json!({
        "EventID": 9044,
        "Data": { "BallSpeed": speed, "ClubSpeed": 40.0, "LaunchAngle": 12.0, "SpinRate": 2500.0 }
    })
}

fn club_event() -> Value {
    json!({
        "EventID": 9046,
        "Data": { "AttackAngle": -4.5, "ClubPath": 1.7, "ClubSpeed": 42.0 }
    })
}

/// The ball flies at once, and the club data follows under the same number.
#[tokio::test]
async fn split_packets_send_the_ball_at_once_and_the_club_later() {
    let (_guard, client, mut rx) = shot_client("split", true, true);
    let mut chain = RdcChain::new();
    client.handle_shot_parameters(&mut chain, &ball_event(60.0));
    let ball = next_shot(&mut rx).expect("no waiting");
    let options = ball.shot_data_options.as_ref().unwrap();
    assert!(options.contains_ball_data && !options.contains_club_data);

    client.handle_club_data(&club_event());
    let club = next_shot(&mut rx).expect("the club data");
    assert!(club.is_club_only());
    assert_eq!(club.shot_number, ball.shot_number);
    let data = club.club_data.unwrap();
    assert_eq!(data.speed, round1(42.0 * MS_TO_MPH));
    assert_eq!((data.angle_of_attack, data.path), (Some(-4.5), Some(1.7)));

    // After the next ball or a dry swing it belongs to something else.
    client.handle_shot_parameters(&mut chain, &ball_event(61.0));
    client.handle_shot_parameters(&mut chain, &ball_event(62.0));
    assert!(next_shot(&mut rx).is_some());
    let last = next_shot(&mut rx).unwrap();
    client.handle_club_data(&club_event());
    assert_eq!(next_shot(&mut rx).unwrap().shot_number, last.shot_number);
    client.handle_shot_parameters(&mut chain, &ball_event(63.0));
    assert!(next_shot(&mut rx).is_some());
    client.handle_dry_swing(&mut chain, &json!({ "Data": { "ClubSpeed": 40.0 } }));
    client.handle_club_data(&club_event());
    assert!(next_shot(&mut rx).is_none());
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// Without `9046`, the simulator still gets the club speed of `9044`.
#[tokio::test]
async fn split_packets_fall_back_to_the_club_speed_of_the_ball_event() {
    let (_guard, client, mut rx) = shot_client("split-late", true, true);
    client.handle_shot_parameters(&mut RdcChain::new(), &ball_event(60.0));
    let ball = next_shot(&mut rx).unwrap();
    tokio::time::sleep(SPLIT_CLUB_WAIT + Duration::from_millis(300)).await;
    let club = next_shot(&mut rx).expect("after the wait");
    assert!(club.is_club_only());
    assert_eq!(club.shot_number, ball.shot_number);
    assert_eq!(club.club_data.unwrap().speed, round1(40.0 * MS_TO_MPH));
    assert!(client.pending_shot.lock().unwrap().split_shot.is_none());
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// No split packets and no club wait (the new default): the shot goes out at
/// once — one packet with the ball data and the club speed the shot event
/// carries — without waiting for the club data. The packet is exactly the
/// no-club-data packet of the waiting path, byte for byte.
#[tokio::test]
async fn without_waiting_the_shot_goes_out_at_once() {
    let (_guard, client, mut rx) = shot_client("nowait", false, false);
    let mut chain = RdcChain::new();
    client.handle_shot_parameters(&mut chain, &ball_event(60.0));
    // At once: the waiting path would leave the channel empty here.
    let shot = next_shot(&mut rx).expect("sent without waiting");
    let options = shot.shot_data_options.as_ref().unwrap();
    assert!(options.contains_ball_data && options.contains_club_data);
    assert!(!shot.is_club_only());
    assert_eq!(
        shot.ball_data.as_ref().unwrap().speed,
        round1(60.0 * MS_TO_MPH)
    );
    assert_eq!(
        shot.club_data.as_ref().unwrap().speed,
        round1(40.0 * MS_TO_MPH)
    );

    // The simulator's JSON equals the waiting path's no-club-data packet:
    // the setting changes when it goes out, never what it contains.
    let parsed: RdcShotParameters =
        serde_json::from_value(rdc_payload_of(&ball_event(60.0))).expect("parses");
    let expected = build_rdc_open_connect_shot(
        shot.shot_number,
        false,
        &parsed,
        None,
        crate::launch_monitor::mlm2pro::settings::BallType::default(),
        super::shots::ClubSource::Shot,
    );
    assert_eq!(
        shot.to_json().unwrap(),
        expected.to_json().unwrap(),
        "the immediate packet is the old no-club-data packet"
    );
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// Club data that arrives after the shot went out updates the stored shot —
/// the simulator hears nothing more, and the club data is not held for the
/// next shot either.
#[tokio::test]
async fn late_club_data_updates_the_record_not_the_simulator() {
    let (_guard, client, mut rx) = shot_client("nowait-late", false, false);
    let mut chain = RdcChain::new();
    client.handle_shot_parameters(&mut chain, &ball_event(60.0));
    let shot = next_shot(&mut rx).expect("sent without waiting");
    // Stored the way the client stores it.
    let record = crate::open_connect::shot_record_from_msg(&shot, &client.ctx, "Success");
    client.ctx.record_shot(record);

    client.handle_club_data(&club_event());
    assert!(
        next_shot(&mut rx).is_none(),
        "the simulator must hear nothing more"
    );
    // The shot-store worker writes the disk part; wait for it.
    client.ctx.drain_shot_store();
    let stored = crate::shot_store::load_shots(&client.ctx.shots_dir())
        .into_iter()
        .find(|s| s.shot.shot_number == shot.shot_number)
        .expect("the shot is stored");
    assert_eq!(stored.shot.attack_angle, Some(-4.5));
    assert_eq!(stored.shot.club_path, Some(1.7));
    assert_eq!(stored.shot.club_speed, round1(42.0 * MS_TO_MPH));
    // And it was consumed: it is not held for the next shot as well.
    assert!(client.pending_shot.lock().unwrap().recent_club.is_none());
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// The simulator has PT selected: the unit was told the driver and echoes
/// the driver back, but the shot is stored as the putter the simulator
/// selected — the wire mapping never touches the app's own club, and no
/// driver-to-putter back-map is invented for it.
#[tokio::test]
async fn a_putt_selected_shot_stays_pt_even_when_the_unit_echoes_driver() {
    let (_guard, client, mut rx) = shot_client("putt-echo", false, false);
    client.ctx.set_gspro_club("PT");
    let mut chain = RdcChain::new();
    // The unit's shot event carries the club it was told: the driver.
    let mut event = ball_event(60.0);
    event["Data"]["ClubType"] = json!("D");
    client.handle_shot_parameters(&mut chain, &event);
    let shot = next_shot(&mut rx).expect("sent without waiting");
    let record = crate::open_connect::shot_record_from_msg(&shot, &client.ctx, "Success");
    assert_eq!(record.club, "PT");
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// The unit sends the club data up to 2.5 s after the ball data.
#[tokio::test]
async fn combined_packet_waits_long_enough_for_the_club_data() {
    assert!(CLUB_MERGE_WAIT >= Duration::from_millis(3500));
    let (_guard, client, mut rx) = shot_client("combined", false, true);
    let mut chain = RdcChain::new();
    client.handle_shot_parameters(&mut chain, &ball_event(60.0));
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(next_shot(&mut rx).is_none(), "still waiting");
    client.handle_club_data(&club_event());
    let shot = next_shot(&mut rx).expect("as soon as it is complete");
    let options = shot.shot_data_options.as_ref().unwrap();
    assert!(options.contains_ball_data && options.contains_club_data);
    assert!(shot.ball_data.is_some());
    assert_eq!(shot.club_data.unwrap().angle_of_attack, Some(-4.5));

    // The session ends while another one waits.
    client.handle_shot_parameters(&mut chain, &ball_event(61.0));
    assert!(next_shot(&mut rx).is_none());
    client.mark_disconnected();
    assert!(next_shot(&mut rx).is_some(), "not lost");
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// The video may be announced while its shot still waits for the club data.
#[tokio::test]
async fn a_video_is_not_given_to_the_shot_before_the_waiting_one() {
    let (_guard, client, mut rx) = shot_client("early-video", false, true);
    let store = |msg| {
        let record = crate::open_connect::shot_record_from_msg(&msg, &client.ctx, "Success");
        client.ctx.record_shot(record);
        client.ctx.latest_shot_id().unwrap()
    };
    let mut chain = RdcChain::new();
    client.handle_shot_parameters(&mut chain, &ball_event(60.0));
    client.handle_club_data(&club_event());
    let first = store(next_shot(&mut rx).unwrap());
    assert_eq!(client.announced_shot_id().await.as_ref(), Some(&first));

    client.handle_shot_parameters(&mut chain, &ball_event(61.0));
    let announced = client.announced_shot_id();
    client.handle_club_data(&club_event());
    let second = store(next_shot(&mut rx).unwrap());
    assert_ne!(first, second);
    assert_eq!(announced.await, Some(second));
    let _ = std::fs::remove_dir_all(&client.ctx.data_dir);
}

/// Fix 7: two shots arriving within the club-merge window immediately
/// flush the displaced first shot instead of silently dropping it.
#[tokio::test]
async fn displaced_pending_shot_is_flushed_immediately_not_dropped() {
    let (_guard, client, mut cmd_rx) = shot_client("displaced", false, true);
    while cmd_rx.try_recv().is_ok() {}
    let mut chain = RdcChain::new();

    let shot1 = json!({
        "EventID": 9044,
        "Data": { "BallSpeed": 60.0, "ClubSpeed": 40.0, "LaunchAngle": 12.0, "SpinRate": 2500.0 }
    });
    let shot2 = json!({
        "EventID": 9044,
        "Data": { "BallSpeed": 70.0, "ClubSpeed": 48.0, "LaunchAngle": 14.0, "SpinRate": 2700.0 }
    });

    client.handle_shot_parameters(&mut chain, &shot1);
    assert!(
        cmd_rx.try_recv().is_err(),
        "first shot waits in the club-merge window"
    );

    client.handle_shot_parameters(&mut chain, &shot2);
    // Displaced shot1 must be emitted synchronously!
    match cmd_rx.try_recv() {
        Ok(BackendCommand::SendShot(msg)) => {
            let speed = msg.ball_data.expect("ball data").speed;
            assert_eq!(speed, round1(60.0 * MS_TO_MPH));
        }
        other => panic!("expected displaced first shot to flush, got {other:?}"),
    }

    // Wait for shot2's timer to flush shot2 as well.
    let patience = CLUB_MERGE_WAIT + Duration::from_secs(1);
    let second = tokio::time::timeout(patience, cmd_rx.recv())
        .await
        .expect("shot2 flush timer");
    match second {
        Some(BackendCommand::SendShot(msg)) => {
            let speed = msg.ball_data.expect("ball data").speed;
            assert_eq!(speed, round1(70.0 * MS_TO_MPH));
        }
        other => panic!("expected second shot to flush, got {other:?}"),
    }
}

/// Fix 8: correlated reply at `Handshake` with `Status: None` does not advance past
/// `Handshake`, and `Status != 0` schedules handshake repair instead of disconnecting.
#[test]
fn handshake_correlated_reply_honours_missing_and_nonzero_status() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    chain.last_cmd = Some((10001, CMD_NAME_API_AUTHENTICATE, 5));
    let mut cameras = CameraState::default();

    // Missing Status at Handshake: stays at Handshake, does not advance.
    let no_status = br#"{"CommandNumber": 5, "Message": "ack"}"#.to_vec();
    let outbox = client.handle_inbound(
        &[no_status],
        "192.168.1.50",
        None,
        &[0u8; 32],
        &mut chain,
        &mut cameras,
    );
    assert!(outbox.is_empty());
    assert_eq!(chain.stage, ChainStage::Handshake);
    assert!(!chain.halted);
    assert!(!chain.halt_disconnect);

    // Non-zero Status at Handshake: schedules handshake repair instead of immediate halt_disconnect.
    let rejected =
        br#"{"CommandNumber": 5, "Status": 4, "Message": "AuthenticationFailed"}"#.to_vec();
    let _ = client.handle_inbound(
        &[rejected],
        "192.168.1.50",
        None,
        &[0u8; 32],
        &mut chain,
        &mut cameras,
    );
    assert_eq!(chain.stage, ChainStage::Handshake);
    assert!(chain.handshake_repair_needed);
    assert!(!chain.halt_disconnect);
}

/// A `9034` during APIAuthenticate with a repair still to come must not show
/// "REQUEST FAILED, TRY AGAIN" — the steady setup text stays — while a
/// failure at `CommSeed` or `Start` is final and shows it.
#[test]
fn command_failed_during_handshake_keeps_the_steady_status() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    let mut cameras = CameraState::default();
    client.ctx.set_lm_status("CONNECTED");

    let failed = json!({
        "EventID": 9034,
        "EventName": "APIEvent::MLMCommandFailed",
        "Data": { "CommandNumber": 3 },
    });
    let _ = inbound(&client, &mut chain, &mut cameras, failed.clone());
    assert_eq!(
        client.ctx.snapshot().lm_status,
        "CONNECTED",
        "a repair is still to come: no failure text yet"
    );
    assert!(chain.handshake_repair_needed);

    // At CommSeed the same failure is final: the text appears and the chain
    // halts.
    chain.stage = ChainStage::CommSeed;
    chain.handshake_repair_needed = false;
    let _ = inbound(&client, &mut chain, &mut cameras, failed);
    assert_eq!(client.ctx.snapshot().lm_status, "REQUEST FAILED, TRY AGAIN");
    assert!(chain.halted);
}

/// Events of an earlier session the unit replays into a new connection must
/// not touch live state until our own chain is Ready: the status stays at its
/// one steady text, nothing arms, no shot is sent, a replayed `9041` does not
/// complete the chain, and once Ready the same events work live again.
#[test]
fn replayed_earlier_session_events_wait_for_our_ready() {
    let (_guard, client, mut cmd_rx) = test_client();
    let mut chain = RdcChain::new();
    client.start_chain(&mut chain);
    let mut cameras = CameraState::default();
    client.ctx.set_lm_status("CONNECTED");

    // The order the unit replayed right after connecting (EventNumbers 77 to
    // 297 in the capture), trimmed to one of each kind.
    let replay = [
        json!({ "EventID": 9041, "EventName": "APIEvent::SessionStarted", "EventNumber": 77 }),
        json!({ "EventID": 2007, "EventName": "APIEvent::DeviceArmed", "EventNumber": 79 }),
        json!({ "EventID": 9043, "EventName": "APIEvent::ShotTriggered", "EventNumber": 116 }),
        json!({ "EventID": 9001, "EventName": "APIEvent::MLMRTSPStreamStopped", "EventNumber": 118, "Data": { "CameraId": 0 } }),
        json!({ "EventID": 9044, "EventName": "APIEvent::ShotParameters", "EventNumber": 121 }),
        json!({ "EventID": 2008, "EventName": "APIEvent::DeviceDisarmed", "EventNumber": 122 }),
        json!({ "EventID": 2007, "EventName": "APIEvent::DeviceArmed", "EventNumber": 232 }),
        json!({ "EventID": 9041, "EventName": "APIEvent::SessionStarted", "EventNumber": 270 }),
        json!({ "EventID": 9042, "EventName": "APIEvent::SessionEnded", "EventNumber": 297 }),
    ];
    for event in &replay {
        let ids = inbound(&client, &mut chain, &mut cameras, event.clone());
        assert!(ids.is_empty(), "nothing goes to the simulator before Ready");
        assert_eq!(
            chain.stage,
            ChainStage::CommSeed,
            "a replayed 9041 does not advance or complete the chain"
        );
        assert!(!chain.in_session);
    }
    let snap = client.ctx.snapshot();
    assert_eq!(
        snap.lm_status, "CONNECTED",
        "the status never flickers to READY or DISARMED"
    );
    assert!(!snap.mlm2pro().native_armed, "a replayed 2007 does not arm");
    assert!(!chain.triggered, "a replayed shot does not trigger");
    assert_eq!(chain.ignored_replay, replay.len() as u32);
    assert!(cmd_rx.try_recv().is_err(), "no shot or command is sent");

    // What the chain still needs during the window keeps working: 2006.
    let params = json!({
        "EventID": 2006,
        "EventName": "APIEvent::DeviceParams",
        "Data": { "FwVersion": "4.1.19", "Serial": "TESTSERIAL", "State": 0,
                  "BatteryStatus": { "Percentage": 75, "IsCharging": 0 } },
    });
    let ids = inbound(&client, &mut chain, &mut cameras, params);
    assert!(ids.is_empty());
    assert_eq!(chain.device_serial.as_deref(), Some("TESTSERIAL"));
    assert_eq!(chain.ignored_replay, replay.len() as u32);

    // Our StartSession goes out; the live 9041 completes the chain and the
    // summary line's counter is kept.
    chain.stage = ChainStage::Start;
    let ids = inbound(&client, &mut chain, &mut cameras, replay[0].clone());
    assert!(ids.is_empty());
    assert_eq!(chain.stage, ChainStage::Ready);
    assert!(chain.in_session);

    // After Ready the same events are live again.
    let ids = inbound(&client, &mut chain, &mut cameras, replay[1].clone());
    assert!(ids.is_empty());
    let snap = client.ctx.snapshot();
    assert!(snap.mlm2pro().native_armed, "a live 2007 arms");
    assert_eq!(snap.lm_status, "CONNECTED, READY");
    let ids = inbound(&client, &mut chain, &mut cameras, replay[5].clone());
    assert!(ids.is_empty());
    let snap = client.ctx.snapshot();
    assert!(!snap.mlm2pro().native_armed, "a live 2008 disarms");
}

/// The FW 4.1.19 USB run recorded 2026-12-18 23:30:21-23:30:52 (garage
/// ordertest, `appLog-20261219-112848.log`), one complete shot cycle plus
/// the teardown, in the order the unit sent them. The serial is replaced
/// with `TESTSERIAL` and the temperatures rounded; nothing else in these
/// frames is personal. The encrypted `9044`/`9046` (shot and club data)
/// are not here: their wire payload cannot be replayed without the session
/// key, and their readiness effect is the shot activity `9043` and the
/// `2006` State 5 already carry. The `9053 HittingAreaData` frames are the
/// unit's whole telemetry between arm and shot - the alignment overlay and
/// tilt, no ball field; the two FW 4.x runs (33 shots) carry zero `9045`.
const FW4_ARM: &[&str] = &[
    // 23:30:21: State 3, the app's ARM (10004 #11, logged between) and the
    // unit's answer, then the ready re-announcement.
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":3,"Temperature":{"BatteryTemp":18.8,"CpuTemp":48.9,"NpuTemp":45.4},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3159,"IsEncrypted":false}"#,
    r#"{"Data":{"evtID":2007},"DeviceID":0,"EventID":2007,"EventName":"APIEvent::DeviceArmed","EventNumber":3162,"IsEncrypted":false}"#,
    r#"{"EventID":0,"IsEncrypted":false}"#,
];
const FW4_ARMED_TELEMETRY: &[&str] = &[
    // 23:30:23-31: State 4 while the unit stays armed; it repeats 2007 on
    // its own (23:30:25, #3176); one real 9053 of the ~1-2 Hz stream.
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":4,"Temperature":{"BatteryTemp":18.8,"CpuTemp":48.9,"NpuTemp":45.4},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3167,"IsEncrypted":false}"#,
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":4,"Temperature":{"BatteryTemp":18.8,"CpuTemp":48.9,"NpuTemp":45.4},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3174,"IsEncrypted":false}"#,
    r#"{"Data":{"evtID":2007},"DeviceID":0,"EventID":2007,"EventName":"APIEvent::DeviceArmed","EventNumber":3176,"IsEncrypted":false}"#,
    r#"{"Data":{"evtID":9053,"gsNarrowrx1":364,"gsNarrowrx2":178,"gsNarrowrx3":185,"gsNarrowrx4":349,"gsNarrowry1":542,"gsNarrowry2":543,"gsNarrowry3":496,"gsNarrowry4":495,"gsrx1":379,"gsrx2":102,"gsrx3":128,"gsrx4":351,"gsry1":584,"gsry2":585,"gsry3":494,"gsry4":493,"isDevicePlaced":true,"narrowrx1":1017,"narrowrx2":942,"narrowrx3":945,"narrowrx4":1010,"narrowry1":1104,"narrowry2":1104,"narrowry3":1085,"narrowry4":1084,"rx1":1022,"rx2":912,"rx3":923,"rx4":1010,"ry1":1120,"ry2":1121,"ry3":1085,"ry4":1084,"tiltAngleStatus":"OK","tiltAngleStatusScore":0.168,"tiltMaxLineY":540,"tiltMinLineY":440,"x1":967,"x2":967,"y1":1120,"y2":1085},"DeviceID":0,"EventID":9053,"EventName":"APIEvent::HittingAreaData","EventNumber":3147,"IsEncrypted":false}"#,
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":4,"Temperature":{"BatteryTemp":18.8,"CpuTemp":48.9,"NpuTemp":45.4},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3183,"IsEncrypted":false}"#,
];
const FW4_TRIGGER: &[&str] = &[
    // 23:30:32: the shot.
    r#"{"Data":{"evtID":9043},"DeviceID":0,"EventID":9043,"EventName":"APIEvent::ShotTriggered","EventNumber":3202,"IsEncrypted":false}"#,
];
const FW4_PROCESSING: &[&str] = &[
    // 23:30:33-39: State 5 four times; the cameras stop; the two files are
    // announced; the ready re-announcement. (9044/9046: encrypted.)
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":5,"Temperature":{"BatteryTemp":18.8,"CpuTemp":49.4,"NpuTemp":46.3},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3203,"IsEncrypted":false}"#,
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":5,"Temperature":{"BatteryTemp":18.8,"CpuTemp":49.4,"NpuTemp":46.3},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3204,"IsEncrypted":false}"#,
    r#"{"Data":{"CameraId":0,"evtID":9001},"DeviceID":0,"EventID":9001,"EventName":"APIEvent::MLMRTSPStreamStopped","EventNumber":3206,"IsEncrypted":false}"#,
    r#"{"Data":{"CameraId":1,"evtID":9001},"DeviceID":0,"EventID":9001,"EventName":"APIEvent::MLMRTSPStreamStopped","EventNumber":3207,"IsEncrypted":false}"#,
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":5,"Temperature":{"BatteryTemp":18.8,"CpuTemp":49.4,"NpuTemp":46.3},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3209,"IsEncrypted":false}"#,
    r#"{"Data":{"FileName":"/userdata/riff/videos/RIFF_18_12_2026_23_30_36.mp4","Fps":40,"ShotFrame":121,"evtID":9012},"DeviceID":0,"EventID":9012,"EventName":"APIEvent::MLMFileReady","EventNumber":3210,"IsEncrypted":false}"#,
    r#"{"Data":{"BatteryStatus":{"IsCharging":0,"Level":2,"Percentage":49,"Voltage":7.53,"evtID":2020},"FwVersion":"4.1.19","RemainingShots":0,"Serial":"TESTSERIAL","State":5,"Temperature":{"BatteryTemp":18.8,"CpuTemp":49.4,"NpuTemp":46.3},"evtID":2006},"DeviceID":0,"EventID":2006,"EventName":"APIEvent::DeviceParams","EventNumber":3211,"IsEncrypted":false}"#,
    r#"{"Data":{"FileName":"/userdata/riff/RIFF_18_12_2026_23_30_36.zip","evtID":9002},"DeviceID":0,"EventID":9002,"EventName":"APIEvent::MLMRiffReady","EventNumber":3212,"IsEncrypted":false}"#,
    r#"{"EventID":0,"IsEncrypted":false}"#,
];
const FW4_DISARM: &[&str] = &[
    // 23:30:39: the post-shot disarm. The app's auto re-arm (10004 #13,
    // logged between the two frames) follows the disarm; the unit's new
    // ARM ack arrives 23:30:40 with one 9053 in between.
    r#"{"Data":{"evtID":2008},"DeviceID":0,"EventID":2008,"EventName":"APIEvent::DeviceDisarmed","EventNumber":3213,"IsEncrypted":false}"#,
];
const FW4_REARM: &[&str] = &[
    // One of the run's 9053 frames (the stream never stops), then the
    // unit's new ARM ack for the auto re-arm.
    r#"{"Data":{"evtID":9053,"gsNarrowrx1":364,"gsNarrowrx2":178,"gsNarrowrx3":185,"gsNarrowrx4":349,"gsNarrowry1":542,"gsNarrowry2":543,"gsNarrowry3":496,"gsNarrowry4":495,"gsrx1":379,"gsrx2":102,"gsrx3":128,"gsrx4":351,"gsry1":584,"gsry2":585,"gsry3":494,"gsry4":493,"isDevicePlaced":true,"narrowrx1":1017,"narrowrx2":942,"narrowrx3":945,"narrowrx4":1010,"narrowry1":1104,"narrowry2":1104,"narrowry3":1085,"narrowry4":1084,"rx1":1022,"rx2":912,"rx3":923,"rx4":1010,"ry1":1120,"ry2":1121,"ry3":1085,"ry4":1084,"tiltAngleStatus":"OK","tiltAngleStatusScore":0.168,"tiltMaxLineY":540,"tiltMinLineY":440,"x1":967,"x2":967,"y1":1120,"y2":1085},"DeviceID":0,"EventID":9053,"EventName":"APIEvent::HittingAreaData","EventNumber":3147,"IsEncrypted":false}"#,
    r#"{"Data":{"evtID":2007},"DeviceID":0,"EventID":2007,"EventName":"APIEvent::DeviceArmed","EventNumber":3216,"IsEncrypted":false}"#,
];
const FW4_TEARDOWN: &[&str] = &[
    // 23:33:50-52 (the Wi-Fi to USB switch): EndSession answered, the
    // device disarms on the way out, the session closes.
    r#"{"Data":{"evtID":9042},"DeviceID":0,"EventID":9042,"EventName":"APIEvent::SessionEnded","EventNumber":3400,"IsEncrypted":false}"#,
    r#"{"Data":{"evtID":2008},"DeviceID":0,"EventID":2008,"EventName":"APIEvent::DeviceDisarmed","EventNumber":3401,"IsEncrypted":false}"#,
];

/// The FW 4.x readiness replayed from the recorded USB run: every transition
/// the unit made in it - arm, the repeated ARM report, the shot trigger, the
/// processing telemetry, the post-shot disarm, the auto re-arm and the
/// teardown - produces the expected simulator fields, in both field modes.
/// The ball never appears: the key stays out.
#[test]
fn the_recorded_fw4_cycle_drives_the_readiness_reports() {
    let (_guard, client, _cmd_rx) = test_client();
    // The file announcements stay announcements: no download in a test.
    client
        .ctx
        .update_settings(|s| s.video.auto_download_shot_videos = false);
    let mut chain = RdcChain::new();
    client.start_chain(&mut chain);
    let mut cameras = CameraState::default();
    client.ctx.set_lm_status("CONNECTED");
    // The live session the log shows at 23:30:21: chain Ready, session
    // started, the ARM asked for (the auto re-arm needs it).
    chain.stage = ChainStage::Ready;
    chain.in_session = true;
    chain.arm_requested = true;

    // The readiness the driver's emitter reports from these flags.
    let fields = |mode| {
        let snap = client.ctx.snapshot();
        let mlm = snap.mlm2pro();
        simulator_fields(
            &fw4_ball_wait(mlm.native_armed, mlm.native_processing),
            mode,
        )
    };
    let mut replay = |frames: &[&str]| -> Vec<u64> {
        let mut ids = Vec::new();
        for frame in frames {
            ids.extend(inbound(
                &client,
                &mut chain,
                &mut cameras,
                serde_json::from_str(frame).expect("a recorded frame"),
            ));
        }
        ids
    };

    // Arm: ready, and never a ball key.
    replay(FW4_ARM);
    let snap = client.ctx.snapshot();
    assert!(snap.mlm2pro().native_armed, "the 2007 arms");
    assert!(!snap.mlm2pro().native_processing);
    assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));
    assert_eq!(fields(StatusFields::ReadyOnly), (true, None));

    // Armed telemetry, the unit's repeated 2007 and the 9053 stream: nothing
    // changes, and the 9053 carries no ball.
    replay(FW4_ARMED_TELEMETRY);
    assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));

    // Trigger: the shot processes, so not ready.
    replay(FW4_TRIGGER);
    let snap = client.ctx.snapshot();
    assert!(!snap.mlm2pro().native_armed, "the shot disarms");
    assert!(snap.mlm2pro().native_processing, "until the next arm");
    assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
    assert_eq!(fields(StatusFields::ReadyOnly), (false, None));

    // Processing: State 5 keeps it; the cameras and the files change nothing.
    replay(FW4_PROCESSING);
    assert!(client.ctx.snapshot().mlm2pro().native_processing);
    assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));

    // Disarm: the cycle ends and the auto re-arm goes out (10004); the
    // unit's new ARM arms it again.
    let ids = replay(FW4_DISARM);
    assert!(ids.contains(&10004), "the post-shot auto re-arm: {ids:?}");
    assert!(!client.ctx.snapshot().mlm2pro().native_processing);
    assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
    replay(FW4_REARM);
    let snap = client.ctx.snapshot();
    assert!(snap.mlm2pro().native_armed, "the re-arm ack arms");
    assert!(!snap.mlm2pro().native_processing);
    assert_eq!(fields(StatusFields::ReadyAndBall), (true, None));

    // Teardown: session ended, disarmed, closed - not ready, no ball.
    replay(FW4_TEARDOWN);
    client.mark_disconnected();
    let snap = client.ctx.snapshot();
    assert!(!snap.mlm2pro().native_armed);
    assert!(!snap.mlm2pro().native_processing);
    assert_eq!(fields(StatusFields::ReadyAndBall), (false, None));
    assert_eq!(fields(StatusFields::ReadyOnly), (false, None));
}

/// The queued ARM behind a slow StartSession: its `2007` ack arrives while the
/// chain is still at Start. It is the ack for the ARM we just sent — not a
/// replay of an earlier session — so it must arm the device and close the
/// window, not be dropped as stale (which raised a false RESTART warning).
#[test]
fn a_queued_arms_own_ack_before_ready_is_not_a_replay() {
    let (_guard, client, _cmd_rx) = test_client();
    let mut chain = RdcChain::new();
    client.start_chain(&mut chain);
    let mut cameras = CameraState::default();
    client.ctx.set_lm_status("CONNECTED");

    // The chain is still at Start (StartSession is slow); the queued ARM's
    // grace elapsed, so the ARM goes out and its 2007 ack window opens.
    chain.stage = ChainStage::Start;
    chain.pending_arm = true;
    let mut outbox = Vec::new();
    client.fire_queued_arm(&mut chain, &mut outbox);
    assert!(chain.arm_attempts > 0, "the ARM is in flight");
    assert!(!chain.pending_arm, "the queued ARM was fired");

    // The unit's 2007 arrives before our chain is Ready.
    let _ids = inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2007, "EventName": "APIEvent::DeviceArmed" }),
    );
    assert_eq!(
        chain.ignored_replay, 0,
        "the ack was not dropped as a replay of an earlier session"
    );
    assert!(
        client.ctx.snapshot().mlm2pro().native_armed,
        "the queued ARM's own ack armed the device"
    );

    // With no ARM in flight, the same 2007 is a replay again: a fresh chain at
    // Start that never sent an ARM still drops it.
    let mut chain = RdcChain::new();
    client.start_chain(&mut chain);
    chain.stage = ChainStage::Start;
    let _ids = inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2007, "EventName": "APIEvent::DeviceArmed" }),
    );
    assert!(
        chain.ignored_replay > 0,
        "a 2007 with no ARM in flight is still a replay"
    );
}

/// Fix 5: `ingest_camera_stopped` uses strict `u8::try_from` and clears
/// `start_pending` for the stopped camera.
#[test]
fn ingest_camera_stopped_validates_u8_and_clears_start_pending() {
    let (_guard, client, _rx) = test_client();
    let mut cameras = CameraState::default();
    cameras.arm_start_pending(crate::launch_monitor::mlm2pro::alignment::CAMERA_RS);

    // Out-of-range u64 (256) would have truncated to 0 (`CAMERA_RS`) under `as u8`.
    client.ingest_camera_stopped(
        &json!({ "EventID": 9001, "Data": { "CameraId": 256 } }),
        &mut cameras,
    );
    assert!(
        cameras.start_pending.is_some(),
        "invalid CameraId=256 must be ignored, not truncated to 0"
    );

    // Valid CameraId=0 clears `start_pending`.
    client.ingest_camera_stopped(
        &json!({ "EventID": 9001, "Data": { "CameraId": 0 } }),
        &mut cameras,
    );
    assert!(cameras.start_pending.is_none());
}

/// The ARM retry constants: 3 attempts, 1000 ms busy pause, and a 10 s wait
/// for `{2007}` after each `10004`.
#[test]
fn arm_retry_budget_matches_rf1a() {
    assert_eq!(ARM_MAX_ATTEMPTS, 3, "ArmDevice is sent at most 3 times");
    assert_eq!(
        ARM_RETRY_PAUSE,
        Duration::from_secs(1),
        "busy retry pause is 1000 ms (04 §1.1)"
    );
    assert_eq!(
        ARM_ACK_WINDOW,
        Duration::from_secs(10),
        "sendCommandWait(10004, {{2007}}, 10s) (01-constants-and-schemas.md §5.3/§8)"
    );
}

/// The pure retry decision honors the ≤3 budget and suppresses retries
/// on user disarm, chain halt, or any non-`Ready` stage.
#[test]
fn arm_retry_decision_respects_budget_and_user_intent() {
    assert!(arm_retry_decision(1, false, false, ChainStage::Ready));
    assert!(arm_retry_decision(2, false, false, ChainStage::Ready));
    assert!(
        !arm_retry_decision(3, false, false, ChainStage::Ready),
        "budget exhausted after 3 attempts"
    );
    assert!(!arm_retry_decision(1, true, false, ChainStage::Ready));
    assert!(!arm_retry_decision(1, false, true, ChainStage::Ready));
    assert!(!arm_retry_decision(1, false, false, ChainStage::Start));
    assert!(!arm_retry_decision(1, false, false, ChainStage::Handshake));
    assert!(!arm_retry_decision(1, false, false, ChainStage::CommSeed));
}

/// Every `send_arm` consumes one attempt and arms the `2007` ack
/// window; the ack-window timeout retries within the budget and gives up
/// (resetting for the next arm sequence) once exhausted.
#[test]
fn send_arm_consumes_attempts_and_retries_within_budget() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    let mut outbox = Vec::new();

    client.send_arm(&mut chain, &mut outbox);
    assert_eq!(chain.arm_attempts, 1);
    assert!(
        chain.arm_ack_due.is_some(),
        "ARM send must arm the ack window"
    );
    assert_eq!(outbox.len(), 1);

    // Two ack-window timeouts -> two bounded retries (attempts 2 and 3).
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(chain.arm_attempts, 2);
    assert_eq!(outbox.len(), 2);
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(chain.arm_attempts, 3);
    assert_eq!(outbox.len(), 3);

    // Fourth fire: budget exhausted -> give up, reset for the next sequence,
    // and NO further packet may be sent.
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(chain.arm_attempts, 0);
    assert_eq!(outbox.len(), 3, "no packet may be sent after the budget");

    // A stale timeout with no arm in flight is a no-op.
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(outbox.len(), 3);
}

/// A user disarm suppresses the ARM retry (and releases the budget);
/// a `9034` rejection naming `ArmDevice` reschedules the fast retry pause.
#[test]
fn arm_retry_suppressed_on_user_disarm_and_rescheduled_on_9034() {
    let (_guard, client, _rx) = test_client();
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.arm_attempts = 1;
    chain.user_disarmed = true;
    let mut outbox = Vec::new();

    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(
        chain.arm_attempts, 0,
        "user-disarmed arm gives up the budget"
    );
    assert!(
        outbox.is_empty(),
        "user-disarmed arm must not send a packet"
    );

    // 9034 naming ArmDevice reschedules the retry via the 1s retry pause.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.arm_attempts = 1;
    let mut cameras = CameraState::default();
    let msg = json!({ "EventID": 9034, "Data": { "CommandID": cmd_arm_device() } });
    client.handle_mlm_command_failed(&mut chain, &mut cameras, &msg);
    assert!(
        chain.arm_ack_due.is_some(),
        "9034 ArmDevice rejection must reschedule the retry pause"
    );
    assert!(!chain.halted, "Ready-stage 9034 must not halt the chain");
}

/// PAR-08: a `9034` rejection naming `ArmDevice` that arrives while the chain
/// is already halted must clear the stale ARM retry budget AND the pending
/// ack-window timer, so a resumed chain cannot inherit a half-spent budget;
/// a non-ARM `9034` while halted must leave the ARM budget untouched.
#[test]
fn arm_9034_while_halted_clears_stale_budget() {
    let (_guard, client, _rx) = test_client();
    let mut cameras = CameraState::default();

    // ARM 9034 while halted: stale budget + pending timer both cleared.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.halted = true;
    chain.arm_attempts = 2;
    chain.arm_ack_due = Some(tokio::time::Instant::now() + ARM_ACK_WINDOW);
    let msg = json!({ "EventID": 9034, "Data": { "CommandID": cmd_arm_device() } });
    client.handle_mlm_command_failed(&mut chain, &mut cameras, &msg);
    assert_eq!(
        chain.arm_attempts, 0,
        "ARM 9034 while halted must clear the stale retry budget"
    );
    assert!(
        chain.arm_ack_due.is_none(),
        "ARM 9034 while halted must clear the ack-window timer"
    );
    assert!(!client.is_armed(), "ARM 9034 must clear armed state");

    // Non-ARM 9034 while halted: the ARM budget is untouched.
    let mut chain = RdcChain::new();
    chain.halted = true;
    chain.arm_attempts = 1;
    let non_arm = json!({ "EventID": 9034, "Data": { "CommandID": cmd_disarm_device() } });
    client.handle_mlm_command_failed(&mut chain, &mut cameras, &non_arm);
    assert_eq!(
        chain.arm_attempts, 1,
        "non-ARM 9034 must not clear the ARM budget"
    );
}

fn ready_chain() -> RdcChain {
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    chain.in_session = true;
    chain
}

/// Feed one device event through the real inbound dispatcher.
fn inbound(
    client: &RdcZmqClient,
    chain: &mut RdcChain,
    cameras: &mut CameraState,
    event: Value,
) -> Vec<u64> {
    let out = client.handle_inbound(
        &[event.to_string().into_bytes()],
        "192.0.2.10",
        None,
        &[0u8; 32],
        chain,
        cameras,
    );
    command_ids(&out)
}

fn command_ids(outbox: &[String]) -> Vec<u64> {
    outbox
        .iter()
        .map(|p| {
            serde_json::from_str::<Value>(p).unwrap()["CommandID"]
                .as_u64()
                .unwrap()
        })
        .collect()
}

#[track_caller]
fn assert_no_arm_in_flight(chain: &RdcChain) {
    assert_eq!(chain.arm_attempts, 0);
    assert!(chain.arm_ack_due.is_none());
    assert!(chain.arm_cmd_number.is_none());
}

/// H2 (a)+(e): arming after a disarm works, with a full budget each time.
#[test]
fn rearm_after_disarm_starts_a_fresh_budget() {
    let (_guard, client, _rx) = test_client();
    let mut chain = ready_chain();
    let mut outbox = Vec::new();

    client.push_disarm_packet(&mut chain, &mut outbox);
    assert!(chain.user_disarmed);
    client.request_arm(&mut chain, &mut outbox);
    assert!(!chain.user_disarmed, "an explicit ARM overrides the disarm");
    assert_eq!(chain.arm_attempts, 1);

    // The retry is live again; before the fix it was suppressed for good.
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(chain.arm_attempts, 3);

    // A repeated request does not inherit the spent budget.
    client.request_arm(&mut chain, &mut outbox);
    assert_eq!(chain.arm_attempts, 1);
    assert_eq!(command_ids(&outbox), [10005, 10004, 10004, 10004, 10004]);
}

/// H2 (b): a user disarm withdraws both an in-flight and a queued ARM.
#[test]
fn user_disarm_withdraws_in_flight_and_queued_arm() {
    let (_guard, client, _rx) = test_client();
    let mut outbox = Vec::new();

    let mut chain = ready_chain();
    client.request_arm(&mut chain, &mut outbox);
    client.push_disarm_packet(&mut chain, &mut outbox);
    assert_no_arm_in_flight(&chain);

    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    client.request_arm(&mut chain, &mut outbox);
    assert!(chain.pending_arm && chain.arm_due.is_some());
    client.push_disarm_packet(&mut chain, &mut outbox);
    assert!(!chain.pending_arm && chain.arm_due.is_none());
}

/// H2 (b)-(d): every device event that supersedes the ARM ends its sequence,
/// and none of them makes the app send anything.
#[test]
fn device_events_cancel_the_pending_arm_retry() {
    let (_guard, client, _rx) = test_client();
    for event in [
        json!({ "EventID": 2007 }),
        json!({ "EventID": 2008 }),
        json!({ "EventID": 2006, "Data": { "State": 4 } }),
        json!({ "EventID": 2006, "Data": { "State": 5 } }),
        json!({ "EventID": 2025 }),
        json!({ "EventID": 2024 }),
        json!({ "EventID": 2001 }),
        json!({ "EventID": 9042 }),
        json!({ "EventID": 9043 }),
    ] {
        let mut chain = ready_chain();
        let mut cameras = CameraState::default();
        let mut outbox = Vec::new();
        client.request_arm(&mut chain, &mut outbox);
        assert_eq!(chain.arm_attempts, 1);

        let sent = inbound(&client, &mut chain, &mut cameras, event.clone());
        assert!(sent.is_empty(), "{event} sent {sent:?}");
        assert_no_arm_in_flight(&chain);

        // A timer that had already fired is harmless too.
        let mut late = Vec::new();
        client.handle_arm_ack_timeout(&mut chain, &mut late);
        assert!(late.is_empty(), "{event} left a live retry");
    }

    // Disarmed telemetry is not an answer to the ARM: keep waiting for 2007.
    let mut chain = ready_chain();
    client.request_arm(&mut chain, &mut Vec::new());
    let idle = json!({ "EventID": 2006, "Data": { "State": 3 } });
    inbound(&client, &mut chain, &mut CameraState::default(), idle);
    assert_eq!(chain.arm_attempts, 1);
    assert!(chain.arm_ack_due.is_some());
}

/// H2 (d): a sleeping device is not woken by a leftover or queued ARM, but an
/// explicit one still wakes it first.
#[test]
fn sleep_drops_arm_but_an_explicit_arm_still_wakes_the_device() {
    let (_guard, client, _rx) = test_client();
    let mut chain = ready_chain();
    chain.pending_arm = true;
    let mut cameras = CameraState::default();
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2025 }),
    );
    assert!(chain.sleeping && !chain.pending_arm);

    let mut outbox = Vec::new();
    client.request_arm(&mut chain, &mut outbox);
    assert_eq!(command_ids(&outbox), [10006, 10004]);
}

/// H2 (b): starting the GS alignment camera cancels an ARM on every path:
/// device not armed yet (start now) and device armed (disarm first).
#[test]
fn gs_camera_start_cancels_the_pending_arm() {
    use crate::launch_monitor::mlm2pro::alignment::CAMERA_GS;
    let (_guard, client, _rx) = test_client();

    let mut chain = ready_chain();
    let mut cameras = CameraState::default();
    client.request_arm(&mut chain, &mut Vec::new());
    let mut outbox = Vec::new();
    client.handle_start_camera_stream(CAMERA_GS, &mut chain, &mut cameras, &mut outbox);
    assert_eq!(command_ids(&outbox), [10009]);
    assert_no_arm_in_flight(&chain);

    let mut chain = ready_chain();
    let mut cameras = CameraState::default();
    client.request_arm(&mut chain, &mut Vec::new());
    client.set_armed(true);
    let mut outbox = Vec::new();
    client.handle_start_camera_stream(CAMERA_GS, &mut chain, &mut cameras, &mut outbox);
    assert_eq!(command_ids(&outbox), [10005]);
    assert_no_arm_in_flight(&chain);
    let sent = inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2008 }),
    );
    assert_eq!(sent, [10009], "2008 releases the GS start and nothing else");

    // Closing the wizard arms again; its own disarm must not suppress that.
    let mut outbox = Vec::new();
    client.request_arm(&mut chain, &mut outbox);
    assert_eq!(command_ids(&outbox), [10004]);
    assert!(!chain.user_disarmed);
}

/// Cancelling the retry on `State=4` must not strand an RS camera start that is
/// waiting for a `2007` which was lost.
#[test]
fn armed_telemetry_releases_queued_rs_camera_but_not_a_pending_gs_start() {
    use crate::launch_monitor::mlm2pro::alignment::CAMERA_RS;
    let (_guard, client, _rx) = test_client();
    let armed = json!({ "EventID": 2006, "Data": { "State": 4 } });

    let mut chain = ready_chain();
    let mut cameras = CameraState::default();
    let mut outbox = Vec::new();
    client.handle_start_camera_stream(CAMERA_RS, &mut chain, &mut cameras, &mut outbox);
    assert_eq!(command_ids(&outbox), [10004]);
    assert_eq!(
        inbound(&client, &mut chain, &mut cameras, armed.clone()),
        [10009]
    );
    assert!(inbound(&client, &mut chain, &mut cameras, armed.clone()).is_empty());

    let mut cameras = CameraState {
        gs_start_pending: true,
        ..Default::default()
    };
    assert!(inbound(&client, &mut chain, &mut cameras, armed).is_empty());
    assert!(
        cameras.gs_start_pending,
        "stale State=4 must not drop the GS handshake"
    );
}

/// Replies correlated to the `10004`: busy retries after the pause, any other
/// failure stops, success keeps waiting for `2007`.
#[test]
fn arm_reply_status_follows_the_retry_rule() {
    let (_guard, client, _rx) = test_client();
    let reply = |chain: &mut RdcChain, status: i64| {
        let number = chain.arm_cmd_number.expect("ARM in flight");
        inbound(
            &client,
            chain,
            &mut CameraState::default(),
            json!({ "CommandNumber": number, "Status": status }),
        )
    };

    let mut chain = ready_chain();
    client.request_arm(&mut chain, &mut Vec::new());
    reply(&mut chain, 0);
    assert_eq!(chain.arm_attempts, 1);
    reply(&mut chain, 8);
    let due = chain.arm_ack_due.expect("busy schedules a retry");
    assert!(due <= tokio::time::Instant::now() + ARM_RETRY_PAUSE);
    assert_eq!(chain.arm_attempts, 1);

    reply(&mut chain, -1);
    assert_no_arm_in_flight(&chain);
    assert!(!chain.halted, "a failed ARM does not end the session");
}

/// M3: while a repair rung is wanted, the ladder only builds a future; it
/// neither blocks nor touches link data until the outcome is applied.
#[test]
fn handshake_repair_ladder_exhausts_without_a_future_when_nothing_is_left() {
    let (_guard, client, _rx) = test_client();

    // No link data and no serial: nothing to try.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    assert!(client
        .begin_handshake_repair(&mut chain, None, "192.0.2.10")
        .is_none());
    assert!(chain.halted);
    assert_eq!(chain.handshake_phase, HandshakePhase::Exhausted);

    // Last rung already used.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    chain.handshake_phase = HandshakePhase::FreshBootstrapAfterCoap;
    chain.device_serial = Some("SERIAL".into());
    assert!(client
        .begin_handshake_repair(&mut chain, None, "192.0.2.10")
        .is_none());
    assert!(chain.halted);

    // Cached link data: a rung is available.
    let creds = LinkProfile {
        comm_seed: "c".into(),
        exchange_blob: "d".into(),
        ..Default::default()
    };
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Handshake;
    assert!(client
        .begin_handshake_repair(&mut chain, Some(&creds), "192.0.2.10")
        .is_some());
    assert!(!chain.halted);
    assert_eq!(
        chain.handshake_phase,
        HandshakePhase::Cached,
        "phase moves only on success"
    );
}

fn client_with_gate(gate: bool, headless: bool) -> RdcZmqClient {
    let (_guard, mut client, _rx) = test_client();
    client.ctx = client.ctx.with_headless(headless);
    let mut ui = client.ctx.ui.lock().unwrap();
    std::sync::Arc::make_mut(&mut ui.settings)
        .video
        .alignment_gate_enabled = gate;
    drop(ui);
    client.ctx.set_native_rhost_connected(true);
    client
}

/// The gate holds the ARM and prompts once per connection; FW 4.1.19 repeats
/// `9041` after each disarm, which must not prompt again.
#[test]
fn alignment_gate_holds_the_arm_and_prompts_once() {
    let client = client_with_gate(true, false);
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    let mut cameras = CameraState::default();

    let started = json!({ "EventID": 9041 });
    assert!(inbound(&client, &mut chain, &mut cameras, started.clone()).is_empty());
    assert_eq!(chain.stage, ChainStage::Ready);
    assert_no_arm_in_flight(&chain);
    let snap = client.ctx.snapshot();
    assert!(snap.awaiting_alignment() && snap.mlm2pro().native_rhost_connected);
    assert_eq!(snap.alignment_prompt_seq, 1);
    assert_eq!(
        snap.lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT
    );

    // Page 1: the unit is disarmed, so Impact Vision starts without a 10005.
    let mut outbox = Vec::new();
    client.handle_start_camera_stream(1, &mut chain, &mut cameras, &mut outbox);
    assert_eq!(command_ids(&outbox), [10009]);

    for event in [started, json!({ "EventID": 2008 })] {
        assert!(inbound(&client, &mut chain, &mut cameras, event).is_empty());
    }
    let snap = client.ctx.snapshot();
    assert_eq!(snap.alignment_prompt_seq, 1, "one prompt per connection");
    assert_eq!(
        snap.lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT
    );

    // "Start Session": both streams stop, then the ARM goes out.
    let mut outbox = Vec::new();
    client.handle_stop_all_camera_streams(&mut cameras, &mut outbox);
    assert!(client.ctx.take_awaiting_alignment());
    client.request_arm(&mut chain, &mut outbox);
    assert_eq!(command_ids(&outbox), [10010, 10010, 10004]);
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2007 }),
    );
    assert!(!client.ctx.awaiting_alignment());
    assert!(client.is_armed());
}

/// The status follows the confirmed ARM state however it arrives: a `2007`
/// lost on the wire is reconciled by `2006 DeviceParams State` exactly like
/// the ack itself — once the session chain is complete and no alignment hold
/// waits for the user.
#[test]
fn the_status_follows_the_armed_state_however_it_is_confirmed() {
    let client = client_with_gate(true, false);
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    let mut cameras = CameraState::default();

    // Session ready behind the alignment gate: ALIGN until Start Session.
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 9041 }),
    );
    assert_eq!(chain.stage, ChainStage::Ready);
    assert_eq!(
        client.ctx.snapshot().lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT
    );

    // The unit arms itself but the `2007` is lost: `2006 State=4`
    // reconciles the flag; the hold keeps the status until Start Session.
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2006, "Data": { "State": 4 } }),
    );
    assert!(client.is_armed());
    assert_eq!(
        client.ctx.snapshot().lm_status,
        crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT,
        "the hold waits for the user"
    );

    // Start Session: the hold drops, and the next `2006` reads READY.
    assert!(client.ctx.take_awaiting_alignment());
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2006, "Data": { "State": 4 } }),
    );
    assert_eq!(client.ctx.snapshot().lm_status, "CONNECTED, READY");

    // Disarmed again without a `2008`: the status follows down too.
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2006, "Data": { "State": 3 } }),
    );
    assert!(!client.is_armed());
    assert_eq!(client.ctx.snapshot().lm_status, "CONNECTED, DISARMED");
}

/// An ARM the unit never answers: the ack window's expiry raises the restart
/// warning — message only, the retry ladder unchanged, no command from the
/// warning — and any confirmation, a new session or a disarm clears it. A
/// busy reply is an answer, so it never raises the warning.
#[test]
fn an_unanswered_arm_warns_and_any_confirmation_clears_it() {
    let client = client_with_gate(false, false);
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    let mut cameras = CameraState::default();
    let mut outbox = Vec::new();

    // The ARM goes out; its ack window opens. No warning yet.
    client.request_arm(&mut chain, &mut outbox);
    assert_eq!(command_ids(&outbox), [10004]);
    assert!(!client.ctx.snapshot().arm_unconfirmed);

    // Three windows expire without an answer: the warning goes up on the
    // first expiry, and the ladder retries exactly as before it existed —
    // the original ARM plus two retries, and nothing the warning added.
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert!(
        client.ctx.snapshot().arm_unconfirmed,
        "the unit never answered"
    );
    assert_eq!(command_ids(&outbox), [10004; 2], "the ladder is unchanged");
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert_eq!(command_ids(&outbox), [10004; 3]);
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert!(client.ctx.snapshot().arm_unconfirmed);
    assert_eq!(command_ids(&outbox), [10004; 3], "giving up sends nothing");

    // `2007` clears the warning.
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2007 }),
    );
    assert!(!client.ctx.snapshot().arm_unconfirmed);
    assert!(client.is_armed());

    // Raised again, then cleared by `2008`.
    client.request_arm(&mut chain, &mut outbox);
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert!(client.ctx.snapshot().arm_unconfirmed);
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2008 }),
    );
    assert!(!client.ctx.snapshot().arm_unconfirmed);

    // Raised again, then cleared by a new session (`9041`): the unit is
    // answering again whatever happened before it.
    client.request_arm(&mut chain, &mut outbox);
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert!(client.ctx.snapshot().arm_unconfirmed);
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 9041 }),
    );
    assert!(!client.ctx.snapshot().arm_unconfirmed);

    // Raised again, then cleared by a late `2006` State 4: the GAP-04
    // reconciliation proves the ARM took effect even though the `2007` was
    // lost, so the restart warning comes down while the unit is READY.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    let mut outbox = Vec::new();
    client.request_arm(&mut chain, &mut outbox);
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert!(client.ctx.snapshot().arm_unconfirmed);
    inbound(
        &client,
        &mut chain,
        &mut cameras,
        json!({ "EventID": 2006, "Data": { "State": 4 } }),
    );
    assert!(
        !client.ctx.snapshot().arm_unconfirmed,
        "the late 2006 proves the ARM took effect"
    );

    // A busy reply is an answer: no warning, the ladder just pauses.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Ready;
    let mut outbox = Vec::new();
    client.request_arm(&mut chain, &mut outbox);
    client.handle_arm_reply(&mut chain, Some(8));
    client.handle_arm_ack_timeout(&mut chain, &mut outbox);
    assert!(!client.ctx.snapshot().arm_unconfirmed, "busy is an answer");
}

/// `AlignmentGateEnabled = true`: neither a simulator `201` (early or late)
/// nor a camera preview gets the session past the alignment prompt.
#[test]
fn gate_on_automatic_arms_never_skip_the_alignment() {
    use crate::launch_monitor::mlm2pro::alignment::CAMERA_RS;
    for stage in [
        ChainStage::CommSeed,
        ChainStage::Handshake,
        ChainStage::Start,
    ] {
        let client = client_with_gate(true, false);
        let mut chain = RdcChain::new();
        chain.stage = stage;
        let mut cameras = CameraState::default();
        let mut outbox = Vec::new();
        client.request_auto_arm(&mut chain, &mut outbox);
        client.request_preview_arm(&mut chain, &mut outbox);
        client.handle_start_camera_stream(CAMERA_RS, &mut chain, &mut cameras, &mut outbox);
        assert!(outbox.is_empty() && !chain.pending_arm && chain.arm_due.is_none());

        chain.stage = ChainStage::Start;
        let started = json!({ "EventID": 9041 });
        assert!(inbound(&client, &mut chain, &mut cameras, started).is_empty());
        assert!(client.ctx.awaiting_alignment(), "held from {stage:?}");
        assert_eq!(client.ctx.snapshot().alignment_prompt_seq, 1);

        // While holding, only the preview may arm, and it keeps the hold.
        client.request_auto_arm(&mut chain, &mut outbox);
        assert!(outbox.is_empty());
        assert!(
            client.ctx.take_simulator_ready_dropped(),
            "the dropped ready is remembered for Start Session"
        );
        client.request_preview_arm(&mut chain, &mut outbox);
        assert_eq!(command_ids(&outbox), [10004]);
        inbound(
            &client,
            &mut chain,
            &mut cameras,
            json!({ "EventID": 2007 }),
        );
        assert!(client.ctx.awaiting_alignment());

        // Once the user has started the session, 201 arms as usual.
        client.ctx.take_awaiting_alignment();
        outbox.clear();
        client.request_auto_arm(&mut chain, &mut outbox);
        assert_eq!(command_ids(&outbox), [10004]);
    }
}

/// `AlignmentGateEnabled = false`: no prompt, the session connects DISARMED,
/// and a simulator `201` (early or late) is what arms it.
#[test]
fn gate_off_session_stays_disarmed_until_the_simulator_arms() {
    let client = client_with_gate(false, false);
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    let mut cameras = CameraState::default();
    let mut outbox = Vec::new();
    client.request_auto_arm(&mut chain, &mut outbox);
    // Queued for the session start, not sent pre-Ready.
    assert!(outbox.is_empty());
    assert!(chain.pending_arm);
    let started = json!({ "EventID": 9041 });
    assert_eq!(inbound(&client, &mut chain, &mut cameras, started), [10004]);
    let snap = client.ctx.snapshot();
    assert!(!snap.awaiting_alignment());
    assert_eq!(snap.alignment_prompt_seq, 0);

    client.request_auto_arm(&mut chain, &mut outbox);
    assert_eq!(command_ids(&outbox), [10004]);
}

/// The device is never armed on connect: with the gate off or in `--headless`
/// the ready session stays DISARMED until the user or the simulator arms it.
#[test]
fn session_ready_never_auto_arms_when_the_gate_is_off_or_headless() {
    for (gate, headless) in [(false, false), (false, true), (true, true)] {
        let client = client_with_gate(gate, headless);
        let mut chain = RdcChain::new();
        chain.stage = ChainStage::Start;
        let mut cameras = CameraState::default();
        let sent = inbound(
            &client,
            &mut chain,
            &mut cameras,
            json!({ "EventID": 9041 }),
        );
        assert!(sent.is_empty(), "gate={gate} headless={headless}: {sent:?}");
        assert!(!chain.arm_requested);
        let snap = client.ctx.snapshot();
        assert!(!snap.awaiting_alignment());
        assert_eq!(snap.alignment_prompt_seq, 0);

        // An explicit user ARM at READY arms it.
        let mut outbox = Vec::new();
        client.request_arm(&mut chain, &mut outbox);
        assert_eq!(command_ids(&outbox), [10004]);
        assert!(chain.arm_requested);
    }
}

#[test]
fn session_ready_respects_arm_and_disarm_requests_made_while_connecting() {
    // An explicit ARM wins over the gate, and is sent once.
    let client = client_with_gate(true, false);
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    client.request_arm(&mut chain, &mut Vec::new());
    let mut cameras = CameraState::default();
    let started = json!({ "EventID": 9041 });
    assert_eq!(
        inbound(&client, &mut chain, &mut cameras, started.clone()),
        [10004]
    );
    assert!(!client.ctx.awaiting_alignment());

    // The queued ARM already left on its grace timer: no second one.
    let client = client_with_gate(false, false);
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    client.request_arm(&mut chain, &mut Vec::new());
    client.fire_queued_arm(&mut chain, &mut Vec::new());
    assert!(inbound(&client, &mut chain, &mut cameras, started.clone()).is_empty());

    // An explicit DISARM is not overridden by the automatic ARM.
    let mut chain = RdcChain::new();
    chain.stage = ChainStage::Start;
    client.push_disarm_packet(&mut chain, &mut Vec::new());
    assert!(inbound(&client, &mut chain, &mut cameras, started).is_empty());
}

/// Where each value of an MLM2PRO shot comes from: the unit measures the
/// speeds and angles; spin is measured only with the RPT ball; the club
/// values follow the `9046` estimation type, and a held club is an
/// estimate.
#[test]
fn rdc_shot_provenance() {
    use crate::launch_monitor::mlm2pro::rdc_zmq::shots::ClubSource;
    use crate::launch_monitor::mlm2pro::settings::BallType;
    use crate::open_connect::Provenance;

    let shot: RdcShotParameters = serde_json::from_value(json!({
        "BallSpeed": 60.0, "ClubSpeed": 40.0, "LaunchAngle": 12.0,
        "LaunchDirection": -1.4, "SpinRate": 2500.0, "SpinAxis": 3.5,
        "ValidShotParams": true
    }))
    .unwrap();

    // The RPT ball: spin measured; back and side computed here are
    // derived; the shot's own club speed is the radar's.
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &shot,
        None,
        BallType::ChromeSoftX,
        ClubSource::Shot,
    );
    let p = msg.provenance;
    assert_eq!(p.ball_speed, Provenance::Measured);
    assert_eq!(p.vla, Provenance::Measured);
    assert_eq!(p.hla, Provenance::Measured);
    assert_eq!(p.total_spin, Provenance::Measured);
    assert_eq!(p.spin_axis, Provenance::Measured);
    assert_eq!(p.back_spin, Provenance::Derived);
    assert_eq!(p.side_spin, Provenance::Derived);
    assert_eq!(p.club_speed, Provenance::Measured);
    assert_eq!(p.face_angle, Provenance::Missing);
    assert_eq!(p.loft, Provenance::Missing);

    // Without the RPT ball, the spin is an estimate.
    let msg =
        build_rdc_open_connect_shot(1, false, &shot, None, BallType::Premium, ClubSource::Shot);
    assert_eq!(msg.provenance.total_spin, Provenance::Estimated);
    assert_eq!(msg.provenance.spin_axis, Provenance::Estimated);
    assert_eq!(msg.provenance.ball_speed, Provenance::Measured);

    // A zero total spin is missing, not a reading.
    let zero: RdcShotParameters = serde_json::from_value(json!({
        "BallSpeed": 60.0, "ClubSpeed": 40.0, "LaunchAngle": 12.0,
        "LaunchDirection": 0.0, "SpinRate": 0.0, "SpinAxis": 0.0
    }))
    .unwrap();
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &zero,
        None,
        BallType::ChromeSoftX,
        ClubSource::Shot,
    );
    assert_eq!(msg.provenance.total_spin, Provenance::Missing);
    assert_eq!(msg.provenance.back_spin, Provenance::Missing);
    assert_eq!(msg.provenance.side_spin, Provenance::Missing);
    assert_eq!(msg.provenance.spin_axis, Provenance::Missing);

    // Club data from the 9046 event follows its estimation type: 0 is
    // what the unit reports for club data it measured.
    let club0 = RdcClubData {
        attack_angle: Some(-4.5),
        club_path: Some(1.7),
        club_data_est_type: Some(0),
        club_speed: Some(42.0),
        club_data_num_gs_obs: None,
        club_data_proj_error: None,
    };
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &shot,
        Some(&club0),
        BallType::ChromeSoftX,
        ClubSource::Event,
    );
    assert_eq!(msg.provenance.attack_angle, Provenance::Measured);
    assert_eq!(msg.provenance.club_path, Provenance::Measured);
    assert_eq!(msg.provenance.club_speed, Provenance::Measured);

    // Any other estimation type stays an estimate.
    let club1 = RdcClubData {
        attack_angle: Some(-4.5),
        club_data_est_type: Some(1),
        ..Default::default()
    };
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &shot,
        Some(&club1),
        BallType::ChromeSoftX,
        ClubSource::Event,
    );
    assert_eq!(msg.provenance.attack_angle, Provenance::Estimated);

    // EstType 3 means the club was not seen: the club drops out and the
    // shot's own fields stand in.
    let with_aoa: RdcShotParameters = serde_json::from_value(json!({
        "BallSpeed": 60.0, "ClubSpeed": 40.0, "LaunchAngle": 12.0,
        "LaunchDirection": 0.0, "SpinRate": 0.0, "SpinAxis": 0.0,
        "AttackAngle": -3.0
    }))
    .unwrap();
    let club3 = RdcClubData {
        attack_angle: Some(-4.5),
        club_data_est_type: Some(3),
        ..Default::default()
    };
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &with_aoa,
        Some(&club3),
        BallType::ChromeSoftX,
        ClubSource::Event,
    );
    assert_eq!(msg.provenance.attack_angle, Provenance::Measured);
    assert_eq!(msg.club_data.unwrap().angle_of_attack, Some(-3.0));

    // A held club from before the shot is an estimate.
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &shot,
        Some(&club0),
        BallType::ChromeSoftX,
        ClubSource::Held,
    );
    assert_eq!(msg.provenance.attack_angle, Provenance::Estimated);
    assert_eq!(msg.provenance.club_path, Provenance::Estimated);

    // A club speed of 0 is missing.
    let no_club_speed: RdcShotParameters = serde_json::from_value(json!({
        "BallSpeed": 60.0, "ClubSpeed": 0.0, "LaunchAngle": 12.0,
        "LaunchDirection": 0.0, "SpinRate": 0.0, "SpinAxis": 0.0
    }))
    .unwrap();
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &no_club_speed,
        None,
        BallType::ChromeSoftX,
        ClubSource::Shot,
    );
    assert_eq!(msg.provenance.club_speed, Provenance::Missing);
}

/// The quality of the `9046` club reading — the estimation type, the
/// number of GS observations, the projection error — rides with the
/// shot's process-only club data for the quality badge, and never
/// appears in the simulator's JSON.
#[test]
fn club_data_quality_rides_with_the_shot_never_with_the_simulator() {
    use crate::launch_monitor::mlm2pro::rdc_zmq::shots::ClubSource;
    use crate::launch_monitor::mlm2pro::settings::BallType;

    let shot: RdcShotParameters = serde_json::from_value(json!({
        "BallSpeed": 60.0, "ClubSpeed": 40.0, "LaunchAngle": 12.0,
        "LaunchDirection": 0.0, "SpinRate": 2500.0, "SpinAxis": 0.0
    }))
    .unwrap();
    // A payload like the unit's `9046`: the two quality fields ride along.
    let club: RdcClubData = serde_json::from_value(json!({
        "AttackAngle": -4.5,
        "ClubPath": 1.7,
        "ClubDataEstType": 0,
        "ClubDataNumGsObs": 7.0,
        "ClubDataProjError": 4.03,
        "ClubSpeed": 42.0
    }))
    .unwrap();
    assert_eq!(club.club_data_est_type, Some(0));
    assert_eq!(club.club_data_num_gs_obs, Some(7.0));
    assert_eq!(club.club_data_proj_error, Some(4.03));

    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &shot,
        Some(&club),
        BallType::ChromeSoftX,
        ClubSource::Event,
    );
    let cd = msg.club_data.as_ref().expect("club data");
    assert_eq!(cd.est_type, Some(0));
    assert_eq!(cd.num_gs_obs, Some(7));
    assert_eq!(cd.proj_error, Some(4.03));
    // The simulator's JSON is byte for byte what it was before.
    let json = msg.to_json().unwrap();
    assert!(!json.contains("NumGsObs"), "{json}");
    assert!(!json.contains("ProjError"), "{json}");
    assert!(!json.contains("EstType"), "{json}");

    // A club the unit never saw (est 3) still carries its provenance:
    // the badge reads it as an estimate.
    let club3: RdcClubData = serde_json::from_value(json!({
        "ClubDataEstType": 3
    }))
    .unwrap();
    let msg = build_rdc_open_connect_shot(
        1,
        false,
        &shot,
        Some(&club3),
        BallType::ChromeSoftX,
        ClubSource::Event,
    );
    assert_eq!(msg.club_data.as_ref().and_then(|c| c.est_type), Some(3));
}
