use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::response::IntoResponse;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use rand::rngs::OsRng;
use rand::RngCore;
use tokio::sync::mpsc;
use tracing::{info, warn};
use uuid::Uuid;

use sharedesk_proto::{
    verify_device_signature, ClientToServer, DeviceId, PlatformOs, ServerToClient,
};

use crate::state::{ActiveSession, AppState, ConnectedPeer};

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

struct PendingAuth {
    device_id: DeviceId,
    public_key_b64: String,
    hostname: String,
    os: PlatformOs,
    account_token: Option<String>,
    nonce_b64: String,
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerToClient>();

    let writer_task = tokio::spawn(async move {
        let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
        ping_interval.tick().await;
        loop {
            tokio::select! {
                maybe_msg = out_rx.recv() => {
                    let Some(msg) = maybe_msg else { break };
                    match serde_json::to_string(&msg) {
                        Ok(text) => {
                            if ws_tx.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            warn!("failed to serialize server message: {err}");
                        }
                    }
                }
                _ = ping_interval.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let connection_id = Uuid::new_v4();
    let mut pending: Option<PendingAuth> = None;
    let mut authed_device: Option<DeviceId> = None;

    loop {
        let next_frame = tokio::time::timeout(Duration::from_secs(60), ws_rx.next()).await;
        let frame = match next_frame {
            Ok(Some(Ok(f))) => f,
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => {
                warn!(?authed_device, "closing stale signaling WebSocket after 60s idle timeout");
                break;
            }
        };
        let text = match frame {
            Message::Text(t) => t,
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Binary(_) => continue,
        };

        let msg: ClientToServer = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(err) => {
                let _ = out_tx.send(ServerToClient::Error {
                    message: format!("invalid json payload: {err}"),
                });
                continue;
            }
        };

        match msg {
            ClientToServer::Hello {
                device_id,
                public_key_b64,
                hostname,
                os,
                account_token,
            } => {
                let mut nonce = [0u8; 32];
                OsRng.fill_bytes(&mut nonce);
                let nonce_b64 = B64.encode(nonce);
                pending = Some(PendingAuth {
                    device_id,
                    public_key_b64,
                    hostname,
                    os,
                    account_token,
                    nonce_b64: nonce_b64.clone(),
                });
                let _ = out_tx.send(ServerToClient::AuthChallenge { nonce_b64 });
            }

            ClientToServer::AuthProof { signature_b64 } => {
                let Some(p) = pending.take() else {
                    let _ = out_tx.send(ServerToClient::Error {
                        message: "unexpected auth_proof before hello".into(),
                    });
                    continue;
                };

                let derived_id =
                    match verify_device_signature(&p.public_key_b64, &p.nonce_b64, &signature_b64) {
                        Ok(id) => id,
                        Err(err) => {
                            let _ = out_tx.send(ServerToClient::Error {
                                message: format!("authentication failed: {err}"),
                            });
                            break;
                        }
                    };

                if derived_id != p.device_id {
                    let _ = out_tx.send(ServerToClient::Error {
                        message: "device_id does not match Ed25519 public key".into(),
                    });
                    break;
                }

                let owner_uid = p
                    .account_token
                    .as_deref()
                    .and_then(|t| state.db.authenticate_token(t).ok())
                    .map(|prof| prof.user_id);

                if let Err(err) = state.db.upsert_verified_device(
                    derived_id,
                    &p.public_key_b64,
                    &p.hostname,
                    p.os,
                    owner_uid,
                ) {
                    let _ = out_tx.send(ServerToClient::Error {
                        message: format!("device registration rejected: {err}"),
                    });
                    break;
                }

                if let Some(existing) = state.peers.get(&derived_id) {
                    if existing.connection_id != connection_id && !existing.tx.is_closed() {
                        warn!(
                            device_id = %derived_id,
                            old_connection = %existing.connection_id,
                            new_connection = %connection_id,
                            "rejecting duplicate signaling connection for device id"
                        );
                        let _ = out_tx.send(ServerToClient::Error {
                            message: format!(
                                "device {derived_id} is already connected from another instance; close the other ShareDesk window"
                            ),
                        });
                        break;
                    }
                }

                state.peers.insert(
                    derived_id,
                    ConnectedPeer {
                        connection_id,
                        device_id: derived_id,
                        hostname: p.hostname.clone(),
                        os: p.os,
                        tx: out_tx.clone(),
                    },
                );
                authed_device = Some(derived_id);
                info!(device_id = %derived_id, hostname = %p.hostname, "device registered online");
                let _ = out_tx.send(ServerToClient::Registered {
                    device_id: derived_id,
                    ice_servers: state.ice_servers.clone(),
                });
            }

            ClientToServer::Heartbeat => {
                let _ = out_tx.send(ServerToClient::HeartbeatAck);
            }

            ClientToServer::RequestSession {
                target_id,
                access_password,
                quality,
            } => {
                let Some(viewer_id) = authed_device else {
                    let _ = out_tx.send(ServerToClient::Error {
                        message: "not authenticated".into(),
                    });
                    continue;
                };

                if target_id == viewer_id {
                    let _ = out_tx.send(ServerToClient::Error {
                        message: "cannot connect to your own device id".into(),
                    });
                    continue;
                }

                let from_hostname = state
                    .peers
                    .get(&viewer_id)
                    .map(|p| p.hostname.clone())
                    .unwrap_or_else(|| "Unknown".into());

                let session_id = Uuid::new_v4();
                let delivered = state.send_to(
                    target_id,
                    ServerToClient::IncomingSession {
                        session_id,
                        from_device_id: viewer_id,
                        from_hostname,
                        access_password,
                        quality,
                    },
                );

                if delivered {
                    state.sessions.insert(
                        session_id,
                        ActiveSession {
                            session_id,
                            viewer_id,
                            host_id: target_id,
                            accepted: false,
                        },
                    );
                    info!(%session_id, viewer = %viewer_id, host = %target_id, "session requested");
                } else {
                    warn!(%session_id, viewer = %viewer_id, host = %target_id, "session rejected: host offline");
                    let _ = out_tx.send(ServerToClient::SessionRejected {
                        session_id,
                        reason: format!("device {} is offline", target_id),
                    });
                }
            }

            ClientToServer::AcceptSession { session_id } => {
                let Some(host_id) = authed_device else { continue };
                let viewer_id = {
                    let Some(mut session) = state.sessions.get_mut(&session_id) else {
                        continue;
                    };
                    if session.host_id != host_id {
                        continue;
                    }
                    session.accepted = true;
                    session.viewer_id
                };
                info!(%session_id, host = %host_id, viewer = %viewer_id, "session accepted by host");
                state.send_to(
                    viewer_id,
                    ServerToClient::SessionAccepted {
                        session_id,
                        host_device_id: host_id,
                    },
                );
            }

            ClientToServer::RejectSession { session_id, reason } => {
                let Some(host_id) = authed_device else { continue };
                if let Some((_, session)) = state.sessions.remove(&session_id) {
                    if session.host_id == host_id {
                        info!(%session_id, host = %host_id, viewer = %session.viewer_id, %reason, "session rejected by host");
                        state.send_to(
                            session.viewer_id,
                            ServerToClient::SessionRejected { session_id, reason },
                        );
                    }
                }
            }

            ClientToServer::SdpOffer { session_id, sdp } => {
                let Some(from_id) = authed_device else { continue };
                if let Some(target) = peer_counterparty(&state, session_id, from_id) {
                    state.send_to(
                        target,
                        ServerToClient::SdpOffer {
                            session_id,
                            from_device_id: from_id,
                            sdp,
                        },
                    );
                }
            }

            ClientToServer::SdpAnswer { session_id, sdp } => {
                let Some(from_id) = authed_device else { continue };
                if let Some(target) = peer_counterparty(&state, session_id, from_id) {
                    state.send_to(
                        target,
                        ServerToClient::SdpAnswer {
                            session_id,
                            from_device_id: from_id,
                            sdp,
                        },
                    );
                }
            }

            ClientToServer::IceCandidate {
                session_id,
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => {
                let Some(from_id) = authed_device else { continue };
                if let Some(target) = peer_counterparty(&state, session_id, from_id) {
                    state.send_to(
                        target,
                        ServerToClient::IceCandidate {
                            session_id,
                            from_device_id: from_id,
                            candidate,
                            sdp_mid,
                            sdp_mline_index,
                        },
                    );
                }
            }

            ClientToServer::EndSession { session_id, reason } => {
                let Some(from_id) = authed_device else { continue };
                if let Some((_, session)) = state.sessions.remove(&session_id) {
                    let target = if session.viewer_id == from_id {
                        Some(session.host_id)
                    } else if session.host_id == from_id {
                        Some(session.viewer_id)
                    } else {
                        None
                    };
                    if let Some(t) = target {
                        state.send_to(
                            t,
                            ServerToClient::SessionEnded {
                                session_id,
                                reason: reason.unwrap_or_else(|| "session ended".into()),
                            },
                        );
                    }
                }
            }
        }
    }

    if let Some(device_id) = authed_device {
        info!(%device_id, "device disconnected");
        state.cleanup_peer(device_id, connection_id);
    }
    drop(out_tx);
    if tokio::time::timeout(Duration::from_secs(2), writer_task)
        .await
        .is_err()
    {
        warn!("timed out flushing final signaling messages to client");
    }
}

fn peer_counterparty(state: &AppState, session_id: Uuid, from_id: DeviceId) -> Option<DeviceId> {
    let s = state.sessions.get(&session_id)?;
    if s.viewer_id == from_id {
        Some(s.host_id)
    } else if s.host_id == from_id {
        Some(s.viewer_id)
    } else {
        None
    }
}

