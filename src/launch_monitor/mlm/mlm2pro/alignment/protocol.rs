//! Camera stream wire constants, packet builders, URL rewriting, and verdict
//! attribution for alignment RTSP feeds.

use serde_json::{json, Value};

/// `MLM2ProCameras.RSCamera` — the radar/"down-the-line" side camera.
pub const CAMERA_RS: u8 = 0;
/// `MLM2ProCameras.GSCamera` — the impact/"GS" side camera.
pub const CAMERA_GS: u8 = 1;

/// `APICommand::StartCameraStream` (wire ID 10009).
pub const CMD_START_CAMERA_STREAM: u32 = 10009;
/// `APICommand::StopCameraStream` (wire ID 10010).
pub const CMD_STOP_CAMERA_STREAM: u32 = 10010;

pub const CMD_NAME_START_CAMERA_STREAM: &str = "APICommand::StartCameraStream";
pub const CMD_NAME_STOP_CAMERA_STREAM: &str = "APICommand::StopCameraStream";

/// `APIEvent::MLMRTSPStreamStarted` (9000).
pub const EVT_RTSP_STREAM_STARTED: i64 = 9000;
/// `APIEvent::MLMRTSPStreamStopped` (9001).
pub const EVT_RTSP_STREAM_STOPPED: i64 = 9001;
/// `APIEvent::MLMAlignmentLine` / `BallAlignmentData` (9045).
pub const EVT_BALL_ALIGNMENT: i64 = 9045;
/// `APIEvent::HittingAreaData` (9053) — carries the tilt readout and overlay geometry.
pub const EVT_HITTING_AREA: i64 = 9053;

/// How long a `10009 StartCameraStream` request may wait for the device's
/// `9000`/`9034` verdict before it is no longer attributed to an incoming
/// `9034 MLMCommandFailed` (15 s command wait plus 1 s jitter margin).
pub const CAMERA_START_VERDICT_WINDOW: std::time::Duration = std::time::Duration::from_secs(16);

/// Port of the device's RS (radar) RTSP server (`rtsp://<ip>:554/rapsodo/live`).
pub const RTSP_PORT_LIVE: u16 = 554;
/// Path of the RS (radar / down-the-line) live stream on [`RTSP_PORT_LIVE`].
pub const RTSP_PATH_RS: &str = "/rapsodo/live";

/// Port of the device's GS (Impact Vision) RTSP server
/// (`rtsp://<ip>:1554/rapsodo/impact`, streamed while disarmed).
pub const RTSP_PORT_GS: u16 = 1554;
/// Path of the GS (Impact Vision) live stream on [`RTSP_PORT_GS`].
pub const RTSP_PATH_GS: &str = "/rapsodo/impact";

/// Pull the `Data` object out of an event envelope, tolerating a bare payload.
pub(crate) fn data_of(value: &Value) -> &Value {
    value.get("Data").unwrap_or(value)
}

/// One camera's negotiated RTSP stream (`CameraStartedData`).
pub use crate::video::LiveStreamInfo as CameraStreamInfo;

