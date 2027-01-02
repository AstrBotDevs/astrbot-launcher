"""Create CLI-only release assets without reading or changing Tauri's latest.json."""

import base64
import hashlib
import json
import os
import re
import subprocess
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGETS = {
    "aarch64-apple-darwin": "cli-darwin-aarch64",
    "x86_64-apple-darwin": "cli-darwin-x86_64",
    "x86_64-unknown-linux-gnu": "cli-linux-x86_64",
    "aarch64-unknown-linux-gnu": "cli-linux-aarch64",
    "x86_64-pc-windows-msvc": "cli-windows-x86_64",
    "aarch64-pc-windows-msvc": "cli-windows-aarch64",
}


def check_version(tag):
    cargo = tomllib.loads((ROOT / "src-tauri/Cargo.toml").read_text())
    version = cargo["workspace"]["package"]["version"]
    for path in ("src-tauri/tauri.conf.json", "package.json"):
        if json.loads((ROOT / path).read_text())["version"] != version:
            raise ValueError(f"{path} does not match workspace version {version}")
    if tag != f"v{version}":
        raise ValueError(f"Expected release tag v{version}, got {tag}")
    return version


def verify_signature(archive, public_key):
    signature = archive.with_suffix(".gz.sig").read_text().strip()
    with tempfile.TemporaryDirectory() as tmp:
        sig = Path(tmp, "archive.minisig")
        sig.write_bytes(base64.b64decode(signature, validate=True))
        subprocess.run(
            ["minisign", "-V", "-q", "-P", public_key, "-x", sig, "-m", archive],
            check=True,
        )
    return signature


def prepare(dist, release, version, public_key):
    protocol = (ROOT / "src-tauri/crates/astr-cli-lib/src/ipc/protocol.rs").read_text()
    match = re.search(r"pub const PROTOCOL_VERSION: u32 = (\d+);", protocol)
    if not match:
        raise ValueError("Missing PROTOCOL_VERSION")

    expected = {f"astr-{target}.tar.gz" for target in TARGETS}
    actual = {item.name for item in dist.glob("*.tar.gz")}
    if actual != expected:
        raise ValueError(f"Missing or unexpected CLI archives: {expected ^ actual}")

    platforms = {}
    values = {"release": release, "version": version}
    for target, key in TARGETS.items():
        archive = dist / f"astr-{target}.tar.gz"
        signature = verify_signature(archive, public_key)
        with archive.open("rb") as f:
            values[target] = hashlib.file_digest(f, "sha256").hexdigest()
        platforms[key] = {
            "url": f"{release}/{archive.name}",
            "signature": signature,
            "protocol_version": int(match[1]),
        }

    # The installer pins the digest of each verified archive. A second download
    # of a checksum from a mutable latest URL could cross a release boundary.
    for name in ("install.sh", "install.ps1"):
        template = (ROOT / "scripts" / f"{name}.in").read_text()
        script = re.sub(r"@([a-z0-9_-]+)@", lambda m: values[m[1]], template)
        (dist / name).write_text(script)
    manifest = {"version": version, "platforms": platforms}
    (dist / "astr.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    tag = os.environ["GITHUB_REF_NAME"]
    repo = os.environ["GITHUB_REPOSITORY"]
    conf = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())
    public_key = (
        base64.b64decode(conf["plugins"]["updater"]["pubkey"]).decode().splitlines()[1]
    )
    prepare(
        Path("cli-dist"),
        f"https://github.com/{repo}/releases/download/{tag}",
        check_version(tag),
        public_key,
    )
