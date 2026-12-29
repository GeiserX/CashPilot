"""Tests for 4.0 compatibility python shim (D8, Q2, Q4, Finding #8) and cashpilot CLI alias (q5)."""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCKER_DIR = ROOT / "rust" / "packaging" / "docker"
COMPAT_PYTHON = DOCKER_DIR / "compat-python.sh"
CASHPILOT_CLI = DOCKER_DIR / "cashpilot-cli.sh"

UNRAID_POLICY_CMD = (
    "import sys; from app.socket_policy import policy, digest; "
    "sys.stdout.write(policy()); "
    "print('Proxy policy fingerprint:', digest(), file=sys.stderr)"
)


def _make_stub(path: Path, body: str) -> None:
    path.write_text(f"#!/bin/sh\n{body}\n")
    path.chmod(0o755)


def _copy_shim_with_test_bins(
    src: Path, tmp_path: Path, worker: Path | None = None, server: Path | None = None
) -> Path:
    """Substitute hardcoded /app paths in a temp copy for host testing (Finding #8c:
    shipped shims expose no env-var override hooks)."""
    text = src.read_text(encoding="utf-8")
    if worker is not None:
        text = text.replace("/app/cashpilot-worker", str(worker))
    if server is not None:
        text = text.replace("/app/cashpilot-server", str(server))
    dst = tmp_path / src.name
    dst.write_text(text, encoding="utf-8")
    dst.chmod(0o755)
    return dst


def test_shipped_shims_have_no_env_binary_override_hooks() -> None:
    """Finding #8c: CP_WORKER_BIN / CP_SERVER_BIN must not exist in shipped shims."""
    for shim in (COMPAT_PYTHON, CASHPILOT_CLI):
        text = shim.read_text(encoding="utf-8")
        assert "CP_WORKER_BIN" not in text, shim.name
        assert "CP_SERVER_BIN" not in text, shim.name


