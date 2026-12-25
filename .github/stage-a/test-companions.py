#!/usr/bin/env python3
"""
Stage-A Companion Contract Test Runner for CashPilot 4.0.

Verifies every HTTP endpoint, auth flow, RBAC boundary, and JSON payload
contract expected by all 4 CashPilot companion repositories:
  1. cashpilot-ha        (Home Assistant integration — cookie session auth)
  2. cashpilot-mcp       (MCP server — Admin Bearer auth)
  3. n8n-nodes-cashpilot (n8n nodes + triggers — Admin Bearer auth)
  4. CashPilot-android   (Android worker — Fleet Bearer + per-worker key enrollment)

Safety:
  - Uses ONLY Python 3 stdlib (zero pip dependencies).
  - Never touches live containers or mutates real services unless --test-mutations
    is explicitly passed.
  - Synthetic Android canary worker (when --fleet-key is supplied) is automatically
    deleted via DELETE /api/workers/{worker_id} at the end of the run.

Example:
  python3 test-companions.py \\
    --base-url http://127.0.0.1:18085 \\
    --admin-key "$CASHPILOT_ADMIN_API_KEY" \\
    --fleet-key "$CASHPILOT_API_KEY" \\
    --readonly-key "$CASHPILOT_READONLY_API_KEY" \\
    --ha-username admin --ha-password "$HA_PASSWORD"
"""

from __future__ import annotations

import argparse
import http.cookiejar
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from dataclasses import asdict, dataclass
from typing import Any


@dataclass
class CheckResult:
    companion: str
    name: str
    method: str
    path: str
    status: str  # PASS | FAIL | PENDING_PART3 | SKIP
    http_status: int | None
    detail: str
    elapsed_ms: int


class NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def http_call(
    base_url: str,
    method: str,
    path: str,
    *,
    headers: dict[str, str] | None = None,
    body: bytes | None = None,
    cookie_jar: http.cookiejar.CookieJar | None = None,
    follow_redirects: bool = True,
    timeout: float = 15.0,
) -> tuple[int, dict[str, str], bytes]:
    url = base_url.rstrip("/") + path
    req = urllib.request.Request(url, data=body, method=method)
    for k, v in (headers or {}).items():
        req.add_header(k, v)

    handlers: list[Any] = []
    if cookie_jar is not None:
        handlers.append(urllib.request.HTTPCookieProcessor(cookie_jar))
    if not follow_redirects:
        handlers.append(NoRedirectHandler())
    opener = urllib.request.build_opener(*handlers)

    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.status, dict(resp.headers.items()), resp.read()
    except urllib.error.HTTPError as err:
        return err.code, dict(err.headers.items()), err.read()


def parse_json_bytes(raw: bytes) -> Any:
    return json.loads(raw.decode("utf-8"))


