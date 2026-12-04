mod config;
mod engine;
mod keymap;
mod ui;

use std::path::PathBuf;

use clap::Parser;
use directories::ProjectDirs;
use tracing::info;
use tracing_subscriber::EnvFilter;

use sharedesk_proto::{generate_temporary_password, hash_access_secret, DeviceIdentity};

use crate::config::AppConfig;
use crate::engine::{EngineConfig, EngineHandle};
use crate::ui::ShareDeskApp;

#[derive(Debug, Parser)]
#[command(name = "sharedesk", about = "ShareDesk Low-Latency Cross-Platform Remote Desktop")]
struct Args {
    /// ShareDesk signaling & account server URL (overrides saved config.json; default: https://sharedesk.mirx.com.ar).
    #[arg(long)]
    server: Option<String>,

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

fn default_config_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("io", "sharedesk", "ShareDesk") {
        dirs.config_dir().to_path_buf()
    } else {
        PathBuf::from(".sharedesk")
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let cfg_dir = default_config_dir();
    let config_path = cfg_dir.join("config.json");
    let mut app_cfg = AppConfig::load_or_default(&config_path);
    let server_url = match args.server {
        Some(url) => {
            let trimmed = url.trim().to_string();
            app_cfg.server_url = trimmed.clone();
            app_cfg.save(&config_path);
            trimmed
        }
        None => {
            if !config_path.exists() {
                app_cfg.save(&config_path);
            }
            app_cfg.server_url
        }
    };

    let identity_path = args.identity.unwrap_or_else(|| cfg_dir.join("identity.json"));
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
        server = %server_url,
        identity = %identity_path.display(),
        "starting ShareDesk"
    );

    if args.headless_host {
        println!("ShareDesk Headless Host");
        println!("  Device ID : {}", local_id.formatted());
        println!("  Password  : {}", temp_password);
        println!("  Server    : {}", server_url);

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
                    server_url,
                    config_path,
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
        server_url: server_url.clone(),
        config_path,
        identity,
        identity_path,
        temp_password: temp_password.clone(),
        force_synthetic: args.synthetic,
    });

    let app_icon = egui::IconData {
        rgba: include_bytes!("../assets/icon_128.rgba").to_vec(),
        width: 128,
        height: 128,
    };

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("ShareDesk — {}", local_id.formatted()))
            .with_app_id("sharedesk")
            .with_icon(std::sync::Arc::new(app_icon))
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
                server_url,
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

