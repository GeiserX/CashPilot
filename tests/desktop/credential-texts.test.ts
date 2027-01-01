// A text that says which entries of the Windows Credential Manager to delete also says which to keep.
//
// An uninstall keeps the Secure VM, and so it keeps the passwords of that VM (keychain.rs). Their
// entries start with the same name as the other ones of the app. Who deletes everything with that
// name cannot sign in to the kept VM any more. The messages that Rust builds in are checked in
// rust/crates/desktop-app/tests/message_bundle.rs.
import { expect, test } from 'bun:test';
import { LOCALES, glob, groups, json, language, read } from './repo';

const ENTRIES = 'CashPilot Desktop:';
const [KEPT] = groups(
  read('rust/crates/desktop-runtime/src/keychain.rs'), /^pub const ACCOUNT_SECUREVM_PASSWORDS: &str = "(.+)";$/gm,
);

const leavesOut = (text: string) => text.includes(ENTRIES) && !text.includes(KEPT);

test('every language says which entries to keep', () => {
  const setup = read('rust/packaging/desktop/windows/installer/i18n.nsh');
  const screens = glob(`${LOCALES}*.json`).map((path) => [`screens ${language(path)}`, Object.values<string>(json(path))] as const);
  const installer = groups(setup, /^LangString OPTIONS_TITLE \$\{LANG_(\w+)\} /gm).map((name) =>
    [`setup ${name}`, groups(setup, new RegExp(`^LangString \\w+ \\$\\{LANG_${name}\\} (.+)$`, 'gm'))] as const);
  // 20 languages, and NSIS has no Filipino.
  expect([screens.length, installer.length]).toEqual([20, 19]);
  const places = [...screens, ...installer, ['UPGRADING.md', read('UPGRADING.md').split('\n')] as const];
  const missing = places.filter(([, texts]) => !texts.some((text) => text.includes(ENTRIES))).map(([place]) => place);
  expect(missing, 'the text about the entries is gone').toEqual([]);
  expect(places.filter(([, texts]) => texts.some(leavesOut)).map(([place]) => place)).toEqual([]);
});

// The places above are all there are. A new one has to name the kept entries too.
test('no other text leaves the kept entries out', () => {
  const others = [
    'rust/crates/desktop-runtime/locales/takeover_messages.json', 'README.md',
    ...glob('docs/**/*.md'), ...glob('rust/packaging/desktop/**/*.md'),
  ];
  const found = others.flatMap((path) => read(path).split('\n').filter(leavesOut).map((line) => `${path}: ${line.slice(0, 200)}`));
  expect(found).toEqual([]);
  expect(leavesOut(`Delete the entries that start with "${ENTRIES}".`)).toBe(true);
  expect(leavesOut(`Delete the entries that start with "${ENTRIES}", but keep ${KEPT}.`)).toBe(false);
});
