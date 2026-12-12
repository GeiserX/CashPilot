#!/usr/bin/env python3
"""Check a static CashPilot HTTP contract without importing the applications."""

import argparse
import ast
import difflib
import json
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
APPS = {"main": "server", "worker_api": "worker"}
METHODS = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}
FUNC = (ast.AsyncFunctionDef, ast.FunctionDef)


def sources(root, revision):
    """Read the same modules from a checkout or an immutable Git tree."""
    if not revision:
        if not (root / "app/main.py").is_file():
            raise ValueError("expected app/main.py under --source")
        return {p.relative_to(root).as_posix(): p.read_bytes() for p in sorted((root / "app").rglob("*.py"))}
    if not re.fullmatch("[0-9a-fA-F]{7,64}", revision):
        raise ValueError("--revision expects a commit SHA")

    def git(*args):
        return subprocess.check_output(["git", "-C", str(root), *args])

    entries = {}
    for line in git("ls-tree", "-rl", revision, "app").decode().splitlines():
        meta, name = line.split("\t", 1)
        if name.endswith(".py"):
            entries[name] = int(meta.split()[-1])
    if not entries:
        raise ValueError("no app modules in revision")
    # One show invocation. Blob output is concatenated without separators.
    data = git("show", *(f"{revision}:{name}" for name in entries))
    files = {}
    offset = 0
    for name, size in entries.items():
        files[name] = data[offset : offset + size]
        offset += size
    if offset != len(data):
        raise ValueError("git show size mismatch")
    return files


def expr(node):
    return ast.unparse(node) if node is not None else ""


def kw(call, name, default=None):
    return next((k.value for k in call.keywords if k.arg == name), default)


def literal(node):
    if isinstance(node, ast.Constant):
        return node.value
    raise ValueError(f"expected literal, got {expr(node)}")


def callee(node):
    if isinstance(node, ast.Call):
        if isinstance(node.func, ast.Name):
            return node.func.id
        return expr(node.func)
    return ""


def walk(fn):
    """Walk this scope only, never charge a nested function's returns to its caller."""
    todo = list(fn.body)
    while todo:
        n = todo.pop()
        if not isinstance(n, (*FUNC, ast.ClassDef, ast.Lambda)):
            yield n
            todo.extend(ast.iter_child_nodes(n))


def field(annotation, value):
    return (expr(annotation) or "?") + ("=" + expr(value) if value is not None else "")


def models(modules):
    result = {}
    for module in modules.values():
        for cls in module.body:
            if not isinstance(cls, ast.ClassDef):
                continue
            bases = [expr(b) for b in cls.bases]
            if "BaseModel" not in bases and not result.keys() & set(bases):
                continue
            if cls.name in result:
                raise ValueError(f"ambiguous model {cls.name}")
            fields = {
                n.target.id: field(n.annotation, n.value)
                for n in cls.body
                if isinstance(n, ast.AnnAssign) and isinstance(n.target, ast.Name)
            }
            result[cls.name] = {"extends": bases, "fields": fields}
            for n in cls.body:
                if isinstance(n, ast.Assign) and expr(n.targets[0]) == "model_config":
                    result[cls.name]["config"] = expr(n.value)
    return result


def parameters(fn, path, definitions):
    arguments = fn.args
    positional = arguments.posonlyargs + arguments.args
    defaults = [None] * (len(positional) - len(arguments.defaults)) + arguments.defaults
    params = {}
    for arg, default in zip(positional + arguments.kwonlyargs, defaults + arguments.kw_defaults, strict=True):
        name, annotation = arg.arg, expr(arg.annotation)
        if annotation in ("Request", "Response") or callee(default) == "Depends":
            continue
        if re.search(r"\{" + name + r"(?::[^}]+)?\}", path):
            kind = "path"
        elif callee(default) in {"Query", "Form", "Header", "Cookie", "File", "Body", "Path"}:
            kind = callee(default).lower()
        elif definitions.keys() & set(re.findall(r"\w+", annotation)) or annotation.startswith(("dict", "list")):
            kind = "body"
        elif annotation.split(" ")[0] in {"str", "int", "bool", "float"} or annotation.startswith("Literal["):
            kind = "query"
        else:
            raise ValueError(f"unknown binding in {fn.name}: {name} {annotation}")
        params.setdefault(kind, {})[name] = field(arg.annotation, default)
    return params


