use std::cell::RefCell;
use std::rc::Rc;

use base64::Engine as _;
use gtk4::glib;
use gtk4::prelude::*;
use serde::Deserialize;

use facelock_core::config::{DaemonMode, NotificationMode, NotificationPolicy};
use facelock_core::gui_protocol::{
    AuditLogPayload, BenchOperation, CommandOutput, ConfigPatch, ConfigSnapshot, HelperAction,
    PamPolicySettings, QuirkFileEntry, SaveConfigOutcome, SnapshotImagePayload,
    SnapshotListPayload, TpmOperation,
};
use facelock_core::types::DeviceMatchGranularity;

use crate::probes::{self, BackendOption};
use crate::ui::widgets::{
    AppCtx, BannerKind, append_row, confirm_dialog, group_title, icon_button, labeled_dropdown,
    make_group, make_pill, replace_dropdown_items, run_bg, setting_row,
};

#[derive(Debug, Clone, Deserialize)]
struct DeviceRow {
    path: String,
    name: String,
    driver: String,
    is_ir: bool,
    #[serde(default)]
    formats: Vec<FormatRow>,
    #[serde(default)]
    modalias: Option<String>,
    #[serde(default)]
    node_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct FormatRow {
    fourcc: String,
    #[serde(default)]
    sizes: Vec<(u32, u32)>,
}

pub fn build_section(ctx: &AppCtx) -> gtk4::Box {
    let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 16);
    inner.set_margin_top(10);

    let snap_cache: Rc<RefCell<Option<ConfigSnapshot>>> = Rc::new(RefCell::new(None));

    // A. Recognition, Security & Policy Settings
    inner.append(&group_title("Recognition & Security Tuning"));
    let cfg_group = make_group();

    let cfg_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let cfg_hint = gtk4::Label::new(Some("Load current settings before saving changes."));
    cfg_hint.set_hexpand(true);
    cfg_hint.set_halign(gtk4::Align::Start);
    cfg_hint.add_css_class("facelock-subtitle");
    let btn_load_cfg = icon_button("view-refresh-symbolic", "Load Settings");
    let btn_save_cfg = gtk4::Button::with_label("Save Settings");
    btn_save_cfg.add_css_class("suggested-action");
    btn_save_cfg.set_sensitive(false);
    cfg_bar.append(&cfg_hint);
    cfg_bar.append(&btn_load_cfg);
    cfg_bar.append(&btn_save_cfg);
    append_row(&cfg_group, &cfg_bar);

    let threshold_spin = gtk4::SpinButton::with_range(0.30, 0.99, 0.01);
    threshold_spin.set_value(0.80);
    let timeout_spin = gtk4::SpinButton::with_range(1.0, 30.0, 1.0);
    timeout_spin.set_value(5.0);
    let no_face_spin = gtk4::SpinButton::with_range(0.0, 30.0, 1.0);
    no_face_spin.set_value(2.0);
    let det_conf_spin = gtk4::SpinButton::with_range(0.1, 0.95, 0.05);
    det_conf_spin.set_value(0.5);
    let nms_spin = gtk4::SpinButton::with_range(0.1, 0.9, 0.05);
    nms_spin.set_value(0.4);
    let det_model_entry = gtk4::Entry::builder().text("scrfd_2.5g_bnkps.onnx").width_chars(18).build();
    let emb_model_entry = gtk4::Entry::builder().text("w600k_r50.onnx").width_chars(18).build();
    let initial_backends = probes::probe_available_backends(false);
    let backend_opts: Rc<RefCell<Vec<BackendOption>>> = Rc::new(RefCell::new(initial_backends.clone()));
    let backend_labels: Vec<&str> = initial_backends.iter().map(|b| b.label.as_str()).collect();
    let ep_dd = labeled_dropdown(&backend_labels, 0);
    let threads_spin = gtk4::SpinButton::with_range(1.0, 64.0, 1.0);
    threads_spin.set_value(4.0);

    let require_ir_sw = gtk4::Switch::builder().active(true).build();
    let frame_var_sw = gtk4::Switch::builder().active(true).build();
    let fv_max_sim = gtk4::SpinButton::with_range(0.90, 0.999, 0.005);
    fv_max_sim.set_digits(3);
    fv_max_sim.set_value(0.985);
    let min_frames_spin = gtk4::SpinButton::with_range(1.0, 10.0, 1.0);
    min_frames_spin.set_value(3.0);
    let ir_tex_spin = gtk4::SpinButton::with_range(0.0, 50.0, 0.5);
    ir_tex_spin.set_value(10.0);
    let landmark_sw = gtk4::Switch::new();
    let ssh_sw = gtk4::Switch::builder().active(true).build();
    let lid_sw = gtk4::Switch::builder().active(true).build();
    let suppress_sw = gtk4::Switch::new();
    let bind_dev_sw = gtk4::Switch::builder().active(true).build();
    let gran_dd = labeled_dropdown(&["Same Camera Model", "Exact Camera Unit"], 0);
    let bind_legacy_sw = gtk4::Switch::builder().active(true).build();
    let bind_aad_sw = gtk4::Switch::new();
    let allow_plain_sw = gtk4::Switch::new();
    let rl_attempts = gtk4::SpinButton::with_range(1.0, 50.0, 1.0);
    rl_attempts.set_value(5.0);
    let rl_window = gtk4::SpinButton::with_range(5.0, 3600.0, 5.0);
    rl_window.set_value(60.0);
    let pam_allow_entry = gtk4::Entry::builder()
        .placeholder_text("sudo, polkit-1")
        .width_chars(18)
        .build();
    let pam_deny_entry = gtk4::Entry::builder()
        .placeholder_text("sshd, login")
        .width_chars(18)
        .build();

    let mode_dd = labeled_dropdown(&["Background Service", "On-Demand (Oneshot)"], 0);
    let idle_spin = gtk4::SpinButton::with_range(0.0, 86400.0, 30.0);
    let notif_mode_dd = labeled_dropdown(
        &["Terminal Only", "Desktop Only", "Terminal & Desktop", "Off"],
        0,
    );
    let notif_prompt_dd = labeled_dropdown(&["Always Show", "Never", "Follow System"], 2);
    let notif_ok_dd = labeled_dropdown(&["Always Show", "Never", "Follow System"], 2);
    let notif_fail_dd = labeled_dropdown(&["Never", "Always Show", "Follow System"], 0);
    let polkit_entry = gtk4::Entry::builder()
        .text("org.freedesktop.login1.lock-sessions")
        .width_chars(18)
        .build();

    append_row(&cfg_group, &setting_row("Match Strictness (Threshold)", "0.80 default; higher is stricter", &threshold_spin));
    append_row(&cfg_group, &setting_row("Timeout (seconds)", "Max time waiting for a match", &timeout_spin));
    append_row(&cfg_group, &setting_row("No-Face Early Exit (seconds)", "Stop early if nobody is in front of camera", &no_face_spin));
    append_row(&cfg_group, &setting_row("Processing Backend", "GPU options require matching ONNX Runtime", &ep_dd));
    append_row(&cfg_group, &setting_row("CPU Threads", "Threads used for CPU recognition", &threads_spin));
    append_row(&cfg_group, &setting_row("Require Infrared (IR) Camera", "Recommended: blocks normal color-only cameras", &require_ir_sw));
    append_row(&cfg_group, &setting_row("Anti-Photo Motion Check", "Prevents unlocking with a static photo", &frame_var_sw));
    append_row(&cfg_group, &setting_row("Frames Needed to Unlock", "Matched frames required in a row", &min_frames_spin));
    append_row(&cfg_group, &setting_row("Pause on SSH Connections", "Never prompt during remote SSH sessions", &ssh_sw));
    append_row(&cfg_group, &setting_row("Pause When Laptop Lid Closed", "Disable face unlock when docked closed", &lid_sw));
    append_row(&cfg_group, &setting_row("Lockout After Failed Attempts", "Max failures allowed per window", &rl_attempts));
    append_row(&cfg_group, &setting_row("Lockout Window (seconds)", "Time before failure count resets", &rl_window));
    append_row(&cfg_group, &setting_row("Service Mode", "Background service keeps models warm", &mode_dd));
    append_row(&cfg_group, &setting_row("Notifications", "Where status messages appear", &notif_mode_dd));

