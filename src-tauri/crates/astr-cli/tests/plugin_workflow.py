"""Exercise the built CLI and connect to its real SDK Runner as a Host.

Run with Python 3.12+, astrbot-plugin-sdk and uv. Supply the astr binary as
the first argument. All Launcher state and generated files are disposable.
"""

import asyncio
import json
import os
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
import zipfile
from datetime import UTC, datetime
from pathlib import Path

import websockets
from astrbot_plugin.capabilities import CapabilitySet
from astrbot_plugin.events import (
    UMO,
    IncomingMessage,
    MessageEvent,
    MessageType,
    PlatformInfo,
    Sender,
)
from astrbot_plugin.message_components import Plain
from astrbot_plugin.messages import MessageChain
from astrbot_plugin.protocol import (
    RequestFrame,
    ResponseFrame,
    decode_frame,
    encode_frame,
)
from astrbot_plugin.runtime import WSPluginClient, load_plugin
from astrbot_plugin.runtime.transport import WebSocketTransport
from astrbot_plugin.tools import ToolCallContext
from websockets.exceptions import InvalidStatus


def event():
    return MessageEvent(
        umo=UMO("local", MessageType.PRIVATE, "user"),
        platform=PlatformInfo("local", "webchat"),
        message=IncomingMessage(
            id="001",
            chain=MessageChain(Plain("/nailong")),
            sender=Sender("user", "开发者"),
            timestamp=datetime.now(UTC),
            type=MessageType.PRIVATE,
        ),
    )


