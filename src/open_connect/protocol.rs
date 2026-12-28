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
    /// Impact position, horizontal and vertical, inches. In process only —
    /// never serialized: the OpenConnect JSON is byte for byte what it was
    /// before this existed. Only the Omni reports it (probably mm, converted
    /// here — unconfirmed on hardware); dead centre is a measured 0, not
    /// absent.
    #[serde(skip, default)]
    pub impact_horizontal: Option<f64>,
    #[serde(skip, default)]
    pub impact_vertical: Option<f64>,
    /// The unit's `ClubDataEstType` for the club values: 0 is club data the
    /// unit measured from its observations, 3 is a club it never saw, and
    /// anything else stays an estimate. In process only — never serialized,
    /// and it goes to no simulator: the quality badge reads it off the
    /// stored shot.
    #[serde(skip, default)]
    pub est_type: Option<i64>,
    /// How many GS club observations the club data was measured from (the
    /// unit's `ClubDataNumGsObs`), in process only — never serialized.
    #[serde(skip, default)]
    pub num_gs_obs: Option<i64>,
    /// The club fit's projection error (the unit's `ClubDataProjError`). Its
    /// unit is unknown, so nothing displays it; it is stored with the shot
    /// and never serialized or sent.
    #[serde(skip, default)]
    pub proj_error: Option<f64>,
}

impl ClubData {
    pub fn from_speed(speed: f64) -> Self {
        Self {
            speed,
            angle_of_attack: None,
            path: None,
            face_to_target: None,
            loft: None,
            impact_horizontal: None,
            impact_vertical: None,
            est_type: None,
            num_gs_obs: None,
            proj_error: None,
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
    /// Whether the launch monitor sees a ball (OpenAPI status). Absent from
    /// the JSON unless a driver knows: today's messages stay byte for byte
    /// what they were.
    #[serde(
        alias = "launchMonitorBallDetected",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub launch_monitor_ball_detected: Option<bool>,
    #[serde(alias = "isHeartBeat", default)]
    pub is_heart_beat: bool,
}

fn default_true() -> bool {
    true
}

/// The launch monitor's own extra values for one shot — carried in process
/// for the app's storage and display, never sent to the simulator: the
/// OpenConnect JSON is byte for byte what it was before this existed.
/// Distances in yards, angles in degrees; `None` = the unit did not measure
/// it (a 0 distance is absent, never 0.0). The yard values from the metric
/// sources are unconfirmed on hardware (see [`crate::measurement::M_TO_YD`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LmShotExtras {
    pub carry: Option<f64>,
    pub total: Option<f64>,
    pub side_carry: Option<f64>,
    pub apex: Option<f64>,
    pub descent_angle: Option<f64>,
    /// The unit's measured flight path for this shot, when it sent one with
    /// the shot (`TracePolyCoeffsXYZ` + `TraceLastTime`): the Last Shot
    /// window's flight line draws it instead of its estimate. `None` for
    /// shots without one — older files, other monitors, a unit that sent no
    /// trace.
    pub flight_path: Option<crate::flight_path::FlightPath>,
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
    #[serde(alias = "ballData", default, skip_serializing_if = "Option::is_none")]
    pub ball_data: Option<BallData>,
    #[serde(alias = "clubData", default)]
    pub club_data: Option<ClubData>,
    #[serde(alias = "shotDataOptions", default)]
    pub shot_data_options: Option<ShotDataOptions>,
    /// Where each value came from. Never serialized: the OpenConnect JSON is
    /// byte for byte what it was before this existed — except to a Pureplay
    /// simulator over OpenConnect, where [`Self::pureplay_oc_json`] leaves
    /// out every value that is not measured, because that format cannot mark
    /// estimates. Defaults to everything Estimated, so a driver that forgets
    /// to say can never claim "measured".
    #[serde(skip, default)]
    pub provenance: ShotProvenance,
    /// The unit's own extra values, for storage and display only. Never
    /// serialized: the OpenConnect JSON is byte for byte what it was before
    /// this existed.
    #[serde(skip, default)]
    pub lm_extras: LmShotExtras,
}

/// Where a shot value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Provenance {
    /// Not claimed by anyone; the default for anything a driver does not say.
    #[default]
    Estimated,
    /// Measured by the unit for this very shot.
    Measured,
    /// Exact math from measured ones (e.g. back spin from total and axis).
    Derived,
    /// The unit did not produce a value for this field.
    Missing,
}

