//! Direct Connect (MLM2PRO AP hotspot) on the OS side: joining the access
//! point the unit runs itself, and making sure this computer really holds a
//! `192.168.35.x` address before the app dials [`DIRECT_AP_GATEWAY`].
//!
//! Everything that has to be tested is a pure function over strings; running
//! the platform command around it is the only side effect. The hotspot phrase
//! is never logged and never written to `Settings.json`.
//!
//! Joining takes a Wi-Fi adapter away from the user's own network, so
//! [`join_hotspot`] notes what it changes in a [`HotspotUndo`] before changing
//! it, and [`leave_hotspot`] puts it back.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The MLM2PRO's own address while it runs its access point.
pub(crate) const DIRECT_AP_GATEWAY: &str = "192.168.35.1";

/// First three octets of every address the unit hands out.
pub(crate) const DIRECT_AP_PREFIX: &str = "192.168.35.";

/// Bound on one OS command.
const CMD_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound on `nmcli`'s own wait for an activation, below [`JOIN_CMD_TIMEOUT`].
#[cfg(target_os = "linux")]
const NMCLI_JOIN_WAIT_SECS: &str = "25";

/// Bound on the command that joins the hotspot. `nmcli` and `networksetup`
/// only return once the association is done or failed.
#[cfg(not(windows))]
const JOIN_CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// How often every adapter is tried. The unit needs a moment to show up in the
/// scan results after it brought its access point up.
const JOIN_ROUNDS: usize = 3;

/// Pause before the adapters are tried again.
const JOIN_RETRY_PAUSE: Duration = Duration::from_secs(4);

/// How long one accepted join may take to produce a `192.168.35.x` address.
/// `netsh` returns before the association even starts.
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(12);

/// How often the local address list is re-read while waiting.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Whether `ip` is an IPv4 address on the MLM2PRO's own `192.168.35.0/24`.
pub(crate) fn is_direct_ap_address(ip: &str) -> bool {
    ip.trim().parse::<Ipv4Addr>().is_ok_and(|addr| {
        addr.octets()[0] == 192 && addr.octets()[1] == 168 && addr.octets()[2] == 35
    })
}

/// Whether `ip` can be this computer's address on the hotspot: the gateway is
/// the unit itself, and `.0`/`.255` are no host addresses.
fn is_direct_ap_client(ip: &str) -> bool {
    ip.parse::<Ipv4Addr>()
        .is_ok_and(|addr| !matches!(addr.octets()[3], 0 | 1 | 255))
        && is_direct_ap_address(ip)
}

/// First address in `text` that a hotspot client can have, or `None`.
///
/// Scans character by character so it works on `ip -4 addr`, `ipconfig`
/// (`192.168.35.100(Preferred)`) and `ifconfig` (`inet 192.168.35.100 netmask`)
/// output alike, and rejects longer octets such as `192.168.350.1`.
pub(crate) fn find_direct_ap_address(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let prefix = DIRECT_AP_PREFIX.as_bytes();
    let mut start = 0;
    while let Some(found) = find_slice(bytes, prefix, start) {
        let mut end = found + prefix.len();
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
            end += 1;
        }
        let candidate = &text[found..end];
        if is_direct_ap_client(candidate) {
            return Some(candidate.to_string());
        }
        start = found + 1;
    }
    None
}

/// Index of the next occurrence of `needle` in `haystack` at or after `from`.
fn find_slice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from >= haystack.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// Escape `text` for use as XML character data in a `netsh wlan` profile.
///
/// Besides the five predefined entities this drops the control characters XML
/// 1.0 forbids, which a Wi-Fi phrase may legally contain as raw bytes.
pub(crate) fn escape_xml_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => {}
            _ => out.push(ch),
        }
    }
    out
}

/// A minimal WPA2-PSK (or open) Windows wireless profile for `ssid`.
///
/// `netsh wlan add profile` copies it into the user's profile store, so the
/// temporary file is only needed for the duration of that one command.
///
/// `connectionMode` is `manual`: the default, `auto`, would make Windows leave
/// the home network for the hotspot whenever the unit is on. `nonBroadcast`
/// makes Windows probe for the network instead of relying on its last scan,
/// which can be older than the access point.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn build_wlan_profile_xml(ssid: &str, phrase: &str) -> String {
    let security = if phrase.is_empty() {
        "      <authEncryption>\n\
         \x20       <authentication>open</authentication>\n\
         \x20       <encryption>none</encryption>\n\
         \x20       <useOneX>false</useOneX>\n\
         \x20     </authEncryption>\n"
            .to_string()
    } else {
        // 64 hex digits are the key itself, not a passphrase.
        let raw_hex = phrase.len() == 64 && phrase.bytes().all(|b| b.is_ascii_hexdigit());
        let key_type = if raw_hex { "networkKey" } else { "passPhrase" };
        format!(
            "      <authEncryption>\n\
             \x20       <authentication>WPA2PSK</authentication>\n\
             \x20       <encryption>AES</encryption>\n\
             \x20       <useOneX>false</useOneX>\n\
             \x20     </authEncryption>\n\
             \x20     <sharedKey>\n\
             \x20       <keyType>{key_type}</keyType>\n\
             \x20       <protected>false</protected>\n\
             \x20       <keyMaterial>{}</keyMaterial>\n\
             \x20     </sharedKey>\n",
            escape_xml_text(phrase)
        )
    };
    format!(
        "<?xml version=\"1.0\"?>\n\
         <WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\n\
         \x20 <name>{name}</name>\n\
         \x20 <SSIDConfig>\n\
         \x20   <SSID>\n\
         \x20     <name>{name}</name>\n\
         \x20   </SSID>\n\
         \x20   <nonBroadcast>true</nonBroadcast>\n\
         \x20 </SSIDConfig>\n\
         \x20 <connectionType>ESS</connectionType>\n\
         \x20 <connectionMode>manual</connectionMode>\n\
         \x20 <MSM>\n\
         \x20  <security>\n\
         {security}\
         \x20  </security>\n\
         \x20 </MSM>\n\
         </WLANProfile>\n",
        name = escape_xml_text(ssid)
    )
}

