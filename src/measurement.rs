//! Shot measurement decoding, unit conversions, Rapsodo club/handedness
//! mappings, and RFC 4180 CSV export.

use crate::open_connect::ClubData;
use anyhow::{anyhow, Result};
use std::fmt::Write as _;

/// Conversion factor from meters per second to miles per hour used by Rapsodo
/// MLM2PRO BLE and Wi-Fi telemetry.
pub const MS_TO_MPH: f64 = 2.2375;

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
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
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

/// Map a GSPro club code to the Rapsodo wire club code (trimmed uppercase;
/// driver shorthand `"DR"` and empty strings default to `"D"`).
pub fn map_gspro_club_to_rapsodo(club: &str) -> String {
    let trimmed = club.trim().to_uppercase();
    if trimmed.is_empty() || trimmed == "DR" {
        "D".to_string()
    } else {
        trimmed
    }
}

/// Map a GSPro handedness string (`"LEFT"` / `"LH"` -> `0`, otherwise `1`).
pub fn map_gspro_handed_to_rapsodo(handed: &str) -> i32 {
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
    const HEADER: &str =
        "ShotNumber,Result,Club,Smash,ClubSpeed,BallSpeed,SpinAxis,SpinRate,HLA,VLA,BackSpin,SideSpin,AttackAngle,ClubPath\n";
    let mut csv = String::with_capacity(HEADER.len() + shots.len() * 84);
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
        for angle in [s.attack_angle, s.club_path] {
            csv.push(',');
            if let Some(angle) = angle {
                let _ = write!(csv, "{}", round2(angle));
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
        raw.extend_from_slice(&450_i16.to_le_bytes()); // 45.0 * 2.2375 = 100.69 mph club
        raw.extend_from_slice(&650_i16.to_le_bytes()); // 65.0 * 2.2375 = 145.44 mph ball
        raw.extend_from_slice(&(-15_i16).to_le_bytes()); // -1.5 hla
        raw.extend_from_slice(&145_i16.to_le_bytes()); // 14.5 vla
        raw.extend_from_slice(&(-30_i16).to_le_bytes()); // -3.0 spin axis
        raw.extend_from_slice(&3200_u16.to_le_bytes()); // 3200 rpm
        raw.extend_from_slice(&240_u16.to_le_bytes());
        raw.extend_from_slice(&255_u16.to_le_bytes());

        let parsed = parse_measurement_bytes(&raw).unwrap();
        assert_eq!(parsed.club_head_speed, 100.69);
        assert_eq!(parsed.ball_speed, 145.44);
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
        };
        let csv = format_shots_csv(std::slice::from_ref(&shot));
        let line = csv.lines().nth(1).unwrap();
        assert!(line.ends_with(",0,,"), "no club angles: {line}");
        let measured = ShotRecord {
            attack_angle: Some(-4.4805),
            club_path: Some(1.5),
            ..shot
        };
        assert!(format_shots_csv(&[measured]).ends_with(",0,-4.48,1.5\n"));
        assert!(line.starts_with("1,\"Good, \"\"OK\"\"\",\"'=CMD()\",1.45"));
    }

    #[test]
    fn club_and_handedness_maps_cover_protocol_codes() {
        // GAP-11: empty/driver clubs normalize to Rapsodo "D".
        assert_eq!(map_gspro_club_to_rapsodo("DR"), "D");
        assert_eq!(map_gspro_club_to_rapsodo("dr"), "D");
        assert_eq!(map_gspro_club_to_rapsodo(" Dr "), "D");
        assert_eq!(map_gspro_club_to_rapsodo(""), "D");
        assert_eq!(map_gspro_club_to_rapsodo("   "), "D");
        // Other clubs upper-case + trim, otherwise verbatim.
        assert_eq!(map_gspro_club_to_rapsodo(" 7i "), "7I");
        assert_eq!(map_gspro_club_to_rapsodo("PW"), "PW");
        assert_eq!(map_gspro_club_to_rapsodo("P"), "P");
        assert_eq!(map_gspro_club_to_rapsodo("_7I"), "_7I");

        assert_eq!(map_gspro_handed_to_rapsodo("LEFT"), 0);
        assert_eq!(map_gspro_handed_to_rapsodo("LH"), 0);
        assert_eq!(map_gspro_handed_to_rapsodo(" left "), 0);
        assert_eq!(map_gspro_handed_to_rapsodo("RH"), 1);
        assert_eq!(map_gspro_handed_to_rapsodo("RIGHT"), 1);
        assert_eq!(map_gspro_handed_to_rapsodo(""), 1);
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
