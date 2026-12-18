use serde::{Deserialize, Serialize};

use crate::config::{
    Config, DaemonConfig, DeviceConfig, NotificationConfig, PolkitConfig, RecognitionConfig,
    SecurityConfig,
};

/// Request envelope sent from `facelock-gui` to `facelock-gui-helper` over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperRequest {
    pub id: u64,
    #[serde(flatten)]
    pub action: HelperAction,
}

/// Response envelope returned by `facelock-gui-helper` over stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperResponse<T> {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Supported privileged actions on `facelock-gui-helper`.
///
/// Every variant uses strongly typed parameters and fixed-argv dispatch —
/// the helper never interprets shell command strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum HelperAction {
    Ping,
    Status,
    ListModels {
        user: Option<String>,
    },
    RemoveModel {
        id: u32,
        user: Option<String>,
    },
    ClearModels {
        user: Option<String>,
    },
    ListDevices,
    Enroll {
        user: String,
        label: Option<String>,
        skip_setup_check: bool,
    },
    TestAuth {
        user: String,
    },
    PreviewFrame {
        user: String,
    },
    ReleaseCamera,
    GetConfig,
    SaveConfig {
        /// Complete TOML text to validate and write atomically.
        content: String,
        restart_if_needed: bool,
    },
    SaveConfigPatch {
        patch: ConfigPatch,
        restart_if_needed: bool,
    },
    ListQuirks,
    SaveQuirk {
        filename: String,
        content: String,
    },
    DeleteQuirk {
        filename: String,
    },
    PamAdd {
        services: Vec<String>,
        allow_sensitive: bool,
        if_present: bool,
    },
    PamRemove {
        services: Vec<String>,
        if_present: bool,
        keep_backup: bool,
    },
    SetupRun {
        camera: Option<String>,
        models: Option<String>,
        execution_provider: Option<String>,
        encryption: Option<String>,
        systemd: Option<bool>,
        pam: Option<bool>,
        enroll: Option<bool>,
        allow_sensitive: bool,
    },
    DaemonRestart,
    DaemonStop,
    TpmStatus,
    TpmAction {
        action: TpmOperation,
    },
    ReadAudit {
        limit: usize,
    },
    ListSnapshots {
        limit: usize,
    },
    ReadSnapshot {
        filename: String,
    },
    RunBench {
        kind: BenchOperation,
    },
    DataPurgeDryRun,
    DataPurgeExecute {
        leave_activation_barred: bool,
    },
    RunNativeUpgrade {
        manager: UpgradeManager,
        local_package_path: Option<String>,
        #[serde(default)]
        expected_sha256: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recognition: Option<RecognitionConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<SecurityConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<NotificationConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polkit: Option<PolkitConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pam_policy: Option<PamPolicySettings>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PamPolicySettings {
    #[serde(default)]
    pub allowed_services: Vec<String>,
    #[serde(default)]
    pub denied_services: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TpmOperation {
    SealKey,
    UnsealKey,
    UnsealCheck,
    PcrBaseline,
    Encrypt,
    EncryptGenerateKey,
    Decrypt,
    Reseal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchOperation {
    CameraReopen,
    ColdAuth,
    WarmAuth,
    ModelLoad,
    Preview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeManager {
    Dnf,
    Apt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperPingInfo {
    pub uid: u32,
    pub version: String,
    pub facelock_bin: String,
    pub daemon_reachable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewFramePayload {
    pub jpeg_base64: String,
    pub faces: Vec<PreviewFaceDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewFaceDto {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub confidence: f64,
    pub similarity: f64,
    pub recognized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollOutcome {
    pub model_id: Option<u32>,
    pub embedding_count: Option<u32>,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestAuthOutcome {
    pub matched: bool,
    pub model_id: i32,
    pub label: String,
    pub similarity: f64,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub path: String,
    pub exists: bool,
    pub raw_toml: String,
    pub parsed: Config,
    pub pam_policy: PamPolicySettings,
    pub valid: bool,
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveConfigOutcome {
    pub saved_path: String,
    pub restart_required: bool,
    pub daemon_restarted: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuirkFileEntry {
    pub filename: String,
    pub path: String,
    pub readonly_builtin: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogPayload {
    pub enabled: bool,
    pub path: String,
    pub entries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotListPayload {
    pub mode: String,
    pub dir: String,
    pub files: Vec<SnapshotFileInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotFileInfo {
    pub filename: String,
    pub size_bytes: u64,
    pub modified_epoch: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotImagePayload {
    pub filename: String,
    pub data_base64: String,
}