/// A `netsh wlan add profile` file that deletes itself, whatever the caller
/// does with it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct TempWlanProfile(PathBuf);

/// Distinguishes two profiles created in the same process.
static TEMP_PROFILE_SEQ: AtomicUsize = AtomicUsize::new(0);

#[cfg_attr(not(windows), allow(dead_code))]
impl TempWlanProfile {
    pub(crate) fn create(ssid: &str, phrase: &str) -> std::io::Result<Self> {
        let seq = TEMP_PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("mlm2pro-hotspot-{}-{seq}.xml", std::process::id()));
        // Owned before it is written, so a half-written file is deleted too.
        let profile = Self(path);
        std::fs::write(&profile.0, build_wlan_profile_xml(ssid, phrase))?;
        Ok(profile)
    }

    /// `filename=<path>` argument for `netsh wlan add profile`.
    pub(crate) fn arg(&self) -> String {
        format!("filename={}", self.0.display())
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Drop for TempWlanProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Value of the `key` field on the first `key: value` line of `output`; the
/// separator is the first colon, so a value may itself contain one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_field(output: &str, key: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (found, value) = line.split_once(':')?;
        found
            .trim()
            .eq_ignore_ascii_case(key)
            .then(|| value.trim().to_string())
    })
}

/// One Wi-Fi adapter of this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WifiAdapter {
    /// Name for the platform's tool; empty if it could not be determined, which
    /// leaves the choice to the tool.
    name: String,
    /// The network it is connected to.
    ssid: Option<String>,
    /// What brings that network back: a Windows profile name, a NetworkManager
    /// connection UUID, or an SSID on macOS.
    connection: Option<String>,
}

/// Adapters in `netsh wlan show interfaces`.
///
/// The output is localized, so this only relies on what is not: `GUID` and
/// `SSID` are the same everywhere and the adapter's name is the first field of
/// its block.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_netsh_interfaces(output: &str) -> Vec<WifiAdapter> {
    let normalized = output.replace("\r\n", "\n");
    let mut adapters = Vec::new();
    let mut block: Vec<(&str, &str)> = Vec::new();
    for line in normalized.lines().chain([""]) {
        if let Some((key, value)) = line.split_once(':') {
            block.push((key.trim(), value.trim()));
            continue;
        }
        if !line.trim().is_empty() {
            continue;
        }
        let fields = std::mem::take(&mut block);
        let Some(name) = fields
            .iter()
            .any(|(key, _)| *key == "GUID")
            .then(|| fields.iter().find(|(_, value)| !value.is_empty()))
            .flatten()
        else {
            continue;
        };
        let find = |matches: &dyn Fn(&str) -> bool| {
            let field = fields
                .iter()
                .find(|(key, value)| matches(key) && !value.is_empty());
            field.map(|(_, value)| value.to_string())
        };
        let ssid = find(&|key| key == "SSID");
        // "Profile", "Profil", "Profilo", "Profiel", "Perfil"; usually the SSID.
        let profile = find(&|key| {
            let key = key.to_lowercase();
            key.starts_with("prof") || key.starts_with("perfil")
        });
        adapters.push(WifiAdapter {
            // netsh writes the OEM code page: a name it garbled is no use.
            name: Some(name.1)
                .filter(|n| !n.contains('\u{fffd}'))
                .unwrap_or_default()
                .to_string(),
            connection: ssid.as_ref().and(profile.or_else(|| ssid.clone())),
            ssid,
        });
    }
    adapters
}

/// Split one `nmcli -t` record, honouring its `\:` and `\\` escapes.
fn split_nmcli_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in line.chars() {
        match ch {
            '\\' if !escaped => escaped = true,
            _ if escaped => {
                current.push(ch);
                escaped = false;
            }
            ':' if !escaped => out.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    out.push(current);
    out
}

/// Usable Wi-Fi adapters, from `nmcli -t -f DEVICE,TYPE,STATE,CON-UUID dev
/// status` and `nmcli -t -f ACTIVE,SSID,DEVICE dev wifi list`.
///
/// The SSID comes from the second one, because a connection need not be named
/// after its network.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_nmcli_adapters(devices: &str, networks: &str) -> Vec<WifiAdapter> {
    let networks: Vec<Vec<String>> = networks.lines().map(split_nmcli_fields).collect();
    let ssid_of = |device: &str| {
        let active = networks
            .iter()
            .find(|n| n.len() >= 3 && n[0] == "yes" && n[2] == device);
        active.map(|n| n[1].clone()).filter(|ssid| !ssid.is_empty())
    };
    devices
        .lines()
        .map(split_nmcli_fields)
        .filter(|d| d.len() >= 3 && d[1] == "wifi")
        // The radio is off, or NetworkManager may not use the adapter.
        .filter(|d| !matches!(d[2].as_str(), "unavailable" | "unmanaged"))
        .map(|d| WifiAdapter {
            ssid: ssid_of(&d[0]),
            connection: d.get(3).filter(|uuid| !uuid.is_empty()).cloned(),
            name: d[0].clone(),
        })
        .collect()
}

