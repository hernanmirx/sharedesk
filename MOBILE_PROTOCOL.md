# ShareDesk Mobile Client Protocol (`sharedeskapp` — React Native / Expo)

Especificación exacta para conectar **ShareDesk Mobile** (React Native + Expo Prebuild + `react-native-webrtc` + TypeScript, Android & iOS) contra `https://sharedesk.mirx.com.ar` y los Hosts de escritorio Linux/Windows.

---

## 1. Identidad del Dispositivo (Ed25519 + ID de 9 dígitos)

- Genera un par de claves **Ed25519** (32 bytes secret / 32 bytes public) y guárdalo en `expo-secure-store`.
- Deriva el `DeviceId` (entero `100_000_000..=999_999_999`):
  ```ts
  // SHA-256(publicKey32Bytes) -> primeros 8 bytes como uint64 big-endian
  // deviceId = 100_000_000 + Number(u64 % 900_000_000n)
  ```
- `public_key_b64`: Base64 estándar de los 32 bytes de la clave pública.
- Firma del desafío: `ed25519.sign(utf8Bytes(nonce_b64), secretKey)` → Base64 estándar.

---

## 2. REST API (`https://sharedesk.mirx.com.ar`)

- `GET /health` → `{ "status": "ok", "service": "sharedesk-server" }`
- `POST /api/v1/auth/register` → body `{ email, display_name, password }` → `{ token, profile }`
- `POST /api/v1/auth/login` → body `{ email, password }` → `{ token, profile }`
- `GET /api/v1/devices` (header `Authorization: Bearer <token>`) → `DeviceRecord[]`:
  `{ device_id: number, alias: string, os: "Linux"|"Windows"|"MacOs"|"Other", online: boolean, last_seen: string|null }`
- `POST /api/v1/devices/bind` (Bearer) → `{ device_id, public_key_b64, alias, os }`
- `GET /api/v1/devices/{device_id}/status` → `{ device_id, online, hostname, os }`

---

## 3. Señalización WebSocket (`wss://sharedesk.mirx.com.ar/ws`)

Todos los mensajes son JSON con `"type"` en `snake_case`:

1. **Autenticación Ed25519:**
   - Cliente → Servidor:
     ```json
     { "type": "hello", "device_id": 482910374, "public_key_b64": "...", "hostname": "Pixel / iPhone", "os": "Other", "account_token": null }
     ```
   - Servidor → Cliente: `{ "type": "auth_challenge", "nonce_b64": "..." }`
   - Cliente → Servidor: `{ "type": "auth_proof", "signature_b64": "..." }`
   - Servidor → Cliente:
     ```json
     { "type": "registered", "device_id": 482910374, "ice_servers": [{ "urls": ["stun:..."], "username": null, "credential": null }] }
     ```
   - Enviar `{ "type": "heartbeat" }` cada 15 s.

2. **Solicitar sesión remota (Viewer → Host):**
   - Cliente → Servidor:
     ```json
     {
       "type": "request_session",
       "target_id": 883000000,
       "access_password": "DEMO12",
       "quality": {
         "codec": "H264",
         "target_fps": 60,
         "bitrate_kbps": 6000,
         "max_width": 1280,
         "max_height": 720,
         "prefer_hardware": true,
         "enable_audio": true
       }
     }
     ```
   - Servidor → Cliente: `{ "type": "session_accepted", "session_id": "<uuid>", "host_device_id": 883000000 }` (o `session_rejected`).
   - El Host envía `sdp_offer` → el móvil crea `RTCPeerConnection({ iceServers })`, aplica `setRemoteDescription(offer)`, crea `answer`, envía `sdp_answer` e intercambia `ice_candidate` (`{ type: "ice_candidate", session_id, candidate, sdp_mid, sdp_mline_index }`).
   - Al desconectar: `{ "type": "end_session", "session_id": "<uuid>", "reason": "viewer disconnected" }`.

---

## 4. WebRTC Media + Control DataChannel JSON (`sharedesk-control`)

- **Video:** pista RTP **H.264** (decodificada por hardware automáticamente en `<RTCView>` de `react-native-webrtc`).
- **Audio:** pista RTP **Opus 48 kHz** (reproducida automáticamente por WebRTC nativo).
- **Control DataChannel (`sharedesk-control`):**
  Al abrirse el `DataChannel`, el móvil envía inmediatamente un primer `Ping` en **texto JSON**; el Host detecta automáticamente JSON y responde todo (`Pong`, `Telemetry`, `DisplayList`, `ActiveDisplay`, `ClipboardText`) en texto JSON!

### Mensajes JSON soportados (serde externally-tagged enum):
- **Ping / Pong (latencia RTT):**
  - Enviar: `{"Ping":{"seq":1,"client_time_us":1733150000000000}}`
  - Recibir: `{"Pong":{"seq":1,"client_time_us":1733150000000000}}`
- **Mover ratón (coordenadas normalizadas `0.0..=1.0`):**
  - `{"Input":{"MouseMoveAbs":{"x":0.5,"y":0.5}}}`
- **Mover ratón relativo (modo trackpad):**
  - `{"Input":{"MouseMoveRel":{"dx":12,"dy":-8}}}`
- **Botones de ratón (`Left` | `Right` | `Middle` | `Back` | `Forward`):**
  - `{"Input":{"MouseButton":{"button":"Left","pressed":true}}}`
- **Rueda / scroll:**
  - `{"Input":{"MouseWheel":{"dx":0,"dy":-3}}}`
- **Teclado físico / atajos (`KeyCode` como `A`..`Z`, `Digit0`..`Digit9`, `Enter`, `Escape`, `Backspace`, `Tab`, `Space`, `ControlLeft`, `AltLeft`, `ShiftLeft`, `SuperLeft`, `F1`..`F12`, `ArrowUp`/`Down`/`Left`/`Right`):**
  - `{"Input":{"Key":{"code":"Enter","pressed":true}}}`
- **Texto UTF-8 respetando distribución del Host (`es-ES` Español España, `latam`, `us` y `KEYEVENTF_UNICODE` en Windows — soporta `ñ`, `Ñ`, tildes `áéíóú`, `@`, `-`, `_`, `/`, `?`, `¿`, `¡`, `<`, `>`, `€`, etc.):**
  - `{"Input":{"Text":"España-2026@mirx_#1?"}}`
- **Cambiar monitor remoto:**
  - `{"SelectDisplay":1}`
- **Enviar portapapeles:**
  - `{"ClipboardText":"texto copiado"}`
- **Mensajes recibidos del Host:**
  - `{"DisplayList":[{"index":0,"name":"Monitor 1","width":1920,"height":1080,"x":0,"y":0,"is_primary":true}]}`
  - `{"ActiveDisplay":0}`
  - `{"Telemetry":{"width":1920,"height":1080,"encoder_name":"gst-vaapi-zerocopy (vah264enc)","capture_fps":60.0,"encode_ms":0.5,"bitrate_kbps":6000,"zero_copy_gpu":true,"active_display":0,"host_locked":false,"can_remote_unlock":true}}`


