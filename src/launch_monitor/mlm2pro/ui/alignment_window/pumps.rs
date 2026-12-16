//! Live RTSP pump orchestration, restart backoff, bounds-checked camera slot
//! accessors, decode geometry, and stream header formatting.

use super::AlignmentWindowState;
use crate::launch_monitor::mlm2pro::alignment::{
    fallback_rtsp_url, rewrite_stream_url, CameraStreamInfo, CAMERA_GS, CAMERA_RS, GS_SENSOR_H,
    GS_SENSOR_W, RS_SENSOR_H, RS_SENSOR_W,
};
use crate::launch_monitor::mlm2pro::Mlm2ProView;
use crate::launch_monitor::MonitorCommand;
use crate::state::UiState;
use crate::video::{FramePump, PumpStatus, RtspTransport};
use eframe::egui;
use std::time::{Duration, Instant};

/// How long a camera start may wait for the `9000 MLMRTSPStreamStarted`
/// event before the predictable `rtsp://<ip>:9000|9001/live` fallback URL
/// is used instead (the device answered the command but never advertised).
pub const RTSP_FALLBACK_DELAY: Duration = Duration::from_secs(6);

/// Max consecutive failed live-pump starts per camera before the UI stops
/// retrying on its own (a new `9000` URL, a user click, or a disconnect
/// resets the budget).
pub const MAX_CAMERA_START_ATTEMPTS: u32 = 6;

/// Exponential restart backoff for one camera's live pump: 2 s, 4 s, 8 s,
/// 16 s, 30 s, 30 s … Pure so it can be unit tested.
pub(super) fn camera_retry_backoff(streak: u32) -> Duration {
    let secs = 2u64.saturating_pow(streak.min(5));
    Duration::from_secs(secs.min(30))
}

/// Restart gate for one camera's live decoder.
///
/// `allow` gates a spawn; `note_failure` spaces the next attempt
/// exponentially and, after [`MAX_CAMERA_START_ATTEMPTS`], marks the camera
/// exhausted so a dead endpoint can never turn into a per-frame `ffmpeg`
/// spawn storm.
#[derive(Clone, Debug, Default)]
pub(super) struct CameraStartGate {
    streak: u32,
    retry_at: Option<Instant>,
    exhausted: bool,
}

impl CameraStartGate {
    /// `true` when a spawn is allowed right now.
    pub(super) fn allow(&mut self, now: Instant) -> bool {
        if self.exhausted {
            return false;
        }
        if let Some(at) = self.retry_at {
            if now < at {
                return false;
            }
            self.retry_at = None;
        }
        true
    }

    /// Record one failed start episode: schedule the next retry, or give up.
    pub(super) fn note_failure(&mut self, now: Instant) {
        self.streak = self.streak.saturating_add(1);
        if self.streak >= MAX_CAMERA_START_ATTEMPTS {
            self.exhausted = true;
            self.retry_at = None;
        } else {
            self.retry_at = Some(now + camera_retry_backoff(self.streak));
        }
    }

    /// Forget the failure history (new URL / user click / frames flowing).
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    fn is_exhausted(&self) -> bool {
        self.exhausted
    }
}

/// Bounds-checked lookup into `ui_state.camera_streams`.
pub(super) fn camera_stream(ui_state: &UiState, camera_id: u8) -> Option<&CameraStreamInfo> {
    ui_state
        .mlm2pro()
        .camera_streams
        .get(camera_id as usize)
        .and_then(Option::as_ref)
}

/// Bounds-checked lookup into `ui_state.camera_stream_errors`.
pub(super) fn camera_stream_error(ui_state: &UiState, camera_id: u8) -> Option<&str> {
    ui_state
        .mlm2pro()
        .camera_stream_errors
        .get(camera_id as usize)
        .and_then(Option::as_deref)
}

/// Bounds-checked lookup into `ui_state.camera_stopped_at`.
pub(super) fn camera_stopped_at(ui_state: &UiState, camera_id: u8) -> Option<Instant> {
    ui_state
        .mlm2pro()
        .camera_stopped_at
        .get(camera_id as usize)
        .copied()
        .flatten()
}

