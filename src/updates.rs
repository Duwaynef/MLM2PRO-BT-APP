//! Looks for new releases on GitHub and installs them in place.
//!
//! Stable releases are tagged `v<major>.<minor>.<patch>`, preview builds
//! `preview-<major>-<minor>-<patch>-<build>`. Previews must never contain a
//! dot: the old Windows app (1.x) ignores GitHub's prerelease flag, but cannot
//! parse a version without dots.
//!
//! An update is downloaded and unpacked next to the installed app, so putting
//! it in place is a mere rename. [`start_installed_update`] then starts it, at
//! the very end of `main`.

use crate::logger::AppLogger;
use crate::settings::UpdateChannel;
use crate::state::UpdateInstallState;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const USER_AGENT: &str = "MLM2PRO-BT-APP";
const SHA256SUMS: &str = "SHA256SUMS.txt";
/// Give up on a download after this long without any data.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// Bytes between two progress reports.
const PROGRESS_STEP: u64 = 512 * 1024;
/// Start of the name of the folder an update is prepared in.
const STAGING_PREFIX: &str = ".mlm2pro-update-";
/// Staging folders older than this are left over from a crash.
const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

// ── Versions ───────────────────────────────────────────────────────────────

/// Version of a release. The previews of a version come before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// Build number of a preview, `None` for a stable release.
    pub preview: Option<u32>,
}

impl Ord for AppVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let key = |v: &Self| {
            let stable = v.preview.is_none();
            (v.major, v.minor, v.patch, stable, v.preview.unwrap_or(0))
        };
        key(self).cmp(&key(other))
    }
}

impl PartialOrd for AppVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `None` for anything that is neither a stable nor a preview release.
pub fn parse_release_tag(tag: &str) -> Option<AppVersion> {
    /// `str::parse` alone would accept a sign.
    fn numbers(text: &str, separator: char) -> Option<Vec<u32>> {
        let number = |part: &str| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        };
        text.split(separator).map(number).collect()
    }

    const PREVIEW: &str = "preview-";
    let tag = tag.trim();
    if let Some((prefix, rest)) = tag.split_at_checked(PREVIEW.len()) {
        if prefix.eq_ignore_ascii_case(PREVIEW) {
            return match numbers(rest, '-')?[..] {
                [major, minor, patch, build] => Some(AppVersion {
                    major,
                    minor,
                    patch,
                    preview: Some(build),
                }),
                _ => None,
            };
        }
    }
    let version = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    let (major, minor, patch) = match numbers(version, '.')?[..] {
        [major, minor] => (major, minor, 0),
        // The old Windows app had four parts.
        [major, minor, patch] | [major, minor, patch, _] => (major, minor, patch),
        _ => return None,
    };
    Some(AppVersion {
        major,
        minor,
        patch,
        preview: None,
    })
}

/// Tag this app was released as. `None` if it was built from anything else.
pub fn current_build_tag() -> Option<&'static str> {
    // Set by `build.rs`.
    Some(env!("MLM2PRO_RELEASE_TAG")).filter(|tag| !tag.is_empty())
}

pub fn is_preview_build() -> bool {
    current_build_tag()
        .and_then(parse_release_tag)
        .is_some_and(|version| version.preview.is_some())
}

pub fn current_app_version() -> AppVersion {
    current_build_tag()
        .and_then(parse_release_tag)
        .or_else(|| parse_release_tag(env!("CARGO_PKG_VERSION")))
        .expect("Cargo.toml has a three-part version")
}

/// Whether a release tag and a version display name the same version: the
/// tag carries the leading `v` the display does not, and case differs between
/// the two sources. Used wherever a page names the update it saw.
pub fn same_version(tag: &str, display: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .trim_start_matches(['V'])
            .to_lowercase()
    };
    !norm(tag).is_empty() && norm(tag) == norm(display)
}

/// The preview's tag, or the plain version of a stable release.
pub fn current_version_display() -> String {
    match current_build_tag() {
        Some(tag) if is_preview_build() => tag.to_string(),
        _ => env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// The plain-text build line the Debug section shows: the version, the
/// preview number when the release workflow built a preview tag, and the
/// "(local build)" mark when nothing was tagged. It reads the very source
/// the update check reads ([`current_build_tag`], [`parse_release_tag`]), so
/// the line and the update check can never disagree: a build that was not
/// tagged never claims a preview number it is not.
pub fn build_line() -> String {
    build_line_from(current_build_tag())
}

/// [`build_line`] for an explicit tag (`None` for a build nothing was tagged
/// as): the shape the Debug section shows, and what the tests pin down.
pub fn build_line_from(tag: Option<&str>) -> String {
    let parsed = tag.and_then(parse_release_tag);
    let version = parsed
        .or_else(|| parse_release_tag(env!("CARGO_PKG_VERSION")))
        .expect("Cargo.toml has a three-part version");
    let base = format!("{}.{}.{}", version.major, version.minor, version.patch);
    match parsed {
        Some(parsed) if parsed.preview.is_some() => {
            format!("Build: {base} preview {}", parsed.preview.unwrap_or(0))
        }
        Some(_) => format!("Build: {base}"),
        None => format!("Build: {base} (local build)"),
    }
}

// ── Looking for updates ────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub html_url: Option<String>,
    pub tag_name: Option<String>,
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

/// A release newer than this app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub tag_name: String,
    /// Release page, for installing it by hand.
    pub html_url: String,
    /// The archive for this computer, if the release has one.
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub sha256sums_url: Option<String>,
    pub body: Option<String>,
    pub is_prerelease: bool,
}

impl UpdateInfo {
    fn new(release: GitHubRelease, version: AppVersion, asset_name: Option<&str>) -> Self {
        let asset = |name: &str| release.assets.iter().find(|a| a.name == name);
        let archive = asset_name.and_then(asset);
        Self {
            asset_name: archive.map(|a| a.name.clone()),
            asset_url: archive.map(|a| a.browser_download_url.clone()),
            sha256sums_url: asset(SHA256SUMS).map(|a| a.browser_download_url.clone()),
            tag_name: release.tag_name.unwrap_or_default(),
            html_url: release.html_url.unwrap_or_default(),
            body: release.body,
            is_prerelease: release.prerelease || version.preview.is_some(),
        }
    }

    /// Whether the app can install it, rather than the user.
    pub fn can_self_update(&self) -> bool {
        self.asset_url.is_some() && self.sha256sums_url.is_some()
    }
}

/// The archive `.github/workflows/release.yml` publishes for this computer.
pub fn expected_asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mlm2pro-bt-app-macos-arm64.tar.gz"),
        ("macos", "x86_64") => Some("mlm2pro-bt-app-macos-x86_64.tar.gz"),
        ("linux", "x86_64") => Some("mlm2pro-bt-app-linux-x86_64.tar.gz"),
        ("windows", "x86_64") => Some("mlm2pro-bt-app-windows-x86_64.zip"),
        _ => None,
    }
}

/// What a check found on the channel in force.
#[derive(Debug, Clone, PartialEq)]
pub enum ChannelCheck {
    /// A newer release on the channel.
    Update(UpdateInfo),
    /// This is the newest release the channel has.
    UpToDate,
    /// The channel has no release to offer: the stable channel before its
    /// first full release. Never read as "up to date" — the user is not
    /// behind, the channel is simply empty.
    NoReleaseOnChannel,
}

/// The newest release that is newer than `current`.
fn select_best_update(
    releases: Vec<GitHubRelease>,
    current: &AppVersion,
    include_previews: bool,
) -> Option<(AppVersion, GitHubRelease)> {
    releases
        .into_iter()
        .filter(|release| !release.draft && (include_previews || !release.prerelease))
        .filter_map(|release| Some((parse_release_tag(release.tag_name.as_deref()?)?, release)))
        .filter(|(version, _)| include_previews || version.preview.is_none())
        .filter(|(version, _)| version > current)
        .max_by_key(|(version, _)| *version)
}

/// What a check reports when nothing on the channel is newer than this app.
/// The preview channel offers every tag it carries, so nothing newer simply
/// means up to date. The stable channel is up to date when it holds a full
/// release the user already has — and only empty when it holds no full
/// release to offer at all. (`select_best_update` returns `None` for both
/// "nothing newer" and "the channel is empty"; reading both as empty told a
/// stable user on the newest full release that no stable release exists.)
fn no_newer_outcome(releases: &[GitHubRelease], include_previews: bool) -> ChannelCheck {
    if include_previews {
        return ChannelCheck::UpToDate;
    }
    // The same releases the stable channel would offer were one of them
    // newer: not draft, not a preview, a tag that parses to a full version.
    let holds_full = releases.iter().any(|release| {
        !release.draft
            && !release.prerelease
            && release
                .tag_name
                .as_deref()
                .and_then(parse_release_tag)
                .is_some_and(|version| version.preview.is_none())
    });
    if holds_full {
        ChannelCheck::UpToDate
    } else {
        ChannelCheck::NoReleaseOnChannel
    }
}

