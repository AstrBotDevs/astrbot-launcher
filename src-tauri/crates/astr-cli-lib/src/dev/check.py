"""Read-only checks for an SDK plugin, run in astr's isolated Python environment.

Only the installed SDK is trusted. Never put the project on sys.path, evaluate
annotations, load entry points, install dependencies or call lifecycle methods.
"""

import ast
import inspect
import json
import re
import tomllib
from importlib.metadata import version
from pathlib import Path
from urllib.parse import urlsplit

import yaml
from astrbot_plugin import hooks, on
from astrbot_plugin.errors import AstrBotSDKError
from astrbot_plugin.registration import HandlerKind, HandlerSpec
from astrbot_plugin.resources import resource_path, scan_skills
from astrbot_plugin.runtime.metadata import METADATA_FILENAMES, parse_metadata
from astrbot_plugin.views import view_manifest
from packaging.requirements import InvalidRequirement, Requirement
from packaging.utils import canonicalize_name, parse_wheel_filename
from packaging.version import Version

# AstrBotConfig._config_schema_to_default_config consumes a field map.
FORM_TYPES = {
    "int": (int,),
    "float": (int, float),
    "bool": (bool,),
    "string": (str,),
    "text": (str,),
    "list": (list,),
    "file": (list,),
    "object": (dict,),
    "template_list": (list,),
    "dict": (dict,),
}
CHECKER_SDK = Version(version("astrbot-plugin-sdk"))
SCALARS = {"str", "int", "float", "bool"}
# Non-default grants used by the pinned PluginContext services. The SDK
# grants storage.kv, assets.transfer, models.inspect and session.locale itself.
CONTEXT_CALLS = {
    "models.chat": "models.chat",
    "models.rerank": "models.rerank",
    "models.embed": "models.embed",
    "models.transcribe": "models.transcribe",
    "models.synthesize": "models.synthesize",
    "models.decision.ask": "models.decision",
    "models.decision.choose": "models.decision",
    "models.decision.yes_no": "models.decision",
    "messages.send": "message.send",
    "sessions.wait": "message.wait",
    "agent.create": "agent.run",
    "agent.run_turn": "agent.run",
    "t2i.html": "render.image",
    "t2i.text": "render.image",
    "plugins.get": "plugin.inspect",
    "plugins.list": "plugin.inspect",
    "plugins.reload": "plugin.reload",
    "personas.get_persona": "persona.read",
    "personas.get_all_personas": "persona.read",
    "personas.resolve_selected_persona": "persona.read",
    "conversations.get_current_conversation_id": "conversation.read",
    "conversations.get_conversation": "conversation.read",
    "conversations.get_conversations": "conversation.read",
    "conversations.get_events": "conversation.read",
    "conversations.new_conversation": "conversation.write",
    "conversations.switch_conversation": "conversation.write",
    "conversations.update_conversation": "conversation.write",
    "conversations.add_message_pair": "conversation.write",
    "conversations.append_message": "conversation.write",
    "conversations.append_plugin_event": "conversation.write",
    "conversations.fork_conversation": "conversation.write",
    "conversations.delete_conversation": "conversation.write",
    "service.provide": "service.provide",
    "service.attach": "service.call",
    "service.require": "service.call",
    "service.probe": "service.call",
    "tools.register": "llm.tool.register",
    "tools.unregister": "llm.tool.register",
    "web.route": "web.route",
}
HOOK_STAGES = {
    "before_tool_call": "tool_call",
    "after_tool_call": "tool_result",
    "before_message_send": "message_result",
    "after_message_send": "message_sent",
}
INPUT_ERRORS = (AstrBotSDKError, ValueError, OSError, RecursionError, OverflowError)


def _file(root, name):
    """Only follow regular, in-project paths, including for optional inputs."""
    path = root
    for part in Path(name).parts:
        if part in ("..", "/") or Path(part).anchor:
            raise ValueError("Expected a project-relative path")
        path /= part
        if path.is_symlink() or path.is_junction():
            raise ValueError(f"Links are not supported in {name}")
    return path