def constant_key(node):
    return node.value if isinstance(node, ast.Constant) and isinstance(node.value, str) else "*"


def shape(value, depth=0):
    """Partial structure only. Never include response values or source expressions."""
    if depth > 3:
        return "?"
    if isinstance(value, ast.Dict):
        pairs = sorted((constant_key(k), shape(v, depth + 1)) for k, v in zip(value.keys, value.values, strict=True))
        return "{" + ",".join(k if t == "?" else f"{k}:{t}" for k, t in pairs) + "}"
    if isinstance(value, ast.DictComp):
        return "{*:" + shape(value.value, depth + 1) + "}"
    if isinstance(value, ast.ListComp):
        return "[" + shape(value.elt, depth + 1) + "]"
    if isinstance(value, ast.List):
        return "[" + "|".join(sorted({shape(v, depth + 1) for v in value.elts})) + "]"
    if isinstance(value, ast.Constant):
        return type(value.value).__name__
    if isinstance(value, ast.JoinedStr):
        return "str"
    if callee(value) in {"str", "int", "len", "bool", "float", "list", "dict"}:
        return "int" if callee(value) == "len" else callee(value)
    return "?"


def returned(nodes):
    """Record literal shapes, including additions to named results such as heartbeat."""
    names, shapes = set(), set()
    for n in nodes:
        if isinstance(n, ast.Return):
            value = n.value
            if isinstance(value, ast.Name):
                names.add(value.id)
            else:
                shapes.add(shape(value))
        if callee(n) == "JSONResponse":
            shapes.add(shape(kw(n, "content", n.args[0] if n.args else None)))
    for n in nodes:
        if isinstance(n, (ast.Assign, ast.AnnAssign)):
            for target in n.targets if isinstance(n, ast.Assign) else [n.target]:
                keys = []
                while isinstance(target, ast.Subscript):
                    keys.insert(0, constant_key(target.slice))
                    target = target.value
                if isinstance(target, ast.Name) and target.id in names:
                    if keys:
                        shapes.add("+" + ".".join(keys) + ":" + shape(n.value))
                    else:
                        shapes.add(shape(n.value))
        if (
            isinstance(n, ast.Call)
            and isinstance(n.func, ast.Attribute)
            and n.func.attr in {"append", "update"}
            and n.args
            and expr(n.func.value) in names
        ):
            hint = shape(n.args[0])
            shapes.add("[" + hint + "]" if n.func.attr == "append" else "+" + hint)
    return sorted(shapes - {"?"})


def response_signals(nodes):
    signals = set()
    for n in nodes:
        if isinstance(n, ast.Assign) and any(expr(t) == "response.status_code" for t in n.targets):
            code = n.value.value if isinstance(n.value, ast.Constant) else "?"
            signals.add(f"{code}:override")
        if not isinstance(n, ast.Call):
            continue
        kind = callee(n).split(".")[-1]
        if kind not in {
            "HTTPException",
            "Response",
            "StreamingResponse",
            "JSONResponse",
            "TemplateResponse",
            "PlainTextResponse",
            "HTMLResponse",
            "RedirectResponse",
            "_login_page",
        }:
            continue
        status = kw(n, "status_code")
        if kind == "HTTPException":
            if status is None and n.args:
                status = n.args[0]
            detail = kw(n, "detail", n.args[1] if len(n.args) > 1 else None)
            kind = "detail" + (shape(detail) if isinstance(detail, ast.Dict) else "")
        elif kw(n, "media_type"):
            kind = expr(kw(n, "media_type")).strip("'")
        if status is None:
            code = "307" if kind == "RedirectResponse" else "200"
        else:
            code = str(status.value) if isinstance(status, ast.Constant) else "?"
        signals.add(f"{code}:{kind}")
    return signals


