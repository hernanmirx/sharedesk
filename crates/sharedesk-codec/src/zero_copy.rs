use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sharedesk_proto::VideoCodec;
use tracing::{info, warn};

use crate::encoder::EncodedPacket;
use crate::nal::AnnexBAccessUnitAssembler;
use crate::probe::select_best_encoder;
use crate::CodecError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroCopyGpuBackend {
    /// Linux GStreamer VA-API (AMD VCN / Intel QuickSync DMA-BUF zero-copy: pipewiresrc -> vapostproc -> vah264enc).
    GstVaApiH264,
    /// Linux GStreamer NVENC (NVIDIA GPU: pipewiresrc -> nvh264enc).
    GstNvencH264,
    /// Not available on this host/platform.
    Unavailable,
}

impl ZeroCopyGpuBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::GstVaApiH264 => "gst-vaapi-zerocopy (vah264enc)",
            Self::GstNvencH264 => "gst-nvenc-zerocopy (nvh264enc)",
            Self::Unavailable => "unavailable",
        }
    }
}

#[cfg(target_os = "linux")]
fn has_gst_plugin(name: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Detect whether direct PipeWire -> GPU H.264 zero-copy encoding is available.
pub fn probe_zero_copy_gpu() -> ZeroCopyGpuBackend {
    #[cfg(target_os = "linux")]
    {
        if !has_gst_plugin("pipewiresrc") || !has_gst_plugin("h264parse") {
            return ZeroCopyGpuBackend::Unavailable;
        }
        if has_gst_plugin("nvh264enc") {
            return ZeroCopyGpuBackend::GstNvencH264;
        }
        if std::path::Path::new("/dev/dri/renderD128").exists()
            && has_gst_plugin("vah264enc")
            && has_gst_plugin("vapostproc")
        {
            return ZeroCopyGpuBackend::GstVaApiH264;
        }
    }
    ZeroCopyGpuBackend::Unavailable
}

/// Human-readable GPU capability summary shown in the ShareDesk UI dashboard.
pub fn probe_gpu_summary() -> String {
    let enc = select_best_encoder(VideoCodec::H264, true)
        .map(|c| {
            if c.hardware {
                format!("GPU HW ({})", c.ffmpeg_name)
            } else {
                format!("CPU ({})", c.ffmpeg_name)
            }
        })
        .unwrap_or_else(|_| "Sin FFmpeg".into());

    match probe_zero_copy_gpu() {
        ZeroCopyGpuBackend::Unavailable => enc,
        zc => format!("{enc} · Zero-Copy {}", zc.name()),
    }
}

/// Direct PipeWire -> GPU H.264 zero-copy streaming encoder (no raw RGBA copies to CPU RAM).
pub struct ZeroCopyPipeWireEncoder {
    backend: ZeroCopyGpuBackend,
    child: Child,
    packet_rx: Receiver<EncodedPacket>,
    _reader_thread: JoinHandle<()>,
}

impl ZeroCopyPipeWireEncoder {
    pub fn start(
        node_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self, CodecError> {
        let backend = probe_zero_copy_gpu();
        if backend == ZeroCopyGpuBackend::Unavailable {
            return Err(CodecError::NoEncoder(VideoCodec::H264));
        }

        let fps_clamped = fps.clamp(15, 120);
        let kbps = bitrate_kbps.clamp(500, 50_000);
        let src_arg = format!("path={node_id}");
        let va_caps = format!("video/x-raw(memory:VAMemory),format=NV12,width={width},height={height}");
        let caps_size = format!("video/x-raw,width={width},height={height}");
        let bitrate_arg = format!("bitrate={kbps}");
        let keyint = fps_clamped.min(30);
        let keyint_arg = format!("key-int-max={keyint}");

        let mut cmd = Command::new("gst-launch-1.0");
        match backend {
            ZeroCopyGpuBackend::GstVaApiH264 => {
                cmd.args([
                    "-q",
                    "pipewiresrc",
                    &src_arg,
                    "do-timestamp=true",
                    "keepalive-time=50",
                    "resend-last=true",
                    "!",
                    "vapostproc",
                    "!",
                    &va_caps,
                    "!",
                    "vah264enc",
                    "rate-control=cbr",
                    &bitrate_arg,
                    &keyint_arg,
                    "b-frames=0",
                    "aud=true",
                    "!",
                    "video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au",
                    "!",
                    "h264parse",
                    "config-interval=-1",
                    "!",
                    "fdsink",
                    "fd=1",
                    "sync=false",
                ]);
            }
            ZeroCopyGpuBackend::GstNvencH264 => {
                cmd.args([
                    "-q",
                    "pipewiresrc",
                    &src_arg,
                    "do-timestamp=true",
                    "keepalive-time=50",
                    "resend-last=true",
                    "!",
                    "videoconvert",
                    "!",
                    "videoscale",
                    "!",
                    &caps_size,
                    "!",
                    "nvh264enc",
                    "preset=low-latency-hq",
                    "rc-mode=cbr",
                    "zerolatency=true",
                    &bitrate_arg,
                    &format!("gop-size={keyint}"),
                    "!",
                    "video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au",
                    "!",
                    "h264parse",
                    "config-interval=-1",
                    "!",
                    "fdsink",
                    "fd=1",
                    "sync=false",
                ]);
            }
            ZeroCopyGpuBackend::Unavailable => unreachable!(),
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        info!(
            backend = backend.name(),
            node_id,
            width,
            height,
            fps = fps_clamped,
            bitrate_kbps = kbps,
            "starting Zero-Copy GPU PipeWire -> H.264 pipeline"
        );

        let mut child = cmd.spawn().map_err(|e| {
            CodecError::Process(format!("failed to spawn zero-copy gst pipeline: {e}"))
        })?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodecError::Process("missing zero-copy gst stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err = String::new();
                let _ = stderr.read_to_string(&mut err);
                if !err.trim().is_empty() {
                    warn!("zero-copy gst stderr: {}", err.trim());
                }
            });
        }

        let (tx, rx) = mpsc::channel();
        let frame_duration = Duration::from_secs_f64(1.0 / fps_clamped as f64);

        let reader_thread = thread::spawn(move || {
            let mut assembler = AnnexBAccessUnitAssembler::new(VideoCodec::H264);
            let mut buf = [0u8; 64 * 1024];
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
                        warn!("zero-copy gst stdout read error: {err}");
                        break;
                    }
                }
            }
        });

        Ok(Self {
            backend,
            child,
            packet_rx: rx,
            _reader_thread: reader_thread,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    pub fn recv_packet_timeout(&self, timeout: Duration) -> Option<EncodedPacket> {
        self.packet_rx.recv_timeout(timeout).ok()
    }

    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for ZeroCopyPipeWireEncoder {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            // Gracefully send SIGTERM first so gst-launch-1.0 cleanly releases its PipeWire
            // stream node and VA-API surfaces before switching monitors.
            let _ = Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            for _ in 0..20 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_summary_probes_cleanly() {
        let summary = probe_gpu_summary();
        assert!(!summary.is_empty());
    }
}

