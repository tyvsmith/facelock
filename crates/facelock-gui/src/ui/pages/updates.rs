use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;

use facelock_core::gui_protocol::HelperAction;

use crate::probes;
use crate::updater::{self, InstallChannel, UpdateReport};
use crate::ui::widgets::{
    AppCtx, BannerKind, append_row, confirm_dialog, group_title, icon_button, kv_row, make_group,
    make_pill, run_bg, setting_row,
};

pub fn build_section(ctx: &AppCtx) -> gtk4::Box {
    let section = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    section.append(&group_title("Software Updates"));

    let group = make_group();

    let installed_ver = probes::probe_capabilities()
        .map(|c| c.version)
        .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
    let (init_chan, init_pkg) = updater::detect_install_channel();

    // Top Update Row
    let top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let info_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    info_box.set_hexpand(true);
    let ver_title = gtk4::Label::new(Some(&format!(
        "Facelock {}",
        init_pkg.as_deref().unwrap_or(&installed_ver)
    )));
    ver_title.set_halign(gtk4::Align::Start);
    let ver_sub = gtk4::Label::new(Some(&init_chan.label()));
    ver_sub.set_halign(gtk4::Align::Start);
    ver_sub.set_wrap(true);
    ver_sub.add_css_class("facelock-subtitle");
    info_box.append(&ver_title);
    info_box.append(&ver_sub);

    let btn_check = icon_button("software-update-available-symbolic", "Check Updates");
    let btn_upgrade = gtk4::Button::with_label("Install Update");
    btn_upgrade.add_css_class("suggested-action");
    btn_upgrade.set_sensitive(false);
    btn_upgrade.set_visible(false);

    top_row.append(&info_box);
    top_row.append(&btn_check);
    top_row.append(&btn_upgrade);
    append_row(&group, &top_row);

    // Pre-release option + collapsible details
    let prerelease_sw = gtk4::Switch::new();
    append_row(
        &group,
        &setting_row(
            "Include preview updates",
            "Check release candidates and test builds in addition to stable releases",
            &prerelease_sw,
        ),
    );

    let details_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    details_box.set_margin_top(6);

    let summary_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    details_box.append(&summary_box);

    let notes_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    notes_buf.set_text("Click Check Updates to fetch release notes.");
    let notes_tv = gtk4::TextView::builder()
        .buffer(&notes_buf)
        .editable(false)
        .wrap_mode(gtk4::WrapMode::Word)
        .height_request(130)
        .build();
    let notes_sw = gtk4::ScrolledWindow::builder()
        .child(&notes_tv)
        .height_request(130)
        .build();
    details_box.append(&notes_sw);

    let models_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    details_box.append(&models_box);

    let details_exp = gtk4::Expander::builder()
        .label("Release Notes & Model Integrity")
        .child(&details_box)
        .build();
    append_row(&group, &details_exp);

    section.append(&group);

    let last_report: Rc<RefCell<Option<UpdateReport>>> = Rc::new(RefCell::new(None));
    render_models_box(&models_box, &updater::check_local_models());

    // Check Updates
    let ctx_chk = ctx.clone();
    let vt_chk = ver_title.clone();
    let vs_chk = ver_sub.clone();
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
        let vt2 = vt_chk.clone();
        let vs2 = vs_chk.clone();
        let sb2 = sb_chk.clone();
        let nb2 = nb_chk.clone();
        let mb2 = mb_chk.clone();
        let lr2 = lr_chk.clone();
        let bu2 = bu_chk.clone();
        let ver = iv_chk.clone();
        let pre = prerelease_sw.is_active();
        ctx_chk.set_status("Checking for updates...", BannerKind::Info);

        run_bg(
            move || updater::check_updates(&ver, pre),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(report) => {
                        render_report(&vt2, &vs2, &sb2, &nb2, &mb2, &report);
                        let can_auto =
                            report.update_available && report.channel.upgrade_manager().is_some();
                        bu2.set_visible(report.update_available);
                        bu2.set_sensitive(can_auto);

                        let msg = if report.update_available {
                            format!(
                                "Update available: {}",
                                report.latest_version.as_deref().unwrap_or("new release")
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

    // Install Update
    let ctx_up = ctx.clone();
    let lr_up = last_report.clone();
    btn_upgrade.connect_clicked(move |btn| {
        let Some(report) = lr_up.borrow().clone() else {
            return;
        };
        let Some(manager) = report.channel.upgrade_manager() else {
            ctx_up.set_status(
                "AUR and source installs update via paru/yay or git pull + just install.",
                BannerKind::Info,
            );
            return;
        };

        let ctx2 = ctx_up.clone();
        let btn_ref = btn.clone();
        let desc = match &report.channel {
            InstallChannel::FedoraDirectRpm { .. } | InstallChannel::DebianDirectDeb { .. } => {
                "Download the verified package, install it, and restart the Facelock service?"
            }
            _ => "Install the update using your system package manager and restart Facelock?",
        };

        confirm_dialog(
            &ctx_up.window,
            "Install Update",
            desc,
            "Install Update",
            false,
            move || {
                btn_ref.set_sensitive(false);
                let helper = ctx2.helper.clone();
                let ctx3 = ctx2.clone();
                ctx2.set_status("Installing update...", BannerKind::Info);
                run_bg(
                    move || {
                        let (local_pkg, expected_sha) = match &report.channel {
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
                                let (path, sha) =
                                    updater::download_and_verify_package(url, name, manifest)?;
                                (Some(path.display().to_string()), Some(sha))
                            }
                            _ => (None, None),
                        };
                        helper.call_json(HelperAction::RunNativeUpgrade {
                            manager,
                            local_package_path: local_pkg,
                            expected_sha256: expected_sha,
                        })
                    },
                    move |res| {
                        btn_ref.set_sensitive(true);
                        match res {
                            Ok(_) => ctx3.set_status(
                                "Update installed and Facelock service restarted.",
                                BannerKind::Ok,
                            ),
                            Err(e) => ctx3.set_status(&format!("Update failed: {e}"), BannerKind::Error),
                        }
                    },
                );
            },
        );
    });

    section
}

fn render_report(
    ver_title: &gtk4::Label,
    ver_sub: &gtk4::Label,
    summary_box: &gtk4::Box,
    notes_buf: &gtk4::TextBuffer,
    models_box: &gtk4::Box,
    report: &UpdateReport,
) {
    while let Some(c) = summary_box.first_child() {
        summary_box.remove(&c);
    }

    if report.update_available {
        ver_title.set_text(&format!(
            "Update Available: {} (installed: {})",
            report.latest_version.as_deref().unwrap_or("new"),
            report.installed_pkg_version.as_deref().unwrap_or(&report.installed_version),
        ));
    } else {
        ver_title.set_text(&format!(
            "Up to Date (Facelock {})",
            report.installed_pkg_version.as_deref().unwrap_or(&report.installed_version)
        ));
    }
    ver_sub.set_text(&report.channel.label());

    if let Some(latest) = &report.latest_version {
        let tag_note = report
            .latest_tag
            .as_deref()
            .map(|t| format!("{latest} ({t})"))
            .unwrap_or_else(|| latest.clone());
        summary_box.append(&kv_row("Latest release", &tag_note));
    }
    if let Some(repo_ver) = &report.repo_update_version {
        summary_box.append(&kv_row("Package repo candidate", repo_ver));
    }
    if let Some(url) = &report.release_url {
        summary_box.append(&kv_row("Release page", url));
    }
    match &report.channel {
        InstallChannel::ArchAur { package_name } => {
            summary_box.append(&kv_row("AUR command", &format!("paru -S {package_name}")));
        }
        InstallChannel::SourceOrUnknown => {
            summary_box.append(&kv_row("Source command", "git pull && just install"));
        }
        _ => {}
    }

    let mut notes = String::new();
    if !report.advisories.is_empty() {
        notes.push_str("Advisories:\n");
        for adv in &report.advisories {
            notes.push_str(&format!("- {adv}\n"));
        }
        notes.push('\n');
    }
    notes.push_str(&report.release_notes);
    notes_buf.set_text(&notes);

    render_models_box(models_box, &report.models);
}

fn render_models_box(box_: &gtk4::Box, models: &[crate::updater::ModelManifestCheck]) {
    while let Some(c) = box_.first_child() {
        box_.remove(&c);
    }
    if models.is_empty() {
        return;
    }
    for m in models {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let name = gtk4::Label::new(Some(&format!("{} ({})", m.name, m.filename)));
        name.set_hexpand(true);
        name.set_halign(gtk4::Align::Start);
        name.add_css_class("facelock-subtitle");
        let pill = if m.installed && m.checksum_ok {
            make_pill("Verified", "pill-ok")
        } else if !m.installed && m.optional {
            make_pill("Optional", "pill-info")
        } else if !m.installed {
            make_pill("Missing", "pill-warn")
        } else {
            make_pill("Mismatch", "pill-err")
        };
        row.append(&name);
        row.append(&pill);
        box_.append(&row);
    }
}
