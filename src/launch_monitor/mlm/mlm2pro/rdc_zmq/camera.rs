//! Worker-owned FW 4.x RTSP camera stream state, arm/disarm start planning,
//! and `9000`/`9001`/`9045` event ingestion.

use crate::launch_monitor::mlm2pro::Mlm2ProContext;
use std::time::Instant;

use serde_json::Value;

use super::chain::{cancel_arm_request, RdcChain};
use super::RdcZmqClient;

/// Pure decision for `start_camera_stream`: what the worker must do before
/// the `10009` packet may reach the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CameraStartPlan {
    /// Fire `10009 {"CameraId": n}` right now.
    SendNow,
    /// GS alignment handshake (FW 4.1.19): the device rejects
    /// `10009 {"CameraId":1}` with `9034 MLMCommandFailed` while ARMED, so
    /// send `10005 DisarmDevice` first and fire `10009` on `2008 DeviceDisarmed`.
    DisarmThenStart,
    /// RS while disarmed: FW 4.1.19 silently ignores `10009` (no `9000`), so
    /// queue it and request `10004 ArmDevice` first; fires on `2007 DeviceArmed`.
    QueueAndArmFirst,
}

/// Pure decision for starting a camera stream given current armed state.
pub(crate) fn camera_start_plan(armed: bool, camera_id: u8) -> CameraStartPlan {
    if camera_id == crate::launch_monitor::mlm2pro::alignment::CAMERA_GS {
        if armed {
            CameraStartPlan::DisarmThenStart
        } else {
            CameraStartPlan::SendNow
        }
    } else if armed {
        CameraStartPlan::SendNow
    } else {
        CameraStartPlan::QueueAndArmFirst
    }
}

/// Maps a wire `CameraId` onto the pending-queue slot; `None` for ids outside
/// the `MLM2ProCameras` enum (`RS = 0`, `GS = 1`).
pub(crate) fn camera_slot(camera_id: u8) -> Option<usize> {
    (camera_id <= crate::launch_monitor::mlm2pro::alignment::CAMERA_GS)
        .then_some(camera_id as usize)
}

/// Per-session camera handshake & verdict tracking, owned exclusively by the
/// RDC worker task (no cross-thread camera mutexes or stale session leaks).
#[derive(Debug, Default)]
pub(super) struct CameraState {
    /// Camera ids (`RS = 0`, `GS = 1`) whose `10009 StartCameraStream` is
    /// waiting for `2007 DeviceArmed`.
    pub(super) pending_streams: [bool; 2],
    /// `true` between a `10009 {"CameraId":1}` request on an ARMED device and
    /// the `2008 DeviceDisarmed` confirmation that releases it.
    pub(super) gs_start_pending: bool,
    /// `(camera_id, sent_at)` of the `10009 StartCameraStream` awaiting its
    /// verdict (`9000` success / `9034` `MLMCommandFailed`).
    pub(super) start_pending: Option<(u8, Instant)>,
}

impl CameraState {
    pub(super) fn take_gs_start_pending(&mut self) -> bool {
        std::mem::take(&mut self.gs_start_pending)
    }

    pub(super) fn clear_gs_start_pending(&mut self) {
        self.gs_start_pending = false;
    }

    pub(super) fn arm_start_pending(&mut self, camera_id: u8) {
        self.start_pending = Some((camera_id, Instant::now()));
    }

    pub(super) fn clear_start_pending_if(&mut self, camera_id: u8) {
        if self.start_pending.is_some_and(|(id, _)| id == camera_id) {
            self.start_pending = None;
        }
    }

    pub(super) fn take_start_pending(&mut self) -> Option<(u8, Instant)> {
        self.start_pending.take()
    }
}

