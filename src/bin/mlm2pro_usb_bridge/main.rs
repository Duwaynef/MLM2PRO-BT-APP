//! `mlm2pro-usb-bridge` — a user-space RNDIS driver for the Rapsodo MLM2PRO
//! on macOS.
//!
//! macOS ships no RNDIS driver, so the MLM2PRO's USB-C network gadget
//! (`2207:0019`) produces no interface out of the box. This helper claims the
//! device with [nusb] (IOKit), speaks the public RNDIS protocol
//! (`rndis.rs`, clean-room from the protocol definitions the Linux kernel
//! carries), and bridges Ethernet frames between the USB bulk endpoints and
//! an `feth` fake-Ethernet pair + BPF (`macos_iface.rs`). The result is an
//! ordinary network interface carrying `192.168.36.0/24`, at which the MLM2PRO
//! app connector then talks its usual native protocol (the
//! `mlm2pro-usb` research skill documents the device).
//!
//! No code was taken from TetherKit or any other RNDIS implementation; the
//! protocol facts and the macOS mechanism were cross-checked against public
//! sources (see the module docs in `macos_iface.rs` and `rndis.rs`).
//!
//! Usage (needs root for the feth/BPF side; `--list` needs none):
//!
//! ```text
//! sudo mlm2pro-usb-bridge            # bridge at 192.168.36.100/24 (static)
//! sudo mlm2pro-usb-bridge --dhcp     # let the unit's DHCP server assign
//! mlm2pro-usb-bridge --list          # show connected devices
//! ```
//!
//! Status: experimental. The protocol core is unit-tested; the macOS glue
//! has not been run on hardware yet — if it misbehaves, the TetherKit option
//! (Settings -> USB Bridge Setup) is the proven fallback.
//!
//! [nusb]: https://docs.rs/nusb

#[cfg(any(test, target_os = "macos"))]
mod bridge;
#[cfg(target_os = "macos")]
mod macos_iface;
#[cfg(any(test, target_os = "macos"))]
mod rndis;
#[cfg(target_os = "macos")]
mod usb;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!(
        "mlm2pro-usb-bridge only runs on macOS: every other supported system \
         gets the MLM2PRO's USB network link from its built-in RNDIS driver."
    );
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = run() {
        eprintln!("mlm2pro-usb-bridge: {e}");
        std::process::exit(1);
    }
}

/// The bridge's shutdown flag. The signal handler cannot capture the `Arc`,
/// so the raw pointer of the live one is parked here before the handler is
/// installed; the `Arc` is owned by `run()` and lives until the process
/// exits, which outlives any signal.
#[cfg(target_os = "macos")]
static SHUTDOWN_RAW: std::sync::atomic::AtomicPtr<std::sync::atomic::AtomicBool> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

#[cfg(target_os = "macos")]
extern "C" fn on_signal(_sig: libc::c_int) {
    let ptr = SHUTDOWN_RAW.load(std::sync::atomic::Ordering::Relaxed);
    if !ptr.is_null() {
        unsafe {
            (*ptr).store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// The address this computer takes on the link. The unit is always
/// `192.168.36.1`; anything else in `/24` works, and the static address makes
/// the link come up without waiting for DHCP.
#[cfg(target_os = "macos")]
const DEFAULT_STATIC_IP: &str = "192.168.36.100";

#[cfg(target_os = "macos")]
fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `--list` needs no root and no device.
    if args.iter().any(|a| a == "--list") {
        let devices = usb::list_known();
        if devices.is_empty() {
            println!("no USB devices visible");
        }
        for (vid, pid, product) in devices {
            let mark = if vid == usb::MLM2PRO_VID && pid == usb::MLM2PRO_PID {
                "  <- MLM2PRO"
            } else {
                ""
            };
            println!("{vid:04x}:{pid:04x}  {product}{mark}");
        }
        return Ok(());
    }

    let vid = hex_arg(&args, "--vid").unwrap_or(usb::MLM2PRO_VID);
    let pid = hex_arg(&args, "--pid").unwrap_or(usb::MLM2PRO_PID);
    let dhcp = args.iter().any(|a| a == "--dhcp");
    let static_ip = args
        .iter()
        .position(|a| a == "--ip")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .unwrap_or(DEFAULT_STATIC_IP);

    if unsafe { libc::geteuid() } != 0 {
        return Err(
            "the feth/BPF side needs root - run with sudo (only --list works without)"
                .to_string(),
        );
    }
    let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    SHUTDOWN_RAW.store(
        std::sync::Arc::as_ptr(&shutdown) as *mut std::sync::atomic::AtomicBool,
        std::sync::atomic::Ordering::Relaxed,
    );
    unsafe {
        let handler = on_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
        // The Terminal window was closed: still remove the interfaces.
        libc::signal(libc::SIGHUP, handler);
    }

    // 1. USB: open, claim, run the RNDIS startup sequence.
    let mut device = usb::Usb::open(vid, pid)?;
    let info = match device.startup() {
        Ok(info) => info,
        Err(e) => {
            device.shutdown_rndis();
            return Err(e);
        }
    };
    println!(
        "MLM2PRO: RNDIS initialized (MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, \
         max transfer {})",
        info.device_mac[0],
        info.device_mac[1],
        info.device_mac[2],
        info.device_mac[3],
        info.device_mac[4],
        info.device_mac[5],
        info.max_transfer_size
    );

    // 2. macOS: feth pair + BPF + address.
    let (pair, mut link) = match macos_iface::create(
        info.device_mac,
        dhcp,
        static_ip,
        std::sync::Arc::clone(&shutdown),
    ) {
        Ok(ok) => ok,
        Err(e) => {
            device.shutdown_rndis();
            return Err(format!("macOS interface setup failed: {e}"));
        }
    };
    println!(
        "network: {} <-> {} (BPF on {}), unit at 192.168.36.1",
        pair.system, pair.driver, link.driver_if()
    );
    if dhcp {
        println!("waiting for the unit's DHCP server (may take up to a minute)...");
    } else {
        println!("address: {static_ip}/24 (static)");
    }
    println!("bridge up - Ctrl-C to stop");

    // 3. Bridge frames until shutdown. The clone keeps the flag's heap
    //    allocation alive for the whole run: `SHUTDOWN_RAW` points into it,
    //    and a signal may arrive at any moment.
    let source = link.clone();
    let sink = link.clone();
    let result = bridge::run_bridge(
        &mut device,
        source,
        sink,
        std::sync::Arc::clone(&shutdown),
    );

    // 4. Teardown, in the order that cannot wedge: stop the data paths,
    //    close BPF, destroy the feth pair, then RNDIS filter=0 + HALT.
    link.close();
    pair.destroy();
    device.shutdown_rndis();

    match result {
        Ok(()) => {
            println!("bridge stopped");
            Ok(())
        }
        Err(e) => Err(format!("bridge ended: {e}")),
    }
}

#[cfg(target_os = "macos")]
fn hex_arg(args: &[String], flag: &str) -> Option<u16> {
    let value = args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1))?;
    u16::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}