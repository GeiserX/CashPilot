"""Tests for deploy form saved placeholders, byte-equal 4.0.1 free-server form,
real-DOM Route dirty detection, dirty-form guards, and volume-safe hints."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app" / "static" / "js" / "app.js"

V401_ENV_INPUT_FIELDS = r"""
  function envInputFields401(svc, envs, { withId = true, withHint = true } = {}) {
    return (envs || []).map((env) => {
      if (env.seed_file) return walletSeedField(svc, env);
      const inputType = env.secret ? 'password' : 'text';
      const id = withId ? `env-${svc.slug}-${env.key}` : '';
      const label = withId
        ? `<label class="form-label" for="${id}">${escapeHtml(env.label)}</label>`
        : `<label class="form-label">${escapeHtml(env.label)}</label>`;
      const hint = withHint && env.description
        ? `<div class="form-hint">${escapeHtml(env.description)}</div>`
        : '';
      const defaultIsTemplate = String(env.default || '').includes('{hostname}');
      const minerDefault = svc.mining && env.default && !env.secret && !isIdentityField(env);
      const showPlaceholder = defaultIsTemplate || minerDefault;
      return `
      <div class="form-group">
        ${label}${identityPickButton(svc, env)}
        <input class="form-input" type="${inputType}"${withId ? ` id="${id}"` : ''}
               data-slug="${svc.slug}" data-key="${env.key}"
               placeholder="${escapeHtml(showPlaceholder ? String(env.default) : (env.description || ''))}"
               value="${escapeHtml(showPlaceholder ? '' : (env.default || ''))}"
               ${env.secret ? 'autocomplete="new-password"' : ''}
               ${env.pattern ? `pattern="${escapeHtml(env.pattern)}"` : ''}
               ${env.required && !minerDefault ? 'required' : ''}>
        ${hint}${isIdentityField(env) && _isOwner ? `<div class="identity-pick" data-pick-slug="${escapeHtml(svc.slug)}" data-pick-key="${escapeHtml(env.key)}"></div>` : ''}
      </div>`;
    }).join('');
  }
