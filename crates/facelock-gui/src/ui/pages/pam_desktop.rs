use gtk4::prelude::*;

use facelock_core::gui_protocol::HelperAction;

use crate::probes::{self, PamServiceRow, PamStatusReport};
use crate::ui::widgets::{
    AppCtx, BannerKind, append_row, confirm_dialog, group_title, icon_button, make_group,
    make_pill, run_bg, setting_row,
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

pub fn build_section(ctx: &AppCtx) -> gtk4::Box {
    let section = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    section.append(&group_title("Where Face Unlock Works"));

    let group = make_group();

    // Quick common toggle rows (unprivileged status, 1-click toggle)
    let quick_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    group.append(&quick_box);

    // Hyprlock user lock screen row
    let hypr_lbl = gtk4::Label::new(None);
    hypr_lbl.set_halign(gtk4::Align::Start);
    hypr_lbl.set_wrap(true);
    hypr_lbl.add_css_class("facelock-subtitle");
    let h_left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    h_left.set_hexpand(true);
    let h_title = gtk4::Label::new(Some("Lock Screen (Hyprlock)"));
    h_title.set_halign(gtk4::Align::Start);
    h_left.append(&h_title);
    h_left.append(&hypr_lbl);

    let btn_h_dis = gtk4::Button::with_label("Off");
    let btn_h_en = gtk4::Button::with_label("Enable");
    let h_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    h_row.append(&h_left);
    h_row.append(&btn_h_dis);
    h_row.append(&btn_h_en);
    append_row(&group, &h_row);

    // Other PAM services expander
    let more_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    more_box.set_margin_top(6);

    let svc_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let svc_entry = gtk4::Entry::builder()
        .placeholder_text("Service name (e.g. gdm-password, sddm, sshd)")
        .hexpand(true)
        .build();
    let btn_add = icon_button("list-add-symbolic", "Enable");
    btn_add.add_css_class("suggested-action");
    let btn_rm = gtk4::Button::with_label("Remove");
    btn_rm.add_css_class("destructive-action");
    let btn_refresh = icon_button("view-refresh-symbolic", "Refresh");
    svc_row.append(&svc_entry);
    svc_row.append(&btn_add);
    svc_row.append(&btn_rm);
    svc_row.append(&btn_refresh);
    more_box.append(&svc_row);

    let hypr_no_icon = gtk4::Switch::new();
    more_box.append(&setting_row(
        "Hide lock screen face icon",
        "Keep Hyprlock face unlock enabled without adding a Nerd Font icon",
        &hypr_no_icon,
    ));

    let all_svcs_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    more_box.append(&all_svcs_box);

    let more_exp = gtk4::Expander::builder()
        .label("Other System Login Services (PAM)")
        .child(&more_box)
        .build();
    append_row(&group, &more_exp);

    section.append(&group);

    let reload_all = {
        let ctx = ctx.clone();
        let qb = quick_box.clone();
        let ab = all_svcs_box.clone();
        let hl = hypr_lbl.clone();
        move || {
            refresh_pam_view(&ctx, &qb, &ab);
            let hstate = probes::probe_hyprlock_status();
            hl.set_text(&hstate.summary);
        }
    };
    reload_all();

    let r_ref = reload_all.clone();
    ctx.subscribe_refresh(move || r_ref());

    let r_pam = reload_all.clone();
    ctx.subscribe_pam(move || r_pam());

    let r1 = reload_all.clone();
    btn_refresh.connect_clicked(move |_| r1());

    // Add custom service
    let ctx_add = ctx.clone();
    let se_add = svc_entry.clone();
    let qb_add = quick_box.clone();
    let ab_add = all_svcs_box.clone();
    btn_add.connect_clicked(move |_| {
        let svc = se_add.text().trim().to_string();
        if svc.is_empty() {
            return;
        }
        let is_sensitive = SENSITIVE_SERVICES.contains(&svc.as_str());
        let ctx2 = ctx_add.clone();
        let qb2 = qb_add.clone();
        let ab2 = ab_add.clone();
        let se2 = se_add.clone();

        let do_add = move |allow_sensitive: bool| {
            let helper = ctx2.helper.clone();
            let ctx3 = ctx2.clone();
            let qb3 = qb2.clone();
            let ab3 = ab2.clone();
            let s_call = svc.clone();
            let se3 = se2.clone();
            ctx2.set_status(&format!("Enabling face unlock for {s_call}..."), BannerKind::Info);
            run_bg(
                move || {
                    helper.call_json(HelperAction::PamAdd {
                        services: vec![s_call],
                        allow_sensitive,
                        if_present: false,
                    })
                },
                move |res| match res {
                    Ok(_) => {
                        se3.set_text("");
                        refresh_pam_view(&ctx3, &qb3, &ab3);
                        ctx3.set_status("Service updated.", BannerKind::Ok);
                    }
                    Err(e) => ctx3.set_status(&format!("Could not enable service: {e}"), BannerKind::Error),
                },
            );
        };

        if is_sensitive {
            let s_disp = se_add.text().trim().to_string();
            confirm_dialog(
                &ctx_add.window,
                "Core Login Service Warning",
                &format!(
                    "'{s_disp}' affects core or remote system login. Make sure password fallback stays working before enabling."
                ),
                "Enable Anyway",
                true,
                move || do_add(true),
            );
        } else {
            do_add(false);
        }
    });

    // Remove custom service
    let ctx_rm = ctx.clone();
    let se_rm = svc_entry.clone();
    let qb_rm = quick_box.clone();
    let ab_rm = all_svcs_box.clone();
    btn_rm.connect_clicked(move |_| {
        let svc = se_rm.text().trim().to_string();
        if svc.is_empty() {
            return;
        }
        let helper = ctx_rm.helper.clone();
        let ctx2 = ctx_rm.clone();
        let qb2 = qb_rm.clone();
        let ab2 = ab_rm.clone();
        let se2 = se_rm.clone();
        ctx_rm.set_status(&format!("Removing face unlock from {svc}..."), BannerKind::Info);
        run_bg(
            move || {
                helper.call_json(HelperAction::PamRemove {
                    services: vec![svc],
                    if_present: false,
                    keep_backup: false,
                })
            },
            move |res| match res {
                Ok(_) => {
                    se2.set_text("");
                    refresh_pam_view(&ctx2, &qb2, &ab2);
                    ctx2.set_status("Service updated.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Could not remove service: {e}"), BannerKind::Error),
            },
        );
    });

    // Hyprlock
    let ctx_he = ctx.clone();
    let hni = hypr_no_icon.clone();
    let hl_e = hypr_lbl.clone();
    btn_h_en.connect_clicked(move |_| {
        match probes::run_hyprlock_toggle(true, hni.is_active()) {
            Ok(msg) => {
                hl_e.set_text(&probes::probe_hyprlock_status().summary);
                ctx_he.set_status(&msg, BannerKind::Ok);
            }
            Err(e) => ctx_he.set_status(&format!("Hyprlock update failed: {e}"), BannerKind::Error),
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
            Err(e) => ctx_hd.set_status(&format!("Hyprlock update failed: {e}"), BannerKind::Error),
        }
    });

    section
}

fn refresh_pam_view(ctx: &AppCtx, quick_box: &gtk4::Box, all_box: &gtk4::Box) {
    while let Some(c) = quick_box.first_child() {
        quick_box.remove(&c);
    }
    while let Some(c) = all_box.first_child() {
        all_box.remove(&c);
    }

    match probes::probe_pam_status_all() {
        Ok(report) => render_pam_report(ctx, quick_box, all_box, &report),
        Err(e) => {
            let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            wrap.add_css_class("boxed-row");
            let lbl = gtk4::Label::new(Some(&format!("Could not inspect PAM services: {e}")));
            lbl.set_halign(gtk4::Align::Start);
            lbl.add_css_class("facelock-subtitle");
            wrap.append(&lbl);
            quick_box.append(&wrap);
        }
    }
}

fn render_pam_report(
    ctx: &AppCtx,
    quick_box: &gtk4::Box,
    all_box: &gtk4::Box,
    report: &PamStatusReport,
) {
    let common = [
        ("sudo", "Terminal sudo prompts", "Run administrative terminal commands with your face"),
        ("polkit-1", "Desktop admin prompts", "Unlock Fedora/Linux system password dialogs"),
    ];

    for (idx, (svc, title, subtitle)) in common.iter().enumerate() {
        let enabled = report
            .services
            .iter()
            .find(|r| r.service == *svc)
            .is_some_and(|r| r.action == "present");
        let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        wrap.add_css_class("boxed-row");
        if idx > 0 {
            wrap.add_css_class("boxed-row-sep");
        }
        wrap.append(&quick_pam_row(ctx, quick_box, all_box, svc, title, subtitle, enabled));
        quick_box.append(&wrap);
    }

    if report.services.is_empty() {
        let lbl = gtk4::Label::new(Some("No services currently use Facelock."));
        lbl.set_halign(gtk4::Align::Start);
        lbl.add_css_class("facelock-subtitle");
        all_box.append(&lbl);
        return;
    }

    for row in &report.services {
        all_box.append(&detail_service_row(ctx, quick_box, all_box, row));
    }
}

fn quick_pam_row(
    ctx: &AppCtx,
    quick_box: &gtk4::Box,
    all_box: &gtk4::Box,
    service: &str,
    title: &str,
    subtitle: &str,
    enabled: bool,
) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    left.set_hexpand(true);
    let t = gtk4::Label::new(Some(title));
    t.set_halign(gtk4::Align::Start);
    let s = gtk4::Label::new(Some(subtitle));
    s.set_halign(gtk4::Align::Start);
    s.set_wrap(true);
    s.add_css_class("facelock-subtitle");
    left.append(&t);
    left.append(&s);

    let pill = if enabled {
        make_pill("On", "pill-ok")
    } else {
        make_pill("Off", "pill-warn")
    };

    let btn = gtk4::Button::with_label(if enabled { "Disable" } else { "Enable" });
    if !enabled {
        btn.add_css_class("suggested-action");
    }

    let svc = service.to_string();
    let ctx_b = ctx.clone();
    let qb_b = quick_box.clone();
    let ab_b = all_box.clone();
    btn.connect_clicked(move |b| {
        b.set_sensitive(false);
        let b_ref = b.clone();
        let helper = ctx_b.helper.clone();
        let ctx2 = ctx_b.clone();
        let qb2 = qb_b.clone();
        let ab2 = ab_b.clone();
        let sn = svc.clone();
        ctx_b.set_status(
            &format!(
                "{} face unlock for {sn}...",
                if enabled { "Disabling" } else { "Enabling" }
            ),
            BannerKind::Info,
        );
        run_bg(
            move || {
                if enabled {
                    helper.call_json(HelperAction::PamRemove {
                        services: vec![sn],
                        if_present: true,
                        keep_backup: false,
                    })
                } else {
                    helper.call_json(HelperAction::PamAdd {
                        services: vec![sn],
                        allow_sensitive: false,
                        if_present: false,
                    })
                }
            },
            move |res| {
                b_ref.set_sensitive(true);
                match res {
                    Ok(_) => {
                        refresh_pam_view(&ctx2, &qb2, &ab2);
                        ctx2.set_status("Updated.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Update failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    row.append(&left);
    row.append(&pill);
    row.append(&btn);
    row
}

fn detail_service_row(
    ctx: &AppCtx,
    quick_box: &gtk4::Box,
    all_box: &gtk4::Box,
    s: &PamServiceRow,
) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    left.set_hexpand(true);
    let title = gtk4::Label::new(Some(&s.service));
    title.set_halign(gtk4::Align::Start);

    let mut sub_text = s
        .path
        .clone()
        .unwrap_or_else(|| "Not present on this system".to_string());
    if let Some(sh) = &s.shadows {
        sub_text.push_str(&format!(" (overrides {sh})"));
    }
    if let Some(err) = &s.error {
        sub_text.push_str(&format!(" — {err}"));
    }
    let sub = gtk4::Label::new(Some(&sub_text));
    sub.set_halign(gtk4::Align::Start);
    sub.set_wrap(true);
    sub.add_css_class("facelock-subtitle");
    left.append(&title);
    left.append(&sub);

    let pill = match s.action.as_str() {
        "present" => make_pill("Active", "pill-ok"),
        "missing" | "absent" | "vendor-only" => make_pill("Off", "pill-warn"),
        _ => make_pill(&s.action, "pill-err"),
    };

    row.append(&left);
    row.append(&pill);

    if s.action == "present" {
        let btn_rm = gtk4::Button::with_label("Remove");
        let svc_name = s.service.clone();
        let ctx_r = ctx.clone();
        let qb_r = quick_box.clone();
        let ab_r = all_box.clone();
        btn_rm.connect_clicked(move |_| {
            let helper = ctx_r.helper.clone();
            let ctx2 = ctx_r.clone();
            let qb2 = qb_r.clone();
            let ab2 = ab_r.clone();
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
                        refresh_pam_view(&ctx2, &qb2, &ab2);
                        ctx2.set_status("Removed service.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Remove failed: {e}"), BannerKind::Error),
                },
            );
        });
        row.append(&btn_rm);
    }

    row
}
