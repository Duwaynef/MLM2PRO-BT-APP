//! GAP-01: FW 4.x shot / club / trigger / dry-swing payloads, shot+club
//! merging, OpenConnect forwarding, and bounded async shot-video downloads.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::launch_monitor::mlm2pro::{file_transfer, riff};
use crate::logger::LogLevel;
use crate::measurement::{round1, MS_TO_MPH};
use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage};
use crate::state::BackendCommand;
use crate::video::{ShotClipDownload, ShotClipSource};

use super::chain::{cancel_arm_retry, RdcChain};
use super::envelope::RDC_TS_FORMAT;
use super::protocol::redact_value_to_string;
use super::RdcZmqClient;

/// Angle slot of the `9012` Down-The-Line swing video.
const SWING_ANGLE: u8 = 1;
/// Angle slot of the `9002` Impact Vision clip generated from the RIFF zip.
const IMPACT_ANGLE: u8 = 2;

/// `APIEvent::ShotParameters` (`9044` / `MLMProcessAlgoEnd` `9005` /
/// `ProcessAlgoEnd` `10004`) payload — speeds in m/s, angles in degrees.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct RdcShotParameters {
    #[serde(rename = "BallSpeed", alias = "ballSpeed")]
    pub ball_speed: f64,
    #[serde(rename = "ClubSpeed", alias = "clubSpeed")]
    pub club_speed: f64,
    #[serde(rename = "LaunchAngle", alias = "launchAngle")]
    pub launch_angle: f64,
    #[serde(rename = "LaunchDirection", alias = "launchDirection")]
    pub launch_direction: f64,
    #[serde(rename = "SpinRate", alias = "spinRate")]
    pub spin_rate: f64,
    #[serde(rename = "SpinAxis", alias = "spinAxis")]
    pub spin_axis: f64,
    #[serde(rename = "BackSpin", alias = "backSpin")]
    pub back_spin: f64,
    #[serde(rename = "SideSpin", alias = "sideSpin")]
    pub side_spin: f64,
    #[serde(rename = "AttackAngle", alias = "attackAngle")]
    pub attack_angle: Option<f64>,
    #[serde(rename = "ClubPath", alias = "clubPath")]
    pub club_path: Option<f64>,
    #[serde(rename = "ClubAoA", alias = "clubAoA")]
    pub club_aoa: Option<f64>,
    #[serde(rename = "ClubType", alias = "clubType")]
    pub club_type: Option<String>,
    #[serde(rename = "Carry", alias = "carry")]
    pub carry: f64,
    #[serde(rename = "CarryTotal", alias = "carryTotal")]
    pub carry_total: f64,
    #[serde(rename = "SideCarry", alias = "sideCarry")]
    pub side_carry: f64,
    #[serde(rename = "Apex", alias = "apex")]
    pub apex: f64,
    #[serde(rename = "DecentAngle", alias = "decentAngle")]
    pub decent_angle: f64,
    #[serde(rename = "Rolling", alias = "rolling")]
    pub rolling: f64,
    #[serde(rename = "Finished", alias = "finished")]
    pub finished: Option<bool>,
    #[serde(rename = "ValidShotParams", alias = "validShotParams")]
    pub valid_shot_params: Option<bool>,
    #[serde(rename = "TraceLastIndex", alias = "traceLastIndex")]
    pub trace_last_index: i64,
    #[serde(rename = "TraceLastTime", alias = "traceLastTime")]
    pub trace_last_time: f64,
    #[serde(rename = "TracePolyCoeffsBackSpin", alias = "tracePolyCoeffsBackSpin")]
    pub trace_poly_coeffs_back_spin: Option<Value>,
    #[serde(rename = "TracePolyCoeffsUV", alias = "tracePolyCoeffsUV")]
    pub trace_poly_coeffs_uv: Option<Value>,
    #[serde(rename = "TracePolyCoeffsXYZ", alias = "tracePolyCoeffsXYZ")]
    pub trace_poly_coeffs_xyz: Option<Value>,
    #[serde(rename = "TraceT", alias = "traceT")]
    pub trace_t: Option<Vec<f64>>,
}