def test_compat_python_forwards_owner_migrate_argv_exit_and_stderr(tmp_path: Path) -> None:
    """Q2: python -m app.owner_migrate forwards exact argv, exit code, and stderr."""
    worker = tmp_path / "cashpilot-worker"
    argv_log = tmp_path / "argv.txt"
    _make_stub(
        worker,
        f'printf "%s\\n" "$@" > "{argv_log}"\n'
        'echo "migrate-owners: not implemented in this build yet; volumes not changed" >&2\n'
        "exit 42",
    )
    shim = _copy_shim_with_test_bins(COMPAT_PYTHON, tmp_path, worker=worker)
    res = subprocess.run(
        ["/bin/sh", str(shim), "-m", "app.owner_migrate", "--flag", "val with space"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 42
    assert "not implemented in this build yet; volumes not changed" in res.stderr
    assert argv_log.read_text().splitlines() == ["migrate-owners", "--flag", "val with space"]


def test_compat_python_forwards_socket_policy_and_users(tmp_path: Path) -> None:
    worker = tmp_path / "cashpilot-worker"
    server = tmp_path / "cashpilot-server"
    _make_stub(worker, 'printf "worker:%s\\n" "$*"')
    _make_stub(server, 'printf "server:%s\\n" "$*"')
    shim = _copy_shim_with_test_bins(COMPAT_PYTHON, tmp_path, worker=worker, server=server)

    res = subprocess.run(
        ["/bin/sh", str(shim), "-m", "app.socket_policy", "--passes", "2"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0
    assert res.stdout.strip() == "worker:policy compose-patch --passes 2"

    res_users = subprocess.run(
        ["/bin/sh", str(shim), "-m", "app.users", "list"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_users.returncode == 0, res_users.stderr
    assert res_users.stdout.strip() == "server:users list"

    res_backup = subprocess.run(
        ["/bin/sh", str(shim), "-m", "app.state_backup", "keygen"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_backup.returncode == 0, res_backup.stderr
    assert res_backup.stdout.strip() == "server:backup keygen"

    res_retire = subprocess.run(
        ["/bin/sh", str(shim), "-m", "app.worker_retire"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_retire.returncode == 0, res_retire.stderr
    assert res_retire.stdout.strip() == "worker:retire"


def test_compat_python_exact_unraid_c_and_refuses_variants_and_extra_args(tmp_path: Path) -> None:
    """Q4 & Finding #8e: exact 3.7 Unraid -c string is forwarded; 1-char variants and `-c CMD extra` are refused."""
    worker = tmp_path / "cashpilot-worker"
    _make_stub(worker, 'printf "unraid:%s\\n" "$*"')
    shim = _copy_shim_with_test_bins(COMPAT_PYTHON, tmp_path, worker=worker)

    ok = subprocess.run(
        ["/bin/sh", str(shim), "-c", UNRAID_POLICY_CMD],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert ok.returncode == 0, ok.stderr
    assert ok.stdout.strip() == "unraid:policy render --unraid-stderr"

    # One-character variants and extra trailing argument MUST be refused.
    for argv in (
        ["-c", UNRAID_POLICY_CMD + " "],
        ["-c", UNRAID_POLICY_CMD.replace("digest()", "digest( )")],
        ["-c", UNRAID_POLICY_CMD, "extra"],
        ["-c", "import os; os.system('id')"],
    ):
        bad = subprocess.run(
            ["/bin/sh", str(shim), *argv],
            env={"PATH": os.environ["PATH"]},
            capture_output=True,
            text=True,
            check=False,
        )
        assert bad.returncode != 0, f"variant unexpectedly succeeded: {argv!r}"
        assert "Supported compatibility invocations" in bad.stderr


def test_compat_python_refuses_unknown_module_or_script() -> None:
    """Test directly against the shipped shim."""
    for args in (["-m", "http.server"], ["-m", "app.unknown"], ["script.py"], []):
        res = subprocess.run(
            ["/bin/sh", str(COMPAT_PYTHON), *args],
            env={"PATH": os.environ["PATH"]},
            capture_output=True,
            text=True,
            check=False,
        )
        assert res.returncode != 0
        assert "Supported compatibility invocations" in res.stderr


def test_cashpilot_cli_alias_dispatches_to_available_binary(tmp_path: Path) -> None:
    server = tmp_path / "cashpilot-server"
    worker = tmp_path / "cashpilot-worker"
    _make_stub(server, 'printf "srv:%s\\n" "$*"')
    _make_stub(worker, 'printf "wrk:%s\\n" "$*"')

    (tmp_path / "s").mkdir(exist_ok=True)
    shim_srv = _copy_shim_with_test_bins(CASHPILOT_CLI, tmp_path / "s", worker=tmp_path / "missing", server=server)
    res_srv = subprocess.run(
        ["/bin/sh", str(shim_srv), "check", "--json"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_srv.returncode == 0
    assert res_srv.stdout.strip() == "srv:check --json"

    (tmp_path / "w").mkdir(exist_ok=True)
    shim_wrk = _copy_shim_with_test_bins(CASHPILOT_CLI, tmp_path / "w", worker=worker, server=tmp_path / "missing")
    res_wrk = subprocess.run(
        ["/bin/sh", str(shim_wrk), "check", "--json"],
        env={"PATH": os.environ["PATH"]},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_wrk.returncode == 0
    assert res_wrk.stdout.strip() == "wrk:check --json"


def test_flat_image_builds_stage_every_script_their_dockerfile_copies() -> None:
    """A script that a Dockerfile copies must be staged for that role, or the image build stops."""
    for source in (ROOT / ".github" / "workflows" / "rust.yml", DOCKER_DIR / "README.md"):
        text = source.read_text(encoding="utf-8")
        loop = text.split("for role in server worker; do", 1)[1].split("docker build ", 1)[0]
        blocks = {
            role: "".join(re.findall(rf'if \[ "\$role" = {role} \]; then\n(.*?)\n +fi\n', loop, re.DOTALL))
            for role in ("server", "worker")
        }
        shared = loop
        for block in blocks.values():
            assert block, source.name
            shared = shared.replace(block, "")
        for role, recipe in (("server", "Dockerfile"), ("worker", "Dockerfile.worker")):
            copied = re.findall(r"^COPY (\S+\.sh) ", (DOCKER_DIR / recipe).read_text(encoding="utf-8"), re.MULTILINE)
            assert "compat-python.sh" in copied, recipe
            staged = set(re.findall(r"packaging/docker/(\S+\.sh) ", shared + blocks[role]))
            assert set(copied) <= staged, (source.name, recipe, set(copied) - staged)

        # Both flat builds and the multi-architecture release use the exact
        # helper bytes that the server hashes for the Fleet page.
        helpers = {"cashpilot-vm", "cashpilot-gvisor"}
        recipe = (DOCKER_DIR / "Dockerfile").read_text(encoding="utf-8")
        copied_helpers = set(re.findall(r"^COPY scripts/(\S+) /app/scripts/\1$", recipe, re.MULTILINE))
        assert copied_helpers == helpers
        release = (ROOT / ".github/workflows/build.yml").read_text(encoding="utf-8")
        server = release.split("  build-ui:", 1)[1].split("      - id: build", 1)[0]
        for name in copied_helpers:
            assert f'install -m 0644 ../scripts/{name} "$stage/$role/scripts/{name}"' in blocks["server"]
            assert f"install -m 0644 scripts/{name} rust/packaging/docker/scripts/{name}" in server
