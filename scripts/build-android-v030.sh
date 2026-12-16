#!/usr/bin/env bash
# Build (and optionally install) the UnTread v0.30 Android APK via longbridge/nsh (`12 §5.2`).
# Usage:
#   bash scripts/build-android-v030.sh [--abi arm64-v8a] [--out DIR] [--install] [--serial SERIAL]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="${REPO_ROOT}/crates/ut-app"
ABI="arm64-v8a"
OUT_DIR="${REPO_ROOT}/target/android-out"
INSTALL=0
SERIAL="${ANDROID_SERIAL:-}"
REVERSE_PORT=""

usage() {
  printf '%s\n' "usage: $0 [--abi arm64-v8a|armeabi-v7a|x86_64] [--out DIR] [--install] [--serial SERIAL] [--reverse PORT]"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --abi) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; ABI="$2"; shift 2 ;;
    --out) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; OUT_DIR="$2"; shift 2 ;;
    --install) INSTALL=1; shift ;;
    --serial) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; SERIAL="$2"; shift 2 ;;
    --reverse) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; REVERSE_PORT="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
  esac
done

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
export ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$ANDROID_HOME}"
if [ ! -d "$ANDROID_HOME" ]; then
  echo "error: Android SDK not found at $ANDROID_HOME" >&2
  exit 1
fi

if [ -z "${JAVA_HOME:-}" ]; then
  for candidate in \
    /opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home \
    /opt/homebrew/opt/openjdk@17 \
    /opt/homebrew/opt/openjdk/libexec/openjdk.jdk/Contents/Home \
    "/Applications/Android Studio.app/Contents/jbr/Contents/Home"; do
    if [ -x "${candidate}/bin/java" ]; then
      export JAVA_HOME="$candidate"
      break
    fi
  done
fi

if [ -n "${JAVA_HOME:-}" ]; then
  export PATH="${JAVA_HOME}/bin:${PATH}"
fi
export PATH="${ANDROID_HOME}/platform-tools:${HOME}/.nsh/bin:${HOME}/.local/bin:${PATH}"

NSH_BIN="$(command -v nsh || true)"
if [ -z "$NSH_BIN" ]; then
  echo "error: nsh CLI not found (install v0.8.1 via: curl -fsSL https://nsh.dev/install.sh | NSH_VERSION=v0.8.1 sh)" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
echo "Building UnTread Android APK (abi=${ABI}) via ${NSH_BIN}..."
(
  cd "$APP_DIR"
  "$NSH_BIN" package --target android --abi "$ABI" --out "$OUT_DIR"
)

APK_PATH="${OUT_DIR}/UnTread.apk"
if [ ! -f "$APK_PATH" ]; then
  APK_PATH="$(find "$OUT_DIR" -maxdepth 1 -name '*.apk' | head -n 1 || true)"
fi
if [ -z "$APK_PATH" ] || [ ! -f "$APK_PATH" ]; then
  echo "error: no APK produced under ${OUT_DIR}" >&2
  exit 1
fi

BUILD_TOOLS="$(ls -d "${ANDROID_HOME}/build-tools/"* 2>/dev/null | sort -V | tail -n 1 || true)"
if [ -n "$BUILD_TOOLS" ] && [ -x "${BUILD_TOOLS}/apksigner" ]; then
  echo "Verifying APK signature..."
  "${BUILD_TOOLS}/apksigner" verify --verbose "$APK_PATH" | head -n 8
fi

ls -lh "$APK_PATH"

if [ "$INSTALL" -eq 1 ]; then
  ADB_BIN="$(command -v adb || true)"
  if [ -z "$ADB_BIN" ]; then
    echo "error: adb not found on PATH" >&2
    exit 1
  fi
  ADB_ARGS=()
  if [ -n "$SERIAL" ]; then
    ADB_ARGS+=(-s "$SERIAL")
  fi
  if [ -n "$REVERSE_PORT" ]; then
    echo "Forwarding device localhost:${REVERSE_PORT} -> host localhost:${REVERSE_PORT}..."
    "$ADB_BIN" "${ADB_ARGS[@]}" reverse "tcp:${REVERSE_PORT}" "tcp:${REVERSE_PORT}"
  fi
  echo "Installing ${APK_PATH} via adb..."
  "$ADB_BIN" "${ADB_ARGS[@]}" install -r "$APK_PATH"
  echo "Launching com.untread.app..."
  "$ADB_BIN" "${ADB_ARGS[@]}" shell monkey -p com.untread.app -c android.intent.category.LAUNCHER 1 >/dev/null
  echo "Done."
fi
