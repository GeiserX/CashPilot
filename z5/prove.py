"""For every case of the VM script's tests: a broken version of the script that turns it red,
in Rust and in Python. Prints one RESULT line per case. Runs in rust/ of a checkout."""
import json, os, pathlib, re, shutil, signal, subprocess, sys, tempfile, time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent
SRC = (ROOT / "scripts/cashpilot-vm").read_text()
FUNC = re.compile(r"^([A-Za-z_]\w*)\(\) \{", re.M)
NAMES = [m[1] for m in FUNC.finditer(SRC)]


def instrumented():
    return FUNC.sub(lambda m: m[0] + f" [ -z \"${{CPVM_COV:-}}\" ] || printf '%s\\n' {m[1]} >>\"$CPVM_COV\";", SRC)


def broken(name, how):
    """The function does nothing but this. The rest of its body stays, unreached."""
    return re.sub(rf"^{name}\(\) \{{", lambda m: m[0] + f" {how};", SRC, count=1, flags=re.M)


HOWS = ("return 0", "return 1", "echo broken; return 0")


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)
    return path


def group(cmd, limit, **kw):
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace", start_new_session=True, **kw)
    try:
        return p.communicate(timeout=limit)[0]
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        p.communicate()
        return None


def main():
    exe, py = sys.argv[1], sys.argv[2]
    jobs = int(os.environ.get("JOBS", "8"))
    only = os.environ.get("ONLY", "")
    work = pathlib.Path(tempfile.mkdtemp(prefix="z5-"))
    rows = [l.split("\t") for l in (HERE / "map.tsv").read_text().splitlines()[1:]]
    rows = [r for r in rows if re.search(only, r[1])]
    old_of = {new: old for old, new in rows}
    known = {m["name"]: SRC.replace(m["find"], m["replace"]) for m in json.loads((HERE / "mutants.json").read_text())}
    reds = json.loads((HERE / "reds.json").read_text())

    def rust(test, script, limit, **env):
        out = group([exe, "--exact", test], limit, cwd=ROOT / "rust/crates/vm-script-tests", env={**os.environ, "CPVM_SCRIPT_UNDER_TEST": str(script), **env})
        if out is None:
            return None
        if "running 1 test\n" not in out:
            raise SystemExit(f"no test {test}: {out}")
        return "test result: ok. 1 passed" in out

    def tree(key, text):
        """A checkout whose script is `text`, for the Python suite, which finds it by its own path."""
        d = work / "py" / key
        (d / "tests").mkdir(parents=True)
        (d / "scripts").mkdir()
        for p in ROOT.iterdir():
            if p.name not in ("tests", "scripts", ".git"):
                (d / p.name).symlink_to(p)
        for sub in ("tests", "scripts"):
            for p in (ROOT / sub).iterdir():
                if p.name not in ("test_cashpilot_vm.py", "cashpilot-vm", "__pycache__"):
                    (d / sub / p.name).symlink_to(p)
        shutil.copy(ROOT / "tests/test_cashpilot_vm.py", d / "tests")
        write(d / "scripts/cashpilot-vm", text)
        return d

    def python(key, text, ids, limit):
        d = tree(key, text)
        out = d / "result.json"
        log = group([py, "-m", "pytest", "-q", "--tb=no", "--noconftest", "-p", "z5_plugin", "-p", "no:cacheprovider", *[f"tests/test_cashpilot_vm.py::{i}" for i in ids]],
                    limit, cwd=d, env={**os.environ, "Z5_OUT": str(out), "PYTHONPATH": str(HERE)})
        got = json.loads(out.read_text()) if out.exists() else {}
        if not got:
            print(f"python {key}: no result: {(log or 'time limit')[-500:]}", flush=True)
        shutil.rmtree(d, ignore_errors=True)
        return {i: {True: "PASSED", False: "FAILED"}.get(got.get(i), "NONE") for i in ids}

    start = time.time()
    cov = work / "cov"
    cov.mkdir()
    inst = write(work / "inst/cashpilot-vm", instrumented())
    good = write(work / "good/cashpilot-vm", SRC)
    tests = list(old_of)

    def cover(i):
        f = cov / str(i)
        t = time.time()
        ok = rust(tests[i], good, 300)
        took = time.time() - t
        rust(tests[i], inst, 300, CPVM_COV=str(f))
        return tests[i], ok, took, sorted(set(f.read_text().split())) if f.exists() else []

    with ThreadPoolExecutor(jobs) as pool:
        base = {t: (ok, took, fs) for t, ok, took, fs in pool.map(cover, range(len(tests)))}
    print(f"baseline: {sum(b[0] is True for b in base.values())} of {len(base)} green, {time.time() - start:.0f} s", flush=True)
    users = Counter(f for b in base.values() for f in b[2])
    scripts = {}

    def script(key):
        if key not in scripts:
            text = known[key] if key in known else broken(*key.split("|"))
            scripts[key] = write(work / "broken" / re.sub(r"\W+", "_", key) / "cashpilot-vm", text)
        return scripts[key]

    for key in known:
        script(key)
    for f in users:
        for how in HOWS:
            script(f"{f}|{how}")

    def search(test):
        ok, took, fs = base[test]
        if ok is not True:
            return test, []
        keys = [k for k in reds.get(test, []) if k in known]
        keys += [f"{f}|{how}" for f in sorted(fs, key=lambda f: (users[f], f)) for how in HOWS]
        found = []
        for key in keys:
            if rust(test, script(key), max(20, 4 * took)) is False:
                found.append(key)
                if len(found) == 3:
                    break
        return test, found

    with ThreadPoolExecutor(jobs) as pool:
        found = dict(pool.map(search, tests))
    print(f"rust: {sum(bool(f) for f in found.values())} of {len(found)} cases went red, {time.time() - start:.0f} s", flush=True)

    # The same broken version against the Python case; the next one when it stays green.
    plain = {}
    ids = sorted(set(old_of.values()))
    with ThreadPoolExecutor(jobs) as pool:
        for got in pool.map(lambda k: python(f"good{k}", SRC, ids[k :: jobs * 4], 900), range(jobs * 4)):
            plain.update(got)
    print(f"python baseline: {Counter(plain.values())}, {time.time() - start:.0f} s", flush=True)
    both = {}
    for n in range(3):
        want = {}
        for test, keys in found.items():
            if test not in both and len(keys) > n:
                want.setdefault(keys[n], []).append(test)
        todo = list(want.items())
        with ThreadPoolExecutor(jobs) as pool:
            res = pool.map(lambda kv: python(re.sub(r"\W+", "_", f"{n}{kv[0]}"), script(kv[0]).read_text(), sorted({old_of[t] for t in kv[1]}), 300), todo)
            for (key, ts), got in zip(todo, res):
                for t in ts:
                    if got[old_of[t]] == "FAILED":
                        both[t] = key
    for test in tests:
        ok, took, fs = base[test]
        print("RESULT " + json.dumps({"old": old_of[test], "new": test, "green": ok, "python": plain.get(old_of[test]), "both": both.get(test), "rust": found[test], "uses": fs[:40]}))
    print(f"both: {len(both)} of {len(tests)}, {time.time() - start:.0f} s")
    shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