class Workflow(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cwd = Path(tmp.name).resolve() / "插件 projects"
        self.cwd.mkdir()
        self.root = self.cwd / "astrbot-plugin-nailong"
        self.env = dict(os.environ, ASTR_DATA_DIR=str(self.cwd / "launcher"))
        self.env.pop("ASTRBOT_RUNNER_TOKEN", None)
        self.env.pop("ASTR_PLUGIN_WS_URL", None)
        self.cli("init", "nailong", "--yes", "--author", "tester")

    def cli(self, *args, code=0, cwd=None, stream=False):
        proc = subprocess.run(
            [binary, "dev", "plugin", *args, "--json-stream" if stream else "--json"],
            env=self.env,
            cwd=cwd or self.cwd,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            check=False,
            timeout=90,
        )
        self.assertEqual(proc.returncode, code, (proc.stdout, proc.stderr))
        if stream:
            frames = [json.loads(line) for line in proc.stdout.splitlines()]
            self.assertEqual(
                [f["type"] for f in frames if f["type"] in ("error", "result")],
                ["error" if code else "result"],
            )
            return frames[-1]["data"]
        return json.loads(proc.stdout)["error" if code else "data"]

    def test_presets_and_cli_contract(self):
        for preset in ("command", "tool", "hook", "minimal"):
            init = self.cli("init", preset, "--yes", "--author", "tester", "--preset", preset)
            data = self.cli("check", "--strict", "--project", init["directory"])
            self.assertEqual(data["counts"].get(preset, 0), int(preset != "minimal"))
        self.cli("init", "nailong", "--yes", "--author", "tester", code=8)
        self.cli("run", "--project", self.root, "--instance", "unknown", code=3)
        # A broken nested project must not silently select its valid parent.
        nested = self.root / "sub"
        nested.mkdir()
        self.cli("check", cwd=nested)
        (nested / "metadata.yaml").write_text("[", encoding="utf-8")
        self.cli("check", cwd=nested, code=20, stream=True)

    async def test_dice_tool(self):
        init = self.cli("init", "dice", "--yes", "--author", "tester", "--preset", "tool")
        plugin = load_plugin(
            init["directory"],
            granted_capabilities=CapabilitySet.from_ids("llm.tool.register"),
            data_dir=self.cwd / "dice-data",
        )
        call = ToolCallContext(id="roll")
        default = await plugin.invoke_tool("roll_dice", call, {})
        self.assertRegex(default, r"^1d6 → \[([1-6])\] \(total \1\)$")
        result = await plugin.invoke_tool("roll_dice", call, {"count": 2, "sides": 20})
        rolls, total = result.removeprefix("2d20 → ").split(" (total ")
        values = json.loads(rolls)
        self.assertEqual(len(values), 2)
        self.assertTrue(all(1 <= v <= 20 for v in values))
        self.assertEqual(total, f"{sum(values)})")
        for field, value in (("count", 0), ("count", 21), ("sides", 1), ("sides", 101)):
            error = await plugin.invoke_tool("roll_dice", call, {field: value})
            self.assertIn(f"{field} must be", error)

    def test_no_project_code_execution_and_safe_publication(self):
        canary = self.cwd / "executed"
        snippet = f"\nfrom pathlib import Path\nPath({str(canary)!r}).touch()\n"
        with (self.root / "main.py").open("a", encoding="utf-8") as f:
            f.write(snippet)
        for file in ("sitecustomize.py", "yaml.py", "check.py"):
            (self.root / file).write_text(snippet, encoding="utf-8")
        self.env.update(PYTHONPATH=str(self.root), VIRTUAL_ENV=str(self.root / ".venv"))
        self.cli("check", cwd=self.root)
        self.cli("pack", "--dry-run", cwd=self.root)
        self.assertFalse((self.root / "dist").exists())
        first = self.cli("pack", cwd=self.root)["package"]
        self.cli("pack", cwd=self.root, code=9)
        again = self.cli("pack", "--force", cwd=self.root)["package"]
        self.assertEqual(first["sha256"], again["sha256"])
        with zipfile.ZipFile(first["path"]) as package:
            self.assertIn("metadata.yaml", package.namelist())
            self.assertIsNone(package.testzip())
        (self.root / "README.md").unlink()
        self.cli("check", "--strict", cwd=self.root, code=20)
        (self.root / "main.py").unlink()
        error = self.cli("pack", "--force", cwd=self.root, stream=True, code=20)
        self.assertEqual(error["data"]["diagnostics"][0]["code"], "entrypoint.missing")
        self.assertFalse(canary.exists())

    async def test_runner(self):
        with (self.root / "main.py").open("a", encoding="utf-8") as f:
            f.write(
                "\nimport os\nfrom pathlib import Path\n"
                'assert "ASTRBOT_RUNNER_TOKEN" not in os.environ\n'
                'Path(__file__).with_suffix(".loaded").touch()\n'
            )
        for token in (None, secrets.token_hex(32)):
            with self.subTest(authenticated=bool(token)):
                await self.exercise_listener(token)

    async def exercise_listener(self, token):
        loaded = self.root / "main.loaded"
        loaded.unlink(missing_ok=True)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        url = f"ws://127.0.0.1:{port}"
        env = self.env.copy()
        if token:
            env["ASTRBOT_RUNNER_TOKEN"] = token
        proc = await asyncio.create_subprocess_exec(
            binary,
            "dev",
            "plugin",
            "run",
            "--port",
            str(port),
            "--json-stream",
            cwd=self.root,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )

        def connect(secret):
            headers = {"Authorization": f"Bearer {secret}"} if secret else {}
            return websockets.connect(url, additional_headers=headers, proxy=None)

        try:
            startup = bytearray()
            async with asyncio.timeout(90):
                while line := await proc.stdout.readline():
                    startup.extend(line)
                    frame = json.loads(line)
                    if frame["type"] == "diagnostic" and url in frame["data"]["message"]:
                        break
                else:
                    self.fail(f"Runner exited before announcing its listener: {startup}")
            async with asyncio.timeout(20):
                async with connect(token) as first:
                    if token:
                        for invalid in (None, "wrong-token"):
                            with self.assertRaises(InvalidStatus) as rejected:
                                await connect(invalid)
                            self.assertEqual(rejected.exception.response.status_code, 401)
                    with self.assertRaises(InvalidStatus) as duplicate:
                        await connect(token)
                    self.assertEqual(duplicate.exception.response.status_code, 409)
                    transport = WebSocketTransport(first)
                    await transport.write(encode_frame(RequestFrame("preview", "describe")))
                    manifest = decode_frame(await transport.read())
                    self.assertIsInstance(manifest, ResponseFrame)
                    self.assertEqual(manifest.result["name"], "astrbot_plugin_nailong")
                    self.assertFalse(loaded.exists(), "describe must not execute plugin code")
                    client = WSPluginClient(transport)
                    handshake = await client.start()
                    self.assertTrue(loaded.exists())
                    self.assertEqual(handshake.name, manifest.result["name"])
                    self.assertEqual(len(handshake.handlers), 1)
                    results = [r async for r in client.invoke(handshake.handlers[0].id, event())]
                    self.assertEqual(results[0].message.text, "Hello, 开发者!")
                    await client.close()
                # Closing the plugin session must leave the same listener alive.
                async with connect(token) as second:
                    client = WSPluginClient(WebSocketTransport(second))
                    self.assertEqual((await client.start()).name, handshake.name)
                    await client.close()
            if os.name == "posix":
                proc.send_signal(signal.SIGINT)
            else:
                proc.terminate()
            out, err = await asyncio.wait_for(proc.communicate(), 10)
            out = startup + out
            if token:
                self.assertNotIn(token.encode(), out + err)
            frames = [json.loads(line) for line in out.splitlines()]
            if os.name == "posix":
                self.assertEqual(proc.returncode, 130, (out, err))
                self.assertEqual(frames[-1]["type"], "result")
                self.assertEqual(sum(f["type"] in ("error", "result") for f in frames), 1)
        finally:
            if proc.returncode is None:
                proc.terminate()
                try:
                    await asyncio.wait_for(proc.wait(), 5)
                except TimeoutError:
                    proc.kill()
                    await proc.wait()


if __name__ == "__main__":
    binary = Path(sys.argv.pop(1)).resolve()
    if os.name == "nt":
        binary = binary.with_suffix(".exe")
    unittest.main()
