pub mod decoder;
pub mod encoder;
pub mod nal;
pub mod probe;
pub mod zero_copy;

pub use decoder::{DecodedFrame, LowLatencyDecoder};
pub use encoder::{EncodedPacket, EncoderConfig, LowLatencyEncoder};
pub use probe::{select_best_encoder, EncoderCandidate};
pub use zero_copy::{
    probe_gpu_summary, probe_zero_copy_gpu, ZeroCopyGpuBackend, ZeroCopyPipeWireEncoder,
};

use std::path::PathBuf;
use std::process::Command;
use thiserror::Error;

/// Locate `ffmpeg` (or `ffmpeg.exe` on Windows): checks next to the current executable first,
/// then falls back to `PATH`.
pub fn ffmpeg_command() -> Command {
    let bin_name = if cfg!(target_os = "windows") {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let path = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(bin_name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(bin_name));

    #[allow(unused_mut)]
    let mut cmd = Command::new(path);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Quick check whether FFmpeg can be launched on this machine.
pub fn is_ffmpeg_available() -> bool {
    ffmpeg_command()
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("ffmpeg binary not found in PATH; install ffmpeg for video compression")]
    FfmpegMissing,
    #[error("no working encoder found for codec {0:?}")]
    NoEncoder(sharedesk_proto::VideoCodec),
    #[error("encoder/decoder process error: {0}")]
    Process(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

