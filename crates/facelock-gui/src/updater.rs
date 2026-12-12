use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use facelock_core::gui_protocol::UpgradeManager;

const MANIFEST_TOML: &str = include_str!("../../../models/manifest.toml");
const GITHUB_RELEASES_API: &str = "https://api.github.com/repos/tyvsmith/facelock/releases";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallChannel {
    FedoraCopr { fedora_ver: String },
    FedoraDirectRpm { fedora_ver: String },
    AptRepo { suite: String, legacy_suite: bool },
    DebianDirectDeb { distro_codename: String },
    ArchAur { package_name: String },
    SourceOrUnknown,
}

impl InstallChannel {
    pub fn label(&self) -> String {
        match self {
            Self::FedoraCopr { fedora_ver } => {
                format!("Fedora {fedora_ver} COPR (tyvsmith/facelock)")
            }
            Self::FedoraDirectRpm { fedora_ver } => {
                format!("Fedora {fedora_ver} Direct RPM")
            }
            Self::AptRepo {
                suite,
                legacy_suite,
            } => {
                if *legacy_suite {
                    format!("APT Repository (legacy suite '{suite}' — migrate before 0.4.0)")
                } else {
                    format!("APT Repository (suite '{suite}')")
                }
            }
            Self::DebianDirectDeb { distro_codename } => {
                format!("Debian/Ubuntu Direct DEB ({distro_codename})")
            }
            Self::ArchAur { package_name } => format!("Arch AUR ({package_name})"),
            Self::SourceOrUnknown => "Source / Unpackaged".to_string(),
        }
    }

    pub fn upgrade_manager(&self) -> Option<UpgradeManager> {
        match self {
            Self::FedoraCopr { .. } | Self::FedoraDirectRpm { .. } => Some(UpgradeManager::Dnf),
            Self::AptRepo { .. } | Self::DebianDirectDeb { .. } => Some(UpgradeManager::Apt),
            Self::ArchAur { .. } | Self::SourceOrUnknown => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Clone)]
pub struct ModelManifestCheck {
    pub name: String,
    pub filename: String,
    pub optional: bool,
    pub installed: bool,
    pub checksum_ok: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateReport {
    pub installed_version: String,
    pub installed_pkg_version: Option<String>,
    pub channel: InstallChannel,
    pub latest_version: Option<String>,
    pub latest_tag: Option<String>,
    pub release_url: Option<String>,
    pub release_notes: String,
    pub update_available: bool,
    pub repo_update_version: Option<String>,
    pub direct_asset_url: Option<String>,
    pub direct_asset_name: Option<String>,
    pub manifest_asset_url: Option<String>,
    pub models: Vec<ModelManifestCheck>,
    pub advisories: Vec<String>,
}

#[derive(Deserialize)]
struct ManifestFile {
    models: Vec<ManifestEntry>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    name: String,
    filename: String,
    sha256: String,
    #[serde(default)]
    optional: bool,
}

pub fn detect_install_channel() -> (InstallChannel, Option<String>) {
    // 1. Check RPM (Fedora)
    if let Ok(out) = Command::new("rpm")
        .args(["-q", "--qf", "%{VERSION}-%{RELEASE}", "facelock"])
        .output()
        && out.status.success()
    {
        let pkg_ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let fedora_ver = read_os_release_field("VERSION_ID").unwrap_or_else(|| "44".to_string());
        let has_copr = fs::read_dir("/etc/yum.repos.d")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.contains("facelock") && n.contains("copr")
            });
        let ch = if has_copr {
            InstallChannel::FedoraCopr { fedora_ver }
        } else {
            InstallChannel::FedoraDirectRpm { fedora_ver }
        };
        return (ch, Some(pkg_ver));
    }

