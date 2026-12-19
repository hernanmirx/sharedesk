import {
  MediaStream,
  RTCIceCandidate,
  RTCPeerConnection,
  RTCSessionDescription,
} from 'react-native-webrtc';
import {
  IceTransportMode,
  NormalizedIceCandidate,
  RtcIceServerInit,
  hasTurnRelayServer,
  normalizeIceCandidateFields,
  toRtcIceServers,
} from '../protocol/ice';
import {
  DataChannelMessage,
  DisplayInfo,
  HostTelemetry,
  IceServerConfig,
  KeyCode,
  MouseButton,
  StreamQuality,
} from '../protocol/types';
import { SignalingClient } from './signaling';

export {
  IceTransportMode,
  RtcIceServerInit,
  hasTurnRelayServer,
  normalizeIceCandidateFields,
  toRtcIceServers,
};

export interface ViewerHudStats {
  connectionState: string;
  iceState: string;
  transportMode: IceTransportMode;
  dataChannelOpen: boolean;
  rttMs: number;
  decodeFps: number;
  rxKbps: number;
  videoPacketsReceived: number;
  framesDecoded: number;
  hostTelemetry: HostTelemetry | null;
}

export interface ViewerCallbacks {
  onStreamReady: (streamUrl: string | null) => void;
  onStatsUpdate: (stats: ViewerHudStats) => void;
  onDisplaysUpdate: (displays: DisplayInfo[], activeDisplay: number) => void;
  onRemoteClipboard: (text: string) => void;
  onClosed: (reason: string, meta?: { iceFailed: boolean; everConnected: boolean }) => void;
}

type QueuedIceCandidate = NormalizedIceCandidate;

// Generic minimal DataChannel shape compatible with react-native-webrtc v124
interface ControlDataChannelLike {
  label: string;
  readyState: string;
  send: (data: string) => void;
  close: () => void;
  addEventListener: (event: string, cb: (ev: any) => void) => void;
}

function nowMicros(): number {
  return Math.round(Date.now() * 1000);
}

/**
 * WebRTC Viewer session implementing ShareDesk MOBILE_PROTOCOL.md:
 * - Receives H.264 hardware-decoded video + Opus 48 kHz audio tracks
 * - Negotiates `sharedesk-control` DataChannel in JSON text mode
 * - Supports both `all` (P2P + TURN) and `relay` (pure TURN 4G fallback) modes
 * - Computes live RTT via Ping/Pong + inbound RTP stats
 * - Injects mouse, scroll, keyboard, display switch, unlock, and clipboard messages
 */
export class WebRtcViewerSession {
  readonly sessionId: string;
  readonly transportMode: IceTransportMode;
  private readonly signaling: SignalingClient;
  private readonly callbacks: ViewerCallbacks;
  private readonly pc: RTCPeerConnection;

  private videoStream: MediaStream | null = null;
  private ownsVideoStream = false;
  private audioTracks: any[] = [];
  private controlDc: ControlDataChannelLike | null = null;
  private remoteDescSet = false;
  private pendingIce: QueuedIceCandidate[] = [];
  private closed = false;
  private audioMuted = false;
  private everConnected = false;

  private pingSeq = 1;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private statsTimer: ReturnType<typeof setInterval> | null = null;
  private disconnectGraceTimer: ReturnType<typeof setTimeout> | null = null;
  private lastVideoBytes = 0;
  private lastStatsTs = 0;
  private lastKeyframeReqTs = 0;
  private awaitingDisplaySwitchFrame = false;
  private framesAtSwitch = 0;

  private displays: DisplayInfo[] = [];
  private activeDisplay = 0;
  private stats: ViewerHudStats;

  constructor(params: {
    sessionId: string;
    iceServers: IceServerConfig[];
    signaling: SignalingClient;
    callbacks: ViewerCallbacks;
    initialMuted?: boolean;
    iceTransportPolicy?: IceTransportMode;
  }) {
    this.sessionId = params.sessionId;
    this.signaling = params.signaling;
    this.callbacks = params.callbacks;
    this.audioMuted = params.initialMuted ?? false;
    this.transportMode = params.iceTransportPolicy ?? 'all';

    this.stats = {
      connectionState: 'connecting',
      iceState: 'new',
      transportMode: this.transportMode,
      dataChannelOpen: false,
      rttMs: 0,
      decodeFps: 0,
      rxKbps: 0,
      videoPacketsReceived: 0,
      framesDecoded: 0,
      hostTelemetry: null,
    };

    const rtcIceServers = toRtcIceServers(params.iceServers);
    this.pc = new RTCPeerConnection({
      iceServers: rtcIceServers,
      iceTransportPolicy: this.transportMode,
      bundlePolicy: 'max-bundle',
      rtcpMuxPolicy: 'require',
      iceCandidatePoolSize: 2,
    } as any);

    this.attachPeerListeners();
    this.emitStats();
  }

