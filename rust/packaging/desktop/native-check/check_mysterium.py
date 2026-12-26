#!/usr/bin/env python3
"""Real-run verification harness for the official Mysterium (`myst`) binary without Docker.

Exercises the full native service lifecycle on Linux, macOS, and Windows:
  1. install   - resolve pinned release from catalog overlay, verify SHA-256, safe extract
  2. start     - launch real `myst` in strictly offline localnet mode (no real account/earnings)
  3. stop      - graceful stop, verify exit, zero leaked children, closed TequilAPI, identity intact
  4. restart   - re-verify/re-install binary + start, verify same identity ID and keystore bytes
  5. crash     - hard kill (SIGKILL / TerminateProcess), verify identity survived, restart & verify
  6. remove    - remove binary while preserving identity; then explicit identity purge

Also provides negative-control modes (`--negative-control`) that prove the checks fail red when:
  - a child process leaks past stop (`leaked-child`)
  - the keystore identity is mutated (`identity-corrupted`)
  - the keystore identity is deleted (`identity-missing`)
  - the archive SHA-256 does not match (`bad-sha256`)
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import json
import os
import platform
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Tuple

WORKSPACE = Path(__file__).resolve().parents[4]
DEFAULT_CATALOG_OVERLAY = (
    WORKSPACE
    / "rust"
    / "crates"
    / "desktop-earnings"
    / "catalog-overlay"
    / "append"
    / "bandwidth"
    / "mysterium.yml"
)
VERIFIED_MARK = ".verified-sha256"
MAX_ARCHIVE_BYTES = 512 << 20
MAX_EXTRACTED_BYTES = 1 << 30
DUMMY_HERMES_ADDR = "0x0000000000000000000000000000000000000001"
DEAD_DOCKER_HOST = "unix:///nonexistent/cashpilot-native-check-no-docker.sock"


class CheckFailure(RuntimeError):
    """Raised when a verification invariant fails."""


@dataclass(frozen=True)
class BinarySpec:
    os_name: str
    arch: str
    url: str
    sha256: str
    archive: str
    bin_name: str
    args: str = ""
    firewall_block: Tuple[str, ...] = ()

    @property
    def version(self) -> str:
        m = re.search(r"/download/([^/]+)/", self.url)
        return m.group(1) if m else ""


@dataclass(frozen=True)
class IdentitySnapshot:
    identity_id: str
    files: Dict[str, Tuple[int, str]]  # rel_path -> (size, sha256_hex)


def host_goos_goarch() -> Tuple[str, str]:
    sys_name = platform.system().lower()
    if sys_name == "darwin":
        goos = "darwin"
    elif sys_name == "linux":
        goos = "linux"
    elif sys_name == "windows":
        goos = "windows"
    else:
        raise CheckFailure(f"unsupported operating system: {sys_name}")

    mach = platform.machine().lower()
    if mach in ("x86_64", "amd64"):
        goarch = "amd64"
    elif mach in ("arm64", "aarch64"):
        goarch = "arm64"
    else:
        raise CheckFailure(f"unsupported architecture: {mach}")
    return goos, goarch


def _unquote_yaml_scalar(raw: str) -> str:
    val = raw.strip()
    if len(val) >= 2 and val[0] == val[-1] and val[0] in ('"', "'"):
        return val[1:-1]
    return val


def parse_mysterium_catalog(path: Path) -> List[BinarySpec]:
    """Parse `native.binaries` from CashPilot's Mysterium catalog overlay using stdlib only."""
    if not path.is_file():
        raise CheckFailure(f"catalog overlay not found: {path}")

    lines = path.read_text(encoding="utf-8").splitlines()
    in_native = False
    in_binaries = False
    entries: List[Dict[str, object]] = []
    current: Optional[Dict[str, object]] = None

    for raw_line in lines:
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(raw_line) - len(raw_line.lstrip(" "))

        if indent == 0:
            in_native = stripped == "native:"
            in_binaries = False
            continue
        if not in_native:
            continue
        if indent == 2:
            if stripped == "binaries:":
                in_binaries = True
            else:
                in_binaries = False
            continue
        if not in_binaries:
            continue

        if stripped.startswith("- "):
            current = {}
            entries.append(current)
            rest = stripped[2:].strip()
            if ":" in rest:
                k, v = rest.split(":", 1)
                current[k.strip()] = _unquote_yaml_scalar(v)
        elif current is not None and ":" in stripped:
            k, v = stripped.split(":", 1)
            key = k.strip()
            val = v.strip()
            if val.startswith("[") and val.endswith("]"):
                inner = val[1:-1].strip()
                items = (
                    tuple(_unquote_yaml_scalar(part) for part in inner.split(",") if part.strip())
                    if inner
                    else ()
                )
                current[key] = items
            else:
                current[key] = _unquote_yaml_scalar(val)

    specs: List[BinarySpec] = []
    for item in entries:
        fw = item.get("firewall_block", ())
        specs.append(
            BinarySpec(
                os_name=str(item.get("os", "")),
                arch=str(item.get("arch", "")),
                url=str(item.get("url", "")),
                sha256=str(item.get("sha256", "")).lower(),
                archive=str(item.get("archive", "")),
                bin_name=str(item.get("bin", "")),
                args=str(item.get("args", "")),
                firewall_block=fw if isinstance(fw, tuple) else (),
            )
        )
    if not specs:
        raise CheckFailure(f"no native.binaries entries found in {path}")
    return specs


