"""Compare pinned Desktop Go and Rust collectors on shared offline responses."""

import argparse
import json
import os
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SHARED = HERE.parent / "collectors"
DESKTOP = "26eaf87ae58ee6db7867257ef38bd1bbe07abf74"
PROVIDERS = ("earnfm", "honeygain", "iproyal", "repocket", "traffmonetizer", "vast-ai")
COMMON = {"desktop-success", "zero", "missing-or-invalid", "denied", "outage"}
VAST = {"desktop-success", "zero", "malformed"}

# Pin both sides of each known difference. Resolving one also requires review.
ZERO = {"state": "reading", "balance": 0, "currency": "USD"}
ERROR = {"state": "error", "balance": None, "currency": None}
DIFFERENCES = {
    "earnfm/missing-or-invalid": (ZERO, ERROR),
    "honeygain/missing-or-invalid": (ZERO, ERROR),
    "repocket/missing-or-invalid": (ZERO, ERROR),
    "traffmonetizer/zero": (ERROR, ZERO),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def export_desktop(repo, root):
    source = root / "desktop"
    source.mkdir()
    archive = root / "desktop.tar"
    subprocess.run(
        [
            "git",
            "-C",
            repo,
            "archive",
            "-o",
            archive,
            DESKTOP,
            "--",
            "go.mod",
            "go.sum",
            "internal",
        ],
        env=dict(
            os.environ,
            GIT_NO_LAZY_FETCH="1",
            GIT_NO_REPLACE_OBJECTS="1",
            GIT_ALLOW_PROTOCOL="",
        ),
        check=True,
    )
    with tarfile.open(archive) as files:
        files.extractall(source, filter="data")
    return source


def build_go(source, root):
    # Add one function to access the package-private dispatch table.
    bridge = source / "internal/collectors/compat_bridge.go"
    require(not bridge.exists(), "unexpected existing overlay target")
    overlay = root / "overlay.json"
    overlay.write_text(json.dumps({"Replace": {str(bridge): str(HERE / "overlay/bridge.go")}}))
    (source / "compatfixture").mkdir()
    shutil.copyfile(HERE / "main.go", source / "compatfixture/main.go")
    binary = root / "go-collectors"
    env = dict(
        os.environ,
        GOENV="off",
        GOWORK="off",
        GOFLAGS="",
        GOTOOLCHAIN="local",
        GOPROXY="off",
        GONOPROXY="none",
        GOVCS="*:off",
        GOSUMDB="off",
    )
    subprocess.run(["go", "version"], cwd=source, env=env, check=True)
    subprocess.run(
        [
            "go",
            "build",
            "-mod=readonly",
            "-buildvcs=false",
            "-overlay",
            overlay,
            "-o",
            binary,
            "./compatfixture",
        ],
        cwd=source,
        env=env,
        check=True,
    )
    return binary


def vectors(source):
    fixtures = {p.stem: json.loads(p.read_bytes()) for p in (SHARED / "fixtures").glob("*.json")}
    files = {}
    for filename in ("collectors.go", "collectors_http_test.go", "collectors_test.go"):
        path = f"internal/collectors/{filename}"
        files[path] = (source / path).read_text(encoding="utf-8")
    # Reuse the source-level dispatch and literal assertions without importing the web app.
    runpy.run_path(str(SHARED / "check.py"))["check_desktop"](files, fixtures)

    inputs = []
    expected = {}
    for slug in PROVIDERS:
        doc = fixtures[slug]
        require(
            doc["slug"] == slug and doc["version"] == 1 and doc["currency"] == "USD",
            slug,
        )
        require(
            doc["arguments"] == {} and "now_unix" not in doc,
            f"{slug}: unexpected inputs",
        )
        cases = doc["cases"]
        ids = VAST if slug == "vast-ai" else COMMON
        require(
            len(cases) == len(ids) and {c["id"] for c in cases} == ids,
            f"{slug}: changed coverage",
        )
        for case in cases:
            name = f"{slug}/{case['id']}"
            require(
                "context" not in case and len(case["responses"]) == 1,
                f"{name}: unsupported inputs",
            )
            step = case["responses"][0]
            require(
                step["method"] == "GET" and step["path_suffix"].startswith("/"),
                f"{name}: invalid request",
            )
            fields = step.keys() - {"method", "path_suffix", "status"}
            denied = 401 if slug in {"earnfm", "traffmonetizer"} else 403
            status = {"denied": denied, "outage": 503}.get(case["id"], 200)
            field = "text" if case["id"] == "malformed" else "json"
            require(fields == {field} and step["status"] == status, f"{name}: invalid response")
            body = step["text"] if "text" in step else json.dumps(step["json"], allow_nan=False)
            inputs.append(
                {
                    "name": name,
                    "slug": slug,
                    "method": step["method"],
                    "path_suffix": step["path_suffix"],
                    "status": step["status"],
                    "body": body,
                }
            )
            want = case["expected"]
            currency = doc["currency"] if want["state"] == "reading" else None
            expected[name] = {
                "state": want["state"],
                "balance": want["balance"],
                "currency": currency,
            }
    return json.dumps(inputs).encode(), expected


def replay(binary, data, root):
    # Do not inherit runner credentials, application state or proxy settings.
    env = {
        "HOME": str(root),
        "CASHPILOT_REPOCKET_FIREBASE_KEY": "fixture",
        "CASHPILOT_EARNFM_SUPABASE_ANON_KEY": "fixture",
    }
    output = subprocess.check_output([binary], input=data, env=env, cwd=root, timeout=30)
    rows = json.loads(output)
    require(isinstance(rows, list), f"{binary.name}: invalid result list")
    return rows


def compare(expected, go, rust):
    require(len(go) == len(rust) == len(expected), "missing or extra replay results")
    require(DIFFERENCES.keys() <= expected.keys(), "missing known difference")
    for (name, want), left, right in zip(expected.items(), go, rust, strict=True):
        for row in (left, right):
            require(row.pop("name") == name, f"{name}: wrong result order or identity")
            require(
                type(row["balance"]) in (float, int, type(None)),
                f"{name}: invalid balance",
            )
        pair = DIFFERENCES.get(name, (want, want))
        require(
            right == want and (left, right) == pair,
            f"{name}: Go={left}, Rust={right}, expected pair={pair}, fixture={want}",
        )
        if name in DIFFERENCES:
            print(f"Known difference {name}: Go={left}, Rust={right}")
    print(
        f"{len(expected) - len(DIFFERENCES)} matches including all 8 Desktop vectors, "
        f"{len(DIFFERENCES)} known differences across {len(PROVIDERS)} collectors"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "desktop",
        type=Path,
        help="local Desktop Git checkout containing the pinned commit",
    )
    parser.add_argument("--candidate", type=Path, required=True, help="built Rust replay executable")
    args = parser.parse_args()
    require(sys.platform == "linux", "run this harness on disposable Linux")
    print(f"Desktop {DESKTOP}, Python {sys.version.split()[0]}", flush=True)
    with tempfile.TemporaryDirectory(prefix="desktop-collectors-") as temp:
        root = Path(temp).resolve()
        source = export_desktop(args.desktop.resolve(), root)
        data, expected = vectors(source)
        reference = build_go(source, root)
        compare(
            expected,
            replay(reference, data, root),
            replay(args.candidate.resolve(), data, root),
        )


if __name__ == "__main__":
    main()
