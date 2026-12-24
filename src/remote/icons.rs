//! The user icons folder: PNG or SVG icons next to the settings file, in
//! `RemoteIcons/` beside `Settings.json`.
//!
//! The rules: **names only, never paths**. The folder is found from the
//! settings directory; a card carries an icon *name* (the bare file name —
//! the `user/<name>` prefix the phone page once wrote still reads), the
//! code resolves the name inside the folder, and nothing that exposes the
//! folder's path ever leaves this module — not to the settings file, not to
//! the phone page, not to a log. Limits keep the folder sane: at most 32
//! icons, at most 256 KiB each, PNG at most 512x512 pixels (SVG is size-
//! checked only). A name that is not exactly `letters/digits/-/_` plus a
//! `.png`/`.svg` extension is not an icon — no separators, no `..`, no
//! leading dot — and the loader re-checks the resolved path stays inside
//! the folder.

use std::path::{Path, PathBuf};

/// The most user icons the folder may hold.
pub const MAX_USER_ICONS: usize = 32;
/// The most bytes one icon file may hold.
pub const MAX_ICON_BYTES: u64 = 256 * 1024;
/// The most pixels one side of a PNG may have.
pub const MAX_ICON_DIMENSION: u32 = 512;

/// The icons folder beside the settings file.
pub fn icons_dir() -> PathBuf {
    icons_dir_in(&crate::settings::resolve_data_dir())
}

/// The icons folder under a given base (the settings directory).
pub fn icons_dir_in(base: &Path) -> PathBuf {
    base.join("RemoteIcons")
}

/// Whether `stem` is a device name Windows reserves (CON, PRN, AUX, NUL,
/// COM1-9, LPT1-9). Such a stem is never a usable icon name: on Windows it
/// resolves to a device, not a file.
fn reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(upper.as_bytes()[3], b'1'..=b'9')
}

/// Whether `name` is a usable icon name: 1..=32 characters of
/// letters, digits, `-` and `_`, plus a `.png` or `.svg` extension. Never a
/// path: no separators, no `..`, no leading dot, and never a reserved device
/// stem (CON, NUL, COM1, ...).
pub fn valid_name(name: &str) -> bool {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem, ext.to_ascii_lowercase()),
        None => return false,
    };
    if ext != "png" && ext != "svg" {
        return false;
    }
    if stem.is_empty() || stem.len() > 32 {
        return false;
    }
    if reserved_stem(stem) {
        return false;
    }
    stem.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The user icon names in the folder, sorted, at most [`MAX_USER_ICONS`].
/// Names only — the caller never sees a path.
pub fn list_icons() -> Vec<String> {
    list_icons_in(&icons_dir())
}

/// [`list_icons`] under a given folder.
pub fn list_icons_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_name(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() > MAX_ICON_BYTES {
            continue;
        }
        names.push(name);
    }
    names.sort();
    names.truncate(MAX_USER_ICONS);
    names
}

/// Load one user icon by name. The name is validated first and the resolved
/// path is checked to stay inside the folder, so a hand-planted symlink
/// cannot read outside it. `None` when the name is not usable, the file is
/// gone, too big, or not a readable PNG/SVG of the right size.
///
/// One form is written (the bare file name); the `user/` prefix the phone
/// page once stored still reads, so both resolve the same file.
pub fn load_icon(name: &str) -> Option<Vec<u8>> {
    load_icon_in(&icons_dir(), name)
}