/// `APIEvent::ClubDataParameters` (`9046` / `MLMClubDataAlgoEnd` `9036`).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct RdcClubData {
    #[serde(rename = "AttackAngle", alias = "attackAngle")]
    pub attack_angle: Option<f64>,
    #[serde(rename = "ClubPath", alias = "clubPath")]
    pub club_path: Option<f64>,
    #[serde(rename = "ClubDataEstType", alias = "clubDataEstType")]
    pub club_data_est_type: Option<i64>,
    #[serde(rename = "ClubSpeed", alias = "clubSpeed")]
    pub club_speed: Option<f64>,
}

/// `APIEvent::DrySwingParameters` (`9047`) — never forwarded to OpenConnect.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct RdcDrySwing {
    #[serde(rename = "ClubSpeed", alias = "clubSpeed")]
    pub club_speed: f64,
    #[serde(rename = "ValidDrySwingParams", alias = "validDrySwingParams")]
    pub valid_dry_swing_params: Option<bool>,
}

/// `ClubDataEstType` of club data without any.
const CLUB_NOT_SEEN: i64 = 3;

/// How long a shot waits for its club data if both go out in one packet. The
/// unit sends `9046` 2.0 to 2.5 s after `9044`.
pub(super) const CLUB_MERGE_WAIT: Duration = Duration::from_millis(3500);
/// With split packets: how long club data is taken for that of the last ball.
pub(super) const SPLIT_CLUB_WAIT: Duration = Duration::from_secs(6);

/// A shot whose ball data went out on its own and whose club data is to follow.
pub(super) struct SplitShot {
    pub(super) token: u64,
    pub(super) shot_number: i32,
    pub(super) shot: RdcShotParameters,
}

/// GAP-01: shot/club merge state — a shot stashed for [`CLUB_MERGE_WAIT`] (or
/// the last split one), plus a 2 s `recent_club` window for clubs arriving just
/// before.
#[derive(Default)]
pub(super) struct RdcPendingShotState {
    pub(super) pending_shot: Option<(u64, RdcShotParameters)>,
    pub(super) next_token: u64,
    pub(super) recent_club: Option<(Instant, RdcClubData)>,
    pub(super) split_shot: Option<SplitShot>,
}

impl RdcPendingShotState {
    /// Clear in-flight shot/club data on session boundary without resetting
    /// `next_token` so stale timers can never collide with new tokens. Returns
    /// the shot that was still waiting.
    fn clear_session(&mut self) -> Option<RdcShotParameters> {
        self.recent_club = None;
        self.split_shot = None;
        self.pending_shot.take().map(|(_, shot)| shot)
    }
}

/// GAP-01: normalise an event `Data` field — a JSON object passes through,
/// a JSON-encoded string is parsed, anything else becomes `Null`.
pub(crate) fn rdc_payload_of(message: &Value) -> Value {
    let data = message.get("Data").unwrap_or(message);
    match data {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

/// Fields every usable `ShotParameters` payload is expected to carry. Absent
/// ones silently deserialize to `0.0`, so they are reported separately.
const EXPECTED_SHOT_FIELDS: [&str; 6] = [
    "BallSpeed",
    "ClubSpeed",
    "LaunchAngle",
    "LaunchDirection",
    "SpinRate",
    "SpinAxis",
];

/// Names from `expected` (PascalCase) that are absent from `payload` in both
/// PascalCase and camelCase form.
fn missing_fields<'a>(payload: &Value, expected: &[&'a str]) -> Vec<&'a str> {
    expected
        .iter()
        .copied()
        .filter(|name| {
            let camel = format!("{}{}", name[..1].to_ascii_lowercase(), &name[1..]);
            payload.get(name).is_none() && payload.get(&camel).is_none()
        })
        .collect()
}

/// Hard safety cap on synthesised `TraceT` length.
#[cfg(test)]
const MAX_SYNTH_TRACE_LEN: usize = 4096;

/// GAP-01: the `TraceT` timeline (test helper; capped at [`MAX_SYNTH_TRACE_LEN`]).
#[cfg(test)]
pub(super) fn synthesize_trace_t(
    trace_t: Option<&[f64]>,
    trace_last_index: i64,
    trace_last_time: f64,
) -> Vec<f64> {
    if let Some(v) = trace_t {
        if !v.is_empty() {
            return v.to_vec();
        }
    }
    if trace_last_index > 0 && trace_last_time.is_finite() && trace_last_time > 0.0 {
        let len = (trace_last_index as usize).min(MAX_SYNTH_TRACE_LEN);
        let dt = trace_last_time / (trace_last_index as f64);
        if dt.is_finite() && dt > 0.0 {
            return (0..len).map(|i| (i as f64) * dt).collect();
        }
    }
    Vec::new()
}

