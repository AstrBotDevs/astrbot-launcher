"""Build local LSP edits for SDK decorators without importing the plugin."""

import ast
import re
from collections import defaultdict

from lsprotocol import types as lsp

from check import _imports

# Parameters are those passed to each callback, not the decorator factory.
# Unqualified type names below are resolved against the open document.
PARAMETERS = {
    "command": "event: MessageEvent",
    "message": "event: MessageEvent",
    "button_action": "event: MessageEvent",
    "ui_action": "event: MessageEvent",
    "tool": "text: str",
    "llm_request": "request: hooks.LLMRequest",
    "llm_chunk": "chunk: ChatChunk",
    "llm_response": "response: hooks.LLMResponse",
    "before_tool_call": "call: hooks.ToolCall",
    "after_tool_call": "result: hooks.ToolResult",
    "before_message_send": "result: hooks.MessageResult",
    "after_message_send": "event: MessageEvent | None",
    "agent_start": "event: MessageEvent | None",
    "agent_end": "end: hooks.AgentEnd",
    "waiting_llm_request": "event: MessageEvent | None",
    "plugin_error": "error: hooks.PluginError",
    "plugin_loaded": "plugin: PluginInfo",
    "plugin_unloaded": "plugin: PluginInfo",
    "startup": "",
    "config_changed": "event: lifecycle.ConfigChangedEvent[dict[str, object]]",
    "shutdown": "event: lifecycle.ShutdownEvent",
}
TYPE_MODULES = {
    "MessageEvent": "astrbot_plugin",
    "ChatChunk": "astrbot_plugin.llm",
    "PluginInfo": "astrbot_plugin.context",
    "ViewResult": "astrbot_plugin.chatui",
}
RETURNS = {
    "command": ("str", 'return "Hello!"'),
    "button_action": ("str", 'return "OK"'),
    "ui_action": ("ViewResult", "return event.view_result(data={})"),
    "tool": ("str", "return text"),
}
ARGUMENTS = {
    "command": '"${1:hello}"',
    "tool": 'name="${1:echo}", description="${2:Echo the input text.}"',
    "button_action": '"${1:button_action}"',
    "ui_action": '"${1:ui_action}"',
}


def _available(name, occupied):
    candidate = name
    index = 1
    while candidate in occupied:
        index += 1
        candidate = f"{name}_{index}"
    return candidate


def _bound_names(nodes):
    for node in nodes:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            yield node.name
        elif isinstance(node, (ast.Assign, ast.AnnAssign)):
            for target in ast.walk(node):
                if isinstance(target, ast.Name) and isinstance(target.ctx, ast.Store):
                    yield target.id


