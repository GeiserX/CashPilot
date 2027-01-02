// The HTML that one render function of the real app.js draws.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { APP_JS, read } from './web.ts';

const path = (p: string) => fileURLToPath(new URL(p, import.meta.url));

/** Calls `call(...args)` on a fake page. `api` maps a path to its answer. */
export function draw(call: string, args: unknown[], api: Record<string, unknown> = {}): string {
  const dir = mkdtempSync(join(tmpdir(), 'cashpilot-draw-'));
  try {
    const [app, cases, out] = ['app.js', 'cases.json', 'out.json'].map(name => join(dir, name));
    writeFileSync(app, read(APP_JS));
    writeFileSync(cases, JSON.stringify({ cases: [{ name: 'c', call, args, api }] }));
    const run = Bun.spawnSync([process.execPath, '--preload', path('../../../scripts/i18n_stub.mjs'),
      path('../../render_matrix_harness.cjs'), app, cases, out]);
    if (run.exitCode !== 0) throw new Error(run.stderr.toString().slice(-2000));
    const drawn = JSON.parse(readFileSync(out, 'utf8'));
    if (typeof drawn.c?.html !== 'string') throw new Error(JSON.stringify(drawn));
    return drawn.c.html;
  } finally {
    rmSync(dir, { recursive: true });
  }
}
