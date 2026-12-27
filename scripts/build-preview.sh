#!/usr/bin/env bash
# Parallel-install preview only. Never signs the legacy upgrade.
set -euo pipefail
umask 077
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root/native"
app=crates/apkforge-android
sign="${APKFORGE_PREVIEW_SIGNING:-$HOME/.config/apkforge/preview-signing}"
tools="${ANDROID_BUILD_TOOLS:?Specify Android build-tools directory}"
sdk="${ANDROID_JAR:?Specify android-35/android.jar}"
bin="${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384 --remap-path-prefix=$HOME=/build"
version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$app/Cargo.toml")"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
test -s "$sign/store.pass"
test -s "$sign/preview.p12"
stage=$(mktemp -d)
trap 'find "$stage" -depth -delete' EXIT
cargo build -j3 --profile preview --locked --target aarch64-linux-android --lib -p apkforge-android --features native-html-build,qwen-agent
python3 - "$app/AndroidManifest.xml" "$stage/AndroidManifest.xml" "$version" <<'PY'
import sys
import xml.etree.ElementTree as ET
ns='http://schemas.android.com/apk/res/android'
ET.register_namespace("android",ns)
a='{'+ns+'}'
manifest=ET.parse(sys.argv[1])
m=manifest.getroot()
if m.get("package") != "org.apkforge.mobile":
    raise SystemExit("unexpected source manifest")
m.set("package","org.apkforge.mobile.preview")
m.set(a+"versionName",sys.argv[3])
app=m.find("application")
app.set(a+"icon","@drawable/icon")
for node in (app,app.find("activity")):
    node.set(a+"label","APKForge")
manifest.write(sys.argv[2],encoding='utf-8',xml_declaration=True)
PY
python3 "$root/scripts/prepare-tools.py" "$stage"
"$tools/aapt2" compile "$app/res/drawable/icon.xml" -o "$stage"
"$tools/aapt2" link -I "$sdk" --manifest "$stage/AndroidManifest.xml" -A "$app/release-assets" -A "$stage/tool-assets" -o "$stage/unsigned.apk" "$stage/drawable_icon.xml.flat"
mkdir -p "$stage/lib/arm64-v8a" "$root/dist"
cp "$app"/runtime-libs/arm64-v8a/*.so "$stage/lib/arm64-v8a/"
python3 "$root/scripts/codex-android.py" "$stage"
python3 "$root/scripts/android-libnames.py" "$stage/lib/arm64-v8a"
cp "${CARGO_TARGET_DIR:-target}/aarch64-linux-android/preview/libapkforge_android.so" "$stage/lib/arm64-v8a/"
cd "$stage"
# These are staging copies. Drop them as soon as they are in the ZIP.
zip -q -m -6 unsigned.apk lib/arm64-v8a/*.so
"$tools/zipalign" -f 4 unsigned.apk aligned.apk
for file in libapkforge_android libcodex libquickjs librustc libLLVM liblld libnode libafiuc libafidata libafi18n libasqlite libcares; do
    unzip -Z1 aligned.apk "lib/arm64-v8a/$file.so" >/dev/null
done
unzip -Z1 aligned.apk assets/rust-arm64.tar.gz >/dev/null
unzip -Z1 aligned.apk assets/qwen-code.tar.gz >/dev/null
"$tools/aapt" dump badging aligned.apk >badging
grep -F "package: name='org.apkforge.mobile.preview' " badging
grep -F "versionName='$version'" badging
grep -F "native-code: 'arm64-v8a'" badging
"$tools/apksigner" sign --ks "$sign/preview.p12" --ks-key-alias apkforge-preview --ks-pass "file:$sign/store.pass" --v4-signing-enabled false --out signed.apk aligned.apk
"$tools/apksigner" verify --verbose --print-certs signed.apk >signature
grep -F "Signer #1 certificate SHA-256 digest: $(cat "$root/docs/preview-cert.sha256")" signature
out="$root/dist/APKForge-$version-arm64-v8a.apk"
python3 "$root/scripts/verify-release.py" signed.apk
mv signed.apk "$out"
sha256sum "$out"
