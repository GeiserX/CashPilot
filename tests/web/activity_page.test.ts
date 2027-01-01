// The Activity page's own chip and detail-box id functions, from activity.html.
import { describe, expect, test } from 'bun:test';
import { cut, lift, read, t } from './lib/web.ts';

const { domId, chip, num } = lift(cut(read('templates/activity.html'), "'use strict';", 'function renderWorkers'),
  ['domId', 'chip', 'num'], { t });

describe('detail box ids', () => {
  test('two names never share an id', () => {
    expect(new Set(['a.b', 'a_b', 'a_002eb'].map(domId)).size).toBe(3);
  });

  test('ids are valid tokens, and plain names pass through', () => {
    expect(domId('x y/z_é')).toMatch(/^[A-Za-z0-9_-]+$/);
    expect(domId('cashpilot-myst2')).toBe('activity-detail-cashpilot-myst2');
  });
});

describe('host chips', () => {
  test('matched by cgroup says what it cannot see', () => {
    const html = chip('ok', ['cashpilot-mysterium'], 'host_cgroup');
    for (const words of ['matched by cgroup', 'TIME_WAIT', 'forwarded by the kernel']) expect(html).toContain(words);
  });

  test.each([['cgroup_v1', 'cgroup v2'], ['cgroup_missing', 'not found'], ['sock_diag_refused', 'refused'],
    ['kernel_no_cgroup_id', 'does not report']])('not attributable says why: %s', (reason, words) => {
    const html = chip('host_network', ['cashpilot-mysterium'], reason);
    expect(html).toContain('cannot be told apart');
    expect(html).toContain(words);
  });

  test('an unknown reason falls back to the plain chip', () => {
    const html = chip('host_network', ['x'], '<b>');
    expect(html).toContain('host network');
    expect(html).not.toContain('<b>');
  });

  test('unknown is a dash, not zero', () => {
    expect([num(null), num(0)]).toEqual(['—', '0']);
  });
});
