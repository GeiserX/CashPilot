// The resource-use charts keep room on the right for a day label near the edge.
import { expect, test } from 'bun:test';
import { APP_JS, cut, lift, read } from './lib/web.ts';

test('half a day label fits on the right', () => {
  let config: any;
  lift(`const usageState = { step: 3600, days: 7 }; const usageHourTitle = () => ''; const usageTick = () => '';
    ${cut(read(APP_JS), '  const usageCrosshair = {', '  function usageSetChart(')}`, ['usageChart'], {
    Chart: class { constructor(_canvas: unknown, given: unknown) { config = given; } },
    document: { getElementById: () => ({}), documentElement: {} },
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
  }).usageChart('usage-cpu', [{ label: 'CPU', color: '--series-1' }], (v: unknown) => v);
  // A monospace glyph is about 0.6 em wide; "Dec 1" is the widest label.
  const halfLabel = 5 * 0.6 * config.options.scales.x.ticks.font.size / 2;
  expect(config.options.layout.padding.right).toBeGreaterThanOrEqual(halfLabel);
});