/// [`load_icon`] under a given folder.
pub fn load_icon_in(dir: &Path, name: &str) -> Option<Vec<u8>> {
    let name = name.strip_prefix("user/").unwrap_or(name);
    if !valid_name(name) {
        return None;
    }
    let path = dir.join(name);
    // The resolved path must stay inside the resolved folder.
    let canonical_dir = dir.canonicalize().ok()?;
    let canonical = path.canonicalize().ok()?;
    if !canonical.starts_with(&canonical_dir) {
        return None;
    }
    // Size-check from the metadata before reading, so a planted huge file is
    // never loaded into memory in full just to be refused afterwards.
    let meta = std::fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > MAX_ICON_BYTES {
        return None;
    }
    let bytes = std::fs::read(&canonical).ok()?;
    if bytes.len() as u64 > MAX_ICON_BYTES {
        return None;
    }
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "png" => {
            // Dimensions come from the header only; a corrupt or huge image
            // is refused here rather than decoded.
            let (w, h) = image::image_dimensions(&canonical).ok()?;
            if w > MAX_ICON_DIMENSION || h > MAX_ICON_DIMENSION || w == 0 || h == 0 {
                return None;
            }
            Some(bytes)
        }
        "svg" => {
            // An XML sniff: the first bytes must open an `<svg` element.
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
            if head.contains("<svg") {
                Some(bytes)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdirs::TempDirGuard;
    use std::fs;

    /// A minimal valid 1x1 grey PNG, built here (the image crate checks
    /// the header and the chunk CRCs, so the bytes must be real).
    fn tiny_png() -> Vec<u8> {
        vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // signature
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR, 13 bytes
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
            0x08, 0x00, 0x00, 0x00, 0x00, // 8-bit grey
            0x3A, 0x7E, 0x9B, 0x55, // IHDR CRC
            0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, // IDAT, 10 bytes
            0x78, 0x9C, 0x63, 0x60, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x48, 0xAF, 0xA4,
            0x71, // IDAT CRC
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, // IEND
            0xAE, 0x42, 0x60, 0x82, // IEND CRC
        ]
    }

    #[test]
    fn names_are_checked_to_the_letter() {
        assert!(valid_name("my_icon.png"));
        assert!(valid_name("a1-B2.svg"));
        assert!(valid_name("name.PNG"));
        assert!(!valid_name(""));
        assert!(!valid_name(".hidden.png"));
        assert!(!valid_name("../escape.png"));
        assert!(!valid_name("sub/dir.png"));
        assert!(!valid_name("dir\\win.png"));
        assert!(!valid_name("space name.png"));
        assert!(!valid_name("icon.exe"));
        assert!(!valid_name("icon.png.exe"));
        assert!(!valid_name(&format!("{}{}", "x".repeat(33), ".png")));
        assert!(valid_name(&format!("{}{}", "x".repeat(32), ".png")));
    }

    #[test]
    fn reserved_device_stems_are_not_icon_names() {
        // Windows device names resolve to a device, not a file: never icons.
        for name in [
            "CON.png", "con.png", "NUL.svg", "PRN.png", "AUX.svg", "COM1.png", "lpt9.svg",
        ] {
            assert!(!valid_name(name), "{name} must be refused");
        }
        // COM10 / LPT10 are not reserved (only 1-9), and ordinary names pass.
        assert!(valid_name("COM10.png"));
        assert!(valid_name("LPT10.svg"));
        assert!(valid_name("console.png"));
        assert!(valid_name("nul_icon.png"));
    }

    #[test]
    fn the_folder_lists_only_valid_icons_under_the_limit() {
        let guard = TempDirGuard::new("remote-icons");
        let dir = icons_dir_in(guard.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("good.svg"), b"<svg xmlns='x'></svg>").unwrap();
        fs::write(dir.join("bad name.png"), b"not checked").unwrap();
        fs::write(dir.join("evil.exe"), b"no").unwrap();
        fs::write(dir.join("dot.png"), b"x").unwrap();
        fs::create_dir(dir.join("sub.png")).unwrap();
        // Over the size limit.
        fs::write(dir.join("big.svg"), vec![b'<'; MAX_ICON_BYTES as usize + 1]).unwrap();
        let names = list_icons_in(&dir);
        assert_eq!(names, ["dot.png", "good.svg"]);
    }

    #[test]
    fn loading_checks_the_file_and_stays_inside_the_folder() {
        let guard = TempDirGuard::new("remote-load");
        let dir = icons_dir_in(guard.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ok.png"), tiny_png()).unwrap();
        fs::write(dir.join("ok.svg"), b"<svg></svg>").unwrap();
        fs::write(dir.join("fake.svg"), b"not svg at all").unwrap();
        fs::write(dir.join("huge.png"), vec![0u8; MAX_ICON_BYTES as usize + 1]).unwrap();
        assert!(load_icon_in(&dir, "ok.png").is_some());
        assert!(load_icon_in(&dir, "ok.svg").is_some());
        assert!(load_icon_in(&dir, "fake.svg").is_none());
        assert!(load_icon_in(&dir, "huge.png").is_none());
        assert!(load_icon_in(&dir, "gone.png").is_none());
        assert!(load_icon_in(&dir, "../outside.png").is_none());
    }

    #[test]
    fn both_icon_forms_read_the_same_file() {
        // One form is written (the bare name); the `user/` prefix the phone
        // page once stored still reads the same icon.
        let guard = TempDirGuard::new("remote-both-forms");
        let dir = icons_dir_in(guard.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("flag.png"), tiny_png()).unwrap();
        assert!(load_icon_in(&dir, "flag.png").is_some());
        assert!(load_icon_in(&dir, "user/flag.png").is_some());
        // The prefix does not smuggle a path: anything after it still has
        // to be a valid bare name.
        assert!(load_icon_in(&dir, "user/../flag.png").is_none());
        assert!(load_icon_in(&dir, "user/user/flag.png").is_none());
    }

    #[test]
    fn a_symlink_outside_the_folder_is_refused() {
        let guard = TempDirGuard::new("remote-symlink");
        let dir = icons_dir_in(guard.path());
        fs::create_dir_all(&dir).unwrap();
        let outside = guard.path().join("secret.png");
        fs::write(&outside, tiny_png()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, dir.join("linked.png")).unwrap();
            assert!(load_icon_in(&dir, "linked.png").is_none());
        }
    }
}
