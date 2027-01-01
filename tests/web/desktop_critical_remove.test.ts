// Removing a service with its data from a Desktop never asks for a delete the Desktop refuses.
//
// CashPilot Desktop deletes a node identity or wallet only on that computer and
// refuses that delete from the server whatever the password. The server still
// asked the owner to review the volumes and type the password, then showed the
// refusal as if the password was wrong.
import { describe, expect, test } from 'bun:test';
import { APP_JS, functionSource, lift, read, t } from './lib/web.ts';

const CODE = ['isDesktopWorker', '_desktopKeepsCriticalData', 'removeService']
  .map(name => functionSource(read(APP_JS), name)).join('\n');

/** Presses Remove. The box answers `first`, then critical_volume, unless it accepts. */
async function remove(desktop: boolean, { first = 'critical_volume', leftover = null as string | null, accepts = false } = {}) {
  const calls: string[] = [];
  const toasts: string[][] = [];
  await lift(CODE, ['removeService'], {
    t,
    _detailWorkers: [{ id: 5, name: 'mac', system_info: desktop ? { device_type: 'desktop' } : {} }],
    _isOwner: true,
    askConfirm: async () => true,
    toast: (message: string, kind: string) => toasts.push([message, kind]),
    _removeToast: () => calls.push('remove_toast'),
    refreshAccountLinks: () => calls.push('refresh_links'),
    openServiceDetail: (slug: string) => calls.push(`open:${slug}`),
    confirmCriticalVolumes: () => { calls.push('review'); return 'critical_set='; },
    api: async (path: string) => {
      calls.push(path);
      if (accepts) return { ok: true };
      const code = calls.length === 1 ? first : 'critical_volume';
      const refusal = code === 'restore_unfinished' ? { worker_id: 5, worker_name: 'mac' } : { blocked: [], critical_set: '' };
      throw Object.assign(new Error(code), { code, refusal });
    },
  }).removeService('proxybase', '5', 'mac', leftover);
  return { calls, toasts, allowed: calls.some(call => call.includes('allow_delete_critical=true')) };
}
const DELETE = '/api/services/proxybase?worker_id=5&delete_volumes=true';

describe('a Desktop', () => {
  test('is not asked for a delete it refuses', async () => {
    const { calls, toasts } = await remove(true);
    expect(calls).toEqual([DELETE]);
    expect(toasts).toHaveLength(1);
    expect(toasts[0][1]).toBe('error');
    expect(toasts[0][0]).toContain('only on that computer');
    expect(toasts[0][0]).toContain('keep the data');
  });

  test('is not asked when a partial restore is deleted either', async () => {
    const { calls, toasts, allowed } = await remove(true, { first: 'restore_unfinished' });
    expect(calls[1]).toEndWith('&delete_volumes=true&only_if_restore_unfinished=true');
    expect(calls).not.toContain('review');
    expect(allowed).toBe(false);
    expect(toasts).toHaveLength(1);
    expect(toasts[0][1]).toBe('error');
    expect(toasts[0][0]).toContain('only on that computer');
    // Its own reason: a Remove that keeps the data is refused while a partial restore stays.
    expect(toasts[0][0]).toContain('partial restore');
    expect(toasts[0][0]).not.toContain('press Remove again');
  });

  test('a partial restore row gets the partial restore message', async () => {
    // That row sends only_if_restore_unfinished at once, so its first
    // critical_volume refusal is the partial restore's.
    const { calls, toasts } = await remove(true, { leftover: 'leftover' });
    expect(calls).toEqual([`${DELETE}&only_if_restore_unfinished=true`]);
    expect(toasts).toHaveLength(1);
    expect(toasts[0][1]).toBe('error');
    expect(toasts[0][0]).toContain('partial restore');
    expect(toasts[0][0]).not.toContain('press Remove again');
  });
});

describe('a server box', () => {
  test.each(['critical_volume', 'restore_unfinished'])('still reviews the volumes and asks: %s', async first => {
    const { calls, allowed } = await remove(false, { first });
    expect(calls).toContain('review');
    expect(allowed).toBe(true);
  });

  test('a remove that works refreshes the account links without an error', async () => {
    const { calls, toasts } = await remove(false, { accepts: true });
    expect(toasts).toEqual([]);
    expect(calls).toContain('refresh_links');
    expect(calls).toContain('open:proxybase');
  });
});
