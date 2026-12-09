use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sharedesk_proto::VideoCodec;
use tracing::warn;

use crate::nal::AnnexBAccessUnitAssembler;
use crate::probe::{select_best_encoder, EncoderCandidate};
use crate::{ffmpeg_command, CodecError};

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub out_width: Option<u32>,
    pub out_height: Option<u32>,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub prefer_hardware: bool,
    pub keyint_frames: u32,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            out_width: None,
            out_height: None,
            fps: 60,
            bitrate_kbps: 8_000,
            codec: VideoCodec::H264,
            prefer_hardware: true,
            keyint_frames: 60,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EncodedPacket {
    /// Annex-B bitstream for one Access Unit (ready for WebRTC H.264/HEVC RTP packetization).
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    pub duration: Duration,
}

/// Persistent ultra-low-latency streaming encoder backed by FFmpeg hardware/software encoders
/// configured with zero B-frames, single-frame VBV buffer, and instant packet flushing.
pub struct LowLatencyEncoder {
    config: EncoderConfig,
    candidate: EncoderCandidate,
    child: Child,
    stdin: Option<ChildStdin>,
    packet_rx: Receiver<EncodedPacket>,
    _reader_thread: JoinHandle<()>,
}

impl LowLatencyEncoder {
    pub fn start(config: EncoderConfig) -> Result<Self, CodecError> {
        let candidate = select_best_encoder(config.codec, config.prefer_hardware)?;
        Self::start_with_candidate(config, candidate)
    }

    pub fn start_with_candidate(
        config: EncoderConfig,
        candidate: EncoderCandidate,
    ) -> Result<Self, CodecError> {
        let mut cmd = ffmpeg_command();
        cmd.args(["-hide_banner", "-loglevel", "error"]);

        if candidate.ffmpeg_name.ends_with("_vaapi") {
            cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
        }

        let size_arg = format!("{}x{}", config.width, config.height);
        let fps_arg = config.fps.max(1).to_string();
        let bitrate_arg = format!("{}k", config.bitrate_kbps.max(500));
        // Keep VBV tight for low latency while leaving room for 1080p IDR keyframes.
        let bufsize_kbps = (config.bitrate_kbps / 2).max(1000);
        let bufsize_arg = format!("{bufsize_kbps}k");
        let keyint_arg = config.keyint_frames.clamp(15, 60).to_string();

        cmd.args([
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &size_arg,
            "-r",
            &fps_arg,
            "-i",
            "pipe:0",
        ]);

        let target_w = config.out_width.unwrap_or(config.width) & !1;
        let target_h = config.out_height.unwrap_or(config.height) & !1;
        let needs_scale = target_w >= 64
            && target_h >= 64
            && (target_w != config.width || target_h != config.height);

        if candidate.ffmpeg_name.ends_with("_vaapi") {
            let vf = if needs_scale {
                format!("scale={target_w}:{target_h}:flags=fast_bilinear,format=nv12,hwupload")
            } else {
                "format=nv12,hwupload".to_string()
            };
            cmd.args(["-vf", &vf]);
        } else {
            if needs_scale {
                let vf = format!("scale={target_w}:{target_h}:flags=fast_bilinear");
                cmd.args(["-vf", &vf]);
            }
            cmd.args(["-pix_fmt", "yuv420p"]);
        }

        cmd.args([
            "-c:v",
            candidate.ffmpeg_name,
            "-bf",
            "0",
            "-g",
            &keyint_arg,
            "-b:v",
            &bitrate_arg,
            "-maxrate",
            &bitrate_arg,
            "-bufsize",
            &bufsize_arg,
        ]);

        match candidate.ffmpeg_name {
            "libx264" => {
                cmd.args([
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-profile:v",
                    "baseline",
                    "-x264-params",
                    "repeat-headers=1:aud=1:sliced-threads=1",
                ]);
            }
            "h264_nvenc" => {
                cmd.args([
                    "-preset",
                    "p1",
                    "-tune",
                    "ull",
                    "-profile:v",
                    "baseline",
                    "-zerolatency",
                    "1",
                    "-rc",
                    "cbr",
                    "-delay",
                    "0",
                ]);
            }
            "hevc_nvenc" | "av1_nvenc" => {
                cmd.args([
                    "-preset",
                    "p1",
                    "-tune",
                    "ull",
                    "-zerolatency",
                    "1",
                    "-rc",
                    "cbr",
                    "-delay",
                    "0",
                ]);
            }
            "h264_vaapi" => {
                cmd.args([
                    "-profile:v",
                    "constrained_baseline",
                    "-rc_mode",
                    "CBR",
                    "-aud",
                    "1",
                ]);
            }
            "hevc_vaapi" => {
                cmd.args(["-rc_mode", "CBR", "-aud", "1"]);
            }
            "h264_qsv" => {
                cmd.args(["-profile:v", "baseline", "-preset", "veryfast", "-look_ahead", "0"]);
            }
            "hevc_qsv" => {
                cmd.args(["-preset", "veryfast", "-look_ahead", "0"]);
            }
            "h264_amf" => {
                cmd.args([
                    "-profile:v",
                    "constrained_baseline",
                    "-usage",
                    "ultralowlatency",
                    "-rc",
                    "cbr",
                ]);
            }
            "hevc_amf" => {
                cmd.args(["-usage", "ultralowlatency", "-rc", "cbr"]);
            }
            "h264_mf" => {
                cmd.args([
                    "-profile:v",
                    "baseline",
                    "-rate_control",
                    "cbr",
                    "-scenario",
                    "display_remoting",
                ]);
            }
            "hevc_mf" => {
                cmd.args(["-rate_control", "cbr", "-scenario", "display_remoting"]);
            }
            "libx265" => {
                cmd.args([
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-x265-params",
                    "repeat-headers=1:aud=1",
                ]);
            }
            _ => {}
        }

        let out_fmt = match config.codec {
            VideoCodec::H264 => "h264",
            VideoCodec::Hevc => "hevc",
            VideoCodec::Av1 => "obu",
        };
        cmd.args(["-flush_packets", "1", "-f", out_fmt, "pipe:1"]);

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| CodecError::Process(format!("failed to spawn ffmpeg encoder: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodecError::Process("missing encoder stdin".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodecError::Process("missing encoder stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err_buf = String::new();
                let _ = stderr.read_to_string(&mut err_buf);
                if !err_buf.trim().is_empty() {
                    warn!("ffmpeg encoder stderr: {}", err_buf.trim());
                }
            });
        }

