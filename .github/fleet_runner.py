"""Cargo target runner for the disposable Windows fleet trial."""

import os
import subprocess
import sys
from pathlib import Path
from threading import Timer

mode = os.environ["FLEET_TRIAL"]
seconds = {"control": 90, "workspace": 240, "window": 300}[mode]
name = Path(sys.argv[1]).name
marker = b"fleet hub did not finish its response within 30 seconds: Elapsed"
passed = b"test gui::secrets_test::no_secret_reaches_the_window_or_a_log ... ok"
timed_out = False
observed = False


def stop():
    if child.poll() is None:
        if os.name == "nt":
            subprocess.run(["taskkill", "/PID", str(child.pid), "/T", "/F"], check=False)
        else:
            child.kill()


def expired():
    global timed_out
    timed_out = True
    print(f"TIMEOUT {name} after {seconds}s", flush=True)
    stop()


with subprocess.Popen(sys.argv[1:], stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as child:
    timer = Timer(seconds, expired)
    timer.start()
    try:
        for line in child.stdout:
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
            if mode == "control" and marker in line:
                # A blocked accept can prevent Tokio from finishing panic cleanup.
                observed = True
                stop()
                break
            if mode == "window" and passed in line:
                observed = True
        code = child.wait()
    finally:
        timer.cancel()
        timer.join()

if timed_out:
    sys.exit(124)
if mode == "control":
    if not observed:
        sys.exit("CONTROL INVALID: no fleet read timeout")
    print("CONTROL RED: the unpatched hub did not finish its response", flush=True)
elif code:
    sys.exit(code)
elif mode == "window" and not observed:
    sys.exit("Missing the exact window test result")
