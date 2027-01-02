// Checks a built docs site for what `zensical build --strict` lets through.
//
//   bun .github/scripts/site-check.ts site
//
// Run from the repository root, after the build. Each problem is one ERROR line:
//   - a link or an image whose target is not in the site, also in raw HTML, in the navigation and
//     as a full address of the site. Zensical checks only the links between Markdown pages;
//   - a link whose #fragment is no id on its page;
//   - a link to a .md file: it opens the Markdown copy, not the page;
//   - a link that leaves the path of the site, such as /getting-started/;
//   - a page that no navigation entry links to, and a Python file in the site;
//   - a raw <title>, <plaintext> or unclosed <textarea> and the like in an article: a browser
//     shows nothing of the page after it;
//   - a web address in the text that is no link. Examples belong in code marks;
//   - a page without a "Copy as Markdown" button, or a button whose copy does not exist;
//   - in zensical.toml, a plugin or a feature that Zensical does not know and drops in silence,
//     a theme variant that it replaces, and a redirect or llms.txt that it did not write.
import { Glob } from 'bun';
import { existsSync, readFileSync, statSync } from 'node:fs';

type Link = { tag: string; url: string; head: boolean };

/** The parts of a built page that the checks read. */
export type Page = {
  links: Link[];
  ids: Set<string>;
  copies: string[];
  nav: string[];
  styles: string[];
  /** Has the content block of the theme, so it is a page and not a copied file. */
  content: boolean;
  redirect: boolean;
  /** Tags that hide the rest of the page. */
  hiding: string[];
  plainUrls: string[];
};

