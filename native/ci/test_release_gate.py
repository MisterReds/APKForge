import copy
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from check_release import audit, check_candidate, ROOT

LEDGER = json.loads((ROOT / "feature-parity.json").read_text(encoding="utf-8"))


class ReleaseGateTests(unittest.TestCase):
    def test_incomplete_release_blocked(self):
        self.assertGreaterEqual(len(audit(LEDGER)), 25)

    def test_original_package_required(self):
        data = copy.deepcopy(LEDGER)
        data["legacy_package"] = "org.apkforge.rust"
        with self.assertRaises(ValueError):
            audit(data)

    def test_version_increase_required(self):
        data = copy.deepcopy(LEDGER)
        data["required_upgrade_version_code"] = 182
        with self.assertRaises(ValueError):
            audit(data)

    def test_rollback_cannot_be_mistaken_for_an_upgrade(self):
        with TemporaryDirectory() as tmp:
            p = Path(tmp) / "AndroidManifest.xml"
            manifest = '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="org.apkforge.mobile" android:versionCode="{}"/>'
            p.write_text(manifest.format(184))
            with self.assertRaises(ValueError):
                check_candidate(p, LEDGER)
            p.write_text(manifest.format(185))
            check_candidate(p, LEDGER)

    def test_empty_evidence_is_not_verified(self):
        data = copy.deepcopy(LEDGER)
        for row in data["features"]:
            row["status"] = "verified"
            row["evidence"] = []
        self.assertEqual(len(audit(data)), len(data["features"]))

    def test_full_verified_requires_evidence(self):
        data = copy.deepcopy(LEDGER)
        for row in data["features"]:
            row["status"] = "verified"
            row["evidence"] = ["tests/actual-device-and-parity-report.txt"]
        self.assertFalse(audit(data))

    def test_duplicates_do_not_bypass_gate(self):
        data = copy.deepcopy(LEDGER)
        data["features"].append(data["features"][0])
        with self.assertRaises(ValueError):
            audit(data)


if __name__ == "__main__":
    unittest.main()
