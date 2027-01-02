"""Plan and atomically publish a reproducible AstrBot SDK plugin archive."""

import hashlib
import os
import re
import shutil
import stat
import tempfile
import unicodedata
import zipfile
from pathlib import Path
from urllib.parse import urlsplit

from packaging.requirements import InvalidRequirement, Requirement

from check import check

MIB = 1024 * 1024
IGNORE_DIRS = {
    ".git",
    ".hg",
    ".svn",
    ".idea",
    ".vscode",
    ".venv",
    "venv",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    ".cache",
    ".uv",
    ".astr",
    ".ssh",
    ".aws",
    ".gnupg",
    ".direnv",
    "sdk_bridge_backups",
}
ROOT_ONLY = {"dist", "build", "tests", ".github", "logs", "data", "htmlcov"}
IGNORE_FILES = {
    ".git",
    ".gitignore",
    ".gitattributes",
    ".ds_store",
    "thumbs.db",
    ".coverage",
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    ".python-version",
    ".pre-commit-config.yaml",
    "pyrightconfig.json",
    "ruff.toml",
    "pytest.ini",
    ".editorconfig",
    ".netrc",
    ".pypirc",
    ".npmrc",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "sdk_bridge_external.json",
    ".envrc",
    ".env",
    "credentials",
    "token",
    "secrets",
}
SECRET_FILE = re.compile(r"(^|[._-])(tokens?|secrets?|credentials?|private[-_]key)([._-]|$)")
BAD_NAME = re.compile(
    r'[<>:"\\|?*\x00-\x1f]|[. ]$|^(?:con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[1-9¹²³]) *(?:\.|$)',
    re.IGNORECASE,
)


class PackageError(ValueError):
    def __init__(self, path, reason, hint="Remove or rename this entry before packaging."):
        super().__init__(reason)
        self.path = str(path)
        self.hint = hint


def wheels(dependencies):
    result = set()
    for item in dependencies:
        try:
            ref = Requirement(item).url
        except InvalidRequirement:
            ref = item
        if ref and urlsplit(ref).scheme in ("", "file"):
            result.add(Path(urlsplit(ref).path).as_posix())
    return result


def exclusion(path, is_dir, local_wheels, output):
    name = path.name.casefold()
    rel = path.as_posix()
    if path == output:
        return "package output"
    if is_dir:
        if name in IGNORE_DIRS or name.endswith(".egg-info"):
            return "development directory"
        if (
            len(path.parts) == 1
            and name in ROOT_ONLY
            and (
                name not in ("dist", "build")
                or not any(w.startswith(rel + "/") for w in local_wheels)
            )
        ):
            return "project output or development directory"
        return None
    if (
        name.startswith("sdk_bridge_external.json")
        or name in IGNORE_FILES
        or name.endswith((".pyc", ".pyo", ".log", ".tmp", ".swp"))
    ):
        return "local or development file"
    if (
        name.startswith(".env.")
        or name.endswith((".env", ".key", ".pem", ".p12", ".pfx"))
        or (SECRET_FILE.search(name) and path.suffix.lower() not in {".py", ".pyi"})
    ):
        return "possible credential"
    if rel in local_wheels:
        return None
    if path.parts[0].lower() in ("dist", "build") or name.endswith((".zip", ".whl", ".astr")):
        return "build artifact"
    return None


def plan(root, output, local_wheels):
    files, excluded, seen = [], [], {}
    size = 0

    def walk(directory):
        nonlocal size
        for source in sorted(directory.iterdir()):
            path = source.relative_to(root)
            rel = path.as_posix()
            info = source.lstat()
            if stat.S_ISLNK(info.st_mode) or source.is_junction():
                raise PackageError(rel, "Symbolic links and junctions cannot be packaged.")
            is_dir = stat.S_ISDIR(info.st_mode)
            if not is_dir and not stat.S_ISREG(info.st_mode):
                raise PackageError(rel, "Only regular files are allowed.")
            reason = exclusion(path, is_dir, local_wheels, output)
            if reason:
                excluded.append({"path": rel + ("/" if is_dir else ""), "reason": reason})
                continue
            if (
                len(path.parts) > 64
                or len(rel) > 1024
                or BAD_NAME.search(path.name)
                or os.fsencode(rel).decode("utf-8", "ignore") != rel
            ):
                raise PackageError(rel, "Unsafe or overly long archive path.")
            key = unicodedata.normalize("NFC", rel).casefold()
            if key in seen:
                raise PackageError(rel, f"Archive path conflicts with {seen[key]}.")
            seen[key] = rel
            if is_dir:
                walk(source)
                continue
            size += info.st_size
            if info.st_size > 256 * MIB or size > 1024 * MIB or len(files) >= 50_000:
                raise PackageError(rel, "Archive exceeds Core's size or file count limit.")
            files.append({"path": rel, "bytes": info.st_size})

    walk(root)
    files.sort(key=lambda f: f["path"])
    included = {f["path"] for f in files}
    for missing in sorted(local_wheels - included):
        raise PackageError(
            missing, "Required wheel would be excluded.", "Move the wheel to vendor/."
        )
    return files, excluded, size


