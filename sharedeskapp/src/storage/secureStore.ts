import * as Crypto from 'expo-crypto';
import * as SecureStore from 'expo-secure-store';
import {
  DeviceIdentity,
  generateIdentity,
  identityFromSecretKeyB64,
} from '../crypto/identity';
import {
  AccountProfile,
  AppSettings,
  DEFAULT_SETTINGS,
  RecentTarget,
} from '../protocol/types';

const KEY_IDENTITY = 'sharedesk.identity.v1';
const KEY_ACCOUNT = 'sharedesk.account.v1';
const KEY_SETTINGS = 'sharedesk.settings.v1';
const KEY_RECENTS = 'sharedesk.recents.v1';

interface StoredIdentityPayload {
  device_id: number;
  secret_key_b64: string;
}

export interface StoredAccountSession {
  token: string;
  profile: AccountProfile;
}

const SECURE_OPTIONS: SecureStore.SecureStoreOptions = {
  keychainAccessible: SecureStore.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY,
};

/**
 * Load the persistent Ed25519 identity from expo-secure-store, or generate and save one.
 */
export async function loadOrCreateDeviceIdentity(): Promise<DeviceIdentity> {
  const existing = await SecureStore.getItemAsync(KEY_IDENTITY, SECURE_OPTIONS);
  if (existing) {
    try {
      const parsed = JSON.parse(existing) as StoredIdentityPayload;
      if (parsed && typeof parsed.secret_key_b64 === 'string') {
        const identity = identityFromSecretKeyB64(parsed.secret_key_b64);
        return identity;
      }
    } catch {
      // Fall through to regenerate corrupted entry
    }
  }

  const identity = generateIdentity((len) => Crypto.getRandomBytes(len));
  const payload: StoredIdentityPayload = {
    device_id: identity.deviceId,
    secret_key_b64: identity.secretKeyB64,
  };
  await SecureStore.setItemAsync(KEY_IDENTITY, JSON.stringify(payload), SECURE_OPTIONS);
  return identity;
}

export async function loadAccountSession(): Promise<StoredAccountSession | null> {
  const raw = await SecureStore.getItemAsync(KEY_ACCOUNT, SECURE_OPTIONS);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as StoredAccountSession;
    if (parsed && typeof parsed.token === 'string' && parsed.profile?.email) {
      return parsed;
    }
  } catch {
    // ignore corrupted data
  }
  return null;
}

export async function saveAccountSession(
  session: StoredAccountSession | null,
): Promise<void> {
  if (!session) {
    await SecureStore.deleteItemAsync(KEY_ACCOUNT, SECURE_OPTIONS);
    return;
  }
  await SecureStore.setItemAsync(KEY_ACCOUNT, JSON.stringify(session), SECURE_OPTIONS);
}

export async function loadSettings(): Promise<AppSettings> {
  const raw = await SecureStore.getItemAsync(KEY_SETTINGS, SECURE_OPTIONS);
  if (!raw) return { ...DEFAULT_SETTINGS };
  try {
    const parsed = JSON.parse(raw) as Partial<AppSettings>;
    return {
      ...DEFAULT_SETTINGS,
      ...parsed,
      serverUrl: parsed.serverUrl?.trim() || DEFAULT_SETTINGS.serverUrl,
    };
  } catch {
    return { ...DEFAULT_SETTINGS };
  }
}

export async function saveSettings(settings: AppSettings): Promise<void> {
  await SecureStore.setItemAsync(KEY_SETTINGS, JSON.stringify(settings), SECURE_OPTIONS);
}

export async function loadRecentTargets(): Promise<RecentTarget[]> {
  const raw = await SecureStore.getItemAsync(KEY_RECENTS, SECURE_OPTIONS);
  if (!raw) return [];
  try {
    const parsed = JSON.parse(raw) as RecentTarget[];
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

export async function recordRecentTarget(
  deviceId: number,
  alias?: string,
): Promise<RecentTarget[]> {
  const current = await loadRecentTargets();
  const existing = current.find((t) => t.device_id === deviceId);
  const updated: RecentTarget[] = [
    {
      device_id: deviceId,
      alias: alias || existing?.alias || `Equipo ${deviceId}`,
      last_connected_at: new Date().toISOString(),
    },
    ...current.filter((t) => t.device_id !== deviceId),
  ].slice(0, 8);
  await SecureStore.setItemAsync(KEY_RECENTS, JSON.stringify(updated), SECURE_OPTIONS);
  return updated;
}

export async function removeRecentTarget(deviceId: number): Promise<RecentTarget[]> {
  const current = await loadRecentTargets();
  const updated = current.filter((t) => t.device_id !== deviceId);
  await SecureStore.setItemAsync(KEY_RECENTS, JSON.stringify(updated), SECURE_OPTIONS);
  return updated;
}

