//! The trace log for remote debugging of the experimental MLM2XPRO modes.
//!
//! A tester sets Log Level to Trace, reproduces, exports the log and sends the
//! zip. Every line must make sense without the code at hand, so each line
//! carries a tag (`XPRO-BLE`, `XPRO-WIFI`, `XPRO-USB`, `XPRO-LAN`,
//! `XPRO-FILE`), the connection attempt number, milliseconds since the attempt
//! started and the step name.
//!
//! Nothing sensitive ever reaches a line. **Every** line goes through the one
//! private [`TraceLog::write`], which scrubs it: known secret values in all
//! their encoded forms, serials (as registered values and as the structural
//! `MLM2-…` / `M2X…` / `M2P…` name patterns, so a name is masked even before
//! the serial is known), MAC addresses, and home LAN addresses (last number
//! only; the unit's USB-link address and `192.168.35.1` are loggable in full).
//! A message that carries key material is logged as length + field names only.
//! Serials get a short pseudonym, salted with a random value per app run: it
//! cannot be reversed by trying serials, and it is stable within one log.

use crate::logger::{AppLogger, LogLevel};
use serde_json::Value;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Tags of the log lines, one per area of the connection.
pub const TAG_BLE: &str = "XPRO-BLE";
pub const TAG_WIFI: &str = "XPRO-WIFI";
pub const TAG_USB: &str = "XPRO-USB";
pub const TAG_LAN: &str = "XPRO-LAN";
pub const TAG_FILE: &str = "XPRO-FILE";

/// The unit's own addresses and the documented lab addresses may be logged in
/// full. Everything else is a home address and keeps its last number only.
fn address_is_loggable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || matches!(
                    v4.octets(),
                    [192, 168, 35, _] | [192, 168, 36, _] | [169, 254, _, _]
                )
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unicast_link_local(),
    }
}

/// An IPv4 or IPv6 for the log: home addresses keep the last number only.
pub fn loggable_ip(ip: &IpAddr) -> String {
    if address_is_loggable(ip) {
        return ip.to_string();
    }
    match ip {
        IpAddr::V4(v4) => format!("*.*.*.{}", v4.octets()[3]),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            format!("*:*:*:*:*:*:*.{}", seg[7])
        }
    }
}

/// A random salt for the pseudonyms, drawn once per app run. Stable within a
/// log, different in every run, so trying serials against the log does not
/// reveal them.
fn run_salt() -> [u8; 16] {
    static SALT: OnceLock<[u8; 16]> = OnceLock::new();
    *SALT.get_or_init(|| {
        use rand::RngCore as _;
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        salt
    })
}

