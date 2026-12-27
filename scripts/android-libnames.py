"""Keep ELF layout intact and give bundled dependencies Android APK filenames."""
import subprocess
import sys
from pathlib import Path

if len(sys.argv) != 2 and not (len(sys.argv) == 3 and sys.argv[2] == "--proot-only"):
    raise SystemExit("usage: android-libnames.py LIB_DIRECTORY [--proot-only]")
root=Path(sys.argv[1])
names = ["libandroid-shmem.so", "libtalloc.so"]
if len(sys.argv) == 2:
    names += ["libcodex.so", "libcrypto4.so", "libssl4.so"]
for name in names:
    path=root/name
    sections=subprocess.check_output(["readelf","-SW",path], text=True)
    entry=next(s for s in sections.splitlines() if " .dynstr " in s)
    offset,size=[int(n,16) for n in entry.split("STRTAB")[1].split()[1:3]]
    with path.open("r+b") as f:
        f.seek(offset)
        table=f.read(size)
        for old,new in [(b"/data/data/com.termux/files/usr/lib",b"$ORIGIN"),
                        (b"libcrypto.so.4",b"libcrypto4.so"),(b"libssl.so.4",b"libssl4.so"),
                        (b"libtalloc.so.2",b"libtalloc.so")]:
            table=table.replace(old+b"\0",new.ljust(len(old),b"\0")+b"\0")
        if len(table) != size:
            raise RuntimeError("Changed ELF string table size")
        f.seek(offset)
        f.write(table)
    dynamic=subprocess.check_output(["readelf","-d",path], text=True)
    if "[$ORIGIN]" not in dynamic or ".so.4]" in dynamic:
        raise SystemExit("Unexpected Android library layout")
