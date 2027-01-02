"""Experimental stdio language server for one AstrBot SDK plugin."""

import asyncio
import inspect
import logging
import os
import re
import sys
from pathlib import Path

from astrbot_plugin import hooks, lifecycle, on
from astrbot_plugin.registration import HandlerKind, HandlerSpec
from astrbot_plugin.runtime.metadata import METADATA_FILENAMES
from lsprotocol import types as lsp
from pygls import uris
from pygls.lsp.server import LanguageServer

# -I excludes both the working directory and the script directory. Add only
# the private directory populated by astr, never the plugin under inspection.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from check import CONTEXT_CALLS, HOOK_STAGES, check
from handlers import HandlerSite

# Rust canonicalization on Windows adds a verbatim prefix. LSP file URIs
# use ordinary drive letters or UNC paths.
project = sys.argv[1]
if os.name == "nt":
    project = project.replace("\\\\?\\UNC\\", "\\\\", 1).removeprefix("\\\\?\\")
root = Path(project)
server = LanguageServer("astr-plugin", "0.1.0")
published = set()
pending = None

SEVERITY = {
    "error": lsp.DiagnosticSeverity.Error,
    "warning": lsp.DiagnosticSeverity.Warning,
    "info": lsp.DiagnosticSeverity.Information,
}
DECORATOR = re.compile(r"^\s*@(\w+(?:\.\w+)?)\.(\w*)")
ENTRYPOINT = re.compile(r"^\s*entrypoint\s*:")
LIFECYCLE = {
    "startup": "Initialize the plugin before it receives calls.",
    "config_changed": "Handle changes after the Runner replaces self.config.",
    "shutdown": "Clean up when the plugin stops or reloads.",
}


def decorators():
    """Derive names and grants from the same SDK as the checker."""
    names = {stage: name for name, stage in HOOK_STAGES.items()}
    for kind in HandlerKind:
        group, _, name = kind.value.partition(".")
        if group == "hook":
            group, name, module = "hooks", names.get(name, name), hooks
        elif group == "lifecycle":
            module = lifecycle
        else:
            group, name, module = "on", group, on
        factory = getattr(module, name)
        if group == "lifecycle":
            usage, description = "", LIFECYCLE[name]
        else:
            usage = str(
                inspect.signature(factory).replace(
                    return_annotation=inspect.Signature.empty
                )
            )
            description = (inspect.getdoc(factory) or "").split("\n\n")[0]
        grant = HandlerSpec(kind).required_capability
        detail = f"@{group}.{name}{usage}"
        docs = f"```python\n{detail}\n```\n\n{description}"
        if grant:
            docs += f"\n\nRequired capability: `{grant}`"
        yield (
            (group, name),
            (detail, lsp.MarkupContent(lsp.MarkupKind.Markdown, docs), grant),
        )


DECORATORS = dict(decorators())
GRANTS = sorted(
    set(CONTEXT_CALLS.values()) | {g for _, _, g in DECORATORS.values() if g}
)


def documents():
    """Map open file URLs to the project's paths without loading arbitrary URIs."""
    result = {}
    workspace = server.workspace.root_path
    for doc in server.workspace.text_documents.values():
        if not doc.uri.startswith("file:"):
            continue
        path = Path(doc.path)
        if ".." in path.parts:
            continue
        if path.is_relative_to(root):
            result[path] = doc
        elif (
            workspace
            and path.is_relative_to(workspace)
            and Path(workspace).resolve() == root
        ):
            # The editor may have opened the project through a symlink.
            result[root / path.relative_to(workspace)] = doc
    return result


def manifest(docs):
    for name in METADATA_FILENAMES:
        candidate = root / name
        if candidate in docs or candidate.is_file():
            return candidate
    return root / METADATA_FILENAMES[0]


def span(line, text, first=0, last=None):
    units = server.workspace.position_codec.client_num_units
    return lsp.Range(
        lsp.Position(line, units(text[:first])),
        lsp.Position(line, units(text[:last])),
    )


def location(issue, docs, metadata):
    path = root / issue["path"]
    line = max(0, (issue["line"] or 1) - 1)
    if path.name in METADATA_FILENAMES or (path not in docs and not path.is_file()):
        path = metadata
    doc = docs.get(path)
    if not doc or not doc.lines:
        return path, span(line, "")
    lines = doc.lines
    if path == metadata and issue["code"] == "entrypoint.missing":
        line = next((i for i, text in enumerate(lines) if ENTRYPOINT.match(text)), 0)
    line = min(line, len(lines) - 1)
    text = lines[line].rstrip()
    return path, span(line, text, len(text) - len(text.lstrip()))


def report(docs):
    return check(root, {path: doc.source for path, doc in docs.items()})