        let (tx, rx) = mpsc::channel::<EncodedPacket>();
        let codec = config.codec;
        let frame_duration = Duration::from_secs_f64(1.0 / config.fps.max(1) as f64);

        let reader_thread = thread::spawn(move || {
            let mut assembler = AnnexBAccessUnitAssembler::new(codec);
            let mut buf = [0u8; 32 * 1024];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        for au in assembler.push_bytes(&buf[..n]) {
                            let pkt = EncodedPacket {
                                data: au.annex_b,
                                is_keyframe: au.is_keyframe,
                                duration: frame_duration,
                            };
                            if tx.send(pkt).is_err() {
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        warn!("encoder stdout read error: {err}");
                        break;
                    }
                }
            }
            for au in assembler.flush() {
                let _ = tx.send(EncodedPacket {
                    data: au.annex_b,
                    is_keyframe: au.is_keyframe,
                    duration: frame_duration,
                });
            }
        });

        Ok(Self {
            config,
            candidate,
            child,
            stdin: Some(stdin),
            packet_rx: rx,
            _reader_thread: reader_thread,
        })
    }

    pub fn encoder_name(&self) -> &'static str {
        self.candidate.ffmpeg_name
    }

    pub fn is_hardware(&self) -> bool {
        self.candidate.hardware
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Push one raw RGBA8 frame (`width * height * 4` bytes) into the encoder pipe.
    pub fn push_rgba_frame(&mut self, rgba: &[u8]) -> Result<Duration, CodecError> {
        let expected = (self.config.width * self.config.height * 4) as usize;
        if rgba.len() != expected {
            return Err(CodecError::Process(format!(
                "frame size mismatch: got {} bytes, expected {} ({}x{} RGBA)",
                rgba.len(),
                expected,
                self.config.width,
                self.config.height
            )));
        }
        let start = Instant::now();
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CodecError::Process("encoder stdin closed".into()))?;
        stdin.write_all(rgba)?;
        stdin.flush()?;
        Ok(start.elapsed())
    }

    /// Non-blocking drain of all ready encoded Access Units.
    pub fn drain_packets(&self) -> Vec<EncodedPacket> {
        let mut out = Vec::new();
        while let Ok(pkt) = self.packet_rx.try_recv() {
            out.push(pkt);
        }
        out
    }

    /// Wait up to `timeout` for the next encoded Access Unit.
    pub fn recv_packet_timeout(&self, timeout: Duration) -> Option<EncodedPacket> {
        self.packet_rx.recv_timeout(timeout).ok()
    }

    /// Close stdin to flush remaining frames cleanly.
    pub fn finish(&mut self) {
        self.stdin.take();
    }
}

impl Drop for LowLatencyEncoder {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

