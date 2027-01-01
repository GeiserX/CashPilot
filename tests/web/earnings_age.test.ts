// CashPilot-4g8s: a balance says how old it is.
//
// Every balance keeps its last reading, so a collector that stopped left a
// week-old balance on the Total card, the service row and the claim modal,
// looking exactly like a fresh one. The dashboard says "As of <day>" under the
// Total, and warns once that day is two or more days back; a stale row and the
// claim modal say when their balance was read.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, functionSource, inZone, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);
const { readingAge } = lift(cut(src, '  const STALE_READING_DAYS', '  function readingAge(')
  + functionSource(src, 'readingAge'), ['readingAge'], { t });
const NOW = Date.parse('2026-11-30T00:30:00Z');

test('the age counts UTC days, and two days is stale', () => {
  // The browser's own zone (UTC+14 here) must not shift the day count.
  const ages = inZone('Pacific/Kiritimati', () =>
    ['2026-11-30', '2026-11-29', '2026-11-28', '2026-11-23', 'nonsense', null].map(day => readingAge(day, NOW)));
  expect(ages.map(age => age && [age.days, age.stale]))
    .toEqual([[0, false], [1, false], [2, true], [7, true], null, null]);
});

describe('the Total card', () => {
  /** The note under the Total, through the real loadDashboardStats. */
  async function note(card: object) {
    const elements: any = {};
    const el = (id: string) => (elements[id] ||= {
      textContent: '', title: '', style: { display: 'none' }, classes: new Set(),
      classList: { toggle(c: string, on: boolean) { on ? elements[id].classes.add(c) : elements[id].classes.delete(c); } },
    });
    await lift(functionSource(src, 'loadDashboardStats'), ['loadDashboardStats'], {
      t, api: async () => card, document: { getElementById: el }, formatCurrency: (v: number) => `$${v}`,
      setTextContent: (id: string, text: string) => { el(id).textContent = text; }, setChangeIndicator() {},
      toast: (message: string) => { throw new Error(message); },
      readingAge: (day: string) => readingAge(day, NOW),
    }).loadDashboardStats();
    const shown = el('total-age-note');
    return { text: shown.textContent, shown: shown.style.display !== 'none', warn: shown.classes.has('stat-note-warn') };
  }

  test('a fresh total says "As of"', async () => {
    const fresh = await note({ has_readings: true, latest_reading: '2026-11-30' });
    expect(fresh).toMatchObject({ shown: true, warn: false });
    expect(fresh.text).toStartWith('As of ');
  });

  test('an old total warns with its age', async () => {
    expect(await note({ has_readings: true, latest_reading: '2026-11-23' }))
      .toEqual({ text: 'Newest reading is 7 days old', shown: true, warn: true });
  });

  test('no readings shows no age', async () => {
    expect((await note({ has_readings: false, latest_reading: null })).shown).toBe(false);
  });
});

test('a stale row and the claim modal read the age', () => {
  const row = functionSource(src, 'renderServiceRow');
  expect(row).toContain('readingAge(bk.last_updated)');
  expect(row.split('${ageLabel}')).toHaveLength(4);
  const claim = functionSource(src, 'openClaimModal');
  expect(claim).toContain('readingAge(svc.last_updated)');
  expect(claim).toContain('${ageSection}');
});
