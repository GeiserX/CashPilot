"""Small in-memory source mutations. No project imports, test runner or disk edits."""

import argparse
from pathlib import Path

from check import HERE, capture, lines, sources


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=HERE.parents[2])
    parser.add_argument("--revision")
    args = parser.parse_args()
    files = sources(args.source, args.revision)
    expected = capture(files)
    for name, rows in expected.items():
        if lines(rows) != (HERE / name).read_text(encoding="utf-8").splitlines(True):
            raise SystemExit(f"first start from matching fixtures ({name})")
    changes = [
        ("server method", "main", '@app.get("/api/fleet/summary")', '@app.put("/api/fleet/summary")'),
        ("router path", "routers/pages", '@router.get("/fleet",', '@router.get("/fleet2",'),
        (
            "router prefix",
            "main",
            "include_router(pages_router.router)",
            'include_router(pages_router.router, prefix="/v2")',
        ),
        ("mount child", "main", 'Route("/{locale}.js",', 'Route("/{locale}.json",'),
        ("stacked alias", "worker_api", '@app.post("/api/proxied/{slug}/{proxy_id}/start-checked")', ""),
        (
            "worker docs",
            "worker_api",
            'FastAPI(title="CashPilot Worker",',
            'FastAPI(docs_url=None, title="CashPilot Worker",',
        ),
        (
            "request model",
            "main",
            "class WorkerHeartbeat(BaseModel):\n    name: str",
            "class WorkerHeartbeat(BaseModel):\n    name: int",
        ),
        ("query default", "main", "token_id: int, probe: bool = False", "token_id: int, probe: bool = True"),
        ("manual body", "worker_api", 'body.get("enable") is not True', 'body.get("enabled") is not True'),
        ("response key", "main", 'resp["fleet_exits"] =', 'resp["exits"] ='),
        ("error status", "worker_api", "response.status_code = 503", "response.status_code = 502"),
        (
            "validation",
            "worker_api",
            'status_code=422, content={"detail": jsonable_errors(errors)}',
            'status_code=422, content={"errors": jsonable_errors(errors)}',
        ),
    ]
    for label, module, old, new in changes:
        path = "app/" + module + ".py"
        if files[path].count(old.encode()) != 1:
            raise SystemExit(f"update mutation anchor for {label}")
        alternate = {**files, path: files[path].replace(old.encode(), new.encode())}
        actual = capture(alternate)
        if all(lines(actual[k]) == lines(expected[k]) for k in expected):
            raise SystemExit(f"undetected drift in {label}")
    print(f"Detected all {len(changes)} source mutations.")


if __name__ == "__main__":
    main()