class HandlerSite:
    """Analyze the incomplete decorator once per completion request."""

    def __init__(self, lines, row):
        self.lines = lines
        self.indent = re.match(r"[ \t]*", lines[row])[0]
        self.imports = {}
        self.occupied = set()
        self.generate = False
        self.module = None
        # A bare '@hooks.' is invalid Python. A pass at the same indentation
        # lets the AST tell us whether the line belongs directly to a class.
        source = list(lines)
        source[row] = self.indent + "pass\n"
        try:
            tree = ast.parse("".join(source))
        except (SyntaxError, ValueError, RecursionError):
            return

        self.module = tree
        before = [node for node in tree.body if node.lineno <= row]
        self.imports = _imports(ast.Module(body=before, type_ignores=[]))
        self.occupied = set(self.imports) | set(_bound_names(tree.body))
        for node in ast.walk(tree):
            if isinstance(node, ast.ClassDef) and any(
                isinstance(stmt, ast.Pass) and stmt.lineno == row + 1
                for stmt in node.body
            ):
                self.occupied.update(_bound_names(node.body))
                following = next(
                    (
                        line
                        for line in lines[row + 1 :]
                        if line.strip() and not line.lstrip().startswith("#")
                    ),
                    "",
                )
                # Adding a decorator to an existing method must not create a
                # second method or consume the user's existing decorators.
                self.generate = not re.match(
                    re.escape(self.indent) + r"(?:@|(?:async\s+)?def\s)", following
                )
                break

    def group(self, qualifier):
        base, dot, tail = qualifier.partition(".")
        resolved = self.imports.get(base, base) + dot + tail
        name = resolved.removeprefix("astrbot_plugin.")
        return name if name in ("on", "hooks", "lifecycle") else None

    def _import_edit(self, missing):
        if not missing or self.module is None:
            return []
        # Insert after the module docstring, future statements and leading
        # imports. Never rewrite existing comments or parenthesized imports.
        first = self.module.body[0]
        row = (
            min(
                [
                    first.lineno,
                    *(d.lineno for d in getattr(first, "decorator_list", [])),
                ]
            )
            - 1
        )
        edits = []
        for node in self.module.body:
            if (
                isinstance(node, ast.ImportFrom)
                and not node.level
                and node.module in missing
            ):
                # A plain one-line import is safe to extend. Preserve comments,
                # aliases, multiline imports and statements sharing one line.
                line = self.lines[node.lineno - 1].rstrip("\r\n")
                prefix = f"from {node.module} import "
                existing = [alias.name for alias in node.names]
                if (
                    line.isascii()
                    and line == prefix + ", ".join(existing)
                    and "*" not in existing
                ):
                    merged = prefix + ", ".join(
                        sorted(set(existing) | missing[node.module])
                    )
                    if len(merged) <= 88:
                        region = lsp.Range(
                            lsp.Position(node.lineno - 1, 0),
                            lsp.Position(node.lineno - 1, len(line)),
                        )
                        edits.append(lsp.TextEdit(region, merged))
                        del missing[node.module]
            if isinstance(node, (ast.Import, ast.ImportFrom)) or (
                node is first and ast.get_docstring(self.module) is not None
            ):
                row = node.end_lineno
            else:
                break
        statements = []
        for module, symbols in sorted(missing.items()):
            names = ", ".join(sorted(symbols))
            statements.append(
                f"from {module} import {names}" if module else f"import {names}"
            )
        eol = "\r\n" if self.lines[0].endswith("\r\n") else "\n"
        pos = lsp.Position(row, 0)
        if statements:
            edits.append(lsp.TextEdit(lsp.Range(pos, pos), eol.join(statements) + eol))
        return edits

    def complete(self, item, group, qualifier, *, snippets, bare):
        name = item.label
        missing = defaultdict(set)
        aliases = {value: key for key, value in self.imports.items()}

        def reference(symbol):
            module = TYPE_MODULES.get(symbol, "astrbot_plugin")
            qualified = f"{module}.{symbol}"
            if qualified in aliases:
                return aliases[qualified]
            if module in aliases:
                return f"{aliases[module]}.{symbol}"
            local = _available(symbol, self.occupied)
            missing[module].add(symbol if symbol == local else f"{symbol} as {local}")
            return local

        if (
            qualifier.startswith("astrbot_plugin.")
            and "astrbot_plugin" not in self.imports
        ):
            missing[""].add("astrbot_plugin")
            aliases["astrbot_plugin"] = "astrbot_plugin"
        namespace = reference(group)
        text = name
        if bare and group != "lifecycle":
            args = ARGUMENTS.get(name, "")
            if not snippets:
                args = re.sub(r"\$\{\d+:([^}]*)\}", r"\1", args)
            text += f"({args})"
        if bare and self.generate and name in PARAMETERS:
            param = PARAMETERS[name].replace(group + ".", namespace + ".")
            result, body = RETURNS.get(name, ("None", "pass"))
            if param:
                annotation = param.split(": ", 1)[1].split(" ", 1)[0]
                if annotation in TYPE_MODULES:
                    param = param.replace(annotation, reference(annotation))
            if result in TYPE_MODULES:
                result = reference(result)
            method = _available("handle_" + name, self.occupied)
            if snippets:
                stop = 3 if name == "tool" else 2 if name in ARGUMENTS else 1
                method = f"${{{stop}:{method}}}"
                body = "${0:" + body.replace("}", "\\}") + "}"
            params = f"self, {param}" if param else "self"
            unit = "\t" if self.indent.startswith("\t") else self.indent
            text += f"\n{self.indent}async def {method}({params}) -> {result}:\n{self.indent}{unit}{body}"
            item.insert_text_mode = lsp.InsertTextMode.AsIs
        if snippets and bare:
            item.insert_text_format = lsp.InsertTextFormat.Snippet
        item.additional_text_edits = self._import_edit(missing) or None
        return namespace, text
