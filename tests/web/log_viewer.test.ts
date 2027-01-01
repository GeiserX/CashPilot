// The log viewer's line splitter and title.
//
// Docker puts an RFC 3339 time in nanoseconds before every line, which is often
// longer than the message, so the viewer shows it short, in local time.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, inZone, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);
const { logEntries } = lift(cut(src, '  const LOG_TIME = ', '  // The text each viewer shows'), ['logEntries']);
const entries = (text: string, now = '2026-11-24T18:00:00Z') =>
  inZone('Europe/Madrid', () => logEntries(text, new Date(now)));

const LOGS = '2026-11-24T15:52:39.534636172Z time="2026-11-24T15:52:39Z" level=info msg="proxy connected"\n'
  + '2026-11-24T15:52:40.000000001Z   indented message\n';

describe('log lines', () => {
  test('today shows local time only, with the full stamp kept', () => {
    const { entries: [first, second], width } = entries(LOGS);
    expect(first).toMatchObject({
      shown: '16:52:39', stamp: '2026-11-24T15:52:39.534636172Z',
      message: 'time="2026-11-24T15:52:39Z" level=info msg="proxy connected"',
    });
    // Only the one space Docker adds is dropped; the message's own indent stays.
    expect(second.message).toBe('  indented message');
    expect(width).toBe(8);
  });

  test('a line from another day dates every line', () => {
    const result = entries(`2026-11-23T20:00:00.1Z old\n${LOGS}`);
    expect(result.entries.map((e: any) => e.shown))
      .toEqual(['2026-11-23 21:00:00', '2026-11-24 16:52:39', '2026-11-24 16:52:40']);
    expect(result.width).toBe(19);
  });

  test('a date that is today in UTC but not locally is dated', () => {
    // 23:30 UTC on the 24th is the 25th in Madrid; "today" there is the 24th.
    expect(entries('2026-11-24T23:30:00Z late\n', '2026-11-24T12:00:00Z').entries[0].shown).toBe('2026-11-25 00:30:00');
  });

  test('lines without a stamp pass through whole', () => {
    const result = entries('Error loading logs: nope\n\tat frame\r\n');
    expect(result.entries.map((e: any) => [e.shown, e.message])).toEqual([['', 'Error loading logs: nope'], ['', '\tat frame']]);
    expect(result.width).toBe(0);
  });

  test('offsets and seconds without a fraction are read', () => {
    expect(entries('2026-11-24T10:00:05+02:00 x\n').entries[0]).toMatchObject({ shown: '09:00:05', message: 'x' });
  });

  test('an impossible time is left as text', () => {
    expect(entries('2026-13-45T99:99:99Z broken\n').entries[0])
      .toMatchObject({ shown: '', message: '2026-13-45T99:99:99Z broken' });
  });
});

test('the title names the service, the worker and the copy', () => {
  const { logsTitle } = lift(cut(src, '  function logsTitle(', '  async function viewLogs('), ['logsTitle'], { t });
  expect(logsTitle('honeygain', null, null)).toBe('Logs: honeygain');
  expect(logsTitle('honeygain', 3, null)).toBe('Logs: honeygain (worker #3)');
  expect(logsTitle('honeygain', 3, '1')).toBe('Logs: honeygain (worker #3)');
  expect(logsTitle('honeygain', 1234, '2')).toBe('Logs: honeygain (worker #1234, copy 2)');
});
