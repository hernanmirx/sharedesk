import * as ed from '@noble/ed25519';
import { sha256 } from '@noble/hashes/sha256';
import { sha512 } from '@noble/hashes/sha512';
import { base64ToBytes, bytesToBase64, utf8ToBytes } from './encoding';

// Configure synchronous SHA-512 for @noble/ed25519 on Hermes (Android/iOS) and Node.
ed.etc.sha512Sync = (...messages: Uint8Array[]) =>
  sha512(ed.etc.concatBytes(...messages));

export const DEVICE_ID_MIN = 100_000_000;
export const DEVICE_ID_MAX = 999_999_999;
const DEVICE_ID_RANGE = 900_000_000n;

export interface DeviceIdentity {
  deviceId: number;
  secretKey: Uint8Array; // 32-byte Ed25519 seed
  publicKey: Uint8Array; // 32-byte Ed25519 verifying key
  secretKeyB64: string;
  publicKeyB64: string;
}

/**
 * Derive a deterministic 9-digit ShareDesk DeviceId (`100_000_000..=999_999_999`)
 * from a 32-byte Ed25519 public key:
 *   SHA-256(publicKey32Bytes) -> first 8 bytes as uint64 big-endian
 *   deviceId = 100_000_000 + Number(u64 % 900_000_000n)
 */
export function deriveDeviceIdFromPublicKey(publicKey32: Uint8Array): number {
  if (publicKey32.length !== 32) {
    throw new Error(`Expected 32-byte Ed25519 public key, got ${publicKey32.length}`);
  }
  const digest = sha256(publicKey32);
  let u64 = 0n;
  for (let i = 0; i < 8; i++) {
    u64 = (u64 << 8n) | BigInt(digest[i]!);
  }
  return DEVICE_ID_MIN + Number(u64 % DEVICE_ID_RANGE);
}

/**
 * Format a 9-digit DeviceId as spaced triplets: `482 910 374`.
 */
export function formatDeviceId(id: number): string {
  const s = String(Math.trunc(id)).padStart(9, '0');
  return `${s.slice(0, 3)} ${s.slice(3, 6)} ${s.slice(6, 9)}`;
}

/**
 * Live-format user input as `XXX XXX XXX` while typing (max 9 digits).
 */
export function formatDeviceIdInput(raw: string): string {
  const digits = raw.replace(/\D/g, '').slice(0, 9);
  if (digits.length <= 3) return digits;
  if (digits.length <= 6) return `${digits.slice(0, 3)} ${digits.slice(3)}`;
  return `${digits.slice(0, 3)} ${digits.slice(3, 6)} ${digits.slice(6)}`;
}

/**
 * Parse a user-entered ID (`482 910 374`, `482-910-374`, or `482910374`).
 * Returns `null` if not a valid 9-digit ID in `[100_000_000, 999_999_999]`.
 */
export function parseDeviceId(input: string): number | null {
  const digits = input.replace(/\D/g, '');
  if (digits.length !== 9) return null;
  const num = Number.parseInt(digits, 10);
  if (!Number.isFinite(num) || num < DEVICE_ID_MIN || num > DEVICE_ID_MAX) {
    return null;
  }
  return num;
}

/**
 * Construct a DeviceIdentity from an existing 32-byte Ed25519 private seed.
 */
export function identityFromSecretKey(secretKey32: Uint8Array): DeviceIdentity {
  if (secretKey32.length !== 32) {
    throw new Error(`Expected 32-byte Ed25519 secret key, got ${secretKey32.length}`);
  }
  const publicKey = ed.getPublicKey(secretKey32);
  const deviceId = deriveDeviceIdFromPublicKey(publicKey);
  return {
    deviceId,
    secretKey: secretKey32,
    publicKey,
    secretKeyB64: bytesToBase64(secretKey32),
    publicKeyB64: bytesToBase64(publicKey),
  };
}

/**
 * Reconstruct a DeviceIdentity from a stored Base64 secret key.
 */
export function identityFromSecretKeyB64(secretKeyB64: string): DeviceIdentity {
  return identityFromSecretKey(base64ToBytes(secretKeyB64));
}

/**
 * Generate a brand-new Ed25519 identity using the provided CSPRNG byte generator.
 */
export function generateIdentity(
  getRandomBytes: (length: number) => Uint8Array,
): DeviceIdentity {
  const secretKey = getRandomBytes(32);
  return identityFromSecretKey(secretKey);
}

/**
 * Sign a server `auth_challenge` nonce (`nonce_b64` UTF-8 bytes) with Ed25519
 * and return the 64-byte signature encoded as standard Base64.
 */
export function signChallenge(identity: DeviceIdentity, nonceB64: string): string {
  const sigBytes = ed.sign(utf8ToBytes(nonceB64), identity.secretKey);
  return bytesToBase64(sigBytes);
}

/**
 * Verify an Ed25519 challenge signature (mirrors `sharedesk_proto::verify_device_signature`).
 */
export function verifyChallenge(
  publicKeyB64: string,
  nonceB64: string,
  signatureB64: string,
): number {
  const pkBytes = base64ToBytes(publicKeyB64);
  const sigBytes = base64ToBytes(signatureB64);
  if (pkBytes.length !== 32) {
    throw new Error('Expected 32-byte public key');
  }
  if (sigBytes.length !== 64) {
    throw new Error('Expected 64-byte signature');
  }
  const ok = ed.verify(sigBytes, utf8ToBytes(nonceB64), pkBytes);
  if (!ok) {
    throw new Error('Signature verification failed');
  }
  return deriveDeviceIdFromPublicKey(pkBytes);
}

