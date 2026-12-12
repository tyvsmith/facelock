use gtk4::prelude::*;

use facelock_core::gui_protocol::{ConfigSnapshot, HelperAction};

use crate::probes;
use crate::ui::widgets::{
    AppCtx, BannerKind, kv_row, make_card, make_page_scroll, make_pill, page_header, run_bg,
    section_label, setting_row,
};

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "System Overview",
        "Unprivileged status probes run instantly; privileged health, setup, and daemon controls elevate cleanly via Polkit.",
    ));

    // User & Build summary (unprivileged)
    let user_card = make_card();
    user_card.append(&section_label("Current Session & Capabilities"));
    let user_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    user_card.append(&user_box);
    root.append(&user_card);

    // Quick Controls (Daemon + Kill Switch + Setup Wizard)
    let ctrl_card = make_card();
    ctrl_card.append(&section_label("Daemon & Setup Controls"));

    let btn_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_probe_admin = gtk4::Button::with_label("Load Full System Health (Admin)");
    btn_probe_admin.add_css_class("suggested-btn");
    let btn_restart = gtk4::Button::with_label("Restart Daemon");
    let btn_stop = gtk4::Button::with_label("Stop Daemon");
    let btn_setup = gtk4::Button::with_label("Run Guided Setup");
    btn_row.append(&btn_probe_admin);
    btn_row.append(&btn_restart);
    btn_row.append(&btn_stop);
    btn_row.append(&btn_setup);
    ctrl_card.append(&btn_row);

    let kill_switch = gtk4::Switch::new();
    ctrl_card.append(&setting_row(
        "Disable Face Authentication (Kill Switch)",
        "Sets security.disabled = true so PAM immediately falls through to password without editing /etc/pam.d.",
        &kill_switch,
    ));
    root.append(&ctrl_card);

    // Guided Setup Panel (collapsible / inline card)
    let setup_card = make_card();
    setup_card.set_visible(false);
    setup_card.append(&section_label("Non-Interactive Setup Wizard"));
    let cam_entry = gtk4::Entry::builder().text("auto").build();
    let models_dd = gtk4::DropDown::from_strings(&["standard", "balanced", "high"]);
    let ep_dd = gtk4::DropDown::from_strings(&["auto", "cpu", "cuda", "rocm", "openvino"]);
    let enc_dd = gtk4::DropDown::from_strings(&["auto", "keyfile", "tpm", "none"]);
    let systemd_sw = gtk4::Switch::builder().active(true).build();
    let pam_sw = gtk4::Switch::builder().active(false).build();
    setup_card.append(&setting_row("Camera", "Device path or 'auto'", &cam_entry));
    setup_card.append(&setting_row("Model Tier", "Standard (~170MB), Balanced (~252MB), High (~266MB)", &models_dd));
    setup_card.append(&setting_row("Execution Provider", "Runtime inference backend", &ep_dd));
    setup_card.append(&setting_row("Encryption", "Template protection method", &enc_dd));
    setup_card.append(&setting_row("Enable systemd + D-Bus Daemon", "Validates canonical units and enables daemon", &systemd_sw));
    setup_card.append(&setting_row("Configure Default PAM (sudo)", "You can manage all PAM services on the PAM page", &pam_sw));

    let setup_run_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    setup_run_row.set_halign(gtk4::Align::End);
    let setup_cancel = gtk4::Button::with_label("Close");
    let setup_exec = gtk4::Button::with_label("Apply Setup");
    setup_exec.add_css_class("suggested-btn");
    setup_run_row.append(&setup_cancel);
    setup_run_row.append(&setup_exec);
    setup_card.append(&setup_run_row);
    root.append(&setup_card);

    // Health grid (11 sections from `facelock status --json`)
    let health_card = make_card();
    health_card.append(&section_label("System Health Matrix (facelock status --json)"));
    let health_grid = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    let placeholder = gtk4::Label::new(Some(
        "Click 'Load Full System Health (Admin)' to inspect daemon, camera, models, encryption, and PAM state.",
    ));
    placeholder.set_halign(gtk4::Align::Start);
    placeholder.add_css_class("facelock-subtitle");
    health_grid.append(&placeholder);
    health_card.append(&health_grid);
    root.append(&health_card);

    // Populate unprivileged facts immediately.
    populate_unprivileged(&user_box);

    // Wire buttons
    let setup_toggle_ref = setup_card.clone();
    btn_setup.connect_clicked(move |_| {
        setup_toggle_ref.set_visible(!setup_toggle_ref.is_visible());
    });
    let setup_close_ref = setup_card.clone();
    setup_cancel.connect_clicked(move |_| setup_close_ref.set_visible(false));

    let ctx_health = ctx.clone();
    let hg_clone = health_grid.clone();
    let ks_clone = kill_switch.clone();
    btn_probe_admin.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_health.clone();
        let hg2 = hg_clone.clone();
        let ks2 = ks_clone.clone();
        ctx_health.set_status("Querying full system health via administrator helper...", BannerKind::Info);
        let helper = ctx_health.helper.clone();
        run_bg(
            move || {
                let status = helper.call_json(HelperAction::Status)?;
                let cfg: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                Ok::<_, anyhow::Error>((status, cfg))
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok((status, cfg)) => {
                        ks2.set_active(cfg.parsed.security.disabled);
                        render_health_sections(&hg2, &status);
                        ctx2.set_status("System health refreshed.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Health check failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    let ctx_ks = ctx.clone();
    let ks_btn = kill_switch.clone();
    ks_btn.connect_state_set(move |_sw, desired| {
        let helper = ctx_ks.helper.clone();
        let ctx2 = ctx_ks.clone();
        run_bg(
            move || {
                let mut snap: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                if snap.parsed.security.disabled == desired {
                    return Ok(None);
                }
                snap.parsed.security.disabled = desired;
                let out = helper.call::<facelock_core::gui_protocol::SaveConfigOutcome>(
                    HelperAction::SaveStructuredConfig {
                        config: snap.parsed,
                        pam_policy: snap.pam_policy,
                        restart_if_needed: false,
                    },
                )?;
                Ok::<_, anyhow::Error>(Some(out.message))
            },
            move |res| match res {
                Ok(Some(msg)) => ctx2.set_status(&msg, BannerKind::Ok),
                Ok(None) => {}
                Err(e) => ctx2.set_status(&format!("Failed to toggle kill switch: {e}"), BannerKind::Error),
            },
        );
        gtk4::glib::Propagation::Proceed
    });

    let ctx_rst = ctx.clone();
    btn_restart.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_rst.clone();
        let helper = ctx_rst.helper.clone();
        ctx_rst.set_status("Restarting facelock daemon...", BannerKind::Info);
        run_bg(
            move || helper.call_json(HelperAction::DaemonRestart),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => ctx2.set_status("Daemon restarted.", BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Daemon restart failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    let ctx_stop = ctx.clone();
    btn_stop.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_stop.clone();
        let helper = ctx_stop.helper.clone();
        ctx_stop.set_status("Stopping facelock daemon...", BannerKind::Info);
        run_bg(
            move || helper.call_json(HelperAction::DaemonStop),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => ctx2.set_status("Daemon stopped.", BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Daemon stop failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    let ctx_setup = ctx.clone();
    let hg_setup = health_grid.clone();
    setup_exec.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_setup.clone();
        let hg2 = hg_setup.clone();
        let helper = ctx_setup.helper.clone();

        let camera = Some(cam_entry.text().to_string()).filter(|s| !s.trim().is_empty());
        let models = selected_str(&models_dd);
        let ep = selected_str(&ep_dd);
        let enc = selected_str(&enc_dd);
        let systemd = Some(systemd_sw.is_active());
        let pam = Some(pam_sw.is_active());

        ctx_setup.set_status("Running non-interactive setup (downloading models if needed)...", BannerKind::Info);
        run_bg(
            move || {
                helper.call_json(HelperAction::SetupRun {
                    camera,
                    models: Some(models),
                    execution_provider: Some(ep),
                    encryption: Some(enc),
                    systemd,
                    pam,
                    enroll: Some(false),
                    allow_sensitive: false,
                })?;
                helper.call_json(HelperAction::Status)
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(status) => {
                        render_health_sections(&hg2, &status);
                        ctx2.set_status("Setup completed successfully.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Setup failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    make_page_scroll(&root)
}

fn selected_str(dd: &gtk4::DropDown) -> String {
    dd.selected_item()
        .and_then(|obj| obj.downcast::<gtk4::StringObject>().ok())
        .map(|s| s.string().to_string())
        .unwrap_or_default()
}

fn populate_unprivileged(container: &gtk4::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }

    let user = probes::current_username();
    container.append(&kv_row("Desktop User", &user));

    match probes::probe_capabilities() {
        Ok(caps) => {
            container.append(&kv_row("Installed CLI Version", &caps.version));
            container.append(&kv_row(
                "Advertised Capabilities",
                &format!("{} stable capabilities", caps.capabilities.len()),
            ));
        }
        Err(e) => container.append(&kv_row("CLI Probe", &format!("Unavailable ({e})"))),
    }

    match probes::probe_is_enrolled() {
        Ok(enrolled) => {
            let state = if enrolled.enrolled {
                format!("{} — Enrolled (marker active: {})", enrolled.user, enrolled.status)
            } else if let Some(reason) = enrolled.reason {
                format!("{} — {} ({reason})", enrolled.user, enrolled.status)
            } else {
                format!("{} — {}", enrolled.user, enrolled.status)
            };
            container.append(&kv_row("User Enrollment Marker", &state));
        }
        Err(e) => container.append(&kv_row("Enrollment Marker", &format!("Error: {e}"))),
    }
}

fn render_health_sections(container: &gtk4::Box, status: &serde_json::Value) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let Some(obj) = status.as_object() else {
        return;
    };

    for (key, section) in obj {
        let state = section
            .get("state")
            .and_then(|s| s.as_str())
            .unwrap_or("unknown");
        let reason = section
            .get("reason")
            .and_then(|s| s.as_str())
            .unwrap_or("");

        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let name = gtk4::Label::new(Some(key));
        name.set_halign(gtk4::Align::Start);
        name.set_width_chars(20);
        let detail = gtk4::Label::new(Some(if reason.is_empty() {
            summarize_section(section)
        } else {
            reason.to_string()
        }
        .as_str()));
        detail.set_halign(gtk4::Align::Start);
        detail.set_hexpand(true);
        detail.set_wrap(true);
        detail.add_css_class("facelock-subtitle");

        let pill = match state {
            "ok" => make_pill("OK", "pill-ok"),
            "problem" => make_pill("PROBLEM", "pill-err"),
            _ => make_pill("UNKNOWN", "pill-warn"),
        };

        row.append(&name);
        row.append(&detail);
        row.append(&pill);
        container.append(&row);
    }
}

fn summarize_section(sec: &serde_json::Value) -> String {
    if let Some(reach) = sec.get("reachability").and_then(|v| v.as_str()) {
        return format!("reachability: {reach}");
    }
    if let Some(dev) = sec.get("device").and_then(|d| d.get("name")).and_then(|v| v.as_str()) {
        let ir = sec
            .get("device")
            .and_then(|d| d.get("ir"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        return format!("{dev} ({})", if ir { "IR" } else { "RGB" });
    }
    if let Some(cfg) = sec.get("configured").and_then(|v| v.as_str()) {
        let avail = sec
            .get("availability")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        return format!("{cfg} ({avail})");
    }
    if let Some(key) = sec.get("key").and_then(|k| k.get("method")).and_then(|v| v.as_str()) {
        return format!("method: {key}");
    }
    if let Some(mode) = sec.get("mode").and_then(|v| v.as_str()) {
        return format!("mode: {mode}");
    }
    "healthy".to_string()
}
