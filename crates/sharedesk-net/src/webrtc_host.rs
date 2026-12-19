use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use tokio::sync::{mpsc, Notify};
use tracing::{debug, info, warn};
use uuid::Uuid;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage as WebRtcDcMsg;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

use sharedesk_audio::{create_default_audio_capturer, LowLatencyOpusEncoder, AUDIO_FRAME_MS};
use sharedesk_capture::create_default_capturer;
use sharedesk_capture::lock_screen::is_host_session_locked;
use sharedesk_codec::{EncoderConfig, LowLatencyEncoder};
#[cfg(target_os = "linux")]
use sharedesk_codec::{probe_zero_copy_gpu, ZeroCopyGpuBackend, ZeroCopyPipeWireEncoder};
use sharedesk_input::create_default_injector;
use sharedesk_proto::{
    ClientToServer, DataChannelMessage, DisplayInfo, HostTelemetry, IceServerConfig, InputEvent,
    StreamQuality, VideoCodec,
};

use crate::file_transfer::{handle_incoming_file_msg, send_file_over_dc, FileTransferState};
use crate::signaling::SignalingHandle;

/// Maps normalized pointer coordinates `[0.0, 1.0]` inside the currently viewed monitor
/// onto the Host's full multi-monitor virtual desktop `[0.0, 1.0]`.
#[derive(Debug, Clone)]
struct PointerMapping {
    virt_x: i32,
    virt_y: i32,
    virt_w: u32,
    virt_h: u32,
    active_x: i32,
    active_y: i32,
    active_w: u32,
    active_h: u32,
}

impl Default for PointerMapping {
    fn default() -> Self {
        Self {
            virt_x: 0,
            virt_y: 0,
            virt_w: 1920,
            virt_h: 1080,
            active_x: 0,
            active_y: 0,
            active_w: 1920,
            active_h: 1080,
        }
    }
}

impl PointerMapping {
    fn from_displays(
        displays: &[DisplayInfo],
        active_idx: usize,
        os_virtual_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Self {
        let Some(active) = displays.get(active_idx).or_else(|| displays.first()) else {
            return Self::default();
        };

        let (mut min_x, mut min_y, mut max_x, mut max_y) = (
            active.x,
            active.y,
            active.x + active.width as i32,
            active.y + active.height as i32,
        );

        for d in displays {
            min_x = min_x.min(d.x);
            min_y = min_y.min(d.y);
            max_x = max_x.max(d.x + d.width as i32);
            max_y = max_y.max(d.y + d.height as i32);
        }

        if let Some((vx, vy, vw, vh)) = os_virtual_bounds {
            min_x = min_x.min(vx);
            min_y = min_y.min(vy);
            max_x = max_x.max(vx + vw as i32);
            max_y = max_y.max(vy + vh as i32);
        }

        Self {
            virt_x: min_x,
            virt_y: min_y,
            virt_w: (max_x - min_x).max(1) as u32,
            virt_h: (max_y - min_y).max(1) as u32,
            active_x: active.x,
            active_y: active.y,
            active_w: active.width.max(1),
            active_h: active.height.max(1),
        }
    }

    fn map_event(&self, ev: &InputEvent) -> InputEvent {
        match *ev {
            InputEvent::MouseMoveAbs { x, y } => {
                let px = self.active_x as f32 + x.clamp(0.0, 1.0) * self.active_w as f32;
                let py = self.active_y as f32 + y.clamp(0.0, 1.0) * self.active_h as f32;
                let vx = ((px - self.virt_x as f32) / self.virt_w as f32).clamp(0.0, 1.0);
                let vy = ((py - self.virt_y as f32) / self.virt_h as f32).clamp(0.0, 1.0);
                InputEvent::MouseMoveAbs { x: vx, y: vy }
            }
            ref other => other.clone(),
        }
    }
}

/// Normalize ICE candidate metadata from `webrtc-rs` so mobile `libwebrtc`
/// (`react-native-webrtc` on Android/iOS) never drops trickle candidates due to `sdpMid: ""`.
pub(crate) fn normalize_ice_metadata(
    sdp_mid: Option<String>,
    sdp_mline_index: Option<u16>,
) -> (Option<String>, Option<u16>) {
    let clean_mid = sdp_mid
        .filter(|m| !m.trim().is_empty())
        .or_else(|| Some("0".to_string()));
    let clean_idx = Some(sdp_mline_index.unwrap_or(0));
    (clean_mid, clean_idx)
}

#[derive(Debug, Clone)]
pub struct HostSessionConfig {
    pub session_id: Uuid,
    pub quality: StreamQuality,
    pub ice_servers: Vec<IceServerConfig>,
    pub force_synthetic_capture: bool,
    pub download_dir: Option<PathBuf>,
}

pub struct HostSession {
    pub session_id: Uuid,
    pc: Arc<RTCPeerConnection>,
    file_dc: Arc<RTCDataChannel>,
    pub file_state: Arc<Mutex<FileTransferState>>,
    stop_flag: Arc<AtomicBool>,
    keyframe_notify: Arc<Notify>,
    remote_desc_set: Arc<AtomicBool>,
    pending_ice: Arc<Mutex<Vec<RTCIceCandidateInit>>>,
}

impl HostSession {
    pub async fn start(cfg: HostSessionConfig, signaling: SignalingHandle) -> Result<Self> {
        Self::start_with_cleanup(cfg, signaling, None).await
    }