/// Order to try the adapters in: one without a network first, so that a second
/// adapter leaves the home network, and the internet, alone.
fn by_preference(mut adapters: Vec<WifiAdapter>) -> Vec<WifiAdapter> {
    adapters.sort_by_key(|a| a.connection.is_some() || a.ssid.is_some());
    if adapters.is_empty() {
        // The list is not always available (Windows 11 wants the location
        // permission for it): let the tool choose.
        adapters.push(WifiAdapter::default());
    }
    adapters
}

/// BSD name of the Wi-Fi hardware port, per
/// `networksetup -listallhardwareports`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn parse_airport_device(output: &str) -> Option<String> {
    let is_wifi = |port: &str| {
        let lower = port.to_ascii_lowercase();
        lower.contains("wi-fi") || lower.contains("airport")
    };
    let mut port: Option<String> = None;
    let mut device: Option<String> = None;
    for line in output.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            // A new block closes the previous one.
            "Hardware Port" => {
                if port.as_deref().is_some_and(is_wifi) {
                    if let Some(found) = device.take() {
                        return Some(found);
                    }
                }
                port = Some(value.trim().to_string());
                device = None;
            }
            "Device" => device = Some(value.trim().to_string()),
            _ => {}
        }
    }
    port.as_deref()
        .is_some_and(is_wifi)
        .then_some(device)
        .flatten()
}

/// What [`join_hotspot`] changed on this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HotspotUndo {
    ssid: String,
    /// The adapters that were told to join, with what they were connected to.
    adapters: Vec<WifiAdapter>,
    /// Saved networks for the hotspot that were there before and are the
    /// user's: the profile name on Windows, every UUID on Linux, the SSID on
    /// macOS.
    kept: Vec<String>,
}

impl HotspotUndo {
    /// Add `adapter` unless it is known. A second join, after the link was lost,
    /// must not replace the network the user came from.
    fn note(&mut self, adapter: &WifiAdapter) {
        if !self.adapters.iter().any(|a| a.name == adapter.name) {
            self.adapters.push(adapter.clone());
        }
    }
}

/// What to do with an adapter when the hotspot is left.
#[derive(Debug, PartialEq, Eq)]
enum Restore<'a> {
    /// The user has chosen another network meanwhile.
    Leave,
    Reconnect(&'a str),
    Disconnect,
}

/// `now` is the adapter's current state, `None` if unknown.
fn restore_plan<'a>(
    hotspot: &str,
    before: &'a WifiAdapter,
    now: Option<&WifiAdapter>,
) -> Restore<'a> {
    let on_hotspot = now.and_then(|a| a.ssid.as_deref()) == Some(hotspot);
    let elsewhere = now.is_some_and(|a| a.ssid.is_some() || a.connection.is_some()) && !on_hotspot;
    let previous = before
        .connection
        .as_deref()
        .filter(|_| before.ssid.as_deref() != Some(hotspot));
    match previous {
        _ if elsewhere => Restore::Leave,
        Some(previous) => Restore::Reconnect(previous),
        None if on_hotspot && before.ssid.as_deref() != Some(hotspot) => Restore::Disconnect,
        None => Restore::Leave,
    }
}

/// Join the MLM2PRO hotspot from this computer and return the address it got.
///
/// A no-op when the computer already is on `ssid`; otherwise the platform's own
/// tool adds the network. Any failure comes back as a message for the user —
/// the caller shows the SSID and phrase so the join can be done by hand.
///
/// `undo` is filled in before anything is changed, so that [`leave_hotspot`]
/// also works after this future was dropped half way.
pub(crate) async fn join_hotspot(
    ssid: &str,
    phrase: &str,
    undo: &mut Option<HotspotUndo>,
) -> Result<String, String> {
    let ssid = ssid.trim();
    if ssid.is_empty() {
        return Err("the MLM2PRO did not report a hotspot name".to_string());
    }
    let adapters = list_adapters().await;
    let known = adapters.iter().any(|a| a.ssid.is_some());
    let joined = adapters.iter().any(|a| a.ssid.as_deref() == Some(ssid));
    // With no network known, an address on the subnet is the best evidence.
    if joined || !known {
        if let Some(ip) = local_direct_ap_address().await {
            return Ok(ip);
        }
    }

    let kept = saved_hotspot_networks(ssid, &adapters).await;
    if undo.as_ref().is_none_or(|u| u.ssid != ssid) {
        *undo = Some(HotspotUndo {
            ssid: ssid.to_string(),
            adapters: Vec::new(),
            kept,
        });
    }

    let adapters = by_preference(adapters);
    let mut last_error = String::new();
    for round in 0..JOIN_ROUNDS {
        if round > 0 {
            tokio::time::sleep(JOIN_RETRY_PAUSE).await;
        }
        for adapter in &adapters {
            if let Some(undo) = undo.as_mut() {
                undo.note(adapter);
            }
            match join_platform(ssid, phrase, &adapter.name).await {
                Ok(()) => match wait_for_direct_ap_address(ADDRESS_TIMEOUT).await {
                    Some(ip) => return Ok(ip),
                    None => last_error = "the hotspot gave this computer no address".to_string(),
                },
                // Trying again does not install a missing tool.
                Err(RunError::Unavailable(e)) => return Err(e),
                Err(RunError::Failed(e)) => last_error = e,
            }
        }
    }
    Err(last_error)
}

