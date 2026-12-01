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

use thiserror::Error;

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

