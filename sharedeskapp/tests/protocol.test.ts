import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import test from 'node:test';
import { normalizeServerUrl, serverUrlToWsUrl } from '../src/api/client';
import { base64ToBytes, bytesToBase64, utf8ToBytes } from '../src/crypto/encoding';
import {
  DEVICE_ID_MAX,
  DEVICE_ID_MIN,
  deriveDeviceIdFromPublicKey,
  formatDeviceId,
  formatDeviceIdInput,
  generateIdentity,
  identityFromSecretKey,
  identityFromSecretKeyB64,
  parseDeviceId,
  signChallenge,
  verifyChallenge,
} from '../src/crypto/identity';
import { mapPointToNormalizedVideo } from '../src/protocol/coordinates';
import { charToKeyCode } from '../src/protocol/keymap';
import type { DataChannelMessage } from '../src/protocol/types';

test('Base64 and UTF-8 roundtrip', () => {
  const sample = utf8ToBytes('ShareDesk Ed25519 + ñáéíóú 🚀');
  const b64 = bytesToBase64(sample);
  assert.equal(b64, Buffer.from(sample).toString('base64'));
  const decoded = base64ToBytes(b64);
  assert.deepEqual(decoded, sample);
});

test('Ed25519 identity generation, 9-digit DeviceId derivation, and challenge signature', () => {
  // Deterministic 32-byte seed vector
  const seed = new Uint8Array(32);
  for (let i = 0; i < 32; i++) seed[i] = i + 1;

  const id = identityFromSecretKey(seed);
  assert.equal(id.secretKey.length, 32);
  assert.equal(id.publicKey.length, 32);
  assert.ok(id.deviceId >= DEVICE_ID_MIN && id.deviceId <= DEVICE_ID_MAX);

  // Verify SHA-256 -> u64 BE % 900_000_000 + 100_000_000 against Node crypto
  const hash = crypto.createHash('sha256').update(id.publicKey).digest();
  const u64 = hash.readBigUInt64BE(0);
  const expectedId = 100_000_000 + Number(u64 % 900_000_000n);
  assert.equal(id.deviceId, expectedId);
  assert.equal(deriveDeviceIdFromPublicKey(id.publicKey), expectedId);

  // Reload from Base64 secret key must yield identical identity
  const reloaded = identityFromSecretKeyB64(id.secretKeyB64);
  assert.equal(reloaded.deviceId, id.deviceId);
  assert.equal(reloaded.publicKeyB64, id.publicKeyB64);

  // Sign & verify challenge nonce (mirrors sharedesk_proto::verify_device_signature)
  const nonce = 'dGVzdC1ub25jZS0xMjM0NTY=';
  const sigB64 = signChallenge(id, nonce);
  assert.equal(base64ToBytes(sigB64).length, 64);

  const verifiedDeviceId = verifyChallenge(id.publicKeyB64, nonce, sigB64);
  assert.equal(verifiedDeviceId, id.deviceId);
  assert.throws(() => verifyChallenge(id.publicKeyB64, 'wrong-nonce', sigB64));

  // Random identity generation
  const rnd = generateIdentity((len) => new Uint8Array(crypto.randomBytes(len)));
  assert.ok(rnd.deviceId >= DEVICE_ID_MIN && rnd.deviceId <= DEVICE_ID_MAX);
});

test('DeviceId formatting and parsing', () => {
  assert.equal(formatDeviceId(482910374), '482 910 374');
  assert.equal(formatDeviceIdInput('482910374999'), '482 910 374');
  assert.equal(parseDeviceId('482 910 374'), 482910374);
  assert.equal(parseDeviceId('482-910-374'), 482910374);
  assert.equal(parseDeviceId('482910374'), 482910374);
  assert.equal(parseDeviceId('99 999 999'), null);
  assert.equal(parseDeviceId('12345'), null);
});

test('Server URL normalization and WebSocket URL derivation', () => {
  assert.equal(
    normalizeServerUrl('https://sharedesk.mirx.com.ar/'),
    'https://sharedesk.mirx.com.ar',
  );
  assert.equal(
    serverUrlToWsUrl('https://sharedesk.mirx.com.ar'),
    'wss://sharedesk.mirx.com.ar/ws',
  );
  assert.equal(
    serverUrlToWsUrl('http://127.0.0.1:8443/'),
    'ws://127.0.0.1:8443/ws',
  );
});

