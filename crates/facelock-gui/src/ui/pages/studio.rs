use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use base64::Engine as _;
use gtk4::glib;
use gtk4::prelude::*;

use facelock_core::gui_protocol::{
    EnrollOutcome, HelperAction, PreviewFaceDto, PreviewFramePayload, TestAuthOutcome,
};

use crate::probes;
use crate::ui::widgets::{
    AppCtx, BannerKind, append_row, group_title, icon_button, make_group, run_bg,
};

pub fn build_section(ctx: &AppCtx) -> gtk4::Box {
    let section = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    section.append(&group_title("Camera & Face Unlock"));

    let group = make_group();

    let preview_wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 10);

    // Aspect-adaptive viewport that stays compact & light-themed when idle (no black slab)
    let aspect_frame = gtk4::AspectFrame::builder()
        .xalign(0.5)
        .yalign(0.5)
        .ratio(16.0 / 9.0)
        .obey_child(false)
        .hexpand(true)
        .build();
    aspect_frame.set_height_request(150);

    let preview_frame = gtk4::Overlay::new();
    preview_frame.add_css_class("preview-frame");
    preview_frame.set_overflow(gtk4::Overflow::Hidden);
    preview_frame.set_hexpand(true);
    preview_frame.set_vexpand(true);

    let placeholder = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    placeholder.set_halign(gtk4::Align::Center);
    placeholder.set_valign(gtk4::Align::Center);
    let cam_icon = gtk4::Image::from_icon_name("camera-web-symbolic");
    cam_icon.set_pixel_size(32);
    cam_icon.add_css_class("preview-placeholder");
    let ph_lbl = gtk4::Label::new(Some("Camera is off — click Start Camera to preview"));
    ph_lbl.add_css_class("preview-placeholder");
    placeholder.append(&cam_icon);
    placeholder.append(&ph_lbl);

    let picture = gtk4::Picture::builder()
        .content_fit(gtk4::ContentFit::Contain)
        .can_shrink(true)
        .hexpand(true)
        .vexpand(true)
        .build();
    let draw_area = gtk4::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .build();

    preview_frame.set_child(Some(&picture));
    preview_frame.add_overlay(&draw_area);
    preview_frame.add_overlay(&placeholder);
    aspect_frame.set_child(Some(&preview_frame));
    preview_wrap.append(&aspect_frame);

    // Camera action bar (balanced buttons, never overflows)
    let ctrl_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_start = icon_button("media-playback-start-symbolic", "Start Camera");
    btn_start.add_css_class("suggested-action");
    let btn_stop = icon_button("media-playback-stop-symbolic", "Stop");
    btn_stop.set_sensitive(false);
    let btn_test = icon_button("security-high-symbolic", "Test Unlock");

    let status_lbl = gtk4::Label::new(Some("Idle"));
    status_lbl.set_hexpand(true);
    status_lbl.set_halign(gtk4::Align::End);
    status_lbl.add_css_class("facelock-subtitle");

    ctrl_row.append(&btn_start);
    ctrl_row.append(&btn_stop);
    ctrl_row.append(&btn_test);
    ctrl_row.append(&status_lbl);
    preview_wrap.append(&ctrl_row);

    let sim_bar = gtk4::ProgressBar::builder()
        .show_text(true)
        .text("Click Test Unlock to verify recognition")
        .build();
    preview_wrap.append(&sim_bar);
    append_row(&group, &preview_wrap);

    // Simple Add Face row
    let enroll_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let enroll_info = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    enroll_info.set_hexpand(true);
    let e_title = gtk4::Label::new(Some("Add a New Face"));
    e_title.set_halign(gtk4::Align::Start);
    let e_sub = gtk4::Label::new(Some("Look steadily at the camera while Facelock saves your face"));
    e_sub.set_halign(gtk4::Align::Start);
    e_sub.set_wrap(true);
    e_sub.add_css_class("facelock-subtitle");
    enroll_info.append(&e_title);
    enroll_info.append(&e_sub);

    let label_entry = gtk4::Entry::builder()
        .placeholder_text("Label (optional)")
        .width_chars(14)
        .valign(gtk4::Align::Center)
        .build();
    let btn_enroll = icon_button("list-add-symbolic", "Add Face");
    btn_enroll.add_css_class("suggested-action");

    enroll_row.append(&enroll_info);
    enroll_row.append(&label_entry);
    enroll_row.append(&btn_enroll);
    append_row(&group, &enroll_row);

    section.append(&group);

    let latest_faces: Rc<RefCell<Vec<PreviewFaceDto>>> = Rc::new(RefCell::new(Vec::new()));
    let latest_dims: Rc<Cell<(i32, i32)>> = Rc::new(Cell::new((640, 480)));
    let running: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let in_flight: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    let faces_draw = latest_faces.clone();
    let dims_draw = latest_dims.clone();
    draw_area.set_draw_func(move |_area, cr, w, h| {
        let (img_w, img_h) = dims_draw.get();
        if img_w <= 0 || img_h <= 0 {
            return;
        }
        let scale_x = w as f64 / img_w as f64;
        let scale_y = h as f64 / img_h as f64;
        let scale = scale_x.min(scale_y);
        let offset_x = (w as f64 - img_w as f64 * scale) * 0.5;
        let offset_y = (h as f64 - img_h as f64 * scale) * 0.5;

        for face in faces_draw.borrow().iter() {
            if face.recognized {
                cr.set_source_rgb(0.18, 0.76, 0.49);
            } else {
                cr.set_source_rgb(0.90, 0.65, 0.04);
            }
            cr.set_line_width(2.5);
            let rx = offset_x + face.x * scale;
            let ry = offset_y + face.y * scale;
            let rw = face.width * scale;
            let rh = face.height * scale;
            cr.rectangle(rx, ry, rw, rh);
            let _ = cr.stroke();

            let pct = (face.similarity * 100.0).clamp(0.0, 100.0);
            let label = format!(
                "{} ({pct:.0}%)",
                if face.recognized { "Matched" } else { "Unknown" }
            );
            cr.set_font_size(13.0);
            cr.move_to(rx, (ry - 6.0).max(14.0));
            let _ = cr.show_text(&label);
        }
    });

    let reset_preview_ui = {
        let af = aspect_frame.clone();
        let ph = placeholder.clone();
        let pic = picture.clone();
        let lf = latest_faces.clone();
        let da = draw_area.clone();
        let st = status_lbl.clone();
        let bs = btn_start.clone();
        let bp = btn_stop.clone();
        move || {
            bs.set_sensitive(true);
            bp.set_sensitive(false);
            af.set_height_request(150);
            af.set_ratio(16.0 / 9.0);
            ph.set_visible(true);
            pic.set_paintable(gtk4::gdk::Paintable::NONE);
            lf.borrow_mut().clear();
            da.queue_draw();
            st.set_text("Idle");
        }
    };

    // Start Preview
    let ctx_prev = ctx.clone();
    let r_start = running.clone();
    let inf_start = in_flight.clone();
    let bs_start = btn_start.clone();
    let bp_start = btn_stop.clone();
    let af_start = aspect_frame.clone();
    let pic_start = picture.clone();
    let da_start = draw_area.clone();
    let ph_start = placeholder.clone();
    let lf_start = latest_faces.clone();
    let ld_start = latest_dims.clone();
    let st_start = status_lbl.clone();
    let rst_err = reset_preview_ui.clone();

    btn_start.connect_clicked(move |_| {
        if r_start.get() {
            return;
        }
        r_start.set(true);
        bs_start.set_sensitive(false);
        bp_start.set_sensitive(true);
        st_start.set_text("Starting...");
        ctx_prev.set_status("Starting camera preview...", BannerKind::Info);

        let r_tick = r_start.clone();
        let inf_tick = inf_start.clone();
        let ctx_tick = ctx_prev.clone();
        let af_tick = af_start.clone();
        let pic_tick = pic_start.clone();
        let da_tick = da_start.clone();
        let ph_tick = ph_start.clone();
        let lf_tick = lf_start.clone();
        let ld_tick = ld_start.clone();
        let st_tick = st_start.clone();
        let rst_tick = rst_err.clone();

        glib::timeout_add_local(Duration::from_millis(80), move || {
            if !r_tick.get() {
                return glib::ControlFlow::Break;
            }
            if inf_tick.get() {
                return glib::ControlFlow::Continue;
            }
            inf_tick.set(true);
            let helper = ctx_tick.helper.clone();
            let user = probes::current_username();

            let inf_done = inf_tick.clone();
            let r_done = r_tick.clone();
            let ctx_done = ctx_tick.clone();
            let af_done = af_tick.clone();
            let pic_done = pic_tick.clone();
            let da_done = da_tick.clone();
            let ph_done = ph_tick.clone();
            let lf_done = lf_tick.clone();
            let ld_done = ld_tick.clone();
            let st_done = st_tick.clone();
            let rst_done = rst_tick.clone();

            run_bg(
                move || helper.call::<PreviewFramePayload>(HelperAction::PreviewFrame { user }),
                move |res| {
                    inf_done.set(false);
                    if !r_done.get() {
                        return;
                    }
                    match res {
                        Ok(payload) => {
                            if let Ok(bytes) = base64::engine::general_purpose::STANDARD
                                .decode(&payload.jpeg_base64)
                                && let Ok(tex) =
                                    gtk4::gdk::Texture::from_bytes(&glib::Bytes::from(&bytes))
                            {
                                let w = tex.width();
                                let h = tex.height();
                                if w > 0 && h > 0 {
                                    let ratio = (w as f32 / h as f32).clamp(0.5, 3.0);
                                    af_done.set_ratio(ratio);
                                    af_done.set_height_request((420.0 / ratio).round().clamp(240.0, 460.0) as i32);
                                }
                                ph_done.set_visible(false);
                                ld_done.set((w, h));
                                pic_done.set_paintable(Some(&tex));
                            }
                            let n = payload.faces.len();
                            *lf_done.borrow_mut() = payload.faces;
                            da_done.queue_draw();
                            st_done.set_text(&format!("Live ({n} face{})", if n == 1 { "" } else { "s" }));
                        }
                        Err(e) => {
                            r_done.set(false);
                            rst_done();
                            st_done.set_text("Stopped");
                            ctx_done.set_status(&format!("Preview stopped: {e}"), BannerKind::Error);
                        }
                    }
                },
            );
            glib::ControlFlow::Continue
        });
    });

    // Stop Preview
    let ctx_stop = ctx.clone();
    let r_stop = running.clone();
    let rst_stop = reset_preview_ui.clone();
    btn_stop.connect_clicked(move |_| {
        r_stop.set(false);
        rst_stop();
        let helper = ctx_stop.helper.clone();
        let ctx2 = ctx_stop.clone();
        run_bg(
            move || helper.call_json(HelperAction::ReleaseCamera),
            move |_| ctx2.set_status("Camera stopped.", BannerKind::Ok),
        );
    });

    // Enroll Face
    let ctx_enr = ctx.clone();
    let r_enr = running.clone();
    let le_enr = label_entry.clone();
    let rst_enr = reset_preview_ui.clone();
    btn_enroll.connect_clicked(move |btn| {
        if r_enr.get() {
            r_enr.set(false);
            rst_enr();
        }
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_enr.clone();
        let helper = ctx_enr.helper.clone();
        let user = probes::current_username();
        let label = Some(le_enr.text().trim().to_string()).filter(|s| !s.is_empty());
        let le2 = le_enr.clone();
        ctx_enr.set_status("Look at the camera — capturing your face...", BannerKind::Info);

        run_bg(
            move || {
                helper.call::<EnrollOutcome>(HelperAction::Enroll {
                    user,
                    label,
                    skip_setup_check: false,
                })
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(out) => {
                        le2.set_text("");
                        ctx2.notify_enrolled_changed();
                        ctx2.set_status(&out.output, BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Could not add face: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Test Unlock
    let ctx_tst = ctx.clone();
    let r_tst = running.clone();
    let sb_tst = sim_bar.clone();
    let rst_tst = reset_preview_ui.clone();
    btn_test.connect_clicked(move |btn| {
        if r_tst.get() {
            r_tst.set(false);
            rst_tst();
        }
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_tst.clone();
        let sb2 = sb_tst.clone();
        let helper = ctx_tst.helper.clone();
        let user = probes::current_username();
        ctx_tst.set_status("Testing face recognition...", BannerKind::Info);

        run_bg(
            move || helper.call::<TestAuthOutcome>(HelperAction::TestAuth { user }),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(out) => {
                        let frac = out.similarity.clamp(0.0, 1.0);
                        sb2.set_fraction(frac);
                        let pct = frac * 100.0;
                        let verb = if out.matched { "Matched" } else { "Not matched" };
                        sb2.set_text(Some(&format!("{verb} ({pct:.0}% match score)")));
                        let kind = if out.matched {
                            BannerKind::Ok
                        } else {
                            BannerKind::Info
                        };
                        ctx2.set_status(&out.output, kind);
                    }
                    Err(e) => ctx2.set_status(&format!("Test failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    section
}