/// The channel's outcome: the newest release of it that is newer than this
/// app, or what the channel holds instead. The preview channel offers
/// preview and full tags alike; the stable channel only full releases, and
/// says so when it has none — an empty channel is not "up to date".
pub async fn check_for_updates(
    owner: &str,
    repo: &str,
    channel: UpdateChannel,
    logger: &AppLogger,
) -> Result<ChannelCheck, String> {
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases?per_page=100");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(describe)?;
    let releases: Vec<GitHubRelease> = get(&client, &url)
        .await?
        .json()
        .await
        .map_err(|e| format!("GitHub's answer makes no sense ({})", describe(e)))?;

    let include_previews = channel.offers_previews();
    // When nothing is newer, the outcome depends on what the channel holds:
    // decided from the list before the selection consumes it.
    let no_newer = no_newer_outcome(&releases, include_previews);
    let Some((version, release)) =
        select_best_update(releases, &current_app_version(), include_previews)
    else {
        match &no_newer {
            ChannelCheck::UpToDate => logger.debug("No updates found."),
            _ => logger.debug("No stable release on this channel."),
        }
        return Ok(no_newer);
    };
    for asset in &release.assets {
        logger.debug(format!("Asset: {} ({} bytes)", asset.name, asset.size));
    }
    let update = UpdateInfo::new(release, version, expected_asset_name());
    logger.info(format!("Update available: {}", update.tag_name));
    if let Some(body) = &update.body {
        logger.debug(format!("Release notes:\n{body}"));
    }
    Ok(ChannelCheck::Update(update))
}

/// The error with its causes, which `reqwest` does not show by itself.
fn describe(error: impl std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

async fn get(client: &reqwest::Client, url: &str) -> Result<reqwest::Response, String> {
    let request = client.get(url).header("User-Agent", USER_AGENT);
    let response = request.send().await.map_err(describe)?;
    if !response.status().is_success() {
        return Err(format!("the server answered HTTP {}", response.status()));
    }
    Ok(response)
}

// ── Downloading ────────────────────────────────────────────────────────────

/// The lower-case checksum of `filename` in the output of `sha256sum`.
pub fn parse_sha256sums(contents: &str, filename: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        let valid = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        (valid && name == filename).then(|| hash.to_ascii_lowercase())
    })
}

/// Download `url` to `dest`, which is deleted again unless its checksum is
/// `expected`.
async fn download_verified(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected: &str,
    progress: &(impl Fn(UpdateInstallState) + Send + Sync),
) -> Result<(), String> {
    let failed = |e: String| format!("The download failed: {e}");
    let write_failed = |e: std::io::Error| format!("The download could not be saved: {e}");

    let mut response = get(client, url).await.map_err(failed)?;
    let total = response.content_length();
    let mut file = tokio::fs::File::create(dest).await.map_err(write_failed)?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0;
    let mut reported = 0;
    progress(UpdateInstallState::Downloading { downloaded, total });
    while let Some(chunk) = response.chunk().await.map_err(|e| failed(describe(e)))? {
        file.write_all(&chunk).await.map_err(write_failed)?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if downloaded - reported >= PROGRESS_STEP {
            reported = downloaded;
            progress(UpdateInstallState::Downloading { downloaded, total });
        }
    }
    file.flush().await.map_err(write_failed)?;
    drop(file);

    progress(UpdateInstallState::Verifying);
    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(dest);
        return Err(
            "The downloaded file is damaged (wrong checksum). Nothing was installed.".to_string(),
        );
    }
    Ok(())
}

// ── Installing ─────────────────────────────────────────────────────────────

/// Folder an update is prepared in, next to what it replaces. Deleted with
/// this value.
struct Staging(PathBuf);

impl Staging {
    /// Also shows whether the app may be replaced at all.
    fn create(install_dir: &Path) -> Result<Self, String> {
        let dir = install_dir.join(format!("{STAGING_PREFIX}{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).map_err(|e| {
            format!(
                "The app cannot update itself because {} cannot be written to ({e}). \
                 Please download the new version and install it by hand.",
                install_dir.display()
            )
        })?;
        Ok(Self(dir))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `path` with `.old` at its end.
fn old_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    name.into()
}

/// The installed app, as far as an update replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Installation {
    /// The program, or the whole `.app` on macOS.
    target: PathBuf,
    /// The folder it is in.
    dir: PathBuf,
}

impl Installation {
    fn current() -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("The app does not know where it is installed: {e}"))?;
        if !exe.is_file() {
            return Err("The app was moved or replaced while it was running. \
                        Please restart it."
                .to_string());
        }
        if cfg!(target_os = "macos") {
            Self::of_bundle(&exe)
        } else {
            Self::of_file(exe)
        }
    }

    fn of_file(target: PathBuf) -> Result<Self, String> {
        match target.parent() {
            Some(dir) => Ok(Self {
                dir: dir.to_path_buf(),
                target,
            }),
            None => Err(format!("{} is in no folder", target.display())),
        }
    }

    /// For the program `<name>.app/Contents/MacOS/<exe>`.
    fn of_bundle(exe: &Path) -> Result<Self, String> {
        if exe.to_string_lossy().contains("/AppTranslocation/") {
            return Err(
                "macOS runs the app from a temporary, read-only location. Quit it, move \
                 MLM2PRO-BT-APP.app to the Applications folder, run \
                 \"xattr -cr /Applications/MLM2PRO-BT-APP.app\" in Terminal and try again."
                    .to_string(),
            );
        }
        let bundle = exe.parent().filter(|dir| dir.ends_with("Contents/MacOS"));
        let bundle = bundle.and_then(|dir| dir.ancestors().nth(2));
        match bundle.filter(|dir| dir.extension().is_some_and(|e| e == "app")) {
            Some(bundle) => Self::of_file(bundle.to_path_buf()),
            None => Err("The app is not installed as MLM2PRO-BT-APP.app. \
                         Please download the new version and install it by hand."
                .to_string()),
        }
    }
}

/// What [`start_installed_update`] runs.
static INSTALLED_UPDATE: Mutex<Option<Command>> = Mutex::new(None);
/// The release tag of what was installed, for the restart marker and log.
static INSTALLED_TAG: Mutex<Option<String>> = Mutex::new(None);

/// Install `update` in place of this app. The caller has to exit the app then;
/// the new version is started by [`start_installed_update`].
pub async fn download_and_install_update(
    update: &UpdateInfo,
    progress_cb: impl Fn(UpdateInstallState) + Send + Sync,
    logger: &AppLogger,
) -> Result<(), String> {
    let (Some(asset_name), Some(asset_url), Some(sums_url)) = (
        &update.asset_name,
        &update.asset_url,
        &update.sha256sums_url,
    ) else {
        return Err("This release has no download for this computer.".to_string());
    };
    let installation = Installation::current()?;
    let staging = Staging::create(&installation.dir)?;
    logger.info(format!(
        "Updating {} to {}",
        installation.target.display(),
        update.tag_name
    ));

    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(describe)?;
    let sums = async { get(&client, sums_url).await?.text().await.map_err(describe) };
    let sums = sums
        .await
        .map_err(|e| format!("The checksums could not be downloaded: {e}"))?;
    let expected = parse_sha256sums(&sums, asset_name)
        .ok_or_else(|| format!("The release has no checksum for {asset_name}."))?;
    // Only a name: it comes from `expected_asset_name`.
    let archive = staging.0.join(asset_name);
    download_verified(&client, asset_url, &archive, &expected, &progress_cb).await?;

    progress_cb(UpdateInstallState::Installing);
    let task_logger = logger.clone();
    let command = tokio::task::spawn_blocking(move || {
        install(&installation, staging, &archive, &task_logger)
    })
    .await
    .map_err(|e| format!("The installation was interrupted: {e}"))??;
    *INSTALLED_UPDATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(command);
    *INSTALLED_TAG.lock().unwrap_or_else(|e| e.into_inner()) = Some(update.tag_name.clone());
    logger.info(format!("{} is installed", update.tag_name));
    Ok(())
}