def _binds_name(node, name):
    """Allow imported, conditional, or computed entry points to defer to run."""
    if isinstance(node, (ast.Import, ast.ImportFrom)):
        return any((a.asname or a.name) in (name, "*") for a in node.names)
    if isinstance(node, ast.FunctionDef):
        return node.name == "__getattr__"
    if isinstance(node, (ast.Assign, ast.AnnAssign, ast.If, ast.Try, ast.With, ast.Match)):
        return any(
            isinstance(n, ast.Name)
            and n.id == name
            or isinstance(n, ast.ClassDef)
            and n.name == name
            or isinstance(n, ast.alias)
            and (n.asname or n.name) == name
            for n in ast.walk(node)
        )
    return False


def _fields(schema, parent=""):
    if not isinstance(schema, dict):
        raise TypeError(f"{parent or 'Configuration'} must be a field map")
    for key, field in schema.items():
        if not isinstance(field, dict) or not isinstance(field.get("type"), str):
            raise TypeError(f"Missing field type for {parent}{key}")
        kind = field["type"]
        if kind not in FORM_TYPES:
            raise ValueError(f"Unsupported configuration type for {parent}{key}")
        if kind == "object":
            _fields(field.get("items"), f"{parent}{key}.")
        # JSON booleans and integers are distinct despite bool subclassing int.
        default = field.get("default")
        if default is not None and type(default) not in FORM_TYPES[kind]:
            raise ValueError(f"Default for {parent}{key} must have type {kind}")
        multiple = kind in ("list", "file", "template_list")
        selected = [] if default is None else (default if multiple else [default])
        options = field.get("options", [])
        if not isinstance(options, list):
            raise TypeError(f"Options for {parent}{key} must be an array")
        item_type = kind
        if multiple:
            items = field.get("items")
            item_type = {"file": "string", "template_list": "object"}.get(kind)
            if kind == "list" and isinstance(items, dict) and isinstance(items.get("type"), str):
                item_type = items["type"]
        if item_type in FORM_TYPES and any(
            type(v) not in FORM_TYPES[item_type] for v in selected + options
        ):
            raise ValueError(f"Default or option for {parent}{key} has the wrong value type")
        if options and any(value not in options for value in selected):
            raise ValueError(f"Default for {parent}{key} is not among its options")


def _imports(module):
    """Track direct SDK imports, including aliases, without resolving imports."""
    names = {}
    for node in module.body:
        if isinstance(node, ast.ImportFrom) and not node.level and node.module:
            for alias in node.names:
                names[alias.asname or alias.name] = f"{node.module}.{alias.name}"
        elif isinstance(node, ast.Import):
            for alias in node.names:
                first = alias.name.split(".")[0]
                names[alias.asname or first] = alias.name if alias.asname else first
    return names


def _qualified(node, names):
    if isinstance(node, ast.Name):
        return names.get(node.id, node.id)
    if isinstance(node, ast.Attribute):
        return f"{_qualified(node.value, names)}.{node.attr}"
    return ""


def _annotation(node, names):
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Subscript):
        base = _qualified(node.value, names)
        if base == "typing.Annotated" and isinstance(node.slice, ast.Tuple):
            return _annotation(node.slice.elts[0], names) if node.slice.elts else "?"
        return base + "[]"
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        return "union"
    return _qualified(node, names).split(".")[-1] if node else ""


def _body_nodes(function):
    """Nested generators do not make their enclosing method a generator."""
    pending = list(reversed(function.body))
    while pending:
        node = pending.pop()
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef)):
            yield node
            pending.extend(reversed(list(ast.iter_child_nodes(node))))


def _direct_calls(method):
    """Restrict hard errors to straightforward, unconditional statements."""
    for stmt in method.body:
        if isinstance(stmt, (ast.With, ast.AsyncWith)):
            if isinstance(stmt.items[0].context_expr, ast.Call):
                yield stmt.items[0].context_expr
            break
        if not isinstance(stmt, (ast.Expr, ast.Assign, ast.AnnAssign, ast.Return)):
            break
        value = stmt.value
        if isinstance(value, ast.Await):
            value = value.value
        if isinstance(value, ast.Call):
            yield value
        if isinstance(stmt, ast.Return):
            break


