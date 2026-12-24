//! Every GATT characteristic UUID the MLM units expose, in one table.
//!
//! All MLM units share one primary service ([`SERVICE_UUID`]). Under it sit
//! three characteristic families, one per firmware dialect:
//!
//! * the MLM2PRO's 3rd-party BLE mode ([`third_party`]);
//! * the MLM2PRO's Native Wi-Fi / USB mode ([`native`]);
//! * the V3 dialect of the MLM2XPRO and of an MLM2PRO on the V3 firmware
//!   ([`v3`]).
//!
//! The driver modules re-export these under the names they have always
//! used (`mlm2pro::bluetooth::COMMAND_UUID`, `mlm2pro::native_ble::NATIVE_*`,
//! `v3::protocol::COMMAND`, ...), so this file is the only place a UUID is
//! written down.

use uuid::Uuid;

#[allow(unused_imports)]
pub use super::ids::SERVICE_UUID;

/// The MLM2PRO's 3rd-party BLE mode.
pub mod third_party {
    use uuid::Uuid;

    pub const HANDSHAKE_REQUEST_UUID: Uuid =
        Uuid::from_u128(0xB1E9CE5B_48C8_4A28_89DD_12FFD779F5E1);
    pub const COMMAND_UUID: Uuid = Uuid::from_u128(0x1EA0FA51_1649_4603_9C5F_59C940323471);
    pub const CONFIGURE_UUID: Uuid = Uuid::from_u128(0xDF5990CF_47FB_4115_8FDD_40061D40AF84);
    pub const EVENTS_UUID: Uuid = Uuid::from_u128(0x02E525FD_7960_4EF0_BFB7_DE0F514518FF);
    pub const HEARTBEAT_UUID: Uuid = Uuid::from_u128(0xEF6A028E_F78B_47A4_B56C_DDA6DAE85CBF);
    pub const MEASUREMENT_UUID: Uuid = Uuid::from_u128(0x76830BCE_B9A7_4F69_AEAA_FD5B9F6B0965);
    pub const WRITE_RESPONSE_UUID: Uuid = Uuid::from_u128(0xCFBBCB0D_7121_4BC2_BF54_8284166D61F0);

    /// Every 3rd-party characteristic, in the order the filter lists them.
    pub const ALL: [Uuid; 7] = [
        HANDSHAKE_REQUEST_UUID,
        COMMAND_UUID,
        CONFIGURE_UUID,
        EVENTS_UUID,
        HEARTBEAT_UUID,
        MEASUREMENT_UUID,
        WRITE_RESPONSE_UUID,
    ];

    /// The two the 3rd-party handshake cannot do without.
    pub const HANDSHAKE: [Uuid; 2] = [HANDSHAKE_REQUEST_UUID, WRITE_RESPONSE_UUID];
}

/// The MLM2PRO's Native Wi-Fi / USB mode.
pub mod native {
    use uuid::Uuid;

    pub const NATIVE_SESSION_UUID: Uuid = Uuid::from_u128(0xF3E06560_713E_4559_A541_4AD3C17BD09C);
    pub const NATIVE_ACTIVATION_UUID: Uuid =
        Uuid::from_u128(0xACCBABBA_0040_4C9E_9E04_DC3E4C7E92E4);
    pub const NATIVE_CONNECT_NETWORK_UUID: Uuid =
        Uuid::from_u128(0x5E1744E9_1ABE_48AD_8CEC_9E481D9C3827);
    pub const NATIVE_CHANGE_DEV_CONN_UUID: Uuid =
        Uuid::from_u128(0xD49E2CF2_1992_4C0E_A890_685B9BB27A1D);
    pub const NATIVE_AVAILABLE_NETS_UUID: Uuid =
        Uuid::from_u128(0x36F2C9AE_2384_4FD6_A2F2_9720B0D0C8BE);
    pub const NATIVE_SIGNAL_STRENGTH_UUID: Uuid =
        Uuid::from_u128(0x3E428EBF_31D1_45C7_9AD7_3B03F0CFAFF4);
    pub const NATIVE_INFO_ALERTS_UUID: Uuid =
        Uuid::from_u128(0x1115EB30_16DC_4FB6_8D0F_0012A4E1F741);
    pub const NATIVE_CLIENT_IP_UUID: Uuid = Uuid::from_u128(0x7A49ABF2_8747_4F7F_9AAA_2398D0D5826A);
    pub const NATIVE_VERSION_BATTERY_UUID: Uuid =
        Uuid::from_u128(0x62030E19_E702_4FA7_8D18_C9903AF84875);
    pub const NATIVE_SERIAL_UUID: Uuid = Uuid::from_u128(0xE7BFA27A_EDCC_40E9_B9F3_0DA9B0BD2638);
    /// The hotspot the unit runs in AP mode. Optional: not part of the scan
    /// filter or the legacy set.
    pub const NATIVE_AP_MODE_UUID: Uuid = Uuid::from_u128(0x9D448324_19D9_4858_99EA_4E1F72D676A8);
    pub const NATIVE_DEV_CONN_UUID: Uuid = Uuid::from_u128(0x4C7B68C6_100E_4D1F_B33A_2EF276A7EF6C);

