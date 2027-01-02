// The collectors on the Settings page keep what the person typed, and the page tells the truth.
import { describe, expect, test } from 'bun:test';
import { playImport } from './lib/import_page.ts';
import { playSettings } from './lib/settings_page.ts';

test('the DOM order matches the phone visual order', async () => {
  const out = await playSettings('cards_stay_in_source_order');
  expect(out.order).toEqual(['collector-alpha', 'collector-beta', 'collector-gamma', 'collector-delta']);
});

describe('saving one collector', () => {
  test('it keeps what was typed in the others', async () => {
    const out = await playSettings('save_keeps_the_other_cards');
    expect(out).toEqual({
      posted: [{ alpha_email: 'a@example.com' }], // only the saved card is sent
      alpha: 'a@example.com',
      beta: 'typed-but-not-saved',
      betaOpen: true,
      alphaInFold: false, // a saved collector moves out of Not set up
    });
  });

  test('what was typed survives the redraw after a failed save', async () => {
    expect((await playSettings('a_failed_save_keeps_what_was_typed')).alpha).toBe('typed@example.com');
  });

  test('another card\'s redraw leaves a pending save alone', async () => {
    const out = await playSettings('a_pending_save_keeps_its_card_through_another_redraw');
    // Without that redraw this test proves nothing.
    expect(out.redrawn).toEqual({ betaDefault: 'b@example.com', alphaReplaced: true });
    expect(out.during).toBe('typed@example.com');
    expect(out.after).toBe('typed@example.com');
  });

  test('an edit made after the save stays', async () => {
    const out = await playSettings('an_edit_after_a_dropped_refresh_stays');
    expect(out.alpha).toBe('original@example.com');
    expect(out.secret).toBe(''); // a saved secret must not stay on screen
  });

  test('an accepted password clears even when the refresh fails', async () => {
    expect(await playSettings('accepted_password_clears_even_when_refresh_fails')).toEqual({
      afterPost: '', afterRefreshFail: '', afterPostOkWithEdit: 'secret-3', afterPostFail: 'secret-4',
    });
  });
});

describe('a refresh after a save', () => {
  test('a list that fails keeps every card and what was typed', async () => {
    const out = await playSettings('a_list_that_fails_on_refresh_keeps_the_cards');
    expect(out.cards).toBe(2);
    expect(out.failText).toBe(false);
    expect(out.beta).toBe('typed-but-not-saved');
    expect(out.toasts).toContain('error');
  });

  test('an older answer never draws over a newer one', async () => {
    // The older refresh would put back Beta's old value, and saving Beta again would send it.
    expect(await playSettings('an_older_refresh_never_draws_over_a_newer_one'))
      .toEqual({ alpha: 'a@example.com', beta: 'b@example.com', betaDefault: 'b@example.com' });
  });

  test('an older health read never draws over a newer one', async () => {
    expect(await playSettings('an_older_health_read_never_draws_over_a_newer_one'))
      .toEqual({ body: 'newer', health: [['newer']] });
  });
});

describe('settings loads that overlap', () => {
  test('a failed load older than the cards leaves them', async () => {
    const out = await playSettings('a_late_failed_settings_load_leaves_the_newer_cards');
    expect(out.cards).toBe(2);
    expect(out.beta).toBe('typed-but-not-saved');
    expect(out.env).toContain('text-fail'); // the environment panel still says the load failed
    expect(out.nulled).toBe(0); // the newer collectors and health notes stand
  });

  test('an older load keeps the newer environment, and a current failure hides the store', async () => {
    const out = await playSettings('older_settings_load_cannot_overwrite_newer_env_and_failure_hides_store');
    expect(out.afterSecond.html).toContain('Timezone');
    expect(out.afterSecond.storeHidden).toBeFalsy();
    expect(out.afterStaleFail.html).toBe(out.afterSecond.html);
    expect(out.afterStaleFail.storeHidden).toBeFalsy();
    expect(out.afterStaleFail.env).not.toBeNull();
    expect(out.afterCurrentFail.html).toContain('text-fail');
    expect(out.afterCurrentFail.storeHidden).toBeTruthy();
    expect(out.afterCurrentFail.env).toBeNull();
  });

  test('the environment check reports failure and shows effective values', async () => {
    const out = await playSettings('env_checks_show_failure_and_use_effective_values');
    expect(out.waiting).toBeFalsy();
    expect(out.failed.env).toBeNull();
    expect(out.failed.html).toContain('Could not load settings');
    expect(out.done).toBeTruthy();
    expect(out.partial).toBeTruthy();
    expect(out.empty).toContain('No environment variable info available');
    expect(out.value).toContain('effective-zone');
    expect(out.value).not.toContain('stored-zone');
  });
});

