use base64::Engine as _;
use gtk4::glib;
use gtk4::prelude::*;

use facelock_core::gui_protocol::{
    AuditLogPayload, BenchOperation, CommandOutput, HelperAction, SnapshotImagePayload,
    SnapshotListPayload, TpmOperation,
};

use crate::ui::widgets::{
    AppCtx, BannerKind, confirm_dialog, make_card, make_page_scroll, page_header, run_bg,
    section_label, setting_row,
};

pub fn build(ctx: &AppCtx) -> gtk4::ScrolledWindow {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    root.append(&page_header(
        "Encryption, TPM 2.0, Audit, Benchmarks & Data Purge",
        "Manage AES-256-GCM / TPM sealed keys, inspect audit logs and snapshots, run latency benchmarks, or purge retained state.",
    ));

    // TPM & Encryption card
    let tpm_card = make_card();
    tpm_card.append(&section_label("Encryption & TPM 2.0 Key Lifecycle"));
    let tpm_out = gtk4::Label::new(Some("Run 'TPM Status' to inspect sealed keys, PCRs, and encrypted embedding counts."));
    tpm_out.set_halign(gtk4::Align::Start);
    tpm_out.set_wrap(true);
    tpm_out.set_selectable(true);
    tpm_out.add_css_class("facelock-mono");
    tpm_card.append(&tpm_out);

    let tpm_row1 = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_tpm_status = gtk4::Button::with_label("TPM Status");
    let btn_unseal_chk = gtk4::Button::with_label("Unseal Check");
    let btn_pcr_base = gtk4::Button::with_label("PCR Baseline");
    let btn_reseal = gtk4::Button::with_label("Reseal Key (Post-Update)");
    btn_reseal.add_css_class("suggested-btn");
    tpm_row1.append(&btn_tpm_status);
    tpm_row1.append(&btn_unseal_chk);
    tpm_row1.append(&btn_pcr_base);
    tpm_row1.append(&btn_reseal);
    tpm_card.append(&tpm_row1);

    let tpm_row2 = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_seal_key = gtk4::Button::with_label("Seal Keyfile -> TPM");
    let btn_unseal_key = gtk4::Button::with_label("Unseal TPM -> Keyfile");
    let btn_encrypt = gtk4::Button::with_label("Encrypt Plaintext Rows");
    let btn_decrypt = gtk4::Button::with_label("Decrypt to Plaintext");
    tpm_row2.append(&btn_seal_key);
    tpm_row2.append(&btn_unseal_key);
    tpm_row2.append(&btn_encrypt);
    tpm_row2.append(&btn_decrypt);
    tpm_card.append(&tpm_row2);
    root.append(&tpm_card);

    // Audit & Snapshots
    let audit_card = make_card();
    audit_card.append(&section_label("Audit Log (JSONL) & Auth Snapshots"));
    let a_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_audit = gtk4::Button::with_label("Load Recent Audit Log");
    let btn_snaps = gtk4::Button::with_label("List Snapshots");
    a_btns.append(&btn_audit);
    a_btns.append(&btn_snaps);
    audit_card.append(&a_btns);

    let audit_buf = gtk4::TextBuffer::new(Some(&gtk4::TextTagTable::new()));
    let audit_tv = gtk4::TextView::builder()
        .buffer(&audit_buf)
        .editable(false)
        .monospace(true)
        .height_request(150)
        .build();
    let audit_sw = gtk4::ScrolledWindow::builder()
        .child(&audit_tv)
        .height_request(150)
        .build();
    audit_card.append(&audit_sw);

    let snap_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    let snap_pic = gtk4::Picture::builder().height_request(180).can_shrink(true).build();
    snap_pic.set_visible(false);
    audit_card.append(&snap_box);
    audit_card.append(&snap_pic);
    root.append(&audit_card);

    // Benchmarks
    let bench_card = make_card();
    bench_card.append(&section_label("Performance Benchmarks"));
    let bench_dd = gtk4::DropDown::from_strings(&[
        "camera-reopen",
        "warm-auth",
        "cold-auth",
        "model-load",
        "preview",
    ]);
    let btn_bench = gtk4::Button::with_label("Run Benchmark");
    bench_card.append(&setting_row("Benchmark Suite", "Measures real hardware/inference latency", &bench_dd));
    bench_card.append(&btn_bench);
    let bench_out = gtk4::Label::new(None);
    bench_out.set_halign(gtk4::Align::Start);
    bench_out.set_wrap(true);
    bench_out.set_selectable(true);
    bench_out.add_css_class("facelock-mono");
    bench_card.append(&bench_out);
    root.append(&bench_card);

    // Data Purge
    let purge_card = make_card();
    purge_card.append(&section_label("Bounded State Purge (Factory Data Removal)"));
    let bar_sw = gtk4::Switch::new();
    purge_card.append(&setting_row(
        "Leave Activation Barred",
        "Keep daemon stopped & masked after purge (for immediate uninstall)",
        &bar_sw,
    ));
    let p_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let btn_purge_dry = gtk4::Button::with_label("Preview Purge (--dry-run)");
    let btn_purge_exec = gtk4::Button::with_label("Destroy Retained State");
    btn_purge_exec.add_css_class("destructive-btn");
    p_btns.append(&btn_purge_dry);
    p_btns.append(&btn_purge_exec);
    purge_card.append(&p_btns);
    let purge_out = gtk4::Label::new(None);
    purge_out.set_halign(gtk4::Align::Start);
    purge_out.set_wrap(true);
    purge_out.set_selectable(true);
    purge_out.add_css_class("facelock-mono");
    purge_card.append(&purge_out);
    root.append(&purge_card);

    // Wire TPM actions
    let wire_tpm = |btn: &gtk4::Button, action: HelperAction, label: &'static str| {
        let ctx_c = ctx.clone();
        let out_c = tpm_out.clone();
        btn.connect_clicked(move |b| {
            b.set_sensitive(false);
            let b_ref = b.clone();
            let ctx2 = ctx_c.clone();
            let out2 = out_c.clone();
            let helper = ctx_c.helper.clone();
            let act = action.clone();
            ctx_c.set_status(&format!("Running {label}..."), BannerKind::Info);
            run_bg(
                move || helper.call::<CommandOutput>(act),
                move |res| {
                    b_ref.set_sensitive(true);
                    match res {
                        Ok(o) => {
                            let combined = format!("{}\n{}", o.stdout.trim(), o.stderr.trim())
                                .trim()
                                .to_string();
                            out2.set_text(&combined);
                            ctx2.set_status(&format!("{label} succeeded."), BannerKind::Ok);
                        }
                        Err(e) => {
                            out2.set_text(&format!("Error: {e}"));
                            ctx2.set_status(&format!("{label} failed: {e}"), BannerKind::Error);
                        }
                    }
                },
            );
        });
    };

    wire_tpm(&btn_tpm_status, HelperAction::TpmStatus, "TPM status");
    wire_tpm(&btn_unseal_chk, HelperAction::TpmAction { action: TpmOperation::UnsealCheck }, "TPM unseal-check");
    wire_tpm(&btn_pcr_base, HelperAction::TpmAction { action: TpmOperation::PcrBaseline }, "TPM pcr-baseline");
    wire_tpm(&btn_reseal, HelperAction::TpmAction { action: TpmOperation::Reseal }, "TPM reseal");
    wire_tpm(&btn_seal_key, HelperAction::TpmAction { action: TpmOperation::SealKey }, "TPM seal-key");
    wire_tpm(&btn_unseal_key, HelperAction::TpmAction { action: TpmOperation::UnsealKey }, "TPM unseal-key");
    wire_tpm(&btn_encrypt, HelperAction::TpmAction { action: TpmOperation::Encrypt }, "Encrypt embeddings");
    wire_tpm(&btn_decrypt, HelperAction::TpmAction { action: TpmOperation::Decrypt }, "Decrypt embeddings");

    // Audit load
    let ctx_au = ctx.clone();
    let ab_au = audit_buf.clone();
    btn_audit.connect_clicked(move |_| {
        let helper = ctx_au.helper.clone();
        let ctx2 = ctx_au.clone();
        let ab2 = ab_au.clone();
        run_bg(
            move || helper.call::<AuditLogPayload>(HelperAction::ReadAudit { limit: 200 }),
            move |res| match res {
                Ok(payload) => {
                    if !payload.enabled {
                        ab2.set_text("Audit logging is disabled ([audit].enabled = false).");
                    } else if payload.entries.is_empty() {
                        ab2.set_text(&format!("No audit entries at {}.", payload.path));
                    } else {
                        ab2.set_text(&payload.entries.join("\n"));
                    }
                    ctx2.set_status("Loaded audit log.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Audit read failed: {e}"), BannerKind::Error),
            },
        );
    });

    // Snapshots list
    let ctx_sn = ctx.clone();
    let sb_sn = snap_box.clone();
    let sp_sn = snap_pic.clone();
    btn_snaps.connect_clicked(move |_| {
        let helper = ctx_sn.helper.clone();
        let ctx2 = ctx_sn.clone();
        let sb2 = sb_sn.clone();
        let sp2 = sp_sn.clone();
        run_bg(
            move || helper.call::<SnapshotListPayload>(HelperAction::ListSnapshots { limit: 30 }),
            move |res| match res {
                Ok(list) => {
                    while let Some(c) = sb2.first_child() {
                        sb2.remove(&c);
                    }
                    if list.files.is_empty() {
                        sb2.append(&gtk4::Label::new(Some(&format!(
                            "No snapshots in {} (mode: {}).",
                            list.dir, list.mode
                        ))));
                    } else {
                        for f in list.files {
                            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                            let lbl = gtk4::Label::new(Some(&format!(
                                "{} ({} bytes)",
                                f.filename, f.size_bytes
                            )));
                            lbl.set_hexpand(true);
                            lbl.set_halign(gtk4::Align::Start);
                            let btn_v = gtk4::Button::with_label("View");
                            let fname = f.filename.clone();
                            let ctx3 = ctx2.clone();
                            let sp3 = sp2.clone();
                            btn_v.connect_clicked(move |_| {
                                let helper3 = ctx3.helper.clone();
                                let fn3 = fname.clone();
                                let ctx4 = ctx3.clone();
                                let sp4 = sp3.clone();
                                run_bg(
                                    move || {
                                        helper3.call::<SnapshotImagePayload>(
                                            HelperAction::ReadSnapshot { filename: fn3 },
                                        )
                                    },
                                    move |img| match img {
                                        Ok(p) => {
                                            if let Ok(bytes) =
                                                base64::engine::general_purpose::STANDARD
                                                    .decode(&p.data_base64)
                                                && let Ok(tex) = gtk4::gdk::Texture::from_bytes(
                                                    &glib::Bytes::from(&bytes),
                                                )
                                            {
                                                sp4.set_paintable(Some(&tex));
                                                sp4.set_visible(true);
                                            }
                                        }
                                        Err(e) => ctx4.set_status(
                                            &format!("Snapshot read failed: {e}"),
                                            BannerKind::Error,
                                        ),
                                    },
                                );
                            });
                            row.append(&lbl);
                            row.append(&btn_v);
                            sb2.append(&row);
                        }
                    }
                    ctx2.set_status("Snapshots listed.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Snapshots failed: {e}"), BannerKind::Error),
            },
        );
    });

    // Benchmark
    let ctx_bn = ctx.clone();
    let bd_bn = bench_dd.clone();
    let bo_bn = bench_out.clone();
    btn_bench.connect_clicked(move |btn| {
        btn.set_sensitive(false);
        let btn_ref = btn.clone();
        let ctx2 = ctx_bn.clone();
        let bo2 = bo_bn.clone();
        let helper = ctx_bn.helper.clone();
        let kind = match bd_bn.selected() {
            1 => BenchOperation::WarmAuth,
            2 => BenchOperation::ColdAuth,
            3 => BenchOperation::ModelLoad,
            4 => BenchOperation::Preview,
            _ => BenchOperation::CameraReopen,
        };
        ctx_bn.set_status("Running benchmark (camera may open)...", BannerKind::Info);
        run_bg(
            move || helper.call::<CommandOutput>(HelperAction::RunBench { kind }),
            move |res| {
                btn_ref.set_sensitive(true);
                match res {
                    Ok(o) => {
                        bo2.set_text(o.stdout.trim());
                        ctx2.set_status("Benchmark finished.", BannerKind::Ok);
                    }
                    Err(e) => ctx2.set_status(&format!("Benchmark failed: {e}"), BannerKind::Error),
                }
            },
        );
    });

    // Purge dry-run
    let ctx_pd = ctx.clone();
    let po_pd = purge_out.clone();
    btn_purge_dry.connect_clicked(move |_| {
        let helper = ctx_pd.helper.clone();
        let ctx2 = ctx_pd.clone();
        let po2 = po_pd.clone();
        run_bg(
            move || helper.call_json(HelperAction::DataPurgeDryRun),
            move |res| match res {
                Ok(val) => {
                    po2.set_text(&serde_json::to_string_pretty(&val).unwrap_or_default());
                    ctx2.set_status("Dry-run purge classification completed.", BannerKind::Ok);
                }
                Err(e) => ctx2.set_status(&format!("Dry-run failed: {e}"), BannerKind::Error),
            },
        );
    });

    // Purge execute
    let ctx_pe = ctx.clone();
    let po_pe = purge_out.clone();
    let bs_pe = bar_sw.clone();
    btn_purge_exec.connect_clicked(move |_| {
        let ctx2 = ctx_pe.clone();
        let po2 = po_pe.clone();
        let leave_barred = bs_pe.is_active();
        confirm_dialog(
            &ctx_pe.window,
            "Confirm Irreversible Data Purge",
            "This permanently removes enrolled face templates, keys, models, and logs inside Facelock's compiled roots. Run 'Preview Purge' first to inspect paths. Proceed?",
            "Destroy Retained State",
            true,
            move || {
                let helper = ctx2.helper.clone();
                run_bg(
                    move || {
                        helper.call_json(HelperAction::DataPurgeExecute {
                            leave_activation_barred: leave_barred,
                        })
                    },
                    move |res| match res {
                        Ok(val) => {
                            po2.set_text(&serde_json::to_string_pretty(&val).unwrap_or_default());
                            ctx2.set_status("Retained state purged.", BannerKind::Ok);
                        }
                        Err(e) => ctx2.set_status(&format!("Purge failed: {e}"), BannerKind::Error),
                    },
                );
            },
        );
    });

    make_page_scroll(&root)
}
