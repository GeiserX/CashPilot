"""Earner credentials go into a file by default on a new install (app/secret_env.py).

The rule is the LAN fence's: a worker with no earner that keeps a credential in
Docker's config is new and takes ``file``; an upgraded worker with such earners
keeps ``env`` until the owner switches it from Settings. CASHPILOT_EARNER_SECRETS
always wins.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402

from app import orchestrator, secret_env, worker_api  # noqa: E402
from app.constants import LABEL_SERVICE  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent

HONEYGAIN = {
    "slug": "honeygain",
    "docker": {"env": [{"key": "HONEYGAIN_EMAIL"}, {"key": "HONEYGAIN_PASSWORD", "secret": True}]},
}
SERVICES = {"honeygain": HONEYGAIN}


def service_of(slug):
    return SERVICES.get(slug)


def _earner(slug="honeygain", env=("HONEYGAIN_EMAIL=me@example.com", "HONEYGAIN_PASSWORD=hunter2"), status="running"):
    labels = {LABEL_SERVICE: slug, orchestrator.LABEL_MANAGED: "true"}
    return SimpleNamespace(
        name=f"cashpilot-{slug}",
        status=status,
        labels=labels,
        attrs={"Config": {"Labels": labels, "Env": list(env), "Entrypoint": ["/app/honeygain"]}},
    )


def _shimmed(slug="honeygain"):
    """An earner already started from a file: no secret in its config."""
    labels = {LABEL_SERVICE: slug, orchestrator.LABEL_MANAGED: "true", secret_env.LABEL_KEYS: "HONEYGAIN_PASSWORD"}
    return SimpleNamespace(
        name=f"cashpilot-{slug}",
        status="running",
        labels=labels,
        attrs={
            "Config": {
                "Labels": labels,
                "Env": ["HONEYGAIN_EMAIL=me@example.com"],
                "Entrypoint": [secret_env.SHIM_PATH],
            }
        },
    )


@pytest.fixture(autouse=True)
def worker(monkeypatch, tmp_path):
    """A worker image with the shim, no CASHPILOT_EARNER_SECRETS, nothing chosen yet."""
    shim = tmp_path / "cashpilot-env"
    shim.write_bytes(b"\x7fELF shim")
    monkeypatch.setattr(secret_env, "SHIM_BINARY", shim)
    monkeypatch.delenv(secret_env.MODE_ENV, raising=False)
    monkeypatch.setattr(orchestrator, "get_service", service_of)
    return tmp_path


def _plan():
    return secret_env.plan(
        "honeygain",
        HONEYGAIN,
        {"HONEYGAIN_EMAIL": "me@example.com", "HONEYGAIN_PASSWORD": "hunter2"},
        None,
        None,
        {"Entrypoint": ["/app/honeygain"], "Cmd": []},
    )


def _restart():
    """A new worker process: only what is on disk is left."""
    secret_env._resolved = None


class TestANewInstall:
    def test_takes_the_file_and_the_password_leaves_dockers_config(self):
        assert secret_env.resolve([], service_of) == "file"
        p = _plan()
        assert p is not None, "a new install must keep the password out of the container's config"
        assert "hunter2" not in json.dumps(p.env)

    def test_keeps_the_file_once_it_has_earners(self):
        secret_env.resolve([], service_of)
        assert secret_env.FILE_MARKER.is_file()
        _restart()
        # Its first earner, say one created before this choice by an older image.
        assert secret_env.resolve([_earner()], service_of) == "file"

    def test_an_install_whose_earners_are_all_in_files_counts_as_new(self):
        assert secret_env.resolve([_shimmed()], service_of) == "file"

    def test_a_deploy_on_a_new_worker_decides_file_itself(self):
        client = MagicMock()
        client.containers.list.return_value = []
        assert orchestrator.resolve_earner_secrets(client) == "file"
        assert secret_env.mode() == "file"

    def test_the_heartbeat_says_the_worker_chose(self):
        secret_env.resolve([], service_of)
        assert (secret_env.mode(), secret_env.source()) == ("file", "default")


class TestAnUpgradedInstall:
    def test_keeps_env_and_writes_nothing(self):
        assert secret_env.resolve([_earner()], service_of) == "env"
        assert not secret_env.FILE_MARKER.exists()
        assert _plan() is None
        assert secret_env.source() == "default", "the offer is shown only when the worker chose"

    def test_a_stopped_earner_still_counts(self):
        assert secret_env.resolve([_earner(status="exited")], service_of) == "env"

    def test_a_service_that_opted_out_does_not_count(self, monkeypatch):
        monkeypatch.setitem(
            SERVICES, "optout", {**HONEYGAIN, "docker": {**HONEYGAIN["docker"], "secrets_in_file": False}}
        )
        assert secret_env.resolve([_earner("optout")], service_of) == "file"

    def test_an_optional_secret_left_blank_does_not_count(self):
        """Every catalog variable reaches Docker, a blank one as ``KEY=``: no credential, and plan() moves nothing."""
        blank = _earner(env=("HONEYGAIN_EMAIL=me@example.com", "HONEYGAIN_PASSWORD="))
        assert not secret_env.in_config(blank.attrs, service_of)
        assert secret_env.resolve([blank], service_of) == "file"

    def test_a_custom_service_does_not_count(self):
        assert secret_env.resolve([_earner("my-own", env=("PASSWORD=x",))], service_of) == "file"

    def test_the_ui_offers_the_switch(self):
        from app import database, deps
        from app.main import app as ui_app
        from app.routers import credential_storage  # noqa: F401 - the route under test

        info = {"earner_secrets": "env", "earner_secrets_source": "default", "features": ["earner_secrets_switch"]}
        workers = [{"id": 7, "name": "box", "status": "online", "system_info": json.dumps(info), "containers": "[]"}]

        async def list_workers():
            return workers

        async def _noop(_app):
            yield

        from contextlib import asynccontextmanager

        ui_app.router.lifespan_context = asynccontextmanager(_noop)
        with (
            patch.object(deps, "_require_owner", lambda r: {"id": 1, "role": "owner"}),
            patch.object(database, "list_workers", list_workers),
        ):
            rows = TestClient(ui_app).get("/api/settings/earner-secrets").json()
        assert (rows[0]["source"], rows[0]["can_switch"]) == ("default", True)


class TestTheSettingWins:
    def test_env_on_a_new_install(self, monkeypatch):
        monkeypatch.setenv(secret_env.MODE_ENV, "env")
        assert secret_env.resolve([], service_of) == "env"
        assert not secret_env.FILE_MARKER.exists()
        assert _plan() is None
        assert secret_env.source() == "setting"

    def test_env_over_a_recorded_switch(self, monkeypatch):
        secret_env.switch_to_file()
        monkeypatch.setenv(secret_env.MODE_ENV, "env")
        assert secret_env.mode() == "env"

    def test_env_undoes_the_switch_for_good(self, monkeypatch):
        """As the fence's ``off``: removing the setting later must not bring file mode back."""
        secret_env.switch_to_file()
        monkeypatch.setenv(secret_env.MODE_ENV, "env")
        assert secret_env.resolve([_earner()], service_of) == "env"
        assert not secret_env.FILE_MARKER.exists()
        monkeypatch.delenv(secret_env.MODE_ENV)
        _restart()
        assert secret_env.resolve([_earner()], service_of) == "env"

    def test_env_undoes_it_at_the_deploys_own_check_too(self, monkeypatch):
        secret_env.switch_to_file()
        monkeypatch.setenv(secret_env.MODE_ENV, "env")
        orchestrator.resolve_earner_secrets(MagicMock())
        assert not secret_env.FILE_MARKER.exists()

    def test_file_on_an_upgraded_install(self, monkeypatch):
        monkeypatch.setenv(secret_env.MODE_ENV, "file")
        assert secret_env.resolve([_earner()], service_of) == "file"
        assert _plan() is not None

    def test_the_switch_is_refused_while_the_setting_says_env(self, monkeypatch):
        monkeypatch.setenv(secret_env.MODE_ENV, "env")
        with pytest.raises(secret_env.SwitchRefused, match="CASHPILOT_EARNER_SECRETS=env"):
            secret_env.switch_to_file()
        assert not secret_env.FILE_MARKER.exists()