    /// The native characteristics the scan filter and the legacy set list
    /// (every one but the optional AP mode), in their order.
    pub const ALL: [Uuid; 11] = [
        NATIVE_SESSION_UUID,
        NATIVE_ACTIVATION_UUID,
        NATIVE_CONNECT_NETWORK_UUID,
        NATIVE_CHANGE_DEV_CONN_UUID,
        NATIVE_AVAILABLE_NETS_UUID,
        NATIVE_SIGNAL_STRENGTH_UUID,
        NATIVE_INFO_ALERTS_UUID,
        NATIVE_CLIENT_IP_UUID,
        NATIVE_VERSION_BATTERY_UUID,
        NATIVE_SERIAL_UUID,
        NATIVE_DEV_CONN_UUID,
    ];

    /// The activation/session pair: only a unit that still speaks the V2
    /// native dialect offers it.
    pub const SESSION_PAIR: [Uuid; 2] = [NATIVE_ACTIVATION_UUID, NATIVE_SESSION_UUID];
}

/// The V3 dialect.
pub mod v3 {
    use uuid::Uuid;

    /// Only marks the unit as a V3 one.
    pub const MARKER: Uuid = Uuid::from_u128(0xA1B2C3D4_0001_4000_8000_00805F9B34FB);
    pub const COMMAND: Uuid = Uuid::from_u128(0xA1B2C3D4_0002_4000_8000_00805F9B34FB);
    pub const EVENT: Uuid = Uuid::from_u128(0xA1B2C3D4_0003_4000_8000_00805F9B34FB);
    pub const HEARTBEAT: Uuid = Uuid::from_u128(0xA1B2C3D4_0004_4000_8000_00805F9B34FB);
    /// Resets the unit's Bluetooth bond.
    #[allow(dead_code)] // Never written: nothing here asks to unpair.
    pub const UNPAIR: Uuid = Uuid::from_u128(0xA1B2C3D4_0005_4000_8000_00805F9B34FB);

    /// The V3 data characteristics a unit must offer.
    pub const REQUIRED: [Uuid; 3] = [COMMAND, EVENT, HEARTBEAT];
}

/// The characteristics of the MLM2PRO's V2-era firmware, in either mode:
/// 3rd-party first, then native (without the optional AP mode).
pub const MLM2PRO_LEGACY: [Uuid; 18] = {
    let mut all = [Uuid::nil(); 18];
    let mut i = 0;
    while i < third_party::ALL.len() {
        all[i] = third_party::ALL[i];
        i += 1;
    }
    let mut j = 0;
    while j < native::ALL.len() {
        all[i + j] = native::ALL[j];
        j += 1;
    }
    all
};

/// Discovery is complete for the V2 drivers once one of these sets is known:
/// the 3rd-party handshake pair, the V3 data characteristics, or the V3
/// marker. Which one decides what the driver does next.
pub const THIRD_PARTY_OR_V3: [&[Uuid]; 3] = [&third_party::HANDSHAKE, &v3::REQUIRED, &[v3::MARKER]];

/// The same for the native driver: its activation/session pair, or a V3 set.
pub const NATIVE_OR_V3: [&[Uuid]; 3] = [&native::SESSION_PAIR, &v3::REQUIRED, &[v3::MARKER]];

#[cfg(test)]
mod tests {
    use super::*;

    /// No UUID appears twice anywhere in the table.
    #[test]
    fn every_uuid_is_unique() {
        let mut all: Vec<Uuid> = third_party::ALL.to_vec();
        all.extend(native::ALL);
        all.push(native::NATIVE_AP_MODE_UUID);
        all.extend([
            v3::MARKER,
            v3::COMMAND,
            v3::EVENT,
            v3::HEARTBEAT,
            v3::UNPAIR,
        ]);
        all.push(SERVICE_UUID);
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count, "a UUID is listed twice");
        assert_eq!(count, 25);
    }

    /// The legacy set is exactly 3rd-party then native, AP mode left out.
    #[test]
    fn the_legacy_set_is_third_party_then_native() {
        assert_eq!(&MLM2PRO_LEGACY[..7], &third_party::ALL);
        assert_eq!(&MLM2PRO_LEGACY[7..], &native::ALL);
        assert!(!MLM2PRO_LEGACY.contains(&native::NATIVE_AP_MODE_UUID));
    }
}
