#!/usr/bin/env python3
"""Compare declared CashPilot Docker interfaces without importing or running the app."""

import argparse
import ast
import json
import re
import shlex
import subprocess
import sys
from pathlib import Path
from xml.etree import ElementTree

import yaml

HERE = Path(__file__).resolve()
CASA = "contrib/app-stores/casaos/CashPilot/docker-compose.yml"
TIPI = "contrib/app-stores/runtipi/cashpilot/docker-compose.yml"
UMBREL = "geiserx-cashpilot/"
CLI = ("users", "state_backup", "socket_policy", "owner_migrate", "worker_retire")


class Source:
    def __init__(self, root, revision):
        self.root, self.revision = root, revision
        if not root.is_dir() or revision and not re.fullmatch(r"[0-9a-fA-F]{7,64}", revision):
            raise ValueError("expected a source directory and an optional commit SHA")

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.root), *args], stderr=subprocess.PIPE, encoding="utf-8")

    def files(self, folder=""):
        if self.revision:
            paths = [folder] if folder else []
            return self.git("ls-tree", "-r", "--name-only", self.revision, "--", *paths).splitlines()
        return sorted(
            str(p.relative_to(self.root))
            for p in (self.root / folder).rglob("*")
            if ".git" not in p.parts and p.is_file()
        )

    def read(self, *files):
        if self.revision:
            # Batch the newline-terminated Python modules. No checkout or app imports.
            return self.git("show", "--no-textconv", "--no-ext-diff", *(self.revision + ":" + f for f in files))
        return "".join((self.root / f).read_text(encoding="utf-8") for f in files)


def select(obj, fields):
    return {key: obj[key] for key in fields.split() if key in obj}


def shell(text):
    return [
        line.strip()
        for line in text.splitlines()
        if line.strip() and (not line.lstrip().startswith("#") or line.startswith("#!"))
    ]


def docker(text):
    result = {}
    for line in re.sub(r"\\\n\s*", " ", text).splitlines():
        key, _, value = line.strip().partition(" ")
        key = key.upper()
        if key == "FROM":
            result = {}
        elif key in ("ENTRYPOINT", "CMD"):
            result[key] = json.loads(value)
        elif key in ("ENV", "ARG", "EXPOSE", "VOLUME", "WORKDIR", "USER", "STOPSIGNAL", "SHELL"):
            result.setdefault(key, []).extend(shlex.split(value))
        elif key == "HEALTHCHECK":
            options, command = value.split(" CMD ", 1)
            result[key] = [*shlex.split(options), *json.loads(command)]
        elif key in ("COPY", "RUN") and any(
            part in value
            for part in (
                "entrypoint.sh",
                "adduser ",
                "cashpilot-env",
                "scripts/cashpilot-",
                "app/ ./app/",
                *(f"app/{name}.py" for name in CLI),
            )
        ):
            result.setdefault(key, []).append(value)
    return result


def compose(text):
    doc = yaml.safe_load(text)
    out = select(doc, "name volumes networks secrets")
    if "x-casaos" in doc:
        out["x-casaos"] = select(doc["x-casaos"], "id architectures main index port_map scheme version")
    for name, cfg in doc.get("configs", {}).items():
        # Keep the socket interface separate from the proxy's internal rule set.
        if name == "cashpilot_socket_policy" and "content" in cfg:
            cfg = select(yaml.safe_load(cfg["content"]), "listen upstream ownership")
        out.setdefault("configs", {})[name] = cfg
    out["services"] = {}
    for name, service in doc["services"].items():
        row = {k: v for k, v in service.items() if k != "x-casaos"}
        if "x-casaos" in service:
            row["x-casaos"] = {
                field: [select(item, "container protocol") for item in entries]
                for field, entries in service["x-casaos"].items()
            }
        if isinstance(row.get("environment"), list):
            env = {}
            for item in row["environment"]:
                key, sep, default = item.partition("=")
                if key in env:
                    raise ValueError("duplicate environment declaration")
                env[key] = default if sep else None
            row["environment"] = env
        out["services"][name] = row
    return out


def unraid(text):
    root = ElementTree.fromstring(text)
    fields = ["Name", "Repository", "Network", "Privileged", "WebUI", "ExtraParams", "PostArgs", "Shell"]
    out = {n.tag: n.text for n in root if n.tag in fields}
    out["Config"] = {}
    for item in root.findall("Config"):
        name = item.attrib["Target"]
        if name in out["Config"]:
            raise ValueError("duplicate Unraid target")
        row = select(item.attrib, "Type Default Mode Required Mask Display")
        if item.text:
            row["value"] = item.text
        out["Config"][name] = row
    return out