/// Per-value provenance of one shot. Default: every value Estimated and not
/// made up, so a forgotten driver can never claim "measured".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShotProvenance {
    pub ball_speed: Provenance,
    pub vla: Provenance,
    pub hla: Provenance,
    pub total_spin: Provenance,
    pub back_spin: Provenance,
    pub side_spin: Provenance,
    pub spin_axis: Provenance,
    pub club_speed: Provenance,
    pub attack_angle: Provenance,
    pub club_path: Provenance,
    pub face_angle: Provenance,
    pub loft: Provenance,
    /// Made up for testing, not measured at all.
    pub made_up: bool,
}

impl Default for ShotProvenance {
    fn default() -> Self {
        Self {
            ball_speed: Provenance::Estimated,
            vla: Provenance::Estimated,
            hla: Provenance::Estimated,
            total_spin: Provenance::Estimated,
            back_spin: Provenance::Estimated,
            side_spin: Provenance::Estimated,
            spin_axis: Provenance::Estimated,
            club_speed: Provenance::Estimated,
            attack_angle: Provenance::Estimated,
            club_path: Provenance::Estimated,
            face_angle: Provenance::Estimated,
            loft: Provenance::Estimated,
            made_up: false,
        }
    }
}

/// The provenance of the four spin fields of one launch-monitor shot. The
/// Bluetooth and the Wi-Fi/USB paths share this rule so the two cannot drift.
///
/// Spin is measured only with an RPT ball, else estimated. When the total,
/// back and side spin are all zero nothing was measured and all four are
/// Missing. `unit_sent` says whether the unit sent back and side spin itself;
/// when it did not, they are computed from total and axis — exact math, so
/// Derived. A value that is not finite is Missing.
///
/// Returns `(total_spin, spin_axis, back_spin, side_spin)`.
pub fn unit_spin_provenance(
    is_rpt: bool,
    total_spin: f64,
    spin_axis: f64,
    back_spin: f64,
    side_spin: f64,
    unit_sent: bool,
) -> (Provenance, Provenance, Provenance, Provenance) {
    let spin = if is_rpt {
        Provenance::Measured
    } else {
        Provenance::Estimated
    };
    if total_spin == 0.0 && back_spin == 0.0 && side_spin == 0.0 {
        return (
            Provenance::Missing,
            Provenance::Missing,
            Provenance::Missing,
            Provenance::Missing,
        );
    }
    (
        if total_spin.is_finite() {
            spin
        } else {
            Provenance::Missing
        },
        if spin_axis.is_finite() {
            spin
        } else {
            Provenance::Missing
        },
        if unit_sent {
            if back_spin.is_finite() {
                spin
            } else {
                Provenance::Missing
            }
        } else {
            Provenance::Derived
        },
        if unit_sent {
            if side_spin.is_finite() {
                spin
            } else {
                Provenance::Missing
            }
        } else {
            Provenance::Derived
        },
    )
}