"""


def test_whole_catalog_three_states_free_server_byte_equal_to_401():
    """Loop over every catalog service in all three states:
    1) free server available -> byte-equal to 4.0.1 envInputFields;
    2) no online servers -> byte-equal to 4.0.1 envInputFields;
    3) all online servers deployed -> saved values in placeholder only, fields NOT disabled,
       critical/identity/dead services show only the first sentence, others show both."""
    services = []
    for path in sorted(ROOT.joinpath("services").rglob("*.yml")):
        if path.name.startswith("_"):
            continue
        data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
        envs = (data.get("docker") or {}).get("env") or []
        if not envs:
            continue
        saved_plain = {}
        saved_sec = []
        for idx, env in enumerate(envs):
            key = env.get("key")
            if not key or env.get("seed_file"):
                continue
            if env.get("secret") or env.get("per_device") or "password" in key.lower():
                saved_sec.append(key)
            else:
                saved_plain[key] = f"SAVED_VAL_{idx}_{key}"
        services.append(
            {
                "slug": data["slug"],
                "name": data.get("name", data["slug"]),
                "status": data.get("status", "active"),
                "mining": data.get("mining"),
                "docker": {
                    "env": envs,
                    "critical_volumes": (data.get("docker") or {}).get("critical_volumes") or [],
                },
                "saved_env": {"1": saved_plain},
                "saved_secrets": {"1": saved_sec} if saved_sec else {},
            }
        )
    assert len(services) >= 20

    script = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const helperStart = src.indexOf('  const _NO_REMOVE_ADVICE_SLUGS =');
const helperEnd = src.indexOf('  function isIdentityField(', helperStart);
const fnSrc = src.slice(helperStart, helperEnd);
const idSrc = src.slice(src.indexOf('  function isIdentityField('), src.indexOf('  function identityPickButton('));
const runsSrc = src.slice(src.indexOf('  function runsOn('), src.indexOf('  // "via proxy'));
const v401Src = process.argv[3];

function escapeHtml(s) {
  return String(s == null ? '' : s)
    .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;').replace(/'/g, '&#39;');
}
function t(key, vars) {
  const name = (vars && vars.name) || '';
  if (key === 'app.dep.form_no_edit_running') return `NO_EDIT:${name}`;
  if (key === 'app.dep.change_setting_remove') return `REMOVE_HINT:${name}`;
  return key;
}
function walletSeedField() { return ''; }
function identityPickButton() { return ''; }
function onlineDeployWorkers(ws) { return (ws || []).filter((w) => w.status === 'online'); }
function _walletBox() { return null; }
function _rescaledWorkerIds() { return []; }
const _isOwner = true, _detailSvc = null, _detailWorkers = [], _setupServices = new Map();

const { envInputFields, envInputFields401 } = new Function(
  'escapeHtml', 't', 'walletSeedField', 'identityPickButton', 'onlineDeployWorkers',
  '_walletBox', '_rescaledWorkerIds', '_isOwner', '_detailSvc', '_detailWorkers', '_setupServices',
  `${idSrc}\n${runsSrc}\n${fnSrc}\n${v401Src}\nreturn { envInputFields, envInputFields401 };`
)(escapeHtml, t, walletSeedField, identityPickButton, onlineDeployWorkers, _walletBox, _rescaledWorkerIds, _isOwner, _detailSvc, _detailWorkers, _setupServices);

const services = JSON.parse(process.argv[2]);
const noRemoveSlugs = new Set(['bitping', 'presearch', 'traffmonetizer', 'idlepay', 'antgain']);
const deadStatuses = new Set(['dead', 'retired', 'discontinued', 'broken']);
const errors = [];

for (const svc of services) {
  const baseline = envInputFields401(svc, svc.docker.env, { withId: false, withHint: false });

  const freeWorkers = [
    { id: 1, status: 'online', containers: [{ slug: svc.slug }] },
    { id: 2, status: 'online', containers: [] },
  ];
  if (envInputFields(svc, svc.docker.env, { withId: false, withHint: false, workers: freeWorkers }) !== baseline) {
    errors.push({ slug: svc.slug, state: 'free', msg: 'not byte-equal to 4.0.1' });
  }
  if (envInputFields(svc, svc.docker.env, { withId: false, withHint: false, workers: [] }) !== baseline) {
    errors.push({ slug: svc.slug, state: 'no_online', msg: 'not byte-equal to 4.0.1' });
  }

  const allDeployed = [{ id: 1, status: 'online', containers: [{ slug: svc.slug }] }];
  const allHtml = envInputFields(svc, svc.docker.env, { withId: false, withHint: false, workers: allDeployed });
  const inputs = [...allHtml.matchAll(/<input\b[^>]*>/g)].map((m) => m[0]);
  for (const tag of inputs) {
    const valMatch = tag.match(/\bvalue="([^"]*)"/);
    if (valMatch && valMatch[1].includes('SAVED_VAL_')) {
      errors.push({ slug: svc.slug, state: 'all_deployed', msg: 'saved value in value attr', tag });
    }
    if (/\bdisabled\b/.test(tag)) {
      errors.push({ slug: svc.slug, state: 'all_deployed', msg: 'field must not be disabled', tag });
    }
  }
  if (inputs.length > 0) {
    const isProtected = deadStatuses.has(svc.status)
      || (svc.docker.critical_volumes || []).length > 0
      || noRemoveSlugs.has(svc.slug);
    if (!allHtml.includes(`NO_EDIT:${escapeHtml(svc.name)}`)) {
      errors.push({ slug: svc.slug, state: 'all_deployed', msg: 'missing first sentence' });
    }
    const hasRemoveHint = allHtml.includes(`REMOVE_HINT:${escapeHtml(svc.name)}`);
    if (isProtected && hasRemoveHint) {
      errors.push({ slug: svc.slug, state: 'all_deployed', msg: 'protected/dead service must not show remove hint' });
    }
    if (!isProtected && !hasRemoveHint) {
      errors.push({ slug: svc.slug, state: 'all_deployed', msg: 'unprotected service missing remove hint' });
    }
  }
}
process.stdout.write(JSON.stringify(errors));
"""
    res = subprocess.run(
        ["node", "-e", script, str(APP_JS), json.dumps(services), V401_ENV_INPUT_FIELDS],
        check=True,
        capture_output=True,
        text=True,
    )
    errors = json.loads(res.stdout)
    assert errors == [], f"catalog state check failed: {errors[:5]}"


