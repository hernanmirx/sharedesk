use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use bytes::Bytes;
use tokio::sync::RwLock;
use tracing::{info, warn};
use uuid::Uuid;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::MediaEngine;
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage as WebRtcDcMsg;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_connection_state::RTCIceConnectionState;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;

use sharedesk_audio::{create_default_audio_player, LowLatencyOpusDecoder};
use sharedesk_codec::{DecodedFrame, LowLatencyDecoder};
use sharedesk_proto::{
    ClientToServer, DataChannelMessage, DisplayInfo, HostTelemetry, IceServerConfig, InputEvent,
    VideoCodec,
};

use crate::file_transfer::{
    handle_incoming_file_msg, send_file_over_dc, FileTransferState, TransferRecord,
};
use crate::rtp_h264::{
    annex_b_contains_idr, annex_b_has_sps_pps, extract_sps_pps, H264RtpDepacketizer,
};
use crate::signaling::SignalingHandle;
use crate::webrtc_host::to_rtc_ice_servers;

#[derive(Debug, Clone, Default)]
pub struct ViewerStats {
    pub connection_state: String,
    pub ice_state: String,
    pub decode_fps: f32,
    pub rtt_ms: f32,
    pub rx_kbps: f32,
    pub rtp_video_packets: u64,
    pub frames_received: u64,
    pub audio_packets_received: u64,
    pub last_error: Option<String>,
    pub host_telemetry: HostTelemetry,
}

#[derive(Default)]
pub struct ViewerSharedState {
    pub latest_frame: Option<DecodedFrame>,
    pub frame_generation: u64,
    pub stats: ViewerStats,
    pub displays: Vec<DisplayInfo>,
    pub active_display: usize,
    pub transfers: Vec<TransferRecord>,
}

impl std::fmt::Debug for ViewerSharedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerSharedState")
            .field("has_frame", &self.latest_frame.is_some())
            .field("frame_generation", &self.frame_generation)
            .field("displays", &self.displays.len())
            .field("active_display", &self.active_display)
            .field("stats", &self.stats)
            .finish()
    }
}

pub struct ViewerSession {
    pub session_id: Uuid,
    pc: Arc<RTCPeerConnection>,
    dc: Arc<RwLock<Option<Arc<RTCDataChannel>>>>,
    file_dc: Arc<RwLock<Option<Arc<RTCDataChannel>>>>,
    pub file_state: Arc<Mutex<FileTransferState>>,
    pub shared: Arc<Mutex<ViewerSharedState>>,
    stop_flag: Arc<AtomicBool>,
    mute_audio: Arc<AtomicBool>,
    pending_display_switch: Arc<AtomicBool>,
    signaling: SignalingHandle,
    remote_desc_set: Arc<AtomicBool>,
    pending_ice: Arc<Mutex<Vec<RTCIceCandidateInit>>>,
}

impl ViewerSession {
    pub async fn new(
        session_id: Uuid,
        ice_servers: Vec<IceServerConfig>,
        signaling: SignalingHandle,
    ) -> Result<Self> {
        Self::new_with_options(session_id, ice_servers, signaling, false, None).await
    }

