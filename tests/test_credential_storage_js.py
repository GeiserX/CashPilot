"""The Settings cards for the encryption key and the earner credentials say the right thing.

encryptionKeyStatusHtml, earnerSecretsHtml and the overview that fills the
"Needs your attention" block run in node against the real app.js, with the
real i18n.js and en.json, so a message that lost an argument or a select that
lost a branch shows here.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

_HARNESS = r"""
const fs = require('fs');
const [appPath, i18nPath, enPath, fnName, input] = process.argv.slice(-5);
global.window = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } };
global.navigator = { languages: ['en'], language: 'en' };
global.document = { readyState: 'complete', querySelectorAll: () => [], cookie: '' };
new Function(fs.readFileSync(i18nPath, 'utf8'))();
const src = fs.readFileSync(appPath, 'utf8');
const from = src.indexOf(`  function ${fnName}(`);
const to = src.indexOf('\n  }\n', from) + 4;
if (from < 0 || to <= from) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }
const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const fn = new Function('t', 'escapeHtml', `${src.slice(from, to)}; return ${fnName};`)(window.t, escapeHtml);
const html = fn(JSON.parse(input));
console.log(JSON.stringify([...html.matchAll(/<p[^>]*>(.*?)<\/p>/g)].map(m => m[1])));
"""


def _lines(fn: str, value) -> list[str]:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [
            node,
            "-e",
            _HARNESS,
            str(ROOT / "app/static/js/app.js"),
            str(ROOT / "app/static/js/i18n.js"),
            str(ROOT / "app/i18n/en.json"),
            fn,
            json.dumps(value),
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert not isinstance(result, dict), result
    return result


def _key(**status) -> list[str]:
    base = {
        "source": "data",
        "file": None,
        "data_file": "/data/.fernet_key",
        "data_copy": "same",
        "env_same": False,
        "outside": False,
        "removable": False,
    }
    return _lines("encryptionKeyStatusHtml", {**base, **status})


class TestTheKeyCard:
    def test_a_default_install_is_told_its_key_sits_with_the_data(self):
        lines = _key()
        assert len(lines) == 1
        assert "in the data folder (/data/.fernet_key)" in lines[0]
        assert "can decrypt every stored credential" in lines[0]

    def test_the_same_key_in_the_variable_offers_the_way_out(self):
        lines = _key(env_same=True, removable=True)
        assert any("CASHPILOT_ENCRYPTION_KEY holds the same key" in line for line in lines)

    def test_a_key_file_with_a_copy_left_asks_to_delete_the_copy(self):
        lines = _key(source="file", file="/run/secrets/k", removable=True)
        assert "comes from /run/secrets/k, outside the data folder" in lines[0]
        assert "still in the data folder (/data/.fernet_key)" in lines[1]
        assert not any(line.startswith("Done") for line in lines)

    def test_a_key_file_inside_the_data_folder_is_said_to_be_there(self):
        lines = _key(source="file", file="/data/key", file_inside=True)
        assert "in the data folder (/data/key)" in lines[0]
        assert not any("outside the data folder" in line or "still in the data folder" in line for line in lines)

    def test_a_finished_move_says_done(self):
        lines = _key(source="file", file="/run/secrets/k", data_copy="none", outside=True)
        assert len(lines) == 2
        assert lines[1].startswith("Done: the data folder holds no copy of the key")

    def test_another_key_left_in_the_folder_is_named_and_kept(self):
        lines = _key(source="file", file="/run/secrets/k", data_copy="different")
        assert any("older key file (/data/.fernet_key) that is not the key in use" in line for line in lines)

    def test_a_path_is_escaped(self):
        lines = _key(source="file", file="/run/<b>")
        assert "/run/&lt;b&gt;" in lines[0]


# The earner card and the overview, cut out of app.js by their comment markers.
_BLOCK_HARNESS = r"""
const fs = require('fs');
const [appPath, i18nPath, enPath, call, input] = process.argv.slice(-5);
global.window = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } };
global.navigator = { languages: ['en'], language: 'en' };
global.document = { readyState: 'complete', querySelectorAll: () => [], cookie: '' };
new Function(fs.readFileSync(i18nPath, 'utf8'))();
const src = fs.readFileSync(appPath, 'utf8');
const cut = (a, b) => {
  const from = src.indexOf(a); const to = src.indexOf(b, from);
  if (from < 0 || to <= from) { console.log(JSON.stringify({ error: `block moved: ${a}` })); process.exit(0); }
  return src.slice(from, to);
};
const earner = cut("  // The fleet's totals: earners whose passwords", '  let _earnerRows = [];');
const forecasts = cut('  const CREDENTIAL_STATUS = {', '  // The status chip of one credential');
const anchor = cut('  function disabledAccountAnchor(', '  function pollControlKey(');
const overview = cut('  // "a", "a and b", "a, b and c"', '  // The attention rows as HTML.');
const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const fns = new Function('t', 'escapeHtml',
  `let _collectorNames = {}; ${earner}\n${forecasts}\n${anchor}\n${overview}\nreturn { earnerSecretsHtml, settingsOverview };`)(window.t, escapeHtml);