def cli(text):
    tree = ast.parse(text)
    calls = []
    for n in sorted(ast.walk(tree), key=lambda n: getattr(n, "lineno", 0)):
        if (
            isinstance(n, ast.Call)
            and isinstance(n.func, ast.Attribute)
            and n.func.attr in ("add_argument", "add_parser", "add_subparsers", "ArgumentParser")
        ):
            n.keywords = [kw for kw in n.keywords if kw.arg not in ("help", "description")]
            calls.append(ast.unparse(n))
        if isinstance(n, ast.If) and ("__name__" in ast.unparse(n.test) or "--passes" in ast.unparse(n.test)):
            calls.append(ast.unparse(n.test))
            if "__name__" in ast.unparse(n.test):
                calls.extend(map(ast.unparse, n.body))
    return calls


# Only static expressions, with their branch order retained. Do not evaluate app code.
CONSTANTS = set(
    [
        "DB_DIR",
        "DB_PATH",
        "_FERNET_KEY_FILE",
        "_FLEET_KEY_DIR",
        "_FLEET_KEY_FILE",
        "_WORKER_KEY_FILE",
        "_WORKER_ID_FILE",
        "DEFAULT_FLEET_PORT",
        "DEFAULT_DATA_DIR",
        "DEFAULT_URL",
        "DEFAULT_REPUTATION_URL",
        "_PIDS_LIMIT_DEFAULT",
        "BIND_MOUNTS_ENV",
        "COMPOSE_DIR_ENV",
        "_SETTING",
        "_BACKEND",
        "_TRUSTED",
        "HEADERS",
        "_SESSION_EPOCH",
        "_SECURE_COOKIE_TRUE",
        "_SECURE_COOKIE_FALSE",
        "_TRUST_PROXY",
        "_TRUTHY",
        "METRICS_ENABLED",
        "_SECRET_URL_ENV_PREFIX",
        "API_KEY",
        "ENROLL_TOKEN",
        "WORKER_NAME",
        "WORKER_PORT",
        "WORKER_URL",
        "MODES",
        "DEFAULT_MODE",
        "MODE_FILE",
        "MODE_ENV_VALUE",
        "_SECURE_COOKIE",
        "_WORKER_URL_POLICY",
        "_WORKER_ALLOW_METADATA",
    ]
)
DECISIONS = set(
    [
        "_resolve_secret_key",
        "_load_or_create_fernet",
        "verify_encryption_key_persisted",
        "env_key",
        "resolve_fleet_key",
        "_active_key",
        "_heartbeat_key",
        "configured_port",
        "dashboard_port",
        "dashboard_host",
        "upgrade_locked",
        "set_session_cookie",
        "_collection_timeout_seconds",
        "_detect_network_type",
        "setting",
        "resolve_mode",
        "_read_pids_limit",
        "_detect_egress_ip",
        "detection_off",
        "drift_warnings_enabled",
        "proxied_only",
    ]
)


def expression(n):
    if isinstance(n, ast.Constant):
        return n.value
    return "=" + ast.unparse(n)