def manual_inputs(nodes):
    inputs, keys = set(), set()
    for n in nodes:
        name = callee(n)
        if name in {"request.json", "request.form", "request.stream", "request.body"}:
            inputs.add(name[8:])
        if name == "_RestoreStream":
            inputs.add("stream")
        if name in {"request.query_params.get", "request.query_params.getlist", "request.headers.get"} and n.args:
            inputs.add(
                name.split(".")[1]
                + "."
                + (constant_key(n.args[0]) if isinstance(n.args[0], ast.Constant) else expr(n.args[0]))
            )
        if (
            isinstance(n, ast.Call)
            and isinstance(n.func, ast.Attribute)
            and n.func.attr in {"get", "pop"}
            and n.args
            and expr(n.func.value) in {"body", "form", "raw", "await _json_body(request)"}
        ):
            keys.add(constant_key(n.args[0]))
        if isinstance(n, ast.Subscript) and expr(n.value) == "body" and isinstance(n.ctx, ast.Load):
            keys.add(constant_key(n.slice))
    if inputs & {"json", "stream", "form", "body"}:
        if "stream" in inputs and any(callee(n) == "json.loads" for n in nodes):
            inputs.add("json")
        inputs.update("key." + k for k in keys)
    return sorted(inputs)


class Contract:
    def __init__(self, files):
        self.modules = {}
        for path, data in files.items():
            if path in {"app/proxies.py", "app/notify_prefs.py"} or re.search(
                rb"FastAPI|APIRouter|@app\.|@router\.|include_router\(|add_api_route\(", data
            ):
                self.modules[path[4:-3].replace("/", ".")] = ast.parse(data, filename=path)
        self.definitions = models(self.modules)
        self.functions = {}
        self.aliases = {}
        self.rows = {}
        self.included = set()
        for mod, module in self.modules.items():
            for n in module.body:
                if isinstance(n, FUNC):
                    self.functions[mod, n.name] = n
                if isinstance(n, ast.ImportFrom) and n.module in {"app", "app.routers"}:
                    for alias in n.names:
                        self.aliases[mod, alias.asname or alias.name] = (n.module[4:] + "." + alias.name).lstrip(".")
                if isinstance(n, ast.Assign) and callee(n.value) == "FastAPI" and mod not in APPS:
                    raise ValueError(f"unclassified FastAPI app {mod}")
        self.nodes = {fn: list(walk(fn)) for fn in self.functions.values()}
        self.registered = set()

    def resolve(self, module, name):
        if "." in name:
            prefix, name = name.rsplit(".", 1)
            module = self.aliases.get((module, prefix), prefix)
        if (module, name) not in self.functions and (name.startswith("_require_") or name == "_login_redirect"):
            module = "deps"
        return module, self.functions.get((module, name))

    def helpers(self, module, fn):
        """Follow local calls that forward request and direct Depends guards."""
        seen = {fn}
        todo = [(module, fn)]
        while todo:
            mod, current = todo.pop()
            for n in self.nodes[current] + current.args.defaults:
                if not isinstance(n, ast.Call):
                    continue
                name = callee(n)
                if name == "Depends" and n.args:
                    name = expr(n.args[0])
                elif not any(
                    isinstance(a, ast.Name) and a.id == "request" for a in [*n.args, *(k.value for k in n.keywords)]
                ):
                    continue
                target, helper = self.resolve(mod, name)
                if helper and helper not in seen:
                    seen.add(helper)
                    todo.append((target, helper))
                    yield helper

    def add(self, service, verb, path, **data):
        key = f"{service} {verb.upper()} {path}"
        if key in self.rows:
            raise ValueError(f"duplicate registration {key}")
        self.rows[key] = {k: v for k, v in data.items() if v is not None and v != [] and v != {}}

    def endpoint(self, service, method, path, mod, fn, options, **flags):
        if fn not in self.nodes:
            self.nodes[fn] = list(walk(fn))
        nodes = self.nodes[fn]
        helpers = list(self.helpers(mod, fn))
        related = [n for helper in helpers for n in self.nodes[helper]]
        # Several handlers forward the decoded JSON object to separate parsers.
        if any(callee(n) == "_read_body" for n in nodes + related):
            for name in ("_preview", "_source", "_extra"):
                if any(callee(n) == name for n in nodes + related):
                    related.extend(self.nodes[self.functions["routers.importers", name]])
        for n in nodes:
            if callee(n) in {"proxies.clean_definition", "notify_prefs.normalize"}:
                related.extend(self.nodes[self.functions[tuple(callee(n).split("."))]])
        hints = set(returned(nodes))
        if any(callee(n) == "_enrollment_token_view" for n in nodes):
            hints.update("item:" + h for h in returned(self.nodes[self.functions[mod, "_enrollment_token_view"]]))
        for n in nodes:
            if isinstance(n, ast.Return):
                call = n.value.value if isinstance(n.value, ast.Await) else n.value
                _, helper = self.resolve(mod, callee(call))
                if helper:
                    hints.update(returned(self.nodes[helper]))
                    if helper not in helpers:
                        related.extend(self.nodes[helper])
        manual = manual_inputs(nodes + related)
        params = parameters(fn, path, self.definitions)
        for param in re.findall(r"\{(\w+)(?::[^}]+)?\}", path):
            params.setdefault("path", {}).setdefault(param, "str")
        signals = response_signals(nodes)
        via = response_signals(related) - signals
        gaps = []
        if "include_in_schema" in options and not literal(options["include_in_schema"]):
            gaps.append("hidden")
        if manual:
            gaps.append("manual-input")
        if not hints or hints == {"[?]"} or all(h.startswith("+") for h in hints):
            gaps.append("opaque-output")
        if any(s.startswith("?") for s in signals | via):
            gaps.append("dynamic-status")
        self.add(
            service,
            method,
            path,
            module=mod,
            request=params,
            reads=manual,
            default=expr(options.get("status_code")) or "200",
            output=expr(options.get("response_model", fn.returns)) or "?",
            response_class=expr(options["response_class"]) if "response_class" in options else None,
            shapes=sorted(hints),
            signals=sorted(signals),
            helper_signals=sorted(via),
            gaps=gaps,
            **flags,
        )

    def framework(self, service, call):
        def url(key, default):
            return literal(kw(call, key, ast.Constant(default)))

        schema = url("openapi_url", "/openapi.json")
        docs = url("docs_url", "/docs")
        if schema:
            urls = [(schema, "OpenAPI"), (docs, "SwaggerUI"), (url("redoc_url", "/redoc"), "ReDoc")]
            if docs:
                urls.append((url("swagger_ui_oauth2_redirect_url", "/docs/oauth2-redirect"), "OAuthRedirect"))
            for path, output in urls:
                if path:
                    for method in ("get", "head"):
                        self.add(
                            service,
                            method,
                            path,
                            module="FastAPI",
                            output=output,
                            default="200",
                            gaps=["framework-inferred", "hidden"],
                        )

    def mount(self, service, mod, call):
        prefix = literal(call.args[0])
        app = call.args[1]
        if callee(app) == "GZipMiddleware":
            app = app.args[0]
        if callee(app) in {"_VersionedStaticFiles", "StaticFiles"}:
            for method in ("get", "head"):
                self.add(
                    service,
                    method,
                    prefix + "/{path:path}",
                    module=callee(app),
                    output="file",
                    request={"path": {"path": "str"}},
                    default="200",
                    mount=prefix,
                    gaps=["framework-inferred", "hidden", "asset-dependent"],
                )
        elif callee(app) == "Starlette" and isinstance(kw(app, "routes"), ast.List):
            for route in kw(app, "routes").elts:
                if callee(route) != "Route":
                    raise ValueError(f"unsupported mount child {expr(route)}")
                fn = self.functions[mod, expr(route.args[1])]
                methods = {literal(m).upper() for m in kw(route, "methods", ast.List([ast.Constant("GET")])).elts}
                if "GET" in methods:
                    methods.add("HEAD")
                for method in sorted(methods):
                    self.endpoint(
                        service,
                        method,
                        prefix + literal(route.args[0]),
                        mod,
                        fn,
                        {"include_in_schema": ast.Constant(False)},
                        mount=prefix,
                    )
        else:
            raise ValueError(f"unrecognized mount at {prefix}")

    def register(self, mod, service, prefix="", condition=None):
        if mod in self.included:
            raise ValueError(f"multiple registrations of {mod} require explicit handling")
        self.included.add(mod)
        module = self.modules[mod]
        body = self.functions["metrics", "setup"].body if mod == "metrics" else module.body
        if mod == "metrics" and not any(
            isinstance(n, ast.If) and expr(n.test) == "not METRICS_ENABLED" and isinstance(n.body[0], ast.Return)
            for n in body
        ):
            raise ValueError("metrics registration guard changed")
        for n in body:
            if isinstance(n, ast.Assign) and callee(n.value) == "FastAPI":
                self.framework(service, n.value)
            if isinstance(n, ast.Assign) and callee(n.value) == "APIRouter":
                prefix += literal(kw(n.value, "prefix", ast.Constant("")))
                if {k.arg for k in n.value.keywords} - {"prefix", "tags"}:
                    raise ValueError(f"review router configuration {mod}")
            if isinstance(n, FUNC):
                for d in reversed(n.decorator_list):
                    receiver, _, method = callee(d).rpartition(".")
                    if receiver not in {"app", "router"} or method in {"exception_handler", "middleware", "on_event"}:
                        continue
                    self.registered.add(d)
                    options = {k.arg: k.value for k in d.keywords}
                    unknown = options.keys() - {
                        "path",
                        "methods",
                        "status_code",
                        "response_model",
                        "response_class",
                        "include_in_schema",
                        "tags",
                        "summary",
                        "description",
                        "name",
                    }
                    if unknown:
                        raise ValueError(f"review route options {sorted(unknown)}")
                    if method == "api_route":
                        methods = [literal(m).lower() for m in options["methods"].elts]
                    else:
                        methods = [method]
                    if not set(methods) <= METHODS:
                        raise ValueError(f"unsupported registration {callee(d)}")
                    for verb in methods:
                        path = literal(d.args[0] if d.args else options["path"])
                        self.endpoint(service, verb, prefix + path, mod, n, options, condition=condition)
            if not isinstance(n, ast.Expr):
                continue
            call = n.value
            if callee(call) in {"app.include_router", "router.include_router"}:
                target = expr(call.args[0]).removesuffix(".router")
                name = self.aliases[mod, target]
                if {k.arg for k in call.keywords} - {"prefix", "tags"}:
                    raise ValueError(f"review include configuration {name}")
                self.register(name, service, prefix + literal(kw(call, "prefix", ast.Constant(""))))
            elif callee(call) == "app.mount":
                self.mount(service, mod, call)
            elif callee(call) == "metrics.setup" and expr(call.args[0]) == "app":
                self.register("metrics", service, condition="CASHPILOT_METRICS_ENABLED")

    def capture(self):
        for mod, service in APPS.items():
            self.register(mod, service)
        for mod, module in self.modules.items():
            for n in ast.walk(module):
                if callee(n) in {"app.add_route", "app.add_api_route", "router.add_route", "router.add_api_route"}:
                    raise ValueError(f"review programmatic registration in {mod}")
                if isinstance(n, FUNC):
                    for d in n.decorator_list:
                        if callee(d).split(".")[-1] in METHODS | {"api_route"} and d not in self.registered:
                            raise ValueError(f"unresolved registration {mod}.{n.name}")
        return self.rows


