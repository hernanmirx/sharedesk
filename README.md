# ShareDesk v0.2.0

Sistema de escritorio remoto **multiplataforma (Linux, Windows y App Móvil Android/iOS)** escrito **100% en Rust** (Host/Viewer/Server) + **React Native / Expo (`sharedeskapp` v1.1.0)**, combinando:
- **Baja latencia estilo Parsec / Sunshine + Moonlight:**
  - Captura nativa **DXGI Desktop Duplication** multi-monitor (Windows), **Wayland `xdg-desktop-portal` + PipeWire** multi-monitor (GNOME, KDE Plasma, Hyprland, Sway) y **X11 XRandR** multi-monitor (Xorg).
  - **Pipeline GPU Zero-Copy en Linux Wayland (`pipewiresrc → vapostproc → vah264enc / nvh264enc`)**: codifica directamente en silicio GPU (AMD VCN / Intel QSV / NVIDIA NVENC) sin copiar frames crudos a CPU, más decodificación acelerada (`-hwaccel auto`) y fallback automático a `h264_vaapi` / `h264_nvenc` / `h264_amf` / `h264_qsv` / `h264_mf` / `libx264`.
  - **Audio en tiempo real (Opus 48 kHz estéreo, frames de 20 ms)** con captura loopback del escritorio (PipeWire/PulseAudio en Linux, WASAPI en Windows) sobre pista WebRTC dedicada.
  - Transporte **WebRTC P2P (RTP/SRTP + DataChannels separados)** con ICE/STUN/TURN, renderizado acelerado en GPU con **`wgpu` + `egui`**, **selector de monitor en vivo**, **transferencia de archivos bidireccional con verificación SHA-256 y drag-and-drop**, **portapapeles bidireccional** y **modo mouse relativo (FPS/Gaming)**.
- **Cuentas e IDs únicos de 9 dígitos estilo RustDesk / TeamViewer (Siempre en Línea 24/7):**
  - Identidad criptográfica **Ed25519** por dispositivo (anti-suplantación), IDs legibles (`482 910 374`), contraseña temporal regenerable, acceso desatendido con contraseña fija, libreta de equipos vinculados a tu cuenta y presencia online/offline en tiempo real con **auto-reconexión automática**.
  - **Visión e interacción directa con la Pantalla de Bloqueo REAL del SO (Linux Wayland & Windows 10/11):**
    - **Linux (KDE Plasma / GNOME Wayland y X11):** captura directa de scanout DRM/KMS (`LinuxKmsCapturer` sobre `/dev/dri/card*` con cursor superpuesto + inyección `/dev/uinput`) para ver e interactuar con la **pantalla de bloqueo real de KDE/GNOME** (y SDDM/GDM) sin pantallas intermedias de ShareDesk, volviendo a 60 FPS GPU Zero-Copy al desbloquear.
    - **Windows 10 / 11:** prevención de suspensión de red (`ES_SYSTEM_REQUIRED` + exención EcoQoS), re-vinculación automática de `IDXGIFactory1` / GDI `CAPTUREBLT` sobre `Winlogon` y **Modo Servicio Windows (`--install-service` / `ShareDeskHost` `LocalSystem`)** con sincronización automática de contraseña temporal y fija para ver y usar directamente la pantalla de desbloqueo nativa de Windows.
    - **4G / 5G / NAT Simétrico:** oferta SDP híbrida (Vanilla + Trickle ICE con `sdpMid` normalizado), soporte automático **TURN UDP + TCP (`?transport=tcp`)** y fallback automático a modo `relay` en `sharedeskapp`.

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
- **Control remoto universal y visión de pantalla de bloqueo real en Linux (Wayland + X11):**
  ```bash
  sudo ./scripts/enable-linux-lockscreen.sh
  ```
  *(O haz clic en **"🔓 Habilitar Pantalla de Bloqueo Real (Linux KMS)"** directamente dentro de la ventana de ShareDesk).*

### Windows
- **Instalador todo-en-uno (`ShareDesk-Setup-0.2.0-x64.exe`, sin instalaciones adicionales):**
  - Incluye `sharedesk.exe` (sin dependencias de Visual C++ Redistributable), `ffmpeg.exe` estático x64 (codificación H.264/HEVC/AV1 HW+SW y audio Opus), accesos directos, regla de Firewall de Windows y configuración opcional del servicio 24/7 (`ShareDeskHost`) para ver y desbloquear la pantalla de bloqueo de Windows.
  - Para generarlo desde Linux (requiere `mingw-w64-gcc` y `wine`):
    ```bash
    ./scripts/build-windows-installer.sh
    ```
  - Para generarlo nativamente en Windows (requiere Rust e Inno Setup 6):
    ```powershell
    .\scripts\build-windows-installer.ps1
    ```
- **Compilación manual:**
  - Captura **DXGI Desktop Duplication** (con fallback GDI y auto-recuperación al bloquear/desbloquear), audio loopback **WASAPI** e inyección **Win32 SendInput** se compilan nativamente con:
    ```powershell
    cargo build --release --bins
    ```
- **Acceso y desbloqueo remoto en pantalla de bloqueo de Windows (`Winlogon`):**
  1. Si usaste el instalador y dejaste marcada la opción de servicio 24/7, ya queda activo automáticamente.
  2. En modo portable: abre `sharedesk.exe`, configura tu **contraseña fija** de acceso desatendido y haz clic en **"🔓 Habilitar acceso en Pantalla de Bloqueo (Servicio Windows)"** (o ejecuta `sharedesk.exe --install-service` / `scripts\install-windows-service.ps1` como Administrador).
- También incluye [build.yml](.github/workflows/build.yml) para generar automáticamente `ShareDesk-Setup-<versión>-x64.exe`, `sharedesk.exe` y `sharedesk-server.exe` en GitHub Actions.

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