def python_contract(text):
    tree = ast.parse(text)
    env, constants, decisions, chains = {}, {}, {}, {}
    for n in tree.body:
        if isinstance(n, (ast.Assign, ast.AnnAssign)):
            key = ast.unparse(n.targets[0] if isinstance(n, ast.Assign) else n.target)
            if key in CONSTANTS:
                constants[key] = expression(n.value)
            if key == "CHAINS" and isinstance(n.value, ast.Dict):
                for chain in n.value.values:
                    slug = chain.args[0].value.upper().replace("-", "_")
                    chains["CASHPILOT_ONCHAIN_URL_" + slug] = chain.args[4].value
        if not isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        name = n.name
        if name in ("mode", "enabled"):
            for flag in ("CASHPILOT_EARNER_SECRETS", "CASHPILOT_IP_CHECKS", "CASHPILOT_UPDATE_CHECK"):
                if flag in ast.unparse(n):
                    name = flag
                    break
            else:
                continue
        elif name not in DECISIONS:
            continue
        parts = []
        for step in sorted(ast.walk(n), key=lambda s: getattr(s, "lineno", 0)):
            if isinstance(step, ast.If):
                parts.append("if " + ast.unparse(step.test))
            if isinstance(step, ast.Raise) and isinstance(step.exc, ast.Call):
                parts.append("raise " + ast.unparse(step.exc.func))
            if isinstance(step, ast.Return):
                parts.append(ast.unparse(step))
            if isinstance(step, ast.Assign) and ast.unparse(step.targets[0]) in (
                "_fernet_key_source",
                "key_file",
                "use_secure",
                "ctx",
                "chosen",
                "key",
                "value",
                "endpoints",
                "override",
                "custom",
            ):
                parts.append(ast.unparse(step))
        decisions[name] = parts
    for n in ast.walk(tree):
        if isinstance(n, ast.BoolOp) and isinstance(n.values[0], ast.Name) and n.values[0].id == "WORKER_URL":
            decisions["advertised_url"] = ast.unparse(n)
        if (
            (
                isinstance(n, ast.Subscript)
                and isinstance(n.value, ast.Attribute)
                and ast.unparse(n.value) == "os.environ"
            )
            and isinstance(n.slice, ast.Constant)
            and isinstance(n.ctx, ast.Load)
        ):
            env.setdefault(n.slice.value, set()).add("=required")
        if isinstance(n, ast.FunctionDef) and n.name == "endpoint_variable":
            decisions["endpoint_variable"] = [ast.unparse(s) for s in n.body if isinstance(s, ast.Return)]
        if not isinstance(n, ast.Call) or not isinstance(n.func, ast.Attribute) or not n.args:
            continue
        if n.func.attr not in ("getenv", "get") or ast.unparse(n.func) not in ("os.getenv", "os.environ.get"):
            continue
        key = n.args[0]
        if isinstance(key, ast.Constant) and isinstance(key.value, str):
            default = expression(n.args[1]) if len(n.args) > 1 else None
            env.setdefault(key.value, set()).add(default)
        elif ast.unparse(key) in ("BIND_MOUNTS_ENV", "orchestrator.COMPOSE_DIR_ENV", "variable"):
            decisions[ast.unparse(key)] = ast.unparse(n)
    return {
        "defaults": {k: sorted(v, key=repr) for k, v in sorted(env.items())},
        "chain_defaults": chains,
        "constants": constants,
        "precedence": decisions,
    }


def cashpilot(src):
    result = {}
    result["Dockerfile"] = docker(src.read("Dockerfile"))
    worker = src.read("Dockerfile.worker")
    result["Dockerfile.worker"] = docker(worker)
    result["entrypoint.sh"] = shell(src.read("entrypoint.sh"))
    for file in (
        "docker-compose.yml",
        "docker-compose.build.yml",
        "docker-compose.fleet.yml",
        "docker-compose.worker.yml",
        CASA,
        TIPI,
    ):
        result[file] = compose(src.read(file))
    for role in ("cashpilot", "cashpilot-worker", "cashpilot-socket-proxy"):
        path = f"unraid/{role}.xml"
        result[path] = unraid(src.read(path))
    for module in CLI:
        path = f"app/{module}.py"
        result[path] = cli(src.read(path))
    # Both images include the worker modules, the UI also copies the rest of app/.
    shared = set(re.findall(r"\bapp/[\w/]+\.py\b", worker))
    modules = {p for p in src.files("app") if p.endswith(".py")}
    for role, paths in (("shared", shared), ("ui_only", modules - shared)):
        if not paths:
            raise ValueError("missing Python modules")
        result[role] = python_contract(src.read(*sorted(paths)))
    return result


def umbrel(src):
    app = yaml.safe_load(src.read(UMBREL + "umbrel-app.yml"))
    return {
        "manifest": select(app, "manifestVersion id storage version dependencies port path deterministicPassword"),
        "compose": compose(src.read(UMBREL + "docker-compose.yml")),
        "exports": shell(src.read(UMBREL + "exports.sh")),
        "pre-start": shell(src.read(UMBREL + "hooks/pre-start")),
    }


def ha(paths):
    # eb7d191 has no add-on. New manifests need a reviewed positive contract.
    return sorted(
        p
        for p in paths
        if Path(p).name.lower()
        in (
            "config.yaml",
            "config.yml",
            "config.json",
            "repository.yaml",
            "repository.yml",
            "repository.json",
            "build.yaml",
            "build.yml",
            "dockerfile",
            "run.sh",
        )
    )


def diffs(expected, actual, path):
    if type(expected) is not type(actual):
        yield path
    elif isinstance(expected, dict):
        if actual.keys() - expected.keys():
            yield path + " (unexpected fields)"
        for k in expected:
            if k not in actual:
                yield f"{path}/{k} (missing)"
            else:
                yield from diffs(expected[k], actual[k], f"{path}/{k}")
    elif isinstance(expected, list):
        if len(expected) != len(actual):
            yield path + " (length)"
        for index, (left, right) in enumerate(zip(expected, actual, strict=False)):
            yield from diffs(left, right, f"{path}[{index}]")
    elif expected != actual:
        yield path


