use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gtk4::prelude::*;

use facelock_core::Config;
use facelock_core::gui_protocol::{ConfigPatch, HelperAction};
use facelock_core::paths;

use crate::probes::{self, BackendOption, DetectedCamera};
use crate::ui::pages::{advanced, models, pam_desktop, studio, updates};
use crate::ui::widgets::{
    AppCtx, BannerKind, append_row, group_title, icon_button, labeled_dropdown, make_group,
    make_pill, make_single_screen_scroll, replace_dropdown_items, run_bg, setting_row,
};

const MODEL_KEYS: &[&str] = &["standard", "balanced", "high"];
const ENC_KEYS: &[&str] = &["auto", "keyfile", "tpm", "none"];

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 18);

    // 1. Top Status & Quick Enable Section
    let status_sec = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    status_sec.append(&group_title("Face Unlock"));

    let status_group = make_group();

    let hero_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    let hero_icon = gtk4::Image::from_icon_name("auth-face-symbolic");
    hero_icon.set_pixel_size(36);
    hero_icon.set_valign(gtk4::Align::Center);

    let hero_text = gtk4::Box::new(gtk4::Orientation::Vertical, 3);
    hero_text.set_hexpand(true);
    let hero_title = gtk4::Label::new(Some("Face Unlock"));
    hero_title.set_halign(gtk4::Align::Start);
    hero_title.add_css_class("facelock-title");
    let hero_sub = gtk4::Label::new(None);
    hero_sub.set_halign(gtk4::Align::Start);
    hero_sub.set_wrap(true);
    hero_sub.add_css_class("facelock-subtitle");
    hero_text.append(&hero_title);
    hero_text.append(&hero_sub);

    let initial_enabled = Config::load_from(Path::new(paths::DEFAULT_CONFIG_PATH))
        .map(|c| !c.security.disabled)
        .unwrap_or(true);
    let status_pill = if initial_enabled {
        make_pill("Active", "pill-ok")
    } else {
        make_pill("Paused", "pill-warn")
    };

    let enable_sw = gtk4::Switch::builder()
        .active(initial_enabled)
        .valign(gtk4::Align::Center)
        .tooltip_text("Turn face authentication on or off without removing settings")
        .build();

    let btn_setup = icon_button("preferences-system-symbolic", "Setup Wizard");

    hero_row.append(&hero_icon);
    hero_row.append(&hero_text);
    hero_row.append(&status_pill);
    hero_row.append(&enable_sw);
    append_row(&status_group, &hero_row);

    let action_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let bar_hint = gtk4::Label::new(Some(
        "Pause face unlock anytime with the switch above, or run the quick setup for a new camera.",
    ));
    bar_hint.set_hexpand(true);
    bar_hint.set_halign(gtk4::Align::Start);
    bar_hint.set_wrap(true);
    bar_hint.add_css_class("facelock-subtitle");
    action_bar.append(&bar_hint);
    action_bar.append(&btn_setup);
    append_row(&status_group, &action_bar);

    // Inline Quick Setup Box with auto-detected Camera and Backend dropdowns
    let setup_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    setup_box.set_visible(false);

    let cam_keys: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let backend_opts: Rc<RefCell<Vec<BackendOption>>> = Rc::new(RefCell::new(Vec::new()));

    let cam_dd = labeled_dropdown(&["Automatic (Recommended)"], 0);
    let ep_dd = labeled_dropdown(&["Automatic (Recommended)"], 0);
    let models_dd = labeled_dropdown(
        &[
            "Standard — Fast (~170 MB)",
            "Balanced (~252 MB)",
            "High Accuracy (~266 MB)",
        ],
        0,
    );
    let enc_dd = labeled_dropdown(
        &[
            "Automatic (Recommended)",
            "System Keyfile",
            "TPM 2.0 Chip",
            "Unencrypted",
        ],
        0,
    );
    let systemd_sw = gtk4::Switch::builder().active(true).build();
    let pam_sw = gtk4::Switch::builder().active(false).build();

    setup_box.append(&setting_row(
        "Camera",
        "Auto-detected cameras on your computer",
        &cam_dd,
    ));
    setup_box.append(&setting_row(
        "Recognition Quality",
        "Larger models take slightly more memory",
        &models_dd,
    ));
    setup_box.append(&setting_row(
        "Processing Backend",
        "Auto-detected from installed GPU drivers and ONNX Runtime",
        &ep_dd,
    ));
    setup_box.append(&setting_row(
        "Face Data Protection",
        "Protects stored face templates on disk",
        &enc_dd,
    ));
    setup_box.append(&setting_row(
        "Enable background service",
        "Keeps face recognition fast when unlocking",
        &systemd_sw,
    ));
    setup_box.append(&setting_row(
        "Enable for terminal sudo",
        "You can toggle sudo and other apps below anytime",
        &pam_sw,
    ));

    let setup_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    setup_btns.set_halign(gtk4::Align::End);
    let setup_cancel = gtk4::Button::with_label("Close");
    let setup_exec = gtk4::Button::with_label("Apply Setup");
    setup_exec.add_css_class("suggested-action");
    setup_btns.append(&setup_cancel);
    setup_btns.append(&setup_exec);
    setup_box.append(&setup_btns);
    append_row(&status_group, &setup_box);

    status_sec.append(&status_group);
    root.append(&status_sec);

    let populate_setup_choices = {
        let ck = cam_keys.clone();
        let cd = cam_dd.clone();
        let bo = backend_opts.clone();
        let ed = ep_dd.clone();
        move || {
            let cams: Vec<DetectedCamera> = probes::probe_local_cameras();
            let mut cam_labels = vec!["Automatic (Recommended)".to_string()];
            let mut keys = vec!["auto".to_string()];
            for c in cams {
                cam_labels.push(c.label);
                keys.push(c.path);
            }
            *ck.borrow_mut() = keys;
            replace_dropdown_items(&cd, &cam_labels, 0);

            let backends = probes::probe_available_backends(true);
            let ep_labels: Vec<String> = backends.iter().map(|b| b.label.clone()).collect();
            *bo.borrow_mut() = backends;
            replace_dropdown_items(&ed, &ep_labels, 0);
        }
    };

    populate_hero_summary(&hero_sub);
    populate_setup_choices();

    // State sync helpers
    let suppress_sw = Rc::new(Cell::new(false));
    let sync_disabled_ui = {
        let sw = enable_sw.clone();
        let pill = status_pill.clone();
        let sup = suppress_sw.clone();
        move |disabled: bool| {
            let active = !disabled;
            if sw.is_active() != active {
                sup.set(true);
                sw.set_active(active);
                sup.set(false);
            }
            pill.remove_css_class("pill-ok");
            pill.remove_css_class("pill-warn");
            if active {
                pill.set_text("Active");
                pill.add_css_class("pill-ok");
            } else {
                pill.set_text("Paused");
                pill.add_css_class("pill-warn");
            }
        }
    };

    let sync_dis_sub = sync_disabled_ui.clone();
    ctx.subscribe_disabled(move |disabled| sync_dis_sub(disabled));

    let hs_enr = hero_sub.clone();
    ctx.subscribe_enroll(move || populate_hero_summary(&hs_enr));

    let hs_ref = hero_sub.clone();
    let psc_ref = populate_setup_choices.clone();
    let sync_ref = sync_disabled_ui.clone();
    ctx.subscribe_refresh(move || {
        populate_hero_summary(&hs_ref);
        psc_ref();
        if let Ok(c) = Config::load_from(Path::new(paths::DEFAULT_CONFIG_PATH)) {
            sync_ref(c.security.disabled);
        }
    });

    // Toggle Setup panel (refresh hardware list when opened)
    let sb_ref = setup_box.clone();
    let psc_open = populate_setup_choices.clone();
    btn_setup.connect_clicked(move |_| {
        let will_show = !sb_ref.is_visible();
        if will_show {
            psc_open();
        }
        sb_ref.set_visible(will_show);
    });
    let sb_close = setup_box.clone();
    setup_cancel.connect_clicked(move |_| sb_close.set_visible(false));

    // Toggle Enable/Disable Face Unlock (`security.disabled`) via scoped ConfigPatch
    let ctx_sw = ctx.clone();
    let sync_sw = sync_disabled_ui.clone();
    let sup_clone = suppress_sw.clone();
    enable_sw.connect_state_set(move |_sw, desired_enabled| {
        if sup_clone.get() {
            return gtk4::glib::Propagation::Proceed;
        }
        let helper = ctx_sw.helper.clone();
        let ctx2 = ctx_sw.clone();
        let sync2 = sync_sw.clone();
        run_bg(
            move || {
                helper.call::<facelock_core::gui_protocol::SaveConfigOutcome>(
                    HelperAction::SaveConfigPatch {
                        patch: ConfigPatch {
                            disabled: Some(!desired_enabled),
                            ..Default::default()
                        },
                        restart_if_needed: false,
                    },
                )
            },
            move |res| match res {
                Ok(_) => {
                    ctx2.notify_disabled_changed(!desired_enabled);
                    if desired_enabled {
                        ctx2.set_status("Face unlock enabled.", BannerKind::Ok);
                    } else {
                        ctx2.set_status("Face unlock paused.", BannerKind::Info);
                    }
                }
                Err(e) => {
                    sync2(desired_enabled);
                    ctx2.set_status(&format!("Could not update status: {e}"), BannerKind::Error);
                }
            },
        );
        gtk4::glib::Propagation::Proceed
    });

    // Apply Setup Wizard
    let ctx_setup = ctx.clone();
    let sb_done = setup_box.clone();
    let ck_setup = cam_keys.clone();
    let bo_setup = backend_opts.clone();
    setup_exec.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_setup.clone();
        let sb2 = sb_done.clone();
        let helper = ctx_setup.helper.clone();

        let camera = ck_setup
            .borrow()
            .get(cam_dd.selected() as usize)
            .cloned()
            .filter(|s| !s.is_empty());
        let models = MODEL_KEYS
            .get(models_dd.selected() as usize)
            .unwrap_or(&"standard")
            .to_string();
        let ep = bo_setup
            .borrow()
            .get(ep_dd.selected() as usize)
            .map(|b| b.key.clone())
            .unwrap_or_else(|| "auto".to_string());
        let enc = ENC_KEYS
            .get(enc_dd.selected() as usize)
            .unwrap_or(&"auto")
            .to_string();
        let systemd = Some(systemd_sw.is_active());
        let pam = Some(pam_sw.is_active());

        ctx_setup.set_status("Setting up Facelock (downloading models if needed)...", BannerKind::Info);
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
                })
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => {
                        sb2.set_visible(false);
                        ctx2.notify_pam_changed();
                        ctx2.notify_refresh();
                        ctx2.set_status("Setup finished. Now add your face below.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Setup failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Core everyday sections on one clean screen
    root.append(&studio::build_section(ctx));
    root.append(&models::build_section(ctx));
    root.append(&pam_desktop::build_section(ctx));
    root.append(&updates::build_section(ctx));

    // Power-user tools tucked cleanly in a single collapsed Expander
    root.append(&advanced::build_section(ctx));

    make_single_screen_scroll(&root)
}

fn populate_hero_summary(sub: &gtk4::Label) {
    let user = probes::current_username();
    let ver = probes::probe_capabilities()
        .map(|c| format!("v{}", c.version))
        .unwrap_or_else(|_| "CLI not found".to_string());
    let enroll_txt = match probes::probe_is_enrolled() {
        Ok(e) if e.enrolled => "Face enrolled".to_string(),
        Ok(_) => "No face enrolled yet".to_string(),
        Err(_) => "Status unknown".to_string(),
    };
    sub.set_text(&format!("Signed in as {user}  •  {enroll_txt}  •  {ver}"));
}