/// Start the version that was installed, if any. Call this last: it uses the
/// same devices, ports and files, and on macOS replaces the app once this
/// process is gone.
pub fn start_installed_update(logger: &AppLogger, data_dir: &Path) {
    use crate::update_restart as restart;
    let command = INSTALLED_UPDATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let Some(mut command) = command else { return };
    let tag = INSTALLED_TAG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_else(|| "?".to_string());
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Do not end together with the terminal this was started from.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let from = current_version_display();
    let name = restart::file_name(Path::new(command.get_program()));
    // The marker goes down before the spawn: the new process reads it at its
    // very start. The spawn result is added afterwards.
    let mut marker = restart::RestartMarker::new(&from, &tag, std::process::id());
    if let Err(e) = restart::begin_update(data_dir, &marker) {
        logger.warn(format!(
            "The update restart marker could not be written: {e}"
        ));
    }
    logger.info(format!(
        "Starting the new version {name} ({from} \u{2192} {tag})"
    ));
    // Not waited on: the child is the new app and runs on after this one.
    let child = command.spawn();
    match &child {
        Ok(child) => logger.info(format!(
            "The new version was started (process id {})",
            child.id()
        )),
        Err(e) => logger.error(format!("The new version could not be started: {e}")),
    }
    restart::record_spawn(
        data_dir,
        &mut marker,
        child.map(|c| c.id()).map_err(|e| e.to_string()),
    );
}

/// Unpack `archive` in `staging` and put it in place. Returns how to start it.
#[cfg(not(target_os = "macos"))]
fn install(
    installation: &Installation,
    staging: Staging,
    archive: &Path,
    logger: &AppLogger,
) -> Result<Command, String> {
    let unpacked = staging.0.join("unpacked");
    #[cfg(windows)]
    extract_zip(archive, &unpacked)?;
    #[cfg(not(windows))]
    extract_tar_gz(archive, &unpacked)?;
    let has_ffmpeg = crate::video::find_ffmpeg_for_host().is_some();
    install_files(installation, &unpacked, has_ffmpeg, logger)?;
    // The new process knows it was started by an update, and from which
    // version: every other part of the app ignores the flag.
    let mut command = Command::new(&installation.target);
    command.args([
        crate::update_restart::AFTER_UPDATE_ARG,
        &current_version_display(),
    ]);
    Ok(command)
}

#[cfg(target_os = "macos")]
fn install(
    installation: &Installation,
    staging: Staging,
    archive: &Path,
    logger: &AppLogger,
) -> Result<Command, String> {
    let unpacked = staging.0.join("unpacked");
    extract_tar_gz(archive, &unpacked)?;
    // Next to the .app: only what is already ours is refreshed.
    update_help_files_macos(&installation.dir, &unpacked, logger);
    let app = unpacked.join("MLM2PRO-BT-APP.app");
    if !app.join("Contents/MacOS/mlm2pro-bt-app").is_file() {
        return Err("The downloaded archive does not contain the app.".to_string());
    }
    let command =
        replace_bundle_command(installation, &app, &staging.0, Path::new("/usr/bin/open"));
    // The command deletes it.
    std::mem::forget(staging);
    Ok(command)
}

#[cfg(not(windows))]
fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), String> {
    let extract = || {
        fs::create_dir_all(dest)?;
        let file = std::io::BufReader::new(fs::File::open(archive)?);
        // Skips or refuses whatever would end up outside of `dest`.
        tar::Archive::new(flate2::read::GzDecoder::new(file)).unpack(dest)
    };
    extract().map_err(|e| format!("The update could not be unpacked: {}", describe(e)))
}

#[cfg(any(windows, test))]
fn extract_zip(archive: &Path, dest: &Path) -> Result<(), String> {
    let extract = || -> Result<(), zip::result::ZipError> {
        fs::create_dir_all(dest)?;
        let file = std::io::BufReader::new(fs::File::open(archive)?);
        let mut zip = zip::ZipArchive::new(file)?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let Some(name) = entry.enclosed_name() else {
                return Err(zip::result::ZipError::InvalidArchive("unsafe path".into()));
            };
            let path = dest.join(name);
            if entry.is_dir() {
                fs::create_dir_all(&path)?;
                continue;
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            std::io::copy(&mut entry, &mut fs::File::create(&path)?)?;
        }
        Ok(())
    };
    extract().map_err(|e| format!("The update could not be unpacked: {}", describe(e)))
}

/// The file `name` in `dir` or a folder in it. Defined on every platform:
/// the macOS update path (`update_help_files_macos`) uses it in release
/// builds, the other update paths use it elsewhere, and the tests use it
/// everywhere — a cfg gate on it broke the macOS release build once.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut folders = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folders.push(entry.path()),
            Ok(kind) if kind.is_file() && entry.file_name() == name => return Some(entry.path()),
            _ => {}
        }
    }
    folders.iter().find_map(|folder| find_file(folder, name))
}

/// Replace the program, and the FFmpeg that came with it if that is another one
/// now. `has_ffmpeg`: there is one the app can use, wherever it is.
///
/// On macOS both are in the `.app`, which is replaced as a whole.
#[cfg(not(target_os = "macos"))]
fn install_files(
    installation: &Installation,
    unpacked: &Path,
    has_ffmpeg: bool,
    logger: &AppLogger,
) -> Result<(), String> {
    let exe_name = if cfg!(windows) {
        "MLM2PRO-BT-APP.exe"
    } else {
        "mlm2pro-bt-app"
    };
    let new_exe = find_file(unpacked, exe_name)
        .ok_or_else(|| "The downloaded archive does not contain the app.".to_string())?;
    replace_file(&new_exe, &installation.target, Some(logger))
        .map_err(|e| format!("The app could not be replaced: {e}"))?;
    // The FFmpeg step never skips what comes after it: most releases ship
    // an identical FFmpeg, and the help files must refresh even then.
    replace_bundled_ffmpeg(installation, unpacked, has_ffmpeg, logger);
    update_help_files(&installation.dir, unpacked, logger);
    update_license_files(&installation.dir, unpacked, logger);
    Ok(())
}

/// The bundled FFmpeg and its notices, replaced when this install carries
/// one (or should carry one). Best effort: every outcome is logged and the
/// update goes on — this step never decides what comes after it.
#[cfg(not(target_os = "macos"))]
fn replace_bundled_ffmpeg(
    installation: &Installation,
    unpacked: &Path,
    has_ffmpeg: bool,
    logger: &AppLogger,
) {
    let ffmpeg_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    // On Linux the app may have been copied to a folder like `~/.local/bin`. An
    // FFmpeg there is the user's, and a new one would hide that of the system.
    let ffmpeg = installation.dir.join(ffmpeg_name);
    let ours = installation
        .dir
        .join(LICENSES_DIR)
        .join(FFMPEG_NOTICES[0])
        .is_file()
        || installation.dir.join(FFMPEG_NOTICES[0]).is_file();
    // Versions from before it was bundled, or somebody deleted it.
    let missing = !has_ffmpeg && !ffmpeg.is_file();
    let wanted = cfg!(windows) || ours || missing;
    let Some(new_ffmpeg) = find_file(unpacked, ffmpeg_name).filter(|_| wanted) else {
        return;
    };
    if same_content(&new_ffmpeg, &ffmpeg) {
        logger.info("FFmpeg is up to date");
        return;
    }
    // The new version works with the previous one as well.
    if let Err(e) = replace_file(&new_ffmpeg, &ffmpeg, Some(logger)) {
        logger.warn(format!("{} was not updated: {e}", ffmpeg.display()));
        return;
    }
    logger.info("FFmpeg was updated");
    // They also mark it as ours for the next update.
    for name in FFMPEG_NOTICES {
        if let Some(notice) = find_file(unpacked, name) {
            move_to_licenses(&notice, &installation.dir, name, logger);
        }
    }
}

/// The third-party license files live in this folder of the install; the
/// app's own `LICENSE.txt` stays beside the program.
#[cfg(not(target_os = "macos"))]
const LICENSES_DIR: &str = "licenses";

/// Put one third-party license file into the install's `licenses/` folder
/// and drop the copy older versions left beside the program. Best effort.
#[cfg(not(target_os = "macos"))]
fn move_to_licenses(new: &Path, install_dir: &Path, name: &str, logger: &AppLogger) {
    let dir = install_dir.join(LICENSES_DIR);
    // A licenses/ that is not a plain folder (a symlink, say) is left alone.
    if !dir.exists() {
        if let Err(e) = fs::create_dir(&dir) {
            logger.warn(format!("{LICENSES_DIR}/ was not created: {e}"));
            return;
        }
    }
    if !fs::symlink_metadata(&dir)
        .map(|m| m.is_dir() && !m.is_symlink())
        .unwrap_or(false)
    {
        return;
    }
    let target = dir.join(name);
    if target.exists()
        && fs::symlink_metadata(&target)
            .map(|m| m.is_symlink())
            .unwrap_or(true)
    {
        return;
    }
    if let Err(e) = fs::copy(new, &target) {
        logger.warn(format!("{LICENSES_DIR}/{name} was not updated: {e}"));
        return;
    }
    let legacy = install_dir.join(name);
    if legacy.is_file()
        && !fs::symlink_metadata(&legacy)
            .map(|m| m.is_symlink())
            .unwrap_or(true)
    {
        let _ = fs::remove_file(&legacy);
    }
}

