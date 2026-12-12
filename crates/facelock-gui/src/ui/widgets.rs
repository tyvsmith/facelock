use std::cell::RefCell;
use std::sync::mpsc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;

use crate::helper_client::HelperClient;

#[derive(Clone)]
pub struct AppCtx {
    pub helper: HelperClient,
    pub window: gtk4::ApplicationWindow,
    pub banner_box: gtk4::Box,
    pub banner_label: gtk4::Label,
    pub admin_badge: gtk4::Label,
}

impl AppCtx {
    pub fn set_status(&self, msg: &str, kind: BannerKind) {
        self.banner_box.remove_css_class("banner-info");
        self.banner_box.remove_css_class("banner-err");
        self.banner_box.remove_css_class("banner-ok");
        match kind {
            BannerKind::Info => self.banner_box.add_css_class("banner-info"),
            BannerKind::Error => self.banner_box.add_css_class("banner-err"),
            BannerKind::Ok => self.banner_box.add_css_class("banner-ok"),
        }
        self.banner_label.set_text(msg);
        self.banner_box.set_visible(true);
        self.refresh_admin_badge();
    }

    pub fn clear_status(&self) {
        self.banner_box.set_visible(false);
    }

    pub fn refresh_admin_badge(&self) {
        self.admin_badge.remove_css_class("pill-ok");
        self.admin_badge.remove_css_class("pill-warn");
        if self.helper.is_connected() {
            self.admin_badge.set_text("Admin Session: Active");
            self.admin_badge.add_css_class("pill-ok");
        } else {
            self.admin_badge.set_text("Admin Session: Locked");
            self.admin_badge.add_css_class("pill-warn");
        }
    }
}

#[derive(Clone, Copy)]
pub enum BannerKind {
    Info,
    Ok,
    Error,
}

/// Run `work` on a background OS thread and deliver its result to `on_done` on the GTK main loop.
pub fn run_bg<T, F, C>(work: F, on_done: C)
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    C: FnOnce(T) + 'static,
{
    let (tx, rx) = mpsc::channel::<T>();
    std::thread::spawn(move || {
        let res = work();
        let _ = tx.send(res);
    });

    let mut callback = Some(on_done);
    glib::timeout_add_local(Duration::from_millis(25), move || match rx.try_recv() {
        Ok(value) => {
            if let Some(cb) = callback.take() {
                cb(value);
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
    });
}

pub fn make_card() -> gtk4::Box {
    let b = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    b.add_css_class("facelock-card");
    b
}

pub fn make_page_scroll(inner: &impl IsA<gtk4::Widget>) -> gtk4::ScrolledWindow {
    let sw = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .build();
    let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 16);
    wrap.set_margin_top(20);
    wrap.set_margin_bottom(24);
    wrap.set_margin_start(24);
    wrap.set_margin_end(24);
    wrap.append(inner);
    sw.set_child(Some(&wrap));
    sw
}

pub fn page_header(title: &str, subtitle: &str) -> gtk4::Box {
    let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let t = gtk4::Label::new(Some(title));
    t.set_halign(gtk4::Align::Start);
    t.add_css_class("facelock-title");
    let s = gtk4::Label::new(Some(subtitle));
    s.set_halign(gtk4::Align::Start);
    s.set_wrap(true);
    s.add_css_class("facelock-subtitle");
    bx.append(&t);
    bx.append(&s);
    bx
}

pub fn section_label(text: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    lbl.set_halign(gtk4::Align::Start);
    lbl.add_css_class("facelock-section-title");
    lbl
}

pub fn make_pill(text: &str, css_class: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    lbl.add_css_class("pill");
    lbl.add_css_class(css_class);
    lbl
}

pub fn kv_row(key: &str, value: &str) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let k = gtk4::Label::new(Some(key));
    k.set_halign(gtk4::Align::Start);
    k.set_hexpand(true);
    k.add_css_class("facelock-subtitle");
    let v = gtk4::Label::new(Some(value));
    v.set_halign(gtk4::Align::End);
    v.set_selectable(true);
    v.set_wrap(true);
    row.append(&k);
    row.append(&v);
    row
}

pub fn setting_row(title: &str, subtitle: &str, control: &impl IsA<gtk4::Widget>) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
    row.set_margin_top(4);
    row.set_margin_bottom(4);

    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    left.set_hexpand(true);
    let t = gtk4::Label::new(Some(title));
    t.set_halign(gtk4::Align::Start);
    let s = gtk4::Label::new(Some(subtitle));
    s.set_halign(gtk4::Align::Start);
    s.set_wrap(true);
    s.add_css_class("facelock-subtitle");
    left.append(&t);
    if !subtitle.is_empty() {
        left.append(&s);
    }

    control.set_valign(gtk4::Align::Center);
    row.append(&left);
    row.append(control);
    row
}

pub fn confirm_dialog(
    parent: &gtk4::ApplicationWindow,
    title: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_confirm: impl FnOnce() + 'static,
) {
    let dialog = gtk4::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(title)
        .default_width(440)
        .resizable(false)
        .build();

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    vbox.set_margin_top(20);
    vbox.set_margin_bottom(20);
    vbox.set_margin_start(20);
    vbox.set_margin_end(20);

    let msg = gtk4::Label::new(Some(body));
    msg.set_wrap(true);
    msg.set_halign(gtk4::Align::Start);
    vbox.append(&msg);

    let btn_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    btn_row.set_halign(gtk4::Align::End);

    let cancel = gtk4::Button::with_label("Cancel");
    let proceed = gtk4::Button::with_label(confirm_label);
    if destructive {
        proceed.add_css_class("destructive-btn");
    } else {
        proceed.add_css_class("suggested-btn");
    }

    let dlg_cancel = dialog.clone();
    cancel.connect_clicked(move |_| dlg_cancel.close());

    let cb = RefCell::new(Some(on_confirm));
    let dlg_ok = dialog.clone();
    proceed.connect_clicked(move |_| {
        dlg_ok.close();
        if let Some(f) = cb.borrow_mut().take() {
            f();
        }
    });

    btn_row.append(&cancel);
    btn_row.append(&proceed);
    vbox.append(&btn_row);
    dialog.set_child(Some(&vbox));
    dialog.present();
}
