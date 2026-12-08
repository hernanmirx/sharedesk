use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Supported low-latency video codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

impl Default for VideoCodec {
    fn default() -> Self {
        Self::H264
    }
}

impl VideoCodec {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::H264 => "H.264 (AVC)",
            Self::Hevc => "H.265 (HEVC)",
            Self::Av1 => "AV1",
        }
    }
}

/// Requested streaming profile for a remote desktop session (Parsec / Sunshine style).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamQuality {
    pub codec: VideoCodec,
    pub target_fps: u32,
    pub bitrate_kbps: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub prefer_hardware: bool,
    #[serde(default = "default_true")]
    pub enable_audio: bool,
}

fn default_true() -> bool {
    true
}

impl Default for StreamQuality {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H264,
            target_fps: 60,
            bitrate_kbps: 10_000,
            max_width: 1920,
            max_height: 1080,
            prefer_hardware: true,
            enable_audio: true,
        }
    }
}

/// STUN / TURN server descriptor distributed by `sharedesk-server`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

/// Mouse buttons mapped independently of OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Platform-independent key codes modeled after USB HID / Linux evdev / DOM key codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyCode {
    A, B, C, D, E, F, G, H, I, J, K, L, M,
    N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Digit0, Digit1, Digit2, Digit3, Digit4,
    Digit5, Digit6, Digit7, Digit8, Digit9,
    Enter, Escape, Backspace, Tab, Space,
    Minus, Equal, BracketLeft, BracketRight, Backslash,
    /// ISO 105th key (`<` / `>` on Spanish `es-ES` & `latam` keyboards; Linux `KEY_102ND` = 86, Win32 `VK_OEM_102` = 0xE2).
    IntlBackslash,
    Semicolon, Quote, Grave, Comma, Period, Slash,
    CapsLock,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    PrintScreen, ScrollLock, Pause,
    Insert, Home, PageUp, Delete, End, PageDown,
    ArrowRight, ArrowLeft, ArrowDown, ArrowUp,
    ControlLeft, ShiftLeft, AltLeft, SuperLeft,
    ControlRight, ShiftRight, AltRight, SuperRight,
}

/// Low-latency remote input events sent over WebRTC DataChannel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InputEvent {
    /// Absolute normalized pointer coordinates in `[0.0, 1.0]`.
    MouseMoveAbs { x: f32, y: f32 },
    /// Relative pointer delta in pixels (useful for gaming / FPS cursor lock).
    MouseMoveRel { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, pressed: bool },
    MouseWheel { dx: i32, dy: i32 },
    Key { code: KeyCode, pressed: bool },
    /// Layout-aware UTF-8 text input (e.g. Spanish `es-ES` characters `ñ`, `á`, `@`, `-`, `_`, `?`, `¿`, `¡`).
    Text(String),
    /// Safety release when client window loses focus.
    ReleaseAllKeys,
}

/// Descriptor of a physical or virtual monitor reported by the Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub is_primary: bool,
}

/// Real-time telemetry reported by the Host to the Viewer HUD.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostTelemetry {
    pub width: u32,
    pub height: u32,
    pub encoder_name: String,
    pub capture_fps: f32,
    pub encode_ms: f32,
    pub bitrate_kbps: u32,
    #[serde(default)]
    pub zero_copy_gpu: bool,
    #[serde(default)]
    pub active_display: usize,
    #[serde(default)]
    pub host_locked: bool,
    #[serde(default)]
    pub can_remote_unlock: bool,
}

/// Binary packet envelope multiplexed on the WebRTC control DataChannel (`sharedesk-control`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DataChannelMessage {
    Input(InputEvent),
    RequestKeyframe,
    UpdateQuality(StreamQuality),
    Ping { seq: u32, client_time_us: u64 },
    Pong { seq: u32, client_time_us: u64 },
    ClipboardText(String),
    Telemetry(HostTelemetry),
    DisplayList(Vec<DisplayInfo>),
    SelectDisplay(usize),
    ActiveDisplay(usize),
}

impl DataChannelMessage {
    pub fn to_bytes(&self) -> Result<Vec<u8>, bincode::Error> {
        bincode::serialize(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, bincode::Error> {
        bincode::deserialize(bytes)
    }

    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Decode either a JSON text frame (used by React Native / Web clients)
    /// or a compact `bincode` binary frame (used by Rust desktop clients).
    /// Returns `(message, is_json)`.
    pub fn from_wire(bytes: &[u8], is_string: bool) -> Result<(Self, bool), String> {
        if is_string || bytes.first().copied() == Some(b'{') {
            if let Ok(msg) = serde_json::from_slice::<Self>(bytes) {
                return Ok((msg, true));
            }
        }
        Self::from_bytes(bytes)
            .map(|m| (m, false))
            .map_err(|e| e.to_string())
    }
}

/// Dedicated binary protocol over the separate `sharedesk-files` WebRTC DataChannel
/// so large file transfers never add latency to remote input or telemetry.
pub const FILE_CHUNK_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileTransferMessage {
    Offer {
        transfer_id: Uuid,
        file_name: String,
        total_bytes: u64,
        sha256_hex: String,
    },
    Chunk {
        transfer_id: Uuid,
        offset: u64,
        data: Vec<u8>,
    },
    Complete {
        transfer_id: Uuid,
    },
    Ack {
        transfer_id: Uuid,
        saved_path: String,
        verified: bool,
    },
    Error {
        transfer_id: Uuid,
        message: String,
    },
}

impl FileTransferMessage {
    pub fn to_bytes(&self) -> Result<Vec<u8>, bincode::Error> {
        bincode::serialize(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, bincode::Error> {
        bincode::deserialize(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_channel_bincode_roundtrip() {
        let msg = DataChannelMessage::Input(InputEvent::MouseMoveAbs { x: 0.42, y: 0.77 });
        let bytes = msg.to_bytes().unwrap();
        let (decoded, is_json) = DataChannelMessage::from_wire(&bytes, false).unwrap();
        assert!(!is_json);
        match decoded {
            DataChannelMessage::Input(InputEvent::MouseMoveAbs { x, y }) => {
                assert!((x - 0.42).abs() < 1e-6);
                assert!((y - 0.77).abs() < 1e-6);
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn data_channel_json_roundtrip_for_mobile() {
        let msg = DataChannelMessage::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        });
        let json = msg.to_json_string().unwrap();
        let (decoded, is_json) = DataChannelMessage::from_wire(json.as_bytes(), true).unwrap();
        assert!(is_json);
        match decoded {
            DataChannelMessage::Input(InputEvent::MouseButton { button, pressed }) => {
                assert_eq!(button, MouseButton::Left);
                assert!(pressed);
            }
            _ => panic!("unexpected variant"),
        }
    }
}