class _ContextCalls(ast.NodeVisitor):
    """Follow explicit SDK context and service aliases within one function."""

    def __init__(self, method, imports, fields):
        self.calls = []
        self.aliases = fields.copy()
        self.assignments = set(method.body)
        args = method.args
        for arg in args.posonlyargs + args.args + args.kwonlyargs:
            annotation = arg.annotation
            if isinstance(annotation, ast.Constant) and isinstance(annotation.value, str):
                base = annotation.value.partition("[")[0].strip()
                first, dot, tail = base.partition(".")
                context_type = imports.get(first, first) + dot + tail
            else:
                if isinstance(annotation, ast.Subscript):
                    annotation = annotation.value
                context_type = _qualified(annotation, imports)
            if context_type in (
                "astrbot_plugin.PluginContext", "astrbot_plugin.context.PluginContext"
            ) or (not annotation and method.name == "__init__" and arg.arg in ("ctx", "context")):
                self.aliases[arg.arg] = ""
        for stmt in method.body:
            self.visit(stmt)

    def resolve(self, expr):
        name = _qualified(expr, {})
        suffix = []
        while name:
            if name in self.aliases:
                return ".".join(filter(None, (self.aliases[name], *reversed(suffix))))
            name, _, attr = name.rpartition(".")
            suffix.append(attr)
        return None

    def visit_Call(self, node):
        path = self.resolve(node.func)
        if path in CONTEXT_CALLS:
            self.calls.append((node, path))
        self.generic_visit(node)

    def visit_Assign(self, node):
        self.visit(node.value)
        value = self.resolve(node.value)
        targets = node.targets if isinstance(node, ast.Assign) else [node.target]
        for target in targets:
            key = _qualified(target, {})
            if key and (isinstance(target, ast.Name) or key.startswith("self.")):
                # A conditional assignment cannot establish a definite alias.
                if value is not None and node in self.assignments:
                    self.aliases[key] = value
                else:
                    self.aliases.pop(key, None)

    def visit_AnnAssign(self, node):
        if node.value is not None:
            self.visit_Assign(node)

    def visit_FunctionDef(self, node):
        # Nested registrations such as @ctx.web.route execute the decorator
        # in the enclosing scope. The nested body has its own bindings.
        for decorator in node.decorator_list:
            self.visit(decorator)

    visit_AsyncFunctionDef = visit_FunctionDef

    def visit_ClassDef(self, node):
        pass

    def visit_Lambda(self, node):
        pass


