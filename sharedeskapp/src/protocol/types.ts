export type PlatformOs = 'Linux' | 'Windows' | 'MacOs' | 'Other';

export type VideoCodec = 'H264' | 'Hevc' | 'Av1';

export interface StreamQuality {
  codec: VideoCodec;
  target_fps: number;
  bitrate_kbps: number;
  max_width: number;
  max_height: number;
  prefer_hardware: boolean;
  enable_audio: boolean;
}

export type QualityPresetKey = 'balanced' | 'hd' | 'saver';

export const QUALITY_PRESETS: Record<
  QualityPresetKey,
  { label: string; description: string; quality: StreamQuality }
> = {
  balanced: {
    label: 'Fluido (720p60)',
    description: '6 Mbps · H.264 HW · ideal para Wi-Fi / 5G',
    quality: {
      codec: 'H264',
      target_fps: 60,
      bitrate_kbps: 6000,
      max_width: 1280,
      max_height: 720,
      prefer_hardware: true,
      enable_audio: true,
    },
  },
  hd: {
    label: 'Alta Nitidez (1080p60)',
    description: '10 Mbps · H.264 HW · ideal para Wi-Fi local',
    quality: {
      codec: 'H264',
      target_fps: 60,
      bitrate_kbps: 10000,
      max_width: 1920,
      max_height: 1080,
      prefer_hardware: true,
      enable_audio: true,
    },
  },
  saver: {
    label: 'Ahorro Datos (720p30)',
    description: '2.5 Mbps · H.264 HW · ideal para 4G / LTE',
    quality: {
      codec: 'H264',
      target_fps: 30,
      bitrate_kbps: 2500,
      max_width: 1280,
      max_height: 720,
      prefer_hardware: true,
      enable_audio: true,
    },
  },
};

export interface IceServerConfig {
  urls: string[];
  username: string | null;
  credential: string | null;
}

// ---------------------------------------------------------------------------
// REST API models (https://sharedesk.mirx.com.ar)
// ---------------------------------------------------------------------------

export interface HealthResponse {
  status: string;
  service: string;
}

export interface RegisterAccountRequest {
  email: string;
  display_name: string;
  password: string;
}

export interface LoginRequest {
  email: string;
  password: string;
}

export interface AccountProfile {
  user_id: string;
  email: string;
  display_name: string;
  created_at: string;
}

export interface AuthTokenResponse {
  token: string;
  profile: AccountProfile;
}

export interface BindDeviceRequest {
  device_id: number;
  public_key_b64: string;
  alias: string;
  os: PlatformOs;
}

export interface DeviceRecord {
  device_id: number;
  alias: string;
  os: PlatformOs;
  online: boolean;
  last_seen: string | null;
}

export interface DeviceLookupResponse {
  device_id: number;
  online: boolean;
  hostname: string | null;
  os: PlatformOs | null;
}

// ---------------------------------------------------------------------------
// WebSocket Signaling Protocol (wss://sharedesk.mirx.com.ar/ws)
// ---------------------------------------------------------------------------

export type ClientToServer =
  | {
      type: 'hello';
      device_id: number;
      public_key_b64: string;
      hostname: string;
      os: PlatformOs;
      account_token: string | null;
    }
  | {
      type: 'auth_proof';
      signature_b64: string;
    }
  | {
      type: 'heartbeat';
    }
  | {
      type: 'request_session';
      target_id: number;
      access_password: string;
      quality: StreamQuality;
    }
  | {
      type: 'accept_session';
      session_id: string;
    }
  | {
      type: 'reject_session';
      session_id: string;
      reason: string;
    }
  | {
      type: 'sdp_offer';
      session_id: string;
      sdp: string;
    }
  | {
      type: 'sdp_answer';
      session_id: string;
      sdp: string;
    }
  | {
      type: 'ice_candidate';
      session_id: string;
      candidate: string;
      sdp_mid: string | null;
      sdp_mline_index: number | null;
    }
  | {
      type: 'end_session';
      session_id: string;
      reason: string | null;
    };