  private attachPeerListeners(): void {
    const pcAny = this.pc as any;

    pcAny.addEventListener('icecandidate', (event: any) => {
      if (this.closed || !event?.candidate) return;
      const c = event.candidate;
      const normalized = normalizeIceCandidateFields(
        c.candidate,
        c.sdpMid,
        c.sdpMLineIndex,
      );
      if (!normalized) return;
      this.signaling.sendIceCandidate(
        this.sessionId,
        normalized.candidate,
        normalized.sdpMid,
        normalized.sdpMLineIndex,
      );
    });

    pcAny.addEventListener('iceconnectionstatechange', () => {
      if (this.closed) return;
      const ice = String((this.pc as any).iceConnectionState ?? 'unknown');
      if (ice === 'connected' || ice === 'completed') {
        this.everConnected = true;
        this.clearDisconnectGrace();
      } else if (ice === 'failed') {
        this.close(`Conexión WebRTC failed (ICE: ${ice})`, true);
        return;
      }
      this.stats = {
        ...this.stats,
        iceState: ice,
      };
      this.emitStats();
    });

    pcAny.addEventListener('connectionstatechange', () => {
      if (this.closed) return;
      const state = String((this.pc as any).connectionState ?? 'unknown');
      const ice = String((this.pc as any).iceConnectionState ?? 'unknown');
      console.log(
        `[ShareDesk] PeerConnection state=${state} ice=${ice} mode=${this.transportMode}`,
      );

      if (state === 'connected') {
        this.everConnected = true;
        this.clearDisconnectGrace();
        // Request an immediate IDR keyframe once media transport is confirmed open
        setTimeout(() => {
          if (!this.closed) this.sendRequestKeyframe();
        }, 120);
      } else if (state === 'disconnected') {
        this.scheduleDisconnectGrace();
      }

      this.stats = {
        ...this.stats,
        connectionState: state,
        iceState: ice,
      };
      this.emitStats();

      if (state === 'failed' || state === 'closed') {
        this.close(
          `Conexión WebRTC ${state} (ICE: ${ice})`,
          state === 'failed' || ice === 'failed',
        );
      }
    });

    pcAny.addEventListener('track', (event: any) => {
      if (this.closed) return;
      const track = event?.track;
      if (!track) return;

      if (track.kind === 'audio') {
        track.enabled = !this.audioMuted;
        if (!this.audioTracks.includes(track)) {
          this.audioTracks.push(track);
        }
        return;
      }

      if (track.kind === 'video') {
        track.enabled = true;
        if (this.videoStream && this.ownsVideoStream) {
          try {
            this.videoStream.release(false);
          } catch {
            // ignore
          }
        }
        // Prefer the native remote MediaStream already registered by react-native-webrtc
        // in PeerConnectionObserver.remoteStreams to avoid async mediaStreamAddTrack races.
        const remoteStream = event?.streams?.[0] as MediaStream | undefined;
        if (remoteStream && typeof remoteStream.toURL === 'function') {
          this.videoStream = remoteStream;
          this.ownsVideoStream = false;
          this.callbacks.onStreamReady(remoteStream.toURL());
        } else {
          const stream = new MediaStream([track]);
          this.videoStream = stream;
          this.ownsVideoStream = true;
          this.callbacks.onStreamReady(stream.toURL());
        }
      }
    });

    pcAny.addEventListener('datachannel', (event: any) => {
      if (this.closed) return;
      const dc = event?.channel as ControlDataChannelLike | undefined;
      if (!dc || dc.label !== 'sharedesk-control') {
        return;
      }
      this.attachControlDataChannel(dc);
    });
  }

  private scheduleDisconnectGrace(): void {
    if (this.disconnectGraceTimer) return;
    this.disconnectGraceTimer = setTimeout(() => {
      this.disconnectGraceTimer = null;
      if (this.closed) return;
      const state = String((this.pc as any).connectionState ?? '');
      const ice = String((this.pc as any).iceConnectionState ?? '');
      if (state === 'disconnected' || ice === 'disconnected') {
        this.close('Conexión interrumpida por cambio de red', true);
      }
    }, 9_000);
  }

