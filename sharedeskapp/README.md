# ShareDesk Mobile (`sharedeskapp`)

Cliente móvil oficial de **ShareDesk** en **React Native + Expo Prebuild + TypeScript + `react-native-webrtc`** para **Android e iOS**, compatible al 100% con [`MOBILE_PROTOCOL.md`](../MOBILE_PROTOCOL.md) y `https://sharedesk.mirx.com.ar`.

## Funcionalidades incluidas

- **Identidad criptográfica Ed25519 + ID de 9 dígitos** almacenada de forma persistente en `expo-secure-store` (llavero seguro de Android/iOS).
- **Conexión por defecto a `https://sharedesk.mirx.com.ar`** (REST + WebSocket `wss://sharedesk.mirx.com.ar/ws`), configurable desde Ajustes con prueba `/health`.
- **Autenticación de cuenta y Libreta de Equipos**: registro, inicio de sesión, vinculación del móvil (`POST /api/v1/devices/bind`), lista en tiempo real de equipos online/offline y conexión en 1 toque.
- **Conexión rápida por ID + contraseña** con consulta de estado (`GET /api/v1/devices/{id}/status`), historial reciente y selector de calidad (720p60 / 1080p60 / 720p30 + Audio Opus).
- **Visor WebRTC H.264 + Audio Opus en pantalla completa horizontal**:
  - Bloqueo automático en **landscape**, barra de estado oculta y pantalla encendida (`expo-keep-awake`).
  - **Modo Toque directo** (con compensación exacta de aspect ratio / pillarbox): toque = clic izquierdo, doble toque = doble clic, pulsación larga = clic derecho, arrastre = arrastrar ventana/texto, 2 dedos = scroll.
  - **Modo Trackpad**: movimiento relativo (`MouseMoveRel`), sensibilidad ajustable, toque = clic izquierdo, 2 dedos = clic derecho / scroll, y barra dedicada de botones Izq / Arrastrar / Medio / Der.
  - **Teclado virtual + barra de atajos**: teclas modificadoras pegajosas (`Ctrl`, `Alt`, `Shift`, `Win`), atajos rápidos (`Ctrl+C`, `Ctrl+V`, `Ctrl+X`, `Ctrl+Z`, `Ctrl+A`, `Ctrl+S`, `Alt+Tab`, `Alt+F4`, `Ctrl+Alt+Del`), flechas, teclas especiales y fila `F1`–`F12`.
  - **Selector multi-monitor en vivo** (`DisplayList`, `ActiveDisplay`, `SelectDisplay`).
  - **Portapapeles bidireccional** (`ClipboardText`).
  - **HUD en vivo** de **FPS / RTT (ms) / bitrate / resolución / GPU Zero-Copy**.

## Desarrollo local (Expo Prebuild)

`react-native-webrtc` requiere código nativo, por lo que **no se ejecuta en Expo Go**, sino con **Expo Prebuild / Development Build**:

```bash
cd sharedeskapp
npm install
npx expo prebuild
```

Compilar y ejecutar localmente:

```bash
# Android (requiere Android SDK / emulador o dispositivo USB)
npm run android

# iOS (requiere macOS + Xcode)
npm run ios
```

## Compilar con EAS Build (Android APK/AAB e iOS IPA)

```bash
npm install -g eas-cli
eas login
eas init   # genera y vincula extra.eas.projectId en app.json

# APK instalable para pruebas en Android
npm run eas:android:preview

# Build preview para iOS
npm run eas:ios:preview

# Builds de producción (AAB Android + IPA iOS)
npm run eas:all:prod
```

## Verificación y pruebas

```bash
npm run typecheck
npm test
```

