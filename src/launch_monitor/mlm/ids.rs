//! Identifiers and built-in constants both MLM drivers use.

use crate::transform::{unscramble, APP_SEED};
use anyhow::Result;
use std::net::Ipv4Addr;
use uuid::Uuid;

/// The primary GATT service of both the MLM2PRO and the MLM2XPRO.
pub const SERVICE_UUID: Uuid = Uuid::from_u128(0xDAF9B2A4_E4DB_4BE4_816D_298A050F25CD);

/// Static Base64-encoded 32-byte comm seed, stored scrambled (hex encoded).
pub const STATIC_COMM_SEED_HEX: &str = "4378809CEA3F022607EA0553772440B97ED4EB10CD134C8CD5BE4B4C993850E98BC4FE8D1DA577668A9CCFD2FA58E994";

/// *Static* peer id, stored scrambled (hex encoded).
pub const STATIC_PEER_ID_HEX: &str = "1465c38d9ad6526bfdbb9e968e003e4e70fce1e2e64911513b2c89a4cf2b160869bd3ba5408f3a326e3bd6ad02300d1f";

// ---------------------------------------------------------------------------
// LAN and USB link constants
// ---------------------------------------------------------------------------

/// TCP port of the RDC command/event channel (CurveZMQ), the same over
/// Wi-Fi and USB for every MLM unit.
pub const RDC_PORT: u16 = 32501;

/// The unit's own address on its USB (RNDIS) link: DHCP server and gateway
/// of the `192.168.36.0/24` subnet it serves.
pub const USB_DEVICE_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 36, 1);

/// Whether `addr` sits on the unit's USB subnet (`192.168.36.0/24`). The
/// interface's own prefix is ignored: the unit always serves /24.
pub fn on_usb_subnet(addr: Ipv4Addr) -> bool {
    matches!(addr.octets(), [192, 168, 36, _])
}

// ---------------------------------------------------------------------------
// Session defaults
// ---------------------------------------------------------------------------

/// Barometric pressure (hPa) sent in the session info when no air setting
/// applies (sea level).
pub const DEFAULT_BAROMETER_HPA: f64 = 1013.25;
/// Ambient temperature (°C) sent in the session info when no air setting
/// applies.
pub const DEFAULT_TEMPERATURE_C: f64 = 21.0;

/// Decode a hex string and unscramble it with the app-wide seed.
pub fn unscramble_embedded(hex_str: &str) -> Result<Vec<u8>> {
    let bytes = hex::decode(hex_str.trim())?;
    unscramble(&bytes, &APP_SEED)
}

/// The embedded static communication key (32 bytes, base64 once unscrambled)
/// the LAN link and the Wi-Fi password encryption both start from.
pub fn static_comm_key() -> Result<[u8; 32]> {
    use base64::Engine as _;
    let text = String::from_utf8(unscramble_embedded(STATIC_COMM_SEED_HEX)?)?;
    let key = base64::engine::general_purpose::STANDARD.decode(text.trim())?;
    key.try_into()
        .map_err(|_| anyhow::anyhow!("the static comm key has the wrong size"))
}

// ---------------------------------------------------------------------------
// Cloud service URLs
// ---------------------------------------------------------------------------

/// The partner bootstrap service's base URL (trailing slash included),
/// stored scrambled (hex encoded).
const PARTNER_BASE_URL_HEX: &str = "8DE371896B6F36876E64A699C3641E39F49745E6E6979FC22F66417D615E46B65D2D79B8ADFF89AE589B520CB538FF94";

/// The default MLM2PRO web API URL (trailing slash included), stored
/// scrambled (hex encoded).
const DEFAULT_WEB_API_URL_HEX: &str = "0B13C3D18618927AD7E0A7093B384478C37071DCDF9063B0561004799E330EFB863BE0BECFD22DDA8725352EC20ED9E4";

/// One embedded URL: hex, unscrambled, UTF-8. The constants are fixed and
/// pinned by a test, so a failure here is a build defect.
fn embedded_url(hex_text: &str) -> String {
    unscramble_embedded(hex_text)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default()
}

/// The partner bootstrap service's base URL (trailing slash included).
pub fn partner_base_url() -> &'static str {
    static URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    URL.get_or_init(|| embedded_url(PARTNER_BASE_URL_HEX))
}

/// The default MLM2PRO web API URL (trailing slash included).
pub fn default_web_api_url() -> &'static str {
    static URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    URL.get_or_init(|| embedded_url(DEFAULT_WEB_API_URL_HEX))
}

