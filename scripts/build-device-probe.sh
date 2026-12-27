#!/usr/bin/env bash
# ARM64 emulator/test-device fixture. Never sign with the APKForge release key.
set -euo pipefail
umask 077
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root/native"
app=crates/apkforge-android
tools="${ANDROID_BUILD_TOOLS:?Specify Android build-tools directory}"
sdk="${ANDROID_JAR:?Specify android-35/android.jar}"
bin="${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384 --remap-path-prefix=$HOME=/build"
# Online QA explicitly exercises the same InstallPlan as the Linux tab.
# The offline fixture never downloads data or shares a rootfs with this mode.
if [[ $# == 1 && $1 == --codex-local ]]; then
    mode=codex
elif [[ $# == 1 && $1 == --download-debian ]]; then
    mode=download
elif [[ $# == 0 ]]; then
    mode=import
    archive="$(realpath "${APKFORGE_TEST_DEBIAN:?Specify the pinned legacy Debian ARM64 base archive}")"
    echo "ea47ac738292fa96cfad2a7a8cafc254a213747a92acacb23a12266edc9fd620  $archive" | sha256sum -c -
else
    echo 'Usage: build-device-probe.sh [--download-debian|--codex-local]' >&2
    exit 2
fi
stage=$(mktemp -d)
trap 'find "$stage" -depth -delete' EXIT
sign="${APKFORGE_PROBE_SIGNING:-$HOME/.config/apkforge/device-probe}"
mkdir -p "$sign" "$stage/assets" "$stage/lib/arm64-v8a" "$root/dist"
if [[ ! -e "$sign/probe.p12" && ! -e "$sign/probe.pass" ]]; then
    openssl rand -hex 24 > "$sign/probe.pass"
    keytool -genkeypair -storetype PKCS12 -keystore "$sign/probe.p12" -storepass:file "$sign/probe.pass" \
        -keyalg RSA -keysize 2048 -alias device-probe -dname "CN=APKForge Local QA" -validity 3650
fi
cargo build -j2 --profile preview --locked --target aarch64-linux-android --lib -p apkforge-android --features native-html-build,qwen-agent,device-probe
sed -e 's/package="org.apkforge.mobile"/package="org.apkforge.mobile.verify"/' -e 's/android:label="APKForge AI"/android:label="APKForge QA"/g' "$app/AndroidManifest.xml" > "$stage/AndroidManifest.xml"
if [[ $mode == codex ]]; then
    echo 'Use an in-process loopback provider with a fixed response' > "$stage/assets/qa-codex-local"
    python3 "$root/scripts/codex-android.py" "$stage"
    out="$root/dist/device-probe-codex.apk"
elif [[ $mode == download ]]; then
    echo 'Run the Debian installer on the QA device' > "$stage/assets/qa-download-debian"
    out="$root/dist/device-probe-download.apk"
else
    cp "$archive" "$stage/assets/qa-debian.gz"
    out="$root/dist/device-probe.apk"
fi
"$tools/aapt2" link -I "$sdk" --manifest "$stage/AndroidManifest.xml" -A "$stage/assets" -o "$stage/unsigned.apk"
cp "$app"/runtime-libs/arm64-v8a/*.so "$stage/lib/arm64-v8a/"
# Preserve the same SONAMEs and RUNPATHs as in the published APK.
lib_options=()
if [[ $mode != codex ]]; then lib_options+=(--proot-only); fi
python3 "$root/scripts/android-libnames.py" "$stage/lib/arm64-v8a" "${lib_options[@]}"
cp "${CARGO_TARGET_DIR:-target}/aarch64-linux-android/preview/libapkforge_android.so" "$stage/lib/arm64-v8a/"
cd "$stage"
zip -q -1 unsigned.apk lib/arm64-v8a/*.so
"$tools/zipalign" -f 4 unsigned.apk aligned.apk
"$tools/aapt" dump badging aligned.apk >badging
grep -F "package: name='org.apkforge.mobile.verify' " badging
grep -F "targetSdkVersion:'35'" badging
"$tools/apksigner" sign --ks "$sign/probe.p12" --ks-key-alias device-probe --ks-pass "file:$sign/probe.pass" --v4-signing-enabled false --out "$out" aligned.apk
"$tools/apksigner" verify "$out"
