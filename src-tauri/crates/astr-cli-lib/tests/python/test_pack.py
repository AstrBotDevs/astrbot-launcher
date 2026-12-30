"""Run the same isolated Python entry point that the CLI invokes."""

import hashlib
import json
import os
import subprocess
import sys
import zipfile
from pathlib import Path

import yaml
from test_check import PluginFixture

INSPECT = Path(__file__).resolve().parents[2] / "src/dev/inspect_plugin.py"


class PackageTests(PluginFixture):
    def setUp(self):
        super().setUp()
        self.out = self.root / "dist"
        self.archive = self.out / "astrbot-plugin-sample-1.0.0.zip"

    def invoke(self, *flags):
        self.write("metadata.yaml", yaml.safe_dump(self.manifest))
        run = subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                "-X",
                "utf8",
                str(INSPECT),
                str(self.root),
                "--out-dir",
                str(self.out),
                *flags,
            ],
            cwd=self.root,
            check=True,
            capture_output=True,
            encoding="utf-8",
            timeout=30,
        )
        return json.loads(run.stdout)

    def package(self, *flags):
        result = self.invoke(*flags)
        self.assertTrue(result.get("ok"), result)
        return result["package"]

    def test_dry_run_and_filters_match_archive(self):
        for path in (
            ".git/config",
            ".venv/bin/python",
            ".astr/config.json",
            "tests/test_sample.py",
            ".env.local",
            "keys/private.pem",
            "nested/.env",
            "nested/API-TOKEN.json",
            "sdk_bridge_external.json",
            "views/example/node_modules/unused.js",
            "node_modules/pkg/fixture.js",
            "__pycache__/cache.pyc",
            "build/unused.bin",
            ".github/workflows/ci.yml",
            "secret.key",
            "logs/run.log",
            "old.zip",
        ):
            self.write(path, "must never be packaged")
        resources = {
            "views/example/index.html",
            "views/example/dist/bundle.js",
            "assets/picture.png",
            ".astrbot-plugin/i18n/en.json",
            "skills/sample/SKILL.md",
            "pkg/credentials.py",
        }
        for path in resources:
            self.write(path, "{}" if path.endswith(".json") else "example")
        self.manifest["views"] = ["example"]
        self.manifest["capabilities"] = {"required": [{"id": "skill.provide"}]}
        expected = sorted(resources | {"main.py", "metadata.yaml", "README.md"})
        plan = self.package("--dry-run")
        self.assertFalse(self.out.exists())
        self.assertTrue(plan["dry_run"])
        self.assertEqual([item["path"] for item in plan["included"]], expected)
        self.assertTrue(all(item["reason"] for item in plan["excluded"]))
        self.assertEqual(plan["entries"], len(expected))
        created = self.package()
        self.assertEqual(Path(created["path"]), self.archive)
        self.assertEqual(created["source_bytes"], plan["source_bytes"])
        with zipfile.ZipFile(self.archive) as package:
            self.assertEqual(package.namelist(), expected)
            self.assertIsNone(package.testzip())
            self.assertEqual(package.read("metadata.yaml"), (self.root / "metadata.yaml").read_bytes())

    def test_deterministic_rebuild_and_prior_zip(self):
        initial = self.package()
        content = self.archive.read_bytes()
        self.assertEqual(initial["bytes"], len(content))
        self.assertEqual(initial["sha256"], hashlib.sha256(content).hexdigest())
        self.assertIn("io_error", self.invoke())
        self.assertEqual(self.archive.read_bytes(), content)
        os.utime(self.root / "main.py", (1, 1))
        self.write(".env", "excluded")
        self.assertEqual(self.package("--force")["sha256"], initial["sha256"])
        self.write("README.md", "new contents")
        result = self.package("--force", "--dry-run")
        self.assertTrue(result["dry_run"])
        self.assertEqual(self.archive.read_bytes(), content)
        self.assertNotEqual(self.package("--force")["sha256"], initial["sha256"])

    def test_filtered_entrypoint_does_not_overwrite(self):
        self.package()
        previous = self.archive.read_bytes()
        self.write("tests/entry.py", "from astrbot_plugin import Star\nclass Plugin(Star): pass")
        self.manifest["runtime"]["entrypoint"] = "tests.entry:Plugin"
        self.assertFalse(self.invoke("--dry-run")["ok"])
        failure = self.invoke("--force")
        self.assertFalse(failure["ok"])
        self.assertIn("package.invalid", [d["code"] for d in failure["diagnostics"]])
        self.assertEqual(self.archive.read_bytes(), previous)
        self.assertEqual(list(self.out.iterdir()), [self.archive])

    def test_warning_as_error_and_mandatory_checks(self):
        (self.root / "README.md").unlink()
        strict = self.invoke("--strict")
        self.assertFalse(strict["ok"])
        self.assertEqual(strict["warnings"], 1)
        self.assertFalse(self.out.exists())
        self.write("main.py", "not valid python!")
        errors = self.invoke("--dry-run")
        self.assertFalse(errors["ok"])
        self.assertGreater(errors["errors"], 0)
        self.assertNotIn("package", errors)

    def test_tool_and_bundled_wheels(self):
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star, on
            class Plugin(Star):
                @on.tool("lookup", description="Lookup")
                async def lookup(self, keyword: str) -> str:
                    return keyword
        """,
        )
        self.manifest["capabilities"] = {"required": [{"id": "llm.tool.register"}]}
        wheel = "dist/sample-1.0-py3-none-any.whl"
        self.write(wheel, "local dependency")
        self.write("requirements.txt", wheel)
        self.write("dist/unrelated.whl", "not a dependency")
        self.write("vendor/unrelated.whl", "not a dependency")
        report = self.invoke()
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["counts"]["tool"], 1)
        with zipfile.ZipFile(self.archive) as package:
            self.assertIn(wheel, package.namelist())
            self.assertNotIn("dist/unrelated.whl", package.namelist())
            self.assertNotIn("vendor/unrelated.whl", package.namelist())
        self.write(".venv/sample.whl", "local dependency in a forbidden directory")
        self.write("requirements.txt", ".venv/sample.whl")
        self.assertFalse(self.invoke("--dry-run")["ok"])

    def test_unsafe_version_and_reserved_paths(self):
        self.manifest["version"] = "../outside"
        self.assertFalse(self.invoke("--dry-run")["ok"])
        self.manifest["version"] = "1.0.0"
        if os.name != "nt":
            self.write("assets/CON.txt", "nonportable")
            self.assertFalse(self.invoke("--dry-run")["ok"])
        self.assertFalse(self.out.exists())

    def test_case_collision(self):
        self.write("module.py", "lowercase")
        if (self.root / "MODULE.py").exists():
            self.skipTest("Filesystem is case insensitive")
        self.write("MODULE.py", "uppercase")
        result = self.invoke("--dry-run")
        self.assertFalse(result["ok"])
        self.assertIn("conflict", result["diagnostics"][-1]["message"].lower())

    def test_reject_outside_link(self):
        try:
            (self.root / "escape").symlink_to(self.root.parent, target_is_directory=True)
        except OSError as exc:
            self.skipTest(f"Symlink unavailable: {exc}")
        self.assertFalse(self.invoke("--dry-run")["ok"])
        self.assertFalse(self.out.exists())

    def test_custom_output_exclusion(self):
        self.out = self.root / "artifacts"
        self.write("artifacts/local-only.txt", "excluded")
        plan = self.package("--dry-run")
        self.assertNotIn("artifacts/local-only.txt", [e["path"] for e in plan["included"]])
        self.assertFalse(any(self.out.glob("*.zip")))
