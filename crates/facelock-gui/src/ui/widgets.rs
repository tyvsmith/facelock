use std::cell::RefCell;
use std::rc::Rc;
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
    pub lock_admin_btn: gtk4::Button,
    refresh_listeners: Rc<RefCell<Vec<Box<dyn Fn()>>>>,
    enroll_listeners: Rc<RefCell<Vec<Box<dyn Fn()>>>>,
    pam_listeners: Rc<RefCell<Vec<Box<dyn Fn()>>>>,
    disabled_listeners: Rc<RefCell<Vec<Box<dyn Fn(bool)>>>>,
}

impl AppCtx {
    pub fn new(
        helper: HelperClient,
        window: gtk4::ApplicationWindow,
        banner_box: gtk4::Box,
        banner_label: gtk4::Label,
        lock_admin_btn: gtk4::Button,
    ) -> Self {
        Self {
            helper,
            window,
            banner_box,
            banner_label,
            lock_admin_btn,
            refresh_listeners: Rc::new(RefCell::new(Vec::new())),
            enroll_listeners: Rc::new(RefCell::new(Vec::new())),
            pam_listeners: Rc::new(RefCell::new(Vec::new())),
            disabled_listeners: Rc::new(RefCell::new(Vec::new())),
        }
    }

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
        self.lock_admin_btn.set_visible(self.helper.is_connected());
    }

    pub fn subscribe_refresh(&self, f: impl Fn() + 'static) {
        self.refresh_listeners.borrow_mut().push(Box::new(f));
    }

    pub fn subscribe_enroll(&self, f: impl Fn() + 'static) {
        self.enroll_listeners.borrow_mut().push(Box::new(f));
    }

    pub fn subscribe_pam(&self, f: impl Fn() + 'static) {
        self.pam_listeners.borrow_mut().push(Box::new(f));
    }

    pub fn subscribe_disabled(&self, f: impl Fn(bool) + 'static) {
        self.disabled_listeners.borrow_mut().push(Box::new(f));
    }

    pub fn notify_refresh(&self) {
        for cb in self.refresh_listeners.borrow().iter() {
            cb();
        }
    }

    pub fn notify_enrolled_changed(&self) {
        for cb in self.enroll_listeners.borrow().iter() {
            cb();
        }
    }

    pub fn notify_pam_changed(&self) {
        for cb in self.pam_listeners.borrow().iter() {
            cb();
        }
    }

    pub fn notify_disabled_changed(&self, disabled: bool) {
        for cb in self.disabled_listeners.borrow().iter() {
            cb(disabled);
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

/// Responsive single-column scroll wrapper that fills cleanly without horizontal overflow.
pub fn make_single_screen_scroll(inner: &impl IsA<gtk4::Widget>) -> gtk4::ScrolledWindow {
    let sw = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .build();

    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    outer.add_css_class("facelock-main-column");
    outer.set_hexpand(true);
    outer.set_halign(gtk4::Align::Fill);
    outer.set_margin_top(18);
    outer.set_margin_bottom(28);
    outer.set_margin_start(22);
    outer.set_margin_end(22);
    outer.append(inner);

    sw.set_child(Some(&outer));
    sw
}

pub fn group_title(text: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    lbl.set_halign(gtk4::Align::Start);
    lbl.add_css_class("facelock-group-title");
    lbl
}

pub fn make_group() -> gtk4::Box {
    let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    bx.add_css_class("boxed-list");
    bx
}

pub fn append_row(group: &gtk4::Box, child: &impl IsA<gtk4::Widget>) {
    let has_prev = group.first_child().is_some();
    let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    wrap.add_css_class("boxed-row");
    if has_prev {
        wrap.add_css_class("boxed-row-sep");
    }
    wrap.append(child);
    group.append(&wrap);
}

pub fn icon_button(icon_name: &str, label: &str) -> gtk4::Button {
    let btn = gtk4::Button::new();
    let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    bx.set_halign(gtk4::Align::Center);
    let icon = gtk4::Image::from_icon_name(icon_name);
    let lbl = gtk4::Label::new(Some(label));
    bx.append(&icon);
    bx.append(&lbl);
    btn.set_child(Some(&bx));
    btn.set_valign(gtk4::Align::Center);
    btn
}

pub fn labeled_dropdown(labels: &[&str], selected: u32) -> gtk4::DropDown {
    let dd = gtk4::DropDown::from_strings(labels);
    if !labels.is_empty() {
        dd.set_selected(selected.min((labels.len() - 1) as u32));
    }
    dd.set_valign(gtk4::Align::Center);
    dd.set_hexpand(false);
    dd
}

pub fn replace_dropdown_items(dd: &gtk4::DropDown, labels: &[String], selected: u32) {
    let str_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk4::StringList::new(&str_refs);
    dd.set_model(Some(&model));
    if !labels.is_empty() {
        dd.set_selected(selected.min((labels.len() - 1) as u32));
    }
}

pub fn make_pill(text: &str, css_class: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    lbl.add_css_class("pill");
    lbl.add_css_class(css_class);
    lbl.set_valign(gtk4::Align::Center);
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
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);

    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    left.set_hexpand(true);
    left.set_valign(gtk4::Align::Center);
    let t = gtk4::Label::new(Some(title));
    t.set_halign(gtk4::Align::Start);
    t.set_wrap(true);
    left.append(&t);
    if !subtitle.is_empty() {
        let s = gtk4::Label::new(Some(subtitle));
        s.set_halign(gtk4::Align::Start);
        s.set_wrap(true);
        s.add_css_class("facelock-subtitle");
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
        .default_width(420)
        .resizable(false)
        .build();

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 16);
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
        proceed.add_css_class("destructive-action");
    } else {
        proceed.add_css_class("suggested-action");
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
