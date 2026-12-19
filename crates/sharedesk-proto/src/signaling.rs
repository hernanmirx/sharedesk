use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::control::{IceServerConfig, StreamQuality};
use crate::identity::DeviceId;

/// Operating system tag shown in the address book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlatformOs {
    Linux,
    Windows,
    MacOs,
    Other,
}

impl PlatformOs {
    pub fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        {
            Self::Other
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows => "Windows",
            Self::MacOs => "macOS",
            Self::Other => "Other",
        }
    }
}

// ---------------------------------------------------------------------------
// REST API models (Accounts & Device Directory)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterAccountRequest {
    pub email: String,
    pub display_name: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountProfile {
    pub user_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthTokenResponse {
    pub token: String,
    pub profile: AccountProfile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindDeviceRequest {
    pub device_id: DeviceId,
    pub public_key_b64: String,
    pub alias: String,
    pub os: PlatformOs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: DeviceId,
    pub alias: String,
    pub os: PlatformOs,
    pub online: bool,
    pub last_seen: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceLookupResponse {
    pub device_id: DeviceId,
    pub online: bool,
    pub hostname: Option<String>,
    pub os: Option<PlatformOs>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub device_id: DeviceId,
    pub hostname: String,
    pub os: PlatformOs,
}

// ---------------------------------------------------------------------------
// WebSocket Signaling Protocol (Client/Host <-> sharedesk-server)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientToServer {
    /// Step 1: Announce this node's Ed25519 public key and metadata.
    Hello {
        device_id: DeviceId,
        public_key_b64: String,
        hostname: String,
        os: PlatformOs,
        account_token: Option<String>,
    },
    /// Step 2: Prove ownership of the private key by signing the server's nonce.
    AuthProof {
        signature_b64: String,
    },
    Heartbeat,
    /// Viewer requests a remote desktop session with `target_id`.
    RequestSession {
        target_id: DeviceId,
        access_password: String,
        quality: StreamQuality,
    },
    /// Host accepts an incoming session request (after validating password or user click).
    AcceptSession {
        session_id: Uuid,
    },
    /// Host rejects an incoming session request.
    RejectSession {
        session_id: Uuid,
        reason: String,
    },
    /// WebRTC SDP Offer forwarded via server to the peer.
    SdpOffer {
        session_id: Uuid,
        sdp: String,
    },
    /// WebRTC SDP Answer forwarded via server to the peer.
    SdpAnswer {
        session_id: Uuid,
        sdp: String,
    },
    /// Trickle ICE candidate forwarded via server to the peer.
    IceCandidate {
        session_id: Uuid,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    EndSession {
        session_id: Uuid,
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToClient {
    AuthChallenge {
        nonce_b64: String,
    },
    Registered {
        device_id: DeviceId,
        ice_servers: Vec<IceServerConfig>,
    },
    HeartbeatAck,
    /// Delivered to the target Host when a Viewer wants to connect.
    IncomingSession {
        session_id: Uuid,
        from_device_id: DeviceId,
        from_hostname: String,
        access_password: String,
        quality: StreamQuality,
    },
    /// Delivered to the Viewer once the Host accepts (contains peer's verified public key).
    SessionAccepted {
        session_id: Uuid,
        host_device_id: DeviceId,
    },
    SessionRejected {
        session_id: Uuid,
        reason: String,
    },
    SdpOffer {
        session_id: Uuid,
        from_device_id: DeviceId,
        sdp: String,
    },
    SdpAnswer {
        session_id: Uuid,
        from_device_id: DeviceId,
        sdp: String,
    },
    IceCandidate {
        session_id: Uuid,
        from_device_id: DeviceId,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    SessionEnded {
        session_id: Uuid,
        reason: String,
    },
    Error {
        message: String,
    },
}

