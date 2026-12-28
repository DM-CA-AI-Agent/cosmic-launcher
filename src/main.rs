// SPDX-License-Identifier: GPL-3.0-only

mod config;
mod desktop;
mod localize;
mod service;
mod state;
mod tasks;
mod view;

use std::sync::Arc;

use clap::Parser;
use cosmic_gpui::{CosmicTheme, Instance};
use gpui::{AppContext, QuitMode};
use tracing::info;

use crate::config::VERSION;
use crate::tasks::Args;
use crate::view::{APP_ID, Launcher, Services};

fn main() -> anyhow::Result<()> {
    init_logging();
    let args = Args::parse();
    info!("cosmic-launcher ({APP_ID})");
    info!("Version: {} ({})", VERSION, config::profile());
    localize::localize();

    // pop-launcher, D-Bus and app startup run on tokio; the UI runs on GPUI.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let _guard = runtime.enter();

    let action = args.subcommand.as_ref().and_then(|task| task.to_action());
    let (session, activations) =
        match runtime.block_on(cosmic_gpui::single_instance(APP_ID, action.as_deref()))? {
            Instance::Forwarded => return Ok(()),
            Instance::Primary(connection, activations) => (connection, activations),
        };
    let gpus = runtime.block_on(async {
        let system = zbus::Connection::system().await.ok()?;
        let gpus = cosmic_launch::gpu::enumerate(&system).await?;
        Some(gpus.collect::<Vec<_>>())
    });
    let (requests, responses) = service::start();
    let services = Services {
        requests,
        responses,
        activations,
        gpus: Arc::from(gpus.unwrap_or_default()),
        session: Some(session),
    };

    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            CosmicTheme::init(cx);
            CosmicTheme::follow_changes(cx);
            // Nothing is shown until another launch or a shortcut asks for it.
            // The launcher keeps itself alive here.
            let launcher = cx.new(|cx| Launcher::new(services, cx));
            cx.set_global(Running(launcher));
        });
    Ok(())
}

struct Running(#[allow(dead_code)] gpui::Entity<Launcher>);

impl gpui::Global for Running {}

fn init_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::{EnvFilter, fmt};

    // Initialize logger
    #[cfg(feature = "console")]
    if std::env::var("TOKIO_CONSOLE").as_deref() == Ok("1") {
        unsafe {
            std::env::set_var("RUST_LOG", "trace");
        }
        console_subscriber::init();
    }

    let filter_layer = EnvFilter::try_from_default_env().unwrap_or(if cfg!(debug_assertions) {
        EnvFilter::new(format!("warn,{}=debug", env!("CARGO_CRATE_NAME")))
    } else {
        EnvFilter::new("warn")
    });

    let fmt_layer = fmt::layer().with_target(false);

    if let Ok(journal_layer) = tracing_journald::layer() {
        tracing_subscriber::registry()
            .with(journal_layer)
            .with(filter_layer)
            .init();
    } else {
        tracing_subscriber::registry()
            .with(fmt_layer)
            .with(filter_layer)
            .init();
    }
}
