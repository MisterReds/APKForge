"""Stage Android-native Codex and its OpenSSL libraries from pinned Termux packages."""
from pathlib import Path
import sys, os, hashlib, subprocess, shutil

# Package SHA-256 values from the 2026-12-26 signed Termux stable index
# (CC72CF8BA7DBFA0182877D045A897D96E57CF20C).
deps = [
 ("c/codex/codex_0.180.0_aarch64.deb","60c1bb82bde444d4e8cc6ba1acc260ef70cffc6be76b83d32c3741a5907ba9c0"),
 ("o/openssl/openssl_1:4.1.1_aarch64.deb","7fc9cc8ce4e8212cabb70d782dbfdebffab1a42a5f9aee15b706be19e51a5368"),
]
stage=Path(sys.argv[1])
cache=Path(os.environ.get("APKFORGE_DEB_CACHE",Path.home()/".cache/apkforge-android"))
cache.mkdir(parents=True,exist_ok=True)
def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f,"sha256").hexdigest()
for name,sha in deps:
    path=cache/Path(name).name
    if not path.exists() or digest(path)!=sha:
        subprocess.run(["curl","-fLsS","--retry","2","https://packages.termux.dev/apt/termux-main/pool/main/"+name,"-o",path],check=True)
    if digest(path)!=sha:
        raise SystemExit("Unexpected Termux package checksum")
    subprocess.run(["dpkg-deb","-x",path,stage/"termux"],check=True)
prefix=stage/"termux/data/data/com.termux/files/usr"
dest=stage/"lib/arm64-v8a"
for src,dst in [("bin/codex","libcodex.so"),("lib/libssl.so.4","libssl4.so"),("lib/libcrypto.so.4","libcrypto4.so")]:
    shutil.move(prefix/src,dest/dst)
    (dest/dst).chmod(0o755)
