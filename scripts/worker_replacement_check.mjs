// Check what the dashboard sends after the owner confirms or cancels a replacement.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import './i18n_stub.mjs';

const app = readFileSync('app/static/js/app.js', 'utf8');
const fleet = readFileSync('app/templates/fleet.html', 'utf8');

function extract(source, name) {
  const start = source.search(new RegExp(`  (?:async )?function ${name}\\(`));
  assert.ok(start >= 0, name);
  return source.slice(start, source.indexOf('\n  }', start) + 4);
}

function dashboard(action, { accepts = true, fresh = false, mixed = false } = {}) {
  const posted = [];
  const prompts = [];
  const askConfirm = async asked => {
    prompts.push(typeof asked === 'string' ? asked : asked.text);
    return accepts;
  };
  const worker = { id: 1, name: 'box', status: 'online', containers: [{ slug: 'demo' }] };
  const api = async (path, opts) => {
    if (path === '/api/workers') return [worker];
    if (path.endsWith('/isolation')) return { earners_outside: ['demo'] };
    posted.push({ path, body: opts.body });
    return {};
  };
  const globals = {
    api,
    CP: { api, askConfirm },
    askConfirm,
    document: { getElementById: () => ({ value: 'image:2', style: {}, dataset: {}, querySelectorAll: () => [] }), querySelectorAll: () => [] },
    _routeChoice: () => undefined,
    _routeAcks: () => [],
    _confirmPreflight: async () => true,
    _confirmDeviceRenames: async () => accepts,
    _deviceRenameLines: async () => ({ ids: [1], copyIds: [], copyLines: [] }),
    _runningWorkerIds: () => [1],
    _walletRequest: () => undefined,
    _imageChoice: () => undefined,
    _instancesFor: () => undefined,
    _selectedWorkerIds: selector => selector.endsWith(':not([data-routed])') && (fresh || mixed)
      ? [mixed ? 2 : 1] : [],
    _rescaledWorkerIds: () => fresh ? [] : [1],
    _identityRows: { 7: { label: 'id', service: 'Demo', worker: 'box' } },
    _identityChangeOpen: null,
    _detailWorkers: [worker],
    _detailSvc: null,
    _setupServices: new Map(),
    CSS: { escape: v => String(v) },
    _movedBehindFence: new Set(),
    _fenceSwitch: {},
    wizardState: { deployed: [] },
    runsOn: () => true,
    _showDeviceLink: () => {},
    dropSignupLinks: () => {},
    refreshAccountLinks: () => {},
    toast: () => {},
    loadFleet: () => {},
    loadServicesTable: () => {},
    openServiceDetail: () => {},
    closeModal: () => {},
    loadIdentities: () => {},
  };
  const source = ['moveBehindFence', 'enableFence'].includes(action) ? fleet : app;
  const run = new Function(
    ...Object.keys(globals),
    `${extract(app, '_walletBox')}\n${extract(app, '_applyDeployAnswer')}\n${extract(app, '_deployToWorkers')}\n${extract(source, action)}\nreturn ${action};`,
  )(...Object.values(globals));
  return { run, posted, prompts };
}

const cases = [
  ['redeployOnWorker', ['demo', 1]],
  ['redeployWithImage', ['demo']],
  ['redeployWithValues', ['demo', 1]],
  ['redeployCustomService', ['demo']],
  ['renameDevices', ['demo']],
  ['deployServiceToWorkers', ['demo']],
  ['moveBehindFence', [1, 'demo', 'Demo']],
  ['enableFence', [1, 'box']],
  ['changeIdentity', [7]],
];

for (const [action, args] of cases) {
  test(`${action} sends explicit replacement approval`, async () => {
    const { run, posted } = dashboard(action);
    await run(...args);
    assert.equal(posted.length, 1);
    assert.equal(posted[0].path, action === 'changeIdentity' ? '/api/identities/7/change' : '/api/deploy/demo?worker_id=1');
    assert.equal(posted[0].body.replace_existing, true);
  });
  // The existing Redeploy with values button explicitly names the replacement.
  if (action !== 'redeployWithValues') {
    test(`${action} sends no deploy when the owner cancels`, async () => {
      const { run, posted } = dashboard(action, { accepts: false });
      await run(...args);
      assert.deepEqual(posted, []);
    });
  }
}

for (const action of ['deployServiceToWorkers', 'deployService']) {
  test(`${action} leaves approval out of a first deploy`, async () => {
    const { run, posted, prompts } = dashboard(action, { fresh: true });
    await run('demo');
    assert.equal(posted.length, 1);
    assert.equal(posted[0].body.replace_existing, undefined);
    assert.deepEqual(prompts, []);
  });
}

