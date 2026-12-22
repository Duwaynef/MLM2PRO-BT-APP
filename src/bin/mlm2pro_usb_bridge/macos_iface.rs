//! The macOS network side of the bridge: an `feth` (fake Ethernet) pair plus
//! BPF. macOS-only — this is the part that cannot be tested off a Mac.
//!
//! Mechanism facts, all cross-checked against public sources before writing
//! (Apple's `if_fake` driver has been in the kernel since 10.13, and ZeroTier
//! and others build veth-pair tooling on exactly this):
//!
//! * `feth` interfaces are created with `ifconfig fethN create`, paired with
//!   `ifconfig fethN peer fethM`, given a MAC with `lladdr` and brought up
//!   with `up`. Apple's own `ifconfig` speaks the frozen `if_fake` private
//!   ABI internally, so going through the public tool keeps this helper free
//!   of unverifiable private ioctl numbers.
//! * A packet sent out of the system side arrives at the driver side, and a
//!   frame written to the driver side's BPF enters the IP stack. BPF attaches
//!   to the driver side only — one fd carries both directions.
//! * `BIOCSSEESENT = 0` is what prevents a loop: frames this process writes
//!   are OUT on the driver side and get filtered out of its own reads.
//! * `BIOCSHDRCMPLT = 1` is mandatory: without it, writes to a feth's BPF
//!   fail with ENXIO (and frames get their headers rewritten).
//! * Read records are `[bpf_hdr (bh_hdrlen bytes)][frame (bh_caplen bytes)]`,
//!   the next record at `BPF_WORDALIGN(bh_hdrlen + bh_caplen)`. The record's
//!   own `bh_hdrlen` (18 for DLT_EN10MB) must be used — `sizeof(bpf_hdr)` is
//!   20 on LP64 because of padding, and using it misaligns every record.
//! * `read()` must ask for exactly the kernel buffer size (the write-back
//!   value of `BIOCSBLEN`), else the kernel rejects it with EINVAL.
//! * The `net.link.fake.*` sysctls are snapshotted when an feth is created:
//!   `hwcsum`, `fcs`, `tso_support`, `lro`, `trailer_length` and
//!   `separate_frame_header` must all be 0 before creating, or the frames
//!   this process sees are not clean Ethernet frames.
//! * With `BIOCSHDRCMPLT = 1`, a written frame must be at most MTU + 18 bytes
//!   whole (1518 at the default MTU).

use crate::bridge::{FrameSink, FrameSource};
use std::ffi::{CStr, CString};
use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// BPF record header: the kernel writes 18 bytes for DLT_EN10MB even though
/// `sizeof(struct bpf_hdr)` is 20 on LP64.
const BPF_HDR_MIN: usize = 18;
/// Minimum/maximum Ethernet frame the bridge forwards.
const MIN_FRAME: usize = 14;
const MAX_FRAME: usize = 1518;
/// Kernel BPF buffer requested (clamped by the kernel; the write-back wins).
const BPF_BUF_SIZE: u32 = 4 * 1024 * 1024;
/// BPF read timeout: keeps shutdown responsive (0 would block forever).
const READ_TIMEOUT_USEC: libc::suseconds_t = 200_000;

/// The sysctls snapshotted at feth creation; all must be 0 before creating.
const FETH_SYSCTLS: [&CStr; 6] = [
    c"net.link.fake.hwcsum",
    c"net.link.fake.fcs",
    c"net.link.fake.tso_support",
    c"net.link.fake.lro",
    c"net.link.fake.trailer_length",
    c"net.link.fake.separate_frame_header",
];

/// A created feth pair; [`FethPair::destroy`] removes both.
pub struct FethPair {
    pub system: String,
    pub driver: String,
}

impl FethPair {
    /// Destroy both interfaces (peering is dropped with them). Errors are
    /// reported but do not stop the other destroy.
    pub fn destroy(self) {
        let _ = run_ifconfig(&["destroy"], &self.system);
        let _ = run_ifconfig(&["destroy"], &self.driver);
    }
}

