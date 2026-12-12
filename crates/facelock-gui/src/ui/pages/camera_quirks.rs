use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use serde::Deserialize;

use facelock_core::gui_protocol::{
    ConfigSnapshot, HelperAction, QuirkFileEntry, SaveConfigOutcome,
};

use crate::ui::widgets::{
    AppCtx, BannerKind, make_card, make_page_scroll, make_pill, page_header, run_bg,
    section_label, setting_row,
};

#[derive(Debug, Clone, Deserialize)]
struct DeviceRow {
    path: String,
    name: String,
    driver: String,
    is_ir: bool,
    #[serde(default)]
    formats: Vec<FormatRow>,
    #[serde(default)]
    modalias: Option<String>,
    #[serde(default)]
    node_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct FormatRow {
    fourcc: String,
    #[serde(default)]
    sizes: Vec<(u32, u32)>,
}

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "Cameras & Hardware Quirks",
        "Inspect V4L2 capture nodes, tune capture timings/rotation, and generate local quirks for IPU6/IPU7/CAMSS/Y16 cameras.",
    ));

    // Devices card
    let dev_card = make_card();
    let dev_hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    dev_hdr.append(&section_label("Detected V4L2 Devices"));
    let btn_scan = gtk4::Button::with_label("Scan Cameras & Quirks (Admin)");
    btn_scan.add_css_class("suggested-btn");
    btn_scan.set_halign(gtk4::Align::End);
    btn_scan.set_hexpand(true);
    dev_hdr.append(&btn_scan);
    dev_card.append(&dev_hdr);
    let dev_list = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    dev_list.append(&gtk4::Label::new(Some(
        "Click 'Scan Cameras & Quirks (Admin)' to enumerate V4L2 cameras, pixel formats, and platform identities.",
    )));
    dev_card.append(&dev_list);
    root.append(&dev_card);

    // [device] settings card
    let cfg_card = make_card();
    cfg_card.append(&section_label("[device] Capture Settings"));
    let path_entry = gtk4::Entry::builder().placeholder_text("auto-detect if blank").build();
    let rot_dd = gtk4::DropDown::from_strings(&["0", "90", "180", "270"]);
    let max_h_spin = gtk4::SpinButton::with_range(120.0, 2160.0, 10.0);
    max_h_spin.set_value(480.0);
    let warmup_spin = gtk4::SpinButton::with_range(0.0, 30.0, 1.0);
    warmup_spin.set_value(2.0);
    let dark_thresh = gtk4::SpinButton::with_range(0.0, 1.0, 0.05);
    dark_thresh.set_value(0.6);
    let dark_val = gtk4::SpinButton::with_range(0.0, 255.0, 1.0);
    dark_val.set_value(10.0);
    let keep_fmt_sw = gtk4::Switch::new();
    let ir_emit_sw = gtk4::Switch::new();
    let ir_led_entry = gtk4::Entry::builder()
        .placeholder_text("/sys/class/leds/ir:flash (optional)")
        .build();
    let rel_fail_spin = gtk4::SpinButton::with_range(0.0, 60.0, 1.0);
    rel_fail_spin.set_value(3.0);
    let rel_ok_spin = gtk4::SpinButton::with_range(0.0, 60.0, 1.0);
    rel_ok_spin.set_value(0.0);

    cfg_card.append(&setting_row("Camera Path", "Leave empty for automatic IR-preferred detection", &path_entry));
    cfg_card.append(&setting_row("Rotation (degrees)", "0, 90, 180, or 270", &rot_dd));
    cfg_card.append(&setting_row("Max Frame Height (px)", "Frames taller than this are downscaled", &max_h_spin));
    cfg_card.append(&setting_row("Warmup Frames", "Frames discarded after open for exposure stabilization", &warmup_spin));
    cfg_card.append(&setting_row("Dark Frame Fraction", "Fraction of dark pixels to skip frame", &dark_thresh));
    cfg_card.append(&setting_row("Dark Pixel Cutoff", "0-255 brightness threshold", &dark_val));
    cfg_card.append(&setting_row("Keep Existing Format", "Required for pre-configured media-controller pipelines (IPU6/CAMSS)", &keep_fmt_sw));
    cfg_card.append(&setting_row("UVC IR Emitter Control", "Explicitly toggle UVC XU IR LED", &ir_emit_sw));
    cfg_card.append(&setting_row("Sysfs IR LED Device", "Optional /sys/class/leds/<name>", &ir_led_entry));
    cfg_card.append(&setting_row("Hold After Failed Auth (s)", "Skip reopen on retry (0 disables)", &rel_fail_spin));
    cfg_card.append(&setting_row("Hold After Success (s)", "Usually 0 so IR LED turns off immediately", &rel_ok_spin));

    let btn_save_dev = gtk4::Button::with_label("Save [device] Settings");
    btn_save_dev.add_css_class("suggested-btn");
    btn_save_dev.set_halign(gtk4::Align::End);
    cfg_card.append(&btn_save_dev);
    root.append(&cfg_card);

    // Quirks Editor Card
    let q_card = make_card();
    q_card.append(&section_label("Hardware Quirks (/etc/facelock/quirks.d/*.toml)"));
    let q_file_entry = gtk4::Entry::builder().text("99-local.toml").build();
    q_card.append(&setting_row("Quirk Filename", "Confined to /etc/facelock/quirks.d/ (00-defaults.toml is read-only)", &q_file_entry));

    let q_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    q_buf.set_text(
        "# Example local quirk (use 'Use in Quirk Builder' above to prefill)\n\
         [[quirk]]\n\
         # vendor_id = \"046d\"\n\
         # product_id = \"085e\"\n\
         # modalias = \"auxiliary:intel_ipu6.isys\"\n\
         # node_name = \"Intel IPU6 ISYS Capture 0\"\n\
         force_ir = true\n\
         format_preference = \"GREY\"\n\
         warmup_frames = 4\n\
         # y16_bit_depth = 10\n",
    );
    let q_tv = gtk4::TextView::builder()
        .buffer(&q_buf)
        .monospace(true)
        .height_request(180)
        .build();
    let q_sw = gtk4::ScrolledWindow::builder()
        .child(&q_tv)
        .height_request(180)
        .build();
    q_card.append(&q_sw);

    let q_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    q_btns.set_halign(gtk4::Align::End);
    let btn_del_quirk = gtk4::Button::with_label("Delete Quirk File");
    btn_del_quirk.add_css_class("destructive-btn");
    let btn_save_quirk = gtk4::Button::with_label("Save Quirk File");
    btn_save_quirk.add_css_class("suggested-btn");
    q_btns.append(&btn_del_quirk);
    q_btns.append(&btn_save_quirk);
    q_card.append(&q_btns);

    let q_existing = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    q_card.append(&q_existing);
    root.append(&q_card);

    let snapshot_cache: Rc<RefCell<Option<ConfigSnapshot>>> = Rc::new(RefCell::new(None));

    // Scan button
    let ctx_sc = ctx.clone();
    let dl_sc = dev_list.clone();
    let qe_sc = q_existing.clone();
    let snap_sc = snapshot_cache.clone();
    let pe_sc = path_entry.clone();
    let rd_sc = rot_dd.clone();
    let mh_sc = max_h_spin.clone();
    let wm_sc = warmup_spin.clone();
    let dt_sc = dark_thresh.clone();
    let dv_sc = dark_val.clone();
    let kf_sc = keep_fmt_sw.clone();
    let ie_sc = ir_emit_sw.clone();
    let il_sc = ir_led_entry.clone();
    let rf_sc = rel_fail_spin.clone();
    let ro_sc = rel_ok_spin.clone();
    let qf_sc = q_file_entry.clone();
    let qb_sc = q_buf.clone();

    btn_scan.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sc.clone();
        let dl2 = dl_sc.clone();
        let qe2 = qe_sc.clone();
        let snap2 = snap_sc.clone();
        let pe2 = pe_sc.clone();
        let rd2 = rd_sc.clone();
        let mh2 = mh_sc.clone();
        let wm2 = wm_sc.clone();
        let dt2 = dt_sc.clone();
        let dv2 = dv_sc.clone();
        let kf2 = kf_sc.clone();
        let ie2 = ie_sc.clone();
        let il2 = il_sc.clone();
        let rf2 = rf_sc.clone();
        let ro2 = ro_sc.clone();
        let qf2 = qf_sc.clone();
        let qb2 = qb_sc.clone();

        let helper = ctx_sc.helper.clone();
        ctx_sc.set_status("Enumerating V4L2 devices, config, and quirks...", BannerKind::Info);
        run_bg(
            move || {
                let devs_val = helper.call_json(HelperAction::ListDevices)?;
                let devs: Vec<DeviceRow> = serde_json::from_value(devs_val)?;
                let cfg: ConfigSnapshot = helper.call(HelperAction::GetConfig)?;
                let quirks: Vec<QuirkFileEntry> = helper.call(HelperAction::ListQuirks)?;
                Ok::<_, anyhow::Error>((devs, cfg, quirks))
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok((devs, cfg, quirks)) => {
                        let d = &cfg.parsed.device;
                        pe2.set_text(d.path.as_deref().unwrap_or(""));
                        rd2.set_selected(match d.rotation {
                            90 => 1,
                            180 => 2,
                            270 => 3,
                            _ => 0,
                        });
                        mh2.set_value(d.max_height as f64);
                        wm2.set_value(d.warmup_frames as f64);
                        dt2.set_value(d.dark_threshold as f64);
                        dv2.set_value(d.dark_pixel_value as f64);
                        kf2.set_active(d.keep_format);
                        ie2.set_active(d.ir_emitter);
                        il2.set_text(d.ir_led.as_deref().unwrap_or(""));
                        rf2.set_value(d.camera_release_secs as f64);
                        ro2.set_value(d.camera_release_after_success_secs as f64);
                        *snap2.borrow_mut() = Some(cfg);

                        render_devices(&dl2, &devs, &pe2, &qf2, &qb2);
                        render_quirks(&qe2, &quirks, &qf2, &qb2);
                        ctx2.set_status(
                            &format!("Found {} camera node(s) and {} quirk file(s).", devs.len(), quirks.len()),
                            BannerKind::Ok,
                        );
                    }
                    Err(e) => ctx2.set_status(&format!("Scan failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Save [device]
    let ctx_sd = ctx.clone();
    let snap_sd = snapshot_cache.clone();
    btn_save_dev.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sd.clone();
        let helper = ctx_sd.helper.clone();
        let path_val = Some(path_entry.text().trim().to_string()).filter(|s| !s.is_empty());
        let rot = match rot_dd.selected() {
            1 => 90,
            2 => 180,
            3 => 270,
            _ => 0,
        };
        let mh = max_h_spin.value() as u32;
        let wm = warmup_spin.value() as u32;
        let dt = dark_thresh.value() as f32;
        let dv = dark_val.value() as u8;
        let kf = keep_fmt_sw.is_active();
        let ie = ir_emit_sw.is_active();
        let il = Some(ir_led_entry.text().trim().to_string()).filter(|s| !s.is_empty());
        let rf = rel_fail_spin.value() as u32;
        let ro = rel_ok_spin.value() as u32;
        let existing = snap_sd.borrow().clone();

        run_bg(
            move || {
                let mut snap = match existing {
                    Some(s) => s,
                    None => helper.call(HelperAction::GetConfig)?,
                };
                snap.parsed.device.path = path_val;
                snap.parsed.device.rotation = rot;
                snap.parsed.device.max_height = mh;
                snap.parsed.device.warmup_frames = wm;
                snap.parsed.device.dark_threshold = dt;
                snap.parsed.device.dark_pixel_value = dv;
                snap.parsed.device.keep_format = kf;
                snap.parsed.device.ir_emitter = ie;
                snap.parsed.device.ir_led = il;
                snap.parsed.device.camera_release_secs = rf;
                snap.parsed.device.camera_release_after_success_secs = ro;
                helper.call::<SaveConfigOutcome>(HelperAction::SaveStructuredConfig {
                    config: snap.parsed,
                    pam_policy: snap.pam_policy,
                    restart_if_needed: true,
                })
            },
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(out) => ctx2.set_status(&out.message, BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Save failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Save Quirk
    let ctx_sq = ctx.clone();
    let qf_sq = q_file_entry.clone();
    let qb_sq = q_buf.clone();
    btn_save_quirk.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_sq.clone();
        let helper = ctx_sq.helper.clone();
        let filename = qf_sq.text().trim().to_string();
        let (start, end) = qb_sq.bounds();
        let content = qb_sq.text(&start, &end, false).to_string();
        run_bg(
            move || helper.call_json(HelperAction::SaveQuirk { filename, content }),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(v) => ctx2.set_status(&format!("Quirk saved: {}", v["saved_path"]), BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Failed to save quirk: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Delete Quirk
    let ctx_dq = ctx.clone();
    let qf_dq = q_file_entry.clone();
    btn_del_quirk.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_dq.clone();
        let helper = ctx_dq.helper.clone();
        let filename = qf_dq.text().trim().to_string();
        run_bg(
            move || helper.call_json(HelperAction::DeleteQuirk { filename }),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(_) => ctx2.set_status("Quirk file deleted.", BannerKind::Ok),
                    Err(e) => ctx2.set_status(&format!("Failed to delete quirk: {e}"), BannerKind::Error),
                }
            },
        );
    });

    make_page_scroll(&root)
}

fn render_devices(
    container: &gtk4::Box,
    devs: &[DeviceRow],
    path_entry: &gtk4::Entry,
    q_file_entry: &gtk4::Entry,
    q_buf: &gtk4::TextBuffer,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if devs.is_empty() {
        container.append(&gtk4::Label::new(Some("No V4L2 video devices detected.")));
        return;
    }

    for dev in devs {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let left = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        left.set_hexpand(true);

        let title = gtk4::Label::new(Some(&format!("{} — {}", dev.path, dev.name)));
        title.set_halign(gtk4::Align::Start);

        let fmts: Vec<String> = dev
            .formats
            .iter()
            .map(|f| {
                let sz = f
                    .sizes
                    .first()
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_default();
                format!("{} {sz}", f.fourcc.trim())
            })
            .collect();
        let platform = match (&dev.modalias, &dev.node_name) {
            (Some(m), Some(n)) => format!(" | Platform: {m} / {n}"),
            _ => String::new(),
        };
        let sub = gtk4::Label::new(Some(&format!(
            "Driver: {} | Formats: {}{}",
            dev.driver,
            if fmts.is_empty() {
                "none reported".to_string()
            } else {
                fmts.join(", ")
            },
            platform
        )));
        sub.set_halign(gtk4::Align::Start);
        sub.set_wrap(true);
        sub.add_css_class("facelock-subtitle");
        left.append(&title);
        left.append(&sub);

        let pill = if dev.is_ir {
            make_pill("IR", "pill-ok")
        } else {
            make_pill("RGB", "pill-warn")
        };

        let btn_use = gtk4::Button::with_label("Select");
        let p_clone = dev.path.clone();
        let pe = path_entry.clone();
        btn_use.connect_clicked(move |_| pe.set_text(&p_clone));

        let btn_quirk = gtk4::Button::with_label("Quirk Template");
        let dev_c = dev.clone();
        let qf = q_file_entry.clone();
        let qb = q_buf.clone();
        btn_quirk.connect_clicked(move |_| {
            qf.set_text("99-local.toml");
            let mut tmpl = String::from("[[quirk]]\n");
            if let (Some(m), Some(n)) = (&dev_c.modalias, &dev_c.node_name) {
                tmpl.push_str(&format!("modalias = \"{m}\"\nnode_name = \"{n}\"\n"));
            } else {
                tmpl.push_str(&format!("name_pattern = \"(?i){}\"\n", dev_c.name));
            }
            tmpl.push_str("force_ir = true\n");
            if let Some(first_fmt) = dev_c.formats.first() {
                tmpl.push_str(&format!("format_preference = \"{}\"\n", first_fmt.fourcc));
                if first_fmt.fourcc.trim() == "Y16" {
                    tmpl.push_str("# Y16 requires verified bit depth (8..=16) for authentication:\n# y16_bit_depth = 10\n");
                }
            }
            tmpl.push_str("warmup_frames = 4\nnotes = \"Generated by Facelock GUI\"\n");
            qb.set_text(&tmpl);
        });

        row.append(&left);
        row.append(&pill);
        row.append(&btn_use);
        row.append(&btn_quirk);
        container.append(&row);
    }
}

fn render_quirks(
    container: &gtk4::Box,
    quirks: &[QuirkFileEntry],
    qf: &gtk4::Entry,
    qb: &gtk4::TextBuffer,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if quirks.is_empty() {
        return;
    }
    container.append(&section_label("Installed Quirk Files"));
    for q in quirks {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let lbl = gtk4::Label::new(Some(&q.path));
        lbl.set_hexpand(true);
        lbl.set_halign(gtk4::Align::Start);
        let btn = gtk4::Button::with_label(if q.readonly_builtin { "Inspect" } else { "Load in Editor" });
        let fname = q.filename.clone();
        let content = q.content.clone();
        let qf2 = qf.clone();
        let qb2 = qb.clone();
        btn.connect_clicked(move |_| {
            qf2.set_text(&fname);
            qb2.set_text(&content);
        });
        row.append(&lbl);
        row.append(&btn);
        container.append(&row);
    }
}
