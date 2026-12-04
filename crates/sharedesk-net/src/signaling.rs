use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use sharedesk_proto::{
    ClientToServer, DeviceId, DeviceIdentity, IceServerConfig, PlatformOs, ServerToClient,
};

#[derive(Clone)]
pub struct SignalingHandle {
    tx: mpsc::UnboundedSender<ClientToServer>,
}

impl SignalingHandle {
    pub fn send(&self, msg: ClientToServer) -> Result<()> {
        self.tx
            .send(msg)
            .map_err(|_| anyhow::anyhow!("signaling connection closed"))
    }
}

pub struct SignalingClient {
    pub device_id: DeviceId,
    pub ice_servers: Vec<IceServerConfig>,
    pub handle: SignalingHandle,
    pub events: mpsc::UnboundedReceiver<ServerToClient>,
}

impl SignalingClient {
    /// Connect to `sharedesk-server`'s `/ws` endpoint, complete Ed25519 challenge-response
    /// authentication, and start background reader/writer + heartbeat tasks.
    pub async fn connect(
        server_http_url: &str,
        identity: &DeviceIdentity,
        hostname: String,
        account_token: Option<String>,
    ) -> Result<Self> {
        let ws_url = http_to_ws_url(server_http_url);
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .with_context(|| format!("failed to connect signaling WebSocket at {ws_url}"))?;

        // Step 1: Send Hello
        let hello = ClientToServer::Hello {
            device_id: identity.device_id(),
            public_key_b64: identity.public_key_b64(),
            hostname,
            os: PlatformOs::current(),
            account_token,
        };
        ws_stream
            .send(Message::Text(serde_json::to_string(&hello)?))
            .await?;

        // Step 2: Receive AuthChallenge
        let nonce_b64 = match recv_server_msg(&mut ws_stream).await? {
            ServerToClient::AuthChallenge { nonce_b64 } => nonce_b64,
            ServerToClient::Error { message } => bail!("server rejected hello: {message}"),
            other => bail!("unexpected server handshake message: {other:?}"),
        };

        // Step 3: Sign challenge and send AuthProof
        let signature_b64 = identity.sign_challenge(&nonce_b64);
        let proof = ClientToServer::AuthProof { signature_b64 };
        ws_stream
            .send(Message::Text(serde_json::to_string(&proof)?))
            .await?;

        // Step 4: Expect Registered { device_id, ice_servers }
        let (device_id, ice_servers) = match recv_server_msg(&mut ws_stream).await? {
            ServerToClient::Registered {
                device_id,
                ice_servers,
            } => (device_id, ice_servers),
            ServerToClient::Error { message } => bail!("server auth failed: {message}"),
            other => bail!("unexpected post-auth message: {other:?}"),
        };

        info!(%device_id, "authenticated with ShareDesk signaling server");

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientToServer>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<ServerToClient>();

        let (mut ws_tx, mut ws_rx) = ws_stream.split();

        // Writer + heartbeat loop
        tokio::spawn(async move {
            let mut hb = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    Some(msg) = out_rx.recv() => {
                        match serde_json::to_string(&msg) {
                            Ok(text) => {
                                if ws_tx.send(Message::Text(text)).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => warn!("failed to encode signaling msg: {err}"),
                        }
                    }
                    _ = hb.tick() => {
                        if let Ok(text) = serde_json::to_string(&ClientToServer::Heartbeat) {
                            if ws_tx.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    else => break,
                }
            }
        });

        // Reader loop
        tokio::spawn(async move {
            while let Some(Ok(frame)) = ws_rx.next().await {
                match frame {
                    Message::Text(text) => match serde_json::from_str::<ServerToClient>(&text) {
                        Ok(ServerToClient::HeartbeatAck) => debug!("heartbeat ack"),
                        Ok(msg) => {
                            if in_tx.send(msg).is_err() {
                                break;
                            }
                        }
                        Err(err) => warn!("invalid server signaling json: {err}"),
                    },
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        });

        Ok(Self {
            device_id,
            ice_servers,
            handle: SignalingHandle { tx: out_tx },
            events: in_rx,
        })
    }
}

async fn recv_server_msg<S>(stream: &mut S) -> Result<ServerToClient>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    while let Some(frame) = stream.next().await {
        match frame? {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Close(_) => bail!("server closed WebSocket during handshake"),
            _ => continue,
        }
    }
    bail!("unexpected EOF during signaling handshake")
}

pub fn http_to_ws_url(server_http_url: &str) -> String {
    let trimmed = server_http_url.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        if trimmed.ends_with("/ws") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/ws")
        }
    } else {
        format!("ws://{trimmed}/ws")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_https_domain_to_wss() {
        assert_eq!(
            http_to_ws_url("https://sharedesk.mirx.com.ar"),
            "wss://sharedesk.mirx.com.ar/ws"
        );
        assert_eq!(
            http_to_ws_url("https://sharedesk.mirx.com.ar/"),
            "wss://sharedesk.mirx.com.ar/ws"
        );
        assert_eq!(
            http_to_ws_url("http://192.168.1.59:8443"),
            "ws://192.168.1.59:8443/ws"
        );
    }
}

