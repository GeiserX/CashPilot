"""Tests for the critical-volume delete guard (CashPilot-efx).

`remove_service(..., delete_volumes=True)` force-deletes named volumes. It is the
only genuinely irreversible path in the codebase: node identities, keystores and
generated wallets have no server-side copy, so a mistake cannot be undone by
redeploying. These tests pin the refusal, the override, and — importantly — that
nothing is destroyed when the guard fires.
"""

from __future__ import annotations

import os
from threading import Lock
from unittest.mock import AsyncMock, MagicMock, call, patch

# Must be set before app.worker_api is imported: with no key configured the
# worker refuses every request, so this module would otherwise pass only when
# some other test module happened to be collected first and set it.
os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

from app import catalog, orchestrator  # noqa: E402


def _container(mounts):
    c = MagicMock()
    c.name = "cashpilot-storj"
    c.attrs = {"Mounts": mounts}
    return c


def _volume_mount(name, destination):
    return {"Type": "volume", "Name": name, "Destination": destination}


class TestCatalogDeclaration:
    def test_critical_targets_are_read_from_yaml_not_hardcoded(self):
        targets = catalog.critical_volume_targets("storj")
        assert set(targets) == {"/app/identity", "/app/config"}
        assert "proof-of-work" in targets["/app/identity"]

    def test_service_without_critical_volumes_returns_empty_not_none(self):
        # Empty means "catalog read, nothing critical"; None means "unknown".
        assert catalog.critical_volume_targets("honeygain") == {}

    def test_unknown_slug_is_unknown_not_empty(self):
        assert catalog.critical_volume_targets("no-such-service") is None

    def test_every_declared_target_matches_a_real_mount(self):
        """A typo in `target` would silently protect nothing."""
        for svc in catalog.get_services():
            docker = svc.get("docker") or {}
            declared = [e["target"] for e in (docker.get("critical_volumes") or [])]
            if not declared:
                continue
            mounted = {v.split(":", 1)[1].split(":")[0] for v in (docker.get("volumes") or []) if ":" in v}
            for target in declared:
                assert target in mounted, (
                    f"{svc['slug']}: critical_volumes target {target!r} is not in volumes {sorted(mounted)}"
                )


