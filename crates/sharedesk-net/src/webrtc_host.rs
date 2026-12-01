use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use tokio::sync::Notify;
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
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

use sharedesk_audio::{create_default_audio_capturer, LowLatencyOpusEncoder, AUDIO_FRAME_MS};
use sharedesk_capture::create_default_capturer;
use sharedesk_codec::{
    probe_zero_copy_gpu, EncoderConfig, LowLatencyEncoder, ZeroCopyGpuBackend,
    ZeroCopyPipeWireEncoder,
};
use sharedesk_input::create_default_injector;
use sharedesk_proto::{
    ClientToServer, DataChannelMessage, DisplayInfo, HostTelemetry, IceServerConfig,
    StreamQuality, VideoCodec,
};

use crate::file_transfer::{handle_incoming_file_msg, send_file_over_dc, FileTransferState};
use crate::signaling::SignalingHandle;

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
}

impl HostSession {
    /// Create a WebRTC Host peer connection with:
    /// - H.264 low-latency video track (Zero-Copy GPU VA-API/NVENC on Wayland, or DXGI/X11 + HW encoder)
    /// - Opus 48 kHz low-delay audio track
    /// - `sharedesk-control` DataChannel (input, RTT ping/pong, clipboard, multi-monitor switching)
    /// - `sharedesk-files` DataChannel (bidirectional chunked file transfer with SHA-256 verification)
    pub async fn start(cfg: HostSessionConfig, signaling: SignalingHandle) -> Result<Self> {
        let mut media_engine = MediaEngine::default();
        media_engine.register_default_codecs()?;

        let mut registry = Registry::new();
        registry = register_default_interceptors(registry, &mut media_engine)?;

        let mut setting_engine = SettingEngine::default();
        setting_engine.set_include_loopback_candidate(true);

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

        // Attach H.264 low-latency video track
        let video_track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_H264.to_owned(),
                ..Default::default()
            },
            "sharedesk-video".to_owned(),
            "sharedesk-stream".to_owned(),
        ));
        let _rtp_sender = pc
            .add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
            .await?;

        // Attach Opus low-latency audio track (48 kHz stereo, 20 ms frames) if enabled
        let audio_track = if cfg.quality.enable_audio {
            let track = Arc::new(TrackLocalStaticSample::new(
                RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    ..Default::default()
                },
                "sharedesk-audio".to_owned(),
                "sharedesk-stream".to_owned(),
            ));
            let _ = pc
                .add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>)
                .await?;
            Some(track)
        } else {
            None
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let keyframe_notify = Arc::new(Notify::new());
        let screen_dims = Arc::new(Mutex::new((1280u32, 720u32)));
        let desired_display = Arc::new(AtomicUsize::new(0));
        let display_changed = Arc::new(AtomicBool::new(false));

        // 1. Control DataChannel (input + telemetry + clipboard + multi-monitor + RTT)
        let dc = pc.create_data_channel("sharedesk-control", None).await?;
        let dc_for_telemetry = Arc::clone(&dc);

        {
            let injector = Arc::new(Mutex::new(create_default_injector()));
            let dims = Arc::clone(&screen_dims);
            let dc_reply = Arc::clone(&dc);
            let kf_notify = Arc::clone(&keyframe_notify);
            let desired_disp = Arc::clone(&desired_display);
            let disp_changed = Arc::clone(&display_changed);

            dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                let injector = Arc::clone(&injector);
                let dims = Arc::clone(&dims);
                let dc_reply = Arc::clone(&dc_reply);
                let kf_notify = Arc::clone(&kf_notify);
                let desired_disp = Arc::clone(&desired_disp);
                let disp_changed = Arc::clone(&disp_changed);
                Box::pin(async move {
                    let Ok(decoded) = DataChannelMessage::from_bytes(&msg.data) else {
                        return;
                    };
                    match decoded {
                        DataChannelMessage::Input(ev) => {
                            let (w, h) = *dims.lock().unwrap();
                            if let Ok(mut inj) = injector.lock() {
                                if let Err(err) = inj.inject(&ev, w, h) {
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
                            if let Ok(bytes) = pong.to_bytes() {
                                let _ = dc_reply.send(&Bytes::from(bytes)).await;
                            }
                        }
                        DataChannelMessage::RequestKeyframe => {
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

        // Forward local ICE candidates via signaling server
        {
            let sig = signaling.clone();
            let sid = cfg.session_id;
            pc.on_ice_candidate(Box::new(move |cand| {
                let sig = sig.clone();
                Box::pin(async move {
                    if let Some(c) = cand {
                        if let Ok(init) = c.to_json() {
                            let _ = sig.send(ClientToServer::IceCandidate {
                                session_id: sid,
                                candidate: init.candidate,
                                sdp_mid: init.sdp_mid,
                                sdp_mline_index: init.sdp_mline_index,
                            });
                        }
                    }
                })
            }));
        }

        // Monitor peer connection state
        {
            let stop = Arc::clone(&stop_flag);
            let sid = cfg.session_id;
            pc.on_peer_connection_state_change(Box::new(move |state| {
                let stop = Arc::clone(&stop);
                Box::pin(async move {
                    info!(%sid, ?state, "host peer connection state changed");
                    if matches!(
                        state,
                        RTCPeerConnectionState::Failed
                            | RTCPeerConnectionState::Closed
                            | RTCPeerConnectionState::Disconnected
                    ) {
                        stop.store(true, Ordering::SeqCst);
                    }
                })
            }));
        }

        // Create and send SDP Offer
        let offer = pc.create_offer(None).await?;
        let sdp = offer.sdp.clone();
        pc.set_local_description(offer).await?;
        signaling.send(ClientToServer::SdpOffer {
            session_id: cfg.session_id,
            sdp,
        })?;

        // Spawn video capture/encode pipeline (Zero-Copy GPU on Wayland when available, else standard HW/SW)
        spawn_host_video_pipeline(
            cfg.clone(),
            video_track,
            dc_for_telemetry,
            screen_dims,
            desired_display,
            display_changed,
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
        })
    }

    pub async fn send_file(&self, path: PathBuf) -> Result<Uuid> {
        send_file_over_dc(Arc::clone(&self.file_dc), Arc::clone(&self.file_state), path).await
    }

    pub async fn apply_answer(&self, sdp: String) -> Result<()> {
        let answer = RTCSessionDescription::answer(sdp)?;
        self.pc.set_remote_description(answer).await?;
        Ok(())
    }

    pub async fn add_ice_candidate(
        &self,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    ) -> Result<()> {
        self.pc
            .add_ice_candidate(RTCIceCandidateInit {
                candidate,
                sdp_mid,
                sdp_mline_index,
                username_fragment: None,
            })
            .await?;
        Ok(())
    }

    pub async fn close(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.keyframe_notify.notify_waiters();
        let _ = self.pc.close().await;
    }
}

fn send_dc_msg(rt: &tokio::runtime::Handle, dc: &Arc<RTCDataChannel>, msg: DataChannelMessage) {
    if let Ok(bytes) = msg.to_bytes() {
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
    screen_dims: Arc<Mutex<(u32, u32)>>,
    desired_display: Arc<AtomicUsize>,
    display_changed: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
) {
    let rt_handle = tokio::runtime::Handle::current();

    std::thread::spawn(move || {
        // Fast path on Linux Wayland: direct PipeWire -> GPU VA-API / NVENC Zero-Copy H.264!
        #[cfg(target_os = "linux")]
        if !cfg.force_synthetic_capture
            && cfg.quality.prefer_hardware
            && std::env::var_os("WAYLAND_DISPLAY").is_some()
            && probe_zero_copy_gpu() != ZeroCopyGpuBackend::Unavailable
        {
            match run_wayland_zero_copy_pipeline(
                &rt_handle,
                &cfg,
                &video_track,
                &dc,
                &screen_dims,
                &desired_display,
                &display_changed,
                &stop_flag,
            ) {
                Ok(()) => return,
                Err(err) => {
                    warn!("Zero-Copy Wayland GPU pipeline unavailable ({err}); falling back to standard pipeline");
                }
            }
        }

        run_standard_capture_pipeline(
            &rt_handle,
            &cfg,
            &video_track,
            &dc,
            &screen_dims,
            &desired_display,
            &display_changed,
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
    screen_dims: &Arc<Mutex<(u32, u32)>>,
    desired_display: &Arc<AtomicUsize>,
    display_changed: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
) -> Result<()> {
    use sharedesk_capture::wayland_portal::WaylandPortalSession;

    let portal = WaylandPortalSession::open(cfg.quality.max_width, cfg.quality.max_height)
        .map_err(|e| anyhow::anyhow!(e))?;
    let displays: Vec<DisplayInfo> = portal.streams.iter().map(|s| s.display.clone()).collect();
    let mut active_idx = 0usize;

    while !stop_flag.load(Ordering::SeqCst) {
        let stream = &portal.streams[active_idx.min(portal.streams.len() - 1)];
        let width = stream.display.width;
        let height = stream.display.height;
        *screen_dims.lock().unwrap() = (width, height);

        let zc_enc = ZeroCopyPipeWireEncoder::start(
            stream.node_id,
            width,
            height,
            cfg.quality.target_fps,
            cfg.quality.bitrate_kbps,
        )?;
        let enc_name = zc_enc.backend_name().to_string();
        send_dc_msg(rt_handle, dc, DataChannelMessage::DisplayList(displays.clone()));
        send_dc_msg(rt_handle, dc, DataChannelMessage::ActiveDisplay(active_idx));

        let mut last_telemetry = Instant::now();
        let mut frames_in_window = 0u32;

        while !stop_flag.load(Ordering::SeqCst) {
            if display_changed.swap(false, Ordering::SeqCst) {
                let target = desired_display.load(Ordering::SeqCst);
                if target < portal.streams.len() && target != active_idx {
                    active_idx = target;
                    info!(active_display = active_idx, "switching Zero-Copy Wayland monitor");
                    break;
                }
            }

            if let Some(pkt) = zc_enc.recv_packet_timeout(Duration::from_millis(50)) {
                frames_in_window += 1;
                let track = Arc::clone(video_track);
                let sample = Sample {
                    data: Bytes::from(pkt.data),
                    duration: pkt.duration,
                    ..Default::default()
                };
                rt_handle.spawn(async move {
                    let _ = track.write_sample(&sample).await;
                });
            }

            if last_telemetry.elapsed() >= Duration::from_millis(500) {
                let secs = last_telemetry.elapsed().as_secs_f32().max(0.001);
                send_dc_msg(
                    rt_handle,
                    dc,
                    DataChannelMessage::DisplayList(displays.clone()),
                );
                send_dc_msg(
                    rt_handle,
                    dc,
                    DataChannelMessage::Telemetry(HostTelemetry {
                        width,
                        height,
                        encoder_name: enc_name.clone(),
                        capture_fps: frames_in_window as f32 / secs,
                        encode_ms: 0.5,
                        bitrate_kbps: cfg.quality.bitrate_kbps,
                        zero_copy_gpu: true,
                        active_display: active_idx,
                    }),
                );
                last_telemetry = Instant::now();
                frames_in_window = 0;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_standard_capture_pipeline(
    rt_handle: &tokio::runtime::Handle,
    cfg: &HostSessionConfig,
    video_track: &Arc<TrackLocalStaticSample>,
    dc: &Arc<RTCDataChannel>,
    screen_dims: &Arc<Mutex<(u32, u32)>>,
    desired_display: &Arc<AtomicUsize>,
    display_changed: &Arc<AtomicBool>,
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

    let (mut width, mut height) = capturer.dimensions();
    *screen_dims.lock().unwrap() = (width, height);
    let mut displays = capturer.displays();
    let mut active_idx = capturer.active_display();

    info!(
        backend = capturer.backend_name(),
        width,
        height,
        displays = displays.len(),
        fps = cfg.quality.target_fps,
        bitrate_kbps = cfg.quality.bitrate_kbps,
        "host capture pipeline started"
    );

    let make_enc_cfg = |w: u32, h: u32| EncoderConfig {
        width: w,
        height: h,
        fps: cfg.quality.target_fps.clamp(10, 120),
        bitrate_kbps: cfg.quality.bitrate_kbps.clamp(500, 50_000),
        codec: VideoCodec::H264,
        prefer_hardware: cfg.quality.prefer_hardware,
        keyint_frames: cfg.quality.target_fps.clamp(15, 120),
    };

    let mut enc_cfg = make_enc_cfg(width, height);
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

    while !stop_flag.load(Ordering::SeqCst) {
        let loop_start = Instant::now();

        // Handle live multi-monitor switch requested by Viewer
        if display_changed.swap(false, Ordering::SeqCst) {
            let target = desired_display.load(Ordering::SeqCst);
            match capturer.select_display(target) {
                Ok(disp) => {
                    active_idx = disp.index;
                    displays = capturer.displays();
                    send_dc_msg(rt_handle, dc, DataChannelMessage::ActiveDisplay(active_idx));
                    if disp.width != width || disp.height != height {
                        width = disp.width;
                        height = disp.height;
                        *screen_dims.lock().unwrap() = (width, height);
                        enc_cfg = make_enc_cfg(width, height);
                        encoder.finish();
                        match LowLatencyEncoder::start(enc_cfg.clone()) {
                            Ok(new_enc) => {
                                encoder_name = new_enc.encoder_name().to_string();
                                encoder = new_enc;
                            }
                            Err(err) => {
                                warn!("failed to restart encoder on display switch: {err}");
                                break;
                            }
                        }
                    }
                    info!(display = %disp.name, width, height, "switched active monitor");
                }
                Err(err) => {
                    warn!("monitor switch failed: {err}");
                }
            }
        }

        match capturer.next_frame() {
            Ok(frame) => {
                if frame.width == width && frame.height == height {
                    if let Ok(enc_dur) = encoder.push_rgba_frame(&frame.rgba) {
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
            let track = Arc::clone(video_track);
            let sample = Sample {
                data: Bytes::from(pkt.data),
                duration: pkt.duration,
                ..Default::default()
            };
            rt_handle.spawn(async move {
                let _ = track.write_sample(&sample).await;
            });
        }

        if !sent_display_list || last_telemetry.elapsed() >= Duration::from_millis(500) {
            let secs = last_telemetry.elapsed().as_secs_f32().max(0.001);
            send_dc_msg(
                rt_handle,
                dc,
                DataChannelMessage::DisplayList(displays.clone()),
            );
            send_dc_msg(rt_handle, dc, DataChannelMessage::ActiveDisplay(active_idx));
            send_dc_msg(
                rt_handle,
                dc,
                DataChannelMessage::Telemetry(HostTelemetry {
                    width,
                    height,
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

pub(crate) fn to_rtc_ice_servers(servers: &[IceServerConfig]) -> Vec<RTCIceServer> {
    servers
        .iter()
        .map(|s| RTCIceServer {
            urls: s.urls.clone(),
            username: s.username.clone().unwrap_or_default(),
            credential: s.credential.clone().unwrap_or_default(),
            ..Default::default()
        })
        .collect()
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
                let track = Arc::clone(&audio_track);
                let sample = Sample {
                    data: Bytes::from(pkt.data),
                    duration: pkt.duration,
                    ..Default::default()
                };
                rt_handle.spawn(async move {
                    let _ = track.write_sample(&sample).await;
                });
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
