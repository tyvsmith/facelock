use chrono::{Local, TimeZone};
use gtk4::prelude::*;
use serde::Deserialize;

use facelock_core::gui_protocol::HelperAction;

use crate::probes;
use crate::ui::widgets::{
    AppCtx, BannerKind, append_row, confirm_dialog, group_title, icon_button, make_group,
    make_pill, run_bg,
};

#[derive(Debug, Clone, Deserialize)]
struct ListedModel {
    id: u32,
    label: String,
    user: String,
    created_at: u64,
    #[serde(default)]
    key_id: Option<String>,
}

pub fn build_section(ctx: &AppCtx) -> gtk4::Box {
    let section = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    section.append(&group_title("Saved Faces"));

    let group = make_group();

    let hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let user = probes::current_username();
    let hdr_lbl = gtk4::Label::new(Some(&format!("Face templates saved for {user}")));
    hdr_lbl.set_hexpand(true);
    hdr_lbl.set_halign(gtk4::Align::Start);
    hdr_lbl.add_css_class("facelock-subtitle");

    let btn_load = icon_button("view-refresh-symbolic", "Load Faces");
    let btn_clear = icon_button("user-trash-full-symbolic", "Remove All");
    btn_clear.add_css_class("destructive-action");

    hdr.append(&hdr_lbl);
    hdr.append(&btn_load);
    hdr.append(&btn_clear);
    append_row(&group, &hdr);

    let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    set_hint_row(&list_box, "Click Load Faces to view or remove enrolled faces.");
    group.append(&list_box);

    section.append(&group);

    let load_faces_fn = {
        let ctx = ctx.clone();
        let lb = list_box.clone();
        let btn = btn_load.clone();
        move |show_banner: bool| {
            btn.set_sensitive(false);
            let btn_ref = btn.clone();
            let helper = ctx.helper.clone();
            let ctx2 = ctx.clone();
            let lb2 = lb.clone();
            let u = probes::current_username();
            if show_banner {
                ctx.set_status("Loading saved faces...", BannerKind::Info);
            }
            run_bg(
                move || {
                    let raw = helper.call_json(HelperAction::ListModels { user: Some(u) })?;
                    let models: Vec<ListedModel> = serde_json::from_value(raw)?;
                    Ok::<_, anyhow::Error>(models)
                },
                move |res| {
                    btn_ref.set_sensitive(true);
                    match res {
                        Ok(models) => {
                            render_models(&ctx2, &lb2, &models);
                            if show_banner {
                                ctx2.set_status(
                                    &format!("Found {} saved face(s).", models.len()),
                                    BannerKind::Ok,
                                );
                            }
                        }
                        Err(e) => {
                            if show_banner {
                                ctx2.set_status(&format!("Could not load faces: {e}"), BannerKind::Error);
                            }
                        }
                    }
                },
            );
        }
    };

    let lf_click = load_faces_fn.clone();
    btn_load.connect_clicked(move |_| lf_click(true));

    // React automatically when faces are enrolled/changed (only calls helper if already connected)
    let lf_enroll = load_faces_fn.clone();
    let ctx_enr_sub = ctx.clone();
    ctx.subscribe_enroll(move || {
        if ctx_enr_sub.helper.is_connected() {
            lf_enroll(false);
        }
    });

    let lf_ref = load_faces_fn.clone();
    let ctx_ref_sub = ctx.clone();
    ctx.subscribe_refresh(move || {
        if ctx_ref_sub.helper.is_connected() {
            lf_ref(false);
        }
    });

    let ctx_clr = ctx.clone();
    let lb_clr = list_box.clone();
    btn_clear.connect_clicked(move |_| {
        let target_user = probes::current_username();
        let ctx2 = ctx_clr.clone();
        let lb2 = lb_clr.clone();
        confirm_dialog(
            &ctx_clr.window,
            "Remove All Saved Faces",
            &format!("Remove all saved faces for '{target_user}'? Your normal password will still work."),
            "Remove All",
            true,
            move || {
                let helper = ctx2.helper.clone();
                let u_call = target_user.clone();
                run_bg(
                    move || helper.call_json(HelperAction::ClearModels { user: Some(u_call) }),
                    move |res| match res {
                        Ok(_) => {
                            render_models(&ctx2, &lb2, &[]);
                            ctx2.notify_enrolled_changed();
                            ctx2.set_status("All saved faces removed.", BannerKind::Ok);
                        }
                        Err(e) => ctx2.set_status(&format!("Remove failed: {e}"), BannerKind::Error),
                    },
                );
            },
        );
    });

    section
}