    // 2. Check dpkg (Debian/Ubuntu)
    if let Ok(out) = Command::new("dpkg-query")
        .args(["-W", "-f", "${Version}", "facelock"])
        .output()
        && out.status.success()
    {
        let pkg_ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let apt_info = read_apt_suite();
        let ch = match apt_info {
            Some((suite, legacy)) => InstallChannel::AptRepo {
                suite,
                legacy_suite: legacy,
            },
            None => InstallChannel::DebianDirectDeb {
                distro_codename: read_os_release_field("VERSION_CODENAME")
                    .unwrap_or_else(|| "trixie".to_string()),
            },
        };
        return (ch, Some(pkg_ver));
    }

    // 3. Check pacman (Arch)
    for pkg in ["facelock", "facelock-bin", "facelock-git"] {
        if let Ok(out) = Command::new("pacman").args(["-Q", pkg]).output()
            && out.status.success()
        {
            let pkg_ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (
                InstallChannel::ArchAur {
                    package_name: pkg.to_string(),
                },
                Some(pkg_ver),
            );
        }
    }

    (InstallChannel::SourceOrUnknown, None)
}

fn read_os_release_field(key: &str) -> Option<String> {
    let text = fs::read_to_string("/etc/os-release").ok()?;
    for line in text.lines() {
        if let Some(val) = line.strip_prefix(&format!("{key}=")) {
            return Some(val.trim_matches('"').to_string());
        }
    }
    None
}

fn read_apt_suite() -> Option<(String, bool)> {
    let dir = fs::read_dir("/etc/apt/sources.list.d").ok()?;
    for entry in dir.flatten() {
        let path = entry.path();
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if !content.contains("tysmith.me/facelock/apt") {
            continue;
        }
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || !trimmed.contains("tysmith.me/facelock/apt") {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if let Some(idx) = parts
                .iter()
                .position(|p| p.contains("tysmith.me/facelock/apt"))
                && let Some(suite) = parts.get(idx + 1)
            {
                let legacy = *suite == "main" || *suite == "legacy";
                return Some(((*suite).to_string(), legacy));
            }
        }
    }
    None
}