/// Decode geometry for one camera stream: an aspect-fit of the stream's true
/// aspect inside the configured bounds.
///
/// GS exception: the FW 4.1.19 `9000 MLMRTSPStreamStarted` envelope reports
/// the GS geometry swapped (`Width:640, Height:480`) while the actual HEVC
/// frames are `480x640` portrait. Trusting the envelope would squash the feed
/// into the wrong aspect, so the GS decode aspect comes from the sensor
/// constants; the RS envelope (`768x720` = 1536x1440 aspect) agrees with the
/// wire and is used as-is.
pub(super) fn stream_dims(
    camera_id: u8,
    info: Option<&CameraStreamInfo>,
    max_w: u32,
    max_h: u32,
) -> (u32, u32) {
    let aspect = match camera_id {
        CAMERA_GS => GS_SENSOR_W as f32 / GS_SENSOR_H as f32,
        _ => match info {
            Some(i) if i.width > 0 && i.height > 0 => i.width as f32 / i.height as f32,
            _ => RS_SENSOR_W as f32 / RS_SENSOR_H as f32,
        },
    };
    let (w, h) = if (max_w as f32) / (max_h as f32) > aspect {
        (max_h as f32 * aspect, max_h as f32)
    } else {
        (max_w as f32, max_w as f32 / aspect)
    };
    (
        w.round().clamp(16.0, max_w as f32) as u32,
        h.round().clamp(16.0, max_h as f32) as u32,
    )
}

/// Tile header for one camera reporting live decoder state, negotiated
/// geometry, and any device `9034` rejection.
pub(super) fn stream_label(
    info: Option<&CameraStreamInfo>,
    pump: &FramePump,
    error: Option<&str>,
    name: &str,
) -> String {
    stream_label_for(info, &pump.status(), error, name)
}

/// Pure core of [`stream_label`] (unit-testable without spawning `ffmpeg`).
pub(super) fn stream_label_for(
    info: Option<&CameraStreamInfo>,
    status: &PumpStatus,
    error: Option<&str>,
    name: &str,
) -> String {
    let state = match status {
        PumpStatus::Running => "Streaming",
        PumpStatus::Starting => "Connecting…",
        PumpStatus::Stalled => "Stalled (no frames)",
        PumpStatus::FfmpegMissing => "ffmpeg missing",
        PumpStatus::Failed(err) => {
            let short: String = err.chars().take(48).collect();
            return format!("{name} · Error: {short}");
        }
        PumpStatus::Stopped | PumpStatus::Finished => {
            if let Some(err) = error {
                return format!("{name} · {err}");
            }
            "Stopped"
        }
    };
    match info {
        Some(i) if i.width > 0 && i.height > 0 => {
            format!(
                "{name} · {state} · {}×{} @ {} fps",
                i.width, i.height, i.fps
            )
        }
        Some(i) if i.fps > 0 => format!("{name} · {state} · {} fps", i.fps),
        _ => format!("{name} · {state}"),
    }
}

/// The RTSP URL to decode for one camera: the `9000` event URL when the
/// device advertised it, otherwise the predictable per-camera-port fallback
/// once [`RTSP_FALLBACK_DELAY`] elapsed since the request. Refused for
/// requests older than the device's last `9001` stop of that camera.
pub(super) fn live_url_for(
    state: &AlignmentWindowState,
    camera_id: u8,
    info: Option<&CameraStreamInfo>,
    device_ip: &str,
    stopped_at: Option<Instant>,
) -> Option<String> {
    if let Some(info) = info {
        return Some(rewrite_stream_url(&info.url, Some(device_ip)));
    }
    let requested_at = match camera_id {
        CAMERA_RS => state.rs_requested_at?,
        CAMERA_GS => state.gs_requested_at?,
        _ => return None,
    };
    if let Some(stopped) = stopped_at {
        if requested_at <= stopped {
            return None;
        }
    }
    if requested_at.elapsed() < RTSP_FALLBACK_DELAY {
        return None;
    }
    fallback_rtsp_url(device_ip, camera_id)
}