fn set_hint_row(container: &gtk4::Box, text: &str) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    wrap.add_css_class("boxed-row");
    wrap.add_css_class("boxed-row-sep");
    let lbl = gtk4::Label::new(Some(text));
    lbl.set_halign(gtk4::Align::Start);
    lbl.add_css_class("facelock-subtitle");
    wrap.append(&lbl);
    container.append(&wrap);
}

fn render_models(ctx: &AppCtx, container: &gtk4::Box, models: &[ListedModel]) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if models.is_empty() {
        set_hint_row(container, "No saved faces found.");
        return;
    }

    for model in models {
        let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        wrap.add_css_class("boxed-row");
        wrap.add_css_class("boxed-row-sep");

        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        left.set_hexpand(true);

        let name = if model.label.trim().is_empty() {
            format!("Face #{}", model.id)
        } else {
            model.label.clone()
        };
        let title = gtk4::Label::new(Some(&name));
        title.set_halign(gtk4::Align::Start);

        let created = Local
            .timestamp_opt(model.created_at as i64, 0)
            .single()
            .map(|dt| dt.format("%b %d, %Y %H:%M").to_string())
            .unwrap_or_else(|| model.created_at.to_string());
        let sub = gtk4::Label::new(Some(&format!("Added {created}")));
        sub.set_halign(gtk4::Align::Start);
        sub.add_css_class("facelock-subtitle");
        left.append(&title);
        left.append(&sub);

        let pill = if model.key_id.is_some() {
            make_pill("Encrypted", "pill-ok")
        } else {
            make_pill("Unencrypted", "pill-warn")
        };

        let btn_rm = icon_button("user-trash-full-symbolic", "Remove");
        btn_rm.add_css_class("destructive-action");

        let mid = model.id;
        let muser = model.user.clone();
        let ctx_rm = ctx.clone();
        let cont_rm = container.clone();
        let label_disp = name.clone();
        btn_rm.connect_clicked(move |_| {
            let ctx2 = ctx_rm.clone();
            let cont2 = cont_rm.clone();
            let mu = muser.clone();
            confirm_dialog(
                &ctx_rm.window,
                "Remove Face",
                &format!("Remove '{label_disp}'?"),
                "Remove",
                true,
                move || {
                    let helper = ctx2.helper.clone();
                    run_bg(
                        move || {
                            helper.call_json(HelperAction::RemoveModel {
                                id: mid,
                                user: Some(mu.clone()),
                            })?;
                            let raw = helper.call_json(HelperAction::ListModels { user: Some(mu) })?;
                            let next: Vec<ListedModel> = serde_json::from_value(raw)?;
                            Ok::<_, anyhow::Error>(next)
                        },
                        move |res| match res {
                            Ok(next) => {
                                render_models(&ctx2, &cont2, &next);
                                ctx2.notify_enrolled_changed();
                                ctx2.set_status("Face removed.", BannerKind::Ok);
                            }
                            Err(e) => ctx2.set_status(&format!("Remove failed: {e}"), BannerKind::Error),
                        },
                    );
                },
            );
        });

        row.append(&left);
        row.append(&pill);
        row.append(&btn_rm);
        wrap.append(&row);
        container.append(&wrap);
    }
}
