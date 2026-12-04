#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="$ROOT_DIR/sharedeskapp"

# Auto-detect Android SDK if ANDROID_HOME is not set
if [ -z "${ANDROID_HOME:-}" ]; then
    for candidate in "$HOME/Android/Sdk" "/opt/android-sdk" "/usr/lib/android-sdk"; do
        if [ -d "$candidate" ]; then
            export ANDROID_HOME="$candidate"
            break
        fi
    done
fi

if [ -z "${ANDROID_HOME:-}" ]; then
    echo "Error: no se encontró ANDROID_HOME (ej. \$HOME/Android/Sdk o /opt/android-sdk)."
    exit 1
fi

export ANDROID_SDK_ROOT="$ANDROID_HOME"
export PATH="$ANDROID_HOME/platform-tools:$PATH"

if [ ! -d "$APP_DIR/android" ]; then
    echo "Generando proyecto nativo Android con Expo Prebuild..."
    (cd "$APP_DIR" && npx expo prebuild --platform android)
fi

echo "Compilando APK standalone release de ShareDesk..."
(cd "$APP_DIR/android" && ./gradlew assembleRelease --no-daemon)

APK_SRC="$APP_DIR/android/app/build/outputs/apk/release/app-release.apk"
mkdir -p "$ROOT_DIR/dist/android"
cp "$APK_SRC" "$ROOT_DIR/dist/android/sharedesk.apk"

echo ""
echo "APK generado correctamente en dist/android/sharedesk.apk:"
ls -lh "$ROOT_DIR/dist/android/sharedesk.apk"

