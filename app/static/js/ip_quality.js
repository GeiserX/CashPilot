/* ============================================================
   CashPilotClub — IP quality per egress (docs/ip-quality.md)

   CPIpScore.badge(score) draws the verdict badge the Fleet page puts next to
   each box's public IP and each proxy's exit. On Settings, the same file
   draws the IP checks section (#ip-checks-body): the mode, the lists and the
   online services. The server side is app/ip_quality.py.
   ============================================================ */

(() => {
  'use strict';

  const esc = (v) => String(v == null ? '' : v).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const VERDICT_CLASS = { good: 'flag-ok', poor: 'flag-warn' };
  const REASONS = [
    'residential_asn', 'residential', 'mobile', 'business', 'hosting_list', 'hosting_remote', 'hosting_guess',
    'worker_says_hosting', 'worker_says_residential', 'vpn', 'proxy', 'tor_exit', 'drop_listed', 'ipsum_listed',
    'abuse_reported', 'high_risk', 'no_data',
  ];
  const ONLINE = { proxycheck: 'proxycheck.io', ipapi_is: 'api.ipapi.is', abuseipdb: 'api.abuseipdb.com', custom_url: null };

  // The word on the badge: what the address is, the strongest finding first.
  function kind(score) {
    const f = score.flags || {};
    if (f.tor) return t('ipq.type.tor');
    if (f.vpn) return t('ipq.type.vpn');
    if (f.proxy) return t('ipq.type.proxy');
    return t(`ipq.type.${score.ip_type || 'unknown'}`); // i18n-keys: ipq.type.residential, ipq.type.mobile, ipq.type.business, ipq.type.hosting, ipq.type.unknown
  }

  function title(score) {
    const lines = [];
    const verdict = t(`ipq.verdict.${score.verdict}`); // i18n-keys: ipq.verdict.good, ipq.verdict.fair, ipq.verdict.poor, ipq.verdict.unknown
    lines.push(score.score == null ? t('ipq.tip.unknown') : t('ipq.tip.score', { score: score.score, verdict }));
    for (const r of score.reasons || []) {
      if (REASONS.includes(r)) lines.push('• ' + t(`ipq.reason.${r}`)); // i18n-keys: ipq.reason.residential_asn, ipq.reason.residential, ipq.reason.mobile, ipq.reason.business, ipq.reason.hosting_list, ipq.reason.hosting_remote, ipq.reason.hosting_guess, ipq.reason.worker_says_hosting, ipq.reason.worker_says_residential, ipq.reason.vpn, ipq.reason.proxy, ipq.reason.tor_exit, ipq.reason.drop_listed, ipq.reason.ipsum_listed, ipq.reason.abuse_reported, ipq.reason.high_risk, ipq.reason.no_data
    }
    if (score.asn) lines.push(t('ipq.tip.asn', { number: score.asn.number, name: score.asn.name || '', country: score.asn.country || '?' }));
    const online = (score.sources || []).filter((s) => s.id in ONLINE && s.ok).map((s) => ONLINE[s.id] || t('ipq.tip.custom'));
    lines.push(online.length ? t('ipq.tip.online', { sources: online.join(', ') }) : t('ipq.tip.local'));
    if (score.state === 'pending') lines.push(t('ipq.tip.pending'));
    return lines.join('\n');
  }

  // The badge, or '' when there is nothing to show: checks off, a private
  // address, or no score at all from an older server.
  function badge(score) {
    if (!score || typeof score !== 'object' || score.state === 'off' || score.state === 'not_public' || !score.verdict) return '';
    const cls = VERDICT_CLASS[score.verdict] || '';
    const text = score.verdict === 'unknown'
      ? t('ipq.badge_unknown')
      : t('ipq.badge', { type: kind(score), verdict: t(`ipq.verdict.${score.verdict}`) }); // i18n-keys: ipq.verdict.good, ipq.verdict.fair, ipq.verdict.poor
    // A disclosure, not a bare title: a phone has no hover, so a tap opens the
    // same lines under the badge. The title stays for a mouse.
    const why = esc(title(score));
    return `<details class="ipq-disc"><summary class="flag ipq${cls ? ' ' + cls : ''}" data-ipq="${esc(score.verdict)}" title="${why}">${esc(text)}</summary>`
      + `<div class="ipq-why">${why}</div></details>`;
  }

  globalThis.CPIpScore = { badge, title };

  // ------------------------------------------------------------------
  // Settings → IP checks
  // ------------------------------------------------------------------

  const root = typeof document !== 'undefined' ? document.getElementById('ip-checks-body') : null;
  if (!root) return;
  const MODES = ['off', 'local', 'online'];
  const KEYS = { proxycheck: 'ip_checks_proxycheck_api_key', ipapi_is: 'ip_checks_ipapi_api_key', abuseipdb: 'ip_checks_abuseipdb_api_key' };
  let state = null;

  function age(seconds) {
    if (seconds == null) return '';
    if (seconds < 3600) return t('settings.ip_checks.age_minutes', { n: Math.max(1, Math.round(seconds / 60)) });
    if (seconds < 172800) return t('settings.ip_checks.age_hours', { n: Math.round(seconds / 3600) });
    return t('settings.ip_checks.age_days', { n: Math.round(seconds / 86400) });
  }

  function listRows(s) {
    const rows = [{ id: 'network', present: s.network_table.present, rows: s.network_table.rows, age_seconds: s.network_table.age_seconds }]
      .concat(s.lists);
    return rows.map((l) => {
      const name = t(`settings.ip_checks.list.${l.id}`); // i18n-keys: settings.ip_checks.list.network, settings.ip_checks.list.dc, settings.ip_checks.list.dc_asn, settings.ip_checks.list.vpn, settings.ip_checks.list.vpn_asn, settings.ip_checks.list.tor, settings.ip_checks.list.drop, settings.ip_checks.list.drop_asn, settings.ip_checks.list.ipsum
      const when = age(l.age_seconds);
      const what = !l.present ? t('settings.ip_checks.list_missing')
        : [t('settings.ip_checks.list_rows', { n: l.rows == null ? 0 : l.rows }), when].filter(Boolean).join(', ');
      return `<li><span>${esc(name)}</span> <span class="muted">${esc(what)}</span></li>`;
    }).join('');
  }

  function sourceRows(s) {
    return s.sources.map((src) => {
      const usage = src.daily_cap
        ? t('settings.ip_checks.source_use', { used: src.used_today, cap: src.daily_cap })
        : t('settings.ip_checks.key_required');
      const paused = src.paused_for > 0 ? ` <span class="text-warn">${esc(t('settings.ip_checks.paused', { minutes: Math.ceil(src.paused_for / 60) }))}</span>` : '';
      const id = `ipq-key-${src.id}`;
      const saved = src.key_set
        ? `<span class="muted">${esc(t('settings.ip_checks.key_set'))}</span> <button type="button" class="btn btn-ghost btn-sm" data-ipq-clear="${esc(src.id)}">${esc(t('settings.ip_checks.key_remove'))}</button>`
        : '';
      return `<li class="ipq-source">
        <div><strong>${esc(src.host)}</strong> <span class="muted">${esc(usage)}</span>${paused}</div>
        <label class="form-label" for="${id}">${esc(t('settings.ip_checks.key_label', { host: src.host }))}</label>
        <input class="form-input form-input-sm" type="password" autocomplete="off" id="${id}" data-ipq-key="${esc(src.id)}" placeholder="${esc(src.key_set ? '••••••••' : '')}">
        ${saved}
      </li>`;
    }).join('');
  }

  // The mode on the section's chip and in the index, like the other sections' status.
  function chip(mode) {
    const tone = mode === 'off' ? 'chip-muted' : 'chip-ok';
    const text = t(`settings.ip_checks.mode.${mode}`); // i18n-keys: settings.ip_checks.mode.off, settings.ip_checks.mode.local, settings.ip_checks.mode.online
    const head = document.getElementById('ipq-chip');
    if (head) head.innerHTML = `<span class="s-chip ${tone}">${esc(text)}</span>`;
    const idx = document.getElementById('ipq-idx-status');
    if (idx) { idx.textContent = text; idx.className = `idx-s${mode === 'local' ? ' ok' : ''}`; }
  }

  function render() {
    const s = state;
    chip(s.mode);
    const radios = MODES.map((m) => `<label class="ipq-mode"><input type="radio" name="ipq-mode" value="${m}"${s.mode === m ? ' checked' : ''}${s.mode_from_env ? ' disabled' : ''}>
        <span><strong>${esc(t(`settings.ip_checks.mode.${m}`))}</strong><br><span class="muted">${esc(t(`settings.ip_checks.mode.${m}_help`))}</span></span></label>`).join(''); // i18n-keys: settings.ip_checks.mode.off, settings.ip_checks.mode.local, settings.ip_checks.mode.online, settings.ip_checks.mode.off_help, settings.ip_checks.mode.local_help, settings.ip_checks.mode.online_help
    root.innerHTML = `
      <fieldset class="ipq-modes"><legend class="sr-only">${esc(t('settings.ip_checks.title'))}</legend>${radios}</fieldset>
      ${s.mode_from_env ? `<p class="muted">${esc(t('settings.ip_checks.env_locked'))}</p>` : ''}
      ${s.custom_host ? `<p class="muted">${esc(t('settings.ip_checks.custom', { host: s.custom_host }))}</p>` : ''}
      <h3 class="s-sub">${esc(t('settings.ip_checks.lists'))}</h3>
      <ul class="ipq-lists">${listRows(s)}</ul>
      <h3 class="s-sub">${esc(t('settings.ip_checks.sources'))}</h3>
      <p class="muted">${esc(t('settings.ip_checks.sources_help'))}</p>
      <ul class="ipq-sources">${sourceRows(s)}</ul>
      <button type="button" class="btn btn-primary btn-sm" data-ipq-save>${esc(t('settings.ip_checks.save'))}</button>
      <p class="muted" data-ipq-error hidden></p>`;
  }

  function snapshotDrafts(submitted) {
    const drafts = { mode: null, keys: {} };
    const picked = root.querySelector('input[name="ipq-mode"]:checked');
    if (picked) {
      const savedMode = submitted && 'ip_checks' in submitted ? submitted.ip_checks : (state && state.mode);
      if (picked.value !== savedMode) drafts.mode = picked.value;
    }
    for (const input of root.querySelectorAll('[data-ipq-key]')) {
      const sid = input.getAttribute('data-ipq-key');
      const val = String(input.value || '');
      if (!val) continue;
      const cfgKey = KEYS[sid];
      // Keep any key input not part of this save, or edited while the save was pending.
      if (!submitted || !(cfgKey in submitted) || val.trim() !== String(submitted[cfgKey] || '').trim()) {
        drafts.keys[sid] = val;
      }
    }
    return drafts;
  }

  function restoreDrafts(drafts) {
    if (!drafts) return;
    if (drafts.mode && state && !state.mode_from_env) {
      const radio = root.querySelector(`input[name="ipq-mode"][value="${drafts.mode}"]`);
      if (radio) radio.checked = true;
    }
    for (const input of root.querySelectorAll('[data-ipq-key]')) {
      const sid = input.getAttribute('data-ipq-key');
      if (sid in drafts.keys) input.value = drafts.keys[sid];
    }
  }

  async function load(submitted) {
    try {
      const next = await CP.api('/api/ip-checks');
      const drafts = submitted ? snapshotDrafts(submitted) : null;
      state = next;
      render();
      restoreDrafts(drafts);
    } catch (err) {
      root.innerHTML = `<p class="text-warn">${esc(t('settings.ip_checks.load_failed'))}</p>`;
    }
  }

  async function save(data) {
    const line = root.querySelector('[data-ipq-error]');
    try {
      await CP.api('/api/config', { method: 'POST', body: { data } });
      CP.toast(t('settings.ip_checks.saved'), 'success');
      await load(data);
    } catch (err) {
      if (line) { line.hidden = false; line.textContent = (err && err.message) || t('settings.ip_checks.save_failed'); }
    }
  }

  root.addEventListener('click', (ev) => {
    const target = ev.target;
    if (!target || !target.closest) return;
    if (target.closest('[data-ipq-save]')) {
      const data = {};
      const picked = root.querySelector('input[name="ipq-mode"]:checked');
      if (picked && !state.mode_from_env) data.ip_checks = picked.value;
      for (const input of root.querySelectorAll('[data-ipq-key]')) {
        const value = String(input.value || '').trim();
        // An empty box keeps the saved key: the page never shows it, so empty is not a choice.
        if (value) data[KEYS[input.getAttribute('data-ipq-key')]] = value;
      }
      save(data);
      return;
    }
    const clear = target.closest('[data-ipq-clear]');
    if (clear) save({ [KEYS[clear.getAttribute('data-ipq-clear')]]: '' });
  });

  load();
})();
