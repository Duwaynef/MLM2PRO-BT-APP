//! Pre-session alignment: RTSP camera-stream control, unit tilt readout and
//! stabilization, overlay geometry, and the Alignment screen state.
//!
//! Wire behaviour:
//!
//! * `10009` `StartCameraStream` / `10010` `StopCameraStream`, plaintext,
//!   payload `{"CameraId": <0|1>}`, acks `{9000}` / `{9001}` with a 15 s
//!   command timeout.
//! * `9000` `MLMRTSPStreamStarted` carries
//!   `{"CameraId","Fps","Height","Url","Width"}`; `"0.0.0.0"` hosts are
//!   rewritten to the device IP.
//! * Camera IDs: `CAMERA_RS` (`0`) for Shot Vision and `CAMERA_GS` (`1`) for
//!   Impact Vision.
//! * Tilt lives on `9053 HittingAreaData` (~1–2 Hz) and `9045
//!   BallAlignmentData`: `tiltAngleStatus` is the string enum
//!   `OK` / `tiltedTooFront` / `tiltedTooBackwards` / `""` (UNDEFINED) and
//!   `tiltAngleStatusScore` is the signed degree value printed with `"%+.1f"`.
//! * **Level gate:** the Start Session button is gated purely on the device's
//!   `tiltAngleStatus` string (`OK` -> enabled + green;
//!   `tiltedTooFront`/`tiltedTooBackwards` -> disabled + red) while printing
//!   the raw score alongside it.
//! * **Dual-camera switching:** the device exposes one RTSP stream at a time
//!   and never stacks cameras, so switching streams stops the active camera
//!   before starting the other.

mod geometry;
mod protocol;
mod tilt;
mod wizard;

#[allow(unused_imports)]
pub use geometry::{
    dash_intervals, gs_box_segments, gs_center_line_x, gs_narrow_segments,
    parse_ball_position_sample, player_pan_x, rs_box_segments, rs_center_line_x,
    BallPositionSample, BoxUIState, SensorSegment, ALIGNMENT_DESCRIPTION, CENTER_LINE_COLOR,
    GS_BOX_COLOR, GS_BOX_COLOR_NARROW, GS_BOX_DASH_OFF, GS_BOX_DASH_ON, GS_BOX_DASH_PHASE,
    GS_BOX_STROKE_DP, GS_CENTER_LINE_ALPHA, GS_CENTER_STROKE_DP, GS_CORNER_OFFSET, GS_SENSOR_H,
    GS_SENSOR_W, LEGEND_BALL_DATA, LEGEND_BALL_DOT, LEGEND_BAR_BG, LEGEND_CLUB_DATA,
    LEGEND_CLUB_DOT, MAX_DASH_SEGMENTS, RS_BOX_COLOR_BALL, RS_BOX_COLOR_CLUB, RS_BOX_DASH_OFF,
    RS_BOX_DASH_ON, RS_BOX_DASH_PHASE, RS_BOX_STROKE_DP, RS_CENTER_STROKE_DP, RS_SENSOR_CENTER_X,
    RS_SENSOR_H, RS_SENSOR_W,
};
#[allow(unused_imports)]
pub use protocol::{
    attribute_camera_start_failure, build_camera_stream_packet, camera_stream_payload,
    camera_switch_needs_stop_other, fallback_rtsp_url, parse_camera_started, rewrite_stream_url,
    CameraStreamInfo, CAMERA_GS, CAMERA_RS, CAMERA_START_VERDICT_WINDOW,
    CMD_NAME_START_CAMERA_STREAM, CMD_NAME_STOP_CAMERA_STREAM, CMD_START_CAMERA_STREAM,
    CMD_STOP_CAMERA_STREAM, EVT_BALL_ALIGNMENT, EVT_HITTING_AREA, EVT_RTSP_STREAM_STARTED,
    EVT_RTSP_STREAM_STOPPED, RTSP_PATH_GS, RTSP_PATH_RS, RTSP_PORT_GS, RTSP_PORT_LIVE,
};
#[allow(unused_imports)]
pub use tilt::{
    format_level_reading, gauge_indicator_x, level_page_texts, parse_tilt_reading, tilt_freshness,
    TiltFreshness, TiltGate, TiltReading, TiltStabilizer, TiltStatus, GAUGE_BAND_ALPHA,
    GAUGE_BAND_LEFT_END, GAUGE_BAND_RIGHT_START, GAUGE_BAR_COLOR, GAUGE_GREEN_COLOR,
    GAUGE_LABEL_MINUS, GAUGE_LABEL_PLUS, GAUGE_RED_COLOR, LEVEL_ERROR_COLOR, LEVEL_INFO_BACKWARD,
    LEVEL_INFO_FORWARD, LEVEL_INFO_OK, LEVEL_OK_COLOR, LEVEL_WARNING_BACKWARD,
    LEVEL_WARNING_FORWARD, TILT_HYSTERESIS_DEG, TILT_SLOW_DRIFT_MAX_HOLD,
    TILT_STABILIZER_MIN_INTERVAL, TILT_STATUS_DEBOUNCE_SAMPLES,
};
pub use wizard::AlignmentWizard;