test('DataChannel JSON payloads match MOBILE_PROTOCOL.md serde format', () => {
  const ping: DataChannelMessage = {
    Ping: { seq: 1, client_time_us: 1733150000000000 },
  };
  assert.equal(
    JSON.stringify(ping),
    '{"Ping":{"seq":1,"client_time_us":1733150000000000}}',
  );

  const abs: DataChannelMessage = { Input: { MouseMoveAbs: { x: 0.5, y: 0.5 } } };
  assert.equal(JSON.stringify(abs), '{"Input":{"MouseMoveAbs":{"x":0.5,"y":0.5}}}');

  const rel: DataChannelMessage = { Input: { MouseMoveRel: { dx: 12, dy: -8 } } };
  assert.equal(JSON.stringify(rel), '{"Input":{"MouseMoveRel":{"dx":12,"dy":-8}}}');

  const btn: DataChannelMessage = {
    Input: { MouseButton: { button: 'Left', pressed: true } },
  };
  assert.equal(
    JSON.stringify(btn),
    '{"Input":{"MouseButton":{"button":"Left","pressed":true}}}',
  );

  const key: DataChannelMessage = {
    Input: { Key: { code: 'Enter', pressed: true } },
  };
  assert.equal(
    JSON.stringify(key),
    '{"Input":{"Key":{"code":"Enter","pressed":true}}}',
  );

  const releaseAll: DataChannelMessage = { Input: 'ReleaseAllKeys' };
  assert.equal(JSON.stringify(releaseAll), '{"Input":"ReleaseAllKeys"}');

  const selectDisp: DataChannelMessage = { SelectDisplay: 1 };
  assert.equal(JSON.stringify(selectDisp), '{"SelectDisplay":1}');

  const clip: DataChannelMessage = { ClipboardText: 'texto copiado' };
  assert.equal(JSON.stringify(clip), '{"ClipboardText":"texto copiado"}');

  const kf: DataChannelMessage = 'RequestKeyframe';
  assert.equal(JSON.stringify(kf), '"RequestKeyframe"');
});

test('Character to KeyCode mapping', () => {
  assert.deepEqual(charToKeyCode('a'), { code: 'A', shift: false });
  assert.deepEqual(charToKeyCode('Z'), { code: 'Z', shift: true });
  assert.deepEqual(charToKeyCode('7'), { code: 'Digit7', shift: false });
  assert.deepEqual(charToKeyCode('@'), { code: 'Digit2', shift: true });
  assert.deepEqual(charToKeyCode(' '), { code: 'Space', shift: false });
  assert.deepEqual(charToKeyCode('\n'), { code: 'Enter', shift: false });
});

test('Direct touch coordinate mapping compensates for pillarbox and letterbox', () => {
  // Phone landscape 2400x1080 displaying 16:9 (1920x1080) -> 240px pillarbox on each side
  const center = mapPointToNormalizedVideo(1200, 540, 2400, 1080, 1920, 1080);
  assert.ok(Math.abs(center.x - 0.5) < 1e-6);
  assert.ok(Math.abs(center.y - 0.5) < 1e-6);

  const leftEdge = mapPointToNormalizedVideo(240, 0, 2400, 1080, 1920, 1080);
  assert.ok(Math.abs(leftEdge.x - 0.0) < 1e-6);
  assert.ok(Math.abs(leftEdge.y - 0.0) < 1e-6);

  const rightEdge = mapPointToNormalizedVideo(2160, 1080, 2400, 1080, 1920, 1080);
  assert.ok(Math.abs(rightEdge.x - 1.0) < 1e-6);
  assert.ok(Math.abs(rightEdge.y - 1.0) < 1e-6);

  // Touch inside black pillarbox clamps cleanly to 0..1
  const clamped = mapPointToNormalizedVideo(50, 540, 2400, 1080, 1920, 1080);
  assert.equal(clamped.x, 0);
});

