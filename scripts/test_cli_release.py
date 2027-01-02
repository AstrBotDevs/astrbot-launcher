"""Offline release and installer tests for the Linux CI runner."""

import base64
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from functools import partial
from pathlib import Path

from cli_release import ROOT, TARGETS, check_version, prepare


class ReleaseTest(unittest.TestCase):
    def test_release(self):
        version = json.loads((ROOT / "package.json").read_text())["version"]
        release = f"https://example.invalid/download/v{version}"
        self.assertEqual(check_version("v" + version), version)
        with self.assertRaises(ValueError):
            check_version("v0.0.0-invalid")

        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            # Match the Tauri signer's base64-wrapped minisign output.
            subprocess.run(
                ["minisign", "-G", "-W", "-p", "pub", "-s", "key"],
                cwd=dist,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            key = (dist / "pub").read_text().splitlines()[1]
            for target in TARGETS:
                name = "astr.exe" if "windows" in target else "astr"
                binary = dist / name
                binary.write_text(target)
                archive = dist / f"astr-{target}.tar.gz"
                with tarfile.open(archive, "w:gz") as tar:
                    tar.add(binary, name)
                subprocess.run(
                    ["minisign", "-S", "-s", "key", "-m", archive, "-x", "signature"],
                    cwd=dist,
                    check=True,
                )
                signature = base64.b64encode((dist / "signature").read_bytes())
                Path(str(archive) + ".sig").write_bytes(signature)

            (dist / "latest.json").write_text("gui")
            prepare(dist, release, version, key)
            self.assertEqual((dist / "latest.json").read_text(), "gui")
            manifest = json.loads((dist / "astr.json").read_text())
            self.assertEqual(manifest["version"], version)
            self.assertEqual(set(manifest["platforms"]), set(TARGETS.values()))
            for target, platform in TARGETS.items():
                asset = manifest["platforms"][platform]
                self.assertEqual(asset["url"], f"{release}/astr-{target}.tar.gz")
                self.assertIsInstance(asset["protocol_version"], int)

            self.check_installers(dist)
            archive.write_bytes(b"tampered")
            with self.assertRaises(subprocess.CalledProcessError):
                prepare(dist, release, version, key)
            archive.unlink()
            with self.assertRaises(ValueError):
                prepare(dist, release, version, key)

    def check_installers(self, dist):
        # Redirect only the download. Run the real hash, extraction and placement steps.
        (dist / "curl").write_text(
            '#!/bin/sh\nwhile [ "$1" != -o ]; do shift; done\ncp "${3##*/}" "$2"\n'
        )
        (dist / "curl").chmod(0o755)
        (dist / "tar.exe").symlink_to(shutil.which("tar"))
        (dist / "test.ps1").write_text("""
function Invoke-WebRequest([switch]$UseBasicParsing, $Uri, $OutFile) {
    Copy-Item -LiteralPath (Split-Path $Uri -Leaf) -Destination $OutFile
}
& ./install.ps1
""")
        for command, relative in [
            (["sh", "install.sh"], ".local/bin/astr"),
            (["pwsh", "-NoProfile", "-File", "test.ps1"], "astr/bin/astr.exe"),
        ]:
            home = dist / "home with spaces"
            binary = home / relative
            env = dict(
                os.environ,
                HOME=str(home),
                LOCALAPPDATA=str(home),
                PROCESSOR_ARCHITECTURE="AMD64",
                PATH=f"{dist}:{os.environ['PATH']}",
            )

            run = partial(
                subprocess.run,
                command,
                env=env,
                cwd=dist,
                capture_output=True,
                text=True,
                check=False,
            )

            result = run()
            self.assertEqual(result.returncode, 0, result.stderr)
            target = binary.read_text()
            self.assertIn(target, TARGETS)
            binary.write_text("existing")
            self.assertNotEqual(run().returncode, 0)
            self.assertEqual(binary.read_text(), "existing")
            binary.unlink()

            archive = dist / f"astr-{target}.tar.gz"
            original = archive.read_bytes()
            archive.write_bytes(b"tampered")
            self.assertIn("SHA-256", run().stderr)
            self.assertFalse(binary.exists())
            archive.write_bytes(original)


if __name__ == "__main__":
    unittest.main()