/// Refresh the third-party license files an install already has, in
/// `licenses/` or (older versions) beside the program, and move them into
/// `licenses/`.
#[cfg(not(target_os = "macos"))]
fn update_license_files(install_dir: &Path, unpacked: &Path, logger: &AppLogger) {
    for name in LICENSE_FILES {
        let have =
            install_dir.join(LICENSES_DIR).join(name).is_file() || install_dir.join(name).is_file();
        if !have {
            continue;
        }
        if let Some(new) = find_file(unpacked, name) {
            move_to_licenses(&new, install_dir, name, logger);
        }
    }
}

/// The third-party files an archive carries in its `licenses/` folder that
/// are refreshed by name (the FFmpeg ones go with FFmpeg).
#[cfg(not(target_os = "macos"))]
const LICENSE_FILES: [&str; 2] = ["THIRD_PARTY_NOTICES.md", "THIRD_PARTY_LICENSES"];

/// What comes with the bundled FFmpeg.
#[cfg(not(target_os = "macos"))]
const FFMPEG_NOTICES: [&str; 2] = ["FFMPEG-LICENSE.txt", "FFMPEG-COPYING.txt"];

/// The raw help files an archive carries: the top-level ones and the docs
/// folder's. Known names only, so an update never deletes or touches
/// anything else in the folder.
const HELP_TOP: [&str; 2] = ["README.md", "LICENSE.txt"];
const HELP_DOCS: [&str; 16] = [
    "install-windows.md",
    "install-macos.md",
    "install-linux.md",
    "launch-monitor.md",
    "simulator-setup.md",
    "putting-setup.md",
    "api-relay.md",
    "video-and-alignment.md",
    "shot-history.md",
    "tablet-page.md",
    "fair-play.md",
    "troubleshooting.md",
    "shot-optimizer.md",
    "update-from-phone.md",
    "STATUS_API.md",
    "contrast.md",
];

/// Refresh the help files an install already has from `unpacked`: the top
/// level ones when the file is there, and the docs folder only when a docs
/// folder is there. Best effort: a missing, read-only or odd target is
/// logged and the update continues; symlinks are never replaced through.
#[cfg(not(target_os = "macos"))]
fn update_help_files(install_dir: &Path, unpacked: &Path, logger: &AppLogger) {
    let is_plain_file = |p: &Path| {
        p.is_file()
            && !fs::symlink_metadata(p)
                .map(|m| m.is_symlink())
                .unwrap_or(true)
    };
    let refresh = |name: &str, new: PathBuf, target: PathBuf| {
        if !target.exists() || !is_plain_file(&target) {
            return;
        }
        if same_content(&new, &target) {
            return;
        }
        if let Err(e) = replace_file(&new, &target, None) {
            logger.warn(format!("{name} was not updated: {e}"));
        }
    };
    // The docs folder was just made ours, so its files may be created, not
    // only refreshed; a symlink in the way is still never touched.
    let place = |name: &str, new: PathBuf, target: PathBuf| {
        if target.exists() && !is_plain_file(&target) {
            return;
        }
        if is_plain_file(&target) && same_content(&new, &target) {
            return;
        }
        if let Err(e) = replace_file(&new, &target, None) {
            logger.warn(format!("{name} was not updated: {e}"));
        }
    };
    for name in HELP_TOP {
        if let Some(new) = find_file(unpacked, name) {
            refresh(name, new, install_dir.join(name));
        }
    }
    // A release without the folder would never get one otherwise — everyone
    // updating from an older build has none. The archive decides: when it
    // carries docs/, the install gets one too.
    let src_docs = unpacked.join("docs");
    if !src_docs.is_dir() {
        return;
    }
    let docs_dir = install_dir.join("docs");
    if !docs_dir.exists() {
        if let Err(e) = fs::create_dir(&docs_dir) {
            logger.warn(format!("docs/ was not created: {e}"));
            return;
        }
    }
    // A docs/ that is not a plain folder (a symlink, say) is left alone.
    if fs::symlink_metadata(&docs_dir)
        .map(|m| m.is_dir() && !m.is_symlink())
        .unwrap_or(false)
    {
        for name in HELP_DOCS {
            let new = src_docs.join(name);
            if new.is_file() {
                place(&format!("docs/{name}"), new, docs_dir.join(name));
            }
        }
    }
}