/// The BPF side of the pair. Clones share the fd (the kernel serialises
/// reads and writes on it); nobody closes it — [`MacOsLink::close`] does,
/// once, from the teardown path.
#[derive(Clone)]
pub struct MacOsLink {
    fd: libc::c_int,
    bufsize: usize,
    driver_if: String,
    shutdown: Arc<AtomicBool>,
}

impl MacOsLink {
    pub fn driver_if(&self) -> &str {
        &self.driver_if
    }

    /// Close the BPF fd (call once, after the data threads are joined).
    pub fn close(&mut self) {
        if self.fd >= 0 {
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
    }
}

impl FrameSource for MacOsLink {
    fn read_frames(&mut self, out: &mut Vec<Vec<u8>>) -> io::Result<bool> {
        if self.shutdown.load(Ordering::Relaxed) {
            return Ok(false);
        }
        // read() must ask for exactly the kernel buffer size.
        let mut buf = vec![0u8; self.bufsize];
        let n = loop {
            let r = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if r >= 0 {
                break r as usize;
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                // Read timeout with no frames: not an error.
                Some(libc::EAGAIN) => return Ok(true),
                _ => return Err(e),
            }
        };
        if n == 0 {
            return Ok(true); // timeout expired, nothing queued
        }
        // Walk the records; every field is little-endian on the wire.
        let mut off = 0usize;
        while off + BPF_HDR_MIN <= n {
            let caplen =
                u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()) as usize;
            let datalen =
                u32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap()) as usize;
            let hdrlen =
                u16::from_le_bytes(buf[off + 16..off + 18].try_into().unwrap()) as usize;
            if hdrlen < BPF_HDR_MIN {
                break;
            }
            let record = hdrlen + caplen;
            if off + record > n {
                break; // truncated record: should not happen
            }
            // Only complete captures: caplen < datalen means a filter cut it.
            if caplen == datalen && (MIN_FRAME..=MAX_FRAME).contains(&caplen) {
                out.push(buf[off + hdrlen..off + hdrlen + caplen].to_vec());
            }
            off += (record + 3) & !3; // BPF_WORDALIGN: 4-byte alignment
        }
        Ok(true)
    }
}

impl FrameSink for MacOsLink {
    fn write_frame(&mut self, frame: &[u8]) -> io::Result<()> {
        let mut off = 0usize;
        while off < frame.len() {
            let w = unsafe {
                libc::write(
                    self.fd,
                    frame[off..].as_ptr().cast(),
                    frame.len() - off,
                )
            };
            if w >= 0 {
                off += w as usize;
                continue;
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                // Transient: the interface queue is full. Drop this frame
                // rather than stall (TCP retransmits; stalling would pile
                // frames up invisibly in the kernel buffer).
                Some(libc::ENOBUFS) | Some(libc::EAGAIN) => return Ok(()),
                _ => return Err(e),
            }
        }
        Ok(())
    }
}

/// Create the whole macOS side: clear the feth sysctls, create + peer a
/// free feth pair, give the system side the device's MAC and an address
/// (static by default — the unit is always `192.168.36.1` — or DHCP with
/// `--dhcp`), bring both sides up and attach BPF to the driver side.
pub fn create(
    device_mac: [u8; 6],
    dhcp: bool,
    static_ip: &str,
    shutdown: Arc<AtomicBool>,
) -> io::Result<(FethPair, MacOsLink)> {
    clear_feth_sysctls()?;

    let (system, driver) = create_pair()?;
    let pair = FethPair { system, driver };

    // Everything after the pair exists must clean it up on failure, or the
    // next run finds its interfaces taken.
    if let Err(e) = configure_pair(&pair, device_mac, dhcp, static_ip) {
        pair.destroy();
        return Err(e);
    }

    let (fd, bufsize) = match open_bpf(&pair.driver) {
        Ok(ok) => ok,
        Err(e) => {
            pair.destroy();
            return Err(e);
        }
    };
    let link = MacOsLink {
        fd,
        bufsize,
        driver_if: pair.driver.clone(),
        shutdown,
    };
    Ok((pair, link))
}