describe('the bell poll', () => {
  test('each poll reaches the overview', async () => {
    const out = await playSettings('the_bell_poll_updates_the_overview');
    expect(out.seen).toEqual([[], ['alpha']]); // not the page-load alerts, and not the bell's forecasts
    expect(out.last).toBeNull(); // a failed poll is a failed check, not the last good answer
  });

  test('an older empty poll cannot clear a newer observed failure', async () => {
    const out = await playSettings('older_empty_alerts_arrive_after_a_collector_401');
    expect(out.bell).toContain('HTTP 401');
    expect(out.bell).not.toContain('All collectors healthy');
    expect(out.rows).toContain('1 collector failed its last run');
    expect(out.clear).toBe('');
  });

  test('an expiry forecast reaches both surfaces', async () => {
    const { before, forecast, forecastHref } = await playSettings('health_poll_follows_an_expiry_forecast');
    expect(before.clear).toContain('Nothing needs your attention');
    expect(before.bell).toContain('All collectors healthy');
    expect(forecast.clear).toBe('');
    expect(forecast.rows).toContain('alpha login expires soon');
    expect(forecastHref).toBeFalsy();
    expect(forecast.bell).toContain('Credential likely expires soon');
  });

  test('a failed health poll reaches both surfaces', async () => {
    const out = await playSettings('a_health_poll_failure_is_never_all_clear');
    expect(out.clear).toContain('Some checks could not load');
    expect(out.bell).toContain('Alerts unavailable');
  });

  test('a reader session does not ask for credential health', async () => {
    const out = await playSettings('a_reader_session_does_not_ask_for_credential_health');
    expect(out.healthAsked).toBe(0);
    expect(out.health).toEqual([]);
    expect(out.bell).not.toContain('Alerts unavailable');
    expect(out.bell).toContain('All collectors healthy');
  });

  test('a late poll cannot undo the health read after a save', async () => {
    const out = await playSettings('a_save_and_a_poll_apply_the_same_health_sequence');
    expect(out.bell).toContain('Credential likely expires soon');
    expect(out.rows).toContain('alpha login expires soon');
    expect(out.clear).toBe('');
  });

  test('an older poll draws while a newer one is pending', async () => {
    const { mid, end } = await playSettings('older_periodic_poll_commits_while_newer_poll_is_pending');
    expect(mid.bell).toContain('HTTP 401');
    expect(mid.rows).toContain('1 collector failed its last run');
    expect(end.bell).toContain('All collectors healthy');
    expect(end.clear).toContain('Nothing needs your attention');
  });

  test('an older answer is rejected after a newer dashboard draw', async () => {
    // The beaten answer is never drawn; the bell reads again and draws the
    // current one instead of waiting a poll.
    const out = await playSettings('older_bell_response_rejected_after_newer_dashboard_draw');
    expect(out.alertsNotes).toBe(1);
    expect(out.published).not.toContain('"platform":"stale"');
    expect(out.published).toStartWith('[{"collected":true');
    expect(out.bell).not.toContain('stale');
  });
});

describe('a cleared login', () => {
  test('its alert leaves the bell and the overview before the next poll', async () => {
    // F65: Settings reread only the cards after a clear, so the bell kept "Fix credential" until a poll.
    const out = await playSettings('a_cleared_login_leaves_the_bell_before_the_next_poll');
    const key = ['collector-problem', 'alpha'];
    expect(out.deleted).toEqual(['alpha']);
    expect(out.toasts.filter((toast: string[]) => toast[1] === 'error')).toEqual([]);
    expect(out.before.bell).toContain('HTTP 401 from alpha');
    expect(out.before.keys).toContainEqual(key);
    for (const state of [out.opened, out.after]) {
      expect(state.bell).not.toContain('HTTP 401 from alpha');
      expect(state.keys).not.toContainEqual(key);
    }
  });

  test('its password is emptied even when the refresh fails', async () => {
    const out = await playSettings('cleared_password_empties_even_when_refresh_fails');
    expect(out.afterDeleteFail).toBe('typed-1');
    expect(out.deleted).toEqual(['alpha']);
    expect(out.afterDelete).toBe('');
    expect(out.afterRefreshFail).toBe(''); // or Save would send the password the owner just cleared
    expect(out.emailAfterDeleteFail).toBe('a@example.com');
    expect(out.emailAfterRefreshFail).toBe(''); // Clear drops every field
    // The cards stay, but they may be out of date: the overview says a check failed.
    expect(out.cardKept).toBe(true);
    expect(out.collectorsIsNull).toBe(true);
    expect(out.clear).toContain('Some checks could not load');
  });

  test('a partly filled collector offers Clear, an empty one does not', async () => {
    const { html } = await playSettings('partial_collector_offers_clear_but_empty_omits_it');
    expect(html).toContain('data-action="clearServiceCredentials" data-a1="alpha"');
    expect(html).not.toContain('data-action="clearServiceCredentials" data-a1="beta"');
  });
});

