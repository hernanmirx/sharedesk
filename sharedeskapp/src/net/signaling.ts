import { serverUrlToWsUrl } from '../api/client';
import { DeviceIdentity, signChallenge } from '../crypto/identity';
import {
  ClientToServer,
  IceServerConfig,
  ServerToClient,
  StreamQuality,
} from '../protocol/types';

export type SignalingState =
  | 'disconnected'
  | 'connecting'
  | 'authenticating'
  | 'online'
  | 'error';

export interface SignalingSnapshot {
  state: SignalingState;
  serverUrl: string;
  iceServers: IceServerConfig[];
  lastError: string | null;
}

type StateListener = (snapshot: SignalingSnapshot) => void;
type MessageListener = (msg: ServerToClient) => void;

const HEARTBEAT_INTERVAL_MS = 15_000;
const HEARTBEAT_TIMEOUT_MS = 40_000;
const BASE_RECONNECT_MS = 1_500;
const MAX_RECONNECT_MS = 12_000;

export class SignalingClient {
  private identity: DeviceIdentity;
  private hostname: string;
  private serverUrl: string;
  private accountToken: string | null;

  private ws: WebSocket | null = null;
  private heartbeatTimer: ReturnType<typeof setInterval> | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private reconnectAttempt = 0;
  private manualClose = false;
  private lastInboundTs = 0;

  private state: SignalingState = 'disconnected';
  private iceServers: IceServerConfig[] = [];
  private lastError: string | null = null;

  private stateListeners = new Set<StateListener>();
  private messageListeners = new Set<MessageListener>();

  constructor(params: {
    identity: DeviceIdentity;
    hostname: string;
    serverUrl: string;
    accountToken: string | null;
  }) {
    this.identity = params.identity;
    this.hostname = params.hostname;
    this.serverUrl = params.serverUrl;
    this.accountToken = params.accountToken;
  }

  getSnapshot(): SignalingSnapshot {
    return {
      state: this.state,
      serverUrl: this.serverUrl,
      iceServers: this.iceServers,
      lastError: this.lastError,
    };
  }

  onStateChange(listener: StateListener): () => void {
    this.stateListeners.add(listener);
    listener(this.getSnapshot());
    return () => {
      this.stateListeners.delete(listener);
    };
  }

  onMessage(listener: MessageListener): () => void {
    this.messageListeners.add(listener);
    return () => {
      this.messageListeners.delete(listener);
    };
  }

  updateConfig(params: { serverUrl?: string; accountToken?: string | null }): void {
    let shouldReconnect = false;
    if (params.serverUrl !== undefined && params.serverUrl !== this.serverUrl) {
      this.serverUrl = params.serverUrl;
      shouldReconnect = true;
    }
    if (
      params.accountToken !== undefined &&
      params.accountToken !== this.accountToken
    ) {
      this.accountToken = params.accountToken;
      shouldReconnect = true;
    }
    if (shouldReconnect && !this.manualClose) {
      this.reconnectNow();
    }
  }

  connect(): void {
    this.manualClose = false;
    if (
      this.ws &&
      (this.ws.readyState === WebSocket.OPEN ||
        this.ws.readyState === WebSocket.CONNECTING)
    ) {
      return;
    }
    this.openSocket();
  }

  reconnectNow(): void {
    this.clearTimers();
    this.closeSocketOnly();
    this.manualClose = false;
    this.reconnectAttempt = 0;
    this.openSocket();
  }

  disconnect(): void {
    this.manualClose = true;
    this.clearTimers();
    this.closeSocketOnly();
    this.setState('disconnected', null);
  }

