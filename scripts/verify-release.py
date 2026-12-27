"""Verify the signed public APK, including its actual packaged ARM64 dependencies."""
import argparse
import hashlib
from pathlib import Path
import os
import re
import shutil
import struct
import subprocess
import tempfile
import tomllib
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / 'native/crates/apkforge-android'
PACKAGE = 'org.apkforge.mobile.preview'
ABI = 'arm64-v8a'
ANDROID = '{http://schemas.android.com/apk/res/android}'
SYSTEM = {
    'libc.so', 'libdl.so', 'libm.so', 'liblog.so', 'libandroid.so', 'libz.so',
    'libGLESv2.so', 'libEGL.so', 'libGLESv3.so', 'libjnigraphics.so',
}
TOOLS = {
    'libapkforge_android.so', 'libcodex.so', 'libquickjs.so', 'librustc.so',
    'libnode.so', 'liblld.so', 'libLLVM.so', 'libapkproot.so', 'libapkprootloader.so',
}
ASSETS = {'assets/rust-arm64.tar.gz', 'assets/qwen-code.tar.gz'}
PAGE = 16 * 1024


def check(ok, error):
    if not ok:
        raise ValueError(error)


def run(*cmd):
    return subprocess.check_output(cmd, text=True, env={**os.environ, 'LC_ALL': 'C'})


def verify_elf(elf, name, libs):
    check('ELF64' in elf and 'AArch64' in elf, f'Wrong architecture in {name}')
    loads = [line.split() for line in elf.splitlines() if line.strip().startswith('LOAD ')]
    check(loads, f'No ELF load segments in {name}')
    for load in loads:
        check(int(load[-1], 0) >= PAGE and (int(load[1], 0) - int(load[2], 0)) % PAGE == 0,
              f'Incompatible 16 KiB alignment in {name}')
    check('/data/data/com.termux' not in elf, f'Unrelocated library in {name}')
    needed = set(re.findall(r'\(NEEDED\).*?\[(.*?)\]', elf))
    missing = needed - libs - SYSTEM
    check(not missing, f'Missing dependencies for {name}: {sorted(missing)}')


def verify_zip_alignment(archive, member):
    info = archive.getinfo(member)
    if info.compress_type == zipfile.ZIP_DEFLATED:
        # The package manager extracts compressed libraries before loading.
        return
    check(info.compress_type == zipfile.ZIP_STORED, f'Unknown compression for {member}')
    # SDK 34 zipalign lacks -P 16. Read the local header, whose extra field
    # can differ from the central directory after zipalign inserts padding.
    archive.fp.seek(info.header_offset)
    signature, name_size, extra_size = struct.unpack('<4s22xHH', archive.fp.read(30))
    check(signature == b'PK\x03\x04', f'Invalid ZIP member {member}')
    start = info.header_offset + 30 + name_size + extra_size
    check(start % PAGE == 0, f'Unaligned stored library {member}')


def verify_library(archive, member, libs):
    name = Path(member).name
    check(re.fullmatch(r'lib[^/]+\.so', name) and member == f'lib/{ABI}/{name}',
          f'Unexpected ABI or library path in {member}')
    verify_zip_alignment(archive, member)
    # Inspect the packaged copy, after SONAME/RUNPATH processing and ZIP compression.
    with tempfile.NamedTemporaryFile() as tmp, archive.open(member) as src:
        shutil.copyfileobj(src, tmp, 1024 * 1024)
        tmp.flush()
        elf = run('readelf', '-W', '-h', '-l', '-d', tmp.name)
    verify_elf(elf, name, libs)


def verify_signer(signing, expected):
    certs = re.findall(r'^Signer #\d+ certificate SHA-256 digest: (\w+)$', signing, re.M)
    check(certs == [expected], 'Unexpected signing certificate')
    for version in (2, 3):
        check(re.search(rf'^Verified using v{version} scheme .*: true$', signing, re.M),
              f'Missing APK v{version} signature')


def verify_entries(entries):
    check(len(entries) == len(set(entries)), 'Duplicate archive entries')
    check(ASSETS.issubset(entries), 'Missing compiler or Qwen assets')
    for item in entries:
        check(not item.startswith('/') and '..' not in Path(item).parts, 'Invalid APK path')
        check(not item.startswith('assets/qa-'), 'Unexpected QA asset in public APK')
        check(not re.match(r'^classes\d*\.dex$', item), 'Unexpected host DEX')
        check(not item.lower().endswith(('.pk8', '.p12', '.jks', '.keystore', '.pass')),
              'Signing material in APK')