/// GAP-01: smash factor = ball speed / club speed (0 when club speed is 0 or non-finite).
#[cfg(test)]
pub(super) fn compute_smash_factor(ball_speed: f64, club_speed: f64) -> f64 {
    if !club_speed.is_finite() || club_speed == 0.0 || !ball_speed.is_finite() {
        0.0
    } else {
        ball_speed / club_speed
    }
}

/// GAP-01: a shot is forwarded only when not flagged invalid
/// (`ValidShotParams: false`) and `ball_speed` is finite and positive.
pub fn is_valid_rdc_shot(shot: &RdcShotParameters) -> bool {
    shot.valid_shot_params != Some(false) && shot.ball_speed.is_finite() && shot.ball_speed > 0.0
}

/// GAP-01: convert a validated [`RdcShotParameters`] (+ optional
/// [`RdcClubData`]) into an OpenConnect shot message.
pub fn build_rdc_open_connect_shot(
    shot_number: i32,
    pretend_sgo: bool,
    shot: &RdcShotParameters,
    club: Option<&RdcClubData>,
) -> OpenConnectApiMessage {
    let ball_speed_mph = round1(shot.ball_speed * MS_TO_MPH);
    let club_speed_ms = match club.and_then(|c| c.club_speed) {
        Some(speed) if speed.is_finite() && speed > 0.0 => speed,
        _ => shot.club_speed,
    };
    let club_speed_mph = round1(club_speed_ms * MS_TO_MPH);

    let total_spin = shot.spin_rate.round();
    let (back_spin, side_spin) = if shot.back_spin != 0.0 || shot.side_spin != 0.0 {
        (shot.back_spin.round(), shot.side_spin.round())
    } else {
        let angle = shot.spin_axis.to_radians();
        (
            (total_spin * angle.cos()).round(),
            (total_spin * angle.sin()).round(),
        )
    };

    // The unit could not see the club: all its values are -1.
    let club = club.filter(|c| c.club_data_est_type != Some(CLUB_NOT_SEEN));
    let angle_of_attack = club
        .and_then(|c| c.attack_angle)
        .or(shot.attack_angle)
        .or(shot.club_aoa);
    let path = club.and_then(|c| c.club_path).or(shot.club_path);

    OpenConnectApiMessage::new_shot(
        shot_number,
        pretend_sgo,
        BallData {
            speed: ball_speed_mph,
            spin_axis: round1(shot.spin_axis),
            total_spin,
            back_spin,
            side_spin,
            hla: shot.launch_direction,
            vla: shot.launch_angle,
        },
        Some(ClubData {
            angle_of_attack,
            path,
            ..ClubData::from_speed(club_speed_mph)
        }),
        true,
    )
}

impl RdcZmqClient {
    /// A shot event proves the device was armed and is now processing: mark it
    /// triggered and end any ARM sequence still waiting for its `2007`.
    fn note_shot_activity(&self, chain: &mut RdcChain) {
        chain.triggered = true;
        cancel_arm_retry(chain);
        self.set_armed(false);
    }

    /// Trace the raw (redacted, untruncated) event, skipping serialization when
    /// trace output would be dropped.
    fn trace_raw_event(&self, name: &str, message: &Value) {
        if self.ctx.logger.level() >= LogLevel::Trace {
            self.ctx.logger.trace(format!(
                "RDC raw {name}: {}",
                redact_value_to_string(message)
            ));
        }
    }

    /// Debug-log a parsed payload, skipping formatting when it would be dropped.
    fn debug_parsed(&self, name: &str, parsed: &dyn std::fmt::Debug) {
        if self.ctx.verbose_diagnostics() {
            self.ctx
                .logger
                .debug(format!("RDC: parsed {name}: {parsed:?}"));
        }
    }