/// Parse a `9000 MLMRTSPStreamStarted` payload.
pub fn parse_camera_started(value: &Value) -> Option<CameraStreamInfo> {
    let data = data_of(value);
    let camera_id = data
        .get("CameraId")
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())?;
    let fps = data
        .get("Fps")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let width = data
        .get("Width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let height = data
        .get("Height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let url = data.get("Url").and_then(Value::as_str)?.to_string();
    Some(CameraStreamInfo {
        camera_id,
        fps,
        width,
        height,
        url,
    })
}

/// Rewrite a `"0.0.0.0"` stream host to the device IP (falling back to the
/// MLM2PRO direct-AP address when the IP is unknown).
pub fn rewrite_stream_url(url: &str, device_ip: Option<&str>) -> String {
    let fallback = device_ip
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0.0.0.0")
        .unwrap_or("192.168.35.1");
    if url.contains("0.0.0.0") {
        url.replacen("0.0.0.0", fallback, 1)
    } else {
        url.to_string()
    }
}

/// `{"CameraId": <0|1>}` — the `StartStopCameraRequest` payload.
pub fn camera_stream_payload(camera_id: u8) -> Value {
    json!({ "CameraId": camera_id })
}

/// Dual-camera switching: the device multiplexes one RTSP stream at a time,
/// so starting one camera requires stopping the *other* camera first whenever
/// the other is active and this one is not.
pub fn camera_switch_needs_stop_other(
    _starting: u8,
    other_active: bool,
    same_active: bool,
) -> bool {
    !same_active && other_active
}

/// Attribute an incoming `9034 MLMCommandFailed` to a pending camera start
/// when it arrives within [`CAMERA_START_VERDICT_WINDOW`] of the request.
/// Returns the camera id to flag, or `None` when no start is pending or the
/// verdict is stale.
pub fn attribute_camera_start_failure(
    pending: Option<(u8, std::time::Instant)>,
    now: std::time::Instant,
) -> Option<u8> {
    let (camera_id, requested_at) = pending?;
    if now.saturating_duration_since(requested_at) <= CAMERA_START_VERDICT_WINDOW {
        Some(camera_id)
    } else {
        None
    }
}

/// Predictable fallback RTSP URL for one camera, used only when the device
/// accepted `10009 StartCameraStream` but never answered with the
/// `9000 MLMRTSPStreamStarted` envelope.
///
/// * RS (`CameraId=0`): `rtsp://<ip>:554/rapsodo/live` (HEVC 768x720@20).
/// * GS (`CameraId=1`): `rtsp://<ip>:1554/rapsodo/impact` (grayscale) — streamed
///   while disarmed after stopping RS.
///
/// Returns `None` when no usable device IP is known.
pub fn fallback_rtsp_url(device_ip: &str, camera_id: u8) -> Option<String> {
    let ip = device_ip.trim();
    if ip.is_empty() || ip == "0.0.0.0" {
        return None;
    }
    match camera_id {
        CAMERA_GS => Some(format!("rtsp://{ip}:{RTSP_PORT_GS}{RTSP_PATH_GS}")),
        // RS (radar) and unknown ids: the RS live stream.
        _ => Some(format!("rtsp://{ip}:{RTSP_PORT_LIVE}{RTSP_PATH_RS}")),
    }
}

/// Build the `10009` / `10010` command packet.
pub fn build_camera_stream_packet(
    start: bool,
    camera_id: u8,
    command_number: u32,
    is_scrambled: bool,
) -> String {
    let (id, name) = if start {
        (CMD_START_CAMERA_STREAM, CMD_NAME_START_CAMERA_STREAM)
    } else {
        (CMD_STOP_CAMERA_STREAM, CMD_NAME_STOP_CAMERA_STREAM)
    };
    crate::launch_monitor::mlm2pro::rdc_zmq::build_command_packet(
        id,
        name,
        command_number,
        is_scrambled,
        camera_stream_payload(camera_id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn camera_ids_and_command_ids_match_wire_constants() {
        assert_eq!(CAMERA_RS, 0);
        assert_eq!(CAMERA_GS, 1);
        assert_eq!(CMD_START_CAMERA_STREAM, 10009);
        assert_eq!(CMD_STOP_CAMERA_STREAM, 10010);
        assert_eq!(EVT_RTSP_STREAM_STARTED, 9000);
        assert_eq!(EVT_RTSP_STREAM_STOPPED, 9001);
        assert_eq!(EVT_HITTING_AREA, 9053);
        assert_eq!(EVT_BALL_ALIGNMENT, 9045);
    }

    #[test]
    fn camera_switch_stops_the_other_camera_only_when_it_is_the_active_one() {
        assert!(
            camera_switch_needs_stop_other(CAMERA_RS, true, false),
            "RS start with GS active must stop GS first"
        );
        assert!(
            camera_switch_needs_stop_other(CAMERA_GS, true, false),
            "GS start with RS active must stop RS first"
        );
        assert!(
            !camera_switch_needs_stop_other(CAMERA_RS, false, false),
            "nothing active: no stop needed"
        );
        assert!(
            !camera_switch_needs_stop_other(CAMERA_RS, true, true),
            "same camera already active: no stop needed"
        );
        assert!(
            !camera_switch_needs_stop_other(CAMERA_GS, false, true),
            "GS already active: no stop needed"
        );
    }

    #[test]
    fn camera_start_failure_is_attributed_only_within_the_verdict_window() {
        let now = std::time::Instant::now();
        assert_eq!(attribute_camera_start_failure(None, now), None);
        assert_eq!(
            attribute_camera_start_failure(
                Some((CAMERA_GS, now - std::time::Duration::from_secs(2))),
                now
            ),
            Some(CAMERA_GS)
        );
        assert_eq!(
            attribute_camera_start_failure(
                Some((CAMERA_RS, now - CAMERA_START_VERDICT_WINDOW)),
                now
            ),
            Some(CAMERA_RS)
        );
        assert_eq!(
            attribute_camera_start_failure(
                Some((
                    CAMERA_RS,
                    now - CAMERA_START_VERDICT_WINDOW - std::time::Duration::from_millis(1)
                )),
                now
            ),
            None
        );
    }

    #[test]
    fn camera_started_payload_is_parsed() {
        let evt = json!({
            "EventID": 9000,
            "Data": {
                "CameraId": 1,
                "Fps": 30,
                "Width": 1280,
                "Height": 720,
                "Url": "rtsp://0.0.0.0:8554/live"
            }
        });
        let info = parse_camera_started(&evt).expect("must parse");
        assert_eq!(info.camera_id, CAMERA_GS);
        assert_eq!(info.fps, 30);
        assert_eq!((info.width, info.height), (1280, 720));
        assert_eq!(info.url, "rtsp://0.0.0.0:8554/live");
    }

    #[test]
    fn camera_started_requires_valid_u8_id_and_url() {
        assert!(parse_camera_started(&json!({"Data": {"CameraId": 0}})).is_none());
        assert!(parse_camera_started(&json!({"Data": {"Url": "rtsp://x"}})).is_none());
        // Out-of-range CameraId must not silently truncate via `as u8`.
        assert!(parse_camera_started(&json!({
            "Data": { "CameraId": 256, "Url": "rtsp://x" }
        }))
        .is_none());
        // Out-of-range Fps/Width/Height fall back to 0 cleanly rather than truncating.
        let overflow_dims = parse_camera_started(&json!({
            "Data": {
                "CameraId": 0,
                "Fps": (u64::from(u32::MAX)) + 5,
                "Width": (u64::from(u32::MAX)) + 1,
                "Height": 720,
                "Url": "rtsp://x"
            }
        }))
        .expect("must parse");
        assert_eq!(overflow_dims.fps, 0);
        assert_eq!(overflow_dims.width, 0);
        assert_eq!(overflow_dims.height, 720);
    }

    #[test]
    fn zero_host_is_rewritten_to_the_device_ip() {
        assert_eq!(
            rewrite_stream_url("rtsp://0.0.0.0:8554/live", Some("192.0.2.44")),
            "rtsp://192.0.2.44:8554/live"
        );
        assert_eq!(
            rewrite_stream_url("rtsp://0.0.0.0:8554/live", None),
            "rtsp://192.168.35.1:8554/live"
        );
        assert_eq!(
            rewrite_stream_url("rtsp://0.0.0.0/live", Some("  ")),
            "rtsp://192.168.35.1/live"
        );
        assert_eq!(
            rewrite_stream_url("rtsp://192.0.2.9/live", Some("192.0.2.44")),
            "rtsp://192.0.2.9/live"
        );
    }

    #[test]
    fn camera_stream_packet_uses_the_wire_ids_and_payload() {
        let start = build_camera_stream_packet(true, CAMERA_GS, 7, false);
        let v: Value = serde_json::from_str(&start).expect("valid json");
        assert_eq!(v["CommandID"], 10009);
        assert_eq!(v["CommandName"], "APICommand::StartCameraStream");
        assert_eq!(v["CommandNumber"], 7);
        assert_eq!(v["IsEncrypted"], false);
        assert_eq!(v["Data"], json!({ "CameraId": 1 }));

        let stop = build_camera_stream_packet(false, CAMERA_RS, 8, true);
        let v: Value = serde_json::from_str(&stop).expect("valid json");
        assert_eq!(v["CommandID"], 10010);
        assert_eq!(v["CommandName"], "APICommand::StopCameraStream");
        assert_eq!(v["IsEncrypted"], true);
        assert_eq!(v["Data"], json!({ "CameraId": 0 }));
    }

    #[test]
    fn fallback_rtsp_url_matches_the_live_verified_endpoint() {
        assert_eq!(
            fallback_rtsp_url("192.0.2.44", CAMERA_RS).as_deref(),
            Some("rtsp://192.0.2.44:554/rapsodo/live")
        );
        assert_eq!(
            fallback_rtsp_url("192.0.2.44", 9).as_deref(),
            Some("rtsp://192.0.2.44:554/rapsodo/live")
        );
        assert_eq!(
            fallback_rtsp_url("  192.0.2.44 ", CAMERA_RS).as_deref(),
            Some("rtsp://192.0.2.44:554/rapsodo/live")
        );
        assert_eq!(
            fallback_rtsp_url("192.0.2.44", CAMERA_GS).as_deref(),
            Some("rtsp://192.0.2.44:1554/rapsodo/impact")
        );
        assert_eq!(fallback_rtsp_url("", CAMERA_RS), None);
        assert_eq!(fallback_rtsp_url("   ", CAMERA_RS), None);
        assert_eq!(fallback_rtsp_url("0.0.0.0", CAMERA_RS), None);
    }
}
