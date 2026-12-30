"""Regression tests for third-party image badges, password-handoff confirmation, and proxy-risk catalog flags."""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest
from jinja2 import Environment, FileSystemLoader

from app import catalog, proxies
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"


class TestThirdPartyImageCatalog:
    def test_official_images_do_not_require_third_party_confirmation(self):
        for slug in ("honeygain", "bitping", "earnapp", "mysterium", "iproyal", "urnetwork"):
            svc = catalog.get_service(slug)
            assert svc is not None, f"missing service {slug}"
            assert catalog.is_third_party_image(svc) is False, slug
            assert catalog.requires_third_party_secret_ack(svc) is False, slug

    def test_speedshare_is_flagged_as_third_party_and_requires_secret_ack(self):
        svc = catalog.get_service("speedshare")
        assert svc is not None
        assert svc["docker"]["official"] is False
        assert catalog.is_third_party_image(svc) is True
        assert catalog.requires_third_party_secret_ack(svc) is True

    def test_unofficial_image_without_secrets_does_not_require_secret_ack(self):
        svc = {
            "slug": "community-nodata",
            "docker": {
                "image": "someone/community-node:1.0",
                "official": False,
                "env": [{"key": "DEVICE_NAME", "secret": False}],
            },
        }
        assert catalog.is_third_party_image(svc) is True
        assert catalog.requires_third_party_secret_ack(svc) is False

    def test_unofficial_image_with_password_key_requires_secret_ack(self):
        svc = {
            "slug": "community-pw",
            "docker": {
                "image": "someone/community-node:1.0",
                "official": False,
                "env": [{"key": "ACCOUNT_PASSWORD", "secret": False}],
            },
        }
        assert catalog.is_third_party_image(svc) is True
        assert catalog.requires_third_party_secret_ack(svc) is True

    def test_validate_rejects_non_bool_docker_official(self):
        data = {
            "name": "Bad",
            "slug": "bad",
            "category": "bandwidth",
            "status": "active",
            "description": "test",
            "docker": {"image": "x/y:1", "official": "no"},
        }
        errors = catalog._validate(data, Path("bad.yml"))
        assert any("docker.official must be a boolean" in e for e in errors)

    def test_validate_rejects_non_https_proxy_flags(self):
        data = {
            "name": "Bad",
            "slug": "bad",
            "category": "bandwidth",
            "status": "active",
            "description": "test",
            "docker": {"image": "x/y:1"},
            "requirements": {
                "proxy_prohibited": {"source": "http://insecure.example/tos"},
                "proxy_risk": "yes",
            },
        }
        errors = catalog._validate(data, Path("bad.yml"))
        assert any("requirements.proxy_prohibited" in e for e in errors)
        assert any("requirements.proxy_risk" in e for e in errors)