// ---------------------------------------------------------------------------
// The factory null licence (MLM2XPRO)
// ---------------------------------------------------------------------------

/// The factory null licence: the keys every unit accepts for first setup,
/// before any cloud licence. All five values are stored scrambled (hex
/// encoded) like every embedded value here; [`factory_null_licence`] is the
/// only way to materialise them and nothing ever logs them.
pub const FACTORY_NULL_PARTNER_ID_HEX: &str = "b2ef8b1101cce544d017868c4ba5ead61dc43ffc0fd9016cba0a22447e5dc27fb9c53df13389151a6fc36135a36df024";
pub const FACTORY_NULL_API_KEY_HEX: &str = "b971d73114a4e16bac262e9b4737d0721c5fbe9d531908cb0101a8cb2496da7f5a7a7cf27310890b2c134c4150f969b994fa58a49a539eba0c2c02cdc28b8a452c4e5906e7473864247cf68ca4b608d5baaa58b72ec304b7cec3620423b4c072442aa85faed536e06030938758b161e28e29c8850022aeb5a1b6a72c68c474f0";
pub const FACTORY_NULL_SECRET_KEY_HEX: &str = "ebb718862ecd7c3dc5e13841d5514370ab92e2b37d9d63be177a6aa50b2e7149b49a2bd48e249e0b6374cd5b07a629aacea85b0d33be9320d5d0b4bc9bbc1631df6166e0c578a657343896a86e16785f8c40707d574f35c1e9d63d99d7672859b8ae74e9150040896b8eb411139e4f746c7f38d733e8ba4fdd33dcbfeb90df4db60bc0ea93a57270f452b55a50e04f31feaf7597436c844b1a81886114f51571503a215fa4afa8ab1f621061821da06e3d0706ba49c6516f7b80b69cab9f87d49cc001ffda7bcc125a9b67504443f1fcb21fb45211be622e6b4b393ca4d06059d41a99823c4ba7905237ddd1503fd4ebec6e60f8cf7d13872df3b1cdd98a38c6ed4f5dd3e7260f38e3c5884f863572bf4634fed5b52488f501893f84d379454ff18c95f20810cd4fed547dce7529a522e70e7196834837768b51bdc414d7fcbba430429258f8bede045b94576b8c0ce6fcbd8475164c5f1a353c8c609eb43ce7dbc3bae2777b7892472ab5b27fbf5c48a498f8445e7d7c1719cdbd7e6832e074ca3c62d749eaf2a38ad9c03437cdca4bedcfcff39de11bcc0a651971c137e9fa5d8d33e7e127fac731af080366fdb337";
pub const FACTORY_NULL_COMM_KEY_HEX: &str = "8ba84b0d6c970b82cc84ff624dca9db808de93ee6006dae1ea1953a883e456d0517004e24550b752e205d2b9fe1ac3d3";
pub const FACTORY_NULL_DH_DATA_HEX: &str = "63ebb43952d7c9768f57f9135210194e1ff4ad0436f5363c3e1bde6ccab838c6ce7df8a695c1077149eab62e5ebf30e4704df4ce2a137101356123f88fc115c394da217af680e024e17bdd57cd8aff1d08f636ac86ed7fb0d18c86912d623af2cb470511db0bdf4f16eba8736c5be673e4c168e4dd28adc4cbd9f3d3540fd623e74e603903406a7d1f57a47e0941ed7019fd4305428761158340e36e6a03d17aa150b58dd5dd8d1a88f78877e7a737e74feab6760634364b5509a9db23ea1ca466406fbe8b157488d30c65c1f4016a7f88c869ae052cd0190f308ef297dfada7131616bd222c36212554d0a09bc4f128670b02c7ee8bfab5b40ae77c20b04badb3d3f27140631a2cef809d0ed33ce9467986adbdd0d7e823ea0b250adb7290367c7a5490f0db9b2e77fbd4491c76c68d01bce6263ed4ce2bf9d99194754b35ccbdc8d9ab76daae2177d4cc70ecfb77c0914ce0e5d5f07f44c4ec2db17069ad6a6a1efd73ea5578453af22667c4cb3fc61e2dc2c8df7992fefe5332a94cc3b33aebe8b9bc45117a4151ea705b04528043a7dca4bac7e15bbdebc9c268db1843337db95fdec1603378f8aca4b828c0c3cbcb86e767ae39fa502a0f093f7af61747deee6d07224004cb995fba1b8bfe730ab3cd01e4f5db443312bb3ad6234fe51f969a2af641abb487d1d4e6a419ec4a1988580f0eb18cbc9f8decd9c6fd5b2e8161aa5afcdb641cdb6b63c60f5391317c886cb0e1693fe3c8399bf8f247d269e86ef8104025164028083495d39ffda3323275d16c25d2b2c59f7ccd3c0d684c72be7a423630c3be44a3e78cf0e6a6134c5513f082a23a16c81f4f8cd6f58f1f0aefdf838b5b0035ff0a24d741b56629b9d1a97c179b7da7f4466b4f16bec16bbc7b1c0c064e3aa319cefcab8247ad5f200715151f85e4988c82074aa82616b15136de23a0f3a0ff79f2176ff70080fb084503a4af3b333ca3a5b7715efee4d779c7977504df30ce0760876953f584e6b7d595a945bfbf932b7f3039e63435f60e510b59084d252ef686a799c8f5668714b42ba253e4d6a7e6efbc5f6320237a1c75a29e7f7458be4d9f52df29a318bd26298bac1b4af10f3bd7119132b186dca78e747c5b8011a6bc27365408c8e1e3fea67fb96b6fdf4a79b30b73676f7580a7";