def _post(body, client):
    worker_api.app.router.lifespan_context = _noop_lifespan
    with (
        patch("app.worker_api._verify_api_key"),
        patch("app.orchestrator._get_client", return_value=client),
    ):
        return TestClient(worker_api.app, raise_server_exceptions=False).post("/api/earner-secrets", json=body)


from contextlib import asynccontextmanager  # noqa: E402


@asynccontextmanager
async def _noop_lifespan(_app):
    yield


class TestTheOneClickSwitch:
    def _client(self, *containers):
        client = MagicMock()
        client.containers.list.return_value = list(containers)
        return client

    def test_it_persists_across_a_restart_and_lists_what_to_redeploy(self):
        running, stopped = _earner(), _earner("iproyal", env=("IPROYAL_PASSWORD=x",), status="exited")
        SERVICES["iproyal"] = {"slug": "iproyal", "docker": {"env": [{"key": "IPROYAL_PASSWORD", "secret": True}]}}
        try:
            client = self._client(running, stopped)
            assert secret_env.resolve(client.containers.list(), service_of) == "env"
            resp = _post({"enable": True}, client)
            assert resp.status_code == 200, resp.text
            report = resp.json()
            assert report["mode"] == "file" and report["source"] == "default"
            assert report["in_config"] == ["honeygain"], "the dashboard redeploys each of these"
            assert report["in_config_stopped"] == ["iproyal"]
            assert secret_env.FILE_MARKER.is_file()
            _restart()
            assert secret_env.resolve(client.containers.list(), service_of) == "file"
            assert _plan() is not None, "the redeploy that follows keeps the password out of the config"
        finally:
            SERVICES.pop("iproyal", None)

    def test_a_service_with_a_stopped_copy_is_left_for_its_next_deploy(self):
        """A redeploy rebuilds and starts every copy: the switch must not start the one the owner stopped."""
        first, second = _earner(), _earner(status="exited")
        second.name = "cashpilot-honeygain-2"
        report = _post({"enable": True}, self._client(first, second)).json()
        assert report["in_config"] == []
        assert report["in_config_stopped"] == ["honeygain"]

    def test_a_stopped_copy_already_in_a_file_still_holds_its_service_back(self):
        stopped = _shimmed()
        stopped.status, stopped.name = "exited", "cashpilot-honeygain-2"
        report = _post({"enable": True}, self._client(_earner(), stopped)).json()
        assert report["in_config"] == [] and report["in_config_stopped"] == ["honeygain"]

    def test_a_docker_error_after_the_record_is_not_blamed_on_the_data_folder(self):
        """requests' errors are OSErrors: they must not read as "Make /data writable"."""
        import requests

        client = MagicMock()
        client.containers.list.side_effect = requests.exceptions.ConnectionError("proxy gone")
        resp = _post({"enable": True}, client)
        assert resp.status_code == 503, resp.text
        assert "writable" not in resp.json()["detail"]
        assert secret_env.FILE_MARKER.is_file(), "the choice itself was recorded"

    def test_once_redeployed_nothing_is_left_to_redeploy(self):
        assert _post({"enable": True}, self._client(_earner())).json()["in_config"] == ["honeygain"]
        assert _post({"enable": True}, self._client(_shimmed())).json()["in_config"] == []

    def test_it_needs_the_explicit_body(self):
        resp = _post({}, self._client(_earner()))
        assert resp.status_code == 400
        assert not secret_env.FILE_MARKER.exists()

    def test_a_worker_image_without_the_shim_is_refused(self, monkeypatch, tmp_path):
        monkeypatch.setattr(secret_env, "SHIM_BINARY", tmp_path / "missing")
        resp = _post({"enable": True}, self._client(_earner()))
        assert resp.status_code == 409 and "Update the worker" in resp.json()["detail"]
        assert not secret_env.FILE_MARKER.exists()

    def test_a_setting_of_env_is_refused_with_the_way_out(self, monkeypatch):
        monkeypatch.setenv(secret_env.MODE_ENV, "env")
        resp = _post({"enable": True}, self._client(_earner()))
        assert resp.status_code == 409 and "CASHPILOT_EARNER_SECRETS=env" in resp.json()["detail"]

    def test_a_data_folder_that_cannot_record_it_is_refused(self, monkeypatch, tmp_path):
        blocker = tmp_path / "not-a-dir"
        blocker.write_text("")
        monkeypatch.setattr(secret_env, "FILE_MARKER", blocker / ".earner_secrets_file")
        resp = _post({"enable": True}, self._client(_earner()))
        assert resp.status_code == 409 and "Make /data writable" in resp.json()["detail"]
        assert secret_env.mode() == "env"


