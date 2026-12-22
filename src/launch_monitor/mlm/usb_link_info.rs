//! Best-effort USB link speed and error-counter inspection for the RNDIS/NCM
//! network adapter carrying the MLM USB link (`192.168.36.0/24`).
//!
//! Platform-specific probing lives behind `cfg`; all classification, formatting,
//! and Linux sysfs parsing is pure and unit-tested on every platform.
//! Probing never panics and is expected to run off the async path with a short
//! timeout; failures are returned as plain reasons for logging.

use std::path::Path;

/// Negotiated USB signaling speed class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbSpeed {
    Low,
    Full,
    High,
    Super,
    SuperPlus,
    Unknown,
}

impl UsbSpeed {
    /// Plain-English label used in logs and notices.
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low Speed",
            Self::Full => "Full Speed",
            Self::High => "High Speed",
            Self::Super => "SuperSpeed",
            Self::SuperPlus => "SuperSpeed+",
            Self::Unknown => "Unknown",
        }
    }

    /// True when the link negotiated below USB 2.0 High Speed (typically a
    /// degraded cable, bad port, or faulty hub).
    pub fn is_degraded(self) -> bool {
        matches!(self, Self::Low | Self::Full)
    }

    /// Typical nominal rate string when no exact measurement is available.
    pub fn typical_mbps_text(self) -> Option<&'static str> {
        match self {
            Self::Low => Some("1.5"),
            Self::Full => Some("12"),
            Self::High => Some("480"),
            Self::Super => Some("5000"),
            Self::SuperPlus => Some("10000"),
            Self::Unknown => None,
        }
    }

    /// Classify a Linux sysfs `speed` value (Mbit/s).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn from_mbps(mbps: f64) -> Self {
        if !mbps.is_finite() || mbps <= 0.0 {
            Self::Unknown
        } else if mbps <= 2.0 {
            Self::Low
        } else if mbps <= 15.0 {
            Self::Full
        } else if mbps <= 500.0 {
            Self::High
        } else if mbps <= 5500.0 {
            Self::Super
        } else {
            Self::SuperPlus
        }
    }

    /// Classify Windows `USB_NODE_CONNECTION_INFORMATION_EX.Speed`.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub fn from_windows_speed_byte(speed: u8) -> Self {
        match speed {
            0 => Self::Low,
            1 => Self::Full,
            2 => Self::High,
            3 => Self::Super,
            _ => Self::Unknown,
        }
    }

    /// Classify a USB specification version string (e.g. `"2.00"`, `"3.10"`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn from_bcd_version(text: &str) -> Self {
        let trimmed = text.trim();
        let Ok(ver) = trimmed.parse::<f64>() else {
            return Self::Unknown;
        };
        if !ver.is_finite() || ver < 1.0 {
            Self::Unknown
        } else if ver < 2.0 {
            Self::Full
        } else if ver < 3.0 {
            Self::High
        } else if ver < 3.05 {
            Self::Super
        } else {
            Self::SuperPlus
        }
    }
}

/// Apply Windows `USB_NODE_CONNECTION_INFORMATION_EX_V2` protocol/flag bits to
/// refine the negotiated speed and the unit's maximum supported speed.
///
/// Flag bits per Windows `usbioctl.h`:
/// - `SupportedUsbProtocols`: bit 0 = Usb110, bit 1 = Usb200, bit 2 = Usb300.
/// - `Flags`: bit 0 = `DeviceIsOperatingAtSuperSpeedOrHigher`,
///   bit 1 = `DeviceIsSuperSpeedCapableOrHigher`, bit 2 =
///   `DeviceIsOperatingAtSuperSpeedPlusOrHigher`, bit 3 =
///   `DeviceIsSuperSpeedPlusCapableOrHigher`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub fn classify_windows_v2(
    ex_speed_byte: u8,
    supported_protocols: u32,
    flags: u32,
) -> (UsbSpeed, Option<UsbSpeed>) {
    const USB_110: u32 = 1 << 0;
    const USB_200: u32 = 1 << 1;
    const USB_300: u32 = 1 << 2;

    const OPERATING_SS_OR_HIGHER: u32 = 1 << 0;
    const CAPABLE_SS_OR_HIGHER: u32 = 1 << 1;
    const OPERATING_SSP_OR_HIGHER: u32 = 1 << 2;
    const CAPABLE_SSP_OR_HIGHER: u32 = 1 << 3;

    let speed = if flags & OPERATING_SSP_OR_HIGHER != 0 {
        UsbSpeed::SuperPlus
    } else if flags & OPERATING_SS_OR_HIGHER != 0 {
        UsbSpeed::Super
    } else {
        UsbSpeed::from_windows_speed_byte(ex_speed_byte)
    };

    let max_supported = if flags & CAPABLE_SSP_OR_HIGHER != 0 {
        Some(UsbSpeed::SuperPlus)
    } else if flags & CAPABLE_SS_OR_HIGHER != 0 || supported_protocols & USB_300 != 0 {
        Some(UsbSpeed::Super)
    } else if supported_protocols & USB_200 != 0 {
        Some(UsbSpeed::High)
    } else if supported_protocols & USB_110 != 0 {
        Some(UsbSpeed::Full)
    } else {
        None
    };

    (speed, max_supported)
}

