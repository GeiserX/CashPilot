// Every text that a user of the Desktop reads says CashPilot Club.
//
// Program files, folders, scheduled tasks, firewall rules, containers and package ids keep the old
// name, because upgrades and running installations find them by it. old-name.ts has the whole list
// of them. A new text with the old name fails here. The messages that Rust builds in are checked in
// rust/crates/desktop-app/tests/message_bundle.rs.
import { expect, test } from 'bun:test';
import { ALLOWED, ALLOWED_KEYS, OLD_NAME, oldName, oldNameInMessage, used } from './old-name';
import { DESKTOP, LOCALES, SCREENS, type Texts, glob, json, language, read } from './repo';
import { rustTexts, tsWithoutComments } from './source-texts';

// Code that the Desktop runs or will run. The rest of its crates belongs to the server.
const CRATES = '{desktop-*,securevm-*,docker-engine,income-export,collectors-live}';

// Files that setup, the system or a package manager shows, and what a comment starts with.
const PACKAGING = 'rust/packaging/desktop/';
const SHOWN = [
  ...['tauri.conf.json', 'tauri.macos.conf.json', 'Info.plist', 'InfoPlist.strings', 'frontend/index.html']
    .map((name) => ({ path: DESKTOP + name, comment: undefined })),
  ...[
    'windows/installer/project.nsi',
    'windows/installer/i18n.nsh',
    'manifests/aur/PKGBUILD',
    'manifests/aur/cashpilot-desktop.desktop',
    'manifests/homebrew/cashpilotclub.rb',
    'manifests/winget/GeiserX.CashPilotDesktop.yaml',
    'manifests/winget/GeiserX.CashPilotDesktop.installer.yaml',
    'manifests/winget/GeiserX.CashPilotDesktop.locale.en-US.yaml',
  ].map((name) => ({ path: PACKAGING + name, comment: '#' })),
];

function yamlTexts(value: unknown): string[] {
  if (typeof value === 'string') return [value];
  if (!value || typeof value !== 'object') return [];
  return (Array.isArray(value) ? value : Object.entries(value).flat()).flatMap(yamlTexts);
}

test('every language says the new name', () => {
  const takeover: Record<string, Texts> = json('rust/crates/desktop-runtime/locales/takeover_messages.json');
  const tables: [string, Texts][] = [
    ...glob(`${LOCALES}*.json`).map((path): [string, Texts] => [language(path), json(path)]),
    ...Object.entries(takeover),
  ];
  expect(tables).toHaveLength(40);
  const texts = tables.flatMap(([language, table]) => Object.entries(table).map(([key, text]) => ({ language, key, text })));
  expect(texts.filter(({ language, key, text }) => oldNameInMessage(language, key, text))).toEqual([]);
  const named = new Set(texts.filter(({ text }) => OLD_NAME.test(text)).map(({ language, key }) => `${language} ${key}`));
  const allowed = Object.entries(ALLOWED_KEYS).flatMap(([key, words]) => Object.keys(words).map((language) => `${language} ${key}`));
  expect([...named].sort(), 'an exception that no message needs').toEqual(allowed.sort());
});

test('every text in the code and the packages says the new name', () => {
  used.clear();
  const found: string[] = [];
  const check = (path: string, text: string, line: number | string = '') => {
    if (oldName(text, path)) found.push(`${path}:${line}: ${text.trim()}`);
  };

  const files = [...glob(`${DESKTOP}src/**/*.rs`), ...glob(`rust/crates/${CRATES}/src/**/*.rs`)];
  const code = files.map((path) => ({ path, ...rustTexts(read(path)) }));
  const tests = new Set(code.flatMap(({ path, modules }) => {
    const folder = path.replace(/(\/(lib|main|mod))?\.rs$/, '');
    return modules.map((name) => `${folder}/${name}.rs`);
  }));
  expect(files.length).toBeGreaterThan(150);
  expect(code.flatMap(({ texts }) => texts).length).toBeGreaterThan(10_000);
  for (const { path, texts } of code) {
    if (!tests.has(path)) for (const { line, text } of texts) check(path, text, line);
  }

  for (const { path, comment } of SHOWN) {
    read(path).split('\n').forEach((text, at) => {
      if (!comment || !text.trimStart().startsWith(comment)) check(path, text, at + 1);
    });
  }

  // The app shows the texts of the catalog.
  const catalog = glob('services/**/*.yml');
  expect(catalog.length).toBeGreaterThan(80);
  for (const path of catalog) for (const text of yamlTexts(Bun.YAML.parse(read(path)))) check(path, text);

  // The screens take their words from the language files. A text beside them is found here.
  for (const path of glob(`${SCREENS}**/*.ts`)) {
    tsWithoutComments(read(path)).split('\n').forEach((text, at) => check(path, text, at + 1));
  }

  expect(found).toEqual([]);
  expect(ALLOWED.filter((exception) => !used.has(exception)).map(({ text }) => `${text}`), 'an exception that no text needs').toEqual([]);
}, 60_000);

