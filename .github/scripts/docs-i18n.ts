// Builds and checks the translated docs sites.
//
//   bun .github/scripts/docs-i18n.ts check
//   bun .github/scripts/docs-i18n.ts build [locale ...]
//   bun .github/scripts/docs-i18n.ts anchors <page.md>
//
// Run from the repository root. `build` and `anchors` need the English site in site/, and `build`
// needs the `python` that Zensical is installed in.
//
// Zensical gives a project one language: HTML allows one per document, and the theme takes its
// `lang`, `dir` and words from `theme.language`. So each locale is its own build:
//
//   - English stays the main build, at the current addresses.
//   - The other locales are the `extra.alternate` entries of zensical.toml, the language switcher
//     of the theme. Each one is built from a generated copy of docs/ into site/<locale>/.
//   - A page translated in docs/i18n/<locale>/<path>.md replaces the English page in that copy.
//     Every other page is the English page with a "not translated yet" note, so every link and
//     every page exists in every locale.
//   - A translated page stores the hash of the English page it was made from (`source_hash` in its
//     front matter). When the English page changes, the translation is stale: it still builds, with
//     a note that links the newer English page.
//
// `check` fails on a broken translation: no `source_hash`, no English page, a locale with no
// locale.toml, or a fresh page whose code blocks, inline code, link targets, counts or heading ids
// differ from the English page. Code and links are never translated, and referral links must stay
// byte for byte. Links into a page (`faq.md#some-heading`) use the English ids, so a translated
// heading keeps the English id with `{ #id }`. `anchors` prints them. Stale pages are listed, never
// an error.
//
// `build` compares the heading ids again on the built pages, so the way that `check` reads Markdown
// cannot drift from the way that Zensical does.
import { Glob } from 'bun';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const I18N = 'docs/i18n';
const WORK = 'build/docs-i18n';

// The language file of the theme, where its name differs from our code.
const THEME_LANGUAGE: Record<string, string> = { 'zh-Hans': 'zh', fil: 'tl' };

const COUNT = /(<!-- n:(\w+) -->)\d*(<!-- \/n -->)/g;
const HASH_LINE = /^source_hash:\s*["']?([0-9a-f]{12})["']?\s*$/m;
const FENCE = /^(\s*)(`{3,}|~{3,})(.*)$/;
const INLINE = /(`+)(.+?)\1/g;
const LINKS = [
  /\]\(\s*<?([^)\s>]+)/g, // [text](url) and ![alt](src)
  /(?:href|src)\s*=\s*["']([^"']+)["']/g, // raw HTML
  /<(https?:\/\/[^>\s]+)>/g, // <https://autolink>
  /^\s{0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s|$)/gm, // [ref]: url
];

/** A text file. Git on Windows can write its lines with \r\n. */
export const read = (path: string) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n');
const toml = (path: string) => Bun.TOML.parse(read(path)) as any;
const markdown = (folder: string) => (existsSync(folder) ? [...new Glob('**/*.md').scanSync({ cwd: folder })].sort() : []);

function fail(message: string): never {
  console.log(`ERROR ${message}`);
  process.exit(1);
}

/** The codes of the languages other than English. */
function locales(project: any): string[] {
  const codes = (project.extra?.alternate ?? []).map(({ lang }: any) => lang).filter((lang: string) => lang !== 'en');
  return codes.length ? codes : fail('zensical.toml: no extra.alternate entries besides English');
}

/** Every published English page, as a path in docs/ ('guides/grass.md'). */
function englishPages(project: any): string[] {
  const patterns = (project.exclude_docs ?? '').split('\n').map((line: string) => line.trim())
    .filter((line: string) => line && !line.startsWith('#'));
  // The forms that exclude_docs uses: a folder/, a name, and a name with *.
  const excluded = (page: string) => patterns.some((pattern: string) => {
    if (pattern.endsWith('/')) return `/${page}`.includes(`/${pattern}`);
    const name = new RegExp(`^${pattern.replaceAll('.', '\\.').replaceAll('*', '.*')}$`);
    return name.test(page) || name.test(page.split('/').pop()!);
  });
  return markdown('docs').filter((page) => !page.startsWith('i18n/') && !excluded(page));
}

