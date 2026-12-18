use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use base64::Engine as _;

use facelock_core::config::Config;
use facelock_core::fs_security::{create_new_file, ensure_dir, ensure_mode, is_symlink, open_no_follow, sync_parent_dir};
use facelock_core::gui_protocol::{
    AuditLogPayload, ConfigPatch, ConfigSnapshot, PamPolicySettings, QuirkFileEntry,
    SaveConfigOutcome, SnapshotFileInfo, SnapshotImagePayload, SnapshotListPayload,
};
use facelock_core::paths;

pub const QUIRKS_DIR: &str = "/etc/facelock/quirks.d";
pub const BUILTIN_QUIRK_FILE: &str = "00-defaults.toml";

/// Validate a single-component filename confined to a directory.
pub fn validate_confined_filename<'a>(name: &'a str, required_ext: &str) -> Result<&'a str> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        bail!("invalid filename: {name:?}");
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => bail!("filename must be a single path component: {name:?}"),
    }
    if !name.ends_with(required_ext) {
        bail!("filename must end with {required_ext}: {name:?}");
    }
    Ok(name)
}

/// Extract `[security.pam_policy]` from raw TOML without modifying `facelock-core`'s schema.
pub fn extract_pam_policy(raw: &str) -> PamPolicySettings {
    let Ok(val) = toml::from_str::<toml::Value>(raw) else {
        return PamPolicySettings::default();
    };
    let Some(policy) = val
        .get("security")
        .and_then(|s| s.get("pam_policy"))
    else {
        return PamPolicySettings::default();
    };
    PamPolicySettings {
        allowed_services: string_array(policy.get("allowed_services")),
        denied_services: string_array(policy.get("denied_services")),
    }
}

fn string_array(val: Option<&toml::Value>) -> Vec<String> {
    val.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn load_config_snapshot(path: &Path) -> ConfigSnapshot {
    if !path.exists() {
        return ConfigSnapshot {
            path: path.display().to_string(),
            exists: false,
            raw_toml: String::new(),
            parsed: Config::default(),
            pam_policy: PamPolicySettings::default(),
            valid: true,
            parse_error: None,
        };
    }

    match read_regular_text(path) {
        Ok(raw_toml) => {
            let pam_policy = extract_pam_policy(&raw_toml);
            match Config::parse(&raw_toml) {
                Ok(parsed) => ConfigSnapshot {
                    path: path.display().to_string(),
                    exists: true,
                    raw_toml,
                    parsed,
                    pam_policy,
                    valid: true,
                    parse_error: None,
                },
                Err(e) => ConfigSnapshot {
                    path: path.display().to_string(),
                    exists: true,
                    raw_toml,
                    parsed: Config::default(),
                    pam_policy,
                    valid: false,
                    parse_error: Some(e.to_string()),
                },
            }
        }
        Err(e) => ConfigSnapshot {
            path: path.display().to_string(),
            exists: true,
            raw_toml: String::new(),
            parsed: Config::default(),
            pam_policy: PamPolicySettings::default(),
            valid: false,
            parse_error: Some(e.to_string()),
        },
    }
}

fn read_regular_text(path: &Path) -> Result<String> {
    if is_symlink(path) {
        bail!("refusing to follow symlink at {}", path.display());
    }
    let mut file = open_no_follow(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let mut buf = String::new();
    file.read_to_string(&mut buf)
        .with_context(|| format!("failed to read {}", path.display()))?;
    Ok(buf)
}

/// Atomically replace a root-owned 0644 file, refusing symlinks at target.
pub fn write_atomic_config_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    if is_symlink(path) {
        bail!("refusing to write through symlink at {}", path.display());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("target path has no parent directory")?;
    ensure_dir(parent, 0o755)
        .with_context(|| format!("failed to ensure directory {}", parent.display()))?;

    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("target path has invalid filename")?;
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".{filename}.tmp.{pid}.{nanos}"));

    let mut tmp = create_new_file(&tmp_path, mode)
        .with_context(|| format!("failed to create staging file {}", tmp_path.display()))?
        .context("staging temp file collided")?;

    if let Err(err) = (|| -> Result<()> {
        tmp.write_all(bytes)?;
        tmp.sync_all()?;
        ensure_mode(&tmp_path, mode)?;
        Ok(())
    })() {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(tmp);

    if is_symlink(path) {
        let _ = fs::remove_file(&tmp_path);
        bail!("refusing to replace symlink at {}", path.display());
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("failed to publish {}", path.display()));
    }

    sync_parent_dir(path)
        .with_context(|| format!("failed to sync parent of {}", path.display()))?;
    Ok(())
}