class _Report:
    def __init__(self, root, buffers):
        self.root = root
        self.buffers = buffers
        self.metadata = None
        self.data = {
            "diagnostics": [],
            "name": "",
            "author": "",
            "version": "",
            "plugin_id": "",
            "required": [],
            "optional": [],
            "dependencies": [],
            "has_sdk": False,
            "counts": dict.fromkeys(
                (
                    "command",
                    "message",
                    "tool",
                    "hook",
                    "lifecycle",
                    "button_action",
                    "ui_action",
                    "view",
                    "skill",
                ),
                0,
            ),
        }

    # Editor buffers use the same validated project paths as disk inputs.
    def has_file(self, path):
        return path in self.buffers or path.is_file()

    def read_text(self, path, encoding="utf-8"):
        if path in self.buffers:
            return self.buffers[path]
        return path.read_text(encoding=encoding)

    def issue(self, code, path, message, hint, line=1, severity="error"):
        self.data["diagnostics"].append(
            {
                "severity": severity,
                "code": code,
                "path": str(path),
                "line": line or 1,
                "message": message,
                "hint": hint,
                "verification": "unverified" if severity == "info" else "static",
            }
        )

    def read_manifest(self):
        path = METADATA_FILENAMES[0]
        try:
            for path in METADATA_FILENAMES:
                file = _file(self.root, path)
                if self.has_file(file):
                    break
            else:
                self.issue(
                    "metadata.missing",
                    METADATA_FILENAMES[0],
                    "No plugin manifest found.",
                    "Add metadata.yaml to the plugin root.",
                )
                return
            size = (
                len(self.buffers[file].encode("utf-8"))
                if file in self.buffers
                else file.stat().st_size
            )
            if size > 1024 * 1024:
                raise ValueError("Plugin metadata exceeds 1 MiB")
            raw = yaml.safe_load(self.read_text(file))
            if not isinstance(raw, dict):
                raise TypeError("Expected a YAML mapping")
            meta = parse_metadata(raw)
            self.data.update(
                name=meta.name,
                author=meta.author,
                version=meta.version,
                plugin_id=meta.plugin_id,
                entrypoint=meta.runtime.entrypoint,
                required=sorted(meta.capabilities.required_ids),
                optional=sorted(meta.capabilities.optional_ids),
            )
            if meta.runtime.language != "python":
                raise ValueError("The SDK Runner currently supports only Python")
            self.manifest_path = path
            self.metadata = meta
        except yaml.YAMLError as exc:
            mark = getattr(exc, "problem_mark", None)
            self.issue(
                "metadata.invalid",
                path,
                "Invalid YAML.",
                "Check the manifest syntax.",
                mark.line + 1 if mark else 1,
            )
        except INPUT_ERRORS + (TypeError, AttributeError) as exc:
            self.issue(
                "metadata.invalid", path, str(exc), "Use SDK schema_version 2 and runtime.api sdk."
            )

    def configuration(self):
        if (
            self.has_file(_file(self.root, "config.schema.json"))
            and self.has_file(_file(self.root, "_conf_schema.json"))
        ):
            self.issue(
                "config.shadowed",
                "_conf_schema.json",
                "Core ignores _conf_schema.json when config.schema.json exists.",
                "Keep config.schema.json or document why the legacy copy is needed.",
                severity="warning",
            )
        for path in ("config.schema.json", "_conf_schema.json"):
            file = _file(self.root, path)
            if self.has_file(file):
                try:
                    _fields(json.loads(self.read_text(file, "utf-8-sig")))
                    self.data["config_schema"] = path
                except (TypeError, ValueError) as exc:
                    self.issue(
                        "config.invalid",
                        path,
                        str(exc),
                        "Use the AstrBot field map format.",
                        getattr(exc, "lineno", 1),
                    )
                break

    def dependencies(self):
        # Match Core's read_dependency_plan. The two files are never merged.
        source = "pyproject.toml"
        pyproject = _file(self.root, source)
        requirements = []
        if self.has_file(pyproject):
            project = tomllib.loads(self.read_text(pyproject)).get("project", {})
            if not isinstance(project, dict) or not isinstance(project.get("dynamic", []), list):
                raise ValueError("Expected a [project] table and a list of dynamic fields")
            if "dependencies" in project.get("dynamic", []):
                raise ValueError("Core does not support dynamic dependencies")
            requirements = project.get("dependencies", [])
            if not isinstance(requirements, list) or not all(
                isinstance(r, str) for r in requirements
            ):
                raise ValueError("project.dependencies must be a list of strings")
        if not requirements:
            source = "requirements.txt"
            file = _file(self.root, source)
            if not self.has_file(file):
                return
            requirements = [
                s.strip()
                for s in self.read_text(file).splitlines()
                if s.strip() and not s.lstrip().startswith("#")
            ]

        for item in requirements:
            item = item.strip()
            if not item or item.startswith("-") or any(c in item for c in "\0\r\n"):
                self.issue(
                    "dependency.invalid",
                    source,
                    "Unsupported dependency or installer flag.",
                    "Declare each package as a separate requirement.",
                )
                continue
            try:
                req = Requirement(item)
            except InvalidRequirement:
                req = None
            ref = req.url if req else item
            sdk_wheel = None
            if ref:
                location = urlsplit(ref)
                if location.scheme in ("", "file"):
                    if location.netloc:
                        raise ValueError("A local wheel must be a project-relative file")
                    if not location.path.endswith(".whl"):
                        self.issue(
                            "dependency.invalid",
                            source,
                            "Invalid dependency.",
                            "Use a PEP 508 requirement or a bundled wheel.",
                        )
                        continue
                    try:
                        resource_path(self.root, location.path)
                    except AstrBotSDKError as exc:
                        self.issue(
                            "dependency.invalid",
                            source,
                            str(exc),
                            "Include a regular wheel file under the project root.",
                        )
                        continue
                filename = Path(location.path).name
                if filename.lower().startswith("astrbot_plugin_sdk-") and filename.endswith(".whl"):
                    _, sdk_wheel, _, _ = parse_wheel_filename(filename)
            if (req is None and sdk_wheel is not None) or (
                req
                and canonicalize_name(req.name) == "astrbot-plugin-sdk"
                and (not req.marker or req.marker.evaluate())
            ):
                self.data["has_sdk"] = True
                incompatible = (sdk_wheel is not None and sdk_wheel != CHECKER_SDK) or (
                    req
                    and req.specifier
                    and not req.specifier.contains(CHECKER_SDK, prereleases=True)
                )
                # Respect plugin-supplied SDK sources and explicit version constraints.
                if ref or incompatible:
                    self.data["custom_sdk"] = True
                if incompatible:
                    self.issue(
                        "dependency.sdk_version",
                        source,
                        f"The declared SDK version differs from checker SDK {CHECKER_SDK}.",
                        "Check compatibility with your target Core and Runner before use.",
                        severity="warning",
                    )
            self.data["dependencies"].append(item)

    def views(self):
        translations = _file(self.root, ".astrbot-plugin/i18n")
        if translations.is_dir():
            for file in translations.iterdir():
                if file.suffix.lower() == ".json":
                    _file(self.root, file.relative_to(self.root))
        manifest = view_manifest(self.root, self.metadata.pages, digests=True)
        found = {page["name"] for page in manifest["pages"]}
        self.data["counts"]["view"] = len(found)
        for view in self.metadata.pages:
            name = view.get("name")
            if not isinstance(name, str) or name not in found:
                self.issue(
                    "view.missing",
                    "metadata.yaml",
                    f"View {name!r} has no entry.",
                    "Provide views/<name>/index.html.",
                )
            elif view.get("icon") and name not in manifest["icons"]:
                self.issue(
                    "view.icon",
                    "metadata.yaml",
                    f"Invalid icon for {name}.",
                    "Check the relative path, extension and file size.",
                )

    def skills(self):
        skills = scan_skills(self.root, self.metadata.name)
        self.data["counts"]["skill"] = len(skills)
        if skills and "skill.provide" not in self.metadata.capabilities.all_ids:
            self.issue(
                "skill.permission",
                "skills",
                "Core cannot expose these Skills over WebSocket.",
                "Declare skill.provide to share Skills.",
                severity="warning",
            )
        if not skills and (self.root / "skills").is_dir():
            self.issue(
                "skill.empty",
                "skills",
                "No Skill entry was discovered.",
                "Provide skills/SKILL.md or skills/<name>/SKILL.md.",
                severity="warning",
            )

    def entrypoint(self):
        runtime = self.metadata.runtime
        module = _file(self.root, runtime.module.replace(".", "/"))
        package = module / "__init__.py"
        if module.is_dir() and self.has_file(_file(self.root, package.relative_to(self.root))):
            path = package
        else:
            path = module.with_suffix(".py")
        relative = path.relative_to(self.root).as_posix()
        self.data["entrypoint_path"] = relative
        if not self.has_file(_file(self.root, relative)):
            self.issue(
                "entrypoint.missing",
                relative,
                "Entrypoint module not found.",
                "Check runtime.entrypoint against your Python package layout.",
            )
            return
        try:
            source = self.buffers[path] if path in self.buffers else path.read_bytes()
            tree = ast.parse(source, filename=relative)
        except SyntaxError as exc:
            self.issue("entrypoint.syntax", relative, exc.msg, "Fix the Python syntax.", exc.lineno)
            return
        owner = tree
        for part in runtime.plugin_class.split("."):
            cls = next(
                (n for n in owner.body if isinstance(n, ast.ClassDef) and n.name == part), None
            )
            if not cls:
                if any(_binds_name(node, part) for node in owner.body):
                    self.issue(
                        "entrypoint.dynamic",
                        relative,
                        "Cannot resolve the entrypoint statically.",
                        "Verify re-exports and dynamic classes with run.",
                        severity="info",
                    )
                else:
                    self.issue(
                        "entrypoint.missing",
                        relative,
                        f"Missing class {part}.",
                        "Check runtime.entrypoint.",
                    )
                return
            owner = cls
        if self.buffers:
            self.data["entrypoint_line"] = owner.lineno
        imports = _imports(tree)
        bases = {
            _qualified(b.value if isinstance(b, ast.Subscript) else b, imports) for b in owner.bases
        }
        known_star = bool(bases & {"astrbot_plugin.Star", "astrbot_plugin.star.Star"})
        if not bases or bases == {"object"}:
            self.issue(
                "entrypoint.base",
                relative,
                "Entrypoint must subclass Star.",
                "Extend astrbot_plugin.Star.",
                owner.lineno,
            )
        elif not known_star:
            self.issue(
                "entrypoint.dynamic",
                relative,
                "Cannot verify inheritance from Star statically.",
                "Verify the indirect base class with run.",
                owner.lineno,
                "info",
            )
        handlers = _Handlers(self, relative, imports)
        handlers.inspect(owner, known_star)
        for node in tree.body:
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                handlers.check_context(node, {}, True)