/**
 * The hash next to a translation: the first 12 digits of the SHA-256 of the English page, without
 * the generated service counts. A catalog change rewrites those, and makes no translation stale.
 */
export const sourceHash = (text: string) =>
  createHash('sha256').update(text.replace(COUNT, '$1$3')).digest('hex').slice(0, 12);

/** The front matter and the rest of a page. */
export function splitFront(text: string): [string, string] {
  const [whole, front] = /^---\n(.*?\n)---\n/s.exec(text) ?? ['', ''];
  return [front, text.slice(whole.length)];
}

/** The fenced code blocks of a page, in order, and the page without them. */
function splitCode(body: string): { blocks: string[]; prose: string } {
  const blocks: string[] = [];
  const prose: string[] = [];
  const lines = body.split('\n');
  for (let i = 0; i < lines.length; ) {
    const [, indent, fence, info] = FENCE.exec(lines[i]) ?? [];
    prose.push(fence ? '' : lines[i]);
    if (!fence) {
      i++;
      continue;
    }
    const block = [fence + info.trimEnd()];
    const end = new RegExp(`^\\s*${fence[0]}{${fence.length},}\\s*$`);
    for (i++; i < lines.length && !end.test(lines[i]); i++) {
      block.push(lines[i].slice(0, indent.length).trim() ? lines[i].trimStart() : lines[i].slice(indent.length));
    }
    i++;
    blocks.push(block.join('\n').trimEnd());
  }
  return { blocks, prose: prose.join('\n') };
}

/**
 * The heading ids of a page as Zensical makes them: an explicit `{ #id }`, else the words of the
 * heading, with `_1`, `_2` for repeats.
 */
