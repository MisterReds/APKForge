#!/usr/bin/env python3
"""Stage Android-native rustc/LLD/QuickJS with the matching Rust sysroot.

Only signed APK native libraries are executed. The data archive contains rlibs,
metadata and NDK link inputs. No host compiler or private key enters the APK.
"""
from pathlib import Path
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
PACKAGES = json.loads((HERE / 'toolchain-packages.json').read_text())
XML = 'libxml2-2.15.4'
XML_SHA = '98087fd181d9070724f3fbc65c7377db03038eb92bd882374daff44940138821'
NDK = Path(os.environ['ANDROID_NDK_HOME'])
LLVM = NDK / 'toolchains/llvm/prebuilt/linux-x86_64'
CACHE = Path(os.environ.get('APKFORGE_DEB_CACHE', Path.home() / '.cache/apkforge-android'))
TRIPLE = 'aarch64-linux-android'
DRIVER = 'librustc_driver-7c55a7ac12f3acc9.so'
QWEN = 'qwen-code-0.32.0.tgz'
QWEN_SHA = '107a4948cccc40fc54d8ff3b1033cafe7e30e14aaf329cf460c87548d858f70f'
NODE = {
    'bin/node': 'libnode.so',
    'lib/libcares.so': 'libcares.so',
    'lib/libsqlite3.so.3.55.0': 'libasqlite.so',
    'lib/libicudata.so.79.1': 'libafidata.so',
    'lib/libicui18n.so.79.1': 'libafi18n.so',
    'lib/libicuuc.so.79.1': 'libafiuc.so',
}
EXECUTABLES = {
    **NODE,
    'bin/rustc': 'librustc.so',
    'lib/rustlib/' + TRIPLE + '/lib/' + DRIVER: DRIVER,
    'bin/lld': 'liblld.so',
    'lib/libLLVM.so': 'libLLVM.so',
    'lib/libffi.so': 'libffi.so',
    'lib/libc++_shared.so': 'libc++_shared.so',
    'lib/libandroid-execinfo.so': 'libandroid-execinfo.so',
    'lib/libz.so.1.4': 'libz1.so',
    'lib/libzstd.so.1.6.0': 'libzstd1.so',
    'bin/qjs': 'libquickjs.so',
    'lib/libqjs.so': 'libqjs.so',
}


def checksum(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def fetch(url, expected):
    path = CACHE / url.rsplit('/', 1)[-1]
    if not path.is_file() or checksum(path) != expected:
        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=CACHE, delete=False) as f:
            part = Path(f.name)
        try:
            subprocess.run(['curl', '-qfsSL', '--retry', '2', '--proto', '=https',
                            '--max-time', '1200', url, '-o', part], check=True)
            if checksum(part) != expected:
                raise RuntimeError('Unexpected SHA-256: ' + path.name)
            os.replace(part, path)
        finally:
            part.unlink(missing_ok=True)
    return path


def stage_packages(prefix):
    # SHA-256 values pinned to the signed 2026-12-26 Termux stable index
    # (CC72CF8BA7DBFA0182877D045A897D96E57CF20C).
    for pkg, meta in PACKAGES.items():
        deb = fetch('https://packages.termux.dev/apt/termux-main/' + meta['file'], meta['sha256'])
        with subprocess.Popen(['dpkg-deb', '--fsys-tarfile', deb], stdout=subprocess.PIPE) as proc:
            with tarfile.open(fileobj=proc.stdout, mode='r|') as archive:
                for item in archive:
                    if not item.isfile():
                        continue
                    name = item.name.removeprefix('./data/data/com.termux/files/usr/')
                    if '..' in Path(name).parts or name.startswith('/'):
                        raise RuntimeError('Invalid Termux archive path')
                    if name in EXECUTABLES or (name.startswith('share/doc/') and '/examples/' not in name) or (
                        name.startswith('lib/rustlib/' + TRIPLE + '/lib/')
                        and name.endswith(('.rmeta', '.rlib'))
                    ):
                        dst = prefix / name
                        dst.parent.mkdir(parents=True, exist_ok=True)
                        with dst.open('wb') as output:
                            shutil.copyfileobj(archive.extractfile(item), output)
            # Consume any padding after the end-of-archive marker.
            while proc.stdout.read(65536):
                pass
            if proc.wait() != 0:
                raise RuntimeError('dpkg-deb failed: ' + pkg)


