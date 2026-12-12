use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;

use facelock_core::gui_protocol::HelperAction;

use crate::probes;
use crate::updater::{self, InstallChannel, UpdateReport};
use crate::ui::widgets::{
    AppCtx, BannerKind, confirm_dialog, kv_row, make_card, make_page_scroll, make_pill,
    page_header, run_bg, section_label, setting_row,
};

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "Software & Model Update Center",
        "Unprivileged channel detection (COPR, APT, AUR, direct packages, GitHub Releases) with SHA-256 verification and native package upgrades.",
    ));

    let ctrl_card = make_card();
    ctrl_card.append(&section_label("Release Channel & Check Controls"));
    let prerelease_sw = gtk4::Switch::new();
    ctrl_card.append(&setting_row(
        "Include Pre-Releases (rc / alpha)",
        "Check GitHub prereleases in addition to stable releases",
        &prerelease_sw,
    ));

    let btn_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_check = gtk4::Button::with_label("Check for Updates");
    btn_check.add_css_class("suggested-btn");
    let btn_upgrade = gtk4::Button::with_label("Install Available Update");
    btn_upgrade.add_css_class("suggested-btn");
    btn_upgrade.set_sensitive(false);
    let btn_post_check = gtk4::Button::with_label("Verify Daemon & TPM After Update");
    btn_row.append(&btn_check);
    btn_row.append(&btn_upgrade);
    btn_row.append(&btn_post_check);
    ctrl_card.append(&btn_row);
    root.append(&ctrl_card);

    let summary_card = make_card();
    summary_card.append(&section_label("Installation & Version Status"));
    let summary_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    summary_card.append(&summary_box);
    root.append(&summary_card);

    let notes_card = make_card();
    notes_card.append(&section_label("Release Notes & Advisories"));
    let notes_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    notes_buf.set_text("Click 'Check for Updates' to fetch latest release notes and channel status.");
    let notes_tv = gtk4::TextView::builder()
        .buffer(&notes_buf)
        .editable(false)
        .wrap_mode(gtk4::WrapMode::Word)
        .height_request(180)
        .build();
    let notes_sw = gtk4::ScrolledWindow::builder()
        .child(&notes_tv)
        .height_request(180)
        .build();
    notes_card.append(&notes_sw);
    root.append(&notes_card);

    let models_card = make_card();
    models_card.append(&section_label("ONNX Model Manifest Integrity"));
    let models_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    models_card.append(&models_box);
    root.append(&models_card);

    let last_report: Rc<RefCell<Option<UpdateReport>>> = Rc::new(RefCell::new(None));

    // Populate initial local channel & model info without network.
    let installed_ver = probes::probe_capabilities()
        .map(|c| c.version)
        .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
    let (init_chan, init_pkg) = updater::detect_install_channel();
    render_initial_summary(&summary_box, &installed_ver, init_pkg.as_deref(), &init_chan);
    render_models_box(&models_box, &updater::check_local_models());

    // Check button
    let ctx_chk = ctx.clone();
    let sb_chk = summary_box.clone();
    let nb_chk = notes_buf.clone();
    let mb_chk = models_box.clone();
    let lr_chk = last_report.clone();
    let bu_chk = btn_upgrade.clone();
    let iv_chk = installed_ver.clone();
    btn_check.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_chk.clone();
        let sb2 = sb_chk.clone();
        let nb2 = nb_chk.clone();
        let mb2 = mb_chk.clone();
        let lr2 = lr_chk.clone();
        let bu2 = bu_chk.clone();
        let ver = iv_chk.clone();
        let pre = prerelease_sw.is_active();
        ctx_chk.set_status("Checking distro repositories and GitHub releases...", BannerKind::Info);

        run_bg(
            move || updater::check_updates(&ver, pre),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(report) => {
                        render_report(&sb2, &nb2, &mb2, &report);
                        let can_auto_upgrade = report.update_available
                            && report.channel.upgrade_manager().is_some();
                        bu2.set_sensitive(can_auto_upgrade);
                        let msg = if report.update_available {
                            format!(
                                "Update available: {}",
                                report.latest_version.as_deref().unwrap_or("new package")
                            )
                        } else {
                            "Facelock is up to date.".to_string()
                        };
                        let kind = if report.update_available {
                            BannerKind::Info
                        } else {
                            BannerKind::Ok
                        };
                        *lr2.borrow_mut() = Some(report);
                        ctx2.set_status(&msg, kind);
                    }
                    Err(e) => ctx2.set_status(&format!("Update check failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Install Available Update
    let ctx_up = ctx.clone();
    let lr_up = last_report.clone();
    btn_upgrade.connect_clicked(move |btn| {
        let Some(report) = lr_up.borrow().clone() else {
            return;
        };
        let Some(manager) = report.channel.upgrade_manager() else {
            ctx_up.set_status(
                "AUR and source installs must be updated via paru/yay or git pull + just install.",
                BannerKind::Info,
            );
            return;
        };

        let ctx2 = ctx_up.clone();
        let btn_ref = btn.clone();
        let desc = match &report.channel {
            InstallChannel::FedoraDirectRpm { .. } | InstallChannel::DebianDirectDeb { .. } => {
                "Download release package, verify SHA-256 against MANIFEST.json, install via package manager, and restart the daemon?"
            }
            _ => "Run native package manager upgrade (dnf/apt-get) and restart the Facelock daemon?",
        };

        confirm_dialog(
            &ctx_up.window,
            "Install Facelock Update",
            desc,
            "Upgrade Now",
            false,
            move || {
                btn_ref.set_sensitive(false);
                let helper = ctx2.helper.clone();
                let ctx3 = ctx2.clone();
                ctx2.set_status("Applying package update...", BannerKind::Info);
                run_bg(
                    move || {
                        let local_pkg = match &report.channel {
                            InstallChannel::FedoraDirectRpm { .. }
                            | InstallChannel::DebianDirectDeb { .. }
                                if report.repo_update_version.is_none() =>
                            {
                                let (Some(url), Some(name), Some(manifest)) = (
                                    report.direct_asset_url.as_deref(),
                                    report.direct_asset_name.as_deref(),
                                    report.manifest_asset_url.as_deref(),
                                ) else {
                                    anyhow::bail!("No matching direct package asset + MANIFEST.json in release");
                                };
                                let path = updater::download_and_verify_package(url, name, manifest)?;
                                Some(path.display().to_string())
                            }
                            _ => None,
                        };
                        helper.call_json(HelperAction::RunNativeUpgrade {
                            manager,
                            local_package_path: local_pkg,
                        })
                    },
                    move |res| {
                        btn_ref.set_sensitive(true);
                        match res {
                            Ok(_) => ctx3.set_status(
                                "Package upgraded and daemon restarted. Run 'Verify Daemon & TPM After Update' to confirm health.",
                                BannerKind::Ok,
                            ),
                            Err(e) => ctx3.set_status(&format!("Upgrade failed: {e}"), BannerKind::Error),
                        }
                    },
                );
            },
        );
    });

    // Post-Update Verification
    let ctx_pv = ctx.clone();
    btn_post_check.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_pv.clone();
        let helper = ctx_pv.helper.clone();
        ctx_pv.set_status("Verifying daemon health after update...", BannerKind::Info);
        run_bg(
            move || {
                helper.call_json(HelperAction::DaemonRestart)?;
                helper.call_json(HelperAction::Status)
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => ctx2.set_status("Post-update daemon & status verification passed.", BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Post-update check failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    make_page_scroll(&root)
}

fn render_initial_summary(
    box_: &gtk4::Box,
    ver: &str,
    pkg_ver: Option<&str>,
    channel: &InstallChannel,
) {
    while let Some(c) = box_.first_child() {
        box_.remove(&c);
    }
    box_.append(&kv_row("Installed Binary Version", ver));
    if let Some(pv) = pkg_ver {
        box_.append(&kv_row("Installed Package Version", pv));
    }
    box_.append(&kv_row("Detected Channel", &channel.label()));
    match channel {
        InstallChannel::ArchAur { package_name } => {
            box_.append(&kv_row("Upgrade Command", &format!("paru -S {package_name}   # or yay -S {package_name}")));
        }
        InstallChannel::SourceOrUnknown => {
            box_.append(&kv_row("Upgrade Command", "git pull && just install"));
        }
        _ => {}
    }
}

fn render_report(
    summary_box: &gtk4::Box,
    notes_buf: &gtk4::TextBuffer,
    models_box: &gtk4::Box,
    report: &UpdateReport,
) {
    render_initial_summary(
        summary_box,
        &report.installed_version,
        report.installed_pkg_version.as_deref(),
        &report.channel,
    );
    if let Some(latest) = &report.latest_version {
        let tag_note = report
            .latest_tag
            .as_deref()
            .map(|t| format!("{latest} ({t})"))
            .unwrap_or_else(|| latest.clone());
        summary_box.append(&kv_row("Latest Upstream Release", &tag_note));
    }
    if let Some(repo_ver) = &report.repo_update_version {
        summary_box.append(&kv_row("Repo Candidate Available", repo_ver));
    }
    if let Some(url) = &report.release_url {
        summary_box.append(&kv_row("Release URL", url));
    }

    let mut notes = String::new();
    if !report.advisories.is_empty() {
        notes.push_str("ADVISORIES:\n");
        for adv in &report.advisories {
            notes.push_str(&format!("- {adv}\n"));
        }
        notes.push('\n');
    }
    notes.push_str(&report.release_notes);
    notes_buf.set_text(&notes);

    render_models_box(models_box, &report.models);
}

fn render_models_box(box_: &gtk4::Box, models: &[updater::ModelManifestCheck]) {
    while let Some(c) = box_.first_child() {
        box_.remove(&c);
    }
    for m in models {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let lbl = gtk4::Label::new(Some(&format!(
            "{} ({}){}",
            m.name,
            m.filename,
            if m.optional { " [optional]" } else { "" }
        )));
        lbl.set_hexpand(true);
        lbl.set_halign(gtk4::Align::Start);
        let pill = if !m.installed {
            make_pill("NOT INSTALLED", if m.optional { "pill-info" } else { "pill-warn" })
        } else if m.checksum_ok {
            make_pill("SHA256 OK", "pill-ok")
        } else {
            make_pill("CHECKSUM MISMATCH", "pill-err")
        };
        row.append(&lbl);
        row.append(&pill);
        box_.append(&row);
    }
}