pub fn check_updates(installed_version: &str, include_prereleases: bool) -> Result<UpdateReport> {
    let (channel, installed_pkg_version) = detect_install_channel();
    let mut advisories = Vec::new();

    if let InstallChannel::AptRepo {
        ref suite,
        legacy_suite: true,
    } = channel
    {
        advisories.push(format!(
            "Your APT source uses legacy suite '{suite}'. Rewrite it to 'trixie' (Debian 13) or 'resolute' (Ubuntu 26.04) before 0.4.0."
        ));
    }

    let repo_update_version = probe_distro_repo_update(&channel);

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .context("failed to build HTTP client")?;

    let resp = client
        .get(GITHUB_RELEASES_API)
        .header(
            reqwest::header::USER_AGENT,
            format!("facelock-gui/{installed_version}"),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .context("failed to query GitHub releases API")?;

    if !resp.status().is_success() {
        bail!("GitHub releases API returned HTTP {}", resp.status());
    }

    let body = resp.text().context("failed to read releases response")?;
    let releases: Vec<GitHubRelease> =
        serde_json::from_str(&body).context("failed to parse GitHub releases JSON")?;

    let target_release = releases
        .into_iter()
        .find(|r| !r.draft && (include_prereleases || !r.prerelease));

    let (
        latest_version,
        latest_tag,
        release_url,
        release_notes,
        update_available,
        direct_asset_url,
        direct_asset_name,
        manifest_asset_url,
    ) = if let Some(rel) = target_release {
        let ver = rel.tag_name.trim_start_matches('v').to_string();
        let newer = is_version_newer(installed_version, &ver) || repo_update_version.is_some();
        let (asset_url, asset_name) = match_release_asset(&channel, &rel.assets);
        let manifest_url = rel
            .assets
            .iter()
            .find(|a| a.name == "MANIFEST.json")
            .map(|a| a.browser_download_url.clone());
        let notes = if rel.body.trim().is_empty() {
            rel.name.clone()
        } else {
            rel.body.clone()
        };
        (
            Some(ver),
            Some(rel.tag_name),
            Some(rel.html_url),
            notes,
            newer,
            asset_url,
            asset_name,
            manifest_url,
        )
    } else {
        (
            None,
            None,
            None,
            "No published releases found.".to_string(),
            repo_update_version.is_some(),
            None,
            None,
            None,
        )
    };

    let models = check_local_models();

    Ok(UpdateReport {
        installed_version: installed_version.to_string(),
        installed_pkg_version,
        channel,
        latest_version,
        latest_tag,
        release_url,
        release_notes,
        update_available,
        repo_update_version,
        direct_asset_url,
        direct_asset_name,
        manifest_asset_url,
        models,
        advisories,
    })
}

fn probe_distro_repo_update(channel: &InstallChannel) -> Option<String> {
    match channel {
        InstallChannel::FedoraCopr { .. } => {
            let out = Command::new("dnf")
                .args(["check-update", "-q", "facelock"])
                .output()
                .ok()?;
            // dnf check-update exits 100 when updates are available.
            if out.status.code() == Some(100) {
                let text = String::from_utf8_lossy(&out.stdout);
                text.lines()
                    .find(|l| l.starts_with("facelock."))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .map(ToString::to_string)
            } else {
                None
            }
        }
        InstallChannel::AptRepo { .. } => {
            let out = Command::new("apt-cache")
                .args(["policy", "facelock"])
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            let mut installed = None;
            let mut candidate = None;
            for line in text.lines() {
                let t = line.trim();
                if let Some(v) = t.strip_prefix("Installed:") {
                    installed = Some(v.trim().to_string());
                } else if let Some(v) = t.strip_prefix("Candidate:") {
                    candidate = Some(v.trim().to_string());
                }
            }
            match (installed, candidate) {
                (Some(i), Some(c)) if c != "(none)" && i != c => Some(c),
                _ => None,
            }
        }
        _ => None,
    }
}

fn match_release_asset(
    channel: &InstallChannel,
    assets: &[GitHubAsset],
) -> (Option<String>, Option<String>) {
    match channel {
        InstallChannel::FedoraDirectRpm { fedora_ver } => {
            let needle = format!(".fc{fedora_ver}.x86_64.rpm");
            assets
                .iter()
                .find(|a| a.name.ends_with(&needle))
                .map(|a| (Some(a.browser_download_url.clone()), Some(a.name.clone())))
                .unwrap_or((None, None))
        }
        InstallChannel::DebianDirectDeb { distro_codename } => {
            let needle = if distro_codename.contains("resolute") || distro_codename.contains("26.04")
            {
                "ubuntu26.04.1_amd64.deb"
            } else {
                "deb13u1_amd64.deb"
            };
            assets
                .iter()
                .find(|a| a.name.ends_with(needle))
                .map(|a| (Some(a.browser_download_url.clone()), Some(a.name.clone())))
                .unwrap_or((None, None))
        }
        _ => (None, None),
    }
}

/// Download and SHA-256 verify a direct package asset against `MANIFEST.json`.
///
/// Stages the package inside a private `0700` temporary directory (`create_new`)
/// and returns `(path, expected_sha256)` so the privileged helper copies it into
/// a root-owned directory and re-verifies the digest before installing.
pub fn download_and_verify_package(
    asset_url: &str,
    asset_name: &str,
    manifest_url: &str,
) -> Result<(PathBuf, String)> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .context("failed to build download HTTP client")?;

    let manifest_text = client
        .get(manifest_url)
        .header(reqwest::header::USER_AGENT, "facelock-gui")
        .send()
        .context("failed to download MANIFEST.json")?
        .error_for_status()?
        .text()?;

    let manifest_json: serde_json::Value =
        serde_json::from_str(&manifest_text).context("invalid MANIFEST.json")?;
    let expected_sha = find_manifest_sha(&manifest_json, asset_name)
        .with_context(|| format!("MANIFEST.json does not contain SHA-256 for {asset_name}"))?;

    let bytes = client
        .get(asset_url)
        .header(reqwest::header::USER_AGENT, "facelock-gui")
        .send()
        .context("failed to download package asset")?
        .error_for_status()?
        .bytes()?;

    let actual_sha = sha256_hex(&bytes);
    if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
        bail!(
            "SHA-256 verification failed for {asset_name}: expected {expected_sha}, got {actual_sha}"
        );
    }

    let safe_name = Path::new(asset_name)
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid asset filename")?;
    let dest_dir = tempfile::Builder::new()
        .prefix("facelock-update-")
        .tempdir()
        .context("failed to create private staging directory")?;
    let dest = dest_dir.path().join(safe_name);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .context("failed to create staged package file")?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    let _ = dest_dir.keep();
    Ok((dest, expected_sha))
}