  private clearDisconnectGrace(): void {
    if (this.disconnectGraceTimer) {
      clearTimeout(this.disconnectGraceTimer);
      this.disconnectGraceTimer = null;
    }
  }

  private attachControlDataChannel(dc: ControlDataChannelLike): void {
    this.controlDc = dc;

    const handleOpen = () => {
      if (this.closed) return;
      this.everConnected = true;
      this.stats = { ...this.stats, dataChannelOpen: true };
      this.emitStats();

      // Protocol requirement: send first Ping immediately in JSON text so the Host
      // auto-detects JSON mode and replies with Pong/Telemetry/DisplayList in JSON.
      this.sendPing();
      this.sendRequestKeyframe();
      this.startTimers();
    };

    dc.addEventListener('open', handleOpen);

    dc.addEventListener('close', () => {
      if (this.closed) return;
      this.stats = { ...this.stats, dataChannelOpen: false };
      this.emitStats();
    });

    dc.addEventListener('message', (event: any) => {
      if (this.closed) return;
      if (typeof event?.data !== 'string') return;
      this.handleControlMessage(event.data);
    });

    if (dc.readyState === 'open') {
      handleOpen();
    }
  }

  private handleControlMessage(rawText: string): void {
    let msg: DataChannelMessage;
    try {
      msg = JSON.parse(rawText) as DataChannelMessage;
    } catch {
      return;
    }
    if (typeof msg !== 'object' || msg === null) return;

    if ('Pong' in msg) {
      const now = nowMicros();
      const sent = msg.Pong.client_time_us;
      if (now >= sent) {
        const rttMs = (now - sent) / 1000;
        this.stats = { ...this.stats, rttMs };
        this.emitStats();
      }
      return;
    }

    if ('Telemetry' in msg) {
      const tele = msg.Telemetry;
      this.activeDisplay = tele.active_display ?? this.activeDisplay;
      this.stats = { ...this.stats, hostTelemetry: tele };
      this.emitStats();
      if (this.displays.length > 0) {
        this.callbacks.onDisplaysUpdate(this.displays, this.activeDisplay);
      }
      return;
    }

    if ('DisplayList' in msg) {
      this.displays = msg.DisplayList;
      this.callbacks.onDisplaysUpdate(this.displays, this.activeDisplay);
      return;
    }

    if ('ActiveDisplay' in msg) {
      this.activeDisplay = msg.ActiveDisplay;
      this.callbacks.onDisplaysUpdate(this.displays, this.activeDisplay);
      return;
    }

    if ('ClipboardText' in msg) {
      this.callbacks.onRemoteClipboard(msg.ClipboardText);
    }
  }

  async handleRemoteOffer(sdp: string): Promise<void> {
    if (this.closed) return;

    await this.pc.setRemoteDescription(
      new RTCSessionDescription({ type: 'offer', sdp }) as any,
    );
    this.remoteDescSet = true;

    const queued = this.pendingIce.splice(0, this.pendingIce.length);
    for (const item of queued) {
      try {
        await this.pc.addIceCandidate(
          new RTCIceCandidate({
            candidate: item.candidate,
            sdpMid: item.sdpMid,
            sdpMLineIndex: item.sdpMLineIndex,
          }) as any,
        );
      } catch (err) {
        console.warn('[ShareDesk] Queued addIceCandidate ignored:', err);
      }
    }

    const answer = await this.pc.createAnswer();
    await this.pc.setLocalDescription(answer as any);

    await this.waitForIceGathering(800);

    const answerSdp =
      (this.pc as any).localDescription?.sdp ?? (answer as { sdp?: string })?.sdp;
    if (answerSdp) {
      this.signaling.sendSdpAnswer(this.sessionId, answerSdp);
    }
  }

