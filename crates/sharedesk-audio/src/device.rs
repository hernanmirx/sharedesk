use crate::{AudioError, AUDIO_FRAME_PCM_BYTES, AUDIO_FRAME_SAMPLES_PER_CH, AUDIO_SAMPLE_RATE};

pub trait AudioCapturer: Send {
    fn backend_name(&self) -> &'static str;
    /// Read one 20 ms 48 kHz stereo s16le PCM frame (`3840` bytes).
    fn next_pcm_frame(&mut self) -> Result<Vec<u8>, AudioError>;
}

pub trait AudioPlayer: Send {
    fn backend_name(&self) -> &'static str;
    /// Play one 20 ms 48 kHz stereo s16le PCM frame.
    fn play_pcm_frame(&mut self, pcm_s16le: &[u8]) -> Result<(), AudioError>;
}

/// Synthetic 440 Hz soft sine-wave audio source for headless/CI streaming tests.
pub struct SyntheticToneCapturer {
    sample_idx: u64,
}

impl Default for SyntheticToneCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl SyntheticToneCapturer {
    pub fn new() -> Self {
        Self { sample_idx: 0 }
    }
}

impl AudioCapturer for SyntheticToneCapturer {
    fn backend_name(&self) -> &'static str {
        "synthetic-440hz"
    }

    fn next_pcm_frame(&mut self) -> Result<Vec<u8>, AudioError> {
        let mut pcm = Vec::with_capacity(AUDIO_FRAME_PCM_BYTES);
        let freq = 440.0f32;
        let sr = AUDIO_SAMPLE_RATE as f32;
        for _ in 0..AUDIO_FRAME_SAMPLES_PER_CH {
            let t = self.sample_idx as f32 / sr;
            let s = ((t * freq * std::f32::consts::TAU).sin() * 2000.0) as i16;
            let bytes = s.to_le_bytes();
            pcm.extend_from_slice(&bytes); // Left
            pcm.extend_from_slice(&bytes); // Right
            self.sample_idx = self.sample_idx.wrapping_add(1);
        }
        Ok(pcm)
    }
}

pub struct NoopAudioPlayer;

