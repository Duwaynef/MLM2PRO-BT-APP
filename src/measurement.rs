//! Shot measurement decoding, unit conversions, MLM club/handedness
//! mappings, and RFC 4180 CSV export.

use crate::open_connect::ClubData;
use anyhow::{anyhow, Result};
use std::fmt::Write as _;

/// Conversion factor from meters per second to miles per hour used by the MLM
/// MLM2PRO BLE and Wi-Fi telemetry: the exact 1 m/s value (1609.344 m per
/// mile, 3600 s per hour).
pub const MS_TO_MPH: f64 = 2.236_936_292_054_4;

/// Metres to yards. The Rapsodo units report speeds in m/s (confirmed) and
/// their distances in metres (NOT confirmed on hardware — the protocol only
/// names the fields); the app shows yards, so every metric distance goes
/// through here. The 3rd-party BLE payload's carry/total bytes document no
/// unit at all and are taken as the raw value (see `parse_measurement_bytes`).
pub const M_TO_YD: f64 = 1.093_613_298_3;

/// A distance the unit did not measure: 0 (or nothing) stays `None`, never
/// 0.0 — "absent" and "zero metres" are different answers.
pub fn some_if_measured(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(value)
}

#[derive(Debug, Clone)]
pub struct ParsedMeasurement {
    pub club_head_speed: f64,
    pub ball_speed: f64,
    pub hla: f64,
    pub vla: f64,
    pub spin_axis: f64,
    pub total_spin: f64,
    pub back_spin: f64,
    pub side_spin: f64,
    // Bytes [12..16] are a carry/total distance pair the legacy C# code
    // called Unknown1/Unknown2 with a guessed comment; no source documents
    // their unit or divisor, and the observation in the legacy notes does
    // not settle it either. A wrong distance is worse than none, so they
    // stay unread — the RDC/XPRO distances have the metric evidence this
    // one lacks (see `rdc_zmq/shots.rs`).
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct ShotRecord {
    pub shot_number: i32,
    pub result: String,
    pub club: String,
    pub smash_factor: f64,
    pub club_speed: f64,
    pub ball_speed: f64,
    pub spin_axis: f64,
    pub spin_rate: f64,
    pub hla: f64,
    pub vla: f64,
    pub back_spin: f64,
    pub side_spin: f64,
    /// Degrees; only if the launch monitor measured it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attack_angle: Option<f64>,
    /// Degrees; only if the launch monitor measured it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club_path: Option<f64>,
    /// The launch monitor's own extra values, yards and degrees. `None` is
    /// "not measured" — a 0 distance never becomes 0.0. The metric sources'
    /// yard values are unconfirmed on hardware (see `M_TO_YD`); labelled
    /// "(LM)" in the UI so nobody reads a simulator conversion into them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_carry: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apex: Option<f64>,
    /// Degrees; the descent angle of the flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descent_angle: Option<f64>,
    /// Degrees; from the club data, late or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face_angle: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_loft: Option<f64>,
    /// Impact position, horizontal and vertical, inches: only the Omni
    /// reports it (probably mm, unconfirmed on hardware); `H` never sends
    /// it. Dead centre is a measured 0, not absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact_horizontal: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact_vertical: Option<f64>,
    /// The unit's measured flight path for this shot, when it sent one with
    /// the shot: the Last Shot window's flight line draws it instead of its
    /// estimate. `None` for shots without one — older files, other monitors,
    /// a unit that sent no trace — and they read and draw as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flight_path: Option<crate::flight_path::FlightPath>,
    /// The unit's `ClubDataEstType` for the shot's club values: 0 is club
    /// data measured from GS observations, 3 is a club never seen, any other
    /// value stays an estimate. `None` when no `9046` club data arrived.
    /// The quality badge reads it; older files carry no such key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club_est_type: Option<i64>,
    /// How many GS club observations the club data was measured from (the
    /// unit's `ClubDataNumGsObs`). The quality badge reads it; older files
    /// carry no such key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club_num_gs_obs: Option<i64>,
    /// The club fit's projection error (the unit's `ClubDataProjError`). Its
    /// unit is unknown, so nothing displays it — it is stored for the record
    /// only. Older files carry no such key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub club_proj_error: Option<f64>,
}

impl ShotRecord {
    /// Take over club data that came after the ball data. What it does not
    /// contain stays as it is.
    pub fn add_club_data(&mut self, club: &ClubData) {
        if club.speed > 0.0 {
            self.club_speed = club.speed;
            self.smash_factor = calculate_smash_factor(self.ball_speed, club.speed);
        }
        self.attack_angle = club.angle_of_attack.or(self.attack_angle);
        self.club_path = club.path.or(self.club_path);
        self.face_angle = club.face_to_target.or(self.face_angle);
        self.dynamic_loft = club.loft.or(self.dynamic_loft);
        self.impact_horizontal = club.impact_horizontal.or(self.impact_horizontal);
        self.impact_vertical = club.impact_vertical.or(self.impact_vertical);
        // The club data's provenance and quality come with it; what this
        // reading does not carry stays as it is.
        self.club_est_type = club.est_type.or(self.club_est_type);
        self.club_num_gs_obs = club.num_gs_obs.or(self.club_num_gs_obs);
        self.club_proj_error = club.proj_error.or(self.club_proj_error);
    }
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn calculate_back_spin(total_spin: f64, spin_axis: f64) -> f64 {
    (total_spin * spin_axis.to_radians().cos()).round()
}

pub fn calculate_side_spin(total_spin: f64, spin_axis: f64) -> f64 {
    (total_spin * spin_axis.to_radians().sin()).round()
}

pub fn calculate_smash_factor(ball_speed: f64, club_head_speed: f64) -> f64 {
    if !club_head_speed.is_finite() || club_head_speed <= 0.0 || !ball_speed.is_finite() {
        0.0
    } else {
        round2(ball_speed / club_head_speed)
    }
}

/// Map a GSPro club code to the MLM wire club code (trimmed uppercase;
/// driver shorthand `"DR"`, empty strings and the putter `"PT"` all
/// default to `"D"`). The unit never gets a putter code: the app keeps
/// PT as the putter on its own side (putting start, badges, filters and
/// the stored club come from the simulator's selection, never from the
/// unit's echo), and only the code that goes to the unit changes.
pub fn map_gspro_club_to_mlm(club: &str) -> String {
    let trimmed = club.trim().to_uppercase();
    if trimmed.is_empty() || trimmed == "DR" || trimmed == "PT" {
        "D".to_string()
    } else {
        trimmed
    }
}

/// Map a GSPro handedness string (`"LEFT"` / `"LH"` -> `0`, otherwise `1`).
pub fn map_gspro_handed_to_mlm(handed: &str) -> i32 {
    match handed.trim().to_uppercase().as_str() {
        "LEFT" | "LH" => 0,
        _ => 1,
    }
}

pub fn parse_measurement_bytes(bytes: &[u8]) -> Result<ParsedMeasurement> {
    if bytes.len() < 16 {
        return Err(anyhow!(
            "measurement payload too short: expected >= 16 bytes, got {}",
            bytes.len()
        ));
    }

    let raw_club_speed = i16::from_le_bytes([bytes[0], bytes[1]]) as f64;
    let raw_ball_speed = i16::from_le_bytes([bytes[2], bytes[3]]) as f64;
    let raw_hla = i16::from_le_bytes([bytes[4], bytes[5]]) as f64;
    let raw_vla = i16::from_le_bytes([bytes[6], bytes[7]]) as f64;
    let raw_spin_axis = i16::from_le_bytes([bytes[8], bytes[9]]) as f64;
    let total_spin = u16::from_le_bytes([bytes[10], bytes[11]]) as f64;
    // Bytes [12..16] stay unread: no source documents their unit (see the
    // struct note above).

    let club_head_speed = round2(raw_club_speed / 10.0 * MS_TO_MPH);
    let ball_speed = round2(raw_ball_speed / 10.0 * MS_TO_MPH);
    let hla = raw_hla / 10.0;
    let vla = raw_vla / 10.0;
    let spin_axis = raw_spin_axis / 10.0;

    let back_spin = calculate_back_spin(total_spin, spin_axis);
    let side_spin = calculate_side_spin(total_spin, spin_axis);

    Ok(ParsedMeasurement {
        club_head_speed,
        ball_speed,
        hla,
        vla,
        spin_axis,
        total_spin,
        back_spin,
        side_spin,
    })
}

/// Escape a text field per RFC 4180 and neutralize spreadsheet formula prefixes.
fn write_csv_field(out: &mut String, field: &str) {
    let formula_prefix = field
        .bytes()
        .next()
        .is_some_and(|b| matches!(b, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r'));
    let needs_quote = formula_prefix
        || field
            .bytes()
            .any(|b| matches!(b, b',' | b'"' | b'\n' | b'\r'));
    if !needs_quote {
        out.push_str(field);
        return;
    }
    out.push('"');
    if formula_prefix {
        out.push('\'');
    }
    for ch in field.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}

pub fn format_shots_csv(shots: &[ShotRecord]) -> String {
    const HEADER: &str = "ShotNumber,Result,Club,Smash,ClubSpeed,BallSpeed,SpinAxis,SpinRate,HLA,VLA,BackSpin,SideSpin,AttackAngle,ClubPath,Carry,Total,SideCarry,Apex,DescentAngle,FaceAngle,DynamicLoft,ImpactH,ImpactV\n";
    let mut csv = String::with_capacity(HEADER.len() + shots.len() * 120);
    csv.push_str(HEADER);
    for s in shots {
        let _ = write!(csv, "{},", s.shot_number);
        write_csv_field(&mut csv, &s.result);
        csv.push(',');
        write_csv_field(&mut csv, &s.club);
        let _ = write!(
            csv,
            ",{},{},{},{},{},{},{},{},{}",
            s.smash_factor,
            s.club_speed,
            s.ball_speed,
            s.spin_axis,
            s.spin_rate,
            s.hla,
            s.vla,
            s.back_spin,
            s.side_spin
        );
        // The optional values trail the original columns; an absent one is
        // an empty cell, never a 0.
        for optional in [
            s.attack_angle,
            s.club_path,
            s.carry,
            s.total,
            s.side_carry,
            s.apex,
            s.descent_angle,
            s.face_angle,
            s.dynamic_loft,
            s.impact_horizontal,
            s.impact_vertical,
        ] {
            csv.push(',');
            if let Some(value) = optional {
                let _ = write!(csv, "{}", round2(value));
            }
        }
        csv.push('\n');
    }
    csv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_16_byte_measurement() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&450_i16.to_le_bytes()); // 45.0 * 2.2369362920544 = 100.66 mph club
        raw.extend_from_slice(&650_i16.to_le_bytes()); // 65.0 * 2.2369362920544 = 145.4 mph ball
        raw.extend_from_slice(&(-15_i16).to_le_bytes()); // -1.5 hla
        raw.extend_from_slice(&145_i16.to_le_bytes()); // 14.5 vla
        raw.extend_from_slice(&(-30_i16).to_le_bytes()); // -3.0 spin axis
        raw.extend_from_slice(&3200_u16.to_le_bytes()); // 3200 rpm
        raw.extend_from_slice(&240_u16.to_le_bytes());
        raw.extend_from_slice(&255_u16.to_le_bytes());

        let parsed = parse_measurement_bytes(&raw).unwrap();
        assert_eq!(parsed.club_head_speed, 100.66);
        assert_eq!(parsed.ball_speed, 145.4);
        assert_eq!(parsed.hla, -1.5);
        assert_eq!(parsed.vla, 14.5);
        assert_eq!(parsed.spin_axis, -3.0);
        assert_eq!(parsed.total_spin, 3200.0);
        assert_eq!(parsed.back_spin, 3196.0);
        assert_eq!(parsed.side_spin, -167.0);
        assert_eq!(
            calculate_smash_factor(parsed.ball_speed, parsed.club_head_speed),
            1.44
        );
    }

    /// Bytes [12..16] are unread (no documented unit): a payload with
    /// anything there parses the same, and `some_if_measured` — which the
    /// metric drivers use — still treats 0, negatives and NaN as absent.
    #[test]
    fn distance_bytes_stay_unread_and_zero_is_absent() {
        let mut raw = vec![0_u8; 16];
        raw[0..2].copy_from_slice(&450_i16.to_le_bytes());
        raw[2..4].copy_from_slice(&650_i16.to_le_bytes());
        raw.extend_from_slice(&240_u16.to_le_bytes());
        raw.extend_from_slice(&255_u16.to_le_bytes());
        let parsed = parse_measurement_bytes(&raw).unwrap();
        assert_eq!(parsed.club_head_speed, 100.66);
        assert_eq!(parsed.ball_speed, 145.4);
        assert_eq!(some_if_measured(0.0), None);
        assert_eq!(some_if_measured(-5.0), None);
        assert_eq!(some_if_measured(f64::NAN), None);
        assert_eq!(some_if_measured(180.0), Some(180.0));
    }

    #[test]
    fn smash_factor_guards_non_positive_and_non_finite() {
        assert_eq!(calculate_smash_factor(150.0, 0.0), 0.0);
        assert_eq!(calculate_smash_factor(150.0, -5.0), 0.0);
        assert_eq!(calculate_smash_factor(f64::NAN, 100.0), 0.0);
        assert_eq!(calculate_smash_factor(150.0, f64::INFINITY), 0.0);
    }

    #[test]
    fn csv_escapes_quotes_commas_and_formula_prefixes() {
        let shot = ShotRecord {
            shot_number: 1,
            result: "Good, \"OK\"".into(),
            club: "=CMD()".into(),
            smash_factor: 1.45,
            club_speed: 100.0,
            ball_speed: 145.0,
            spin_axis: 0.0,
            spin_rate: 2500.0,
            hla: 0.0,
            vla: 12.0,
            back_spin: 2500.0,
            side_spin: 0.0,
            attack_angle: None,
            club_path: None,
            carry: None,
            total: None,
            side_carry: None,
            apex: None,
            descent_angle: None,
            face_angle: None,
            dynamic_loft: None,
            impact_horizontal: None,
            impact_vertical: None,
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let csv = format_shots_csv(std::slice::from_ref(&shot));
        // The new columns trail the original ones; absent values are empty
        // cells, never 0.
        assert!(
            csv.starts_with("ShotNumber,Result,Club,Smash,ClubSpeed,BallSpeed,SpinAxis,SpinRate,HLA,VLA,BackSpin,SideSpin,AttackAngle,ClubPath,Carry,Total,SideCarry,Apex,DescentAngle,FaceAngle,DynamicLoft,ImpactH,ImpactV\n"),
            "{csv}"
        );
        let line = csv.lines().nth(1).unwrap();
        assert!(line.ends_with(",0,,,,,,,,,,,"), "no club data: {line}");
        let measured = ShotRecord {
            attack_angle: Some(-4.4805),
            club_path: Some(1.5),
            carry: Some(240.6),
            face_angle: Some(-1.2),
            ..shot
        };
        let measured_line = format_shots_csv(std::slice::from_ref(&measured))
            .lines()
            .nth(1)
            .unwrap()
            .to_string();
        assert!(
            measured_line.contains(",-4.48,1.5,240.6,,,,,-1.2,,,"),
            "{measured_line}"
        );
        assert!(line.starts_with("1,\"Good, \"\"OK\"\"\",\"'=CMD()\",1.45"));
    }

    #[test]
    fn club_and_handedness_maps_cover_protocol_codes() {
        // GAP-11: empty/driver clubs normalize to MLM "D".
        assert_eq!(map_gspro_club_to_mlm("DR"), "D");
        assert_eq!(map_gspro_club_to_mlm("dr"), "D");
        assert_eq!(map_gspro_club_to_mlm(" Dr "), "D");
        assert_eq!(map_gspro_club_to_mlm(""), "D");
        assert_eq!(map_gspro_club_to_mlm("   "), "D");
        // Other clubs upper-case + trim, otherwise verbatim.
        assert_eq!(map_gspro_club_to_mlm(" 7i "), "7I");
        assert_eq!(map_gspro_club_to_mlm("PW"), "PW");
        assert_eq!(map_gspro_club_to_mlm("P"), "P");
        assert_eq!(map_gspro_club_to_mlm("_7I"), "_7I");
        // The putter never goes to the unit: it rides as the driver. The
        // app's own PT handling (putting, badges, stored club) is separate.
        assert_eq!(map_gspro_club_to_mlm("PT"), "D");
        assert_eq!(map_gspro_club_to_mlm("pt"), "D");
        assert_eq!(map_gspro_club_to_mlm(" Pt "), "D");

        assert_eq!(map_gspro_handed_to_mlm("LEFT"), 0);
        assert_eq!(map_gspro_handed_to_mlm("LH"), 0);
        assert_eq!(map_gspro_handed_to_mlm(" left "), 0);
        assert_eq!(map_gspro_handed_to_mlm("RH"), 1);
        assert_eq!(map_gspro_handed_to_mlm("RIGHT"), 1);
        assert_eq!(map_gspro_handed_to_mlm(""), 1);
    }

    #[test]
    fn parse_measurement_bounds_and_extremes() {
        // Short payloads are rejected, never partially decoded.
        assert!(parse_measurement_bytes(&[0u8; 15]).is_err());
        assert!(parse_measurement_bytes(&[]).is_err());

        // All-zero payload decodes to zeros (no panic, no NaN).
        let zero = parse_measurement_bytes(&[0u8; 16]).unwrap();
        assert_eq!(zero.club_head_speed, 0.0);
        assert_eq!(zero.ball_speed, 0.0);
        assert_eq!(zero.total_spin, 0.0);
        assert_eq!(zero.back_spin, 0.0);
        assert_eq!(zero.side_spin, 0.0);

        // i16 extremes: negative raw values decode negative, max stays finite.
        let mut raw = Vec::new();
        raw.extend_from_slice(&i16::MIN.to_le_bytes());
        raw.extend_from_slice(&i16::MAX.to_le_bytes());
        raw.extend_from_slice(&i16::MIN.to_le_bytes());
        raw.extend_from_slice(&i16::MAX.to_le_bytes());
        raw.extend_from_slice(&i16::MIN.to_le_bytes());
        raw.extend_from_slice(&u16::MAX.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        let extreme = parse_measurement_bytes(&raw).unwrap();
        let expected_club = round2(i16::MIN as f64 / 10.0 * MS_TO_MPH);
        let expected_ball = round2(i16::MAX as f64 / 10.0 * MS_TO_MPH);
        assert_eq!(extreme.club_head_speed, expected_club);
        assert_eq!(extreme.ball_speed, expected_ball);
        assert!(extreme.club_head_speed.is_finite() && extreme.ball_speed.is_finite());
        assert_eq!(extreme.total_spin, u16::MAX as f64);
    }
}