/// Undo [`join_hotspot`]: go back to the network the computer was on and forget
/// the hotspot, unless the user had saved it before. Best effort.
pub(crate) async fn leave_hotspot(undo: HotspotUndo) {
    let now = list_adapters().await;
    for before in &undo.adapters {
        let current = now.iter().find(|a| a.name == before.name);
        match restore_plan(&undo.ssid, before, current) {
            Restore::Leave => {}
            Restore::Reconnect(connection) => {
                let _ = reconnect_platform(&before.name, connection).await;
            }
            Restore::Disconnect => {
                let _ = disconnect_platform(&before.name).await;
            }
        }
    }
    forget_hotspot(&undo).await;
}

#[cfg(windows)]
async fn list_adapters() -> Vec<WifiAdapter> {
    run("netsh", &["wlan", "show", "interfaces"])
        .await
        .map(|out| parse_netsh_interfaces(&out))
        .unwrap_or_default()
}

/// `interface=<name>`, which `netsh` insists on when there are several.
#[cfg(windows)]
fn interface_arg(adapter: &str) -> Option<String> {
    (!adapter.is_empty()).then(|| format!("interface={adapter}"))
}

#[cfg(windows)]
async fn saved_hotspot_networks(ssid: &str, _adapters: &[WifiAdapter]) -> Vec<String> {
    let name = format!("name={ssid}");
    let found = run("netsh", &["wlan", "show", "profiles", &name]).await;
    found.map(|_| vec![ssid.to_string()]).unwrap_or_default()
}

#[cfg(windows)]
async fn join_platform(ssid: &str, phrase: &str, adapter: &str) -> Result<(), RunError> {
    let profile = TempWlanProfile::create(ssid, phrase)
        .map_err(|e| RunError::Failed(format!("could not write the wireless profile: {e}")))?;
    let added = run(
        "netsh",
        &["wlan", "add", "profile", &profile.arg(), "user=current"],
    )
    .await;
    // The profile store holds its own copy from here on; the temporary file
    // never outlives the command that read it, success or not.
    drop(profile);
    if let Err(RunError::Unavailable(e)) = added {
        return Err(RunError::Unavailable(e));
    }
    // A profile saved for all users cannot be replaced, but used.
    let (name, interface) = (format!("name={ssid}"), interface_arg(adapter));
    let mut args = vec!["wlan", "connect", name.as_str()];
    args.extend(interface.as_deref());
    match (run("netsh", &args).await, added) {
        (Ok(_), _) => Ok(()),
        (Err(_), Err(e)) => Err(e),
        (Err(e), Ok(_)) => Err(e),
    }
}

#[cfg(windows)]
async fn reconnect_platform(adapter: &str, connection: &str) -> Result<(), RunError> {
    let (name, interface) = (format!("name={connection}"), interface_arg(adapter));
    let mut args = vec!["wlan", "connect", name.as_str()];
    args.extend(interface.as_deref());
    run("netsh", &args).await.map(|_| ())
}

#[cfg(windows)]
async fn disconnect_platform(adapter: &str) -> Result<(), RunError> {
    let interface = interface_arg(adapter);
    let mut args = vec!["wlan", "disconnect"];
    args.extend(interface.as_deref());
    run("netsh", &args).await.map(|_| ())
}

#[cfg(windows)]
async fn forget_hotspot(undo: &HotspotUndo) {
    if undo.kept.is_empty() {
        let name = format!("name={}", undo.ssid);
        let _ = run("netsh", &["wlan", "delete", "profile", &name]).await;
    }
}

#[cfg(target_os = "linux")]
async fn list_adapters() -> Vec<WifiAdapter> {
    let fields = "DEVICE,TYPE,STATE,CON-UUID";
    let Ok(devices) = run("nmcli", &["-t", "-f", fields, "dev", "status"]).await else {
        return Vec::new();
    };
    let list = [
        "-t",
        "-f",
        "ACTIVE,SSID,DEVICE",
        "dev",
        "wifi",
        "list",
        "--rescan",
        "no",
    ];
    let networks = run("nmcli", &list).await.unwrap_or_default();
    parse_nmcli_adapters(&devices, &networks)
}

/// UUIDs of all saved Wi-Fi connections.
#[cfg(target_os = "linux")]
async fn saved_wifi_connections() -> Result<Vec<String>, RunError> {
    let out = run("nmcli", &["-t", "-f", "UUID,TYPE", "con", "show"]).await?;
    let connections = out.lines().map(split_nmcli_fields);
    Ok(connections
        .filter(|c| c.get(1).is_some_and(|kind| kind == "802-11-wireless"))
        .map(|c| c[0].clone())
        .collect())
}