# The Settings card and its one-click switch, run in node against the real app.js and en.json.
_HARNESS = r"""
const fs = require('fs');
const [appPath, i18nPath, enPath, input] = process.argv.slice(-4);
global.window = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } };
global.navigator = { languages: ['en'], language: 'en' };
const elements = {};
global.document = {
  readyState: 'complete', querySelectorAll: () => [], cookie: '',
  getElementById: id => (elements[id] = elements[id] || { innerHTML: '' }),
};
new Function(fs.readFileSync(i18nPath, 'utf8'))();
const src = fs.readFileSync(appPath, 'utf8');
const cut = (a, b) => {
  const from = src.indexOf(a); const to = src.indexOf(b, from);
  if (from < 0 || to <= from) { console.log(JSON.stringify({ error: `block moved: ${a}` })); process.exit(0); }
  return src.slice(from, to);
};
const card = cut("  // The fleet's totals: earners whose passwords", '  function toggleEarnerSteps(');
const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const spec = JSON.parse(input);
const calls = [];
const reports = spec.reports.slice();
const api = async (url, opts) => {
  calls.push([opts && opts.method || 'GET', url, opts && opts.body || null, !!(opts && opts.targetsConfirmed)]);
  if (url === '/api/settings/earner-secrets') return spec.rows;
  if (url.includes('/earner-secrets')) return reports.shift();
  if (spec.fail && url.includes(spec.fail)) throw new Error('refused');
  return {};
};
global.confirm = () => spec.confirm;
const fns = new Function('t', 'escapeHtml', 'api', 'settingsNote',
  `${card}\nreturn { earnerSecretsHtml, switchEarnerSecrets, rows: v => { _earnerRows = v; }, current: () => _earnerRows, state: () => _earnerSwitch };`)(
  window.t, escapeHtml, api, () => {});
(async () => {
  fns.rows(spec.rows);
  const before = fns.earnerSecretsHtml(spec.rows);
  if (spec.click) await fns.switchEarnerSecrets(spec.rows[0].worker_id);
  console.log(JSON.stringify({ before, calls, state: fns.state(), after: fns.earnerSecretsHtml(fns.current()) }));
})();
"""