class TestThirdPartyImageUI:
    _JS_HARNESS = r"""
    const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
    const cases = JSON.parse(process.argv[process.argv.length - 1]);
    const escapeHtml = (s) => String(s || '')
      .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
    const from = src.indexOf('  function isThirdPartyImage(svc) {');
    const to = src.indexOf("  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {", from);
    if (from < 0 || to <= from) {
      console.log(JSON.stringify({ error: 'helpers not found' }));
      process.exit(0);
    }
    const fn = new Function(
      'escapeHtml',
      `${src.slice(from, to)}; return { isThirdPartyImage, requiresThirdPartySecretAck, thirdPartyBadge, thirdPartySecretAckSection };`
    );
    const helpers = fn(escapeHtml);
    const out = {};
    for (const svc of cases) {
      out[svc.slug] = {
        isThirdParty: helpers.isThirdPartyImage(svc),
        needsAck: helpers.requiresThirdPartySecretAck(svc),
        badge: helpers.thirdPartyBadge(svc),
        ackHtml: helpers.thirdPartySecretAckSection(svc),
      };
    }
    console.log(JSON.stringify(out));
    """

    def test_app_js_helpers_render_badge_and_secret_ack(self):
        node = shutil.which("node")
        if not node:
            pytest.skip("node is not installed")
        cases = [
            {
                "slug": "official-secret",
                "docker": {"image": "honeygain/honeygain", "env": [{"key": "PW", "secret": True}]},
            },
            {
                "slug": "unofficial-secret",
                "docker": {
                    "image": "mrcolorrain/speedshare",
                    "official": False,
                    "env": [{"key": "CODE", "secret": True}],
                },
            },
            {
                "slug": "unofficial-public",
                "docker": {
                    "image": "someone/node:1",
                    "official": False,
                    "env": [{"key": "NAME", "secret": False}],
                },
            },
        ]
        proc = subprocess.run(
            [node, *NODE_T, "-e", self._JS_HARNESS, str(APP_JS), json.dumps(cases)],
            capture_output=True,
            text=True,
            check=True,
            timeout=30,
        )
        res = json.loads(proc.stdout)
        assert "error" not in res, res

        assert res["official-secret"]["isThirdParty"] is False
        assert res["official-secret"]["needsAck"] is False
        assert res["official-secret"]["badge"] == ""
        assert res["official-secret"]["ackHtml"] == ""

        assert res["unofficial-secret"]["isThirdParty"] is True
        assert res["unofficial-secret"]["needsAck"] is True
        assert "Third-party image" in res["unofficial-secret"]["badge"]
        assert "third-party-secret-ack" in res["unofficial-secret"]["ackHtml"]

        assert res["unofficial-public"]["isThirdParty"] is True
        assert res["unofficial-public"]["needsAck"] is False
        assert "Third-party image" in res["unofficial-public"]["badge"]
        assert res["unofficial-public"]["ackHtml"] == ""

    def test_redeploy_with_values_requires_ack_when_sending_secret(self):
        node = shutil.which("node")
        if not node:
            pytest.skip("node is not installed")
        harness = r"""
        const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
        const from = src.indexOf('  async function _deployToWorkers(');
        const to = src.indexOf('    const wallet = rescaleOnly ? undefined : _walletRequest(slug, workerIds, routeRoot);', from);
        if (from < 0 || to <= from) {
          console.log(JSON.stringify({ error: 'block not found' }));
          process.exit(0);
        }
        const body = src.slice(from, to) + '\n    return "PROCEED";\n  }\n  return _deployToWorkers;';
        const runCase = async ({ rescaleOnly, secretValue, ackChecked }) => {
          const toasts = [];
          const statusEl = { textContent: '' };
          const envInputs = [{
            dataset: { key: 'CODE' },
            type: 'password',
            value: secretValue,
            required: true,
            style: {},
            pattern: '',
          }];
          const ackBox = { checked: ackChecked };
          const document = {
            getElementById: () => statusEl,
            querySelectorAll: () => envInputs,
            querySelector: (sel) => (sel.includes('third-party-secret-ack') ? ackBox : null),
          };
          const fn = new Function(
            'document', '_routeChoice', '_routeAcks', 'toast',
            body
          )(document, () => 0, () => [], (msg) => toasts.push(msg));
          const result = await fn('speedshare', [1], { rescaleOnly, routeRoot: document });
          return { result: result || 'BLOCKED', toasts, status: statusEl.textContent };
        };
        (async () => {
          console.log(JSON.stringify({
            rescale_with_secret_unchecked: await runCase({ rescaleOnly: true, secretValue: 'my-secret', ackChecked: false }),
            rescale_with_secret_checked: await runCase({ rescaleOnly: true, secretValue: 'my-secret', ackChecked: true }),
            rescale_without_secret_unchecked: await runCase({ rescaleOnly: true, secretValue: '', ackChecked: false }),
          }));
        })();
        """
        proc = subprocess.run(
            [node, *NODE_T, "-e", harness, str(APP_JS)],
            capture_output=True,
            text=True,
            check=True,
            timeout=30,
        )
        res = json.loads(proc.stdout)
        assert "error" not in res, res
        assert res["rescale_with_secret_unchecked"]["result"] == "BLOCKED"
        assert res["rescale_with_secret_checked"]["result"] == "PROCEED"
        assert res["rescale_without_secret_unchecked"]["result"] == "PROCEED"

    def test_service_detail_template_gates_unofficial_secret_deploy(self):
        env = Environment(loader=FileSystemLoader(str(ROOT / "app/templates")))
        source = env.loader.get_source(env, "service_detail.html")[0]
        # Render the content block in isolation without base.html.
        start = source.index("{% block content %}") + len("{% block content %}")
        end = source.rindex("{% endblock %}")
        tpl = env.from_string(source[start:end])

        en = json.loads((ROOT / "app/i18n/en.json").read_text(encoding="utf-8"))
        es = json.loads((ROOT / "app/i18n/es.json").read_text(encoding="utf-8"))
        t_en = lambda key: en[key]  # noqa: E731
        t_es = lambda key: es[key]["text"]  # noqa: E731

        unofficial = {
            "name": "SpeedShare",
            "slug": "speedshare",
            "category": "bandwidth",
            "status": "active",
            "description": "desc",
            "docker": {
                "image": "mrcolorrain/speedshare",
                "official": False,
                "env": [{"key": "CODE", "label": "Code", "required": True, "secret": True}],
            },
            "requirements": {"residential_ip": True, "vps_ip": False},
            "platforms": ["docker"],
        }
        html_unofficial = tpl.render(service=unofficial, t=t_en)
        assert "Third-party image" in html_unofficial
        assert 'class="third-party-secret-ack"' in html_unofficial
        assert 'data-third-party-ack-btn="speedshare" disabled' in html_unofficial

        html_es = tpl.render(service=unofficial, t=t_es)
        assert es["app.cat.third_party_image"]["text"] in html_es
        assert es["app.dep.third_party_secret_ack"]["text"] in html_es

        official = {**unofficial, "slug": "honeygain", "docker": {**unofficial["docker"], "official": True}}
        html_official = tpl.render(service=official, t=t_en)
        assert "Third-party image" not in html_official
        assert "third-party-secret-ack" not in html_official
        assert "data-third-party-ack-btn" not in html_official


class TestProxyRiskCatalogFlags:
    @pytest.mark.parametrize(
        ("slug", "expected_host"),
        [
            ("iproyal", "pawns.app"),
            ("traffmonetizer", "traffmonetizer.io"),
        ],
    )
    def test_proxy_prohibited_services_are_refused(self, slug, expected_host):
        svc = catalog.get_service(slug)
        assert svc is not None
        prohibited = (svc.get("requirements") or {}).get("proxy_prohibited")
        assert isinstance(prohibited, dict) and expected_host in prohibited["source"]
        reason = proxies.refusal(svc)
        assert reason is not None
        assert expected_host in reason

    @pytest.mark.real_honeygain_terms
    @pytest.mark.parametrize(
        ("slug", "expected_host"),
        [
            ("honeygain", "support.honeygain.com"),
            ("idlepay", "idlepay.io"),
        ],
    )
    def test_proxy_risk_services_require_account_risk_acknowledgement(self, slug, expected_host):
        svc = catalog.get_service(slug)
        assert svc is not None
        risk = (svc.get("requirements") or {}).get("proxy_risk")
        assert isinstance(risk, dict) and expected_host in risk["source"]
        assert proxies.refusal(svc) is None
        assert "account_risk" in proxies.acknowledgements(svc)
        assert "account_risk" in proxies.missing_acknowledgements(svc, [])
        assert "account_risk" not in proxies.missing_acknowledgements(svc, ["account_risk"])
