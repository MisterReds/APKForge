"""Host regressions for the public APK verifier. No credentials or SDK required."""
from importlib.util import module_from_spec, spec_from_file_location
from io import BytesIO
from pathlib import Path
import struct
import unittest
from zipfile import ZIP_STORED, ZIP_DEFLATED, ZipFile, ZipInfo

SPEC = spec_from_file_location(
    "verify_release", Path(__file__).resolve().parents[2] / "scripts/verify-release.py"
)
verify = module_from_spec(SPEC)
SPEC.loader.exec_module(verify)

ELF = """\
Class: ELF64
Machine: AArch64
LOAD 0x004000 0x008000 0x008000 0x1000 0x1000 R E 0x4000
LOAD 0x005000 0x009000 0x009000 0x1000 0x1000 RW  0x4000
0x1 (NEEDED) Shared library: [libc.so]
0x1 (NEEDED) Shared library: [libexample.so]
"""
SIGNING = """\
Verified using v2 scheme (APK Signature Scheme v2): true
Verified using v3 scheme (APK Signature Scheme v3): true
Signer #1 certificate SHA-256 digest: abcdef
"""


class PublicApkTests(unittest.TestCase):
    def test_both_signatures_and_exact_certificate(self):
        verify.verify_signer(SIGNING, "abcdef")
        for version in (2, 3):
            broken = SIGNING.replace(f"v{version}): true", f"v{version}): false")
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, f"v{version}"):
                verify.verify_signer(broken, "abcdef")
        with self.assertRaisesRegex(ValueError, "certificate"):
            verify.verify_signer(SIGNING, "defabc")
        with self.assertRaisesRegex(ValueError, "certificate"):
            verify.verify_signer(SIGNING + "Signer #2 certificate SHA-256 digest: abcdef", "abcdef")

    def check_elf(self, data):
        verify.verify_elf(data, "libapp.so", {"libexample.so"})

    def test_first_and_later_load_segments(self):
        self.check_elf(ELF)
        for data in (ELF.replace("0x4000", "0x1000", 1), ELF.replace("0x009000", "0x00a000")):
            with self.assertRaisesRegex(ValueError, "16 KiB"):
                self.check_elf(data)

    def test_wrong_architecture_and_missing_dependency(self):
        with self.assertRaisesRegex(ValueError, "architecture"):
            self.check_elf(ELF.replace("AArch64", "X86-64"))
        with self.assertRaisesRegex(ValueError, "libmissing"):
            self.check_elf(ELF.replace("libexample", "libmissing"))
        with self.assertRaisesRegex(ValueError, "Unrelocated"):
            self.check_elf(ELF + " (RUNPATH) Library runpath: [/data/data/com.termux/files/usr/lib]")

    def test_public_assets_exclude_test_installer_and_keys(self):
        entries = sorted(verify.ASSETS)
        verify.verify_entries(entries)
        for name, why in (
            ("assets/qa-download-debian", "QA asset"),
            ("assets/qa-codex-local", "QA asset"),
            ("assets/qa-debian.gz", "QA asset"),
            ("assets/probe.p12", "Signing material"),
            ("assets/preview.pass", "Signing material"),
            ("classes.dex", "host DEX"),
            ("classes2.dex", "host DEX"),
            ("assets/../secret", "Invalid APK path"),
            (entries[0], "Duplicate"),
        ):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, why):
                verify.verify_entries([*entries, name])
        with self.assertRaisesRegex(ValueError, "Missing compiler"):
            verify.verify_entries(entries[1:])

    def test_probe_compares_relocated_libraries_and_excludes_its_entry_point(self):
        def archive(libs, modes, host, override=None):
            data = BytesIO()
            with ZipFile(data, "w") as apk:
                for name in libs:
                    apk.writestr("lib/arm64-v8a/" + name, (override or {}).get(name, b"native"))
                apk.writestr("lib/arm64-v8a/libapkforge_android.so", host)
                for marker in modes:
                    apk.writestr("assets/qa-" + marker, b"test")
            return ZipFile(data)
        all_libs = verify.PROOT | verify.CODEX
        with archive(all_libs, [], b"public") as public:
            for libs, marker in [(all_libs, "codex-local"), (verify.PROOT, "debian.gz"),
                                 (verify.PROOT, "download-debian")]:
                with archive(libs, [marker], b"test") as probe:
                    verify.compare_probe(public, probe)
            with archive(all_libs, ["codex-local"], b"test", {"libcodex.so": b"before"}) as probe:
                with self.assertRaisesRegex(ValueError, "libcodex"):
                    verify.compare_probe(public, probe)
            with archive(verify.PROOT, ["codex-local"], b"test") as probe:
                with self.assertRaisesRegex(ValueError, "libraries"):
                    verify.compare_probe(public, probe)
            with archive(all_libs, ["codex-local", "debian.gz"], b"test") as probe:
                with self.assertRaisesRegex(ValueError, "modes"):
                    verify.compare_probe(public, probe)

    def test_native_zip_offset(self):
        name = "lib/arm64-v8a/libapp.so"
        for method, padded in [(ZIP_DEFLATED, False), (ZIP_STORED, True), (ZIP_STORED, False)]:
            with self.subTest(method=method, padded=padded):
                data = BytesIO()
                with ZipFile(data, "w") as apk:
                    info = ZipInfo(name)
                    info.compress_type = method
                    if padded:
                        size = 16384 - 30 - len(name) - 4
                        info.extra = struct.pack("<HH", 0xCAFE, size) + bytes(size)
                    apk.writestr(info, b"compiled library")
                    # Padding is local to the member. The central directory need not include it.
                    info.extra = b""
                with ZipFile(data) as apk:
                    if method == ZIP_STORED and not padded:
                        with self.assertRaisesRegex(ValueError, "Unaligned"):
                            verify.verify_zip_alignment(apk, name)
                    else:
                        verify.verify_zip_alignment(apk, name)
                        self.assertEqual(apk.read(name), b"compiled library")
