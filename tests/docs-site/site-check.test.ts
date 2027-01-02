// The check of the built docs site finds each kind of broken page.
//
//   bun test tests/docs-site
import { afterAll, beforeEach, expect, test } from 'bun:test';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname } from 'node:path';
import { checkSite, readPage } from '../../.github/scripts/site-check';

const folder = mkdtempSync(`${tmpdir()}/site-`);
const site = `${folder}/site`;
afterAll(() => rmSync(folder, { recursive: true }));

const write = (path: string, text: string) => {
  mkdirSync(dirname(`${site}/${path}`), { recursive: true });
  writeFileSync(`${site}/${path}`, text);
};
const page = (up: string, article = '', copy = '<button data-md-copy-url="index.md">Copy</button>') => `<!doctype html>
<html><head><title>A page</title><link rel="stylesheet" href="${up}assets/stylesheets/modern/main.css">
<link rel="alternate" href="index.md"></head>
<body><a class="md-nav__link" href="${up}./">Home</a><a class="md-nav__link" href="${up}faq/">FAQ</a>
<div class="md-content"><article>${copy}<h1 id="top-of-page">A page</h1>${article}</article></div></body></html>`;
const project = () => ({
  site_url: 'https://example.github.io/Project/',
  theme: { variant: 'modern', features: ['content.action.copy'] },
  plugins: { search: {}, redirects: { redirect_maps: { 'old.md': 'faq.md' } }, llmstxt: {} } as Record<string, any>,
});
const problems = (config = project()) => checkSite(site, config).errors;
/** The problems of a site whose FAQ page has this in its article. */
const withFaq = (article: string) => {
  write('faq/index.html', page('../', article));
  return problems();
};

beforeEach(() => {
  rmSync(site, { recursive: true, force: true });
  write('../outside.txt', '');
  write('index.html', page(''));
  write('faq/index.html', page('../'));
  write('old/index.html', '<html><head><title>Redirecting...</title></head><body><a href="../faq/">FAQ</a></body></html>');
  for (const file of ['index.md', 'faq/index.md', 'llms.txt', 'assets/stylesheets/modern/main.css']) write(file, '');
});

test('a whole site has no problem', () => {
  expect(checkSite(site, project())).toEqual({ errors: [], pages: 2 });
});

test('links that work are no problem', () => {
  expect(withFaq(`
    <a href="../#top-of-page">id</a> <a href="#TOP">top</a> <a href="../#:~:text=word">words</a> <a href="?q">query</a>
    <a href="/Project">home</a> <a href="https://EXAMPLE.github.io/Project/faq/">full</a> <a href="../old/#any">redirect</a>
    <a href="https://example.github.io/Other/">other site</a> <a href="https://example.org/nope">elsewhere</a>
    <a href="&#109;ailto:a@b.c">mail</a> <a href="../assets/stylesheets/modern/main.css">file</a>`)).toEqual([]);
});

for (const [name, article, problem] of [
  ['a missing page', '<a href="../nope/">x</a>', '../nope/ -> missing nope/'],
  ['a missing image, without quotes', '<img src=a&amp;b.png>', 'a&b.png -> missing faq/a&b.png'],
  ['a missing page by its full address', '<a href="https://example.github.io/Project/nope/">x</a>', 'https://example.github.io/Project/nope/ -> missing nope/'],
  ['a missing id', "<a href='../#nope'>x</a>", '../#nope -> no id "nope" on index.html'],
  ['an id that only a template has', '<template><b id="q"></b></template><a href="#q">x</a>', '#q -> no id "q" on faq/index.html'],
  ['a Markdown file', '<a href="../index.md">x</a>', '../index.md links a Markdown file, not a page'],
  ['a link from the root', '<a href="/faq/">x</a>', '/faq/ leaves the site (/Project/)'],
  ['a file of the repository', '<a href="../../LICENSE">x</a>', '../../LICENSE leaves the site (/Project/)'],
  ['a file outside the site, with an encoded slash', '<a href="/Project/..%2foutside.txt">x</a>', '/Project/..%2foutside.txt leaves the site (/Project/)'],
  ['a broken address', '<a href="https://[">x</a>', 'https://[ is no valid address'],
  ['a null byte', '<a href="%00">x</a>', '%00 is no valid address'],
  ['a raw title', '<title>x</title>', 'raw <title> hides everything after it in a browser'],
  ['an open text field', '<textarea/>', 'raw <textarea> hides everything after it in a browser'],
  ['a plain address', '<p>see HTTPS://example.com/a).</p>', 'HTTPS://example.com/a is not a link (link it, or put an example in code marks)'],
]) {
  test(`${name} is found`, () => expect(withFaq(article)).toEqual([`faq/index.html: ${problem}`]));
}