export type ServerToClient =
  | {
      type: 'auth_challenge';
      nonce_b64: string;
    }
  | {
      type: 'registered';
      device_id: number;
      ice_servers: IceServerConfig[];
    }
  | {
      type: 'heartbeat_ack';
    }
  | {
      type: 'incoming_session';
      session_id: string;
      from_device_id: number;
      from_hostname: string;
      access_password: string;
      quality: StreamQuality;
    }
  | {
      type: 'session_accepted';
      session_id: string;
      host_device_id: number;
    }
  | {
      type: 'session_rejected';
      session_id: string;
      reason: string;
    }
  | {
      type: 'sdp_offer';
      session_id: string;
      from_device_id: number;
      sdp: string;
    }
  | {
      type: 'sdp_answer';
      session_id: string;
      from_device_id: number;
      sdp: string;
    }
  | {
      type: 'ice_candidate';
      session_id: string;
      from_device_id: number;
      candidate: string;
      sdp_mid: string | null;
      sdp_mline_index: number | null;
    }
  | {
      type: 'session_ended';
      session_id: string;
      reason: string;
    }
  | {
      type: 'error';
      message: string;
    };

// ---------------------------------------------------------------------------
// Control DataChannel (`sharedesk-control`) — serde externally-tagged JSON
// ---------------------------------------------------------------------------

export type MouseButton = 'Left' | 'Right' | 'Middle' | 'Back' | 'Forward';

export type KeyCode =
  | 'A' | 'B' | 'C' | 'D' | 'E' | 'F' | 'G' | 'H' | 'I' | 'J' | 'K' | 'L' | 'M'
  | 'N' | 'O' | 'P' | 'Q' | 'R' | 'S' | 'T' | 'U' | 'V' | 'W' | 'X' | 'Y' | 'Z'
  | 'Digit0' | 'Digit1' | 'Digit2' | 'Digit3' | 'Digit4'
  | 'Digit5' | 'Digit6' | 'Digit7' | 'Digit8' | 'Digit9'
  | 'Enter' | 'Escape' | 'Backspace' | 'Tab' | 'Space'
  | 'Minus' | 'Equal' | 'BracketLeft' | 'BracketRight' | 'Backslash' | 'IntlBackslash'
  | 'Semicolon' | 'Quote' | 'Grave' | 'Comma' | 'Period' | 'Slash'
  | 'CapsLock'
  | 'F1' | 'F2' | 'F3' | 'F4' | 'F5' | 'F6' | 'F7' | 'F8' | 'F9' | 'F10' | 'F11' | 'F12'
  | 'PrintScreen' | 'ScrollLock' | 'Pause'
  | 'Insert' | 'Home' | 'PageUp' | 'Delete' | 'End' | 'PageDown'
  | 'ArrowRight' | 'ArrowLeft' | 'ArrowDown' | 'ArrowUp'
  | 'ControlLeft' | 'ShiftLeft' | 'AltLeft' | 'SuperLeft'
  | 'ControlRight' | 'ShiftRight' | 'AltRight' | 'SuperRight';

export type InputEvent =
  | { MouseMoveAbs: { x: number; y: number } }
  | { MouseMoveRel: { dx: number; dy: number } }
  | { MouseButton: { button: MouseButton; pressed: boolean } }
  | { MouseWheel: { dx: number; dy: number } }
  | { Key: { code: KeyCode; pressed: boolean } }
  | { Text: string }
  | 'ReleaseAllKeys';

export interface DisplayInfo {
  index: number;
  name: string;
  width: number;
  height: number;
  x: number;
  y: number;
  is_primary: boolean;
}

export interface HostTelemetry {
  width: number;
  height: number;
  encoder_name: string;
  capture_fps: number;
  encode_ms: number;
  bitrate_kbps: number;
  zero_copy_gpu: boolean;
  active_display: number;
  host_locked?: boolean;
  can_remote_unlock?: boolean;
}

export type DataChannelMessage =
  | { Input: InputEvent }
  | 'RequestKeyframe'
  | { UpdateQuality: StreamQuality }
  | { Ping: { seq: number; client_time_us: number } }
  | { Pong: { seq: number; client_time_us: number } }
  | { ClipboardText: string }
  | { Telemetry: HostTelemetry }
  | { DisplayList: DisplayInfo[] }
  | { SelectDisplay: number }
  | { ActiveDisplay: number };

export type InputMode = 'touch' | 'trackpad';

export interface RecentTarget {
  device_id: number;
  alias: string;
  last_connected_at: string;
}

export interface AppSettings {
  serverUrl: string;
  qualityPreset: QualityPresetKey;
  enableAudio: boolean;
  defaultInputMode: InputMode;
  trackpadSensitivity: number;
  showHudByDefault: boolean;
}

export const DEFAULT_SERVER_URL = 'https://sharedesk.mirx.com.ar';

export const DEFAULT_SETTINGS: AppSettings = {
  serverUrl: DEFAULT_SERVER_URL,
  qualityPreset: 'balanced',
  enableAudio: true,
  defaultInputMode: 'trackpad',
  trackpadSensitivity: 1.6,
  showHudByDefault: true,
};