    let deep_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    deep_box.set_margin_top(6);
    deep_box.append(&setting_row("Face Detection Confidence", "Minimum detector confidence", &det_conf_spin));
    deep_box.append(&setting_row("Overlap Suppression (NMS)", "Detector NMS threshold", &nms_spin));
    deep_box.append(&setting_row("Detector Model File", "ONNX face detector filename", &det_model_entry));
    deep_box.append(&setting_row("Embedder Model File", "ONNX embedding filename", &emb_model_entry));
    deep_box.append(&setting_row("Max Frame Similarity", "Anti-spoof ceiling (0.985 default)", &fv_max_sim));
    deep_box.append(&setting_row("Minimum IR Texture", "Minimum grayscale texture variance", &ir_tex_spin));
    deep_box.append(&setting_row("Landmark Motion Liveness", "Experimental 5-point motion check", &landmark_sw));
    deep_box.append(&setting_row("Hide Unknown Users from PAM", "Skip immediately if user has no enrolled face", &suppress_sw));
    deep_box.append(&setting_row("Bind Faces to Camera", "Match stored faces against camera identity", &bind_dev_sw));
    deep_box.append(&setting_row("Camera Match Level", "Model ID vs specific hardware serial", &gran_dd));
    deep_box.append(&setting_row("Allow Unbound Legacy Faces", "Keep older faces without device IDs working", &bind_legacy_sw));
    deep_box.append(&setting_row("Cryptographic Camera Binding", "AES-GCM AAD binding (requires re-enrolling)", &bind_aad_sw));
    deep_box.append(&setting_row("Allow Unencrypted Storage", "Only honored when encryption method is none", &allow_plain_sw));
    deep_box.append(&setting_row("Allowed Services Policy", "Comma-separated [security.pam_policy] allowlist", &pam_allow_entry));
    deep_box.append(&setting_row("Denied Services Policy", "Comma-separated [security.pam_policy] denylist", &pam_deny_entry));
    deep_box.append(&setting_row("Background Idle Timeout (s)", "0 keeps service active", &idle_spin));
    deep_box.append(&setting_row("Scanning Prompt", "Notification when camera starts", &notif_prompt_dd));
    deep_box.append(&setting_row("Success Notification", "Notification when recognized", &notif_ok_dd));
    deep_box.append(&setting_row("Failure Notification", "Notification when unrecognized", &notif_fail_dd));
    deep_box.append(&setting_row("Polkit Actions", "Comma-separated Polkit action IDs", &polkit_entry));
    let deep_exp = gtk4::Expander::builder()
        .label("More Recognition, Security & Policy Options")
        .child(&deep_box)
        .build();
    append_row(&cfg_group, &deep_exp);
    inner.append(&cfg_group);

    // B. Camera Hardware, Quirks & Raw Config
    inner.append(&group_title("Cameras, Hardware Quirks & Raw Config"));
    let hw_group = make_group();

    let hw_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let hw_lbl = gtk4::Label::new(Some("Scan V4L2 cameras, adjust hardware settings, or edit quirks."));
    hw_lbl.set_hexpand(true);
    hw_lbl.set_halign(gtk4::Align::Start);
    hw_lbl.add_css_class("facelock-subtitle");
    let btn_scan = icon_button("camera-web-symbolic", "Scan Cameras");
    let btn_save_dev = gtk4::Button::with_label("Save Camera Settings");
    btn_save_dev.add_css_class("suggested-action");
    btn_save_dev.set_sensitive(false);
    hw_bar.append(&hw_lbl);
    hw_bar.append(&btn_scan);
    hw_bar.append(&btn_save_dev);
    append_row(&hw_group, &hw_bar);

    let dev_list = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    append_row(&hw_group, &dev_list);