class TestRemoveGuard:
    @pytest.fixture(autouse=True)
    def _no_unfinished_restore(self, monkeypatch):
        monkeypatch.setattr(orchestrator, "_restore_helper", lambda slug: None)
        monkeypatch.setattr(orchestrator, "restore_marks", lambda: {})

    def test_critical_volume_delete_is_refused(self):
        container = _container([_volume_mount("storj-identity", "/app/identity")])
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            pytest.raises(orchestrator.CriticalVolumeError) as exc,
        ):
            orchestrator.remove_service("storj", delete_volumes=True)

        assert exc.value.blocked[0]["target"] == "/app/identity"
        assert "proof-of-work" in exc.value.blocked[0]["holds"]

    def test_nothing_is_destroyed_when_the_guard_fires(self):
        """The refusal must happen BEFORE the container is removed."""
        container = _container([_volume_mount("storj-identity", "/app/identity")])
        client = MagicMock()
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "_get_client", return_value=client),
            pytest.raises(orchestrator.CriticalVolumeError),
        ):
            orchestrator.remove_service("storj", delete_volumes=True)

        container.remove.assert_not_called()
        container.stop.assert_not_called()
        # The refusal reads each volume (critical_set names when it was made); it removes none.
        client.volumes.get.return_value.remove.assert_not_called()
        client.volumes.remove.assert_not_called()

    def test_explicit_override_allows_the_delete(self):
        container = _container([_volume_mount("storj-identity", "/app/identity")])
        client = MagicMock()
        client.volumes.get.return_value.attrs = {"CreatedAt": "2026-11-01T00:00:00Z"}
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "_get_client", return_value=client),
        ):
            result = orchestrator.remove_service(
                "storj",
                delete_volumes=True,
                allow_delete_critical=True,
                approved_critical="storj-identity@2026-11-01T00:00:00Z",
            )

        container.remove.assert_called_once()
        assert result["deleted_volumes"] == ["storj-identity"]

    def test_an_override_that_reviewed_no_set_deletes_no_critical_volume(self):
        """The override alone is not the owner's review: a critical volume nobody listed to them stays."""
        container = _container([_volume_mount("storj-identity", "/app/identity")])
        client = MagicMock()
        client.volumes.get.return_value.attrs = {"CreatedAt": "2026-11-01T00:00:00Z"}
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "_get_client", return_value=client),
            pytest.raises(orchestrator.CriticalVolumeError) as caught,
        ):
            orchestrator.remove_service("storj", delete_volumes=True, allow_delete_critical=True)

        container.remove.assert_not_called()
        client.volumes.get.return_value.remove.assert_not_called()
        # The refusal names the set the owner then reviews.
        assert caught.value.critical_set == "storj-identity@2026-11-01T00:00:00Z"

    def test_non_critical_volume_is_unaffected(self):
        container = _container([_volume_mount("honeygain-data", "/data")])
        client = MagicMock()
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "_get_client", return_value=client),
        ):
            result = orchestrator.remove_service("honeygain", delete_volumes=True)

        assert result["deleted_volumes"] == ["honeygain-data"]

    def test_unknown_service_fails_closed(self):
        """A catalog-less build must not silently permit an irreversible delete."""
        container = _container([_volume_mount("mystery-data", "/data")])
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            pytest.raises(orchestrator.CriticalVolumeError) as exc,
        ):
            orchestrator.remove_service("not-in-catalog", delete_volumes=True)

        assert "not in the catalog" in exc.value.blocked[0]["holds"]

    def test_bind_mounts_are_never_deleted(self):
        container = _container([{"Type": "bind", "Source": "/mnt/user/data", "Destination": "/app/config"}])
        client = MagicMock()
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "_get_client", return_value=client),
        ):
            result = orchestrator.remove_service("storj", delete_volumes=True)

        # A bind mount is the host's data; Docker will not delete it and neither
        # do we, so there is nothing to guard and nothing to remove.
        assert result["deleted_volumes"] == []
        container.remove.assert_called_once()

    def test_removal_without_delete_volumes_is_never_blocked(self):
        container = _container([_volume_mount("storj-identity", "/app/identity")])
        with patch.object(orchestrator, "_find_container", return_value=container):
            result = orchestrator.remove_service("storj", delete_volumes=False)

        assert container.method_calls[:2] == [call.stop(timeout=300), call.remove()]
        assert result["deleted_volumes"] == []

    def test_failed_stop_leaves_the_container_in_place(self):
        container = _container([_volume_mount("storj-identity", "/app/identity")])
        container.stop.side_effect = orchestrator.APIError("stop failed")
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            pytest.raises(orchestrator.APIError, match="stop failed"),
        ):
            orchestrator.remove_service("storj")

        container.remove.assert_not_called()

    def test_failed_removal_leaves_a_fenced_container_held(self):
        container = _container([])
        container.remove.side_effect = orchestrator.APIError("remove failed")
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "_mark_stopped") as mark,
            pytest.raises(orchestrator.APIError, match="remove failed"),
        ):
            orchestrator.remove_service("mysterium")
        mark.assert_called_once_with(container.name, True, strict=True)

    def test_the_fence_guard_cannot_start_the_container_during_removal(self):
        container = _container([])
        lock = Lock()
        held_during = []
        container.stop.side_effect = lambda **kwargs: held_during.append(lock.locked())
        container.remove.side_effect = lambda: held_during.append(lock.locked())
        with (
            patch.object(orchestrator, "_find_container", return_value=container),
            patch.object(orchestrator, "GATED_DEPLOY_LOCK", lock),
            patch.object(orchestrator, "_mark_stopped"),
        ):
            orchestrator.remove_service("mysterium")

        assert held_during == [True, True]


class TestCatalogRobustness:
    def test_malformed_entries_are_skipped_not_crashed_on(self):
        """A hand-edited YAML must not take the worker down."""
        bad = {
            "slug": "bad-svc",
            "docker": {"critical_volumes": ["not-a-mapping", {"holds": "no target"}, {"target": "/keep"}]},
        }
        with patch.object(catalog, "get_service", return_value=bad):
            assert catalog.critical_volume_targets("bad-svc") == {"/keep": "Irreplaceable service state."}


