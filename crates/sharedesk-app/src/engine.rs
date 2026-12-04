use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use tracing::{info, warn};
use uuid::Uuid;

use sharedesk_net::{
    AccountClient, HostSession, HostSessionConfig, SignalingClient, SignalingHandle,
    ViewerSession, ViewerSharedState,
};
use sharedesk_proto::{
    hash_access_secret, AccountProfile, BindDeviceRequest, ClientToServer, DeviceId,
    DeviceIdentity, DeviceRecord, IceServerConfig, InputEvent, PlatformOs, ServerToClient,
    StreamQuality,
};

#[derive(Debug)]
pub enum UiCommand {
    ConnectServer {
        server_url: String,
    },
    ConnectToPeer {
        target_id: DeviceId,
        password: String,
        quality: StreamQuality,
    },
    DisconnectViewer,
    DisconnectAllHosts,
    SendInput(InputEvent),
    SendClipboard(String),
    SetAudioMuted(bool),
    SelectDisplay(usize),
    SendFileToHost(PathBuf),
    UpdatePasswords {
        temp_password: String,
        unattended_hash: Option<String>,
    },
    AccountLogin {
        server_url: String,
        email: String,
        password: String,
    },
    AccountRegister {
        server_url: String,
        email: String,
        display_name: String,
        password: String,
    },
    RefreshDevices {
        server_url: String,
        token: String,
    },
    BindCurrentDevice {
        server_url: String,
        token: String,
        alias: String,
    },
}

#[derive(Debug)]
pub enum EngineEvent {
    ServerConnected {
        device_id: DeviceId,
        ice_count: usize,
    },
    ServerError(String),
    StatusNotice(String),
    HostSessionCount(usize),
    ViewerStarted {
        host_device_id: DeviceId,
        shared: Arc<Mutex<ViewerSharedState>>,
    },
    ViewerEnded(String),
    AccountAuthenticated {
        token: String,
        profile: AccountProfile,
    },
    AccountError(String),
    DevicesLoaded(Vec<DeviceRecord>),
}

pub struct EngineConfig {
    pub server_url: String,
    pub config_path: PathBuf,
    pub identity: DeviceIdentity,
    pub identity_path: PathBuf,
    pub temp_password: String,
    pub force_synthetic: bool,
}

pub struct EngineHandle {
    pub cmd_tx: mpsc::UnboundedSender<UiCommand>,
    pub evt_rx: Mutex<mpsc::UnboundedReceiver<EngineEvent>>,
}

impl EngineHandle {
    pub fn spawn(cfg: EngineConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(run_engine_loop(cfg, cmd_rx, evt_tx));
        });

        Self {
            cmd_tx,
            evt_rx: Mutex::new(evt_rx),
        }
    }

    pub fn send(&self, cmd: UiCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn drain_events(&self) -> Vec<EngineEvent> {
        let mut out = Vec::new();
        if let Ok(mut rx) = self.evt_rx.lock() {
            while let Ok(ev) = rx.try_recv() {
                out.push(ev);
            }
        }
        out
    }
}

