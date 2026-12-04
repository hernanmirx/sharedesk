use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tracing::{debug, warn};

use crate::ogg_opus::{OggOpusExtractor, OggOpusMuxer};
use crate::{
    AudioError, AUDIO_CHANNELS, AUDIO_FRAME_MS, AUDIO_FRAME_PCM_BYTES,
    AUDIO_FRAME_SAMPLES_PER_CH, AUDIO_SAMPLE_RATE,
};

fn ffmpeg_audio_cmd() -> Command {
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

#[derive(Debug, Clone)]
pub struct OpusPacket {
    pub data: Vec<u8>,
    pub duration: Duration,
}

/// Persistent low-latency Opus encoder (`libopus -application lowdelay`, 20 ms frames, 48 kHz stereo).
pub struct LowLatencyOpusEncoder {
    child: Child,
    stdin: Option<ChildStdin>,
    packet_rx: Receiver<OpusPacket>,
    _reader: JoinHandle<()>,
}

impl LowLatencyOpusEncoder {
    pub fn start(bitrate_kbps: u32) -> Result<Self, AudioError> {
        let bitrate_arg = format!("{}k", bitrate_kbps.clamp(32, 256));
        let mut cmd = ffmpeg_audio_cmd();
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "s16le",
            "-ar",
            &AUDIO_SAMPLE_RATE.to_string(),
            "-ac",
            &AUDIO_CHANNELS.to_string(),
            "-i",
            "pipe:0",
            "-c:a",
            "libopus",
            "-application",
            "lowdelay",
            "-frame_duration",
            &AUDIO_FRAME_MS.to_string(),
            "-b:a",
            &bitrate_arg,
            "-vbr",
            "on",
            "-page_duration",
            "20000",
            "-flush_packets",
            "1",
            "-f",
            "ogg",
            "pipe:1",
        ]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| AudioError::Process(format!("failed to spawn ffmpeg opus encoder: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AudioError::Process("missing opus encoder stdin".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| AudioError::Process("missing opus encoder stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err = String::new();
                let _ = stderr.read_to_string(&mut err);
                if !err.trim().is_empty() {
                    debug!("ffmpeg opus encoder stderr: {}", err.trim());
                }
            });
        }

        let (tx, rx) = mpsc::channel();
        let frame_dur = Duration::from_millis(AUDIO_FRAME_MS as u64);

        let reader = thread::spawn(move || {
            let mut extractor = OggOpusExtractor::new();
            let mut buf = [0u8; 8192];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        for pkt in extractor.push_bytes(&buf[..n]) {
                            if tx
                                .send(OpusPacket {
                                    data: pkt,
                                    duration: frame_dur,
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        warn!("opus encoder read error: {err}");
                        break;
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            packet_rx: rx,
            _reader: reader,
        })
    }

    pub fn push_pcm(&mut self, pcm_s16le: &[u8]) -> Result<(), AudioError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| AudioError::Process("opus encoder stdin closed".into()))?;
        stdin.write_all(pcm_s16le)?;
        stdin.flush()?;
        Ok(())
    }

    pub fn drain_packets(&self) -> Vec<OpusPacket> {
        let mut out = Vec::new();
        while let Ok(pkt) = self.packet_rx.try_recv() {
            out.push(pkt);
        }
        out
    }

    pub fn recv_packet_timeout(&self, timeout: Duration) -> Option<OpusPacket> {
        self.packet_rx.recv_timeout(timeout).ok()
    }

    pub fn finish(&mut self) {
        self.stdin.take();
    }
}

impl Drop for LowLatencyOpusEncoder {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Persistent low-latency Opus decoder producing 48 kHz stereo s16le PCM frames.
pub struct LowLatencyOpusDecoder {
    child: Child,
    stdin: Option<ChildStdin>,
    muxer: OggOpusMuxer,
    pcm_rx: Receiver<Vec<u8>>,
    _reader: JoinHandle<()>,
}

impl LowLatencyOpusDecoder {
    pub fn start() -> Result<Self, AudioError> {
        let mut cmd = ffmpeg_audio_cmd();
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-avioflags",
            "direct",
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-f",
            "ogg",
            "-i",
            "pipe:0",
            "-f",
            "s16le",
            "-ar",
            &AUDIO_SAMPLE_RATE.to_string(),
            "-ac",
            &AUDIO_CHANNELS.to_string(),
            "-flush_packets",
            "1",
            "pipe:1",
        ]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| AudioError::Process(format!("failed to spawn ffmpeg opus decoder: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AudioError::Process("missing opus decoder stdin".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| AudioError::Process("missing opus decoder stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err = String::new();
                let _ = stderr.read_to_string(&mut err);
                if !err.trim().is_empty() {
                    debug!("ffmpeg opus decoder stderr: {}", err.trim());
                }
            });
        }

        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || loop {
            let mut frame = vec![0u8; AUDIO_FRAME_PCM_BYTES];
            let mut offset = 0;
            while offset < AUDIO_FRAME_PCM_BYTES {
                match stdout.read(&mut frame[offset..]) {
                    Ok(0) => return,
                    Ok(n) => offset += n,
                    Err(err) => {
                        warn!("opus decoder read error: {err}");
                        return;
                    }
                }
            }
            if tx.send(frame).is_err() {
                return;
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            muxer: OggOpusMuxer::new(),
            pcm_rx: rx,
            _reader: reader,
        })
    }

    pub fn push_opus_packet(&mut self, opus_packet: &[u8]) -> Result<(), AudioError> {
        let ogg_bytes = self
            .muxer
            .wrap_packet(opus_packet, AUDIO_FRAME_SAMPLES_PER_CH as u64);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| AudioError::Process("opus decoder stdin closed".into()))?;
        stdin.write_all(&ogg_bytes)?;
        stdin.flush()?;
        Ok(())
    }

    pub fn drain_pcm_frames(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Ok(f) = self.pcm_rx.try_recv() {
            out.push(f);
        }
        out
    }

    pub fn recv_pcm_timeout(&self, timeout: Duration) -> Option<Vec<u8>> {
        self.pcm_rx.recv_timeout(timeout).ok()
    }

    pub fn finish(&mut self) {
        self.stdin.take();
    }
}

impl Drop for LowLatencyOpusDecoder {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{AudioCapturer, SyntheticToneCapturer};

    #[test]
    fn opus_encode_decode_roundtrip() {
        let mut cap = SyntheticToneCapturer::new();
        let mut enc = LowLatencyOpusEncoder::start(128).expect("opus encoder start");
        let mut dec = LowLatencyOpusDecoder::start().expect("opus decoder start");

        let mut packets = Vec::new();
        for _ in 0..10 {
            let pcm = cap.next_pcm_frame().unwrap();
            enc.push_pcm(&pcm).unwrap();
            if let Some(pkt) = enc.recv_packet_timeout(Duration::from_millis(200)) {
                packets.push(pkt);
            }
        }
        enc.finish();
        while let Some(pkt) = enc.recv_packet_timeout(Duration::from_millis(200)) {
            packets.push(pkt);
        }
        assert!(!packets.is_empty(), "expected raw Opus packets");

        for pkt in &packets {
            dec.push_opus_packet(&pkt.data).unwrap();
        }
        dec.finish();
        let decoded = dec
            .recv_pcm_timeout(Duration::from_secs(2))
            .expect("expected decoded 48kHz stereo PCM frame");
        assert_eq!(decoded.len(), AUDIO_FRAME_PCM_BYTES);
    }
}

