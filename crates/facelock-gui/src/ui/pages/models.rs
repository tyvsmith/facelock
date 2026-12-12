use chrono::{Local, TimeZone};
use gtk4::prelude::*;
use serde::Deserialize;

use facelock_core::gui_protocol::HelperAction;

use crate::probes;
use crate::ui::widgets::{
    AppCtx, BannerKind, confirm_dialog, make_card, make_page_scroll, make_pill, page_header,
    run_bg, section_label,
};

#[derive(Debug, Clone, Deserialize)]
struct ListedModel {
    id: u32,
    label: String,
    user: String,
    created_at: u64,
    embedder_model: String,
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    key_id: Option<String>,
}

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "Enrolled Face Models",
        "Inspect stored biometric templates, camera bindings (VID:PID:serial), sealing key IDs, and remove stale models.",
    ));

    let bar_card = make_card();
    let ctrl = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let user_entry = gtk4::Entry::builder()
        .text(&probes::current_username())
        .width_chars(16)
        .build();
    let btn_refresh = gtk4::Button::with_label("Load Models (Admin)");
    btn_refresh.add_css_class("suggested-btn");
    let btn_clear = gtk4::Button::with_label("Clear All for User");
    btn_clear.add_css_class("destructive-btn");
    ctrl.append(&gtk4::Label::new(Some("User:")));
    ctrl.append(&user_entry);
    ctrl.append(&btn_refresh);
    ctrl.append(&btn_clear);
    bar_card.append(&ctrl);
    root.append(&bar_card);

    let list_card = make_card();
    list_card.append(&section_label("Stored Templates"));
    let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    list_box.append(&gtk4::Label::new(Some(
        "Click 'Load Models (Admin)' to query the encrypted database.",
    )));
    list_card.append(&list_box);
    root.append(&list_card);

    let load_models = {
        let ctx = ctx.clone();
        let ue = user_entry.clone();
        let lb = list_box.clone();
        move || {
            let user = Some(ue.text().trim().to_string()).filter(|s| !s.is_empty());
            let helper = ctx.helper.clone();
            let ctx2 = ctx.clone();
            let lb2 = lb.clone();
            let ue2 = ue.clone();
            ctx.set_status("Loading enrolled models...", BannerKind::Info);
            run_bg(
                move || {
                    let raw = helper.call_json(HelperAction::ListModels { user })?;
                    let models: Vec<ListedModel> = serde_json::from_value(raw)?;
                    Ok::<_, anyhow::Error>(models)
                },
                move |res| match res {
                    Ok(models) => {
                        render_models(&ctx2, &lb2, &ue2, &models);
                        ctx2.set_status(
                            &format!("Loaded {} enrolled model(s).", models.len()),
                            BannerKind::Ok,
                        );
                    }
                    Err(e) => ctx2.set_status(&format!("Failed to load models: {e}"), BannerKind::Error),
                },
            );
        }
    };

    let lm1 = load_models.clone();
    btn_refresh.connect_clicked(move |_| lm1());

    let ctx_clr = ctx.clone();
    let ue_clr = user_entry.clone();
    let lb_clr = list_box.clone();
    btn_clear.connect_clicked(move |_| {
        let target_user = ue_clr.text().trim().to_string();
        if target_user.is_empty() {
            return;
        }
        let ctx2 = ctx_clr.clone();
        let lb2 = lb_clr.clone();
        let ue2 = ue_clr.clone();
        let u_disp = target_user.clone();
        confirm_dialog(
            &ctx_clr.window,
            "Clear All Face Models",
            &format!("Permanently remove ALL enrolled face models for user '{u_disp}'? Password fallback remains intact."),
            "Clear All",
            true,
            move || {
                let helper = ctx2.helper.clone();
                let u_call = target_user.clone();
                run_bg(
                    move || helper.call_json(HelperAction::ClearModels { user: Some(u_call) }),
                    move |res| match res {
                        Ok(_) => {
                            render_models(&ctx2, &lb2, &ue2, &[]);
                            ctx2.set_status("All models cleared for user.", BannerKind::Ok);
                        }
                        Err(e) => ctx2.set_status(&format!("Clear failed: {e}"), BannerKind::Error),
                    },
                );
            },
        );
    });

    make_page_scroll(&root)
}

fn render_models(
    ctx: &AppCtx,
    container: &gtk4::Box,
    user_entry: &gtk4::Entry,
    models: &[ListedModel],
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if models.is_empty() {
        let lbl = gtk4::Label::new(Some("No enrolled face models found for this user."));
        lbl.set_halign(gtk4::Align::Start);
        lbl.add_css_class("facelock-subtitle");
        container.append(&lbl);
        return;
    }

    for model in models {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        left.set_hexpand(true);

        let title = gtk4::Label::new(Some(&format!(
            "#{} — {} ({})",
            model.id, model.label, model.user
        )));
        title.set_halign(gtk4::Align::Start);

        let created = Local
            .timestamp_opt(model.created_at as i64, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| model.created_at.to_string());
        let cam = if model.device_id.is_empty() {
            "unbound / legacy"
        } else {
            &model.device_id
        };
        let key = model.key_id.as_deref().unwrap_or("legacy/plaintext");
        let meta = gtk4::Label::new(Some(&format!(
            "Created: {created} | Embedder: {} | Camera: {cam} | Key ID: {key}",
            if model.embedder_model.is_empty() {
                "legacy"
            } else {
                &model.embedder_model
            }
        )));
        meta.set_halign(gtk4::Align::Start);
        meta.set_wrap(true);
        meta.add_css_class("facelock-subtitle");
        left.append(&title);
        left.append(&meta);

        let pill = if model.key_id.is_some() {
            make_pill("SEALED", "pill-ok")
        } else {
            make_pill("LEGACY", "pill-warn")
        };

        let btn_rm = gtk4::Button::with_label("Remove");
        btn_rm.add_css_class("destructive-btn");
        let mid = model.id;
        let mlabel = model.label.clone();
        let muser = model.user.clone();
        let ctx_rm = ctx.clone();
        let cont_rm = container.clone();
        let ue_rm = user_entry.clone();
        btn_rm.connect_clicked(move |_| {
            let ctx2 = ctx_rm.clone();
            let cont2 = cont_rm.clone();
            let ue2 = ue_rm.clone();
            let mu = muser.clone();
            confirm_dialog(
                &ctx_rm.window,
                "Remove Face Model",
                &format!("Remove model #{mid} ({mlabel}) for '{mu}'?"),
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
                                render_models(&ctx2, &cont2, &ue2, &next);
                                ctx2.set_status(&format!("Removed model #{mid}."), BannerKind::Ok);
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
        container.append(&row);
    }
}