struct CameraPumpSync<'a> {
    pump: &'a mut FramePump,
    gate: &'a mut CameraStartGate,
    last_url: &'a mut Option<String>,
    was_failed: &'a mut bool,
    udp_tried: &'a mut bool,
    tex: &'a mut Option<egui::TextureHandle>,
    size: &'a mut [usize; 2],
}

fn sync_one_camera(
    cam: CameraPumpSync<'_>,
    url: Option<String>,
    dims: (u32, u32),
    fps: u32,
    now: Instant,
) {
    // A new endpoint invalidates prior failure history AND allows a fresh UDP fallback.
    if url != *cam.last_url {
        *cam.last_url = url.clone();
        cam.gate.reset();
        *cam.udp_tried = false;
    }

    if let Some(url) = url {
        if !cam.pump.is_running() {
            if cam.gate.allow(now) {
                *cam.was_failed = false;
                let try_udp = matches!(cam.pump.status(), PumpStatus::Failed(_))
                    && !*cam.udp_tried
                    && cam.pump.transport() == RtspTransport::Tcp;
                if try_udp {
                    *cam.udp_tried = true;
                    let _ = cam.pump.switch_to_fallback_transport();
                } else {
                    let _ = cam
                        .pump
                        .start_live_with(&url, dims.0, dims.1, fps, RtspTransport::Tcp);
                }
            }
        } else if cam.pump.produced() > 0 {
            cam.gate.reset();
        }
    } else {
        cam.pump.stop();
        cam.gate.reset();
        *cam.was_failed = false;
        *cam.udp_tried = false;
        *cam.tex = None;
        *cam.size = [0, 0];
    }

    // Backoff bookkeeping: one `note_failure` per Failed episode (edge detected).
    let failed = matches!(cam.pump.status(), PumpStatus::Failed(_));
    if failed && !*cam.was_failed {
        cam.gate.note_failure(now);
    }
    *cam.was_failed = failed;
}

/// Start (or restart) the live decoders for the streams the device has
/// advertised (or the fallback URLs). Idempotent: a no-op once a pump is
/// running; a failed TCP pump is retried on UDP once without double-spawning.
pub(super) fn sync_live_pumps(state: &mut AlignmentWindowState, ui_state: &UiState) {
    let now = Instant::now();
    state.pump_rs.fail_if_silent_start(now);
    state.pump_gs.fail_if_silent_start(now);

    let ip = ui_state.mlm2pro().native_wifi_ip.as_str();
    let cfg = &ui_state.settings.video;
    let max_w = cfg.video_width.clamp(64, 1920);
    let max_h = cfg.video_height.clamp(64, 1080);
    let fps = cfg.video_fps.clamp(5, 30);

    let rs = camera_stream(ui_state, CAMERA_RS);
    let gs = camera_stream(ui_state, CAMERA_GS);

    let rs_url = live_url_for(
        state,
        CAMERA_RS,
        rs,
        ip,
        camera_stopped_at(ui_state, CAMERA_RS),
    );
    let gs_url = live_url_for(
        state,
        CAMERA_GS,
        gs,
        ip,
        camera_stopped_at(ui_state, CAMERA_GS),
    );

    let rs_dims = stream_dims(CAMERA_RS, rs, max_w, max_h);
    let gs_dims = stream_dims(CAMERA_GS, gs, max_w, max_h);

    sync_one_camera(
        CameraPumpSync {
            pump: &mut state.pump_rs,
            gate: &mut state.rs_gate,
            last_url: &mut state.rs_last_url,
            was_failed: &mut state.rs_was_failed,
            udp_tried: &mut state.rs_udp_tried,
            tex: &mut state.tex_rs,
            size: &mut state.size_rs,
        },
        rs_url,
        rs_dims,
        fps,
        now,
    );

    sync_one_camera(
        CameraPumpSync {
            pump: &mut state.pump_gs,
            gate: &mut state.gs_gate,
            last_url: &mut state.gs_last_url,
            was_failed: &mut state.gs_was_failed,
            udp_tried: &mut state.gs_udp_tried,
            tex: &mut state.tex_gs,
            size: &mut state.size_gs,
        },
        gs_url,
        gs_dims,
        fps,
        now,
    );
}