fn find_manifest_sha(manifest: &serde_json::Value, asset_name: &str) -> Option<String> {
    if let Some(assets) = manifest.get("assets").and_then(|v| v.as_array()) {
        for item in assets {
            let name_match = item.get("name").and_then(|n| n.as_str()) == Some(asset_name)
                || item.get("stored_name").and_then(|n| n.as_str()) == Some(asset_name);
            if name_match
                && let Some(sha) = item.get("sha256").and_then(|s| s.as_str())
            {
                return Some(sha.to_string());
            }
        }
    }
    if let Some(obj) = manifest.get(asset_name)
        && let Some(sha) = obj.get("sha256").and_then(|s| s.as_str())
    {
        return Some(sha.to_string());
    }
    None
}

pub fn check_local_models() -> Vec<ModelManifestCheck> {
    let Ok(manifest) = toml::from_str::<ManifestFile>(MANIFEST_TOML) else {
        return Vec::new();
    };
    let model_dir = Path::new(facelock_core::paths::DEFAULT_MODEL_DIR);
    manifest
        .models
        .into_iter()
        .map(|entry| {
            let path = model_dir.join(&entry.filename);
            let installed = path.is_file();
            let checksum_ok = if installed {
                fs::read(&path)
                    .map(|bytes| sha256_hex(&bytes) == entry.sha256)
                    .unwrap_or(false)
            } else {
                false
            };
            ModelManifestCheck {
                name: entry.name,
                filename: entry.filename,
                optional: entry.optional,
                installed,
                checksum_ok,
            }
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest.as_slice() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn is_version_newer(current: &str, candidate: &str) -> bool {
    let cur = parse_semver(current);
    let cand = parse_semver(candidate);
    cand > cur
}

fn parse_semver(s: &str) -> (u64, u64, u64, bool) {
    let clean = s.trim().trim_start_matches('v');
    let (core, is_pre) = match clean.split_once('-') {
        Some((c, _)) => (c, true),
        None => (clean, false),
    };
    let mut parts = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    // Stable release (!is_pre) outranks prerelease of same triple.
    (major, minor, patch, !is_pre)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_prereleases() {
        assert!(is_version_newer("0.2.0", "0.3.0"));
        assert!(is_version_newer("0.3.0-rc.1", "0.3.0"));
        assert!(!is_version_newer("0.3.0", "0.3.0-rc.1"));
        assert!(!is_version_newer("0.3.0", "0.2.9"));
    }

    #[test]
    fn manifest_sha_lookup_works() {
        let json = serde_json::json!({
            "assets": [
                { "name": "facelock-0.3.0-1.fc44.x86_64.rpm", "sha256": "abc123" }
            ]
        });
        assert_eq!(
            find_manifest_sha(&json, "facelock-0.3.0-1.fc44.x86_64.rpm").as_deref(),
            Some("abc123")
        );
    }
}
