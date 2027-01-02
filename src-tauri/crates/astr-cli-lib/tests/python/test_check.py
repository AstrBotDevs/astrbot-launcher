"""Run with the pinned SDK in a clean Python environment, using unittest."""

import json
import runpy
import tempfile
import unittest
from pathlib import Path
from textwrap import dedent

import yaml

check = runpy.run_path(str(Path(__file__).parents[2] / "src/dev/check.py"))["check"]


class PluginFixture(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve() / "astrbot-plugin-sample"
        self.root.mkdir()
        self.manifest = {
            "schema_version": 2,
            "name": "astrbot_plugin_sample",
            "author": "Alice",
            "desc": "Example",
            "version": "1.0.0",
            "runtime": {"api": "sdk", "entrypoint": "main:Plugin"},
        }
        self.write("README.md", "Example")
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star, on

            class Plugin(Star):
                @on.command("hello")
                async def hello(self, event):
                    yield event.plain_result("hello")
        """,
        )

    def write(self, name, content):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(dedent(content), encoding="utf-8")

    def run_check(self):
        self.write("metadata.yaml", yaml.safe_dump(self.manifest))
        result = check(self.root)
        json.dumps(result, allow_nan=False)
        for diagnostic in result["diagnostics"]:
            self.assertIn(diagnostic["severity"], ("error", "warning", "info"))
            for key in ("code", "path", "message", "hint", "verification"):
                self.assertTrue(diagnostic[key])
            self.assertGreaterEqual(diagnostic["line"], 1)
        return result

    def errors(self):
        return {d["code"] for d in self.run_check()["diagnostics"] if d["severity"] == "error"}


class CheckTests(PluginFixture):
    def test_command_does_not_need_permission_or_execute_code(self):
        marker = self.root / "ran"
        self.write(
            "main.py",
            f"""
            from pathlib import Path
            Path({str(marker)!r}).touch()
            from astrbot_plugin import Star, on, lifecycle

            class Plugin(Star):
                @lifecycle.startup
                async def start(self):
                    raise RuntimeError("must never run")

                @on.command("hello")
                async def hello(self, event):
                    yield event.plain_result("hello")
        """,
        )
        self.write("yaml.py", "raise AssertionError('must not shadow the trusted SDK')")
        result = self.run_check()
        self.assertEqual(result["diagnostics"], [])
        self.assertEqual(result["plugin_id"], "alice/astrbot_plugin_sample")
        self.assertEqual(result["counts"]["command"], 1)
        self.assertEqual(result["counts"]["lifecycle"], 1)
        self.assertFalse(marker.exists())

    def test_handlers_and_grants(self):
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star, hooks as pipeline, on
            from astrbot_plugin.on import tool
            from typing import Annotated

            class Plugin(Star):
                @pipeline.llm_request()
                async def observe(self, request): pass

                @on.message(regex="^hello")
                async def match(self, event): pass

                @tool("lookup", description="look up a keyword")
                async def find(self, word: Annotated[str, "term"]): return word
        """,
        )
        self.assertEqual(self.errors(), {"capability.missing"})
        self.manifest["capabilities"] = {
            "required": [{"id": "llm.tool.register"}, {"id": "llm.observe"}],
            "optional": [{"id": "message.receive"}],
        }
        result = self.run_check()
        self.assertEqual(result["diagnostics"], [])
        self.assertEqual(result["required"], ["llm.observe", "llm.tool.register"])
        self.assertEqual(result["optional"], ["message.receive"])
        for category in ("tool", "message", "hook"):
            self.assertEqual(result["counts"][category], 1)

    def test_invalid_registrations(self):
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star, on, hooks

            class Plugin(Star):
                @on.tool("search", description="Search")
                async def search(self, keyword: list[str]):
                    yield keyword

                @hooks.llm_request(id="search")
                def observe(self): pass

                @on.command(" ")
                async def blank(self): pass
        """,
        )
        self.assertTrue(
            {
                "tool.schema",
                "handler.signature",
                "handler.yield",
                "handler.invalid",
                "capability.missing",
            }
            <= self.errors()
        )

    def test_dynamic_decorator_information(self):
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star, on
            class Plugin(Star):
                @on.command(generate_name())
                async def greet(self): pass
        """,
        )
        report = self.run_check()
        self.assertTrue(report["ok"])
        self.assertEqual(report["diagnostics"][0]["verification"], "unverified")

    def test_known_sdk_calls_and_reexports(self):
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star, on
            class Plugin(Star):
                @on.command("hello")
                async def hello(self):
                    await self.context.models.chat("Hi")
        """,
        )
        self.assertEqual(self.errors(), {"capability.missing"})
        self.manifest["capabilities"] = {"required": [{"id": "models.chat"}]}
        self.assertEqual(self.errors(), set())
        self.write("main.py", "from .implementation import Plugin")
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertEqual(result["diagnostics"][0]["verification"], "unverified")

    def test_indirect_bases_conditional_and_dynamic_calls_are_unverified(self):
        self.write(
            "main.py",
            """
            from astrbot_plugin import Star as Base, on
            class Plugin(Base[dict]):
                @on.command("hello")
                async def hello(self):
                    if self.config.get("use_model"):
                        await self.context.models.chat("Hi")
                    await self.context.tools.register(tool)
        """,
        )
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertEqual([d["code"] for d in result["diagnostics"]], ["capability.conditional"] * 2)
        self.assertTrue(all(d["verification"] == "unverified" for d in result["diagnostics"]))
        self.write(
            "main.py",
            """
            from .base import Other
            class Plugin(Other):
                async def hello(self):
                    await self.context.models.chat("Hi")
        """,
        )
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertEqual(
            [d["code"] for d in result["diagnostics"]],
            ["entrypoint.dynamic", "capability.conditional"],
        )

    def test_manifest_and_entrypoint(self):
        self.assertFalse(check(self.root)["ok"])
        self.manifest["name"] = "bad-name"
        self.assertIn("metadata.invalid", self.errors())
        self.manifest["name"] = "sample"
        self.manifest["runtime"]["entrypoint"] = "main:Other"
        self.assertIn("entrypoint.missing", self.errors())
        self.manifest["runtime"]["entrypoint"] = "pkg.sub:Plugin"
        self.assertIn("entrypoint.missing", self.errors())
        self.write("pkg/sub/__init__.py", "class Plugin(:")
        self.assertIn("entrypoint.syntax", self.errors())
        self.write("pkg/sub/__init__.py", "class Plugin: pass")
        self.assertIn("entrypoint.base", self.errors())

    def test_forms_and_resources(self):
        self.write("config.schema.json", '{"demo":{"type":"object","items":{"n":{"type":"int"}}}}')
        self.write("_conf_schema.json", "invalid fallback should be ignored")
        self.write("views/chat/index.html", "<html></html>")
        self.write("skills/greet/SKILL.md", "---\ndescription: greet a user\n---\nHello")
        self.manifest["views"] = ["chat"]
        self.manifest["capabilities"] = {"required": [{"id": "skill.provide"}]}
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertEqual(result["diagnostics"][0]["code"], "config.shadowed")
        self.assertEqual(result["diagnostics"][0]["severity"], "warning")
        self.assertEqual(result["config_schema"], "config.schema.json")
        self.assertEqual(result["counts"]["view"], 1)
        self.assertEqual(result["counts"]["skill"], 1)
        self.manifest["views"] = ["missing"]
        self.write("config.schema.json", '{"demo":{"type":"object","items":[]}}')
        self.assertEqual(self.errors(), {"view.missing", "config.invalid"})

    def test_config_defaults_and_option_types(self):
        valid = {
            "float": {"type": "float", "default": 2},
            "mode": {"type": "string", "options": ["fast", "slow"], "default": "fast"},
            "features": {
                "type": "list",
                "items": {"type": "string"},
                "default": ["a"],
                "options": ["a", "b"],
            },
            "files": {"type": "file", "default": []},
            "custom": {"type": "dict", "default": {"dynamic": 1}},
        }
        self.write("config.schema.json", json.dumps(valid))
        self.assertEqual(self.errors(), set())
        for broken in (
            {"type": "bool", "default": 1},
            {"type": "int", "default": True},
            {"type": "string", "options": "abc"},
            {"type": "int", "options": [1, False]},
            {"type": "string", "options": ["a"], "default": "b"},
            {"type": "list", "options": ["a"], "default": ["b"]},
            {"type": "list", "items": {"type": "int"}, "default": ["bad"]},
            {"type": "file", "default": [0]},
            {"type": "template_list", "default": [0]},
        ):
            with self.subTest(field=broken):
                form = {"section": {"type": "object", "items": {"broken": broken}}}
                self.write("config.schema.json", json.dumps(form))
                self.assertEqual(self.errors(), {"config.invalid"})

    def test_incompatible_sdk_pin_is_nonfatal(self):
        for requirement in ("astrbot-plugin-sdk==2.0.0", "astrbot_plugin_sdk>=2.0"):
            self.write("requirements.txt", requirement)
            result = self.run_check()
            self.assertTrue(result["ok"])
            self.assertTrue(result["has_sdk"])
            self.assertTrue(result["custom_sdk"])
            self.assertEqual(result["diagnostics"][0]["code"], "dependency.sdk_version")
            self.assertEqual(result["diagnostics"][0]["severity"], "warning")
        self.write("requirements.txt", "astrbot-plugin-sdk>=0.0.1a1,<1.0")
        self.assertEqual(self.run_check()["diagnostics"], [])

    def test_explicit_sdk_source_is_preserved(self):
        requirement = "astrbot-plugin-sdk @ https://example.org/sdk.tar.gz"
        self.write("requirements.txt", requirement)
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertTrue(result["custom_sdk"])
        self.assertEqual(result["dependencies"], [requirement])

    def test_dependency_precedence(self):
        self.write("requirements.txt", "# comment\nrequests>=2\n")
        self.write("pyproject.toml", '[project]\ndependencies=["astrbot-plugin-sdk==0.0.1a1"]')
        result = self.run_check()
        self.assertEqual(result["dependencies"], ["astrbot-plugin-sdk==0.0.1a1"])
        self.assertFalse(result.get("custom_sdk"))
        self.assertTrue(result["has_sdk"])
        self.write("pyproject.toml", "[project]\ndependencies=[]")
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertFalse(result["has_sdk"])
        self.assertEqual(result["dependencies"], ["requests>=2"])
        self.write("pyproject.toml", '[project]\ndynamic=["dependencies"]')
        self.assertIn("dependency.invalid", self.errors())

    def test_wheel_and_flags(self):
        self.write("requirements.txt", "vendor/test-1.0-py3-none-any.whl")
        self.assertIn("dependency.invalid", self.errors())
        self.write("vendor/test-1.0-py3-none-any.whl", "wheel fixture")
        self.assertEqual(self.errors(), set())
        self.write("requirements.txt", "--index-url https://example.invalid/foo")
        self.assertIn("dependency.invalid", self.errors())

    def test_unsafe_links(self):
        target = self.root.parent / "outside"
        target.mkdir()
        (target / "payload.py").write_text(
            "from astrbot_plugin import Star\nclass Plugin(Star): pass"
        )
        try:
            (self.root / "pkg").symlink_to(target, target_is_directory=True)
        except OSError as exc:
            self.skipTest(f"Symlink unavailable: {exc}")
        self.manifest["runtime"]["entrypoint"] = "pkg.payload:Plugin"
        self.assertIn("entrypoint.invalid", self.errors())
        for name in ("views", "skills", ".astrbot-plugin"):
            (self.root / name).symlink_to(target, target_is_directory=True)
        self.assertTrue({"view.invalid", "skill.invalid"} <= self.errors())

    def test_readme_warning(self):
        (self.root / "README.md").unlink()
        result = self.run_check()
        self.assertTrue(result["ok"])
        self.assertEqual(result["diagnostics"][0]["code"], "readme.missing")


if __name__ == "__main__":
    unittest.main()