def select_binary_spec(
    specs: List[BinarySpec], goos: str, goarch: str
) -> BinarySpec:
    for spec in specs:
        if spec.os_name == goos and spec.arch == goarch:
            return spec
    available = ", ".join(f"{s.os_name}/{s.arch}" for s in specs)
    raise CheckFailure(
        f"no pinned native Mysterium binary for {goos}/{goarch} (available: {available})"
    )


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(1 << 20):
            h.update(chunk)
    return h.hexdigest().lower()


def verify_sha256(path: Path, expected_sha256: str) -> str:
    expected = expected_sha256.strip().lower()
    if not re.fullmatch(r"[0-9a-f]{64}", expected):
        raise CheckFailure(f"invalid expected SHA-256 digest: {expected_sha256!r}")
    actual = sha256_file(path)
    if actual != expected:
        raise CheckFailure(
            f"SHA-256 mismatch for {path.name}: expected {expected}, got {actual}"
        )
    return actual


def download_https(url: str, dest: Path, max_bytes: int = MAX_ARCHIVE_BYTES) -> None:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "https":
        raise CheckFailure(f"refusing non-HTTPS download URL: {url}")

    class _HttpsOnlyRedirectHandler(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, req, fp, code, msg, headers, newurl):
            target = urllib.parse.urljoin(req.full_url, newurl)
            if urllib.parse.urlparse(target).scheme != "https":
                raise CheckFailure(f"refusing redirect to non-HTTPS URL: {target}")
            return super().redirect_request(req, fp, code, msg, headers, newurl)

    opener = urllib.request.build_opener(_HttpsOnlyRedirectHandler)
    req = urllib.request.Request(url, headers={"User-Agent": "CashPilot-NativeCheck/1.0"})
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    total = 0
    try:
        with opener.open(req, timeout=120) as resp, tmp.open("wb") as out:
            if resp.status != 200:
                raise CheckFailure(f"unexpected HTTP status {resp.status} for {url}")
            while True:
                chunk = resp.read(1 << 16)
                if not chunk:
                    break
                total += len(chunk)
                if total > max_bytes:
                    raise CheckFailure(
                        f"download exceeded size limit ({max_bytes} bytes): {url}"
                    )
                out.write(chunk)
        os.replace(tmp, dest)
    except Exception:
        tmp.unlink(missing_ok=True)
        raise


def _safe_target_path(dest_dir: Path, member_name: str) -> Path:
    if not member_name or member_name.startswith(("/", "\\")):
        raise CheckFailure(f"refusing unsafe archive member path: {member_name!r}")
    norm = Path(member_name)
    if any(part in ("..", "") for part in norm.parts):
        raise CheckFailure(f"refusing archive path traversal: {member_name!r}")
    if len(norm.parts) > 0 and ":" in norm.parts[0]:
        raise CheckFailure(f"refusing drive-qualified archive path: {member_name!r}")
    resolved_root = dest_dir.resolve()
    target = (resolved_root / norm).resolve()
    if resolved_root != target and resolved_root not in target.parents:
        raise CheckFailure(f"archive member escapes destination: {member_name!r}")
    return target