    pub async fn new_with_options(
        session_id: Uuid,
        ice_servers: Vec<IceServerConfig>,
        signaling: SignalingHandle,
        silent_audio: bool,
        download_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let mut media_engine = MediaEngine::default();
        media_engine.register_default_codecs()?;

        let mut registry = Registry::new();
        registry = register_default_interceptors(registry, &mut media_engine)?;

        let mut setting_engine = SettingEngine::default();
        setting_engine.set_include_loopback_candidate(ice_servers.is_empty());

        let api = APIBuilder::new()
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_setting_engine(setting_engine)
            .build();

        let rtc_config = RTCConfiguration {
            ice_servers: to_rtc_ice_servers(&ice_servers),
            ..Default::default()
        };

        let pc = Arc::new(api.new_peer_connection(rtc_config).await?);

        let shared = Arc::new(Mutex::new(ViewerSharedState {
            stats: ViewerStats {
                connection_state: "Connecting".into(),
                ice_state: "New".into(),
                ..Default::default()
            },
            ..Default::default()
        }));
        let dc_holder: Arc<RwLock<Option<Arc<RTCDataChannel>>>> = Arc::new(RwLock::new(None));
        let file_dc_holder: Arc<RwLock<Option<Arc<RTCDataChannel>>>> = Arc::new(RwLock::new(None));
        let file_state = Arc::new(Mutex::new(FileTransferState::new(download_dir)));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let mute_audio = Arc::new(AtomicBool::new(silent_audio));
        let display_epoch = Arc::new(AtomicU64::new(0));
        let pending_display_switch = Arc::new(AtomicBool::new(false));

        // Forward ICE candidates to host (always include non-empty sdp_mid/sdp_mline_index)
        {
            let sig = signaling.clone();
            pc.on_ice_candidate(Box::new(move |cand| {
                let sig = sig.clone();
                Box::pin(async move {
                    if let Some(c) = cand {
                        if let Ok(init) = c.to_json() {
                            if init.candidate.trim().is_empty() {
                                return;
                            }
                            let sdp_mid = init
                                .sdp_mid
                                .filter(|m| !m.is_empty())
                                .or_else(|| Some("0".to_string()));
                            let sdp_mline_index = Some(init.sdp_mline_index.unwrap_or(0));
                            let _ = sig.send(ClientToServer::IceCandidate {
                                session_id,
                                candidate: init.candidate,
                                sdp_mid,
                                sdp_mline_index,
                            });
                        }
                    }
                })
            }));
        }

        // Track ICE & peer connection state in HUD
        {
            let shared_c = Arc::clone(&shared);
            pc.on_ice_connection_state_change(Box::new(move |ice_state| {
                let shared_c = Arc::clone(&shared_c);
                Box::pin(async move {
                    info!(%session_id, ?ice_state, "viewer ICE state changed");
                    if let Ok(mut s) = shared_c.lock() {
                        s.stats.ice_state = format!("{ice_state:?}");
                        match ice_state {
                            RTCIceConnectionState::Connected
                            | RTCIceConnectionState::Completed => {
                                s.stats.last_error = None;
                            }
                            RTCIceConnectionState::Failed => {
                                if s.stats.last_error.is_none() {
                                    s.stats.last_error = Some(
                                        "ICE Failed: no se pudo establecer conexión UDP/TURN con el host (verifica STUN/TURN y firewall)".into(),
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                })
            }));
        }
        {
            let shared_c = Arc::clone(&shared);
            let stop_c = Arc::clone(&stop_flag);
            pc.on_peer_connection_state_change(Box::new(move |state| {
                let shared_c = Arc::clone(&shared_c);
                let stop_c = Arc::clone(&stop_c);
                Box::pin(async move {
                    info!(%session_id, ?state, "viewer peer connection state changed");
                    if let Ok(mut s) = shared_c.lock() {
                        s.stats.connection_state = format!("{state:?}");
                        if state == RTCPeerConnectionState::Failed {
                            s.stats.last_error = Some(format!(
                                "Conexión WebRTC Failed (ICE: {})",
                                s.stats.ice_state
                            ));
                        }
                    }
                    if matches!(
                        state,
                        RTCPeerConnectionState::Closed | RTCPeerConnectionState::Failed
                    ) {
                        stop_c.store(true, Ordering::SeqCst);
                    }
                })
            }));
        }

        // Receive control & file-transfer DataChannels from Host
        {
            let dc_holder_c = Arc::clone(&dc_holder);
            let file_dc_holder_c = Arc::clone(&file_dc_holder);
            let file_state_c = Arc::clone(&file_state);
            let shared_c = Arc::clone(&shared);
            let stop_c = Arc::clone(&stop_flag);
            let disp_epoch_c = Arc::clone(&display_epoch);
            let pending_sw_c = Arc::clone(&pending_display_switch);

            pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
                let dc_holder_c = Arc::clone(&dc_holder_c);
                let file_dc_holder_c = Arc::clone(&file_dc_holder_c);
                let file_state_c = Arc::clone(&file_state_c);
                let shared_c = Arc::clone(&shared_c);
                let stop_c = Arc::clone(&stop_c);
                let disp_epoch_c = Arc::clone(&disp_epoch_c);
                let pending_sw_c = Arc::clone(&pending_sw_c);
                Box::pin(async move {
                    let label = dc.label().to_string();
                    info!(%label, "viewer received WebRTC DataChannel");

                    if label == "sharedesk-files" {
                        *file_dc_holder_c.write().await = Some(Arc::clone(&dc));
                        let fdc = Arc::clone(&dc);
                        let fst = Arc::clone(&file_state_c);
                        let sh = Arc::clone(&shared_c);
                        dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                            let fdc = Arc::clone(&fdc);
                            let fst = Arc::clone(&fst);
                            let sh = Arc::clone(&sh);
                            Box::pin(async move {
                                handle_incoming_file_msg(fdc, Arc::clone(&fst), &msg.data).await;
                                let snapshot = fst.lock().unwrap().snapshot();
                                if let Ok(mut s) = sh.lock() {
                                    s.transfers = snapshot;
                                }
                            })
                        }));
                        return;
                    }

                    *dc_holder_c.write().await = Some(Arc::clone(&dc));

                    let shared_msg = Arc::clone(&shared_c);
                    let disp_epoch_msg = Arc::clone(&disp_epoch_c);
                    let pending_sw_msg = Arc::clone(&pending_sw_c);
                    dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                        let shared_msg = Arc::clone(&shared_msg);
                        let disp_epoch_msg = Arc::clone(&disp_epoch_msg);
                        let pending_sw_msg = Arc::clone(&pending_sw_msg);
                        Box::pin(async move {
                            let Ok(decoded) = DataChannelMessage::from_bytes(&msg.data) else {
                                return;
                            };
                            match decoded {
                                DataChannelMessage::Pong { client_time_us, .. } => {
                                    let now = now_us();
                                    if now >= client_time_us {
                                        let rtt_ms = (now - client_time_us) as f32 / 1000.0;
                                        if let Ok(mut st) = shared_msg.lock() {
                                            st.stats.rtt_ms = rtt_ms;
                                        }
                                    }
                                }
                                DataChannelMessage::Telemetry(tele) => {
                                    if let Ok(mut st) = shared_msg.lock() {
                                        let changed = tele.active_display != st.active_display;
                                        st.active_display = tele.active_display;
                                        st.stats.host_telemetry = tele;
                                        if changed {
                                            disp_epoch_msg.fetch_add(1, Ordering::SeqCst);
                                        }
                                    }
                                }
                                DataChannelMessage::DisplayList(list) => {
                                    if let Ok(mut st) = shared_msg.lock() {
                                        st.displays = list;
                                    }
                                }
                                DataChannelMessage::ActiveDisplay(idx) => {
                                    if let Ok(mut st) = shared_msg.lock() {
                                        let explicit = pending_sw_msg.swap(false, Ordering::SeqCst);
                                        if idx != st.active_display || explicit {
                                            st.active_display = idx;
                                            disp_epoch_msg.fetch_add(1, Ordering::SeqCst);
                                        }
                                    }
                                }
                                DataChannelMessage::ClipboardText(text) => {
                                    if let Ok(mut cb) = arboard::Clipboard::new() {
                                        let _ = cb.set_text(text);
                                    }
                                }
                                _ => {}
                            }
                        })
                    }));

                    // Periodic RTT ping task
                    let dc_ping = Arc::clone(&dc);
                    tokio::spawn(async move {
                        let seq = AtomicU32::new(1);
                        let mut interval = tokio::time::interval(Duration::from_secs(1));
                        while !stop_c.load(Ordering::SeqCst) {
                            interval.tick().await;
                            let ping = DataChannelMessage::Ping {
                                seq: seq.fetch_add(1, Ordering::Relaxed),
                                client_time_us: now_us(),
                            };
                            if let Ok(bytes) = ping.to_bytes() {
                                if dc_ping.send(&Bytes::from(bytes)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    });
                })
            }));
        }

