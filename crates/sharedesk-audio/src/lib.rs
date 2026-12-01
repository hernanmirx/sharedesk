pub mod codec;
pub mod device;
pub mod ogg_opus;

pub use codec::{LowLatencyOpusDecoder, LowLatencyOpusEncoder, OpusPacket};
pub use device::{
    create_default_audio_capturer, create_default_audio_player, AudioCapturer, AudioPlayer,
    NoopAudioPlayer, SyntheticToneCapturer,
};

use thiserror::Error;

/// Native WebRTC Opus parameters: 48 kHz stereo, 20 ms frames (960 samples/ch).
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_FRAME_MS: u32 = 20;
pub const AUDIO_FRAME_SAMPLES_PER_CH: usize = (AUDIO_SAMPLE_RATE * AUDIO_FRAME_MS / 1000) as usize;
pub const AUDIO_FRAME_PCM_BYTES: usize = AUDIO_FRAME_SAMPLES_PER_CH * AUDIO_CHANNELS as usize * 2;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("audio backend unavailable: {0}")]
    Unavailable(String),
    #[error("audio process error: {0}")]
    Process(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

