mod engine;
mod keymap;
mod ui;

use std::path::PathBuf;

use clap::Parser;
use directories::ProjectDirs;
use tracing::info;
use tracing_subscriber::EnvFilter;

use sharedesk_proto::{generate_temporary_password, hash_access_secret, DeviceIdentity};

use crate::engine::{EngineConfig, EngineHandle};
use crate::ui::ShareDeskApp;

#[derive(Debug, Parser)]
#[command(name = "sharedesk", about = "ShareDesk Low-Latency Cross-Platform Remote Desktop")]
struct Args {
    /// ShareDesk signaling & account server URL.
    #[arg(long, default_value = "http://127.0.0.1:8443")]
    server: String,

    /// Custom path to identity.json (useful to run multiple instances on one machine).
    #[arg(long)]
    identity: Option<PathBuf>,

    /// Use synthetic 60 FPS test pattern instead of live desktop capture.
    #[arg(long)]
    synthetic: bool,

    /// Run as an unattended headless host daemon (no GUI window).
    #[arg(long)]
    headless_host: bool,

    /// Optional access password override (useful with --headless-host).
    #[arg(long)]
    password: Option<String>,
}

fn default_identity_path() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("io", "sharedesk", "ShareDesk") {
        dirs.config_dir().join("identity.json")
    } else {
        PathBuf::from(".sharedesk/identity.json")
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let identity_path = args.identity.unwrap_or_else(default_identity_path);
    let mut identity = DeviceIdentity::load_or_create(&identity_path)?;

    let temp_password = args
        .password
        .clone()
        .unwrap_or_else(generate_temporary_password);

    if let Some(pw) = &args.password {
        identity.unattended_password_hash = Some(hash_access_secret(pw));
        let _ = identity.save(&identity_path);
    }

    let local_id = identity.device_id();
    let has_unattended = identity.unattended_password_hash.is_some();

    info!(
        device_id = %local_id,
        server = %args.server,
        identity = %identity_path.display(),
        "starting ShareDesk"
    );

    if args.headless_host {
        println!("ShareDesk Headless Host");
        println!("  Device ID : {}", local_id.formatted());
        println!("  Password  : {}", temp_password);
        println!("  Server    : {}", args.server);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let (_cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (evt_tx, mut evt_rx) = tokio::sync::mpsc::unbounded_channel();

        rt.block_on(async move {
            tokio::spawn(async move {
                while let Some(ev) = evt_rx.recv().await {
                    info!(?ev, "engine event");
                }
            });
            engine::run_engine_loop(
                EngineConfig {
                    server_url: args.server,
                    identity,
                    identity_path,
                    temp_password,
                    force_synthetic: args.synthetic,
                },
                cmd_rx,
                evt_tx,
            )
            .await;
        });
        return Ok(());
    }

    let engine = EngineHandle::spawn(EngineConfig {
        server_url: args.server.clone(),
        identity,
        identity_path,
        temp_password: temp_password.clone(),
        force_synthetic: args.synthetic,
    });

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("ShareDesk — {}", local_id.formatted()))
            .with_inner_size([1060.0, 700.0])
            .with_min_inner_size([860.0, 560.0]),
        ..Default::default()
    };

    let gpu_summary = sharedesk_codec::probe_gpu_summary();
    info!(%gpu_summary, "detected video acceleration capabilities");

    eframe::run_native(
        "ShareDesk",
        native_options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ShareDeskApp::new(
                engine,
                args.server,
                local_id,
                temp_password,
                has_unattended,
                gpu_summary,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}

