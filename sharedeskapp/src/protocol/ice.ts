import { IceServerConfig } from './types';

export type IceTransportMode = 'all' | 'relay';

export interface NormalizedIceCandidate {
  candidate: string;
  sdpMid: string;
  sdpMLineIndex: number;
}

export interface RtcIceServerInit {
  urls: string | string[];
  username?: string;
  credential?: string;
}

const FALLBACK_STUN_URLS = [
  'stun:stun.l.google.com:19302',
  'stun:stun.cloudflare.com:3478',
];

/**
 * Normalize ICE candidate fields so `react-native-webrtc` / `libwebrtc` never rejects
 * trickle candidates from `webrtc-rs` that carry `sdpMid: ""` or `null`.
 */
export function normalizeIceCandidateFields(
  candidate: string,
  sdpMid: string | null | undefined,
  sdpMLineIndex: number | null | undefined,
): NormalizedIceCandidate | null {
  const trimmed = (candidate ?? '').trim();
  if (!trimmed) return null;
  const cleanMid = sdpMid && sdpMid.trim().length > 0 ? sdpMid.trim() : '0';
  const cleanIdx =
    typeof sdpMLineIndex === 'number' && Number.isFinite(sdpMLineIndex)
      ? sdpMLineIndex
      : 0;
  return {
    candidate: trimmed,
    sdpMid: cleanMid,
    sdpMLineIndex: cleanIdx,
  };
}

export function hasTurnRelayServer(servers: IceServerConfig[]): boolean {
  return servers.some((s) =>
    (s.urls ?? []).some(
      (u) => u.startsWith('turn:') || u.startsWith('turns:'),
    ),
  );
}

/**
 * Build `RTCPeerConnection` ICE server configuration with automatic UDP + TCP TURN
 * expansion (crucial for 4G/5G mobile carriers that filter UDP on port 3478) plus
 * public STUN backups.
 */
export function toRtcIceServers(servers: IceServerConfig[]): RtcIceServerInit[] {
  const mapped: RtcIceServerInit[] = [];
  const stunSet = new Set<string>();

  for (const s of servers) {
    if (!s.urls || s.urls.length === 0) continue;
    const expandedUrls: string[] = [];

    for (const rawUrl of s.urls) {
      const u = rawUrl.trim();
      if (!u) continue;
      if (u.startsWith('stun:') || u.startsWith('stuns:')) {
        if (!stunSet.has(u)) {
          stunSet.add(u);
          expandedUrls.push(u);
        }
      } else if (u.startsWith('turn:')) {
        if (u.includes('?')) {
          if (!expandedUrls.includes(u)) expandedUrls.push(u);
        } else {
          const udp = `${u}?transport=udp`;
          const tcp = `${u}?transport=tcp`;
          if (!expandedUrls.includes(udp)) expandedUrls.push(udp);
          if (!expandedUrls.includes(tcp)) expandedUrls.push(tcp);
        }
      } else if (!expandedUrls.includes(u)) {
        expandedUrls.push(u);
      }
    }

    if (expandedUrls.length === 0) continue;
    const entry: RtcIceServerInit = { urls: expandedUrls };
    if (s.username) entry.username = s.username;
    if (s.credential) entry.credential = s.credential;
    mapped.push(entry);
  }

  const missingFallbacks = FALLBACK_STUN_URLS.filter((u) => !stunSet.has(u));
  if (missingFallbacks.length > 0) {
    mapped.push({ urls: missingFallbacks });
  }

  return mapped;
}