/// A short, salted, non-cryptographic pseudonym of a serial or MAC, so log
/// lines of one unit can be matched without printing the serial. FNV-1a over
/// the run salt and the value, 32 bits, eight hex characters.
pub fn pseudonym(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in run_salt().iter().chain(value.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", hash & 0xffff_ffff)
}

/// Masks the serial-like patterns in names, before any serial is known:
/// everything after an `MLM2-` (or `MLM2_`) prefix, and any `M2X`/`M2P` run
/// of four or more alphanumerics, any case, becomes the pseudonym.
pub fn mask_serial_names(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // MLM2- or MLM2_ followed by a name run.
        if starts_with_ci(bytes, i, b"MLM2-") || starts_with_ci(bytes, i, b"MLM2_") {
            let sep = bytes[i + 4];
            out.push('M');
            out.push('L');
            out.push('M');
            out.push('2');
            out.push(sep as char);
            i += 5;
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if i > start {
                out.push_str(&pseudonym(&text[start..i]));
            }
            continue;
        }
        // A standalone M2X / M2P run.
        if (starts_with_ci(bytes, i, b"M2X") || starts_with_ci(bytes, i, b"M2P"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let mut end = i + 3;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            // Four or more alphanumerics after the prefix.
            if end >= i + 3 + 4 && (end >= bytes.len() || !bytes[end].is_ascii_alphanumeric()) {
                out.push_str(&pseudonym(&text[i..end]));
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn starts_with_ci(bytes: &[u8], at: usize, prefix: &[u8]) -> bool {
    bytes
        .get(at..at + prefix.len())
        .is_some_and(|part| part.eq_ignore_ascii_case(prefix))
}

/// Masks addresses in free text: a dotted quad that is not one of the
/// loggable ones keeps its last number only, and a MAC-like run becomes a
/// placeholder. Versions like "3.1.0" are left alone.
pub fn mask_addresses(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // A MAC-like run first: its first pair can be digits.
        if bytes[i].is_ascii_hexdigit() {
            if let Some(len) = mac_at(bytes, i) {
                out.push_str("<mac hidden>");
                i += len;
                continue;
            }
            // An IPv6 run: loopback and link-local stay, every other
            // address keeps its last group only.
            if let Some((len, masked)) = ipv6_at(text, bytes, i) {
                out.push_str(&masked);
                i += len;
                continue;
            }
        }
        if bytes[i].is_ascii_digit() {
            // A run of digits and dots.
            let start = i;
            let mut end = i;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            let run = &text[start..end];
            let parts: Vec<&str> = run.split('.').collect();
            let looks_like_quad = parts.len() == 4
                && parts.iter().all(|p| {
                    !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit())
                });
            let octets = parts
                .iter()
                .map(|p| p.parse::<u8>().ok())
                .collect::<Option<Vec<u8>>>();
            if looks_like_quad {
                if let Some(o) = octets {
                    let ip = std::net::Ipv4Addr::new(o[0], o[1], o[2], o[3]);
                    out.push_str(&loggable_ip(&ip.into()));
                }
            } else {
                out.push_str(run);
            }
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The IPv6 address at `start`, if the maximal run of hex digits and colons
/// there parses as one. Loopback and link-local stay as they are; every
/// other address is masked to its last group. Times like "12:30:45" do not
/// parse and are left alone, and a run glued to a letter is part of a word
/// ("Command::StartSession" ends in the hex letter `d` before `::`), not an
/// address.
fn ipv6_at(text: &str, bytes: &[u8], start: usize) -> Option<(usize, String)> {
    let mut end = start;
    while end < bytes.len() && (bytes[end].is_ascii_hexdigit() || bytes[end] == b':') {
        end += 1;
    }
    let before_is_letter = start > 0 && bytes[start - 1].is_ascii_alphabetic();
    let after_is_letter = bytes.get(end).is_some_and(|b| b.is_ascii_alphabetic());
    if before_is_letter || after_is_letter {
        return None;
    }
    let run = &text[start..end];
    if !run.contains(':') {
        return None;
    }
    let addr: std::net::Ipv6Addr = run.parse().ok()?;
    let masked = if addr.is_loopback() || addr.is_unicast_link_local() {
        run.to_string()
    } else {
        format!("*:*:*:*:*:*:*:{:x}", addr.segments()[7])
    };
    Some((end - start, masked))
}

/// The structural part of the scrub, for lines written when no attempt is
/// running and no secret registry exists: name-embedded serials become
/// pseudonyms, MACs and home addresses are masked.
pub fn structural_mask(text: &str) -> String {
    mask_addresses(&mask_serial_names(text))
}

/// The length of a MAC-like run at `start`, if there is one: six pairs of
/// hex digits separated by `:` or `-`, not part of a longer hex run.
fn mac_at(bytes: &[u8], start: usize) -> Option<usize> {
    let sep = bytes.get(start + 2).copied()?;
    if sep != b':' && sep != b'-' {
        return None;
    }
    let mut pos = start;
    for pair in 0..6 {
        for _ in 0..2 {
            let b = *bytes.get(pos)?;
            if !b.is_ascii_hexdigit() {
                return None;
            }
            pos += 1;
        }
        if pair == 5 {
            break;
        }
        let b = *bytes.get(pos)?;
        if b != sep {
            return None;
        }
        pos += 1;
    }
    // Not inside a longer hex word (a hash, say).
    let before = start > 0 && bytes[start - 1].is_ascii_hexdigit();
    let after = bytes.get(pos).is_some_and(|b| b.is_ascii_hexdigit());
    (!before && !after).then_some(pos - start)
}
/// One encoded form of a secret: the text to find, and whether finding it
/// ignores case (hex and serials do; base64 does not).
#[derive(Clone, PartialEq, Eq)]
struct Form {
    text: String,
    ignore_case: bool,
}

/// Every value that must not reach the log, plus the serial pseudonyms.
///
/// A value is matched as it is, in its hex and base64 forms, and — when the
/// value itself is hex or base64 text — in the forms of the bytes it decodes
/// to, so a key sitting on the wire as raw bytes is caught in a hex dump.
/// Hex and serial matching ignore case.
#[derive(Default)]
pub struct Secrets {
    values: Vec<(String, &'static str, Vec<Form>)>,
    /// Serials, masked case-insensitively into their pseudonym.
    serials: Vec<(String, String)>,
    /// Values too short for substring matching (a Wi-Fi name of one to three
    /// characters): hidden as whole words, and by key name in JSON.
    short: Vec<(String, &'static str)>,
}

fn forms_of(value: &str) -> Vec<Form> {
    use base64::Engine as _;
    let trimmed = value.trim();
    // A value that is itself hex text is matched case-insensitively: the
    // same bytes show up in logs in any casing.
    let hex_text = trimmed.len() >= 2
        && trimmed.len().is_multiple_of(2)
        && trimmed.chars().all(|c| c.is_ascii_hexdigit());
    let mut forms = vec![Form {
        text: value.to_string(),
        ignore_case: hex_text,
    }];
    let bytes = value.as_bytes();
    let hexed = hex::encode(bytes);
    forms.push(Form {
        text: hexed,
        ignore_case: true,
    });
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    let b64_np = base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes);
    forms.push(Form {
        text: b64.clone(),
        ignore_case: false,
    });
    if b64_np != b64 {
        forms.push(Form {
            text: b64_np,
            ignore_case: false,
        });
    }
    // The value itself may be hex or base64 text; match the bytes it decodes
    // to, in their other encodings.
    if let Ok(decoded) = hex::decode(value.trim()) {
        let of_decoded = base64::engine::general_purpose::STANDARD.encode(&decoded);
        forms.push(Form {
            text: of_decoded,
            ignore_case: false,
        });
    }
    if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(value.trim()) {
        if !decoded.is_empty() {
            forms.push(Form {
                text: hex::encode(&decoded),
                ignore_case: true,
            });
        }
    }
    forms.dedup_by(|a, b| a.text == b.text);
    forms
}

impl Secrets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a value that must never be logged. Values of one to three
    /// characters are kept for whole-word hiding; they are too short to
    /// substring-match safely.
    pub fn add(&mut self, plain: &str, kind: &'static str) {
        let plain = plain.trim();
        if plain.is_empty() {
            return;
        }
        if plain.len() < 4 {
            if !self.short.iter().any(|(s, _)| s == plain) {
                self.short.push((plain.to_string(), kind));
            }
            return;
        }
        if self.values.iter().any(|(s, _, _)| s == plain) {
            return;
        }
        self.values.push((plain.to_string(), kind, forms_of(plain)));
    }

    /// Add several Wi-Fi and link values of one settings section at once.
    pub fn add_all(
        &mut self,
        ssid: &str,
        password: &str,
        profile: Option<&crate::launch_monitor::mlm::profile::LinkProfile>,
    ) {
        self.add(ssid, "wifi name");
        self.add(password, "wifi password");
        if let Some(profile) = profile {
            self.add(&profile.comm_seed, "comm seed");
            self.add(&profile.exchange_blob, "key blob");
            self.add(&profile.session_seed_a, "session key");
            self.add(&profile.session_seed_b, "session secret");
        }
    }

    /// The pseudonym of a serial, stable within this run.
    pub fn serial(&mut self, serial: &str) -> String {
        if serial.is_empty() {
            return "<none>".to_string();
        }
        if let Some((_, name)) = self.serials.iter().find(|(s, _)| s == serial) {
            return name.clone();
        }
        let name = pseudonym(serial);
        self.serials.push((serial.to_string(), name.clone()));
        name
    }

    /// Replace every occurrence of a known secret or serial in `text`, then
    /// mask name-embedded serials, MACs and home addresses.
    pub fn scrub(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (_value, kind, forms) in &self.values {
            for form in forms {
                out = if form.ignore_case {
                    replace_ci(&out, &form.text, &format!("<{} hidden>", kind))
                } else {
                    out.replace(&form.text, &format!("<{} hidden>", kind))
                };
            }
        }
        // Full serials become their pseudonym.
        for (serial, name) in &self.serials {
            if serial.len() >= 4 {
                out = replace_ci(&out, serial, name);
            }
        }
        // Whole-word hiding for the too-short values.
        for (value, kind) in &self.short {
            out = replace_whole_word(&out, value, &format!("<{} hidden>", kind));
        }
        mask_serial_names(&out)
    }

    /// Every occurrence of a known secret in `text` becomes
    /// `<kind hidden, N bytes>`, N the secret's own length; registered
    /// serials become their pseudonym. The rest of the text stays as it is:
    /// only key-material bytes are hidden, never a whole string.
    pub fn redact_text(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (value, kind, forms) in &self.values {
            let bytes = value.as_bytes();
            let repl = format!("<{} hidden, {} bytes>", kind, bytes.len());
            for form in forms {
                out = if form.ignore_case {
                    replace_ci(&out, &form.text, &repl)
                } else {
                    out.replace(&form.text, &repl)
                };
            }
        }
        for (serial, name) in &self.serials {
            if serial.len() >= 4 {
                out = replace_ci(&out, serial, name);
            }
        }
        out
    }

    /// The byte ranges of `payload` that hold a known secret or serial, in
    /// any of their forms: `(start, end, replacement)`, sorted and merged,
    /// so overlapping secrets are hidden together under the first one's
    /// replacement. The replacement carries the kind and the secret's
    /// length, never its text.
    pub fn hidden_ranges(&self, payload: &[u8]) -> Vec<(usize, usize, String)> {
        let lower = payload.to_ascii_lowercase();
        let mut raw: Vec<(usize, usize, String)> = Vec::new();
        for (value, kind, forms) in &self.values {
            let bytes = value.as_bytes();
            let repl = format!("<{} hidden, {} bytes>", kind, bytes.len());
            for form in forms {
                let needle = form.text.as_bytes();
                if needle.is_empty() {
                    continue;
                }
                let mut at = 0usize;
                loop {
                    let hit = if form.ignore_case {
                        find_ci(&lower[at..], needle)
                    } else {
                        find_bytes(&payload[at..], needle)
                    };
                    let Some(pos) = hit else { break };
                    raw.push((at + pos, at + pos + needle.len(), repl.clone()));
                    at += pos + needle.len();
                }
            }
        }
        for (serial, name) in &self.serials {
            if serial.len() < 4 {
                continue;
            }
            let needle = serial.as_bytes();
            let mut at = 0usize;
            while let Some(pos) = find_ci(&lower[at..], needle) {
                raw.push((at + pos, at + pos + needle.len(), name.clone()));
                at += pos + needle.len();
            }
        }
        raw.sort_by_key(|(start, _, _)| *start);
        let mut merged: Vec<(usize, usize, String)> = Vec::new();
        for (start, end, repl) in raw {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end, repl)),
            }
        }
        merged
    }
}

/// The first position of `needle` in `hay`.
fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The first position of `needle` in `hay`, ignoring ASCII case.
fn find_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

/// `needle` replaced everywhere in `hay`, ignoring case.
fn replace_ci(hay: &str, needle: &str, repl: &str) -> String {
    if needle.is_empty() {
        return hay.to_string();
    }
    let hay_lower = hay.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(hay.len());
    let mut rest: &str = hay;
    let mut rest_lower: &str = &hay_lower;
    while let Some(at) = rest_lower.find(&needle_lower) {
        out.push_str(&rest[..at]);
        out.push_str(repl);
        rest = &rest[at + needle.len()..];
        rest_lower = &rest_lower[at + needle.len()..];
    }
    out.push_str(rest);
    out
}

/// `word` replaced only where it stands alone (not inside a longer word).
fn replace_whole_word(hay: &str, word: &str, repl: &str) -> String {
    if word.is_empty() {
        return hay.to_string();
    }
    let mut out = String::with_capacity(hay.len());
    let mut rest = hay;
    while !rest.is_empty() {
        let Some(at) = rest.find(word) else {
            out.push_str(rest);
            break;
        };
        let before_ok = at == 0
            || !rest[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let after = &rest[at + word.len()..];
        let after_ok = after.chars().next().is_none_or(|c| !c.is_alphanumeric());
        out.push_str(&rest[..at]);
        if before_ok && after_ok {
            out.push_str(repl);
        } else {
            out.push_str(&rest[at..at + word.len()]);
        }
        rest = &rest[at + word.len()..];
    }
    out
}

/// JSON keys whose values are never logged, whatever they hold.
const SECRET_KEYS: &[&str] = &[
    "password",
    "wifipassword",
    "wifiphrase",
    "ssid",
    "commkey",
    "commseed",
    "sessionkey",
    "sessionsecret",
    "apikey",
    "secretkey",
    "dhdata",
    "token",
    "kmscache",
    "serial",
    "serialnumber",
    "serialno",
    "bleaddress",
    "mac",
    "macaddress",
    "partnerid",
    "username",
    "user",
    "account",
    "email",
    "phone",
    "pin",
    "key",
    "seed",
    "salt",
    "iv",
    "nonce",
    "certificate",
    "cert",
    "privatekey",
    "pubkey",
];

fn key_is_secret(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEYS.iter().any(|s| {
        lower == *s || lower.ends_with(&format!("_{s}")) || lower.ends_with(&format!("-{s}"))
    })
}

/// Redacted JSON for the log. Secret keys become their shape, never their
/// text; known secret values are replaced in place, wherever they sit in a
/// string; serials become their pseudonym; nested objects and arrays are
/// walked. Everything else - paths, numbers, ids that are no known secret -
/// is shown as it is.
pub fn redact_json(value: &Value, secrets: &Secrets) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, val)| {
                    let redacted = if key_is_secret(key) {
                        describe_hidden(val)
                    } else {
                        redact_json(val, secrets)
                    };
                    (key.clone(), redacted)
                })
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.iter().map(|i| redact_json(i, secrets)).collect())
        }
        Value::String(text) => Value::String(secrets.redact_text(text)),
        other => other.clone(),
    }
}

