//! Camera settings through Video4Linux, beside the stream.

use super::{
    kiyo, CameraControl, ControlDevice, ControlError, ControlKind, ControlValues, AUTO_EXPOSURE,
    EXPOSURE_MANUAL,
};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

const READ: libc::c_ulong = 2;
const READ_WRITE: libc::c_ulong = 3;

/// The kernel's `_IOC` for a `T`.
const fn request<T>(direction: libc::c_ulong, group: u8, number: u8) -> libc::c_ulong {
    (direction << 30)
        | ((size_of::<T>() as libc::c_ulong) << 16)
        | ((group as libc::c_ulong) << 8)
        | number as libc::c_ulong
}

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct QueryControl {
    id: u32,
    kind: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default_value: i32,
    flags: u32,
    reserved: [u32; 2],
}

#[repr(C)]
struct QueryMenu {
    id: u32,
    index: u32,
    name: [u8; 32],
    reserved: u32,
}

#[repr(C)]
struct Value {
    id: u32,
    value: i32,
}

/// `uvc_xu_control_query`
#[repr(C)]
struct ExtensionQuery {
    unit: u8,
    selector: u8,
    query: u8,
    size: u16,
    data: *mut c_void,
}

const QUERY_CAPABILITY: libc::c_ulong = request::<Capability>(READ, b'V', 0);
const GET_CONTROL: libc::c_ulong = request::<Value>(READ_WRITE, b'V', 27);
const SET_CONTROL: libc::c_ulong = request::<Value>(READ_WRITE, b'V', 28);
const QUERY_CONTROL: libc::c_ulong = request::<QueryControl>(READ_WRITE, b'V', 36);
const QUERY_MENU: libc::c_ulong = request::<QueryMenu>(READ_WRITE, b'V', 37);
const EXTENSION: libc::c_ulong = request::<ExtensionQuery>(READ_WRITE, b'u', 0x21);

const TYPE_INTEGER: u32 = 1;
const TYPE_BOOLEAN: u32 = 2;
const TYPE_MENU: u32 = 3;
const NEXT_CONTROL: u32 = 0x8000_0000;
const FLAG_INACTIVE: u32 = 0x10;
/// Disabled, read-only and write-only.
const FLAGS_UNUSABLE: u32 = 0x01 | 0x04 | 0x40;
const UVC_SET_CUR: u8 = 0x01;

/// Set by "Keep Frame Rate in Low Light" instead.
const HANDLED_ELSEWHERE: [&str; 1] = ["exposure_dynamic_framerate"];

/// Shown first, in this order: what matters most for tracking, and each switch
/// above what it controls. The rest follows as the camera lists it.
const ORDER: [&str; 7] = [
    AUTO_EXPOSURE,
    "exposure_time_absolute",
    "gain",
    "focus_automatic_continuous",
    "focus_absolute",
    "white_balance_automatic",
    "white_balance_temperature",
];

/// Runs one request. `data` must be what `code` was made for.
fn ioctl<T>(file: &File, code: libc::c_ulong, data: &mut T) -> Result<(), ControlError> {
    loop {
        // SAFETY: every code above carries the size of the type it is used with,
        // and `data` lives through the call.
        let result = unsafe { libc::ioctl(file.as_raw_fd(), code as _, data as *mut T) };
        if result >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ETIMEDOUT | libc::EPROTO | libc::ENODEV | libc::ENXIO | libc::ESHUTDOWN) => {
                return Err(ControlError::NotResponding(error.to_string()))
            }
            _ => return Err(ControlError::Refused(error.to_string())),
        }
    }
}

fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// A control's name the way `v4l2-ctl` writes it.
fn key_of(name: &str) -> String {
    let words = name.split(|c: char| !c.is_ascii_alphanumeric());
    let words: Vec<String> = words
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    words.join("_")
}