#[cfg(target_os = "linux")]
async fn saved_hotspot_networks(_ssid: &str, _adapters: &[WifiAdapter]) -> Vec<String> {
    saved_wifi_connections().await.unwrap_or_default()
}

#[cfg(target_os = "linux")]
async fn join_platform(ssid: &str, phrase: &str, adapter: &str) -> Result<(), RunError> {
    // The access point may be newer than the last scan. Refused while a scan is
    // already running, which is just as good.
    let mut rescan = vec!["dev", "wifi", "rescan"];
    if !adapter.is_empty() {
        rescan.extend(["ifname", adapter]);
    }
    if let Err(RunError::Unavailable(e)) = run("nmcli", &rescan).await {
        return Err(RunError::Unavailable(e));
    }
    tokio::time::sleep(Duration::from_secs(2)).await;

    let mut args = vec![
        "--wait",
        NMCLI_JOIN_WAIT_SECS,
        "dev",
        "wifi",
        "connect",
        ssid,
    ];
    if !phrase.is_empty() {
        args.extend(["password", phrase]);
    }
    if !adapter.is_empty() {
        args.extend(["ifname", adapter]);
    }
    run_within(JOIN_CMD_TIMEOUT, "nmcli", &args)
        .await
        .map(|_| ())
}

#[cfg(target_os = "linux")]
async fn reconnect_platform(adapter: &str, connection: &str) -> Result<(), RunError> {
    let mut args = vec!["--wait", "5", "con", "up", "uuid", connection];
    if !adapter.is_empty() {
        args.extend(["ifname", adapter]);
    }
    run("nmcli", &args).await.map(|_| ())
}

#[cfg(target_os = "linux")]
async fn disconnect_platform(adapter: &str) -> Result<(), RunError> {
    run("nmcli", &["--wait", "5", "dev", "disconnect", adapter])
        .await
        .map(|_| ())
}

/// Delete the connections `nmcli` saved for the hotspot. They would make
/// NetworkManager join it by itself from now on.
#[cfg(target_os = "linux")]
async fn forget_hotspot(undo: &HotspotUndo) {
    for uuid in saved_wifi_connections().await.unwrap_or_default() {
        if undo.kept.contains(&uuid) {
            continue;
        }
        let field = ["-g", "802-11-wireless.ssid", "con", "show", "uuid", &uuid];
        let ssid = run("nmcli", &field).await.unwrap_or_default();
        if split_nmcli_fields(ssid.trim_end_matches('\n')).join(":") == undo.ssid {
            let _ = run("nmcli", &["--wait", "5", "con", "delete", "uuid", &uuid]).await;
        }
    }
}

#[cfg(target_os = "macos")]
async fn list_adapters() -> Vec<WifiAdapter> {
    let Some(name) = wifi_device().await else {
        return Vec::new();
    };
    let ssid = run("networksetup", &["-getairportnetwork", &name])
        .await
        .ok()
        .as_deref()
        .and_then(|out| parse_field(out, "Current Wi-Fi Network"))
        .filter(|ssid| !ssid.is_empty());
    vec![WifiAdapter {
        name,
        connection: ssid.clone(),
        ssid,
    }]
}

#[cfg(target_os = "macos")]
async fn saved_hotspot_networks(ssid: &str, adapters: &[WifiAdapter]) -> Vec<String> {
    let Some(adapter) = adapters.first() else {
        return Vec::new();
    };
    let list = ["-listpreferredwirelessnetworks", adapter.name.as_str()];
    let saved = run("networksetup", &list).await.unwrap_or_default();
    let saved = saved.lines().map(str::trim).filter(|line| *line == ssid);
    saved.map(str::to_string).collect()
}

#[cfg(target_os = "macos")]
async fn join_platform(ssid: &str, phrase: &str, adapter: &str) -> Result<(), RunError> {
    if adapter.is_empty() {
        return Err(RunError::Unavailable(
            "no Wi-Fi hardware port was found".to_string(),
        ));
    }
    let mut args = vec!["-setairportnetwork", adapter, ssid];
    if !phrase.is_empty() {
        args.push(phrase);
    }
    // Reports failures as text, with exit code 0; says nothing on success.
    let out = run_within(JOIN_CMD_TIMEOUT, "networksetup", &args).await?;
    match out.trim() {
        "" => Ok(()),
        message => Err(RunError::Failed(message.chars().take(160).collect())),
    }
}

/// `-setairportnetwork` would need the phrase of the previous network, so let
/// macOS pick its preferred one again.
#[cfg(target_os = "macos")]
async fn reconnect_platform(adapter: &str, _connection: &str) -> Result<(), RunError> {
    run("networksetup", &["-setairportpower", adapter, "off"]).await?;
    run("networksetup", &["-setairportpower", adapter, "on"])
        .await
        .map(|_| ())
}

#[cfg(target_os = "macos")]
async fn disconnect_platform(adapter: &str) -> Result<(), RunError> {
    reconnect_platform(adapter, "").await
}

