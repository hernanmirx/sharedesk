# ShareDesk

Sistema de escritorio remoto **multiplataforma (Linux y Windows)** escrito **100% en Rust**, combinando:
- **Baja latencia estilo Parsec / Sunshine + Moonlight:**
  - Captura nativa **DXGI Desktop Duplication** multi-monitor (Windows), **Wayland `xdg-desktop-portal` + PipeWire** multi-monitor (GNOME, KDE Plasma, Hyprland, Sway) y **X11 XRandR** multi-monitor (Xorg).
  - **Pipeline GPU Zero-Copy en Linux Wayland (`pipewiresrc → vapostproc → vah264enc / nvh264enc`)**: codifica directamente en silicio GPU (AMD VCN / Intel QSV / NVIDIA NVENC) sin copiar frames crudos a CPU, más decodificación acelerada (`-hwaccel auto`) y fallback automático a `h264_vaapi` / `h264_nvenc` / `h264_amf` / `h264_qsv` / `h264_mf` / `libx264`.
  - **Audio en tiempo real (Opus 48 kHz estéreo, frames de 20 ms)** con captura loopback del escritorio (PipeWire/PulseAudio en Linux, WASAPI en Windows) sobre pista WebRTC dedicada.
  - Transporte **WebRTC P2P (RTP/SRTP + DataChannels separados)** con ICE/STUN/TURN, renderizado acelerado en GPU con **`wgpu` + `egui`**, **selector de monitor en vivo**, **transferencia de archivos bidireccional con verificación SHA-256 y drag-and-drop**, **portapapeles bidireccional** y **modo mouse relativo (FPS/Gaming)**.
- **Cuentas e IDs únicos de 9 dígitos estilo RustDesk / TeamViewer:**
  - Identidad criptográfica **Ed25519** por dispositivo (anti-suplantación), IDs legibles (`482 910 374`), contraseña temporal regenerable, acceso desatendido con contraseña fija, libreta de equipos vinculados a tu cuenta y presencia online/offline en tiempo real.

---

## Arquitectura del Workspace

```text
sharedesk/
├── crates/
│   ├── sharedesk-proto/     # Protocolo común: DeviceId (9 dígitos), identidad Ed25519, señalización y DataChannel
│   ├── sharedesk-server/    # Servidor central (Axum + SQLite): cuentas (Argon2id), directorio de IDs y señalización WebRTC
│   ├── sharedesk-capture/   # Captura multiplataforma (Windows DXGI, Linux Wayland Portal+PipeWire, X11, sintético)
│   ├── sharedesk-codec/     # Encoder/decoder baja latencia H.264/HEVC/AV1 (HW + SW) + parser Annex-B NAL
│   ├── sharedesk-audio/     # Audio baja latencia Opus 48 kHz (Ogg/Opus framing + PipeWire/PulseAudio y Windows WASAPI)
│   ├── sharedesk-input/     # Inyección de teclado/ratón (Windows SendInput, Linux /dev/uinput Wayland+X11 y X11 XTest)
│   ├── sharedesk-net/       # Motor WebRTC P2P (Video H.264 + Audio Opus + DataChannel Input/Clipboard/RTT)
│   └── sharedesk-app/       # App nativa 100% Rust (eframe + egui + wgpu) con modo Host, Viewer y Headless Daemon
├── packaging/linux/         # Unidades systemd (host/server) y regla udev para /dev/uinput
└── .github/workflows/       # CI/CD compilando binarios release nativos para Linux y Windows (.exe)
```

---

## Requisitos

### Linux
- **Rust** (`cargo`) y **FFmpeg** en el `PATH`.
- **Captura Wayland (GNOME/KDE/Hyprland/Sway):** `gst-launch-1.0` con plugin `pipewiresrc` (`gst-plugin-pipewire`) y `xdg-desktop-portal`. La primera vez el escritorio pedirá permiso y guardará un *restore token* para reconexiones automáticas.
- **Audio del escritorio:** PipeWire (`pipewire-pulse`) o PulseAudio (`parec` / `paplay`).
- **Control remoto universal (Wayland + X11):** habilita `/dev/uinput` para tu usuario:
  ```bash
  sudo cp packaging/linux/99-sharedesk-uinput.rules /etc/udev/rules.d/
  sudo udevadm control --reload-rules && sudo udevadm trigger
  sudo usermod -aG input $USER
  ```

### Windows
- **Rust MSVC** (`x86_64-pc-windows-msvc`) y **FFmpeg** en el `PATH`.
- Captura **DXGI Desktop Duplication**, audio loopback **WASAPI** e inyección **Win32 SendInput** se compilan nativamente con:
  ```powershell
  cargo build --release --bins
  ```
- También incluye [build.yml](.github/workflows/build.yml) para generar automáticamente `sharedesk.exe` y `sharedesk-server.exe` en GitHub Actions.

---

## Uso rápido

### 1. Iniciar el servidor central (`sharedesk-server`)
```bash
cargo run --release --bin sharedesk-server -- \
  --bind 0.0.0.0:8443 \
  --db sharedesk.db \
  --stun stun:stun.l.google.com:19302
```

Con servidor **TURN (`coturn`)** propio para redes detrás de NAT simétrico:
```bash
cargo run --release --bin sharedesk-server -- \
  --bind 0.0.0.0:8443 \
  --stun stun:tu-dominio.com:3478 \
  --turn turn:tu-dominio.com:3478 \
  --turn-user sharedesk \
  --turn-pass TU_SECRETO
```

### 2. Iniciar la app nativa (`sharedesk`)
```bash
cargo run --release --bin sharedesk -- --server http://127.0.0.1:8443
```

### 3. Probar Host + Viewer en el mismo equipo
```bash
# Terminal 1 — Host (quita --synthetic para capturar tu pantalla y audio reales)
cargo run --bin sharedesk -- \
  --server http://127.0.0.1:8443 \
  --identity /tmp/host-id.json \
  --headless-host \
  --password DEMO12 \
  --synthetic

# Terminal 2 — Viewer nativo (wgpu + egui)
cargo run --bin sharedesk -- \
  --server http://127.0.0.1:8443 \
  --identity /tmp/viewer-id.json
```

---

## Pruebas automatizadas

```bash
cargo test --workspace
```

Verifica identidad Ed25519, protocolo binario, parser Annex-B H.264, roundtrip H.264, framing Ogg/Opus, roundtrip Opus 48 kHz, depacketizer RFC 6184 y una **prueba End-to-End completa** que levanta `sharedesk-server`, registra una cuenta, autentica Host y Viewer por Ed25519, negocia WebRTC P2P y transmite **video H.264 + audio Opus simultáneos**.
# sharedesk
