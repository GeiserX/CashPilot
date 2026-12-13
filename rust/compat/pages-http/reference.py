"""Private ASGI child. The parent verifies the export before this process starts."""

import asyncio
import json
import runpy
import sys
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
CONTROL = runpy.run_path(str(HERE.parent / "control-http/reference.py"))


async def observe(cases):
    import httpx

    from app import auth, base_path, database, deps, i18n, main

    async def mounted(scope, receive, send):
        # A prevalidated host observation, like fixture.base_path on Tower.
        scope[base_path.SCOPE_KEY] = scope["root_path"]
        await main.app(scope, receive, send)

    replies = []
    with (
        patch.object(auth, "get_current_user") as caller,
        patch.object(database, "has_any_users") as has_users,
        patch.object(database, "get_user_preferences") as preferences,
        patch.object(i18n, "set_background", return_value=False),
        patch.object(database, "set_config", side_effect=CONTROL["unexpected"]) as write,
        patch.object(main, "_spawn", side_effect=CONTROL["unexpected"]) as spawn,
        patch.dict(
            deps.templates.env.globals,
            {
                "fleet_identity": lambda: {"state": "off", "endpoint_id": None, "port": None},
            },
        ),
    ):
        for case in cases:
            caller.return_value = {"uid": 1, "u": "fixture", "r": case.role}
            has_users.return_value = case.fixture.get("has_any_users", True)
            preferences.reset_mock()
            preferences.return_value = case.fixture.get("preferences")
            # A new client discards any language preference set by the last page.
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=mounted, root_path=case.base),
                base_url="http://fixture.invalid",
                trust_env=False,
                follow_redirects=False,
                headers={"Accept-Language": case.accept_language, "Accept-Encoding": "identity"},
            ) as client:
                response = await client.get(case.base + case.path)
            if case.status == 200 and case.path != "/onboarding":
                preferences.assert_awaited_once_with(1)
            else:
                preferences.assert_not_called()
            write.assert_not_called()
            spawn.assert_not_called()
            replies.append(
                [
                    response.status_code,
                    response.headers.get("content-type"),
                    response.headers.get("location"),
                    response.headers.get("cache-control"),
                    response.content.decode("utf-8"),
                ]
            )
    return replies


if __name__ == "__main__":
    probes = runpy.run_path(str(HERE / "cases.py"))["select"](sys.argv[2])
    CONTROL["isolate"](Path(sys.argv[1]).resolve(strict=True))
    with redirect_stdout(sys.stderr):
        responses = asyncio.run(observe(probes))
    json.dump(responses, sys.stdout, allow_nan=False)