class _Handlers:
    """Inspect only declarations on the selected entrypoint, not unrelated classes."""

    def __init__(self, report, path, imports):
        self.report = report
        self.path = path
        self.imports = imports
        self.ids = set()
        self.tools = set()

    def issue(self, code, node, message, hint):
        self.report.issue(code, self.path, message, hint, node.lineno)

    def unknown(self, node, reason):
        self.report.issue(
            "registration.dynamic",
            self.path,
            reason,
            "Verify this registration with run.",
            node.lineno,
            "info",
        )

    def check_context(self, method, fields, known_star):
        uses = _ContextCalls(method, self.imports, fields)
        direct = set(_direct_calls(method)) if known_star else set()
        for call, service in uses.calls:
            permission = CONTEXT_CALLS[service]
            dynamic = service in ("tools.register", "tools.unregister", "web.route")
            if not dynamic and call in direct:
                self.permission(permission, call)
            elif permission not in self.report.metadata.capabilities.all_ids:
                self.report.issue(
                    "capability.conditional",
                    self.path,
                    f"Conditional or dynamic call to {service} may require {permission}.",
                    f"Check the runtime path and declare {{id: {permission}}} "
                    f"in {self.report.manifest_path} if needed.",
                    call.lineno,
                    "info",
                )
            elif dynamic:
                self.unknown(call, "Dynamic service registration.")
        return uses.aliases

    def inspect(self, cls, known_star):
        methods = [m for m in cls.body if isinstance(m, (ast.FunctionDef, ast.AsyncFunctionDef))]
        fields = {"self.context": ""}
        for method in methods:
            if method.name == "__init__":
                bindings = self.check_context(method, fields, known_star)
                fields.update({k: v for k, v in bindings.items() if k.startswith("self.")})
        for method in methods:
            if method.name != "__init__":
                self.check_context(method, fields, known_star)
            registered = False
            for decorator in method.decorator_list:
                target = decorator.func if isinstance(decorator, ast.Call) else decorator
                name = _qualified(target, self.imports)
                if not name.startswith(
                    ("astrbot_plugin.on.", "astrbot_plugin.hooks.", "astrbot_plugin.lifecycle.")
                ):
                    continue
                if registered:
                    self.issue(
                        "handler.multiple",
                        decorator,
                        "Multiple SDK decorators on one method.",
                        "Give each registration its own method.",
                    )
                    break
                registered = True
                try:
                    self.registration(method, decorator, *name.split(".")[1:])
                except INPUT_ERRORS + (TypeError, AttributeError, re.error) as exc:
                    self.issue(
                        "handler.invalid", decorator, str(exc), "Check the SDK decorator arguments."
                    )

    def permission(self, permission, node):
        if permission and permission not in self.report.metadata.capabilities.all_ids:
            self.issue(
                "capability.missing",
                node,
                f"Missing capability: {permission}",
                f"Add {{id: {permission}}} to capabilities.required or "
                f"capabilities.optional in {self.report.manifest_path}.",
            )

    def registration(self, method, decorator, group, name):
        if group == "hooks":
            kind = HandlerKind("hook." + HOOK_STAGES.get(name, name))
        elif group == "lifecycle":
            kind = HandlerKind("lifecycle." + name)
        else:
            kind = HandlerKind(name)
        category = kind.value.split(".")[0]
        self.report.data["counts"][category] += 1
        self.permission(HandlerSpec(kind).required_capability, decorator)
        self.signature(method, category, name)
        handler_id = kind.value if group == "lifecycle" else method.name
        if group == "lifecycle":
            if isinstance(decorator, ast.Call):
                raise ValueError("Lifecycle decorators are used without parentheses")
        else:
            if not isinstance(decorator, ast.Call):
                raise ValueError("Call the registration decorator with parentheses")
            if any(isinstance(n, ast.Starred) for n in decorator.args) or any(
                kw.arg is None for kw in decorator.keywords
            ):
                self.unknown(decorator, "Dynamic decorator arguments.")
                return
            factory = getattr(on if group == "on" else hooks, name)
            bound = inspect.signature(factory).bind(
                *decorator.args, **{kw.arg: kw.value for kw in decorator.keywords}
            )
            try:
                args = {k: ast.literal_eval(v) for k, v in bound.arguments.items()}
            except (ValueError, TypeError):
                self.unknown(decorator, "Non-literal decorator arguments.")
                return
            # Only SDK-owned factories receive plain literal values. The returned
            # decorator is never applied to a plugin function.
            factory(**args)
            handler_id = args.get("id") or method.name
            if category == "tool":
                if args["name"] in self.tools:
                    raise ValueError(f"Duplicate Tool name: {args['name']}")
                self.tools.add(args["name"])
        if handler_id in self.ids:
            raise ValueError(f"Duplicate handler id: {handler_id}")
        self.ids.add(handler_id)

    def signature(self, method, category, name):
        args = method.args
        positional = args.posonlyargs + args.args
        if (
            not isinstance(method, ast.AsyncFunctionDef)
            or not positional
            or positional[0].arg != "self"
        ):
            self.issue(
                "handler.signature",
                method,
                "Expected an async instance method.",
                "Use async def with self as the first argument.",
            )
            return
        body = list(_body_nodes(method))
        if category in ("hook", "tool", "lifecycle") and any(
            isinstance(n, (ast.Yield, ast.YieldFrom)) for n in body
        ):
            self.issue(
                "handler.yield",
                method,
                f"A {category} handler cannot yield.",
                "Return the result instead.",
            )
        if category == "lifecycle":
            count = 1 if name == "startup" else 2
            if len(positional) != count or args.vararg or args.kwarg or args.kwonlyargs:
                self.issue(
                    "lifecycle.signature",
                    method,
                    f"{name} expects {count} parameters including self.",
                    "Check the SDK lifecycle signature.",
                )
        if category in ("hook", "message", "button_action", "ui_action"):
            required = len(positional) - len(args.defaults) - 1
            maximum = 2 if category == "hook" else 1
            if (
                required > maximum
                or None in args.kw_defaults
                or (category != "hook" and len(positional) == 1 and not args.vararg)
            ):
                self.issue(
                    "handler.signature",
                    method,
                    "Handler cannot receive the SDK callback.",
                    "Check positional event and hook arguments.",
                )
        if category in ("command", "tool"):
            self.parameters(method, category)

    def parameters(self, method, category):
        args = method.args
        pos = args.posonlyargs + args.args
        defaults = [None] * (len(pos) - len(args.defaults)) + args.defaults + args.kw_defaults
        for index, arg in enumerate((pos + args.kwonlyargs)[1:], 1):
            annotation = _annotation(arg.annotation, self.imports)
            if category == "command":
                injected = annotation == "MessageEvent" or (not annotation and arg.arg == "event")
            else:
                injected = annotation == "ToolCallContext" or (
                    not annotation and arg.arg in ("call", "context")
                )
            if injected and index == 1 and index < len(pos):
                continue
            if (
                injected
                or index < len(args.posonlyargs)
                or (category == "command" and arg.arg in {"event", "handler", "handler_id"})
            ):
                self.issue(
                    "handler.parameter",
                    arg,
                    f"Cannot forward parameter {arg.arg!r}.",
                    "Place the optional injected argument first, then use named parameters.",
                )
                continue
            default = defaults[index]
            if category == "command" and default is not None:
                if not isinstance(default, ast.Constant):
                    continue
                inferred = type(default.value).__name__
                annotation = annotation or inferred
                if annotation in SCALARS and annotation != inferred:
                    self.issue(
                        "command.default",
                        arg,
                        "Default value does not match annotation.",
                        "Use a default of the declared type.",
                    )
            if annotation in SCALARS:
                continue
            invalid = (
                not annotation
                or annotation.endswith("[]")
                or annotation
                in {
                    "union",
                    "dict",
                    "list",
                    "tuple",
                    "set",
                    "None",
                    "bytes",
                    "Any",
                    "object",
                }
            )
            if invalid:
                self.issue(
                    f"{category}.schema",
                    arg,
                    f"Unsupported type of parameter {arg.arg!r}.",
                    "Use str, int, float or bool.",
                )
            else:
                self.unknown(arg, f"Cannot resolve the type of {arg.arg!r}.")


