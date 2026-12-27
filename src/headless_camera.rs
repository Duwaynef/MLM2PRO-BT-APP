//! `--camera <id>` (headless test option): start the camera stream(s) the
//! same way the GUI does (`MonitorCommand::StartCameraStream`), wait for the
//! unit's verdict, log it and stop again. Nothing is decoded or recorded, and
//! no command is sent that the GUI would not send.

use std::time::Duration;

use crate::launch_monitor::mlm2pro::Mlm2ProView;
use crate::launch_monitor::MonitorCommand;
use crate::state::SharedContext;

/// How long to wait for the unit's answer to one camera start.
pub const CAMERA_WAIT: Duration = Duration::from_secs(3);

/// One step of a headless camera run, in the order they are sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Probe(Phase),
    Arm,
    Disarm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Disarmed,
    Armed,
}

/// Parse one `--camera` value: `0`, `1` or a comma list `0,1`. Ids are
/// appended to `ids` without duplicates.
pub fn parse_camera_ids(value: &str, ids: &mut Vec<u8>) -> Result<(), String> {
    for part in value.split(',') {
        let id = match part.trim() {
            "0" => 0u8,
            "1" => 1u8,
            other => return Err(format!("--camera: expected 0 or 1, got \"{other}\"")),
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(())
}

/// The order of the run: camera(s) disarmed, ARM, camera(s) armed, DISARM,
/// camera(s) disarmed again.
pub fn plan(arm: bool, disarm: bool) -> Vec<Step> {
    let mut steps = vec![Step::Probe(Phase::Disarmed)];
    if arm {
        steps.push(Step::Arm);
        steps.push(Step::Probe(Phase::Armed));
        if disarm {
            steps.push(Step::Disarm);
            steps.push(Step::Probe(Phase::Disarmed));
        }
    }
    steps
}

/// FW 4.x refuses the GS stream (camera 1) while armed (9034).
pub fn skipped_on_fw4(rhost: bool, armed: bool, camera_id: u8) -> bool {
    rhost && armed && camera_id == 1
}

/// Start each camera, wait, log the result and stop it again.
pub async fn probe(ctx: &SharedContext, ids: &[u8], phase: Phase) {
    let label = match phase {
        Phase::Disarmed => "disarmed",
        Phase::Armed => "armed",
    };
    for &id in ids {
        let armed = ctx.monitor_status().is_some_and(|s| s.armed);
        let rhost = ctx.read_ui(|ui| ui.mlm2pro().native_rhost_connected);
        if skipped_on_fw4(rhost, armed, id) {
            ctx.logger.info(format!(
                "HEADLESS: camera {id} ({label}): skipped: FW 4.x refuses video while armed"
            ));
            continue;
        }
        ctx.update_ui(|ui| {
            ui.mlm2pro_mut().camera_stream_errors[id as usize] = None;
            ui.mlm2pro_mut().camera_streams[id as usize] = None;
        });
        ctx.send(MonitorCommand::StartCameraStream { camera_id: id });
        ctx.logger
            .info(format!("HEADLESS: camera {id} ({label}): start sent"));
        let deadline = tokio::time::Instant::now() + CAMERA_WAIT;
        loop {
            let (stream, error) = ctx.read_ui(|ui| {
                let m = ui.mlm2pro();
                (
                    m.camera_streams[id as usize].clone(),
                    m.camera_stream_errors[id as usize].clone(),
                )
            });
            if let Some(s) = stream {
                ctx.logger.info(format!(
                    "HEADLESS: camera {id} ({label}): started {}x{}@{}",
                    s.width, s.height, s.fps
                ));
                break;
            }
            if let Some(e) = error {
                ctx.logger
                    .info(format!("HEADLESS: camera {id} ({label}): refused: {e}"));
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                ctx.logger.info(format!(
                    "HEADLESS: camera {id} ({label}): no answer within {}s",
                    CAMERA_WAIT.as_secs()
                ));
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        ctx.send(MonitorCommand::StopCameraStream { camera_id: id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_repeated_and_lists() {
        let mut ids = Vec::new();
        parse_camera_ids("1", &mut ids).unwrap();
        parse_camera_ids("0,1", &mut ids).unwrap();
        assert_eq!(ids, [1, 0]);
        assert!(parse_camera_ids("2", &mut Vec::new()).is_err());
        assert!(parse_camera_ids("", &mut Vec::new()).is_err());
    }

    #[test]
    fn plan_order() {
        use Phase::*;
        assert_eq!(plan(false, false), [Step::Probe(Disarmed)]);
        assert_eq!(
            plan(true, false),
            [Step::Probe(Disarmed), Step::Arm, Step::Probe(Armed)]
        );
        assert_eq!(
            plan(true, true),
            [
                Step::Probe(Disarmed),
                Step::Arm,
                Step::Probe(Armed),
                Step::Disarm,
                Step::Probe(Disarmed)
            ]
        );
    }

    #[test]
    fn fw4_never_starts_gs_while_armed() {
        assert!(skipped_on_fw4(true, true, 1));
        assert!(!skipped_on_fw4(true, true, 0));
        assert!(!skipped_on_fw4(true, false, 1));
        assert!(!skipped_on_fw4(false, true, 1));
    }
}
