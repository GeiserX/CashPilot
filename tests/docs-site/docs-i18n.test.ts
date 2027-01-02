// The check of the translated docs finds what a translation must not change.
import { expect, test } from 'bun:test';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { headingIds, read, sourceHash, splitFront, translationProblems } from '../../.github/scripts/docs-i18n';

const ENGLISH = `---
title: Start
---
# Start here

Run \`docker ps\` for <!-- n:docker -->31<!-- /n --> services. See [the FAQ](faq.md#top) and <https://example.com/?ref=us>.

\`\`\`bash
# a comment
docker compose up -d
\`\`\`

## Next step
`;
const GERMAN = `---
source_hash: 0123456789ab
---
# Hier anfangen { #start-here }

Starte \`docker ps\` für <!-- n:docker -->12<!-- /n --> Dienste. Siehe [die FAQ](faq.md#top) und <https://example.com/?ref=us>.

\`\`\`bash
# a comment
docker compose up -d
\`\`\`

## Nächster Schritt { #next-step }
`;

test('a whole translation has no problem', () => {
  expect(translationProblems(ENGLISH, GERMAN)).toEqual([]);
});

for (const [name, from, to, ...problems] of [
  ['a changed command', 'compose up -d', 'compose up', 'code blocks differ from the English page (1 vs 1; first difference at block 1)'],
  ['a translated name in code', '`docker ps`', '`docker liste`',
    'inline code "docker ps" of the English page is missing', 'inline code "docker liste" is not in the English page'],
  ['a changed referral link', '?ref=us', '?ref=me',
    'link target "https://example.com/?ref=us" of the English page is missing', 'link target "https://example.com/?ref=me" is not in the English page'],
  ['a count without its marker', '<!-- n:docker -->12<!-- /n -->', '12',
    'count markers differ from the English page: [docker] vs [] (copy each <!-- n:... --> marker from English)'],
  ['a heading without the English id', ' { #next-step }', '',
    'heading ids differ from the English page: missing [next-step], extra [nachster-schritt] (keep each English id with { #id })'],
]) {
  test(`${name} is found`, () => {
    expect(GERMAN).toContain(from);
    expect(translationProblems(ENGLISH, GERMAN.replace(from, to))).toEqual(problems);
  });
}

test('one id with a comma is not two ids', () => {
  expect(translationProblems('# A { #a,b }', '# A { #a }\n\n# B { #b }')).toHaveLength(1);
});

test('the hash changes with the text and not with a count', () => {
  expect(sourceHash(ENGLISH)).toMatch(/^[0-9a-f]{12}$/);
  expect(sourceHash(ENGLISH.replace('31', '32'))).toBe(sourceHash(ENGLISH));
  expect(sourceHash(ENGLISH.replace('Run', 'Start'))).not.toBe(sourceHash(ENGLISH));
});

// The expected ids are those of Python-Markdown, which Zensical makes its pages with.
test('the heading ids are those of the built page', () => {
  const body = [
    '# Get `docker ps <name>` & more!', '## Same', '## Same', '## Same ##', '## A [link](x.md) <b>here</b>', '## Own { #my-id }',
    '## Hidden { .hidden }', '## 日本語', '```', '## not a heading', '```', '#### v1.2: a_b - c',
  ].join('\n\n');
  expect(headingIds(body)).toEqual([
    'get-docker-ps-name-more', 'same', 'same_1', 'same_2', 'a-link-here', 'my-id', 'hidden', '_1', 'v12-a_b-c',
  ]);
});

test('a tag is no part of a heading id, and a tag in code is', () => {
  const ids = (heading: string) => headingIds(`## ${heading}`)[0];
  expect(ids('The <b>bold</b> one')).toBe('the-bold-one');
  expect(ids('The `<b>` tag')).toBe('the-b-tag');
  expect(ids('Less < more')).toBe('less-more');
  expect(ids('A <scr<b>ipt> here')).toBe('a-ipt-here');
});

test('the front matter is no part of the page', () => {
  expect(splitFront(GERMAN)[0]).toBe('source_hash: 0123456789ab\n');
  expect(splitFront('# A\n---\nb\n---\n')).toEqual(['', '# A\n---\nb\n---\n']);
});

test('a page with the line ends of Windows is the same page', () => {
  const folder = mkdtempSync(`${tmpdir()}/i18n-`);
  writeFileSync(`${folder}/page.md`, GERMAN.replaceAll('\n', '\r\n'));
  expect(read(`${folder}/page.md`)).toBe(GERMAN);
  rmSync(folder, { recursive: true });
});

test('the anchors are those of the built page, also of a page that includes another file', () => {
  const folder = mkdtempSync(`${tmpdir()}/i18n-`);
  const anchors = () => Bun.spawnSync(['bun', resolve('.github/scripts/docs-i18n.ts'), 'anchors', 'upgrading.md'], { cwd: folder });
  mkdirSync(`${folder}/docs`);
  writeFileSync(`${folder}/docs/upgrading.md`, '--8<-- "UPGRADING.md"\n');
  expect(anchors().exitCode).toBe(1);
  mkdirSync(`${folder}/site/upgrading`, { recursive: true });
  writeFileSync(`${folder}/site/upgrading/index.html`, '<h2 id="menu">Menu</h2><article><h1 id="upgrading">U</h1><p id="x"></p><h2 id="from-3x">3</h2></article>');
  expect(anchors().stdout.toString()).toBe('upgrading\nfrom-3x\n');
  rmSync(folder, { recursive: true });
});
