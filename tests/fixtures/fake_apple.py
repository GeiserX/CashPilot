"""Stand-ins for the Apple commands that sign.sh and open.sh use: fake_apple.py TOOL ARGS...

They keep what the real ones keep: a signature covers the files, a ticket belongs to one
signature that Apple accepted, and a keychain holds only what was imported. State is in the
folder $FAKE. $FAKE_FAIL is a pattern: a command line that matches it fails.
"""

import hashlib
import json
import os
import plistlib
import re
import stat
import sys
import time
import zipfile
from pathlib import Path

STATE = Path(os.environ["FAKE"])
TOOL, *ARGS = sys.argv[1:]
LINE = " ".join([TOOL, *ARGS])
TICKET = "Contents/CodeResources"
SIGNATURE = "Contents/_CodeSignature/CodeResources"


def stop(text):
    sys.exit(f"{TOOL}: {text}")


def after(flag):
    return ARGS[ARGS.index(flag) + 1] if flag in ARGS else stop(f"{flag} is missing")


def load(name, default):
    path = STATE / name
    return json.loads(path.read_text()) if path.exists() else default


def files(app):
    return {p.relative_to(app).as_posix(): p.read_bytes() for p in Path(app).rglob("*") if p.is_file()}


def digest(content, *without):
    kept = {name: hashlib.sha256(data).hexdigest() for name, data in content.items() if name not in without}
    return hashlib.sha256(json.dumps(kept, sort_keys=True).encode()).hexdigest()


def signature(content):
    if SIGNATURE not in content:
        stop("code object is not signed at all")
    signed = json.loads(content[SIGNATURE])
    if signed["files"] != digest(content, SIGNATURE, TICKET):
        stop("a sealed resource is missing or invalid")
    return signed


def ticket(content):
    if TICKET not in content or content[TICKET].decode() != digest(content, TICKET):
        stop("does not have a ticket stapled to it")


def ditto():
    if ARGS[0] == "-x":
        with zipfile.ZipFile(ARGS[-2]) as archive:
            for entry in archive.infolist():
                target = Path(archive.extract(entry, ARGS[-1]))
                # The real one restores the mode of an entry only when it names a regular file.
                mode = entry.external_attr >> 16
                target.chmod(mode if stat.S_ISREG(mode) else 0o644)
        return
    app, out = Path(ARGS[-2]), ARGS[-1]
    # Without --keepParent the real one packs what is in the folder, not the folder.
    top = app.parent if "--keepParent" in ARGS else app
    with zipfile.ZipFile(out, "w") as archive:
        for path in sorted(p for p in app.rglob("*") if p.is_file()):
            name = path.relative_to(top)
            if os.environ.get("FAKE_PACK") != "loses the ticket" or path != app / TICKET:
                archive.write(path, name)


def security():
    keychain = Path(ARGS[-1])
    if ARGS[0] == "create-keychain":
        keychain.write_text("[]")
    elif ARGS[0] == "import":
        if Path(ARGS[1]).read_text() != "certificate" or after("-P") != "apple_certificate_password":
            stop("MAC verification failed during PKCS12 import")
        Path(after("-k")).write_text(json.dumps(load("certificate", [])))
    elif ARGS[0] == "find-identity":
        for number, (sha, name, _) in enumerate(json.loads(keychain.read_text()), 1):
            print(f'  {number}) {sha} "{name}"')
    elif ARGS[0] == "list-keychains":
        if "-s" in ARGS:
            (STATE / "search").write_text(json.dumps(ARGS[ARGS.index("-s") + 1 :]))
        else:
            print("\n".join(f'    "{name}"' for name in load("search", [])))
    elif ARGS[0] == "delete-keychain":
        keychain.unlink()


