// The Import card on the Settings page (#set-import in settings.html; /import
// redirects there): read another tool's config files, show the server's dry
// run, save the ticked rows, deploy the drafts.
//
// The files are read in the browser and sent as text; the server parses them
// again on save, so a masked value never has to come back from here. Handlers
// are window globals, resolved by delegate.js from data-action.
(function () {
  'use strict';

  const MAX_FILES = 4;
  const MAX_TOTAL = 64 * 1024;
  let lastRequest = null; // {source, files} as last previewed
  let applyPending = false;
  let draftsSeq = 0;
  let workers = [];

  const esc = (value) => String(value ?? '').replace(/[&<>"']/g, (c) => (
    { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]
  ));

  const FIELD_STATE = {
    imported: t('import.field.imported'),
    missing: t('import.field.missing'),
    placeholder: t('import.field.placeholder'),
    retype: t('import.field.retype'),
    invalid: t('import.field.invalid'),
  };
  const ROW_STATE = {
    ready: t('import.row.ready'),
    missing_fields: t('import.row.missing_fields'),
    invalid: t('import.row.invalid'),
    unusable: t('import.row.unusable'),
    not_deployable: t('import.row.not_deployable'),
  };

  function setStatus(id, text) {
    const el = document.getElementById(id);
    if (el) el.textContent = text;
  }

  // The three steps keep their numbers; the strip says which one is next.
  function setTrack(step) {
    document.querySelectorAll('#import-track li').forEach((li, i) => {
      li.classList.toggle('done', i + 1 < step);
      li.classList.toggle('now', i + 1 === step);
      if (i + 1 === step) li.setAttribute('aria-current', 'step');
      else li.removeAttribute('aria-current');
    });
    const two = document.getElementById('import-step2');
    if (two) two.classList.toggle('wait', step < 2);
  }

  // The save button carries the count, and a line says why a row is not ticked.
  function updateApplyButton() {
    const button = document.getElementById('import-apply');
    if (!button) return;
    const ticked = document.querySelectorAll('.import-pick:checked').length;
    // Nothing ticked is nothing to save: an empty or unrelated file reads as no rows.
    button.disabled = applyPending || !ticked;
    button.textContent = t('import.apply.n', { n: ticked });
    const waiting = Array.from(document.querySelectorAll('.import-pick:not(:checked)'))
      .filter((el) => el.dataset.needs === '1').length;
    setStatus('import-selection-status', waiting ? t('import.apply.reason', { n: waiting }) : '');
  }

  async function readFiles() {
    const files = [];
    const picked = Array.from(document.getElementById('import-files').files || []);
    // Refuse by size before reading, so a huge file is never loaded into the page.
    if (picked.length > MAX_FILES) throw new Error(t('import.err.too_many', { max: MAX_FILES }));
    if (picked.reduce((n, f) => n + f.size, 0) > MAX_TOTAL) {
      throw new Error(t('import.err.too_big', { kib: MAX_TOTAL / 1024 }));
    }
    for (const file of picked) {
      files.push({ name: file.name, content: await file.text() });
    }
    const pasted = document.getElementById('import-paste').value;
    if (pasted.trim()) files.push({ name: 'pasted text', content: pasted });
    if (!files.length) throw new Error(t('import.err.none'));
    if (files.length > MAX_FILES) throw new Error(t('import.err.too_many', { max: MAX_FILES }));
    const total = files.reduce((n, f) => n + new TextEncoder().encode(f.content).length, 0);
    if (total > MAX_TOTAL) throw new Error(t('import.err.too_big', { kib: MAX_TOTAL / 1024 }));
    return files;
  }

  function fieldCell(slug, field) {
    const state = FIELD_STATE[field.state] || field.state;
    let shown = '';
    if (field.state === 'imported') {
      shown = field.secret ? `<span>${t('import.field.set')}</span>` : `<code>${esc(field.value)}</code>`;
    } else if (field.state === 'invalid' && !field.secret && field.value !== undefined) {
      shown = `<code>${esc(field.value)}</code>`;
    }
    let input = '';
    if (field.state !== 'imported') {
      const type = field.secret ? 'password' : 'text';
      const pattern = field.pattern ? ` pattern="${esc(field.pattern)}"` : '';
      input = `<input class="form-input import-extra" type="${type}" autocomplete="off"${pattern}
        data-import-slug="${esc(slug)}" data-import-key="${esc(field.key)}" aria-label="${esc(field.label)}"
        placeholder="${esc(field.label)}${field.required ? '' : ` ${t('import.field.optional')}`}">`;
    }
    const tone = field.state === 'imported' ? 'st' : 'st-bad';
    return `<div class="imp-field"><span class="k">${esc(field.label)}</span>${shown}${input}<span class="${tone}">${esc(state)}</span></div>`;
  }

  function renderPreview(preview) {
    const notices = (preview.notices || []).map((n) => `<p class="callout">${esc(n)}</p>`).join('');
    document.getElementById('import-notices').innerHTML =
      `<p class="callout">${t('import.read_as_html', { tool: esc(preview.source_name) })}</p>${notices}`;

    const rows = preview.rows || [];
    const body = rows.map((row) => {
      const selectable = row.state !== 'unusable' && row.state !== 'not_deployable';
      // A row that waits on a value counts in the reason line under Save.
      const needs = row.state === 'missing_fields' || row.state === 'invalid';
      const tick = selectable
        ? `<input type="checkbox" class="import-pick" data-import-slug="${esc(row.slug)}"${needs ? ' data-needs="1"' : ''}${row.selected ? ' checked' : ''} aria-label="${esc(t('import.pick', { name: row.name }))}">`
        : '';
      const extras = [];
      if (row.existing && row.existing.deployed) extras.push(t('import.extra.deployed'));
      if (row.existing && row.existing.draft) extras.push(t('import.extra.draft'));
      if (row.collector === 'will_set') extras.push(t('import.extra.will_set'));
      if (row.collector === 'already_set') extras.push(t('import.extra.already_set'));
      if (row.collector === 'partly_set') extras.push(t('import.extra.partly_set'));
      return `<tr>
        <td class="inl">${tick}</td>
        <td class="inl"><span class="name">${esc(row.name)}</span><span class="sub${needs ? ' sub-warn' : ''}">${esc(ROW_STATE[row.state] || row.state)}</span></td>
        <td>${(row.fields || []).map((f) => fieldCell(row.slug, f)).join('')}
          ${row.reason ? `<span class="status-line">${esc(row.reason)}</span>` : ''}
          ${extras.length ? `<div class="imp-extra">${esc(extras.join('; '))}</div>` : ''}</td>
      </tr>`;
    }).join('');
    document.getElementById('import-rows').innerHTML = rows.length
      ? `<table class="s-table stack"><thead><tr><th style="width:36px"><span class="sr-only">${t('import.col.pick')}</span></th><th>${t('import.col.service')}</th><th>${t('import.col.settings')}</th></tr></thead><tbody>${body}</tbody></table>`
      : `<p class="status-line">${t('import.none')}</p>`;

    const skipped = preview.not_imported || [];
    document.getElementById('import-skipped').innerHTML = skipped.length
      ? `<details class="mini-disc"><summary>${t('import.not_imported')} <span class="count">${skipped.length}</span></summary><ul class="skipped">${skipped.map((s) => `<li><code>${esc(s.key)}</code>: ${esc(s.reason)}</li>`).join('')}</ul></details>`
      : '';
    document.getElementById('import-preview').hidden = false;
    document.getElementById('import-step2-wait').hidden = true;
    updateApplyButton();
    setTrack(2);
  }

  // Each check is numbered when it starts: an older answer never replaces a newer one.
  let previewSeq = 0;

  // Another file, pasted text or tool makes the shown preview stale: Save
  // must not send the files it was made from, nor may a check still on its
  // way draw it again.
  function dropPreview() {
    ++previewSeq;
    lastRequest = null;
    setStatus('import-status', '');
    setStatus('import-apply-status', '');
    document.getElementById('import-preview').hidden = true;
    document.getElementById('import-step2-wait').hidden = false;
    setTrack(1);
  }

  window.importPreview = async function importPreview() {
    const seq = ++previewSeq;
    setStatus('import-status', '');
    setStatus('import-apply-status', '');
    // A failed preview must not leave the earlier files ready to save.
    lastRequest = null;
    document.getElementById('import-preview').hidden = true;
    document.getElementById('import-step2-wait').hidden = false;
    setTrack(1);
    let files;
    try {
      files = await readFiles();
    } catch (err) {
      if (seq === previewSeq) setStatus('import-status', err.message);
      return;
    }
    if (seq !== previewSeq) return;
    setStatus('import-status', '');
    const source = document.getElementById('import-source').value;
    try {
      const preview = await CP.api('/api/import/preview', { method: 'POST', body: { source, files } });
      if (seq !== previewSeq) return;
      lastRequest = { source: preview.source, files };
      renderPreview(preview);
    } catch (err) {
      if (seq === previewSeq) setStatus('import-status', err.message);
    }
  };

  window.importApply = async function importApply() {
    if (applyPending) return;
    if (!lastRequest) {
      setStatus('import-apply-status', t('import.apply.check_first'));
      return;
    }
    const slugs = Array.from(document.querySelectorAll('.import-pick:checked')).map((el) => el.dataset.importSlug);
    if (!slugs.length) {
      setStatus('import-apply-status', t('import.apply.tick'));
      return;
    }
    const extra = {};
    for (const input of document.querySelectorAll('.import-extra')) {
      const slug = input.dataset.importSlug;
      if (!slugs.includes(slug) || !input.value.trim()) continue;
      if (!input.checkValidity()) {
        input.reportValidity();
        return;
      }
      (extra[slug] ||= {})[input.dataset.importKey] = input.value.trim();
    }
    // A newer preview can replace this one while the request runs. The drafts
    // still refresh, but this apply's status and step belong to its own preview.
    const sent = lastRequest;
    applyPending = true;
    updateApplyButton();
    setStatus('import-apply-status', '');
    try {
      const res = await CP.api('/api/import/apply', { method: 'POST', body: { ...sent, slugs, extra } });
      CP.toast(t('import.apply.imported', { n: res.saved.length }), 'success');
      await loadDrafts();
      // Logins the import stored change the collector cards and the overview.
      if ((res.collectors_set || []).length) CP.loadCollectors();
      if (sent !== lastRequest) return;
      setStatus('import-apply-status', t('import.apply.saved', { n: res.saved.length }));
      if (res.saved.length) setTrack(3);
    } catch (err) {
      if (sent === lastRequest) setStatus('import-apply-status', err.message);
      // A failed apply can still have stored drafts or logins before it failed.
      loadDrafts();
      CP.loadCollectors();
    } finally {
      applyPending = false;
      updateApplyButton();
    }
  };

  function chosenWorkers() {
    return Array.from(document.querySelectorAll('.import-worker:checked'), el => {
      const id = el.dataset.wid;
      const worker = workers.find(w => String(w.id) === id);
      return { id, name: worker?.name || id };
    });
  }

  function updateDeployAll() {
    const button = document.getElementById('import-deploy-all');
    if (!button) return;
    const n = document.querySelectorAll('[data-import-draft]').length;
    const boxes = chosenWorkers().length;
    // Before a box is ticked there is no count to give.
    button.textContent = boxes ? t('import.drafts.deploy_all_n', { n, boxes }) : t('import.drafts.deploy_all');
  }

  // Targets keep the box IDs and names from the click. A batch has already run preflight.
  async function deploySlug(slug, targets = chosenWorkers(), completed = null) {
    if (!targets.length) {
      CP.toast(t('import.deploy.tick'), 'warning');
      return false;
    }
    if (!completed && !await CP.confirmPreflight(slug, targets.map(w => w.id))) return false;
    let ok = 0;
    for (const { id, name } of targets) {
      try {
        // The deploy checks current fleet state, which can change after preflight.
        const promptContext = completed?.length ? t('import.deploy.completed', { targets: completed.join('\n') }) : '';
        const res = await CP.api(`/api/import/drafts/${encodeURIComponent(slug)}/deploy?worker_id=${encodeURIComponent(id)}`, {
          method: 'POST', body: {}, promptContext,
        });
        ok++;
        if (completed) completed.push(t('import.deploy.completed_target', { slug, worker: name }));
        const link = res && res.device_link;
        // Registered means CashPilot already added the device to the account.
        if (link && link.url && !link.registered) {
          const id = link.id ? ` ${t('import.deploy.device_id', { id: link.id })}` : '';
          CP.toast(`${slug}: ${link.steps}${id} ${link.url}`, 'warning');
        }
      } catch (err) {
        CP.toast(t('import.deploy.failed', { slug, worker: name, error: err.message }), 'error');
      }
    }
    if (ok) CP.toast(t('import.deploy.done', { slug, n: ok }), 'success');
    return ok > 0;
  }

  window.importDeploy = (slug) => deploySlug(slug);

  // The boxes and the drafts are read once, at the click, and every preflight
  // is answered before the first deploy. A tick changed or a list redrawn
  // during the run then cannot change where the later drafts go.
  window.importDeployAll = async function importDeployAll() {
    const targets = chosenWorkers();
    if (!targets.length) {
      CP.toast(t('import.deploy.tick'), 'warning');
      return;
    }
    const slugs = Array.from(document.querySelectorAll('[data-import-draft]'), (el) => el.dataset.importDraft);
    const ids = targets.map(w => w.id);
    const go = [];
    for (const slug of slugs) {
      if (await CP.confirmPreflight(slug, ids)) go.push(slug);
    }
    const completed = [];
    for (const slug of go) await deploySlug(slug, targets, completed);
  };

  window.importForget = async function importForget(slug) {
    const row = document.querySelector(`[data-import-draft="${CSS.escape(slug)}"]`);
    const asked = await CP.inlineConfirm(row, { title: t('import.forget.confirm', { slug }), ok: t('import.drafts.forget') });
    if (!asked) return;
    try {
      await CP.api(`/api/import/drafts/${encodeURIComponent(slug)}`, { method: 'DELETE' });
      // There is no undo; say the one way back, re-importing the same file.
      CP.toast(t('import.forget.done', { slug }), 'success');
      await loadDrafts();
    } catch (err) {
      CP.toast(err.message, 'error');
    }
  };

  async function loadDrafts() {
    const seq = ++draftsSeq;
    const box = document.getElementById('import-drafts-body');
    let drafts, loadedWorkers;
    try {
      [drafts, loadedWorkers] = await Promise.all([CP.api('/api/import/drafts'), CP.api('/api/workers').catch(() => [])]);
    } catch (err) {
      if (seq === draftsSeq) {
        CP.settingsNote('drafts', null);
        box.innerHTML = `<p class="text-fail">${esc(err.message)}</p>`;
      }
      return;
    }
    if (seq !== draftsSeq) return;
    workers = loadedWorkers || [];
    CP.settingsNote('drafts', drafts.length);
    if (!drafts.length) {
      box.innerHTML = `<p class="block-empty">${t('import.drafts.none')}</p>`;
      return;
    }
    const online = workers.filter((w) => w.status === 'online');
    const picker = online.length
      ? online.map((w) => `<label class="check"><input type="checkbox" class="import-worker" data-wid="${esc(w.id)}"> ${esc(w.name)}</label>`).join('')
      : `<span class="status-line">${t('import.drafts.no_workers')}</span>`;
    const list = drafts.map((d) => `<li data-import-draft="${esc(d.slug)}">
        <div><span class="nm">${esc(d.name)}</span><span class="meta">${t('import.drafts.meta', { source: esc(d.source), at: esc(d.imported_at), keys: esc(d.keys.join(', ')) })}</span></div>
        <div class="grp"><button class="btn btn-secondary btn-sm" data-action="importDeploy" data-a1="${esc(d.slug)}">${t('import.drafts.deploy')}</button>
        <button class="btn btn-ghost btn-sm" data-action="importForget" data-a1="${esc(d.slug)}">${t('import.drafts.forget')}</button></div>
      </li>`).join('');
    box.innerHTML = `<p class="callout callout-warn">${t('import.drafts.stop_html')}</p>
      <div class="worker-ticks"><span class="form-label">${t('import.drafts.deploy_to')}</span>${picker}</div>
      <ul class="drafts">${list}</ul>
      <div class="s-foot"><button class="btn btn-primary" id="import-deploy-all" data-action="importDeployAll"></button></div>`;
    updateDeployAll();
  }

  document.addEventListener('change', (e) => {
    if (e.target.closest('.import-pick')) updateApplyButton();
    if (e.target.closest('.import-worker')) updateDeployAll();
    if (e.target.closest('#import-files, #import-source')) dropPreview();
  });
  document.addEventListener('input', (e) => {
    if (e.target.closest('#import-paste')) dropPreview();
  });
  document.addEventListener('DOMContentLoaded', loadDrafts);
})();