impl RdcZmqClient {
    /// Worker-thread handler for `RdcOutbound::StartCameraStream`.
    pub(super) fn handle_start_camera_stream(
        &self,
        camera_id: u8,
        chain: &mut RdcChain,
        cameras: &mut CameraState,
        outbox: &mut Vec<String>,
    ) {
        let Some(slot) = camera_slot(camera_id) else {
            self.ctx.logger.warn(format!(
                "RDC: ignoring StartCameraStream for unknown CameraId={camera_id}"
            ));
            return;
        };

        // GS alignment needs a DISARMED device, so it supersedes any ARM that
        // is queued or still waiting for its `2007`.
        if camera_id == crate::launch_monitor::mlm2pro::alignment::CAMERA_GS {
            cancel_arm_request(chain);
        }

        // Already advertising this stream (9000 seen, no 9001): swallow duplicate
        // requests because the wizard re-asserts its camera on page transitions.
        if self.ctx.has_camera_stream(camera_id) {
            self.ctx.logger.debug(format!(
                "RDC: StartCameraStream CameraId={camera_id} already streaming - ignored"
            ));
            return;
        }

        match camera_start_plan(self.is_armed(), camera_id) {
            CameraStartPlan::SendNow => {
                self.push_camera_start_packet(camera_id, cameras, outbox);
            }
            CameraStartPlan::DisarmThenStart => {
                cameras.gs_start_pending = true;
                self.ctx.logger.debug(
                    "RDC: device armed - GS alignment (CameraId=1) needs DISARM: \
                     sending 10005, 10009 {CameraId:1} fires on 2008 DeviceDisarmed",
                );
                self.push_disarm_packet(chain, outbox);
            }
            CameraStartPlan::QueueAndArmFirst => {
                // An RS request supersedes any pending GS disarm handshake.
                cameras.clear_gs_start_pending();
                cameras.pending_streams[slot] = true;
                self.ctx.logger.debug(format!(
                    "RDC: device not armed - StartCameraStream (10009) CameraId={camera_id} queued; requesting ARM (10004) first"
                ));
                self.request_preview_arm(chain, outbox);
            }
        }
    }

    /// Build and queue one `10009 StartCameraStream` packet and arm the `9034`
    /// attribution window.
    pub(super) fn push_camera_start_packet(
        &self,
        camera_id: u8,
        cameras: &mut CameraState,
        outbox: &mut Vec<String>,
    ) {
        let packet = crate::launch_monitor::mlm2pro::alignment::build_camera_stream_packet(
            true,
            camera_id,
            self.next_command_number(),
            false,
        );
        self.ctx.logger.info(format!(
            "RDC: StartCameraStream (10009) CameraId={camera_id}"
        ));
        cameras.arm_start_pending(camera_id);
        outbox.push(packet);
    }

    /// `2006 DeviceParams` reported `State=4` (armed): release camera starts
    /// queued for `2007`, which may have been lost. Left alone while a GS
    /// disarm handshake is pending, since that `State` predates the disarm.
    pub(super) fn flush_cameras_if_armed(
        &self,
        cameras: &mut CameraState,
        outbox: &mut Vec<String>,
    ) {
        if self.is_armed() && !cameras.gs_start_pending && cameras.pending_streams.contains(&true) {
            self.flush_pending_cameras(cameras, outbox);
        }
    }

    /// `2007 DeviceArmed` confirmation: fire every camera start queued while
    /// disarmed and drop any stale GS disarm handshake.
    pub(super) fn flush_pending_cameras(
        &self,
        cameras: &mut CameraState,
        outbox: &mut Vec<String>,
    ) {
        cameras.clear_gs_start_pending();
        let pending = std::mem::take(&mut cameras.pending_streams);
        for (slot, is_pending) in pending.into_iter().enumerate() {
            if is_pending {
                let camera_id = slot as u8;
                let packet = crate::launch_monitor::mlm2pro::alignment::build_camera_stream_packet(
                    true,
                    camera_id,
                    self.next_command_number(),
                    false,
                );
                self.ctx.logger.debug(format!(
                    "RDC: device armed - firing queued StartCameraStream (10009) CameraId={camera_id}"
                ));
                cameras.arm_start_pending(camera_id);
                outbox.push(packet);
            }
        }
    }