/// Serialize structured `Config` and `[security.pam_policy]` into clean TOML
/// and validate round-trip parsing before returning.
pub fn render_structured_config(
    config: &Config,
    pam_policy: &PamPolicySettings,
) -> Result<String> {
    let mut table = toml::Value::try_from(config)
        .context("failed to serialize configuration")?
        .as_table()
        .cloned()
        .context("configuration did not serialize to a TOML table")?;

    if !pam_policy.allowed_services.is_empty() || !pam_policy.denied_services.is_empty() {
        let sec_entry = table
            .entry("security")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if let Some(sec_table) = sec_entry.as_table_mut() {
            let mut policy_table = toml::map::Map::new();
            if !pam_policy.allowed_services.is_empty() {
                policy_table.insert(
                    "allowed_services".to_string(),
                    toml::Value::Array(
                        pam_policy
                            .allowed_services
                            .iter()
                            .cloned()
                            .map(toml::Value::String)
                            .collect(),
                    ),
                );
            }
            if !pam_policy.denied_services.is_empty() {
                policy_table.insert(
                    "denied_services".to_string(),
                    toml::Value::Array(
                        pam_policy
                            .denied_services
                            .iter()
                            .cloned()
                            .map(toml::Value::String)
                            .collect(),
                    ),
                );
            }
            sec_table.insert("pam_policy".to_string(), toml::Value::Table(policy_table));
        }
    }

    let rendered = toml::to_string_pretty(&table).context("failed to render TOML")?;
    Config::parse(&rendered).map_err(|e| anyhow::anyhow!("generated config failed validation: {e}"))?;
    Ok(format!(
        "# Managed by Facelock\n# Location: {}\n\n{rendered}",
        paths::DEFAULT_CONFIG_PATH
    ))
}

/// Mirror `facelock_cli::commands::config::needs_daemon_restart` plus encryption/model keys.
pub fn needs_daemon_restart(old: &Config, new: &Config) -> bool {
    old.recognition.detector_model != new.recognition.detector_model
        || old.recognition.detector_sha256 != new.recognition.detector_sha256
        || old.recognition.embedder_model != new.recognition.embedder_model
        || old.recognition.embedder_sha256 != new.recognition.embedder_sha256
        || old.recognition.execution_provider != new.recognition.execution_provider
        || old.recognition.threads != new.recognition.threads
        || old.device.path != new.device.path
        || old.device.ir_emitter != new.device.ir_emitter
        || old.device.ir_led != new.device.ir_led
        || old.device.keep_format != new.device.keep_format
        || old.device.rotation != new.device.rotation
        || old.recognition.detection_confidence != new.recognition.detection_confidence
        || old.recognition.nms_threshold != new.recognition.nms_threshold
        || old.recognition.threshold != new.recognition.threshold
        || old.recognition.timeout_secs != new.recognition.timeout_secs
        || old.security.require_ir != new.security.require_ir
        || old.security.min_auth_frames != new.security.min_auth_frames
        || old.security.require_frame_variance != new.security.require_frame_variance
        || old.security.require_landmark_liveness != new.security.require_landmark_liveness
        || old.encryption.method != new.encryption.method
        || old.encryption.key_path != new.encryption.key_path
        || old.encryption.sealed_key_path != new.encryption.sealed_key_path
        || old.tpm.pcr_binding != new.tpm.pcr_binding
        || old.tpm.pcr_indices != new.tpm.pcr_indices
        || old.tpm.tcti != new.tpm.tcti
        || old.storage.db_path != new.storage.db_path
        || old.daemon.model_dir != new.daemon.model_dir
        || old.daemon.idle_timeout_secs != new.daemon.idle_timeout_secs
}