/// The provenance of the two launch angles of one launch-monitor shot. The
/// Bluetooth and the Wi-Fi/USB paths share this rule so the two cannot drift.
///
/// The angles are signed: HLA is negative for a shot to the left and 0
/// straight, VLA can be 0 or negative (a topped shot), so neither a sign nor
/// a zero means "absent" — a finite angle is the unit's measurement, and only
/// a value that is not finite is Missing. With no measured ball speed there
/// was no shot at all, so the angles are Missing with it.
///
/// Returns `(vla, hla)`.
pub fn unit_angle_provenance(
    ball_speed: Provenance,
    vla: f64,
    hla: f64,
) -> (Provenance, Provenance) {
    if ball_speed != Provenance::Measured {
        return (Provenance::Missing, Provenance::Missing);
    }
    let measured = |value: f64| {
        if value.is_finite() {
            Provenance::Measured
        } else {
            Provenance::Missing
        }
    };
    (measured(vla), measured(hla))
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
        pretend_sgo: bool,
        ball_data: BallData,
        club_data: Option<ClubData>,
        contains_club_data: bool,
    ) -> Self {
        Self {
            device_id: if pretend_sgo {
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
                launch_monitor_ball_detected: None,
                is_heart_beat: false,
            }),
            // Every driver that knows better says so; the default never
            // claims more than "estimated".
            provenance: ShotProvenance::default(),
            lm_extras: LmShotExtras::default(),
        }
    }

    /// Where the values of this shot came from.
    pub fn with_provenance(mut self, provenance: ShotProvenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// The launch monitor's own extra values for this shot (see
    /// [`LmShotExtras`]). Never sent to the simulator.
    pub fn with_lm_extras(mut self, extras: LmShotExtras) -> Self {
        self.lm_extras = extras;
        self
    }

    /// Marks a shot made up for testing: no value in it was measured.
    pub fn with_made_up(mut self) -> Self {
        self.provenance.made_up = true;
        self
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

    /// Whether the message carries ball or club data: a shot (or its club
    /// half), as opposed to a status/keepalive message. The flags win over
    /// `IsHeartBeat`: the "pretend SGO" payload sends real shots with
    /// `IsHeartBeat: true`.
    pub fn has_shot_data(&self) -> bool {
        match &self.shot_data_options {
            Some(o) => o.contains_ball_data || o.contains_club_data,
            None => self.ball_data.is_some() || self.club_data.is_some(),
        }
    }

    pub fn random_test_shot(shot_number: i32, pretend_sgo: bool) -> Self {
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
            pretend_sgo,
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
        .with_made_up()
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

    pub fn build_payload(&self, pretend_sgo: bool) -> Result<String, serde_json::Error> {
        if pretend_sgo {
            build_sgo_shot_message(self)
        } else {
            self.to_json()
        }
    }

    /// The OpenConnect JSON of one shot for a Pureplay simulator, with every
    /// value that is not measured left out.
    ///
    /// OpenConnect JSON cannot mark a value as estimated, and Pureplay's
    /// condition is measured values only or clearly marked estimates — so
    /// when unsure, the value is left out: its key is omitted, never sent
    /// as a 0 or a null (the way a shot without club data already omits the
    /// club). A shot whose ball speed or launch direction is not measured
    /// does not go at all — the Pureplay Connect recorded-round rule — and
    /// a club-only packet with nothing measured in it says nothing and does
    /// not go either.
    ///
    /// `None` means "do not send"; the caller logs why. `Some(Err(..))` is
    /// a serialization failure, as [`Self::to_json`] reports it.
    ///
    /// Every other simulator keeps the unfiltered [`Self::build_payload`]:
    /// GSPro &c. still get all values, byte for byte as before.
    pub fn pureplay_oc_json(&self) -> Option<Result<String, serde_json::Error>> {
        let p = &self.provenance;
        if p.made_up {
            return None;
        }
        if !self.is_club_only()
            && (p.ball_speed != Provenance::Measured || p.hla != Provenance::Measured)
        {
            return None;
        }
        if let Err(e) = validate_message_floats(self) {
            return Some(Err(e));
        }
        let mut value = match serde_json::to_value(self) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let measured = |prov: Provenance| prov == Provenance::Measured;
        // Ball data: the measured ball speed and launch direction are in
        // (the gate above); every other value leaves when not measured.
        // The key names are the ones the struct's serde renames produce.
        if let Some(map) = value
            .get_mut("BallData")
            .and_then(serde_json::Value::as_object_mut)
        {
            for (key, keep) in [
                ("SpinAxis", measured(p.spin_axis)),
                ("TotalSpin", measured(p.total_spin)),
                ("BackSpin", measured(p.back_spin)),
                ("SideSpin", measured(p.side_spin)),
                ("Vla", measured(p.vla)),
            ] {
                if !keep {
                    map.remove(key);
                }
            }
        }
        // Club data: the same. An object left empty becomes the
        // established no-club shape: null + ContainsClubData false.
        let mut club_empty = true;
        if let Some(map) = value
            .get_mut("ClubData")
            .and_then(serde_json::Value::as_object_mut)
        {
            for (key, keep) in [
                ("Speed", measured(p.club_speed)),
                ("AngleOfAttack", measured(p.attack_angle)),
                ("Path", measured(p.club_path)),
                ("FaceToTarget", measured(p.face_angle)),
                ("Loft", measured(p.loft)),
            ] {
                if !keep {
                    map.remove(key);
                }
            }
            club_empty = map.is_empty();
        }
        if self.is_club_only() && club_empty {
            // No measured club value: the packet would say nothing.
            return None;
        }
        if club_empty {
            value["ClubData"] = serde_json::Value::Null;
            if let Some(map) = value
                .get_mut("ShotDataOptions")
                .and_then(serde_json::Value::as_object_mut)
            {
                map.insert(
                    "ContainsClubData".to_string(),
                    serde_json::Value::Bool(false),
                );
            }
        }
        Some(serde_json::to_string(&value))
    }
}

/// The pretend-SquareGolf keepalive with the unit's real readiness (OpenAPI
/// status): the fixed message, with its two flags replaced. The SquareGolf
/// shape always carries the ball key, so an unknown ball stays `true` as it
/// always was. The values come from [`crate::launch_monitor::simulator_fields`].
pub fn build_sgo_keepalive_status(ready: bool, ball_detected: Option<bool>) -> String {
    build_sgo_keepalive_message().replace(
        "\"LaunchMonitorIsReady\":true,\"LaunchMonitorBallDetected\":true",
        &format!(
            "\"LaunchMonitorIsReady\":{ready},\"LaunchMonitorBallDetected\":{}",
            ball_detected.unwrap_or(true)
        ),
    )
}

/// A status-only message for any OpenConnect simulator: no ball or club data,
/// `IsHeartBeat` as given (true everywhere but a state change to Muni Golf or
/// MaxBogey, see `status::StatusPolicy`), and the readiness (OpenAPI status). The ball key is
/// left out when `ball_detected` is `None`. Values from
/// [`crate::launch_monitor::simulator_fields`].
pub fn build_status_message(
    shot_number: i32,
    ready: bool,
    ball_detected: Option<bool>,
    heartbeat: bool,
) -> Result<String, serde_json::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "PascalCase")]
    struct Status {
        #[serde(rename = "DeviceID")]
        device_id: &'static str,
        units: &'static str,
        shot_number: i32,
        #[serde(rename = "APIversion")]
        api_version: &'static str,
        shot_data_options: ShotDataOptions,
    }
    serde_json::to_string(&Status {
        device_id: DEVICE_ID,
        units: "Yards",
        shot_number,
        api_version: "1",
        shot_data_options: ShotDataOptions {
            contains_ball_data: false,
            contains_club_data: false,
            launch_monitor_is_ready: ready,
            launch_monitor_ball_detected: ball_detected,
            is_heart_beat: heartbeat,
        },
    })
}

