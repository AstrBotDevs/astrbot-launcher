"""Private, JSON-only entry point launched by astr in isolated Python mode."""

import argparse
import json
import sys
from pathlib import Path

# Python -I deliberately removes the script directory and working directory.
# Only add the temporary directory populated from the trusted CLI binary.
sys.path.insert(0, str(Path(__file__).resolve().parent))

from check import check
from pack import PackageError, package, wheels


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--out-dir", type=Path)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--strict", action="store_true")
    args = parser.parse_args()
    report = check(args.root)
    if report["ok"]:
        report["wheel_paths"] = sorted(wheels(report["dependencies"]))
    diagnostics = report["diagnostics"]
    report["strict"] = args.strict
    report["warnings"] = sum(d["severity"] == "warning" for d in diagnostics)
    if args.strict and report["warnings"]:
        report["ok"] = False
    if report["ok"] and args.out_dir is not None:
        try:
            report["package"] = package(args.root, report, args)
        except PackageError as exc:
            diagnostics.append(
                {
                    "severity": "error",
                    "code": "package.invalid",
                    "path": exc.path,
                    "line": None,
                    "message": str(exc),
                    "hint": exc.hint,
                    "verification": "static",
                }
            )
            report["ok"] = False
        except OSError as exc:
            return {"io_error": str(exc)}
    report["errors"] = sum(d["severity"] == "error" for d in diagnostics)
    return report


if __name__ == "__main__":
    print(json.dumps(main(), allow_nan=False))