/// What to log for a value that must not be shown: its shape, never its text.
fn describe_hidden(value: &Value) -> Value {
    match value {
        Value::Null => Value::String("<null>".into()),
        Value::Bool(b) => Value::String(format!("<bool {b}>")),
        Value::Number(n) => Value::String(format!("<number, {} digits>", n.to_string().len())),
        Value::String(s) => Value::String(format!("<hidden, {} bytes>", s.len())),
        Value::Array(a) => Value::String(format!("<array of {}>", a.len())),
        Value::Object(o) => Value::String(format!("<object with {} fields>", o.len())),
    }
}

/// Where one step of a connection attempt got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Ok,
    Failed,
    /// The step ended without anything going wrong, with a plain note at
    /// Info: never FAILED, and never the summary's last error.
    Note,
    /// The step did not run, on purpose: it says SKIPPED, never OK.
    Skipped,
    NotReached,
}

#[derive(Debug)]
struct StepRecord {
    number: usize,
    name: String,
    start_ms: u128,
    end_ms: Option<u128>,
    state: Option<(StepState, String)>,
}

/// One message in either direction, as [`TraceLog::message`] logs it.
pub struct Message<'a> {
    /// `"TX"` or `"RX"`.
    pub direction: &'a str,
    /// The command or event id.
    pub id: u16,
    /// Its name, as the unit or protocol calls it.
    pub name: &'a str,
    /// The command number, or 0 for events.
    pub seq: u32,
    /// The raw bytes on the wire.
    pub payload: &'a [u8],
    /// The decoded form, when it decoded.
    pub decoded: Option<&'a Value>,
    /// Time from sending to the answer, on the message that answers.
    pub reply_ms: Option<u128>,
}

/// How a connection attempt ended. The log level follows the variant, not
/// words in a text: anything but a clean end is logged at Info.
#[derive(Debug, Clone)]
pub enum AttemptOutcome {
    /// The attempt ended cleanly: connected and later disconnected, or the
    /// user stopped it. The text says which.
    Ended(String),
    /// The attempt or the session failed; the text is the reason.
    Failed(String),
    /// The link was lost; the text is the reason.
    Lost(String),
    /// The unit cannot be used with this app; the text is the reason.
    Unusable(String),
}

impl AttemptOutcome {
    fn is_failure(&self) -> bool {
        !matches!(self, Self::Ended(_))
    }

    fn text(&self) -> String {
        match self {
            Self::Ended(detail) => format!("ended: {detail}"),
            Self::Failed(reason) => format!("failed: {reason}"),
            Self::Lost(reason) => format!("lost: {reason}"),
            Self::Unusable(reason) => format!("unusable: {reason}"),
        }
    }
}

/// One connection attempt's trace log.
///
/// Created when the user (or auto-connect) starts an attempt; every task of
/// that attempt holds a clone. Clones share the attempt state and differ only
/// in the tag their lines carry, so the LAN and file parts can log as
/// `XPRO-LAN` and `XPRO-FILE` inside one attempt ([`with_tag`](Self::with_tag)).
///
/// Every line passes through [`write`](Self::write), the one place that
/// scrubs secrets, serials, MACs and home addresses before anything is logged.
#[derive(Clone)]
pub struct TraceLog {
    inner: Arc<Inner>,
    tag: &'static str,
}

struct Inner {
    logger: AppLogger,
    attempt: u64,
    started: Instant,
    mode: String,
    secrets: Mutex<Secrets>,
    steps: Mutex<Vec<StepRecord>>,
    /// The planned step names, for the summary's NOT REACHED lines.
    planned: Mutex<Vec<String>>,
    /// Heartbeats and similar repeated messages, summarized one line per
    /// [`HEARTBEAT_WINDOW`].
    repeats: Mutex<Repeats>,
    last_error: Mutex<Option<String>>,
}

const HEARTBEAT_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Default)]
struct Repeats {
    /// One entry per repeated message kind, so an interleaved kind keeps
    /// its own count instead of resetting the other's.
    entries: Vec<RepeatEntry>,
}

struct RepeatEntry {
    kind: &'static str,
    count: u64,
    window_started: Instant,
}

impl TraceLog {
    pub fn new(logger: AppLogger, tag: &'static str, attempt: u64, mode: &str) -> Self {
        Self {
            inner: Arc::new(Inner {
                logger,
                attempt,
                started: Instant::now(),
                mode: mode.to_string(),
                secrets: Mutex::new(Secrets::new()),
                steps: Mutex::new(Vec::new()),
                planned: Mutex::new(Vec::new()),
                repeats: Mutex::new(Repeats::default()),
                last_error: Mutex::new(None),
            }),
            tag,
        }
    }

