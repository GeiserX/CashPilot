// The files of the repository, for the checks of the Desktop app.
import { Glob } from 'bun';
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';

export const ROOT = new URL('../../', import.meta.url).pathname;
export const DESKTOP = 'rust/apps/desktop/';
export const SCREENS = `${DESKTOP}frontend/src/`;
export const LOCALES = `${SCREENS}locales/`;

export type Texts = Record<string, string>;

/** A file as text, by its path in the repository. Without the mark that Windows editors put first. */
export const read = (path: string) => readFileSync(ROOT + path, 'utf8').replace(/^\uFEFF/, '');
export const json = (path: string) => JSON.parse(read(path));

/** The files that match, in order. */
export const glob = (pattern: string) => [...new Glob(pattern).scanSync({ cwd: ROOT })].sort();

/** Tracked files and new ones that are not ignored. */
export function gitFiles(...paths: string[]): string[] {
  const { status, stdout } = spawnSync(
    'git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', ...paths],
    { cwd: ROOT, encoding: 'utf8', maxBuffer: 1 << 26 },
  );
  if (status !== 0) throw new Error('git ls-files failed');
  return [...new Set(stdout.split('\0'))].filter((path) => path && existsSync(ROOT + path));
}

/** The language of a file such as locales/de.json. */
export const language = (path: string) => path.split('/').pop()!.replace(/\.json$/, '');

/** All first groups of a regular expression with the flag g. */
export const groups = (text: string, pattern: RegExp) => [...text.matchAll(pattern)].map((found) => found[1]);
