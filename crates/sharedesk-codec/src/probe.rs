use std::process::{Command, Stdio};

use sharedesk_proto::VideoCodec;
use tracing::{debug, info};

use crate::CodecError;

#[derive(Debug, Clone)]
pub struct EncoderCandidate {
    pub ffmpeg_name: &'static str,
    pub hardware: bool,
    pub codec: VideoCodec,
}

/// Ordered hardware-first candidate list for ultra-low-latency encoding on Linux & Windows.
fn candidates_for(codec: VideoCodec, prefer_hardware: bool) -> Vec<EncoderCandidate> {
    let mut list = Vec::new();
    match codec {
        VideoCodec::H264 => {
            if prefer_hardware {
                #[cfg(target_os = "windows")]
                {
                    list.push(EncoderCandidate { ffmpeg_name: "h264_nvenc", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "h264_amf", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "h264_qsv", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "h264_mf", hardware: true, codec });
                }
                #[cfg(target_os = "linux")]
                {
                    list.push(EncoderCandidate { ffmpeg_name: "h264_nvenc", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "h264_vaapi", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "h264_qsv", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "h264_amf", hardware: true, codec });
                }
            }
            list.push(EncoderCandidate { ffmpeg_name: "libx264", hardware: false, codec });
        }
        VideoCodec::Hevc => {
            if prefer_hardware {
                #[cfg(target_os = "windows")]
                {
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_nvenc", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_amf", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_qsv", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_mf", hardware: true, codec });
                }
                #[cfg(target_os = "linux")]
                {
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_nvenc", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_vaapi", hardware: true, codec });
                    list.push(EncoderCandidate { ffmpeg_name: "hevc_qsv", hardware: true, codec });
                }
            }
            list.push(EncoderCandidate { ffmpeg_name: "libx265", hardware: false, codec });
        }
        VideoCodec::Av1 => {
            if prefer_hardware {
                list.push(EncoderCandidate { ffmpeg_name: "av1_nvenc", hardware: true, codec });
                list.push(EncoderCandidate { ffmpeg_name: "av1_vaapi", hardware: true, codec });
                list.push(EncoderCandidate { ffmpeg_name: "av1_qsv", hardware: true, codec });
                list.push(EncoderCandidate { ffmpeg_name: "av1_amf", hardware: true, codec });
            }
            list.push(EncoderCandidate { ffmpeg_name: "libsvtav1", hardware: false, codec });
        }
    }
    list
}

/// Probe FFmpeg and actually run a 1-frame smoke test on hardware candidates
/// so we never pick an unavailable GPU encoder (e.g. NVENC on an AMD/Intel system).
pub fn select_best_encoder(
    codec: VideoCodec,
    prefer_hardware: bool,
) -> Result<EncoderCandidate, CodecError> {
    let available = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| CodecError::FfmpegMissing)?;

    if !available.status.success() {
        return Err(CodecError::FfmpegMissing);
    }
    let encoder_list = String::from_utf8_lossy(&available.stdout);

    for candidate in candidates_for(codec, prefer_hardware) {
        if !encoder_list.contains(candidate.ffmpeg_name) {
            continue;
        }
        if !candidate.hardware || probe_encoder_works(candidate.ffmpeg_name) {
            info!(
                encoder = candidate.ffmpeg_name,
                hardware = candidate.hardware,
                "selected low-latency video encoder"
            );
            return Ok(candidate);
        } else {
            debug!(
                encoder = candidate.ffmpeg_name,
                "hardware encoder listed by ffmpeg but unavailable on this GPU"
            );
        }
    }

    Err(CodecError::NoEncoder(codec))
}

fn probe_encoder_works(encoder_name: &str) -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error"]);

    if encoder_name.ends_with("_vaapi") {
        if !std::path::Path::new("/dev/dri/renderD128").exists() {
            return false;
        }
        cmd.args([
            "-vaapi_device",
            "/dev/dri/renderD128",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.04",
            "-vf",
            "format=nv12,hwupload",
            "-c:v",
            encoder_name,
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ]);
    } else {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.04",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            encoder_name,
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ]);
    }

    cmd.stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

