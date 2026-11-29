#!/bin/bash
# Build the RabbitHole APK (arm64-v8a) from the workspace root:
#
#   app-android/build-apk.sh [OUTPUT.apk]
#
# Needs: the aarch64-linux-android Rust target, an Android NDK (r27+),
# Android build-tools (aapt2, zipalign, apksigner), a platform android.jar
# and a Java runtime for apksigner. Configure with:
#
#   ANDROID_NDK_HOME  NDK root
#   ANDROID_JAR       platforms/android-NN/android.jar
#   BUILD_TOOLS       build-tools/NN.N.N directory
#   KEYSTORE          signing keystore (created as a debug key if missing;
#                     keep it outside the repository)
#   KS_PASS           keystore password (default: android, debug only)
#   CARGO_PROFILE     cargo profile (default: release)
#   CARGO             cargo command (default: cargo; may carry a wrapper
#                     such as a lock, split on spaces)
#
# CC/AR/linker variables for the target are derived from the NDK unless
# already set.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
HERE="$ROOT/app-android"
TARGET=aarch64-linux-android
API=26
TARGET_SDK=34
PROFILE=${CARGO_PROFILE:-release}
: "${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME}"
: "${ANDROID_JAR:?set ANDROID_JAR}"
: "${BUILD_TOOLS:?set BUILD_TOOLS}"
: "${KEYSTORE:?set KEYSTORE (outside the repository)}"
KS_PASS=${KS_PASS:-android}

case "$(uname -s)" in
    Darwin) HOST=darwin-x86_64 ;;
    Linux) HOST=linux-x86_64 ;;
    *) echo "unsupported host" >&2; exit 1 ;;
esac
TC="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$HOST/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=${CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER:-$TC/$TARGET$API-clang}
export CC_aarch64_linux_android=${CC_aarch64_linux_android:-$TC/$TARGET$API-clang}
export CXX_aarch64_linux_android=${CXX_aarch64_linux_android:-$TC/$TARGET$API-clang++}
export AR_aarch64_linux_android=${AR_aarch64_linux_android:-$TC/llvm-ar}
export RANLIB_aarch64_linux_android=${RANLIB_aarch64_linux_android:-$TC/llvm-ranlib}

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
IFS=. read -r MAJ MIN PAT <<<"$VERSION"
VERSION_CODE=$((MAJ * 1000000 + MIN * 1000 + PAT))
OUT=${1:-"$ROOT/rabbithole-android-$VERSION.apk"}

cd "$ROOT"
${CARGO:-cargo} build -p rabbithole-android --target $TARGET --profile "$PROFILE"
TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
SO="$TARGET_DIR/$TARGET/$PROFILE/librabbithole.so"
[ -f "$SO" ] || { echo "missing $SO" >&2; exit 1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
"$BUILD_TOOLS/aapt2" compile --dir "$HERE/android/res" -o "$WORK/res.zip"
"$BUILD_TOOLS/aapt2" link -o "$WORK/base.apk" -I "$ANDROID_JAR" \
    --manifest "$HERE/android/AndroidManifest.xml" \
    --min-sdk-version $API --target-sdk-version $TARGET_SDK \
    --version-code $VERSION_CODE --version-name "$VERSION" \
    "$WORK/res.zip"
mkdir -p "$WORK/apk/lib/arm64-v8a"
cp "$SO" "$WORK/apk/lib/arm64-v8a/librabbithole.so"
(cd "$WORK/apk" && zip -q -r "$WORK/base.apk" lib)
# 16 KiB alignment for uncompressed shared libraries (Android 15+ devices).
"$BUILD_TOOLS/zipalign" -f -P 16 4 "$WORK/base.apk" "$WORK/aligned.apk"

if [ ! -f "$KEYSTORE" ]; then
    mkdir -p "$(dirname "$KEYSTORE")"
    keytool -genkeypair -keystore "$KEYSTORE" -storepass "$KS_PASS" -keypass "$KS_PASS" \
        -alias rabbithole -keyalg RSA -keysize 3072 -validity 10000 \
        -dname "CN=RabbitHole debug" >/dev/null
fi
"$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass "pass:$KS_PASS" --ks-key-alias rabbithole \
    --out "$OUT" "$WORK/aligned.apk"
"$BUILD_TOOLS/apksigner" verify "$OUT"
rm -f "$OUT.idsig"
echo "APK: $OUT"
shasum -a 256 "$OUT" 2>/dev/null || sha256sum "$OUT"
