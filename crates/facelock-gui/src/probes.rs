use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct CapabilitiesReport {
    pub version: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct IsEnrolledReport {
    pub user: String,
    pub enrolled: bool,
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct PamStatusReport {
    #[serde(default)]
    pub module_path: Option<String>,
    #[serde(default)]
    pub directories: Vec<PamDirReport>,
    #[serde(default)]
    pub services: Vec<PamServiceRow>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct PamDirReport {
    pub path: String,
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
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

#[derive(Debug, Clone)]
pub struct DetectedCamera {
    pub path: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct BackendOption {
    pub key: String,
    pub label: String,
}

pub fn probe_local_cameras() -> Vec<DetectedCamera> {
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return Vec::new();
    };

    let mut parsed: Vec<(u32, String, String, bool)> = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        let Some(num_str) = fname.strip_prefix("video") else {
            continue;
        };
        let Ok(num) = num_str.parse::<u32>() else {
            continue;
        };
        let node_dir = entry.path();
        let index = fs::read_to_string(node_dir.join("index"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let raw_name = fs::read_to_string(node_dir.join("name"))
            .unwrap_or_else(|_| fname.clone())
            .trim()
            .to_string();
        parsed.push((num, fname, raw_name, index == 0));
    }

    parsed.sort_by_key(|(num, _, _, _)| *num);

    let has_primary = parsed.iter().any(|(_, _, _, is_primary)| *is_primary);
    parsed
        .into_iter()
        .filter(|(_, _, _, is_primary)| !has_primary || *is_primary)
        .map(|(_, fname, raw_name, _)| {
            let path = format!("/dev/{fname}");
            let lower = raw_name.to_ascii_lowercase();
            let ir_tag = if lower.contains("ir ")
                || lower.contains(" ir")
                || lower.contains("infrared")
                || lower.ends_with("ir")
            {
                " [IR]"
            } else {
                ""
            };
            let short_name = raw_name.split(':').next().unwrap_or(&raw_name).trim();
            DetectedCamera {
                label: format!("{short_name}{ir_tag} ({path})"),
                path,
            }
        })
        .collect()
}

pub fn probe_available_backends(include_auto: bool) -> Vec<BackendOption> {
    let mut out = Vec::new();
    if include_auto {
        out.push(BackendOption {
            key: "auto".to_string(),
            label: "Automatic (Recommended)".to_string(),
        });
    }
    out.push(BackendOption {
        key: "cpu".to_string(),
        label: "CPU (Ready)".to_string(),
    });

    let lib_dirs = [
        "/usr/lib64",
        "/usr/lib",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ];

    let has_lib = |prefix: &str| -> bool {
        lib_dirs.iter().any(|dir| {
            fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(prefix))
        })
    };

    let has_nvidia = Path::new("/dev/nvidia0").exists() || Path::new("/dev/nvidiactl").exists();
    if has_lib("libonnxruntime_providers_cuda.so") {
        out.push(BackendOption {
            key: "cuda".to_string(),
            label: "NVIDIA CUDA (Ready)".to_string(),
        });
    } else if has_nvidia {
        out.push(BackendOption {
            key: "cuda".to_string(),
            label: "NVIDIA CUDA (Needs ORT CUDA package)".to_string(),
        });
    }

    let has_rocm = Path::new("/dev/kfd").exists();
    if has_lib("libonnxruntime_providers_rocm.so") {
        out.push(BackendOption {
            key: "rocm".to_string(),
            label: "AMD ROCm (Ready)".to_string(),
        });
    } else if has_rocm {
        out.push(BackendOption {
            key: "rocm".to_string(),
            label: "AMD ROCm (Needs ORT ROCm package)".to_string(),
        });
    }

    if has_lib("libonnxruntime_providers_openvino.so") {
        out.push(BackendOption {
            key: "openvino".to_string(),
            label: "Intel OpenVINO (Ready)".to_string(),
        });
    }

    out
}

pub fn probe_capabilities() -> Result<CapabilitiesReport> {
    let bin = resolve_facelock_cli();
    let out = Command::new(&bin)
        .args(["capabilities", "--json"])
        .stdin(Stdio::null())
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
        .stdin(Stdio::null())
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
        .stdin(Stdio::null())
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
    let Ok(out) = Command::new(&bin)
        .args(["hyprlock", "status"])
        .stdin(Stdio::null())
        .output() else {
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
        .stdin(Stdio::null())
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