/// Request one camera stream, stopping the other first when active because
/// the MLM2PRO firmware multiplexes a single RTSP stream at a time.
pub(super) fn push_camera_start(
    actions: &mut Vec<MonitorCommand>,
    state: &mut AlignmentWindowState,
    camera_id: u8,
    rs_active: bool,
    gs_active: bool,
) {
    state.note_camera_request(camera_id, Instant::now());
    let other_active = if camera_id == CAMERA_RS {
        gs_active
    } else {
        rs_active
    };
    let same_active = if camera_id == CAMERA_RS {
        rs_active
    } else {
        gs_active
    };
    if crate::launch_monitor::mlm2pro::alignment::camera_switch_needs_stop_other(
        camera_id,
        other_active,
        same_active,
    ) {
        let other = if camera_id == CAMERA_RS {
            CAMERA_GS
        } else {
            CAMERA_RS
        };
        actions.push(MonitorCommand::StopCameraStream { camera_id: other });
    }
    actions.push(MonitorCommand::StartCameraStream { camera_id });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;

    #[test]
    fn backoff_grows_exponentially_and_caps_at_thirty_seconds() {
        assert_eq!(camera_retry_backoff(1), Duration::from_secs(2));
        assert_eq!(camera_retry_backoff(2), Duration::from_secs(4));
        assert_eq!(camera_retry_backoff(3), Duration::from_secs(8));
        assert_eq!(camera_retry_backoff(4), Duration::from_secs(16));
        assert_eq!(camera_retry_backoff(5), Duration::from_secs(30));
        assert_eq!(camera_retry_backoff(9), Duration::from_secs(30));
    }

    #[test]
    fn gate_blocks_spawns_until_the_backoff_elapses() {
        let t0 = Instant::now();
        let mut gate = CameraStartGate::default();
        assert!(gate.allow(t0), "first spawn is free");
        gate.note_failure(t0);
        assert!(!gate.allow(t0 + Duration::from_secs(1)), "backoff holds");
        assert!(gate.allow(t0 + Duration::from_secs(2)), "then it opens");
        gate.note_failure(t0 + Duration::from_secs(2));
        assert!(!gate.allow(t0 + Duration::from_secs(5)), "4 s backoff");
        assert!(gate.allow(t0 + Duration::from_secs(6)));
    }

    #[test]
    fn gate_gives_up_after_the_attempt_cap() {
        let t0 = Instant::now();
        let mut gate = CameraStartGate::default();
        let mut now = t0;
        for _ in 0..MAX_CAMERA_START_ATTEMPTS {
            assert!(gate.allow(now));
            gate.note_failure(now);
            now += Duration::from_secs(60);
        }
        assert!(gate.is_exhausted(), "cap reached: no more auto retries");
        assert!(!gate.allow(now + Duration::from_secs(3600)));
        gate.reset();
        assert!(!gate.is_exhausted());
        assert!(gate.allow(now), "reset re-opens the gate");
    }

    #[test]
    fn gate_reset_clears_pending_retry() {
        let t0 = Instant::now();
        let mut gate = CameraStartGate::default();
        gate.note_failure(t0);
        assert!(!gate.allow(t0));
        gate.reset();
        assert!(gate.allow(t0), "a fresh URL / click re-opens immediately");
    }

    fn info(w: u32, h: u32, fps: u32) -> CameraStreamInfo {
        CameraStreamInfo {
            camera_id: CAMERA_RS,
            fps,
            width: w,
            height: h,
            url: "rtsp://192.0.2.44:554/rapsodo/live".to_string(),
        }
    }

    #[test]
    fn header_reports_decoder_state_not_the_9000_event() {
        let label = stream_label_for(None, &PumpStatus::Running, None, "RS (radar)");
        assert_eq!(label, "RS (radar) · Streaming");

        assert_eq!(
            stream_label_for(None, &PumpStatus::Starting, None, "GS (impact)"),
            "GS (impact) · Connecting…"
        );
        assert_eq!(
            stream_label_for(None, &PumpStatus::Stopped, None, "GS (impact)"),
            "GS (impact) · Stopped"
        );
        assert_eq!(
            stream_label_for(None, &PumpStatus::Stalled, None, "RS (radar)"),
            "RS (radar) · Stalled (no frames)"
        );
    }

    #[test]
    fn header_surfaces_the_device_rejection() {
        let err = "device rejected StartCameraStream (9034 MLMCommandFailed)";
        let label = stream_label_for(None, &PumpStatus::Stopped, Some(err), "GS (impact)");
        assert_eq!(label, format!("GS (impact) · {err}"));
        let label = stream_label_for(None, &PumpStatus::Running, Some(err), "GS (impact)");
        assert_eq!(label, "GS (impact) · Streaming");
    }

    #[test]
    fn header_appends_negotiated_geometry() {
        let i = info(768, 720, 20);
        let label = stream_label_for(Some(&i), &PumpStatus::Running, None, "RS (radar)");
        assert_eq!(label, "RS (radar) · Streaming · 768×720 @ 20 fps");
        let fps_only = info(0, 0, 30);
        let label = stream_label_for(Some(&fps_only), &PumpStatus::Running, None, "RS (radar)");
        assert_eq!(label, "RS (radar) · Streaming · 30 fps");
    }

    #[test]
    fn header_truncates_decoder_errors() {
        let long = "x".repeat(200);
        let label = stream_label_for(None, &PumpStatus::Failed(long), None, "RS (radar)");
        assert!(label.starts_with("RS (radar) · Error: "));
        assert_eq!(
            label.chars().count(),
            "RS (radar) · Error: ".chars().count() + 48
        );
    }

    #[test]
    fn gs_decode_geometry_follows_the_sensor_aspect_not_the_swapped_envelope() {
        let swapped = CameraStreamInfo {
            camera_id: CAMERA_GS,
            fps: 5,
            width: 640,
            height: 480,
            url: "rtsp://192.0.2.1:1554/rapsodo/impact".to_string(),
        };
        let (w, h) = stream_dims(CAMERA_GS, Some(&swapped), 640, 360);
        let aspect = w as f32 / h as f32;
        assert!(
            (aspect - 480.0 / 640.0).abs() < 0.01,
            "portrait aspect kept: {w}x{h}"
        );
        assert!(h <= 360 && w <= 640);
        let rs = CameraStreamInfo {
            camera_id: CAMERA_RS,
            fps: 20,
            width: 768,
            height: 720,
            url: "rtsp://192.0.2.1:554/rapsodo/live".to_string(),
        };
        assert_eq!(stream_dims(CAMERA_RS, Some(&rs), 640, 360), (384, 360));
    }

    #[test]
    fn out_of_bounds_camera_ids_never_panic() {
        let ui_state = UiState::new(AppSettings::default());
        let state = AlignmentWindowState::default();
        assert!(!state.camera_is_live(&ui_state, 9));
        assert!(camera_stream(&ui_state, 9).is_none());
        assert!(camera_stream_error(&ui_state, 9).is_none());
        assert!(camera_stopped_at(&ui_state, 9).is_none());
        assert!(live_url_for(&state, 9, None, "192.0.2.1", None).is_none());
    }

    #[test]
    fn note_camera_request_resets_udp_fallback_flag() {
        let mut state = AlignmentWindowState {
            rs_udp_tried: true,
            gs_udp_tried: true,
            ..Default::default()
        };
        state.note_camera_request(CAMERA_RS, Instant::now());
        assert!(!state.rs_udp_tried);
        assert!(state.gs_udp_tried);
        state.note_camera_request(CAMERA_GS, Instant::now());
        assert!(!state.gs_udp_tried);
    }
}
