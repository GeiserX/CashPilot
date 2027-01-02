"""Exercise the pinned Go daemon and disposable Rust Desktop on hosted Linux."""

import argparse
import os
import signal
import subprocess
import sys
from contextlib import contextmanager, suppress
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

PIN = "968759f19db9b2c45f8f99561a05dea6d0df57ad"
DAEMON_SHA256 = "9ee16b3c65d1d5a38dd46274b0527e81ff70ccd91273f575984d66eacd3da4d8"
GO_START = b"fixture: helper\ncashpilot: starting daemon (headless native-earner supervisor + fleet API, no GUI)\n"
GO_READY = GO_START + "cashpilot: daemon started; supervising native earners — send SIGINT/SIGTERM to stop\n".encode()
GO_STOPPED = (
    b"cashpilot: signal received, shutting down daemon\nfixture: shutdown canceled=true\ncashpilot: daemon stopped\n"
)
GO_FAILURE = GO_START + b"fixture: shutdown canceled=false\ndaemon core init failed: synthetic startup failure\n"


def equal(label, actual, expected):
    if actual != expected:
        raise SystemExit(f"{label}: expected {expected!r}, got {actual!r}")


def interrupt(signum, frame):
    if signum == signal.SIGALRM:
        raise TimeoutError("lifecycle deadline exceeded")
    raise SystemExit(128 + signum)


@contextmanager
def process(command, cwd, env, timeout, **streams):
    # Give even the offline Go compiler its own group so a timeout also stops
    # any compiler workers. Neither lifecycle executable starts children.
    # Defer cancellation across spawn and reap without blocking signals in
    # the child. A signal during Popen must not strand a detached process.
    pending = []

    def defer(signum, frame):
        pending.append(signum)

    def handle(handler):
        signal.signal(signal.SIGINT, handler)
        signal.signal(signal.SIGTERM, handler)

    handle(defer)
    try:
        with subprocess.Popen(
            command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, start_new_session=True, **streams
        ) as child:
            try:
                handle(interrupt)
                if pending:
                    raise SystemExit(128 + pending[0])
                signal.alarm(timeout)
                yield child
            finally:
                # A signal can land between these two steps, before defer is
                # installed. The child must still be killed and reaped then.
                try:
                    signal.alarm(0)
                    handle(defer)
                finally:
                    if child.returncode is None:
                        with suppress(ProcessLookupError):
                            os.killpg(child.pid, signal.SIGKILL)
                        child.wait()
    finally:
        handle(interrupt)
    if pending:
        raise SystemExit(128 + pending[0])


def build_reference(source, root):
    code = (source / "daemon.go").read_bytes()
    equal(f"daemon.go at {PIN}", sha256(code).hexdigest(), DAEMON_SHA256)
    module = root / "module"
    config = module / "internal/config"
    config.mkdir(parents=True)
    (module / "go.mod").write_text("module github.com/GeiserX/CashPilot-Desktop\n\ngo 1.26.0\n")
    (module / "daemon.go").write_bytes(code)
    (module / "fixture.go").write_bytes(Path(__file__).with_name("fixture.go").read_bytes())
    (config / "config.go").write_text('package config\nfunc AppDataDir() (string, error) { return ".", nil }\n')
    binary = root / "reference"
    env = {
        "PATH": os.environ["PATH"],
        "HOME": str(root),
        "TMPDIR": str(root),
        "GOCACHE": str(root / "cache"),
        "GOENV": "off",
        "GOWORK": "off",
        "GOTOOLCHAIN": "local",
        "GOPROXY": "off",
        "GOSUMDB": "off",
        "GOVCS": "*:off",
        "CGO_ENABLED": "0",
    }
    with process(["go", "build", "-buildvcs=false", "-mod=readonly", "-o", binary, "."], module, env, 300) as child:
        equal("Go build", child.wait(), 0)
    return binary


def run(command, work, sig, ready, output, error=b"", *, check_store=False):
    work.mkdir()
    tmp = work
    if sig is None:
        # A regular file fails even for privileged runners, unlike chmod.
        tmp = work / "blocked"
        tmp.touch()
    env = {"HOME": str(work), "TMPDIR": str(tmp)}
    label = work.name
    with process(command, work, env, 20, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        if sig is not None:
            # Read exactly the readiness prefix, including its newline. The
            # deadline covers partial writes, missing newlines and process exit.
            equal(f"{label} readiness", child.stdout.read(len(ready)), ready)
            if check_store:
                stores = list(work.rglob("cashpilot-desktop.db"))
                equal(f"{label} active stores", len(stores), 1)
                if not stores[0].is_file() or not stores[0].stat().st_size:
                    raise SystemExit(f"{label}: missing SQLite data at readiness")
            if child.poll() is not None:
                raise SystemExit(f"{label}: exited before {sig.name}")
            child.send_signal(sig)
        equal(f"{label} stdout", child.stdout.read(len(output) + 1), output)
        equal(f"{label} stderr", child.stderr.read(len(error) + 1), error)
        status = child.wait()
    if sig is None:
        equal(f"{label} blocker size", tmp.stat().st_size, 0)
        tmp.unlink()
    equal(f"{label} leftover files", list(work.iterdir()), [])
    return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    if sys.platform != "linux":
        parser.error("use a disposable Linux runner")
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGALRM):
        signal.signal(sig, interrupt)
    rust = [args.candidate.resolve(strict=True), "--daemon", "--disposable"]
    with TemporaryDirectory(prefix="desktop-lifecycle-") as directory:
        root = Path(directory).resolve()
        go = [build_reference(args.source, root)]
        for sig in (signal.SIGINT, signal.SIGTERM):
            expected = run(go, root / f"go-{sig.name}", sig, GO_READY, GO_STOPPED)
            equal(f"Go {sig.name} status", expected, 0)
            actual = run(
                rust, root / f"rust-{sig.name}", sig, b"desktop ready\n", b"desktop stopped\n", check_store=True
            )
            equal(f"Rust {sig.name} status", actual, expected)
            print(f"{sig.name} matched readiness, shutdown and cleanup")

        expected = run(go, root / "go-failure", None, b"", GO_FAILURE)
        equal("Go startup failure status", expected, 1)
        actual = run(
            rust, root / "rust-failure", None, b"", b"", b"CashPilot Club Desktop: could not start desktop core\n"
        )
        equal("Rust startup failure status", actual, expected)
        print("Startup failure matched exit status and cleanup")


if __name__ == "__main__":
    main()