/// Clearer names and explanations for common controls.
fn describe(key: &str) -> Option<(&'static str, &'static str)> {
    Some(match key {
        AUTO_EXPOSURE => (
            "Exposure",
            "Manual keeps the brightness from changing during a putt",
        ),
        "exposure_time_absolute" => (
            "Exposure Time",
            "Shorter blurs a rolling ball less, but needs more light. Longer than a frame \
             lowers the frame rate.",
        ),
        "gain" => ("Gain", "Higher is brighter and grainier"),
        "focus_automatic_continuous" => (
            "Automatic Focus",
            "Turn it off to keep the picture from refocusing during a putt",
        ),
        "focus_absolute" => ("Focus", ""),
        "white_balance_automatic" => (
            "Automatic White Balance",
            "Turn it off to keep the ball's color the same",
        ),
        "white_balance_temperature" => ("White Balance", ""),
        "backlight_compensation" => (
            "Backlight Boost",
            "Brightens shadows (backlight compensation)",
        ),
        "power_line_frequency" => (
            "Anti-Flicker",
            "Match your mains power: 60 Hz in North America, 50 Hz in most of the world",
        ),
        "zoom_absolute" => ("Zoom", "Check the zones after a change"),
        "pan_absolute" => ("Pan", "Check the zones after a change"),
        "tilt_absolute" => ("Tilt", "Check the zones after a change"),
        _ => return None,
    })
}

pub struct V4lDevice {
    file: File,
    usb_id: Option<String>,
    card: String,
    /// Extension unit of a Kiyo Pro Ultra.
    kiyo_unit: Option<u8>,
    /// USB bus and device number, new at every plug-in.
    connection: String,
    /// What was sent to it.
    sent: ControlValues,
    ids: Vec<(String, u32)>,
}

impl V4lDevice {
    pub fn open(index: u32) -> Result<Self, ControlError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("/dev/video{index}"))
            .map_err(|e| ControlError::Refused(e.to_string()))?;
        // SAFETY: plain numbers and byte arrays, for which zero is valid.
        let mut capability: Capability = unsafe { std::mem::zeroed() };
        ioctl(&file, QUERY_CAPABILITY, &mut capability)?;

        // The USB device the interface belongs to.
        let usb = PathBuf::from(format!("/sys/class/video4linux/video{index}/device/.."));
        let id = |name: &str| std::fs::read_to_string(usb.join(name)).ok();
        let usb_id = id("idVendor")
            .zip(id("idProduct"))
            .map(|(vendor, product)| format!("{}:{}", vendor.trim(), product.trim()));
        let kiyo_unit = (usb_id.as_deref() == Some(kiyo::USB_ID))
            .then(|| std::fs::read(usb.join("descriptors")).ok())
            .flatten()
            .and_then(|descriptors| extension_unit(&descriptors, &kiyo::UNIT_GUID));
        let connection = id("busnum")
            .zip(id("devnum"))
            .map(|(bus, dev)| format!("{}-{}", bus.trim(), dev.trim()))
            .unwrap_or_default();
        Ok(Self {
            file,
            usb_id,
            card: text(&capability.card),
            kiyo_unit,
            connection,
            sent: ControlValues::new(),
            ids: Vec::new(),
        })
    }

    /// Never to be touched on this camera.
    fn is_unsafe(&self, key: &str) -> bool {
        self.usb_id.as_deref() == Some(kiyo::USB_ID) && kiyo::UNSAFE_STANDARD.contains(&key)
    }

    fn send_to_kiyo(&self, unit: u8, mut command: kiyo::Command) -> Result<(), ControlError> {
        let mut query = ExtensionQuery {
            unit,
            selector: kiyo::COMMAND_SELECTOR,
            query: UVC_SET_CUR,
            size: command.len() as u16,
            data: command.as_mut_ptr().cast(),
        };
        ioctl(&self.file, EXTENSION, &mut query)
    }

    fn menu(&self, control: &QueryControl) -> Vec<(i64, String)> {
        let indices = control.minimum.max(0)..=control.maximum.min(255);
        let items = indices.filter_map(|index| {
            let mut menu = QueryMenu {
                id: control.id,
                index: index as u32,
                name: [0; 32],
                reserved: 0,
            };
            // Cameras may leave out some of them.
            ioctl(&self.file, QUERY_MENU, &mut menu).ok()?;
            Some((i64::from(index), text(&menu.name)))
        });
        items.collect()
    }
}

