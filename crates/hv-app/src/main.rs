mod app;
mod browser;
mod keymap;
mod overlays;
mod text_viewer;
mod ui;

use app::{KkulPixApp, UserEvent};
use hv_core::AppConfig;
use std::path::PathBuf;
use winit::event_loop::{ControlFlow, EventLoop};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,wgpu=warn,naga=warn")),
        )
        .init();

    let config = AppConfig::load();
    let initial_path = std::env::args_os().nth(1).map(PathBuf::from);

    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .expect("failed to create winit event loop");

    // On-demand event-driven rendering: < 0.5% idle CPU usage.
    event_loop.set_control_flow(ControlFlow::Wait);

    let proxy = event_loop.create_proxy();
    let mut app = KkulPixApp::new(config, initial_path, proxy);

    if let Err(err) = event_loop.run_app(&mut app) {
        tracing::error!("Event loop terminated with error: {err}");
    }
}