const TOKEN = /<!--.*?-->|<(?<close>\/?)(?<tag>[a-z][^\s\/>]*)(?<attributes>(?:[^>"']|"[^"]*"|'[^']*')*)>|<[!?][^>]*>/gis;
const ATTRIBUTE = /([^\s=\/>"']+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;
const HIDES = ['title', 'plaintext'];
const HIDES_UNCLOSED = ['textarea', 'xmp', 'noembed', 'noframes'];
const URL_IS_FINE = ['a', 'code', 'pre', 'noscript'];
const ENTITIES: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0' };

const decode = (text: string) =>
  text.replace(/&(?:#x([0-9a-f]+)|#(\d+)|(\w+));/gi, (whole, hex, number, name) =>
    name ? ENTITIES[name] ?? whole : String.fromCodePoint(hex ? parseInt(hex, 16) : Number(number)));

export function readPage(html: string): Page {
  const page: Page = {
    links: [], ids: new Set(), copies: [], nav: [], styles: [], content: false, hiding: [], plainUrls: [],
    redirect: /^(?:(?!<body).)*<title>\s*Redirecting\.\.\.\s*<\/title>/is.test(html),
  };
  let head = true;
  const open: Record<string, number> = {};
  const isOpen = (...tags: string[]) => tags.some((tag) => open[tag] > 0);
  const drawing: boolean[] = []; // inside <svg> or <math>, and not in a <foreignObject> of it
  const readText = (text: string) => {
    if (!isOpen('article') || isOpen('template', ...URL_IS_FINE) || drawing.at(-1)) return;
    for (const [found] of decode(text).matchAll(/https?:\/\/[^\s<>"'`]+/gi)) {
      const url = found.replace(/[.,;:!?)\]}>"']+$/, '');
      if (!/:\/*$/.test(url)) page.plainUrls.push(url);
    }
  };

  TOKEN.lastIndex = 0;
  for (let at = 0, token; (token = TOKEN.exec(html)); at = TOKEN.lastIndex) {
    readText(html.slice(at, token.index));
    if (!token.groups?.tag) continue;
    const tag = token.groups.tag.toLowerCase();
    if (token.groups.close) {
      if (open[tag]) open[tag]--;
      if (['svg', 'math', 'foreignobject'].includes(tag)) drawing.pop();
      continue;
    }
    if (tag === 'script' || tag === 'style') {
      const end = new RegExp(`</${tag}(?=[\\s/>])`, 'gi');
      end.lastIndex = TOKEN.lastIndex;
      TOKEN.lastIndex = end.exec(html)?.index ?? html.length;
    }
    if (tag === 'body') head = false;
    const attributes: Record<string, string> = {};
    for (const [, name, ...values] of token.groups.attributes.matchAll(ATTRIBUTE)) {
      attributes[name.toLowerCase()] ??= decode(values.find((value) => value !== undefined) ?? '').trim();
    }
    const { id, name, href, src, rel = '', class: classes = '' } = attributes;
    if (!isOpen('template')) for (const mark of [id, tag === 'a' ? name : undefined]) if (mark) page.ids.add(mark);
    for (const url of [href, src]) if (url !== undefined) page.links.push({ tag, url, head });
    if (attributes['data-md-copy-url'] !== undefined) page.copies.push(attributes['data-md-copy-url']);
    if (tag === 'link' && /\bstylesheet\b/.test(rel)) page.styles.push(href ?? '');
    if (classes.split(/\s+/).includes('md-content')) page.content = true;
    // The table of contents has the same class. Its links go to the page itself.
    if (tag === 'a' && /\bmd-(nav|tabs)__link\b/.test(classes) && href && !/^[#?]/.test(href)) page.nav.push(href);

    // HTML ignores the slash of <textarea/>. Only the tags of a drawing can close themselves.
    const inDrawing = drawing.at(-1) || tag === 'svg' || tag === 'math';
    if (inDrawing && token.groups.attributes.endsWith('/')) continue;
    if (isOpen('article') && !inDrawing && HIDES.includes(tag)) page.hiding.push(tag);
    if (!HIDES_UNCLOSED.includes(tag) || (isOpen('article') && !inDrawing)) open[tag] = (open[tag] ?? 0) + 1;
    if (tag === 'svg' || tag === 'math') drawing.push(true);
    if (tag === 'foreignobject') drawing.push(false);
  }
  page.hiding.push(...HIDES_UNCLOSED.filter((tag) => isOpen(tag)));
  return page;
}

// Zensical drops any other name without a message. From zensical/config.py (0.1.3).
const PLUGINS = `
  api-autonav autorefs awesome-nav blog callouts exclude gh-admonitions git-revision-date-localized glightbox
  include-markdown literate-nav llmstxt macros markdown-exec markdownextradata meta meta-descriptions mike minify
  mkdocs-audio mkdocs-autoapi mkdocs-nav-weight mkdocs-video mkdocstrings offline optimize privacy redirects rss
  search social table-reader tags`.split(/\s+/);
// What the theme tests for (zensical_ui 0.0.43). After an update:
//   grep -rhoE '"[a-z]+(\.[a-z]+)+" in features' <site-packages>/zensical_ui/templates | sort -u
//   grep -oE '"(navigation|content|search|toc|header|announce)\.[a-z.]+"' .../bundle.*.min.js | sort -u
const FEATURES = `
  announce.dismiss content.action.copy content.action.edit content.action.view content.code.annotate
  content.code.copy content.code.select content.footnote.tooltips content.lazy content.tabs.link content.tooltips
  header.autohide navigation.expand navigation.footer navigation.indexes navigation.instant
  navigation.instant.prefetch navigation.instant.preview navigation.instant.progress navigation.path
  navigation.prune navigation.sections navigation.tabs navigation.tabs.sticky navigation.top navigation.tracking
  search.highlight toc.follow toc.integrate`.split(/\s+/);

/** The problems of a site, and how many pages it has. `project` is the table of zensical.toml. */
export function checkSite(site: string, project: any): { errors: string[]; pages: number } {
  const root = new URL(project.site_url.replace(/\/*$/, '/'));
  const errors = new Set<string>();
  const parsed = new Map<string, Page>();
  const parse = (file: string) => {
    if (!parsed.has(file)) parsed.set(file, readPage(readFileSync(`${site}/${file}`, 'utf8')));
    return parsed.get(file)!;
  };
  const files = new Map<string, string | undefined>();
  /** The file of the site that a path opens. */
  const fileOf = (path: string) => {
    if (!files.has(path)) {
      const folder = path === '' || path.endsWith('/') || (existsSync(`${site}/${path}`) && statSync(`${site}/${path}`).isDirectory());
      const file = folder ? `${path.replace(/\/$/, '')}/index.html`.replace(/^\//, '') : path;
      files.set(path, existsSync(`${site}/${file}`) ? file : undefined);
    }
    return files.get(path);
  };
  /** Where a link of a page goes: a file of the site, a problem, or neither for other sites. */
  const follow = (from: string, link: string): { file?: string; path?: string; id?: string; problem?: string } => {
    try {
      const url = new URL(link, root.href + from);
      if (!/^https?:$/.test(url.protocol) || url.host !== root.host) return {};
      const path = decodeURIComponent(url.pathname);
      if (path.includes('\0')) throw new Error();
      if (!`${path}/`.startsWith(root.pathname)) {
        return /^(https?:)?\/\//i.test(link) ? {} : { problem: `${link} leaves the site (${root.pathname})` };
      }
      const inside = path.slice(root.pathname.length);
      // ..%2f: only the decoded path leaves the folder of the site.
      if (inside.split('/').includes('..')) return { problem: `${link} leaves the site (${root.pathname})` };
      const file = fileOf(inside);
      // A text directive (#id:~:text=...) is not part of the id.
      const id = decodeURIComponent(url.hash.slice(1)).split(':~:')[0];
      return file === undefined ? { problem: `${link} -> missing ${inside}` } : { file, path, id };
    } catch {
      return { problem: `${link} is no valid address` };
    }
  };

  for (const file of new Glob('**/*.{py,pyc}').scanSync({ cwd: site, dot: true })) errors.add(`${file}: source file published`);

  const reached = new Set<string>();
  const pages: string[] = [];
  const features: string[] = project.theme?.features ?? [];
  for (const file of [...new Glob('**/*.html').scanSync({ cwd: site, dot: true })].sort()) {
    const page = parse(file);
    const say = (problem: string) => errors.add(`${file}: ${problem}`);
    for (const tag of page.hiding) say(`raw <${tag}> hides everything after it in a browser`);
    for (const url of page.plainUrls) say(`${url} is not a link (link it, or put an example in code marks)`);
    for (const { tag, url, head } of page.links) {
      const { file: target, path, id, problem } = follow(file, url);
      if (problem) say(problem);
      if (target === undefined) continue;
      // The head names the Markdown copy of the page on purpose.
      if (!head && path!.endsWith('.md')) say(`${url} links a Markdown file, not a page`);
      // The browser goes on from a redirect to its target. #top needs no id.
      if (['a', 'area'].includes(tag) && id && id.toLowerCase() !== 'top' && target.endsWith('.html')
        && !parse(target).redirect && !parse(target).ids.has(id)) say(`${url} -> no id "${id}" on ${target}`);
    }
    for (const url of page.copies) {
      if (!follow(file, url).file?.endsWith('.md')) say(`the Markdown copy ${url} does not exist (llmstxt sections?)`);
    }
    for (const url of page.nav) reached.add(follow(file, url).file ?? '');
    if (!/(^|\/)index\.html$/.test(file) || !page.content || page.redirect) continue;
    pages.push(file);
    if (features.includes('content.action.copy') && page.copies.length === 0) say('no "Copy as Markdown" button');
  }
  if (!pages.includes('index.html')) errors.add('index.html is no page (did the build run?)');
  for (const page of pages) if (!reached.has(page)) errors.add(`${page}: no navigation entry links to it`);

  const plugins: Record<string, any> = project.plugins ?? {};
  for (const name of Object.keys(plugins)) if (!PLUGINS.includes(name)) errors.add(`zensical.toml: Zensical ignores the plugin "${name}"`);
  for (const name of features) if (!FEATURES.includes(name)) errors.add(`zensical.toml: the theme ignores the feature "${name}"`);
  if ((project.theme?.variant ?? 'modern') !== 'modern' || (pages.includes('index.html') && !parse('index.html').styles.some((url) => url.includes('/stylesheets/modern/')))) {
    errors.add('index.html does not load the modern theme (theme.variant)');
  }
  const on = (name: string) => plugins[name] && plugins[name].enabled !== false;
  for (const source of Object.keys((on('redirects') && plugins.redirects.redirect_maps) || {})) {
    const stub = fileOf(source.replace(/((^|\/)(index|README))?\.md$/, '/').replace(/^\//, ''));
    if (!stub || !parse(stub).redirect) errors.add(`zensical.toml: no redirect was written for ${source}`);
  }
  if (on('llmstxt') && !existsSync(`${site}/llms.txt`)) errors.add('llms.txt was not written');
  return { errors: [...errors].sort(), pages: pages.length };
}

if (import.meta.main) {
  const { project } = Bun.TOML.parse(readFileSync('zensical.toml', 'utf8')) as any;
  const { errors, pages } = checkSite(process.argv[2] ?? 'site', project);
  for (const error of errors) console.log(`ERROR ${error}`);
  console.log(`site-check: ${pages} pages, ${errors.length} errors`);
  process.exit(errors.length === 0 ? 0 : 1);
}
