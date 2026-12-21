"""Regenerate the S6a-2 schema and request traces with the 3.x test dependencies.

Run this as a standalone script from the checkout root. The test and oracle
populate the same schema and rows. Password hashes and randomized ciphertext
are instantiated separately. Snapshots compare their logical values and omit
only SQLite wall-clock metadata, never claim or reminder dates.
"""

import asyncio
import json
import os
import sqlite3
import sys
import time
from datetime import UTC, datetime
from functools import partial
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import AsyncMock, Mock, patch

import httpx
from fastapi.testclient import TestClient


def generate():
    # The application reads paths and secrets at import time. Import only after
    # selecting a new disposable data directory, never an operator's store.
    sys.path.insert(0, str(Path(__file__).resolve().parents[5]))
    tmp = TemporaryDirectory()
    root = Path(tmp.name)
    data = root / "data"
    data.mkdir()
    os.environ.update(
        CASHPILOT_DATA_DIR=str(data),
        CASHPILOT_IP_CHECKS="local",
        CASHPILOT_ACTIVITY_ASN_URL="",
        CASHPILOT_IP_REPUTATION_URL="",
        TZ="UTC",
        CASHPILOT_ADMIN_API_KEY="a" * 40,
        CASHPILOT_READONLY_API_KEY="r" * 40,
        CASHPILOT_API_KEY="f" * 40,
        CASHPILOT_METRICS_TOKEN="m" * 40,
        CASHPILOT_ENCRYPTION_KEY_FILE="",
        CASHPILOT_ENCRYPTION_KEY="",
    )
    from app import auth, catalog, claim_adapters, ip_quality, main
    from app import database as db
    from app.collectors.mystnodes import MystNodesCollector
    from app.routers import claims

    now = datetime(2026, 12, 26, 13, 14, 15, tzinfo=UTC)

    main.credential_expiry.report = partial(main.credential_expiry.report, now=now)
    # All mark_seen calls, including the first local page, share one clock.
    ip_quality.time = Mock(wraps=time)
    ip_quality.time.time.return_value = now.timestamp()
    claims._now = lambda: now
    real_obligations_now = main._obligations_now
    main._obligations_now = AsyncMock(return_value=now)
    catalog.load_services()
    asyncio.run(db.init_db())
    conn = sqlite3.connect(db.DB_PATH)
    try:
        conn.row_factory = sqlite3.Row
        schema = "\n".join(conn.iterdump())
        password = "Owner" + "Pass" + str(9876)
        pw_hash = auth.hash_password(password)
        users = ["owner", "writer", "viewer", "other"]
        seed = {
            "users": [
                dict(id=i, username=u, password="$hash", role=u if i < 4 else "owner") for i, u in enumerate(users, 1)
            ],
            "user_preferences": [dict(user_id=1, timezone="UTC"), dict(user_id=4, timezone="Asia/Tokyo")],
            "earnings": [
                dict(platform=s, date=d, balance=b, currency=c)
                for s, c, b in (("honeygain", "USD", 23.75), ("mysterium", "MYST", 1.25))
                for d in ("2026-11-30", "2026-12-22")
            ],
            "payouts": [
                dict(platform="honeygain", amount=20, detected_at=d, confirmed=i)
                for i, d in enumerate(("2026-04-20", "2026-09-20"))
            ],
            "workers": [
                dict(
                    client_id="worker-z",
                    name="Zulu",
                    status="online",
                    system_info=dict(
                        egress_ip="8.8.8.8",
                        egress_network_type="residential",
                        earner_secrets="file",
                        docker_available=True,
                        proxied=[
                            dict(slug="honeygain", proxy_id=1, status="running", exit_ip="::ffff:8.8.8.8"),
                            dict(slug="repocket", proxy_id=2, status="running", exit_ip="9.9.9.9"),
                        ],
                    ),
                    containers=[
                        dict(slug="honeygain", status="running", shape=dict(secrets_file=True)),
                        dict(service="honeygain", shape={}),
                    ],
                ),
                dict(
                    client_id="worker-a",
                    name="Alpha",
                    status="offline",
                    system_info=dict(
                        device_type="desktop",
                        egress_ip="8.8.8.8",
                        egress_network_type="hosting",
                        earner_secrets="unknown",
                    ),
                    containers=[dict(slug="repocket")],
                ),
                dict(
                    client_id="worker-b",
                    name="Beta",
                    status="online",
                    system_info=dict(os=" Android ", egress_ip="1.1.1.1"),
                    containers=[],
                ),
                dict(
                    client_id="worker-c",
                    name="Gamma",
                    status="online",
                    system_info=dict(
                        egress_ip="192.168.2.2",
                        proxied=[dict(slug="honeygain", proxy_id=1, status="running", exit_ip="10.0.0.1")],
                    ),
                    containers=[],
                ),
            ],
            "deployments": [dict(slug=s, container_id="cid-" + s) for s in ("mysterium", "honeygain", "bytelixir")],
            "proxies": [
                dict(
                    definition_encrypted=dict(kind="http", name="First", host="example.org", port=8080),
                    state=dict(last_exit_ip="8.8.8.8"),
                ),
                dict(
                    definition_encrypted=dict(
                        kind="socks5", name="Second", host="example.net", port=3128, rotating=True
                    ),
                    state=dict(last_test_exit_ip="9.9.9.9"),
                ),
            ],
            "proxied_copies": [
                dict(proxy_id=i, worker_id=i, slug=s) for i, s in enumerate(("honeygain", "repocket"), 1)
            ],
            "config": [
                dict(key="mysterium_email", value="example@example.invalid"),
                dict(key="mysterium_password", value="$password"),
                dict(key="bytelixir_session_cookie", value="$password", updated_at="2026-12-25 21:01:02"),
            ],
            "claim_log": [
                dict(slug="honeygain", at=d, trigger="user", result="skipped")
                for d in ("2026-12-24T00:00:00+00:00", "2028-01-01T00:00:00+00:00")
            ],
            "claim_state": [
                dict(slug="honeygain"),
                dict(
                    slug="mysterium",
                    paused="captcha",
                    auto_enabled=1,
                    login_fp=main.claims_router.login_fingerprint(
                        "mysterium", {"mysterium_email": "example@example.invalid", "mysterium_password": password}
                    ),
                ),
            ],
            "obligation_state": [dict(slug="honeygain", rule=r, muted=1) for r in ("cash-out", "credential:password")],
            "import_drafts": [
                dict(slug=s, source="money4band", env_encrypted={"X": "abc"}) for s in ("earnapp", "repocket")
            ],
        }
        for table, rows in seed.items():
            for row in rows:
                values = []
                for k, v in row.items():
                    if isinstance(v, (dict, list)):
                        v = json.dumps(v, sort_keys=True)
                    if v == "$hash":
                        v = pw_hash
                    if v == "$password":
                        v = db.encrypt_value(password)
                    if k.endswith("_encrypted"):
                        v = db.encrypt_value(v)
                    values.append(v)
                conn.execute(f"insert into {table} ({','.join(row)}) values ({','.join('?' * len(row))})", values)
        conn.commit()
        db._env_key_bytes = db._fernet_key_bytes
        db._fernet_key_source = db.KEY_SOURCE_DATA
        client = TestClient(main.app, base_url="http://localhost", raise_server_exceptions=False)
        cases = []

        def snapshot():
            out = {}
            for table in (
                "audit_events",
                "claim_state",
                "claim_log",
                "obligation_state",
                "import_drafts",
                "config",
                "deployments",
            ):
                rows = []
                for row in conn.execute(f"select * from {table} order by rowid"):
                    obj = dict(row)
                    for k in ("updated_at", "imported_at", "deployed_at", "created_at", "timestamp"):
                        obj.pop(k, None)
                    if table == "audit_events":
                        obj.pop("at", None)
                    if obj.get("env_encrypted") == "enc:unreadable" or obj.get("value") == "enc:unreadable":
                        rows.append(obj)
                        continue
                    if table == "import_drafts":
                        obj["env_encrypted"] = json.loads(db.decrypt_value(obj["env_encrypted"]))
                    if table == "config":
                        obj["value"] = db.decrypt_value(obj["value"])
                        if obj["value"] == password:
                            obj["value"] = "$password"
                    rows.append(obj)
                out[table] = rows
            return out

        def run(method, path, role="owner", body=None):
            headers = {"origin": "http://localhost"}
            if role in users:
                headers["cookie"] = "cashpilot_session=" + auth.create_session_token(users.index(role) + 1, role, role)
            elif role != "anonymous":
                headers["authorization"] = "Bearer " + role[0] * 40
            before = snapshot()
            payload = json.loads(json.dumps(body).replace("$password", password))
            resp = client.request(method, "/api/" + path, headers=headers, json=payload)
            after = snapshot()
            try:
                value = resp.json()
            except ValueError:
                value = resp.text
            if path.endswith("/reveal") and resp.status_code == 200:
                assert value == {"key": db.encryption_key_value()}
                value = {"key": "$active"}
            value = json.loads(json.dumps(value).replace(str(data), "$data"))
            changes = {k: v for k, v in after.items() if v != before[k]}
            assert password not in str(changes) and db.encryption_key_value() not in str(value) + str(changes)
            cases.append(
                dict(
                    method=method,
                    path="/api/" + path,
                    role=role,
                    body=body,
                    status=resp.status_code,
                    response=value,
                    changes=changes,
                    data_copy=(data / ".fernet_key").exists(),
                )
            )
            print(resp.status_code, role, path)

        # Isolate each damaged row from every other scenario. Both runtimes
        # execute the same SQL against the original seeded database.
        pristine = sqlite3.connect(":memory:")
        conn.backup(pristine)
        recovery = {}
        upload = dict(
            source="money4band",
            files=[
                dict(
                    name=".env",
                    content="HONEYGAIN_EMAIL=example@example.invalid\nHONEYGAIN_PASSWD=sample-value\nREPOCKET_APIKEY=sample-other",
                )
            ],
            slugs=["honeygain"],
        )
        nodes = "services/mysterium/per-node-earnings"
        network = ("fleet/egress-groups", "proxies", "ip-scores", ("ip-scores/refresh", {"ip": "8.8.8.8"}))
        imports = (("import/preview", upload), ("import/apply", upload))

        def probe(name, sql, *requests, cache_sql=""):
            pristine.backup(conn)
            conn.executescript(sql)
            with (
                patch.object(ip_quality, "_seen_marked", {}),
                patch.object(ip_quality, "cache_path", return_value=root / (name + ".sqlite")),
                patch.dict(os.environ, CASHPILOT_IP_CHECKS="online" if cache_sql else "local"),
                patch.object(ip_quality, "queue", return_value=False),
                patch.object(
                    MystNodesCollector, "get_per_node_earnings", return_value=[{"name": "one"}, {"name": "two"}]
                ),
            ):
                if cache_sql:
                    cache = ip_quality._cache()
                    cache.executescript(cache_sql)
                    cache.close()
                start = len(cases)
                for request in requests:
                    if isinstance(request, tuple):
                        path, body = request
                        run("POST", path, body=body)
                    else:
                        run("GET", request)
                recovery[name] = dict(sql=sql, cache_sql=cache_sql, cases=cases[start:])
                del cases[start:]

        probe("no_login", "DELETE FROM config WHERE key IN ('mysterium_email','mysterium_password');", nodes)
        probe(
            "bad_login",
            "UPDATE config SET value='enc:unreadable' WHERE key='mysterium_password';",
            nodes,
            "claims",
            "obligations",
        )
        # Catalog declarations can outlive an implementation.
        with patch.object(catalog, "get_service", return_value={"collector": {"per_node_earnings": True}}):
            probe("no_collector", "", "services/without-collector/per-node-earnings")
            probe(
                "no_breakdown",
                "INSERT INTO config(key,value) VALUES('honeygain_email','a'),('honeygain_password','b');",
                "services/honeygain/per-node-earnings",
            )
        unrelated = "INSERT INTO config(key,value) VALUES('unrelated_password','enc:unreadable');"
        probe(
            "unrelated",
            unrelated,
            *network,
            "ip-checks",
            nodes,
            "claims",
            "obligations",
            "claims/honeygain/log",
            ("claims/honeygain/claim", None),
            ("obligations/honeygain/cash-out", {"action": "mute"}),
            *imports,
        )
        probe("draft", "UPDATE import_drafts SET env_encrypted='enc:unreadable' WHERE slug='repocket';", imports[0])
        target = "INSERT INTO config(key,value) VALUES('honeygain_password','enc:unreadable');"
        probe("target", target, *imports)
        probe(
            "broken_draft",
            "INSERT INTO import_drafts(slug,source,env_encrypted) VALUES('honeygain','money4band','enc:unreadable');",
            *imports,
        )
        probe("partial", target + "INSERT INTO config(key,value) VALUES('honeygain_email','existing');", *imports)
        probe("other_key", "INSERT INTO config(key,value) VALUES('honeygain_token','enc:unreadable');", imports[1])
        for field, worker in (("system_info", 1), ("containers", 1), ("apps", 3)):
            probe(
                field,
                f"UPDATE workers SET {field}='{{' WHERE id={worker};",
                *network,
                "settings/earner-secrets",
                "claims",
                "obligations",
            )
        # Without other evidence of presence, unreadable inventory must preserve
        # consent. The identical healthy inventory permits consent to lapse.
        absent = (
            "DELETE FROM deployments WHERE slug='mysterium'; DELETE FROM earnings WHERE platform='mysterium'; "
            'DELETE FROM workers WHERE id > 2; UPDATE workers SET system_info=\'{"device_type":"desktop"}\' WHERE id=1;'
        )
        probe("absent", absent, "claims")
        probe(
            "uncertain_apps",
            absent + """UPDATE workers SET system_info='{"device_type":"android"}',apps='{' WHERE id=1;""",
            "claims",
        )
        for field in ("system_info", "containers"):
            probe("uncertain_" + field, absent + f"UPDATE workers SET {field}='{{' WHERE id=1;", "claims")
        probe("proxy", "UPDATE proxies SET definition_encrypted='enc:unreadable' WHERE id=1;", *network)
        probe("state", "UPDATE proxies SET state='{' WHERE id=2;", *network)
        probe("ack", "UPDATE proxied_copies SET acknowledged='{' WHERE proxy_id=1;", "proxies")
        stamp = int(now.timestamp())
        probe(
            "cache",
            "",
            *network,
            cache_sql=(
                "INSERT INTO answers VALUES "
                f"('8.8.8.8','proxycheck','{{',{stamp},1,0,{stamp + 86400}),"
                f"('9.9.9.9','proxycheck','{{\"risk\":12}}',{stamp},1,0,{stamp + 86400});"
                f"INSERT INTO budget VALUES('proxycheck','{now.date()}',1,{stamp + 3600});"
            ),
        )

        class Frozen(datetime):
            @classmethod
            def now(cls, tz=None):
                return now.astimezone(tz)

        with patch.object(main, "datetime", Frozen), patch.object(main, "_obligations_now", real_obligations_now):
            probe("no_timezone", "DELETE FROM user_preferences;", "obligations")
            probe("timezone_sql", "DROP TABLE user_preferences;", "claims", "obligations")
        pristine.backup(conn)
        pristine.close()
        # Intern identical complete responses and deltas, including the status.
        traces = []
        for scenario in recovery.values():
            indexes = []
            for case in scenario.pop("cases"):
                if case not in traces:
                    traces.append(case)
                indexes.append(traces.index(case))
            scenario["requests"] = indexes
        Path(__file__).with_name("s6a2_recovery.json").write_text(
            json.dumps(dict(scenarios=recovery, traces=traces), indent=2, sort_keys=True) + "\n"
        )

        # Pending the S4 GuardDeferred rebase. Keep these separate from the
        # replay until both body and query validation run before the role guard.
        validation = []
        for method, path, body in (
            ("POST", "ip-scores/refresh", {}),
            ("POST", "obligations/honeygain/cash-out", {}),
            ("POST", "claims/honeygain/mark", {}),
            ("PUT", "claims/honeygain/auto", {"enabled": "no"}),
            ("GET", "claims/honeygain/log?limit=bad", None),
            ("GET", "fleet/egress-groups?check_ip_quality=oops", None),
        ):
            statuses = {}
            for role in ("anonymous", "owner", "writer", "viewer", "reader", "admin", "fleet", "metrics", "invalid"):
                run(method, path, role, body)
                case = cases.pop()
                assert not case["changes"]
                statuses[role] = case["status"]
            validation.append(dict(method=method, path=case["path"], body=body, statuses=statuses))
        Path(__file__).with_name("s6a2_validation.json").write_text(
            json.dumps(validation, indent=2, sort_keys=True) + "\n"
        )

        unknown = {}
        for mode in ("local", "online"):
            with (
                patch.dict(os.environ, CASHPILOT_IP_CHECKS=mode),
                patch.object(ip_quality, "queue", side_effect=AssertionError("unexpected outbound lookup")) as queue,
            ):
                unknown[mode] = []
                for address in ("1.1.1.1", "8.8.4.4"):
                    run("POST", "ip-scores/refresh", body={"ip": address})
                    case = cases.pop()
                    assert case["status"] == 404 and not case["changes"]
                    unknown[mode].append(case)
                queue.assert_not_called()

        for p in ("settings/encryption-key", "settings/earner-secrets"):
            for role in ("owner", "writer", "viewer", "reader", "admin", "anonymous", "fleet"):
                run("GET", p, role)
        for p in ("settings/encryption-key/reveal", "settings/encryption-key/remove-data-copy"):
            for role, pw in (
                ("viewer", "$password"),
                ("owner", ""),
                ("admin", "$password"),
                ("owner", "wrong"),
                ("owner", "$password"),
            ):
                run("POST", p, role, dict(step_up_password=pw))
        run("POST", p)
        for p in (
            "ip-checks",
            "ip-scores",
            "proxies",
            "fleet/egress-groups",
            "fleet/egress-groups?check_ip_quality=oops",
        ):
            run("GET", p)
        run("GET", "ip-scores", "viewer")
        run("POST", "activity/asn/refresh")
        for ip in ("10.0.0.1", "9.9.9.9", "8.8.8.8"):
            run("POST", "ip-scores/refresh", body={"ip": ip})
        run("POST", "ip-scores/refresh", body={})
        run("POST", "ip-scores/refresh", body={"ip": False})
        run("POST", "ip-scores/refresh", "writer", {"ip": "8.8.8.8"})
        run("GET", "services/mysterium/per-node-earnings", "viewer")
        run("GET", "obligations", "reader")
        run("GET", "obligations")
        for rule, action in (
            ("credential:password", "unmute"),
            ("cash-out", "unmute"),
            ("cash-out", "mute"),
            ("cash-out", "done"),
        ):
            run("POST", "obligations/honeygain/" + rule, "writer", dict(action=action))
        run("POST", "obligations/mysterium/claim-monthly-rewards-pool", "writer", dict(action="snooze", days=1))
        run("GET", "claims", "reader")
        # The provider lock stays held while the user opens their own browser.
        asyncio.run(claims.claim_lock.acquire())
        try:
            run("POST", "claims/honeygain/claim", "writer")
            assert cases[-1]["changes"]["claim_log"][-1]["result"] == "opened"
        finally:
            claims.claim_lock.release()
        run("POST", "claims/honeygain/mark", "writer", dict(result="claimed"))
        for path in ("log?limit=1", "log?limit=bad", "log"):
            run("GET", "claims/honeygain/" + path)
        run("PUT", "claims/honeygain/auto", body={"enabled": True})
        run("PUT", "claims/honeygain/auto", body={"enabled": "no"})
        run("POST", "claims/mysterium/resume")
        run("POST", "claims/mysterium/claim", "writer")

        class Adapter:
            async def status(self):
                return claim_adapters.Outcome("due", 2.25, "MYST")

            async def claim(self):
                return claim_adapters.Outcome("claimed", 2.25, "MYST")

            async def close(self):
                pass

        with patch.object(claim_adapters, "build", return_value=Adapter()):
            for op in ("check", "check", "claim", "claim"):
                run("POST", "claims/mysterium/" + op)
        for flag in (False, True):
            run("PUT", "claims/mysterium/auto", body={"enabled": flag})
        run("GET", "claims")
        run("GET", "obligations")
        run("GET", "services/honeygain/per-node-earnings")
        with patch.object(MystNodesCollector, "get_per_node_earnings", return_value=[{"name": "one"}, {"name": "two"}]):
            run("GET", "services/mysterium/per-node-earnings")
        upload = dict(
            source="money4band",
            files=[
                dict(
                    name=".env",
                    content="HONEYGAIN_EMAIL=example@example.invalid\nHONEYGAIN_PASSWD=sample-value\nREPOCKET_APIKEY=sample-other",
                )
            ],
        )
        for op in ("preview", "apply"):
            run("POST", "import/" + op, body={})
            run("POST", "import/" + op, body=dict(upload, slugs=["honeygain", "repocket", "honeygain"]))
        run("POST", "import/preview", body=upload)
        run("POST", "import/apply", body=dict(upload, slugs=["honeygain", "honeygain"]))
        run("POST", "import/preview", body=upload)
        # Exercise 3.x's provider parser, budget, cache and all consumers. The only
        # substitute is the HTTP transport. No service is contacted by the oracle.

        online_start = len(cases)
        ip = "8.8.8.8"
        payload = {ip: {"network": {"type": "Residential"}, "detections": {"risk": 12}}}
        with (
            patch.dict(
                os.environ, CASHPILOT_IP_CHECKS="online", CASHPILOT_ACTIVITY_ASN_URL="https://example.invalid/asn"
            ),
            patch.object(ip_quality, "queue", side_effect=AssertionError("unexpected outbound lookup")),
        ):
            with patch.object(
                httpx.Client,
                "get",
                return_value=httpx.Response(
                    200, json=payload, request=httpx.Request("GET", "https://proxycheck.io/v3/" + ip)
                ),
            ):
                assert ip_quality.lookup_remote(ip, ip_quality.active_sources({}), now.timestamp()) == ["proxycheck"]
            for path in ("ip-scores", "fleet/egress-groups", "proxies", "ip-checks"):
                run("GET", path)
                assert cases[-1]["status"] == 200
            cache = ip_quality._cache()
            cache.row_factory = sqlite3.Row
            cached = {
                t: [dict(row) for row in cache.execute(f"select * from {t} order by rowid")]
                for t in ("answers", "seen", "budget")
            }
            for a in cached["answers"]:
                a["data"] = json.loads(a["data"])
            cache.close()
        online = cases[online_start:]
        del cases[online_start:]
        conn.executescript(
            "CREATE TRIGGER deny_open BEFORE INSERT ON claim_log WHEN NEW.result='opened' "
            "BEGIN SELECT RAISE(ABORT,'write failed'); END;"
        )
        asyncio.run(claims.claim_lock.acquire())
        try:
            run("POST", "claims/honeygain/claim", "writer")
            failed_open = cases.pop()
            assert failed_open["status"] == 500 and not failed_open["changes"]
        finally:
            claims.claim_lock.release()
        Path(__file__).with_suffix(".json").write_text(
            json.dumps(
                dict(
                    now=now.isoformat(),
                    seed=seed,
                    cases=cases,
                    online=online,
                    cached=cached,
                    unknown=unknown,
                    failed_open=failed_open,
                ),
                indent=2,
                sort_keys=True,
            )
            + "\n"
        )
        Path(__file__).with_suffix(".sql").write_text(schema + "\n")
    finally:
        conn.close()
        for connection in db._shared_conns.values():
            asyncio.run(connection.close())
        tmp.cleanup()


if __name__ == "__main__":
    generate()
