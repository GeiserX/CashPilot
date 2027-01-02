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
        # A time limit is no result: the script hung, no check of the test failed.
        if "the script did not end in" in out:
            return None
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
        log = group([py, "-m", "pytest", "-q", "--tb=no", "--noconftest", "-p", "z5_plugin", "-p", "no:cacheprovider", "--timeout", os.environ.get("CASE_LIMIT", "200"), "--timeout-method", "signal", *[f"tests/test_cashpilot_vm.py::{i}" for i in ids]],
                    limit, cwd=d, env={**os.environ, "Z5_OUT": str(out), "PYTHONPATH": str(HERE)})
        got = json.loads(out.read_text()) if out.exists() else {}
        if not got:
            print(f"python {key}: no result: {(log or 'time limit')[-500:]}", flush=True)
        shutil.rmtree(d, ignore_errors=True)
        return {i: got.get(i, "NONE") for i in ids}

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

    keys = list(known) + [f"{f}|{how}" for f in users for how in HOWS]
    with ThreadPoolExecutor(jobs) as pool:
        bad = {k for k, rc in zip(keys, pool.map(lambda k: subprocess.run(["bash", "-n", str(script(k))], capture_output=True).returncode, keys)) if rc}
    print(f"{len(keys)} broken versions, {len(bad)} do not parse and are left out: {sorted(bad)}", flush=True)

    def search(test):
        """Every broken version tried, with what the Rust case said: False is red, None is no result."""
        ok, took, fs = base[test]
        if ok is not True:
            return test, {}
        todo = [k for k in reds.get(test, []) if k in known]
        todo += [f"{f}|{how}" for f in sorted(fs, key=lambda f: (users[f], f)) for how in HOWS]
        tried = {}
        for key in todo:
            if key not in bad:
                tried[key] = rust(test, script(key), max(20, 4 * took))
                if list(tried.values()).count(False) == 2:
                    break
        return test, tried

    with ThreadPoolExecutor(jobs) as pool:
        tried = dict(pool.map(search, tests))
    print(f"rust: {sum(False in t.values() for t in tried.values())} of {len(tried)} cases went red, {sum(map(len, tried.values()))} tries, {time.time() - start:.0f} s", flush=True)

    # In case the job ends at its limit before the Python half is done.
    for test in tests:
        print("TRIED " + json.dumps([test, tried[test]]))
    sys.stdout.flush()
    plain = {}
    ids = sorted(set(old_of.values()))
    with ThreadPoolExecutor(jobs) as pool:
        for got in pool.map(lambda k: python(f"good{k}", SRC, ids[k :: jobs * 4], 900), range(jobs * 4)):
            plain.update(got)
    print(f"python baseline: {Counter(plain.values())}, {time.time() - start:.0f} s", flush=True)
    # Each broken version that a Rust case ran on, against its Python case too, red or not.
    want = {}
    for test, t in tried.items():
        for key in t:
            want.setdefault(key, set()).add(old_of[test])
    todo = [(k, sorted(v)[i : i + 40]) for k, v in want.items() for i in range(0, len(v), 40)]
    seen = {}
    with ThreadPoolExecutor(jobs) as pool:
        res = pool.map(lambda a: python(f"b{a[0]}", script(a[1][0]).read_text(), a[1][1], 600), enumerate(todo))
        for (key, ids), got in zip(todo, res):
            for i in ids:
                seen[key, i] = got[i]
    print(f"python: {len(seen)} results, {Counter(seen.values())}, {time.time() - start:.0f} s", flush=True)
    kinds = Counter()
    for test in tests:
        ok, took, fs = base[test]
        say = {k: [{True: "green", False: "red", None: "none"}[v], seen[k, old_of[test]]] for k, v in tried[test].items()}
        pairs = [(a == "red", b == "FAILED") for a, b in say.values()]
        kind = "both" if (True, True) in pairs else "rust only" if any(a for a, b in pairs) else "python only" if any(b for a, b in pairs) else "never"
        kinds[kind] += 1
        print("RESULT " + json.dumps({"old": old_of[test], "new": test, "green": ok, "python": plain.get(old_of[test]), "kind": kind, "tried": say, "uses": fs[:60]}))
    gaps = sum(1 for test in tests for k, v in tried[test].items() if v is True and seen[k, old_of[test]] == "FAILED")
    print(f"kinds: {dict(kinds)}; {gaps} times red in Python and green in Rust on the same version; {time.time() - start:.0f} s")
    shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