PROOT = {'libapkproot.so', 'libapkprootloader.so', 'libandroid-shmem.so', 'libtalloc.so'}
CODEX = {'libcodex.so', 'libssl4.so', 'libcrypto4.so'}


def compare_probe(public, probe):
    """Compare final, relocated tools. The QA entry point itself is different."""
    entries = probe.namelist()
    check(len(set(entries)) == len(entries), 'Duplicate probe entries')
    modes = [n for n in entries if n.startswith('assets/qa-')]
    check(len(modes) == 1 and modes[0] in {
        'assets/qa-download-debian', 'assets/qa-debian.gz', 'assets/qa-codex-local'
    }, 'Unknown or conflicting QA modes')
    libs = PROOT | CODEX if modes[0] == 'assets/qa-codex-local' else PROOT
    members = {f'lib/{ABI}/{name}' for name in libs}
    check({n for n in entries if n.endswith('.so')} ==
          members | {f'lib/{ABI}/libapkforge_android.so'}, 'Unexpected probe libraries')
    for name in sorted(members):
        check(public.getinfo(name).file_size == probe.getinfo(name).file_size,
              f'Probe size differs for {name}')
        with public.open(name) as left, probe.open(name) as right:
            check(hashlib.file_digest(left, 'sha256').digest() ==
                  hashlib.file_digest(right, 'sha256').digest(), f'Probe differs for {name}')


def verify(apk, probes=()):
    tools = Path(os.environ['ANDROID_BUILD_TOOLS'])
    expected = (ROOT / 'docs/preview-cert.sha256').read_text().strip()
    version = tomllib.loads((APP / 'Cargo.toml').read_text())['package']['version']
    code = ET.parse(APP / 'AndroidManifest.xml').getroot().get(ANDROID + 'versionCode')
    signing = run(tools / 'apksigner', 'verify', '--verbose', '--print-certs', apk)
    verify_signer(signing, expected)
    info = run(tools / 'aapt', 'dump', 'badging', apk)
    check(f"package: name='{PACKAGE}' versionCode='{code}' versionName='{version}'" in info,
          'Package, build number or version mismatch')
    check(f"native-code: '{ABI}'" in info, 'Missing ARM64 native code')
    check("launchable-activity: name='android.app.NativeActivity'" in info, 'Wrong activity')
    check("application-label:'APKForge'" in info, 'Wrong label')
    check('application-debuggable' not in info, 'Debug build')
    for setting in ("sdkVersion:'26'", "targetSdkVersion:'35'"):
        check(setting in info, f'Unexpected SDK, expected {setting}')
    tree = run(tools / 'aapt', 'dump', 'xmltree', apk, 'AndroidManifest.xml')
    for attr, value in [('hasCode', '0'), ('allowBackup', '0'), ('extractNativeLibs', 'ffffffff')]:
        check(re.search(rf'android:{attr}\(.*?\)=\(type 0x12\)0x{value}$', tree, re.M),
              f'Unexpected {attr} in merged manifest')
    run(tools / 'zipalign', '-c', '4', apk)
    with zipfile.ZipFile(apk) as archive:
        entries = archive.namelist()
        verify_entries(entries)
        members = [item for item in entries if item.startswith('lib/') and not item.endswith('/')]
        libs = {Path(item).name for item in members}
        check(TOOLS.issubset(libs), f'Missing tools: {sorted(TOOLS - libs)}')
        errors = []
        for member in members:
            try:
                verify_library(archive, member, libs)
            except ValueError as error:
                errors.append(str(error))
        check(not errors, '\n'.join(errors))
        check(archive.testzip() is None, 'Invalid ZIP CRC')
    print(f'Verified {PACKAGE} {version} ({code}), {len(members)} ARM64 ELF files, 16 KiB alignment')
    print('Certificate SHA-256', expected)
    for path in probes:
        signing = run(tools / 'apksigner', 'verify', '--verbose', '--print-certs', path)
        certs = re.findall(r'^Signer #\d+ certificate SHA-256 digest: (\w+)$', signing, re.M)
        check(len(certs) == 1 and expected not in certs, 'Probe must have a separate signing key')
        verify_signer(signing, certs[0])
        info = run(tools / 'aapt', 'dump', 'badging', path)
        check(f"package: name='org.apkforge.mobile.verify' versionCode='{code}'" in info
              and "targetSdkVersion:'35'" in info, 'Unexpected probe identity or target SDK')
        with zipfile.ZipFile(apk) as public, zipfile.ZipFile(path) as probe:
            compare_probe(public, probe)
        print(f'Isolated probe {path.name} matches the public native tools')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--probe', type=Path, action='append', default=[],
                        help='Also compare tools and signing isolation in this device probe')
    args = parser.parse_args()
    verify(args.apk, args.probe)
