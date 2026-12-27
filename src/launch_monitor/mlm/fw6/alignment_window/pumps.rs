//! Live RTSP pump orchestration, restart backoff, bounds-checked camera slot
//! accessors, decode geometry, and stream header formatting.

use super::AlignmentWindowState;
use crate::launch_monitor::mlm2pro::alignment::{
    fallback_rtsp_url, rewrite_stream_url, CameraStreamInfo, CAMERA_GS, CAMERA_RS, GS_SENSOR_H,
    GS_SENSOR_W,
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
pub(crate) struct CameraStartGate {
    streak: u32,
    retry_at: Option<Instant>,
    exhausted: bool,
}

impl CameraStartGate {
    /// `true` when a spawn is allowed right now.
    pub(crate) fn allow(&mut self, now: Instant) -> bool {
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
    pub(crate) fn note_failure(&mut self, now: Instant) {
        self.streak = self.streak.saturating_add(1);
        if self.streak >= MAX_CAMERA_START_ATTEMPTS {
            self.exhausted = true;
            self.retry_at = None;
        } else {
            self.retry_at = Some(now + camera_retry_backoff(self.streak));
        }
    }

    /// Forget the failure history (new URL / user click / frames flowing).
    pub(crate) fn reset(&mut self) {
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

/// Decode size and rate for one camera: what the unit sends, or — with
/// `reduce` — the same aspect inside 640x360 at most 15 fps. Never larger
/// than the stream itself and always in even dimensions, which the decoders
/// require.
///
/// GS exception: the FW 4.1.19 `9000 MLMRTSPStreamStarted` envelope reports
/// the GS geometry swapped (`Width:640, Height:480`) while the actual HEVC
/// frames are `480x640` portrait. Trusting the envelope would squash the feed
/// into the wrong aspect, so the GS decode size comes from the sensor
/// constants; the RS envelope (`768x720`, the `1536x1440` sensor aspect)
/// agrees with the wire and is used as-is, with `768x720` when no event
/// arrived yet. The frame rate is the event's when sane (1..=60), else the
/// rate the unit is known to send: 20 for Shot Vision, 5 for Impact Vision.
pub(crate) fn stream_dims(
    camera_id: u8,
    info: Option<&CameraStreamInfo>,
    reduce: bool,
) -> (u32, u32, u32) {
    let (sent_w, sent_h, sent_fps) = match camera_id {
        CAMERA_GS => (
            GS_SENSOR_W as u32,
            GS_SENSOR_H as u32,
            info.map_or(0, |i| i.fps),
        ),
        _ => match info {
            Some(i) if i.width > 0 && i.height > 0 => (i.width, i.height, i.fps),
            _ => (768, 720, 0),
        },
    };
    let fps = if (1..=60).contains(&sent_fps) {
        sent_fps
    } else if camera_id == CAMERA_GS {
        5
    } else {
        20
    };
    if !reduce {
        return (
            even(sent_w as f32).max(16),
            even(sent_h as f32).max(16),
            fps,
        );
    }
    let aspect = sent_w as f32 / sent_h as f32;
    let (w, h) = if 640.0 / 360.0 > aspect {
        (360.0 * aspect, 360.0)
    } else {
        (640.0, 640.0 / aspect)
    };
    (
        even(w).min(even(sent_w as f32)).max(16),
        even(h).min(even(sent_h as f32)).max(16),
        fps.min(15),
    )
}

/// H264 and friends want even dimensions.
fn even(v: f32) -> u32 {
    (v.round() as u32) / 2 * 2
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
        PumpStatus::Running => "Live",
        PumpStatus::Starting => "Connecting…",
        PumpStatus::Stalled => "No picture right now",
        PumpStatus::FfmpegMissing => "FFmpeg is not installed",
        // Retried by `sync_one_camera`; the reason is in the log.
        PumpStatus::Failed(_) => return format!("{name} · No picture, trying again…"),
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
    /// The size and rate the running pump was started with, so a change of
    /// decode quality restarts it. `(0, 0, 0)` while nothing is running.
    started: &'a mut (u32, u32, u32),
}

fn sync_one_camera(
    cam: CameraPumpSync<'_>,
    url: Option<String>,
    dims: (u32, u32),
    fps: u32,
    now: Instant,
    armed: bool,
    paused: &mut bool,
) {
    // A new endpoint invalidates prior failure history AND allows a fresh UDP fallback.
    if url != *cam.last_url {
        *cam.last_url = url.clone();
        cam.gate.reset();
        *cam.udp_tried = false;
    }

    if armed {
        // The device refuses the camera stream while armed: the view is
        // stopped instead of retried — a refused rtsp would otherwise run
        // its ffmpeg for tens of seconds, warning the whole way — and the
        // tile says so. Disarm brings the view back if the window is open.
        let showing = cam.pump.is_running() || url.is_some();
        cam.pump.stop();
        cam.gate.reset();
        *cam.was_failed = false;
        *cam.udp_tried = false;
        *cam.tex = None;
        *cam.size = [0, 0];
        *cam.started = (0, 0, 0);
        *paused = showing;
        return;
    }
    if *paused {
        // Disarmed with the window still open: the view comes back with a
        // fresh start budget.
        *paused = false;
        cam.gate.reset();
        *cam.udp_tried = false;
    }

    if let Some(url) = url {
        let want = (dims.0, dims.1, fps);
        if cam.pump.is_running() && *cam.started != want {
            // Decode quality changed: restart at the new size and rate.
            cam.pump.stop();
        }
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
                *cam.started = want;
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
        *cam.started = (0, 0, 0);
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
    let reduce = ui_state.settings.video.reduce_live_video;
    // The arm state gates only the GS view. That is the Alignment window's
    // own choice, not a firmware limit for every unit: alignment runs
    // disarmed, like the official wizard. On FW 4.1.19 the unit also refuses
    // the GS stream while armed (9034, live-verified there); on FW 6 the
    // impact camera while armed is allowed (proven only on the owner's
    // MLM2PRO FW 6.0.9; MLM2XPRO unproven). On V3 (FW 6) the window never
    // arms or disarms the unit (see `request_camera` in v3/monitor.rs): Shot
    // Vision (RS) is requested while disarmed too, and a refusal leaves the
    // unit disarmed. On FW 4.x RS streams only while armed
    // (camera_start_plan queues RS and arms first), so the arm state must
    // not stop RS there; gating RS killed Shot Vision the instant the unit
    // armed.
    // FW 6 streams both cameras while armed (the user's decision, 2026-12-27:
    // camera 1 armed proven, camera 0 armed untested); FW 4.x pauses (9034).
    let armed = ui_state.mlm2pro().native_armed && !ui_state.mlm2pro().camera_while_armed_ok();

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

    let (rs_w, rs_h, rs_fps) = stream_dims(CAMERA_RS, rs, reduce);
    let (gs_w, gs_h, gs_fps) = stream_dims(CAMERA_GS, gs, reduce);

    sync_one_camera(
        CameraPumpSync {
            pump: &mut state.pump_rs,
            gate: &mut state.rs_gate,
            last_url: &mut state.rs_last_url,
            was_failed: &mut state.rs_was_failed,
            udp_tried: &mut state.rs_udp_tried,
            tex: &mut state.tex_rs,
            size: &mut state.size_rs,
            started: &mut state.rs_started,
        },
        rs_url,
        (rs_w, rs_h),
        rs_fps,
        now,
        // RS streams only while armed, so the arm state never stops it.
        false,
        &mut state.paused_armed[CAMERA_RS as usize],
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
            started: &mut state.gs_started,
        },
        gs_url,
        (gs_w, gs_h),
        gs_fps,
        now,
        armed,
        &mut state.paused_armed[CAMERA_GS as usize],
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
        assert_eq!(label, "RS (radar) · Live");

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
            "RS (radar) · No picture right now"
        );
    }

    #[test]
    fn header_surfaces_the_device_rejection() {
        let err = "the unit refused the camera start (code 9034)";
        let label = stream_label_for(None, &PumpStatus::Stopped, Some(err), "GS (impact)");
        assert_eq!(label, format!("GS (impact) · {err}"));
        let label = stream_label_for(None, &PumpStatus::Running, Some(err), "GS (impact)");
        assert_eq!(label, "GS (impact) · Live");
    }

    #[test]
    fn header_appends_negotiated_geometry() {
        let i = info(768, 720, 20);
        let label = stream_label_for(Some(&i), &PumpStatus::Running, None, "RS (radar)");
        assert_eq!(label, "RS (radar) · Live · 768×720 @ 20 fps");
        let fps_only = info(0, 0, 30);
        let label = stream_label_for(Some(&fps_only), &PumpStatus::Running, None, "RS (radar)");
        assert_eq!(label, "RS (radar) · Live · 30 fps");
    }

    #[test]
    fn header_hides_decoder_errors() {
        let failed = PumpStatus::Failed("rtsp: 454".into());
        let label = stream_label_for(None, &failed, None, "Shot Vision");
        assert_eq!(label, "Shot Vision · No picture, trying again…");
    }

    #[test]
    fn full_quality_decodes_exactly_what_the_unit_sends() {
        // GS: the FW 4.1.19 envelope swaps the geometry; the sensor size wins.
        let swapped = CameraStreamInfo {
            camera_id: CAMERA_GS,
            fps: 5,
            width: 640,
            height: 480,
            url: "rtsp://192.0.2.1:1554/rapsodo/impact".to_string(),
        };
        assert_eq!(stream_dims(CAMERA_GS, Some(&swapped), false), (480, 640, 5));
        // No usable event yet: the known sizes and rates.
        assert_eq!(stream_dims(CAMERA_RS, None, false), (768, 720, 20));
        assert_eq!(stream_dims(CAMERA_GS, None, false), (480, 640, 5));
        let rs = CameraStreamInfo {
            camera_id: CAMERA_RS,
            fps: 20,
            width: 768,
            height: 720,
            url: "rtsp://192.0.2.1:554/rapsodo/live".to_string(),
        };
        assert_eq!(stream_dims(CAMERA_RS, Some(&rs), false), (768, 720, 20));
        // A nonsense event rate falls back to the rate the unit is known for.
        let odd = CameraStreamInfo {
            fps: 0,
            width: 100,
            height: 100,
            ..rs.clone()
        };
        assert_eq!(stream_dims(CAMERA_RS, Some(&odd), false), (100, 100, 20));
        // Odd dimensions are rounded to even.
        let odd_dims = CameraStreamInfo {
            fps: 30,
            width: 769,
            height: 721,
            ..rs.clone()
        };
        assert_eq!(
            stream_dims(CAMERA_RS, Some(&odd_dims), false),
            (768, 720, 30)
        );
    }

    #[test]
    fn reduced_quality_keeps_the_aspect_inside_640x360_at_most_15_fps() {
        let rs = CameraStreamInfo {
            camera_id: CAMERA_RS,
            fps: 20,
            width: 768,
            height: 720,
            url: "rtsp://192.0.2.1:554/rapsodo/live".to_string(),
        };
        assert_eq!(stream_dims(CAMERA_RS, Some(&rs), true), (384, 360, 15));
        let gs = CameraStreamInfo {
            camera_id: CAMERA_GS,
            fps: 5,
            width: 640,
            height: 480,
            url: "rtsp://192.0.2.1:1554/rapsodo/impact".to_string(),
        };
        assert_eq!(stream_dims(CAMERA_GS, Some(&gs), true), (270, 360, 5));
        // Never larger than the stream, even when it is smaller than the box.
        let small = CameraStreamInfo {
            fps: 30,
            width: 320,
            height: 240,
            ..rs.clone()
        };
        assert_eq!(stream_dims(CAMERA_RS, Some(&small), true), (320, 240, 15));
        // No event yet: the same fallback aspect, reduced.
        assert_eq!(stream_dims(CAMERA_RS, None, true), (384, 360, 15));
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
