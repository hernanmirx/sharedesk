import * as Clipboard from 'expo-clipboard';
import * as Device from 'expo-device';
import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { AppState, Platform } from 'react-native';
import { ShareDeskApiClient, normalizeServerUrl } from '../api/client';
import { DeviceIdentity } from '../crypto/identity';
import { SignalingClient, SignalingSnapshot } from '../net/signaling';
import {
  IceTransportMode,
  ViewerHudStats,
  WebRtcViewerSession,
  hasTurnRelayServer,
} from '../net/webrtcViewer';
import {
  AppSettings,
  DEFAULT_SETTINGS,
  DisplayInfo,
  QUALITY_PRESETS,
  RecentTarget,
  ServerToClient,
  StreamQuality,
} from '../protocol/types';
import {
  StoredAccountSession,
  loadAccountSession,
  loadOrCreateDeviceIdentity,
  loadRecentTargets,
  loadSettings,
  recordRecentTarget,
  removeRecentTarget,
  saveAccountSession,
  saveSettings,
} from '../storage/secureStore';

export interface ActiveRemoteSession {
  sessionId: string | null;
  targetId: number;
  targetLabel: string;
  phase: 'requesting' | 'negotiating' | 'retrying_relay' | 'connected';
  streamUrl: string | null;
  stats: ViewerHudStats;
  displays: DisplayInfo[];
  activeDisplay: number;
  audioMuted: boolean;
  lastRemoteClipboard: string | null;
}

interface PendingConnect {
  targetId: number;
  targetLabel: string;
  transportMode: IceTransportMode;
  timeoutId: ReturnType<typeof setTimeout>;
  resolve: () => void;
  reject: (err: Error) => void;
}

interface LastDialParams {
  targetId: number;
  password: string;
  targetLabel: string;
  quality: StreamQuality;
  transportMode: IceTransportMode;
}

interface ShareDeskContextValue {
  ready: boolean;
  identity: DeviceIdentity | null;
  hostname: string;
  settings: AppSettings;
  account: StoredAccountSession | null;
  recents: RecentTarget[];
  signaling: SignalingSnapshot;
  api: ShareDeskApiClient;
  activeSession: ActiveRemoteSession | null;
  viewerRef: React.MutableRefObject<WebRtcViewerSession | null>;
  lastSessionError: string | null;
  clearSessionError: () => void;
  updateSettings: (patch: Partial<AppSettings>) => Promise<void>;
  setAccountSession: (session: StoredAccountSession | null) => Promise<void>;
  reconnectSignaling: () => void;
  connectToRemote: (params: {
    targetId: number;
    password: string;
    alias?: string;
    quality?: StreamQuality;
  }) => Promise<void>;
  disconnectRemote: (reason?: string) => void;
  toggleAudioMute: () => void;
  deleteRecent: (deviceId: number) => Promise<void>;
}

const ShareDeskContext = createContext<ShareDeskContextValue | null>(null);

const INITIAL_HUD_STATS: ViewerHudStats = {
  connectionState: 'connecting',
  iceState: 'new',
  transportMode: 'all',
  dataChannelOpen: false,
  rttMs: 0,
  decodeFps: 0,
  rxKbps: 0,
  videoPacketsReceived: 0,
  framesDecoded: 0,
  hostTelemetry: null,
};

function getDeviceHostname(): string {
  const name =
    Device.deviceName ||
    Device.modelName ||
    (Platform.OS === 'ios' ? 'iPhone' : 'Android');
  return name.trim().slice(0, 48);
}

