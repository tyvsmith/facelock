use gtk4::prelude::*;

use facelock_core::gui_protocol::HelperAction;

use crate::probes::{self, PamServiceRow, PamStatusReport};
use crate::ui::widgets::{
    AppCtx, BannerKind, confirm_dialog, kv_row, make_card, make_page_scroll, make_pill,
    page_header, run_bg, section_label, setting_row,
};

const SENSITIVE_SERVICES: &[&str] = &[
    "common-auth",
    "login",
    "password-auth",
    "password-auth-ac",
    "sshd",
    "system-auth",
    "system-auth-ac",
    "system-login",
];

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "PAM Services & Desktop Lock Integration",
        "Inspect /etc/pam.d & vendor directories without root, add/remove 'auth sufficient pam_facelock.so', and toggle Hyprlock.",
    ));

    // PAM Module & Scan card
    let mod_card = make_card();
    let mod_hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    mod_hdr.append(&section_label("PAM Stack Status (Unprivileged Probe)"));
    let btn_refresh = gtk4::Button::with_label("Refresh PAM Status");
    btn_refresh.set_hexpand(true);
    btn_refresh.set_halign(gtk4::Align::End);
    mod_hdr.append(&btn_refresh);
    mod_card.append(&mod_hdr);
    let mod_info = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    mod_card.append(&mod_info);
    root.append(&mod_card);

    // Custom service adder
    let add_card = make_card();
    add_card.append(&section_label("Configure a PAM Service"));
    let svc_entry = gtk4::Entry::builder()
        .placeholder_text("e.g. sudo, polkit-1, hyprlock, swaylock")
        .build();
    let if_present_sw = gtk4::Switch::new();
    let btn_add = gtk4::Button::with_label("Add Facelock PAM Line");
    btn_add.add_css_class("suggested-btn");
    let btn_rm = gtk4::Button::with_label("Remove Facelock PAM Line");
    btn_rm.add_css_class("destructive-btn");
    add_card.append(&setting_row("Service Name", "One path component under /etc/pam.d or /usr/lib/pam.d", &svc_entry));
    add_card.append(&setting_row("Ignore if Absent (--if-present)", "Treat missing service file as a no-op", &if_present_sw));
    let act_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    act_row.set_halign(gtk4::Align::End);
    act_row.append(&btn_rm);
    act_row.append(&btn_add);
    add_card.append(&act_row);
    root.append(&add_card);

    // Discovered Services list
    let list_card = make_card();
    list_card.append(&section_label("Detected Services"));
    let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    list_card.append(&list_box);
    root.append(&list_card);

    // Hyprlock integration card (unprivileged)
    let hypr_card = make_card();
    hypr_card.append(&section_label("Hyprlock Lock-Screen Adapter (Unprivileged User Config)"));
    let hypr_lbl = gtk4::Label::new(None);
    hypr_lbl.set_halign(gtk4::Align::Start);
    hypr_lbl.set_wrap(true);
    hypr_lbl.add_css_class("facelock-subtitle");
    let hypr_no_icon = gtk4::Switch::new();
    hypr_card.append(&hypr_lbl);
    hypr_card.append(&setting_row("Skip Nerd Font Icon (--no-icon)", "Keep functional integration without adding a face glyph", &hypr_no_icon));
    let h_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    h_btns.set_halign(gtk4::Align::End);
    let btn_h_dis = gtk4::Button::with_label("Disable Hyprlock");
    let btn_h_en = gtk4::Button::with_label("Enable Hyprlock");
    h_btns.append(&btn_h_dis);
    h_btns.append(&btn_h_en);
    hypr_card.append(&h_btns);
    root.append(&hypr_card);

    let reload_all = {
        let ctx = ctx.clone();
        let mi = mod_info.clone();
        let lb = list_box.clone();
        let hl = hypr_lbl.clone();
        move || {
            refresh_pam_view(&ctx, &mi, &lb);
            let hstate = probes::probe_hyprlock_status();
            hl.set_text(&hstate.summary);
        }
    };
    reload_all();

    let r1 = reload_all.clone();
    btn_refresh.connect_clicked(move |_| r1());

    // Wire Add
    let ctx_add = ctx.clone();
    let se_add = svc_entry.clone();
    let ip_add = if_present_sw.clone();
    let mi_add = mod_info.clone();
    let lb_add = list_box.clone();
    btn_add.connect_clicked(move |_| {
        let svc = se_add.text().trim().to_string();
        if svc.is_empty() {
            return;
        }
        let if_present = ip_add.is_active();
        let is_sensitive = SENSITIVE_SERVICES.contains(&svc.as_str());
        let ctx2 = ctx_add.clone();
        let mi2 = mi_add.clone();
        let lb2 = lb_add.clone();

        let svc_for_add = svc.clone();
        let do_add = move |allow_sensitive: bool| {
            let helper = ctx2.helper.clone();
            let ctx3 = ctx2.clone();
            let mi3 = mi2.clone();
            let lb3 = lb2.clone();
            let s_call = svc_for_add.clone();
            ctx2.set_status(&format!("Adding facelock to PAM service '{s_call}'..."), BannerKind::Info);
            run_bg(
                move || {
                    helper.call_json(HelperAction::PamAdd {
                        services: vec![s_call],
                        allow_sensitive,
                        if_present,
                    })
                },
                move |res| match res {
                    Ok(_) => {
                        refresh_pam_view(&ctx3, &mi3, &lb3);
                        ctx3.set_status("PAM service updated.", BannerKind::Ok);
                    }
                    Err(e) => ctx3.set_status(&format!("PAM add failed: {e}"), BannerKind::Error),
                },
            );
        };

        if is_sensitive {
            confirm_dialog(
                &ctx_add.window,
                "Sensitive PAM Service Warning",
                &format!(
                    "'{svc}' is a sensitive/shared PAM stack. Modifying it affects core system or remote login authentication. Proceed with --allow-sensitive?"
                ),
                "Authorize & Add",
                true,
                move || do_add(true),
            );
        } else {
            do_add(false);
        }
    });

    // Wire Remove
    let ctx_rm = ctx.clone();
    let se_rm = svc_entry.clone();
    let ip_rm = if_present_sw.clone();
    let mi_rm = mod_info.clone();
    let lb_rm = list_box.clone();
    btn_rm.connect_clicked(move |_| {
        let svc = se_rm.text().trim().to_string();
        if svc.is_empty() {
            return;
        }
        let if_present = ip_rm.is_active();
        let helper = ctx_rm.helper.clone();
        let ctx2 = ctx_rm.clone();
        let mi2 = mi_rm.clone();
        let lb2 = lb_rm.clone();
        ctx_rm.set_status(&format!("Removing facelock from PAM service '{svc}'..."), BannerKind::Info);
        run_bg(
            move || {
                helper.call_json(HelperAction::PamRemove {
                    services: vec![svc],
                    if_present,
                    keep_backup: false,
                })
            },
            move |res| match res {
                Ok(_) => {
                    refresh_pam_view(&ctx2, &mi2, &lb2);
                    ctx2.set_status("PAM line removed.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("PAM remove failed: {e}"), BannerKind::Error),
            },
        );
    });

    // Hyprlock buttons
    let ctx_he = ctx.clone();
    let hni = hypr_no_icon.clone();
    let hl_e = hypr_lbl.clone();
    btn_h_en.connect_clicked(move |_| {
        match probes::run_hyprlock_toggle(true, hni.is_active()) {
            Ok(msg) => {
                hl_e.set_text(&probes::probe_hyprlock_status().summary);
                ctx_he.set_status(&msg, BannerKind::Ok);
            }
            Err(e) => ctx_he.set_status(&format!("Hyprlock enable failed: {e}"), BannerKind::Error),
        }
    });

    let ctx_hd = ctx.clone();
    let hl_d = hypr_lbl.clone();
    btn_h_dis.connect_clicked(move |_| {
        match probes::run_hyprlock_toggle(false, false) {
            Ok(msg) => {
                hl_d.set_text(&probes::probe_hyprlock_status().summary);
                ctx_hd.set_status(&msg, BannerKind::Ok);
            }
            Err(e) => ctx_hd.set_status(&format!("Hyprlock disable failed: {e}"), BannerKind::Error),
        }
    });

    make_page_scroll(&root)
}

fn refresh_pam_view(ctx: &AppCtx, mod_info: &gtk4::Box, list_box: &gtk4::Box) {
    while let Some(c) = mod_info.first_child() {
        mod_info.remove(&c);
    }
    while let Some(c) = list_box.first_child() {
        list_box.remove(&c);
    }

    match probes::probe_pam_status_all() {
        Ok(report) => render_pam_report(ctx, mod_info, list_box, &report),
        Err(e) => {
            mod_info.append(&kv_row("PAM Probe Error", &e.to_string()));
        }
    }
}

fn render_pam_report(
    ctx: &AppCtx,
    mod_info: &gtk4::Box,
    list_box: &gtk4::Box,
    report: &PamStatusReport,
) {
    mod_info.append(&kv_row(
        "pam_facelock.so Path",
        report.module_path.as_deref().unwrap_or("NOT FOUND"),
    ));
    for dir in &report.directories {
        let status = match &dir.error {
            Some(err) => format!("{} ({err})", dir.status),
            None => dir.status.clone(),
        };
        mod_info.append(&kv_row(&dir.path, &status));
    }

    if report.services.is_empty() {
        list_box.append(&gtk4::Label::new(Some(
            "No PAM services currently reference pam_facelock.so. Enter a service name above (e.g. 'sudo') to enable it.",
        )));
        return;
    }

    for row_data in &report.services {
        list_box.append(&build_service_row(ctx, mod_info, list_box, row_data));
    }
}

fn build_service_row(
    ctx: &AppCtx,
    mod_info: &gtk4::Box,
    list_box: &gtk4::Box,
    s: &PamServiceRow,
) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    left.set_hexpand(true);

    let title = gtk4::Label::new(Some(&format!(
        "{} ({})",
        s.service,
        s.path.as_deref().unwrap_or("unresolved")
    )));
    title.set_halign(gtk4::Align::Start);

    let mut note = format!("State: {}", s.action);
    if let Some(sh) = &s.shadows {
        note.push_str(&format!(" | Local override shadows vendor file: {sh}"));
    }
    if let Some(bk) = &s.backup {
        note.push_str(&format!(" | Backup: {bk}"));
    }
    if let Some(err) = &s.error {
        note.push_str(&format!(" | Error: {err}"));
    }
    let sub = gtk4::Label::new(Some(&note));
    sub.set_halign(gtk4::Align::Start);
    sub.set_wrap(true);
    sub.add_css_class("facelock-subtitle");
    left.append(&title);
    left.append(&sub);

    let pill = match s.action.as_str() {
        "present" => make_pill("ENABLED", "pill-ok"),
        "missing" | "absent" | "vendor-only" => make_pill("DISABLED", "pill-warn"),
        _ => make_pill(&s.action.to_uppercase(), "pill-err"),
    };

    let btn_rm = gtk4::Button::with_label("Remove");
    let svc_name = s.service.clone();
    let ctx_r = ctx.clone();
    let mi_r = mod_info.clone();
    let lb_r = list_box.clone();
    btn_rm.connect_clicked(move |_| {
        let helper = ctx_r.helper.clone();
        let ctx2 = ctx_r.clone();
        let mi2 = mi_r.clone();
        let lb2 = lb_r.clone();
        let sn = svc_name.clone();
        run_bg(
            move || {
                helper.call_json(HelperAction::PamRemove {
                    services: vec![sn],
                    if_present: true,
                    keep_backup: false,
                })
            },
            move |res| match res {
                Ok(_) => {
                    refresh_pam_view(&ctx2, &mi2, &lb2);
                    ctx2.set_status("Removed facelock PAM line.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("PAM remove failed: {e}"), BannerKind::Error),
            },
        );
    });

    row.append(&left);
    row.append(&pill);
    if s.action == "present" {
        row.append(&btn_rm);
    }
    row
}