    /// Worker-thread handler for `RdcOutbound::StopCameraStream`.
    pub(super) fn handle_stop_camera_stream(
        &self,
        camera_id: u8,
        cameras: &mut CameraState,
        outbox: &mut Vec<String>,
    ) {
        if camera_id == crate::launch_monitor::mlm2pro::alignment::CAMERA_GS {
            cameras.clear_gs_start_pending();
        }
        if let Some(slot) = camera_slot(camera_id) {
            cameras.pending_streams[slot] = false;
        }
        cameras.clear_start_pending_if(camera_id);
        self.ctx.clear_camera_stream_error(camera_id);
        let packet = crate::launch_monitor::mlm2pro::alignment::build_camera_stream_packet(
            false,
            camera_id,
            self.next_command_number(),
            false,
        );
        self.ctx.logger.info(format!(
            "RDC: StopCameraStream (10010) CameraId={camera_id}"
        ));
        outbox.push(packet);
    }

    /// Worker-thread handler for `RdcOutbound::StopAllCameraStreams`.
    pub(super) fn handle_stop_all_camera_streams(
        &self,
        cameras: &mut CameraState,
        outbox: &mut Vec<String>,
    ) {
        cameras.clear_gs_start_pending();
        cameras.pending_streams = [false; 2];
        self.handle_stop_camera_stream(
            crate::launch_monitor::mlm2pro::alignment::CAMERA_RS,
            cameras,
            outbox,
        );
        self.handle_stop_camera_stream(
            crate::launch_monitor::mlm2pro::alignment::CAMERA_GS,
            cameras,
            outbox,
        );
    }

    /// `9000 MLMRTSPStreamStarted`: record the negotiated stream (`"0.0.0.0"`
    /// rewritten to the worker's device IP without cloning `UiState`).
    pub(super) fn ingest_camera_started(&self, value: &Value, ip: &str, cameras: &mut CameraState) {
        let Some(info) = crate::launch_monitor::mlm2pro::alignment::parse_camera_started(value)
        else {
            self.diag_evt("evt9000 CameraStreamStarted", value);
            return;
        };
        let url =
            crate::launch_monitor::mlm2pro::alignment::rewrite_stream_url(&info.url, Some(ip));
        self.ctx.set_camera_stream(
            info.camera_id,
            crate::launch_monitor::mlm2pro::alignment::CameraStreamInfo { url, ..info },
        );
        self.ctx.clear_camera_stream_error(info.camera_id);
        cameras.clear_start_pending_if(info.camera_id);
        self.ctx.logger.info(format!(
            "RDC evt9000 RTSP stream started: CameraId={} {}x{} @{}fps",
            info.camera_id, info.width, info.height, info.fps
        ));
    }

    /// `9001 MLMRTSPStreamStopped`: drop the cached stream and retire any
    /// pending start verdict for that camera.
    pub(super) fn ingest_camera_stopped(&self, value: &Value, cameras: &mut CameraState) {
        let data = value.get("Data").unwrap_or(value);
        let Some(camera_id) = data
            .get("CameraId")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
        else {
            self.diag_evt("evt9001 CameraStreamStopped", value);
            return;
        };
        cameras.clear_start_pending_if(camera_id);
        self.ctx.clear_camera_stream(camera_id);
        self.ctx.note_camera_stopped(camera_id, Instant::now());
        self.ctx.logger.info(format!(
            "RDC evt9001 RTSP stream stopped: CameraId={camera_id}"
        ));
    }

    /// `9045 BallAlignmentData`: feeds tilt readout into the UI.
    pub(super) fn ingest_ball_alignment(&self, value: &Value) {
        if let Some(reading) = crate::launch_monitor::mlm2pro::alignment::parse_tilt_reading(value)
        {
            self.ctx.set_tilt(reading);
        }
    }
}
