//! Packing the log files, and optionally the settings, into one zip for support.

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Local, Timelike};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

/// Writes `appLog.log`, its split files, the `logs/` folder of `data_dir` and
/// the files of a failed update restart (`appLog.prev.log`, `update-start.txt`,
/// `update-restart.json`) into the zip `dest`; with `include_settings` also `Settings.json` and its
/// backups. Returns how many files it holds. `dest` is only replaced on success.
pub fn export_logs(data_dir: &Path, dest: &Path, include_settings: bool) -> Result<usize> {
    let mut files = Vec::new();
    for entry in fs::read_dir(data_dir).context("the app folder cannot be read")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_log = name == "appLog.log"
            || name.starts_with("appLog.log.")
            || crate::update_restart::FILES.contains(&name.as_str());
        let is_settings = name == "Settings.json" || name.starts_with("Settings.json.before-");
        if (is_log || (include_settings && is_settings)) && entry.file_type()?.is_file() {
            files.push((name, entry.path()));
        }
    }
    collect(&data_dir.join("logs"), "logs", &mut files)?;
    anyhow::ensure!(!files.is_empty(), "there are no log files yet");
    files.sort();

    let mut partial = dest.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let written = write_zip(&partial, &files)
        .and_then(|()| fs::rename(&partial, dest).context("the zip file cannot be saved"));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map(|()| files.len())
}

/// All files below `dir`, named `<prefix>/...`. Links are not followed.
fn collect(dir: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("{prefix} cannot be read")),
    };
    for entry in entries {
        let entry = entry?;
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(&entry.path(), &name, files)?;
        } else if kind.is_file() {
            files.push((name, entry.path()));
        }
    }
    Ok(())
}

fn write_zip(path: &Path, files: &[(String, PathBuf)]) -> Result<()> {
    let file = File::create(path).context("the zip file cannot be created")?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, source) in files {
        let mut source = File::open(source).with_context(|| format!("{name} cannot be read"))?;
        let modified = source.metadata().and_then(|m| m.modified()).ok();
        let options = match modified.and_then(|time| zip_time(time.into())) {
            Some(time) => options.last_modified_time(time),
            None => options,
        };
        zip.start_file(name.as_str(), options)?;
        io::copy(&mut source, &mut zip).with_context(|| format!("{name} was not packed"))?;
    }
    zip.finish()?.sync_all()?;
    Ok(())
}

/// The local time as zip files store it, `None` outside of its years.
fn zip_time(time: DateTime<Local>) -> Option<zip::DateTime> {
    zip::DateTime::from_date_and_time(
        u16::try_from(time.year()).ok()?,
        time.month() as u8,
        time.day() as u8,
        time.hour() as u8,
        time.minute() as u8,
        time.second() as u8,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(path: &Path) -> Vec<String> {
        let zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut names: Vec<String> = zip.file_names().map(str::to_string).collect();
        names.sort();
        names
    }

    #[test]
    fn packs_logs_and_settings_only_on_request() {
        let temp_guard = crate::testdirs::TempDirGuard::new("log-export");
        let dir = temp_guard.path().to_path_buf();
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("logs/old")).unwrap();
        for name in [
            "appLog.log",
            "appLog.log.1",
            "logs/appLog-1.log",
            "logs/old/appLog-0.log",
            "Settings.json",
            "Settings.json.before-upgrade-1",
            "other.txt",
        ] {
            fs::write(dir.join(name), name).unwrap();
        }
        let dest = dir.join("out.zip");
        let logs = [
            "appLog.log",
            "appLog.log.1",
            "logs/appLog-1.log",
            "logs/old/appLog-0.log",
        ];

        assert_eq!(export_logs(&dir, &dest, false).unwrap(), 4);
        assert_eq!(names(&dest), logs);

        assert_eq!(export_logs(&dir, &dest, true).unwrap(), 6);
        let mut all = vec!["Settings.json", "Settings.json.before-upgrade-1"];
        all.extend(logs);
        assert_eq!(names(&dest), all);
        assert!(!dir.join("out.zip.partial").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_files_of_an_update_restart_are_packed_when_they_exist() {
        let temp_guard = crate::testdirs::TempDirGuard::new("log-export-restart");
        let dir = temp_guard.path().to_path_buf();
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("out.zip");
        fs::write(dir.join("appLog.log"), "log").unwrap();
        assert_eq!(export_logs(&dir, &dest, false).unwrap(), 1);
        for name in ["appLog.prev.log", "update-start.txt", "update-restart.json"] {
            fs::write(dir.join(name), name).unwrap();
        }
        assert_eq!(export_logs(&dir, &dest, false).unwrap(), 4);
        assert_eq!(
            names(&dest),
            [
                "appLog.log",
                "appLog.prev.log",
                "update-restart.json",
                "update-start.txt"
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
