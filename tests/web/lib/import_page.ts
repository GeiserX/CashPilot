// The import card of the Settings page for settings_collectors.test.ts: the real import.js on a fake page.
import { APP_JS, cut, lift, read, t } from './web.ts';

/**
 * Plays one import. `mode` is the name of a scenario, or the list of services
 * whose logins the server says it stored.
 */
export async function playImport(mode: string | string[]): Promise<any> {
  const elements = {};
  const stub = id => (elements[id] ||= { id, hidden: false, textContent: '', innerHTML: '', value: '', files: [],
    disabled: false, style: {}, classList: { toggle() {}, add() {}, remove() {} }, querySelectorAll: () => [],
    querySelector: () => null, setAttribute() {}, removeAttribute() {} });
  stub('import-paste').value = 'EMAIL=you@example.com';
  stub('import-source').value = 'sample-tool';
  const listeners = {};
  let waitingPicks = [];
  const document: any = {
    readyState: 'complete', cookie: '',
    getElementById: stub,
    addEventListener(type, handler) { listeners[type] = handler; },
    querySelectorAll: sel => {
      if (sel === '.import-pick:checked') return [{ dataset: { importSlug: 'alpha' } }];
      if (sel === '.import-pick:not(:checked)') return waitingPicks;
      if (sel === '.import-worker:checked') return ticked.map(wid => ({ dataset: { wid } }));
      if (sel === '[data-import-draft]') return ['alpha', 'beta'].map(importDraft => ({ dataset: { importDraft } }));
      return [];
    },
    querySelector: () => null,
  };
  const refreshed = [];
  let drafts = 0;
  let ticked = ['1'];
  const events = [];
  const previews = [];
  const prompts = [];
  const toasts = [];
  const draftNotes = [];
  const draftWaits = [];
  let applyCalls = 0;
  let finishApply;
  let workersFail = false;
  let applied = null;
  const sampleDraft = slug => ({ slug, name: slug, keys: [] });
  let fetch: any;
  const CP: any = {
    async api(url, opts = {}) {
      if (url === '/api/import/preview') {
        const answer = { source: `sample-${previews.length + 1}`, source_name: 'Sample', rows: [], notices: [] };
        if (mode === 'preview_race' && !previews.length) return new Promise(r => previews.push(() => r(answer)));
        previews.push(null);
        return answer;
      }
      if (url.startsWith('/api/import/drafts/') && url.includes('/deploy')) {
        const slug = url.split('/')[4];
        events.push(`deploy ${slug} ${url.split('worker_id=')[1]}`);
        if (mode === 'deploy_names') {
          if (slug === 'alpha') {
            workersFail = true;
            await listeners.DOMContentLoaded();
          } else {
            prompts.push(opts.promptContext);
            throw new Error('deploy failed');
          }
        }
        return {};
      }
      if (url === '/api/import/apply' && mode === 'preview_race') { applied = opts.body.source; return { saved: [], collectors_set: [] }; }
      if (url === '/api/import/apply') {
        applyCalls++;
        if (mode === 'apply_pending') {
          if (applyCalls === 1) return new Promise(resolve => { finishApply = resolve; });
          throw new Error('duplicate apply');
        }
        if (mode === 'fail') throw new Error('500');
        return { saved: ['alpha'], collectors_set: mode };
      }
      if (url === '/api/import/drafts') {
        drafts++;
        if (mode === 'draft_race') return new Promise((resolve, reject) => draftWaits.push({ resolve, reject }));
        return mode === 'deploy_names' ? [sampleDraft('alpha'), sampleDraft('beta')] : [];
      }
      if (url === '/api/workers') {
        if (workersFail) throw new Error('502');
        return mode === 'deploy_names' ? [{ id: 1, name: 'Example box', status: 'online' }] : [];
      }
      throw new Error(`unexpected ${url}`);
    },
    toast(message) { toasts.push(message); },
    settingsNote(part, value) { if (part === 'drafts') draftNotes.push(value); },
    inlineConfirm: async () => true,
    // The person changes the ticked boxes while the first question is open.
    async confirmPreflight(slug, ids) { events.push(`ask ${slug} ${ids.join(',')}`); ticked = ['2']; return true; },
    loadCollectors() { refreshed.push('collectors'); },
  };
  if (mode === 'deploy_conflict') {
    const askConfirm = async ({ text }) => { prompts.push(text); events.push('confirm beta'); return true; };
    CP.api = lift(cut(read(APP_JS), '  async function api(', '  // One prompt at a time'), ['api'], {
      t, askConfirm, fetch: (...args: any[]) => fetch(...args),
    }).api;
    fetch = async (url, opts) => {
      const slug = url.split('/')[4];
      const body = JSON.parse(opts.body);
      if (slug === 'beta' && !body.allow_shared_identity) {
        return { ok: false, status: 409, json: async () => ({ detail: { error: 'identity_in_use', message: 'Device id is already in use.' } }) };
      }
      events.push(`deploy ${slug} ${url.split('worker_id=')[1]}`);
      return { ok: true, json: async () => ({}) };
    };
  }
  const window: any = {};
  lift(read('static/js/import.js'), [], { window, document, CP, t });
  if (mode === 'deploy_names') {
    await listeners.DOMContentLoaded();
    await window.importDeployAll();
    return { toasts, prompts };
  }
  if (mode === 'draft_race') {
    const older = listeners.DOMContentLoaded();
    const failing = listeners.DOMContentLoaded();
    const newer = listeners.DOMContentLoaded();
    draftWaits[2].resolve([sampleDraft('latest-draft')]);
    await newer;
    draftWaits[1].reject(new Error('stale failure'));
    await failing;
    const afterFailure = stub('import-drafts-body').innerHTML;
    draftWaits[0].resolve([sampleDraft('old-draft'), sampleDraft('another-old-draft')]);
    await older;
    const html = stub('import-drafts-body').innerHTML;
    const currentFailure = listeners.DOMContentLoaded();
    draftWaits[3].reject(new Error('current failure'));
    await currentFailure;
    return { draftNotes, afterFailure, html, failed: stub('import-drafts-body').innerHTML };
  }
  if (mode === 'deploy_all' || mode === 'deploy_conflict') {
    await window.importDeployAll();
    return { events, prompts };
  }
  if (mode === 'preview_race') {
    const older = window.importPreview();
    await new Promise(r => setImmediate(r));
    await window.importPreview();
    previews[0]();
    await older;
    await window.importApply();
    return { applied };
  }
  await window.importPreview();
  if (mode === 'apply_pending') {
    const first = window.importApply();
    const disabled = stub('import-apply').disabled;
    const duplicate = window.importApply();
    finishApply({ saved: ['alpha'], collectors_set: [] });
    await Promise.all([first, duplicate]);
    waitingPicks = [{ dataset: { needs: '1' } }];
    listeners.change({ target: { closest: selector => selector === '.import-pick' } });
    return { applyCalls, disabled, restored: !stub('import-apply').disabled,
      status: stub('import-apply-status').textContent, reason: stub('import-selection-status').textContent };
  }
  await window.importApply();
  for (let i = 0; i < 10; i++) await new Promise(r => setImmediate(r));
  return { refreshed, drafts, status: elements['import-apply-status'] && elements['import-apply-status'].textContent };
}
