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
    AppCtx, BannerKind, make_card, make_page_scroll, page_header, run_bg, section_label,
    setting_row,
};

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "Live Camera Studio, Enrollment & Test",
        "Inspect real-time detection overlays, enroll new face angles, and calibrate similarity thresholds without consuming rate-limit budget.",
    ));

    // Preview card
    let preview_card = make_card();
    preview_card.append(&section_label("Live Daemon Preview (PreviewDetectFrame)"));

    let preview_ctrl = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let user_entry = gtk4::Entry::builder()
        .text(&probes::current_username())
        .width_chars(16)
        .build();
    let btn_start = gtk4::Button::with_label("Start Live Preview");
    btn_start.add_css_class("suggested-btn");
    let btn_stop = gtk4::Button::with_label("Stop & Release Camera");
    btn_stop.set_sensitive(false);
    let fps_lbl = gtk4::Label::new(Some("Idle"));
    fps_lbl.set_hexpand(true);
    fps_lbl.set_halign(gtk4::Align::End);
    fps_lbl.add_css_class("facelock-subtitle");

    preview_ctrl.append(&gtk4::Label::new(Some("Target user:")));
    preview_ctrl.append(&user_entry);
    preview_ctrl.append(&btn_start);
    preview_ctrl.append(&btn_stop);
    preview_ctrl.append(&fps_lbl);
    preview_card.append(&preview_ctrl);

    let overlay = gtk4::Overlay::new();
    let picture = gtk4::Picture::builder()
        .height_request(360)
        .can_shrink(true)
        .build();
    let draw_area = gtk4::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    overlay.set_child(Some(&picture));
    overlay.add_overlay(&draw_area);
    preview_card.append(&overlay);
    root.append(&preview_card);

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

            let label = format!(
                "{} | sim {:.2} | det {:.2}",
                if face.recognized { "MATCH" } else { "UNKNOWN" },
                face.similarity,
                face.confidence
            );
            cr.set_font_size(13.0);
            cr.move_to(rx, (ry - 6.0).max(14.0));
            let _ = cr.show_text(&label);
        }
    });

    // Enrollment + Calibration Row
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    row.set_homogeneous(true);

    // Guided Enrollment Card
    let enroll_card = make_card();
    enroll_card.append(&section_label("Enroll New Face Model"));
    let label_entry = gtk4::Entry::builder()
        .placeholder_text("e.g. desk, glasses, laptop")
        .build();
    let skip_setup_sw = gtk4::Switch::new();
    enroll_card.append(&setting_row("Model Label", "Optional label (defaults to date)", &label_entry));
    enroll_card.append(&setting_row("Skip Setup Marker Check", "Useful when testing custom dev configs", &skip_setup_sw));
    let btn_enroll = gtk4::Button::with_label("Capture & Enroll Face");
    btn_enroll.add_css_class("suggested-btn");
    let enroll_out = gtk4::Label::new(Some("Look steadily at the IR camera when enrolling."));
    enroll_out.set_halign(gtk4::Align::Start);
    enroll_out.set_wrap(true);
    enroll_out.add_css_class("facelock-subtitle");
    enroll_card.append(&btn_enroll);
    enroll_card.append(&enroll_out);
    row.append(&enroll_card);

    // Calibration / Test Card
    let test_card = make_card();
    test_card.append(&section_label("Recognition Calibration (TestAuthenticate)"));
    let sim_bar = gtk4::ProgressBar::builder()
        .show_text(true)
        .text("No test run yet")
        .build();
    let btn_test = gtk4::Button::with_label("Run Recognition Test");
    let test_out = gtk4::Label::new(Some(
        "TestAuthenticate runs all security checks except SSH/lid aborts and never consumes rate-limit budget.",
    ));
    test_out.set_halign(gtk4::Align::Start);
    test_out.set_wrap(true);
    test_out.add_css_class("facelock-subtitle");
    test_card.append(&sim_bar);
    test_card.append(&btn_test);
    test_card.append(&test_out);
    row.append(&test_card);

    root.append(&row);

    // Wire Preview Loop
    let ctx_prev = ctx.clone();
    let r_start = running.clone();
    let inf_start = in_flight.clone();
    let bs_start = btn_start.clone();
    let bp_start = btn_stop.clone();
    let ue_start = user_entry.clone();
    let pic_start = picture.clone();
    let da_start = draw_area.clone();
    let lf_start = latest_faces.clone();
    let ld_start = latest_dims.clone();
    let fps_start = fps_lbl.clone();

    btn_start.connect_clicked(move |_| {
        if r_start.get() {
            return;
        }
        r_start.set(true);
        bs_start.set_sensitive(false);
        bp_start.set_sensitive(true);
        ctx_prev.set_status("Starting live camera preview...", BannerKind::Info);

        let r_tick = r_start.clone();
        let inf_tick = inf_start.clone();
        let ctx_tick = ctx_prev.clone();
        let ue_tick = ue_start.clone();
        let pic_tick = pic_start.clone();
        let da_tick = da_start.clone();
        let lf_tick = lf_start.clone();
        let ld_tick = ld_start.clone();
        let fps_tick = fps_start.clone();
        let bs_err = bs_start.clone();
        let bp_err = bp_start.clone();

        glib::timeout_add_local(Duration::from_millis(80), move || {
            if !r_tick.get() {
                return glib::ControlFlow::Break;
            }
            if inf_tick.get() {
                return glib::ControlFlow::Continue;
            }
            inf_tick.set(true);
            let helper = ctx_tick.helper.clone();
            let user = ue_tick.text().to_string();

            let inf_done = inf_tick.clone();
            let r_done = r_tick.clone();
            let ctx_done = ctx_tick.clone();
            let pic_done = pic_tick.clone();
            let da_done = da_tick.clone();
            let lf_done = lf_tick.clone();
            let ld_done = ld_tick.clone();
            let fps_done = fps_tick.clone();
            let bs_done = bs_err.clone();
            let bp_done = bp_err.clone();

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
                                ld_done.set((tex.width(), tex.height()));
                                pic_done.set_paintable(Some(&tex));
                            }
                            let n = payload.faces.len();
                            *lf_done.borrow_mut() = payload.faces;
                            da_done.queue_draw();
                            fps_done.set_text(&format!("Streaming ({n} face(s))"));
                        }
                        Err(e) => {
                            r_done.set(false);
                            bs_done.set_sensitive(true);
                            bp_done.set_sensitive(false);
                            fps_done.set_text("Stopped");
                            ctx_done.set_status(&format!("Preview stopped: {e}"), BannerKind::Error);
                        }
                    }
                },
            );
            glib::ControlFlow::Continue
        });
    });

    let ctx_stop = ctx.clone();
    let r_stop = running.clone();
    let bs_stop = btn_start.clone();
    let bp_stop = btn_stop.clone();
    let fps_stop = fps_lbl.clone();
    btn_stop.connect_clicked(move |_| {
        r_stop.set(false);
        bs_stop.set_sensitive(true);
        bp_stop.set_sensitive(false);
        fps_stop.set_text("Idle");
        let helper = ctx_stop.helper.clone();
        let ctx2 = ctx_stop.clone();
        run_bg(
            move || helper.call_json(HelperAction::ReleaseCamera),
            move |_| ctx2.set_status("Camera released.", BannerKind::Ok),
        );
    });

    // Wire Enroll (stops preview first if running)
    let ctx_enr = ctx.clone();
    let r_enr = running.clone();
    let ue_enr = user_entry.clone();
    let le_enr = label_entry.clone();
    let ss_enr = skip_setup_sw.clone();
    let eo_enr = enroll_out.clone();
    let bs_enr = btn_start.clone();
    let bp_enr = btn_stop.clone();
    btn_enroll.connect_clicked(move |btn| {
        if r_enr.get() {
            r_enr.set(false);
            bs_enr.set_sensitive(true);
            bp_enr.set_sensitive(false);
        }
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_enr.clone();
        let eo2 = eo_enr.clone();
        let helper = ctx_enr.helper.clone();
        let user = ue_enr.text().to_string();
        let label = Some(le_enr.text().trim().to_string()).filter(|s| !s.is_empty());
        let skip_setup_check = ss_enr.is_active();
        ctx_enr.set_status("Capturing face frames for enrollment...", BannerKind::Info);

        run_bg(
            move || {
                helper.call::<EnrollOutcome>(HelperAction::Enroll {
                    user,
                    label,
                    skip_setup_check,
                })
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(out) => {
                        eo2.set_text(&out.output);
                        ctx2.set_status(&out.output, BannerKind::Ok);
                    }
                    Err(e) => {
                        eo2.set_text(&format!("Error: {e}"));
                        ctx2.set_status(&format!("Enrollment failed: {e}"), BannerKind::Error);
                    }
                }
            },
        );
    });

    // Wire TestAuthenticate
    let ctx_tst = ctx.clone();
    let r_tst = running.clone();
    let ue_tst = user_entry.clone();
    let sb_tst = sim_bar.clone();
    let to_tst = test_out.clone();
    let bs_tst = btn_start.clone();
    let bp_tst = btn_stop.clone();
    btn_test.connect_clicked(move |btn| {
        if r_tst.get() {
            r_tst.set(false);
            bs_tst.set_sensitive(true);
            bp_tst.set_sensitive(false);
        }
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_tst.clone();
        let sb2 = sb_tst.clone();
        let to2 = to_tst.clone();
        let helper = ctx_tst.helper.clone();
        let user = ue_tst.text().to_string();
        ctx_tst.set_status("Running recognition test...", BannerKind::Info);

        run_bg(
            move || helper.call::<TestAuthOutcome>(HelperAction::TestAuth { user }),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(out) => {
                        let frac = out.similarity.clamp(0.0, 1.0);
                        sb2.set_fraction(frac);
                        sb2.set_text(Some(&format!("Similarity: {:.3}", out.similarity)));
                        to2.set_text(&out.output);
                        let kind = if out.matched {
                            BannerKind::Ok
                        } else {
                            BannerKind::Info
                        };
                        ctx2.set_status(&out.output, kind);
                    }
                    Err(e) => {
                        to2.set_text(&format!("Error: {e}"));
                        ctx2.set_status(&format!("Test failed: {e}"), BannerKind::Error);
                    }
                }
            },
        );
    });

    make_page_scroll(&root)
}