/// The macOS half of [`update_help_files`]: the `.app` is replaced as a
/// whole, so next to it only the files that are already ours are refreshed,
/// and a copy is enough — there is no running program among them.
#[cfg(target_os = "macos")]
fn update_help_files_macos(install_dir: &Path, unpacked: &Path, logger: &AppLogger) {
    // Only when our README is already next to the .app: a machine that never
    // had the raw files does not get a half-installed docs folder from an
    // update that replaces the bundle as a whole.
    if !install_dir.join("README.md").is_file() {
        return;
    }
    let is_plain_file = |p: &Path| {
        p.is_file()
            && !fs::symlink_metadata(p)
                .map(|m| m.is_symlink())
                .unwrap_or(true)
    };
    let refresh = |name: &str, new: PathBuf, target: PathBuf| {
        if !is_plain_file(&target) {
            return;
        }
        if let Err(e) = fs::copy(&new, &target) {
            logger.warn(format!("{name} was not updated: {e}"));
        }
    };
    for name in HELP_TOP {
        if let Some(new) = find_file(unpacked, name) {
            refresh(name, new, install_dir.join(name));
        }
    }
    let src_docs = unpacked.join("docs");
    if !src_docs.is_dir() {
        return;
    }
    let docs_dir = install_dir.join("docs");
    if !docs_dir.exists() {
        if let Err(e) = fs::create_dir(&docs_dir) {
            logger.warn(format!("docs/ was not created: {e}"));
            return;
        }
    }
    if fs::symlink_metadata(&docs_dir)
        .map(|m| m.is_dir() && !m.is_symlink())
        .unwrap_or(false)
    {
        for name in HELP_DOCS {
            let new = src_docs.join(name);
            if !new.is_file() {
                continue;
            }
            let target = docs_dir.join(name);
            if target.exists() && !is_plain_file(&target) {
                continue;
            }
            if let Err(e) = fs::copy(&new, &target) {
                logger.warn(format!("docs/{name} was not updated: {e}"));
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn same_content(a: &Path, b: &Path) -> bool {
    let hash = |path: &Path| -> std::io::Result<[u8; 32]> {
        let mut hasher = Sha256::new();
        std::io::copy(&mut fs::File::open(path)?, &mut hasher)?;
        Ok(hasher.finalize().into())
    };
    let size = |path: &Path| fs::metadata(path).map(|m| m.len()).ok();
    size(a).is_some()
        && size(a) == size(b)
        && matches!((hash(a), hash(b)), (Ok(a), Ok(b)) if a == b)
}

/// Move `new` to `target`, even if that is a running program.
#[cfg(not(target_os = "macos"))]
fn replace_file(new: &Path, target: &Path, logger: Option<&AppLogger>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(new, fs::Permissions::from_mode(0o755))?;
    }
    if cfg!(windows) {
        replace_via_old(new, target, &mut |line| {
            if let Some(logger) = logger {
                logger.info(line);
            }
        })
    } else {
        fs::rename(new, target)
    }
}

/// Windows does not let a running program be overwritten, only renamed.
/// Every step goes to `log` in plain words, with file names only.
#[cfg(any(not(target_os = "macos"), test))]
fn replace_via_old(new: &Path, target: &Path, log: &mut dyn FnMut(String)) -> std::io::Result<()> {
    let name = crate::update_restart::file_name(target);
    if !target.exists() {
        let result = fs::rename(new, target);
        match &result {
            Ok(()) => log(format!(
                "Update: {name} did not exist; the new file was moved into place"
            )),
            Err(e) => log(format!(
                "Update: moving the new {name} into place failed: {e}"
            )),
        }
        return result;
    }
    let old = old_path(target);
    let old_name = crate::update_restart::file_name(&old);
    let _ = fs::remove_file(&old);
    if let Err(e) = fs::rename(target, &old) {
        log(format!("Update: renaming {name} to {old_name} failed: {e}"));
        return Err(e);
    }
    log(format!("Update: renamed the running {name} to {old_name}"));
    if let Err(e) = fs::rename(new, target) {
        log(format!(
            "Update: moving the new {name} into place failed: {e}"
        ));
        let back = fs::rename(&old, target);
        log(match &back {
            Ok(()) => format!("Update: {old_name} was renamed back to {name}"),
            Err(e2) => format!("Update: renaming {old_name} back to {name} failed: {e2}"),
        });
        return Err(e);
    }
    log(format!("Update: the new {name} is in place"));
    // Fails while it is running: `cleanup_old_update_artifacts` deletes it.
    match fs::remove_file(&old) {
        Ok(()) => log(format!("Update: {old_name} was deleted")),
        Err(e) => log(format!(
            "Update: {old_name} could not be deleted yet (expected while the old version runs; it is deleted at the next start): {e}"
        )),
    }
    Ok(())
}

/// Replaces the `.app` after the process `$1` has exited, and opens it. If that
/// fails, the previous version is opened again.
#[cfg(any(target_os = "macos", all(unix, test)))]
const REPLACE_BUNDLE_SCRIPT: &str = r#"
pid=$1 app=$2 staged=$3 staging=$4 opener=$5
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 150 ]; do
    sleep 0.1
    i=$((i + 1))
done
rm -rf "$app.old"
if mv "$app" "$app.old"; then
    if mv "$staged" "$app"; then
        rm -rf "$app.old"
    else
        mv "$app.old" "$app"
    fi
fi
rm -rf "$staging"
exec "$opener" "$app"
"#;

#[cfg(any(target_os = "macos", all(unix, test)))]
fn replace_bundle_command(
    installation: &Installation,
    staged: &Path,
    staging: &Path,
    opener: &Path,
) -> Command {
    let mut command = Command::new("/bin/sh");
    // Paths are arguments, never part of the script.
    command
        .args(["-c", REPLACE_BUNDLE_SCRIPT, "mlm2pro-update"])
        .arg(std::process::id().to_string())
        .args([&installation.target, staged, staging, opener]);
    command
}

/// Delete what earlier updates left behind, as far as possible. Takes a moment
/// if the previous version is still exiting.
pub fn cleanup_old_update_artifacts() {
    if let Ok(installation) = Installation::current() {
        cleanup_installation(&installation);
    }
}

fn cleanup_installation(installation: &Installation) {
    let ffmpeg = installation.dir.join("ffmpeg.exe");
    for old in [old_path(&installation.target), old_path(&ffmpeg)] {
        for attempt in 0..5 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = if old.is_dir() {
                fs::remove_dir_all(&old)
            } else {
                fs::remove_file(&old)
            };
            if !old.exists() {
                break;
            }
        }
    }
    // A recent one may belong to another instance that is updating right now.
    let stale = |entry: &fs::DirEntry| {
        let modified = entry.metadata().and_then(|m| m.modified()).ok();
        let age = modified.and_then(|at| at.elapsed().ok());
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
            && age.is_some_and(|age| age > STALE_STAGING_AGE)
    };
    let entries = fs::read_dir(&installation.dir).into_iter().flatten();
    for entry in entries.flatten().filter(stale) {
        let _ = fs::remove_dir_all(entry.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use tokio::io::AsyncReadExt;

    fn version(tag: &str) -> AppVersion {
        parse_release_tag(tag).unwrap_or_else(|| panic!("{tag}"))
    }

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_dir() -> (crate::testdirs::TempDirGuard, PathBuf) {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!(
            "updates-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Relaxed)
        ));
        let dir = temp_guard.path().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        (temp_guard, dir)
    }

    /// Cross-platform: the tests that ask for a logger also run on Windows
    /// (`help_files_follow_the_archive` is `not(macos)`), so this helper must
    /// exist everywhere they do. `AppLogger` itself is platform-neutral.
    fn logger(dir: &Path) -> AppLogger {
        AppLogger::new_with_rotation(dir.join("test.log"), false, false)
    }

    /// The help files an update refreshes are exactly the ones the release
    /// workflow copies and the Help window shows: one set of names across
    /// three lists, so a new doc can never ship without the update refreshing
    /// it and the Help window showing it.
    #[test]
    fn the_help_docs_are_the_same_list_everywhere() {
        // What the workflow copies into every artifact: every `docs/<name>.md`
        // token of the copy commands, in first-seen order, de-duplicated.
        let workflow = include_str!("../.github/workflows/release.yml");
        let mut shipped: Vec<&str> = Vec::new();
        for token in workflow.split([' ', ',', '\n', '\t', '\\', '\r']) {
            if token.starts_with("docs/") && token.ends_with(".md") && !shipped.contains(&token) {
                shipped.push(token);
            }
        }
        let expected: Vec<String> = HELP_DOCS
            .iter()
            .map(|name| format!("docs/{name}"))
            .collect();
        let mut sorted_expected = expected.clone();
        let mut sorted_shipped = shipped.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        sorted_expected.sort();
        sorted_shipped.sort();
        assert_eq!(
            sorted_shipped, sorted_expected,
            "the release workflow copies {:?}, HELP_DOCS refreshes {:?}",
            shipped, HELP_DOCS
        );

        // The Help window's markdown pages: the same set, no more, no fewer.
        let help: Vec<String> = crate::ui::about::help_doc_paths()
            .into_iter()
            .map(String::from)
            .collect();
        let mut sorted_help = help.clone();
        sorted_help.sort();
        assert_eq!(
            sorted_help, sorted_expected,
            "the Help window shows {:?}, HELP_DOCS refreshes {:?}",
            help, HELP_DOCS
        );
        assert_eq!(shipped.len(), 16, "the release ships sixteen docs");
    }

    fn release(tag: &str) -> GitHubRelease {
        GitHubRelease {
            html_url: Some(format!("https://example.test/{tag}")),
            tag_name: Some(tag.to_string()),
            body: None,
            draft: false,
            prerelease: tag.starts_with("preview-"),
            assets: Vec::new(),
        }
    }

    #[test]
    fn versions_are_ordered() {
        let ordered = [
            "v1.5.2.0",
            "preview-2-0-0-1",
            "preview-2-0-0-2",
            "preview-2-0-0-10",
            "v2.0.0",
            "preview-2-0-1-1",
            "v2.0.1",
            "v2.0.10",
            "v2.1",
            "v10.0.0",
        ];
        for pair in ordered.windows(2) {
            assert!(version(pair[0]) < version(pair[1]), "{pair:?}");
        }
        assert_eq!(version("v2.0.0"), version("V2.0.0.0"));
    }

    #[test]
    fn only_release_tags_are_parsed() {
        let stable = AppVersion {
            major: 2,
            minor: 0,
            patch: 1,
            preview: None,
        };
        assert_eq!(parse_release_tag("v2.0.1"), Some(stable));
        assert_eq!(parse_release_tag("V2.0.1"), Some(stable));
        let preview = AppVersion {
            preview: Some(3),
            ..stable
        };
        assert_eq!(parse_release_tag("preview-2-0-1-3"), Some(preview));
        assert_eq!(parse_release_tag("Preview-2-0-1-3"), Some(preview));
        for tag in [
            "",
            "v",
            "v2",
            "debug",
            "nightly",
            "v2.0.0-beta.1",
            "v2.0.0+1",
            "v+2.0.0",
            "v2..0",
            "v1.2.3.4.5",
            "v99999999999.0.0",
            "preview-",
            "preview-2.0.0-1",
            "preview-2-0-0.1",
            "preview-2-0-0",
            "preview-2-0-0-1-1",
            "preview-2-0-0-",
            "preview-2-0--1",
            "preview-2-0-0-rc1",
            "prévieww-1",
        ] {
            assert_eq!(parse_release_tag(tag), None, "{tag}");
        }
    }

    /// What the old Windows app makes of a tag: it removes all but digits and
    /// dots, and `System.Version` needs at least one dot.
    #[test]
    fn the_old_windows_app_cannot_parse_preview_tags() {
        let seen = |tag: &str| tag.replace(|c: char| !c.is_ascii_digit() && c != '.', "");
        assert_eq!(seen("preview-2-0-0-1"), "2001");
        assert_eq!(seen("v2.0.0"), "2.0.0");
        assert_eq!(parse_release_tag("preview-2.0.0.1"), None);
    }

    #[test]
    fn the_build_knows_its_version() {
        let cargo = version(env!("CARGO_PKG_VERSION"));
        if current_build_tag().is_none() {
            assert!(!is_preview_build());
            assert_eq!(current_app_version(), cargo);
            assert_eq!(current_version_display(), env!("CARGO_PKG_VERSION"));
        }
    }

    #[test]
    fn the_newest_release_of_the_channel_is_selected() {
        let best = |tags: &[&str], current: &str, previews: bool| {
            let releases = tags.iter().map(|tag| release(tag)).collect();
            select_best_update(releases, &version(current), previews)
                .map(|(_, release)| release.tag_name.unwrap())
        };
        let all = [
            "debug",
            "nightly",
            "preview-2-1-0-2",
            "v1.9.9",
            "v2.0.5",
            "preview-2-1-0-10",
            "v2.0.1",
        ];
        assert_eq!(best(&all, "v2.0.0", false).as_deref(), Some("v2.0.5"));
        assert_eq!(
            best(&all, "v2.0.0", true).as_deref(),
            Some("preview-2-1-0-10")
        );
        assert_eq!(best(&all, "v2.0.5", false), None);
        assert_eq!(best(&all, "preview-2-1-0-10", true), None);

        // From a preview to its stable release, but never back.
        let both = ["preview-2-0-0-3", "v2.0.0"];
        for previews in [true, false] {
            let next = best(&both, "preview-2-0-0-2", previews);
            assert_eq!(next.as_deref(), Some("v2.0.0"));
        }
        assert_eq!(best(&both, "v2.0.0", true), None);
    }

    /// The channel truth table: what each channel offers over a mix of tags,
    /// and what an empty result means. The preview channel with nothing newer
    /// is up to date. The stable one is up to date when it holds full releases
    /// the user already has, and has no release to offer only when it holds no
    /// full release at all — never an older version is offered, but an empty
    /// channel is not the same as an up-to-date one. (C3-7: reading "nothing
    /// newer" as "the channel is empty" told a stable user on the newest full
    /// release that no stable release exists.)
    #[test]
    fn the_channel_truth_table() {
        use crate::settings::UpdateChannel;
        let outcome = |tags: &[&str], current: &str, channel: UpdateChannel| -> &'static str {
            let releases: Vec<GitHubRelease> = tags.iter().map(|tag| release(tag)).collect();
            match select_best_update(
                releases.clone(),
                &version(current),
                channel.offers_previews(),
            ) {
                Some((_, release)) => {
                    let tag = release.tag_name.unwrap();
                    // An offer is always newer than the app: never a downgrade.
                    assert!(version(&tag) > version(current), "{tag} is not newer");
                    "update"
                }
                None => match no_newer_outcome(&releases, channel.offers_previews()) {
                    ChannelCheck::UpToDate => "up-to-date",
                    _ => "no-release",
                },
            }
        };
        let all = ["preview-2-1-0-2", "v1.9.9", "v2.0.5", "preview-2-1-0-10"];
        // A newer release of the channel, whichever tag carries it.
        assert_eq!(outcome(&all, "v2.0.0", UpdateChannel::Preview), "update");
        assert_eq!(outcome(&all, "v2.0.0", UpdateChannel::Stable), "update");
        assert_eq!(
            outcome(&["preview-2-1-0-1"], "v2.0.0", UpdateChannel::Preview),
            "update"
        );
        // The stable channel never offers a preview build, and a channel with
        // only previews holds no full release: nothing to offer.
        assert_eq!(
            outcome(&["preview-2-1-0-1"], "v2.0.0", UpdateChannel::Stable),
            "no-release"
        );
        // A full release the app is ahead of is not offered, but the channel
        // holds it, so a stable user is up to date — not "no release yet".
        assert_eq!(
            outcome(&["v2.0.5"], "preview-2-1-0-10", UpdateChannel::Stable),
            "up-to-date"
        );
        // Nothing newer on the channel.
        assert_eq!(
            outcome(&all, "preview-2-1-0-10", UpdateChannel::Preview),
            "up-to-date"
        );
        // The app is on the channel's newest full release: up to date.
        assert_eq!(outcome(&all, "v2.0.5", UpdateChannel::Stable), "up-to-date");
        // An empty channel: the preview one is up to date, the stable one has
        // no release yet.
        assert_eq!(outcome(&[], "v2.0.0", UpdateChannel::Preview), "up-to-date");
        assert_eq!(outcome(&[], "v2.0.0", UpdateChannel::Stable), "no-release");
    }

    /// C3-7: the "nothing newer" outcome on its own. A stable channel holding
    /// full releases the user already has is up to date; only a channel with
    /// no full release to offer is empty. Drafts and previews do not count as
    /// the full releases the channel holds.
    #[test]
    fn nothing_newer_means_up_to_date_when_the_channel_holds_releases() {
        // Full releases the user is already on.
        let full: Vec<GitHubRelease> = ["v2.0.5", "v2.0.1"]
            .iter()
            .map(|tag| release(tag))
            .collect();
        assert_eq!(no_newer_outcome(&full, false), ChannelCheck::UpToDate);
        // Only previews: no full release to offer.
        let previews: Vec<GitHubRelease> =
            ["preview-2-1-0-2"].iter().map(|tag| release(tag)).collect();
        assert_eq!(
            no_newer_outcome(&previews, false),
            ChannelCheck::NoReleaseOnChannel
        );
        // A draft full release is not one the channel offers.
        let mut draft = release("v2.0.5");
        draft.draft = true;
        assert_eq!(
            no_newer_outcome(&[draft], false),
            ChannelCheck::NoReleaseOnChannel
        );
        // A preview tag with the flag forgotten is still not a full release.
        let mut unflagged = release("preview-3-0-0-1");
        unflagged.prerelease = false;
        assert_eq!(
            no_newer_outcome(&[unflagged], false),
            ChannelCheck::NoReleaseOnChannel
        );
        // An empty stable channel is empty.
        assert_eq!(
            no_newer_outcome(&[], false),
            ChannelCheck::NoReleaseOnChannel
        );
        // The preview channel is up to date with nothing newer, empty or not.
        assert_eq!(no_newer_outcome(&[], true), ChannelCheck::UpToDate);
        assert_eq!(no_newer_outcome(&previews, true), ChannelCheck::UpToDate);
    }

    #[test]
    fn drafts_and_flagged_prereleases_are_skipped() {
        let mut draft = release("v2.2.0");
        draft.draft = true;
        let mut flagged = release("v2.1.5");
        flagged.prerelease = true;
        // Somebody forgot the flag: the tag still says what it is.
        let mut unflagged = release("preview-3-0-0-1");
        unflagged.prerelease = false;
        let releases = vec![draft, flagged, unflagged, release("v2.1.0")];
        let best = |previews| {
            select_best_update(releases.clone(), &version("v2.0.0"), previews)
                .and_then(|(_, release)| release.tag_name)
        };
        assert_eq!(best(false).as_deref(), Some("v2.1.0"));
        assert_eq!(best(true).as_deref(), Some("preview-3-0-0-1"));
    }

    #[test]
    fn an_update_needs_its_archive_and_checksums() {
        let json = r#"{
            "html_url": "https://example.test/r", "tag_name": "v2.1.0", "body": null,
            "assets": [
                {"name": "app.zip", "browser_download_url": "https://example.test/z", "size": 5},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.test/s"}
            ]
        }"#;
        let release: GitHubRelease = serde_json::from_str(json).unwrap();
        assert_eq!(release.assets[0].size, 5);
        let info = |release: &GitHubRelease, name| {
            UpdateInfo::new(release.clone(), version("v2.1.0"), name)
        };
        let update = info(&release, Some("app.zip"));
        assert!(update.can_self_update() && !update.is_prerelease);
        assert_eq!(update.asset_url.as_deref(), Some("https://example.test/z"));
        assert!(!info(&release, Some("other.zip")).can_self_update());
        assert!(!info(&release, None).can_self_update());
        let mut unchecked = release.clone();
        unchecked.assets.truncate(1);
        assert!(!info(&unchecked, Some("app.zip")).can_self_update());
    }

    #[test]
    fn the_release_workflow_publishes_what_the_updater_looks_for() {
        let workflow = include_str!("../.github/workflows/release.yml");
        assert!(workflow.contains(SHA256SUMS));
        for artifact in [
            "macos-arm64",
            "macos-x86_64",
            "linux-x86_64",
            "windows-x86_64",
        ] {
            let artifact = format!("mlm2pro-bt-app-{artifact}");
            assert!(workflow.contains(&artifact), "{artifact}");
        }
        if let Some(name) = expected_asset_name() {
            let artifact = name.trim_end_matches(".tar.gz").trim_end_matches(".zip");
            assert!(workflow.contains(artifact), "{artifact}");
        }
    }

    #[test]
    fn checksums_are_found_by_file_name() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let sums = format!(
            "{a}  one.tar.gz\n{b} *two.zip\r\n{a} three.zip\n\
             short  bad.zip\n{}  nothex.zip\n{a}\n",
            "g".repeat(64)
        );
        assert_eq!(parse_sha256sums(&sums, "one.tar.gz"), Some(a.clone()));
        let lower = Some("b".repeat(64));
        assert_eq!(parse_sha256sums(&sums, "two.zip"), lower);
        assert_eq!(parse_sha256sums(&sums, "three.zip"), Some(a));
        for missing in ["bad.zip", "nothex.zip", "one.tar", "tar.gz", "four.zip", ""] {
            assert_eq!(parse_sha256sums(&sums, missing), None, "{missing}");
        }
    }

    /// Serves `body` once and returns its URL.
    async fn serve(body: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        });
        url
    }

    #[tokio::test]
    async fn a_download_with_the_wrong_checksum_is_deleted() {
        let (_keep, dir) = temp_dir();
        let dest = dir.join("archive");
        let client = reqwest::Client::new();
        let states = Mutex::new(Vec::new());
        let progress = |state| states.lock().unwrap().push(state);
        let right = hex::encode(Sha256::digest(b"hello")).to_uppercase();

        let url = serve(b"hello").await;
        let result = download_verified(&client, &url, &dest, &right, &progress).await;
        assert_eq!(result, Ok(()));
        assert_eq!(fs::read(&dest).unwrap(), b"hello");
        let first = UpdateInstallState::Downloading {
            downloaded: 0,
            total: Some(5),
        };
        assert_eq!(
            *states.lock().unwrap(),
            [first, UpdateInstallState::Verifying]
        );

        let url = serve(b"hacked").await;
        let result = download_verified(&client, &url, &dest, &right, &progress).await;
        assert!(result.unwrap_err().contains("checksum"));
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    fn tar_gz(path: &Path, files: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    fn zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, data) in files {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn zip_files_are_unpacked_but_not_outside_of_the_folder() {
        let (_keep, dir) = temp_dir();
        let archive = dir.join("a.zip");
        zip(&archive, &[("app.exe", b"new"), ("sub/ffmpeg.exe", b"ff")]);
        let dest = dir.join("dest");
        extract_zip(&archive, &dest).unwrap();
        assert_eq!(fs::read(dest.join("app.exe")).unwrap(), b"new");
        let found = find_file(&dest, "ffmpeg.exe").unwrap();
        assert_eq!(found, dest.join("sub").join("ffmpeg.exe"));
        assert_eq!(find_file(&dest, "other"), None);

        zip(&archive, &[("../evil.exe", b"evil")]);
        assert!(extract_zip(&archive, &dest).is_err());
        assert!(!dir.join("evil.exe").exists());
        fs::write(&archive, "no zip").unwrap();
        assert!(extract_zip(&archive, &dest).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The whole installation from the archive of a release.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_archive_replaces_the_installed_program() {
        use std::os::unix::fs::PermissionsExt;
        let (_keep, dir) = temp_dir();
        let installation = Installation::of_file(dir.join("my-app")).unwrap();
        let ffmpeg = dir.join("ffmpeg");
        fs::write(&installation.target, "old").unwrap();
        fs::write(&ffmpeg, "old").unwrap();
        fs::write(dir.join("Settings.json"), "mine").unwrap();
        let update = |files: &[(&str, &[u8])]| {
            let staging = Staging::create(&dir).unwrap();
            let (folder, archive) = (staging.0.clone(), staging.0.join("a.tar.gz"));
            tar_gz(&archive, files);
            let result = install(&installation, staging, &archive, &logger(&dir));
            assert!(!folder.exists());
            result
        };

        // Without the app in it, nothing changes.
        assert!(update(&[("x/README.md", b"new")]).is_err());
        assert_eq!(fs::read(&installation.target).unwrap(), b"old");

        let files: &[(&str, &[u8])] = &[("x/mlm2pro-bt-app", b"new"), ("x/ffmpeg", b"new")];
        let command = update(files).unwrap();
        assert_eq!(command.get_program(), installation.target);
        assert_eq!(fs::read(&installation.target).unwrap(), b"new");
        let mode = fs::metadata(&installation.target).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o755);
        assert_eq!(fs::read(&ffmpeg).unwrap(), b"old", "not ours");

        fs::write(dir.join("FFMPEG-LICENSE.txt"), "").unwrap();
        update(files).unwrap();
        assert_eq!(fs::read(&ffmpeg).unwrap(), b"new");
        assert_eq!(fs::read(dir.join("Settings.json")).unwrap(), b"mine");

        // Added where there is none at all, but not next to the system's.
        let bare = dir.join("bare");
        let unpacked = dir.join("unpacked");
        for (name, text) in [
            ("mlm2pro-bt-app", "v3"),
            ("ffmpeg", "ff"),
            ("FFMPEG-LICENSE.txt", "l"),
        ] {
            fs::create_dir_all(&unpacked).unwrap();
            fs::write(unpacked.join(name), text).unwrap();
        }
        fs::create_dir_all(&bare).unwrap();
        let installation = Installation::of_file(bare.join("my-app")).unwrap();
        install_files(&installation, &unpacked, true, &logger(&dir)).unwrap();
        assert!(!bare.join("ffmpeg").exists());
        fs::write(unpacked.join("mlm2pro-bt-app"), "v4").unwrap();
        install_files(&installation, &unpacked, false, &logger(&dir)).unwrap();
        assert_eq!(fs::read(bare.join("ffmpeg")).unwrap(), b"ff");
        assert!(
            bare.join("licenses/FFMPEG-LICENSE.txt").is_file(),
            "ours from now on, in the licenses folder"
        );
        assert!(!bare.join("FFMPEG-LICENSE.txt").exists());
        // The same one again is left alone.
        assert!(same_content(&bare.join("ffmpeg"), &bare.join("ffmpeg")));
        assert!(!same_content(&bare.join("ffmpeg"), &installation.target));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The help files an install already has follow the archive; what it
    /// does not have stays absent, and a read-only folder is only noticed.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn help_files_follow_the_archive() {
        let (_keep, dir) = temp_dir();
        let unpacked = dir.join("unpacked");
        fs::create_dir_all(unpacked.join("docs")).unwrap();
        fs::write(unpacked.join("README.md"), "new readme").unwrap();
        fs::write(unpacked.join("docs/shot-history.md"), "new docs").unwrap();
        let install = dir.join("install");
        fs::create_dir_all(install.join("docs")).unwrap();
        fs::write(install.join("README.md"), "old").unwrap();
        fs::write(install.join("docs/shot-history.md"), "old").unwrap();
        fs::write(install.join("docs/user-own.md"), "mine").unwrap();
        update_help_files(&install, &unpacked, &logger(&dir));
        assert_eq!(fs::read(install.join("README.md")).unwrap(), b"new readme");
        assert_eq!(
            fs::read(install.join("docs/shot-history.md")).unwrap(),
            b"new docs"
        );
        assert_eq!(
            fs::read(install.join("docs/user-own.md")).unwrap(),
            b"mine",
            "the user's own file stays"
        );

        // The first pass moved the archive's copies (a real update extracts
        // a fresh archive every time, so this restores what a new download
        // would contain).
        fs::create_dir_all(unpacked.join("docs")).unwrap();
        fs::write(unpacked.join("docs/shot-history.md"), "new docs").unwrap();
        // An install without the folder gets it when the archive carries
        // one; the top-level files stay only where they already are.
        let bare = dir.join("bare");
        fs::create_dir_all(&bare).unwrap();
        update_help_files(&bare, &unpacked, &logger(&dir));
        assert!(
            bare.join("docs/shot-history.md").is_file(),
            "docs/ is created"
        );
        assert!(!bare.join("README.md").exists(), "top level stays put");
        // An archive without docs/ creates nothing.
        let nodocs = dir.join("nodocs");
        fs::create_dir_all(&nodocs).unwrap();
        let empty = dir.join("empty-unpacked");
        fs::create_dir_all(&empty).unwrap();
        fs::write(empty.join("README.md"), "x").unwrap();
        update_help_files(&nodocs, &empty, &logger(&dir));
        assert!(!nodocs.join("docs").exists());

        // A read-only docs folder is noticed, not fatal.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ro = dir.join("ro");
            fs::create_dir_all(ro.join("docs")).unwrap();
            fs::write(ro.join("docs/shot-history.md"), "old").unwrap();
            fs::set_permissions(ro.join("docs"), fs::Permissions::from_mode(0o555)).unwrap();
            update_help_files(&ro, &unpacked, &logger(&dir));
            assert_eq!(fs::read(ro.join("docs/shot-history.md")).unwrap(), b"old");
            fs::set_permissions(ro.join("docs"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// C3-6: the help files refresh even when the archive's FFmpeg is the
    /// install's own. `install_files` used to return at every FFmpeg
    /// outcome — unchanged, absent or replace-failed — before reaching
    /// `update_help_files`, and most releases ship an identical FFmpeg, so
    /// an installed `docs/` and README never caught up.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_help_files_refresh_even_when_ffmpeg_is_unchanged() {
        let (_keep, dir) = temp_dir();
        let unpacked = dir.join("unpacked");
        fs::create_dir_all(unpacked.join("docs")).unwrap();
        fs::write(unpacked.join("README.md"), "new readme").unwrap();
        fs::write(unpacked.join("docs/shot-history.md"), "new docs").unwrap();
        // The archive's FFmpeg is the very one the install carries. The
        // program is named for the platform, as install_files looks for it.
        let exe_name = if cfg!(windows) {
            "MLM2PRO-BT-APP.exe"
        } else {
            "mlm2pro-bt-app"
        };
        fs::write(unpacked.join("ffmpeg"), "same").unwrap();
        fs::write(unpacked.join(exe_name), "v5").unwrap();
        let install = dir.join("install");
        fs::create_dir_all(install.join("docs")).unwrap();
        fs::write(install.join("ffmpeg"), "same").unwrap();
        fs::write(install.join("FFMPEG-LICENSE.txt"), "l").unwrap();
        fs::write(install.join("README.md"), "old").unwrap();
        fs::write(install.join("docs/shot-history.md"), "old").unwrap();
        fs::write(install.join(exe_name), "v4").unwrap();

        let installation = Installation::of_file(install.join(exe_name)).unwrap();
        install_files(&installation, &unpacked, true, &logger(&dir)).unwrap();

        assert_eq!(fs::read(install.join(exe_name)).unwrap(), b"v5");
        assert_eq!(
            fs::read(install.join("ffmpeg")).unwrap(),
            b"same",
            "left alone"
        );
        assert_eq!(fs::read(install.join("README.md")).unwrap(), b"new readme");
        assert_eq!(
            fs::read(install.join("docs/shot-history.md")).unwrap(),
            b"new docs"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// How it is done on Windows.
    #[test]
    fn a_failed_replacement_restores_the_old_file() {
        let (_keep, dir) = temp_dir();
        let (new, target) = (dir.join("new.exe"), dir.join("app.exe"));
        fs::write(&target, "old").unwrap();
        let mut lines = Vec::new();
        let mut log = |l: String| lines.push(l);
        assert!(
            replace_via_old(&new, &target, &mut log).is_err(),
            "there is no new"
        );
        assert_eq!(fs::read(&target).unwrap(), b"old");

        fs::write(&new, "new").unwrap();
        fs::write(old_path(&target), "older").unwrap();
        replace_via_old(&new, &target, &mut log).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(!new.exists() && !old_path(&target).exists());
        let all = lines.join("\n");
        assert!(
            all.contains("moving the new app.exe into place failed"),
            "{all}"
        );
        assert!(
            all.contains("app.exe.old was renamed back to app.exe"),
            "{all}"
        );
        assert!(
            all.contains("the new app.exe is in place") && all.contains("app.exe.old was deleted")
        );
        let dir_text = dir.to_string_lossy().into_owned();
        assert!(!all.contains(&dir_text), "no full path in the lines: {all}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_is_noticed_before_downloading() {
        use std::os::unix::fs::PermissionsExt;
        let (_keep, dir) = temp_dir();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        // Root may write anywhere.
        if fs::write(dir.join("probe"), "").is_err() {
            let error = Staging::create(&dir).err().expect("read-only");
            assert!(error.contains("by hand"), "{error}");
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_macos_bundle_is_found() {
        let bundle = |exe: &str| Installation::of_bundle(Path::new(exe));
        let found = bundle("/Applications/My App.app/Contents/MacOS/mlm2pro-bt-app").unwrap();
        assert_eq!(found.target, Path::new("/Applications/My App.app"));
        assert_eq!(found.dir, Path::new("/Applications"));
        assert!(bundle("/usr/local/bin/mlm2pro-bt-app").is_err());
        assert!(bundle("/x/Contents/MacOS/mlm2pro-bt-app").is_err());
        let translocated = "/private/var/folders/x/T/AppTranslocation/1-2/d/\
                            MLM2PRO-BT-APP.app/Contents/MacOS/mlm2pro-bt-app";
        assert!(bundle(translocated).unwrap_err().contains("Applications"));
    }

    /// The script works in any POSIX shell, so it is tested everywhere.
    #[cfg(unix)]
    #[test]
    fn the_macos_bundle_is_replaced_or_restored() {
        let (_keep, base) = temp_dir();
        let dir = base.join("it's $(a) \"test\"");
        fs::create_dir_all(&dir).unwrap();
        let installation = Installation::of_file(dir.join("App.app")).unwrap();
        let content = || fs::read_to_string(installation.target.join("file")).unwrap();
        let opened = dir.join("opened");
        let opener = dir.join("open.sh");
        fs::write(
            &opener,
            "#!/bin/sh\necho \"$1\" > \"$(dirname \"$0\")/opened\"\n",
        )
        .unwrap();
        let mut chmod = Command::new("chmod");
        assert!(chmod.arg("+x").arg(&opener).status().unwrap().success());
        fs::create_dir(&installation.target).unwrap();
        fs::write(installation.target.join("file"), "old").unwrap();

        for (update, expected) in [(false, "old"), (true, "new")] {
            let staging = dir.join("staging");
            let staged = staging.join("App.app");
            fs::create_dir_all(&staging).unwrap();
            if update {
                fs::create_dir(&staged).unwrap();
                fs::write(staged.join("file"), "new").unwrap();
            }
            let command = replace_bundle_command(&installation, &staged, &staging, &opener);
            // This process does not exit, so wait for one that has.
            let mut gone = Command::new("true").spawn().unwrap();
            gone.wait().unwrap();
            let mut args: Vec<_> = command.get_args().map(|a| a.to_owned()).collect();
            assert_eq!(args[3], *std::process::id().to_string());
            args[3] = gone.id().to_string().into();
            let mut command = Command::new(command.get_program());
            let status = command.args(args).stderr(Stdio::null()).status().unwrap();
            assert!(status.success());

            assert_eq!(content(), expected);
            assert!(!staging.exists() && !old_path(&installation.target).exists());
            let opened = fs::read_to_string(&opened).unwrap();
            assert_eq!(opened.trim_end(), installation.target.to_str().unwrap());
        }
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn the_installed_version_is_started_once() {
        let (_keep, dir) = temp_dir();
        let log = AppLogger::new_with_rotation(dir.join("test.log"), false, false);
        let started = dir.join("started");
        let mut command = Command::new("mkdir");
        command.arg(&started);
        *INSTALLED_UPDATE.lock().unwrap() = Some(command);
        INSTALLED_TAG.lock().unwrap().replace("v9.9.9".to_string());
        start_installed_update(&log, &dir);
        let marker = crate::update_restart::read_marker(&dir).expect("the marker is written");
        assert_eq!(marker.to_version, "v9.9.9");
        assert!(marker.child_pid.is_some() && marker.spawn_error.is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !started.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(started.exists());
        assert!(INSTALLED_UPDATE.lock().unwrap().is_none());

        // A program that cannot be started: the error is in the marker.
        // (Same test: both use the one-slot statics.)
        *INSTALLED_UPDATE.lock().unwrap() = Some(Command::new(
            dir.join("no-such-program-for-the-update-test"),
        ));
        INSTALLED_TAG.lock().unwrap().replace("v9.9.9".to_string());
        start_installed_update(&log, &dir);
        let marker = crate::update_restart::read_marker(&dir).expect("the marker is written");
        assert!(marker.child_pid.is_none() && marker.spawn_error.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftovers_of_updates_are_deleted() {
        let (_keep, dir) = temp_dir();
        let installation = Installation::of_file(dir.join("app.exe")).unwrap();
        let recent = dir.join(format!("{STAGING_PREFIX}1"));
        fs::create_dir(&recent).unwrap();
        for name in ["app.exe", "app.exe.old", "ffmpeg.exe.old", "Settings.old"] {
            fs::write(dir.join(name), "").unwrap();
        }
        cleanup_installation(&installation);
        assert!(!dir.join("app.exe.old").exists() && !dir.join("ffmpeg.exe.old").exists());
        assert!(dir.join("app.exe").exists() && dir.join("Settings.old").exists());
        assert!(recent.exists(), "may still be in use");
        let _ = fs::remove_dir_all(&dir);
    }
}