impl AudioPlayer for NoopAudioPlayer {
    fn backend_name(&self) -> &'static str {
        "noop"
    }

    fn play_pcm_frame(&mut self, _pcm_s16le: &[u8]) -> Result<(), AudioError> {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux_audio {
    use std::io::{Read, Write};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

    use crate::{AudioCapturer, AudioError, AudioPlayer, AUDIO_FRAME_PCM_BYTES};

    /// Captures Linux desktop loopback audio via PipeWire / PulseAudio (`parec @DEFAULT_MONITOR@`).
    pub struct PulsePipeWireCapturer {
        child: Child,
        stdout: ChildStdout,
    }

    impl PulsePipeWireCapturer {
        pub fn new() -> Result<Self, AudioError> {
            let mut child = Command::new("parec")
                .args([
                    "--format=s16le",
                    "--rate=48000",
                    "--channels=2",
                    "--latency-msec=20",
                    "--device=@DEFAULT_MONITOR@",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| AudioError::Unavailable(format!("parec failed: {e}")))?;

            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| AudioError::Unavailable("missing parec stdout".into()))?;
            Ok(Self { child, stdout })
        }
    }

    impl AudioCapturer for PulsePipeWireCapturer {
        fn backend_name(&self) -> &'static str {
            "linux-pipewire-pulse-monitor"
        }

        fn next_pcm_frame(&mut self) -> Result<Vec<u8>, AudioError> {
            let mut buf = vec![0u8; AUDIO_FRAME_PCM_BYTES];
            self.stdout.read_exact(&mut buf)?;
            Ok(buf)
        }
    }

    impl Drop for PulsePipeWireCapturer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Plays decoded 48 kHz stereo PCM audio via PipeWire / PulseAudio (`paplay`).
    pub struct PulsePipeWirePlayer {
        child: Child,
        stdin: ChildStdin,
    }

    impl PulsePipeWirePlayer {
        pub fn new() -> Result<Self, AudioError> {
            let mut child = Command::new("paplay")
                .args([
                    "--raw",
                    "--format=s16le",
                    "--rate=48000",
                    "--channels=2",
                    "--latency-msec=20",
                    "--stream-name=ShareDesk Remote Audio",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| AudioError::Unavailable(format!("paplay failed: {e}")))?;

            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| AudioError::Unavailable("missing paplay stdin".into()))?;
            Ok(Self { child, stdin })
        }
    }

    impl AudioPlayer for PulsePipeWirePlayer {
        fn backend_name(&self) -> &'static str {
            "linux-pipewire-pulse-playback"
        }

        fn play_pcm_frame(&mut self, pcm_s16le: &[u8]) -> Result<(), AudioError> {
            self.stdin.write_all(pcm_s16le)?;
            Ok(())
        }
    }

    impl Drop for PulsePipeWirePlayer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_audio {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{SampleFormat, Stream, StreamConfig};

    use crate::{
        AudioCapturer, AudioError, AudioPlayer, AUDIO_CHANNELS, AUDIO_FRAME_PCM_BYTES,
        AUDIO_SAMPLE_RATE,
    };

    /// Windows WASAPI desktop loopback audio capturer using `cpal`.
    pub struct WasapiLoopbackCapturer {
        _stream: Stream,
        queue: Arc<Mutex<VecDeque<u8>>>,
    }

    // SAFETY: stream handle is only held to keep capture alive.
    unsafe impl Send for WasapiLoopbackCapturer {}

    impl WasapiLoopbackCapturer {
        pub fn new() -> Result<Self, AudioError> {
            let host = cpal::default_host();
            let device = host
                .default_output_device()
                .ok_or_else(|| AudioError::Unavailable("no default WASAPI output device".into()))?;

            let config = StreamConfig {
                channels: AUDIO_CHANNELS,
                sample_rate: cpal::SampleRate(AUDIO_SAMPLE_RATE),
                buffer_size: cpal::BufferSize::Default,
            };

            let queue: Arc<Mutex<VecDeque<u8>>> = Arc::new(Mutex::new(VecDeque::with_capacity(
                AUDIO_FRAME_PCM_BYTES * 8,
            )));
            let q = Arc::clone(&queue);

            let stream = device
                .build_input_stream(
                    &config,
                    move |data: &[f32], _| {
                        if let Ok(mut buf) = q.lock() {
                            for &sample in data {
                                let s16 = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
                                for b in s16.to_le_bytes() {
                                    buf.push_back(b);
                                }
                            }
                            while buf.len() > AUDIO_FRAME_PCM_BYTES * 6 {
                                buf.pop_front();
                            }
                        }
                    },
                    |err| tracing::debug!("WASAPI loopback error: {err}"),
                    None,
                )
                .map_err(|e| AudioError::Unavailable(format!("WASAPI loopback init: {e}")))?;

            stream
                .play()
                .map_err(|e| AudioError::Unavailable(format!("WASAPI start: {e}")))?;

            Ok(Self {
                _stream: stream,
                queue,
            })
        }
    }

    impl AudioCapturer for WasapiLoopbackCapturer {
        fn backend_name(&self) -> &'static str {
            "windows-wasapi-loopback"
        }

        fn next_pcm_frame(&mut self) -> Result<Vec<u8>, AudioError> {
            loop {
                {
                    let mut q = self.queue.lock().unwrap();
                    if q.len() >= AUDIO_FRAME_PCM_BYTES {
                        return Ok(q.drain(..AUDIO_FRAME_PCM_BYTES).collect());
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Windows WASAPI low-latency audio player using `cpal`.
    pub struct WasapiAudioPlayer {
        _stream: Stream,
        queue: Arc<Mutex<VecDeque<i16>>>,
    }

    unsafe impl Send for WasapiAudioPlayer {}

    impl WasapiAudioPlayer {
        pub fn new() -> Result<Self, AudioError> {
            let host = cpal::default_host();
            let device = host
                .default_output_device()
                .ok_or_else(|| AudioError::Unavailable("no default WASAPI output device".into()))?;
            let supported = device
                .default_output_config()
                .map_err(|e| AudioError::Unavailable(e.to_string()))?;

            let config = StreamConfig {
                channels: AUDIO_CHANNELS,
                sample_rate: cpal::SampleRate(AUDIO_SAMPLE_RATE),
                buffer_size: cpal::BufferSize::Default,
            };

            let queue: Arc<Mutex<VecDeque<i16>>> =
                Arc::new(Mutex::new(VecDeque::with_capacity(48_000)));
            let q = Arc::clone(&queue);

            let stream = match supported.sample_format() {
                SampleFormat::F32 => device.build_output_stream(
                    &config,
                    move |out: &mut [f32], _| {
                        let mut buf = q.lock().unwrap();
                        for sample in out.iter_mut() {
                            *sample = buf.pop_front().map(|s| s as f32 / 32768.0).unwrap_or(0.0);
                        }
                    },
                    |err| tracing::debug!("WASAPI output error: {err}"),
                    None,
                ),
                _ => device.build_output_stream(
                    &config,
                    move |out: &mut [i16], _| {
                        let mut buf = q.lock().unwrap();
                        for sample in out.iter_mut() {
                            *sample = buf.pop_front().unwrap_or(0);
                        }
                    },
                    |err| tracing::debug!("WASAPI output error: {err}"),
                    None,
                ),
            }
            .map_err(|e| AudioError::Unavailable(e.to_string()))?;

            stream
                .play()
                .map_err(|e| AudioError::Unavailable(e.to_string()))?;

            Ok(Self {
                _stream: stream,
                queue,
            })
        }
    }

    impl AudioPlayer for WasapiAudioPlayer {
        fn backend_name(&self) -> &'static str {
            "windows-wasapi-playback"
        }

        fn play_pcm_frame(&mut self, pcm_s16le: &[u8]) -> Result<(), AudioError> {
            if let Ok(mut buf) = self.queue.lock() {
                for ch in pcm_s16le.chunks_exact(2) {
                    buf.push_back(i16::from_le_bytes([ch[0], ch[1]]));
                }
                while buf.len() > 9600 {
                    buf.pop_front();
                }
            }
            Ok(())
        }
    }
}

pub fn create_default_audio_capturer(force_synthetic: bool) -> Box<dyn AudioCapturer> {
    if force_synthetic {
        return Box::new(SyntheticToneCapturer::new());
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(cap) = linux_audio::PulsePipeWireCapturer::new() {
            return Box::new(cap);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(cap) = windows_audio::WasapiLoopbackCapturer::new() {
            return Box::new(cap);
        }
    }

    tracing::warn!("No live system audio loopback available; falling back to SyntheticToneCapturer");
    Box::new(SyntheticToneCapturer::new())
}

pub fn create_default_audio_player(silent: bool) -> Box<dyn AudioPlayer> {
    if silent {
        return Box::new(NoopAudioPlayer);
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(player) = linux_audio::PulsePipeWirePlayer::new() {
            return Box::new(player);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(player) = windows_audio::WasapiAudioPlayer::new() {
            return Box::new(player);
        }
    }

    Box::new(NoopAudioPlayer)
}