pub fn build_sgo_keepalive_message() -> &'static str {
    "{\"DeviceID\":\"SquareGolf\",\"Units\":\"Yards\",\"ShotNumber\":2,\"APIversion\":\"1\",\"BallData\":{\"Speed\":0.0,\"SpinAxis\":0.0,\"TotalSpin\":0.0,\"BackSpin\":0.0,\"SideSpin\":0.0,\"HLA\":0.0,\"VLA\":0.0,\"CarryDistance\":0.0},\"ClubData\":{\"Speed\":0.0,\"AngleOfAttack\":0.0,\"FaceToTarget\":0.0,\"Lie\":0.0,\"Loft\":0.0,\"Path\":0.0,\"SpeedAtImpact\":0.0,\"VerticalFaceImpact\":0.0,\"HorizontalFaceImpact\":0.0,\"ClosureRate\":0.0},\"ShotDataOptions\":{\"ContainsBallData\":false,\"ContainsClubData\":false,\"LaunchMonitorIsReady\":true,\"LaunchMonitorBallDetected\":true,\"IsHeartBeat\":false}}"
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SgoShotPayload {
    #[serde(rename = "DeviceID")]
    device_id: &'static str,
    units: &'static str,
    shot_number: i32,
    #[serde(rename = "APIversion")]
    api_version: &'static str,
    ball_data: SgoBallData,
    club_data: SgoClubData,
    shot_data_options: SgoShotDataOptions,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SgoBallData {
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
struct SgoClubData {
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
struct SgoShotDataOptions {
    contains_ball_data: bool,
    contains_club_data: bool,
    launch_monitor_is_ready: bool,
    launch_monitor_ball_detected: bool,
    is_heart_beat: bool,
}

pub fn build_sgo_shot_message(msg: &OpenConnectApiMessage) -> Result<String, serde_json::Error> {
    validate_message_floats(msg)?;
    let b = msg.ball_data.as_ref();
    let c = msg.club_data.as_ref();
    let payload = SgoShotPayload {
        device_id: "SquareGolf",
        units: "Yards",
        shot_number: msg.shot_number,
        api_version: "1",
        ball_data: SgoBallData {
            speed: b.map(|x| x.speed).unwrap_or(0.0),
            spin_axis: b.map(|x| x.spin_axis).unwrap_or(0.0),
            total_spin: b.map(|x| x.total_spin).unwrap_or(0.0),
            back_spin: b.map(|x| x.back_spin).unwrap_or(0.0),
            side_spin: b.map(|x| x.side_spin).unwrap_or(0.0),
            hla: b.map(|x| x.hla).unwrap_or(0.0),
            vla: b.map(|x| x.vla).unwrap_or(0.0),
            carry_distance: 200.0,
        },
        club_data: SgoClubData {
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
        shot_data_options: SgoShotDataOptions {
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
    /// The wire's free text ("IT ready", "IT round ended", ...): logged at
    /// Debug. One exception is trusted for behaviour: text naming Pureplay
    /// turns the Pureplay rules on for the session (the OpenConnect client
    /// does that); no other text is trusted.
    #[serde(alias = "Message", alias = "message", default)]
    pub message: Option<String>,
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

/// The results the app's own code stamps a shot with: what the simulator or
/// the launch monitor reported ([`RESULT_SUCCESS`], [`RESULT_FAIL`]) and the
/// relay shots' mark ([`crate::state::RELAYED_RESULT`]). Every producer of a
/// shot record uses these, so the set stays true.
pub const RESULT_SUCCESS: &str = "Success";
pub const RESULT_FAIL: &str = "Fail";

/// Every result a shot can carry, in the order the Shot Data filter's
/// Result drop-down lists them: nothing else is ever produced, so nothing
/// else is offered.
pub const RESULT_VALUES: [&str; 3] = [RESULT_SUCCESS, RESULT_FAIL, crate::state::RELAYED_RESULT];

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
        // The unit's own values, carried in process only; the simulator's
        // JSON never sees them.
        carry: msg.lm_extras.carry,
        total: msg.lm_extras.total,
        side_carry: msg.lm_extras.side_carry,
        apex: msg.lm_extras.apex,
        descent_angle: msg.lm_extras.descent_angle,
        flight_path: msg.lm_extras.flight_path,
        face_angle: msg.club_data.as_ref().and_then(|c| c.face_to_target),
        dynamic_loft: msg.club_data.as_ref().and_then(|c| c.loft),
        impact_horizontal: msg.club_data.as_ref().and_then(|c| c.impact_horizontal),
        impact_vertical: msg.club_data.as_ref().and_then(|c| c.impact_vertical),
        // The club data's provenance and quality, carried in process only;
        // the quality badge reads them off the stored shot.
        club_est_type: msg.club_data.as_ref().and_then(|c| c.est_type),
        club_num_gs_obs: msg.club_data.as_ref().and_then(|c| c.num_gs_obs),
        club_proj_error: msg.club_data.as_ref().and_then(|c| c.proj_error),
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

    /// The Result drop-down lists exactly the results the app's own code
    /// produces — Success, Fail and the relay's mark — and nothing else. It
    /// is built from the same constants the producers stamp a shot with, so
    /// pinning it here keeps the drop-down and the producers from drifting
    /// apart.
    #[test]
    fn result_values_are_exactly_the_produced_set() {
        assert_eq!(
            RESULT_VALUES,
            [RESULT_SUCCESS, RESULT_FAIL, crate::state::RELAYED_RESULT]
        );
        assert_eq!(RESULT_SUCCESS, "Success");
        assert_eq!(RESULT_FAIL, "Fail");
        assert_eq!(crate::state::RELAYED_RESULT, "Relayed");
        assert_eq!(RESULT_VALUES.len(), 3);
    }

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
    fn sgo_payloads_contain_expected_fields() {
        let keepalive = build_sgo_keepalive_message();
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

    /// Provenance never reaches the OpenConnect JSON: the bytes on the wire
    /// are exactly what they were before provenance existed.
    #[test]
    fn provenance_stays_out_of_the_json() {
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
        let plain =
            OpenConnectApiMessage::new_shot(7, false, ball.clone(), Some(club.clone()), true);
        let known = plain.clone().with_provenance(ShotProvenance {
            ball_speed: Provenance::Measured,
            made_up: true,
            ..ShotProvenance::default()
        });
        assert_eq!(plain.to_json().unwrap(), known.to_json().unwrap());
        assert_eq!(
            plain.to_json().unwrap(),
            known.build_payload(false).unwrap()
        );
        // Relayed or deserialized messages carry the default: everything
        // estimated, nothing made up.
        let parsed: OpenConnectApiMessage =
            serde_json::from_str(&plain.to_json().unwrap()).unwrap();
        assert_eq!(parsed.provenance, ShotProvenance::default());
        assert!(!parsed.provenance.made_up);
    }

    /// Every value measured: the shape a fully measured shot carries.
    const ALL_MEASURED: ShotProvenance = ShotProvenance {
        ball_speed: Provenance::Measured,
        vla: Provenance::Measured,
        hla: Provenance::Measured,
        total_spin: Provenance::Measured,
        back_spin: Provenance::Measured,
        side_spin: Provenance::Measured,
        spin_axis: Provenance::Measured,
        club_speed: Provenance::Measured,
        attack_angle: Provenance::Measured,
        club_path: Provenance::Measured,
        face_angle: Provenance::Measured,
        loft: Provenance::Measured,
        made_up: false,
    };

    /// One shot with every value present, carrying the given provenance.
    fn shot_with(p: ShotProvenance) -> OpenConnectApiMessage {
        OpenConnectApiMessage::new_shot(
            7,
            false,
            BallData {
                speed: 140.0,
                spin_axis: 1.5,
                total_spin: 3000.0,
                back_spin: 2999.0,
                side_spin: 79.0,
                hla: 0.5,
                vla: 14.0,
            },
            Some(ClubData {
                angle_of_attack: Some(-4.5),
                path: Some(1.7),
                loft: Some(27.0),
                ..ClubData::from_speed(100.0)
            }),
            true,
        )
        .with_provenance(p)
    }

    /// The filtered payload drops a key only when the value is not
    /// measured; a measured value is there with its real number.
    #[test]
    fn pureplay_oc_json_keeps_measured_and_omits_the_rest() {
        // An RPT-ball shot the way the drivers mark it: total spin and
        // axis measured, back and side derived, no club path or attack
        // angle (the Bluetooth shape).
        let shot = shot_with(ShotProvenance {
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            attack_angle: Provenance::Missing,
            club_path: Provenance::Missing,
            ..ALL_MEASURED
        });
        let json = shot
            .pureplay_oc_json()
            .expect("the shot goes out")
            .expect("it serializes");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        // Every measured value is present.
        assert_eq!(v["BallData"]["Speed"], 140.0);
        assert_eq!(v["BallData"]["Hla"], 0.5);
        assert_eq!(v["BallData"]["Vla"], 14.0);
        assert_eq!(v["BallData"]["TotalSpin"], 3000.0);
        assert_eq!(v["BallData"]["SpinAxis"], 1.5);
        assert_eq!(v["ClubData"]["Speed"], 100.0);
        assert_eq!(v["ClubData"]["Loft"], 27.0);
        // The rest is omitted — the key is gone, never a 0 or a null.
        assert!(v["BallData"].get("BackSpin").is_none());
        assert!(v["BallData"].get("SideSpin").is_none());
        assert!(v["ClubData"].get("Path").is_none());
        assert!(v["ClubData"].get("AngleOfAttack").is_none());
    }

    #[test]
    fn pureplay_oc_json_without_rpt_omits_every_spin_key() {
        // A Premium ball: total and axis estimated, back and side derived.
        // OpenConnect cannot mark any of them, so all spin keys leave.
        let shot = shot_with(ShotProvenance {
            total_spin: Provenance::Estimated,
            spin_axis: Provenance::Estimated,
            back_spin: Provenance::Derived,
            side_spin: Provenance::Derived,
            ..ALL_MEASURED
        });
        let json = shot
            .pureplay_oc_json()
            .expect("the shot goes out")
            .expect("it serializes");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(v["BallData"].get("TotalSpin").is_none());
        assert!(v["BallData"].get("BackSpin").is_none());
        assert!(v["BallData"].get("SideSpin").is_none());
        assert!(v["BallData"].get("SpinAxis").is_none());
        // The measured speeds and angles stay.
        assert_eq!(v["BallData"]["Speed"], 140.0);
        assert_eq!(v["BallData"]["Hla"], 0.5);
        assert_eq!(v["BallData"]["Vla"], 14.0);
    }

    #[test]
    fn pureplay_oc_json_refuses_without_measured_speed_or_direction() {
        // No measured ball speed: no shot at all (the recorded-round rule).
        let shot = shot_with(ShotProvenance {
            ball_speed: Provenance::Estimated,
            ..ALL_MEASURED
        });
        assert!(shot.pureplay_oc_json().is_none());
        // No measured launch direction: no shot.
        let shot = shot_with(ShotProvenance {
            hla: Provenance::Missing,
            ..ALL_MEASURED
        });
        assert!(shot.pureplay_oc_json().is_none());
        // Made up for testing: never goes to Pureplay.
        let mut shot = shot_with(ALL_MEASURED);
        shot.provenance.made_up = true;
        assert!(shot.pureplay_oc_json().is_none());
    }

    #[test]
    fn pureplay_oc_json_full_shot_without_measured_club_drops_the_club() {
        // A shot whose club carries nothing measured: the ball goes, the
        // club becomes the established no-club shape.
        let shot = shot_with(ShotProvenance {
            club_speed: Provenance::Missing,
            attack_angle: Provenance::Missing,
            club_path: Provenance::Missing,
            face_angle: Provenance::Missing,
            loft: Provenance::Missing,
            ..ALL_MEASURED
        });
        let json = shot
            .pureplay_oc_json()
            .expect("the shot goes out")
            .expect("it serializes");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(v["ClubData"].is_null());
        assert_eq!(v["ShotDataOptions"]["ContainsClubData"], false);
        assert_eq!(v["BallData"]["Speed"], 140.0);
    }

    #[test]
    fn pureplay_oc_json_club_packets_follow_the_same_rule() {
        // The club half of a split shot with nothing measured in it says
        // nothing: it does not go.
        let shot = shot_with(ShotProvenance {
            club_speed: Provenance::Estimated,
            attack_angle: Provenance::Missing,
            club_path: Provenance::Missing,
            face_angle: Provenance::Missing,
            loft: Provenance::Missing,
            ..ALL_MEASURED
        })
        .club_only();
        assert!(shot.pureplay_oc_json().is_none());
        // With the club speed measured, the packet goes with that key only.
        let shot = shot_with(ShotProvenance {
            attack_angle: Provenance::Missing,
            club_path: Provenance::Missing,
            face_angle: Provenance::Missing,
            loft: Provenance::Missing,
            ..ALL_MEASURED
        })
        .club_only();
        let json = shot
            .pureplay_oc_json()
            .expect("the packet goes out")
            .expect("it serializes");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["ClubData"]["Speed"], 100.0);
        assert!(v["ClubData"].get("Path").is_none());
        assert!(v["BallData"].is_null());
    }

    #[test]
    fn other_simulators_keep_every_value() {
        // The same shot, fully measured or not at all: every other
        // simulator gets the JSON byte for byte as before — provenance
        // changes nothing on that path.
        let measured = shot_with(ALL_MEASURED);
        let estimated = shot_with(ShotProvenance::default());
        assert_eq!(
            measured.build_payload(false).unwrap(),
            estimated.build_payload(false).unwrap()
        );
        let v: serde_json::Value =
            serde_json::from_str(&estimated.build_payload(false).unwrap()).unwrap();
        assert_eq!(v["BallData"]["BackSpin"], 2999.0);
        assert_eq!(v["ClubData"]["Path"], 1.7);
    }
}