test('a mixed deploy approves replacement only on the box being scaled', async () => {
  const { run, posted } = dashboard('deployServiceToWorkers', { mixed: true });
  await run('demo');
  assert.deepEqual(posted.map(({ path, body }) => [path, body.replace_existing]), [
    ['/api/deploy/demo?worker_id=2', undefined],
    ['/api/deploy/demo?worker_id=1', true],
  ]);
});

for (const accept of [true, false]) {
  test(`the inventory ID is sent only after acceptance (${accept})`, async () => {
    const expected = { '1': 'a'.repeat(64), p4: 'b'.repeat(64) };
    const posts = [];
    const questions = [];
    const fetch = async (_path, config) => {
      posts.push(JSON.parse(config.body));
      if (posts.length > 1) {
        return { ok: false, status: 409, json: async () => ({
          detail: { error: 'deploy_target_changed', message: 'The container changed.' },
        }) };
      }
      return { ok: false, status: 409, json: async () => ({
        detail: { error: 'confirm_deploy_targets', message: 'Replace instance 1 and proxied copy p4?', expected_containers: expected },
      }) };
    };
    const askConfirm = async asked => { questions.push(typeof asked === 'string' ? asked : asked.text); return accept; };
    const api = new Function('fetch', 'askConfirm', `${extract(app, 'api')}\nreturn api;`)(fetch, askConfirm);
    const attempt = api('/api/deploy/demo?worker_id=1', { method: 'POST', body: { replace_existing: true } });
    await assert.rejects(attempt, accept ? /container changed/ : /Replace instance 1/);
    assert.equal(questions.length, 1);
    assert.equal(posts.length, accept ? 2 : 1);
    if (accept) assert.deepEqual(posts[1].expected_containers, expected);
  });
}

test('targetsConfirmed skips the per-earner confirm prompt and sends expected_containers', async () => {
  const expected = { '1': 'c'.repeat(64) };
  const posts = [];
  const fetch = async (_path, config) => {
    posts.push(JSON.parse(config.body));
    if (posts.length === 1) {
      return { ok: false, status: 409, json: async () => ({
        detail: { error: 'confirm_deploy_targets', message: 'Replace instance 1?', expected_containers: expected },
      }) };
    }
    return { ok: true, status: 200, json: async () => ({ ok: true }) };
  };
  const askConfirm = async () => { throw new Error('should not prompt'); };
  const api = new Function('fetch', 'askConfirm', `${extract(app, 'api')}\nreturn api;`)(fetch, askConfirm);
  const res = await api('/api/deploy/demo?worker_id=1', {
    method: 'POST',
    body: { replace_existing: true },
    targetsConfirmed: true,
  });
  assert.deepEqual(res, { ok: true });
  assert.equal(posts.length, 2);
  assert.deepEqual(posts[1].expected_containers, expected);
});

function earnerSwitchHarness({ deployHandler, reportHandler, rowsHandler }) {
  const container = { innerHTML: '' };
  const posted = [];
  const api = async (path, opts = {}) => {
    if (path === '/api/settings/earner-secrets') return rowsHandler();
    if (path.endsWith('/earner-secrets')) return reportHandler(path, opts);
    posted.push({ path, body: opts.body, targetsConfirmed: opts.targetsConfirmed });
    return deployHandler(path, opts);
  };
  const globals = {
    api,
    askConfirm: async () => true,
    document: { getElementById: id => (id === 'earner-secrets-container' ? container : null) },
    settingsNote: () => {},
    CSS: { escape: v => String(v) },
  };
  const fns = [
    'escapeHtml',
    'earnerCounts',
    'earnerStepsHtml',
    'earnerSecretsHtml',
    'loadEarnerSecrets',
    'switchEarnerSecrets',
  ].map(name => extract(app, name)).join('\n');
  const mod = new Function(
    ...Object.keys(globals),
    `const _earnerStepsOpen = new Set();
     const _earnerSwitch = {};
     let _earnerRows = [];
     ${fns}
     return { loadEarnerSecrets, switchEarnerSecrets, getSwitch: () => _earnerSwitch };`,
  )(...Object.values(globals));
  return { ...mod, container, posted };
}

