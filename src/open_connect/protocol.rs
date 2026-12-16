use crate::measurement::{
    calculate_back_spin, calculate_side_spin, calculate_smash_factor, round1, ShotRecord,
};
use crate::state::SharedContext;
use rand::Rng;
use serde::ser::Error as _;
use serde::{Deserialize, Serialize};

/// Hard upper bound on a single streamed OpenConnect JSON object frame (64 KiB).
pub const MAX_JSON_FRAME_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BallData {
    #[serde(alias = "speed", default)]
    pub speed: f64,
    #[serde(alias = "spinAxis", default)]
    pub spin_axis: f64,
    #[serde(alias = "totalSpin", default)]
    pub total_spin: f64,
    #[serde(alias = "backSpin", default)]
    pub back_spin: f64,
    #[serde(alias = "sideSpin", default)]
    pub side_spin: f64,
    #[serde(rename = "Hla", alias = "HLA", alias = "hla", default)]
    pub hla: f64,
    #[serde(rename = "Vla", alias = "VLA", alias = "vla", default)]
    pub vla: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ClubData {
    #[serde(alias = "speed", default)]
    pub speed: f64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub angle_of_attack: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub path: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub face_to_target: Option<f64>,
    /// Dynamic loft.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub loft: Option<f64>,
}

impl ClubData {
    pub fn from_speed(speed: f64) -> Self {
        Self {
            speed,
            angle_of_attack: None,
            path: None,
            face_to_target: None,
            loft: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ShotDataOptions {
    #[serde(alias = "containsBallData", default)]
    pub contains_ball_data: bool,
    #[serde(alias = "containsClubData", default)]
    pub contains_club_data: bool,
    #[serde(alias = "launchMonitorIsReady", default = "default_true")]
    pub launch_monitor_is_ready: bool,
    #[serde(alias = "isHeartBeat", default)]
    pub is_heart_beat: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct OpenConnectApiMessage {
    #[serde(alias = "DeviceID", alias = "deviceId", default)]
    pub device_id: String,
    #[serde(alias = "units", default = "default_units")]
    pub units: String,
    #[serde(alias = "shotNumber", default)]
    pub shot_number: i32,
    #[serde(
        alias = "APIversion",
        alias = "apiVersion",
        default = "default_api_version"
    )]
    pub api_version: String,
    #[serde(
        alias = "ballData",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub ball_data: Option<BallData>,
    #[serde(alias = "clubData", default)]
    pub club_data: Option<ClubData>,
    #[serde(alias = "shotDataOptions", default)]
    pub shot_data_options: Option<ShotDataOptions>,
}

fn default_units() -> String {
    "Yards".to_string()
}

fn default_api_version() -> String {
    "1".to_string()
}

fn check_finite(val: f64, field: &str) -> Result<(), serde_json::Error> {
    if val.is_finite() {
        Ok(())
    } else {
        Err(serde_json::Error::custom(format!(
            "non-finite float in {field}: {val}"
        )))
    }
}

fn validate_message_floats(msg: &OpenConnectApiMessage) -> Result<(), serde_json::Error> {
    if let Some(b) = &msg.ball_data {
        check_finite(b.speed, "BallData.Speed")?;
        check_finite(b.spin_axis, "BallData.SpinAxis")?;
        check_finite(b.total_spin, "BallData.TotalSpin")?;
        check_finite(b.back_spin, "BallData.BackSpin")?;
        check_finite(b.side_spin, "BallData.SideSpin")?;
        check_finite(b.hla, "BallData.Hla")?;
        check_finite(b.vla, "BallData.Vla")?;
    }
    if let Some(c) = &msg.club_data {
        check_finite(c.speed, "ClubData.Speed")?;
        if let Some(aoa) = c.angle_of_attack {
            check_finite(aoa, "ClubData.AngleOfAttack")?;
        }
        if let Some(path) = c.path {
            check_finite(path, "ClubData.Path")?;
        }
        if let Some(face) = c.face_to_target {
            check_finite(face, "ClubData.FaceToTarget")?;
        }
        if let Some(loft) = c.loft {
            check_finite(loft, "ClubData.Loft")?;
        }
    }
    Ok(())
}

/// How the app has always identified itself to simulators, for shots from any
/// source (launch monitor, putting, test shots). Part of the wire format.
const DEVICE_ID: &str = "GSPRO-MLM2PRO";

impl OpenConnectApiMessage {
    pub fn new_shot(
        shot_number: i32,
        pretend_square_golf: bool,
        ball_data: BallData,
        club_data: Option<ClubData>,
        contains_club_data: bool,
    ) -> Self {
        Self {
            device_id: if pretend_square_golf {
                "SquareGolf".to_string()
            } else {
                DEVICE_ID.to_string()
            },
            units: "Yards".to_string(),
            shot_number,
            api_version: "1".to_string(),
            ball_data: Some(ball_data),
            club_data,
            shot_data_options: Some(ShotDataOptions {
                contains_ball_data: true,
                contains_club_data,
                launch_monitor_is_ready: true,
                is_heart_beat: false,
            }),
        }
    }

    /// First of two split packets: flagged to contain the ball data only. Club
    /// data known already stays in here for the shot list; [`Self::to_json`]
    /// does not send it.
    pub fn ball_only(mut self) -> Self {
        if let Some(options) = &mut self.shot_data_options {
            options.contains_club_data = false;
        }
        self
    }

    /// Second of two split packets: the club data of the ball that was sent with
    /// the same shot number.
    pub fn club_only(mut self) -> Self {
        self.ball_data = None;
        if let Some(options) = &mut self.shot_data_options {
            options.contains_ball_data = false;
            options.contains_club_data = true;
        }
        self
    }

    /// Whether this is a [`Self::club_only`] packet.
    pub fn is_club_only(&self) -> bool {
        self.ball_data.is_none()
            && self.club_data.is_some()
            && self
                .shot_data_options
                .as_ref()
                .is_some_and(|o| o.contains_club_data && !o.contains_ball_data)
    }

    pub fn random_test_shot(shot_number: i32, pretend_square_golf: bool) -> Self {
        let mut rng = rand::thread_rng();
        let speed = round1(rng.gen_range(30.0..160.0));
        let spin_axis = round1(rng.gen_range(-20.0..20.0));
        let total_spin: f64 = rng.gen_range(2000.0_f64..13000.0_f64).round();
        let back_spin = calculate_back_spin(total_spin, spin_axis);
        let side_spin = calculate_side_spin(total_spin, spin_axis);
        let hla = round1(rng.gen_range(-5.0..5.0));
        let vla = round1(rng.gen_range(10.0..40.0));
        let club_speed = round1(rng.gen_range(30.0..160.0));

        Self::new_shot(
            shot_number,
            pretend_square_golf,
            BallData {
                speed,
                spin_axis,
                total_spin,
                back_spin,
                side_spin,
                hla,
                vla,
            },
            Some(ClubData::from_speed(club_speed)),
            true,
        )
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        validate_message_floats(self)?;
        let has_club = |o: &ShotDataOptions| o.contains_club_data;
        if self.club_data.is_some() && !self.shot_data_options.as_ref().is_none_or(has_club) {
            return serde_json::to_string(&Self {
                club_data: None,
                ..self.clone()
            });
        }
        serde_json::to_string(self)
    }

    pub fn build_payload(&self, pretend_square_golf: bool) -> Result<String, serde_json::Error> {
        if pretend_square_golf {
            build_square_golf_shot_message(self)
        } else {
            self.to_json()
        }
    }
}

pub fn build_square_golf_keepalive_message() -> &'static str {
    "{\"DeviceID\":\"SquareGolf\",\"Units\":\"Yards\",\"ShotNumber\":2,\"APIversion\":\"1\",\"BallData\":{\"Speed\":0.0,\"SpinAxis\":0.0,\"TotalSpin\":0.0,\"BackSpin\":0.0,\"SideSpin\":0.0,\"HLA\":0.0,\"VLA\":0.0,\"CarryDistance\":0.0},\"ClubData\":{\"Speed\":0.0,\"AngleOfAttack\":0.0,\"FaceToTarget\":0.0,\"Lie\":0.0,\"Loft\":0.0,\"Path\":0.0,\"SpeedAtImpact\":0.0,\"VerticalFaceImpact\":0.0,\"HorizontalFaceImpact\":0.0,\"ClosureRate\":0.0},\"ShotDataOptions\":{\"ContainsBallData\":false,\"ContainsClubData\":false,\"LaunchMonitorIsReady\":true,\"LaunchMonitorBallDetected\":true,\"IsHeartBeat\":false}}"
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SquareGolfShotPayload {
    #[serde(rename = "DeviceID")]
    device_id: &'static str,
    units: &'static str,
    shot_number: i32,
    #[serde(rename = "APIversion")]
    api_version: &'static str,
    ball_data: SquareGolfBallData,
    club_data: SquareGolfClubData,
    shot_data_options: SquareGolfShotDataOptions,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SquareGolfBallData {
    speed: f64,
    spin_axis: f64,
    total_spin: f64,
    back_spin: f64,
    side_spin: f64,
    #[serde(rename = "HLA")]
    hla: f64,
    #[serde(rename = "VLA")]
    vla: f64,
    carry_distance: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SquareGolfClubData {
    speed: f64,
    angle_of_attack: f64,
    face_to_target: f64,
    lie: f64,
    loft: f64,
    path: f64,
    speed_at_impact: f64,
    vertical_face_impact: f64,
    horizontal_face_impact: f64,
    closure_rate: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SquareGolfShotDataOptions {
    contains_ball_data: bool,
    contains_club_data: bool,
    launch_monitor_is_ready: bool,
    launch_monitor_ball_detected: bool,
    is_heart_beat: bool,
}

pub fn build_square_golf_shot_message(
    msg: &OpenConnectApiMessage,
) -> Result<String, serde_json::Error> {
    validate_message_floats(msg)?;
    let b = msg.ball_data.as_ref();
    let c = msg.club_data.as_ref();
    let payload = SquareGolfShotPayload {
        device_id: "SquareGolf",
        units: "Yards",
        shot_number: msg.shot_number,
        api_version: "1",
        ball_data: SquareGolfBallData {
            speed: b.map(|x| x.speed).unwrap_or(0.0),
            spin_axis: b.map(|x| x.spin_axis).unwrap_or(0.0),
            total_spin: b.map(|x| x.total_spin).unwrap_or(0.0),
            back_spin: b.map(|x| x.back_spin).unwrap_or(0.0),
            side_spin: b.map(|x| x.side_spin).unwrap_or(0.0),
            hla: b.map(|x| x.hla).unwrap_or(0.0),
            vla: b.map(|x| x.vla).unwrap_or(0.0),
            carry_distance: 200.0,
        },
        club_data: SquareGolfClubData {
            speed: c.map(|x| x.speed).unwrap_or(100.0),
            angle_of_attack: c.and_then(|x| x.angle_of_attack).unwrap_or(0.1),
            face_to_target: c.and_then(|x| x.face_to_target).unwrap_or(0.6),
            lie: 50.0,
            loft: c.and_then(|x| x.loft).unwrap_or(12.5),
            path: c.and_then(|x| x.path).unwrap_or(1.1),
            speed_at_impact: 110.0,
            vertical_face_impact: 0.1,
            horizontal_face_impact: -0.1,
            closure_rate: 1.4,
        },
        shot_data_options: SquareGolfShotDataOptions {
            contains_ball_data: true,
            contains_club_data: true,
            launch_monitor_is_ready: true,
            launch_monitor_ball_detected: true,
            is_heart_beat: true,
        },
    };
    serde_json::to_string(&payload)
}

#[derive(Debug, Clone, Deserialize)]
pub struct OpenConnectApiResponse {
    #[serde(alias = "Code")]
    pub code: i32,
    #[serde(alias = "Player", alias = "player", default)]
    pub player: Option<PlayerInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlayerInfo {
    #[serde(alias = "Handed", alias = "handed", default)]
    pub handed: Option<String>,
    #[serde(alias = "Club", alias = "club", default)]
    pub club: Option<String>,
    #[serde(alias = "DistanceToTarget", alias = "distanceToTarget", default)]
    pub distance_to_target: Option<f32>,
}

pub fn normalize_club_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix('_') {
        stripped.to_uppercase()
    } else {
        trimmed.to_uppercase()
    }
}

pub fn normalize_handed(raw: &str) -> String {
    match raw.trim().to_uppercase().as_str() {
        "RH" => "RIGHT".to_string(),
        "LH" => "LEFT".to_string(),
        _ => String::new(),
    }
}

pub fn shot_record_from_msg(
    msg: &OpenConnectApiMessage,
    ctx: &SharedContext,
    result: &str,
) -> ShotRecord {
    let ball_speed = msg.ball_data.as_ref().map(|b| b.speed).unwrap_or(0.0);
    let club_speed = msg.club_data.as_ref().map(|c| c.speed).unwrap_or(0.0);
    ShotRecord {
        shot_number: if msg.shot_number > 0 {
            msg.shot_number
        } else {
            ctx.next_shot_number()
        },
        result: result.to_string(),
        club: ctx.current_club(),
        smash_factor: calculate_smash_factor(ball_speed, club_speed),
        club_speed,
        ball_speed,
        spin_axis: msg.ball_data.as_ref().map(|b| b.spin_axis).unwrap_or(0.0),
        spin_rate: msg.ball_data.as_ref().map(|b| b.total_spin).unwrap_or(0.0),
        hla: msg.ball_data.as_ref().map(|b| b.hla).unwrap_or(0.0),
        vla: msg.ball_data.as_ref().map(|b| b.vla).unwrap_or(0.0),
        back_spin: msg.ball_data.as_ref().map(|b| b.back_spin).unwrap_or(0.0),
        side_spin: msg.ball_data.as_ref().map(|b| b.side_spin).unwrap_or(0.0),
        attack_angle: msg.club_data.as_ref().and_then(|c| c.angle_of_attack),
        club_path: msg.club_data.as_ref().and_then(|c| c.path),
    }
}

/// Byte-level streaming JSON object framer with bounded buffering.
///
/// Tracks `{`/`}` brace depth while respecting `"..."` string literals and `\`
/// escape sequences directly on raw bytes so multi-byte UTF-8 sequences split
/// across TCP reads decode losslessly once an object completes.
#[derive(Debug)]
pub struct JsonObjectFramer {
    buf: Vec<u8>,
    max_bytes: usize,
    depth: usize,
    in_string: bool,
    escaped: bool,
    overflow_count: usize,
}

impl Default for JsonObjectFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl JsonObjectFramer {
    pub fn new() -> Self {
        Self::with_max_bytes(MAX_JSON_FRAME_BYTES)
    }

    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes: max_bytes.max(2),
            depth: 0,
            in_string: false,
            escaped: false,
            overflow_count: 0,
        }
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.depth = 0;
        self.in_string = false;
        self.escaped = false;
    }

    pub fn take_overflow_count(&mut self) -> usize {
        std::mem::take(&mut self.overflow_count)
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in chunk {
            if self.depth == 0 {
                if b == b'{' {
                    self.buf.clear();
                    self.buf.push(b);
                    self.depth = 1;
                    self.in_string = false;
                    self.escaped = false;
                }
                continue;
            }

            self.buf.push(b);
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if b == b'\\' {
                    self.escaped = true;
                } else if b == b'"' {
                    self.in_string = false;
                }
            } else {
                match b {
                    b'"' => self.in_string = true,
                    b'{' => self.depth += 1,
                    b'}' => {
                        self.depth -= 1;
                        if self.depth == 0 {
                            let raw = std::mem::take(&mut self.buf);
                            let text = match String::from_utf8(raw) {
                                Ok(valid) => valid,
                                Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
                            };
                            out.push(text);
                            continue;
                        }
                    }
                    _ => {}
                }
            }

            if self.depth > 0 && self.buf.len() >= self.max_bytes {
                self.overflow_count += 1;
                self.reset();
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framer_handles_nested_object_split_after_inner_brace() {
        let mut framer = JsonObjectFramer::new();
        let part1 = br#"{"Code":201,"Player":{"Club":"7I"}"#;
        let part2 = b"}";

        assert!(framer.push(part1).is_empty());
        let completed = framer.push(part2);
        assert_eq!(completed, vec![r#"{"Code":201,"Player":{"Club":"7I"}}"#]);
        assert_eq!(framer.take_overflow_count(), 0);
    }

    #[test]
    fn framer_handles_concatenated_json_without_newlines() {
        let mut framer = JsonObjectFramer::new();
        let completed = framer.push(br#"{"Code":200}{"Code":201,"Player":{"Club":"PT"}}"#);
        assert_eq!(
            completed,
            vec![r#"{"Code":200}"#, r#"{"Code":201,"Player":{"Club":"PT"}}"#]
        );
    }

    #[test]
    fn framer_handles_multiline_pretty_printed_json() {
        let mut framer = JsonObjectFramer::new();
        let pretty = "{\n  \"Code\": 201,\n  \"Player\": {\n    \"Handed\": \"RH\",\n    \"Club\": \"DR\"\n  }\n}\n";
        let completed = framer.push(pretty.as_bytes());
        assert_eq!(completed.len(), 1);
        let parsed: OpenConnectApiResponse = serde_json::from_str(&completed[0]).unwrap();
        assert_eq!(parsed.code, 201);
        assert_eq!(parsed.player.unwrap().club.as_deref(), Some("DR"));
    }

    #[test]
    fn framer_handles_split_multibyte_utf8_and_escaped_braces_in_strings() {
        let mut framer = JsonObjectFramer::new();
        let full = r#"{"Note":"café \"} \\","Code":200}"#.as_bytes();
        // Split right inside the two-byte UTF-8 sequence for 'é' (0xC3 0xA9).
        let split_at = full.iter().position(|&b| b == 0xC3).unwrap() + 1;

        assert!(framer.push(&full[..split_at]).is_empty());
        let completed = framer.push(&full[split_at..]);
        assert_eq!(completed, vec![r#"{"Note":"café \"} \\","Code":200}"#]);
        let v: serde_json::Value = serde_json::from_str(&completed[0]).unwrap();
        assert_eq!(v["Note"], "café \"} \\");
        assert_eq!(v["Code"], 200);
    }

    #[test]
    fn framer_recovers_after_bounded_buffer_overflow() {
        let mut framer = JsonObjectFramer::with_max_bytes(64);
        let mut oversized = Vec::from(br#"{"garbage":""#.as_slice());
        oversized.extend_from_slice(&[b'x'; 128]);
        oversized.extend_from_slice(br#""}{"Code":200}"#);

        let completed = framer.push(&oversized);
        assert_eq!(framer.take_overflow_count(), 1);
        assert_eq!(completed, vec![r#"{"Code":200}"#]);
    }

    #[test]
    fn framer_allows_exact_max_bytes_frame() {
        let exact = br#"{"Code":200}"#;
        let mut framer = JsonObjectFramer::with_max_bytes(exact.len());
        assert_eq!(framer.push(exact), vec![r#"{"Code":200}"#]);
        assert_eq!(framer.take_overflow_count(), 0);
    }

    #[test]
    fn open_connect_response_parses_club_and_handed() {
        let json = r#"{"Code":201,"Player":{"Handed":"RH","Club":"1I","DistanceToTarget":150.5}}"#;
        let parsed: OpenConnectApiResponse = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.code, 201);
        let player = parsed.player.unwrap();
        assert_eq!(normalize_handed(player.handed.as_deref().unwrap()), "RIGHT");
        assert_eq!(normalize_club_code(player.club.as_deref().unwrap()), "1I");
    }

    #[test]
    fn square_golf_payloads_contain_expected_fields() {
        let keepalive = build_square_golf_keepalive_message();
        let v: serde_json::Value = serde_json::from_str(keepalive).unwrap();
        assert_eq!(v["DeviceID"], "SquareGolf");
        assert_eq!(v["ShotDataOptions"]["LaunchMonitorBallDetected"], true);

        let shot = OpenConnectApiMessage::new_shot(
            5,
            true,
            BallData {
                speed: 140.0,
                spin_axis: 1.5,
                total_spin: 3000.0,
                back_spin: 2999.0,
                side_spin: 79.0,
                hla: 0.5,
                vla: 14.0,
            },
            Some(ClubData::from_speed(100.0)),
            true,
        );
        let s = shot.build_payload(true).unwrap();
        let sv: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(sv["DeviceID"], "SquareGolf");
        assert_eq!(sv["ShotNumber"], 5);
        assert_eq!(sv["BallData"]["Speed"], 140.0);
    }

    /// GSPro takes a shot in two packets that share the shot number.
    #[test]
    fn split_packets_say_what_they_contain() {
        let ball = BallData {
            speed: 140.0,
            spin_axis: 1.5,
            total_spin: 3000.0,
            back_spin: 2999.0,
            side_spin: 79.0,
            hla: 0.5,
            vla: 14.0,
        };
        let club = ClubData {
            angle_of_attack: Some(-4.5),
            path: Some(1.7),
            ..ClubData::from_speed(100.0)
        };
        let shot = OpenConnectApiMessage::new_shot(7, false, ball, Some(club), true);
        assert!(!shot.is_club_only());
        let json = |msg: &OpenConnectApiMessage| -> serde_json::Value {
            serde_json::from_str(&msg.build_payload(false).unwrap()).unwrap()
        };

        let first = shot.clone().ball_only();
        assert!(!first.is_club_only());
        assert!(first.club_data.is_some(), "kept for the shot list");
        let v = json(&first);
        assert_eq!(v["ShotNumber"], 7);
        assert_eq!(v["BallData"]["Speed"], 140.0);
        assert!(v["ClubData"].is_null(), "{v}");
        assert_eq!(v["ShotDataOptions"]["ContainsBallData"], true);
        assert_eq!(v["ShotDataOptions"]["ContainsClubData"], false);

        let second = shot.club_only();
        assert!(second.is_club_only());
        let v = json(&second);
        assert_eq!(v["ShotNumber"], 7);
        assert!(v.get("BallData").is_none(), "{v}");
        assert_eq!(v["ClubData"]["Speed"], 100.0);
        assert_eq!(v["ClubData"]["AngleOfAttack"], -4.5);
        assert_eq!(v["ClubData"]["Path"], 1.7);
        assert_eq!(v["ShotDataOptions"]["ContainsBallData"], false);
        assert_eq!(v["ShotDataOptions"]["ContainsClubData"], true);
        assert_eq!(v["ShotDataOptions"]["IsHeartBeat"], false);
    }

    #[test]
    fn build_payload_rejects_non_finite_values() {
        let shot = OpenConnectApiMessage::new_shot(
            1,
            false,
            BallData {
                speed: 120.0,
                spin_axis: f64::NAN,
                total_spin: 3000.0,
                back_spin: 2900.0,
                side_spin: 100.0,
                hla: 0.0,
                vla: 12.0,
            },
            Some(ClubData::from_speed(95.0)),
            true,
        );
        assert!(shot.to_json().is_err());
        assert!(shot.build_payload(false).is_err());
        assert!(shot.build_payload(true).is_err());
    }
}
