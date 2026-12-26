"""A stand-in for gh with one release, in the folder $REMOTE.

It has no way to delete a file: a call that tries is refused.

An upload is two steps, as at GitHub: first an empty entry that holds the name, then the
file. Every state that a user could see is kept in "history".

$FAULT = "<n> <how>" breaks call number n:
  before   refused, nothing happened
  half     an upload stops after the empty entry
  after    done, but reported as failed
  kill     done, and the whole script is killed
$CHANGE = "<n> <what>": somebody else changes something right after write number n.
$MEANWHILE = "<n>|<call>|<what>": the same after n writes, while the first such call is answered.
"""

import base64
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
from pathlib import Path

REMOTE = Path(os.environ["REMOTE"])
ARGS = sys.argv[1:]
API = "repos/o/r"
ARTIFACTS = f"{API}/actions/artifacts?name=desktop-release-files-v99.1.0&per_page=100"
STATE = json.loads((REMOTE / "state").read_text())
RELEASE = STATE["release"]


def save(changed=False):
    if changed:
        STATE["history"].append(json.loads(json.dumps(STATE["assets"])))
    (REMOTE / "state").write_text(json.dumps(STATE))


def refuse(text):
    sys.exit(f"gh: {text}")


def asset(number):
    return next((a for a in STATE["assets"] if a["id"] == int(number)), None) or refuse("Not Found (HTTP 404)")


def put(name, data, state="uploaded"):
    if any(a["name"] == name for a in STATE["assets"]):
        refuse("already_exists (HTTP 422)")
    STATE["next"] += 1
    (REMOTE / str(STATE["next"])).write_bytes(data)
    digest = None if state == "starter" else "sha256:" + hashlib.sha256(data).hexdigest()
    STATE["assets"].append(
        {"id": STATE["next"], "name": name, "state": state, "size": len(data), "digest": digest, "download_count": 0}
    )
    save(changed=True)
    return STATE["assets"][-1]


def somebody_else(what):
    word, _, name = what.partition(" ")
    if word in ("draft", "prerelease"):
        RELEASE[word] = True
    elif word == "newer":
        STATE["others"].append({"id": 12, "tag_name": "v99.2.0", "draft": False, "prerelease": False})
    elif word == "retag":
        subprocess.run(["git", "tag", "-f", "v99.1.0", "HEAD"], check=True, capture_output=True)
    elif word == "untag":
        subprocess.run(["git", "tag", "-d", "v99.1.0"], check=True, capture_output=True)
    elif word == "again":  # Removed, and the same bytes uploaded once more.
        old = next(a for a in STATE["assets"] if a["name"] == name)
        STATE["assets"].remove(old)
        put(name, (REMOTE / str(old["id"])).read_bytes())
    elif word == "good":  # The right file, but by somebody else.
        put(name, (REMOTE.parent / "files" / name).read_bytes())
    elif word == "under":  # Other bytes under the same ID.
        next(a for a in STATE["assets"] if a["name"] == name)["digest"] = "sha256:" + "0" * 64
    if word in ("remove", "replace"):
        STATE["assets"] = [a for a in STATE["assets"] if a["name"] != name]
    if word in ("add", "replace"):
        put(name, b"by somebody else")
    save()


when, _, what = os.environ.get("MEANWHILE", "-1|-|-").partition("|")
call, _, what = what.partition("|")
if STATE["writes"] == int(when) and not STATE.get("meanwhile") and re.search(call, " ".join(ARGS)):
    STATE["meanwhile"] = True
    somebody_else(what)
STATE["calls"].append(" ".join(ARGS))
save()
number, how = os.environ.get("FAULT", "0 -").split(" ")
hit = len(STATE["calls"]) == int(number)
if hit and how == "before":
    refuse("Service Unavailable (HTTP 503)")
wrote = False
if ARGS[:2] == ["release", "download"]:
    out = Path(ARGS[ARGS.index("-D") + 1])
    out.mkdir()
    for a in STATE["assets"]:
        shutil.copyfile(REMOTE / str(a["id"]), out / a["name"])
elif ARGS[:2] == ["attestation", "verify"]:
    options = dict(zip(ARGS[3::2], ARGS[4::2], strict=True))
    bundle = json.loads(Path(options["--bundle"]).read_text())
    statement = json.loads(base64.b64decode(bundle["dsseEnvelope"]["payload"]))
    listed = [subject["digest"]["sha256"] for subject in statement["subject"]]
    if hashlib.sha256(Path(ARGS[2]).read_bytes()).hexdigest() not in listed:
        refuse("no attestation for this digest")
    for option, value in options.items():
        if option not in ("--bundle", "-R", "--format") and bundle[option] != value:
            refuse(f"{option} is {bundle[option]}")
    if options.get("--format") == "json":
        certificate = {"sourceRepositoryDigest": bundle["--source-digest"]}
        print(json.dumps([{"verificationResult": {"signature": {"certificate": certificate}}}]))
elif ARGS[:3] == ["api", "-X", "POST"]:
    name = re.fullmatch(rf"https://uploads\.test/{API}/releases/10/assets\?name=([\w.-]+)", ARGS[3]).group(1)
    data = Path(ARGS[ARGS.index("--input") + 1]).read_bytes()
    made = put(name, b"", "starter")
    if hit and how == "half":
        refuse("connection reset")
    made |= {"state": "uploaded", "size": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest()}
    (REMOTE / str(made["id"])).write_bytes(data)
    save(changed=True)
    wrote = True
    print(json.dumps(made))
elif ARGS[:3] == ["api", "--paginate", "--slurp"] and ARGS[3] == ARTIFACTS:
    print(json.dumps([{"artifacts": STATE["artifacts"][:1]}, {"artifacts": STATE["artifacts"][1:]}]))
elif ARGS[:3] == ["api", "--paginate", f"{API}/releases?per_page=100"]:
    for release in [*STATE["others"], *([RELEASE] if RELEASE else [])]:
        print(json.dumps({key: release[key] for key in ("id", "tag_name", "draft", "prerelease")}))
elif ["api", "--paginate", "--slurp", f"{API}/releases/10/assets?per_page=100"] == ARGS:
    listing = [
        a | {"digest": None} if os.environ.get("NO_DIGEST") and "Desktop" in a["name"] else a for a in STATE["assets"]
    ]
    print(json.dumps([listing[:3], listing[3:]]))
elif ["api", f"{API}/releases/10"] == ARGS:
    print(json.dumps(RELEASE))
elif run := re.fullmatch(rf"api {API}/actions/runs/(\d+)(?:/attempts/(\d+))?", " ".join(ARGS)):
    attempts = STATE["runs"].get(run[1]) or refuse("Not Found (HTTP 404)")
    number_of = int(run[2] or len(attempts))
    print(json.dumps(attempts[number_of - 1] | {"run_attempt": number_of}))
elif re.fullmatch(rf"api {API}/releases/assets/\d+ -H Accept: application/octet-stream", " ".join(ARGS)):
    sys.stdout.buffer.write((REMOTE / str(asset(ARGS[1].rsplit("/", 1)[1])["id"])).read_bytes())
else:
    refuse(f"unexpected: {ARGS}")
sys.stdout.flush()
if wrote:
    STATE["writes"] += 1
    save()
    when, _, what = os.environ.get("CHANGE", "0 -").partition(" ")
    if STATE["writes"] == int(when):
        somebody_else(what)
if hit and how == "kill":
    os.killpg(0, signal.SIGKILL)
if hit:
    refuse("the answer was lost")