def check(root: Path, buffers: dict[Path, str] | None = None) -> dict:
    """Return static findings. A successful report does not attest to runtime behavior."""
    report = _Report(root, buffers or {})
    report.read_manifest()
    statuses = report.data["checks"] = {
        "metadata": "passed" if report.metadata else "failed",
        "entrypoint": "skipped",
        "view": "skipped",
        "skill": "skipped",
    }
    checks = [
        ("config", "config.schema.json", report.configuration),
        ("dependency", "pyproject.toml", report.dependencies),
    ]
    if report.metadata:
        checks += [
            ("entrypoint", "metadata.yaml", report.entrypoint),
            ("view", "views", report.views),
            ("skill", "skills", report.skills),
        ]
    for category, path, inspect_input in checks:
        start = len(report.data["diagnostics"])
        try:
            inspect_input()
        except INPUT_ERRORS as exc:
            report.issue(
                f"{category}.invalid", path, str(exc), "Check the referenced files and paths."
            )
        findings = {d["severity"] for d in report.data["diagnostics"][start:]}
        if "error" in findings:
            statuses[category] = "failed"
        elif "warning" in findings:
            statuses[category] = "warning"
        elif "info" in findings:
            statuses[category] = "unverified"
        elif (category == "config" and "config_schema" not in report.data) or (
            category in {"view", "skill"} and not report.data["counts"][category]
        ):
            statuses[category] = "skipped"
        else:
            statuses[category] = "passed"
    readme = root / "README.md"
    if readme.is_symlink() or readme.is_junction() or not readme.is_file():
        report.issue(
            "readme.missing",
            "README.md",
            "README.md is missing.",
            "Describe how to configure and use this plugin.",
            severity="warning",
        )
    report.data["ok"] = not any(d["severity"] == "error" for d in report.data["diagnostics"])
    return report.data