def test_real_dom_route_choice_untouched_and_changed_and_ack():
    """Render the REAL routeChoiceSection markup in headless Chrome and run the
    REAL redeployWithImage so browser defaultSelected semantics are exercised directly."""
    playwright = pytest.importorskip("playwright.sync_api")
    src = APP_JS.read_text(encoding="utf-8")
    helper_src = src[src.index("  const _NO_REMOVE_ADVICE_SLUGS =") : src.index("  function envInputFields(")]
    route_src = src[src.index("  function routeChoiceSection(") : src.index("  // ``svc`` names")]
    rwi_src = src[src.index("  async function redeployWithImage(") : src.index("  function renderServiceDetail(")]

    with playwright.sync_playwright() as p:
        try:
            browser = p.chromium.launch(channel="chrome")
        except Exception:
            try:
                browser = p.chromium.launch()
            except Exception:
                pytest.skip("no headless chromium available")
        page = browser.new_page()
        res = page.evaluate(
            """async ([helperSrc, routeSrc, rwiSrc]) => {
              const escapeHtml = (s) => String(s == null ? "" : s)
                .replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;").replace(/"/g,"&quot;");
              const t = (k) => k;
              const routeAckText = (k) => k;
              const _walletBox = () => null;
              const _detailSvc = { slug: "xmrig", name: "XMRig", status: "active", docker: {} };
              const _setupServices = new Map();
              let apiCalls = 0;
              const api = async () => { apiCalls++; return []; };
              const runsOn = () => true;
              const askConfirm = async () => true;
              const _confirmDeviceRenames = async () => false;
              const refreshAccountLinks = () => {};
              const toast = () => {};
              const { routeChoiceSection, redeployWithImage } = new Function(
                "escapeHtml", "t", "routeAckText", "_walletBox", "_detailSvc", "_setupServices",
                "api", "runsOn", "askConfirm", "_confirmDeviceRenames", "refreshAccountLinks", "toast",
                helperSrc + "\\n" + routeSrc + "\\n" + rwiSrc + "\\nreturn { routeChoiceSection, redeployWithImage };"
              )(escapeHtml, t, routeAckText, _walletBox, _detailSvc, _setupServices, api, runsOn, askConfirm, _confirmDeviceRenames, refreshAccountLinks, toast);

              const imgHtml = '<input id="image-input-xmrig" value=""><span id="image-status-xmrig"></span>';

              async function wasRefused() {
                const before = apiCalls;
                await redeployWithImage("xmrig");
                return apiCalls === before;
              }

              // 1) Unrouted service: first option is Direct (value="") with no selected attr.
              document.body.innerHTML = imgHtml + routeChoiceSection({ slug: "xmrig", name: "XMRig", routes: {}, route_needs: ["no_inbound"] });
              const sel1 = document.getElementById("route-select-xmrig");
              const pOpt = document.createElement("option");
              pOpt.value = "1";
              pOpt.textContent = "Proxy 1";
              sel1.appendChild(pOpt);
              const directUntouchedRefused = await wasRefused();
              sel1.value = "1";
              const directToProxyRefused = await wasRefused();

              // 2) Routed service: first option is Keep (value=""), second is Direct (value="0").
              document.body.innerHTML = imgHtml + routeChoiceSection({
                slug: "xmrig", name: "XMRig", routes: { "1": 7 },
                route_needs: ["no_inbound"], route_acks_missing: { "1": ["no_inbound"] },
              });
              const sel2 = document.getElementById("route-select-xmrig");
              const keepUntouchedRefused = await wasRefused();
              sel2.value = "0";
              const keepToDirectRefused = await wasRefused();
              sel2.value = "";
              document.querySelector('input[data-route-ack="no_inbound"]').checked = true;
              const missingAckRefused = await wasRefused();

              return { directUntouchedRefused, directToProxyRefused, keepUntouchedRefused, keepToDirectRefused, missingAckRefused };
            }""",
            [helper_src, route_src, rwi_src],
        )
        browser.close()

    assert res["directUntouchedRefused"] is False
    assert res["directToProxyRefused"] is True
    assert res["keepUntouchedRefused"] is False
    assert res["keepToDirectRefused"] is True
    assert res["missingAckRefused"] is True


def test_point3_deploy_states_and_point4_redeploy_with_image_dirty_cases():
    script = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const helperSrc = src.slice(src.indexOf('  const _NO_REMOVE_ADVICE_SLUGS ='), src.indexOf('  function envInputFields('));
const dswSrc = src.slice(src.indexOf('  async function deployServiceToWorkers('), src.indexOf('  // `?instance=`'));
const dsSrc = src.slice(src.indexOf('  async function deployService('), src.indexOf('  // -----------------------------------------------------------\n  // Catalog'));
const rwiSrc = src.slice(src.indexOf('  async function redeployWithImage('), src.indexOf('  function renderServiceDetail('));

