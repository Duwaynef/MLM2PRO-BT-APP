//! MLM2PRO USB (RNDIS) link detection.
//!
//! The unit's USB-C port is a USB gadget that presents RNDIS Ethernet
//! (`2207:0019 "rk3xxx"`): the MLM2PRO is the DHCP server and gateway of its
//! own `192.168.36.0/24` link at [`USB_DEVICE_IP`], and serves the same
//! FW 4.x data-plane ports as Wi-Fi mode (`:53560` CurveZMQ seed, `:32501`
//! RDC, `:64646`/`:64660` file transfer). See the `mlm2pro-usb` research
//! skill (`research/.agents/mlm2pro_usb/`) for the full forensic write-up.
//!
//! Detection is address-based: when this computer holds an IPv4 inside the
//! unit's subnet, the USB link is up and the unit is at [`USB_DEVICE_IP`].
//! A home router that happens to use the same subnet would also match; the
//! CurveZMQ seed probe in the handover is what actually verifies the device.

use std::net::Ipv4Addr;

/// The unit's own address on the USB link (DHCP server + gateway).
pub const USB_DEVICE_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 36, 1);

/// Whether `local` (this computer's address on an interface) sits on the
/// MLM2PRO USB subnet. The interface's own prefix is ignored: the unit always
/// serves /24, and any address inside it means the link is up.
pub fn local_on_usb_subnet(local: Ipv4Addr) -> bool {
    let o = local.octets();
    o[0] == 192 && o[1] == 168 && o[2] == 36
}

/// The device address when a USB link is present, else `None`.
pub fn detect_usb_device_ip() -> Option<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return None;
    };
    detect_usb_device_ip_in(
        ifaces
            .iter()
            .filter_map(|i| match &i.addr {
                if_addrs::IfAddr::V4(v4) => Some(v4.ip),
                if_addrs::IfAddr::V6(_) => None,
            }),
    )
}

/// Pure core of [`detect_usb_device_ip`], testable without a real interface.
pub fn detect_usb_device_ip_in(
    mut local_ipv4: impl Iterator<Item = Ipv4Addr>,
) -> Option<Ipv4Addr> {
    local_ipv4.any(local_on_usb_subnet).then_some(USB_DEVICE_IP)
}

/// The advice logged when no USB link was found. On macOS the OS itself lacks
/// the RNDIS driver, so the saved bridge choice decides the wording; on every
/// other OS the link comes from the kernel and a missing one means the cable.
pub fn missing_link_advice(
    on_macos: bool,
    bridge: crate::launch_monitor::mlm2pro::settings::UsbBridge,
) -> &'static str {
    use crate::launch_monitor::mlm2pro::settings::UsbBridge;
    if on_macos {
        match bridge {
            UsbBridge::TetherKit => {
                "macOS has no RNDIS driver: start TetherKit (Settings -> USB Bridge \
                 Setup has the commands), then connect again"
            }
            UsbBridge::BuiltIn => {
                "macOS has no RNDIS driver: start the built-in mlm2pro-usb-bridge \
                 (Settings -> USB Bridge Setup -> Start Bridge), then connect again"
            }
        }
    } else {
        "is the MLM2PRO plugged in with a data-capable USB-C cable?"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_membership() {
        assert!(local_on_usb_subnet(Ipv4Addr::new(192, 168, 36, 15)));
        assert!(local_on_usb_subnet(Ipv4Addr::new(192, 168, 36, 254)));
        assert!(!local_on_usb_subnet(Ipv4Addr::new(192, 168, 35, 1)));
        assert!(!local_on_usb_subnet(Ipv4Addr::new(192, 168, 37, 1)));
        assert!(!local_on_usb_subnet(Ipv4Addr::new(10, 0, 0, 5)));
    }

    #[test]
    fn detection_picks_the_device_address_only_for_a_link_address() {
        use std::net::Ipv4Addr as V;
        assert_eq!(
            detect_usb_device_ip_in([].into_iter()),
            None,
            "no interfaces: no link"
        );
        assert_eq!(
            detect_usb_device_ip_in([V::new(192, 168, 1, 20), V::new(10, 0, 0, 5)].into_iter()),
            None,
            "home LAN only: no link"
        );
        assert_eq!(
            detect_usb_device_ip_in([V::new(192, 168, 1, 20), V::new(192, 168, 36, 15)].into_iter()),
            Some(USB_DEVICE_IP),
            "a 192.168.36.x lease means the USB link is up"
        );
    }

    #[test]
    fn the_missing_link_advice_follows_the_platform_and_the_choice() {
        use crate::launch_monitor::mlm2pro::settings::UsbBridge;
        let other = missing_link_advice(false, UsbBridge::TetherKit);
        assert!(other.contains("data-capable"), "{other}");
        assert_eq!(other, missing_link_advice(false, UsbBridge::BuiltIn));

        let tether = missing_link_advice(true, UsbBridge::TetherKit);
        assert!(tether.contains("TetherKit"), "{tether}");
        let built_in = missing_link_advice(true, UsbBridge::BuiltIn);
        assert!(built_in.contains("mlm2pro-usb-bridge"), "{built_in}");
    }
}