    /// A clone whose lines carry another tag, for the parts of one attempt
    /// (the LAN plane, the file downloads).
    pub fn with_tag(&self, tag: &'static str) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            tag,
        }
    }

    /// One line at any level, through the one funnel: scrubbed and prefixed
    /// like every other line. For the driver's own lines, which are not
    /// messages, steps or errors of their own.
    pub fn log(&self, level: LogLevel, text: &str) {
        self.write(level, text);
    }

    /// The app logger's current level, for code that skips expensive work
    /// when a level is off.
    pub fn level(&self) -> LogLevel {
        self.inner.logger.level()
    }

    /// The one way a line reaches the log: scrubbed here, and only here.
    /// Every line carries the attempt's prefix exactly once: a line that
    /// built it itself already starts with it, the rest get it here.
    fn write(&self, level: LogLevel, text: &str) {
        let scrubbed = self.scrub_text(text);
        let head = format!("{} [attempt {}", self.tag, self.inner.attempt);
        let scrubbed = if scrubbed.starts_with(&head) {
            scrubbed
        } else {
            format!("{} {}", self.prefix(), scrubbed)
        };
        match level {
            LogLevel::Error => self.inner.logger.error(scrubbed),
            LogLevel::Warning => self.inner.logger.warn(scrubbed),
            LogLevel::Info => self.inner.logger.info(scrubbed),
            LogLevel::Debug => self.inner.logger.debug(scrubbed),
            LogLevel::Trace => self.inner.logger.trace(scrubbed),
        }
    }

    /// The scrub every line passes through: known secrets in all their forms,
    /// registered serials, name-embedded serials, MACs and home addresses.
    fn scrub_text(&self, text: &str) -> String {
        let secrets = self.inner.secrets.lock().unwrap_or_else(|e| e.into_inner());
        let masked = secrets.scrub(text);
        mask_addresses(&masked)
    }

    /// Register a secret value. For serials use [`serial_pseudonym`](Self::serial_pseudonym).
    pub fn add_secret(&self, value: &str, kind: &'static str) {
        self.inner
            .secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add(value, kind);
    }

    pub fn add_link_secrets(
        &self,
        ssid: &str,
        password: &str,
        profile: Option<&crate::launch_monitor::mlm::profile::LinkProfile>,
    ) {
        self.inner
            .secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_all(ssid, password, profile);
    }

    pub fn serial_pseudonym(&self, serial: &str) -> String {
        self.inner
            .secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .serial(serial)
    }

    /// Milliseconds since the attempt started.
    pub fn elapsed_ms(&self) -> u128 {
        self.inner.started.elapsed().as_millis()
    }

    fn prefix(&self) -> String {
        format!(
            "{} [attempt {} +{} ms]",
            self.tag,
            self.inner.attempt,
            self.elapsed_ms()
        )
    }

    /// The one-time header of an attempt: app, OS, mode, unit. Scrubbed like
    /// every other line.
    pub fn attempt_header(&self, unit_name: &str, extra: &str) {
        let version = env!("CARGO_PKG_VERSION");
        let os = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        self.write(
            LogLevel::Info,
            &format!(
                "{} app {version} on {os}, connection mode {}, unit {unit_name} {extra}",
                self.prefix(),
                self.inner.mode
            ),
        );
    }

    /// The planned steps of the attempt, by name; names already planned are
    /// kept. The summary lists every planned step, with NOT REACHED for the
    /// ones never started. Steps outside the plan (the Wi-Fi join, for
    /// example) are listed too, with their state.
    pub fn plan_steps(&self, names: &[&str]) {
        let mut planned = self.inner.planned.lock().unwrap_or_else(|e| e.into_inner());
        for name in names {
            if !planned.iter().any(|p| p == name) {
                planned.push((*name).to_string());
            }
        }
    }

    fn step_label(&self, number: usize) -> String {
        let total = self
            .inner
            .planned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        if total >= number {
            format!("step {number}/{total}")
        } else {
            format!("step {number}")
        }
    }

    /// Begin a step; the returned guard records how it ended. Dropping the
    /// guard without a result marks the step NOT REACHED.
    pub fn step(&self, name: &str) -> StepGuard {
        let number = {
            let mut steps = self.inner.steps.lock().unwrap_or_else(|e| e.into_inner());
            let number = steps.len() + 1;
            steps.push(StepRecord {
                number,
                name: name.to_string(),
                start_ms: self.elapsed_ms(),
                end_ms: None,
                state: None,
            });
            number
        };
        self.write(
            LogLevel::Trace,
            &format!(
                "{} {}: {} ...",
                self.prefix(),
                self.step_label(number),
                name
            ),
        );
        StepGuard {
            trace: self.clone(),
            number,
            done: false,
        }
    }

    fn finish_step(&self, number: usize, state: StepState, detail: String) {
        let label = self.step_label(number);
        {
            let mut steps = self.inner.steps.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(step) = steps.iter_mut().find(|s| s.number == number) {
                step.end_ms = Some(self.elapsed_ms());
                step.state = Some((state, detail.clone()));
            }
        }
        match state {
            StepState::Ok => {
                let detail = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({detail})")
                };
                self.write(
                    LogLevel::Trace,
                    &format!(
                        "{} {}: OK{detail} (+{} ms)",
                        self.prefix(),
                        label,
                        self.step_ms(number)
                    ),
                );
            }
            StepState::Failed => {
                *self
                    .inner
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(detail.clone());
                self.write(
                    LogLevel::Error,
                    &format!("{} {}: FAILED: {detail}", self.prefix(), label),
                );
            }
            StepState::Note => {
                // A note is not an error: the step simply had nothing to
                // do, and the line says so at Info.
                let detail = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                self.write(
                    LogLevel::Info,
                    &format!(
                        "{} {}{detail} (+{} ms)",
                        self.prefix(),
                        label,
                        self.step_ms(number)
                    ),
                );
            }
            StepState::Skipped => {
                let detail = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({detail})")
                };
                self.write(
                    LogLevel::Trace,
                    &format!(
                        "{} {}: SKIPPED{detail} (+{} ms)",
                        self.prefix(),
                        label,
                        self.step_ms(number)
                    ),
                );
            }
            StepState::NotReached => {}
        }
    }

    fn step_ms(&self, number: usize) -> u128 {
        self.inner
            .steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|s| s.number == number)
            .and_then(|s| match (s.start_ms, s.end_ms) {
                (start, Some(end)) => Some(end - start),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// A state change, with the reason.
    pub fn state(&self, from: &str, to: &str, reason: &str) {
        self.write(
            LogLevel::Info,
            &format!("{} state {from} -> {to}: {}", self.prefix(), reason),
        );
    }

    /// An ordinary trace line of the attempt.
    pub fn note(&self, text: &str) {
        self.write(LogLevel::Trace, text);
    }

    /// An error with what is tried next. What is stored as the last error is
    /// scrubbed, so the summary cannot repeat a secret.
    pub fn error(&self, step: &str, error: &str, unit_code: Option<i32>, next: &str) {
        let code = unit_code
            .map(|c| format!(", unit code {c}"))
            .unwrap_or_default();
        let text = format!(
            "{step}: {}{code}. Next: {}",
            self.scrub_text(error),
            self.scrub_text(next)
        );
        *self
            .inner
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(text.clone());
        self.write(LogLevel::Error, &text);
    }

    /// A timeout: what was waited for and what arrived last.
    pub fn timeout(&self, waited_for: &str, last_arrival: &str) {
        self.write(
            LogLevel::Error,
            &format!(
                "{} timeout waiting for {waited_for}; last thing that arrived: {}",
                self.prefix(),
                last_arrival
            ),
        );
    }

    /// Scrub free text of any known secret, serial, MAC or home address.
    pub fn scrub(&self, text: &str) -> String {
        self.scrub_text(text)
    }

    /// One message in either direction: direction, id and name, sequence
    /// number, length, time to the reply, and the decoded JSON. Secret
    /// values are replaced in place, wherever they sit; an undecodable
    /// payload is shown as hex with the secret's byte ranges hidden. The
    /// whole payload is checked, so a secret past the display cut is still
    /// caught.
    pub fn message(&self, m: &Message<'_>) {
        let reply = m
            .reply_ms
            .map(|ms| format!(", {ms} ms to reply"))
            .unwrap_or_default();
        let base = format!(
            "{} {} id {} ({}) seq {}, {} bytes{reply}",
            self.prefix(),
            m.direction,
            m.id,
            m.name,
            m.seq,
            m.payload.len()
        );
        match m.decoded {
            Some(value) => {
                // The whole line is built while the guard is held, because
                // `redact_json` reads the secrets. The write scrubs and would
                // lock the same mutex, so it happens only after the guard is
                // dropped.
                let line = {
                    let secrets = self.inner.secrets.lock().unwrap_or_else(|e| e.into_inner());
                    format!("{base}: {}", redact_json(value, &secrets))
                };
                self.write(LogLevel::Trace, &line);
            }
            None => {
                // Undecodable: hex of the shown range, with every secret's
                // byte range - found in the whole payload, in any of its
                // forms - replaced by a note. Only key-material bytes are
                // hidden; the bytes around them stay.
                let take = m.payload.len().min(512);
                let shown = {
                    let secrets = self.inner.secrets.lock().unwrap_or_else(|e| e.into_inner());
                    let mut shown = String::new();
                    let mut pos = 0;
                    for (start, end, repl) in secrets.hidden_ranges(m.payload) {
                        if start >= take {
                            break;
                        }
                        let end = end.min(take);
                        if start > pos {
                            shown.push_str(&hex::encode(&m.payload[pos..start]));
                        }
                        shown.push_str(&repl);
                        pos = end;
                    }
                    if pos < take {
                        shown.push_str(&hex::encode(&m.payload[pos..take]));
                    }
                    shown
                };
                self.write(
                    LogLevel::Trace,
                    &format!(
                        "{base}: undecodable, first {take} bytes hex: {shown} (total {take}/{} bytes)",
                        m.payload.len()
                    ),
                );
            }
        }
    }

    /// A repeated message (heartbeats, ticks): one line per 30 s window of
    /// its own kind. The counts of kinds that never reached their window
    /// are logged at the end of the attempt ([`flush_repeats`](Self::flush_repeats)).
    pub fn repeat(&self, kind: &'static str, detail: &str) {
        let due = {
            let mut repeats = self.inner.repeats.lock().unwrap_or_else(|e| e.into_inner());
            let entry = match repeats.entries.iter_mut().find(|e| e.kind == kind) {
                Some(entry) => entry,
                None => {
                    repeats.entries.push(RepeatEntry {
                        kind,
                        count: 0,
                        window_started: Instant::now(),
                    });
                    repeats.entries.last_mut().expect("just pushed")
                }
            };
            entry.count += 1;
            if entry.window_started.elapsed() >= HEARTBEAT_WINDOW {
                entry.window_started = Instant::now();
                Some(std::mem::take(&mut entry.count))
            } else {
                None
            }
        };
        if let Some(count) = due {
            self.write(
                LogLevel::Trace,
                &format!(
                    "{} {} x{} in the last {} s, latest: {}",
                    self.prefix(),
                    kind,
                    count,
                    HEARTBEAT_WINDOW.as_secs(),
                    detail
                ),
            );
        }
    }

    /// The counts of the repeated kinds that never reached their window,
    /// logged at the end of the attempt so nothing is lost silently.
    fn flush_repeats(&self) {
        let left: Vec<(&'static str, u64)> = {
            let mut repeats = self.inner.repeats.lock().unwrap_or_else(|e| e.into_inner());
            let left: Vec<_> = repeats
                .entries
                .iter()
                .filter(|e| e.count > 0)
                .map(|e| (e.kind, e.count))
                .collect();
            for entry in repeats.entries.iter_mut() {
                entry.count = 0;
            }
            left
        };
        for (kind, count) in left {
            self.write(
                LogLevel::Trace,
                &format!("{} {} x{} since the last line", self.prefix(), kind, count),
            );
        }
    }

    /// The unit description lines: name with serial masked, versions, product.
    pub fn unit_info(&self, name: &str, product: &str, firmware: &str, api: &str, serial: &str) {
        let pseudonym = self.serial_pseudonym(serial);
        self.write(
            LogLevel::Info,
            &format!(
                "{} unit: {name} (serial {pseudonym}), product {product}, firmware {firmware}, API {api}",
                self.prefix()
            ),
        );
    }

    /// Advertisement data and GATT services of the BLE link, once per attempt.
    pub fn advertisement(&self, services: &[String], characteristics: &[(String, String)]) {
        self.write(
            LogLevel::Trace,
            &format!(
                "{} advertisement services: {}; characteristics: {}",
                self.prefix(),
                services.join(", "),
                characteristics
                    .iter()
                    .map(|(uuid, props)| format!("{uuid} [{props}]"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        self.write(
            LogLevel::Trace,
            &format!(
                "{} ATT MTU: unknown (btleplug does not expose it); packets are written at the framing size",
                self.prefix()
            ),
        );
    }

    /// The final summary block: every planned step with OK / FAILED /
    /// NOT REACHED, its time, and the last error; steps that started outside
    /// the plan are listed too. The level follows [`AttemptOutcome`]: a clean
    /// end is Trace, anything else is Info, so a failed attempt is visible
    /// without Trace.
    pub fn summary(&self, outcome: &AttemptOutcome) {
        // The leftover repeat counts are logged first, at the end of the
        // attempt, so nothing is lost silently.
        self.flush_repeats();
        // The block is built under the guards; the write scrubs and must not
        // run under them.
        let block = self.summary_block(outcome);
        let level = self.summary_level(outcome);
        self.write(level, &block);
    }

    /// When the summary is visible at Info: the attempt failed, a planned
    /// step failed, or the session setup was never reached and the attempt
    /// did not end with the user stopping it. A clean end is Trace.
    fn summary_level(&self, outcome: &AttemptOutcome) -> LogLevel {
        if outcome.is_failure() {
            return LogLevel::Info;
        }
        let steps = self.inner.steps.lock().unwrap_or_else(|e| e.into_inner());
        let planned = self.inner.planned.lock().unwrap_or_else(|e| e.into_inner());
        let failed_planned = steps.iter().any(|s| {
            planned.contains(&s.name)
                && s.state
                    .as_ref()
                    .is_some_and(|(state, _)| matches!(state, StepState::Failed))
        });
        // The session setup of a LAN attempt: this trace belongs to that
        // driver, so the step is named here.
        let setup_unreached = steps.iter().any(|s| {
            s.name == "session setup"
                && s.state
                    .as_ref()
                    .is_some_and(|(state, _)| matches!(state, StepState::NotReached))
        });
        let user_stop = matches!(outcome, AttemptOutcome::Ended(_));
        if failed_planned || (setup_unreached && !user_stop) {
            LogLevel::Info
        } else {
            LogLevel::Trace
        }
    }

    fn summary_block(&self, outcome: &AttemptOutcome) -> String {
        let steps = self.inner.steps.lock().unwrap_or_else(|e| e.into_inner());
        let planned = self.inner.planned.lock().unwrap_or_else(|e| e.into_inner());
        let last_error = self
            .inner
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut lines: Vec<String> = Vec::new();
        // Every planned step, by its plan number, in plan order. A step
        // never started still carries its number, so the summary reads as
        // the plan it was.
        for (number, name) in planned.iter().enumerate() {
            match steps.iter().find(|s| &s.name == name) {
                Some(step) => lines.push(self.step_line(step)),
                None => lines.push(format!(
                    "  {}. {name:<28} NOT REACHED (never started)",
                    number + 1
                )),
            }
        }
        // Steps started outside the plan, in order.
        for step in steps.iter() {
            if !planned.contains(&step.name) {
                lines.push(self.step_line(step));
            }
        }
        let tail = match last_error.as_ref() {
            Some(err) if outcome.is_failure() => format!("last error: {err}"),
            Some(err) => format!("recovered: {err}"),
            None => "no error".to_string(),
        };
        let block = format!(
            "{} summary: {} ({} steps planned, {} recorded); {tail}",
            self.prefix(),
            outcome.text(),
            planned.len(),
            steps.len()
        );
        if lines.is_empty() {
            format!("{block}\n  no steps recorded")
        } else {
            format!("{block}\n{}", lines.join("\n"))
        }
    }

    fn step_line(&self, step: &StepRecord) -> String {
        let (state, detail) = step
            .state
            .clone()
            .unwrap_or((StepState::NotReached, String::new()));
        let mark = match state {
            StepState::Ok => "OK",
            StepState::Failed => "FAILED",
            StepState::Note => "NOTE",
            StepState::Skipped => "SKIPPED",
            StepState::NotReached => "NOT REACHED",
        };
        let time = match (step.start_ms, step.end_ms) {
            (start, Some(end)) => format!("{} ms (from {} ms)", end - start, start),
            _ => "-".to_string(),
        };
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!(" - {detail}")
        };
        format!(
            "  {}. {:<28} {mark:<10} {time}{detail}",
            step.number, step.name
        )
    }
}

/// Records how a [`TraceLog::step`] ended. Dropping it without a result marks
/// the step NOT REACHED. It holds a clone of the trace, so the attempt state
/// stays shared.
pub struct StepGuard {
    trace: TraceLog,
    number: usize,
    done: bool,
}

impl StepGuard {
    pub fn ok_with(mut self, detail: impl Into<String>) {
        self.done = true;
        let number = self.number;
        let detail = self.trace.scrub(&detail.into());
        self.trace.finish_step(number, StepState::Ok, detail);
    }

    pub fn fail(mut self, detail: impl Into<String>) {
        self.done = true;
        let number = self.number;
        let detail = self.trace.scrub(&detail.into());
        self.trace.finish_step(number, StepState::Failed, detail);
    }

    /// End the step with a plain note at Info: nothing went wrong, the step
    /// simply had nothing to do. Never the summary's last error.
    pub fn note(mut self, detail: impl Into<String>) {
        self.done = true;
        let number = self.number;
        let detail = self.trace.scrub(&detail.into());
        self.trace.finish_step(number, StepState::Note, detail);
    }

    /// End the step as skipped: it did not run, on purpose. The trace says
    /// SKIPPED, never OK, so no line of the attempt is a false statement.
    pub fn skip_with(mut self, detail: impl Into<String>) {
        self.done = true;
        let number = self.number;
        let detail = self.trace.scrub(&detail.into());
        self.trace.finish_step(number, StepState::Skipped, detail);
    }

    /// End an open step as failed; a step already ended stays as it is.
    pub fn fail_if_open(&mut self, detail: impl Into<String>) {
        if !self.done {
            self.done = true;
            let number = self.number;
            let detail = self.trace.scrub(&detail.into());
            self.trace.finish_step(number, StepState::Failed, detail);
        }
    }
}

impl Drop for StepGuard {
    fn drop(&mut self) {
        if !self.done {
            let number = self.number;
            self.trace
                .finish_step(number, StepState::NotReached, String::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file_logger(tag: &str) -> (AppLogger, std::path::PathBuf, crate::testdirs::TempDirGuard) {
        let guard = crate::testdirs::TempDirGuard::new(&format!("trace-{tag}"));
        let path = guard.path().join("appLog.log");
        let logger = AppLogger::new_with_rotation(path.clone(), true, false);
        logger.set_level(LogLevel::Trace);
        (logger, path, guard)
    }

    /// The file thread writes asynchronously: flush before reading.
    fn read(logger: &AppLogger, path: &std::path::Path) -> String {
        logger.flush_now();
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// The scan, connect and status lines of the BLE drivers print the
    /// advertised name `MLM2-<serial>`: through the mask the log never shows
    /// the serial (2026-12-27 log).
    #[test]
    fn the_ble_name_lines_never_show_the_serial() {
        let name = "MLM2-M2P1A2B3C4D";
        for line in [
            format!(
                "Native BLE: Found device: {} (Strong)",
                mask_serial_names(name)
            ),
            format!("CONNECTING: {}", mask_serial_names(name)),
            format!("Native BLE: Connecting to {}", mask_serial_names(name)),
        ] {
            assert!(!line.contains("M2P1A2B3C4D"), "{line}");
            assert!(line.contains("MLM2-"), "{line}");
        }
    }

    /// The BLE drivers must route every advertised name through the mask.
    #[test]
    fn the_ble_drivers_mask_names_in_their_lines() {
        for (file, text) in [
            (
                "native_ble/handshake.rs",
                include_str!("../mlm2pro/native_ble/handshake.rs"),
            ),
            ("bluetooth.rs", include_str!("../mlm2pro/bluetooth.rs")),
            (
                "native_ble/handover.rs",
                include_str!("../mlm2pro/native_ble/handover.rs"),
            ),
        ] {
            for bad in [
                "serial {s}",
                "(serial {serial})",
                "for {serial}",
                "device: {name}",
                "CONNECTING: {name}",
                "CONNECTING: {display_name}",
                "Connecting to {display_name}",
                "connect to {name}",
                "for {display_name}",
            ] {
                assert!(!text.contains(bad), "{file}: unmasked `{bad}`");
            }
        }
    }

    #[test]
    fn home_addresses_keep_their_last_number_only() {
        let home: IpAddr = "192.168.1.42".parse().unwrap();
        assert_eq!(loggable_ip(&home), "*.*.*.42");
        let unit: IpAddr = "192.168.36.15".parse().unwrap();
        assert_eq!(loggable_ip(&unit), "192.168.36.15");
        let ap: IpAddr = "192.168.35.1".parse().unwrap();
        assert_eq!(loggable_ip(&ap), "192.168.35.1");
        let other: IpAddr = "10.0.0.7".parse().unwrap();
        assert_eq!(loggable_ip(&other), "*.*.*.7");
    }

    #[test]
    fn pseudonyms_are_stable_short_and_salted() {
        // Stable within the run, so lines of one unit match.
        assert_eq!(pseudonym("M2X12345678"), pseudonym("M2X12345678"));
        assert_ne!(pseudonym("M2X12345678"), pseudonym("M2X12345679"));
        assert_eq!(pseudonym("x").len(), 8);
        // The salt is per process: the same value hashes through it, and the
        // function never reveals it.
        assert!(!pseudonym("M2X12345678").contains("M2X"));
    }

    #[test]
    fn serial_like_names_are_masked_structurally() {
        // Everything after MLM2- becomes the pseudonym, any case, before the
        // serial is even known.
        let masked = mask_serial_names("unit MLM2-M2X00E2ETEST01 joined");
        assert!(!masked.contains("M2X00E2ETEST01"), "{masked}");
        assert!(!masked.contains("00E2ETEST01"), "{masked}");
        assert!(masked.starts_with("unit MLM2-"), "{masked}");
        assert!(masked.contains(&pseudonym("M2X00E2ETEST01")), "{masked}");
        // The underscore spelling too.
        let masked = mask_serial_names("mlm2_m2x00e2etest01");
        assert!(!masked.contains("00e2etest01"), "{masked}");
        // A standalone M2X / M2P run of four or more alphanumerics.
        let masked = mask_serial_names("m2x00e2etest01 and M2P12345678");
        assert!(!masked.contains("00e2etest01"), "{masked}");
        assert!(!masked.contains("12345678"), "{masked}");
        // Short runs and ordinary words stay.
        assert_eq!(mask_serial_names("M2X12"), "M2X12");
        assert_eq!(mask_serial_names("MLM2PRO and 3.1.0"), "MLM2PRO and 3.1.0");
        // The mask is stable, so the same name always gets the same word.
        assert_eq!(
            mask_serial_names("MLM2-ABC12345"),
            mask_serial_names("MLM2-ABC12345")
        );
    }

    #[test]
    fn secrets_are_caught_in_plain_hex_and_base64_forms() {
        let mut secrets = Secrets::new();
        secrets.add("SuperSecret123", "wifi password");
        let plain = "SuperSecret123";
        let hexed = hex::encode(plain.as_bytes());
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(plain.as_bytes());
        for text in [plain, &hexed, &hexed.to_uppercase(), &b64] {
            assert!(!secrets.hidden_ranges(text.as_bytes()).is_empty(), "{text}");
            assert!(!secrets.scrub(text).contains(plain), "{text}");
        }
        assert!(secrets.hidden_ranges(b"nothing here").is_empty());
    }

    #[test]
    fn a_secret_stored_as_hex_or_base64_text_is_caught_as_its_bytes() {
        use base64::Engine as _;
        // A comm key stored as base64 text: the raw 32 bytes on the wire show
        // up in hex dumps, so the hex of the decoded bytes must match too.
        let key_bytes: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
        let as_b64 = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let mut secrets = Secrets::new();
        secrets.add(&as_b64, "comm seed");
        assert!(!secrets
            .hidden_ranges(hex::encode(key_bytes).as_bytes())
            .is_empty());
        assert!(!secrets
            .hidden_ranges(hex::encode(key_bytes).to_uppercase().as_bytes())
            .is_empty());
        // And the other way: a secret stored as hex text, on the wire as b64.
        let mut secrets = Secrets::new();
        secrets.add(&hex::encode(key_bytes), "session key");
        let b64 = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        assert!(!secrets.hidden_ranges(b64.as_bytes()).is_empty());
    }

    #[test]
    fn hex_and_serial_matching_ignores_case() {
        let mut secrets = Secrets::new();
        secrets.add("AaBbCcDd1234", "wifi password");
        let lower = "aabbccdd1234".to_string();
        assert!(
            !secrets.hidden_ranges(lower.as_bytes()).is_empty(),
            "hex case"
        );
        let mut with_serial = Secrets::new();
        with_serial.serial("M2X00E2ETEST01");
        assert!(
            !with_serial
                .hidden_ranges(b"unit m2x00e2etest01 here")
                .is_empty(),
            "serial case"
        );
        assert!(!with_serial
            .scrub("unit M2X00E2ETEST01 here")
            .contains("M2X00E2ETEST01"));
    }

    /// The 2026-12-27 log showed the real incident token in the raw RX
    /// FileReady line while the step line showed a pseudonym. Both lines go
    /// through the one funnel and carry the same pseudonym.
    #[test]
    fn the_file_ready_token_has_one_pseudonym_in_the_rx_and_step_lines() {
        let (logger, path, _guard) = file_logger("filetoken");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        let file = "/userdata/incident/23122026_062519/MLM2_2c853156_23122026_062519_sentry.zip";
        let value = serde_json::json!({"Data":{"Data":{},"DeviceFilePath":file,
            "FileType":4,"ShotNumber":0,"evtID":9055},"DeviceID":0,"EventID":9055});
        let payload = serde_json::to_vec(&value).unwrap();
        trace.message(&Message {
            direction: "RX",
            id: 9055,
            name: "APIEvent::FileReady",
            seq: 0,
            payload: &payload,
            decoded: Some(&value),
            reply_ms: None,
        });
        trace.with_tag(TAG_FILE).log(
            LogLevel::Trace,
            &format!("step 11: OK ({file} (unknown type))"),
        );
        let text = read(&logger, &path);
        assert!(!text.contains("2c853156"), "the token leaked: {text}");
        let pseudo = pseudonym("2c853156");
        assert_eq!(text.matches(&pseudo).count(), 2, "{text}");
    }

    #[test]
    fn a_long_payload_is_checked_before_the_display_cut() {
        let (logger, path, _guard) = file_logger("cut");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        let secret = "TopSecretSeed0000";
        trace.add_secret(secret, "comm seed");
        // 617 undecodable bytes, the secret entirely past the 512-byte
        // display cut: the whole payload is checked before any cut, and the
        // shown range is hex with secret ranges hidden in place.
        let mut payload = vec![0u8; 520];
        payload.extend_from_slice(secret.as_bytes());
        payload.extend_from_slice(&[0u8; 80]);
        trace.message(&Message {
            direction: "RX",
            id: 999,
            name: "Oddity",
            seq: 0,
            payload: &payload,
            decoded: None,
            reply_ms: None,
        });
        let text = read(&logger, &path);
        assert!(!text.contains(secret), "the secret leaked: {text}");
        assert!(
            !text.contains(&hex::encode(secret)),
            "the hex form leaked: {text}"
        );
        // The bytes around the cut are still shown; nothing is hidden whole.
        assert!(text.contains("first 512 bytes hex"), "{text}");
        assert!(text.contains("total 512/617 bytes"), "{text}");
        assert!(!text.contains("not shown"), "{text}");
    }

    #[test]
    fn undecodable_hex_shows_the_bytes_around_a_hidden_secret() {
        let (logger, path, _guard) = file_logger("hexrange");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        let secret = "TopSecretSeed0000";
        trace.add_secret(secret, "comm seed");
        // The secret's raw bytes inside an otherwise binary payload, within
        // the display cut: only the secret's byte range is hidden.
        let mut payload = vec![0xAAu8; 8];
        payload.extend_from_slice(secret.as_bytes());
        payload.extend_from_slice(&[0xBBu8; 8]);
        trace.message(&Message {
            direction: "RX",
            id: 999,
            name: "Oddity",
            seq: 0,
            payload: &payload,
            decoded: None,
            reply_ms: None,
        });
        let text = read(&logger, &path);
        assert!(!text.contains(secret), "the secret leaked: {text}");
        assert!(
            !text.contains(&hex::encode(secret)),
            "the hex form leaked: {text}"
        );
        // The bytes around the secret are still shown, as hex.
        assert!(text.contains(&"aa".repeat(8)), "{text}");
        assert!(text.contains(&"bb".repeat(8)), "{text}");
        assert!(text.contains("<comm seed hidden, 17 bytes>"), "{text}");
    }

    #[test]
    fn json_redaction_hides_secret_keys_and_secret_values_in_place() {
        let mut secrets = Secrets::new();
        secrets.add("hunter2hunter2", "wifi password");
        let value = json!({
            "SSID": "HomeNet",
            "Password": "hunter2hunter2",
            "Note": "key hunter2hunter2 here",
            "Blob": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "Count": 3,
        });
        let redacted = redact_json(&value, &secrets).to_string();
        // The secret key's value is hidden by its name...
        assert!(!redacted.contains("HomeNet"), "{redacted}");
        // ...and the secret value is replaced in place, in any string.
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(
            redacted.contains("<wifi password hidden, 14 bytes>"),
            "{redacted}"
        );
        assert!(redacted.contains("key "), "{redacted}");
        assert!(redacted.contains(" here"), "{redacted}");
        // A long blob that is no known secret is shown: only key material
        // bytes are hidden.
        assert!(redacted.contains("aaaa"), "{redacted}");
        assert!(redacted.contains("Count"), "{redacted}");
        assert!(redacted.contains("Note"), "{redacted}");
    }

    #[test]
    fn a_device_id_is_shown_but_a_serial_is_not() {
        let mut secrets = Secrets::new();
        secrets.serial("M2X000111222333");
        let value = json!({"DeviceID": "DEV-42", "SerialNo": "M2X000111222333", "Note": "unit M2X000111222333"});
        let redacted = redact_json(&value, &secrets).to_string();
        // The DeviceID is not key material: it is shown.
        assert!(redacted.contains("DEV-42"), "{redacted}");
        // The serial key's value is hidden by name...
        assert!(!redacted.contains("M2X000111222333"), "{redacted}");
        // ...and a serial inside a free string becomes its pseudonym.
        let name = secrets.serial("M2X000111222333");
        let scrubbed = secrets.scrub("unit M2X000111222333");
        assert!(!scrubbed.contains("M2X000111222333"), "{scrubbed}");
        assert!(scrubbed.contains(&name), "{scrubbed}");
    }

    #[test]
    fn every_line_carries_the_prefix() {
        let (logger, path, _guard) = file_logger("prefix");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 7, "test");
        trace.note("bare note");
        trace.error("step", "bare error", None, "next");
        trace.message(&Message {
            direction: "TX",
            id: 1,
            name: "X",
            seq: 1,
            payload: b"{}",
            decoded: Some(&json!({})),
            reply_ms: None,
        });
        let text = read(&logger, &path);
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 3, "{text}");
        for line in &lines {
            // Every line carries the tag, attempt and time exactly once.
            assert!(
                line.contains("XPRO-LAN [attempt 7 +"),
                "a line lost its prefix: {line}"
            );
            assert_eq!(line.matches("[attempt 7").count(), 1, "doubled: {line}");
        }
        assert!(text.contains("bare note"), "{text}");
        assert!(text.contains("step: bare error"), "{text}");
    }

    #[test]
    fn a_secret_inside_a_string_is_replaced_in_place() {
        let (logger, path, _guard) = file_logger("inline");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        let secret = "TopSecretSeed0000";
        trace.add_secret(secret, "comm seed");
        // A decoded message whose string carries a secret inside a longer
        // value: the rest of the message stays readable.
        let value = json!({
            "Note": format!("prefix {secret} suffix"),
            "Path": "/userdata/a.mp4",
        });
        let payload = serde_json::to_vec(&value).unwrap();
        trace.message(&Message {
            direction: "RX",
            id: 1,
            name: "X",
            seq: 1,
            payload: &payload,
            decoded: Some(&value),
            reply_ms: None,
        });
        let text = read(&logger, &path);
        assert!(!text.contains(secret), "the secret leaked: {text}");
        assert!(text.contains("<comm seed hidden, 17 bytes>"), "{text}");
        assert!(text.contains("prefix"), "{text}");
        assert!(text.contains("suffix"), "{text}");
        assert!(text.contains("/userdata/a.mp4"), "{text}");
        // The whole message is not hidden: its other fields are all there.
        assert!(!text.contains("not shown"), "{text}");
    }

    #[test]
    fn ipv6_addresses_are_masked_like_home_ones() {
        // A home address keeps its last group only.
        let masked = mask_addresses("peer 2001:db8:abcd:0012:0000:0000:0000:7334 here");
        assert!(!masked.contains("2001:db8"), "{masked}");
        assert!(masked.contains("7334"), "{masked}");
        // Loopback and link-local stay, like their IPv4 counterparts.
        assert_eq!(mask_addresses("at ::1 now"), "at ::1 now");
        assert!(mask_addresses("fe80::a1:2b3c").contains("fe80::a1:2b3c"));
        // Times and versions are not addresses.
        assert_eq!(
            mask_addresses("at 12:30:45 fw 3.1.0"),
            "at 12:30:45 fw 3.1.0"
        );
        // MACs still work.
        assert!(mask_addresses("84:2F:57:AB:CD:EF").contains("<mac hidden>"));
    }

    #[test]
    fn a_skipped_step_reads_skipped_not_ok() {
        let (logger, path, _guard) = file_logger("skipped");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.plan_steps(&["port probe", "session setup"]);
        trace.step("port probe").skip_with("the offline tests");
        trace.step("session setup").ok_with("armed");
        trace.summary(&AttemptOutcome::Ended("disconnected".into()));
        let text = read(&logger, &path);
        // The step that did not run says SKIPPED, never OK.
        assert!(text.contains("SKIPPED"), "{text}");
        assert!(!text.contains("OK (skipped"), "{text}");
        // A skipped step is no failure: the summary stays at Trace.
        let summary_line = text
            .lines()
            .find(|l| l.contains("summary:"))
            .expect("a summary");
        assert!(summary_line.contains("[TRACE]"), "{summary_line}");
    }

    #[test]
    fn a_failed_planned_step_puts_the_summary_at_info() {
        let (logger, path, _guard) = file_logger("suminfo");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.plan_steps(&["port probe", "session setup", "teardown"]);
        trace.step("port probe").ok_with("answered");
        trace
            .step("session setup")
            .fail("the unit never became armed");
        // The attempt ends with the user stopping it - the summary would be
        // Trace, but a planned step failed, so it is visible at Info.
        trace.summary(&AttemptOutcome::Ended("disconnected".into()));
        let text = read(&logger, &path);
        let summary_line = text
            .lines()
            .find(|l| l.contains("summary:"))
            .expect("a summary");
        assert!(summary_line.contains("[INFO]"), "{summary_line}");
    }

    /// A step that ends with a note is no failure: the line is an Info note,
    /// the summary carries no last error and stays at Trace.
    #[test]
    fn a_noted_step_is_an_info_note_and_never_an_error() {
        let (logger, path, _guard) = file_logger("note");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.plan_steps(&["port probe", "session setup", "teardown"]);
        trace.step("port probe").ok_with("answered");
        trace
            .step("session setup")
            .note("not armed: no ARM requested");
        trace.step("teardown").ok_with("POPOPO sent");
        trace.summary(&AttemptOutcome::Ended("disconnected".into()));
        let text = read(&logger, &path);
        // The note is an Info line, never an ERROR FAILED line.
        let note_line = text
            .lines()
            .find(|l| l.contains("not armed: no ARM requested"))
            .expect("the note line");
        assert!(note_line.contains("[INFO]"), "{note_line}");
        assert!(note_line.contains("step 2/3"), "{note_line}");
        assert!(!text.contains("FAILED"), "{text}");
        assert!(!text.contains("[ERROR]"), "{text}");
        // The summary carries no last error and stays at Trace.
        assert!(text.contains("no error"), "{text}");
        assert!(text.contains("NOTE"), "{text}");
        let summary_line = text
            .lines()
            .find(|l| l.contains("summary:"))
            .expect("a summary");
        assert!(summary_line.contains("[TRACE]"), "{summary_line}");
    }

    #[test]
    fn a_user_stop_before_the_session_setup_keeps_the_summary_at_trace() {
        let (logger, path, _guard) = file_logger("sumsetup");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.plan_steps(&["port probe", "session setup", "teardown"]);
        trace.step("port probe").ok_with("answered");
        // The user stops before the session: the setup was never reached,
        // and that is no failure - the summary stays at Trace.
        trace.summary(&AttemptOutcome::Ended("user stopped".into()));
        let text = read(&logger, &path);
        assert!(text.contains("NOT REACHED"), "{text}");
        let summary_line = text
            .lines()
            .find(|l| l.contains("summary:"))
            .expect("a summary");
        assert!(summary_line.contains("[TRACE]"), "{summary_line}");
    }

    #[test]
    fn repeat_counters_are_per_kind_and_leftovers_reach_the_summary() {
        let (logger, path, _guard) = file_logger("repeats");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.repeat("heartbeat", "");
        trace.repeat("heartbeat", "");
        // A second kind interleaved: its counter is kept on its own.
        trace.repeat("device params", "");
        trace.repeat("device params", "");
        trace.repeat("device params", "");
        trace.summary(&AttemptOutcome::Ended("done".into()));
        let text = read(&logger, &path);
        // Both kinds' leftovers are logged at the end of the attempt.
        assert!(text.contains("heartbeat x2"), "{text}");
        assert!(text.contains("device params x3"), "{text}");
    }

    #[test]
    fn short_wifi_names_are_hidden_as_whole_words() {
        let mut secrets = Secrets::new();
        secrets.add("Q1!", "wifi name");
        let scrubbed = secrets.scrub("joined Q1! now, and Q1!x stays");
        // The standalone occurrence is hidden; inside a longer word it stays.
        assert!(scrubbed.contains("<wifi name hidden>"), "{scrubbed}");
        assert!(!scrubbed.contains("joined Q1!"), "{scrubbed}");
        assert!(scrubbed.contains("Q1!x"), "{scrubbed}");
    }

    #[test]
    fn serials_become_pseudonyms_in_scrubbing() {
        let mut secrets = Secrets::new();
        let name = secrets.serial("M2X000111222333");
        assert_eq!(name.len(), 8);
        let text = "unit M2X000111222333 joined".to_string();
        let scrubbed = secrets.scrub(&text);
        assert!(!scrubbed.contains("M2X000111222333"), "{scrubbed}");
        assert!(scrubbed.contains(&name), "{scrubbed}");
    }

    #[test]
    fn addresses_and_macs_are_masked_in_every_line() {
        // Address and MAC masking lives in the scrub every line passes
        // through, so the check goes through the funnel itself.
        let (logger, path, _guard) = file_logger("addr");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.write(LogLevel::Error, "the unit sits at 192.0.2.77 on the LAN");
        trace.write(LogLevel::Error, "the link is 192.168.36.15 to 192.168.36.1");
        trace.write(LogLevel::Error, "hotspot 192.168.35.1");
        trace.write(LogLevel::Error, "ble 84:2F:57:AB:CD:EF seen");
        trace.write(LogLevel::Error, "fw 3.1.0 api v3.1");
        trace.write(LogLevel::Error, "deadbeefdead");
        let text = read(&logger, &path);
        assert!(!text.contains("192.0.2"), "{text}");
        assert!(text.contains(".77"), "{text}");
        assert!(text.contains("192.168.36.15"), "{text}");
        assert!(text.contains("192.168.35.1"), "{text}");
        assert!(!text.contains("84:2F"), "{text}");
        assert!(text.contains("<mac hidden>"), "{text}");
        // Versions stay.
        assert!(text.contains("fw 3.1.0 api v3.1"), "{text}");
        // A longer hash-like run is not a MAC.
        assert!(text.contains("deadbeefdead"), "{text}");
    }

    #[test]
    fn every_line_passes_the_scrub() {
        let (logger, path, _guard) = file_logger("funnel");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        let secret = "TopSecretSeed0000";
        trace.add_secret(secret, "comm seed");
        // The header's unit name carries the serial; the error and the summary
        // carry the secret; all must arrive scrubbed.
        trace.attempt_header("MLM2-M2X00E2ETEST01", "(test)");
        trace.error("step", &format!("refused with {secret}"), Some(2), "retry");
        trace.summary(&AttemptOutcome::Lost(format!("gave up on {secret}")));
        let text = read(&logger, &path);
        assert!(!text.contains(secret), "a line leaked the secret: {text}");
        assert!(
            !text.contains("M2X00E2ETEST01"),
            "a line leaked the serial: {text}"
        );
        assert!(
            !text.contains("00E2ETEST01"),
            "a line leaked the name: {text}"
        );
    }

    #[test]
    fn the_summary_lists_planned_steps_and_chooses_the_level_by_outcome() {
        let (logger, path, _guard) = file_logger("summary");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.plan_steps(&[
            "port probe",
            "CurveZMQ handshake",
            "authentication",
            "teardown",
        ]);
        trace.step("port probe").ok_with("all answered");
        // The handshake and authentication never start.
        trace.summary(&AttemptOutcome::Failed("the seed probe failed".into()));
        let text = read(&logger, &path);
        // A failed attempt is visible at Info.
        assert!(text.contains("[INFO]"), "{text}");
        assert!(
            text.contains("summary: failed: the seed probe failed"),
            "{text}"
        );
        assert!(text.contains("CurveZMQ handshake"), "{text}");
        assert!(text.contains("NOT REACHED (never started)"), "{text}");
        // The NOT REACHED steps carry their plan number, never "?.".
        assert!(text.contains("2. CurveZMQ handshake"), "{text}");
        assert!(text.contains("3. authentication"), "{text}");
        assert!(!text.contains("?."), "{text}");
        // A clean end is Trace.
        let trace2 = TraceLog::new(logger.clone(), TAG_LAN, 2, "test");
        trace2.plan_steps(&["port probe"]);
        trace2.summary(&AttemptOutcome::Ended("disconnected".into()));
        let text = read(&logger, &path);
        assert!(text.contains("summary: ended: disconnected"), "{text}");
        assert!(text.contains("[TRACE] XPRO-LAN [attempt 2"), "{text}");
    }

    #[test]
    fn recovered_error_is_not_reported_as_last_error_on_successful_end() {
        let (logger, path, _guard) = file_logger("summary-recovered");
        let trace = TraceLog::new(logger.clone(), TAG_LAN, 1, "test");
        trace.error("authentication", "refused once", Some(4), "retrying");
        trace.summary(&AttemptOutcome::Ended("disconnected".into()));
        let text = read(&logger, &path);
        assert!(
            text.contains("recovered: authentication: refused once"),
            "{text}"
        );
        assert!(!text.contains("last error:"), "{text}");

        let trace2 = TraceLog::new(logger.clone(), TAG_LAN, 2, "test");
        trace2.error("authentication", "refused", Some(4), "giving up");
        trace2.summary(&AttemptOutcome::Lost("auth failed".into()));
        let text = read(&logger, &path);
        assert!(
            text.contains("last error: authentication: refused"),
            "{text}"
        );
    }
}
