//! The one way the app opens something outside itself.
//!
//! Every link, the update page, the release page and a shot folder go
//! through here and nowhere else, so a test copy or a GUI session can never
//! spawn the user's real browser or file manager: with
//! `MLM2PRO_NO_EXTERNAL_OPEN` set — or always in a test build — the helper
//! only logs that it suppressed the open. The log line carries the kind,
//! never the URL or the path, which can hold personal data.

use std::path::Path;

use crate::logger::AppLogger;

/// Suppressed: every test build, or any run with the switch set.
fn suppressed() -> bool {
    cfg!(test) || std::env::var_os("MLM2PRO_NO_EXTERNAL_OPEN").is_some()
}

/// Open a URL in the user's default browser — unless suppressed.
///
/// `logger` may be `None` where a render helper has no context at hand; the
/// open is suppressed there too, only the log line is skipped.
pub fn open_url(logger: Option<&AppLogger>, url: &str) -> std::io::Result<()> {
    if suppressed() {
        if let Some(l) = logger {
            l.info("external open suppressed: url");
        }
        return Ok(());
    }
    open::that(url)
}

/// Open a path (a shot folder) in the file manager — unless suppressed.
pub fn open_path(logger: Option<&AppLogger>, path: &Path) -> std::io::Result<()> {
    if suppressed() {
        if let Some(l) = logger {
            l.info("external open suppressed: path");
        }
        return Ok(());
    }
    open::that_detached(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The suppression decides from the build and the switch alone.
    #[test]
    fn a_test_build_always_suppresses() {
        assert!(suppressed());
        // Nothing reaches the browser or the file manager, logger or not:
        // both kinds return Ok without spawning anything.
        assert!(open_url(None, "https://example.invalid/never").is_ok());
        assert!(open_url(None, "https://example.invalid/never").is_ok());
        let dir = crate::testdirs::TempDirGuard::new("external-suppressed");
        assert!(open_path(None, dir.path()).is_ok());
    }

    /// Every external open in the app goes through this module. A direct
    /// `open::that` — or an opener command — anywhere else in `src/` would
    /// launch the user's real browser or file manager from a test copy, so
    /// the scan fails the build on it. (This file is the one exception: it
    /// is the helper itself.)
    #[test]
    fn every_external_open_goes_through_the_helper() {
        const FORBIDDEN: &[&str] = &[
            "open::that",
            "use open::",
            "extern crate open",
            "xdg-open",
            "kde-open",
            "sensible-browser",
            "x-www-browser",
            "Command::new(\"open\"",
            "Command::new(\"explorer\"",
            "Command::new(\"cmd\"",
            // No trailing quote on these two, so the needle matches the
            // spawn whatever follows the name. A bare "gio" would hit
            // ordinary words like "region" in comments and tests.
            "Command::new(\"gio",
            "Command::new(\"kde-open5",
            "webbrowser",
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders: Vec<String> = Vec::new();
        scan(&src, &src, FORBIDDEN, &mut offenders);
        assert!(
            offenders.is_empty(),
            "external opens outside external.rs — route them through \
             crate::external: {}",
            offenders.join("; ")
        );
    }

    fn scan(
        dir: &std::path::Path,
        root: &std::path::Path,
        needles: &[&str],
        out: &mut Vec<String>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan(&path, root, needles, out);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            // The helper itself is allowed to use the crate it wraps.
            if path == root.join("external.rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for (i, line) in text.lines().enumerate() {
                if needles.iter().any(|n| line.contains(n)) {
                    out.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                }
            }
        }
    }
}