const t = (k, v) => v && v.name ? `${k}:${v.name}` : k;
const _detailSvc = { slug: 'xmrig', name: 'XMRig', status: 'active', docker: {} };
const _setupServices = new Map([['xmrig', _detailSvc]]);

async function runDeploy(allCbs, selectable, rescaled) {
  const toasts = [];
  const calls = [];
  const statusEl = { textContent: '' };
  const document = {
    querySelectorAll: (sel) => sel.endsWith(':not(:disabled)') ? new Array(selectable).fill({}) : new Array(allCbs).fill({}),
    getElementById: () => statusEl,
  };
  const fn = new Function(
    'document', '_detailSvc', '_setupServices', '_walletBox', '_selectedWorkerIds', '_rescaledWorkerIds', 'askConfirm', '_deployToWorkers', 't', 'toast',
    `${helperSrc}\n${dswSrc}\nreturn deployServiceToWorkers;`
  )(document, _detailSvc, _setupServices, () => null, () => [], () => rescaled, async () => true, async (s, ids, opts) => calls.push({ s, ids, opts }), t, (m, l) => toasts.push([m, l]));
  await fn('xmrig');
  return { toasts, calls, status: statusEl.textContent };
}

async function runWizardAllDeployed() {
  const toasts = [];
  let calls = 0;
  const statusEl = { textContent: '' };
  const document = {
    querySelectorAll: (sel) => sel.endsWith(':not(:disabled)') ? [] : [{}],
    getElementById: () => statusEl,
  };
  const fn = new Function(
    'document', '_detailSvc', '_setupServices', '_walletBox', '_rescaledWorkerIds', 'wizardState', '_selectedWorkerIds', '_deployToWorkers', 't', 'toast',
    `${helperSrc}\n${dsSrc}\nreturn deployService;`
  )(document, _detailSvc, _setupServices, () => null, () => [], { deployAttempted: false }, () => [], async () => { calls++; }, t, (m, l) => toasts.push([m, l]));
  await fn('xmrig');
  return { toasts, calls, status: statusEl.textContent };
}

async function runRedeployWithImage({ inputs = [], selects = [], acks = [], walletPhrase = '', rescaled = [], ownForm = null } = {}) {
  const toasts = [];
  let apiCalls = 0;
  const statusEl = { textContent: '' };
  const walletBox = walletPhrase ? { querySelector: () => ({ value: walletPhrase, defaultValue: '' }) } : null;
  const document = {
    getElementById: (id) => id.startsWith('image-input-') ? { value: '', dataset: {}, closest: () => ownForm } : statusEl,
    querySelectorAll: (sel) => {
      if (sel.startsWith('input[data-slug=')) return inputs;
      if (sel.startsWith('select[data-slug=')) return selects;
      if (sel.includes('data-route-ack')) return acks;
      if (sel.startsWith('.instances-input')) return rescaled.map(() => ({ dataset: { current: '1' }, value: '2' }));
      return [];
    },
  };
  const fn = new Function(
    'document', '_detailSvc', '_setupServices', '_walletBox', '_rescaledWorkerIds', 'api', 'runsOn', 'askConfirm', '_confirmDeviceRenames', 'refreshAccountLinks', 't', 'toast',
    `${helperSrc}\n${rwiSrc}\nreturn redeployWithImage;`
  )(document, _detailSvc, _setupServices, (_slug, root) => (root ? root.querySelector() : walletBox), () => rescaled, async () => { apiCalls++; return []; }, () => true, async () => true, async () => false, () => {}, t, (m, l) => toasts.push([m, l]));
  await fn('xmrig');
  return { toasts, apiCalls, status: statusEl.textContent };
}