class TestWorkerEndpoint:
    """The refusal must reach the caller as a 409 carrying the reason."""

    @pytest.fixture
    def client(self):
        """Disable the heartbeat lifespan, then put it back.

        worker_api.app is module-level and shared across the whole session, so
        replacing its lifespan permanently would leak into every later test that
        builds a client from it.
        """
        from contextlib import asynccontextmanager

        from fastapi.testclient import TestClient

        from app import worker_api

        @asynccontextmanager
        async def _noop(app):
            yield

        original = worker_api.app.router.lifespan_context
        worker_api.app.router.lifespan_context = _noop
        try:
            yield TestClient(worker_api.app, raise_server_exceptions=False), worker_api
        finally:
            worker_api.app.router.lifespan_context = original

    def test_blocked_delete_returns_409_with_the_reason(self, client):
        client, worker_api = client
        blocked = [{"volume": "storj-identity", "target": "/app/identity", "holds": "Node identity."}]
        err = orchestrator.CriticalVolumeError("storj", blocked)

        with patch("app.worker_api.orchestrator.remove_service", side_effect=err):
            resp = client.delete(
                "/api/containers/storj?delete_volumes=true",
                headers={"Authorization": f"Bearer {worker_api.API_KEY}"},
            )

        assert resp.status_code == 409
        detail = resp.json()["detail"]
        assert detail["error"] == "critical_volume"
        assert detail["blocked"] == blocked
        assert "allow_delete_critical" in detail["hint"]

    def test_override_is_forwarded_to_the_orchestrator(self, client):
        from app import step_up

        client, worker_api = client
        removal = {"container": "cashpilot-storj", "deleted_volumes": [], "failed_volumes": []}
        # The override carries the owner's approval, checked with this worker's own key.
        approval = step_up.sign("own-key", step_up.ACTION_DELETE_CRITICAL, step_up.delete_target("storj", "box-id"))

        with (
            patch.object(worker_api, "_worker_key", "own-key"),
            patch.object(worker_api, "CLIENT_ID", "box-id"),
            patch("app.worker_api.orchestrator.remove_service", return_value=removal) as mock,
            patch("app.worker_api.orchestrator.remove_extra_instances", return_value=[]),
        ):
            resp = client.delete(
                "/api/containers/storj?delete_volumes=true&allow_delete_critical=true",
                headers={"Authorization": "Bearer own-key", step_up.APPROVAL_HEADER: approval},
            )

        assert resp.status_code == 200
        mock.assert_called_once_with(
            "storj",
            delete_volumes=True,
            allow_delete_critical=True,
            only_if_restore_unfinished=False,
            # No set named: the approval reviewed none, so it deletes no critical volume.
            approved_critical="",
        )


class TestSafeWorkerDetail:
    """The UI must forward the reason without becoming a generic error relay."""

    def _resp(self, payload):
        r = MagicMock()
        r.json.return_value = payload
        return r

    def test_critical_volume_detail_is_forwarded_and_sanitised(self):
        from app.main import _safe_worker_detail

        detail = _safe_worker_detail(
            self._resp(
                {
                    "detail": {
                        "error": "critical_volume",
                        "message": "no",
                        "hint": "back up first",
                        "blocked": [{"volume": "v", "target": "/t", "holds": "h", "secret": "leak"}],
                    }
                }
            )
        )
        assert detail["blocked"] == [{"volume": "v", "target": "/t", "holds": "h"}]
        assert "secret" not in detail["blocked"][0]

    def test_other_worker_errors_stay_generic(self):
        from app.main import _safe_worker_detail

        assert _safe_worker_detail(self._resp({"detail": {"error": "something_else", "blocked": []}})) is None
        assert _safe_worker_detail(self._resp({"detail": "plain string"})) is None
        assert _safe_worker_detail(self._resp({})) is None

    def test_a_workers_tick_refusal_reaches_the_caller_with_its_needs_only(self):
        """It was dropped for the generic text, so the form could not show which tick the worker wants."""
        import asyncio

        import httpx
        from fastapi import HTTPException

        from app import main

        body = {
            "detail": {
                "error": "acknowledge_reduced_isolation",
                "needs": ["net_admin", "account_risk", "Bad Key", "x" * 40, 7, {"k": "v"}],
                "message": "Tick what it lowers.",
                "extra": "not forwarded",
            }
        }
        resp = MagicMock()
        resp.status_code = 409
        resp.text = "raw"
        resp.json.return_value = body

        class _Client:
            async def __aenter__(self):
                return self

            async def __aexit__(self, *a):
                return False

            async def post(self, *a, **k):
                return resp

        async def run():
            with (
                patch.object(main, "_get_verified_worker_url", AsyncMock(return_value=("http://w", {}))),
                patch.object(main.database, "get_worker", AsyncMock(return_value={"id": 1, "url": "http://w"})),
                patch.object(httpx, "AsyncClient", lambda **kw: _Client()),
                pytest.raises(HTTPException) as err,
            ):
                await main._proxy_to_worker(1, "POST", "/api/proxied/deploy", json={})
            return err.value

        err = asyncio.run(run())
        assert err.status_code == 409
        assert err.detail == {
            "error": "acknowledge_reduced_isolation",
            "needs": ["net_admin", "account_risk"],
            "message": "Tick what it lowers.",
        }
        for needs in ([], ["Bad Key", 7], "net_admin", None):
            junk = {"detail": {"error": "acknowledge_reduced_isolation", "needs": needs, "message": "m"}}
            assert main._safe_worker_detail(self._resp(junk)) is None, needs

    def test_a_short_proxy_login_does_not_mask_the_tick_keys(self):
        """A login "admin" turned the needs "net_admin" into "net_***", a key the form does not know."""
        from app.main import _mask

        detail = {
            "error": "acknowledge_reduced_isolation",
            "needs": ["net_admin"],
            "message": "user admin: tick net_admin",
        }
        assert _mask(detail, ["admin"]) == {
            "error": "acknowledge_reduced_isolation",
            "needs": ["net_admin"],
            "message": "user ***: tick net_***",
        }
        whole = {"error": "acknowledge_reduced_isolation", "needs": ["net_admin", "s3cret_key"], "message": "m"}
        assert _mask(whole, ["s3cret_key"])["needs"] == ["net_admin", "***"]

    def test_non_json_body_is_not_forwarded(self):
        from app.main import _safe_worker_detail

        r = MagicMock()
        r.json.side_effect = ValueError("not json")
        assert _safe_worker_detail(r) is None

    def test_malformed_blocked_list_is_not_forwarded(self):
        from app.main import _safe_worker_detail

        assert _safe_worker_detail(self._resp({"detail": {"error": "critical_volume", "blocked": "nope"}})) is None