/// Information collected about the USB network link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbLinkInfo {
    pub speed: UsbSpeed,
    /// Raw speed string (e.g. `"480"`, `"1.5"`, `"5000"`).
    pub speed_mbps: Option<String>,
    /// Maximum speed the unit advertises support for, when known.
    pub max_supported: Option<UsbSpeed>,
    /// Upstream hub port number, when known.
    pub hub_port: Option<u32>,
    /// Network interface error counters, when cheaply available.
    pub rx_errors: Option<u64>,
    pub tx_errors: Option<u64>,
    pub rx_dropped: Option<u64>,
}

impl UsbLinkInfo {
    /// One plain-English log line describing the USB link.
    pub fn log_line(&self) -> String {
        let mbps = self
            .speed_mbps
            .as_deref()
            .or_else(|| self.speed.typical_mbps_text());
        let mut line = match mbps {
            Some(m) => format!("USB link: {} ({m} Mbit/s)", self.speed.label()),
            None => format!("USB link: {}", self.speed.label()),
        };
        if let Some(port) = self.hub_port {
            line.push_str(&format!(" on hub port {port}"));
        }
        if let Some(max) = self.max_supported.filter(|m| *m != UsbSpeed::Unknown) {
            line.push_str(&format!(" — the unit supports up to {}", max.label()));
        }
        line
    }

    /// Plain-English error counter summary when at least one counter is
    /// present and non-zero.
    pub fn nonzero_counter_summary(&self) -> Option<String> {
        let rx = self.rx_errors.unwrap_or(0);
        let tx = self.tx_errors.unwrap_or(0);
        let drop = self.rx_dropped.unwrap_or(0);
        if rx == 0 && tx == 0 && drop == 0 {
            return None;
        }
        Some(format!(
            "USB interface counters: rx_errors={rx}, tx_errors={tx}, rx_dropped={drop}"
        ))
    }
}

/// Format a [`probe_usb_link`] outcome for the driver log.
pub fn format_probe_result(result: &Result<UsbLinkInfo, String>) -> String {
    match result {
        Ok(info) => info.log_line(),
        Err(reason) if reason == "not available on macOS" => {
            "USB speed: not available on macOS".to_string()
        }
        Err(reason) => format!("USB speed: unknown ({reason})"),
    }
}

/// Find the name of the local OS network interface holding an address on the
/// MLM USB subnet (`192.168.36.0/24`).
pub fn find_usb_iface() -> Option<String> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    ifaces.into_iter().find_map(|iface| match iface.addr {
        if_addrs::IfAddr::V4(v4) if crate::launch_monitor::mlm::ids::on_usb_subnet(v4.ip) => {
            Some(iface.name)
        }
        _ => None,
    })
}

/// Probe the USB link behind `iface_name` (or the interface owning a
/// `192.168.36.0/24` address when `None`).
pub fn probe_usb_link(iface_name: Option<&str>) -> Result<UsbLinkInfo, String> {
    #[cfg(target_os = "linux")]
    {
        let owned;
        let iface = match iface_name {
            Some(name) if !name.trim().is_empty() => name,
            _ => {
                owned = find_usb_iface()
                    .ok_or_else(|| "no adapter on the USB subnet".to_string())?;
                &owned
            }
        };
        read_usb_info_from_sysfs(Path::new("/sys/class/net"), iface)
    }
    #[cfg(target_os = "windows")]
    {
        let owned;
        let iface = match iface_name {
            Some(name) if !name.trim().is_empty() => name,
            _ => {
                owned = find_usb_iface()
                    .ok_or_else(|| "no adapter on the USB subnet".to_string())?;
                &owned
            }
        };
        windows_impl::probe_usb_link(iface)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = iface_name;
        Err("not available on macOS".to_string())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = iface_name;
        Err("not supported on this platform".to_string())
    }
}