def build_xml(tmp):
    # LLVM uses libxml2. Build a small NDK version without shell helpers,
    # network, external compressors or an external character set converter.
    src = fetch(f'https://download.gnome.org/sources/libxml2/2.15/{XML}.tar.xz', XML_SHA)
    with tarfile.open(src) as archive:
        archive.extractall(tmp, filter='data')
    env = os.environ.copy()
    env.update(
        CC=str(LLVM / 'bin/aarch64-linux-android26-clang'),
        AR=str(LLVM / 'bin/llvm-ar'), RANLIB=str(LLVM / 'bin/llvm-ranlib'),
        STRIP=str(LLVM / 'bin/llvm-strip'), CFLAGS='-Os -fPIC',
        LDFLAGS='-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384 -Wl,--build-id=sha1',
    )
    subprocess.run(['./configure', '--quiet', '--host=aarch64-linux-android', '--disable-static',
                    '--without-iconv', '--without-python', '--without-zlib',
                    '--without-http', '--without-modules', '--without-icu'], cwd=tmp / XML, env=env, check=True)
    subprocess.run(['make', '-s', 'LIBTOOLFLAGS=--silent', '-j2', 'libxml2.la'], cwd=tmp / XML, env=env, check=True)
    return tmp / XML / '.libs/libxml2.so'


def relocate(path):
    # Use shorter Android native-library names without moving any ELF segment.
    lines = subprocess.check_output(['readelf', '-SW', path], text=True).splitlines()
    entry = next(s for s in lines if ' .dynstr ' in s)
    offset, size = (int(n, 16) for n in entry.split('STRTAB')[1].split()[1:3])
    with path.open('r+b') as f:
        f.seek(offset)
        table = f.read(size)
        paths = rb'/data/data/com\.termux/files/usr/lib(?::/data/data/com\.termux/files/usr/lib)*\x00'
        table = re.sub(paths, lambda m: b'$ORIGIN'.ljust(len(m[0]), b'\x00'), table)
        for old, new in [(b'libcrypto.so.4', b'libcrypto4.so'),
                         (b'libssl.so.4', b'libssl4.so'), (b'libsqlite3.so', b'libasqlite.so'),
                         (b'libicudata.so.79', b'libafidata.so'), (b'libicui18n.so.79', b'libafi18n.so'),
                         (b'libicuuc.so.79', b'libafiuc.so'), (b'libz.so.1', b'libz1.so'), (b'libzstd.so.1', b'libzstd1.so'),
                         (b'libxml2.so.16', b'libaxml.so'), (b'libxml2.so', b'libaxml.so')]:
            table = table.replace(old + b'\0', new.ljust(len(old), b'\0') + b'\0')
        if len(table) != size:
            raise RuntimeError('ELF string table size changed')
        f.seek(offset)
        f.write(table)
    path.chmod(0o755)
    deps = subprocess.check_output(['readelf', '-d', path], text=True)
    if '/data/data/com.termux' in deps:
        raise RuntimeError('Unrelocated library: ' + path.name)
    for needed in re.findall(r'\(NEEDED\).*?\[(.*?)\]', deps):
        if needed not in {'libc.so', 'libdl.so', 'libm.so', 'libaxml.so', 'libssl4.so', 'libcrypto4.so', *EXECUTABLES.values()}:
            raise RuntimeError('Missing dependency: ' + needed)


def stage_libs(prefix, xml, out):
    out.mkdir(parents=True, exist_ok=True)
    for src, name in EXECUTABLES.items():
        shutil.copyfile(prefix / src, out / name)
        relocate(out / name)
    shutil.copyfile(xml, out / 'libaxml.so')
    relocate(out / 'libaxml.so')