  send(msg: ClientToServer): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    try {
      this.ws.send(JSON.stringify(msg));
      return true;
    } catch {
      return false;
    }
  }

  requestSession(
    targetId: number,
    accessPassword: string,
    quality: StreamQuality,
  ): boolean {
    return this.send({
      type: 'request_session',
      target_id: targetId,
      access_password: accessPassword,
      quality,
    });
  }

  sendSdpAnswer(sessionId: string, sdp: string): boolean {
    return this.send({
      type: 'sdp_answer',
      session_id: sessionId,
      sdp,
    });
  }

  sendIceCandidate(
    sessionId: string,
    candidate: string,
    sdpMid: string | null,
    sdpMlineIndex: number | null,
  ): boolean {
    return this.send({
      type: 'ice_candidate',
      session_id: sessionId,
      candidate,
      sdp_mid: sdpMid,
      sdp_mline_index: sdpMlineIndex,
    });
  }

  endSession(sessionId: string, reason: string = 'viewer disconnected'): boolean {
    return this.send({
      type: 'end_session',
      session_id: sessionId,
      reason,
    });
  }

  private openSocket(): void {
    this.clearTimers();
    this.closeSocketOnly();

    const wsUrl = serverUrlToWsUrl(this.serverUrl);
    this.setState('connecting', null);

    let ws: WebSocket;
    try {
      ws = new WebSocket(wsUrl);
    } catch (err) {
      this.setState(
        'error',
        err instanceof Error ? err.message : 'No se pudo abrir WebSocket',
      );
      this.scheduleReconnect();
      return;
    }

    this.ws = ws;

    ws.onopen = () => {
      if (this.ws !== ws) return;
      this.lastInboundTs = Date.now();
      this.setState('authenticating', null);
      this.send({
        type: 'hello',
        device_id: this.identity.deviceId,
        public_key_b64: this.identity.publicKeyB64,
        hostname: this.hostname,
        os: 'Other',
        account_token: this.accountToken,
      });
    };

    ws.onmessage = (event) => {
      if (this.ws !== ws) return;
      this.lastInboundTs = Date.now();
      if (typeof event.data !== 'string') return;
      let msg: ServerToClient;
      try {
        msg = JSON.parse(event.data) as ServerToClient;
      } catch {
        return;
      }

      switch (msg.type) {
        case 'auth_challenge': {
          try {
            const signature = signChallenge(this.identity, msg.nonce_b64);
            this.send({
              type: 'auth_proof',
              signature_b64: signature,
            });
          } catch (err) {
            this.setState(
              'error',
              err instanceof Error ? err.message : 'Error firmando desafío Ed25519',
            );
          }
          break;
        }
        case 'registered': {
          this.iceServers = msg.ice_servers ?? [];
          this.reconnectAttempt = 0;
          this.setState('online', null);
          this.startHeartbeat();
          break;
        }
        case 'heartbeat_ack': {
          break;
        }
        case 'error': {
          this.lastError = msg.message;
          this.emitState();
          break;
        }
        default:
          break;
      }

      for (const listener of this.messageListeners) {
        listener(msg);
      }
    };

    ws.onerror = () => {
      if (this.ws !== ws) return;
      this.lastError = 'Error de conexión con el servidor de señalización';
      this.emitState();
    };

    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.stopHeartbeat();
      if (!this.manualClose) {
        this.setState('disconnected', this.lastError);
        this.scheduleReconnect();
      }
    };
  }

  private startHeartbeat(): void {
    this.stopHeartbeat();
    this.lastInboundTs = Date.now();
    this.heartbeatTimer = setInterval(() => {
      if (
        this.lastInboundTs > 0 &&
        Date.now() - this.lastInboundTs > HEARTBEAT_TIMEOUT_MS
      ) {
        this.reconnectNow();
        return;
      }
      if (!this.send({ type: 'heartbeat' })) {
        this.reconnectNow();
      }
    }, HEARTBEAT_INTERVAL_MS);
  }

  private stopHeartbeat(): void {
    if (this.heartbeatTimer) {
      clearInterval(this.heartbeatTimer);
      this.heartbeatTimer = null;
    }
  }

  private scheduleReconnect(): void {
    if (this.manualClose) return;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    const delay = Math.min(
      BASE_RECONNECT_MS * Math.pow(2, this.reconnectAttempt),
      MAX_RECONNECT_MS,
    );
    this.reconnectAttempt += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (!this.manualClose) {
        this.openSocket();
      }
    }, delay);
  }

  private clearTimers(): void {
    this.stopHeartbeat();
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private closeSocketOnly(): void {
    if (this.ws) {
      const old = this.ws;
      this.ws = null;
      old.onopen = null;
      old.onmessage = null;
      old.onerror = null;
      old.onclose = null;
      try {
        old.close();
      } catch {
        // ignore
      }
    }
  }

  private setState(state: SignalingState, error: string | null): void {
    this.state = state;
    this.lastError = error;
    this.emitState();
  }

  private emitState(): void {
    const snap = this.getSnapshot();
    for (const listener of this.stateListeners) {
      listener(snap);
    }
  }
}