/// The factory null licence's five values, unscrambled. The DH data is the
/// exchange blob the unit's CoAP `/dh` upload carries; the comm key is the
/// base64 32-byte key the licence's `APIAuthenticate` body is encrypted
/// under.
pub struct FactoryNullLicence {
    pub partner_id: String,
    pub api_key: String,
    pub secret_key: String,
    pub comm_key: String,
    pub dh_data: String,
}

/// One embedded factory-null value: hex, unscrambled, UTF-8.
fn factory_value(hex_text: &str) -> Result<String> {
    Ok(String::from_utf8(unscramble_embedded(hex_text)?)?)
}

/// The factory null licence, unscrambled. Never log what it returns.
pub fn factory_null_licence() -> Result<FactoryNullLicence> {
    Ok(FactoryNullLicence {
        partner_id: factory_value(FACTORY_NULL_PARTNER_ID_HEX)?,
        api_key: factory_value(FACTORY_NULL_API_KEY_HEX)?,
        secret_key: factory_value(FACTORY_NULL_SECRET_KEY_HEX)?,
        comm_key: factory_value(FACTORY_NULL_COMM_KEY_HEX)?,
        dh_data: factory_value(FACTORY_NULL_DH_DATA_HEX)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The factory null licence constants must unscramble cleanly, to text of
    /// the expected shape. Values are never printed.
    #[test]
    fn factory_null_licence_unscrambles_cleanly() {
        let licence = factory_null_licence().expect("embedded values must unscramble");
        for value in [
            &licence.partner_id,
            &licence.api_key,
            &licence.secret_key,
            &licence.comm_key,
            &licence.dh_data,
        ] {
            assert!(!value.is_empty(), "an embedded value is empty");
            assert!(
                value.chars().all(|c| !c.is_whitespace()),
                "an embedded value contains whitespace"
            );
        }
        // The partner id is uuid shaped, the comm key is the 44-char base64
        // of 32 bytes, the DH data is base64 too.
        assert_eq!(licence.partner_id.len(), 36);
        assert_eq!(licence.partner_id.matches('-').count(), 4);
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;
        let comm = engine
            .decode(licence.comm_key.trim())
            .expect("the comm key is base64");
        assert_eq!(comm.len(), 32, "the comm key is 32 bytes");
        assert!(
            engine.decode(licence.dh_data.trim()).is_ok(),
            "the DH data is base64"
        );
    }

    /// The embedded cloud URLs unscramble to non-empty `https://` URLs with
    /// the trailing slash the request paths are appended to.
    #[test]
    fn embedded_cloud_urls_unscramble_to_https_urls() {
        for url in [partner_base_url(), default_web_api_url()] {
            assert!(url.starts_with("https://"), "an embedded URL is not https");
            assert!(url.len() > "https://".len(), "an embedded URL is empty");
            assert!(
                url.ends_with('/'),
                "an embedded URL lacks its trailing slash"
            );
            assert!(
                url.chars().all(|c| c.is_ascii_graphic()),
                "an embedded URL contains unexpected characters"
            );
        }
        assert_ne!(partner_base_url(), default_web_api_url());
    }
}