    let path_entry = gtk4::Entry::builder().placeholder_text("auto-detect if blank").width_chars(18).build();
    let cam_dd_keys: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(vec!["".to_string()]));
    let cam_dd = labeled_dropdown(&["Automatic (IR preferred)"], 0);
    let initial_cams = probes::probe_local_cameras();
    {
        let mut keys = vec!["".to_string()];
        let mut labels = vec!["Automatic (IR preferred)".to_string()];
        for c in initial_cams {
            labels.push(c.label);
            keys.push(c.path);
        }
        keys.push("__custom__".to_string());
        labels.push("Custom path...".to_string());
        *cam_dd_keys.borrow_mut() = keys;
        replace_dropdown_items(&cam_dd, &labels, 0);
    }

    let rot_dd = labeled_dropdown(
        &[
            "0° (Normal)",
            "90° (Clockwise)",
            "180° (Upside Down)",
            "270° (Counter-Clockwise)",
        ],
        0,
    );
    let max_h_spin = gtk4::SpinButton::with_range(120.0, 2160.0, 10.0);
    max_h_spin.set_value(480.0);
    let warmup_spin = gtk4::SpinButton::with_range(0.0, 30.0, 1.0);
    warmup_spin.set_value(2.0);
    let dark_thresh = gtk4::SpinButton::with_range(0.0, 1.0, 0.05);
    dark_thresh.set_value(0.6);
    let dark_val = gtk4::SpinButton::with_range(0.0, 255.0, 1.0);
    dark_val.set_value(10.0);
    let keep_fmt_sw = gtk4::Switch::new();
    let ir_emit_sw = gtk4::Switch::new();
    let ir_led_entry = gtk4::Entry::builder().placeholder_text("/sys/class/leds/ir:flash").width_chars(18).build();
    let rel_fail_spin = gtk4::SpinButton::with_range(0.0, 60.0, 1.0);
    rel_fail_spin.set_value(3.0);
    let rel_ok_spin = gtk4::SpinButton::with_range(0.0, 60.0, 1.0);
    rel_ok_spin.set_value(0.0);

    let custom_path_row = setting_row("Custom Device Path", "Explicit /dev/videoN path", &path_entry);
    custom_path_row.set_visible(false);

    let dev_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    dev_box.set_margin_top(6);
    dev_box.append(&setting_row("Camera Device", "Auto-detected cameras on this system", &cam_dd));
    dev_box.append(&custom_path_row);
    dev_box.append(&setting_row("Camera Rotation", "Rotate sideways or upside-down sensors", &rot_dd));
    dev_box.append(&setting_row("Max Frame Height (px)", "Downscales larger captures", &max_h_spin));
    dev_box.append(&setting_row("Warmup Frames", "Frames skipped for exposure", &warmup_spin));
    dev_box.append(&setting_row("Dark Frame Fraction", "Fraction of dark pixels before skipping", &dark_thresh));
    dev_box.append(&setting_row("Dark Pixel Cutoff", "0-255 brightness threshold", &dark_val));
    dev_box.append(&setting_row("Keep Existing Format", "For IPU6 / media-controller cameras", &keep_fmt_sw));
    dev_box.append(&setting_row("UVC IR Emitter Control", "Toggle IR LED via UVC", &ir_emit_sw));
    dev_box.append(&setting_row("Sysfs IR LED Path", "Optional LED control path", &ir_led_entry));
    dev_box.append(&setting_row("Hold After Fail (s)", "Keep camera warm briefly for retries", &rel_fail_spin));
    dev_box.append(&setting_row("Hold After Success (s)", "Usually 0 so IR LED turns off immediately", &rel_ok_spin));
    let dev_exp = gtk4::Expander::builder()
        .label("Camera Device Options")
        .child(&dev_box)
        .build();
    append_row(&hw_group, &dev_exp);

    // Quirk & Raw TOML inside clean sub-expanders
    let q_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    q_box.set_margin_top(6);
    let q_file_entry = gtk4::Entry::builder().text("99-local.toml").width_chars(18).build();
    q_box.append(&setting_row("Quirk Filename", "Saved in /etc/facelock/quirks.d/", &q_file_entry));
    let q_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    q_buf.set_text("[[quirk]]\nforce_ir = true\nformat_preference = \"GREY\"\nwarmup_frames = 4\n");
    let q_tv = gtk4::TextView::builder().buffer(&q_buf).monospace(true).height_request(140).build();
    let q_sw = gtk4::ScrolledWindow::builder().child(&q_tv).height_request(140).build();
    q_box.append(&q_sw);
    let q_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    q_btns.set_halign(gtk4::Align::End);
    let btn_del_quirk = gtk4::Button::with_label("Delete Quirk");
    btn_del_quirk.add_css_class("destructive-action");
    let btn_save_quirk = gtk4::Button::with_label("Save Quirk");
    btn_save_quirk.add_css_class("suggested-action");
    q_btns.append(&btn_del_quirk);
    q_btns.append(&btn_save_quirk);
    q_box.append(&q_btns);
    let q_existing = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    q_box.append(&q_existing);
    let q_exp = gtk4::Expander::builder().label("Hardware Quirk Files").child(&q_box).build();
    append_row(&hw_group, &q_exp);

    let raw_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    raw_box.set_margin_top(6);
    let raw_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    let raw_tv = gtk4::TextView::builder().buffer(&raw_buf).monospace(true).height_request(180).build();
    let raw_sw = gtk4::ScrolledWindow::builder().child(&raw_tv).height_request(180).build();
    raw_box.append(&raw_sw);
    let btn_save_raw = gtk4::Button::with_label("Validate & Save Raw config.toml");
    btn_save_raw.set_halign(gtk4::Align::End);
    raw_box.append(&btn_save_raw);
    let raw_exp = gtk4::Expander::builder().label("Raw config.toml Editor").child(&raw_box).build();
    append_row(&hw_group, &raw_exp);
    inner.append(&hw_group);

    // C. Service, TPM, Logs, Speed Test & Reset
    inner.append(&group_title("Service, Encryption & Diagnostics"));
    let diag_group = make_group();

    let svc_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_health = icon_button("security-high-symbolic", "System Health Check");
    let btn_restart = icon_button("view-refresh-symbolic", "Restart Service");
    let btn_stop = icon_button("process-stop-symbolic", "Stop Service");
    svc_row.append(&btn_health);
    svc_row.append(&btn_restart);
    svc_row.append(&btn_stop);
    append_row(&diag_group, &svc_row);

    let health_grid = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    health_grid.set_visible(false);
    append_row(&diag_group, &health_grid);

    // TPM
    let tpm_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    tpm_box.set_margin_top(6);
    let tpm_out = gtk4::Label::new(Some("Inspect or reseal TPM 2.0 template encryption keys."));
    tpm_out.set_halign(gtk4::Align::Start);
    tpm_out.set_wrap(true);
    tpm_out.set_selectable(true);
    tpm_out.add_css_class("facelock-mono");
    tpm_box.append(&tpm_out);
    let tpm_r1 = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_tpm_status = gtk4::Button::with_label("TPM Status");
    let btn_unseal_chk = gtk4::Button::with_label("Check Unseal");
    let btn_pcr_base = gtk4::Button::with_label("PCR Baseline");
    let btn_reseal = gtk4::Button::with_label("Reseal Key");
    btn_reseal.add_css_class("suggested-action");
    tpm_r1.append(&btn_tpm_status);
    tpm_r1.append(&btn_unseal_chk);
    tpm_r1.append(&btn_pcr_base);
    tpm_r1.append(&btn_reseal);
    let tpm_r2 = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_seal_key = gtk4::Button::with_label("Seal to TPM");
    let btn_unseal_key = gtk4::Button::with_label("Unseal to Keyfile");
    let btn_encrypt = gtk4::Button::with_label("Encrypt Faces");
    let btn_decrypt = gtk4::Button::with_label("Decrypt");
    tpm_r2.append(&btn_seal_key);
    tpm_r2.append(&btn_unseal_key);
    tpm_r2.append(&btn_encrypt);
    tpm_r2.append(&btn_decrypt);
    tpm_box.append(&tpm_r1);
    tpm_box.append(&tpm_r2);
    let tpm_exp = gtk4::Expander::builder().label("TPM 2.0 & Key Encryption").child(&tpm_box).build();
    append_row(&diag_group, &tpm_exp);

    // Audit & Snapshots
    let audit_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    audit_box.set_margin_top(6);
    let a_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_audit = gtk4::Button::with_label("Load Unlock Log");
    let btn_snaps = gtk4::Button::with_label("List Auth Snapshots");
    a_btns.append(&btn_audit);
    a_btns.append(&btn_snaps);
    audit_box.append(&a_btns);
    let audit_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    let audit_tv = gtk4::TextView::builder().buffer(&audit_buf).editable(false).monospace(true).height_request(130).build();
    let audit_sw = gtk4::ScrolledWindow::builder().child(&audit_tv).height_request(130).build();
    audit_box.append(&audit_sw);
    let snap_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let snap_pic = gtk4::Picture::builder().height_request(160).can_shrink(true).build();
    snap_pic.set_visible(false);
    audit_box.append(&snap_box);
    audit_box.append(&snap_pic);
    let audit_exp = gtk4::Expander::builder().label("Unlock Logs & Camera Snapshots").child(&audit_box).build();
    append_row(&diag_group, &audit_exp);

    // Speed Benchmarks
    let bench_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    let bench_dd = labeled_dropdown(
        &[
            "Camera Open Speed",
            "Warm Unlock Speed",
            "Cold Unlock Speed",
            "Model Load Speed",
            "Preview Stream Speed",
        ],
        1,
    );
    let btn_bench = gtk4::Button::with_label("Run Speed Test");
    let bench_ctrl = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    bench_ctrl.append(&bench_dd);
    bench_ctrl.append(&btn_bench);
    bench_box.append(&setting_row("Speed Benchmark", "Measures real hardware unlock latency", &bench_ctrl));
    let bench_out = gtk4::Label::new(None);
    bench_out.set_halign(gtk4::Align::Start);
    bench_out.set_wrap(true);
    bench_out.set_selectable(true);
    bench_out.add_css_class("facelock-mono");
    bench_box.append(&bench_out);
    append_row(&diag_group, &bench_box);

    // Data Reset / Purge
    let purge_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    purge_box.set_margin_top(6);
    let bar_sw = gtk4::Switch::new();
    purge_box.append(&setting_row(
        "Keep service disabled after reset",
        "Check this if you are about to uninstall Facelock",
        &bar_sw,
    ));
    let p_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_purge_dry = gtk4::Button::with_label("Preview Paths");
    let btn_purge_exec = icon_button("user-trash-full-symbolic", "Erase All Facelock Data");
    btn_purge_exec.add_css_class("destructive-action");
    p_btns.append(&btn_purge_dry);
    p_btns.append(&btn_purge_exec);
    purge_box.append(&p_btns);
    let purge_out = gtk4::Label::new(None);
    purge_out.set_halign(gtk4::Align::Start);
    purge_out.set_wrap(true);
    purge_out.set_selectable(true);
    purge_out.add_css_class("facelock-mono");
    purge_box.append(&purge_out);
    let purge_exp = gtk4::Expander::builder().label("Factory Reset / Purge All Data").child(&purge_box).build();
    append_row(&diag_group, &purge_exp);
    inner.append(&diag_group);

    let top_exp = gtk4::Expander::builder()
        .label("Advanced Settings, Camera Quirks & Diagnostics")
        .child(&inner)
        .build();
    wrap.append(&top_exp);

    // --- Wire Camera dropdown <-> path_entry + reactive disabled/refresh ---
    let cdk_chg = cam_dd_keys.clone();
    let pe_chg = path_entry.clone();
    let cpr_chg = custom_path_row.clone();
    cam_dd.connect_selected_notify(move |dd| {
        let idx = dd.selected() as usize;
        let keys = cdk_chg.borrow();
        match keys.get(idx).map(String::as_str) {
            Some("__custom__") => {
                cpr_chg.set_visible(true);
            }
            Some(val) => {
                cpr_chg.set_visible(false);
                pe_chg.set_text(val);
            }
            None => {}
        }
    });

    let snap_dis_sub = snap_cache.clone();
    ctx.subscribe_disabled(move |disabled| {
        if let Some(ref mut snap) = *snap_dis_sub.borrow_mut() {
            snap.parsed.security.disabled = disabled;
        }
    });

    let cdk_ref = cam_dd_keys.clone();
    let cd_ref = cam_dd.clone();
    let pe_ref = path_entry.clone();
    let bo_ref = backend_opts.clone();
    let ep_ref = ep_dd.clone();
    ctx.subscribe_refresh(move || {
        let cur_cam = pe_ref.text().trim().to_string();
        let cams = probes::probe_local_cameras();
        let mut keys = vec!["".to_string()];
        let mut labels = vec!["Automatic (IR preferred)".to_string()];
        for c in cams {
            labels.push(c.label);
            keys.push(c.path);
        }
        keys.push("__custom__".to_string());
        labels.push("Custom path...".to_string());
        let sel = if cur_cam.is_empty() {
            0
        } else {
            keys.iter().position(|k| k == &cur_cam).unwrap_or(keys.len() - 1)
        } as u32;
        *cdk_ref.borrow_mut() = keys;
        replace_dropdown_items(&cd_ref, &labels, sel);

        let cur_ep = bo_ref
            .borrow()
            .get(ep_ref.selected() as usize)
            .map(|b| b.key.clone())
            .unwrap_or_else(|| "cpu".to_string());
        let backends = probes::probe_available_backends(false);
        let ep_labels: Vec<String> = backends.iter().map(|b| b.label.clone()).collect();
        let ep_sel = backends.iter().position(|b| b.key == cur_ep).unwrap_or(0) as u32;
        *bo_ref.borrow_mut() = backends;
        replace_dropdown_items(&ep_ref, &ep_labels, ep_sel);
    });

    // --- Wire Settings Load ---
    let populate_device_widgets = {
        let pe = path_entry.clone();
        let cd = cam_dd.clone();
        let cdk = cam_dd_keys.clone();
        let cpr = custom_path_row.clone();
        let rd = rot_dd.clone();
        let mh = max_h_spin.clone();
        let wm = warmup_spin.clone();
        let dt = dark_thresh.clone();
        let dv = dark_val.clone();
        let kf = keep_fmt_sw.clone();
        let ie = ir_emit_sw.clone();
        let il = ir_led_entry.clone();
        let rf = rel_fail_spin.clone();
        let ro = rel_ok_spin.clone();
        move |snap: &ConfigSnapshot| {
            let d = &snap.parsed.device;
            let p_str = d.path.as_deref().unwrap_or("");
            pe.set_text(p_str);
            let sel = {
                let keys = cdk.borrow();
                if p_str.is_empty() {
                    cpr.set_visible(false);
                    0
                } else if let Some(idx) = keys.iter().position(|k| k == p_str) {
                    cpr.set_visible(false);
                    idx as u32
                } else {
                    cpr.set_visible(true);
                    keys.len().saturating_sub(1) as u32
                }
            };
            cd.set_selected(sel);
            rd.set_selected(match d.rotation {
                90 => 1,
                180 => 2,
                270 => 3,
                _ => 0,
            });
            mh.set_value(d.max_height as f64);
            wm.set_value(d.warmup_frames as f64);
            dt.set_value(d.dark_threshold as f64);
            dv.set_value(d.dark_pixel_value as f64);
            kf.set_active(d.keep_format);
            ie.set_active(d.ir_emitter);
            il.set_text(d.ir_led.as_deref().unwrap_or(""));
            rf.set_value(d.camera_release_secs as f64);
            ro.set_value(d.camera_release_after_success_secs as f64);
        }
    };

    let ctx_ld = ctx.clone();
    let snap_ld = snap_cache.clone();
    let pop_dev_ld = populate_device_widgets.clone();
    let bsc_ld = btn_save_cfg.clone();
    let bsd_ld = btn_save_dev.clone();
    let ts_ld = threshold_spin.clone();
    let to_ld = timeout_spin.clone();
    let nf_ld = no_face_spin.clone();
    let dc_ld = det_conf_spin.clone();
    let nm_ld = nms_spin.clone();
    let dm_ld = det_model_entry.clone();
    let em_ld = emb_model_entry.clone();
    let ep_ld = ep_dd.clone();
    let bo_ld = backend_opts.clone();
    let th_ld = threads_spin.clone();
    let ir_ld = require_ir_sw.clone();
    let fv_ld = frame_var_sw.clone();
    let fm_ld = fv_max_sim.clone();
    let mf_ld = min_frames_spin.clone();
    let it_ld = ir_tex_spin.clone();
    let lm_ld = landmark_sw.clone();
    let ss_ld = ssh_sw.clone();
    let ll_ld = lid_sw.clone();
    let su_ld = suppress_sw.clone();
    let bd_ld = bind_dev_sw.clone();
    let gr_ld = gran_dd.clone();
    let bl_ld = bind_legacy_sw.clone();
    let ba_ld = bind_aad_sw.clone();
    let ap_ld = allow_plain_sw.clone();
    let ra_ld = rl_attempts.clone();
    let rw_ld = rl_window.clone();
    let pa_ld = pam_allow_entry.clone();
    let pd_ld = pam_deny_entry.clone();
    let md_ld = mode_dd.clone();
    let id_ld = idle_spin.clone();
    let nmd_ld = notif_mode_dd.clone();
    let np_ld = notif_prompt_dd.clone();
    let no_ld = notif_ok_dd.clone();
    let nfl_ld = notif_fail_dd.clone();
    let pk_ld = polkit_entry.clone();
    let rb_ld = raw_buf.clone();

    btn_load_cfg.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_ld.clone();
        let snap2 = snap_ld.clone();
        let pop_dev = pop_dev_ld.clone();
        let bsc2 = bsc_ld.clone();
        let bsd2 = bsd_ld.clone();
        let helper = ctx_ld.helper.clone();

        let ts2 = ts_ld.clone();
        let to2 = to_ld.clone();
        let nf2 = nf_ld.clone();
        let dc2 = dc_ld.clone();
        let nm2 = nm_ld.clone();
        let dm2 = dm_ld.clone();
        let em2 = em_ld.clone();
        let ep2 = ep_ld.clone();
        let bo2 = bo_ld.clone();
        let th2 = th_ld.clone();
        let ir2 = ir_ld.clone();
        let fv2 = fv_ld.clone();
        let fm2 = fm_ld.clone();
        let mf2 = mf_ld.clone();
        let it2 = it_ld.clone();
        let lm2 = lm_ld.clone();
        let ss2 = ss_ld.clone();
        let ll2 = ll_ld.clone();
        let su2 = su_ld.clone();
        let bd2 = bd_ld.clone();
        let gr2 = gr_ld.clone();
        let bl2 = bl_ld.clone();
        let ba2 = ba_ld.clone();
        let ap2 = ap_ld.clone();
        let ra2 = ra_ld.clone();
        let rw2 = rw_ld.clone();
        let pa2 = pa_ld.clone();
        let pd2 = pd_ld.clone();
        let md2 = md_ld.clone();
        let id2 = id_ld.clone();
        let nmd2 = nmd_ld.clone();
        let np2 = np_ld.clone();
        let no2 = no_ld.clone();
        let nfl2 = nfl_ld.clone();
        let pk2 = pk_ld.clone();
        let rb2 = rb_ld.clone();

        run_bg(
            move || helper.call::<ConfigSnapshot>(HelperAction::GetConfig),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(snap) => {
                        let c = &snap.parsed;
                        pop_dev(&snap);
                        ts2.set_value(c.recognition.threshold as f64);
                        to2.set_value(c.recognition.timeout_secs as f64);
                        nf2.set_value(c.recognition.no_face_timeout_secs as f64);
                        dc2.set_value(c.recognition.detection_confidence as f64);
                        nm2.set_value(c.recognition.nms_threshold as f64);
                        dm2.set_text(&c.recognition.detector_model);
                        em2.set_text(&c.recognition.embedder_model);
                        let cfg_ep = c.recognition.execution_provider.as_str();
                        let mut opts = probes::probe_available_backends(false);
                        if !opts.iter().any(|b| b.key == cfg_ep) && !cfg_ep.is_empty() {
                            opts.push(BackendOption {
                                key: cfg_ep.to_string(),
                                label: format!("{cfg_ep} (Configured)"),
                            });
                        }
                        let labels: Vec<String> = opts.iter().map(|b| b.label.clone()).collect();
                        let ep_sel = opts.iter().position(|b| b.key == cfg_ep).unwrap_or(0) as u32;
                        *bo2.borrow_mut() = opts;
                        replace_dropdown_items(&ep2, &labels, ep_sel);
                        th2.set_value(c.recognition.threads as f64);

                        ir2.set_active(c.security.require_ir);
                        fv2.set_active(c.security.require_frame_variance);
                        fm2.set_value(c.security.frame_variance_max_similarity as f64);
                        mf2.set_value(c.security.min_auth_frames as f64);
                        it2.set_value(c.security.ir_texture_min_stddev as f64);
                        lm2.set_active(c.security.require_landmark_liveness);
                        ss2.set_active(c.security.abort_if_ssh);
                        ll2.set_active(c.security.abort_if_lid_closed);
                        su2.set_active(c.security.suppress_unknown);
                        bd2.set_active(c.security.bind_templates_to_device);
                        gr2.set_selected(match c.security.device_match_granularity {
                            DeviceMatchGranularity::Unit => 1,
                            DeviceMatchGranularity::Model => 0,
                        });
                        bl2.set_active(c.security.bind_legacy_templates);
                        ba2.set_active(c.security.bind_device_aad);
                        ap2.set_active(c.security.allow_plaintext);
                        ra2.set_value(c.security.rate_limit.max_attempts as f64);
                        rw2.set_value(c.security.rate_limit.window_secs as f64);
                        pa2.set_text(&snap.pam_policy.allowed_services.join(", "));
                        pd2.set_text(&snap.pam_policy.denied_services.join(", "));

                        md2.set_selected(match c.daemon.mode {
                            DaemonMode::Daemon => 0,
                            DaemonMode::Oneshot => 1,
                        });
                        id2.set_value(c.daemon.idle_timeout_secs as f64);
                        nmd2.set_selected(match c.notification.mode {
                            NotificationMode::Terminal => 0,
                            NotificationMode::Desktop => 1,
                            NotificationMode::Both => 2,
                            NotificationMode::Off => 3,
                        });
                        np2.set_selected(policy_idx(c.notification.notify_prompt));
                        no2.set_selected(policy_idx(c.notification.notify_on_success));
                        nfl2.set_selected(match c.notification.notify_on_failure {
                            NotificationPolicy::Off => 0,
                            NotificationPolicy::On => 1,
                            NotificationPolicy::System => 2,
                        });
                        pk2.set_text(&c.polkit.face_eligible_actions.join(", "));
                        rb2.set_text(&snap.raw_toml);

                        let can_save = snap.valid || !snap.exists;
                        bsc2.set_sensitive(can_save);
                        bsd2.set_sensitive(can_save);
                        if !can_save {
                            ctx2.set_status(
                                "Config file has syntax errors; fix it in Raw config.toml Editor first.",
                                BannerKind::Error,
                            );
                        } else {
                            ctx2.set_status("Settings loaded.", BannerKind::Ok);
                        }
                        *snap2.borrow_mut() = Some(snap);
                    }
                    Err(e) => ctx2.set_status(&format!("Failed to load settings: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Save Recognition, Security & Policy (section-scoped ConfigPatch)
    let ctx_ss = ctx.clone();
    let snap_ss = snap_cache.clone();
    let rb_ss = raw_buf.clone();
    let ts_s = threshold_spin.clone();
    let to_s = timeout_spin.clone();
    let nf_s = no_face_spin.clone();
    let dc_s = det_conf_spin.clone();
    let nm_s = nms_spin.clone();
    let dm_s = det_model_entry.clone();
    let em_s = emb_model_entry.clone();
    let ep_s = ep_dd.clone();
    let bo_s = backend_opts.clone();
    let th_s = threads_spin.clone();
    let ir_s = require_ir_sw.clone();
    let fv_s = frame_var_sw.clone();
    let fm_s = fv_max_sim.clone();
    let mf_s = min_frames_spin.clone();
    let it_s = ir_tex_spin.clone();
    let lm_s = landmark_sw.clone();
    let ss_s = ssh_sw.clone();
    let ll_s = lid_sw.clone();
    let su_s = suppress_sw.clone();
    let bd_s = bind_dev_sw.clone();
    let gr_s = gran_dd.clone();
    let bl_s = bind_legacy_sw.clone();
    let ba_s = bind_aad_sw.clone();
    let ap_s = allow_plain_sw.clone();
    let ra_s = rl_attempts.clone();
    let rw_s = rl_window.clone();
    let pa_s = pam_allow_entry.clone();
    let pd_s = pam_deny_entry.clone();
    let md_s = mode_dd.clone();
    let id_s = idle_spin.clone();
    let nmd_s = notif_mode_dd.clone();
    let np_s = notif_prompt_dd.clone();
    let no_s = notif_ok_dd.clone();
    let nfl_s = notif_fail_dd.clone();
    let pk_s = polkit_entry.clone();

    btn_save_cfg.connect_clicked(move |btn| {
        let Some(base_snap) = snap_ss.borrow().clone() else {
            return;
        };
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_ss.clone();
        let rb2 = rb_ss.clone();
        let snap2 = snap_ss.clone();
        let helper = ctx_ss.helper.clone();

        let mut recognition = base_snap.parsed.recognition.clone();
        recognition.threshold = ts_s.value() as f32;
        recognition.timeout_secs = to_s.value() as u32;
        recognition.no_face_timeout_secs = nf_s.value() as u32;
        recognition.detection_confidence = dc_s.value() as f32;
        recognition.nms_threshold = nm_s.value() as f32;
        recognition.detector_model = dm_s.text().trim().to_string();
        recognition.embedder_model = em_s.text().trim().to_string();
        recognition.execution_provider = bo_s
            .borrow()
            .get(ep_s.selected() as usize)
            .map(|b| b.key.clone())
            .unwrap_or_else(|| "cpu".to_string());
        recognition.threads = th_s.value() as u32;

        let mut security = base_snap.parsed.security.clone();
        security.require_ir = ir_s.is_active();
        security.require_frame_variance = fv_s.is_active();
        security.frame_variance_max_similarity = fm_s.value() as f32;
        security.min_auth_frames = mf_s.value() as u32;
        security.ir_texture_min_stddev = it_s.value() as f32;
        security.require_landmark_liveness = lm_s.is_active();
        security.abort_if_ssh = ss_s.is_active();
        security.abort_if_lid_closed = ll_s.is_active();
        security.suppress_unknown = su_s.is_active();
        security.bind_templates_to_device = bd_s.is_active();
        security.device_match_granularity = if gr_s.selected() == 1 {
            DeviceMatchGranularity::Unit
        } else {
            DeviceMatchGranularity::Model
        };
        security.bind_legacy_templates = bl_s.is_active();
        security.bind_device_aad = ba_s.is_active();
        security.allow_plaintext = ap_s.is_active();
        security.rate_limit.max_attempts = ra_s.value() as u32;
        security.rate_limit.window_secs = rw_s.value() as u64;

        let pam_policy = PamPolicySettings {
            allowed_services: split_csv(&pa_s.text()),
            denied_services: split_csv(&pd_s.text()),
        };

        let mut daemon = base_snap.parsed.daemon.clone();
        daemon.mode = if md_s.selected() == 1 {
            DaemonMode::Oneshot
        } else {
            DaemonMode::Daemon
        };
        daemon.idle_timeout_secs = id_s.value() as u64;

        let mut notification = base_snap.parsed.notification.clone();
        notification.mode = match nmd_s.selected() {
            1 => NotificationMode::Desktop,
            2 => NotificationMode::Both,
            3 => NotificationMode::Off,
            _ => NotificationMode::Terminal,
        };
        notification.notify_prompt = idx_to_policy(np_s.selected());
        notification.notify_on_success = idx_to_policy(no_s.selected());
        notification.notify_on_failure = match nfl_s.selected() {
            1 => NotificationPolicy::On,
            2 => NotificationPolicy::System,
            _ => NotificationPolicy::Off,
        };

        let mut polkit = base_snap.parsed.polkit.clone();
        polkit.face_eligible_actions = split_csv(&pk_s.text());

        let patch = ConfigPatch {
            disabled: None,
            device: None,
            recognition: Some(recognition),
            security: Some(security),
            daemon: Some(daemon),
            notification: Some(notification),
            polkit: Some(polkit),
            pam_policy: Some(pam_policy),
        };

        run_bg(
            move || {
                let outcome: SaveConfigOutcome = helper.call(HelperAction::SaveConfigPatch {
                    patch,
                    restart_if_needed: true,
                })?;
                let reloaded: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                Ok::<_, anyhow::Error>((outcome, reloaded))
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok((out, reloaded)) => {
                        rb2.set_text(&reloaded.raw_toml);
                        *snap2.borrow_mut() = Some(reloaded);
                        ctx2.set_status(&out.message, BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Save failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Scan Cameras + Load Device/Quirks
    let ctx_sc = ctx.clone();
    let dl_sc = dev_list.clone();
    let qe_sc = q_existing.clone();
    let snap_sc = snap_cache.clone();
    let pop_dev_sc = populate_device_widgets.clone();
    let bsc_sc = btn_save_cfg.clone();
    let bsd_sc = btn_save_dev.clone();
    let pe_sc = path_entry.clone();
    let cd_sc = cam_dd.clone();
    let cdk_sc = cam_dd_keys.clone();
    let qf_sc = q_file_entry.clone();
    let qb_sc = q_buf.clone();
    let rb_sc = raw_buf.clone();

    btn_scan.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sc.clone();
        let dl2 = dl_sc.clone();
        let qe2 = qe_sc.clone();
        let snap2 = snap_sc.clone();
        let pop_dev = pop_dev_sc.clone();
        let bsc2 = bsc_sc.clone();
        let bsd2 = bsd_sc.clone();
        let pe2 = pe_sc.clone();
        let cd2 = cd_sc.clone();
        let cdk2 = cdk_sc.clone();
        let qf2 = qf_sc.clone();
        let qb2 = qb_sc.clone();
        let rb2 = rb_sc.clone();
        let helper = ctx_sc.helper.clone();
        ctx_sc.set_status("Scanning cameras and hardware quirks...", BannerKind::Info);

        run_bg(
            move || {
                let devs_val = helper.call_json(HelperAction::ListDevices)?;
                let devs: Vec<DeviceRow> = serde_json::from_value(devs_val)?;
                let cfg: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                let quirks: Vec<QuirkFileEntry> = helper.call(HelperAction::ListQuirks)?;
                Ok::<_, anyhow::Error>((devs, cfg, quirks))
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok((devs, cfg, quirks)) => {
                        let mut keys = vec!["".to_string()];
                        let mut labels = vec!["Automatic (IR preferred)".to_string()];
                        for d in &devs {
                            let tag = if d.is_ir { " [IR]" } else { " [RGB]" };
                            labels.push(format!("{}{} ({})", d.name, tag, d.path));
                            keys.push(d.path.clone());
                        }
                        keys.push("__custom__".to_string());
                        labels.push("Custom path...".to_string());
                        *cdk2.borrow_mut() = keys;
                        replace_dropdown_items(&cd2, &labels, 0);

                        pop_dev(&cfg);
                        rb2.set_text(&cfg.raw_toml);
                        let can_save = cfg.valid || !cfg.exists;
                        bsc2.set_sensitive(can_save);
                        bsd2.set_sensitive(can_save);
                        *snap2.borrow_mut() = Some(cfg);
                        render_devices(&dl2, &devs, &pe2, &cd2, &cdk2, &qf2, &qb2);
                        render_quirks(&qe2, &quirks, &qf2, &qb2);
                        ctx2.set_status(
                            &format!("Found {} camera(s) and {} quirk file(s).", devs.len(), quirks.len()),
                            BannerKind::Ok,
                        );
                    }
                    Err(e) => ctx2.set_status(&format!("Scan failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Save Camera [device] settings (section-scoped ConfigPatch)
    let ctx_sd = ctx.clone();
    let snap_sd = snap_cache.clone();
    let rb_sd = raw_buf.clone();
    btn_save_dev.connect_clicked(move |btn| {
        let Some(base_snap) = snap_sd.borrow().clone() else {
            return;
        };
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sd.clone();
        let snap2 = snap_sd.clone();
        let rb2 = rb_sd.clone();
        let helper = ctx_sd.helper.clone();

        let mut device = base_snap.parsed.device.clone();
        device.path = Some(path_entry.text().trim().to_string()).filter(|s| !s.is_empty());
        device.rotation = match rot_dd.selected() {
            1 => 90,
            2 => 180,
            3 => 270,
            _ => 0,
        };
        device.max_height = max_h_spin.value() as u32;
        device.warmup_frames = warmup_spin.value() as u32;
        device.dark_threshold = dark_thresh.value() as f32;
        device.dark_pixel_value = dark_val.value() as u8;
        device.keep_format = keep_fmt_sw.is_active();
        device.ir_emitter = ir_emit_sw.is_active();
        device.ir_led = Some(ir_led_entry.text().trim().to_string()).filter(|s| !s.is_empty());
        device.camera_release_secs = rel_fail_spin.value() as u32;
        device.camera_release_after_success_secs = rel_ok_spin.value() as u32;

        let patch = ConfigPatch {
            device: Some(device),
            ..Default::default()
        };
        run_bg(
            move || {
                let outcome: SaveConfigOutcome = helper.call(HelperAction::SaveConfigPatch {
                    patch,
                    restart_if_needed: true,
                })?;
                let reloaded: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                Ok::<_, anyhow::Error>((outcome, reloaded))
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok((out, reloaded)) => {
                        rb2.set_text(&reloaded.raw_toml);
                        *snap2.borrow_mut() = Some(reloaded);
                        ctx2.set_status(&out.message, BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Save failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Save/Delete Quirk
    let ctx_sq = ctx.clone();
    let qf_sq = q_file_entry.clone();
    let qb_sq = q_buf.clone();
    let qe_sq = q_existing.clone();
    btn_save_quirk.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sq.clone();
        let qe2 = qe_sq.clone();
        let qf2 = qf_sq.clone();
        let qb2 = qb_sq.clone();
        let helper = ctx_sq.helper.clone();
        let filename = qf_sq.text().trim().to_string();
        let (s, e) = qb_sq.bounds();
        let content = qb_sq.text(&s, &e, false).to_string();
        run_bg(
            move || {
                helper.call_json(HelperAction::SaveQuirk { filename, content })?;
                helper.call::<Vec<QuirkFileEntry>>(HelperAction::ListQuirks)
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(list) => {
                        render_quirks(&qe2, &list, &qf2, &qb2);
                        ctx2.set_status("Quirk saved.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Save quirk failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    let ctx_dq = ctx.clone();
    let qf_dq = q_file_entry.clone();
    let qb_dq = q_buf.clone();
    let qe_dq = q_existing.clone();
    btn_del_quirk.connect_clicked(move |_| {
        let fname = qf_dq.text().trim().to_string();
        if fname.is_empty() {
            return;
        }
        let ctx2 = ctx_dq.clone();
        let qe2 = qe_dq.clone();
        let qf2 = qf_dq.clone();
        let qb2 = qb_dq.clone();
        confirm_dialog(
            &ctx_dq.window,
            "Delete Quirk File",
            &format!("Delete /etc/facelock/quirks.d/{fname}?"),
            "Delete",
            true,
            move || {
                let helper = ctx2.helper.clone();
                let fn_call = fname.clone();
                run_bg(
                    move || {
                        helper.call_json(HelperAction::DeleteQuirk { filename: fn_call })?;
                        helper.call::<Vec<QuirkFileEntry>>(HelperAction::ListQuirks)
                    },
                    move |res| match res {
                        Ok(list) => {
                            render_quirks(&qe2, &list, &qf2, &qb2);
                            ctx2.set_status("Quirk deleted.", BannerKind::Ok);
                        }
                        Err(e) => ctx2.set_status(&format!("Delete failed: {e}"), BannerKind::Error),
                    },
                );
            },
        );
    });

    // Save Raw TOML
    let ctx_sr = ctx.clone();
    let rb_sr = raw_buf.clone();
    let snap_sr = snap_cache.clone();
    let bsc_sr = btn_save_cfg.clone();
    let bsd_sr = btn_save_dev.clone();
    btn_save_raw.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sr.clone();
        let snap2 = snap_sr.clone();
        let bsc2 = bsc_sr.clone();
        let bsd2 = bsd_sr.clone();
        let helper = ctx_sr.helper.clone();
        let (s, e) = rb_sr.bounds();
        let content = rb_sr.text(&s, &e, false).to_string();

        run_bg(
            move || {
                let outcome: SaveConfigOutcome = helper.call(HelperAction::SaveConfig {
                    content,
                    restart_if_needed: true,
                })?;
                let reloaded: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                Ok::<_, anyhow::Error>((outcome, reloaded))
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok((out, reloaded)) => {
                        let ok = reloaded.valid || !reloaded.exists;
                        bsc2.set_sensitive(ok);
                        bsd2.set_sensitive(ok);
                        *snap2.borrow_mut() = Some(reloaded);
                        ctx2.set_status(&out.message, BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Raw config rejected: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Service & Health Check
    let ctx_hl = ctx.clone();
    let hg_hl = health_grid.clone();
    btn_health.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_hl.clone();
        let hg2 = hg_hl.clone();
        let helper = ctx_hl.helper.clone();
        ctx_hl.set_status("Checking system health...", BannerKind::Info);
        run_bg(
            move || helper.call_json(HelperAction::Status),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(status) => {
                        render_health_sections(&hg2, &status);
                        hg2.set_visible(true);
                        ctx2.set_status("Health check finished.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Health check failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    let ctx_rst = ctx.clone();
    btn_restart.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_rst.clone();
        let helper = ctx_rst.helper.clone();
        run_bg(
            move || helper.call_json(HelperAction::DaemonRestart),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => ctx2.set_status("Facelock service restarted.", BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Restart failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    let ctx_stp = ctx.clone();
    btn_stop.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_stp.clone();
        let helper = ctx_stp.helper.clone();
        run_bg(
            move || helper.call_json(HelperAction::DaemonStop),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => ctx2.set_status("Facelock service stopped.", BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Stop failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // TPM
    let wire_tpm = |btn: &gtk4::Button, action: HelperAction, label: &'static str| {
        let ctx_c = ctx.clone();
        let out_c = tpm_out.clone();
        btn.connect_clicked(move |b| {
            b.set_sensitive(false);
            let b_ref = b.clone();
            let ctx2 = ctx_c.clone();
            let out2 = out_c.clone();
            let helper = ctx_c.helper.clone();
            let act = action.clone();
            ctx_c.set_status(&format!("Running {label}..."), BannerKind::Info);
            run_bg(
                move || helper.call::<CommandOutput>(act),
                move |res| {
                    b_ref.set_sensitive(true);
                    match res {
                        Ok(o) => {
                            let combined = format!("{}\n{}", o.stdout.trim(), o.stderr.trim())
                                .trim()
                                .to_string();
                            out2.set_text(&combined);
                            ctx2.set_status(&format!("{label} completed."), BannerKind::Ok);
                        }
                        Err(e) => {
                            out2.set_text(&format!("Error: {e}"));
                            ctx2.set_status(&format!("{label} failed: {e}"), BannerKind::Error);
                        }
                    }
                },
            );
        });
    };
    wire_tpm(&btn_tpm_status, HelperAction::TpmStatus, "TPM status");
    wire_tpm(&btn_unseal_chk, HelperAction::TpmAction { action: TpmOperation::UnsealCheck }, "TPM unseal check");
    wire_tpm(&btn_pcr_base, HelperAction::TpmAction { action: TpmOperation::PcrBaseline }, "TPM PCR baseline");
    wire_tpm(&btn_reseal, HelperAction::TpmAction { action: TpmOperation::Reseal }, "TPM reseal");
    wire_tpm(&btn_seal_key, HelperAction::TpmAction { action: TpmOperation::SealKey }, "Seal key to TPM");
    wire_tpm(&btn_unseal_key, HelperAction::TpmAction { action: TpmOperation::UnsealKey }, "Unseal TPM key");
    wire_tpm(&btn_encrypt, HelperAction::TpmAction { action: TpmOperation::Encrypt }, "Encrypt faces");
    wire_tpm(&btn_decrypt, HelperAction::TpmAction { action: TpmOperation::Decrypt }, "Decrypt faces");

    // Audit & Snapshots
    let ctx_au = ctx.clone();
    let ab_au = audit_buf.clone();
    btn_audit.connect_clicked(move |_| {
        let helper = ctx_au.helper.clone();
        let ctx2 = ctx_au.clone();
        let ab2 = ab_au.clone();
        run_bg(
            move || helper.call::<AuditLogPayload>(HelperAction::ReadAudit { limit: 200 }),
            move |res| match res {
                Ok(payload) => {
                    if !payload.enabled {
                        ab2.set_text("Unlock logging is disabled ([audit].enabled = false).");
                    } else if payload.entries.is_empty() {
                        ab2.set_text(&format!("No log entries at {}.", payload.path));
                    } else {
                        ab2.set_text(&payload.entries.join("\n"));
                    }
                    ctx2.set_status("Unlock log loaded.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Log read failed: {e}"), BannerKind::Error),
            },
        );
    });

    let ctx_sn = ctx.clone();
    let sb_sn = snap_box.clone();
    let sp_sn = snap_pic.clone();
    btn_snaps.connect_clicked(move |_| {
        let helper = ctx_sn.helper.clone();
        let ctx2 = ctx_sn.clone();
        let sb2 = sb_sn.clone();
        let sp2 = sp_sn.clone();
        run_bg(
            move || helper.call::<SnapshotListPayload>(HelperAction::ListSnapshots { limit: 30 }),
            move |res| match res {
                Ok(list) => {
                    while let Some(c) = sb2.first_child() {
                        sb2.remove(&c);
                    }
                    if list.files.is_empty() {
                        sb2.append(&gtk4::Label::new(Some(&format!(
                            "No snapshots in {} (mode: {}).",
                            list.dir, list.mode
                        ))));
                    } else {
                        for f in list.files {
                            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                            let lbl = gtk4::Label::new(Some(&format!("{} ({} bytes)", f.filename, f.size_bytes)));
                            lbl.set_hexpand(true);
                            lbl.set_halign(gtk4::Align::Start);
                            let btn_v = gtk4::Button::with_label("View");
                            let fname = f.filename.clone();
                            let ctx3 = ctx2.clone();
                            let sp3 = sp2.clone();
                            btn_v.connect_clicked(move |_| {
                                let helper3 = ctx3.helper.clone();
                                let fn3 = fname.clone();
                                let ctx4 = ctx3.clone();
                                let sp4 = sp3.clone();
                                run_bg(
                                    move || helper3.call::<SnapshotImagePayload>(HelperAction::ReadSnapshot { filename: fn3 }),
                                    move |img| match img {
                                        Ok(p) => {
                                            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&p.data_base64)
                                                && let Ok(tex) = gtk4::gdk::Texture::from_bytes(&glib::Bytes::from(&bytes))
                                            {
                                                sp4.set_paintable(Some(&tex));
                                                sp4.set_visible(true);
                                            }
                                        }
                                        Err(e) => ctx4.set_status(&format!("Snapshot read failed: {e}"), BannerKind::Error),
                                    },
                                );
                            });
                            row.append(&lbl);
                            row.append(&btn_v);
                            sb2.append(&row);
                        }
                    }
                    ctx2.set_status("Snapshots listed.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Snapshots failed: {e}"), BannerKind::Error),
            },
        );
    });

    // Benchmark
    let ctx_bn = ctx.clone();
    let bd_bn = bench_dd.clone();
    let bo_bn = bench_out.clone();
    btn_bench.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_bn.clone();
        let bo2 = bo_bn.clone();
        let helper = ctx_bn.helper.clone();
        let kind = match bd_bn.selected() {
            1 => BenchOperation::WarmAuth,
            2 => BenchOperation::ColdAuth,
            3 => BenchOperation::ModelLoad,
            4 => BenchOperation::Preview,
            _ => BenchOperation::CameraReopen,
        };
        ctx_bn.set_status("Running speed test...", BannerKind::Info);
        run_bg(
            move || helper.call::<CommandOutput>(HelperAction::RunBench { kind }),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(o) => {
                        bo2.set_text(o.stdout.trim());
                        ctx2.set_status("Speed test complete.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Speed test failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Purge
    let ctx_pd = ctx.clone();
    let po_pd = purge_out.clone();
    btn_purge_dry.connect_clicked(move |_| {
        let helper = ctx_pd.helper.clone();
        let ctx2 = ctx_pd.clone();
        let po2 = po_pd.clone();
        run_bg(
            move || helper.call_json(HelperAction::DataPurgeDryRun),
            move |res| match res {
                Ok(val) => {
                    po2.set_text(&serde_json::to_string_pretty(&val).unwrap_or_default());
                    ctx2.set_status("Purge preview ready.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Preview failed: {e}"), BannerKind::Error),
            },
        );
    });

    let ctx_pe = ctx.clone();
    let po_pe = purge_out.clone();
    let bs_pe = bar_sw.clone();
    btn_purge_exec.connect_clicked(move |_| {
        let ctx2 = ctx_pe.clone();
        let po2 = po_pe.clone();
        let leave_barred = bs_pe.is_active();
        confirm_dialog(
            &ctx_pe.window,
            "Erase All Facelock Data",
            "This permanently removes saved faces, encryption keys, models, and logs. Proceed?",
            "Erase Everything",
            true,
            move || {
                let helper = ctx2.helper.clone();
                run_bg(
                    move || {
                        helper.call_json(HelperAction::DataPurgeExecute {
                            leave_activation_barred: leave_barred,
                        })
                    },
                    move |res| match res {
                        Ok(val) => {
                            po2.set_text(&serde_json::to_string_pretty(&val).unwrap_or_default());
                            ctx2.set_status("Facelock data erased.", BannerKind::Ok);
                        }
                        Err(e) => ctx2.set_status(&format!("Erase failed: {e}"), BannerKind::Error),
                    },
                );
            },
        );
    });

    wrap
}

fn render_health_sections(container: &gtk4::Box, status: &serde_json::Value) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let Some(obj) = status.as_object() else {
        return;
    };
    for (key, section) in obj {
        let state = section.get("state").and_then(|s| s.as_str()).unwrap_or("unknown");
        let reason = section.get("reason").and_then(|s| s.as_str()).unwrap_or("");
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let name = gtk4::Label::new(Some(key));
        name.set_halign(gtk4::Align::Start);
        name.set_width_chars(18);
        let detail = gtk4::Label::new(Some(reason));
        detail.set_halign(gtk4::Align::Start);
        detail.set_hexpand(true);
        detail.set_wrap(true);
        detail.add_css_class("facelock-subtitle");
        let pill = match state {
            "ok" => make_pill("OK", "pill-ok"),
            "problem" => make_pill("Issue", "pill-err"),
            _ => make_pill("Unknown", "pill-warn"),
        };
        row.append(&name);
        row.append(&detail);
        row.append(&pill);
        container.append(&row);
    }
}

fn render_devices(
    container: &gtk4::Box,
    devs: &[DeviceRow],
    path_entry: &gtk4::Entry,
    cam_dd: &gtk4::DropDown,
    cam_dd_keys: &Rc<RefCell<Vec<String>>>,
    q_file_entry: &gtk4::Entry,
    q_buf: &gtk4::TextBuffer,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if devs.is_empty() {
        container.append(&gtk4::Label::new(Some("No cameras detected.")));
        return;
    }
    for dev in devs {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        left.set_hexpand(true);
        let title = gtk4::Label::new(Some(&format!("{} — {}", dev.path, dev.name)));
        title.set_halign(gtk4::Align::Start);
        let fmts: Vec<String> = dev
            .formats
            .iter()
            .map(|f| {
                let sz = f.sizes.first().map(|(w, h)| format!("{w}x{h}")).unwrap_or_default();
                format!("{} {sz}", f.fourcc.trim())
            })
            .collect();
        let sub = gtk4::Label::new(Some(&format!(
            "Driver: {} | {}",
            dev.driver,
            if fmts.is_empty() { "No formats reported".to_string() } else { fmts.join(", ") }
        )));
        sub.set_halign(gtk4::Align::Start);
        sub.set_wrap(true);
        sub.add_css_class("facelock-subtitle");
        left.append(&title);
        left.append(&sub);

        let pill = if dev.is_ir {
            make_pill("IR", "pill-ok")
        } else {
            make_pill("RGB", "pill-warn")
        };

        let btn_use = gtk4::Button::with_label("Use");
        let p_clone = dev.path.clone();
        let pe = path_entry.clone();
        let cd = cam_dd.clone();
        let cdk = cam_dd_keys.clone();
        btn_use.connect_clicked(move |_| {
            pe.set_text(&p_clone);
            let idx = {
                let keys = cdk.borrow();
                keys.iter()
                    .position(|k| k == &p_clone)
                    .unwrap_or_else(|| keys.len().saturating_sub(1)) as u32
            };
            cd.set_selected(idx);
        });

        let btn_quirk = gtk4::Button::with_label("Quirk");
        let dev_c = dev.clone();
        let qf = q_file_entry.clone();
        let qb = q_buf.clone();
        btn_quirk.connect_clicked(move |_| {
            qf.set_text("99-local.toml");
            let mut tmpl = String::from("[[quirk]]\n");
            if let (Some(m), Some(n)) = (&dev_c.modalias, &dev_c.node_name) {
                tmpl.push_str(&format!("modalias = \"{m}\"\nnode_name = \"{n}\"\n"));
            } else {
                tmpl.push_str(&format!("name_pattern = \"(?i){}\"\n", dev_c.name));
            }
            tmpl.push_str("force_ir = true\n");
            if let Some(first_fmt) = dev_c.formats.first() {
                tmpl.push_str(&format!("format_preference = \"{}\"\n", first_fmt.fourcc));
                if first_fmt.fourcc.trim() == "Y16" {
                    tmpl.push_str("# y16_bit_depth = 10\n");
                }
            }
            tmpl.push_str("warmup_frames = 4\n");
            qb.set_text(&tmpl);
        });

        row.append(&left);
        row.append(&pill);
        row.append(&btn_use);
        row.append(&btn_quirk);
        container.append(&row);
    }
}

fn render_quirks(
    container: &gtk4::Box,
    quirks: &[QuirkFileEntry],
    qf: &gtk4::Entry,
    qb: &gtk4::TextBuffer,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    for q in quirks {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let lbl = gtk4::Label::new(Some(&q.path));
        lbl.set_hexpand(true);
        lbl.set_halign(gtk4::Align::Start);
        let btn = gtk4::Button::with_label(if q.readonly_builtin { "View" } else { "Edit" });
        let fname = q.filename.clone();
        let content = q.content.clone();
        let qf2 = qf.clone();
        let qb2 = qb.clone();
        btn.connect_clicked(move |_| {
            qf2.set_text(&fname);
            qb2.set_text(&content);
        });
        row.append(&lbl);
        row.append(&btn);
        container.append(&row);
    }
}

fn split_csv(text: &str) -> Vec<String> {
    text.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn policy_idx(p: NotificationPolicy) -> u32 {
    match p {
        NotificationPolicy::On => 0,
        NotificationPolicy::Off => 1,
        NotificationPolicy::System => 2,
    }
}

fn idx_to_policy(i: u32) -> NotificationPolicy {
    match i {
        1 => NotificationPolicy::Off,
        2 => NotificationPolicy::System,
        _ => NotificationPolicy::On,
    }
}
