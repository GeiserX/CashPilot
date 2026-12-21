"""Run from the checkout root with the 3.x dependencies. Redirect stdout to s5.json.

--live-mtime instead observes the current checkout for S5_LIVE_ORACLE in the
server integration test. The checked-in observations use a fixed file clock.
"""

import asyncio
import json
import os
import re
import sys
import tempfile
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

import httpx

PAGES = ["/", "/setup", "/catalog", "/fleet", "/settings", "/import", "/payouts", "/activity", "/api/docs"]
MTIME = 1797616038.129002  # review checkout favicon.svg st_mtime


async def observe():
    from app import auth, database, main

    await database.init_db()
    users = {}
    for role, name in [("owner", "alice"), ("writer", "writer"), ("viewer", "viewer")]:
        uid = await database.create_user(name, "unused", role)
        users[role] = {"cookie": f"{auth.SESSION_COOKIE}={auth.create_session_token(uid, name, role)}"}
    users["reader"] = {"authorization": "Bearer " + os.environ["CASHPILOT_READONLY_API_KEY"]}
    users["fleet"] = {"authorization": "Bearer " + os.environ["CASHPILOT_API_KEY"]}
    result = {"pages": {}, "menus": {}, "redirects": {}, "assets": []}
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=main.app),
        base_url="http://testserver",
        headers={"accept-encoding": "identity", "accept-language": "en"},
        follow_redirects=False,
    ) as client:
        for role, headers in users.items():
            rows = result["pages"][role] = {}
            for path in PAGES:
                res = await client.get(path, headers=headers)
                rows[path] = [res.status_code, res.headers.get("location"), res.text if res.status_code == 403 else ""]
                if res.status_code == 200:
                    menu = re.findall(
                        r'<button class="topbar-avatar".*?</button>|<span class="(?:avatar-dropdown-name|badge badge-[^"]+)">.*?</span>',
                        res.text.split("</header>")[0],
                    )
                    assert len(menu) == 3
                    assert result["menus"].setdefault(role, menu) == menu
                    if path == "/" and role == "owner":
                        result["dashboard"] = [
                            line.strip()
                            for line in res.text.splitlines()
                            if any(
                                s in line
                                for s in (
                                    'class="stats-grid money-strip"',
                                    'id="total-earnings"',
                                    'id="today-earnings"',
                                    'id="month-earnings"',
                                    'data-action="loadEarningsChart"',
                                    'id="earnings-chart"',
                                    'data-action="refreshServices"',
                                )
                            )
                        ]
        docs = await client.get("/api/docs", headers={**users["owner"], "accept-language": "es"})
        result["docs"] = [
            line.strip()
            for line in docs.text.splitlines()
            if any(
                s in line
                for s in (
                    "<html ",
                    "<title>",
                    "/static/favicon.svg",
                    "/static/css/style.css?",
                    '<header class="topbar">',
                    "avatar-dropdown-name",
                    "badge badge-owner",
                    'class="page-title"',
                    'class="page-lede"',
                    "/i18n/es.js?",
                    "/static/js/app.js?",
                    "/static/js/delegate.js?",
                )
            )
        ]
        result["csp"] = re.sub(r"'nonce-[^']+'", "'nonce-{nonce}'", docs.headers["content-security-policy"])
        result["nonce_count"] = docs.text.count('<script nonce="')
        for path in ("/static", "/i18n", "/i18n/en.js/", "/i18n/es.js/?v=abc"):
            res = await client.get(path)
            result["redirects"][path] = [res.status_code, res.headers["location"]]
        for path in ("/static/favicon.svg", "/i18n/en.js"):
            for encoding in ("identity", "gzip"):
                res = await client.get(path, headers={"accept-encoding": encoding})
                headers = {k: res.headers.get(k) for k in ("etag", "last-modified", "content-encoding", "vary")}
                check = await client.get(path, headers={"if-none-match": headers["etag"]})
                result["assets"].append([path, encoding, res.status_code, len(res.content), headers, check.status_code])
    return result


async def run():
    from app import database

    try:
        return await observe()
    finally:
        await database.close_shared()


if __name__ == "__main__":
    sys.path.insert(0, str(Path.cwd()))
    with tempfile.TemporaryDirectory() as tmp, redirect_stdout(sys.stderr):
        os.environ.update(
            CASHPILOT_DATA_DIR=tmp,
            CASHPILOT_FLEET_DIR=tmp,
            CASHPILOT_FLEET_PORT="off",
            CASHPILOT_VERSION="0.1.0",
            CASHPILOT_SESSION_EPOCH="0",
            CASHPILOT_SECRET_KEY=os.urandom(32).hex(),
            CASHPILOT_API_KEY=os.urandom(32).hex(),
            CASHPILOT_READONLY_API_KEY=os.urandom(32).hex(),
        )
        from starlette.staticfiles import StaticFiles

        lookup = StaticFiles.lookup_path

        def fixed_lookup(self, path):
            filename, stat = lookup(self, path)
            if stat and "--live-mtime" not in sys.argv:
                stat = os.stat_result((*stat[:8], MTIME, stat.st_ctime))
            return filename, stat

        with patch.object(StaticFiles, "lookup_path", fixed_lookup), patch("time.time", return_value=MTIME):
            output = asyncio.run(run())
    print(json.dumps(output, ensure_ascii=False, indent=2))