#[cfg(target_os = "macos")]
async fn forget_hotspot(undo: &HotspotUndo) {
    if !undo.kept.is_empty() {
        return;
    }
    for adapter in &undo.adapters {
        let args = ["-removepreferredwirelessnetwork", &adapter.name, &undo.ssid];
        let _ = run("networksetup", &args).await;
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn list_adapters() -> Vec<WifiAdapter> {
    Vec::new()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn saved_hotspot_networks(_ssid: &str, _adapters: &[WifiAdapter]) -> Vec<String> {
    Vec::new()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn join_platform(_ssid: &str, _phrase: &str, _adapter: &str) -> Result<(), RunError> {
    Err(RunError::Unavailable(
        "this platform has no supported Wi-Fi join tool".to_string(),
    ))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn reconnect_platform(_adapter: &str, _connection: &str) -> Result<(), RunError> {
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn disconnect_platform(_adapter: &str) -> Result<(), RunError> {
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn forget_hotspot(_undo: &HotspotUndo) {}

/// BSD name of the Wi-Fi interface (`en0` on most Macs).
#[cfg(target_os = "macos")]
async fn wifi_device() -> Option<String> {
    run("networksetup", &["-listallhardwareports"])
        .await
        .ok()
        .as_deref()
        .and_then(parse_airport_device)
}

/// Address list of every local interface.
#[cfg(windows)]
async fn list_addresses() -> Result<String, RunError> {
    run("ipconfig", &[]).await
}

/// Address list of every local interface.
#[cfg(target_os = "linux")]
async fn list_addresses() -> Result<String, RunError> {
    match run("ip", &["-4", "addr", "show"]).await {
        Ok(out) => Ok(out),
        // Minimal installs without `ip`.
        Err(_) => run("ifconfig", &[]).await,
    }
}

/// Address list of every local interface.
#[cfg(target_os = "macos")]
async fn list_addresses() -> Result<String, RunError> {
    run("ifconfig", &[]).await
}

/// Address list of every local interface.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
async fn list_addresses() -> Result<String, RunError> {
    Err(RunError::Unavailable("unsupported platform".to_string()))
}

/// A local IPv4 address on the MLM2PRO's own `192.168.35.0/24`.
pub(crate) async fn local_direct_ap_address() -> Option<String> {
    find_direct_ap_address(&list_addresses().await.ok()?)
}

/// Poll [`local_direct_ap_address`] until it answers or `timeout` runs out.
///
/// Never dials the unit's gateway: without a local `192.168.35.x` address this
/// computer is simply not on the hotspot yet.
async fn wait_for_direct_ap_address(timeout: Duration) -> Option<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(ip) = local_direct_ap_address().await {
            return Some(ip);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Why a platform command did not work.
#[derive(Debug)]
enum RunError {
    /// There is no such tool, or it may not be used: no point in trying again.
    Unavailable(String),
    Failed(String),
}

/// [`run_within`] with the usual [`CMD_TIMEOUT`].
async fn run(program: &str, args: &[&str]) -> Result<String, RunError> {
    run_within(CMD_TIMEOUT, program, args).await
}

/// Run `program` and return its standard output, or a message naming the
/// failure without ever echoing the arguments (they carry the phrase).
///
/// The process does not outlive this future: a join that was given up must not
/// go through later.
async fn run_within(timeout: Duration, program: &str, args: &[&str]) -> Result<String, RunError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    // Fixed words ("yes", "connected") and messages where the tool is localized.
    #[cfg(unix)]
    cmd.env("LC_ALL", "C.UTF-8");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| RunError::Failed(format!("{program} timed out after {}s", timeout.as_secs())))?
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                RunError::Unavailable(format!("{program} is not installed"))
            }
            std::io::ErrorKind::PermissionDenied => {
                RunError::Unavailable(format!("{program} is not permitted to run"))
            }
            _ => RunError::Failed(format!("{program} could not be started: {e}")),
        })?;
    if !output.status.success() {
        return Err(RunError::Failed(describe_failure(program, &output)));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Short explanation of a failed command, without its arguments.
fn describe_failure(program: &str, output: &Output) -> String {
    let detail = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let text: String = String::from_utf8_lossy(detail)
        .trim()
        .chars()
        .take(160)
        .collect();
    match output.status.code() {
        Some(code) if text.is_empty() => format!("{program} failed (exit {code})"),
        Some(code) => format!("{program} failed (exit {code}): {text}"),
        None => format!("{program} was terminated by a signal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::testdirs::TempDirGuard;

    #[test]
    fn subnet_detection_accepts_only_the_direct_ap_third_octet() {
        assert!(is_direct_ap_address("192.168.35.1"));
        assert!(is_direct_ap_address("192.168.35.100"));
        assert!(is_direct_ap_address(" 192.168.35.254 "));
        assert!(!is_direct_ap_address("192.168.36.4"));
        assert!(!is_direct_ap_address("192.168.3.55"));
        assert!(!is_direct_ap_address("10.0.0.8"));
        assert!(!is_direct_ap_address("192.168.350.1"));
        assert!(!is_direct_ap_address("0.0.0.0"));
        assert!(!is_direct_ap_address(""));
        assert!(!is_direct_ap_address("not an address"));
    }

    #[test]
    fn address_scan_finds_the_gateway_subnet_in_every_format() {
        // `ip -4 addr show`
        let ip_cmd = "1: lo: <LOOPBACK,UP> mtu 65536\n    inet 127.0.0.1/8 scope host lo\n\
                      3: wlp3s0: <BROADCAST> mtu 1500\n\
                      \x20   inet 192.168.35.104/24 brd 192.168.35.255 scope global wlp3s0\n";
        assert_eq!(
            find_direct_ap_address(ip_cmd).as_deref(),
            Some("192.168.35.104")
        );
        // Windows `ipconfig`, where the address carries a suffix.
        let ipconfig = "   IPv4 Address. . . . . . . . . . . : 192.168.35.100(Preferred)\r\n\
                        Subnet Mask . . . . . . . . . . . : 255.255.255.0\r\n";
        assert_eq!(
            find_direct_ap_address(ipconfig).as_deref(),
            Some("192.168.35.100")
        );
        // macOS `ifconfig`.
        let ifconfig = "en0: flags=8863<UP,BROADCAST> inet 192.168.35.77 netmask ffffff00\n";
        assert_eq!(
            find_direct_ap_address(ifconfig).as_deref(),
            Some("192.168.35.77")
        );
        // A nearby network must not match, nor may a longer octet.
        assert_eq!(
            find_direct_ap_address("inet 192.168.0.14 netmask ffffff00"),
            None
        );
        assert_eq!(find_direct_ap_address("inet 192.168.350.14"), None);
        assert_eq!(find_direct_ap_address(""), None);
        assert_eq!(
            find_direct_ap_address("192.168.35.1 and 192.168.35.9").as_deref(),
            Some("192.168.35.9"),
            "the gateway is the unit, not this computer"
        );
        assert_eq!(
            find_direct_ap_address("brd 192.168.35.255 via 192.168.35.1"),
            None
        );
    }

    #[test]
    fn windows_profile_escapes_ssid_and_phrase() {
        let xml = build_wlan_profile_xml("Rapsod<o&\"'", "p&ss<\"w'ord");
        assert!(
            xml.contains("<name>Rapsod&lt;o&amp;&quot;&apos;</name>"),
            "{xml}"
        );
        assert!(
            xml.contains("<keyMaterial>p&amp;ss&lt;&quot;w&apos;ord</keyMaterial>"),
            "{xml}"
        );
        assert!(
            xml.contains("<authentication>WPA2PSK</authentication>"),
            "{xml}"
        );
        assert!(xml.contains("<encryption>AES</encryption>"), "{xml}");
        assert!(
            xml.contains(
                "<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">"
            ),
            "{xml}"
        );

        // Windows rejects a profile without any of these, in this order.
        let order = [
            "<name>",
            "<SSIDConfig>",
            "<SSID>",
            "<nonBroadcast>true</nonBroadcast>",
            "<connectionType>ESS</connectionType>",
            "<connectionMode>manual</connectionMode>",
            "<MSM>",
            "<authEncryption>",
            "<sharedKey>",
        ];
        let at: Vec<_> = order.iter().map(|tag| xml.find(tag)).collect();
        assert!(
            at.iter().all(Option::is_some) && at.is_sorted(),
            "{at:?} {xml}"
        );
        assert_eq!(xml.matches("Rapsod&lt;o").count(), 2, "{xml}");
        assert!(xml.contains("<keyType>passPhrase</keyType>"), "{xml}");
        let raw_hex = build_wlan_profile_xml("AP", &"0aF9".repeat(16));
        assert!(
            raw_hex.contains("<keyType>networkKey</keyType>"),
            "{raw_hex}"
        );

        // An open hotspot carries no key material at all.
        let open = build_wlan_profile_xml("OpenAP", "");
        assert!(
            open.contains("<authentication>open</authentication>"),
            "{open}"
        );
        assert!(!open.contains("keyMaterial"), "{open}");
    }

    #[test]
    fn xml_escaping_drops_control_characters_xml_forbids() {
        assert_eq!(escape_xml_text("a\u{0}b\u{7}c"), "abc");
        assert_eq!(escape_xml_text("tab\tand\nnewline"), "tab\tand\nnewline");
        assert_eq!(escape_xml_text("&<>\"'"), "&amp;&lt;&gt;&quot;&apos;");
    }

    #[test]
    fn temporary_profile_file_is_gone_after_it_is_dropped() {
        let path = {
            let profile = TempWlanProfile::create("MLM2PRO-AP", "dummy").expect("temp profile");
            assert!(profile.0.exists());
            assert!(profile.arg().starts_with("filename="));
            profile.0.clone()
        };
        assert!(!path.exists(), "the temp XML must not outlive its use");
    }

    fn adapter(name: &str, ssid: Option<&str>, connection: Option<&str>) -> WifiAdapter {
        WifiAdapter {
            name: name.into(),
            ssid: ssid.map(Into::into),
            connection: connection.map(Into::into),
        }
    }

    #[test]
    fn netsh_interfaces_are_read_in_any_language() {
        let out = "\r\nThere are 2 interfaces on the system: \r\n\r\n\
                   \x20   Name                   : Wi-Fi\r\n\
                   \x20   Description            : Intel(R) Wireless\r\n\
                   \x20   GUID                   : 0c1b-11\r\n\
                   \x20   Physical address       : 00:11:22:33:44:55\r\n\
                   \x20   State                  : connected\r\n\
                   \x20   SSID                   : Home: 5G\r\n\
                   \x20   BSSID                  : 00:11:22:33:44:56\r\n\
                   \x20   Profile                : Home 2\r\n\r\n\
                   \x20   Name                   : Wi-Fi 2\r\n\
                   \x20   GUID                   : 0c1b-12\r\n\
                   \x20   State                  : disconnected\r\n\r\n\
                   \x20   Hosted network status  : Not available\r\n\r\n";
        assert_eq!(
            parse_netsh_interfaces(out),
            [
                adapter("Wi-Fi", Some("Home: 5G"), Some("Home 2")),
                adapter("Wi-Fi 2", None, None),
            ]
        );
        let german = "\n    Name            : WLAN\n    GUID            : 1\n\
                      \x20   Status          : Verbunden\n    SSID            : Heim\n\
                      \x20   Profil          : Heim\n";
        assert_eq!(
            parse_netsh_interfaces(german),
            [adapter("WLAN", Some("Heim"), Some("Heim"))]
        );
        // A name in another code page cannot be passed back to netsh.
        let garbled = "    Nom   : R\u{fffd}seau\n    GUID  : 1\n";
        assert_eq!(parse_netsh_interfaces(garbled), [adapter("", None, None)]);
        assert!(parse_netsh_interfaces("No wireless interface is present.").is_empty());
        assert!(parse_netsh_interfaces("").is_empty());
    }

    #[test]
    fn nmcli_adapters_carry_their_network_and_connection() {
        let devices = "lo:loopback:connected (externally):u0\nenp3s0:ethernet:connected:u1\n\
                       wlp3s0:wifi:connected:u2\np2p-dev-wlp3s0:wifi-p2p:disconnected:\n\
                       wlan1:wifi:disconnected:\nwlan2:wifi:unavailable:\nwlan3:wifi:unmanaged:\n";
        let networks = "no:Other:wlp3s0\nyes:MLM2PRO\\:AP:wlp3s0\nno::wlan1\n";
        assert_eq!(
            parse_nmcli_adapters(devices, networks),
            [
                adapter("wlp3s0", Some("MLM2PRO:AP"), Some("u2")),
                adapter("wlan1", None, None),
            ]
        );
        assert!(parse_nmcli_adapters("", "").is_empty());
    }

    #[test]
    fn a_spare_adapter_is_preferred_over_the_one_in_use() {
        let (busy, spare) = (
            adapter("a", Some("Home"), Some("u")),
            adapter("b", None, None),
        );
        assert_eq!(
            by_preference(vec![busy.clone(), spare.clone()]),
            [spare, busy]
        );
        assert_eq!(by_preference(vec![]), [WifiAdapter::default()]);
    }

    #[test]
    fn leaving_the_hotspot_restores_only_what_the_join_changed() {
        let home = adapter("w", Some("Home"), Some("home-id"));
        let idle = adapter("w", None, None);
        let hotspot = adapter("w", Some("AP"), Some("ap-id"));
        let other = adapter("w", Some("Cafe"), Some("cafe-id"));
        let plan = |before, now| restore_plan("AP", before, now);
        assert_eq!(plan(&home, Some(&hotspot)), Restore::Reconnect("home-id"));
        assert_eq!(plan(&home, Some(&idle)), Restore::Reconnect("home-id"));
        assert_eq!(plan(&home, None), Restore::Reconnect("home-id"));
        assert_eq!(plan(&idle, Some(&hotspot)), Restore::Disconnect);
        // Back home already, or the user picked another network.
        assert_eq!(plan(&home, Some(&home)), Restore::Leave);
        assert_eq!(plan(&home, Some(&other)), Restore::Leave);
        assert_eq!(plan(&idle, Some(&idle)), Restore::Leave);
        // The user had joined the hotspot by hand.
        assert_eq!(plan(&hotspot, Some(&hotspot)), Restore::Leave);

        // Joining again after the link was lost keeps the way back home.
        let mut undo = HotspotUndo::default();
        undo.note(&home);
        undo.note(&idle);
        assert_eq!(undo.adapters, [home]);
    }

    #[test]
    fn airport_device_is_taken_from_the_wifi_hardware_port() {
        let out = "Hardware Port: Ethernet\nDevice: en1\nEthernet Address: aa\n\n\
                   Hardware Port: Wi-Fi\nDevice: en0\nEthernet Address: bb\n\n\
                   Hardware Port: Bluetooth DUN\nDevice: en5\n";
        assert_eq!(parse_airport_device(out).as_deref(), Some("en0"));
        assert_eq!(
            parse_airport_device("Hardware Port: AirPort\nDevice: en3\n").as_deref(),
            Some("en3")
        );
        assert_eq!(
            parse_airport_device("Hardware Port: Thunderbolt\nDevice: en4\n"),
            None
        );
        assert_eq!(parse_airport_device(""), None);
    }

    /// A command that was given up must not finish behind the app's back.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_times_out_is_killed() {
        // The file sits inside a guard folder: if the command were ever NOT
        // killed and `touch` ran, the guard still removes it on Drop.
        let guard = TempDirGuard::new("run-kill");
        let file = guard.path().join("mlm2pro-run-target");
        let script = format!("sleep 1; touch '{}'", file.display());
        let result = run_within(Duration::from_millis(100), "sh", &["-c", &script]).await;
        assert!(matches!(result, Err(RunError::Failed(e)) if e.contains("timed out")));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!file.exists());

        let missing = run("mlm2pro-no-such-tool", &["dummy"]).await;
        assert!(matches!(missing, Err(RunError::Unavailable(e)) if !e.contains("dummy")));
    }
}