/// Read USB speed, spec version, hub port, and network error counters from a
/// Linux `/sys/class/net`-style directory tree. Pure/filesystem-only so tests
/// can exercise it with fake directories on every platform.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn read_usb_info_from_sysfs(
    net_class_dir: &Path,
    iface_name: &str,
) -> Result<UsbLinkInfo, String> {
    if iface_name.trim().is_empty() || iface_name.contains(['/', '\\']) {
        return Err("invalid interface name".to_string());
    }
    let iface_dir = net_class_dir.join(iface_name);
    let device_dir = iface_dir.join("device");
    let canonical = std::fs::canonicalize(&device_dir)
        .map_err(|e| format!("no sysfs device dir for {iface_name}: {e}"))?;

    let usb_dir = find_usb_device_dir(&canonical)
        .ok_or_else(|| format!("no USB speed file above {iface_name}"))?;

    let raw_speed = read_trimmed(&usb_dir.join("speed"))
        .ok_or_else(|| "speed file unreadable".to_string())?;
    let mbps = raw_speed
        .parse::<f64>()
        .map_err(|_| format!("unrecognized speed value '{raw_speed}'"))?;
    let speed = UsbSpeed::from_mbps(mbps);
    let max_supported = read_trimmed(&usb_dir.join("version"))
        .map(|v| UsbSpeed::from_bcd_version(&v))
        .filter(|s| *s != UsbSpeed::Unknown);
    let hub_port = read_trimmed(&usb_dir.join("devpath")).and_then(|p| parse_devpath_port(&p));

    let stats_dir = iface_dir.join("statistics");
    let rx_errors = read_u64(&stats_dir.join("rx_errors"));
    let tx_errors = read_u64(&stats_dir.join("tx_errors"));
    let rx_dropped = read_u64(&stats_dir.join("rx_dropped"));

    Ok(UsbLinkInfo {
        speed,
        speed_mbps: Some(raw_speed),
        max_supported,
        hub_port,
        rx_errors,
        tx_errors,
        rx_dropped,
    })
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn find_usb_device_dir(start: &Path) -> Option<std::path::PathBuf> {
    let mut cur = Some(start);
    for _ in 0..6 {
        let dir = cur?;
        if dir.join("speed").is_file() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_devpath_port(devpath: &str) -> Option<u32> {
    let last = devpath.trim().rsplit('.').next()?;
    last.parse::<u32>().ok()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::{classify_windows_v2, UsbLinkInfo, UsbSpeed};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::core::GUID;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_Registry_PropertyW, CM_Get_Device_IDW, CM_Get_Parent,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
        SetupDiOpenDevRegKey, CM_DRP_ADDRESS, CR_SUCCESS, DICS_FLAG_GLOBAL, DIGCF_PRESENT,
        DIREG_DRV, SP_DEVINFO_DATA,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    };

    // cfgmgr32.h's `MAX_DEVICE_ID_LEN` — a C macro windows-sys does not export.
    const MAX_DEVICE_ID_LEN: u32 = 200;

    // {4d36e972-e325-11ce-bfc1-08002be10318}
    const GUID_DEVCLASS_NET: GUID = GUID {
        data1: 0x4d36_e972,
        data2: 0xe325,
        data3: 0x11ce,
        data4: [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18],
    };

    // {f18a0e88-c30c-11d0-8815-00a0c906bed8}
    const USB_HUB_INTERFACE_GUID: &str = "{f18a0e88-c30c-11d0-8815-00a0c906bed8}";

    // CTL_CODE(FILE_DEVICE_USB=0x22, fn, METHOD_BUFFERED=0, FILE_ANY_ACCESS=0)
    const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX: u32 = 0x0022_0448; // fn 274
    const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX_V2: u32 = 0x0022_045C; // fn 279

    // Minimum header matching USB_NODE_CONNECTION_INFORMATION_EX layout up to
    // and including `Speed`, padded to hold the full struct returned by the hub.
    #[repr(C, packed)]
    struct UsbNodeConnInfoEx {
        connection_index: u32,
        device_descriptor: [u8; 18],
        current_configuration_value: u8,
        speed: u8,
        device_is_hub: u8,
        device_address: u16,
        number_of_open_pipes: u32,
        connection_status: u32,
        pipe_list: [u8; 1024],
    }

    #[repr(C, packed)]
    struct UsbNodeConnInfoExV2 {
        connection_index: u32,
        length: u32,
        supported_usb_protocols: u32,
        flags: u32,
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// The adapter's display name ("Ethernet 2") lives in the network store:
    /// `Control\Network\{net class}\{NetCfgInstanceId}\Connection\ProfileName`.
    /// `if_addrs` hands over that name, the devnode hands over the GUID —
    /// compare the two; the name is never the GUID itself.
    fn profile_name_is(net_cfg_instance_id: &str, iface_name: &str) -> bool {
        unsafe {
            let path = to_wide(&format!(
                "HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Control\\Network\\{{4d36e972-e325-11ce-bfc1-08002be10318}}\\{net_cfg_instance_id}\\Connection"
            ));
            let mut hkey: HKEY = 0;
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
                return false;
            }
            let mut buf = [0u16; 128];
            let mut buf_bytes = (buf.len() * 2) as u32;
            let mut reg_type = 0u32;
            let name = to_wide("ProfileName");
            let rc = RegQueryValueExW(
                hkey,
                name.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr() as *mut u8,
                &mut buf_bytes,
            );
            RegCloseKey(hkey);
            if rc != 0 {
                return false;
            }
            let units = (buf_bytes as usize / 2).min(buf.len());
            let text = String::from_utf16_lossy(&buf[..units]);
            text.trim_end_matches('\0').eq_ignore_ascii_case(iface_name)
        }
    }

    fn find_net_devinst(iface_name: &str) -> Option<u32> {
        unsafe {
            let devs = SetupDiGetClassDevsW(&GUID_DEVCLASS_NET, ptr::null(), 0, DIGCF_PRESENT);
            if devs == INVALID_HANDLE_VALUE {
                return None;
            }
            let target_key = to_wide("NetCfgInstanceId");
            let mut found = None;
            let mut index = 0u32;
            loop {
                let mut data: SP_DEVINFO_DATA = std::mem::zeroed();
                data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
                if SetupDiEnumDeviceInfo(devs, index, &mut data) == 0 {
                    break;
                }
                index += 1;
                let hkey = SetupDiOpenDevRegKey(
                    devs,
                    &data,
                    DICS_FLAG_GLOBAL,
                    0,
                    DIREG_DRV,
                    KEY_READ,
                );
                // A failed open can come back as 0 or as an invalid handle.
                if hkey == 0 || hkey == INVALID_HANDLE_VALUE {
                    continue;
                }
                let mut buf = [0u16; 128];
                let mut buf_bytes = (buf.len() * 2) as u32;
                let mut reg_type = 0u32;
                let rc = RegQueryValueExW(
                    hkey,
                    target_key.as_ptr(),
                    ptr::null_mut(),
                    &mut reg_type,
                    buf.as_mut_ptr() as *mut u8,
                    &mut buf_bytes,
                );
                RegCloseKey(hkey);
                if rc == 0 {
                    let units = (buf_bytes as usize / 2).min(buf.len());
                    let val = String::from_utf16_lossy(&buf[..units])
                        .trim_end_matches('\0')
                        .to_string();
                    if profile_name_is(&val, iface_name) {
                        found = Some(data.DevInst);
                        break;
                    }
                }
            }
            SetupDiDestroyDeviceInfoList(devs);
            found
        }
    }

    fn device_id(devinst: u32) -> Option<String> {
        let mut buf = vec![0u16; MAX_DEVICE_ID_LEN as usize + 1];
        let rc = unsafe { CM_Get_Device_IDW(devinst, buf.as_mut_ptr(), buf.len() as u32, 0) };
        if rc != CR_SUCCESS {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    fn devnode_address(devinst: u32) -> Option<u32> {
        let mut addr = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        let mut reg_type = 0u32;
        let rc = unsafe {
            CM_Get_DevNode_Registry_PropertyW(
                devinst,
                CM_DRP_ADDRESS,
                &mut reg_type,
                &mut addr as *mut u32 as *mut c_void,
                &mut len,
                0,
            )
        };
        (rc == CR_SUCCESS && addr > 0).then_some(addr)
    }

    fn query_hub_port_speed(hub_id: &str, port: u32) -> Result<UsbLinkInfo, String> {
        let path = format!("\\\\.\\{}#{}", hub_id.replace('\\', "#"), USB_HUB_INTERFACE_GUID);
        let wide = to_wide(&path);
        let handle: HANDLE = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                0,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err("could not open parent USB hub".to_string());
        }

        let mut info_ex: UsbNodeConnInfoEx = unsafe { std::mem::zeroed() };
        info_ex.connection_index = port;
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
                &mut info_ex as *mut _ as *mut c_void,
                std::mem::size_of::<UsbNodeConnInfoEx>() as u32,
                &mut info_ex as *mut _ as *mut c_void,
                std::mem::size_of::<UsbNodeConnInfoEx>() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            unsafe { CloseHandle(handle) };
            return Err("hub speed query failed".to_string());
        }
        let ex_speed = info_ex.speed;

        let mut info_v2 = UsbNodeConnInfoExV2 {
            connection_index: port,
            length: std::mem::size_of::<UsbNodeConnInfoExV2>() as u32,
            supported_usb_protocols: 0x07, // Usb110 | Usb200 | Usb300
            flags: 0,
        };
        let mut returned_v2 = 0u32;
        let ok_v2 = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX_V2,
                &mut info_v2 as *mut _ as *mut c_void,
                std::mem::size_of::<UsbNodeConnInfoExV2>() as u32,
                &mut info_v2 as *mut _ as *mut c_void,
                std::mem::size_of::<UsbNodeConnInfoExV2>() as u32,
                &mut returned_v2,
                ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(handle) };

        let (speed, max_supported) = if ok_v2 != 0 {
            classify_windows_v2(ex_speed, info_v2.supported_usb_protocols, info_v2.flags)
        } else {
            (UsbSpeed::from_windows_speed_byte(ex_speed), None)
        };
        let speed_mbps = speed.typical_mbps_text().map(str::to_string);
        Ok(UsbLinkInfo {
            speed,
            speed_mbps,
            max_supported,
            hub_port: Some(port),
            rx_errors: None,
            tx_errors: None,
            rx_dropped: None,
        })
    }

    pub fn probe_usb_link(iface_name: &str) -> Result<UsbLinkInfo, String> {
        let mut devinst = find_net_devinst(iface_name)
            .ok_or_else(|| "network adapter devnode not found".to_string())?;
        // Walk up past any composite USB interface (MI_XX) to the USB device
        // node whose parent is the USB hub.
        for _ in 0..4 {
            let mut parent = 0u32;
            if unsafe { CM_Get_Parent(&mut parent, devinst, 0) } != CR_SUCCESS {
                return Err("parent USB hub not found".to_string());
            }
            if let Some(pid) = device_id(parent) {
                let upper = pid.to_ascii_uppercase();
                if upper.starts_with("USB\\ROOT_HUB") || upper.contains("ROOT_HUB") || upper.starts_with("USB\\VID_") {
                    if let Some(port) = devnode_address(devinst) {
                        if let Ok(info) = query_hub_port_speed(&pid, port) {
                            if info.speed != UsbSpeed::Unknown {
                                return Ok(info);
                            }
                        }
                    }
                }
            }
            devinst = parent;
        }
        Err("could not determine USB hub port".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_speed_classifies_mbps_and_degraded_links() {
        assert_eq!(UsbSpeed::from_mbps(1.5), UsbSpeed::Low);
        assert_eq!(UsbSpeed::from_mbps(12.0), UsbSpeed::Full);
        assert_eq!(UsbSpeed::from_mbps(480.0), UsbSpeed::High);
        assert_eq!(UsbSpeed::from_mbps(5000.0), UsbSpeed::Super);
        assert_eq!(UsbSpeed::from_mbps(10000.0), UsbSpeed::SuperPlus);
        assert_eq!(UsbSpeed::from_mbps(20000.0), UsbSpeed::SuperPlus);
        assert_eq!(UsbSpeed::from_mbps(0.0), UsbSpeed::Unknown);
        assert_eq!(UsbSpeed::from_mbps(-5.0), UsbSpeed::Unknown);
        assert_eq!(UsbSpeed::from_mbps(f64::NAN), UsbSpeed::Unknown);

        assert!(UsbSpeed::Low.is_degraded());
        assert!(UsbSpeed::Full.is_degraded());
        assert!(!UsbSpeed::High.is_degraded());
        assert!(!UsbSpeed::Super.is_degraded());
        assert!(!UsbSpeed::SuperPlus.is_degraded());
        assert!(!UsbSpeed::Unknown.is_degraded());
    }

    #[test]
    fn usb_speed_classifies_versions_and_windows_v2_flags() {
        assert_eq!(UsbSpeed::from_bcd_version("1.10"), UsbSpeed::Full);
        assert_eq!(UsbSpeed::from_bcd_version("2.00"), UsbSpeed::High);
        assert_eq!(UsbSpeed::from_bcd_version("3.00"), UsbSpeed::Super);
        assert_eq!(UsbSpeed::from_bcd_version("3.10"), UsbSpeed::SuperPlus);
        assert_eq!(UsbSpeed::from_bcd_version("nope"), UsbSpeed::Unknown);

        assert_eq!(
            classify_windows_v2(2, 0x03, 0),
            (UsbSpeed::High, Some(UsbSpeed::High))
        );
        assert_eq!(
            classify_windows_v2(2, 0x07, 1 << 1),
            (UsbSpeed::High, Some(UsbSpeed::Super))
        );
        assert_eq!(
            classify_windows_v2(3, 0x07, (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3)),
            (UsbSpeed::SuperPlus, Some(UsbSpeed::SuperPlus))
        );
    }

    #[test]
    fn log_line_matches_expected_plain_format() {
        let info = UsbLinkInfo {
            speed: UsbSpeed::High,
            speed_mbps: Some("480".into()),
            max_supported: Some(UsbSpeed::High),
            hub_port: Some(3),
            rx_errors: Some(0),
            tx_errors: Some(0),
            rx_dropped: Some(0),
        };
        assert_eq!(
            info.log_line(),
            "USB link: High Speed (480 Mbit/s) on hub port 3 — the unit supports up to High Speed"
        );
        assert!(info.nonzero_counter_summary().is_none());

        assert_eq!(
            format_probe_result(&Err("not available on macOS".into())),
            "USB speed: not available on macOS"
        );
        assert_eq!(
            format_probe_result(&Err("no adapter".into())),
            "USB speed: unknown (no adapter)"
        );
    }

    #[test]
    fn read_usb_info_from_fake_sysfs_tree() {
        let guard = crate::testdirs::TempDirGuard::new("usb-sysfs");
        let root = guard.path();
        let net_class = root.join("sys_class_net");
        let iface_dir = net_class.join("enp0s20u3");
        let usb_dev_dir = root.join("usb_bus").join("1-3");
        // Windows forbids ':' in a name; the parser never reads it.
        let intf_name = if cfg!(windows) { "1-3_1.0" } else { "1-3:1.0" };
        let intf_dir = usb_dev_dir.join(intf_name);
        let stats_dir = iface_dir.join("statistics");
        std::fs::create_dir_all(&intf_dir).unwrap();
        std::fs::create_dir_all(&stats_dir).unwrap();

        std::fs::write(usb_dev_dir.join("speed"), "480\n").unwrap();
        std::fs::write(usb_dev_dir.join("version"), " 2.00\n").unwrap();
        std::fs::write(usb_dev_dir.join("devpath"), "1.3\n").unwrap();
        std::fs::write(stats_dir.join("rx_errors"), "2\n").unwrap();
        std::fs::write(stats_dir.join("tx_errors"), "0\n").unwrap();
        std::fs::write(stats_dir.join("rx_dropped"), "5\n").unwrap();

        // Point iface/device at the interface dir below the USB device dir.
        // Creating symlinks on Windows needs privileges, so the parse
        // assertions run on Unix only; the classifier itself is pure and
        // tested above on every platform.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&intf_dir, iface_dir.join("device")).unwrap();

            let info = read_usb_info_from_sysfs(&net_class, "enp0s20u3").expect("sysfs parse");
            assert_eq!(info.speed, UsbSpeed::High);
            assert_eq!(info.speed_mbps.as_deref(), Some("480"));
            assert_eq!(info.max_supported, Some(UsbSpeed::High));
            assert_eq!(info.hub_port, Some(3));
            assert_eq!(info.rx_errors, Some(2));
            assert_eq!(info.tx_errors, Some(0));
            assert_eq!(info.rx_dropped, Some(5));
            assert_eq!(
                info.nonzero_counter_summary().as_deref(),
                Some("USB interface counters: rx_errors=2, tx_errors=0, rx_dropped=5")
            );

            // Invalid interface name rejected safely.
            assert!(read_usb_info_from_sysfs(&net_class, "../evil").is_err());
        }
    }
}