        // Receive H.264 RTP video track & Opus RTP audio track
        {
            let shared_c = Arc::clone(&shared);
            let stop_c = Arc::clone(&stop_flag);
            let mute_c = Arc::clone(&mute_audio);
            let dc_for_kf = Arc::clone(&dc_holder);
            let disp_epoch_v = Arc::clone(&display_epoch);

            pc.on_track(Box::new(move |track, _receiver, _transceiver| {
                let shared_c = Arc::clone(&shared_c);
                let stop_c = Arc::clone(&stop_c);
                let mute_c = Arc::clone(&mute_c);
                let dc_for_kf = Arc::clone(&dc_for_kf);
                let disp_epoch_v = Arc::clone(&disp_epoch_v);
                tokio::spawn(async move {
                    let mime = track.codec().capability.mime_type.to_lowercase();
                    info!(%mime, "viewer attached remote RTP track");

                    if mime.starts_with("audio/") {
                        let mut decoder = match LowLatencyOpusDecoder::start() {
                            Ok(d) => d,
                            Err(err) => {
                                warn!("viewer Opus decoder init failed: {err}");
                                return;
                            }
                        };
                        let mut player = create_default_audio_player(silent_audio);
                        info!(backend = player.backend_name(), "viewer audio playback ready");

                        while !stop_c.load(Ordering::SeqCst) {
                            let Ok((rtp_pkt, _)) = track.read_rtp().await else {
                                break;
                            };
                            if rtp_pkt.payload.is_empty() {
                                continue;
                            }
                            if decoder.push_opus_packet(&rtp_pkt.payload).is_ok() {
                                let pcm_frames = decoder.drain_pcm_frames();
                                if !pcm_frames.is_empty() {
                                    if let Ok(mut st) = shared_c.lock() {
                                        st.stats.audio_packets_received += pcm_frames.len() as u64;
                                    }
                                    if !mute_c.load(Ordering::Relaxed) {
                                        for pcm in pcm_frames {
                                            let _ = player.play_pcm_frame(&pcm);
                                        }
                                    }
                                }
                            }
                        }
                        decoder.finish();
                        return;
                    }

                    let mut depacketizer = H264RtpDepacketizer::new();
                    let mut decoder: Option<LowLatencyDecoder> = None;
                    let mut active_dims = (1280u32, 720u32);
                    let mut seen_epoch = disp_epoch_v.load(Ordering::SeqCst);
                    let mut awaiting_keyframe = true;
                    let mut need_restart = false;
                    let mut cached_sps: Option<Vec<u8>> = None;
                    let mut cached_pps: Option<Vec<u8>> = None;
                    let mut last_decoded_at = Instant::now();
                    let mut last_kf_req = Instant::now() - Duration::from_secs(10);
                    let mut window_start = Instant::now();
                    let mut window_frames = 0u32;
                    let mut window_bytes = 0usize;

                    while !stop_c.load(Ordering::SeqCst) {
                        let Ok((rtp_pkt, _)) = track.read_rtp().await else {
                            break;
                        };
                        window_bytes += rtp_pkt.payload.len();
                        if let Ok(mut st) = shared_c.lock() {
                            st.stats.rtp_video_packets += 1;
                        }

                        // Sync decoder resolution with HostTelemetry if reported
                        let desired_dims = shared_c
                            .lock()
                            .ok()
                            .and_then(|st| {
                                let t = &st.stats.host_telemetry;
                                if t.width >= 64 && t.height >= 64 {
                                    Some((t.width, t.height))
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(active_dims);

                        let cur_epoch = disp_epoch_v.load(Ordering::SeqCst);
                        let decoder_dead = decoder.as_mut().map(|d| d.has_exited()).unwrap_or(false);
                        let dims_changed = desired_dims != active_dims;
                        let epoch_changed = cur_epoch != seen_epoch;

                        if decoder.is_none()
                            || dims_changed
                            || epoch_changed
                            || decoder_dead
                            || need_restart
                        {
                            if dims_changed || epoch_changed {
                                cached_sps = None;
                                cached_pps = None;
                            }
                            let was_crash_recovery = decoder_dead || need_restart;
                            seen_epoch = cur_epoch;
                            active_dims = desired_dims;
                            depacketizer.reset();
                            awaiting_keyframe = true;
                            need_restart = false;
                            last_decoded_at = Instant::now();

                            match LowLatencyDecoder::start(
                                VideoCodec::H264,
                                active_dims.0,
                                active_dims.1,
                            ) {
                                Ok(d) => {
                                    decoder = Some(d);
                                    if let Ok(mut st) = shared_c.lock() {
                                        st.stats.last_error = None;
                                    }
                                    if was_crash_recovery
                                        && last_kf_req.elapsed() >= Duration::from_millis(600)
                                    {
                                        request_host_keyframe(&dc_for_kf).await;
                                        last_kf_req = Instant::now();
                                    }
                                }
                                Err(err) => {
                                    let msg = format!(
                                        "No se pudo iniciar FFmpeg para decodificar H.264 ({err}). Instala FFmpeg o coloca ffmpeg.exe junto a sharedesk.exe."
                                    );
                                    warn!("{msg}");
                                    if let Ok(mut st) = shared_c.lock() {
                                        st.stats.last_error = Some(msg);
                                    }
                                    break;
                                }
                            }
                        }

                        if let Some(au) = depacketizer.push_rtp(
                            &rtp_pkt.payload,
                            rtp_pkt.header.timestamp,
                            rtp_pkt.header.marker,
                        ) {
                            let (sps, pps) = extract_sps_pps(&au);
                            if sps.is_some() {
                                cached_sps = sps;
                            }
                            if pps.is_some() {
                                cached_pps = pps;
                            }

                            let mut payload_to_decode = au;
                            if awaiting_keyframe {
                                if !annex_b_contains_idr(&payload_to_decode) {
                                    if last_kf_req.elapsed() >= Duration::from_millis(900) {
                                        request_host_keyframe(&dc_for_kf).await;
                                        last_kf_req = Instant::now();
                                    }
                                    continue;
                                }
                                if !annex_b_has_sps_pps(&payload_to_decode) {
                                    if let (Some(s), Some(p)) = (&cached_sps, &cached_pps) {
                                        let mut combined =
                                            Vec::with_capacity(s.len() + p.len() + payload_to_decode.len());
                                        combined.extend_from_slice(s);
                                        combined.extend_from_slice(p);
                                        combined.extend_from_slice(&payload_to_decode);
                                        payload_to_decode = combined;
                                    }
                                }
                                awaiting_keyframe = false;
                            }

                            if let Some(dec) = decoder.as_mut() {
                                if let Err(err) = dec.push_annex_b(&payload_to_decode) {
                                    warn!("decoder push error ({err}); scheduling automatic decoder restart");
                                    need_restart = true;
                                } else if let Some(frame) = dec.take_latest_frame() {
                                    last_decoded_at = Instant::now();
                                    window_frames += 1;
                                    if let Ok(mut st) = shared_c.lock() {
                                        st.latest_frame = Some(frame);
                                        st.frame_generation = st.frame_generation.wrapping_add(1);
                                        st.stats.frames_received += 1;
                                    }
                                } else if last_decoded_at.elapsed() >= Duration::from_secs(2) {
                                    if last_kf_req.elapsed() >= Duration::from_millis(1200) {
                                        request_host_keyframe(&dc_for_kf).await;
                                        last_kf_req = Instant::now();
                                    }
                                    if last_decoded_at.elapsed() >= Duration::from_secs(4) {
                                        warn!("video decoder stalled for >4s despite incoming RTP; restarting decoder");
                                        need_restart = true;
                                    }
                                }
                            }
                        }

                        if window_start.elapsed() >= Duration::from_millis(500) {
                            let secs = window_start.elapsed().as_secs_f32().max(0.001);
                            if let Ok(mut st) = shared_c.lock() {
                                st.stats.decode_fps = window_frames as f32 / secs;
                                st.stats.rx_kbps = (window_bytes as f32 * 8.0 / 1000.0) / secs;
                            }
                            window_start = Instant::now();
                            window_frames = 0;
                            window_bytes = 0;
                        }
                    }
                });
                Box::pin(async {})
            }));
        }

        Ok(Self {
            session_id,
            pc,
            dc: dc_holder,
            file_dc: file_dc_holder,
            file_state,
            shared,
            stop_flag,
            mute_audio,
            pending_display_switch,
            signaling,
            remote_desc_set: Arc::new(AtomicBool::new(false)),
            pending_ice: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.mute_audio.store(muted, Ordering::Relaxed);
    }

    pub async fn select_display(&self, index: usize) {
        self.pending_display_switch.store(true, Ordering::SeqCst);
        if let Some(dc) = self.dc.read().await.as_ref() {
            if let Ok(bytes) = DataChannelMessage::SelectDisplay(index).to_bytes() {
                let _ = dc.send(&Bytes::from(bytes)).await;
            }
        }
    }

    pub async fn send_file(&self, path: PathBuf) -> Result<Uuid> {
        let Some(fdc) = self.file_dc.read().await.clone() else {
            bail!("file transfer channel not ready yet");
        };
        let id = send_file_over_dc(fdc, Arc::clone(&self.file_state), path).await?;
        let snapshot = self.file_state.lock().unwrap().snapshot();
        if let Ok(mut st) = self.shared.lock() {
            st.transfers = snapshot;
        }
        Ok(id)
    }

    pub async fn send_clipboard(&self, text: String) {
        if let Some(dc) = self.dc.read().await.as_ref() {
            if let Ok(bytes) = DataChannelMessage::ClipboardText(text).to_bytes() {
                let _ = dc.send(&Bytes::from(bytes)).await;
            }
        }
    }

    pub async fn handle_offer(&self, offer_sdp: String) -> Result<()> {
        let offer = RTCSessionDescription::offer(offer_sdp)?;
        self.pc.set_remote_description(offer).await?;
        self.remote_desc_set.store(true, Ordering::SeqCst);
        let queued: Vec<RTCIceCandidateInit> = {
            let mut q = self.pending_ice.lock().unwrap();
            std::mem::take(&mut *q)
        };
        for cand in queued {
            let _ = self.pc.add_ice_candidate(cand).await;
        }
        let answer = self.pc.create_answer(None).await?;
        let fallback_sdp = answer.sdp.clone();
        let mut gather_done = self.pc.gathering_complete_promise().await;
        self.pc.set_local_description(answer).await?;
        let _ = tokio::time::timeout(Duration::from_millis(800), gather_done.recv()).await;
        let answer_sdp = self
            .pc
            .local_description()
            .await
            .map(|d| d.sdp)
            .unwrap_or(fallback_sdp);
        self.signaling.send(ClientToServer::SdpAnswer {
            session_id: self.session_id,
            sdp: answer_sdp,
        })?;
        Ok(())
    }

    pub fn is_stopped(&self) -> bool {
        self.stop_flag.load(Ordering::SeqCst)
    }

    pub fn failure_reason(&self) -> Option<String> {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.stats.last_error.clone())
    }

    pub async fn add_ice_candidate(
        &self,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    ) -> Result<()> {
        let init = RTCIceCandidateInit {
            candidate,
            sdp_mid,
            sdp_mline_index,
            username_fragment: None,
        };
        if !self.remote_desc_set.load(Ordering::SeqCst) {
            self.pending_ice.lock().unwrap().push(init);
            return Ok(());
        }
        self.pc.add_ice_candidate(init).await?;
        Ok(())
    }

    pub async fn send_input(&self, event: InputEvent) {
        if let Some(dc) = self.dc.read().await.as_ref() {
            if let Ok(bytes) = DataChannelMessage::Input(event).to_bytes() {
                let _ = dc.send(&Bytes::from(bytes)).await;
            }
        }
    }

    pub async fn close(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = self.signaling.send(ClientToServer::EndSession {
            session_id: self.session_id,
            reason: Some("viewer disconnected".into()),
        });
        let _ = self.pc.close().await;
    }
}

async fn request_host_keyframe(dc_holder: &Arc<RwLock<Option<Arc<RTCDataChannel>>>>) {
    if let Some(dc) = dc_holder.read().await.as_ref() {
        if let Ok(bytes) = DataChannelMessage::RequestKeyframe.to_bytes() {
            let _ = dc.send(&Bytes::from(bytes)).await;
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

