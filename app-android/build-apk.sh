#!/bin/bash
# Build the RabbitHole APK (arm64-v8a) from the workspace root:
#
#   app-android/build-apk.sh [OUTPUT.apk]
#
# Needs: the aarch64-linux-android Rust target, an Android NDK (r27+),
# Android build-tools (aapt2, zipalign, apksigner), a platform android.jar
# and a Java runtime for apksigner. The activity class
# (app-android/java) is compiled with javac and dexed with d8, so
# JAVA_HOME must be a full JDK (javac), not just a JRE. Configure with:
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
#   RABBITHOLE_GIT_REV  revision shown in crash reports (default: the
#                     short HEAD hash when git can tell)
#
# The build keeps frame pointers (crash reports walk them) and symbols:
# the library is stripped only inside the APK, and the unstripped copy is
# written next to it as <apk name>-symbols.so for symbolizing report
# offsets (llvm-symbolizer / addr2line).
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
JAVAC=javac
[ -n "${JAVA_HOME:-}" ] && JAVAC="$JAVA_HOME/bin/javac"
command -v "$JAVAC" >/dev/null || { echo "javac not found: set JAVA_HOME to a JDK" >&2; exit 1; }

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
# Test builds (RH_APK_TEST=1): the next release's versionCode, so the
# installer offers an update over the current release and the next release
# still installs over the test build, and a versionName naming the revision.
APK_VERSION_NAME=$VERSION
if [ "${RH_APK_TEST:-}" = 1 ]; then
    VERSION_CODE=$((VERSION_CODE + 1))
    APK_VERSION_NAME="$VERSION-test.${RABBITHOLE_GIT_REV:-$(git -C "$ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo unknown)}"
fi
OUT=${1:-"$ROOT/rabbithole-android-$VERSION.apk"}

cd "$ROOT"
if [ -z "${RABBITHOLE_GIT_REV:-}" ]; then
    REV=$(git -C "$ROOT" rev-parse --short=8 HEAD 2>/dev/null || true)
    [ -n "$REV" ] && export RABBITHOLE_GIT_REV=$REV
fi
# Frame pointers for the Android target only (append to what is set; a
# plain RUSTFLAGS takes precedence over the per-target variable in cargo).
if [ -n "${RUSTFLAGS:-}" ]; then
    export RUSTFLAGS="$RUSTFLAGS -C force-frame-pointers=yes"
else
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS:-} -C force-frame-pointers=yes"
fi
PROFILE_ENV=$(echo "$PROFILE" | tr 'a-z-' 'A-Z_')
export "CARGO_PROFILE_${PROFILE_ENV}_STRIP=false"
${CARGO:-cargo} build -p rabbithole-android --target $TARGET --profile "$PROFILE"
TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
SO="$TARGET_DIR/$TARGET/$PROFILE/librabbithole.so"
[ -f "$SO" ] || { echo "missing $SO" >&2; exit 1; }
# Each std::thread_local! takes one of the process's 128 pthread keys on
# Android (shared with the system libraries); running out aborts. The
# engine's variables share one key (rabbithole-tls); what remains is std
# and dependencies.
TLS_KEYS=$("$TC/llvm-nm" "$SO" | grep -c '__RUST_STD_INTERNAL_VAL' || true)
echo "std thread_local! keys: $TLS_KEYS"
[ "$TLS_KEYS" -le 40 ] || { echo "too many std thread_local! variables ($TLS_KEYS > 40): use rabbithole_tls::thread_local!" >&2; exit 1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
"$BUILD_TOOLS/aapt2" compile --dir "$HERE/android/res" -o "$WORK/res.zip"
"$BUILD_TOOLS/aapt2" link -o "$WORK/base.apk" -I "$ANDROID_JAR" \
    --manifest "$HERE/android/AndroidManifest.xml" \
    --min-sdk-version $API --target-sdk-version $TARGET_SDK \
    --version-code $VERSION_CODE --version-name "$APK_VERSION_NAME" \
    "$WORK/res.zip"
# The activity class: javac, then d8 into classes.dex.
mkdir -p "$WORK/classes" "$WORK/dex"
"$JAVAC" --release 8 -Xlint:-options -classpath "$ANDROID_JAR" -d "$WORK/classes" \
    $(find "$HERE/java" -name '*.java')
"$BUILD_TOOLS/d8" --min-api $API --lib "$ANDROID_JAR" --output "$WORK/dex" \
    $(find "$WORK/classes" -name '*.class')
cp "$WORK/dex/classes.dex" "$WORK/apk-classes.dex"
mkdir -p "$WORK/apk/lib/arm64-v8a"
cp "$SO" "$WORK/apk/lib/arm64-v8a/librabbithole.so"
SYMBOLS="${OUT%.apk}-symbols.so"
cp "$SO" "$SYMBOLS"
"$TC/llvm-strip" "$WORK/apk/lib/arm64-v8a/librabbithole.so"
cp "$WORK/apk-classes.dex" "$WORK/apk/classes.dex"
license_files=(
    LICENSE
    NOTICE
    THIRD_PARTY_NOTICES
    assets/fonts/LICENSE-DejaVu.txt
    crates/js/data/locale-info-unicode.LICENSE
    tools/unicode/LICENSE-UNICODE.txt
    vendor/sctp-proto/LICENSE-APACHE
    vendor/sctp-proto/LICENSE-MIT
)
mkdir -p "$WORK/apk/assets/licenses"
for path in "${license_files[@]}"; do
    cp "$ROOT/$path" "$WORK/apk/assets/licenses/${path##*/}"
done
(cd "$WORK/apk" && zip -q -r "$WORK/base.apk" lib classes.dex assets/licenses)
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
for path in "${license_files[@]}"; do
    if ! unzip -p "$OUT" "assets/licenses/${path##*/}" | cmp -s "$ROOT/$path" -; then
        echo "APK license file missing or changed: $path" >&2
        exit 1
    fi
done
rm -f "$OUT.idsig"
echo "APK: $OUT"
echo "Symbols: $SYMBOLS"
shasum -a 256 "$OUT" 2>/dev/null || sha256sum "$OUT"