def _ui(rows, *, click=False, confirm=True, reports=(), fail=None):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    spec = {"rows": rows, "click": click, "confirm": confirm, "reports": list(reports), "fail": fail}
    out = subprocess.run(
        [
            node,
            "-e",
            _HARNESS,
            str(ROOT / "app/static/js/app.js"),
            str(ROOT / "app/static/js/i18n.js"),
            str(ROOT / "app/i18n/en.json"),
            json.dumps(spec),
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def _row(**over):
    return {
        "worker_id": 3,
        "worker": "box-a",
        "kind": "docker",
        "mode": "env",
        "source": "default",
        "can_switch": True,
        "in_file": 0,
        "in_config": 2,
        **over,
    }


class TestTheSettingsCard:
    def test_an_upgraded_worker_gets_the_one_click_offer(self):
        html = _ui([_row()])["before"]
        assert 'data-action="switchEarnerSecrets"' in html
        assert "This box was upgraded" in html and "Switch to file mode" in html

    @pytest.mark.parametrize(
        "row",
        [
            _row(source="setting"),
            _row(can_switch=False),
            _row(kind="desktop"),
            _row(source=None, can_switch=False),
        ],
        ids=["the-setting-decides", "older-worker", "desktop", "too-old-to-say"],
    )
    def test_no_offer_where_one_click_cannot_do_it(self, row):
        html = _ui([row])["before"]
        assert "switchEarnerSecrets" not in html

    def test_the_switch_redeploys_each_earner_and_checks_again(self):
        first = {"mode": "file", "in_config": ["honeygain", "iproyal"], "in_config_stopped": ["storj"]}
        after = {"mode": "file", "in_config": [], "in_config_stopped": ["storj"]}
        result = _ui([_row()], click=True, reports=[first, after])
        assert [c[:2] for c in result["calls"] if c[0] == "POST"] == [
            ["POST", "/api/workers/3/earner-secrets"],
            ["POST", "/api/deploy/honeygain?worker_id=3"],
            ["POST", "/api/deploy/iproyal?worker_id=3"],
            ["POST", "/api/workers/3/earner-secrets"],
        ]
        assert all(c[2] == {"replace_existing": True} for c in result["calls"][1:3])
        assert all(c[3] for c in result["calls"][1:3]), "one confirmation for the switch, not one per earner"
        done = result["state"]["3"]["done"]
        assert "honeygain, iproyal" in done and "storj" in done

    def test_the_card_does_not_go_back_to_the_last_heartbeat_after_the_switch(self):
        """The rows still say env until the worker's next heartbeat: the card shows the worker's own answer."""
        first = {"mode": "file", "in_config": ["honeygain"]}
        after = {"mode": "file", "in_config": []}
        html = _ui([_row()], click=True, reports=[first, after])["after"]
        assert "switchEarnerSecrets" not in html and "Container settings" not in html
        assert "File mode is on" in html and "not reported" in html

    def test_an_earner_still_in_the_config_after_its_redeploy_is_named(self):
        first = {"mode": "file", "in_config": ["honeygain"]}
        result = _ui([_row()], click=True, reports=[first, first])
        assert "honeygain still keeps its password" in result["state"]["3"]["error"]

    def test_one_failed_redeploy_does_not_stop_the_others(self):
        first = {"mode": "file", "in_config": ["honeygain", "iproyal"]}
        result = _ui([_row()], click=True, reports=[first, {"in_config": []}], fail="/api/deploy/honeygain")
        assert ["POST", "/api/deploy/iproyal?worker_id=3"] in [c[:2] for c in result["calls"]]
        assert "honeygain: refused" in result["state"]["3"]["error"]

    def test_nothing_happens_without_the_confirmation(self):
        result = _ui([_row()], click=True, confirm=False)
        assert [c for c in result["calls"] if c[0] == "POST"] == []


class TestTheUiCountsWhatTheWorkerMoves:
    """Settings counts an earner as "in Docker's config" only when the worker would move it.

    ProxyRack's only secret, API_KEY, is optional. Deployed without one, the
    worker has nothing to move (secret_env.in_config), so a UI count of 1 kept
    "Redeploy them now" up for good: the click redeployed nothing and the next
    heartbeat brought it back.
    """

    PROXYRACK = {
        "slug": "proxyrack",
        "docker": {"env": [{"key": "UUID"}, {"key": "API_KEY", "secret": True, "required": False}]},
    }

    def _container(self, *env):
        labels = {LABEL_SERVICE: "proxyrack", orchestrator.LABEL_MANAGED: "true"}
        return SimpleNamespace(name="cashpilot-proxyrack", attrs={"Config": {"Labels": labels, "Env": list(env)}})

    @pytest.mark.parametrize(
        ("env", "expected"),
        [(("UUID=ab",), False), (("UUID=ab", "API_KEY="), False), (("UUID=ab", "API_KEY=k"), True)],
        ids=["no-key", "blank-key", "key-set"],
    )
    def test_the_worker_says_per_container(self, env, expected):
        with patch.object(orchestrator, "get_service", {"proxyrack": self.PROXYRACK}.get):
            shape = orchestrator._shape(self._container(*env))
        assert shape["secrets_in_config"] is expected

    def _rows(self, containers):
        from contextlib import asynccontextmanager

        from app import database, deps
        from app.main import app as ui_app
        from app.routers import credential_storage  # noqa: F401 - the route under test

        info = {"earner_secrets": "file", "earner_secrets_source": "setting", "features": ["earner_secrets_switch"]}
        workers = [
            {
                "id": 7,
                "name": "box",
                "status": "online",
                "system_info": json.dumps(info),
                "containers": json.dumps(containers),
            }
        ]

        async def list_workers():
            return workers

        async def _noop(_app):
            yield

        ui_app.router.lifespan_context = asynccontextmanager(_noop)
        with (
            patch.object(deps, "_require_owner", lambda r: {"id": 1, "role": "owner"}),
            patch.object(database, "list_workers", list_workers),
        ):
            return TestClient(ui_app).get("/api/settings/earner-secrets").json()

    @staticmethod
    def _entry(slug, env_keys, **flags):
        shape = {"env_keys": list(env_keys), "secrets_file": False, **flags}
        return {"slug": slug, "name": f"cashpilot-{slug}", "shape": shape}

    def test_an_earner_without_its_optional_secret_is_not_counted(self):
        rows = self._rows([self._entry("proxyrack", ["UUID", "API_KEY"], secrets_in_config=False)])
        assert (rows[0]["in_file"], rows[0]["in_config"]) == (0, 0)

    def test_an_earner_the_worker_would_move_is_counted(self):
        rows = self._rows([self._entry("proxyrack", ["UUID", "API_KEY"], secrets_in_config=True)])
        assert rows[0]["in_config"] == 1

    def test_an_older_worker_counts_only_a_secret_it_was_given(self):
        """No flag in its shape: a container without the secret's variable at all is not counted."""
        rows = self._rows(
            [
                self._entry("proxyrack", ["UUID", "DEVICE_NAME"]),
                self._entry("honeygain", ["HONEYGAIN_EMAIL", "HONEYGAIN_PASSWORD"]),
            ]
        )
        assert rows[0]["in_config"] == 1
