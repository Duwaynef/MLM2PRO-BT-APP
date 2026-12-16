//! GitHub release update checker.

use crate::logger::AppLogger;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub html_url: Option<String>,
    pub tag_name: Option<String>,
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
}

fn parse_version_tuple(tag: &str) -> Option<Vec<u32>> {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    // Strip any `-prerelease` or `+build` metadata before splitting numeric segments.
    let core = trimmed.split(['-', '+']).next().unwrap_or("");
    if core.is_empty() {
        return None;
    }
    let parts: Option<Vec<u32>> = core.split('.').map(|p| p.parse::<u32>().ok()).collect();
    parts.filter(|v| !v.is_empty())
}

fn is_prerelease_tag(tag: &str) -> bool {
    tag.contains('-')
}

pub fn is_newer_version(current: &str, latest_tag: &str) -> bool {
    if is_prerelease_tag(latest_tag) {
        return false;
    }
    let (Some(mut cur), Some(mut lat)) = (
        parse_version_tuple(current),
        parse_version_tuple(latest_tag),
    ) else {
        return false;
    };
    let len = cur.len().max(lat.len());
    cur.resize(len, 0);
    lat.resize(len, 0);
    lat > cur
}

/// Pick the newest non-draft, non-prerelease release strictly newer than `current_version`.
fn select_best_update(
    releases: Vec<GitHubRelease>,
    current_version: &str,
) -> Option<GitHubRelease> {
    let mut best: Option<(Vec<u32>, GitHubRelease)> = None;
    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(tag) = release.tag_name.as_deref() else {
            continue;
        };
        if tag.eq_ignore_ascii_case("debug") || !is_newer_version(current_version, tag) {
            continue;
        }
        let Some(ver) = parse_version_tuple(tag) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((best_ver, _)) => {
                let len = best_ver.len().max(ver.len());
                let mut a = best_ver.clone();
                let mut b = ver.clone();
                a.resize(len, 0);
                b.resize(len, 0);
                b > a
            }
        };
        if replace {
            best = Some((ver, release));
        }
    }
    best.map(|(_, r)| r)
}

pub async fn check_for_updates(
    owner: &str,
    repo: &str,
    current_version: &str,
    logger: &AppLogger,
) -> Option<GitHubRelease> {
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;

    let resp = match client
        .get(&url)
        .header("User-Agent", "MLM2PRO-BT-APP")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            logger.warn(format!("Error checking for updates: {e}"));
            return None;
        }
    };

    if !resp.status().is_success() {
        logger.warn(format!(
            "GitHub update check returned HTTP {}",
            resp.status()
        ));
        return None;
    }

    let releases: Vec<GitHubRelease> = match resp.json().await {
        Ok(r) => r,
        Err(e) => {
            logger.error(format!("Error parsing GitHub releases: {e}"));
            return None;
        }
    };

    let release = select_best_update(releases, current_version)?;
    if let Some(tag) = &release.tag_name {
        logger.info(format!("Update available: {tag}"));
    }
    if let Some(body) = &release.body {
        logger.debug(format!("Release notes:\n{body}"));
    }
    Some(release)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(is_newer_version("1.5.2.0", "v1.6.0.0"));
        assert!(is_newer_version("2.0.0", "v2.0.1"));
        assert!(!is_newer_version("2.0.0", "v2.0.0.0"));
        assert!(!is_newer_version("2.0.0", "V1.5.2.0"));
        // Prerelease suffixes must never be treated as newer stable versions.
        assert!(!is_newer_version("2.0.0", "v2.0.0-beta.1"));
        assert!(!is_newer_version("2.0.1", "v2.0.1-rc1"));
        assert!(!is_newer_version("2.0.0", "nightly"));
    }

    #[test]
    fn select_best_update_skips_drafts_prereleases_and_out_of_order_tags() {
        let mk = |tag: &str, draft: bool, prerelease: bool| GitHubRelease {
            html_url: Some(format!("https://example.test/{tag}")),
            tag_name: Some(tag.to_string()),
            body: None,
            draft,
            prerelease,
        };
        let releases = vec![
            mk("nightly", false, false),
            mk("v2.2.0", true, false),
            mk("v2.1.5", false, true),
            mk("v1.9.9", false, false),
            mk("v2.0.5", false, false),
            mk("v2.1.0", false, false),
        ];
        let picked = select_best_update(releases, "2.0.0").expect("should find v2.1.0");
        assert_eq!(picked.tag_name.as_deref(), Some("v2.1.0"));
    }
}
