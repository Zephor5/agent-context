"""Offline bootstrap tests. Do not run a downloaded executable or touch the real profile."""
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/install.py"
spec = importlib.util.spec_from_file_location("installer", SCRIPT)
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class InstallTests(unittest.TestCase):
    def test_platform_names_follow_release_workflow(self):
        for host, arch, suffix in [
            ("Darwin", "arm64", "darwin-arm64"), ("Darwin", "x86_64", "darwin-x64"),
            ("Linux", "aarch64", "linux-arm64"), ("Linux", "x86_64", "linux-x64"),
            ("Windows", "AMD64", "win32-x64.exe"),
        ]:
            self.assertEqual(installer.asset_name(host, arch), "agent-context-" + suffix)
        with self.assertRaises(installer.Failure):
            installer.asset_name("Windows", "ARM64")

    def test_ignore_plugin_releases_drafts_and_rc(self):
        releases = [{"tag_name": tag} for tag in [
            "@zephor/dsh-agent-context@1.0.0", "cli-v0.9.1", "cli-v0.10.0", "cli-v1.0.0-rc.1"
        ]]
        releases.append({"tag_name": "cli-v8.0.0", "draft": True})
        with patch.object(installer, "fetch", return_value=json.dumps(releases).encode()):
            self.assertEqual(installer.release(None)["tag_name"], "cli-v0.10.0")
        with patch.object(installer, "fetch", return_value=b"[]"):
            with self.assertRaises(installer.Failure) as err:
                installer.release(None)
            self.assertEqual(err.exception.code, "no_stable_cli")

    def test_mismatched_or_missing_digest_is_fatal(self):
        fixture = b"offline executable fixture"
        name = "agent-context-darwin-arm64"
        url = f"https://github.com/{installer.REPO}/releases/download/cli-v0.2.0/{name}"
        asset = {"name": name, "browser_download_url": url}
        entry = {"tag_name": "cli-v0.2.0", "assets": [asset]}
        with patch.object(installer, "asset_name", return_value=name), patch.object(installer, "fetch", return_value=fixture):
            for digest in [None, "sha256:wrong"]:
                asset["digest"] = digest
                with self.assertRaises(installer.Failure) as err:
                    installer.download(entry)
                self.assertEqual(err.exception.code, "digest_mismatch")
            asset["digest"] = "sha256:" + hashlib.sha256(fixture).hexdigest()
            self.assertEqual(installer.download(entry), fixture)
            asset["browser_download_url"] = "https://example.invalid/wrong"
            with self.assertRaises(installer.Failure):
                installer.download(entry)

    def test_installed_slots_are_reusable_and_never_overwritten(self):
        with tempfile.TemporaryDirectory() as td, patch.object(installer, "compatible", return_value=True):
            directory = Path(td) / "bin"
            old = installer.install(b"old", directory)
            installer.remember(old)
            new = installer.install(b"new", directory)
            self.assertEqual(installer.remembered(directory), old)
            installer.remember(new)
            self.assertEqual(installer.remembered(directory), new)
            self.assertEqual(installer.install(b"new", directory), new)
            self.assertEqual(old.read_bytes(), b"old")
            new.write_bytes(b"external")
            with self.assertRaises(installer.Failure):
                installer.remembered(directory)
            with self.assertRaises(installer.Failure):
                installer.install(b"new", directory)
            self.assertEqual(new.read_bytes(), b"external")

    def test_preview_has_no_side_effects_and_invalid_arguments_return_json(self):
        with tempfile.TemporaryDirectory() as td:
            for opt, code in [(["--source","--dry-run","--client","codex"],0),
                              (["--check","--client","agy"],2),(["--unknown"],2)]:
                result = subprocess.run([sys.executable, "-IB", str(SCRIPT), *opt],
                    env={"HOME": td, "USERPROFILE": td, "PATH": "", "AGENT_CONTEXT_HOME": td},
                    capture_output=True)
                self.assertEqual(result.returncode, code)
                self.assertEqual(json.loads(result.stdout)["ok"], code == 0)
                self.assertEqual(result.stderr, b"")
            self.assertEqual(list(Path(td).iterdir()), [])


if __name__ == "__main__":
    unittest.main()