describe('the update card', () => {
  test('a failed workers read is never "no worker"', async () => {
    expect((await playSettings('a_failed_workers_read_is_a_failed_check')).update).toEqual([null]);
  });

  test('an older empty workers read cannot hide a newer failure', async () => {
    const out = await playSettings('older_empty_workers_arrive_after_a_502');
    expect(out.update).toBeNull();
    expect(out.card).toContain('502');
  });

  test('an unknown release cannot give an all clear', async () => {
    const out = await playSettings('an_unknown_release_is_inconclusive');
    expect(out.status).toBe('Latest release not known');
    expect(out.clear).toBe(out.status);
    expect(out.idx).toBe(out.status);
    expect(out.withRows.rows).toBeTruthy();
    expect(out.withRows.clear).toBe('');
  });

  test('a late answer for the old box is dropped', async () => {
    expect(await playSettings('late_update_answer_is_dropped')).toEqual({ rendered: ['B'], updates: ['box-b'] });
  });

  test('the update waits for the new selection', async () => {
    const out = await playSettings('switching_boxes_disables_the_previous_update');
    expect(out.disabled).toBe(true);
    expect(out.posted).toEqual(['/api/update?worker_id=2']);
    expect(out.questions).toEqual([out.expected]);
  });
});

describe('the collector cards', () => {
  test('the last collection line waits for a collector to be set up', async () => {
    expect(await playSettings('no_last_collection_line_before_a_collector_is_set_up'))
      .toEqual({ none: '', one: 'Last collection less than a minute ago' });
  });

  test('expiry chips clear when the list is empty or the read fails', async () => {
    const out = await playSettings('expiry_chips_clear_when_health_is_empty_or_fails');
    expect(out.shown).toContain('CHIP');
    expect(out.empty).not.toContain('CHIP');
    expect(out.failed).not.toContain('CHIP');
    expect(out.cardHidden).toBe(true);
    expect(out.linkHidden).toBe(true);
  });

  test('a collector with only an optional value is set up', async () => {
    const out = await playSettings('optional_only_value_is_set_up');
    expect(out.storjInFold).toBe(false);
    expect(out.betaInFold).toBe(true);
    expect(out.html).toContain('<span class="badge badge-deployed">Configured</span>');
    expect(out.html).toContain('data-action="clearServiceCredentials" data-a1="storj"');
  });

  test('an imported login says it waits and when collection starts', async () => {
    const { html } = await playSettings('an_imported_login_says_when_collection_starts');
    const [alpha, beta, ...rest] = html.split('id="collector-beta"');
    expect(rest).toEqual([]);
    expect(alpha).toContain('<span class="badge badge-warning">Imported, waiting</span>');
    expect(alpha).not.toContain('Configured');
    expect(alpha).toContain('Collection starts when you deploy Alpha or press Save here.');
    expect(beta).toContain('<span class="badge badge-deployed">Configured</span>');
    expect(beta).not.toContain('Collection starts');
  });

  test('an optional value cannot replace a required one', async () => {
    const out = await playSettings('missing_required_value_with_optional_value_set');
    expect(out.html).toContain('>Incomplete</span>');
    expect(out.rows).toContain('collector-setup');
    expect(out.rows).not.toContain('first-collection');
    expect(out.last).toBe('');
  });

  test('a refresh restores open and closed hints', async () => {
    expect(await playSettings('collector_hints_keep_both_disclosure_states'))
      .toEqual({ before: [false, true], after: [true, false] });
  });

  test('a list that did not load is not an empty list', async () => {
    const out = await playSettings('meta_failure_is_said');
    expect(out.html).toContain('text-fail');
    expect(out.html).toContain('Could not load settings');
    expect(out.note).toEqual(['collectors', null]);
  });

  test('an incomplete collector is never counted as in order', async () => {
    const { onlyPartial, partialAndSet } = await playSettings('incomplete_collector_is_not_in_order');
    expect(onlyPartial.rows).toContain('collector-setup'); // the attention row still asks to finish it
    expect(onlyPartial.fine.join('\n')).not.toContain('services set up');
    expect(partialAndSet.fine).toContain('1 of 2 services set up');
  });

  test('the fleet repair link reports a failed list and tries again', async () => {
    const out = await playSettings('fleet_repair_link_reports_meta_failure_and_retries');
    expect(out.afterFail.toasts.map((toast: string[]) => toast[1])).toContain('error');
    expect(out.afterFail.href).toBe('');
    expect(out.afterUnknown).toBe('');
    expect(out.afterRetry).toBe('/settings#collector-alpha');
  });
});