/// Id of the extension unit `guid` in a camera's USB descriptors.
fn extension_unit(descriptors: &[u8], guid: &[u8; 16]) -> Option<u8> {
    const CS_INTERFACE: u8 = 0x24;
    const EXTENSION_UNIT: u8 = 0x06;
    let mut rest = descriptors;
    while let [length, kind, ..] = *rest {
        let descriptor = rest.get(..usize::from(length))?;
        if kind == CS_INTERFACE
            && descriptor.get(2) == Some(&EXTENSION_UNIT)
            && descriptor.get(4..20) == Some(guid)
        {
            return Some(descriptor[3]);
        }
        rest = rest.get(usize::from(length).max(1)..)?;
    }
    None
}

impl ControlDevice for V4lDevice {
    fn identity(&self) -> String {
        match &self.usb_id {
            Some(id) => format!("{id} {}", self.card),
            None => self.card.clone(),
        }
    }

    fn model(&self) -> Option<&'static str> {
        self.kiyo_unit.map(|_| kiyo::NAME)
    }

    fn read(&mut self) -> Result<Vec<CameraControl>, ControlError> {
        let mut controls = Vec::new();
        self.ids.clear();
        let mut last = 0;
        loop {
            // SAFETY: plain numbers and byte arrays, for which zero is valid.
            let mut query: QueryControl = unsafe { std::mem::zeroed() };
            query.id = last | NEXT_CONTROL;
            match ioctl(&self.file, QUERY_CONTROL, &mut query) {
                Ok(()) => {}
                // The end of the list.
                Err(ControlError::Refused(_)) => break,
                Err(e) => return Err(e),
            }
            if query.id <= last {
                break;
            }
            last = query.id;

            let name = text(&query.name);
            let key = key_of(&name);
            let kind = match query.kind {
                TYPE_BOOLEAN => ControlKind::Toggle,
                TYPE_INTEGER if query.maximum > query.minimum => ControlKind::Slider {
                    min: query.minimum.into(),
                    max: query.maximum.into(),
                    step: query.step.max(1).into(),
                },
                TYPE_MENU => ControlKind::Menu(self.menu(&query)),
                _ => continue,
            };
            if query.flags & FLAGS_UNUSABLE != 0
                || key.is_empty()
                || HANDLED_ELSEWHERE.contains(&key.as_str())
                || self.is_unsafe(&key)
            {
                continue;
            }
            let kind = match kind {
                ControlKind::Menu(items) if key == AUTO_EXPOSURE => {
                    let name = |(value, name): (i64, String)| match value {
                        EXPOSURE_MANUAL => (value, "Manual".to_string()),
                        0 | 3 => (value, "Automatic".to_string()),
                        _ => (value, name),
                    };
                    ControlKind::Menu(items.into_iter().map(name).collect())
                }
                kind => kind,
            };
            let mut value = Value {
                id: query.id,
                value: 0,
            };
            let value = match ioctl(&self.file, GET_CONTROL, &mut value) {
                Ok(()) => Some(value.value.into()),
                Err(ControlError::Refused(_)) => None,
                Err(e) => return Err(e),
            };
            let (label, hover) = describe(&key).unwrap_or(("", ""));
            self.ids.push((key.clone(), query.id));
            controls.push(CameraControl {
                key,
                label: if label.is_empty() {
                    name
                } else {
                    label.to_string()
                },
                hover,
                kind,
                default: Some(query.default_value.into()),
                value,
                active: query.flags & FLAG_INACTIVE == 0,
                model_only: false,
            });
        }
        controls.sort_by_key(|c| {
            let place = ORDER.iter().position(|key| *key == c.key);
            place.unwrap_or(ORDER.len())
        });
        if self.kiyo_unit.is_some() {
            let manual = kiyo::is_manual(&controls);
            controls.extend(kiyo::controls(&self.sent, manual));
        }
        Ok(controls)
    }

    fn set(&mut self, key: &str, value: i64) -> Result<(), ControlError> {
        let own = self
            .kiyo_unit
            .and_then(|unit| Some((unit, kiyo::commands(key, value, &self.sent)?)));
        if let Some((unit, commands)) = own {
            for command in commands {
                self.send_to_kiyo(unit, command)?;
            }
            self.sent.insert(key.to_string(), value);
            return Ok(());
        }
        let known = self.ids.iter().find(|(k, _)| k == key);
        let Some((_, id)) = known.filter(|_| !self.is_unsafe(key)) else {
            return Err(ControlError::Refused("no such setting".to_string()));
        };
        let mut control = Value {
            id: *id,
            value: value.clamp(i32::MIN.into(), i32::MAX.into()) as i32,
        };
        ioctl(&self.file, SET_CONTROL, &mut control)?;
        if let (Some(unit), AUTO_EXPOSURE, EXPOSURE_MANUAL) = (self.kiyo_unit, key, value) {
            for key in kiyo::MANUAL_ONLY {
                let value = self.sent.get(key).copied();
                let commands = value.and_then(|v| kiyo::commands(key, v, &self.sent));
                for command in commands.unwrap_or_default() {
                    self.send_to_kiyo(unit, command)?;
                }
            }
        }
        Ok(())
    }

    fn save_to_camera(&mut self) -> Result<(), ControlError> {
        let unit = self
            .kiyo_unit
            .ok_or_else(|| ControlError::Refused("this camera cannot store them".to_string()))?;
        kiyo::SAVE
            .into_iter()
            .try_for_each(|command| self.send_to_kiyo(unit, command))
    }

    fn connection(&self) -> String {
        self.connection.clone()
    }

    fn restarts_stream(&self, key: &str) -> bool {
        self.kiyo_unit.is_some() && kiyo::RESTARTS_STREAM.contains(&key)
    }

    fn assume(&mut self, key: &str, value: i64) {
        if self.restarts_stream(key) {
            self.sent.insert(key.to_string(), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_match_the_kernel_headers() {
        assert_eq!(QUERY_CAPABILITY, 0x8068_5600);
        assert_eq!(GET_CONTROL, 0xC008_561B);
        assert_eq!(SET_CONTROL, 0xC008_561C);
        assert_eq!(QUERY_CONTROL, 0xC044_5624);
        assert_eq!(QUERY_MENU, 0xC02C_5625);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(EXTENSION, 0xC010_7521);
    }

    #[test]
    fn names_become_the_keys_v4l2_ctl_uses() {
        assert_eq!(key_of("Auto Exposure"), AUTO_EXPOSURE);
        assert_eq!(
            key_of("Exposure, Dynamic Framerate"),
            "exposure_dynamic_framerate"
        );
        assert_eq!(key_of("Exposure Time, Absolute"), "exposure_time_absolute");
    }

    #[test]
    fn extension_unit_is_found_by_its_guid() {
        let unit = |id: u8, guid: [u8; 16]| {
            let mut descriptor = vec![27, 0x24, 0x06, id];
            descriptor.extend(guid);
            descriptor.resize(27, 0);
            descriptor
        };
        // A device descriptor, another unit, then the one.
        let mut all = vec![18, 1];
        all.resize(18, 0);
        all.extend(unit(2, [7; 16]));
        all.extend(unit(6, kiyo::UNIT_GUID));
        assert_eq!(extension_unit(&all, &kiyo::UNIT_GUID), Some(6));
        assert_eq!(extension_unit(&all[..60], &kiyo::UNIT_GUID), None);
        assert_eq!(extension_unit(&[0, 0, 0], &kiyo::UNIT_GUID), None);
    }
}
