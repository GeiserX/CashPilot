"""Private ASGI child. The parent verifies the source and stages fixed public inputs."""

import asyncio
import json
import runpy
import sys
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
CASES = runpy.run_path(str(HERE / "cases.py"))
CONTROL = runpy.run_path(str(HERE.parent / "control-http/reference.py"))


async def observe(work, group):
    import httpx

    from app import auth, i18n, main, version

    cases = CASES["recorded"](CASES["assets_at"](work))
    mount = next(route for route in main.app.routes if getattr(route, "path", None) == "/static")
    replies = []
    # Preserve the mount, gzip wrapper, middleware and actual locale endpoint.
    # Only the two file roots and host observations change.
    with (
        patch.object(mount.app, "app", main._VersionedStaticFiles(directory=str(work / "static"))),
        patch.object(i18n, "DIR", work / "i18n"),
        patch.object(version, "current") as current,
        patch.object(auth, "get_current_user") as caller,
    ):
        i18n.reload()
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=main.app),
            base_url="http://fixture.invalid",
            headers={"Accept-Language": "en", "Accept-Encoding": "identity"},
            trust_env=False,
            follow_redirects=False,
        ) as client:
            for case in cases:
                if group and case.group != group:
                    continue
                current.return_value = case.version
                caller.return_value = {"uid": 1, "r": case.role} if case.role else None
                async with client.stream(case.method, case.path, headers=case.headers) as response:
                    raw = b"".join([chunk async for chunk in response.aiter_raw()])
                    headers = {key: response.headers[key] for key in CASES["OBSERVED"] if key in response.headers}
                    replies.append([response.status_code, response.headers.get("content-type"), list(raw), headers])
    return replies


if __name__ == "__main__":
    root = Path(sys.argv[1]).resolve(strict=True)
    CONTROL["isolate"](root)
    with redirect_stdout(sys.stderr):
        result = asyncio.run(observe(root, sys.argv[2]))
    json.dump(result, sys.stdout, allow_nan=False)