test('switchEarnerSecrets sends only_if_running and leaves a stopped earner out of failures', async () => {
  let reports = 0;
  const h = earnerSwitchHarness({
    rowsHandler: async () => [{
      worker_id: 1,
      worker: 'box',
      kind: 'docker',
      mode: 'env',
      source: 'default',
      can_switch: true,
      in_file: 0,
      in_config: 2,
    }],
    reportHandler: async () => {
      reports += 1;
      return reports === 1
        ? { mode: 'file', source: 'default', in_config: ['honeygain', 'pawns'], in_config_stopped: [], in_config_copies: [] }
        : { mode: 'file', source: 'default', in_config: [], in_config_stopped: ['pawns'], in_config_copies: [] };
    },
    deployHandler: async path => {
      if (path.includes('/pawns')) {
        throw Object.assign(
          new Error('cashpilot-pawns was stopped after the check, and an update would start it. Nothing changed.'),
          { code: 'container_stopped', status: 409 },
        );
      }
      return { ok: true };
    },
  });
  await h.loadEarnerSecrets();
  await h.switchEarnerSecrets(1);
  assert.equal(h.posted.length, 2);
  for (const req of h.posted) {
    assert.equal(req.body.replace_existing, true);
    assert.equal(req.body.only_if_running, true);
    assert.equal(req.targetsConfirmed, true);
  }
  assert.equal(h.getSwitch()['1'].error, undefined, `stopped earner must not be reported as a failure: ${JSON.stringify(h.getSwitch()['1'])}`);
  assert.match(h.getSwitch()['1'].done, /honeygain/);
  assert.match(h.getSwitch()['1'].done, /pawns/);
  assert.ok(h.container.innerHTML.includes('text-ok'));
});

test('switchEarnerSecrets keeps a retry button after a failed redeploy', async () => {
  let failPawns = true;
  let reports = 0;
  const h = earnerSwitchHarness({
    rowsHandler: async () => [{
      worker_id: 1,
      worker: 'box',
      kind: 'docker',
      mode: 'env',
      source: 'default',
      can_switch: true,
      in_file: 0,
      in_config: 2,
    }],
    reportHandler: async () => {
      reports += 1;
      if (reports === 1) {
        return { mode: 'file', source: 'default', in_config: ['honeygain', 'pawns'], in_config_stopped: [], in_config_copies: [] };
      }
      if (failPawns) {
        return { mode: 'file', source: 'default', in_config: ['pawns'], in_config_stopped: [], in_config_copies: [] };
      }
      return { mode: 'file', source: 'default', in_config: [], in_config_stopped: [], in_config_copies: [] };
    },
    deployHandler: async path => {
      if (failPawns && path.includes('/pawns')) {
        throw new Error('docker timeout');
      }
      return { ok: true };
    },
  });
  await h.loadEarnerSecrets();
  await h.switchEarnerSecrets(1);
  assert.ok(
    h.container.innerHTML.includes('data-action="switchEarnerSecrets"'),
    `retry button disappeared after failed redeploy: ${h.container.innerHTML}`,
  );
  assert.ok(h.container.innerHTML.includes('text-fail'));

  // Clicking retry succeeds without reloading the page and removes the retry button.
  failPawns = false;
  await h.switchEarnerSecrets(1);
  assert.ok(
    !h.container.innerHTML.includes('data-action="switchEarnerSecrets"'),
    `retry button should clear once all earners moved: ${h.container.innerHTML}`,
  );
  assert.ok(h.container.innerHTML.includes('text-ok'));
});

test('switchEarnerSecrets keeps the retry button when a retry itself fails on the switch call', async () => {
  let reports = 0;
  const h = earnerSwitchHarness({
    rowsHandler: async () => [{
      worker_id: 1,
      worker: 'box',
      kind: 'docker',
      mode: 'env',
      source: 'default',
      can_switch: true,
      in_file: 0,
      in_config: 2,
    }],
    reportHandler: async () => {
      reports += 1;
      if (reports === 1) {
        return { mode: 'file', source: 'default', in_config: ['honeygain', 'pawns'], in_config_stopped: [], in_config_copies: [] };
      }
      if (reports === 2) {
        return { mode: 'file', source: 'default', in_config: ['pawns'], in_config_stopped: [], in_config_copies: [] };
      }
      // Third call (the retry itself) fails before the deploy loop starts.
      throw new Error('worker offline');
    },
    deployHandler: async path => {
      if (path.includes('/pawns')) throw new Error('docker timeout');
      return { ok: true };
    },
  });
  await h.loadEarnerSecrets();
  await h.switchEarnerSecrets(1);
  assert.ok(h.container.innerHTML.includes('data-action="switchEarnerSecrets"'));

  // Retry fails on POST /api/workers/1/earner-secrets: retry button must stay available.
  await h.switchEarnerSecrets(1);
  assert.ok(
    h.container.innerHTML.includes('data-action="switchEarnerSecrets"'),
    `retry button disappeared when retry switch call failed: ${h.container.innerHTML}`,
  );
  assert.ok(h.container.innerHTML.includes('text-fail'));
});
