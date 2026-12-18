use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use nix::unistd::Uid;
use sha2::{Digest, Sha256};

use facelock_core::Config;
use facelock_core::config::DaemonMode;
use facelock_core::fs_security::{is_symlink, open_no_follow};
use facelock_core::gui_protocol::{
    BenchOperation, CommandOutput, EnrollOutcome, HelperAction, HelperPingInfo, PreviewFaceDto,
    PreviewFramePayload, SaveConfigOutcome, TestAuthOutcome, TpmOperation, UpgradeManager,
};
use facelock_core::paths;

use crate::{dbus_client, fs_ops};

/// Resolve the `facelock` binary safely without trusting untrusted `PATH` overrides.
pub fn resolve_facelock_bin() -> Result<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("facelock");
        if sibling.is_file() && !is_symlink(&sibling) {
            return Ok(sibling);
        }
    }
    for candidate in ["/usr/bin/facelock", "/bin/facelock"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }
    bail!("could not locate facelock binary at /usr/bin/facelock or next to helper")
}

fn run_fixed_command(bin: &Path, args: &[&str]) -> Result<CommandOutput> {
    let output = Command::new(bin)
        .args(args)
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("failed to execute {}", bin.display()))?;
    Ok(CommandOutput {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn run_facelock(args: &[&str]) -> Result<CommandOutput> {
    let bin = resolve_facelock_bin()?;
    run_fixed_command(&bin, args)
}

fn run_facelock_json(args: &[&str]) -> Result<serde_json::Value> {
    let out = run_facelock(args)?;
    let trimmed = out.stdout.trim();
    if trimmed.is_empty() {
        if out.exit_code != 0 {
            bail!(
                "facelock exited with {}: {}",
                out.exit_code,
                out.stderr.trim()
            );
        }
        return Ok(serde_json::Value::Null);
    }
    serde_json::from_str(trimmed).with_context(|| {
        format!(
            "failed to parse JSON from facelock (exit {}): {}",
            out.exit_code,
            out.stderr.trim()
        )
    })
}

fn validate_username(user: &str) -> Result<&str> {
    if user.is_empty()
        || user.len() > 64
        || user.contains('/')
        || user.contains('\0')
        || user.starts_with('-')
    {
        bail!("invalid username: {user:?}");
    }
    Ok(user)
}

fn validate_service_name(service: &str) -> Result<&str> {
    if service.is_empty()
        || service == "."
        || service == ".."
        || service.contains('/')
        || service.contains('\0')
        || service.starts_with('-')
    {
        bail!("invalid PAM service name: {service:?}");
    }
    Ok(service)
}

pub fn dispatch(action: HelperAction) -> Result<serde_json::Value> {
    match action {
        HelperAction::Ping => {
            let bin = resolve_facelock_bin()?;
            let info = HelperPingInfo {
                uid: Uid::effective().as_raw(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                facelock_bin: bin.display().to_string(),
                daemon_reachable: dbus_client::is_daemon_reachable(),
            };
            Ok(serde_json::to_value(info)?)
        }

        HelperAction::Status => run_facelock_json(&["status", "--json"]),

        HelperAction::ListModels { user } => {
            if let Some(u) = user.as_deref() {
                validate_username(u)?;
                run_facelock_json(&["list", "--json", "--user", u])
            } else {
                run_facelock_json(&["list", "--json"])
            }
        }

        HelperAction::RemoveModel { id, user } => {
            let id_str = id.to_string();
            let out = if let Some(u) = user.as_deref() {
                validate_username(u)?;
                run_facelock(&["remove", &id_str, "--yes", "--user", u])?
            } else {
                run_facelock(&["remove", &id_str, "--yes"])?
            };
            if out.exit_code != 0 {
                bail!("remove failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::ClearModels { user } => {
            let out = if let Some(u) = user.as_deref() {
                validate_username(u)?;
                run_facelock(&["clear", "--yes", "--user", u])?
            } else {
                run_facelock(&["clear", "--yes"])?
            };
            if out.exit_code != 0 {
                bail!("clear failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::ListDevices => run_facelock_json(&["devices", "--json"]),

        HelperAction::Enroll {
            user,
            label,
            skip_setup_check,
        } => {
            validate_username(&user)?;
            let config = Config::load().unwrap_or_default();
            if config.daemon.mode == DaemonMode::Daemon
                && (dbus_client::is_daemon_reachable() || dbus_client::ping().is_ok())
            {
                let lbl = label.as_deref().unwrap_or("default");
                let (model_id, count) = dbus_client::enroll(&user, lbl, &config)?;
                let outcome = EnrollOutcome {
                    model_id: Some(model_id),
                    embedding_count: Some(count),
                    output: format!("Enrolled model #{model_id} ({count} embeddings)"),
                };
                return Ok(serde_json::to_value(outcome)?);
            }

            let mut args = vec!["enroll", "--user", &user];
            if let Some(ref lbl) = label {
                args.push("--label");
                args.push(lbl);
            }
            if skip_setup_check {
                args.push("--skip-setup-check");
            }
            let out = run_facelock(&args)?;
            if out.exit_code != 0 {
                bail!("enrollment failed: {}", non_empty_msg(&out));
            }
            let outcome = EnrollOutcome {
                model_id: None,
                embedding_count: None,
                output: out.stdout,
            };
            Ok(serde_json::to_value(outcome)?)
        }

        HelperAction::TestAuth { user } => {
            validate_username(&user)?;
            let config = Config::load().unwrap_or_default();
            if config.daemon.mode == DaemonMode::Daemon
                && (dbus_client::is_daemon_reachable() || dbus_client::ping().is_ok())
            {
                let res = dbus_client::test_authenticate(&user, &config)?;
                let msg = if res.matched {
                    format!(
                        "Matched model #{} ({}) — similarity {:.3}",
                        res.model_id, res.label, res.similarity
                    )
                } else if res.model_id == -2 {
                    res.label.clone()
                } else if res.model_id == -4 {
                    format!("No match (face detected, similarity {:.3})", res.similarity)
                } else {
                    "No match (no face detected)".to_string()
                };
                let outcome = TestAuthOutcome {
                    matched: res.matched,
                    model_id: res.model_id,
                    label: res.label,
                    similarity: res.similarity,
                    output: msg,
                };
                return Ok(serde_json::to_value(outcome)?);
            }

            let out = run_facelock(&["test", "--user", &user])?;
            let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim())
                .trim()
                .to_string();
            let outcome = TestAuthOutcome {
                matched: out.exit_code == 0 && combined.to_lowercase().contains("matched"),
                model_id: if out.exit_code == 0 { 0 } else { -1 },
                label: String::new(),
                similarity: 0.0,
                output: combined,
            };
            Ok(serde_json::to_value(outcome)?)
        }

        HelperAction::PreviewFrame { user } => {
            validate_username(&user)?;
            let (jpeg, faces) = dbus_client::preview_detect_frame(&user)?;
            let payload = PreviewFramePayload {
                jpeg_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
                faces: faces
                    .into_iter()
                    .map(|f| PreviewFaceDto {
                        x: f.x,
                        y: f.y,
                        width: f.width,
                        height: f.height,
                        confidence: f.confidence,
                        similarity: f.similarity,
                        recognized: f.recognized,
                    })
                    .collect(),
            };
            Ok(serde_json::to_value(payload)?)
        }

        HelperAction::ReleaseCamera => {
            let _ = dbus_client::release_camera();
            Ok(serde_json::json!({ "released": true }))
        }

        HelperAction::GetConfig => {
            let snap = fs_ops::load_config_snapshot(Path::new(paths::DEFAULT_CONFIG_PATH));
            Ok(serde_json::to_value(snap)?)
        }

        HelperAction::SaveConfig {
            content,
            restart_if_needed,
        } => {
            let outcome = fs_ops::save_raw_config_at(
                Path::new(paths::DEFAULT_CONFIG_PATH),
                &content,
                restart_daemon_cli,
                restart_if_needed,
            )?;
            Ok(serde_json::to_value(outcome)?)
        }

        HelperAction::SaveConfigPatch {
            patch,
            restart_if_needed,
        } => {
            let outcome: SaveConfigOutcome = fs_ops::save_config_patch_at(
                Path::new(paths::DEFAULT_CONFIG_PATH),
                patch,
                restart_daemon_cli,
                restart_if_needed,
            )?;
            Ok(serde_json::to_value(outcome)?)
        }

        HelperAction::ListQuirks => {
            let list = fs_ops::list_quirks_in(Path::new(fs_ops::QUIRKS_DIR))?;
            Ok(serde_json::to_value(list)?)
        }

        HelperAction::SaveQuirk { filename, content } => {
            let path = fs_ops::save_quirk_in(Path::new(fs_ops::QUIRKS_DIR), &filename, &content)?;
            let _ = restart_daemon_cli();
            Ok(serde_json::json!({ "saved_path": path.display().to_string() }))
        }

        HelperAction::DeleteQuirk { filename } => {
            fs_ops::delete_quirk_in(Path::new(fs_ops::QUIRKS_DIR), &filename)?;
            let _ = restart_daemon_cli();
            Ok(serde_json::json!({ "deleted": filename }))
        }

        HelperAction::PamAdd {
            services,
            allow_sensitive,
            if_present,
        } => {
            if services.is_empty() {
                bail!("at least one PAM service must be specified");
            }
            for s in &services {
                validate_service_name(s)?;
            }
            let mut args: Vec<String> = vec![
                "pam".into(),
                "add".into(),
                "--json".into(),
                "--no-confirm".into(),
            ];
            if allow_sensitive {
                args.push("--allow-sensitive".into());
            }
            if if_present {
                args.push("--if-present".into());
            }
            for s in services {
                args.push("--service".into());
                args.push(s);
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = run_facelock(&refs)?;
            if out.exit_code != 0 && out.stdout.trim().is_empty() {
                bail!("{}", non_empty_msg(&out));
            }
            if out.stdout.trim().is_empty() {
                bail!("empty response from facelock pam add");
            }
            let parsed: serde_json::Value = serde_json::from_str(out.stdout.trim())
                .with_context(|| format!("invalid JSON from pam add: {}", out.stderr.trim()))?;
            Ok(parsed)
        }

        HelperAction::PamRemove {
            services,
            if_present,
            keep_backup,
        } => {
            if services.is_empty() {
                bail!("at least one PAM service must be specified");
            }
            for s in &services {
                validate_service_name(s)?;
            }
            let mut args: Vec<String> = vec![
                "pam".into(),
                "remove".into(),
                "--json".into(),
                "--no-confirm".into(),
            ];
            if if_present {
                args.push("--if-present".into());
            }
            if keep_backup {
                args.push("--keep-backup".into());
            }
            for s in services {
                args.push("--service".into());
                args.push(s);
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = run_facelock(&refs)?;
            if out.exit_code != 0 && out.stdout.trim().is_empty() {
                bail!("{}", non_empty_msg(&out));
            }
            let parsed: serde_json::Value = serde_json::from_str(out.stdout.trim())
                .with_context(|| format!("invalid JSON from pam remove: {}", out.stderr.trim()))?;
            Ok(parsed)
        }

        HelperAction::SetupRun {
            camera,
            models,
            execution_provider,
            encryption,
            systemd,
            pam,
            enroll,
            allow_sensitive,
        } => {
            let mut args: Vec<String> =
                vec!["setup".into(), "--non-interactive".into(), "--yes".into()];
            if let Some(cam) = camera {
                args.push("--camera".into());
                args.push(cam);
            }
            if let Some(m) = models {
                args.push("--models".into());
                args.push(m);
            }
            if let Some(ep) = execution_provider {
                args.push("--execution-provider".into());
                args.push(ep);
            }
            if let Some(enc) = encryption {
                args.push("--encryption".into());
                args.push(enc);
            }
            match systemd {
                Some(true) => args.push("--systemd".into()),
                Some(false) => args.push("--no-systemd".into()),
                None => {}
            }
            match pam {
                Some(true) => {
                    args.push("--pam".into());
                    if allow_sensitive {
                        args.push("--allow-sensitive".into());
                    }
                }
                Some(false) => args.push("--no-pam".into()),
                None => {}
            }
            match enroll {
                Some(true) => args.push("--enroll".into()),
                Some(false) => args.push("--no-enroll".into()),
                None => {}
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = run_facelock(&refs)?;
            if out.exit_code != 0 {
                bail!("setup failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::DaemonRestart => {
            let out = run_facelock(&["daemon", "restart"])?;
            if out.exit_code != 0 {
                bail!("daemon restart failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::DaemonStop => {
            let out = run_fixed_command(
                Path::new("/usr/bin/systemctl"),
                &["stop", "facelock-daemon.service"],
            )?;
            if out.exit_code != 0 {
                bail!("systemctl stop failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::TpmStatus => {
            let out = run_facelock(&["tpm", "status"])?;
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::TpmAction { action } => {
            let args: &[&str] = match action {
                TpmOperation::SealKey => &["tpm", "seal-key"],
                TpmOperation::UnsealKey => &["tpm", "unseal-key"],
                TpmOperation::UnsealCheck => &["tpm", "unseal-check"],
                TpmOperation::PcrBaseline => &["tpm", "pcr-baseline"],
                TpmOperation::Encrypt => &["tpm", "encrypt"],
                TpmOperation::EncryptGenerateKey => &["tpm", "encrypt", "--generate-key"],
                TpmOperation::Decrypt => &["tpm", "decrypt"],
                TpmOperation::Reseal => &["tpm", "reseal"],
            };
            let out = run_facelock(args)?;
            if out.exit_code != 0 {
                bail!("tpm action failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::ReadAudit { limit } => {
            let config = Config::load().unwrap_or_default();
            let payload = fs_ops::read_audit_entries(&config, limit)?;
            Ok(serde_json::to_value(payload)?)
        }

        HelperAction::ListSnapshots { limit } => {
            let config = Config::load().unwrap_or_default();
            let payload = fs_ops::list_snapshots_in(&config, limit)?;
            Ok(serde_json::to_value(payload)?)
        }

        HelperAction::ReadSnapshot { filename } => {
            let config = Config::load().unwrap_or_default();
            let payload = fs_ops::read_snapshot_in(Path::new(&config.snapshots.dir), &filename)?;
            Ok(serde_json::to_value(payload)?)
        }

        HelperAction::RunBench { kind } => {
            let sub = match kind {
                BenchOperation::CameraReopen => "camera-reopen",
                BenchOperation::ColdAuth => "cold-auth",
                BenchOperation::WarmAuth => "warm-auth",
                BenchOperation::ModelLoad => "model-load",
                BenchOperation::Preview => "preview",
            };
            let out = run_facelock(&["bench", sub])?;
            if out.exit_code != 0 {
                bail!("benchmark failed: {}", non_empty_msg(&out));
            }
            Ok(serde_json::to_value(out)?)
        }

        HelperAction::DataPurgeDryRun => run_facelock_json(&["data", "purge", "--dry-run", "--json"]),

        HelperAction::DataPurgeExecute {
            leave_activation_barred,
        } => {
            let mut args = vec!["data", "purge", "--allow-destruction", "--yes", "--json"];
            if leave_activation_barred {
                args.push("--leave-activation-barred");
            }
            run_facelock_json(&args)
        }

        HelperAction::RunNativeUpgrade {
            manager,
            local_package_path,
            expected_sha256,
        } => run_native_upgrade(
            manager,
            local_package_path.as_deref(),
            expected_sha256.as_deref(),
        ),
    }
}

fn run_native_upgrade(
    manager: UpgradeManager,
    local_package_path: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<serde_json::Value> {
    let (_staged_dir, staged_path);
    let out = match (manager, local_package_path) {
        (UpgradeManager::Dnf, None) => {
            run_fixed_command(Path::new("/usr/bin/dnf"), &["upgrade", "-y", "facelock"])?
        }
        (UpgradeManager::Dnf, Some(pkg)) => {
            let (dir, path) = stage_and_verify_local_package(pkg, ".rpm", expected_sha256)?;
            _staged_dir = dir;
            staged_path = path.display().to_string();
            run_fixed_command(Path::new("/usr/bin/dnf"), &["install", "-y", &staged_path])?
        }
        (UpgradeManager::Apt, None) => {
            let upd = run_fixed_command(Path::new("/usr/bin/apt-get"), &["update"])?;
            if upd.exit_code != 0 {
                bail!("apt-get update failed: {}", non_empty_msg(&upd));
            }
            run_fixed_command(
                Path::new("/usr/bin/apt-get"),
                &["install", "-y", "--only-upgrade", "facelock"],
            )?
        }
        (UpgradeManager::Apt, Some(pkg)) => {
            let (dir, path) = stage_and_verify_local_package(pkg, ".deb", expected_sha256)?;
            _staged_dir = dir;
            staged_path = path.display().to_string();
            run_fixed_command(Path::new("/usr/bin/apt-get"), &["install", "-y", &staged_path])?
        }
    };

    if out.exit_code != 0 {
        bail!("package upgrade failed: {}", non_empty_msg(&out));
    }
    let _ = restart_daemon_cli();
    Ok(serde_json::to_value(out)?)
}

fn allowed_source_uids() -> Vec<u32> {
    let mut uids = vec![0, Uid::effective().as_raw(), Uid::current().as_raw()];
    if let Ok(pk_uid) = std::env::var("PKEXEC_UID")
        && let Ok(parsed) = pk_uid.trim().parse::<u32>()
    {
        uids.push(parsed);
    }
    uids
}

fn validate_local_package(raw: &str, ext: &str) -> Result<()> {
    let p = Path::new(raw);
    if !p.is_absolute() || !raw.ends_with(ext) || raw.contains("..") {
        bail!("invalid verified package path: {raw:?}");
    }
    if is_symlink(p) {
        bail!("refusing symlinked package path: {raw:?}");
    }
    let parent = p.parent().context("package path has no parent directory")?;
    if is_symlink(parent) {
        bail!("refusing symlinked package directory: {}", parent.display());
    }
    let parent_meta =
        fs::symlink_metadata(parent).with_context(|| format!("missing directory {}", parent.display()))?;
    if !parent_meta.is_dir() {
        bail!("package parent is not a directory: {}", parent.display());
    }
    let allowed = allowed_source_uids();
    if !allowed.contains(&parent_meta.uid()) {
        bail!("refusing package directory owned by untrusted uid {}", parent_meta.uid());
    }
    if (parent_meta.permissions().mode() & 0o022) != 0 {
        bail!("refusing group/world-writable package directory: {}", parent.display());
    }

    let meta = fs::symlink_metadata(p).with_context(|| format!("missing package file {raw}"))?;
    if !meta.is_file() {
        bail!("package path is not a regular file: {raw}");
    }
    if !allowed.contains(&meta.uid()) {
        bail!("refusing package file owned by untrusted uid {}", meta.uid());
    }
    if (meta.permissions().mode() & 0o022) != 0 {
        bail!("refusing group/world-writable package file: {raw}");
    }
    Ok(())
}

/// Copy a validated user-staged package into a root-owned `0700` staging directory
/// and verify its SHA-256 digest before returning the staging path for installation.
fn stage_and_verify_local_package(
    raw: &str,
    ext: &str,
    expected_sha256: Option<&str>,
) -> Result<(tempfile::TempDir, PathBuf)> {
    let expected = expected_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("expected SHA-256 digest is required for local package installs")?;
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid expected SHA-256 digest");
    }

    validate_local_package(raw, ext)?;
    let src_path = Path::new(raw);
    let safe_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid package filename")?;

    let mut src = open_no_follow(src_path)
        .with_context(|| format!("failed to open package without following symlinks: {raw}"))?;
    let staged_dir = tempfile::Builder::new()
        .prefix("facelock-root-pkg-")
        .tempdir()
        .context("failed to create root staging directory")?;
    let staged_path = staged_dir.path().join(safe_name);
    let mut dst = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged_path)
        .context("failed to create staged package copy")?;

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
    }
    dst.sync_all()?;

    let actual_sha: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !actual_sha.eq_ignore_ascii_case(expected) {
        bail!(
            "re-verified SHA-256 mismatch for staged package: expected {expected}, got {actual_sha}"
        );
    }

    Ok((staged_dir, staged_path))
}

fn restart_daemon_cli() -> Result<()> {
    let out = run_facelock(&["daemon", "restart"])?;
    if out.exit_code != 0 {
        bail!("{}", non_empty_msg(&out));
    }
    Ok(())
}

fn non_empty_msg(out: &CommandOutput) -> String {
    let err = out.stderr.trim();
    if !err.is_empty() {
        return err.to_string();
    }
    let stdout = out.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    format!("exit code {}", out.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_usernames_and_service_names() {
        assert!(validate_username("alice").is_ok());
        assert!(validate_username("-root").is_err());
        assert!(validate_username("a/b").is_err());
        assert!(validate_username("").is_err());

        assert!(validate_service_name("sudo").is_ok());
        assert!(validate_service_name("polkit-1").is_ok());
        assert!(validate_service_name("../sudo").is_err());
        assert!(validate_service_name("-service").is_err());
    }

    #[test]
    fn rejects_unsafe_package_paths() {
        assert!(validate_local_package("relative.rpm", ".rpm").is_err());
        assert!(validate_local_package("/tmp/../etc/foo.rpm", ".rpm").is_err());
        assert!(validate_local_package("/tmp/wrong.deb", ".rpm").is_err());
    }

    #[test]
    fn stage_and_verify_enforces_mode_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("facelock.rpm");
        fs::write(&pkg, b"rpm-payload").unwrap();
        let expected: String = Sha256::digest(b"rpm-payload")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        // Missing or mismatched digest rejected
        let pkg_str = pkg.to_str().unwrap();
        assert!(stage_and_verify_local_package(pkg_str, ".rpm", None).is_err());
        assert!(stage_and_verify_local_package(pkg_str, ".rpm", Some("short")).is_err());
        let wrong = "0".repeat(64);
        assert!(stage_and_verify_local_package(pkg_str, ".rpm", Some(&wrong)).is_err());

        // Group/world-writable dir or file rejected
        fs::set_permissions(&pkg, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(stage_and_verify_local_package(pkg_str, ".rpm", Some(&expected)).is_err());
        fs::set_permissions(&pkg, fs::Permissions::from_mode(0o600)).unwrap();

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(stage_and_verify_local_package(pkg_str, ".rpm", Some(&expected)).is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();

        // Private directory + private file + valid SHA-256 succeeds and returns root-staged copy
        let (staged_dir, staged_path) =
            stage_and_verify_local_package(pkg_str, ".rpm", Some(&expected)).unwrap();
        assert!(staged_path.starts_with(staged_dir.path()));
        assert_ne!(staged_path, pkg);
        assert_eq!(fs::read(&staged_path).unwrap(), b"rpm-payload");
    }
}