def sysroot(prefix, assets):
    assets.mkdir(parents=True, exist_ok=True)
    libs = Path('lib/rustlib') / TRIPLE / 'lib'
    files = {}
    for kind in ('*.rlib', '*.rmeta'):
        for p in (prefix / libs).glob(kind):
            files[str(libs / p.name)] = p
    for name in ('core', 'std', 'alloc', 'compiler_builtins'):
        for kind in ('rlib', 'rmeta'):
            if not list((prefix / libs).glob(f'lib{name}-*.{kind}')):
                raise RuntimeError('Incomplete Rust target: ' + name)
    stubs = LLVM / 'sysroot/usr/lib' / TRIPLE / '26'
    for p in stubs.iterdir():
        if (p.suffix == '.so' and p.name != 'libc++.so') or p.name in ('crtbegin_so.o','crtend_so.o'):
            files['link/' + p.name] = p
    rt = LLVM / 'lib/clang/21/lib/linux'
    files['link/libunwind.a'] = rt / 'aarch64/libunwind.a'
    files['link/libclang_rt.builtins.a'] = rt / 'libclang_rt.builtins-aarch64-android.a'
    with tarfile.open(assets / 'rust-arm64.tar.gz', 'w:gz', compresslevel=6) as bundle:
        for name, path in sorted(files.items()):
            header = tarfile.TarInfo(name)
            header.size = path.stat().st_size
            with path.open('rb') as f:
                bundle.addfile(header, f)


def qwen(assets, notices):
    # Distribute the original Node CLI modules and their license. Do not ship
    # unrelated browser client files or binaries for other operating systems.
    source = fetch('https://registry.npmjs.org/@qwen-code/qwen-code/-/' + QWEN, QWEN_SHA)
    with tarfile.open(source, 'r:gz') as src, tarfile.open(assets / 'qwen-code.tar.gz','w:gz',compresslevel=5) as dst:
        for item in src:
            if not item.isfile():
                continue
            path = Path(item.name)
            if len(path.parts) < 2 or path.parts[0] != 'package' or '..' in path.parts:
                raise RuntimeError('Invalid Qwen package path')
            if path.parts[1] in ('web-shell','opentui-assets','examples'):
                continue
            rel = str(path.relative_to('package'))
            if rel == 'LICENSE':
                (notices / 'Qwen-Code-LICENSE').write_bytes(src.extractfile(item).read())
            elif path.suffix not in ('.js','.json','.md','.ts','.txt','.html','.wasm','.sb'):
                raise RuntimeError('Unexpected Qwen file type: ' + rel)
            meta = tarfile.TarInfo(rel)
            meta.size = item.size
            dst.addfile(meta, src.extractfile(item))
    (notices / 'Qwen-Code-source.txt').write_text(
        'Qwen Code CLI 0.32.0 from https://registry.npmjs.org/@qwen-code/qwen-code/-/' +
        QWEN + '\nSHA-256 ' + QWEN_SHA + '\nCopyright 2025-2026 Qwen Code. Apache-2.0.\n')


def main(stage):
    with tempfile.TemporaryDirectory(dir=stage) as temp:
        tmp = Path(temp)
        prefix = tmp / 'termux'
        stage_packages(prefix)
        xml = build_xml(tmp)
        stage_libs(prefix, xml, stage / 'lib/arm64-v8a')
        sysroot(prefix, stage / 'tool-assets')
        notices = stage / 'tool-assets/licenses/native-tools'
        shutil.copytree(prefix / 'share/doc', notices)
        # Some deb packages use links to Termux-wide license templates.
        shutil.copytree(HERE / 'licenses', notices, dirs_exist_ok=True)
        (notices / 'libicu/LICENSE').unlink(missing_ok=True)
        qwen(stage / 'tool-assets', notices)
        shutil.copyfile(tmp / XML / 'Copyright', notices / 'libxml2.txt')
        for name in ('NOTICE', 'NOTICE.toolchain'):
            shutil.copyfile(NDK / name, notices / ('NDK-' + name))
        shutil.copyfile(HERE / 'toolchain-packages.json', notices / 'packages.json')


if __name__ == '__main__':
    main(Path(sys.argv[1]).resolve())