  private waitForIceGathering(timeoutMs: number): Promise<void> {
    const pcAny = this.pc as any;
    if (pcAny.iceGatheringState === 'complete') {
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      let finished = false;
      const finish = () => {
        if (finished) return;
        finished = true;
        clearTimeout(timer);
        pcAny.removeEventListener?.('icegatheringstatechange', onChange);
        resolve();
      };
      const onChange = () => {
        if (pcAny.iceGatheringState === 'complete') {
          finish();
        }
      };
      const timer = setTimeout(finish, timeoutMs);
      pcAny.addEventListener?.('icegatheringstatechange', onChange);
    });
  }

  async addRemoteIceCandidate(
    candidate: string,
    sdpMid: string | null,
    sdpMLineIndex: number | null,
  ): Promise<void> {
    if (this.closed) return;
    const normalized = normalizeIceCandidateFields(
      candidate,
      sdpMid,
      sdpMLineIndex,
    );
    if (!normalized) return;

    if (!this.remoteDescSet) {
      this.pendingIce.push(normalized);
      return;
    }
    try {
      await this.pc.addIceCandidate(
        new RTCIceCandidate({
          candidate: normalized.candidate,
          sdpMid: normalized.sdpMid,
          sdpMLineIndex: normalized.sdpMLineIndex,
        }) as any,
      );
    } catch (err) {
      console.warn('[ShareDesk] Remote addIceCandidate ignored:', err);
    }
  }

  setAudioMuted(muted: boolean): void {
    this.audioMuted = muted;
    this.applyAudioMute();
  }

  private applyAudioMute(): void {
    for (const track of this.audioTracks) {
      try {
        track.enabled = !this.audioMuted;
      } catch {
        // ignore
      }
    }
  }

  // -------------------------------------------------------------------------
  // Control DataChannel JSON senders
  // -------------------------------------------------------------------------

  sendControl(msg: DataChannelMessage): boolean {
    if (this.closed || !this.controlDc || this.controlDc.readyState !== 'open') {
      return false;
    }
    try {
      this.controlDc.send(JSON.stringify(msg));
      return true;
    } catch {
      return false;
    }
  }

  sendPing(): void {
    this.sendControl({
      Ping: {
        seq: this.pingSeq++,
        client_time_us: nowMicros(),
      },
    });
  }

  sendMouseMoveAbs(x: number, y: number): void {
    const cx = Math.max(0, Math.min(1, x));
    const cy = Math.max(0, Math.min(1, y));
    this.sendControl({
      Input: {
        MouseMoveAbs: { x: cx, y: cy },
      },
    });
  }

  sendMouseMoveRel(dx: number, dy: number): void {
    const rx = Math.round(dx);
    const ry = Math.round(dy);
    if (rx === 0 && ry === 0) return;
    this.sendControl({
      Input: {
        MouseMoveRel: { dx: rx, dy: ry },
      },
    });
  }

  sendMouseButton(button: MouseButton, pressed: boolean): void {
    this.sendControl({
      Input: {
        MouseButton: { button, pressed },
      },
    });
  }

  sendMouseClick(button: MouseButton): void {
    this.sendMouseButton(button, true);
    setTimeout(() => {
      if (!this.closed) {
        this.sendMouseButton(button, false);
      }
    }, 28);
  }

  sendMouseClickAt(x: number, y: number, button: MouseButton): void {
    this.sendMouseMoveAbs(x, y);
    setTimeout(() => {
      if (!this.closed) {
        this.sendMouseClick(button);
      }
    }, 20);
  }

  sendMouseWheel(dx: number, dy: number): void {
    const rx = Math.round(dx);
    const ry = Math.round(dy);
    if (rx === 0 && ry === 0) return;
    this.sendControl({
      Input: {
        MouseWheel: { dx: rx, dy: ry },
      },
    });
  }

  sendKey(code: KeyCode, pressed: boolean): void {
    this.sendControl({
      Input: {
        Key: { code, pressed },
      },
    });
  }

  /**
   * Send layout-accurate UTF-8 text (Spanish `es-ES` `ñ`, accents, `@`, `-`, `_`, `?`, `/`, etc.)
   * synthesized natively on the Host (`KEYEVENTF_UNICODE` on Windows, active XKB `es`/`latam`/`us` on Linux).
   */
  sendText(text: string): void {
    if (!text) return;
    this.sendControl({
      Input: {
        Text: text,
      },
    });
  }

  sendKeyTap(code: KeyCode): void {
    this.sendKey(code, true);
    this.sendKey(code, false);
  }

  sendKeyCombo(codes: KeyCode[]): void {
    for (const code of codes) {
      this.sendKey(code, true);
    }
    for (let i = codes.length - 1; i >= 0; i--) {
      this.sendKey(codes[i]!, false);
    }
  }

  /**
   * Wake up the Host lock-screen password prompt (KDE Plasma / GNOME / Windows Lock Screen)
   * so the user can immediately type their password/PIN and press Enter.
   */
  sendWakeLockScreen(): void {
    this.sendKeyTap('Space');
  }

  sendReleaseAllKeys(): void {
    this.sendControl({ Input: 'ReleaseAllKeys' });
  }

  sendSelectDisplay(index: number): void {
    this.framesAtSwitch = this.stats.framesDecoded;
    this.awaitingDisplaySwitchFrame = true;
    this.sendControl({ SelectDisplay: index });
  }

  sendClipboardText(text: string): void {
    this.sendControl({ ClipboardText: text });
  }

  sendRequestKeyframe(): void {
    this.lastKeyframeReqTs = Date.now();
    this.sendControl('RequestKeyframe');
  }

  sendUpdateQuality(quality: StreamQuality): void {
    this.sendControl({ UpdateQuality: quality });
  }

  // -------------------------------------------------------------------------
  // Periodic RTT Ping & Inbound WebRTC RTP Stats
  // -------------------------------------------------------------------------

  private startTimers(): void {
    this.stopTimers();

    this.pingTimer = setInterval(() => {
      this.sendPing();
    }, 1000);

    this.statsTimer = setInterval(() => {
      void this.pollInboundStats();
    }, 1000);
  }

  private stopTimers(): void {
    if (this.pingTimer) {
      clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
    if (this.statsTimer) {
      clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
  }

  private async pollInboundStats(): Promise<void> {
    if (this.closed) return;
    try {
      const report: any = await (this.pc as any).getStats();
      if (!report) return;

      const entries: any[] =
        typeof report.values === 'function'
          ? Array.from(report.values())
          : Object.values(report);

      for (const item of entries) {
        if (
          item?.type === 'inbound-rtp' &&
          (item.kind === 'video' || item.mediaType === 'video')
        ) {
          const fps =
            typeof item.framesPerSecond === 'number'
              ? item.framesPerSecond
              : this.stats.decodeFps;
          const bytes =
            typeof item.bytesReceived === 'number' ? item.bytesReceived : 0;
          const packetsReceived =
            typeof item.packetsReceived === 'number'
              ? item.packetsReceived
              : this.stats.videoPacketsReceived;
          const framesDecoded =
            typeof item.framesDecoded === 'number'
              ? item.framesDecoded
              : this.stats.framesDecoded;
          const now = Date.now();
          let rxKbps = this.stats.rxKbps;
          if (this.lastStatsTs > 0 && bytes >= this.lastVideoBytes) {
            const dtSec = Math.max((now - this.lastStatsTs) / 1000, 0.2);
            rxKbps = ((bytes - this.lastVideoBytes) * 8) / 1000 / dtSec;
          }
          this.lastVideoBytes = bytes;
          this.lastStatsTs = now;

          if (this.awaitingDisplaySwitchFrame && framesDecoded > this.framesAtSwitch) {
            this.awaitingDisplaySwitchFrame = false;
          }

          this.stats = {
            ...this.stats,
            decodeFps: fps,
            rxKbps,
            videoPacketsReceived: packetsReceived,
            framesDecoded,
          };
          this.emitStats();

          // Automatic black-screen / monitor-switch recovery: if the DataChannel is open
          // but MediaCodec hasn't decoded a frame yet (or hasn't resumed after switching
          // monitor), request a fresh IDR keyframe every 1.5 s until video renders.
          if (
            this.stats.dataChannelOpen &&
            (framesDecoded === 0 || this.awaitingDisplaySwitchFrame) &&
            now - this.lastKeyframeReqTs >= 1500
          ) {
            this.sendRequestKeyframe();
          }
          break;
        }
      }
    } catch {
      // Ignore stats polling errors
    }
  }

  private emitStats(): void {
    this.callbacks.onStatsUpdate({ ...this.stats });
  }

  close(reason: string = 'viewer disconnected', iceFailed: boolean = false): void {
    if (this.closed) return;
    this.sendReleaseAllKeys();
    this.closed = true;
    this.clearDisconnectGrace();
    this.stopTimers();

    try {
      this.controlDc?.close();
    } catch {
      // ignore
    }
    this.controlDc = null;

    try {
      this.pc.close();
    } catch {
      // ignore
    }

    if (this.ownsVideoStream) {
      try {
        this.videoStream?.release(false);
      } catch {
        // ignore
      }
    }
    this.videoStream = null;
    this.ownsVideoStream = false;
    this.audioTracks = [];
    this.callbacks.onStreamReady(null);
    this.callbacks.onClosed(reason, {
      iceFailed,
      everConnected: this.everConnected,
    });
  }
}
