#!/usr/bin/env python3
"""Fail closed: never publish an APKForge upgrade while legacy parity is incomplete.

The list is an explicit audit ledger. It does NOT mean an unreviewed pass can
magically prove correctness; a human review of attached evidence is also needed.
No signing key is read, uploaded or printed by this script.
"""
import json
import pathlib
import sys
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parent
LEDGER = ROOT / "feature-parity.json"
REQUIRED = {"id", "legacy", "status", "evidence"}
PASS = "verified"


def audit(data):
    if data.get("schema") != 1 or data.get("legacy_package") != "org.apkforge.mobile":
        raise ValueError("unsupported release ledger")
    if data.get("baseline_version_code") != 182:
        raise ValueError("incorrect original Android versionCode")
    latest = data.get("highest_known_installed_version_code")
    required_code = data.get("required_upgrade_version_code")
    # v184 was distributed as the signed rollback after native v183.
    if type(latest) is not int or latest < 184 or type(required_code) is not int or required_code <= latest:
        raise ValueError("upgrade versionCode must exceed the highest known installed code")
    if data.get("release_policy") != "deny-until-all-gates-verified":
        raise ValueError("invalid release policy")
    features = data.get("features")
    if not isinstance(features, list) or len(features) < 25:
        raise ValueError("release ledger unexpectedly incomplete")
    seen = set()
    blockers = []
    for row in features:
        if not isinstance(row, dict) or not REQUIRED.issubset(row):
            raise ValueError("missing required feature fields")
        name = row["id"]
        if not isinstance(name, str) or not name or name in seen:
            raise ValueError(f"invalid or repeated feature ID: {name!r}")
        seen.add(name)
        if row["status"] != PASS:
            blockers.append((name, row["status"]))
        elif not isinstance(row["evidence"], list) or not row["evidence"]:
            blockers.append((name, "verified without evidence"))
    return blockers


def check_candidate(path, ledger):
    manifest = ET.parse(path).getroot()
    code = manifest.attrib.get("{http://schemas.android.com/apk/res/android}versionCode", "")
    if (
        manifest.get("package") != ledger["legacy_package"]
        or not code.isdecimal()
        or int(code) < ledger["required_upgrade_version_code"]
    ):
        raise ValueError("candidate manifest cannot upgrade the installed APKForge")


def main():
    ledger = json.loads(LEDGER.read_text(encoding="utf-8"))
    blockers = audit(ledger)
    if "--strict" in sys.argv:
        check_candidate(ROOT.parent / "crates/apkforge-android/AndroidManifest.xml", ledger)
    print(f"Release parity gates: {len(blockers)} blockers", file=sys.stderr)
    for name, reason in blockers:
        print(f"  BLOCKED {name}: {reason}", file=sys.stderr)
    if "--strict" in sys.argv and blockers:
        print("Release refused. Preserve legacy v1.8.0 installation.", file=sys.stderr)
        return 1
    print("false" if blockers else "true")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