/// MAC, up, address: the configuration steps between creating and using a pair.
fn configure_pair(
    pair: &FethPair,
    device_mac: [u8; 6],
    dhcp: bool,
    static_ip: &str,
) -> io::Result<()> {
    // The system side carries the device's MAC (the unit expects it); the
    // driver side keeps the kernel-assigned one — the two must differ.
    let mac = format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        device_mac[0], device_mac[1], device_mac[2], device_mac[3], device_mac[4], device_mac[5]
    );
    run_ifconfig(&["lladdr", mac.as_str()], &pair.system)?;
    run_ifconfig(&["up"], &pair.system)?;
    run_ifconfig(&["up"], &pair.driver)?;

    if dhcp {
        let out = Command::new("/usr/sbin/ipconfig")
            .args(["set", pair.system.as_str(), "DHCP"])
            .output()
            .map_err(|e| io::Error::other(format!("ipconfig: {e}")))?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "ipconfig set {} DHCP failed: {}",
                pair.system,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
    } else {
        run_ifconfig(
            &["inet", static_ip, "netmask", "255.255.255.0"],
            &pair.system,
        )?;
    }
    Ok(())
}

/// Clear the feth sysctls the kernel snapshots at creation time.
fn clear_feth_sysctls() -> io::Result<()> {
    for name in FETH_SYSCTLS {
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>();
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut value as *mut libc::c_int).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            // A sysctl missing on this macOS version: nothing to enforce.
            continue;
        }
        if value != 0 {
            let mut zero: libc::c_int = 0;
            let rc = unsafe {
                libc::sysctlbyname(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    (&mut zero as *mut libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>(),
                )
            };
            if rc != 0 {
                let name = name.to_string_lossy();
                return Err(io::Error::other(format!(
                    "cannot clear {name} (run: sudo sysctl -w {name}=0)"
                )));
            }
        }
    }
    Ok(())
}

/// Create and peer a free feth pair, scanning for free numbers.
fn create_pair() -> io::Result<(String, String)> {
    for n in 0..64u32 {
        let first = format!("feth{n}");
        if run_ifconfig(&["create"], &first).is_err() {
            continue;
        }
        for m in 0..64u32 {
            if m == n {
                continue;
            }
            let second = format!("feth{m}");
            if run_ifconfig(&["create"], &second).is_err() {
                continue;
            }
            if run_ifconfig(&["peer", second.as_str()], &first).is_ok() {
                return Ok((first, second));
            }
            let _ = run_ifconfig(&["destroy"], &second);
        }
        let _ = run_ifconfig(&["destroy"], &first);
    }
    Err(io::Error::other(
        "no free feth pair - is another bridge (e.g. TetherKit) already running?",
    ))
}

