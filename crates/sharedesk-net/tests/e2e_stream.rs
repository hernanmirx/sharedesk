use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::time::timeout;

use sharedesk_net::{
    AccountClient, HostSession, HostSessionConfig, SignalingClient, TransferStatus, ViewerSession,
};
use sharedesk_proto::{
    BindDeviceRequest, ClientToServer, DeviceIdentity, PlatformOs, ServerToClient, StreamQuality,
};
use sharedesk_server::db::Database;
use sharedesk_server::state::AppState;

#[tokio::test]
async fn full_account_signaling_and_webrtc_h264_streaming_e2e() {
    let temp_root = std::env::temp_dir().join(format!("sharedesk-e2e-{}", uuid::Uuid::new_v4()));
    let host_dl_dir = temp_root.join("host-downloads");
    let viewer_dl_dir = temp_root.join("viewer-downloads");
    std::fs::create_dir_all(&temp_root).unwrap();

    // 1. Start real sharedesk-server on ephemeral port
    let db = Database::open_in_memory().expect("in-memory sqlite");
    let state = Arc::new(AppState::new(db, vec![]));
    let app = sharedesk_server::build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // 2. Register user account, login, and bind Host 9-digit device ID
    let api = AccountClient::new(&base_url);
    let reg = api
        .register(
            "demo@sharedesk.local".into(),
            "Demo User".into(),
            "supersecret123".into(),
        )
        .await
        .expect("register account");

    let login = api
        .login("demo@sharedesk.local".into(), "supersecret123".into())
        .await
        .expect("login account");
    assert_eq!(login.profile.email, reg.profile.email);

    let host_identity = DeviceIdentity::generate();
    let viewer_identity = DeviceIdentity::generate();

    api.bind_device(
        &login.token,
        BindDeviceRequest {
            device_id: host_identity.device_id(),
            public_key_b64: host_identity.public_key_b64(),
            alias: "Workstation-Test".into(),
            os: PlatformOs::current(),
        },
    )
    .await
    .expect("bind host device");

    // 3. Connect Host & Viewer to WebSocket signaling with Ed25519 challenge-response
    let mut host_sig = SignalingClient::connect(
        &base_url,
        &host_identity,
        "HostPC".into(),
        Some(login.token.clone()),
    )
    .await
    .expect("host signaling auth");

    let mut viewer_sig =
        SignalingClient::connect(&base_url, &viewer_identity, "ViewerPC".into(), None)
            .await
            .expect("viewer signaling auth");

    let devices = api.list_devices(&login.token).await.expect("list devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].device_id, host_identity.device_id());
    assert!(devices[0].online);

    let directory = api.directory().await.expect("global directory");
    assert!(directory
        .iter()
        .any(|h| h.device_id == host_identity.device_id() && h.hostname == "HostPC"));
    assert!(directory
        .iter()
        .any(|h| h.device_id == viewer_identity.device_id() && h.hostname == "ViewerPC"));

    // 4. Viewer requests session to Host's 9-digit ID
    let quality = StreamQuality {
        target_fps: 30,
        bitrate_kbps: 2_500,
        max_width: 320,
        max_height: 240,
        prefer_hardware: false,
        enable_audio: true,
        ..Default::default()
    };
    viewer_sig
        .handle
        .send(ClientToServer::RequestSession {
            target_id: host_identity.device_id(),
            access_password: "TESTPW".into(),
            quality: quality.clone(),
        })
        .unwrap();

    let session_id = match timeout(Duration::from_secs(5), host_sig.events.recv())
        .await
        .expect("timeout waiting for IncomingSession")
        .unwrap()
    {
        ServerToClient::IncomingSession {
            session_id,
            access_password,
            ..
        } => {
            assert_eq!(access_password, "TESTPW");
            session_id
        }
        other => panic!("unexpected host event: {other:?}"),
    };

    host_sig
        .handle
        .send(ClientToServer::AcceptSession { session_id })
        .unwrap();

    let host_session = HostSession::start(
        HostSessionConfig {
            session_id,
            quality,
            ice_servers: vec![],
            force_synthetic_capture: true,
            download_dir: Some(host_dl_dir.clone()),
        },
        host_sig.handle.clone(),
    )
    .await
    .expect("start HostSession");

    match timeout(Duration::from_secs(5), viewer_sig.events.recv())
        .await
        .expect("timeout waiting for SessionAccepted")
        .unwrap()
    {
        ServerToClient::SessionAccepted {
            session_id: sid, ..
        } => assert_eq!(sid, session_id),
        other => panic!("unexpected viewer event: {other:?}"),
    }

    let viewer_session = ViewerSession::new_with_options(
        session_id,
        vec![],
        viewer_sig.handle.clone(),
        true,
        Some(viewer_dl_dir.clone()),
    )
    .await
    .expect("start ViewerSession");

    // 5. Pump signaling until Viewer receives H.264 video, Opus audio, AND DisplayList(2 monitors)
    let viewer_shared = Arc::clone(&viewer_session.shared);
    let result = timeout(Duration::from_secs(12), async {
        loop {
            tokio::select! {
                Some(ev) = viewer_sig.events.recv() => {
                    match ev {
                        ServerToClient::SdpOffer { sdp, .. } => {
                            viewer_session.handle_offer(sdp).await.unwrap();
                        }
                        ServerToClient::IceCandidate { candidate, sdp_mid, sdp_mline_index, .. } => {
                            let _ = viewer_session.add_ice_candidate(candidate, sdp_mid, sdp_mline_index).await;
                        }
                        _ => {}
                    }
                }
                Some(ev) = host_sig.events.recv() => {
                    match ev {
                        ServerToClient::SdpAnswer { sdp, .. } => {
                            host_session.apply_answer(sdp).await.unwrap();
                        }
                        ServerToClient::IceCandidate { candidate, sdp_mid, sdp_mline_index, .. } => {
                            let _ = host_session.add_ice_candidate(candidate, sdp_mid, sdp_mline_index).await;
                        }
                        _ => {}
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    let st = viewer_shared.lock().unwrap();
                    if st.stats.frames_received >= 3
                        && st.stats.audio_packets_received >= 3
                        && st.displays.len() == 2
                        && st.latest_frame.is_some()
                    {
                        break (
                            st.stats.frames_received,
                            st.stats.audio_packets_received,
                            st.latest_frame.as_ref().unwrap().width,
                            st.latest_frame.as_ref().unwrap().height,
                        );
                    }
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        let st = viewer_shared.lock().unwrap();
        panic!(
            "timed out waiting for WebRTC H.264 + Opus + DisplayList (video={}, audio={}, displays={}, state={})",
            st.stats.frames_received, st.stats.audio_packets_received, st.displays.len(), st.stats.connection_state
        );
    });

    assert!(result.0 >= 3);
    assert!(result.1 >= 3);
    assert_eq!(result.2, 320);
    assert_eq!(result.3, 240);

    // 6. Test live Multi-Monitor switching (Monitor 0 -> Monitor 1) and verify video keeps decoding!
    let frames_before_switch = viewer_shared.lock().unwrap().stats.frames_received;
    viewer_session.select_display(1).await;
    timeout(Duration::from_secs(6), async {
        loop {
            let st = viewer_shared.lock().unwrap();
            if st.active_display == 1 && st.stats.frames_received >= frames_before_switch + 3 {
                break;
            }
            drop(st);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for live multi-monitor switch + resumed video decoding on display 1");

    // 7. Test Bidirectional File Transfer over `sharedesk-files` DataChannel with SHA-256 verification
    let payload_v2h: Vec<u8> = (0..(96 * 1024)).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let v2h_src = temp_root.join("upload_from_viewer.bin");
    std::fs::write(&v2h_src, &payload_v2h).unwrap();

    let v2h_id = viewer_session
        .send_file(v2h_src)
        .await
        .expect("viewer send_file");

    let saved_on_host = timeout(Duration::from_secs(5), async {
        loop {
            let found = viewer_shared
                .lock()
                .unwrap()
                .transfers
                .iter()
                .find(|r| r.transfer_id == v2h_id)
                .and_then(|r| match &r.status {
                    TransferStatus::Completed {
                        saved_path,
                        verified,
                    } => Some((saved_path.clone(), *verified)),
                    TransferStatus::Failed(e) => panic!("viewer->host transfer failed: {e}"),
                    TransferStatus::InProgress => None,
                });
            if let Some(res) = found {
                break res;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for viewer->host file transfer ack");

    assert!(saved_on_host.1, "viewer->host SHA-256 must verify");
    let host_bytes = std::fs::read(saved_on_host.0.unwrap()).unwrap();
    assert_eq!(host_bytes, payload_v2h);

    // Reverse direction: Host -> Viewer
    let payload_h2v: Vec<u8> = (0..(48 * 1024)).map(|i| ((i * 17 + 13) % 239) as u8).collect();
    let h2v_src = temp_root.join("download_from_host.bin");
    std::fs::write(&h2v_src, &payload_h2v).unwrap();

    let h2v_id = host_session
        .send_file(h2v_src)
        .await
        .expect("host send_file");

    let saved_on_viewer = timeout(Duration::from_secs(5), async {
        loop {
            let found = host_session
                .file_state
                .lock()
                .unwrap()
                .records
                .iter()
                .find(|r| r.transfer_id == h2v_id)
                .and_then(|r| match &r.status {
                    TransferStatus::Completed {
                        saved_path,
                        verified,
                    } => Some((saved_path.clone(), *verified)),
                    TransferStatus::Failed(e) => panic!("host->viewer transfer failed: {e}"),
                    TransferStatus::InProgress => None,
                });
            if let Some(res) = found {
                break res;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for host->viewer file transfer ack");

    assert!(saved_on_viewer.1, "host->viewer SHA-256 must verify");
    let viewer_bytes = std::fs::read(saved_on_viewer.0.unwrap()).unwrap();
    assert_eq!(viewer_bytes, payload_h2v);

    viewer_session.close().await;
    host_session.close().await;
    server_task.abort();
    let _ = std::fs::remove_dir_all(&temp_root);
}