pub fn save_raw_config_at(
    path: &Path,
    content: &str,
    restart_fn: impl FnOnce() -> Result<()>,
    restart_if_needed: bool,
) -> Result<SaveConfigOutcome> {
    let new_cfg =
        Config::parse(content).map_err(|e| anyhow::anyhow!("invalid configuration: {e}"))?;
    let old_cfg = Config::load_from(path).ok();

    write_atomic_config_file(path, content.as_bytes(), 0o644)?;

    let restart_required = old_cfg
        .as_ref()
        .is_some_and(|old| needs_daemon_restart(old, &new_cfg));
    let mut daemon_restarted = false;
    let mut message = format!("Saved configuration to {}", path.display());
    if restart_required && restart_if_needed {
        match restart_fn() {
            Ok(()) => {
                daemon_restarted = true;
                message.push_str(" and restarted daemon");
            }
            Err(e) => {
                message.push_str(&format!(" (daemon restart failed: {e})"));
            }
        }
    }

    Ok(SaveConfigOutcome {
        saved_path: path.display().to_string(),
        restart_required,
        daemon_restarted,
        message,
    })
}

/// Read the latest on-disk configuration, refuse if broken, merge only the sections
/// provided in `patch`, validate, and write atomically.
pub fn save_config_patch_at(
    path: &Path,
    patch: ConfigPatch,
    restart_fn: impl FnOnce() -> Result<()>,
    restart_if_needed: bool,
) -> Result<SaveConfigOutcome> {
    let snap = load_config_snapshot(path);
    if snap.exists && !snap.valid {
        bail!(
            "current configuration is invalid ({}); fix it in the raw editor before saving settings",
            snap.parse_error.unwrap_or_else(|| "parse error".to_string())
        );
    }

    let mut cfg = snap.parsed;
    let mut pam_policy = snap.pam_policy;

    if let Some(device) = patch.device {
        cfg.device = device;
    }
    if let Some(recognition) = patch.recognition {
        cfg.recognition = recognition;
    }
    if let Some(mut security) = patch.security {
        if patch.disabled.is_none() {
            security.disabled = cfg.security.disabled;
        }
        cfg.security = security;
    }
    if let Some(disabled) = patch.disabled {
        cfg.security.disabled = disabled;
    }
    if let Some(daemon) = patch.daemon {
        cfg.daemon = daemon;
    }
    if let Some(notification) = patch.notification {
        cfg.notification = notification;
    }
    if let Some(polkit) = patch.polkit {
        cfg.polkit = polkit;
    }
    if let Some(policy) = patch.pam_policy {
        pam_policy = policy;
    }

    let rendered = render_structured_config(&cfg, &pam_policy)?;
    save_raw_config_at(path, &rendered, restart_fn, restart_if_needed)
}

#[derive(serde::Deserialize)]
struct QuirkFileSyntax {
    #[serde(default)]
    quirk: Vec<toml::Value>,
}

pub fn validate_quirk_toml(content: &str) -> Result<()> {
    let parsed: QuirkFileSyntax =
        toml::from_str(content).context("quirk file is not valid TOML")?;
    if parsed.quirk.is_empty() {
        bail!("quirk file must declare at least one [[quirk]] table");
    }
    Ok(())
}

pub fn list_quirks_in(dir: &Path) -> Result<Vec<QuirkFileEntry>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let item = item?;
        let path = item.path();
        if is_symlink(&path) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".toml") {
            continue;
        }
        if let Ok(content) = read_regular_text(&path) {
            entries.push(QuirkFileEntry {
                filename: name.to_string(),
                path: path.display().to_string(),
                readonly_builtin: name == BUILTIN_QUIRK_FILE,
                content,
            });
        }
    }
    entries.sort_by(|a, b| a.filename.cmp(&b.filename));
    Ok(entries)
}