def capture(files):
    app = Contract(files)
    routes = app.capture()
    validation = {}
    for mod, service in APPS.items():
        fn = app.functions[mod, "_validation_error_handler"]
        validation[service] = {
            "handler": expr(fn.decorator_list[0]),
            "signals": sorted(response_signals(app.nodes[fn])),
            "shapes": returned(app.nodes[fn]),
        }
    return {"routes.jsonl": routes, "models.jsonl": app.definitions, "validation.jsonl": validation}


def lines(rows):
    # Registration order matters for overlapping paths. Keep one operation per diff line.
    return [json.dumps({k: v}, separators=(",", ":"), sort_keys=True) + "\n" for k, v in rows.items()]


def compare(expected, actual, label):
    if expected == actual:
        return True
    sys.stderr.writelines(difflib.unified_diff(expected, actual, "fixture/" + label, "source/" + label, n=1))
    return False


def runtime_snapshot(server, worker, server_routes):
    """Call with existing test apps and tests.route_enumeration.all_routes().

    Never import the apps or start lifespans here. Keep metadata only.
    """
    routes = set()
    schema = {}

    def visit(service, entries, prefix=""):
        for route in entries:
            if not getattr(route, "path", None):
                continue
            path = prefix + route.path
            if getattr(route, "methods", None):
                routes.update(f"{service} {verb} {path}" for verb in route.methods)
            else:
                child = route.app
                while not hasattr(child, "routes") and hasattr(child, "app"):
                    child = child.app
                if hasattr(child, "routes"):
                    visit(service, child.routes, path)
                else:
                    routes.add(f"{service} MOUNT {path}")

    for service, app, entries in [("server", server, server_routes), ("worker", worker, worker.routes)]:
        visit(service, entries)
        for path, item in app.openapi()["paths"].items():
            for method, op in item.items():
                if method in METHODS:
                    schema[f"{service} {method.upper()} {path}"] = {
                        "params": sorted(f"{p['in']}.{p['name']}" for p in op.get("parameters", [])),
                        "body": "requestBody" in op,
                        "status": sorted(code for code in op["responses"] if code.startswith("2")),
                    }
    return {"routes": sorted(routes), "schema": schema}


