use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct CapabilitiesReport {
    pub version: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IsEnrolledReport {
    pub user: String,
    pub enrolled: bool,
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PamStatusReport {
    #[serde(default)]
    pub module_path: Option<String>,
    #[serde(default)]
    pub directories: Vec<PamDirReport>,
    #[serde(default)]
    pub services: Vec<PamServiceRow>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PamDirReport {
    pub path: String,
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PamServiceRow {
    pub service: String,
    #[serde(default)]
    pub path: Option<String>,
    pub action: String,
    #[serde(default)]
    pub backup: Option<String>,
    #[serde(default)]
    pub shadows: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HyprlockState {
    pub summary: String,
}

pub fn resolve_facelock_cli() -> String {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("facelock");
        if sibling.is_file() {
            return sibling.display().to_string();
        }
    }
    if Path::new("/usr/bin/facelock").is_file() {
        "/usr/bin/facelock".to_string()
    } else {
        "facelock".to_string()
    }
}

pub fn current_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

pub fn probe_capabilities() -> Result<CapabilitiesReport> {
    let bin = resolve_facelock_cli();
    let out = Command::new(&bin)
        .args(["capabilities", "--json"])
        .output()
        .with_context(|| format!("failed to invoke {bin} capabilities --json"))?;
    if !out.status.success() {
        anyhow::bail!(
            "capabilities failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).context("invalid JSON from facelock capabilities")
}

pub fn probe_is_enrolled() -> Result<IsEnrolledReport> {
    let bin = resolve_facelock_cli();
    let out = Command::new(&bin)
        .args(["is-enrolled", "--json"])
        .output()
        .with_context(|| format!("failed to invoke {bin} is-enrolled --json"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        anyhow::bail!(
            "is-enrolled failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    serde_json::from_str(text.trim()).context("invalid JSON from facelock is-enrolled")
}

pub fn probe_pam_status_all() -> Result<PamStatusReport> {
    let bin = resolve_facelock_cli();
    let out = Command::new(&bin)
        .args(["pam", "status", "--all", "--json"])
        .output()
        .with_context(|| format!("failed to invoke {bin} pam status --all --json"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        anyhow::bail!(
            "pam status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    serde_json::from_str(text.trim()).context("invalid JSON from facelock pam status")
}

pub fn probe_hyprlock_status() -> HyprlockState {
    let bin = resolve_facelock_cli();
    let Ok(out) = Command::new(&bin).args(["hyprlock", "status"]).output() else {
        return HyprlockState {
            summary: "Unable to query hyprlock status".to_string(),
        };
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let summary = if stdout.is_empty() { stderr } else { stdout };
    HyprlockState { summary }
}

pub fn run_hyprlock_toggle(enable: bool, no_icon: bool) -> Result<String> {
    let bin = resolve_facelock_cli();
    let mut args = vec!["hyprlock", if enable { "enable" } else { "disable" }];
    if enable && no_icon {
        args.push("--no-icon");
    }
    let out = Command::new(&bin)
        .args(&args)
        .output()
        .with_context(|| format!("failed to run {bin} hyprlock"))?;
    let msg = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    )
    .trim()
    .to_string();
    if !out.status.success() {
        anyhow::bail!("{}", if msg.is_empty() { "hyprlock command failed".into() } else { msg });
    }
    Ok(msg)
}
