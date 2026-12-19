use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{info, warn};
use uuid::Uuid;

use sharedesk_net::{
    AccountClient, HostSession, HostSessionConfig, SignalingClient, SignalingHandle,
    ViewerSession, ViewerSharedState,
};
use sharedesk_proto::{
    hash_access_secret, AccountProfile, BindDeviceRequest, ClientToServer, DeviceId,
    DeviceIdentity, DeviceRecord, DirectoryEntry, IceServerConfig, InputEvent, PlatformOs,
    ServerToClient, StreamQuality,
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
    UpdateTempPassword {
        temp_password: String,
    },
    UpdateUnattendedPassword {
        unattended_hash: Option<String>,
    },
    ResetWaylandPortal,
    #[allow(dead_code)]
    EnableLinuxKmsLockScreen,
    #[allow(dead_code)]
    InstallWindowsService,
    #[allow(dead_code)]
    UninstallWindowsService,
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
    RefreshDirectory {
        server_url: String,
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
    ServerDisconnected(String),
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
    DirectoryLoaded(Vec<DirectoryEntry>),
    DirectoryError(String),
}

pub struct EngineConfig {
    pub server_url: String,
    pub config_dir: PathBuf,
    pub config_path: PathBuf,
    pub identity: DeviceIdentity,
    pub identity_path: PathBuf,
    pub display_host_id: DeviceId,
    pub temp_password: String,
    pub force_synthetic: bool,
    pub host_managed_by_service: bool,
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
    // Keep CPU, Tokio timers, and sockets active even while the Host screen is locked
    let _keep_awake_guard = crate::keep_awake::start_host_keep_awake();

    // On Linux Wayland, pre-open & cache the persistent ScreenCast portal session immediately
    // at startup (while unlocked) so PipeWire monitor node IDs remain valid even after screen lock!
    #[cfg(target_os = "linux")]
    if !cfg.force_synthetic && !cfg.host_managed_by_service {
        sharedesk_capture::wayland_portal::prewarm_wayland_portal();
    }

    let mut temp_password = cfg.temp_password.clone();
    let mut unattended_hash = cfg.identity.unattended_password_hash.clone();
    let mut account_token: Option<String> = None;

    let mut sig_handle: Option<SignalingHandle> = None;
    let mut sig_events: Option<mpsc::UnboundedReceiver<ServerToClient>> = None;
    let mut ice_servers: Vec<IceServerConfig> = Vec::new();
    let mut reconnect_attempt: u32;

    let mut host_sessions: HashMap<Uuid, HostSession> = HashMap::new();
    let (host_cleanup_tx, mut host_cleanup_rx) = mpsc::unbounded_channel::<Uuid>();
    let mut active_viewer: Option<ViewerSession> = None;
    let mut pending_connect: Option<(DeviceId, tokio::time::Instant)> = None;

    let hostname_str = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "ShareDesk-Node".into());

    // Initial signaling connection
    if connect_signaling(
        &cfg.server_url,
        &cfg.identity,
        cfg.display_host_id,
        &hostname_str,
        account_token.clone(),
        &mut sig_handle,
        &mut sig_events,
        &mut ice_servers,
        &evt_tx,
        true,
    )
    .await
    {
        reconnect_attempt = 0;
    } else {
        reconnect_attempt = 1;
    }

    loop {
        let reconnect_delay = Duration::from_millis(match reconnect_attempt {
            0 | 1 => 2_000,
            2 => 4_000,
            3 => 7_000,
            _ => 10_000,
        });

        tokio::select! {
            // 1. Automatic 24/7 signaling reconnection whenever disconnected
            _ = async {
                if sig_handle.is_none() {
                    tokio::time::sleep(reconnect_delay).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                info!(attempt = reconnect_attempt + 1, server = %cfg.server_url, "reconnecting to ShareDesk signaling server...");
                if connect_signaling(
                    &cfg.server_url,
                    &cfg.identity,
                    cfg.display_host_id,
                    &hostname_str,
                    account_token.clone(),
                    &mut sig_handle,
                    &mut sig_events,
                    &mut ice_servers,
                    &evt_tx,
                    false,
                ).await {
                    reconnect_attempt = 0;
                } else {
                    reconnect_attempt = reconnect_attempt.saturating_add(1);
                }
            }

            // 2. Reclaim dead/disconnected HostSessions automatically
            Some(closed_sid) = host_cleanup_rx.recv() => {
                if let Some(host) = host_sessions.remove(&closed_sid) {
                    host.close().await;
                    let _ = evt_tx.send(EngineEvent::HostSessionCount(host_sessions.len()));
                    info!(%closed_sid, remaining = host_sessions.len(), "cleaned up terminated HostSession");
                }
            }

            // 2b. Detect failed/ended viewer media sessions and report to UI
            _ = async {
                if active_viewer.is_some() {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                let stopped_reason = active_viewer.as_ref().and_then(|viewer| {
                    if viewer.is_stopped() {
                        Some(
                            viewer
                                .failure_reason()
                                .unwrap_or_else(|| "Conexión WebRTC finalizada".into()),
                        )
                    } else {
                        None
                    }
                });
                if let Some(reason) = stopped_reason {
                    if let Some(viewer) = active_viewer.take() {
                        viewer.close().await;
                    }
                    let _ = evt_tx.send(EngineEvent::ViewerEnded(reason));
                }
            }

            // 3. Connection request timeout watchdog
            _ = async {
                match pending_connect.map(|(_, deadline)| deadline) {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some((target_id, _)) = pending_connect.take() {
                    warn!(%target_id, "connection request timed out waiting for host response");
                    let _ = evt_tx.send(EngineEvent::ServerError(format!(
                        "Sin respuesta del equipo {} tras 12 s. Verifica que el ID esté en línea y que el host tenga ShareDesk abierto (sin otra instancia duplicada).",
                        target_id
                    )));
                }
            }

            // 4. UI & CLI commands
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    UiCommand::ConnectServer { server_url } => {
                        cfg.server_url = server_url.trim().to_string();
                        crate::config::AppConfig {
                            server_url: cfg.server_url.clone(),
                        }
                        .save(&cfg.config_path);
                        if connect_signaling(
                            &cfg.server_url,
                            &cfg.identity,
                            cfg.display_host_id,
                            &hostname_str,
                            account_token.clone(),
                            &mut sig_handle,
                            &mut sig_events,
                            &mut ice_servers,
                            &evt_tx,
                            true,
                        ).await {
                            reconnect_attempt = 0;
                        } else {
                            reconnect_attempt = 1;
                        }
                    }

                    UiCommand::UpdateTempPassword { temp_password: tp } => {
                        temp_password = tp.clone();
                        #[cfg(target_os = "windows")]
                        if cfg.host_managed_by_service {
                            crate::windows_service::sync_service_runtime_state(
                                &temp_password,
                                unattended_hash.as_deref(),
                            );
                        }
                    }

                    UiCommand::UpdateUnattendedPassword { unattended_hash: uh } => {
                        unattended_hash = uh.clone();
                        cfg.identity.unattended_password_hash = uh.clone();
                        let _ = cfg.identity.save(&cfg.identity_path);
                        #[cfg(target_os = "windows")]
                        if cfg.host_managed_by_service {
                            crate::windows_service::sync_service_runtime_state(
                                &temp_password,
                                uh.as_deref(),
                            );
                        }
                    }

                    UiCommand::EnableLinuxKmsLockScreen => {
                        #[cfg(target_os = "linux")]
                        {
                            let cmd = "set -e; FF=$(command -v ffmpeg); install -d -m 0755 /usr/local/lib/sharedesk; cp -f \"$FF\" /usr/local/lib/sharedesk/ffmpeg-kms; chmod 0755 /usr/local/lib/sharedesk/ffmpeg-kms; setcap cap_sys_admin+ep /usr/local/lib/sharedesk/ffmpeg-kms";
                            match std::process::Command::new("pkexec")
                                .args(["sh", "-c", cmd])
                                .status()
                            {
                                Ok(st) if st.success() => {
                                    let _ = evt_tx.send(EngineEvent::StatusNotice(
                                        "Captura de pantalla de bloqueo REAL (Linux KMS) activada correctamente.".into(),
                                    ));
                                }
                                _ => {
                                    let _ = evt_tx.send(EngineEvent::ServerError(
                                        "No se pudo activar por pkexec; ejecuta: sudo ./scripts/enable-linux-lockscreen.sh".into(),
                                    ));
                                }
                            }
                        }
                    }

                    UiCommand::ResetWaylandPortal => {
                        #[cfg(target_os = "linux")]
                        {
                            let _ = sharedesk_capture::wayland_portal::clear_restore_token();
                            sharedesk_capture::wayland_portal::prewarm_wayland_portal();
                            let _ = evt_tx.send(EngineEvent::StatusNotice(
                                "Selector de pantallas Wayland abierto: marca tus monitores para acceso permanente (incluso con pantalla bloqueada).".into(),
                            ));
                        }
                    }

                    UiCommand::InstallWindowsService => {
                        match crate::windows_service::install_windows_service(&cfg.config_dir) {
                            Ok(msg) => {
                                let _ = evt_tx.send(EngineEvent::StatusNotice(msg));
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::ServerError(err));
                            }
                        }
                    }

                    UiCommand::UninstallWindowsService => {
                        match crate::windows_service::uninstall_windows_service() {
                            Ok(msg) => {
                                let _ = evt_tx.send(EngineEvent::StatusNotice(msg));
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::ServerError(err));
                            }
                        }
                    }

                    UiCommand::ConnectToPeer { target_id, password, quality } => {
                        if let Some(handle) = &sig_handle {
                            match handle.send(ClientToServer::RequestSession {
                                target_id,
                                access_password: password,
                                quality,
                            }) {
                                Ok(()) => {
                                    pending_connect = Some((
                                        target_id,
                                        tokio::time::Instant::now() + Duration::from_secs(12),
                                    ));
                                    info!(%target_id, "requesting remote session");
                                    let _ = evt_tx.send(EngineEvent::StatusNotice(format!(
                                        "Solicitando conexión a {}...",
                                        target_id
                                    )));
                                }
                                Err(err) => {
                                    warn!(%target_id, "failed to send session request: {err}");
                                    let _ = evt_tx.send(EngineEvent::ServerError(err.to_string()));
                                }
                            }
                        } else {
                            let _ = evt_tx.send(EngineEvent::ServerError(
                                "Reconectando al servidor de señalización, intenta en unos segundos...".into(),
                            ));
                        }
                    }

                    UiCommand::DisconnectViewer => {
                        pending_connect = None;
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

                    UiCommand::RefreshDirectory { server_url } => {
                        let api = AccountClient::new(server_url);
                        match api.directory().await {
                            Ok(hosts) => {
                                let _ = evt_tx.send(EngineEvent::DirectoryLoaded(hosts));
                            }
                            Err(err) => {
                                let _ = evt_tx.send(EngineEvent::DirectoryError(err.to_string()));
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

            // 5. Server signaling stream (properly detects None when WebSocket closes!)
            maybe_server_msg = async {
                match sig_events.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(server_msg) = maybe_server_msg else {
                    warn!("signaling WebSocket disconnected; scheduling automatic reconnect");
                    sig_handle = None;
                    sig_events = None;
                    reconnect_attempt = 1;
                    let _ = evt_tx.send(EngineEvent::ServerDisconnected(
                        "Señalización desconectada — reconectando automáticamente...".into(),
                    ));
                    continue;
                };

                match server_msg {
                    ServerToClient::IncomingSession {
                        session_id,
                        from_device_id,
                        from_hostname,
                        access_password,
                        quality,
                    } => {
                        // Reload unattended hash and synced temporary password from disk if updated by GUI
                        if let Ok(disk_id) = DeviceIdentity::load_or_create(&cfg.identity_path) {
                            if disk_id.unattended_password_hash.is_some() {
                                unattended_hash = disk_id.unattended_password_hash;
                            }
                        }
                        if let Ok(synced_tp) =
                            std::fs::read_to_string(cfg.config_dir.join("temp_password.txt"))
                        {
                            let clean_tp = synced_tp.trim();
                            if !clean_tp.is_empty() {
                                temp_password = clean_tp.to_string();
                            }
                        }

                        let matches_temp = !temp_password.is_empty()
                            && access_password.trim().eq_ignore_ascii_case(&temp_password);
                        let matches_unattended = unattended_hash
                            .as_deref()
                            .map(|h| h == hash_access_secret(access_password.trim()))
                            .unwrap_or(false);

                        if matches_temp || matches_unattended {
                            info!(%session_id, from = %from_device_id, "accepting authenticated incoming session");
                            // Clean up any lingering sessions from the exact same peer or stale failed peers
                            if host_sessions.len() >= 4 {
                                let oldest = host_sessions.keys().next().copied();
                                if let Some(old_sid) = oldest {
                                    if let Some(old_host) = host_sessions.remove(&old_sid) {
                                        old_host.close().await;
                                    }
                                }
                            }

                            if let Some(handle) = &sig_handle {
                                let _ = handle.send(ClientToServer::AcceptSession { session_id });
                                let host_cfg = HostSessionConfig {
                                    session_id,
                                    quality,
                                    ice_servers: ice_servers.clone(),
                                    force_synthetic_capture: cfg.force_synthetic,
                                    download_dir: None,
                                };
                                match HostSession::start_with_cleanup(
                                    host_cfg,
                                    handle.clone(),
                                    Some(host_cleanup_tx.clone()),
                                )
                                .await
                                {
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
                        pending_connect = None;
                        info!(%session_id, host = %host_device_id, "session accepted; starting viewer");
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

                    ServerToClient::SessionRejected { session_id, reason } => {
                        let target = pending_connect.take().map(|(id, _)| id);
                        warn!(%session_id, ?target, %reason, "session rejected");
                        let target_note = target
                            .map(|id| format!(" por {id}"))
                            .unwrap_or_default();
                        let _ = evt_tx.send(EngineEvent::ServerError(format!(
                            "Conexión rechazada{target_note}: {reason}"
                        )));
                    }

                    ServerToClient::SdpOffer { session_id, sdp, .. } => {
                        info!(%session_id, "received SDP offer from host");
                        if let Some(viewer) = &active_viewer {
                            if viewer.session_id == session_id {
                                if let Err(err) = viewer.handle_offer(sdp).await {
                                    warn!(%session_id, "SDP offer error: {err}");
                                    let _ = evt_tx.send(EngineEvent::ServerError(format!(
                                        "SDP offer error: {err}"
                                    )));
                                }
                            } else {
                                warn!(%session_id, active = %viewer.session_id, "ignoring SDP offer for another session");
                            }
                        } else {
                            warn!(%session_id, "ignoring SDP offer: no active viewer session");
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
                        pending_connect = None;
                        warn!(%message, "server error");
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
    display_host_id: DeviceId,
    hostname: &str,
    account_token: Option<String>,
    sig_handle: &mut Option<SignalingHandle>,
    sig_events: &mut Option<mpsc::UnboundedReceiver<ServerToClient>>,
    ice_servers: &mut Vec<IceServerConfig>,
    evt_tx: &mpsc::UnboundedSender<EngineEvent>,
    emit_error_banner: bool,
) -> bool {
    match SignalingClient::connect(server_url, identity, hostname.to_string(), account_token).await
    {
        Ok(client) => {
            *ice_servers = client.ice_servers;
            *sig_handle = Some(client.handle);
            *sig_events = Some(client.events);
            let _ = evt_tx.send(EngineEvent::ServerConnected {
                device_id: display_host_id,
                ice_count: ice_servers.len(),
            });
            true
        }
        Err(err) => {
            *sig_handle = None;
            *sig_events = None;
            if emit_error_banner {
                let _ = evt_tx.send(EngineEvent::ServerError(format!(
                    "No se pudo conectar al servidor ({server_url}): {err:#} (reintentando automáticamente...)"
                )));
            }
            false
        }
    }
}
