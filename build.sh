#!/usr/bin/env bash
# Reproducible build of the installable KernelSU/OriginSU module ZIP.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")" && pwd)
cd "$ROOT"

VERSION=$(sed -n 's/^version=//p' module/module.prop)
NDK=${NDK:-$HOME/android-sdk/ndk/28.2.13676358}
ANDROID_JAR=${ANDROID_JAR:-$HOME/android-sdk/platforms/android-36/android.jar}
D8=${D8:-$HOME/android-sdk/build-tools/36.0.0/d8}
CARGO=${CARGO:-$HOME/.cargo/bin/cargo}
TARGET=aarch64-linux-android
CLANG="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android35-clang"

# Rust build scripts need a host C compiler even when cross-compiling.
if ! command -v cc >/dev/null 2>&1; then
  for d in /nix/store/*-gcc-wrapper-*/bin; do
    [ -x "$d/cc" ] && export PATH="$d:$PATH" && break
  done
fi

[ -x "$CLANG" ] || { echo "clang не найден: $CLANG (укажите NDK)"; exit 1; }
[ -f "$ANDROID_JAR" ] || { echo "android.jar не найден: $ANDROID_JAR"; exit 1; }
[ -x "$D8" ] || { echo "d8 не найден: $D8"; exit 1; }

JAVAC=${JAVAC:-$(command -v javac || true)}
if [ -z "$JAVAC" ]; then
  # d8 требует Java 11+, поэтому openjdk-8 не подходит
  for j in /nix/store/*openjdk-*/bin/javac; do
    case "$j" in *openjdk-8*) continue;; esac
    [ -x "$j" ] && JAVAC=$j && break
  done
fi
[ -n "$JAVAC" ] && [ -x "$JAVAC" ] || { echo "javac не найден (JAVA_HOME/JAVAC)"; exit 1; }
export PATH="$(dirname "$JAVAC"):$PATH"

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CLANG"
export CC_aarch64_linux_android="$CLANG"
export AR_aarch64_linux_android="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar"

echo "==> Rust"
"$CARGO" build --release --target "$TARGET"

echo "==> icons.dex"
rm -rf build/classes build/dex
mkdir -p build/classes build/dex
"$JAVAC" -source 8 -target 8 -bootclasspath "$ANDROID_JAR" -d build/classes \
  tools/icon/src/wpk/IconDump.java 2>/dev/null
"$D8" --lib "$ANDROID_JAR" --min-api 29 --output build/dex build/classes/wpk/IconDump.class

echo "==> staging"
rm -rf build/stage
mkdir -p build/stage/bin build/stage/webroot
cp module/module.prop module/README.md module/*.sh build/stage/
cp -r module/webroot/. build/stage/webroot/
cp "target/$TARGET/release/wpctl" build/stage/bin/wpctl
cp build/dex/classes.dex build/stage/bin/icons.dex
chmod 0755 build/stage/bin/wpctl

echo "==> packaging"
mkdir -p dist
OUT="dist/wpctl-$VERSION.zip"
python3 tools/zip.py build/stage "$OUT"
sha256sum "$OUT"
VERSION="$VERSION" python3 - <<'PY'
import os, zipfile
z = zipfile.ZipFile('dist/wpctl-%s.zip' % os.environ['VERSION'])
print('\n'.join(z.namelist()))
PY