console.log(JSON.stringify({ out: fns[call](JSON.parse(input)) }));
"""


def _run(call: str, value):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [
            node,
            "-e",
            _BLOCK_HARNESS,
            str(ROOT / "app/static/js/app.js"),
            str(ROOT / "app/static/js/i18n.js"),
            str(ROOT / "app/i18n/en.json"),
            call,
            json.dumps(value),
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result["out"]


def _text(html: str) -> str:
    """The words of the HTML, one space between tags."""
    import re

    return " ".join(re.sub(r"<[^>]+>", " ", html).split())


def _box(**row):
    return {"worker_id": 1, "worker": "box-a", "kind": "docker", "mode": "env", "in_file": 0, "in_config": 0, **row}


class TestTheEarnerCredentialsCard:
    def test_no_worker(self):
        assert _text(_run("earnerSecretsHtml", [])) == "No workers yet."

    @pytest.mark.parametrize(
        ("row", "mode", "todo"),
        [
            (_box(mode="file", in_file=3, in_config=0), "A file", "Nothing to do"),
            (_box(mode="file", in_file=2, in_config=1), "A file", "Redeploy 1 earner"),
            (_box(mode="env", in_config=4), "Container settings", "Turn on file mode"),
            (_box(mode="unavailable", in_config=4), "Cannot use a file", "Use the standard worker image"),
            (_box(mode=None), "Too old to say", "Update the worker first"),
            (_box(kind="android", mode=None, in_file=None, in_config=None), "No containers", "Nothing to do: a phone"),
            (
                _box(kind="desktop", mode=None, in_file=None, in_config=None),
                "Too old to say",
                "Update CashPilot Club Desktop",
            ),
            (_box(kind="desktop", mode="file", in_file=None, in_config=None), "A file", "File mode is on"),
        ],
    )
    def test_each_box_says_its_mode_and_what_to_do(self, row, mode, todo):
        text = _text(_run("earnerSecretsHtml", [row]))
        assert mode in text and todo in text

    def test_the_meter_counts_earners_not_boxes(self):
        rows = [
            _box(worker_id=1, mode="file", in_file=5, in_config=3),
            _box(worker_id=2, worker="box-b", in_config=4),
            _box(worker_id=3, worker="phone", kind="android", mode=None, in_file=None, in_config=None),
            _box(worker_id=4, worker="box-c", in_file=None, in_config=None),
        ]
        text = _text(_run("earnerSecretsHtml", rows))
        assert "5 of 12 earners protected" in text
        assert "In a file: 5" in text and "In container settings: 7" in text
        assert "Not reported: 1 box" in text, "box-c only: a phone runs no containers, so it has nothing to report"
        assert "{" not in text

    @pytest.mark.parametrize(
        ("row", "todo"),
        [
            (
                _box(kind="desktop", mode="env", in_config=4),
                "Start CashPilot Club Desktop with the environment variable",
            ),
            (_box(kind="desktop", mode="unavailable", in_config=4), "Update CashPilot Club Desktop"),
            (_box(kind="desktop", mode="file", in_file=1, in_config=2), "Redeploy 2 earners in CashPilot Club Desktop"),
            (_box(kind="desktop", mode="file", in_file=3, in_config=0), "Nothing to do"),
        ],
    )
    def test_a_desktop_never_gets_docker_steps(self, row, todo):
        """A Desktop has no compose file and no worker image, whatever mode it reports."""
        html = _run("earnerSecretsHtml", [row])
        text = _text(html)
        assert todo in text
        assert "toggleEarnerSteps" not in html, "no Show steps: they are the Docker worker's steps"
        assert "#set-about" not in html, "a Desktop updates itself, not from About"
        assert "standard worker image" not in text and "Turn on file mode Show" not in text

    def test_a_box_without_counts_says_not_reported(self):
        text = _text(_run("earnerSecretsHtml", [_box(mode="file", in_file=None, in_config=None)]))
        assert text.count("not reported") == 2

    def test_a_name_is_escaped(self):
        html = _run("earnerSecretsHtml", [_box(worker="<b>x</b>")])
        assert "<b>x</b>" not in html and "&lt;b&gt;x&lt;/b&gt;" in html


_LOADED = {
    "collectors": {
        "meta": [
            {"slug": "alpha", "name": "Alpha", "fields": [{"key": "alpha_token", "required": True, "secret": True}]},
            {"slug": "beta", "name": "Beta", "fields": [{"key": "beta_email", "required": True}]},
        ],
        "config": {"_secrets": {"alpha_token": True}},
    },
    "health": [],
    "identities": [{"kind": "env", "status": "active"}],
    "key": {"source": "file", "outside": True, "removable": False},
    "earners": [_box(mode="file", in_file=2, in_config=0)],
    "env": [],
    "drafts": 0,
    "update": {"box": "box-a", "info": {"known": True, "latest": "3.1.0", "current_display": "v3.1.0"}},
    "alerts": {"collected": True, "last_run_age_seconds": 720},
}


class TestTheAttentionBlock:
    def test_a_tidy_install_needs_nothing_and_says_what_is_in_order(self):
        out = _run("settingsOverview", _LOADED)
        assert out["rows"] == [] and out["done"] and not out["failed"]
        assert "1 of 2 services set up" in out["fine"]
        assert "Last collection 12 min ago" in out["fine"]
        assert "Key outside the data folder" in out["fine"]
        assert "2 of 2 protected" in out["fine"]
        assert "box-a runs v3.1.0, the newest release" in out["fine"]
        assert out["status"]["set-earner-secrets"] == {"text": "2 of 2 protected", "tone": "ok"}

    def test_every_problem_gets_a_row_with_a_way_to_fix_it(self):
        state = {
            **_LOADED,
            "collectors": {**_LOADED["collectors"], "config": {"_secrets": {}, "beta_email": ""}},
            "health": [{"service": "alpha", "field": "token", "status": "expiring_soon", "age_hours": 5}],
            "key": {"source": "data", "outside": False, "removable": False},
            "earners": [
                _box(worker_id=1, in_config=3),
                _box(worker_id=2, worker="box-b", mode=None),
                _box(worker_id=3, worker="phone", kind="android", mode=None, in_file=None, in_config=None),
            ],
        }
        out = _run("settingsOverview", state)
        whats = [r["what"] for r in out["rows"]]
        assert "alpha login expires soon" in whats
        assert "Encryption key in the data folder" in whats
        assert "Earner passwords are in Docker" in whats
        assert "1 box is too old to report" in whats, "the phone is not a box that an update fixes"
        assert all(r["href"].startswith("#") and r["label"] for r in out["rows"])
        assert out["status"]["set-key"]["tone"] == "warn"
        assert out["status"]["set-earner-secrets"] == {"text": "0 of 3 protected", "tone": "warn"}

    def test_a_login_turned_down_field_by_field_is_one_row(self):
        rejected = {"service": "alpha", "status": "likely_expired", "age_hours": 1}
        state = {**_LOADED, "health": [{**rejected, "field": "email"}, {**rejected, "field": "password"}]}
        out = _run("settingsOverview", state)
        logins = [r for r in out["rows"] if r["what"] == "alpha login has likely expired"]
        assert len(logins) == 1
        assert logins[0]["where"] == "email and password"
        assert out["status"]["credential-health-card"]["tone"] == "fail"

    def test_a_collector_that_failed_its_last_run_gets_a_row(self):
        alerts = {
            "collected": True,
            "last_run_age_seconds": 600,
            "collection_stale": False,
            "alerts": [
                {"kind": "collector", "platform": "beta", "error": "HTTP 500"},
                {"kind": "collector", "platform": "alpha", "error": "401"},
                {"kind": "image_update", "platform": "beta", "error": ""},
            ],
        }
        health = [{"service": "alpha", "field": "token", "status": "likely_expired", "age_hours": 1}]
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts, "health": health})
        failed = [r for r in out["rows"] if r["what"] == "1 collector failed its last run"]
        assert len(failed) == 2
        assert "beta" in failed[0]["why"] and "alpha" in failed[1]["why"]
        assert not any("alpha login" in r["what"] for r in out["rows"]), "the failure is the row, as in the bell"
        updates = [r for r in out["rows"] if r["href"] == "/fleet#fleet-updates"]
        assert len(updates) == 1 and updates[0]["what"] == "App image updates"

    def test_the_tax_export_reminder_points_at_payouts_not_the_dashboard(self):
        tax = {
            "kind": "reminder",
            "category": "tax_export",
            "platform": "Income export",
            "error": "Export 2026 before the filing season.",
            "url": "/payouts#income-export-title",
        }
        out = _run("settingsOverview", {**_LOADED, "alerts": {"collected": True, "alerts": [tax]}})
        assert [(r["what"], r["why"], r["href"]) for r in out["rows"]] == [
            ("Income export", "Export 2026 before the filing season.", "/payouts#income-export-title")
        ], "the Dashboard does not show this reminder"
        assert out["rows"][0]["label"] == "Open the export"

    def test_an_image_update_on_its_own_is_not_a_collector_failure(self):
        alerts = {"collected": True, "alerts": [{"kind": "image_update", "platform": "beta", "error": "Build waiting"}]}
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts})
        assert [(r["what"], r["href"]) for r in out["rows"]] == [("App image updates", "/fleet#fleet-updates")]

    @pytest.mark.parametrize("status", ["expiring_soon", "likely_expired"])
    def test_an_observed_failure_is_never_hidden_by_a_forecast(self, status):
        alerts = {
            "collected": True,
            "last_run_age_seconds": 60,
            "collection_stale": False,
            "alerts": [{"kind": "collector", "platform": "alpha", "error": "401"}],
        }
        health = [{"service": "alpha", "field": "token", "status": status, "age_hours": 1}]
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts, "health": health})
        failed = [r for r in out["rows"] if r["what"] == "1 collector failed its last run"]
        assert len(failed) == 1 and failed[0]["tone"] == "fail" and failed[0]["open"] == "alpha"
        assert not any(r["what"].startswith("alpha login") for r in out["rows"])

    def test_a_stopped_collection_gets_a_row_and_no_fine_line(self):
        alerts = {"collected": True, "last_run_age_seconds": 4 * 3600, "collection_stale": True, "alerts": []}
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts})
        stale = [r for r in out["rows"] if r["what"] == "Collection has stopped"]
        assert len(stale) == 1 and stale[0]["run"] == "testCollectors"
        assert "Last collection 4 hours ago" in stale[0]["why"]
        assert not any(f.startswith("Last collection") for f in out["fine"])

    def test_an_observed_failure_wins_even_without_the_collector_card(self):
        alerts = {"collected": True, "alerts": [{"platform": "alpha", "error": "HTTP 401"}]}
        health = [{"service": "alpha", "field": "token", "status": "expiring_soon"}]
        out = _run("settingsOverview", {**_LOADED, "collectors": None, "alerts": alerts, "health": health})
        assert [r["what"] for r in out["rows"]] == ["1 collector failed its last run"]
        assert "alpha" in out["rows"][0]["why"] and out["rows"][0]["href"] == "/"

    def test_a_configured_collector_that_has_never_run_gets_an_attention_row(self):
        out = _run("settingsOverview", {**_LOADED, "alerts": {"collected": False, "alerts": []}})
        assert [r["what"] for r in out["rows"]] == ["Not collected yet"]
        assert out["rows"][0]["run"] == "testCollectors"

    def test_one_checked_box_is_no_claim_about_the_others(self):
        update = {**_LOADED["update"], "boxes": 2}
        out = _run("settingsOverview", {**_LOADED, "update": update})
        assert not any("newest release" in f for f in out["fine"])
        assert out["status"]["set-about"] == {"text": "box-a up to date. See About for each box", "tone": ""}

    def test_a_failed_or_pending_alert_read_is_never_all_clear(self):
        failed = _run("settingsOverview", {**_LOADED, "alerts": None})
        assert failed["done"] and failed["failed"]
        pending = _run("settingsOverview", {k: v for k, v in _LOADED.items() if k != "alerts"})
        assert not pending["done"]

    def test_a_failed_draft_read_clears_the_count_and_fails_the_check(self):
        failed = _run("settingsOverview", {**_LOADED, "drafts": None})
        assert failed["done"] and failed["failed"]
        assert "set-import" not in failed["status"]

    def test_a_whole_run_failure_is_its_own_row(self):
        # The server adds kind "collector" to an alert that has none, as /api/collector-alerts does.
        alerts = {
            "collected": True,
            "last_run_age_seconds": 60,
            "collection_stale": False,
            "alerts": [
                {"kind": "collector", "platform": "collection", "error": "Collection run failed"},
                {"kind": "collector", "platform": "no-such-card", "error": "HTTP 500"},
            ],
        }
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts})
        run = [r for r in out["rows"] if r["what"] == "The last collection run failed"]
        assert len(run) == 1 and run[0]["run"] == "testCollectors" and run[0]["href"] == "#set-collection"
        failing = [r for r in out["rows"] if r["what"] == "1 collector failed its last run"]
        assert len(failing) == 1 and "no-such-card" in failing[0]["why"] and failing[0]["href"] == "/"

    def test_a_provider_that_turned_the_account_off_gets_a_row(self):
        alerts = {
            "collected": True,
            "last_run_age_seconds": 60,
            "collection_stale": False,
            "alerts": [{"kind": "account_disabled", "platform": "beta", "error": "Beta disabled the account"}],
        }
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts})
        off = [r for r in out["rows"] if r["what"] == "1 provider account is turned off"]
        assert len(off) == 1 and off[0]["tone"] == "fail"
        assert "beta" in off[0]["why"] and off[0]["label"] == "Open the dashboard"
        assert off[0]["href"] == "/#account-disabled-beta"

    @pytest.mark.parametrize(
        "kind",
        [
            "account_disabled",
            "activity_lan",
            "container",
            "docker",
            "flatline",
            "image_update",
            "missing",
            "notice",
            "payout",
            "proxied",
            "stall",
            "worker",
        ],
    )
    def test_every_alert_the_bell_counts_is_a_row(self, kind):
        """The bell counts each alert, so Settings never says nothing to fix beside it."""
        alerts = {
            "collected": True,
            "last_run_age_seconds": 60,
            "collection_stale": False,
            "alerts": [{"kind": kind, "platform": "beta", "error": "sample"}],
        }
        out = _run("settingsOverview", {**_LOADED, "alerts": alerts})
        assert out["rows"], f"a {kind} alert left the attention block empty"

    @pytest.mark.parametrize(
        "box",
        [
            _box(kind="desktop", mode="env", in_file=None, in_config=None),
            _box(kind="desktop", mode=None, in_file=None, in_config=None),
            _box(mode="env", in_file=None, in_config=None),
            _box(mode="unavailable", in_file=None, in_config=None),
        ],
    )
    def test_a_box_without_counts_is_never_all_clear(self, box):
        """No count is no claim that the passwords are safe."""
        out = _run("settingsOverview", {**_LOADED, "earners": [box]})
        rows = [r for r in out["rows"] if r["what"] == "1 box may keep earner passwords in Docker"]
        assert len(rows) == 1 and rows[0]["href"] == "#set-earner-secrets" and "box-a" in rows[0]["why"]
        assert out["status"]["set-earner-secrets"] == {"text": "1 box not counted", "tone": "warn"}

    def test_an_old_docker_box_keeps_its_own_row_only(self):
        out = _run("settingsOverview", {**_LOADED, "earners": [_box(mode=None, in_file=None, in_config=None)]})
        whats = [r["what"] for r in out["rows"]]
        assert "1 box is too old to report" in whats
        assert "1 box may keep earner passwords in Docker" not in whats
        assert out["status"]["set-earner-secrets"]["text"] != "No earners to protect"

    def test_a_file_mode_box_without_counts_still_needs_attention(self):
        out = _run("settingsOverview", {**_LOADED, "earners": [_box(mode="file", in_file=None, in_config=None)]})
        assert [r["what"] for r in out["rows"]] == ["1 box may keep earner passwords in Docker"]
        assert "sends no earner count" in out["rows"][0]["why"]
        assert out["status"]["set-earner-secrets"] == {"text": "1 box not counted", "tone": "warn"}

    def test_a_collector_with_only_an_optional_value_counts_as_set_up(self):
        coll = {
            "meta": [
                *_LOADED["collectors"]["meta"],
                {"slug": "storj", "name": "Storj", "fields": [{"key": "storj_api_url", "required": False}]},
            ],
            "config": {**_LOADED["collectors"]["config"], "storj_api_url": "http://storj.example:14002"},
        }
        out = _run("settingsOverview", {**_LOADED, "collectors": coll})
        assert "2 of 3 services set up" in out["fine"]

    def test_the_health_line_counts_logins_not_fields(self):
        rejected = {"service": "alpha", "status": "likely_expired", "age_hours": 1}
        state = {**_LOADED, "health": [{**rejected, "field": "email"}, {**rejected, "field": "password"}]}
        out = _run("settingsOverview", state)
        assert out["status"]["credential-health-card"]["text"] == "1 likely expired"

    def test_an_older_key_file_is_named_only_when_there_is_one(self):
        none = _run("settingsOverview", {**_LOADED, "key": {"source": "file", "outside": False, "data_copy": "none"}})
        assert none["status"]["set-key"]["text"] != "An older key file is left"
        old = _run(
            "settingsOverview", {**_LOADED, "key": {"source": "file", "outside": False, "data_copy": "different"}}
        )
        assert old["status"]["set-key"]["text"] == "An older key file is left"

    def test_the_key_copy_row_says_it_opens_the_key_card(self):
        key = {"source": "file", "outside": False, "removable": True, "data_copy": "same"}
        out = _run("settingsOverview", {**_LOADED, "key": key})
        row = next(r for r in out["rows"] if r["what"] == "A copy of the key is in the data folder")
        assert row["label"] == "Open the key card" and row["href"] == "#set-key" and not row.get("run")

    def test_with_no_collector_set_up_it_says_so(self):
        state = {**_LOADED, "collectors": {**_LOADED["collectors"], "config": {"_secrets": {}}}}
        out = _run("settingsOverview", state)
        assert "No collector set up yet" in [r["what"] for r in out["rows"]]
        assert not any(f.startswith("Last collection") for f in out["fine"])

    def test_it_never_says_all_clear_before_every_check_answered(self):
        out = _run("settingsOverview", {k: v for k, v in _LOADED.items() if k != "earners"})
        assert out["rows"] == [] and not out["done"]

    def test_a_failed_check_is_said(self):
        out = _run("settingsOverview", {**_LOADED, "key": None})
        assert out["done"] and out["failed"]