    /// GAP-01: `ShotTriggered` (`9043`) / `MLMProcessAlgoBegin` (`9004`).
    pub(super) fn handle_shot_triggered(&self, chain: &mut RdcChain, message: &Value) {
        self.note_shot_activity(chain);
        let ts = chrono::Local::now().format(RDC_TS_FORMAT);
        self.ctx
            .logger
            .info(format!("RDC: shot triggered at {ts} (evt 9043/9004)"));
        self.log_event("ShotTriggered", message);
    }

    /// GAP-01: `ShotParameters` (`9044` / `9005` / `10004`) — validate, then
    /// merge with `recent_club` (2 s window), or send the ball data at once
    /// (split packets), or stash for [`CLUB_MERGE_WAIT`]. Any displaced
    /// `pending_shot` is flushed immediately.
    pub(super) fn handle_shot_parameters(&self, chain: &mut RdcChain, message: &Value) {
        self.note_shot_activity(chain);
        self.trace_raw_event("ShotParameters", message);

        let payload = rdc_payload_of(message);
        let missing = missing_fields(&payload, &EXPECTED_SHOT_FIELDS);
        let shot: RdcShotParameters = match serde_json::from_value(payload) {
            Ok(shot) => shot,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "RDC: ShotParameters (9044/9005/10004) parse failed: {e}"
                ));
                return;
            }
        };
        self.debug_parsed("ShotParameters", &shot);
        if !missing.is_empty() {
            self.ctx.logger.warn(format!(
                "RDC: ShotParameters missing field(s): {}",
                missing.join(", ")
            ));
        }
        if !is_valid_rdc_shot(&shot) {
            self.ctx.logger.warn(format!(
                "RDC: shot rejected - ValidShotParams={:?} BallSpeed={} (evt 9044/9005/10004)",
                shot.valid_shot_params, shot.ball_speed
            ));
            return;
        }

        self.ctx.logger.info(format!(
            "RDC: shot received - ball {} mph, club {} mph, VLA {:.1}, HLA {:.1}, spin {:.0} rpm",
            round1(shot.ball_speed * MS_TO_MPH),
            round1(shot.club_speed * MS_TO_MPH),
            shot.launch_angle,
            shot.launch_direction,
            shot.spin_rate
        ));

        let split = self.ctx.sends_split_packets();
        let (fresh_club, displaced, token) = {
            let Ok(mut guard) = self.pending_shot.lock() else {
                self.ctx
                    .logger
                    .error("RDC: shot dropped - pending shot lock poisoned");
                return;
            };
            // Club data from now on belongs to this shot.
            guard.split_shot = None;
            let fresh_club = guard
                .recent_club
                .take()
                .and_then(|(at, club)| (at.elapsed() <= Duration::from_secs(2)).then_some(club));
            guard.next_token = guard.next_token.wrapping_add(1);
            let token = guard.next_token;
            let displaced = guard.pending_shot.take().map(|(_, prev)| prev);
            if fresh_club.is_none() && !split {
                guard.pending_shot = Some((token, shot.clone()));
            }
            (fresh_club, displaced, token)
        };

        if let Some(prev_shot) = displaced {
            self.ctx
                .logger
                .warn("RDC: new shot arrived before club data - sending previous shot without it");
            self.emit_open_connect_shot(&prev_shot, None);
        }
        if let Some(club) = fresh_club {
            self.emit_open_connect_shot(&shot, Some(&club));
        } else if split {
            self.emit_ball_data(shot, token);
        } else {
            self.emit_after_merge_wait(token);
        }
    }

    /// Send the stashed shot `token` without club data if none came in time.
    fn emit_after_merge_wait(&self, token: u64) {
        let client = self.clone();
        let sid = self.session_id.load(Ordering::SeqCst);
        tokio::spawn(async move {
            tokio::time::sleep(CLUB_MERGE_WAIT).await;
            if !client.is_current_session(sid) {
                client
                    .ctx
                    .logger
                    .debug("RDC: club data wait abandoned - session changed");
                return;
            }
            let shot_to_emit = {
                let Ok(mut guard) = client.pending_shot.lock() else {
                    client
                        .ctx
                        .logger
                        .error("RDC: shot dropped - pending shot lock poisoned");
                    return;
                };
                guard
                    .pending_shot
                    .take_if(|(t, _)| *t == token)
                    .map(|(_, shot)| shot)
            };
            if let Some(shot) = shot_to_emit {
                client.ctx.logger.debug(format!(
                    "RDC: no club data within {} ms - sending shot without it",
                    CLUB_MERGE_WAIT.as_millis()
                ));
                client.emit_open_connect_shot(&shot, None);
            }
        });
    }

    /// Split packets: send the ball data now, and remember the shot for the club
    /// data. If that does not come, the club speed of the ball event is sent
    /// instead, so that the simulator gets one in any case.
    fn emit_ball_data(&self, shot: RdcShotParameters, token: u64) {
        let shot_number = self.ctx.next_shot_number();
        let msg = self.open_connect_message(shot_number, &shot, None);
        self.queue_for_open_connect(msg.ball_only(), "ball data, club data follows");
        if let Ok(mut guard) = self.pending_shot.lock() {
            guard.split_shot = Some(SplitShot {
                token,
                shot_number,
                shot,
            });
        }
        let client = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SPLIT_CLUB_WAIT).await;
            let late = client
                .pending_shot
                .lock()
                .ok()
                .and_then(|mut guard| guard.split_shot.take_if(|s| s.token == token));
            let Some(late) = late else { return };
            client.ctx.logger.info(format!(
                "RDC: no club data for shot #{} within {} ms",
                late.shot_number,
                SPLIT_CLUB_WAIT.as_millis()
            ));
            if late.shot.club_speed > 0.0 {
                client.emit_club_data(&late, None);
            }
        });
    }

    /// Split packets: the second one.
    fn emit_club_data(&self, sent: &SplitShot, club: Option<&RdcClubData>) {
        let msg = self.open_connect_message(sent.shot_number, &sent.shot, club);
        self.queue_for_open_connect(msg.club_only(), "club data");
    }

    /// Forget the shots of the session. One that still waits for its club data
    /// goes out without it: the ball was hit.
    pub(super) fn finish_pending_shot(&self) {
        let pending = self
            .pending_shot
            .lock()
            .ok()
            .and_then(|mut guard| guard.clear_session());
        if let Some(shot) = pending {
            self.emit_open_connect_shot(&shot, None);
        }
    }

    /// GAP-01: `ClubDataParameters` (`9046` / `9036`) — merge with the stashed
    /// shot (emitting immediately), or send as the second packet of a split shot,
    /// or store as the 2 s `recent_club`.
    pub(super) fn handle_club_data(&self, message: &Value) {
        self.trace_raw_event("ClubDataParameters", message);
        let payload = rdc_payload_of(message);
        let club: RdcClubData = match serde_json::from_value(payload) {
            Ok(club) => club,
            Err(e) => {
                self.ctx.logger.error(format!(
                    "RDC: ClubDataParameters (9046/9036) parse failed: {e}"
                ));
                return;
            }
        };
        self.debug_parsed("ClubDataParameters", &club);
        if club.attack_angle.is_none() && club.club_path.is_none() && club.club_speed.is_none() {
            self.ctx
                .logger
                .warn("RDC: ClubDataParameters (9046/9036) carries no club metrics");
        }
        let (pending, split) = {
            let Ok(mut guard) = self.pending_shot.lock() else {
                self.ctx
                    .logger
                    .error("RDC: club data dropped - pending shot lock poisoned");
                return;
            };
            let pending = guard.pending_shot.take();
            let split = guard.split_shot.take();
            if pending.is_none() && split.is_none() {
                guard.recent_club = Some((Instant::now(), club.clone()));
            }
            (pending, split)
        };
        if let Some((_, shot)) = pending {
            self.emit_open_connect_shot(&shot, Some(&club));
        } else if let Some(sent) = split {
            self.emit_club_data(&sent, Some(&club));
        } else {
            self.ctx
                .logger
                .debug("RDC: club data arrived before its shot - held for 2 s");
        }
    }

    /// GAP-01: `DrySwingParameters` (`9047`) — logged, ends the
    /// wait for club data and clears any stale `recent_club`, so dry-swing club
    /// metrics never leak onto a shot, and is NEVER forwarded to OpenConnect.
    pub(super) fn handle_dry_swing(&self, chain: &mut RdcChain, message: &Value) {
        self.note_shot_activity(chain);
        self.finish_pending_shot();
        self.trace_raw_event("DrySwingParameters", message);
        let payload = rdc_payload_of(message);
        let missing = missing_fields(&payload, &["ClubSpeed"]);
        match serde_json::from_value::<RdcDrySwing>(payload) {
            Ok(dry) => {
                self.debug_parsed("DrySwingParameters", &dry);
                if !missing.is_empty() {
                    self.ctx
                        .logger
                        .warn("RDC: DrySwingParameters (9047) missing ClubSpeed");
                }
                let mph = round1(dry.club_speed * MS_TO_MPH);
                self.ctx.logger.info(format!(
                    "RDC: dry swing (9047) club speed {mph} mph, valid={:?}",
                    dry.valid_dry_swing_params
                ));
            }
            Err(e) => self
                .ctx
                .logger
                .error(format!("RDC: DrySwingParameters (9047) parse failed: {e}")),
        }
        self.log_event("DrySwingParameters", message);
    }

    fn open_connect_message(
        &self,
        shot_number: i32,
        shot: &RdcShotParameters,
        club: Option<&RdcClubData>,
    ) -> OpenConnectApiMessage {
        let settings = self.ctx.get_settings();
        build_rdc_open_connect_shot(
            shot_number,
            settings.open_connect.pretend_sgo,
            shot,
            club,
        )
    }

    /// GAP-01: convert and emit one OpenConnect shot message.
    pub(super) fn emit_open_connect_shot(
        &self,
        shot: &RdcShotParameters,
        club: Option<&RdcClubData>,
    ) {
        let msg = self.open_connect_message(self.ctx.next_shot_number(), shot, club);
        let contents = if club.is_some() {
            "with club data"
        } else {
            "without club data"
        };
        self.queue_for_open_connect(msg, contents);
    }

    fn queue_for_open_connect(&self, msg: OpenConnectApiMessage, contents: &str) {
        let shot_number = msg.shot_number;
        match msg.to_json() {
            Ok(json) => self
                .ctx
                .logger
                .debug(format!("RDC Shot -> OpenConnect: {json}")),
            Err(e) => self.ctx.logger.error(format!(
                "RDC: shot #{shot_number} OpenConnect serialize failed: {e}"
            )),
        }
        self.ctx.send(BackendCommand::SendShot(msg));
        self.ctx.logger.info(format!(
            "RDC: shot #{shot_number} queued for OpenConnect ({contents})"
        ));
    }

    /// The shot that a clip announced now belongs to. Asked for right away, not
    /// when the download is done: the next ball may be hit by then. A shot that
    /// still waits for its club data is only stored afterwards, so then the
    /// answer takes a moment.
    pub(super) fn announced_shot_id(&self) -> impl Future<Output = Option<String>> {
        let ctx = self.ctx.clone();
        let newest = ctx.latest_shot_id();
        let waiting = self
            .pending_shot
            .lock()
            .is_ok_and(|guard| guard.pending_shot.is_some());
        let lookup = waiting.then(|| {
            let before = newest.clone();
            tokio::spawn(async move {
                // Sending it may include a reconnect to the simulator.
                let deadline = Instant::now() + CLUB_MERGE_WAIT + Duration::from_secs(5);
                while ctx.latest_shot_id() == before && Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                ctx.latest_shot_id()
            })
        });
        async move {
            match lookup {
                Some(lookup) => lookup.await.unwrap_or(newest),
                None => newest,
            }
        }
    }

    /// `9012 MLMFileReady`: download the shot video over `ZMQFileTransfer`
    /// into a temporary file on a bounded background task, then hand it to
    /// the backend as [`BackendCommand::ShotClipReady`]. The backend moves it
    /// into `shots/<session>/<shot-id>_angle_N.mp4` (attaching it to the
    /// shot that was the newest when the file was announced) and deletes the temporary file on every
    /// path — nothing is cached outside `shots/`, and `shots/` itself is
    /// never auto-pruned.
    pub(super) fn handle_file_ready(&self, value: &Value, ip: &str) {
        self.trace_raw_event("MLMFileReady", value);
        let Some(announcement) =
            crate::launch_monitor::mlm2pro::file_transfer::parse_shot_video_announcement(value)
        else {
            self.ctx
                .logger
                .warn("RDC: evt9012 MLMFileReady has no file name - shot video skipped");
            self.diag_evt("evt9012 MLMFileReady", value);
            return;
        };

        self.ctx.logger.info(format!(
            "RDC evt9012 shot video ready: {} ({}fps, shot frame {})",
            announcement.file_name, announcement.fps, announcement.shot_frame
        ));

        if !self.ctx.get_settings().video.auto_download_shot_videos {
            self.ctx.logger.warn(format!(
                "RDC: shot video {} skipped - auto-download is disabled",
                announcement.file_name
            ));
            return;
        }

        let ip = ip.trim().to_string();
        if ip.is_empty() {
            self.ctx
                .logger
                .warn("RDC: cannot fetch shot video - no device IP known");
            return;
        }

        let ctx = self.ctx.clone();
        let sem = Arc::clone(&self.file_transfer_sem);
        let ports = self.transfer_ports;
        let file_name = announcement.file_name.clone();
        let shot_id = self.announced_shot_id();

        tokio::spawn(async move {
            let Ok(permit) = sem.acquire_owned().await else {
                ctx.logger.warn(format!(
                    "FileTransfer: {file_name} dropped - transfer queue closed"
                ));
                return;
            };

            ctx.logger.debug(format!(
                "FileTransfer: request file={file_name} device={ip} fps={}",
                announcement.fps
            ));
            let started = Instant::now();
            let dest = temp_clip_path(&file_name);
            let source = file_transfer::ZmqClipSource::new(ctx.clone(), ip).with_ports(ports);
            let fetched = source.fetch_clip(announcement, dest).await;
            release_transfer(permit);
            match fetched {
                Ok(download) => {
                    ctx.logger.info(format!(
                        "FileTransfer: {file_name} downloaded ({} bytes) in {} ms",
                        download.bytes,
                        started.elapsed().as_millis()
                    ));
                    // The backend attaches it to the shot as the
                    // Down-The-Line angle and removes the temporary file.
                    ctx.send(BackendCommand::ShotClipReady(ShotClipDownload {
                        angle: Some(SWING_ANGLE),
                        shot_id: shot_id.await,
                        ..download
                    }));
                }
                Err(e) => {
                    ctx.logger.error(format!(
                        "FileTransfer: {file_name} download failed after {} ms: {e}",
                        started.elapsed().as_millis()
                    ));
                }
            }
        });
    }

    /// `9002 MLMRiffReady`: the Impact Vision high-speed frame zip of the
    /// shot just announced by `9012` — both share the `RIFF_<ts>` stem, which
    /// is how they are tied to the same shot. The device stores no second
    /// video: like the official app, this downloads the zip over the same
    /// `ZMQFileTransfer` channel, extracts the GS camera's frames and
    /// generates the Impact Vision mp4 locally (see [`riff`]), then hands it
    /// to the backend as the shot's second angle.
    pub(super) fn handle_riff_ready(&self, value: &Value, ip: &str) {
        self.trace_raw_event("MLMRiffReady", value);
        let Some(announcement) = file_transfer::parse_shot_video_announcement(value) else {
            self.ctx
                .logger
                .warn("RDC: evt9002 MLMRiffReady has no file name - Impact Vision skipped");
            self.diag_evt("evt9002 MLMRiffReady", value);
            return;
        };
        let stem = riff::riff_stem(&announcement.file_name);

        if !self.ctx.get_settings().video.auto_download_shot_videos {
            self.ctx.logger.warn(format!(
                "RDC: Impact Vision {stem} skipped - shot video auto-download is disabled"
            ));
            return;
        }

        let ip = ip.trim().to_string();
        if ip.is_empty() {
            self.ctx
                .logger
                .warn("RDC: cannot fetch Impact Vision - no device IP known");
            return;
        }

        let ctx = self.ctx.clone();
        let sem = Arc::clone(&self.file_transfer_sem);
        let ports = self.transfer_ports;
        let file_name = announcement.file_name.clone();
        let shot_id = self.announced_shot_id();

        tokio::spawn(async move {
            let Ok(permit) = sem.acquire_owned().await else {
                ctx.logger.warn(format!(
                    "FileTransfer: {file_name} dropped - transfer queue closed"
                ));
                return;
            };

            ctx.logger.info(format!(
                "FileTransfer: Impact Vision {stem} ready on device ({file_name})"
            ));
            let started = Instant::now();
            let (zip_path, work_dir) = temp_riff_paths(&file_name);
            let frames_dir = work_dir.join("frames");
            // Outside `work_dir`, so cleaning the work directory up cannot
            // take the generated clip with it.
            let video = work_dir.with_extension("mp4");
            let source = file_transfer::ZmqClipSource::new(ctx.clone(), ip).with_ports(ports);
            let zip_announcement = crate::video::ShotClipAnnouncement {
                file_name: file_name.clone(),
                fps: 0,
                shot_frame: 0,
            };
            let fetched = source.fetch_clip(zip_announcement, zip_path.clone()).await;
            // The next file need not wait for ffmpeg.
            release_transfer(permit);
            let bytes = match fetched {
                Ok(download) => download.bytes,
                Err(e) => {
                    ctx.logger.error(format!(
                        "FileTransfer: {file_name} download failed after {} ms: {e}",
                        started.elapsed().as_millis()
                    ));
                    let _ = std::fs::remove_file(&zip_path);
                    return;
                }
            };

            // Extract + ffmpeg run off the async worker pool; every temporary
            // file is removed afterwards, whatever the outcome.
            let zip_for_task = zip_path.clone();
            let generated = tokio::task::spawn_blocking(move || {
                let frames = riff::extract_riff_zip(&zip_for_task, &frames_dir)?;
                if let Err(e) = riff::generate_impact_video(&frames_dir, &video) {
                    let _ = std::fs::remove_file(&video);
                    return Err(e);
                }
                Ok((video, frames))
            })
            .await;

            let _ = std::fs::remove_file(&zip_path);
            let _ = std::fs::remove_dir_all(&work_dir);

            match generated {
                Ok(Ok((video, frames))) => {
                    ctx.logger.info(format!(
                        "FileTransfer: Impact Vision {stem} generated from {frames} frames ({bytes} byte zip) in {} ms",
                        started.elapsed().as_millis()
                    ));
                    // The backend attaches it to the shot as the Impact
                    // Vision angle and removes the temporary file.
                    ctx.send(BackendCommand::ShotClipReady(ShotClipDownload {
                        path: video,
                        bytes,
                        fps: riff::IMPACT_VIDEO_FPS,
                        angle: Some(IMPACT_ANGLE),
                        shot_id: shot_id.await,
                    }));
                }
                Ok(Err(e)) => {
                    ctx.logger
                        .error(format!("RDC: Impact Vision {stem} generation failed: {e}"))
                }
                Err(e) => ctx.logger.error(format!(
                    "RDC: Impact Vision {stem} generation task failed: {e}"
                )),
            }
        });
    }
}