test('code, scripts, drawings and comments are not read as text', () => {
  const { links, plainUrls, hiding } = readPage(`<article>
    <code>http://a.b</code> <pre>https://a.b</pre> <a href="https://a.b">https://a.b</a> <!-- <a href="no"> http://a.b -->
    <script>'<a href="no">'; "http://a.b"</script> <style>a { background: url(http://a.b) }</style>
    <svg><a href="#x"/><title>Name</title><text>http://a.b</text></svg> <textarea></textarea> <p>http://</p>
    </article> http://a.b`);
  expect(links.map(({ url }) => url)).toEqual(['https://a.b', '#x']);
  expect(plainUrls).toEqual([]);
  expect(hiding).toEqual([]);
  expect(readPage('<article><svg><a href="#x"/></svg> http://a.b</article>').plainUrls).toEqual(['http://a.b']);
  expect(readPage('<article><svg><textarea></svg></article>').hiding).toEqual([]);
  expect(readPage(`<script>'</scripted><a href="no">'</script >`).links).toEqual([]);
});

test('a page that nothing links to, and a page without its Markdown copy, are found', () => {
  write('stray/index.html', page('../', '', ''));
  write('stray/index.md', '');
  expect(problems()).toEqual(['stray/index.html: no "Copy as Markdown" button', 'stray/index.html: no navigation entry links to it']);
  rmSync(`${site}/stray`, { recursive: true });
  write('faq/index.html', page('../', '', '<button data-md-copy-url="nope.md">Copy</button>'));
  expect(problems()).toEqual(['faq/index.html: the Markdown copy nope.md does not exist (llmstxt sections?)']);
});

test('a file that the build left out is found', () => {
  rmSync(`${site}/llms.txt`);
  write('old/index.html', page('../', '', ''));
  write('hooks/a.py', '');
  expect(problems()).toEqual(expect.arrayContaining([
    'llms.txt was not written', 'zensical.toml: no redirect was written for old.md', 'hooks/a.py: source file published',
  ]));
  rmSync(`${site}/index.html`);
  expect(problems()).toContain('index.html is no page (did the build run?)');
});

test('other ways to write the same config are no problem', () => {
  const config = project();
  config.site_url = 'https://example.github.io/Project';
  delete (config.theme as any).variant;
  config.plugins.redirects.redirect_maps = { 'old/README.md': 'faq.md' };
  expect(problems(config)).toEqual([]);
});

test('a plugin that is off has nothing to write', () => {
  const config = project();
  config.plugins.redirects.redirect_maps = { 'gone.md': 'faq.md' };
  rmSync(`${site}/llms.txt`);
  expect(problems(config)).toHaveLength(2);
  config.plugins.redirects.enabled = false;
  config.plugins.llmstxt.enabled = false;
  expect(problems(config)).toEqual([]);
});

test('a word of the config that Zensical drops is found', () => {
  const config = project();
  config.plugins.redirect = {};
  config.theme = { variant: 'modrn', features: ['content.action.copy', 'search.suggest'] };
  expect(problems(config)).toEqual([
    'index.html does not load the modern theme (theme.variant)',
    'zensical.toml: Zensical ignores the plugin "redirect"',
    'zensical.toml: the theme ignores the feature "search.suggest"',
  ]);
  write('index.html', page('').replace('/modern/', '/classic/'));
  expect(problems()).toContain('index.html does not load the modern theme (theme.variant)');
});
