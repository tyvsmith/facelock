use gtk4::prelude::*;

use crate::helper_client::HelperClient;
use crate::ui::pages;
use crate::ui::widgets::{AppCtx, BannerKind, icon_button};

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
        .title("Facelock")
        .default_width(860)
        .default_height(840)
        .build();

    let header = gtk4::HeaderBar::new();
    let title_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let app_icon = gtk4::Image::from_icon_name("auth-face-symbolic");
    let title_lbl = gtk4::Label::new(Some("Facelock"));
    title_lbl.add_css_class("facelock-section-title");
    title_box.append(&app_icon);
    title_box.append(&title_lbl);
    header.set_title_widget(Some(&title_box));

    let refresh_btn = gtk4::Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.set_tooltip_text(Some("Refresh status"));
    refresh_btn.add_css_class("flat");
    refresh_btn.add_css_class("header-compact");

    let lock_admin_btn = icon_button("system-lock-screen-symbolic", "Lock Admin");
    lock_admin_btn.set_tooltip_text(Some("Close elevated administrator session"));
    lock_admin_btn.add_css_class("header-compact");
    lock_admin_btn.set_visible(false);

    header.pack_start(&refresh_btn);
    header.pack_end(&lock_admin_btn);
    window.set_titlebar(Some(&header));

    let banner_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    banner_box.add_css_class("banner-info");
    banner_box.set_visible(false);
    let banner_label = gtk4::Label::new(None);
    banner_label.set_halign(gtk4::Align::Start);
    banner_label.set_hexpand(true);
    banner_label.set_wrap(true);
    let banner_close = gtk4::Button::with_label("Close");
    banner_close.add_css_class("flat");
    banner_box.append(&banner_label);
    banner_box.append(&banner_close);

    let ctx = AppCtx::new(
        HelperClient::new(),
        window.clone(),
        banner_box.clone(),
        banner_label.clone(),
        lock_admin_btn.clone(),
    );

    let ctx_dismiss = ctx.clone();
    banner_close.connect_clicked(move |_| ctx_dismiss.clear_status());

    let ctx_ref = ctx.clone();
    refresh_btn.connect_clicked(move |_| {
        ctx_ref.notify_refresh();
        ctx_ref.set_status("Status refreshed.", BannerKind::Ok);
    });

    let ctx_lock = ctx.clone();
    lock_admin_btn.connect_clicked(move |_| {
        ctx_lock.helper.disconnect();
        ctx_lock.refresh_admin_badge();
        ctx_lock.set_status("Administrator session locked.", BannerKind::Info);
    });

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    outer.append(&banner_box);
    outer.append(&pages::home::build(&ctx));

    window.set_child(Some(&outer));

    let helper_close = ctx.helper.clone();
    window.connect_close_request(move |_| {
        helper_close.disconnect();
        gtk4::glib::Propagation::Proceed
    });

    window.present();
}
