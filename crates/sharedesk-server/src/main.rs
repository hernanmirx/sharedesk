use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

use sharedesk_proto::IceServerConfig;
use sharedesk_server::db::Database;
use sharedesk_server::state::AppState;

#[derive(Debug, Parser)]
#[command(name = "sharedesk-server", about = "ShareDesk Account, ID Directory & WebRTC Signaling Server")]
struct Args {
    /// Listen address (HTTP REST + WebSocket signaling).
    #[arg(long, default_value = "0.0.0.0:8443")]
    bind: SocketAddr,

    /// Path to SQLite database file.
    #[arg(long, default_value = "sharedesk.db")]
    db: PathBuf,

    /// STUN server URLs distributed to peers for P2P NAT traversal.
    #[arg(long, default_value = "stun:stun.l.google.com:19302")]
    stun: Vec<String>,

    /// Optional TURN relay URL (e.g. turn:relay.example.com:3478).
    #[arg(long)]
    turn: Option<String>,

    /// TURN username (if --turn is set).
    #[arg(long)]
    turn_user: Option<String>,

    /// TURN credential/password (if --turn is set).
    #[arg(long)]
    turn_pass: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let db = Database::open(&args.db)?;

    let mut ice_servers = vec![IceServerConfig {
        urls: args.stun,
        username: None,
        credential: None,
    }];

    if let Some(turn_url) = args.turn {
        ice_servers.push(IceServerConfig {
            urls: vec![turn_url],
            username: args.turn_user,
            credential: args.turn_pass,
        });
    }

    let state = Arc::new(AppState::new(db, ice_servers));
    let app = sharedesk_server::build_router(state);

    let listener = TcpListener::bind(args.bind).await?;
    info!(addr = %args.bind, db = %args.db.display(), "sharedesk-server listening");
    axum::serve(listener, app).await?;
    Ok(())
}

