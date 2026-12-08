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

    /// Optional TURN relay URLs (e.g. turn:relay.example.com:3478). Automatically advertises both UDP and TCP transports.
    #[arg(long)]
    turn: Vec<String>,

    /// TURN username (if --turn is set).
    #[arg(long)]
    turn_user: Option<String>,

    /// TURN credential/password (if --turn is set).
    #[arg(long)]
    turn_pass: Option<String>,
}

fn build_ice_server_list(
    stun_args: Vec<String>,
    turn_args: Vec<String>,
    turn_user: Option<String>,
    turn_pass: Option<String>,
) -> Vec<IceServerConfig> {
    let mut stun_urls = Vec::new();
    for s in stun_args {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !stun_urls.iter().any(|u| u == trimmed) {
            stun_urls.push(trimmed.to_string());
        }
    }
    for fallback in [
        "stun:stun.l.google.com:19302",
        "stun:stun.cloudflare.com:3478",
    ] {
        if !stun_urls.iter().any(|u| u == fallback) {
            stun_urls.push(fallback.to_string());
        }
    }

    let mut ice_servers = vec![IceServerConfig {
        urls: stun_urls,
        username: None,
        credential: None,
    }];

    if !turn_args.is_empty() {
        let mut turn_urls = Vec::new();
        for raw in turn_args {
            let u = raw.trim();
            if u.is_empty() {
                continue;
            }
            if u.contains('?') || u.starts_with("turns:") {
                if !turn_urls.iter().any(|x| x == u) {
                    turn_urls.push(u.to_string());
                }
            } else {
                // Advertise both UDP and TCP TURN transports so 4G/5G mobile networks
                // that throttle or block raw UDP on port 3478 seamlessly fall back to TCP TURN.
                let udp_url = format!("{u}?transport=udp");
                let tcp_url = format!("{u}?transport=tcp");
                if !turn_urls.iter().any(|x| x == &udp_url) {
                    turn_urls.push(udp_url);
                }
                if !turn_urls.iter().any(|x| x == &tcp_url) {
                    turn_urls.push(tcp_url);
                }
            }
        }
        if !turn_urls.is_empty() {
            ice_servers.push(IceServerConfig {
                urls: turn_urls,
                username: turn_user,
                credential: turn_pass,
            });
        }
    }

    ice_servers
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
    let ice_servers = build_ice_server_list(args.stun, args.turn, args.turn_user, args.turn_pass);

    let state = Arc::new(AppState::new(db, ice_servers));
    let app = sharedesk_server::build_router(state);

    let listener = TcpListener::bind(args.bind).await?;
    info!(addr = %args.bind, db = %args.db.display(), "sharedesk-server listening");
    axum::serve(listener, app).await?;
    Ok(())
}