/// Let the next download start once the unit is done with this one.
fn release_transfer(permit: tokio::sync::OwnedSemaphorePermit) {
    tokio::spawn(async move {
        tokio::time::sleep(file_transfer::RETRY_BACKOFF).await;
        drop(permit);
    });
}

static TEMP_CLIP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A unique temporary path for one downloaded shot clip. The file is a
/// transfer scratch space only: [`BackendCommand::ShotClipReady`] hands it to
/// the shot store, which moves it into `shots/` and deletes it on every
/// failure path.
fn temp_clip_path(file_name: &str) -> PathBuf {
    let safe = file_transfer::safe_file_name(file_name);
    let seq = TEMP_CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "mlm2pro-shot-{pid}-{seq}-{safe}",
        pid = std::process::id()
    ))
}

/// Unique temporary paths for one `9002` RIFF download: the zip itself and a
/// work directory for its extracted frames and the generated Impact Vision
/// mp4. Both are removed once handled.
fn temp_riff_paths(file_name: &str) -> (PathBuf, PathBuf) {
    let safe = file_transfer::safe_file_name(file_name);
    let seq = TEMP_CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let zip = std::env::temp_dir().join(format!("mlm2pro-riff-{pid}-{seq}-{safe}"));
    let work = std::env::temp_dir().join(format!("mlm2pro-riff-{pid}-{seq}.d"));
    (zip, work)
}