pub fn save_quirk_in(dir: &Path, filename: &str, content: &str) -> Result<PathBuf> {
    let clean = validate_confined_filename(filename, ".toml")?;
    if clean == BUILTIN_QUIRK_FILE {
        bail!("cannot overwrite built-in quirks file {BUILTIN_QUIRK_FILE}; use a file like 99-local.toml");
    }
    validate_quirk_toml(content)?;
    let target = dir.join(clean);
    write_atomic_config_file(&target, content.as_bytes(), 0o644)?;
    Ok(target)
}

pub fn delete_quirk_in(dir: &Path, filename: &str) -> Result<()> {
    let clean = validate_confined_filename(filename, ".toml")?;
    if clean == BUILTIN_QUIRK_FILE {
        bail!("cannot delete built-in quirks file {BUILTIN_QUIRK_FILE}");
    }
    let target = dir.join(clean);
    if is_symlink(&target) {
        bail!("refusing to remove symlink at {}", target.display());
    }
    if target.exists() {
        fs::remove_file(&target)
            .with_context(|| format!("failed to remove {}", target.display()))?;
    }
    Ok(())
}

pub fn read_audit_entries(config: &Config, limit: usize) -> Result<AuditLogPayload> {
    let path = Path::new(&config.audit.path);
    if !config.audit.enabled || !path.exists() {
        return Ok(AuditLogPayload {
            enabled: config.audit.enabled,
            path: config.audit.path.clone(),
            entries: Vec::new(),
        });
    }
    if is_symlink(path) {
        bail!("refusing to follow symlink at {}", path.display());
    }
    let file = open_no_follow(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let reader = BufReader::new(file);
    let mut lines: Vec<String> = reader.lines().collect::<std::io::Result<Vec<_>>>()?;
    let keep = limit.clamp(1, 2000);
    if lines.len() > keep {
        lines.drain(0..(lines.len() - keep));
    }
    Ok(AuditLogPayload {
        enabled: true,
        path: config.audit.path.clone(),
        entries: lines,
    })
}

pub fn list_snapshots_in(config: &Config, limit: usize) -> Result<SnapshotListPayload> {
    let dir = Path::new(&config.snapshots.dir);
    let mode = format!("{:?}", config.snapshots.mode).to_lowercase();
    if !dir.exists() {
        return Ok(SnapshotListPayload {
            mode,
            dir: config.snapshots.dir.clone(),
            files: Vec::new(),
        });
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if is_symlink(&path) {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !(name.ends_with(".jpg") || name.ends_with(".jpeg")) {
            continue;
        }
        let modified_epoch = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        files.push(SnapshotFileInfo {
            filename: name.to_string(),
            size_bytes: meta.len(),
            modified_epoch,
        });
    }
    files.sort_by(|a, b| b.modified_epoch.cmp(&a.modified_epoch).then_with(|| b.filename.cmp(&a.filename)));
    files.truncate(limit.clamp(1, 500));
    Ok(SnapshotListPayload {
        mode,
        dir: config.snapshots.dir.clone(),
        files,
    })
}

pub fn read_snapshot_in(dir: &Path, filename: &str) -> Result<SnapshotImagePayload> {
    let clean = if filename.ends_with(".jpeg") {
        validate_confined_filename(filename, ".jpeg")?
    } else {
        validate_confined_filename(filename, ".jpg")?
    };
    let path = dir.join(clean);
    if is_symlink(&path) {
        bail!("refusing to follow symlink at {}", path.display());
    }
    let mut file = open_no_follow(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let meta = file.metadata()?;
    if meta.len() > 10 * 1024 * 1024 {
        bail!("snapshot {} exceeds 10 MiB limit", clean);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut bytes)?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o002 != 0 {
        tracing::warn!(path = %path.display(), mode, "snapshot file has world-writable mode");
    }
    Ok(SnapshotImagePayload {
        filename: clean.to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn confined_filename_rejects_traversal_and_bad_extensions() {
        assert!(validate_confined_filename("99-local.toml", ".toml").is_ok());
        assert!(validate_confined_filename("../escape.toml", ".toml").is_err());
        assert!(validate_confined_filename("sub/file.toml", ".toml").is_err());
        assert!(validate_confined_filename(".toml", ".toml").is_ok());
        assert!(validate_confined_filename("foo.txt", ".toml").is_err());
        assert!(validate_confined_filename("", ".toml").is_err());
    }

    #[test]
    fn structured_config_preserves_pam_policy_and_round_trips() {
        let mut cfg = Config::default();
        cfg.recognition.threshold = 0.77;
        cfg.security.require_ir = false;
        let policy = PamPolicySettings {
            allowed_services: vec!["sudo".into(), "polkit-1".into()],
            denied_services: vec!["sshd".into()],
        };
        let toml_text = render_structured_config(&cfg, &policy).unwrap();
        let reparsed = Config::parse(&toml_text).unwrap();
        assert!((reparsed.recognition.threshold - 0.77).abs() < 1e-6);
        assert!(!reparsed.security.require_ir);
        let extracted = extract_pam_policy(&toml_text);
        assert_eq!(extracted, policy);
    }

    #[test]
    fn save_config_refuses_symlinks_and_invalid_toml() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.toml");
        fs::write(&target, "").unwrap();
        let link = dir.path().join("config.toml");
        symlink(&target, &link).unwrap();

        let err = save_raw_config_at(&link, "[recognition]\nthreshold = 0.8\n", || Ok(()), false)
            .unwrap_err();
        assert!(err.to_string().contains("symlink"));

        let regular = dir.path().join("ok.toml");
        let invalid = save_raw_config_at(&regular, "not = [valid toml", || Ok(()), false);
        assert!(invalid.is_err());
        assert!(!regular.exists());
    }

    #[test]
    fn quirk_ops_protect_builtin_and_validate_toml() {
        let dir = tempfile::tempdir().unwrap();
        assert!(save_quirk_in(dir.path(), BUILTIN_QUIRK_FILE, "[[quirk]]\nforce_ir = true\n").is_err());
        assert!(save_quirk_in(dir.path(), "99-local.toml", "[not_quirk]\na = 1\n").is_err());

        let saved = save_quirk_in(
            dir.path(),
            "99-local.toml",
            "[[quirk]]\nvendor_id = \"046d\"\nproduct_id = \"085e\"\nforce_ir = true\n",
        )
        .unwrap();
        assert!(saved.exists());
        assert!(delete_quirk_in(dir.path(), BUILTIN_QUIRK_FILE).is_err());
        delete_quirk_in(dir.path(), "99-local.toml").unwrap();
        assert!(!saved.exists());
    }

    #[test]
    fn patch_merge_preserves_other_sections_and_refuses_invalid_file() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");

        let mut base = Config::default();
        base.recognition.threshold = 0.72;
        base.device.rotation = 90;
        let policy = PamPolicySettings {
            allowed_services: vec!["sudo".into()],
            denied_services: vec!["sshd".into()],
        };
        let initial = render_structured_config(&base, &policy).unwrap();
        save_raw_config_at(&cfg_path, &initial, || Ok(()), false).unwrap();

        // Patch 1: toggle disabled only
        save_config_patch_at(
            &cfg_path,
            ConfigPatch {
                disabled: Some(true),
                ..Default::default()
            },
            || Ok(()),
            false,
        )
        .unwrap();

        // Patch 2: update [device] only; disabled=true and threshold=0.72 must stay
        let mut dev = Config::default().device;
        dev.rotation = 180;
        save_config_patch_at(
            &cfg_path,
            ConfigPatch {
                device: Some(dev),
                ..Default::default()
            },
            || Ok(()),
            false,
        )
        .unwrap();

        let snap = load_config_snapshot(&cfg_path);
        assert!(snap.valid);
        assert!(snap.parsed.security.disabled);
        assert_eq!(snap.parsed.device.rotation, 180);
        assert!((snap.parsed.recognition.threshold - 0.72).abs() < 1e-6);
        assert_eq!(snap.pam_policy, policy);

        // Corrupt the file directly on disk; patch saves must refuse rather than overwrite
        fs::write(&cfg_path, "broken = [toml").unwrap();
        let err = save_config_patch_at(
            &cfg_path,
            ConfigPatch {
                disabled: Some(false),
                ..Default::default()
            },
            || Ok(()),
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("invalid"));
    }
}