def build(root, files, dest):
    with zipfile.ZipFile(dest, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for item in files:
            name = item["path"]
            info = zipfile.ZipInfo(name)  # fixed ZIP epoch, independent of source mtime
            info.create_system = 3
            info.external_attr = (stat.S_IFREG | 0o644) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            path = root / name
            if path.resolve(strict=True) != path or not path.is_file():
                raise PackageError(name, "Source changed while packaging.")
            with path.open("rb") as src, archive.open(info, "w") as target:
                remaining = item["bytes"]
                while remaining:
                    chunk = src.read(min(remaining, MIB))
                    if not chunk:
                        raise PackageError(name, "File shrank while packaging.")
                    target.write(chunk)
                    remaining -= len(chunk)
                if src.read(1):
                    raise PackageError(name, "File grew while packaging.")


def verify(dest, report):
    # Only extract paths created by build() above. Reading each member through
    # EOF also checks its CRC before the artifact can replace an existing ZIP.
    with tempfile.TemporaryDirectory() as tmp, zipfile.ZipFile(dest) as archive:
        root = Path(tmp)
        for info in archive.infolist():
            path = root / info.filename
            path.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(info) as src, path.open("xb") as target:
                shutil.copyfileobj(src, target)
        checked = check(root)
        for issue in checked["diagnostics"]:
            if issue["severity"] == "error" or (
                issue["severity"] == "warning" and report["strict"]
            ):
                raise PackageError(issue["path"], "Archive: " + issue["message"], issue["hint"])
        for key in (
            "plugin_id",
            "version",
            "entrypoint",
            "dependencies",
            "config_schema",
            "counts",
        ):
            if checked.get(key) != report.get(key):
                raise PackageError(
                    key,
                    "The package is missing required plugin content.",
                    "Move required files outside excluded directories.",
                )


def package(root, report, args):
    version = report["version"]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._+-]{0,127}", version):
        raise PackageError(
            "metadata.yaml", "Unsafe version in package filename.", "Use a version such as 0.1.0."
        )
    filename = report["name"].replace("_", "-") + "-" + version + ".zip"
    directory = args.out_dir.resolve()
    dest = directory / filename
    output = directory.relative_to(root) if directory.is_relative_to(root) else None
    # dist/ may also contain a local wheel required by the plugin.
    if output == Path("dist"):
        output = None
    files, excluded, size = plan(root, output, wheels(report["dependencies"]))
    required = {report.get("entrypoint_path"), report.get("config_schema")} - {None}
    for missing in sorted(required - {item["path"] for item in files}):
        raise PackageError(
            missing, "Required resource would be excluded.", "Move it outside ignored directories."
        )
    result = {
        "path": str(dest),
        "dry_run": args.dry_run,
        "entries": len(files),
        "source_bytes": size,
    }
    if args.dry_run:
        return dict(result, included=files, excluded=excluded)

    directory.mkdir(parents=True, exist_ok=True)
    if dest.is_symlink() or (dest.exists() and (not args.force or not dest.is_file())):
        raise FileExistsError(f"{dest} exists. Use --force to replace an existing regular package.")
    with tempfile.NamedTemporaryFile(
        dir=directory, prefix=".astr-", suffix=".tmp", delete=False
    ) as f:
        temp = Path(f.name)
    try:
        build(root, files, temp)
        verify(temp, report)
        with temp.open("rb") as stream:
            result.update(
                bytes=temp.stat().st_size, sha256=hashlib.file_digest(stream, "sha256").hexdigest()
            )
        if args.force:
            os.replace(temp, dest)
        else:
            os.link(temp, dest)  # atomic, never clobber a concurrent publisher
    except zipfile.BadZipFile as exc:
        raise PackageError(dest, "ZIP verification failed.") from exc
    finally:
        temp.unlink(missing_ok=True)
    return result