class TestOverrideAuthorization:
    """Destroying irreplaceable state must not be easier than deploying."""

    def test_override_requires_owner_not_merely_writer(self):
        from fastapi import HTTPException

        from app import main

        calls = []

        def _writer_ok(request):
            calls.append("writer")

        def _owner_denied(request):
            calls.append("owner")
            raise HTTPException(status_code=403, detail="owner required")

        with (
            patch.object(main, "_require_writer", _writer_ok),
            patch.object(main, "_require_owner", _owner_denied),
            pytest.raises(HTTPException) as exc,
        ):
            import asyncio

            asyncio.run(
                main._svc_remove(
                    request=MagicMock(), slug="storj", worker_id=1, delete_volumes=True, allow_delete_critical=True
                )
            )

        assert exc.value.status_code == 403
        assert "owner" in calls

    def test_ordinary_removal_still_only_needs_writer(self):
        from app import main

        owner_checked = []

        async def _resolve(worker_id):
            return 1

        async def _proxy(worker_id, command, slug, params=None, headers=None):
            return {"status": "removed"}

        with (
            patch.object(main, "_require_writer", lambda r: None),
            patch.object(main, "_require_owner", lambda r: owner_checked.append(1)),
            patch.object(main, "_resolve_worker_id", _resolve),
            patch.object(main, "_proxy_worker_command", _proxy),
            patch.object(main.database, "remove_deployment", AsyncMock()),
            patch.object(main.database, "record_health_event", AsyncMock()),
        ):
            import asyncio

            asyncio.run(main._svc_remove(request=MagicMock(), slug="honeygain", worker_id=1, delete_volumes=True))

        assert owner_checked == [], "a normal delete must not suddenly require owner"


class TestSafeWorkerDetailRobustness:
    def test_a_non_string_error_does_not_crash_the_sanitiser(self):
        """A hostile/garbled worker body must degrade to generic, not 500."""
        from unittest.mock import MagicMock as MM

        from app.main import _safe_worker_detail

        r = MM()
        r.json.return_value = {"detail": {"error": ["a", "list"], "blocked": []}}
        assert _safe_worker_detail(r) is None

    def test_a_path_with_a_trailing_slash_still_matches_a_critical_target(self):
        from unittest.mock import patch as _p

        bad = {"slug": "s", "docker": {"critical_volumes": [{"target": "/app/identity/", "holds": "x"}]}}
        container = _container([_volume_mount("v", "/app/identity")])
        with (
            _p.object(catalog, "get_service", return_value=bad),
            _p.object(orchestrator, "_find_container", return_value=container),
            pytest.raises(orchestrator.CriticalVolumeError),
        ):
            orchestrator.remove_service("s", delete_volumes=True)


class TestWorkerErrorsAreNotLeakedToLogs:
    """Withholding a body from the caller is pointless if it lands in the log."""

    def test_the_raw_worker_body_is_not_logged_at_warning(self, caplog):
        import asyncio
        import contextlib
        from unittest.mock import AsyncMock, MagicMock, patch

        import httpx

        from app import main

        secret = "AKIA-PRETEND-CREDENTIAL-IN-ENV-ECHO"
        resp = MagicMock()
        resp.status_code = 500
        resp.text = f"deploy failed: env WALLET={secret} path=/mnt/user/appdata"
        resp.json.side_effect = ValueError("not json")

        class _Client:
            async def __aenter__(self):
                return self

            async def __aexit__(self, *a):
                return False

            async def post(self, *a, **k):
                return resp

        async def run():
            with (
                patch.object(main, "_get_verified_worker_url", AsyncMock(return_value=("http://w", {}))),
                patch.object(main.database, "get_worker", AsyncMock(return_value={"id": 1, "url": "http://w"})),
                patch.object(httpx, "AsyncClient", lambda **kw: _Client()),
                caplog.at_level("WARNING"),
                contextlib.suppress(Exception),
            ):
                await main._proxy_to_worker(1, "POST", "/api/containers/x/deploy", json={})

        asyncio.run(run())
        assert secret not in caplog.text, "a worker error body must not reach the warning log"
