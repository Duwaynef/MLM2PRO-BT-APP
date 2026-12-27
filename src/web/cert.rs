//! The self-made TLS certificate of the phone page (ITEM I).
//!
//! One ECDSA P-256 certificate, made at first enable, with the computer's
//! private addresses and names as SANs, valid 397 days and renewed shortly
//! before expiry. Key and certificate live in their own files in the app's
//! config folder, 0600 on Unix, and never in `Settings.json`, the export,
//! the log or the crash output. An unreadable or corrupt file means a new
//! certificate and one log line.
//!
//! The certificate stays stable while every address the machine has is still
//! covered by its SANs; when an address appears that the SANs miss (a new
//! address, the usual after an IP change) a new certificate is issued, which
//! means a new browser warning — the docs say so plainly.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rcgen::{CertificateParams, KeyPair, KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::CertificateDer;

pub const CERT_FILE: &str = "web-tls-cert.pem";
pub const KEY_FILE: &str = "web-tls-key.pem";
/// What the certificate covered when it was made, and when it dies: our own
/// bookkeeping next to the files, so a broken one just means a new pair.
const SIDE_FILE: &str = "web-tls.json";
/// Renew when fewer than this many seconds remain.
const RENEW_BEFORE_SECS: i64 = 30 * 24 * 3600;
/// 397 days: the most a public browser will accept, so the app never asks
/// for more than it must.
const VALID_SECS: i64 = 397 * 24 * 3600;

/// A certificate the server can serve, with what the desktop section shows.
pub struct CertState {
    pub config: Arc<rustls::ServerConfig>,
    /// SHA-256 of the DER certificate, as colon pairs, for the settings row.
    pub fingerprint: String,
}

/// The certificate holder: one load-or-make, cached, with a refresh the
/// running server calls periodically.
pub struct CertStore {
    dir: PathBuf,
    state: Mutex<Option<Arc<CertState>>>,
}

impl CertStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            state: Mutex::new(None),
        }
    }

    /// Load the files, or make a new certificate when they are missing,
    /// corrupt, near expiry or no longer cover the machine's addresses.
    pub fn refresh(&self) -> Result<Arc<CertState>, String> {
        let state = self.load_or_make()?;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(state.clone());
        Ok(state)
    }

    fn load_or_make(&self) -> Result<Arc<CertState>, String> {
        let sans = desired_sans();
        if let Some(state) = self.try_load(&sans) {
            return Ok(state);
        }
        // A corrupt or missing pair is replaced quietly; the caller logs one
        // line only when even a new certificate cannot be made.
        self.make(&sans)
    }

    fn try_load(&self, sans: &[SanType]) -> Option<Arc<CertState>> {
        let cert_pem = std::fs::read(self.dir.join(CERT_FILE)).ok()?;
        let key_pem = std::fs::read(self.dir.join(KEY_FILE)).ok()?;
        let cert_der = pem_to_der(&cert_pem, "CERTIFICATE")?;
        let key_der = pem_to_der(&key_pem, "PRIVATE KEY")?;
        let side: Side =
            serde_json::from_str(&std::fs::read_to_string(self.dir.join(SIDE_FILE)).ok()?).ok()?;
        // Stable while every address is still covered and the certificate
        // is not near its end.
        if side.not_after - now() <= RENEW_BEFORE_SECS {
            return None;
        }
        let covered: std::collections::BTreeSet<String> = side.sans.iter().cloned().collect();
        if sans.iter().any(|san| !covered.contains(&san_text(san))) {
            return None;
        }
        build_state(cert_der, key_der)
    }

    fn make(&self, sans: &[SanType]) -> Result<Arc<CertState>, String> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| format!("The page's key could not be made: {e}"))?;
        let mut params = CertificateParams::new(Vec::new())
            .map_err(|e| format!("The page's certificate could not be made: {e}"))?;
        params.subject_alt_names = sans.to_vec();
        params.is_ca = rcgen::IsCa::NoCa;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let issued = time::OffsetDateTime::now_utc();
        params.not_before = issued - time::Duration::hours(1);
        params.not_after = issued + time::Duration::seconds(VALID_SECS);
        let cert = params
            .self_signed(&key)
            .map_err(|e| format!("The page's certificate could not be made: {e}"))?;
        let cert_der = cert.der().to_vec();
        let key_der = key.serialize_der();
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("The page's certificate folder could not be made: {e}"))?;
        let not_after = now() + VALID_SECS;
        let sans_text: Vec<String> = sans.iter().map(san_text).collect();
        self.write_private(&self.dir.join(CERT_FILE), &cert_der, "CERTIFICATE")?;
        self.write_private(&self.dir.join(KEY_FILE), &key_der, "PRIVATE KEY")?;
        let state =
            build_state(cert_der, key_der).ok_or("The page's certificate could not be built.")?;
        let side = Side {
            sans: sans_text,
            not_after,
        };
        let text = serde_json::to_string(&side).map_err(|e| e.to_string())?;
        std::fs::write(self.dir.join(SIDE_FILE), text).map_err(|e| e.to_string())?;
        set_private(&self.dir.join(SIDE_FILE));
        Ok(state)
    }

    fn write_private(&self, path: &Path, der: &[u8], label: &str) -> Result<(), String> {
        let pem = der_to_pem(der, label);
        std::fs::write(path, pem).map_err(|e| e.to_string())?;
        set_private(path);
        Ok(())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Side {
    sans: Vec<String>,
    not_after: i64,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The SANs the certificate should carry: every private, loopback or
/// link-local address of this computer and the names used in its links.
fn desired_sans() -> Vec<SanType> {
    let mut out: Vec<SanType> = Vec::new();
    for (_, ip) in crate::web::net::local_interfaces() {
        out.push(SanType::IpAddress(ip));
    }
    for name in crate::web::net::own_hostnames() {
        if let Ok(dns) = rcgen::string::Ia5String::try_from(name.as_str()) {
            out.push(SanType::DnsName(dns));
        }
    }
    out
}

fn san_text(san: &SanType) -> String {
    match san {
        SanType::IpAddress(ip) => ip.to_string(),
        SanType::DnsName(name) => name.as_ref().to_string(),
        other => format!("{other:?}"),
    }
}

/// The rustls config plus what the desktop shows, from the DER pair.
fn build_state(cert_der: Vec<u8>, key_der: Vec<u8>) -> Option<Arc<CertState>> {
    let fingerprint = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&cert_der);
        let digest = hasher.finalize();
        digest
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<String>>()
            .join(":")
    };
    // ring is the provider this app pins (the one reqwest already uses);
    // its default provider is marked deprecated upstream for the lack of
    // post-quantum groups, which a home-LAN self-made certificate does not
    // need. The exception is deliberate, not an oversight.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let certified = rustls::sign::CertifiedKey::from_der(
        vec![CertificateDer::from(cert_der)],
        rustls::pki_types::PrivateKeyDer::try_from(key_der).ok()?,
        &provider,
    )
    .ok()?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(StaticResolver { key: certified }));
    Some(Arc::new(CertState {
        config: Arc::new(config),
        fingerprint,
    }))
}