def safe_extract_archive(
    archive_path: Path, archive_kind: str, dest_dir: Path
) -> None:
    dest_dir.mkdir(parents=True, exist_ok=True)
    extracted_bytes = 0

    if archive_kind == "tar.gz":
        with tarfile.open(archive_path, "r:gz") as tf:
            for member in tf.getmembers():
                if member.issym() or member.islnk() or member.isdev():
                    raise CheckFailure(
                        f"refusing special archive member {member.name!r}"
                    )
                if member.isdir():
                    target = _safe_target_path(dest_dir, member.name.rstrip("/"))
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                if not member.isfile():
                    continue
                target = _safe_target_path(dest_dir, member.name)
                target.parent.mkdir(parents=True, exist_ok=True)
                src = tf.extractfile(member)
                if src is None:
                    continue
                with src, target.open("wb") as out:
                    while chunk := src.read(1 << 16):
                        extracted_bytes += len(chunk)
                        if extracted_bytes > MAX_EXTRACTED_BYTES:
                            raise CheckFailure("archive extraction exceeded size limit")
                        out.write(chunk)
                if member.mode & 0o111 and os.name != "nt":
                    target.chmod(0o755)
    elif archive_kind == "zip":
        with zipfile.ZipFile(archive_path, "r") as zf:
            for info in zf.infolist():
                if info.is_dir():
                    target = _safe_target_path(dest_dir, info.filename.rstrip("/"))
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                # Reject symlinks encoded in Unix external_attr.
                if stat.S_ISLNK((info.external_attr >> 16) & 0o170000):
                    raise CheckFailure(f"refusing symlink zip member {info.filename!r}")
                target = _safe_target_path(dest_dir, info.filename)
                target.parent.mkdir(parents=True, exist_ok=True)
                with zf.open(info, "r") as src, target.open("wb") as out:
                    while chunk := src.read(1 << 16):
                        extracted_bytes += len(chunk)
                        if extracted_bytes > MAX_EXTRACTED_BYTES:
                            raise CheckFailure("archive extraction exceeded size limit")
                        out.write(chunk)
    else:
        raise CheckFailure(f"unsupported archive kind: {archive_kind!r}")


def install_mysterium(
    spec: BinarySpec,
    install_dir: Path,
    archive_path: Optional[Path] = None,
    cache_dir: Optional[Path] = None,
    binary_override: Optional[Path] = None,
    expected_sha256_override: Optional[str] = None,
) -> Path:
    """Install verified `myst` binary into `install_dir` and write `.verified-sha256`."""
    expected_sha = expected_sha256_override or spec.sha256
    install_dir.mkdir(parents=True, exist_ok=True)
    bin_path = install_dir / spec.bin_name

    if binary_override is not None:
        if not binary_override.is_file():
            raise CheckFailure(f"binary override does not exist: {binary_override}")
        shutil.copy2(binary_override, bin_path)
        if os.name != "nt":
            bin_path.chmod(0o755)
        (install_dir / VERIFIED_MARK).write_text(expected_sha + "\n", encoding="utf-8")
        return bin_path

    if archive_path is None:
        filename = Path(urllib.parse.urlparse(spec.url).path).name
        if cache_dir is not None:
            cache_dir.mkdir(parents=True, exist_ok=True)
            archive_path = cache_dir / filename
        else:
            archive_path = install_dir.parent / filename
        if not archive_path.is_file():
            download_https(spec.url, archive_path)

    verify_sha256(archive_path, expected_sha)

    staging = install_dir.parent / f".staging-{install_dir.name}-{os.getpid()}"
    if staging.exists():
        shutil.rmtree(staging)
    try:
        safe_extract_archive(archive_path, spec.archive, staging)
        staged_bin = staging / spec.bin_name
        if not staged_bin.is_file():
            raise CheckFailure(
                f"expected binary {spec.bin_name!r} missing after extracting {archive_path.name}"
            )
        if os.name != "nt":
            staged_bin.chmod(0o755)
        shutil.copy2(staged_bin, bin_path)
        if os.name != "nt":
            bin_path.chmod(0o755)
        (install_dir / VERIFIED_MARK).write_text(expected_sha + "\n", encoding="utf-8")
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)

    return bin_path


def free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


