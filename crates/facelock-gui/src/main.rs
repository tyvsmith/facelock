mod helper_client;
mod probes;
mod ui;
mod updater;

use std::io;

use gtk4::prelude::*;

const APP_ID: &str = "org.facelock.Manager";

fn main() -> gtk4::glib::ExitCode {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let app = gtk4::Application::builder()
        .application_id(APP_ID)
        .build();

    app.connect_activate(ui::window::build_window);
    app.run()
}