class CompanionSuite:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.base_url = args.base_url.rstrip("/")
        self.admin_key = args.admin_key or os.environ.get("CASHPILOT_ADMIN_API_KEY", "")
        self.fleet_key = args.fleet_key or os.environ.get("CASHPILOT_API_KEY", "")
        self.readonly_key = args.readonly_key or os.environ.get("CASHPILOT_READONLY_API_KEY", "")
        self.args.ha_password = args.ha_password or os.environ.get("HA_PASSWORD", "")
        self.metrics_token = args.metrics_token or os.environ.get("CASHPILOT_METRICS_TOKEN", "")
        self.results: list[CheckResult] = []
        self.created_worker_id: int | None = None

    def record(
        self,
        companion: str,
        name: str,
        method: str,
        path: str,
        status: str,
        http_status: int | None,
        detail: str,
        t0: float,
    ) -> None:
        elapsed_ms = int((time.monotonic() - t0) * 1000)
        res = CheckResult(companion, name, method, path, status, http_status, detail, elapsed_ms)
        self.results.append(res)
        tag = {
            "PASS": "PASS",
            "FAIL": "FAIL",
            "PENDING_PART3": "501 ",
            "SKIP": "SKIP",
        }[status]
        code = str(http_status) if http_status is not None else "---"
        print(f"[{tag}] {companion:<10} {method:<6} {path:<36} ({code}, {elapsed_ms}ms) {detail}")

    def _admin_headers(self) -> dict[str, str]:
        return {"Authorization": f"Bearer {self.admin_key}"} if self.admin_key else {}

    def _readonly_headers(self) -> dict[str, str]:
        return {"Authorization": f"Bearer {self.readonly_key}"} if self.readonly_key else {}

    def _check_json_get(
        self,
        companion: str,
        name: str,
        path: str,
        *,
        headers: dict[str, str] | None = None,
        cookie_jar: http.cookiejar.CookieJar | None = None,
        expect_type: type | tuple[type, ...] = (dict, list),
        required_keys: tuple[str, ...] = (),
        allow_501: bool = False,
    ) -> Any:
        t0 = time.monotonic()
        try:
            code, _, raw = http_call(
                self.base_url, "GET", path, headers=headers, cookie_jar=cookie_jar
            )
        except Exception as exc:
            self.record(companion, name, "GET", path, "FAIL", None, f"connection error: {exc}", t0)
            return None

        if code == 501:
            st = "PENDING_PART3" if allow_501 else "FAIL"
            self.record(companion, name, "GET", path, st, code, "501 not_implemented_in_rust_yet", t0)
            return None
        if code != 200:
            snippet = raw.decode("utf-8", errors="replace")[:140]
            self.record(companion, name, "GET", path, "FAIL", code, f"expected 200, got: {snippet}", t0)
            return None

        try:
            data = parse_json_bytes(raw)
        except Exception as exc:
            self.record(companion, name, "GET", path, "FAIL", code, f"invalid JSON: {exc}", t0)
            return None

        if not isinstance(data, expect_type):
            self.record(
                companion,
                name,
                "GET",
                path,
                "FAIL",
                code,
                f"expected {expect_type}, got {type(data).__name__}",
                t0,
            )
            return None

        if isinstance(data, dict) and required_keys:
            missing = [k for k in required_keys if k not in data]
            if missing:
                self.record(
                    companion, name, "GET", path, "FAIL", code, f"missing keys: {missing}", t0
                )
                return data

        summary = f"keys={len(data)}" if isinstance(data, dict) else f"items={len(data)}"
        self.record(companion, name, "GET", path, "PASS", code, summary, t0)
        return data

    def _check_route_wired_non_destructive(
        self,
        companion: str,
        name: str,
        method: str,
        path: str,
        *,
        headers: dict[str, str],
        body: bytes | None = None,
        ok_codes: tuple[int, ...] = (200, 400, 404, 422),
    ) -> None:
        """
        Probe a route with a nonexistent slug (or safe payload) to verify it is
        wired in the router (returns 404/400/200) rather than falling through to
        501 Not Implemented or 405 Method Not Allowed.
        """
        t0 = time.monotonic()
        req_headers = dict(headers)
        if body is not None:
            req_headers.setdefault("Content-Type", "application/json")
        try:
            code, _, raw = http_call(self.base_url, method, path, headers=req_headers, body=body)
        except Exception as exc:
            self.record(companion, name, method, path, "FAIL", None, f"connection error: {exc}", t0)
            return

        if code == 501:
            st = "PENDING_PART3" if self.args.allow_501 else "FAIL"
            self.record(companion, name, method, path, st, code, "501 not_implemented_in_rust_yet", t0)
        elif code in ok_codes:
            self.record(companion, name, method, path, "PASS", code, "route wired", t0)
        else:
            snippet = raw.decode("utf-8", errors="replace")[:140]
            self.record(companion, name, method, path, "FAIL", code, f"unexpected: {snippet}", t0)

    # ------------------------------------------------------------------
    # 0. Core health & version
    # ------------------------------------------------------------------
    def run_core(self) -> None:
        self._check_json_get("core", "health", "/api/health", expect_type=dict, required_keys=("status",))
        self._check_json_get("core", "version", "/api/version", expect_type=dict, required_keys=("version",))

    # ------------------------------------------------------------------
    # 1. Home Assistant (cashpilot-ha)
    # ------------------------------------------------------------------
    def run_ha(self) -> None:
        ha_jar = http.cookiejar.CookieJar()
        ha_auth_ok = False

        if self.args.ha_username and self.args.ha_password:
            # 1a. Negative test: invalid password must return 401 (cashpilot-ha api.py:59)
            t0 = time.monotonic()
            bad_body = urllib.parse.urlencode(
                {"username": self.args.ha_username, "password": "wrong-password-stage-a"}
            ).encode("utf-8")
            code, _, _ = http_call(
                self.base_url,
                "POST",
                "/login",
                headers={"Content-Type": "application/x-www-form-urlencoded"},
                body=bad_body,
                follow_redirects=False,
            )
            if code in (401, 403):
                self.record("ha", "login_bad_password", "POST", "/login", "PASS", code, "rejected as expected", t0)
            else:
                self.record("ha", "login_bad_password", "POST", "/login", "FAIL", code, "expected 401/403", t0)

            # 1b. Positive test: form-urlencoded login sets session cookie (aiohttp.FormData string fields)
            t0 = time.monotonic()
            good_body = urllib.parse.urlencode(
                {"username": self.args.ha_username, "password": self.args.ha_password}
            ).encode("utf-8")
            code, hdrs, _ = http_call(
                self.base_url,
                "POST",
                "/login",
                headers={"Content-Type": "application/x-www-form-urlencoded"},
                body=good_body,
                cookie_jar=ha_jar,
                follow_redirects=False,
            )
            if code in (200, 302, 303) and len(ha_jar) > 0:
                ha_auth_ok = True
                self.record("ha", "login_cookie_session", "POST", "/login", "PASS", code, f"cookies={len(ha_jar)}", t0)
            else:
                self.record(
                    "ha",
                    "login_cookie_session",
                    "POST",
                    "/login",
                    "FAIL",
                    code,
                    f"expected 302/303 + cookie, got cookies={len(ha_jar)}",
                    t0,
                )
        else:
            self.record(
                "ha",
                "login_cookie_session",
                "POST",
                "/login",
                "SKIP",
                None,
                "pass --ha-username & --ha-password to test cookie login",
                time.monotonic(),
            )

        kw: dict[str, Any] = (
            {"cookie_jar": ha_jar} if ha_auth_ok else {"headers": self._admin_headers()}
        )
        if not ha_auth_ok and not self.admin_key:
            self.record("ha", "ha_reads", "GET", "/api/earnings/summary", "SKIP", None, "no HA creds or admin key", time.monotonic())
            return

        # HA coordinator reads (coordinator.py:59-63)
        self._check_json_get(
            "ha",
            "earnings_summary",
            "/api/earnings/summary",
            expect_type=dict,
            required_keys=("total", "today", "month", "active_services"),
            **kw,
        )
        self._check_json_get("ha", "earnings_breakdown", "/api/earnings/breakdown", expect_type=list, **kw)
        deployed = self._check_json_get(
            "ha",
            "services_deployed",
            "/api/services/deployed",
            expect_type=list,
            allow_501=self.args.allow_501,
            **kw,
        )
        if isinstance(deployed, list) and deployed:
            sample = deployed[0]
            missing = [k for k in ("slug", "name", "container_status") if k not in sample]
            t0 = time.monotonic()
            if missing:
                self.record("ha", "deployed_item_schema", "GET", "/api/services/deployed", "FAIL", 200, f"missing {missing}", t0)
            else:
                self.record("ha", "deployed_item_schema", "GET", "/api/services/deployed", "PASS", 200, "slug/name/container_status ok", t0)

        self._check_json_get("ha", "health_scores", "/api/health/scores", expect_type=list, **kw)
        self._check_json_get(
            "ha",
            "fleet_summary",
            "/api/fleet/summary",
            expect_type=dict,
            required_keys=("online_workers", "total_workers", "running_containers", "total_containers"),
            **kw,
        )

    # ------------------------------------------------------------------
    # 2. MCP Server (cashpilot-mcp)
    # ------------------------------------------------------------------
    def run_mcp(self) -> None:
        if not self.admin_key:
            self.record("mcp", "all", "GET", "/api/*", "SKIP", None, "pass --admin-key to test MCP", time.monotonic())
            return
        hdrs = self._admin_headers()

        # 8 MCP resources
        self._check_json_get("mcp", "res_earnings_summary", "/api/earnings/summary", headers=hdrs, expect_type=dict)
        self._check_json_get("mcp", "res_earnings_breakdown", "/api/earnings/breakdown", headers=hdrs, expect_type=list)
        self._check_json_get(
            "mcp", "res_services_deployed", "/api/services/deployed", headers=hdrs, expect_type=list, allow_501=self.args.allow_501
        )
        self._check_json_get("mcp", "res_services_catalog", "/api/services", headers=hdrs, expect_type=list)
        self._check_json_get("mcp", "res_fleet_summary", "/api/fleet/summary", headers=hdrs, expect_type=dict)
        self._check_json_get("mcp", "res_workers", "/api/workers", headers=hdrs, expect_type=list)
        self._check_json_get("mcp", "res_health_scores", "/api/health/scores", headers=hdrs, expect_type=list)
        self._check_json_get(
            "mcp", "res_collector_alerts", "/api/collector-alerts", headers=hdrs, expect_type=(list, dict), allow_501=self.args.allow_501
        )

        # Read tools
        self._check_json_get("mcp", "tool_earnings_daily", "/api/earnings/daily?days=7", headers=hdrs, expect_type=list)
        self._check_json_get("mcp", "tool_earnings_history", "/api/earnings/history?period=week", headers=hdrs, expect_type=(dict, list))

        # Non-destructive route-wiring probes using nonexistent slug
        fake = "__stage_a_nonexistent__"
        self._check_route_wired_non_destructive("mcp", "tool_service_logs", "GET", f"/api/services/{fake}/logs?lines=5", headers=hdrs)
        self._check_route_wired_non_destructive("mcp", "tool_get_compose", "GET", f"/api/compose/{fake}", headers=hdrs)
        self._check_route_wired_non_destructive("mcp", "tool_start_service", "POST", f"/api/services/{fake}/start", headers=hdrs)
        self._check_route_wired_non_destructive("mcp", "tool_stop_service", "POST", f"/api/services/{fake}/stop", headers=hdrs)
        self._check_route_wired_non_destructive("mcp", "tool_restart_service", "POST", f"/api/services/{fake}/restart", headers=hdrs)
        self._check_route_wired_non_destructive("mcp", "tool_remove_service", "DELETE", f"/api/services/{fake}", headers=hdrs)
        self._check_route_wired_non_destructive("mcp", "tool_deploy_service", "POST", f"/api/deploy/{fake}", headers=hdrs, body=b"{}")

        if self.args.test_mutations:
            self._check_route_wired_non_destructive(
                "mcp", "tool_trigger_collection", "POST", "/api/collect", headers=hdrs, ok_codes=(200, 202)
            )
        else:
            self.record(
                "mcp",
                "tool_trigger_collection",
                "POST",
                "/api/collect",
                "SKIP",
                None,
                "pass --test-mutations to trigger collection",
                time.monotonic(),
            )

    # ------------------------------------------------------------------
    # 3. n8n Community Node (n8n-nodes-cashpilot)
    # ------------------------------------------------------------------
    def run_n8n(self) -> None:
        if not self.admin_key:
            self.record("n8n", "all", "GET", "/api/*", "SKIP", None, "pass --admin-key to test n8n", time.monotonic())
            return
        hdrs = self._admin_headers()

        # Trigger endpoints & extra n8n routes not covered by MCP
        self._check_json_get("n8n", "trigger_earnings_latest", "/api/earnings", headers=hdrs, expect_type=list)
        self._check_json_get(
            "n8n", "services_available", "/api/services/available", headers=hdrs, expect_type=list, allow_501=self.args.allow_501
        )
        self._check_route_wired_non_destructive("n8n", "service_get", "GET", "/api/services/__stage_a_nonexistent__", headers=hdrs)
        self._check_route_wired_non_destructive("n8n", "compose_export_all", "GET", "/api/compose", headers=hdrs, ok_codes=(200,))

        cfg = self._check_json_get("n8n", "config_get", "/api/config", headers=hdrs, expect_type=dict, required_keys=("_secrets",))
        if isinstance(cfg, dict):
            t0 = time.monotonic()
            # Ensure _secrets contains booleans only (never raw secret strings)
            secrets_map = cfg.get("_secrets")
            if isinstance(secrets_map, dict) and all(isinstance(v, bool) for v in secrets_map.values()):
                self.record("n8n", "config_secrets_masked", "GET", "/api/config", "PASS", 200, f"masked_keys={len(secrets_map)}", t0)
            else:
                self.record("n8n", "config_secrets_masked", "GET", "/api/config", "FAIL", 200, "_secrets must map to booleans only", t0)

        # RBAC check with readonly key
        if self.readonly_key:
            ro_hdrs = self._readonly_headers()
            self._check_json_get("n8n", "readonly_can_read", "/api/earnings/summary", headers=ro_hdrs, expect_type=dict)
            t0 = time.monotonic()
            code, _, _ = http_call(
                self.base_url,
                "POST",
                "/api/config",
                headers={**ro_hdrs, "Content-Type": "application/json"},
                body=b'{"data":{}}',
            )
            if code == 403:
                self.record("n8n", "readonly_blocked_write", "POST", "/api/config", "PASS", code, "403 Forbidden as expected", t0)
            else:
                self.record("n8n", "readonly_blocked_write", "POST", "/api/config", "FAIL", code, f"expected 403, got {code}", t0)
        else:
            self.record("n8n", "readonly_rbac", "POST", "/api/config", "SKIP", None, "pass --readonly-key to test RBAC", time.monotonic())

    # ------------------------------------------------------------------
    # 4. Android Companion (CashPilot-android)
    # ------------------------------------------------------------------
    def run_android(self) -> None:
        if not self.fleet_key:
            self.record("android", "heartbeat", "POST", "/api/workers/heartbeat", "SKIP", None, "pass --fleet-key to test Android", time.monotonic())
            return

        client_id = str(uuid.uuid4())
        canary_name = f"stage-a-android-{client_id[:8]}"
        payload = {
            "name": canary_name,
            "url": "",
            "containers": [
                {
                    "slug": "honeygain",
                    "name": "cashpilot-honeygain",
                    "status": "running",
                    "image": "",
                    "labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"},
                }
            ],
            "apps": [
                {
                    "slug": "honeygain",
                    "running": True,
                    "notification_active": True,
                    "net_tx_24h": 1024,
                    "net_rx_24h": 2048,
                    "last_active": None,
                },
                {
                    "slug": "traffmonetizer",
                    "running": None,  # three-valued unknown contract
                    "notification_active": False,
                    "net_tx_24h": 0,
                    "net_rx_24h": 0,
                    "last_active": None,
                },
            ],
            "system_info": {
                "os": "Android",
                "arch": "arm64-v8a",
                "os_version": "Android 14 (API 34)",
                "device_type": "android",
                "apps": [],
                "version": "0.3.0-stage-a",
            },
            "client_id": client_id,
        }
        raw_body = json.dumps(payload).encode("utf-8")

        # 4a. Initial enrollment heartbeat using shared fleet key
        t0 = time.monotonic()
        code, _, resp_bytes = http_call(
            self.base_url,
            "POST",
            "/api/workers/heartbeat",
            headers={
                "Authorization": f"Bearer {self.fleet_key}",
                "Content-Type": "application/json",
            },
            body=raw_body,
        )
        if code != 200:
            snippet = resp_bytes.decode("utf-8", errors="replace")[:160]
            self.record("android", "enroll_heartbeat", "POST", "/api/workers/heartbeat", "FAIL", code, snippet, t0)
            return

        data = parse_json_bytes(resp_bytes)
        worker_id = data.get("worker_id")
        worker_key = data.get("worker_key")
        if worker_id is None:
            self.record("android", "enroll_heartbeat", "POST", "/api/workers/heartbeat", "FAIL", code, "missing worker_id", t0)
            return
        self.created_worker_id = int(worker_id)
        self.record(
            "android",
            "enroll_heartbeat",
            "POST",
            "/api/workers/heartbeat",
            "PASS",
            code,
            f"worker_id={worker_id} enrolled_key={'yes' if worker_key else 'no'}",
            t0,
        )

        # 4b. Confirmation heartbeat using newly issued per-worker key
        if worker_key:
            t0 = time.monotonic()
            code2, _, resp2 = http_call(
                self.base_url,
                "POST",
                "/api/workers/heartbeat",
                headers={
                    "Authorization": f"Bearer {worker_key}",
                    "Content-Type": "application/json",
                },
                body=raw_body,
            )
            if code2 == 200:
                data2 = parse_json_bytes(resp2)
                if data2.get("worker_key") is None:
                    self.record("android", "confirm_worker_key", "POST", "/api/workers/heartbeat", "PASS", code2, "worker_key confirmed & omitted", t0)
                else:
                    self.record("android", "confirm_worker_key", "POST", "/api/workers/heartbeat", "FAIL", code2, "worker_key still re-sent after confirm", t0)
            else:
                self.record("android", "confirm_worker_key", "POST", "/api/workers/heartbeat", "FAIL", code2, "per-worker key rejected", t0)

        # 4c. Cleanup synthetic canary worker
        if self.admin_key and self.created_worker_id is not None:
            t0 = time.monotonic()
            del_path = f"/api/workers/{self.created_worker_id}"
            c_del, _, _ = http_call(self.base_url, "DELETE", del_path, headers=self._admin_headers())
            if c_del in (200, 204):
                self.record("android", "cleanup_canary_worker", "DELETE", del_path, "PASS", c_del, "canary removed", t0)
                self.created_worker_id = None
            else:
                self.record("android", "cleanup_canary_worker", "DELETE", del_path, "FAIL", c_del, "failed to delete canary", t0)

    # ------------------------------------------------------------------
    # 5. Prometheus /metrics vs Dashboard USD consistency
    # ------------------------------------------------------------------
    def run_metrics_consistency(self) -> None:
        if not self.args.check_metrics:
            return
        t0 = time.monotonic()
        hdrs = {"Authorization": f"Bearer {self.metrics_token}"} if self.metrics_token else {}
        code, _, raw = http_call(self.base_url, "GET", "/metrics", headers=hdrs)
        if code != 200:
            self.record("metrics", "scrape_metrics", "GET", "/metrics", "FAIL", code, "expected 200 (check CASHPILOT_METRICS_ENABLED / token)", t0)
            return
        text = raw.decode("utf-8", errors="replace")
        if "cashpilot_info{" not in text:
            self.record("metrics", "scrape_metrics", "GET", "/metrics", "FAIL", code, "missing cashpilot_info family", t0)
            return
        self.record("metrics", "scrape_metrics", "GET", "/metrics", "PASS", code, f"bytes={len(raw)}", t0)

        # Sum cashpilot_earnings_balance_usd{...} <value> and compare with /api/earnings/summary total
        metric_sum = 0.0
        for line in text.splitlines():
            if line.startswith("cashpilot_earnings_balance_usd{"):
                parts = line.rsplit(" ", 1)
                if len(parts) == 2:
                    try:
                        metric_sum += float(parts[1])
                    except ValueError:
                        pass
        if self.admin_key:
            t1 = time.monotonic()
            c2, _, sraw = http_call(self.base_url, "GET", "/api/earnings/summary", headers=self._admin_headers())
            if c2 == 200:
                dash_total = float(parse_json_bytes(sraw).get("total", 0.0) or 0.0)
                diff = abs(metric_sum - dash_total)
                tol = max(0.05, dash_total * 0.005)
                if diff <= tol:
                    self.record(
                        "metrics",
                        "usd_total_parity",
                        "GET",
                        "/metrics",
                        "PASS",
                        200,
                        f"metrics=${metric_sum:.2f} vs summary=${dash_total:.2f} (diff=${diff:.4f})",
                        t1,
                    )
                else:
                    self.record(
                        "metrics",
                        "usd_total_parity",
                        "GET",
                        "/metrics",
                        "FAIL",
                        200,
                        f"MISMATCH metrics=${metric_sum:.2f} vs summary=${dash_total:.2f} (diff=${diff:.4f} > tol=${tol:.4f})",
                        t1,
                    )

    def run_all(self) -> int:
        print(f"=== CashPilot 4.0 Companion Contract Runner -> {self.base_url} ===")
        self.run_core()
        self.run_ha()
        self.run_mcp()
        self.run_n8n()
        self.run_android()
        self.run_metrics_consistency()

        counts = {"PASS": 0, "FAIL": 0, "PENDING_PART3": 0, "SKIP": 0}
        for r in self.results:
            counts[r.status] += 1

        print(
            f"\nSummary: PASS={counts['PASS']} FAIL={counts['FAIL']} "
            f"PENDING_PART3={counts['PENDING_PART3']} SKIP={counts['SKIP']}"
        )

        if self.args.json_report:
            with open(self.args.json_report, "w", encoding="utf-8") as fh:
                json.dump(
                    {"base_url": self.base_url, "counts": counts, "results": [asdict(r) for r in self.results]},
                    fh,
                    indent=2,
                )
            print(f"Wrote JSON report to {self.args.json_report}")

        return 1 if counts["FAIL"] > 0 else 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Verify CashPilot 4.0 companion contracts end-to-end.")
    parser.add_argument("--base-url", required=True, help="Staging CashPilot server URL (e.g. http://127.0.0.1:18085)")
    parser.add_argument("--admin-key", default="", help="Admin API key (or CASHPILOT_ADMIN_API_KEY env)")
    parser.add_argument("--fleet-key", default="", help="Fleet API key (or CASHPILOT_API_KEY env)")
    parser.add_argument("--readonly-key", default="", help="Read-only API key (or CASHPILOT_READONLY_API_KEY env)")
    parser.add_argument("--ha-username", default="", help="Username for HA cookie login test")
    parser.add_argument("--ha-password", default="", help="Password for HA cookie login test")
    parser.add_argument("--metrics-token", default="", help="Bearer token for /metrics (if CASHPILOT_METRICS_TOKEN set)")
    parser.add_argument("--check-metrics", action="store_true", help="Also verify /metrics scrape & USD total parity")
    parser.add_argument("--test-mutations", action="store_true", help="Enable POST /api/collect live trigger check")
    parser.add_argument(
        "--allow-501",
        action="store_true",
        help="Treat 501 responses as PENDING_PART3 instead of FAIL (for pre-Part-3 origin/main builds)",
    )
    parser.add_argument("--json-report", default="", help="Optional path to write JSON report")
    args = parser.parse_args()
    return CompanionSuite(args).run_all()


if __name__ == "__main__":
    sys.exit(main())