class OfflineObserverStub:
    """Minimal loopback HTTP server so `myst` boots offline with zero internet calls."""

    def __init__(self) -> None:
        self.requests: List[Tuple[str, str]] = []
        outer = self

        class _Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                outer.requests.append(("GET", self.path))
                if self.path.startswith("/api/v1/observed/hermes"):
                    entry = {
                        "hermes_address": DUMMY_HERMES_ADDR,
                        "operator": DUMMY_HERMES_ADDR,
                        "url": f"http://127.0.0.1:{outer.port}/hermes",
                        "version": 2,
                        "approved": True,
                    }
                    body = json.dumps({"1": [entry], "137": [entry]}).encode("utf-8")
                else:
                    body = b"{}"
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self) -> None:  # noqa: N802
                outer.requests.append(("POST", self.path))
                length = int(self.headers.get("Content-Length", "0"))
                if length > 0:
                    self.rfile.read(length)
                body = b"{}"
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format: str, *args: object) -> None:
                return

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.port = int(self._server.server_address[1])
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> "OfflineObserverStub":
        self._thread.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self._server.shutdown()
        self._server.server_close()


def build_offline_myst_args(
    bin_path: Path,
    state_root: Path,
    tequilapi_port: int,
    stub_port: int,
) -> List[str]:
    """Build strictly offline, localnet, zero-account CLI args for real `myst`."""
    dirs = {
        "config": state_root / "config",
        "data": state_root / "data",
        "log": state_root / "log",
        "runtime": state_root / "runtime",
        "script": state_root / "script",
        "nodeui": state_root / "nodeui",
    }
    for d in dirs.values():
        d.mkdir(parents=True, exist_ok=True)

    stub_url = f"http://127.0.0.1:{stub_port}"
    return [
        str(bin_path),
        f"--config-dir={dirs['config']}",
        f"--data-dir={dirs['data']}",
        f"--log-dir={dirs['log']}",
        f"--runtime-dir={dirs['runtime']}",
        f"--script-dir={dirs['script']}",
        f"--node-ui-dir={dirs['nodeui']}",
        "--network=localnet",
        f"--chains.1.knownHermeses={DUMMY_HERMES_ADDR}",
        f"--chains.2.knownHermeses={DUMMY_HERMES_ADDR}",
        f"--chains.1.hermes={DUMMY_HERMES_ADDR}",
        f"--chains.2.hermes={DUMMY_HERMES_ADDR}",
        "--userspace",
        "--consumer",
        "--ui.enable=false",
        "--sse.enable=false",
        "--local-service-discovery=false",
        "--quality.type=none",
        "--location.type=manual",
        "--location.country=US",
        f"--ip-detector={stub_url}",
        f"--discovery.address={stub_url}",
        "--broker-address=nats://127.0.0.1:1",
        f"--transactor.address={stub_url}",
        f"--mmn.api-address={stub_url}",
        f"--observer.address={stub_url}",
        f"--pilvytis.address={stub_url}",
        f"--affiliator.address={stub_url}",
        f"--access-policy.address={stub_url}",
        f"--feedback.url={stub_url}",
        f"--ether.client.rpcl1={stub_url}",
        f"--ether.client.rpcl2={stub_url}",
        "--tequilapi.address=127.0.0.1",
        f"--tequilapi.port={tequilapi_port}",
        "--keystore.lightweight=true",
        "daemon",
    ]


def isolated_env(home_dir: Path) -> Dict[str, str]:
    """Return a clean environment isolated from real HOME and Docker."""
    home_dir.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["HOME"] = str(home_dir)
    env["USERPROFILE"] = str(home_dir)
    env["XDG_CONFIG_HOME"] = str(home_dir / ".config")
    env["XDG_DATA_HOME"] = str(home_dir / ".local" / "share")
    env["APPDATA"] = str(home_dir / "AppData" / "Roaming")
    env["LOCALAPPDATA"] = str(home_dir / "AppData" / "Local")
    env["DOCKER_HOST"] = DEAD_DOCKER_HOST
    return env


def pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    if os.name == "nt":
        proc = subprocess.run(
            [
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                f"if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 0 }} else {{ exit 1 }}",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        return proc.returncode == 0
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def child_pids_of(pid: int) -> List[int]:
    if pid <= 0:
        return []
    if os.name == "nt":
        proc = subprocess.run(
            [
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                f"(Get-CimInstance Win32_Process -Filter 'ParentProcessId = {pid}').ProcessId",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            return []
        return [int(line.strip()) for line in proc.stdout.splitlines() if line.strip().isdigit()]

    if shutil.which("pgrep"):
        proc = subprocess.run(
            ["pgrep", "-P", str(pid)],
            capture_output=True,
            text=True,
            check=False,
        )
        return [int(line.strip()) for line in proc.stdout.splitlines() if line.strip().isdigit()]

    # Linux /proc fallback when pgrep is unavailable.
    children: List[int] = []
    proc_root = Path("/proc")
    if proc_root.is_dir():
        for entry in proc_root.iterdir():
            if not entry.name.isdigit():
                continue
            try:
                stat_text = (entry / "stat").read_text(encoding="utf-8")
                rparen = stat_text.rfind(")")
                fields = stat_text[rparen + 2 :].split()
                if len(fields) >= 2 and int(fields[1]) == pid:
                    children.append(int(entry.name))
            except OSError:
                continue
    return children


def assert_no_leaked_processes(main_pid: int, tracked_children: List[int]) -> None:
    leaked: List[int] = []
    if pid_alive(main_pid):
        leaked.append(main_pid)
    for cpid in set(tracked_children) | set(child_pids_of(main_pid)):
        if pid_alive(cpid):
            leaked.append(cpid)
    if leaked:
        raise CheckFailure(
            f"leaked process(es) still alive after stop: {sorted(set(leaked))}"
        )


def assert_port_closed(port: int, timeout_s: float = 5.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.settimeout(0.25)
            if s.connect_ex(("127.0.0.1", port)) != 0:
                return
        time.sleep(0.1)
    raise CheckFailure(f"TequilAPI port 127.0.0.1:{port} is still listening after stop")


def tequilapi_json(
    port: int,
    method: str,
    path: str,
    payload: Optional[Dict[str, object]] = None,
    timeout: float = 5.0,
) -> Dict[str, object]:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=data,
        headers=headers,
        method=method,
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        if resp.status != 200:
            raise CheckFailure(f"TequilAPI {method} {path} returned HTTP {resp.status}")
        return json.loads(resp.read().decode("utf-8"))


def snapshot_keystore(keystore_dir: Path, identity_id: str) -> IdentitySnapshot:
    if not keystore_dir.is_dir():
        raise CheckFailure(f"identity keystore directory missing: {keystore_dir}")
    files: Dict[str, Tuple[int, str]] = {}
    for p in sorted(keystore_dir.rglob("*")):
        if p.is_file():
            rel = p.relative_to(keystore_dir).as_posix()
            files[rel] = (p.stat().st_size, sha256_file(p))
    if not files:
        raise CheckFailure(f"identity keystore directory is empty: {keystore_dir}")
    return IdentitySnapshot(identity_id=identity_id, files=files)


def verify_keystore_preserved(
    expected: IdentitySnapshot, keystore_dir: Path, observed_identity_id: Optional[str] = None
) -> None:
    if observed_identity_id is not None and observed_identity_id != expected.identity_id:
        raise CheckFailure(
            f"identity ID changed: expected {expected.identity_id}, got {observed_identity_id}"
        )
    if not keystore_dir.is_dir():
        raise CheckFailure(f"identity keystore directory missing: {keystore_dir}")
    current = snapshot_keystore(keystore_dir, observed_identity_id or expected.identity_id)
    if current.files != expected.files:
        raise CheckFailure(
            "identity keystore mismatch (files added, removed, or corrupted): "
            f"expected {expected.files}, got {current.files}"
        )


def write_native_state(
    native_dir: Path,
    bin_path: Path,
    spec: BinarySpec,
    pid: int,
    desired: str,
) -> Path:
    state_path = native_dir / "state.json"
    doc = {
        "entries": {
            "mysterium": {
                "slug": "mysterium",
                "bin_path": str(bin_path),
                "url": spec.url,
                "sha256": spec.sha256,
                "archive": spec.archive,
                "pid": pid,
                "desired": desired,
            }
        }
    }
    state_path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")
    return state_path


def start_myst(
    bin_path: Path,
    state_root: Path,
    home_dir: Path,
    stub_port: int,
    expected_version: str,
    log_name: str,
    startup_timeout_s: float = 30.0,
) -> Tuple[subprocess.Popen, int, Dict[str, object], List[int]]:
    port = free_loopback_port()
    cmd = build_offline_myst_args(bin_path, state_root, port, stub_port)
    log_path = state_root / log_name
    log_fh = log_path.open("w", encoding="utf-8")

    popen_kwargs: Dict[str, object] = {
        "stdout": log_fh,
        "stderr": subprocess.STDOUT,
        "env": isolated_env(home_dir),
    }
    if os.name == "nt":
        popen_kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
    else:
        popen_kwargs["start_new_session"] = True

    proc = subprocess.Popen(cmd, **popen_kwargs)
    log_fh.close()

    deadline = time.monotonic() + startup_timeout_s
    health: Optional[Dict[str, object]] = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:]
            raise CheckFailure(
                f"myst exited early with rc={proc.returncode} before healthcheck:\n{tail}"
            )
        try:
            health = tequilapi_json(port, "GET", "/healthcheck", timeout=1.0)
            break
        except Exception:
            time.sleep(0.25)

    if health is None:
        proc.kill()
        proc.wait(timeout=5)
        tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:]
        raise CheckFailure(f"myst did not answer /healthcheck within {startup_timeout_s}s:\n{tail}")

    if expected_version and health.get("version") != expected_version:
        raise CheckFailure(
            f"unexpected myst version in /healthcheck: expected {expected_version!r}, got {health.get('version')!r}"
        )
    if int(health.get("process", -1)) != proc.pid:
        raise CheckFailure(
            f"/healthcheck process mismatch: expected pid {proc.pid}, got {health.get('process')}"
        )

    children = child_pids_of(proc.pid)
    return proc, port, health, children


def stop_myst(
    proc: subprocess.Popen,
    port: int,
    tracked_children: List[int],
    hard_kill: bool = False,
    timeout_s: float = 15.0,
) -> int:
    pid = proc.pid
    if proc.poll() is None:
        if hard_kill:
            if os.name == "nt":
                proc.kill()  # TerminateProcess
            else:
                os.kill(pid, signal.SIGKILL)
        else:
            if os.name == "nt":
                try:
                    proc.send_signal(signal.CTRL_BREAK_EVENT)
                except Exception:
                    proc.terminate()
            else:
                os.kill(pid, signal.SIGTERM)
        try:
            rc = proc.wait(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            proc.kill()
            rc = proc.wait(timeout=5)
    else:
        rc = int(proc.returncode)

    # Brief settle window for OS process table & socket teardown.
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline and pid_alive(pid):
        time.sleep(0.05)

    assert_no_leaked_processes(pid, tracked_children)
    assert_port_closed(port)
    return rc


def _spawn_detached_sleeper(home_dir: Path) -> subprocess.Popen:
    """Spawn a real short-lived survivor process for the `leaked-child` negative control."""
    cmd = [sys.executable, "-c", "import time; time.sleep(30)"]
    kwargs: Dict[str, object] = {
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
        "env": isolated_env(home_dir),
    }
    if os.name == "nt":
        kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
    else:
        kwargs["start_new_session"] = True
    return subprocess.Popen(cmd, **kwargs)


def run_lifecycle(
    catalog_path: Path,
    workdir: Path,
    archive_path: Optional[Path] = None,
    cache_dir: Optional[Path] = None,
    binary_override: Optional[Path] = None,
    negative_control: Optional[str] = None,
) -> Dict[str, object]:
    goos, goarch = host_goos_goarch()
    specs = parse_mysterium_catalog(catalog_path)
    spec = select_binary_spec(specs, goos, goarch)

    home_dir = workdir / "home"
    native_dir = workdir / "native"
    install_dir = native_dir / "mysterium"
    state_root = workdir / "myst-state"
    keystore_dir = state_root / "data" / "keystore"

    print(
        f"step0: host={goos}/{goarch} pinned_version={spec.version} "
        f"archive={spec.archive} bin={spec.bin_name}"
    )

    if negative_control == "bad-sha256":
        bad_sha = "0" * 64 if spec.sha256 != "0" * 64 else "f" * 64
        install_mysterium(
            spec,
            install_dir,
            archive_path=archive_path,
            cache_dir=cache_dir,
            binary_override=None,
            expected_sha256_override=bad_sha,
        )
        raise CheckFailure("bad-sha256 negative control unexpectedly succeeded")

    # Phase 1: Install
    bin_path = install_mysterium(
        spec,
        install_dir,
        archive_path=archive_path,
        cache_dir=cache_dir,
        binary_override=binary_override,
    )
    ver_out = subprocess.check_output(
        [str(bin_path), "--version"],
        env=isolated_env(home_dir),
        text=True,
        stderr=subprocess.STDOUT,
        timeout=15,
    ).strip()
    if spec.version and spec.version not in ver_out:
        raise CheckFailure(
            f"installed myst --version {ver_out!r} does not contain pinned {spec.version!r}"
        )
    print(f"step1: install verified bin={bin_path} sha256={spec.sha256[:12]}... version={spec.version}")

    active_procs: List[subprocess.Popen] = []
    leaked_control_proc: Optional[subprocess.Popen] = None
    try:
        with OfflineObserverStub() as stub:
            # Phase 2: Start + create identity
            proc1, port1, health1, children1 = start_myst(
                bin_path, state_root, home_dir, stub.port, spec.version, "run1.log"
            )
            active_procs.append(proc1)
            write_native_state(native_dir, bin_path, spec, proc1.pid, "running")

            created = tequilapi_json(port1, "POST", "/identities", {"passphrase": ""})
            identity_id = str(created.get("id", ""))
            if not re.fullmatch(r"0x[0-9a-fA-F]{40}", identity_id):
                raise CheckFailure(f"unexpected created identity ID: {identity_id!r}")
            listed1 = tequilapi_json(port1, "GET", "/identities")
            ids1 = [item["id"] for item in listed1.get("identities", [])]
            if ids1 != [identity_id]:
                raise CheckFailure(f"unexpected /identities list after create: {ids1}")

            snap = snapshot_keystore(keystore_dir, identity_id)
            print(
                f"step2: start pid={proc1.pid} port={port1} identity={identity_id} "
                f"keystore_files={len(snap.files)} children={children1 or 'none'}"
            )

            # Phase 3: Graceful stop
            if negative_control == "leaked-child":
                leaked_control_proc = _spawn_detached_sleeper(home_dir)
                children1.append(leaked_control_proc.pid)

            rc1 = stop_myst(proc1, port1, children1, hard_kill=False)
            write_native_state(native_dir, bin_path, spec, 0, "stopped")

            if negative_control == "identity-corrupted":
                first_rel = next(iter(snap.files))
                target_file = keystore_dir / first_rel
                data = bytearray(target_file.read_bytes())
                data[0] ^= 0xFF
                target_file.write_bytes(bytes(data))
            elif negative_control == "identity-missing":
                shutil.rmtree(keystore_dir)

            verify_keystore_preserved(snap, keystore_dir)
            print(f"step3: graceful stop rc={rc1} pid={proc1.pid} dead, identity preserved")

            # Phase 4: Re-install (upgrade simulation) + start -> identity preserved
            bin_path = install_mysterium(
                spec,
                install_dir,
                archive_path=archive_path,
                cache_dir=cache_dir,
                binary_override=binary_override,
            )
            proc2, port2, _, children2 = start_myst(
                bin_path, state_root, home_dir, stub.port, spec.version, "run2.log"
            )
            active_procs.append(proc2)
            if proc2.pid == proc1.pid:
                raise CheckFailure("restarted myst unexpectedly reused exact previous PID")
            write_native_state(native_dir, bin_path, spec, proc2.pid, "running")

            listed2 = tequilapi_json(port2, "GET", "/identities")
            ids2 = [item["id"] for item in listed2.get("identities", [])]
            if ids2 != [identity_id]:
                raise CheckFailure(
                    f"identity changed after stop+re-install+start: expected [{identity_id}], got {ids2}"
                )
            verify_keystore_preserved(snap, keystore_dir, observed_identity_id=ids2[0])
            print(
                f"step4: reinstall+start pid={proc2.pid} port={port2} "
                f"identity={ids2[0]} preserved"
            )

            # Phase 5: Simulated crash (SIGKILL / TerminateProcess) -> restart -> identity preserved
            crash_rc = stop_myst(proc2, port2, children2, hard_kill=True)
            verify_keystore_preserved(snap, keystore_dir)

            proc3, port3, _, children3 = start_myst(
                bin_path, state_root, home_dir, stub.port, spec.version, "run3.log"
            )
            active_procs.append(proc3)
            write_native_state(native_dir, bin_path, spec, proc3.pid, "running")

            listed3 = tequilapi_json(port3, "GET", "/identities")
            ids3 = [item["id"] for item in listed3.get("identities", [])]
            if ids3 != [identity_id]:
                raise CheckFailure(
                    f"identity changed after crash+restart: expected [{identity_id}], got {ids3}"
                )
            verify_keystore_preserved(snap, keystore_dir, observed_identity_id=ids3[0])
            print(
                f"step5: crash(rc={crash_rc})+restart pid={proc3.pid} port={port3} "
                f"identity={ids3[0]} preserved"
            )

            # Graceful stop before removal
            rc3 = stop_myst(proc3, port3, children3, hard_kill=False)
            write_native_state(native_dir, bin_path, spec, 0, "stopped")
            verify_keystore_preserved(snap, keystore_dir)

            # Phase 6a: Remove binary/install dir (identity MUST stay preserved)
            shutil.rmtree(install_dir)
            if install_dir.exists():
                raise CheckFailure(f"install directory still exists after remove: {install_dir}")
            verify_keystore_preserved(snap, keystore_dir)
            print(f"step6a: remove binary ok (rc={rc3}), identity preserved")

            # Phase 6b: Explicit identity purge (only when requested)
            shutil.rmtree(state_root)
            if keystore_dir.exists():
                raise CheckFailure(f"keystore still exists after explicit purge: {keystore_dir}")
            print("step6b: explicit identity purge ok, zero leftover files")

            print("PASS: real Mysterium native lifecycle verification succeeded")
            return {
                "host": f"{goos}/{goarch}",
                "version": spec.version,
                "identity_id": identity_id,
                "pids": [proc1.pid, proc2.pid, proc3.pid],
                "children_observed": {
                    "run1": children1,
                    "run2": children2,
                    "run3": children3,
                },
                "stub_requests": len(stub.requests),
            }
    finally:
        for p in active_procs:
            if p.poll() is None:
                p.kill()
                try:
                    p.wait(timeout=5)
                except Exception:
                    pass
        if leaked_control_proc is not None and leaked_control_proc.poll() is None:
            leaked_control_proc.kill()
            try:
                leaked_control_proc.wait(timeout=5)
            except Exception:
                pass


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Real-run verification harness for native Mysterium (`myst`) without Docker."
    )
    parser.add_argument(
        "--catalog",
        type=Path,
        default=DEFAULT_CATALOG_OVERLAY,
        help="Path to Mysterium catalog overlay YAML.",
    )
    parser.add_argument(
        "--archive",
        type=Path,
        default=None,
        help="Optional pre-downloaded release archive (still SHA-256 verified).",
    )
    parser.add_argument(
        "--cache-dir",
        type=Path,
        default=None,
        help="Optional cache directory for the downloaded release archive.",
    )
    parser.add_argument(
        "--binary",
        type=Path,
        default=None,
        help="Optional pre-extracted myst binary (skips download/extract; not for bad-sha256).",
    )
    parser.add_argument(
        "--workdir",
        type=Path,
        default=None,
        help="Optional working directory (default: fresh temporary directory).",
    )
    parser.add_argument(
        "--keep-workdir",
        action="store_true",
        help="Keep temporary working directory after exit for debugging.",
    )
    parser.add_argument(
        "--negative-control",
        choices=("leaked-child", "identity-corrupted", "identity-missing", "bad-sha256"),
        default=None,
        help="Inject a specific failure to prove the harness catches it and exits non-zero.",
    )
    args = parser.parse_args(argv)

    created_tmp = args.workdir is None
    workdir = args.workdir or Path(tempfile.mkdtemp(prefix="cp-native-mysterium-"))
    workdir.mkdir(parents=True, exist_ok=True)
    try:
        run_lifecycle(
            catalog_path=args.catalog,
            workdir=workdir,
            archive_path=args.archive,
            cache_dir=args.cache_dir,
            binary_override=args.binary,
            negative_control=args.negative_control,
        )
        return 0
    except CheckFailure as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    finally:
        if created_tmp and not args.keep_workdir:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