def runtime_expected(rows, metrics):
    routes, schema = set(), {}
    for key, row in rows.items():
        if "condition" in row and not metrics:
            continue
        if "asset-dependent" in row.get("gaps", []):
            routes.add("server MOUNT " + row["mount"])
            continue
        routes.add(key)
        if "hidden" in row.get("gaps", []):
            continue
        params = row.get("request", {})
        schema[key] = {
            "params": sorted(
                f"{kind}.{name}" for kind in ("path", "query", "header", "cookie") for name in params.get(kind, {})
            ),
            "body": bool({"body", "form", "file"} & params.keys()),
            "status": [row["default"]],
        }
    return {"routes": sorted(routes), "schema": schema}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=Path(__file__).resolve().parents[3])
    parser.add_argument("--revision", help="read only Git objects at this SHA instead of working files")
    parser.add_argument("--capture", action="store_true", help="replace checked fixtures after review")
    parser.add_argument("--runtime", type=Path, help="also check a runtime_snapshot JSON export")
    args = parser.parse_args()
    if args.capture and args.runtime:
        parser.error("check runtime metadata separately from capturing source")
    data = capture(sources(args.source, args.revision))
    rows = data["routes.jsonl"]
    passed = True
    for name, items in data.items():
        path = HERE / name
        actual = lines(items)
        if args.capture:
            path.write_text("".join(actual), encoding="utf-8")
        else:
            passed &= compare(path.read_text(encoding="utf-8").splitlines(True), actual, name)
    if args.runtime:
        observed = json.loads(args.runtime.read_text(encoding="utf-8"))
        expected = runtime_expected(rows, "server GET /metrics" in observed["routes"])
        passed &= compare(
            json.dumps(expected, sort_keys=True, indent=2).splitlines(True),
            json.dumps(observed, sort_keys=True, indent=2).splitlines(True),
            "runtime",
        )
    if not passed:
        return 1
    counts = [f"{sum(k.startswith(s + ' ') for k in rows)} {s}" for s in APPS.values()]
    print(
        "Captured" if args.capture else "Matched",
        ", ".join(counts),
        f"method/path pairs and {len(data['models.jsonl'])} models (static, includes conditional and inferred routes).",
    )
    if args.runtime:
        print("Runtime registration and OpenAPI metadata matched. No requests made.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, SyntaxError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"HTTP contract error: {error}")