    /// Create a WebRTC Host peer connection with:
    /// - Hybrid Vanilla + Trickle ICE gathering (embeds STUN/TURN/LAN candidates into SDP Offer
    ///   AND trickles late candidates with normalized `sdp_mid = "0"`)
    /// - Automatic session self-cleanup on ICE/DTLS disconnect or failure
    /// - H.264 low-latency video track with seamless Screen-Lock UI & auto-recovery on unlock
    /// - Opus 48 kHz low-delay audio track
    /// - `sharedesk-control` & `sharedesk-files` DataChannels
    pub async fn start_with_cleanup(
        cfg: HostSessionConfig,
        signaling: SignalingHandle,
        cleanup_tx: Option<mpsc::UnboundedSender<Uuid>>,
    ) -> Result<Self> {
        let mut media_engine = MediaEngine::default();
        register_host_codecs(&mut media_engine)?;

        let mut registry = Registry::new();
        registry = register_default_interceptors(registry, &mut media_engine)?;

        let mut setting_engine = SettingEngine::default();
        // Only advertise 127.0.0.1 loopback candidates in local/test runs without external ICE servers,
        // avoiding bogus 127.0.0.1 candidate checks on remote 4G/5G mobile devices.
        setting_engine.set_include_loopback_candidate(cfg.ice_servers.is_empty());

        let api = APIBuilder::new()
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_setting_engine(setting_engine)
            .build();

        let rtc_config = RTCConfiguration {
            ice_servers: to_rtc_ice_servers(&cfg.ice_servers),
            ..Default::default()
        };

        let pc = Arc::new(api.new_peer_connection(rtc_config).await?);

        // Attach H.264 low-latency video track (Constrained Baseline packetization-mode=1 preferred
        // for full Android MediaCodec / iOS VideoToolbox / Desktop compatibility)
        let video_track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_H264.to_owned(),
                ..Default::default()
            },
            "sharedesk-video".to_owned(),
            "sharedesk-stream".to_owned(),
        ));
        let video_rtp_sender = pc
            .add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
            .await?;

        // Attach Opus low-latency audio track (48 kHz stereo, 20 ms frames) if enabled
        let (audio_track, audio_rtp_sender) = if cfg.quality.enable_audio {
            let track = Arc::new(TrackLocalStaticSample::new(
                RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    ..Default::default()
                },
                "sharedesk-audio".to_owned(),
                "sharedesk-stream".to_owned(),
            ));
            let sender = pc
                .add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>)
                .await
                .ok();
            (Some(track), sender)
        } else {
            (None, None)
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let peer_connected = Arc::new(AtomicBool::new(false));
        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let keyframe_notify = Arc::new(Notify::new());
        let pointer_map = Arc::new(Mutex::new(PointerMapping::default()));
        let desired_display = Arc::new(AtomicUsize::new(0));
        let display_changed = Arc::new(AtomicBool::new(false));
        let peer_uses_json = Arc::new(AtomicBool::new(false));
        let cursor_norm = Arc::new(Mutex::new((0.5f32, 0.5f32)));

        // Continuously read RTCP feedback on video_rtp_sender so webrtc-rs NACK/RTCP interceptors
        // function properly AND mobile libwebrtc PLI/FIR keyframe requests trigger immediate IDRs!
        {
            let stop_rtcp = Arc::clone(&stop_flag);
            let kf_flag = Arc::clone(&keyframe_requested);
            let kf_notify = Arc::clone(&keyframe_notify);
            tokio::spawn(async move {
                while !stop_rtcp.load(Ordering::SeqCst) {
                    match video_rtp_sender.read_rtcp().await {
                        Ok((packets, _)) => {
                            for pkt in packets {
                                let any_pkt = pkt.as_any();
                                if any_pkt.downcast_ref::<PictureLossIndication>().is_some()
                                    || any_pkt.downcast_ref::<FullIntraRequest>().is_some()
                                {
                                    debug!("received RTCP PLI/FIR from viewer; scheduling IDR keyframe");
                                    kf_flag.store(true, Ordering::SeqCst);
                                    kf_notify.notify_one();
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
        if let Some(a_sender) = audio_rtp_sender {
            let stop_rtcp = Arc::clone(&stop_flag);
            tokio::spawn(async move {
                while !stop_rtcp.load(Ordering::SeqCst) {
                    if a_sender.read_rtcp().await.is_err() {
                        break;
                    }
                }
            });
        }

        // 1. Control DataChannel (input + telemetry + clipboard + multi-monitor + RTT)
        let dc = pc.create_data_channel("sharedesk-control", None).await?;
        let dc_for_telemetry = Arc::clone(&dc);

        let mut raw_injector = create_default_injector();
        let can_remote_unlock = raw_injector.can_unlock_lock_screen();
        // Wake monitor DPMS standby on connect if display was dimmed
        if is_host_session_locked() {
            let _ = raw_injector.inject(&InputEvent::MouseMoveRel { dx: 1, dy: 0 }, 1920, 1080);
            let _ = raw_injector.inject(&InputEvent::MouseMoveRel { dx: -1, dy: 0 }, 1920, 1080);
        }
        let injector = Arc::new(Mutex::new(raw_injector));

        {
            let injector = Arc::clone(&injector);
            let pmap = Arc::clone(&pointer_map);
            let dc_reply = Arc::clone(&dc);
            let kf_notify = Arc::clone(&keyframe_notify);
            let kf_flag = Arc::clone(&keyframe_requested);
            let desired_disp = Arc::clone(&desired_display);
            let disp_changed = Arc::clone(&display_changed);
            let uses_json = Arc::clone(&peer_uses_json);
            let cpos = Arc::clone(&cursor_norm);

            dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                let injector = Arc::clone(&injector);
                let pmap = Arc::clone(&pmap);
                let dc_reply = Arc::clone(&dc_reply);
                let kf_notify = Arc::clone(&kf_notify);
                let kf_flag = Arc::clone(&kf_flag);
                let desired_disp = Arc::clone(&desired_disp);
                let disp_changed = Arc::clone(&disp_changed);
                let uses_json = Arc::clone(&uses_json);
                let cpos = Arc::clone(&cpos);
                Box::pin(async move {
                    let Ok((decoded, is_json)) =
                        DataChannelMessage::from_wire(&msg.data, msg.is_string)
                    else {
                        return;
                    };
                    if is_json {
                        uses_json.store(true, Ordering::Relaxed);
                    }
                    match decoded {
                        DataChannelMessage::Input(ev) => {
                            let mapping = pmap.lock().unwrap().clone();
                            match ev {
                                InputEvent::MouseMoveAbs { x, y } => {
                                    if let Ok(mut guard) = cpos.lock() {
                                        *guard = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
                                    }
                                }
                                InputEvent::MouseMoveRel { dx, dy } => {
                                    if let Ok(mut guard) = cpos.lock() {
                                        let nx = (guard.0 + dx as f32 / mapping.active_w.max(1) as f32)
                                            .clamp(0.0, 1.0);
                                        let ny = (guard.1 + dy as f32 / mapping.active_h.max(1) as f32)
                                            .clamp(0.0, 1.0);
                                        *guard = (nx, ny);
                                    }
                                }
                                _ => {}
                            }
                            let mapped = mapping.map_event(&ev);
                            if let Ok(mut inj) = injector.lock() {
                                if let Err(err) =
                                    inj.inject(&mapped, mapping.virt_w, mapping.virt_h)
                                {
                                    debug!("input inject error: {err}");
                                }
                            }
                        }
                        DataChannelMessage::Ping {
                            seq,
                            client_time_us,
                        } => {
                            let pong = DataChannelMessage::Pong {
                                seq,
                                client_time_us,
                            };
                            if is_json || uses_json.load(Ordering::Relaxed) {
                                if let Ok(text) = pong.to_json_string() {
                                    let _ = dc_reply.send_text(text).await;
                                }
                            } else if let Ok(bytes) = pong.to_bytes() {
                                let _ = dc_reply.send(&Bytes::from(bytes)).await;
                            }
                        }
                        DataChannelMessage::RequestKeyframe => {
                            kf_flag.store(true, Ordering::SeqCst);
                            kf_notify.notify_one();
                        }
                        DataChannelMessage::SelectDisplay(idx) => {
                            info!(display_index = idx, "viewer requested display switch");
                            desired_disp.store(idx, Ordering::SeqCst);
                            disp_changed.store(true, Ordering::SeqCst);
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
        }

        // 2. Dedicated File Transfer DataChannel (`sharedesk-files`)
        let file_dc = pc.create_data_channel("sharedesk-files", None).await?;
        let file_state = Arc::new(Mutex::new(FileTransferState::new(cfg.download_dir.clone())));
        {
            let fdc = Arc::clone(&file_dc);
            let fst = Arc::clone(&file_state);
            file_dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                let fdc = Arc::clone(&fdc);
                let fst = Arc::clone(&fst);
                Box::pin(async move {
                    handle_incoming_file_msg(fdc, fst, &msg.data).await;
                })
            }));
        }

        // Forward local ICE candidates via signaling server (buffered until SdpOffer is sent)
        let offer_sent = Arc::new(AtomicBool::new(false));
        let early_local_ice: Arc<Mutex<Vec<(String, Option<String>, Option<u16>)>>> =
            Arc::new(Mutex::new(Vec::new()));
        {
            let sig = signaling.clone();
            let sid = cfg.session_id;
            let sent_flag = Arc::clone(&offer_sent);
            let early_buf = Arc::clone(&early_local_ice);
            pc.on_ice_candidate(Box::new(move |cand| {
                let sig = sig.clone();
                let sent_flag = Arc::clone(&sent_flag);
                let early_buf = Arc::clone(&early_buf);
                Box::pin(async move {
                    if let Some(c) = cand {
                        if let Ok(init) = c.to_json() {
                            if init.candidate.trim().is_empty() {
                                return;
                            }
                            let (sdp_mid, sdp_mline_index) =
                                normalize_ice_metadata(init.sdp_mid, init.sdp_mline_index);
                            if !sent_flag.load(Ordering::SeqCst) {
                                early_buf.lock().unwrap().push((
                                    init.candidate,
                                    sdp_mid,
                                    sdp_mline_index,
                                ));
                                return;
                            }
                            let _ = sig.send(ClientToServer::IceCandidate {
                                session_id: sid,
                                candidate: init.candidate,
                                sdp_mid,
                                sdp_mline_index,
                            });
                        }
                    }
                })
            }));
        }

        // Monitor peer connection state & automatically reclaim resources on disconnect/failure
        {
            let stop = Arc::clone(&stop_flag);
            let connected = Arc::clone(&peer_connected);
            let pc_weak = Arc::downgrade(&pc);
            let sid = cfg.session_id;
            pc.on_peer_connection_state_change(Box::new(move |state| {
                let stop = Arc::clone(&stop);
                let connected = Arc::clone(&connected);
                let pc_weak = pc_weak.clone();
                let cleanup_tx = cleanup_tx.clone();
                Box::pin(async move {
                    info!(%sid, ?state, "host peer connection state changed");
                    match state {
                        RTCPeerConnectionState::Connected => {
                            connected.store(true, Ordering::SeqCst);
                        }
                        RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                            if !stop.swap(true, Ordering::SeqCst) {
                                if let Some(tx) = cleanup_tx {
                                    let _ = tx.send(sid);
                                }
                                if let Some(pc_arc) = pc_weak.upgrade() {
                                    tokio::spawn(async move {
                                        let _ = pc_arc.close().await;
                                    });
                                }
                            }
                        }
                        RTCPeerConnectionState::Disconnected => {
                            // Grace window for transient 4G/Wi-Fi handoff; clean up if unrecovered after 10s
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                if stop.load(Ordering::SeqCst) {
                                    return;
                                }
                                if let Some(pc_arc) = pc_weak.upgrade() {
                                    if matches!(
                                        pc_arc.connection_state(),
                                        RTCPeerConnectionState::Disconnected
                                            | RTCPeerConnectionState::Failed
                                            | RTCPeerConnectionState::Closed
                                    ) && !stop.swap(true, Ordering::SeqCst)
                                    {
                                        info!(%sid, "closing unrecovered disconnected HostSession");
                                        if let Some(tx) = cleanup_tx {
                                            let _ = tx.send(sid);
                                        }
                                        let _ = pc_arc.close().await;
                                    }
                                }
                            });
                        }
                        _ => {}
                    }
                })
            }));
        }

        // Hybrid Vanilla + Trickle SDP Offer:
        // Start ICE gathering first and wait briefly (up to 1.2s) so LAN, STUN (srflx) and
        // TURN (relay) candidates are embedded directly inside the SDP Offer, THEN also flush
        // and continue trickling any late candidates!
        let mut gather_done = pc.gathering_complete_promise().await;
        let offer = pc.create_offer(None).await?;
        let fallback_sdp = offer.sdp.clone();
        pc.set_local_description(offer).await?;

        let gather_budget = if cfg.ice_servers.is_empty() {
            Duration::from_millis(180)
        } else {
            Duration::from_millis(1200)
        };
        let _ = tokio::time::timeout(gather_budget, gather_done.recv()).await;

        let final_sdp = pc
            .local_description()
            .await
            .map(|d| d.sdp)
            .unwrap_or(fallback_sdp);

        signaling.send(ClientToServer::SdpOffer {
            session_id: cfg.session_id,
            sdp: final_sdp,
        })?;
        offer_sent.store(true, Ordering::SeqCst);

        let buffered_ice: Vec<(String, Option<String>, Option<u16>)> = {
            let mut buf = early_local_ice.lock().unwrap();
            std::mem::take(&mut *buf)
        };
        for (candidate, sdp_mid, sdp_mline_index) in buffered_ice {
            let _ = signaling.send(ClientToServer::IceCandidate {
                session_id: cfg.session_id,
                candidate,
                sdp_mid,
                sdp_mline_index,
            });
        }

        // Spawn video capture/encode pipeline
        spawn_host_video_pipeline(
            cfg.clone(),
            video_track,
            dc_for_telemetry,
            peer_uses_json,
            peer_connected,
            keyframe_requested,
            pointer_map,
            desired_display,
            display_changed,
            cursor_norm,
            can_remote_unlock,
            Arc::clone(&stop_flag),
        );

        // Spawn low-latency Opus audio pipeline
        if let Some(a_track) = audio_track {
            spawn_host_audio_pipeline(cfg.force_synthetic_capture, a_track, Arc::clone(&stop_flag));
        }

        Ok(Self {
            session_id: cfg.session_id,
            pc,
            file_dc,
            file_state,
            stop_flag,
            keyframe_notify,
            remote_desc_set: Arc::new(AtomicBool::new(false)),
            pending_ice: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub async fn send_file(&self, path: PathBuf) -> Result<Uuid> {
        send_file_over_dc(Arc::clone(&self.file_dc), Arc::clone(&self.file_state), path).await
    }

    pub async fn apply_answer(&self, sdp: String) -> Result<()> {
        let answer = RTCSessionDescription::answer(sdp)?;
        self.pc.set_remote_description(answer).await?;
        self.remote_desc_set.store(true, Ordering::SeqCst);
        let queued: Vec<RTCIceCandidateInit> = {
            let mut q = self.pending_ice.lock().unwrap();
            std::mem::take(&mut *q)
        };
        for cand in queued {
            let _ = self.pc.add_ice_candidate(cand).await;
        }
        Ok(())
    }

    pub async fn add_ice_candidate(
        &self,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    ) -> Result<()> {
        if candidate.trim().is_empty() {
            return Ok(());
        }
        let (clean_mid, clean_idx) = normalize_ice_metadata(sdp_mid, sdp_mline_index);
        let init = RTCIceCandidateInit {
            candidate,
            sdp_mid: clean_mid,
            sdp_mline_index: clean_idx,
            username_fragment: None,
        };
        if !self.remote_desc_set.load(Ordering::SeqCst) {
            self.pending_ice.lock().unwrap().push(init);
            return Ok(());
        }
        self.pc.add_ice_candidate(init).await?;
        Ok(())
    }

    pub async fn close(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.keyframe_notify.notify_waiters();
        let _ = self.pc.close().await;
    }
}

/// Register strictly compliant WebRTC H.264 (`packetization-mode=1`, Constrained Baseline first)
/// and Opus codecs on the Host `MediaEngine`.
///
/// Unlike `MediaEngine::register_default_codecs()` in `webrtc-rs 0.12` (which advertises duplicate
/// payload type 127 and `packetization-mode=0` profiles incompatible with `H264Payloader` STAP-A/FU-A
/// and mobile `libwebrtc` hardware decoders), this guarantees clean negotiation with Android MediaCodec,
/// iOS VideoToolbox, browsers, and Desktop viewers.
fn register_host_codecs(media_engine: &mut MediaEngine) -> Result<()> {
    let video_rtcp_feedback = vec![
        RTCPFeedback {
            typ: "goog-remb".to_owned(),
            parameter: "".to_owned(),
        },
        RTCPFeedback {
            typ: "ccm".to_owned(),
            parameter: "fir".to_owned(),
        },
        RTCPFeedback {
            typ: "nack".to_owned(),
            parameter: "".to_owned(),
        },
        RTCPFeedback {
            typ: "nack".to_owned(),
            parameter: "pli".to_owned(),
        },
    ];

    for (pt, fmtp) in [
        (
            102,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
        ),
        (
            104,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f",
        ),
        (
            106,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032",
        ),
    ] {
        media_engine.register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line: fmtp.to_owned(),
                    rtcp_feedback: video_rtcp_feedback.clone(),
                },
                payload_type: pt,
                ..Default::default()
            },
            RTPCodecType::Video,
        )?;
    }

    media_engine.register_codec(
        RTCRtpCodecParameters {
            capability: RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: 111,
            ..Default::default()
        },
        RTPCodecType::Audio,
    )?;

    Ok(())
}

fn send_dc_msg(
    rt: &tokio::runtime::Handle,
    dc: &Arc<RTCDataChannel>,
    peer_uses_json: &Arc<AtomicBool>,
    msg: DataChannelMessage,
) {
    if peer_uses_json.load(Ordering::Relaxed) {
        if let Ok(text) = msg.to_json_string() {
            let dc_c = Arc::clone(dc);
            rt.spawn(async move {
                let _ = dc_c.send_text(text).await;
            });
        }
    } else if let Ok(bytes) = msg.to_bytes() {
        let dc_c = Arc::clone(dc);
        rt.spawn(async move {
            let _ = dc_c.send(&Bytes::from(bytes)).await;
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_host_video_pipeline(
    cfg: HostSessionConfig,
    video_track: Arc<TrackLocalStaticSample>,
    dc: Arc<RTCDataChannel>,
    peer_uses_json: Arc<AtomicBool>,
    peer_connected: Arc<AtomicBool>,
    keyframe_requested: Arc<AtomicBool>,
    pointer_map: Arc<Mutex<PointerMapping>>,
    desired_display: Arc<AtomicUsize>,
    display_changed: Arc<AtomicBool>,
    cursor_norm: Arc<Mutex<(f32, f32)>>,
    can_remote_unlock: bool,
    stop_flag: Arc<AtomicBool>,
) {
    let rt_handle = tokio::runtime::Handle::current();

    std::thread::spawn(move || {
        let wait_start = Instant::now();
        while !stop_flag.load(Ordering::SeqCst)
            && !peer_connected.load(Ordering::SeqCst)
            && wait_start.elapsed() < Duration::from_secs(15)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        if stop_flag.load(Ordering::SeqCst) {
            return;
        }
        keyframe_requested.store(false, Ordering::SeqCst);

        // On Linux Wayland while unlocked, use Zero-Copy GPU PipeWire; whenever the OS lock screen
        // becomes active, automatically transition to DRM/KMS hardware scanout (`AdaptiveLinuxWaylandCapturer`)
        // so the real OS unlock screen is streamed live!
        #[cfg(target_os = "linux")]
        if !cfg.force_synthetic_capture
            && !is_host_session_locked()
            && cfg.quality.prefer_hardware
            && std::env::var_os("WAYLAND_DISPLAY").is_some()
            && probe_zero_copy_gpu() != ZeroCopyGpuBackend::Unavailable
        {
            match run_wayland_zero_copy_pipeline(
                &rt_handle,
                &cfg,
                &video_track,
                &dc,
                &peer_uses_json,
                &keyframe_requested,
                &pointer_map,
                &desired_display,
                &display_changed,
                can_remote_unlock,
                &stop_flag,
            ) {
                Ok(()) => return,
                Err(err) => {
                    info!("switching from Wayland Zero-Copy to KMS/Adaptive pipeline: {err}");
                }
            }
        }

        run_standard_capture_pipeline(
            &rt_handle,
            &cfg,
            &video_track,
            &dc,
            &peer_uses_json,
            &keyframe_requested,
            &pointer_map,
            &desired_display,
            &display_changed,
            &cursor_norm,
            can_remote_unlock,
            &stop_flag,
        );
    });
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn run_wayland_zero_copy_pipeline(
    rt_handle: &tokio::runtime::Handle,
    cfg: &HostSessionConfig,
    video_track: &Arc<TrackLocalStaticSample>,
    dc: &Arc<RTCDataChannel>,
    peer_uses_json: &Arc<AtomicBool>,
    keyframe_requested: &Arc<AtomicBool>,
    pointer_map: &Arc<Mutex<PointerMapping>>,
    desired_display: &Arc<AtomicUsize>,
    display_changed: &Arc<AtomicBool>,
    can_remote_unlock: bool,
    stop_flag: &Arc<AtomicBool>,
) -> Result<()> {
    use sharedesk_capture::wayland_portal::{
        query_linux_virtual_desktop_bounds, WaylandPortalSession,
    };

    let mut portal = WaylandPortalSession::get_or_open_shared(
        cfg.quality.max_width,
        cfg.quality.max_height,
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    let mut displays: Vec<DisplayInfo> =
        portal.streams.iter().map(|s| s.display.clone()).collect();
    let os_bounds = query_linux_virtual_desktop_bounds();
    let mut active_idx = if display_changed.swap(false, Ordering::SeqCst) {
        desired_display
            .load(Ordering::SeqCst)
            .min(portal.streams.len().saturating_sub(1))
    } else {
        displays.iter().position(|d| d.is_primary).unwrap_or(0)
    };
    let mut portal_refreshed = false;

    while !stop_flag.load(Ordering::SeqCst) {
        if is_host_session_locked() {
            desired_display.store(active_idx, Ordering::SeqCst);
            display_changed.store(true, Ordering::SeqCst);
            anyhow::bail!("session locked; handing over to DRM/KMS scanout for native lock screen");
        }

        let stream = &portal.streams[active_idx.min(portal.streams.len() - 1)];
        let (width, height) =
            stream.scaled_dimensions(cfg.quality.max_width, cfg.quality.max_height);
        *pointer_map.lock().unwrap() =
            PointerMapping::from_displays(&displays, active_idx, os_bounds);

        let mut zc_enc = match ZeroCopyPipeWireEncoder::start(
            stream.node_id,
            width,
            height,
            cfg.quality.target_fps,
            cfg.quality.bitrate_kbps,
        ) {
            Ok(enc) => enc,
            Err(err) => {
                desired_display.store(active_idx, Ordering::SeqCst);
                display_changed.store(true, Ordering::SeqCst);
                return Err(err.into());
            }
        };
        let enc_name = zc_enc.backend_name().to_string();
        // Send DisplayList, ActiveDisplay, AND updated Telemetry (width/height) IMMEDIATELY
        // so the Viewer can resize/reset its decoder BEFORE the first IDR keyframe arrives!
        send_dc_msg(
            rt_handle,
            dc,
            peer_uses_json,
            DataChannelMessage::DisplayList(displays.clone()),
        );
        send_dc_msg(
            rt_handle,
            dc,
            peer_uses_json,
            DataChannelMessage::ActiveDisplay(active_idx),
        );
        send_dc_msg(
            rt_handle,
            dc,
            peer_uses_json,
            DataChannelMessage::Telemetry(HostTelemetry {
                width,
                height,
                encoder_name: enc_name.clone(),
                capture_fps: 0.0,
                encode_ms: 0.5,
                bitrate_kbps: cfg.quality.bitrate_kbps,
                zero_copy_gpu: true,
                active_display: active_idx,
                host_locked: false,
                can_remote_unlock,
            }),
        );

        let started_at = Instant::now();
        let mut got_first_pkt = false;
        let mut last_telemetry = Instant::now();
        let mut frames_in_window = 0u32;

        while !stop_flag.load(Ordering::SeqCst) {
            if is_host_session_locked() {
                desired_display.store(active_idx, Ordering::SeqCst);
                display_changed.store(true, Ordering::SeqCst);
                anyhow::bail!(
                    "session locked mid-stream; handing over to DRM/KMS scanout for native lock screen"
                );
            }

            if display_changed.swap(false, Ordering::SeqCst) {
                let target = desired_display.load(Ordering::SeqCst);
                if target < portal.streams.len() {
                    active_idx = target;
                    portal_refreshed = false;
                    info!(active_display = active_idx, "switching Zero-Copy Wayland monitor");
                    break;
                }
            }

            if keyframe_requested.load(Ordering::SeqCst)
                && started_at.elapsed() >= Duration::from_millis(350)
            {
                keyframe_requested.store(false, Ordering::SeqCst);
                info!("restarting Zero-Copy encoder to emit immediate IDR keyframe");
                break;
            }

            if let Some(pkt) = zc_enc.recv_packet_timeout(Duration::from_millis(45)) {
                got_first_pkt = true;
                portal_refreshed = false;
                frames_in_window += 1;
                let sample = Sample {
                    data: Bytes::from(pkt.data),
                    duration: pkt.duration,
                    ..Default::default()
                };
                let _ = rt_handle.block_on(video_track.write_sample(&sample));
            } else if zc_enc.has_exited()
                || (!got_first_pkt && started_at.elapsed() >= Duration::from_secs(4))
            {
                // First try silently refreshing the cached PipeWire portal session (using the
                // saved restore token) in case a monitor's PipeWire node_id went stale.
                if !portal_refreshed {
                    portal_refreshed = true;
                    warn!(
                        active_display = active_idx,
                        "zero-copy PipeWire stream stalled or exited; refreshing Wayland portal session"
                    );
                    drop(zc_enc);
                    WaylandPortalSession::invalidate_shared();
                    if let Ok(fresh) = WaylandPortalSession::get_or_open_shared(
                        cfg.quality.max_width,
                        cfg.quality.max_height,
                    ) {
                        portal = fresh;
                        displays = portal.streams.iter().map(|s| s.display.clone()).collect();
                        active_idx = active_idx.min(portal.streams.len().saturating_sub(1));
                        break;
                    }
                }
                // Preserve the requested monitor when handing over to the standard/KMS pipeline!
                desired_display.store(active_idx, Ordering::SeqCst);
                display_changed.store(true, Ordering::SeqCst);
                anyhow::bail!(
                    "zero-copy pipeline produced no frames; falling back to KMS/standard pipeline"
                );
            }

            if last_telemetry.elapsed() >= Duration::from_millis(500) {
                let secs = last_telemetry.elapsed().as_secs_f32().max(0.001);
                send_dc_msg(
                    rt_handle,
                    dc,
                    peer_uses_json,
                    DataChannelMessage::DisplayList(displays.clone()),
                );
                send_dc_msg(
                    rt_handle,
                    dc,
                    peer_uses_json,
                    DataChannelMessage::Telemetry(HostTelemetry {
                        width,
                        height,
                        encoder_name: enc_name.clone(),
                        capture_fps: frames_in_window as f32 / secs,
                        encode_ms: 0.5,
                        bitrate_kbps: cfg.quality.bitrate_kbps,
                        zero_copy_gpu: true,
                        active_display: active_idx,
                        host_locked: false,
                        can_remote_unlock,
                    }),
                );
                last_telemetry = Instant::now();
                frames_in_window = 0;
            }
        }
    }
    Ok(())
}

fn fit_output_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let mw = max_w.max(64);
    let mh = max_h.max(64);
    let scale = (mw as f64 / src_w.max(1) as f64)
        .min(mh as f64 / src_h.max(1) as f64)
        .min(1.0);
    let w = (((src_w as f64 * scale).round() as u32).max(64)) & !1;
    let h = (((src_h as f64 * scale).round() as u32).max(64)) & !1;
    (w, h)
}

#[allow(clippy::too_many_arguments)]
fn run_standard_capture_pipeline(
    rt_handle: &tokio::runtime::Handle,
    cfg: &HostSessionConfig,
    video_track: &Arc<TrackLocalStaticSample>,
    dc: &Arc<RTCDataChannel>,
    peer_uses_json: &Arc<AtomicBool>,
    keyframe_requested: &Arc<AtomicBool>,
    pointer_map: &Arc<Mutex<PointerMapping>>,
    desired_display: &Arc<AtomicUsize>,
    display_changed: &Arc<AtomicBool>,
    cursor_norm: &Arc<Mutex<(f32, f32)>>,
    can_remote_unlock: bool,
    stop_flag: &Arc<AtomicBool>,
) {
    let mut capturer = match create_default_capturer(
        cfg.quality.max_width,
        cfg.quality.max_height,
        cfg.force_synthetic_capture,
    ) {
        Ok(c) => c,
        Err(err) => {
            warn!("host screen capturer init failed: {err}");
            return;
        }
    };

    // If a specific monitor was already requested (e.g. handed over from Zero-Copy fallback),
    // select it immediately before creating the initial encoder so we stay on the chosen display.
    if display_changed.swap(false, Ordering::SeqCst) {
        let target = desired_display.load(Ordering::SeqCst);
        if target < capturer.displays().len() && target != capturer.active_display() {
            let _ = capturer.select_display(target);
        }
    }

    let (mut width, mut height) = capturer.dimensions();
    let mut displays = capturer.displays();
    let mut active_idx = capturer.active_display();
    #[cfg(target_os = "linux")]
    let os_bounds = sharedesk_capture::wayland_portal::query_linux_virtual_desktop_bounds();
    #[cfg(not(target_os = "linux"))]
    let os_bounds: Option<(i32, i32, u32, u32)> = None;
    *pointer_map.lock().unwrap() = PointerMapping::from_displays(&displays, active_idx, os_bounds);
    let mut prefer_hw = cfg.quality.prefer_hardware;

    let make_enc_cfg = |w: u32, h: u32, use_hw: bool| {
        let (out_w, out_h) =
            fit_output_dimensions(w, h, cfg.quality.max_width, cfg.quality.max_height);
        EncoderConfig {
            width: w,
            height: h,
            out_width: Some(out_w),
            out_height: Some(out_h),
            fps: cfg.quality.target_fps.clamp(10, 120),
            bitrate_kbps: cfg.quality.bitrate_kbps.clamp(500, 50_000),
            codec: VideoCodec::H264,
            prefer_hardware: use_hw,
            keyint_frames: cfg.quality.target_fps.clamp(15, 60),
        }
    };

    let mut enc_cfg = make_enc_cfg(width, height, prefer_hw);
    let mut out_width = enc_cfg.out_width.unwrap_or(width);
    let mut out_height = enc_cfg.out_height.unwrap_or(height);

    info!(
        backend = capturer.backend_name(),
        capture_width = width,
        capture_height = height,
        out_width,
        out_height,
        displays = displays.len(),
        fps = cfg.quality.target_fps,
        bitrate_kbps = cfg.quality.bitrate_kbps,
        "host capture pipeline started"
    );

    let mut encoder = match LowLatencyEncoder::start(enc_cfg.clone()) {
        Ok(e) => e,
        Err(err) => {
            warn!("host encoder init failed: {err}");
            return;
        }
    };

    let mut encoder_name = encoder.encoder_name().to_string();
    let frame_interval = Duration::from_secs_f64(1.0 / enc_cfg.fps as f64);
    let mut last_telemetry = Instant::now();
    let mut frames_in_window = 0u32;
    let mut encode_ms_acc = 0.0f32;
    let mut sent_display_list = false;
    let mut pushed_since_start = 0u32;
    let mut packets_since_start = 0u64;
    let mut encoder_started_at = Instant::now();

    while !stop_flag.load(Ordering::SeqCst) {
        let loop_start = Instant::now();

        // Handle live multi-monitor switch requested by Viewer
        if display_changed.swap(false, Ordering::SeqCst) {
            let target = desired_display.load(Ordering::SeqCst);
            match capturer.select_display(target) {
                Ok(disp) => {
                    active_idx = disp.index;
                    displays = capturer.displays();
                    let (new_w, new_h) = capturer.dimensions();
                    width = new_w;
                    height = new_h;
                    *pointer_map.lock().unwrap() =
                        PointerMapping::from_displays(&displays, active_idx, os_bounds);
                    enc_cfg = make_enc_cfg(width, height, prefer_hw);
                    out_width = enc_cfg.out_width.unwrap_or(width);
                    out_height = enc_cfg.out_height.unwrap_or(height);
                    encoder.finish();
                    match LowLatencyEncoder::start(enc_cfg.clone()) {
                        Ok(new_enc) => {
                            encoder_name = new_enc.encoder_name().to_string();
                            encoder = new_enc;
                            pushed_since_start = 0;
                            packets_since_start = 0;
                            encoder_started_at = Instant::now();
                        }
                        Err(err) => {
                            warn!("failed to restart encoder on display switch: {err}");
                            break;
                        }
                    }
                    // Send DisplayList, ActiveDisplay, and updated Telemetry (out_width/out_height)
                    // IMMEDIATELY so Viewer resets/resizes its decoder BEFORE the new IDR arrives.
                    send_dc_msg(
                        rt_handle,
                        dc,
                        peer_uses_json,
                        DataChannelMessage::DisplayList(displays.clone()),
                    );
                    send_dc_msg(
                        rt_handle,
                        dc,
                        peer_uses_json,
                        DataChannelMessage::ActiveDisplay(active_idx),
                    );
                    send_dc_msg(
                        rt_handle,
                        dc,
                        peer_uses_json,
                        DataChannelMessage::Telemetry(HostTelemetry {
                            width: out_width,
                            height: out_height,
                            encoder_name: encoder_name.clone(),
                            capture_fps: 0.0,
                            encode_ms: 0.0,
                            bitrate_kbps: enc_cfg.bitrate_kbps,
                            zero_copy_gpu: false,
                            active_display: active_idx,
                            host_locked: is_host_session_locked(),
                            can_remote_unlock,
                        }),
                    );
                    last_telemetry = Instant::now();
                    frames_in_window = 0;
                    encode_ms_acc = 0.0;
                    info!(display = %disp.name, width, height, out_width, out_height, "switched active monitor");
                }
                Err(err) => {
                    warn!("monitor switch failed: {err}");
                }
            }
        }

        // Honor RequestKeyframe from Viewer (only consume flag once cooldown has elapsed!)
        if keyframe_requested.load(Ordering::SeqCst)
            && encoder_started_at.elapsed() >= Duration::from_millis(350)
        {
            keyframe_requested.store(false, Ordering::SeqCst);
            info!("restarting encoder to emit immediate IDR keyframe");
            encoder.finish();
            if let Ok(new_enc) = LowLatencyEncoder::start(enc_cfg.clone()) {
                encoder_name = new_enc.encoder_name().to_string();
                encoder = new_enc;
                pushed_since_start = 0;
                packets_since_start = 0;
                encoder_started_at = Instant::now();
            }
        }

        let frame_res = capturer.next_frame();

        // Detect dynamic resolution change (e.g. DeferredWaylandCapturer opening real display after unlock)
        let (cap_w, cap_h) = capturer.dimensions();
        if cap_w != width || cap_h != height {
            width = cap_w;
            height = cap_h;
            displays = capturer.displays();
            active_idx = capturer.active_display();
            *pointer_map.lock().unwrap() =
                PointerMapping::from_displays(&displays, active_idx, os_bounds);
            enc_cfg = make_enc_cfg(width, height, prefer_hw);
            out_width = enc_cfg.out_width.unwrap_or(width);
            out_height = enc_cfg.out_height.unwrap_or(height);
            encoder.finish();
            if let Ok(new_enc) = LowLatencyEncoder::start(enc_cfg.clone()) {
                encoder_name = new_enc.encoder_name().to_string();
                encoder = new_enc;
                pushed_since_start = 0;
                packets_since_start = 0;
                encoder_started_at = Instant::now();
            }
            sent_display_list = false;
        }

        match frame_res {
            Ok(mut frame) => {
                if frame.width == width && frame.height == height {
                    #[cfg(target_os = "linux")]
                    if capturer.backend_name() == "linux-drm-kmsgrab" {
                        let (cx, cy) = cursor_norm.lock().map(|g| *g).unwrap_or((0.5, 0.5));
                        sharedesk_capture::linux_kms::draw_cursor_overlay(
                            &mut frame.rgba,
                            frame.width,
                            frame.height,
                            cx,
                            cy,
                        );
                    }
                    let _ = cursor_norm;
                    if let Ok(enc_dur) = encoder.push_rgba_frame(&frame.rgba) {
                        pushed_since_start = pushed_since_start.saturating_add(1);
                        frames_in_window += 1;
                        encode_ms_acc += enc_dur.as_secs_f32() * 1000.0;
                    }
                }
            }
            Err(err) => {
                debug!("capture frame error: {err}");
            }
        }

        for pkt in encoder.drain_packets() {
            packets_since_start += 1;
            let sample = Sample {
                data: Bytes::from(pkt.data),
                duration: pkt.duration,
                ..Default::default()
            };
            let _ = rt_handle.block_on(video_track.write_sample(&sample));
        }

        // If a hardware encoder exited or produced zero packets after 45 frames, fall back to libx264!
        if prefer_hw
            && (encoder.has_exited() || (pushed_since_start >= 45 && packets_since_start == 0))
        {
            warn!(
                encoder = %encoder_name,
                "hardware encoder failed to produce H.264 packets; falling back to libx264"
            );
            prefer_hw = false;
            enc_cfg = make_enc_cfg(width, height, false);
            encoder.finish();
            match LowLatencyEncoder::start(enc_cfg.clone()) {
                Ok(sw_enc) => {
                    encoder_name = sw_enc.encoder_name().to_string();
                    encoder = sw_enc;
                    pushed_since_start = 0;
                    packets_since_start = 0;
                    encoder_started_at = Instant::now();
                }
                Err(err) => {
                    warn!("software fallback encoder failed: {err}");
                    break;
                }
            }
        }

        let host_locked = is_host_session_locked();
        if !sent_display_list || last_telemetry.elapsed() >= Duration::from_millis(500) {
            let secs = last_telemetry.elapsed().as_secs_f32().max(0.001);
            send_dc_msg(
                rt_handle,
                dc,
                peer_uses_json,
                DataChannelMessage::DisplayList(displays.clone()),
            );
            send_dc_msg(
                rt_handle,
                dc,
                peer_uses_json,
                DataChannelMessage::ActiveDisplay(active_idx),
            );
            send_dc_msg(
                rt_handle,
                dc,
                peer_uses_json,
                DataChannelMessage::Telemetry(HostTelemetry {
                    width: out_width,
                    height: out_height,
                    encoder_name: encoder_name.clone(),
                    capture_fps: frames_in_window as f32 / secs,
                    encode_ms: if frames_in_window > 0 {
                        encode_ms_acc / frames_in_window as f32
                    } else {
                        0.0
                    },
                    bitrate_kbps: enc_cfg.bitrate_kbps,
                    zero_copy_gpu: false,
                    active_display: active_idx,
                    host_locked,
                    can_remote_unlock,
                }),
            );
            sent_display_list = true;
            last_telemetry = Instant::now();
            frames_in_window = 0;
            encode_ms_acc = 0.0;
        }

        let elapsed = loop_start.elapsed();
        if elapsed < frame_interval {
            std::thread::sleep(frame_interval - elapsed);
        }
    }

    encoder.finish();
    info!("host capture/encode pipeline stopped");
}

pub(crate) const FALLBACK_STUN_URLS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun.cloudflare.com:3478",
];

pub(crate) fn to_rtc_ice_servers(servers: &[IceServerConfig]) -> Vec<RTCIceServer> {
    let mut out = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();
    let mut seen_stun = std::collections::HashSet::new();

    for server in servers {
        let mut urls = Vec::new();
        for raw in &server.urls {
            let u = raw.trim();
            if u.is_empty() {
                continue;
            }
            let lower = u.to_ascii_lowercase();
            if lower.starts_with("stuns:") || lower.starts_with("turns:") {
                continue;
            }
            if lower.starts_with("turn:")
                && (lower.contains("transport=tcp") || lower.contains("transport=tls"))
            {
                continue;
            }
            if lower.starts_with("stun:") {
                if seen_stun.insert(lower.clone()) {
                    urls.push(u.to_string());
                }
                continue;
            }
            if seen_urls.insert(lower) {
                urls.push(u.to_string());
            }
        }
        if urls.is_empty() {
            continue;
        }
        out.push(RTCIceServer {
            urls,
            username: server.username.clone().unwrap_or_default(),
            credential: server.credential.clone().unwrap_or_default(),
        });
    }

    if !servers.is_empty() {
        let missing: Vec<String> = FALLBACK_STUN_URLS
            .iter()
            .filter(|u| !seen_stun.contains(&u.to_ascii_lowercase()))
            .map(|u| (*u).to_string())
            .collect();
        if !missing.is_empty() {
            out.push(RTCIceServer {
                urls: missing,
                username: String::new(),
                credential: String::new(),
            });
        }
    }

    out
}

fn spawn_host_audio_pipeline(
    force_synthetic: bool,
    audio_track: Arc<TrackLocalStaticSample>,
    stop_flag: Arc<AtomicBool>,
) {
    let rt_handle = tokio::runtime::Handle::current();

    std::thread::spawn(move || {
        let mut capturer = create_default_audio_capturer(force_synthetic);
        let mut encoder = match LowLatencyOpusEncoder::start(128) {
            Ok(e) => e,
            Err(err) => {
                warn!("host Opus audio encoder init failed: {err}");
                return;
            }
        };

        info!(
            backend = capturer.backend_name(),
            "host Opus audio pipeline started (48 kHz stereo, 20 ms)"
        );

        let frame_interval = Duration::from_millis(AUDIO_FRAME_MS as u64);
        while !stop_flag.load(Ordering::SeqCst) {
            let start = Instant::now();
            match capturer.next_pcm_frame() {
                Ok(pcm) => {
                    if let Err(err) = encoder.push_pcm(&pcm) {
                        debug!("audio encode push error: {err}");
                        break;
                    }
                }
                Err(err) => {
                    debug!("audio capture error: {err}");
                    std::thread::sleep(frame_interval);
                    continue;
                }
            }

            for pkt in encoder.drain_packets() {
                let sample = Sample {
                    data: Bytes::from(pkt.data),
                    duration: pkt.duration,
                    ..Default::default()
                };
                let _ = rt_handle.block_on(audio_track.write_sample(&sample));
            }

            if force_synthetic {
                let elapsed = start.elapsed();
                if elapsed < frame_interval {
                    std::thread::sleep(frame_interval - elapsed);
                }
            }
        }

        encoder.finish();
        info!("host Opus audio pipeline stopped");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_public_stun_fallbacks_and_filters_unsupported_turn_transports() {
        let servers = vec![IceServerConfig {
            urls: vec![
                "stun:sharedesk.mirx.com.ar:3478".into(),
                "turn:sharedesk.mirx.com.ar:3478?transport=udp".into(),
                "turn:sharedesk.mirx.com.ar:3478?transport=tcp".into(),
                "turns:sharedesk.mirx.com.ar:5349?transport=tcp".into(),
            ],
            username: Some("user".into()),
            credential: Some("pass".into()),
        }];

        let converted = to_rtc_ice_servers(&servers);
        assert_eq!(converted.len(), 2);
        assert_eq!(
            converted[0].urls,
            vec![
                "stun:sharedesk.mirx.com.ar:3478".to_string(),
                "turn:sharedesk.mirx.com.ar:3478?transport=udp".to_string(),
            ]
        );
        assert_eq!(converted[0].username, "user");
        assert_eq!(converted[1].urls.len(), 2);
        assert!(converted[1].urls.iter().any(|u| u.contains("google.com")));
        assert!(converted[1].urls.iter().any(|u| u.contains("cloudflare.com")));
    }

    #[test]
    fn empty_ice_server_list_remains_local_only() {
        assert!(to_rtc_ice_servers(&[]).is_empty());
    }

    #[test]
    fn normalizes_empty_ice_mid_for_mobile_webrtc() {
        assert_eq!(
            normalize_ice_metadata(Some(String::new()), None),
            (Some("0".to_string()), Some(0))
        );
        assert_eq!(
            normalize_ice_metadata(None, Some(1)),
            (Some("0".to_string()), Some(1))
        );
        assert_eq!(
            normalize_ice_metadata(Some("2".to_string()), Some(2)),
            (Some("2".to_string()), Some(2))
        );
    }

    #[test]
    fn pointer_mapping_maps_active_monitor_within_dual_monitor_virtual_desktop() {
        let displays = vec![
            DisplayInfo {
                index: 0,
                name: "Monitor 1".into(),
                width: 1920,
                height: 1080,
                x: 0,
                y: 0,
                is_primary: true,
            },
            DisplayInfo {
                index: 1,
                name: "Monitor 2".into(),
                width: 1920,
                height: 1080,
                x: 1920,
                y: 0,
                is_primary: false,
            },
        ];

        let m0 = PointerMapping::from_displays(&displays, 0, None);
        match m0.map_event(&InputEvent::MouseMoveAbs { x: 0.5, y: 0.5 }) {
            InputEvent::MouseMoveAbs { x, y } => {
                assert!((x - 0.25).abs() < 1e-5);
                assert!((y - 0.5).abs() < 1e-5);
            }
            _ => panic!("expected MouseMoveAbs"),
        }

        let m1 = PointerMapping::from_displays(&displays, 1, None);
        match m1.map_event(&InputEvent::MouseMoveAbs { x: 0.5, y: 0.5 }) {
            InputEvent::MouseMoveAbs { x, y } => {
                assert!((x - 0.75).abs() < 1e-5);
                assert!((y - 0.5).abs() < 1e-5);
            }
            _ => panic!("expected MouseMoveAbs"),
        }

        let m_single = PointerMapping::from_displays(&displays[..1], 0, Some((0, 0, 3840, 1080)));
        match m_single.map_event(&InputEvent::MouseMoveAbs { x: 1.0, y: 0.5 }) {
            InputEvent::MouseMoveAbs { x, y } => {
                assert!((x - 0.5).abs() < 1e-5);
                assert!((y - 0.5).abs() < 1e-5);
            }
            _ => panic!("expected MouseMoveAbs"),
        }
    }
}