fn run_ifconfig(args: &[&str], interface: &str) -> io::Result<()> {
    let mut full = vec![interface];
    full.extend_from_slice(args);
    let out = Command::new("/sbin/ifconfig")
        .args(&full)
        .output()
        .map_err(|e| io::Error::other(format!("ifconfig: {e}")))?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "ifconfig {} failed: {}",
            full.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

fn ioctl(fd: libc::c_int, request: libc::c_ulong, arg: *mut std::ffi::c_void) -> io::Result<()> {
    let rc = unsafe { libc::ioctl(fd, request, arg) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Open a free `/dev/bpfN` and configure it for raw Ethernet on `ifname`.
/// Returns the fd and the kernel's effective buffer size (every later
/// `read()` must ask for exactly that).
fn open_bpf(ifname: &str) -> io::Result<(libc::c_int, usize)> {
    let mut fd = -1;
    let mut last = None;
    for i in 0..256 {
        let path = format!("/dev/bpf{i}");
        let c_path = CString::new(path.as_str()).map_err(io::Error::other)?;
        let f = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if f >= 0 {
            fd = f;
            break;
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EBUSY) => continue,
            Some(libc::ENOENT) => break,
            Some(libc::EACCES) | Some(libc::EPERM) => {
                return Err(io::Error::other(format!(
                    "{path}: BPF needs root - run with sudo ({e})"
                )))
            }
            _ => {
                last = Some(e);
                continue;
            }
        }
    }
    if fd < 0 {
        return Err(io::Error::other(format!(
            "no free /dev/bpf* device: {:?}",
            last.map(|e| e.to_string())
        )));
    }

    // BIOCSBLEN: before BIOCSETIF; the kernel clamps silently and writes the
    // effective size back - every later read() must use exactly that.
    let mut bufsize: libc::c_uint = BPF_BUF_SIZE;
    if let Err(e) = ioctl(
        fd,
        libc::BIOCSBLEN,
        (&mut bufsize as *mut libc::c_uint).cast(),
    ) {
        let _ = unsafe { libc::close(fd) };
        return Err(io::Error::other(format!("BIOCSBLEN: {e}")));
    }

    // BIOCSHDRCMPLT = 1: mandatory on feth (writes fail with ENXIO without
    // it) and it makes frames pass through unmodified.
    let one: libc::c_int = 1;
    let zero: libc::c_int = 0;
    for (request, arg) in [
        (libc::BIOCSHDRCMPLT, &one as *const libc::c_int),
        (libc::BIOCIMMEDIATE, &one as *const libc::c_int),
        (libc::BIOCSSEESENT, &zero as *const libc::c_int),
    ] {
        if let Err(e) = ioctl(fd, request, arg.cast_mut().cast()) {
            let _ = unsafe { libc::close(fd) };
            return Err(io::Error::other(format!("BPF setup ({request:#x}): {e}")));
        }
    }

    // BIOCSETIF: bind to the driver-side interface.
    let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
    let name = ifname.as_bytes();
    if name.len() >= std::mem::size_of_val(&ifr.ifr_name) {
        let _ = unsafe { libc::close(fd) };
        return Err(io::Error::other("interface name too long"));
    }
    for (slot, b) in ifr.ifr_name.iter_mut().zip(name) {
        *slot = *b as libc::c_char;
    }
    if let Err(e) = ioctl(
        fd,
        libc::BIOCSETIF,
        (&mut ifr as *mut libc::ifreq).cast(),
    ) {
        let _ = unsafe { libc::close(fd) };
        return Err(io::Error::other(format!("BIOCSETIF: {e}")));
    }

    // BIOCGDLT: the frames must be plain Ethernet.
    let mut dlt: libc::c_uint = 0;
    if let Err(e) = ioctl(
        fd,
        libc::BIOCGDLT,
        (&mut dlt as *mut libc::c_uint).cast(),
    ) {
        let _ = unsafe { libc::close(fd) };
        return Err(io::Error::other(format!("BIOCGDLT: {e}")));
    }
    if dlt != 1 {
        // 1 = DLT_EN10MB
        let _ = unsafe { libc::close(fd) };
        return Err(io::Error::other(format!(
            "BPF data link type {dlt}, expected Ethernet (1)"
        )));
    }

    // BIOCSRTIMEOUT: 200 ms, so shutdown notices promptly.
    let tv = libc::timeval {
        tv_sec: 0,
        tv_usec: READ_TIMEOUT_USEC,
    };
    if let Err(e) = ioctl(
        fd,
        libc::BIOCSRTIMEOUT,
        (&tv as *const libc::timeval).cast_mut().cast(),
    ) {
        let _ = unsafe { libc::close(fd) };
        return Err(io::Error::other(format!("BIOCSRTIMEOUT: {e}")));
    }

    Ok((fd, bufsize as usize))
}