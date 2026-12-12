use gtk4::prelude::*;

use crate::helper_client::HelperClient;
use crate::ui::pages;
use crate::ui::widgets::{AppCtx, BannerKind, make_pill};

pub fn build_window(app: &gtk4::Application) {
    let provider = gtk4::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let window = gtk4::ApplicationWindow::builder()
        .application(app)
        .title("Facelock Control Center")
        .default_width(1120)
        .default_height(740)
        .build();

    let header = gtk4::HeaderBar::new();
    let title_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let title_lbl = gtk4::Label::new(Some("Facelock"));
    title_lbl.add_css_class("facelock-section-title");
    title_box.append(&title_lbl);
    header.set_title_widget(Some(&title_box));

    let admin_badge = make_pill("Admin Session: Locked", "pill-warn");
    let btn_lock_admin = gtk4::Button::with_label("Lock Admin Session");
    header.pack_end(&btn_lock_admin);
    header.pack_end(&admin_badge);
    window.set_titlebar(Some(&header));

    let banner_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    banner_box.add_css_class("banner-info");
    banner_box.set_visible(false);
    let banner_label = gtk4::Label::new(None);
    banner_label.set_halign(gtk4::Align::Start);
    banner_label.set_hexpand(true);
    banner_label.set_wrap(true);
    let banner_close = gtk4::Button::with_label("Dismiss");
    banner_box.append(&banner_label);
    banner_box.append(&banner_close);

    let ctx = AppCtx {
        helper: HelperClient::new(),
        window: window.clone(),
        banner_box: banner_box.clone(),
        banner_label: banner_label.clone(),
        admin_badge: admin_badge.clone(),
    };

    let ctx_dismiss = ctx.clone();
    banner_close.connect_clicked(move |_| ctx_dismiss.clear_status());

    let ctx_lock = ctx.clone();
    btn_lock_admin.connect_clicked(move |_| {
        ctx_lock.helper.disconnect();
        ctx_lock.refresh_admin_badge();
        ctx_lock.set_status("Administrator session closed.", BannerKind::Info);
    });

    let stack = gtk4::Stack::builder()
        .hexpand(true)
        .vexpand(true)
        .transition_type(gtk4::StackTransitionType::Crossfade)
        .build();

    stack.add_titled(&pages::dashboard::build(&ctx), Some("dashboard"), "Overview");
    stack.add_titled(&pages::studio::build(&ctx), Some("studio"), "Camera & Enroll");
    stack.add_titled(&pages::models::build(&ctx), Some("models"), "Enrolled Faces");
    stack.add_titled(
        &pages::camera_quirks::build(&ctx),
        Some("cameras"),
        "Hardware & Quirks",
    );
    stack.add_titled(
        &pages::security_config::build(&ctx),
        Some("security"),
        "Security & Config",
    );
    stack.add_titled(
        &pages::pam_desktop::build(&ctx),
        Some("pam"),
        "PAM & Lock Screen",
    );
    stack.add_titled(
        &pages::tpm_audit::build(&ctx),
        Some("tpm"),
        "TPM, Audit & Purge",
    );
    stack.add_titled(&pages::updates::build(&ctx), Some("updates"), "Updates");

    let sidebar = gtk4::StackSidebar::builder()
        .stack(&stack)
        .width_request(210)
        .build();
    sidebar.add_css_class("facelock-sidebar");

    let body = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    body.set_vexpand(true);
    body.append(&sidebar);
    body.append(&stack);

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    outer.append(&banner_box);
    outer.append(&body);

    window.set_child(Some(&outer));

    let helper_close = ctx.helper.clone();
    window.connect_close_request(move |_| {
        helper_close.disconnect();
        gtk4::glib::Propagation::Proceed
    });

    window.present();
}
