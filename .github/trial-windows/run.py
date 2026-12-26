"""Run just the outer test. Its own child, capture and leak assertions stay intact."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

TEST = "gui::secrets_test::no_secret_reaches_the_window_or_a_log"


def program(build):
    found = []
    with open(build, encoding="utf-8-sig") as lines:
        for line in lines:
            item = json.loads(line)
            if (item["reason"] == "compiler-artifact"
                    and item["target"]["name"] == "cashpilot-desktop"
                    and item["profile"]["test"] and item.get("executable")):
                found.append(Path(item["executable"]).resolve(strict=True))
    exe, = found
    return exe


def trace(path):
    if not path.is_file():
        print("No trace from the test process", flush=True)
        return False
    rows = path.read_text().splitlines()
    # Never forward arguments or test stdout. The trace is a separate, narrow channel.
    if not all(re.fullmatch(r"pid=\d+ \d+ms (before|after|enter|leave|stage) [a-z0-9_-]+ line=\d+", r)
               for r in rows):
        raise RuntimeError("invalid trace")
    print("\n".join(rows), flush=True)
    before = [r.split()[3] for r in rows if " before " in r]
    after = [r.split()[3] for r in rows if " after " in r]
    print(f"before={len(before)} after={len(after)}", flush=True)
    return (len(before) > 20 and before == after
            and any(" stage child-finished " in r for r in rows)
            and any(" stage child-returned " in r for r in rows))


def run(exe, stacks):
    with tempfile.TemporaryDirectory() as folder, tempfile.TemporaryFile() as capture:
        progress = Path(folder) / "progress.txt"
        env = dict(os.environ, WINDOW_TEST_TRACE=str(progress))
        env.pop("DOCKER_HOST", None)
        env.pop("DOCKER_CONTEXT", None)
        proc = subprocess.Popen([exe, "--exact", TEST, "--nocapture"], env=env,
                                stdout=capture, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        print(f"test={TEST} pid={proc.pid} image={exe.name}", flush=True)
        try:
            code = proc.wait(timeout=240)
        except subprocess.TimeoutExpired:
            print("Four-minute limit reached", flush=True)
            try:
                trace(progress)
            finally:
                try:
                    subprocess.run([stacks, str(proc.pid), exe], timeout=75, check=True)
                finally:
                    if proc.poll() is None:
                        subprocess.run(["taskkill.exe", "/PID", str(proc.pid), "/T", "/F"],
                                       timeout=20, check=False)
                        proc.wait(timeout=10)
            return 124
        complete = trace(progress)
        capture.seek(0)
        result = capture.read().decode("utf-8", "replace")
        # Only locations from a panic. Its message could contain the fixture.
        for location in re.findall(r"panicked at ([\w./\\-]+\.rs:\d+:\d+)", result):
            print("panic at", location)
        passed = f"test {TEST} ... ok" in result and "test result: ok. 1 passed" in result
        print(f"exit={code} exact_test_passed={passed} trace_complete={complete}")
        return 0 if code == 0 and passed and complete else 1


if __name__ == "__main__":
    sys.exit(run(program(sys.argv[1]), Path(sys.argv[2])))
