"""Definition-only FastAPI replay. The working directory is the trusted server export."""

import asyncio
import json
import runpy
import sys
from hashlib import sha256
from pathlib import Path, PurePosixPath
from types import SimpleNamespace as NS

import httpx
from fastapi import FastAPI, HTTPException, Request

HERE = Path(__file__).resolve().parent
definitions = runpy.run_path(str(HERE.parent / "heartbeat-http/reference.py"))["definitions"]
offline = runpy.run_path(str(HERE.parent / "metadata-http/reference.py"))["offline"]

# Pin only the source inputs we consume. Never scan an installation or import app modules.
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
DIGESTS = {
    "database.py": "8a905afc24f3de4cb26d57ec4a0ba49344bdce30e8dfdc49bf2b63cf53f9ef3a",
    "deps.py": "007bf95a98d6b06ed5d213101e9bfba56052767db246226861cc37b52998c1e9",
    "egress.py": "3019b4dc4438737614833010427562d7babbe63c7e0a0da6e57d232a4b83335a",
    "i18n/en.json": "507485a1902020000f50318820a791f527297ddf5239d1674a0fa65c48afaeb4",
    "placement.py": "b41ad544ff76d783d138f9eda87106143f0d7877531c456556f5a463fc5b2a38",
    "routers/credential_storage.py": "15dfca74d678b48adee7b1062a819640c8890ea71c4fdff3dcd1c2522ce66f5c",
    "secret_env.py": "900246e8389de00b7be2f0fe9d2557f44baa665df413b9bcb99e0f8113559fca",
}


def verify():
    for name, digest in DIGESTS.items():
        path = Path("app", name)
        if path.resolve() != Path.cwd() / path or sha256(path.read_bytes()).hexdigest() != digest:
            raise SystemExit(f"{path} differs from CashPilot {PIN}")


def storage_status(facts):
    # Pure paths preserve Python's string fields without consulting the filesystem.
    # The three equality operands use booleans throughout, including after encode().
    class ObservedPath(PurePosixPath):
        def resolve(self):
            return self

        def is_file(self):
            return facts["data_present"]

        def read_text(self):
            if not facts["data_readable"]:
                raise OSError
            return NS(strip=lambda: NS(encode=lambda: facts["data_matches"]))

    (source,) = (
        s for s in ("data", "file", "env", "generated") if facts.get("generated" if s == "generated" else "source_" + s)
    )
    external = "fixture/other" if facts.get("file_inside") else "other"
    database = definitions(
        "database.py",
        {"encryption_key_status"},
        KEY_SOURCE_DATA="data",
        KEY_SOURCE_ENV="env",
        KEY_SOURCE_GENERATED="generated",
        KEY_SOURCE_FILE="file",
        _fernet_key_source=source,
        _FERNET_KEY_FILE=ObservedPath("fixture/copy"),
        Path=ObservedPath,
        _fernet_key_bytes=True,
        _env_key_bytes=facts.get("env_matches", False),
        key_file_env=lambda: external,
        _read_external_key=lambda path: (facts["file_matches"],),
    )
    return database.encryption_key_status()


def worker_rows(workers, services):
    rows = []
    for index, worker in enumerate(workers, 1):
        info = {}
        if worker.get("android"):
            info["device_type"] = "android"
        elif worker.get("desktop"):
            info["device_type"] = "desktop"
        if worker.get("os_android"):
            info["os"] = "Android"
        for mode in ("file", "env", "unavailable"):
            if worker.get("mode_" + mode):
                info["earner_secrets"] = mode
        containers = []
        for position, item in enumerate(worker.get("containers", [])):
            prefix = "custom" if item.get("custom") else "sample"
            slug = f"{prefix}-{index}-{position}"
            if item.get("catalogued"):
                services[slug] = {
                    "docker": {
                        "env": [{"key": "SLOT", "secret": item.get("has_secret", False)}],
                        "secrets_in_file": not item.get("opted_out", False),
                    }
                }
            container = {"slug": slug}
            if item.get("shaped"):
                container["shape"] = {"secrets_file": item.get("secrets_file", False)}
            containers.append(container)
        row = dict(id=index, name="", system_info=json.dumps(info), containers=json.dumps(containers))
        if "online" in worker:
            row["status"] = "online" if worker["online"] else "offline"
        rows.append(row)
    return rows


async def observe(cases):
    app = FastAPI(openapi_url=None)
    english = json.loads(Path("app/i18n/en.json").read_bytes())
    auth = NS(
        get_current_user=lambda request: request.app.state.caller, require_role=lambda user, role: user["r"] == role
    )
    deps = definitions(
        "deps.py",
        {"_require_owner", "_require_auth_api", "_refuse_fleet_key"},
        Request=Request,
        HTTPException=HTTPException,
        auth=auth,
        t=english.__getitem__,
    )
    services = {}

    async def list_workers():
        return worker_rows(app.state.fixture["workers"], services)

    definitions(
        "routers/credential_storage.py",
        {"api_earner_secrets", "api_encryption_key_status"},
        router=app,
        Request=Request,
        deps=deps,
        catalog=NS(get_service=services.get),
        database=NS(
            list_workers=list_workers, encryption_key_status=lambda: storage_status(app.state.fixture["storage"])
        ),
        placement=definitions("placement.py", {"is_android", "is_desktop"}),
        secret_env=definitions("secret_env.py", {"covers", "secret_keys"}),
        egress=definitions("egress.py", {"container_slug"}),
    )
    replies = []
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app, client=("fixture", 0)),
        base_url="http://fixture.invalid",
        headers={"Accept-Language": "en", "Accept-Encoding": "identity"},
        trust_env=False,
        follow_redirects=False,
    ) as client:
        for case in cases:
            services.clear()
            app.state.caller = {"uid": 1, "r": case.role} if case.role else None
            app.state.fixture = case.fixture
            response = await client.get(case.path)
            replies.append([response.status_code, response.headers.get("content-type"), response.content.decode()])
    return replies


if __name__ == "__main__":
    selected = runpy.run_path(str(HERE / "cases.py"))["select"](sys.argv[1])
    sys.addaudithook(offline)
    verify()
    json.dump(asyncio.run(observe(selected)), sys.stdout, allow_nan=False)