test('the reader of Rust sees texts and skips tests and comments', () => {
  const { texts, modules } = rustTexts(String.raw`
// "in a comment"
const A: &str = "one \"two\"";
fn f<'a>(x: &'a str) -> char { g(r#"three "four""#, b"five"); '"' }
#[cfg(test)]
mod tests { const T: &str = "in a test }"; }
#[cfg(all(test, target_os = "linux"))]
mod other;
#[cfg(any(test, unix))]
const Y: &str = "also in the product";
const Z: &str = "last \
    line";
`);
  expect(texts.map(({ text }) => text)).toEqual([String.raw`one \"two\"`, 'three "four"', 'five', 'also in the product', 'last line']);
  expect(texts[0].line).toBe(3);
  expect(modules).toEqual(['other']);
});

test('the reader of Rust skips only what is built for tests alone', () => {
  for (const [condition, onlyTests] of Object.entries({
    'test': true,
    'all(test, unix)': true,
    'all(unix, test)': true,
    'all(feature = "x", test)': true,
    'all(not(feature = "x"), all(unix, test))': true,
    'not(test)': false,
    'all(unix, not(test))': false,
    'any(unix, test)': false,
    'all(any(unix, test), windows)': false,
    'all(feature = "test", unix)': false,
  })) {
    const { texts } = rustTexts(`#[cfg(${condition})]\nconst A: &str = "a";\nconst B: &str = "b";`);
    const kept = texts.map(({ text }) => text).filter((text) => text === 'a' || text === 'b');
    expect(kept, condition).toEqual(onlyTests ? ['b'] : ['a', 'b']);
  }
});

test('an exception holds only where it belongs', () => {
  for (const text of ['CashPilot is closing', 'the CashPilot Desktop data', 'Cash Pilot', 'CashPilot Desktop']) {
    expect(oldName(text), text).toBe(true);
  }
  expect(oldName('CashPilot Club is closing')).toBe(false);
  expect(oldName('C:\\ProgramData\\CashPilot')).toBe(false);
  expect(oldName('CashPilot Desktop', 'rust/apps/desktop/src/gui.rs')).toBe(true);
  expect(oldName('CashPilot Desktop', 'rust/crates/desktop-runtime/src/paths.rs')).toBe(false);
  expect(oldName('Mozilla/5.0 CashPilot/4.0', 'rust/crates/desktop-fleet/src/hub.rs')).toBe(true);
  const key = 'go.app.firewall.cleanupPending';
  expect(oldNameInMessage('en', key, 'The CashPilot rule is still there.')).toBe(false);
  expect(oldNameInMessage('en', key, 'The CashPilot rule is still there. Open CashPilot.')).toBe(true);
  expect(oldNameInMessage('en', key, 'The CashPilot rule and The CashPilot rule')).toBe(true);
});

test('the reader of TypeScript keeps texts and skips comments', () => {
  const source = String.raw`
a("x // one"); b('/* two */'); c(${'`'}three // ${'${'}f("}", { g: ${'`'}// four ${'${'}1}${'`'} })} // five${'`'}); // gone
/* gone */ d(e.replace(/["'${'`'}/]/g, "// six"), 8 / 2, "https://seven"); // gone "gone"
`;
  const code = tsWithoutComments(source);
  expect(code).not.toContain('gone');
  expect(code.split('\n')).toHaveLength(source.split('\n').length);
  for (const word of ['one', 'two', 'three', 'four', 'five', 'six', 'seven']) expect(code).toContain(word);
  // After a word like "return", a slash starts a regular expression too.
  for (const word of ['return', 'case', 'throw', 'typeof', 'yield', 'await', 'in', 'of']) {
    for (const text of [`${word} /[//]/.test(x) ? "kept" : "";`, `${word} /\\/*/;\nconst s = "kept";\n/* end */`]) {
      expect(tsWithoutComments(text), text).toContain('kept');
    }
  }
  expect(tsWithoutComments('return /a/g; // gone\nindex / 2; // gone')).not.toContain('gone');
});