pub async fn run_engine_loop(
    mut cfg: EngineConfig,
    mut cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    evt_tx: mpsc::UnboundedSender<EngineEvent>,
) {
    let mut temp_password = cfg.temp_password.clone();
    let mut unattended_hash = cfg.identity.unattended_password_hash.clone();
    let mut account_token: Option<String> = None;

    let mut sig_handle: Option<SignalingHandle> = None;
    let mut sig_events: Option<mpsc::UnboundedReceiver<ServerToClient>> = None;
    let mut ice_servers: Vec<IceServerConfig> = Vec::new();

    let mut host_sessions: HashMap<Uuid, HostSession> = HashMap::new();
    let mut active_viewer: Option<ViewerSession> = None;

    let hostname_str = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "ShareDesk-Node".into());

    // Initial connection attempt
    connect_signaling(
        &cfg.server_url,
        &cfg.identity,
        &hostname_str,
        account_token.clone(),
        &mut sig_handle,
        &mut sig_events,
        &mut ice_servers,
        &evt_tx,
    )
    .await;

    loop {
        tokio::select! {
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    UiCommand::ConnectServer { server_url } => {
                        cfg.server_url = server_url.trim().to_string();
                        crate::config::AppConfig {
                            server_url: cfg.server_url.clone(),
                        }
                        .save(&cfg.config_path);
                        connect_signaling(
                            &cfg.server_url,
                            &cfg.identity,
                            &hostname_str,
                            account_token.clone(),
                            &mut sig_handle,
                            &mut sig_events,
                            &mut ice_servers,
                            &evt_tx,
                        ).await;
                    }

                    UiCommand::UpdatePasswords { temp_password: tp, unattended_hash: uh } => {
                        temp_password = tp;
                        unattended_hash = uh.clone();
                        cfg.identity.unattended_password_hash = uh;
                        let _ = cfg.identity.save(&cfg.identity_path);
                    }

                    UiCommand::ConnectToPeer { target_id, password, quality } => {
                        if let Some(handle) = &sig_handle {
                            if let Err(err) = handle.send(ClientToServer::RequestSession {
                                target_id,
                                access_password: password,
                                quality,
                            }) {
                                let _ = evt_tx.send(EngineEvent::ServerError(err.to_string()));
                            } else {
                                let _ = evt_tx.send(EngineEvent::StatusNotice(format!(
                                    "Solicitando conexión a {}...",
                                    target_id
                                )));
                            }
                        } else {
                            let _ = evt_tx.send(EngineEvent::ServerError(
                                "No conectado al servidor de señalización".into(),
                            ));
                        }
                    }

                    UiCommand::DisconnectViewer => {
                        if let Some(viewer) = active_viewer.take() {
                            viewer.close().await;
                            let _ = evt_tx.send(EngineEvent::ViewerEnded("Desconectado por el usuario".into()));
                        }
                    }

                    UiCommand::DisconnectAllHosts => {
                        for (sid, host) in host_sessions.drain() {
                            if let Some(h) = &sig_handle {
                                let _ = h.send(ClientToServer::EndSession {
                                    session_id: sid,
                                    reason: Some("host closed session".into()),
                                });
                            }
                            host.close().await;
                        }
                        let _ = evt_tx.send(EngineEvent::HostSessionCount(0));
                    }

                    UiCommand::SendInput(ev) => {
                        if let Some(viewer) = &active_viewer {
                            viewer.send_input(ev).await;
                        }
                    }

                    UiCommand::SendClipboard(text) => {
                        if let Some(viewer) = &active_viewer {
                            viewer.send_clipboard(text).await;
                        }
                    }

                    UiCommand::SetAudioMuted(muted) => {
                        if let Some(viewer) = &active_viewer {
                            viewer.set_muted(muted);
                        }
                    }

                    UiCommand::SelectDisplay(index) => {
                        if let Some(viewer) = &active_viewer {
                            viewer.select_display(index).await;
                        }
                    }

                    UiCommand::SendFileToHost(path) => {
                        if let Some(viewer) = &active_viewer {
                            match viewer.send_file(path).await {
                                Ok(_) => {
                                    let _ = evt_tx.send(EngineEvent::StatusNotice(
                                        "Archivo enviado al equipo remoto (verificando SHA-256)...".into(),
                                    ));
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(EngineEvent::ServerError(format!(
                                        "Error al enviar archivo: {err}"
                                    )));
                                }
                            }
                        }
                    }

                    UiCommand::AccountLogin { server_url, email, password } => {
                        let api = AccountClient::new(server_url);
                        match api.login(email, password).await {
                            Ok(auth) => {
                                account_token = Some(auth.token.clone());
                                let _ = evt_tx.send(EngineEvent::AccountAuthenticated {
                                    token: auth.token.clone(),
                                    profile: auth.profile,
                                });
                                if let Ok(devices) = api.list_devices(&auth.token).await {
                                    let _ = evt_tx.send(EngineEvent::DevicesLoaded(devices));
                                }
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::AccountError(err.to_string()));
                            }
                        }
                    }

                    UiCommand::AccountRegister { server_url, email, display_name, password } => {
                        let api = AccountClient::new(server_url);
                        match api.register(email, display_name, password).await {
                            Ok(auth) => {
                                account_token = Some(auth.token.clone());
                                let _ = evt_tx.send(EngineEvent::AccountAuthenticated {
                                    token: auth.token.clone(),
                                    profile: auth.profile,
                                });
                                let _ = evt_tx.send(EngineEvent::DevicesLoaded(Vec::new()));
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::AccountError(err.to_string()));
                            }
                        }
                    }

                    UiCommand::RefreshDevices { server_url, token } => {
                        let api = AccountClient::new(server_url);
                        match api.list_devices(&token).await {
                            Ok(devices) => {
                                let _ = evt_tx.send(EngineEvent::DevicesLoaded(devices));
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::AccountError(err.to_string()));
                            }
                        }
                    }

                    UiCommand::BindCurrentDevice { server_url, token, alias } => {
                        let api = AccountClient::new(server_url);
                        let req = BindDeviceRequest {
                            device_id: cfg.identity.device_id(),
                            public_key_b64: cfg.identity.public_key_b64(),
                            alias: if alias.trim().is_empty() {
                                hostname_str.clone()
                            } else {
                                alias
                            },
                            os: PlatformOs::current(),
                        };
                        match api.bind_device(&token, req).await {
                            Ok(()) => {
                                let _ = evt_tx.send(EngineEvent::StatusNotice(
                                    "Equipo vinculado a tu cuenta correctamente".into(),
                                ));
                                if let Ok(devices) = api.list_devices(&token).await {
                                    let _ = evt_tx.send(EngineEvent::DevicesLoaded(devices));
                                }
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::AccountError(err.to_string()));
                            }
                        }
                    }
                }
            }

            Some(server_msg) = async {
                match sig_events.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match server_msg {
                    ServerToClient::IncomingSession {
                        session_id,
                        from_device_id,
                        from_hostname,
                        access_password,
                        quality,
                    } => {
                        let matches_temp = !temp_password.is_empty()
                            && access_password.trim().eq_ignore_ascii_case(&temp_password);
                        let matches_unattended = unattended_hash
                            .as_deref()
                            .map(|h| h == hash_access_secret(access_password.trim()))
                            .unwrap_or(false);

                        if matches_temp || matches_unattended {
                            info!(%session_id, from = %from_device_id, "accepting authenticated incoming session");
                            if let Some(handle) = &sig_handle {
                                let _ = handle.send(ClientToServer::AcceptSession { session_id });
                                let host_cfg = HostSessionConfig {
                                    session_id,
                                    quality,
                                    ice_servers: ice_servers.clone(),
                                    force_synthetic_capture: cfg.force_synthetic,
                                    download_dir: None,
                                };
                                match HostSession::start(host_cfg, handle.clone()).await {
                                    Ok(host) => {
                                        host_sessions.insert(session_id, host);
                                        let _ = evt_tx.send(EngineEvent::HostSessionCount(host_sessions.len()));
                                        let _ = evt_tx.send(EngineEvent::StatusNotice(format!(
                                            "Sesión entrante activa desde {} ({})",
                                            from_hostname, from_device_id
                                        )));
                                    }
                                    Err(err) => {
                                        warn!("failed to start HostSession: {err}");
                                        let _ = handle.send(ClientToServer::RejectSession {
                                            session_id,
                                            reason: format!("host init failed: {err}"),
                                        });
                                    }
                                }
                            }
                        } else if let Some(handle) = &sig_handle {
                            warn!(%session_id, from = %from_device_id, "rejected incoming session: wrong password");
                            let _ = handle.send(ClientToServer::RejectSession {
                                session_id,
                                reason: "Contraseña de acceso incorrecta".into(),
                            });
                        }
                    }

                    ServerToClient::SessionAccepted { session_id, host_device_id } => {
                        if let Some(handle) = &sig_handle {
                            match ViewerSession::new(session_id, ice_servers.clone(), handle.clone()).await {
                                Ok(viewer) => {
                                    let shared = Arc::clone(&viewer.shared);
                                    active_viewer = Some(viewer);
                                    let _ = evt_tx.send(EngineEvent::ViewerStarted {
                                        host_device_id,
                                        shared,
                                    });
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(EngineEvent::ServerError(format!(
                                        "WebRTC viewer init failed: {err}"
                                    )));
                                }
                            }
                        }
                    }

                    ServerToClient::SessionRejected { reason, .. } => {
                        let _ = evt_tx.send(EngineEvent::ServerError(format!(
                            "Conexión rechazada: {reason}"
                        )));
                    }

                    ServerToClient::SdpOffer { session_id, sdp, .. } => {
                        if let Some(viewer) = &active_viewer {
                            if viewer.session_id == session_id {
                                if let Err(err) = viewer.handle_offer(sdp).await {
                                    let _ = evt_tx.send(EngineEvent::ServerError(format!(
                                        "SDP offer error: {err}"
                                    )));
                                }
                            }
                        }
                    }

                    ServerToClient::SdpAnswer { session_id, sdp, .. } => {
                        if let Some(host) = host_sessions.get(&session_id) {
                            if let Err(err) = host.apply_answer(sdp).await {
                                warn!("host apply_answer error: {err}");
                            }
                        }
                    }

                    ServerToClient::IceCandidate {
                        session_id,
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                        ..
                    } => {
                        if let Some(viewer) = &active_viewer {
                            if viewer.session_id == session_id {
                                let _ = viewer
                                    .add_ice_candidate(candidate.clone(), sdp_mid.clone(), sdp_mline_index)
                                    .await;
                            }
                        }
                        if let Some(host) = host_sessions.get(&session_id) {
                            let _ = host
                                .add_ice_candidate(candidate, sdp_mid, sdp_mline_index)
                                .await;
                        }
                    }

                    ServerToClient::SessionEnded { session_id, reason } => {
                        if let Some(host) = host_sessions.remove(&session_id) {
                            host.close().await;
                            let _ = evt_tx.send(EngineEvent::HostSessionCount(host_sessions.len()));
                        }
                        if let Some(viewer) = active_viewer.take() {
                            if viewer.session_id == session_id {
                                viewer.close().await;
                                let _ = evt_tx.send(EngineEvent::ViewerEnded(reason));
                            } else {
                                active_viewer = Some(viewer);
                            }
                        }
                    }

                    ServerToClient::Error { message } => {
                        let _ = evt_tx.send(EngineEvent::ServerError(message));
                    }

                    _ => {}
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_signaling(
    server_url: &str,
    identity: &DeviceIdentity,
    hostname: &str,
    account_token: Option<String>,
    sig_handle: &mut Option<SignalingHandle>,
    sig_events: &mut Option<mpsc::UnboundedReceiver<ServerToClient>>,
    ice_servers: &mut Vec<IceServerConfig>,
    evt_tx: &mpsc::UnboundedSender<EngineEvent>,
) {
    match SignalingClient::connect(server_url, identity, hostname.to_string(), account_token).await
    {
        Ok(client) => {
            *ice_servers = client.ice_servers;
            *sig_handle = Some(client.handle);
            *sig_events = Some(client.events);
            let _ = evt_tx.send(EngineEvent::ServerConnected {
                device_id: client.device_id,
                ice_count: ice_servers.len(),
            });
        }
        Err(err) => {
            *sig_handle = None;
            *sig_events = None;
            let _ = evt_tx.send(EngineEvent::ServerError(format!(
                "No se pudo conectar al servidor ({server_url}): {err:#}"
            )));
        }
    }
}