def negative_checks():
    cases = [
        (docker, 'CMD ["serve", "--port", "8080"]', "8080", "8090"),
        (docker, 'ENTRYPOINT ["/entrypoint.sh"]', "entrypoint", "other"),
        (shell, 'exec su-exec cashpilot "$@"', "cashpilot", "root"),
        (compose, 'services: {ui: {ports: ["127.0.0.1:8080:8080"]}}', "127.0.0.1", "0.0.0.0"),
        (compose, 'services: {worker: {volumes: ["state:/data"]}}', "state", "empty"),
        (compose, 'services: {ui: {environment: ["TZ=${TZ:-UTC}"]}}', ":-", "-"),
        (
            unraid,
            '<Container><Config Target="8081" Default="8081"/></Container>',
            'Default="8081"',
            'Default="0"',
        ),
        (cli, 'p.add_argument("--out", required=True)', "True", "False"),
        (python_contract, 'os.getenv("CASHPILOT_PORT", "8081")', "8081", "8080"),
        (
            python_contract,
            "def _heartbeat_key(): return _worker_key or ENROLL_TOKEN or API_KEY",
            "ENROLL_TOKEN or API_KEY",
            "API_KEY or ENROLL_TOKEN",
        ),
        (python_contract, 'os.environ["DOCKER_HOST"]', "DOCKER_HOST", "HOST"),
        (compose, "services: {ui: {environment: {APP_PORT: 8080}}}", "8080", "8081"),
        (compose, "services: {ui: {}}\nx-casaos: {main: ui}", "main: ui", "main: worker"),
        (ha, "docs/images/banner.svg", "docs/images/banner.svg", "worker/config.yaml"),
    ]
    for index, (extract, original, before, after) in enumerate(cases, 1):
        modified = original.replace(before, after)
        if extract is ha:
            original, modified = [original], [modified]
        if not list(diffs(extract(original), extract(modified), "test")):
            raise ValueError(f"undetected mutation {index}")
    print(f"PASS {len(cases)} synthetic negative checks")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=HERE.parents[3], help="CashPilot root")
    parser.add_argument("--revision", help="read this Git SHA instead of checkout files")
    for name in ("umbrel", "ha"):
        parser.add_argument("--" + name, "--" + name + "-source", type=Path, help=f"optional {name} repository")
        parser.add_argument("--" + name + "-revision", help=f"{name} Git SHA")
    parser.add_argument("--self-test", action="store_true", help="run only synthetic negative checks")
    args = parser.parse_args()
    if args.self_test:
        negative_checks()
        return 0
    reference = yaml.safe_load(HERE.with_name("reference.yml").read_text(encoding="utf-8"))
    failures = []
    for name, extract in (("cashpilot", cashpilot), ("umbrel", umbrel), ("ha", lambda src: ha(src.files()))):
        root = args.source if name == "cashpilot" else getattr(args, name)
        revision = args.revision if name == "cashpilot" else getattr(args, name + "_revision")
        if root is None:
            if revision:
                parser.error(f"--{name}-revision requires --{name}")
            print(f"SKIP {name} (no source supplied)")
            continue
        try:
            data = extract(Source(root, revision))
        except (
            OSError,
            subprocess.CalledProcessError,
            SyntaxError,
            ValueError,
            AttributeError,
            TypeError,
            KeyError,
            IndexError,
            ElementTree.ParseError,
            yaml.YAMLError,
        ) as exc:
            # Never echo source snippets, values, command output or exception details.
            print(f"ERROR {name} extraction ({type(exc).__name__})", file=sys.stderr)
            return 2
        changes = list(diffs(reference[name], data, name))
        failures.extend(changes)
        if not changes:
            if name == "cashpilot":
                count = len(set(data["shared"]["defaults"]) | set(data["ui_only"]["defaults"]))
                chains = len(data["shared"]["chain_defaults"])
                print(
                    f"PASS CashPilot (2 images, 6 Compose files, 3 Unraid templates, 5 CLIs, "
                    f"{count} literal env names, {chains} chain endpoints)"
                )
            elif name == "ha":
                print("GAP HA has no add-on manifests at the baseline. Only absence checked.")
            else:
                print("PASS Umbrel (manifest, Compose, exports and pre-start)")
    for path in failures[:30]:
        print("DRIFT " + path, file=sys.stderr)
    if failures:
        print(f"FAIL {len(failures)} differences", file=sys.stderr)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
