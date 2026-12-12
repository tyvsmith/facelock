use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;

use facelock_core::config::{DaemonMode, NotificationMode, NotificationPolicy};
use facelock_core::gui_protocol::{ConfigSnapshot, HelperAction, SaveConfigOutcome};
use facelock_core::types::DeviceMatchGranularity;

use crate::ui::widgets::{
    AppCtx, BannerKind, make_card, make_page_scroll, page_header, run_bg, section_label,
    setting_row,
};

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "Security, Recognition & Policy Configuration",
        "Structured editor for /etc/facelock/config.toml (preserving [security.pam_policy]) plus validated raw TOML editing.",
    ));

    let top_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_load = gtk4::Button::with_label("Load Config (Admin)");
    btn_load.add_css_class("suggested-btn");
    let btn_save_struct = gtk4::Button::with_label("Save Structured Settings");
    btn_save_struct.add_css_class("suggested-btn");
    top_bar.append(&btn_load);
    top_bar.append(&btn_save_struct);
    root.append(&top_bar);

    // [recognition]
    let rec_card = make_card();
    rec_card.append(&section_label("[recognition] Inference & Matching"));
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
    let det_model_entry = gtk4::Entry::builder().text("scrfd_2.5g_bnkps.onnx").build();
    let emb_model_entry = gtk4::Entry::builder().text("w600k_r50.onnx").build();
    let ep_dd = gtk4::DropDown::from_strings(&["cpu", "cuda", "rocm", "openvino"]);
    let threads_spin = gtk4::SpinButton::with_range(1.0, 64.0, 1.0);
    threads_spin.set_value(4.0);

    rec_card.append(&setting_row("Similarity Threshold", "0.80 default (strict); lower = easier match, higher = fewer false accepts", &threshold_spin));
    rec_card.append(&setting_row("Auth Timeout (s)", "Maximum recognition window", &timeout_spin));
    rec_card.append(&setting_row("Empty-Chair Early Exit (s)", "Stop early when no face is seen (0 disables)", &no_face_spin));
    rec_card.append(&setting_row("Detection Confidence", "SCRFD face detection threshold", &det_conf_spin));
    rec_card.append(&setting_row("NMS Threshold", "Overlapping face box suppression", &nms_spin));
    rec_card.append(&setting_row("Detector Model", "scrfd_2.5g_bnkps.onnx (standard) or det_10g.onnx", &det_model_entry));
    rec_card.append(&setting_row("Embedder Model", "w600k_r50.onnx (standard) or glintr100.onnx", &emb_model_entry));
    rec_card.append(&setting_row("Execution Provider", "Requires matching ONNX Runtime package for GPU", &ep_dd));
    rec_card.append(&setting_row("Inference Threads", "CPU intra-op threads", &threads_spin));
    root.append(&rec_card);

    // [security]
    let sec_card = make_card();
    sec_card.append(&section_label("[security] Anti-Spoofing, Presence & Device Coupling"));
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
    let gran_dd = gtk4::DropDown::from_strings(&["model", "unit"]);
    let bind_legacy_sw = gtk4::Switch::builder().active(true).build();
    let bind_aad_sw = gtk4::Switch::new();
    let allow_plain_sw = gtk4::Switch::new();
    let rl_attempts = gtk4::SpinButton::with_range(1.0, 50.0, 1.0);
    rl_attempts.set_value(5.0);
    let rl_window = gtk4::SpinButton::with_range(5.0, 3600.0, 5.0);
    rl_window.set_value(60.0);
    let pam_allow_entry = gtk4::Entry::builder()
        .placeholder_text("comma-separated e.g. sudo, polkit-1")
        .build();
    let pam_deny_entry = gtk4::Entry::builder()
        .placeholder_text("comma-separated e.g. sshd, login")
        .build();

    sec_card.append(&setting_row("Require IR Camera", "Recommended ON: refuses RGB-only cameras", &require_ir_sw));
    sec_card.append(&setting_row("Require Frame Variance", "Anti-photo sliding window check", &frame_var_sw));
    sec_card.append(&setting_row("Frame Variance Max Similarity", "0.985 default; lower is stricter", &fv_max_sim));
    sec_card.append(&setting_row("Min Auth Frames (Window Size)", "Matched frames required to pass", &min_frames_spin));
    sec_card.append(&setting_row("IR Texture Min StdDev", "Raw grayscale face texture threshold", &ir_tex_spin));
    sec_card.append(&setting_row("Experimental Landmark Liveness", "Track 5-point landmark motion (off by default)", &landmark_sw));
    sec_card.append(&setting_row("Abort on SSH Session", "Enforces local logind provenance via ProcessFD", &ssh_sw));
    sec_card.append(&setting_row("Abort When Lid Closed", "Reads logind LidClosed / /proc/acpi", &lid_sw));
    sec_card.append(&setting_row("Suppress Unknown Users", "Return PAM_AUTHINFO_UNAVAIL for unenrolled users", &suppress_sw));
    sec_card.append(&setting_row("Bind Templates to Camera", "Advisory VID:PID template matching", &bind_dev_sw));
    sec_card.append(&setting_row("Device Match Granularity", "model = VID:PID | unit = VID:PID:serial", &gran_dd));
    sec_card.append(&setting_row("Allow Legacy Unbound Templates", "Keep existing NULL-device rows working", &bind_legacy_sw));
    sec_card.append(&setting_row("Hard Device Binding (AES-GCM AAD)", "Opt-in cryptographic camera binding (requires re-enroll)", &bind_aad_sw));
    sec_card.append(&setting_row("Allow Plaintext Templates", "Only honored if encryption.method = 'none'", &allow_plain_sw));
    sec_card.append(&setting_row("Rate Limit Max Failures", "Face-detected failures per window", &rl_attempts));
    sec_card.append(&setting_row("Rate Limit Window (s)", "Persistent SQLite rate-limit window", &rl_window));
    sec_card.append(&setting_row("[security.pam_policy] Allowed Services", "Optional allowlist for pam_facelock.so", &pam_allow_entry));
    sec_card.append(&setting_row("[security.pam_policy] Denied Services", "Takes precedence over allowed_services", &pam_deny_entry));
    root.append(&sec_card);

    // [daemon], [notification], [polkit]
    let misc_card = make_card();
    misc_card.append(&section_label("[daemon], [notification] & [polkit]"));
    let mode_dd = gtk4::DropDown::from_strings(&["daemon", "oneshot"]);
    let idle_spin = gtk4::SpinButton::with_range(0.0, 86400.0, 30.0);
    let notif_mode_dd = gtk4::DropDown::from_strings(&["terminal", "desktop", "both", "off"]);
    let notif_prompt_dd = gtk4::DropDown::from_strings(&["on", "off", "system"]);
    let notif_ok_dd = gtk4::DropDown::from_strings(&["on", "off", "system"]);
    let notif_fail_dd = gtk4::DropDown::from_strings(&["off", "on", "system"]);
    let polkit_entry = gtk4::Entry::builder()
        .text("org.freedesktop.login1.lock-sessions")
        .build();

    misc_card.append(&setting_row("Operating Mode", "Persistent D-Bus daemon vs per-attempt oneshot", &mode_dd));
    misc_card.append(&setting_row("Daemon Idle Timeout (s)", "0 keeps daemon running indefinitely", &idle_spin));
    misc_card.append(&setting_row("Notification Channel", "How auth feedback is delivered", &notif_mode_dd));
    misc_card.append(&setting_row("Notify on Scanning Prompt", "'system' obeys PAM_SILENT", &notif_prompt_dd));
    misc_card.append(&setting_row("Notify on Success", "'system' obeys PAM_SILENT", &notif_ok_dd));
    misc_card.append(&setting_row("Notify on Failure", "Usually 'off' (password prompt follows)", &notif_fail_dd));
    misc_card.append(&setting_row("Polkit Eligible Actions", "Comma-separated action IDs for facelock-polkit-agent", &polkit_entry));
    root.append(&misc_card);

    // Raw TOML Editor
    let raw_card = make_card();
    raw_card.append(&section_label("Raw /etc/facelock/config.toml Editor"));
    let raw_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    let raw_tv = gtk4::TextView::builder()
        .buffer(&raw_buf)
        .monospace(true)
        .height_request(240)
        .build();
    let raw_sw = gtk4::ScrolledWindow::builder()
        .child(&raw_tv)
        .height_request(240)
        .build();
    raw_card.append(&raw_sw);
    let btn_save_raw = gtk4::Button::with_label("Validate & Save Raw TOML");
    btn_save_raw.set_halign(gtk4::Align::End);
    raw_card.append(&btn_save_raw);
    root.append(&raw_card);

    let snap_cache: Rc<RefCell<Option<ConfigSnapshot>>> = Rc::new(RefCell::new(None));

    // Load button
    let ctx_ld = ctx.clone();
    let snap_ld = snap_cache.clone();
    let ts_ld = threshold_spin.clone();
    let to_ld = timeout_spin.clone();
    let nf_ld = no_face_spin.clone();
    let dc_ld = det_conf_spin.clone();
    let nm_ld = nms_spin.clone();
    let dm_ld = det_model_entry.clone();
    let em_ld = emb_model_entry.clone();
    let ep_ld = ep_dd.clone();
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

    btn_load.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_ld.clone();
        let snap2 = snap_ld.clone();
        let helper = ctx_ld.helper.clone();

        let ts2 = ts_ld.clone();
        let to2 = to_ld.clone();
        let nf2 = nf_ld.clone();
        let dc2 = dc_ld.clone();
        let nm2 = nm_ld.clone();
        let dm2 = dm_ld.clone();
        let em2 = em_ld.clone();
        let ep2 = ep_ld.clone();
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
                        ts2.set_value(c.recognition.threshold as f64);
                        to2.set_value(c.recognition.timeout_secs as f64);
                        nf2.set_value(c.recognition.no_face_timeout_secs as f64);
                        dc2.set_value(c.recognition.detection_confidence as f64);
                        nm2.set_value(c.recognition.nms_threshold as f64);
                        dm2.set_text(&c.recognition.detector_model);
                        em2.set_text(&c.recognition.embedder_model);
                        ep2.set_selected(match c.recognition.execution_provider.as_str() {
                            "cuda" => 1,
                            "rocm" => 2,
                            "openvino" => 3,
                            _ => 0,
                        });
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
                        *snap2.borrow_mut() = Some(snap);
                        ctx2.set_status("Loaded configuration.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Failed to load config: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Save structured
    let ctx_ss = ctx.clone();
    let snap_ss = snap_cache.clone();
    let rb_ss = raw_buf.clone();
    btn_save_struct.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_ss.clone();
        let rb2 = rb_ss.clone();
        let snap2 = snap_ss.clone();
        let helper = ctx_ss.helper.clone();
        let existing = snap_ss.borrow().clone();

        let threshold = threshold_spin.value() as f32;
        let timeout_secs = timeout_spin.value() as u32;
        let no_face_timeout_secs = no_face_spin.value() as u32;
        let detection_confidence = det_conf_spin.value() as f32;
        let nms_threshold = nms_spin.value() as f32;
        let detector_model = det_model_entry.text().trim().to_string();
        let embedder_model = emb_model_entry.text().trim().to_string();
        let execution_provider = match ep_dd.selected() {
            1 => "cuda",
            2 => "rocm",
            3 => "openvino",
            _ => "cpu",
        }
        .to_string();
        let threads = threads_spin.value() as u32;

        let require_ir = require_ir_sw.is_active();
        let require_frame_variance = frame_var_sw.is_active();
        let frame_variance_max_similarity = fv_max_sim.value() as f32;
        let min_auth_frames = min_frames_spin.value() as u32;
        let ir_texture_min_stddev = ir_tex_spin.value() as f32;
        let require_landmark_liveness = landmark_sw.is_active();
        let abort_if_ssh = ssh_sw.is_active();
        let abort_if_lid_closed = lid_sw.is_active();
        let suppress_unknown = suppress_sw.is_active();
        let bind_templates_to_device = bind_dev_sw.is_active();
        let device_match_granularity = if gran_dd.selected() == 1 {
            DeviceMatchGranularity::Unit
        } else {
            DeviceMatchGranularity::Model
        };
        let bind_legacy_templates = bind_legacy_sw.is_active();
        let bind_device_aad = bind_aad_sw.is_active();
        let allow_plaintext = allow_plain_sw.is_active();
        let max_attempts = rl_attempts.value() as u32;
        let window_secs = rl_window.value() as u64;
        let allowed_services = split_csv(&pam_allow_entry.text());
        let denied_services = split_csv(&pam_deny_entry.text());

        let mode = if mode_dd.selected() == 1 {
            DaemonMode::Oneshot
        } else {
            DaemonMode::Daemon
        };
        let idle_timeout_secs = idle_spin.value() as u64;
        let notif_mode = match notif_mode_dd.selected() {
            1 => NotificationMode::Desktop,
            2 => NotificationMode::Both,
            3 => NotificationMode::Off,
            _ => NotificationMode::Terminal,
        };
        let notify_prompt = idx_to_policy(notif_prompt_dd.selected());
        let notify_on_success = idx_to_policy(notif_ok_dd.selected());
        let notify_on_failure = match notif_fail_dd.selected() {
            1 => NotificationPolicy::On,
            2 => NotificationPolicy::System,
            _ => NotificationPolicy::Off,
        };
        let face_eligible_actions = split_csv(&polkit_entry.text());

        run_bg(
            move || {
                let mut snap = match existing {
                    Some(s) => s,
                    None => helper.call(HelperAction::GetConfig)?,
                };
                snap.parsed.recognition.threshold = threshold;
                snap.parsed.recognition.timeout_secs = timeout_secs;
                snap.parsed.recognition.no_face_timeout_secs = no_face_timeout_secs;
                snap.parsed.recognition.detection_confidence = detection_confidence;
                snap.parsed.recognition.nms_threshold = nms_threshold;
                snap.parsed.recognition.detector_model = detector_model;
                snap.parsed.recognition.embedder_model = embedder_model;
                snap.parsed.recognition.execution_provider = execution_provider;
                snap.parsed.recognition.threads = threads;

                snap.parsed.security.require_ir = require_ir;
                snap.parsed.security.require_frame_variance = require_frame_variance;
                snap.parsed.security.frame_variance_max_similarity = frame_variance_max_similarity;
                snap.parsed.security.min_auth_frames = min_auth_frames;
                snap.parsed.security.ir_texture_min_stddev = ir_texture_min_stddev;
                snap.parsed.security.require_landmark_liveness = require_landmark_liveness;
                snap.parsed.security.abort_if_ssh = abort_if_ssh;
                snap.parsed.security.abort_if_lid_closed = abort_if_lid_closed;
                snap.parsed.security.suppress_unknown = suppress_unknown;
                snap.parsed.security.bind_templates_to_device = bind_templates_to_device;
                snap.parsed.security.device_match_granularity = device_match_granularity;
                snap.parsed.security.bind_legacy_templates = bind_legacy_templates;
                snap.parsed.security.bind_device_aad = bind_device_aad;
                snap.parsed.security.allow_plaintext = allow_plaintext;
                snap.parsed.security.rate_limit.max_attempts = max_attempts;
                snap.parsed.security.rate_limit.window_secs = window_secs;

                snap.pam_policy.allowed_services = allowed_services;
                snap.pam_policy.denied_services = denied_services;

                snap.parsed.daemon.mode = mode;
                snap.parsed.daemon.idle_timeout_secs = idle_timeout_secs;
                snap.parsed.notification.mode = notif_mode;
                snap.parsed.notification.notify_prompt = notify_prompt;
                snap.parsed.notification.notify_on_success = notify_on_success;
                snap.parsed.notification.notify_on_failure = notify_on_failure;
                snap.parsed.polkit.face_eligible_actions = face_eligible_actions;

                let outcome: SaveConfigOutcome = helper.call(HelperAction::SaveStructuredConfig {
                    config: snap.parsed,
                    pam_policy: snap.pam_policy,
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

    // Save Raw TOML
    let ctx_sr = ctx.clone();
    let rb_sr = raw_buf.clone();
    let snap_sr = snap_cache.clone();
    btn_save_raw.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sr.clone();
        let snap2 = snap_sr.clone();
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
                        *snap2.borrow_mut() = Some(reloaded);
                        ctx2.set_status(&out.message, BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Raw config rejected: {e}"), BannerKind::Error),
                }
            },
        );
    });

    make_page_scroll(&root)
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
