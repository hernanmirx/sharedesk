use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sharedesk_proto::VideoCodec;
use tracing::{debug, warn};

use crate::{ffmpeg_command, CodecError};

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 ready for direct `wgpu` texture upload.
    pub rgba: Vec<u8>,
}

/// Persistent low-latency Annex-B H.264/HEVC/AV1 decoder producing RGBA8 frames.
pub struct LowLatencyDecoder {
    width: u32,
    height: u32,
    child: Child,
    stdin: Option<ChildStdin>,
    frame_rx: Receiver<DecodedFrame>,
    _reader_thread: JoinHandle<()>,
}

impl LowLatencyDecoder {
    pub fn start(codec: VideoCodec, width: u32, height: u32) -> Result<Self, CodecError> {
        // Software H.264 decoding with low_delay is <2% CPU and avoids driver-specific
        // -hwaccel auto failures on raw Annex-B pipes across Windows/Linux GPUs.
        Self::start_with_hwaccel(codec, width, height, false)
    }

    pub fn start_with_hwaccel(
        codec: VideoCodec,
        width: u32,
        height: u32,
        prefer_hwaccel: bool,
    ) -> Result<Self, CodecError> {
        let in_fmt = match codec {
            VideoCodec::H264 => "h264",
            VideoCodec::Hevc => "hevc",
            VideoCodec::Av1 => "obu",
        };
        let scale_filter = format!("scale={width}:{height}:flags=fast_bilinear");

        let mut cmd = ffmpeg_command();
        cmd.args(["-hide_banner", "-loglevel", "error"]);
        if prefer_hwaccel {
            cmd.args(["-hwaccel", "auto"]);
        }
        cmd.args([
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-flags",
            "low_delay",
            "-threads",
            "1",
            "-f",
            in_fmt,
            "-i",
            "pipe:0",
            "-vf",
            &scale_filter,
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-flush_packets",
            "1",
            "pipe:1",
        ]);

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| CodecError::Process(format!("failed to spawn ffmpeg decoder: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodecError::Process("missing decoder stdin".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodecError::Process("missing decoder stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err_buf = String::new();
                let _ = stderr.read_to_string(&mut err_buf);
                if !err_buf.trim().is_empty() {
                    debug!("ffmpeg decoder stderr: {}", err_buf.trim());
                }
            });
        }

        let (tx, rx) = mpsc::channel::<DecodedFrame>();
        let frame_bytes = (width * height * 4) as usize;

        let reader_thread = thread::spawn(move || {
            loop {
                let mut rgba = vec![0u8; frame_bytes];
                let mut offset = 0;
                while offset < frame_bytes {
                    match stdout.read(&mut rgba[offset..]) {
                        Ok(0) => return,
                        Ok(n) => offset += n,
                        Err(err) => {
                            warn!("decoder stdout read error: {err}");
                            return;
                        }
                    }
                }
                if tx
                    .send(DecodedFrame {
                        width,
                        height,
                        rgba,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });

        Ok(Self {
            width,
            height,
            child,
            stdin: Some(stdin),
            frame_rx: rx,
            _reader_thread: reader_thread,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Feed an Annex-B Access Unit (H.264/HEVC/AV1) into the decoder.
    pub fn push_annex_b(&mut self, annex_b: &[u8]) -> Result<(), CodecError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CodecError::Process("decoder stdin closed".into()))?;
        stdin.write_all(annex_b)?;
        stdin.flush()?;
        Ok(())
    }

    /// Drain all decoded frames and return the newest one (dropping stale frames to stay zero-lag).
    pub fn take_latest_frame(&self) -> Option<DecodedFrame> {
        let mut latest = None;
        while let Ok(frame) = self.frame_rx.try_recv() {
            latest = Some(frame);
        }
        latest
    }

    pub fn recv_frame_timeout(&self, timeout: Duration) -> Option<DecodedFrame> {
        self.frame_rx.recv_timeout(timeout).ok()
    }

    pub fn finish(&mut self) {
        self.stdin.take();
    }

    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for LowLatencyDecoder {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{EncoderConfig, LowLatencyEncoder};

    #[test]
    fn h264_encode_decode_roundtrip() {
        let cfg = EncoderConfig {
            width: 320,
            height: 240,
            out_width: None,
            out_height: None,
            fps: 30,
            bitrate_kbps: 2000,
            codec: VideoCodec::H264,
            prefer_hardware: false,
            keyint_frames: 15,
        };
        let mut enc = LowLatencyEncoder::start(cfg).expect("ffmpeg libx264 encoder should start");
        let mut dec = LowLatencyDecoder::start(VideoCodec::H264, 320, 240)
            .expect("ffmpeg h264 decoder should start");

        // Push 10 synthetic frames (bright teal)
        let mut frame = vec![0u8; 320 * 240 * 4];
        for px in frame.chunks_exact_mut(4) {
            px[0] = 30;
            px[1] = 200;
            px[2] = 150;
            px[3] = 255;
        }
        let mut packets = Vec::new();
        for _ in 0..10 {
            enc.push_rgba_frame(&frame).unwrap();
            if let Some(pkt) = enc.recv_packet_timeout(Duration::from_millis(500)) {
                packets.push(pkt);
            }
        }
        enc.finish();
        while let Some(pkt) = enc.recv_packet_timeout(Duration::from_millis(200)) {
            packets.push(pkt);
        }
        assert!(!packets.is_empty(), "expected at least one H.264 access unit");
        assert!(packets[0].is_keyframe, "first packet should be IDR keyframe");

        for pkt in &packets {
            dec.push_annex_b(&pkt.data).unwrap();
        }
        dec.finish();
        let decoded = dec
            .recv_frame_timeout(Duration::from_secs(2))
            .expect("expected decoded RGBA frame");
        assert_eq!(decoded.width, 320);
        assert_eq!(decoded.height, 240);
        assert_eq!(decoded.rgba.len(), 320 * 240 * 4);
    }
}

