use dashmap::DashMap;
use tokio::sync::mpsc;
use uuid::Uuid;

use sharedesk_proto::{DeviceId, IceServerConfig, PlatformOs, ServerToClient};

use crate::db::Database;

pub struct ConnectedPeer {
    pub connection_id: Uuid,
    pub device_id: DeviceId,
    pub hostname: String,
    pub os: PlatformOs,
    pub tx: mpsc::UnboundedSender<ServerToClient>,
}

pub struct ActiveSession {
    pub session_id: Uuid,
    pub viewer_id: DeviceId,
    pub host_id: DeviceId,
    pub accepted: bool,
}

pub struct AppState {
    pub db: Database,
    pub peers: DashMap<DeviceId, ConnectedPeer>,
    pub sessions: DashMap<Uuid, ActiveSession>,
    pub ice_servers: Vec<IceServerConfig>,
}

impl AppState {
    pub fn new(db: Database, ice_servers: Vec<IceServerConfig>) -> Self {
        Self {
            db,
            peers: DashMap::new(),
            sessions: DashMap::new(),
            ice_servers,
        }
    }

    pub fn send_to(&self, device_id: DeviceId, msg: ServerToClient) -> bool {
        if let Some(peer) = self.peers.get(&device_id) {
            peer.tx.send(msg).is_ok()
        } else {
            false
        }
    }

    pub fn cleanup_peer(&self, device_id: DeviceId, connection_id: Uuid) {
        let should_remove = self
            .peers
            .get(&device_id)
            .map(|p| p.connection_id == connection_id)
            .unwrap_or(false);
        if should_remove {
            self.peers.remove(&device_id);
        }

        // Notify counterparties of any active sessions owned by this peer.
        let orphaned: Vec<(Uuid, DeviceId)> = self
            .sessions
            .iter()
            .filter_map(|entry| {
                let s = entry.value();
                if s.viewer_id == device_id {
                    Some((s.session_id, s.host_id))
                } else if s.host_id == device_id {
                    Some((s.session_id, s.viewer_id))
                } else {
                    None
                }
            })
            .collect();

        for (session_id, other_peer) in orphaned {
            self.sessions.remove(&session_id);
            self.send_to(
                other_peer,
                ServerToClient::SessionEnded {
                    session_id,
                    reason: "peer disconnected".into(),
                },
            );
        }
    }
}