def validate():
    global pending, published
    pending = None
    docs = documents()
    metadata = manifest(docs)
    findings = {}
    try:
        for issue in report(docs)["diagnostics"]:
            path, region = location(issue, docs, metadata)
            findings.setdefault(path, []).append(
                lsp.Diagnostic(
                    range=region,
                    severity=SEVERITY[issue["severity"]],
                    code=issue["code"],
                    source="astr",
                    message=f"{issue['message']}\n{issue['hint']}",
                )
            )
    except Exception:
        # Invalid intermediate edits must not bring down the editor process.
        logging.getLogger(__name__).exception("Could not check the plugin")
        findings[metadata] = [
            lsp.Diagnostic(
                range=span(0, ""),
                source="astr",
                severity=lsp.DiagnosticSeverity.Warning,
                message="Plugin check failed. See the language server output for details.",
            )
        ]

    current = {}
    for path, issues in findings.items():
        doc = docs.get(path)
        uri = doc.uri if doc else uris.from_fs_path(str(path))
        current[uri] = lsp.PublishDiagnosticsParams(
            uri=uri, diagnostics=issues, version=doc.version if doc else None
        )
    for uri in published - current.keys():
        server.text_document_publish_diagnostics(lsp.PublishDiagnosticsParams(uri, []))
    for params in current.values():
        server.text_document_publish_diagnostics(params)
    published = set(current)


def schedule(*_):
    global pending
    if pending:
        pending.cancel()
    pending = asyncio.get_running_loop().call_later(0.25, validate)


for event in (
    lsp.INITIALIZED,
    lsp.TEXT_DOCUMENT_DID_OPEN,
    lsp.TEXT_DOCUMENT_DID_CHANGE,
    lsp.TEXT_DOCUMENT_DID_SAVE,
    lsp.TEXT_DOCUMENT_DID_CLOSE,
    lsp.WORKSPACE_DID_CHANGE_WATCHED_FILES,
):
    server.feature(event)(schedule)


@server.feature(lsp.SHUTDOWN)
def shutdown(*_):
    if pending:
        pending.cancel()


def cursor(params):
    for path, doc in documents().items():
        if doc.uri == params.text_document.uri:
            break
    else:
        return None, "", 0
    if params.position.line >= len(doc.lines):
        return None, "", 0
    position = server.workspace.position_codec.position_from_client_units(
        doc.lines, params.position
    )
    return path, doc.lines[position.line].rstrip("\r\n"), position.character


@server.feature(
    lsp.TEXT_DOCUMENT_COMPLETION,
    lsp.CompletionOptions(trigger_characters=[".", ":"]),
)
def complete(params: lsp.CompletionParams):
    path, line, column = cursor(params)
    if not path:
        return []
    prefix = line[:column]
    if path.name in METADATA_FILENAMES:
        match = re.match(r"^\s*(?:-\s*)?id:\s*([a-z.\d]*)$", prefix)
        if not match:
            return []
        # Replace the whole dotted id even when completing in the middle.
        region = span(
            params.position.line,
            line,
            match.start(1),
            column + len(re.match(r"[a-z.\d]*", line[column:])[0]),
        )
        return [
            lsp.CompletionItem(
                label=grant,
                kind=lsp.CompletionItemKind.Value,
                text_edit=lsp.TextEdit(region, grant),
            )
            for grant in GRANTS
            if grant.startswith(match[1])
        ]
    if path.suffix != ".py":
        return []
    match = DECORATOR.fullmatch(prefix)
    if not match:
        return []
    client = server.client_capabilities.text_document
    items = client and client.completion and client.completion.completion_item
    snippets = items and items.snippet_support
    doc = documents()[path]
    site = HandlerSite(doc.lines, params.position.line)
    target = site.group(match[1])
    bare = not line[column:].strip()
    results = []
    for (group, name), (detail, docs, _) in DECORATORS.items():
        if group != target or not name.startswith(match[2]):
            continue
        item = lsp.CompletionItem(
            label=name,
            kind=lsp.CompletionItemKind.Function,
            detail=detail,
            documentation=docs,
        )
        namespace, text = site.complete(
            item, group, match[1], snippets=snippets, bare=bare
        )
        if namespace != match[1]:
            item.filter_text = f"{match[1]}.{name}"
            item.text_edit = lsp.TextEdit(
                span(params.position.line, line, match.start(1), column),
                f"{namespace}.{text}",
            )
        else:
            item.insert_text = text
        results.append(item)
    return results


@server.feature(lsp.TEXT_DOCUMENT_HOVER)
def hover(params: lsp.HoverParams):
    path, line, column = cursor(params)
    if not path or path.suffix != ".py":
        return None
    match = DECORATOR.match(line)
    if match and match.start(1) <= column <= match.end(2):
        site = HandlerSite(documents()[path].lines, params.position.line)
        item = DECORATORS.get((site.group(match[1]), match[2]))
        if item:
            return lsp.Hover(
                item[1], span(params.position.line, line, match.start(1), match.end(2))
            )
    return None


@server.feature(lsp.TEXT_DOCUMENT_DEFINITION)
def definition(params: lsp.DefinitionParams):
    path, line, _ = cursor(params)
    docs = documents()
    if path != manifest(docs) or not ENTRYPOINT.match(line):
        return None
    result = report(docs)
    if "entrypoint_line" not in result:
        return None
    target = root / result["entrypoint_path"]
    uri = docs[target].uri if target in docs else uris.from_fs_path(str(target))
    return lsp.Location(uri, span(result["entrypoint_line"] - 1, ""))


if __name__ == "__main__":
    server.start_io()