describe('the inline confirmation', () => {
  test('it gives focus back only to an opener still on the page', async () => {
    expect(await playSettings('inline_confirm_restores_focus_on_cancel_only_when_connected'))
      .toEqual({ connectedFocus: 1, staleFocus: 0 });
  });

  test('it cancels when its holder is removed', async () => {
    expect(await playSettings('detached_inline_confirmation_is_cancelled'))
      .toEqual({ cancelled: false, confirmed: true, disconnected: true });
  });
});

test('a failed check is said and never green', async () => {
  const { no_rows: alone, rows: beside } = await playSettings('a_failed_check_is_never_all_clear');
  expect(alone).toMatchObject({
    clearHidden: false,
    clear: 'Some checks could not load (Credential encryption key). Reload the page to try again.',
    partialMark: true,
    idx: 'Some checks failed',
    bar: 'Some checks failed',
  });
  expect(alone.idxClass).toContain('warn');
  expect(beside.clearHidden).toBe(false); // said beside the rows too
  expect(beside.clear).toBe('Some checks could not load (Device ids). Reload the page to try again.');
});

describe('an import', () => {
  test('one that stores logins refreshes the collectors', async () => {
    expect(await playImport(['alpha'])).toMatchObject({ status: 'Saved 1 service.', refreshed: ['collectors'] });
  });

  test('one with no logins leaves them', async () => {
    expect(await playImport([])).toMatchObject({ status: 'Saved 1 service.', refreshed: [] });
  });

  test('Save runs once at a time, and a new selection keeps its result', async () => {
    const out = await playImport('apply_pending');
    expect(out).toMatchObject({ applyCalls: 1, disabled: true, restored: true, status: 'Saved 1 service.' });
    expect(out.reason).toContain('needs a value first');
  });

  test('only the newest draft read updates the page', async () => {
    const out = await playImport('draft_race');
    expect(out.draftNotes).toEqual([1, null]);
    expect(out.afterFailure).toContain('latest-draft');
    expect(out.html).toBe(out.afterFailure);
    expect(out.failed).toContain('current failure');
  });

  test('a deploy keeps target names when the refresh cannot read the workers', async () => {
    const out = await playImport('deploy_names');
    expect(out.toasts.join('\n')).toContain('beta on worker Example box: deploy failed');
    expect(out.prompts[0]).toContain('alpha on Example box');
  });

  test('an older preview never replaces a newer one', async () => {
    expect((await playImport('preview_race')).applied).toBe('sample-2');
  });

  test('Deploy all reads the boxes once and asks first', async () => {
    expect((await playImport('deploy_all')).events)
      .toEqual(['ask alpha 1', 'ask beta 1', 'deploy alpha 1', 'deploy beta 1']);
  });

  test('a deploy-time identity question names what already deployed', async () => {
    const out = await playImport('deploy_conflict');
    expect(out.events).toEqual(['ask alpha 1', 'ask beta 1', 'deploy alpha 1', 'confirm beta', 'deploy beta 1']);
    expect(out.prompts).toHaveLength(1);
    for (const part of ['Already deployed in this batch', 'alpha on ', 'Device id is already in use']) {
      expect(out.prompts[0]).toContain(part);
    }
  });

  test('a failed Save still refreshes', async () => {
    // The server can store drafts or logins before it fails.
    expect(await playImport('fail')).toEqual({ status: '500', refreshed: ['collectors'], drafts: 1 });
  });
});