#[derive(Debug)]
struct StaticResolver {
    key: rustls::sign::CertifiedKey,
}

impl rustls::server::ResolvesServerCert for StaticResolver {
    fn resolve(
        &self,
        _client_hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(Arc::new(self.key.clone()))
    }
}

/// PEM-decode the first block with the given label.
fn pem_to_der(pem: &[u8], label: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let text = std::str::from_utf8(pem).ok()?;
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = text.find(&begin)? + begin.len();
    let stop = text.find(&end)?;
    if stop <= start {
        return None;
    }
    let body: String = text[start..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body)
        .ok()?;
    Some(bytes)
}

fn der_to_pem(der: &[u8], label: &str) -> Vec<u8> {
    use base64::Engine;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n").into_bytes();
    for chunk in body.as_bytes().chunks(64) {
        out.extend_from_slice(chunk);
        out.push(b'\n');
    }
    out.extend_from_slice(format!("-----END {label}-----\n").as_bytes());
    out
}

#[cfg(unix)]
fn set_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_pair_loads_back_with_the_same_fingerprint() {
        let temp_keep = crate::testdirs::TempDirGuard::new("web-cert");
        let dir = temp_keep.path().to_path_buf();
        let store = CertStore::new(&dir);
        let first = store.refresh().expect("certificate made");
        assert!(first.fingerprint.contains(':'));
        // The sidecar carries the validity the certificate was made with.
        let side: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(SIDE_FILE)).unwrap()).unwrap();
        assert!(side["not_after"].as_i64().unwrap() - now() > VALID_SECS - 60);
        // The files are private on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "the key file is world-readable");
        }
        // A fresh store over the same folder loads the same certificate.
        let again = CertStore::new(&dir).refresh().expect("loaded");
        assert_eq!(again.fingerprint, first.fingerprint);
    }

    #[test]
    fn a_corrupt_file_makes_a_new_certificate() {
        let temp_keep = crate::testdirs::TempDirGuard::new("web-cert-corrupt");
        let dir = temp_keep.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(CERT_FILE), b"not a certificate").unwrap();
        std::fs::write(dir.join(KEY_FILE), b"not a key").unwrap();
        let store = CertStore::new(&dir);
        let state = store.refresh().expect("replaced");
        let fresh = CertStore::new(&dir).refresh().expect("loaded");
        assert_eq!(fresh.fingerprint, state.fingerprint);
        // The corrupt files are gone: a real pair is on disk now.
        assert!(pem_to_der(&std::fs::read(dir.join(CERT_FILE)).unwrap(), "CERTIFICATE").is_some());
    }
}
