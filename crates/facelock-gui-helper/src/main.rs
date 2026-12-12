mod dbus_client;
mod fs_ops;
mod handlers;

use std::io::{self, BufRead, Write};

use anyhow::bail;
use nix::unistd::Uid;

use facelock_core::gui_protocol::{HelperAction, HelperRequest, HelperResponse};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    if !Uid::effective().is_root() {
        bail!("facelock-gui-helper must run as root (invoke via pkexec)");
    }

    let stdin = io::stdin();
    let stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("stdin read error: {e}");
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response: HelperResponse<serde_json::Value> =
            match serde_json::from_str::<HelperRequest>(trimmed) {
                Ok(req) => match handlers::dispatch(req.action) {
                    Ok(value) => HelperResponse {
                        id: req.id,
                        ok: true,
                        result: Some(value),
                        error: None,
                    },
                    Err(err) => HelperResponse {
                        id: req.id,
                        ok: false,
                        result: None,
                        error: Some(format!("{err:#}")),
                    },
                },
                Err(parse_err) => HelperResponse {
                    id: 0,
                    ok: false,
                    result: None,
                    error: Some(format!("invalid helper request: {parse_err}")),
                },
            };

        let mut out = stdout.lock();
        serde_json::to_writer(&mut out, &response)?;
        writeln!(out)?;
        out.flush()?;
    }

    // Best-effort camera release when the GUI closes or disconnects.
    let _ = handlers::dispatch(HelperAction::ReleaseCamera);
    Ok(())
}