export function headingIds(body: string): string[] {
  const ids: string[] = [];
  for (const [, heading] of splitCode(body).prose.matchAll(/^#{1,6}[ \t]*(\S.*)$/gm)) {
    const [, words, attributes = ''] = /^(.*?)[ \t]*(?:#+[ \t]*)?(?:\{([^{}]*)\})?[ \t]*$/.exec(heading)!;
    const explicit = /#(\S+)/.exec(attributes)?.[1];
    const parts = words.replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1').match(/(`+).+?\1|<[^>]*>|./g) ?? [];
    let id = explicit ?? parts.filter((part) => part[0] !== '<').join('') // a <tag> in code is text
      .replace(/&\w+;/g, '')
      .normalize('NFKD').replace(/[^\w\s-]/g, '').trim().toLowerCase().replace(/[-\s]+/g, '-');
    while (!explicit && (!id || ids.includes(id))) {
      const [, start, count] = /^(.*)_(\d+)$/.exec(id) ?? [];
      id = count ? `${start}_${Number(count) + 1}` : `${id}_1`;
    }
    ids.push(id);
  }
  return ids;
}

const missing = (all: Iterable<string>, some: Iterable<string>) => [...new Set(all)].filter((item) => !new Set(some).has(item)).sort();

function idProblem(english: string[], translated: string[]): string[] {
  if (JSON.stringify([...english].sort()) === JSON.stringify([...translated].sort())) return [];
  const [gone, extra] = [missing(english, translated), missing(translated, english)];
  return [`heading ids differ from the English page: missing [${gone.slice(0, 5)}], extra [${extra.slice(0, 5)}] (keep each English id with { #id })`];
}

/** What a translation changed that it must keep. */
export function translationProblems(english: string, translation: string): string[] {
  const problems: string[] = [];
  const pages = [english, translation].map((text) => {
    const body = splitFront(text)[1];
    const { blocks, prose } = splitCode(body);
    const bare = prose.replace(INLINE, ' ');
    return {
      blocks,
      code: [...prose.matchAll(INLINE)].map(([, , code]) => code.trim()),
      links: LINKS.flatMap((pattern) => [...bare.matchAll(pattern)].map(([, link]) => link)),
      counts: [...body.matchAll(COUNT)].map(([, , name]) => name).sort(),
      ids: headingIds(body),
    };
  });
  const [en, tr] = pages;
  if (JSON.stringify(en.blocks) !== JSON.stringify(tr.blocks)) {
    const at = en.blocks.findIndex((block, i) => block !== tr.blocks[i]);
    const first = at < 0 ? en.blocks.length : at;
    problems.push(`code blocks differ from the English page (${tr.blocks.length} vs ${en.blocks.length}; first difference at block ${first + 1})`);
  }
  for (const [label, all, some] of [['inline code', en.code, tr.code], ['link target', en.links, tr.links]] as const) {
    for (const item of missing(all, some).slice(0, 5)) problems.push(`${label} ${JSON.stringify(item)} of the English page is missing`);
    for (const item of missing(some, all).slice(0, 5)) problems.push(`${label} ${JSON.stringify(item)} is not in the English page`);
  }
  // A count typed as a bare number keeps the old value after the next catalog change.
  if (`${en.counts}` !== `${tr.counts}`) {
    problems.push(`count markers differ from the English page: [${en.counts}] vs [${tr.counts}] (copy each <!-- n:... --> marker from English)`);
  }
  return [...problems, ...idProblem(en.ids, tr.ids)];
}

const siteUrl = (project: any): string => project.site_url.replace(/\/*$/, '/');

/** The address of a page in the site ('guides/grass/'). */
const pageUrl = (page: string) => page.replace(/\.md$/, '/').replace(/(^|\/)index\/$/, '$1');

function check(): number {
  const { project } = toml('zensical.toml');
  const codes = locales(project);
  const english = englishPages(project);
  const englishOnly: string[] = toml(`${I18N}/config.toml`).english_only ?? [];
  const errors: string[] = [];
  const stale: string[] = [];
  for (const page of missing(englishOnly, english)) {
    errors.push(`${I18N}/config.toml: english_only lists ${page}, which is not a published page`);
  }
  const folders = readdirSync(I18N, { withFileTypes: true }).filter((entry) => entry.isDirectory()).map(({ name }) => name);
  for (const name of missing(folders, codes)) errors.push(`${I18N}/${name}/: zensical.toml has no extra.alternate entry for it`);

  for (const code of codes) {
    const folder = `${I18N}/${code}`;
    try {
      const { notices = {} } = toml(`${folder}/locale.toml`);
      for (const key of ['untranslated', 'english_only', 'stale']) {
        if (typeof notices[key] !== 'string' || !notices[key].trim()) errors.push(`${folder}/locale.toml: notices.${key} missing`);
        else if (key === 'stale' && !notices[key].includes('{url}')) {
          errors.push(`${folder}/locale.toml: notices.stale must link the English page with {url}`);
        }
      }
    } catch (error) {
      errors.push(`${folder}/locale.toml: ${existsSync(`${folder}/locale.toml`) ? (error as Error).message : 'missing'}`);
    }
    let fresh = 0;
    let old = 0;
    for (const page of markdown(folder)) {
      const say = (problem: string) => errors.push(`${folder}/${page}: ${problem}`);
      if (!english.includes(page)) say(`no English page docs/${page} is published`);
      else if (englishOnly.includes(page)) say(`${page} is English-only in ${I18N}/config.toml`);
      else {
        const [source, translation] = [read(`docs/${page}`), read(`${folder}/${page}`)];
        const hash = HASH_LINE.exec(splitFront(translation)[0])?.[1];
        if (hash === sourceHash(source)) {
          fresh++;
          translationProblems(source, translation).forEach(say);
        } else {
          old++;
          if (hash) stale.push(`${folder}/${page}`);
          else say(`no source_hash in its front matter (the English page's is ${sourceHash(source)})`);
        }
      }
    }
    const total = english.length - englishOnly.length;
    console.log(`${code}: ${fresh} fresh, ${old} stale, ${total - fresh - old} not translated, of ${total} pages`);
  }
  for (const page of stale) console.log(`STALE ${page}: the English page changed after this translation`);
  for (const error of errors) console.log(`ERROR ${error}`);
  console.log(`docs-i18n check: ${codes.length} locales, ${stale.length} stale, ${errors.length} errors`);
  return errors.length === 0 ? 0 : 1;
}

/** Puts a note under the first heading of the page, or at the top when it has none. */
function withNote(body: string, kind: string, note: string, after = ''): string {
  const text = `!!! ${kind} ""\n\n    ${note.trim().replaceAll('\n', '\n    ')}\n\n${after}`;
  const lines = body.split('\n');
  let fence = '';
  const at = lines.findIndex((line) => {
    const mark = FENCE.exec(line)?.[2][0];
    if (mark) fence = fence ? '' : mark;
    return !fence && /^# \S/.test(line);
  });
  return at < 0 ? text + body : `${lines.slice(0, at + 1).join('\n')}\n\n${text}${lines.slice(at + 1).join('\n')}`;
}

/** Enough TOML to write a Zensical config back: one value for each key. */
function tomlValue(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(tomlValue).join(', ')}]`;
  if (value && typeof value === 'object') {
    return `{${Object.entries(value).map(([key, item]) => `${JSON.stringify(key)} = ${tomlValue(item)}`).join(', ')}}`;
  }
  return JSON.stringify(value);
}

function translateNav(nav: any, labels: Record<string, string>): any {
  if (Array.isArray(nav)) return nav.map((item) => translateNav(item, labels));
  if (typeof nav !== 'object') return nav;
  return Object.fromEntries(Object.entries(nav).map(([label, item]) => [labels[label] ?? label, translateNav(item, labels)]));
}

/** The heading ids in the article of a built page. */
function builtIds(path: string): string[] {
  const ids: string[] = [];
  const article = new HTMLRewriter();
  for (const level of [1, 2, 3, 4, 5, 6]) {
    article.on(`article h${level}[id]`, { element: (heading) => void ids.push(heading.getAttribute('id')!) });
  }
  article.transform(read(path));
  return ids;
}

/** The pages of a locale: its translations, and the English page for each other one. */
function writePages(project: any, code: string, folder: string, notices: Record<string, string>): string[] {
  const englishOnly: string[] = toml(`${I18N}/config.toml`).english_only ?? [];
  const sameIds: string[] = [];
  for (const page of englishPages(project)) {
    const source = read(`docs/${page}`);
    const note = (key: string) => notices[key].replaceAll('{url}', siteUrl(project) + pageUrl(page));
    const translation = `${I18N}/${code}/${page}`;
    const translated = existsSync(translation) && !englishOnly.includes(page);
    let [front, body] = splitFront(translated ? read(translation) : source);
    if (translated && HASH_LINE.exec(front)?.[1] !== sourceHash(source)) body = withNote(body, 'warning', note('stale'));
    else sameIds.push(page);
    if (translated) {
      // The counts follow the English page, never the copy of the translator.
      const counts = Object.fromEntries([...source.matchAll(COUNT)].map(([count, , name]) => [name, count]));
      body = body.replace(COUNT, (count, _, name) => counts[name] ?? count);
      front = front.replace(HASH_LINE, '').trim();
    } else {
      // The page is English: say so, so that an Arabic site lays it out from left to right and a
      // screen reader reads it as English. The note stays in the language of the site.
      body = `${withNote(body, 'info', note(englishOnly.includes(page) ? 'english_only' : 'untranslated'), '<div lang="en" dir="ltr" markdown="block">\n\n')}\n\n</div>\n`;
    }
    writeFileSync(`${folder}/${page}`, (front && `---\n${front.trim()}\n---\n`) + body);
  }
  return sameIds;
}

/** The config of a locale, from the one of the English site. */
function writeConfig(project: any, code: string, work: string, labels: Record<string, string>): void {
  const local = structuredClone(project);
  delete local.docs_dir;
  // Social cards draw the titles with a Latin font. No card is better than one with missing letters.
  delete local.plugins?.social;
  Object.assign(local, {
    site_url: `${siteUrl(project)}${code}/`,
    site_dir: 'site',
    edit_uri: `edit/main/docs/i18n/${code}/`,
    nav: translateNav(project.nav, labels),
  });
  const overrides = project.theme.custom_dir ?? 'overrides';
  if (project.theme.custom_dir) cpSync(overrides, `${work}/${overrides}`, { recursive: true });
  local.theme.language = code;
  const language = THEME_LANGUAGE[code];
  if (language) {
    // The file of the theme sets <html lang>: make it our code.
    mkdirSync(`${work}/${overrides}/partials/languages`, { recursive: true });
    writeFileSync(
      `${work}/${overrides}/partials/languages/${code}.html`,
      `{% import "partials/languages/${language}.html" as base %}\n`
        + `{% macro t(key) %}{% if key == "language" %}${code}{% else %}{{ base.t(key) }}{% endif %}{% endmacro %}\n`,
    );
    local.theme.custom_dir = overrides;
  }
  const snippets = local.markdown_extensions?.['pymdownx.snippets'];
  // Includes come from the repository root and the generated pages.
  if (snippets?.base_path) snippets.base_path = snippets.base_path.map((path: string) => resolve(path === 'docs' ? `${work}/docs` : path));
  const lines = Object.entries(local).map(([key, value]) => `${JSON.stringify(key)} = ${tomlValue(value)}\n`);
  writeFileSync(`${work}/zensical.toml`, `[project]\n${lines.join('')}`);
}

function build(only: string[]): number {
  if (!existsSync('site/index.html')) fail('site/index.html missing: build the English site first');
  const { project } = toml('zensical.toml');
  const errors: string[] = [];
  for (const code of locales(project).filter((code) => only.length === 0 || only.includes(code))) {
    const work = `${WORK}/${code}`;
    rmSync(work, { recursive: true, force: true });
    cpSync('docs', `${work}/docs`, { recursive: true, filter: (path) => path !== I18N });
    const { notices, nav = {} } = toml(`${I18N}/${code}/locale.toml`);
    const sameIds = writePages(project, code, `${work}/docs`, notices);
    writeConfig(project, code, work, nav);

    console.log(`::group::build ${code}`);
    const { status } = spawnSync('python', ['-m', 'zensical', 'build', '--clean', '--strict'], { cwd: work, stdio: 'inherit' });
    console.log('::endgroup::');
    if (status !== 0) {
      errors.push(`${code}: the build failed (exit ${status})`);
      continue;
    }
    const out = `site/${code}`;
    rmSync(out, { recursive: true, force: true });
    renameSync(`${work}/site`, out);
    for (const page of englishPages(project)) {
      const html = `${pageUrl(page)}index.html`;
      // The edit button of a page without a translation edits the English page.
      if (!existsSync(`${I18N}/${code}/${page}`)) {
        writeFileSync(`${out}/${html}`, read(`${out}/${html}`).replaceAll(`/${I18N}/${code}/${page}`, `/docs/${page}`));
      }
      if (sameIds.includes(page)) {
        errors.push(...idProblem(builtIds(`site/${html}`), builtIds(`${out}/${html}`)).map((problem) => `${I18N}/${code}/${page}: ${problem}`));
      }
    }
  }
  for (const error of errors) console.log(`ERROR ${error}`);
  return errors.length === 0 ? 0 : 1;
}

if (import.meta.main) {
  const [command, ...args] = process.argv.slice(2);
  if (command === 'check' && args.length === 0) process.exit(check());
  if (command === 'build') process.exit(build(args));
  if (command === 'anchors' && args.length === 1) {
    // The built page, because upgrading.md only includes another file.
    const page = `site/${pageUrl(args[0])}index.html`;
    if (!existsSync(page)) fail(`${page} missing: build the English site first`);
    console.log(builtIds(page).join('\n'));
    process.exit(0);
  }
  console.log('usage: bun .github/scripts/docs-i18n.ts check | build [locale ...] | anchors <page.md>');
  process.exit(2);
}