Promise.all([
  runDeploy(1, 0, []),
  runDeploy(0, 0, []),
  runDeploy(1, 0, [1]),
  runWizardAllDeployed(),
  runRedeployWithImage({ inputs: [{ value: '40', defaultValue: '' }] }),
  runRedeployWithImage({ selects: [{ value: '1' }] }),
  runRedeployWithImage({ acks: [{}] }),
  runRedeployWithImage({ walletPhrase: 'word1 word2 word3' }),
  runRedeployWithImage({ rescaled: [1] }),
  runRedeployWithImage({ selects: [{ value: '' }] }),
  // The setup wizard holds a changed form, this window does not.
  runRedeployWithImage({ inputs: [{ value: '40', defaultValue: '' }], walletPhrase: 'word1 word2', ownForm: { querySelectorAll: () => [], querySelector: () => null } }),
]).then((results) => process.stdout.write(JSON.stringify(results)));
"""
    res = subprocess.run(["node", "-e", script, str(APP_JS)], check=True, capture_output=True, text=True)
    (
        all_dep_unchanged,
        no_online,
        all_dep_rescaled,
        wiz_all_dep,
        rwi_text,
        rwi_route,
        rwi_ack,
        rwi_phrase,
        rwi_copies,
        rwi_clean,
        rwi_other_form,
    ) = json.loads(res.stdout)

    assert all_dep_unchanged["calls"] == []
    assert all_dep_unchanged["toasts"][0][1] == "warning"
    assert "app.dep.form_no_edit_running:XMRig" in all_dep_unchanged["status"]
    assert len(no_online["calls"]) == 1
    assert len(all_dep_rescaled["calls"]) == 1
    assert all_dep_rescaled["calls"][0]["opts"]["rescaleOnly"] is True
    assert wiz_all_dep["calls"] == 0
    assert wiz_all_dep["toasts"][0][1] == "warning"

    for label, case in [
        ("text_or_pick", rwi_text),
        ("route", rwi_route),
        ("route_ack", rwi_ack),
        ("wallet_phrase", rwi_phrase),
        ("copies", rwi_copies),
    ]:
        assert case["apiCalls"] == 0, f"{label} should make 0 API calls"
        assert case["toasts"][0][1] == "warning", f"{label} should warn"

    assert rwi_clean["apiCalls"] == 1
    assert rwi_other_form["apiCalls"] == 1
    assert rwi_other_form["toasts"] == rwi_clean["toasts"]


def test_a_deploy_reads_the_wallet_box_and_fields_of_its_own_window():
    # The setup wizard stays on the page behind the service window, and both can
    # hold a form of the same service. The wizard's comes first in the page.
    script = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const lift = (name) => {
  const m = new RegExp('\\n  (?:async )?function ' + name + '\\(').exec(src);
  return src.slice(m.index + 1, src.indexOf('\n  }\n', m.index) + 4);
};
const makeForm = (mode, words, field) => {
  const area = { value: words, style: {} };
  const box = { offsetParent: {}, querySelector: (s) => s.includes('radio') ? { value: mode } : area };
  const input = { dataset: { key: 'NAME' }, value: field, type: 'text', style: {} };
  const all = (s) => s.includes('.wallet-seed') ? [box] : s.includes('[data-key]') ? [input] : [];
  return { area, querySelectorAll: all, querySelector: (s) => all(s)[0] || null };
};
const wizard = makeForm('import', 'wizard words', 'from-wizard');
const own = makeForm('import', 'own words', 'from-own');
const document = {
  querySelectorAll: (s) => [...wizard.querySelectorAll(s), ...own.querySelectorAll(s)],
  querySelector: (s) => wizard.querySelector(s) || own.querySelector(s),
  getElementById: () => null,
};
const sent = [];
const stubs = {
  document, CSS: { escape: (s) => s }, t: (k) => k, toast: () => {}, wizardState: { deployed: [] },
  api: async (url, opts) => { sent.push(opts.body); return {}; },
  _routeChoice: () => undefined, _routeAcks: () => [], _instancesFor: () => undefined,
  _confirmPreflight: async () => true, _confirmDeviceRenames: async () => false,
  _imageChoice: () => undefined, _applyDeployAnswer: () => {}, showWalletPhrase: async () => true,
};
const deploy = new Function(...Object.keys(stubs),
  ['_walletBox', '_walletRequest', '_deployToWorkers'].map(lift).join('\n') + '\nreturn _deployToWorkers;',
)(...Object.values(stubs));
deploy('hostd', [1], { routeRoot: ORDER === 'own' ? own : wizard }).then(() => process.stdout.write(JSON.stringify(
  { sent, wizard: wizard.area.value, own: own.area.value })));
"""
    for used, other in (("own", "wizard"), ("wizard", "own")):
        res = subprocess.run(
            ["node", "-e", script.replace("ORDER", json.dumps(used)), str(APP_JS)],
            check=True,
            capture_output=True,
            text=True,
        )
        out = json.loads(res.stdout)
        body = out["sent"][0]
        assert body["wallet_seed"] == {"mode": "import", "phrase": f"{used} words"}
        assert body["env"] == {"NAME": f"from-{used}"}
        assert out[used] == ""
        assert out[other] == f"{other} words"