def codesign():
    app = Path(ARGS[-1])
    content = files(app)
    if "--sign" in ARGS:
        keychain = after("--keychain")
        known = {sha: (name, team) for sha, name, team in json.loads(Path(keychain).read_text())}
        if after("--sign") not in known or keychain not in load("search", []):
            stop("no identity found")
        name, team = known[after("--sign")]
        signed = {"name": name, "team": team, "files": digest(content, SIGNATURE, TICKET)}
        signed["runtime"] = "--options" in ARGS and after("--options") == "runtime"
        signed["timestamp"] = "--timestamp" in ARGS
        signed["identifier"] = plistlib.loads(content["Contents/Info.plist"])["CFBundleIdentifier"]
        (app / SIGNATURE).parent.mkdir(exist_ok=True)
        (app / SIGNATURE).write_text(json.dumps(signed))
        return
    signed = signature(content)
    if "-dvv" in ARGS:
        flags = "0x10000(runtime)" if signed["runtime"] else "0x0(none)"
        print(f"CodeDirectory v=20500 size=1 flags={flags} hashes=1", file=sys.stderr)
        if signed["timestamp"]:
            print("Timestamp=26 Dec 2026 at 01:00:00", file=sys.stderr)
    for rule in (arg for arg in ARGS if arg.startswith("-R=")):
        wanted = re.search(r'identifier "([^"]+)".*subject\.OU\] = "([^"]+)"', rule).groups()
        if wanted != (signed["identifier"], signed["team"]) or "Developer ID" not in signed["name"]:
            stop("test-requirement: code failed to satisfy specified code requirement(s)")


def notarytool():
    if ARGS[1] == "log":
        return print("the log of Apple")
    given = [after(name) for name in ("--apple-id", "--password", "--team-id")]
    if given != ["apple_id", "apple_password", "624WUVM8B4"]:
        stop("HTTP status code: 401")
    with zipfile.ZipFile(ARGS[2]) as archive:
        content = {name.split("/", 1)[1]: archive.read(name) for name in archive.namelist()}
    signed = signature(content)
    answer = os.environ.get("FAKE_ANSWER")
    if answer is None and "--wait" not in ARGS:
        answer = '{"id": "1", "message": "Successfully uploaded file"}'
    elif answer is None:
        good = signed["runtime"] and signed["timestamp"]
        answer = json.dumps({"id": "1", "status": "Accepted" if good else "Invalid"})
    if "Accepted" in answer:
        (STATE / "accepted").write_text(json.dumps(digest(content, TICKET)))
    print(answer)
    sys.exit(int(os.environ.get("FAKE_ANSWER_EXIT", "0")))


def stapler():
    app = Path(ARGS[-1])
    if ARGS[1] == "validate":
        return ticket(files(app))
    accepted = digest(files(app), TICKET)
    if load("accepted", None) != accepted:
        stop("CloudKit query for the ticket failed")
    (app / TICKET).write_text(accepted)


def osascript():
    if len(ARGS) == 5:  # page.sh passes a picture and a colour, open.sh a process.
        return print("the Dashboard") if Path(ARGS[3]).is_file() else stop("no picture")
    end = time.monotonic() + 20
    while not (STATE / "opened").exists() and time.monotonic() < end:
        time.sleep(0.05)
    if (STATE / "opened").exists():
        print("window 1200x800 number 7")


with (STATE / "calls").open("a") as log:
    log.write(json.dumps([LINE, sorted(name for name in os.environ if name.startswith("APPLE_"))]) + "\n")
if re.search(os.environ.get("FAKE_FAIL") or "$^", LINE):
    stop("refused by the test")
if TOOL == "xcrun":
    {"notarytool": notarytool, "stapler": stapler}[ARGS[0]]()
elif TOOL == "plutil":
    print(plistlib.loads(Path(ARGS[-1]).read_bytes())[after("-extract")])
elif TOOL == "lipo":
    print(re.search(r"built for (\w+)", Path(ARGS[-1]).read_text()).group(1))
elif TOOL == "spctl":
    signature(files(ARGS[-1]))
    ticket(files(ARGS[-1]))
elif TOOL == "screencapture":
    Path(ARGS[-1]).write_text("picture")
else:
    {"ditto": ditto, "security": security, "codesign": codesign, "osascript": osascript}[TOOL]()