export const ShareDeskProvider: React.FC<{ children: React.ReactNode }> = ({
  children,
}) => {
  const [ready, setReady] = useState(false);
  const [identity, setIdentity] = useState<DeviceIdentity | null>(null);
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [account, setAccount] = useState<StoredAccountSession | null>(null);
  const [recents, setRecents] = useState<RecentTarget[]>([]);
  const [lastSessionError, setLastSessionError] = useState<string | null>(null);
  const [activeSession, setActiveSession] = useState<ActiveRemoteSession | null>(null);

  const hostname = useMemo(() => getDeviceHostname(), []);
  const apiRef = useRef<ShareDeskApiClient>(
    new ShareDeskApiClient(DEFAULT_SETTINGS.serverUrl),
  );
  const signalingRef = useRef<SignalingClient | null>(null);
  const viewerRef = useRef<WebRtcViewerSession | null>(null);
  const activeSessionIdRef = useRef<string | null>(null);
  const pendingConnectRef = useRef<PendingConnect | null>(null);
  const lastDialRef = useRef<LastDialParams | null>(null);
  const settingsRef = useRef<AppSettings>(DEFAULT_SETTINGS);

  const [signalingSnap, setSignalingSnap] = useState<SignalingSnapshot>({
    state: 'disconnected',
    serverUrl: DEFAULT_SETTINGS.serverUrl,
    iceServers: [],
    lastError: null,
  });

  const teardownViewer = useCallback(
    (notifyServer: boolean, reason: string) => {
      const sid = activeSessionIdRef.current;
      activeSessionIdRef.current = null;

      if (pendingConnectRef.current) {
        clearTimeout(pendingConnectRef.current.timeoutId);
        pendingConnectRef.current = null;
      }

      const viewer = viewerRef.current;
      viewerRef.current = null;
      if (viewer) {
        viewer.close(reason);
      }

      if (notifyServer && sid && signalingRef.current) {
        signalingRef.current.endSession(sid, reason);
      }

      setActiveSession(null);
    },
    [],
  );

  const triggerRelayFallbackRetry = useCallback((dial: LastDialParams) => {
    const sig = signalingRef.current;
    if (!sig || sig.getSnapshot().state !== 'online') {
      return false;
    }

    const relayDial: LastDialParams = {
      ...dial,
      transportMode: 'relay',
    };
    lastDialRef.current = relayDial;

    const muted = !relayDial.quality.enable_audio;
    setActiveSession({
      sessionId: null,
      targetId: relayDial.targetId,
      targetLabel: relayDial.targetLabel,
      phase: 'retrying_relay',
      streamUrl: null,
      stats: { ...INITIAL_HUD_STATS, transportMode: 'relay' },
      displays: [],
      activeDisplay: 0,
      audioMuted: muted,
      lastRemoteClipboard: null,
    });

    const timeoutId = setTimeout(() => {
      if (pendingConnectRef.current?.targetId === relayDial.targetId) {
        pendingConnectRef.current = null;
        setActiveSession(null);
        setLastSessionError(
          'El equipo remoto no respondió al reintento por TURN relay (timeout 15 s).',
        );
      }
    }, 15_000);

    pendingConnectRef.current = {
      targetId: relayDial.targetId,
      targetLabel: relayDial.targetLabel,
      transportMode: 'relay',
      timeoutId,
      resolve: () => {},
      reject: () => {},
    };

    const sent = sig.requestSession(
      relayDial.targetId,
      relayDial.password,
      relayDial.quality,
    );
    if (!sent) {
      clearTimeout(timeoutId);
      pendingConnectRef.current = null;
      setActiveSession(null);
      return false;
    }
    return true;
  }, []);

  const handleSignalingMessage = useCallback(
    (msg: ServerToClient) => {
      switch (msg.type) {
        case 'session_accepted': {
          const pending = pendingConnectRef.current;
          if (!pending) return;

          clearTimeout(pending.timeoutId);
          pendingConnectRef.current = null;

          const sig = signalingRef.current;
          if (!sig) return;

          activeSessionIdRef.current = msg.session_id;
          const muted = !settingsRef.current.enableAudio;
          const transportMode = pending.transportMode;
          const iceServers = sig.getSnapshot().iceServers;

          setActiveSession({
            sessionId: msg.session_id,
            targetId: msg.host_device_id,
            targetLabel: pending.targetLabel,
            phase: transportMode === 'relay' ? 'retrying_relay' : 'negotiating',
            streamUrl: null,
            stats: { ...INITIAL_HUD_STATS, transportMode },
            displays: [],
            activeDisplay: 0,
            audioMuted: muted,
            lastRemoteClipboard: null,
          });

          const viewer = new WebRtcViewerSession({
            sessionId: msg.session_id,
            iceServers,
            signaling: sig,
            initialMuted: muted,
            iceTransportPolicy: transportMode,
            callbacks: {
              onStreamReady: (streamUrl) => {
                setActiveSession((prev) => {
                  if (!prev || prev.sessionId !== msg.session_id) return prev;
                  return {
                    ...prev,
                    streamUrl,
                  };
                });
              },
              onStatsUpdate: (stats) => {
                setActiveSession((prev) => {
                  if (!prev || prev.sessionId !== msg.session_id) return prev;
                  const transportReady =
                    stats.connectionState === 'connected' ||
                    stats.iceState === 'connected' ||
                    stats.iceState === 'completed' ||
                    stats.dataChannelOpen ||
                    stats.framesDecoded > 0;
                  return {
                    ...prev,
                    stats,
                    phase: transportReady ? 'connected' : prev.phase,
                  };
                });
              },
              onDisplaysUpdate: (displays, activeDisplay) => {
                setActiveSession((prev) => {
                  if (!prev || prev.sessionId !== msg.session_id) return prev;
                  return {
                    ...prev,
                    displays,
                    activeDisplay,
                    phase: 'connected',
                  };
                });
              },
              onRemoteClipboard: (text) => {
                void Clipboard.setStringAsync(text);
                setActiveSession((prev) => {
                  if (!prev || prev.sessionId !== msg.session_id) return prev;
                  return { ...prev, lastRemoteClipboard: text };
                });
              },
              onClosed: (reason, meta) => {
                console.log('[ShareDesk] Viewer closed:', reason, meta);
                if (activeSessionIdRef.current !== msg.session_id) {
                  return;
                }
                activeSessionIdRef.current = null;
                viewerRef.current = null;
                sig.endSession(msg.session_id, reason);

                // Automatic 4G/CGNAT recovery: if standard ICE ('all') failed before connecting
                // and TURN relay servers are configured, seamlessly retry via pure TURN relay!
                const dial = lastDialRef.current;
                if (
                  meta?.iceFailed &&
                  !meta.everConnected &&
                  dial &&
                  dial.transportMode === 'all' &&
                  hasTurnRelayServer(iceServers)
                ) {
                  console.log(
                    '[ShareDesk] Standard ICE failed; retrying automatically via TURN relay...',
                  );
                  if (triggerRelayFallbackRetry(dial)) {
                    return;
                  }
                }

                if (
                  reason &&
                  reason !== 'viewer disconnected' &&
                  reason !== 'cancelled by user' &&
                  reason !== 'viewer back button' &&
                  reason !== 'starting new session'
                ) {
                  const turnHint =
                    meta?.iceFailed && !hasTurnRelayServer(iceServers)
                      ? ' — En 4G/Internet activa coturn (--turn) en sharedesk-server.'
                      : '';
                  setLastSessionError(`Conexión cerrada: ${reason}${turnHint}`);
                }
                setActiveSession(null);
              },
            },
          });

          viewerRef.current = viewer;
          void recordRecentTarget(msg.host_device_id, pending.targetLabel).then(
            setRecents,
          );
          pending.resolve();
          break;
        }

        case 'session_rejected': {
          const pending = pendingConnectRef.current;
          if (pending) {
            clearTimeout(pending.timeoutId);
            pendingConnectRef.current = null;
            setActiveSession(null);
            setLastSessionError(msg.reason || 'Sesión rechazada por el equipo remoto');
            pending.reject(
              new Error(msg.reason || 'Sesión rechazada por el equipo remoto'),
            );
          }
          break;
        }

        case 'sdp_offer': {
          const viewer = viewerRef.current;
          if (viewer && viewer.sessionId === msg.session_id) {
            void viewer.handleRemoteOffer(msg.sdp).catch((err) => {
              setLastSessionError(
                err instanceof Error ? err.message : 'Error negociando SDP Offer',
              );
              teardownViewer(true, 'sdp negotiation failed');
            });
          }
          break;
        }

        case 'ice_candidate': {
          const viewer = viewerRef.current;
          if (viewer && viewer.sessionId === msg.session_id) {
            void viewer.addRemoteIceCandidate(
              msg.candidate,
              msg.sdp_mid,
              msg.sdp_mline_index,
            );
          }
          break;
        }

        case 'session_ended': {
          if (activeSessionIdRef.current === msg.session_id) {
            setLastSessionError(
              msg.reason && msg.reason !== 'viewer disconnected'
                ? `Sesión finalizada: ${msg.reason}`
                : null,
            );
            teardownViewer(false, msg.reason || 'session ended');
          }
          break;
        }

        case 'error': {
          const pending = pendingConnectRef.current;
          if (pending) {
            clearTimeout(pending.timeoutId);
            pendingConnectRef.current = null;
            setActiveSession(null);
            setLastSessionError(msg.message);
            pending.reject(new Error(msg.message));
          }
          break;
        }

        default:
          break;
      }
    },
    [teardownViewer, triggerRelayFallbackRetry],
  );

  // Bootstrap identity, account, settings, and WebSocket signaling
  useEffect(() => {
    let mounted = true;
    let unsubState: (() => void) | null = null;
    let unsubMsg: (() => void) | null = null;

    async function init() {
      const [id, savedSettings, savedAccount, savedRecents] = await Promise.all([
        loadOrCreateDeviceIdentity(),
        loadSettings(),
        loadAccountSession(),
        loadRecentTargets(),
      ]);

      if (!mounted) return;

      settingsRef.current = savedSettings;
      apiRef.current.setServerUrl(savedSettings.serverUrl);

      setIdentity(id);
      setSettings(savedSettings);
      setAccount(savedAccount);
      setRecents(savedRecents);

      const client = new SignalingClient({
        identity: id,
        hostname,
        serverUrl: savedSettings.serverUrl,
        accountToken: savedAccount?.token ?? null,
      });

      signalingRef.current = client;
      unsubState = client.onStateChange((snap) => {
        if (mounted) setSignalingSnap(snap);
      });
      unsubMsg = client.onMessage((msg) => {
        if (mounted) handleSignalingMessage(msg);
      });

      client.connect();
      setReady(true);
    }

    void init();

    // Reconnect signaling immediately whenever the mobile app returns to foreground
    const appStateSub = AppState.addEventListener('change', (nextState) => {
      if (nextState === 'active' && signalingRef.current) {
        if (signalingRef.current.getSnapshot().state !== 'online') {
          signalingRef.current.reconnectNow();
        }
      }
    });

    return () => {
      mounted = false;
      appStateSub.remove();
      unsubState?.();
      unsubMsg?.();
      teardownViewer(true, 'app closed');
      signalingRef.current?.disconnect();
      signalingRef.current = null;
    };
  }, [hostname, handleSignalingMessage, teardownViewer]);

  const updateSettings = useCallback(async (patch: Partial<AppSettings>) => {
    const next: AppSettings = {
      ...settingsRef.current,
      ...patch,
      serverUrl: normalizeServerUrl(
        patch.serverUrl ?? settingsRef.current.serverUrl,
      ),
    };
    settingsRef.current = next;
    setSettings(next);
    apiRef.current.setServerUrl(next.serverUrl);
    signalingRef.current?.updateConfig({ serverUrl: next.serverUrl });
    await saveSettings(next);
  }, []);

  const setAccountSession = useCallback(
    async (session: StoredAccountSession | null) => {
      setAccount(session);
      await saveAccountSession(session);
      signalingRef.current?.updateConfig({
        accountToken: session?.token ?? null,
      });
    },
    [],
  );

  const reconnectSignaling = useCallback(() => {
    signalingRef.current?.reconnectNow();
  }, []);

  const connectToRemote = useCallback(
    async (params: {
      targetId: number;
      password: string;
      alias?: string;
      quality?: StreamQuality;
    }) => {
      setLastSessionError(null);
      const sig = signalingRef.current;
      if (!sig || sig.getSnapshot().state !== 'online') {
        sig?.reconnectNow();
        throw new Error(
          'Reconectando con el servidor de señalización. Esperá 2 segundos e intentá de nuevo.',
        );
      }

      if (identity && params.targetId === identity.deviceId) {
        throw new Error('No podés conectarte al ID de este mismo dispositivo.');
      }

      // Close any existing session before starting a new one
      if (activeSessionIdRef.current || viewerRef.current) {
        teardownViewer(true, 'starting new session');
      }

      const presetQuality =
        params.quality ?? {
          ...QUALITY_PRESETS[settingsRef.current.qualityPreset].quality,
          enable_audio: settingsRef.current.enableAudio,
        };

      const targetLabel = params.alias?.trim() || `Equipo ${params.targetId}`;

      lastDialRef.current = {
        targetId: params.targetId,
        password: params.password,
        targetLabel,
        quality: presetQuality,
        transportMode: 'all',
      };

      setActiveSession({
        sessionId: null,
        targetId: params.targetId,
        targetLabel,
        phase: 'requesting',
        streamUrl: null,
        stats: { ...INITIAL_HUD_STATS },
        displays: [],
        activeDisplay: 0,
        audioMuted: !presetQuality.enable_audio,
        lastRemoteClipboard: null,
      });

      return new Promise<void>((resolve, reject) => {
        const timeoutId = setTimeout(() => {
          if (pendingConnectRef.current?.targetId === params.targetId) {
            pendingConnectRef.current = null;
            setActiveSession(null);
            const err = new Error(
              'El equipo remoto no respondió a tiempo (timeout de 15 s).',
            );
            setLastSessionError(err.message);
            reject(err);
          }
        }, 15_000);

        pendingConnectRef.current = {
          targetId: params.targetId,
          targetLabel,
          transportMode: 'all',
          timeoutId,
          resolve,
          reject,
        };

        const sent = sig.requestSession(
          params.targetId,
          params.password,
          presetQuality,
        );
        if (!sent) {
          clearTimeout(timeoutId);
          pendingConnectRef.current = null;
          setActiveSession(null);
          reject(new Error('No se pudo enviar la solicitud de sesión.'));
        }
      });
    },
    [identity, teardownViewer],
  );

  const disconnectRemote = useCallback(
    (reason: string = 'viewer disconnected') => {
      lastDialRef.current = null;
      teardownViewer(true, reason);
    },
    [teardownViewer],
  );

  const toggleAudioMute = useCallback(() => {
    setActiveSession((prev) => {
      if (!prev) return prev;
      const nextMuted = !prev.audioMuted;
      viewerRef.current?.setAudioMuted(nextMuted);
      return { ...prev, audioMuted: nextMuted };
    });
  }, []);

  const deleteRecent = useCallback(async (deviceId: number) => {
    const updated = await removeRecentTarget(deviceId);
    setRecents(updated);
  }, []);

  const clearSessionError = useCallback(() => {
    setLastSessionError(null);
  }, []);

  const value = useMemo<ShareDeskContextValue>(
    () => ({
      ready,
      identity,
      hostname,
      settings,
      account,
      recents,
      signaling: signalingSnap,
      api: apiRef.current,
      activeSession,
      viewerRef,
      lastSessionError,
      clearSessionError,
      updateSettings,
      setAccountSession,
      reconnectSignaling,
      connectToRemote,
      disconnectRemote,
      toggleAudioMute,
      deleteRecent,
    }),
    [
      ready,
      identity,
      hostname,
      settings,
      account,
      recents,
      signalingSnap,
      activeSession,
      lastSessionError,
      clearSessionError,
      updateSettings,
      setAccountSession,
      reconnectSignaling,
      connectToRemote,
      disconnectRemote,
      toggleAudioMute,
      deleteRecent,
    ],
  );

  return (
    <ShareDeskContext.Provider value={value}>
      {children}
    </ShareDeskContext.Provider>
  );
};

export function useShareDesk(): ShareDeskContextValue {
  const ctx = useContext(ShareDeskContext);
  if (!ctx) {
    throw new Error('useShareDesk must be used inside ShareDeskProvider');
  }
  return ctx;
}
