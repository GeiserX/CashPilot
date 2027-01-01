// The Desktop screens in rust/apps/desktop: where each file came from, their texts and links, and
// what they share with the Rust side and with the window checks of the build machines.
//
//   bun test tests/desktop
import { expect, test } from 'bun:test';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { lockfile, lockfileProblems } from './lockfile';
import { DESKTOP, LOCALES, ROOT, SCREENS, type Texts, gitFiles, glob, groups, json, language, read } from './repo';
import { placeholders, sourceHash, translationProblems } from './translations';

const sha256 = (path: string) => createHash('sha256').update(readFileSync(ROOT + path)).digest('hex');

// --- Where each file came from. frontend/ORIGIN has a line for each.

function originProblems(origin: string, files: string[], hashOf: (path: string) => string): string[] {
  const problems: string[] = [];
  const listed = new Set<string>();
  const lines = origin.split('\n').filter((line) => line && !line.startsWith('#'));
  for (const line of lines) {
    const [, state, hash, path] = /^(\S+) (\S+) (.+)$/.exec(line) ?? [];
    if (listed.has(path)) problems.push(`${path}: listed twice`);
    listed.add(path);
    if (!files.includes(path)) problems.push(`${path}: listed, but the file is gone`);
    else if (state === 'new') {
      if (hash !== '-') problems.push(`${path}: a new file has no original hash`);
    } else if (state !== 'same' && state !== 'edited') problems.push(`${path}: unknown state ${state}`);
    else if (!/^[0-9a-f]{64}$/.test(hash)) problems.push(`${path}: no SHA-256`);
    else if ((hashOf(path) === hash) !== (state === 'same')) problems.push(`${path}: is not "${state}"`);
  }
  return [...problems, ...files.filter((path) => !listed.has(path)).map((path) => `${path}: not listed`)];
}

test('every copied file is the original or says that it was edited', () => {
  const files = gitFiles(`${DESKTOP}frontend`, `${DESKTOP}i18n`)
    .map((path) => path.slice(DESKTOP.length))
    .filter((path) => path !== 'frontend/ORIGIN');
  expect(originProblems(read(`${DESKTOP}frontend/ORIGIN`), files, (path) => sha256(DESKTOP + path))).toEqual([]);
});

test('a file that changed in silence is found', () => {
  const hash = 'a'.repeat(64);
  const check = (line: string, files = ['f.ts']) => originProblems(`# note\n${line}\n`, files, () => hash);
  expect(check(`same ${hash} f.ts`)).toEqual([]);
  expect(check('new - f.ts')).toEqual([]);
  expect(check(`edited ${'b'.repeat(64)} f.ts`)).toEqual([]);
  for (const wrong of [`same ${'b'.repeat(64)} f.ts`, `edited ${hash} f.ts`, `new ${hash} f.ts`, `old ${hash} f.ts`, 'same x f.ts']) {
    expect(check(wrong)).toHaveLength(1);
  }
  expect(check(`same ${hash} f.ts`, ['f.ts', 'g.ts'])).toEqual(['g.ts: not listed']);
  expect(check(`same ${hash} f.ts`, [])).toEqual(['f.ts: listed, but the file is gone']);
});

// --- Translations.

test('every language has every text', () => {
  const load = (pattern: string) => Object.fromEntries(glob(pattern).map((path) => [language(path), json(path)]));
  const { en, ...translations } = load(`${LOCALES}*.json`);
  const hashes = load(`${DESKTOP}i18n/source-hashes/*.json`);
  expect(Object.keys(translations)).toHaveLength(19);
  expect(Object.keys(hashes)).toEqual(Object.keys(translations));
  expect(Object.entries<string>(en).filter(([, text]) => /^(broken|no )/.test(placeholders(text)))).toEqual([]);
  expect(translationProblems(en, translations, hashes)).toEqual([]);
});

test('other placeholders count only in a translation that is not stale', () => {
  const problems = (text: string | undefined, from = 'Quit {app}', english = 'Quit {app}') =>
    translationProblems(
      { quit: english }, { de: text === undefined ? {} : { quit: text } }, { de: from ? { quit: sourceHash(from) } : {} },
    );
  expect(problems('{app} beenden')).toEqual([]);
  expect(problems('Beenden')).toEqual(['de: placeholder quit']);
  expect(problems('Beenden', 'Quit')).toEqual([]);
  expect(problems('{app} beenden', '')).toEqual(['de: unstamped quit']);
  expect(problems(undefined)).toEqual(['de: missing quit']);
  expect(problems(' ')).toEqual(['de: missing quit']);
  expect(translationProblems({}, { de: { quit: 'x' } }, {})).toEqual(['de: extra quit']);

  const days = 'In {n, plural, one {# day} other {{n} days}}';
  const pair = (english: string, german: string) => problems(german, english, english).length === 0;
  expect(pair(days, 'In {n, plural, other {{n} Tagen}}')).toBe(true);
  expect(pair(days, 'In {n, plural, one {# Tag}}')).toBe(false);
  expect(pair(days, 'In {n} Tagen')).toBe(false);
  expect(pair(days, 'In {n, plural, one {# Tag} other {{n} Tagen}')).toBe(false);
  expect(pair('{s, select, on {On} other {Off}}', '{s, select, an {An} other {Aus}}')).toBe(false);
  expect(pair('<a href="https://a">A</a>', '<a href="https://b">A</a>')).toBe(false);
  expect(pair('<b>A</b>', 'A')).toBe(false);
  expect(pair('A', 'A}')).toBe(false);
});

// --- Packages and links.

test('the lockfile names only known packages from the npm registry', () => {
  expect(lockfileProblems(lockfile())).toEqual([]);
  const broken = (change: object) => {
    const lock = lockfile();
    Object.assign(lock.packages[Object.keys(lock.packages)[1]], change);
    return lockfileProblems(lock);
  };
  expect(broken({ resolved: 'https://example.com/a.tgz' })).toHaveLength(1);
  expect(broken({ integrity: 'sha1-x' })).toHaveLength(1);
  expect(broken({ license: 'GPL-3.0' })).toHaveLength(1);
  expect(broken({ dev: false, devOptional: false })).toHaveLength(1);
  expect(lockfileProblems({ packages: { '': {} } })).toHaveLength(1);
});

/** The sign-up link and the code of each service. The project lives from them. */
function referrals(services: any[]): Record<string, Texts> {
  return Object.fromEntries(services.map(({ slug, referral }) => [
    slug,
    Object.fromEntries(['signup_url', 'code', 'code_entry'].filter((key) => referral?.[key]).map((key) => [key, referral[key]])),
  ]));
}

// A wanted change edits tests/desktop_referrals.json in the same pull request.
test('no referral link or code changes unnoticed', () => {
  const services = glob('services/[!_]*/*.yml').map((path) => Bun.YAML.parse(read(path)) as any);
  const frozen = json('tests/desktop_referrals.json');
  expect(services.length).toBeGreaterThan(80);
  expect(referrals(services)).toEqual(frozen);
  const changed = services.find(({ referral }) => referral?.code);
  changed.referral.code += 'x';
  expect(referrals(services)).not.toEqual(frozen);
});

test('the support links of the screens stay the same', () => {
  const links = groups(read(`${SCREENS}render/settings.ts`), /"(https:\/\/(?:github\.com\/sponsors|www\.buymeacoffee\.com)\/[^"]*)"/g);
  expect(links).toEqual(['https://github.com/sponsors/GeiserX', 'https://www.buymeacoffee.com/geiser']);
});

// Rust refuses an address that it does not know, so a wrong one shows only on a click.
test('Rust opens every link to our own pages that the screens write', () => {
  const { opens } = json('tests/desktop_links.json') as { opens: string[] };
  const written = glob(`${SCREENS}**/*.ts`).flatMap((path) =>
    groups(read(path), /["'`](https:\/\/(?:github\.com|geiserx\.github\.io)\/[^"'`\s$]*)["'`]/g));
  expect(new Set(written).size).toBeGreaterThanOrEqual(4);
  expect(written.filter((link) => !opens.includes(link))).toEqual([]);

  const tables = groups(read('rust/crates/desktop-app/src/links.rs'), /&\[&str\] = &\[(.*?)\];/gs);
  const [exact, ours] = tables.map((table) => groups(table, /"(https?:\/\/[^"]+)"/g));
  expect([exact.length, ours.length]).toEqual([8, 4]);
  expect(exact.filter((link) => !opens.includes(link))).toEqual([]);
  expect(ours.filter((start) => !opens.some((link) => link.startsWith(start) && link !== start))).toEqual([]);
});

// --- What the screens share with Rust. A wrong name there fails only when somebody clicks.

const adapter = () => read(`${SCREENS}bridge/app.ts`);
const allowed = () => (Bun.TOML.parse(read(`${DESKTOP}permissions/local.toml`)) as any).permission[0].commands.allow as string[];

/** The commands that the screens call, with the names of the arguments. */
function calls(source: string): Record<string, string[]> {
  return Object.fromEntries(groups(source, /^export const \w+ = command<.*>\(([^()]*)\);$/gm).map((line) => {
    const [name, ...args] = groups(line, /"(\w+)"/g);
    return [name, args];
  }));
}

/** The commands of Rust. Tauri writes `a_name` as `aName`, and fills in the types of its own. */
function commands(source: string): Record<string, string[]> {
  const found = source.matchAll(/#\[tauri::command\]\s*(?:pub(?:\([^)]*\))? )?(?:async )?fn (\w+)\((.*?)\)\s*(?:->|\{)/gs);
  return Object.fromEntries([...found].map(([, name, params]) => [
    name,
    [...params.matchAll(/(\w+):\s*((?:[^,<]|<[^>]*>)+)/g)]
      .filter(([, , type]) => !/^(State<|AppHandle|WebviewWindow)/.test(type))
      .map(([, arg]) => arg.replace(/_(\w)/g, (_, letter) => letter.toUpperCase())),
  ]));
}

test('the screens call the commands of Rust by their names and arguments', () => {
  const sent = calls(adapter());
  const taken = commands(gitFiles(`${DESKTOP}src`).filter((path) => path.endsWith('.rs')).map(read).join('\n'));
  expect(Object.keys(sent)).toHaveLength(adapter().split('= command<').length - 1);
  expect(Object.keys(sent).length).toBeGreaterThan(100);
  const both = Object.keys(sent).filter((name) => name in taken);
  expect(both.length).toBeGreaterThanOrEqual(20);
  expect(both.filter((name) => `${sent[name]}` !== `${taken[name]}`)).toEqual([]);
  expect(allowed().filter((name) => name in sent && !(name in taken))).toEqual([]);

  expect(calls('export const a = command<void>("do_it", "someName");')).toEqual({ do_it: ['someName'] });
  expect(commands('#[tauri::command]\npub async fn do_it(app: AppHandle, some_name: Option<String>, x: u8) -> R {'))
    .toEqual({ do_it: ['someName', 'x'] });
});

test('the window may call only what a screen uses', () => {
  const named = [...adapter().matchAll(/^export const (\w+) = command<.*>\("(\w+)"/gm)];
  const others = glob(`${SCREENS}**/*.ts`).filter((path) => !/\/(app|wails\.d)\.ts$/.test(path));
  const words = new Set(others.flatMap((path) => read(path).match(/\w+/g) ?? []));
  const used = named.filter(([, call]) => words.has(call)).map(([, , command]) => command);
  expect(used.length).toBeGreaterThan(100);
  expect(allowed().length).toBeGreaterThan(20);
  expect(allowed().filter((command) => !used.includes(command))).toEqual([]);
});

// With another text the window shows an error page during a normal start.
test('the window knows the text that Rust sends while it starts', () => {
  const sent = groups(read('rust/crates/desktop-app/src/events.rs'), /pub const ERR_STILL_STARTING: &str = ("[^"]+");/g);
  const known = groups(read(`${SCREENS}render/boot.ts`), /export const STILL_STARTING = ("[^"]+");/g);
  expect(sent).toHaveLength(1);
  expect(known).toEqual(sent);
});

// A wrong name shows only when somebody clicks Copy, or when Remove keeps the key.
test('the screens and Rust use the same names for secrets', () => {
  const settings = read('rust/crates/desktop-app/src/settings.rs');
  const copy = read('rust/crates/desktop-app/src/secret_copy.rs');
  for (const kind of ['SecretName', 'Copied']) {
    const [variants] = groups(copy, new RegExp(`pub enum ${kind} \\{(.*?)\\n\\}`, 'gs'));
    const inRust = groups(variants, /^    (\w+),$/gm).map((name) => name.replace(/(?<=.)([A-Z])/g, '-$1').toLowerCase());
    const [type] = groups(read(`${SCREENS}wails.d.ts`), new RegExp(`export type ${kind} = ([^;]+);`, 'g'));
    expect(inRust.length).toBeGreaterThanOrEqual(2);
    expect(groups(type, /"([a-z-]+)"/g)).toEqual(inRust);
  }
  const rows = groups(settings, /EnvSetting::secret\(\s*"(\w+)"/g);
  expect(rows).toEqual(['fleetApiKey', 'upstreamKey', 'earnfmSupabaseAnonKey', 'repocketFirebaseKey']);
  // A secret row can only come from the constructor that takes no value.
  expect(settings.split('secret: true')).toHaveLength(2);
  const clears = [...read(`${SCREENS}render/settings.ts`).matchAll(/^  (\w+): "(clear\w+)",$/gm)];
  expect(clears.map(([, row]) => row).sort()).toEqual(['earnfmSupabaseAnonKey', 'repocketFirebaseKey']);
  for (const [, , name] of clears) expect(settings.replaceAll('`', '"')).toContain(`"${name}"`);
});

// --- The window checks in rust/packaging/desktop run only on the build machines.

const PACKAGING = 'rust/packaging/desktop/';

test('the window checks wait for texts that the window shows', () => {
  const takeover = json('rust/crates/desktop-runtime/locales/takeover_messages.json').en;
  const known = [json(`${LOCALES}en.json`), json(`${LOCALES}de.json`), takeover].flatMap((texts) => Object.entries<string>(texts));
  const used = new Set<string>();
  for (const [name, line] of Object.entries({
    'window.sh': /^ *expect_text (.+)$/gm,
    'linux/page.sh': /^for words in (.+); do$/gm,
    'macos/page.sh': /for \(const words of \[(.+)\]\)/g,
    'windows/page.ps1': /^\$words = (.+)$/gm,
  })) {
    const words = groups(read(PACKAGING + name), line).flatMap((found) => groups(found, /'([^']+)'/g));
    expect(words, name).not.toEqual([]);
    for (const word of words.map((found) => found.replace(/^\^|\$$/g, '').toLowerCase())) {
      const keys = known.filter(([, text]) => text.toLowerCase().includes(word)).map(([key]) => key);
      expect(keys, `${name} waits for a text that no message has: ${word}`).not.toEqual([]);
      keys.forEach((key) => used.add(key));
    }
  }
  // A message can stay in the files after its last use. These show only while a part is missing,
  // so they go when the part comes. NOT-READY.md has the names of the parts.
  const [table] = read(`${DESKTOP}NOT-READY.md`).split('\n## Not ready\n')[1].split('\n## ');
  const missing = groups(table, /^\| `(\w+)` \|/gm);
  const shown: Record<string, boolean> = {
    'notReady.short': missing.includes('stateBackups'),
    'notReady.docker': missing.includes('runtime'),
    'notReady.dockerSteps': missing.includes('runtime'),
  };
  expect([...used].filter((key) => key.startsWith('notReady.') && !(key in shown))).toEqual([]);
  expect([...used].filter((key) => shown[key] === false), 'the window no longer shows these').toEqual([]);
});

// The reader puts blanks into words, and a longer note breaks its lines at other words.
test('the window check reads a text across blanks and lines, and fails without it', () => {
  const [wait] = groups(read(`${PACKAGING}window.sh`), /^(expect_text\(\) \{\n.*?^\}$)/gms);
  const finds = (page: string, ...wanted: string[]) => {
    // The tools of the display are functions here, and no second passes between two looks.
    const tools = 'ffmpeg() { :; }; sleep() { :; }; tesseract() { printf %s "$page"; }; app=$$; scratch=.; DISPLAY=:0';
    const script = `set -euo pipefail\npage=$1; shift\n${tools}\n${wait}\nexpect_text "$@"`;
    const { status, stderr } = spawnSync('bash', ['-c', script, '-', page, ...wanted], { cwd: tmpdir(), encoding: 'utf8' });
    if (status !== 0) expect(stderr).toContain('did not render');
    return status === 0;
  };
  expect(finds('Menu\nWelcome to Cash PilotClub\n', 'welcome to cashpilotclub')).toBe(true);
  expect(finds('It is set up to start another\ncopy of CashPilot: here\n', 'start another copy of cashpilot')).toBe(true);
  expect(finds('Menu\nWelcome to another app\n', 'welcome to cashpilotclub')).toBe(false);
  expect(finds('', 'welcome to cashpilotclub')).toBe(false);
  // A whole line stays a whole line, and the text of the other page still counts against it.
  expect(finds('Menu\nLaufzeit umgebung\n', '^laufzeitumgebung$', 'womit die apps')).toBe(true);
  expect(finds('Die Laufzeitumgebung hier\n', '^laufzeitumgebung$')).toBe(false);
  expect(finds('Laufzeitumgebung\nWomit die\nApps laufen\n', '^laufzeitumgebung$', 'womit die apps')).toBe(false);
});

// The field is below the first screen, so its text shows only when the page follows the focus.
test('the window check moves to the key before it looks for it', () => {
  const steps = read(`${PACKAGING}window.sh`).split('\n').filter((line) => /^(tab_to|xdotool|expect_text|if .*cmp) ?/.test(line));
  const look = steps.indexOf("expect_text 'use copy to get it'");
  expect(steps.slice(look - 1, look + 3)).toEqual([
    'tab_to 22 shift+Tab shift+Tab shift+Tab',
    "expect_text 'use copy to get it'",
    'xdotool key Return',
    "expect_text 'key is in the clipboard'",
  ]);
  // The copied key is compared with the file, silently.
  expect(steps[look + 3]).toContain('cmp -s <(timeout 5s xclip -selection clipboard -out)');
});

// Tesseract 4 reads the heading as "Welcome to Cash PilotClub".
test('the look at the first page allows a blank in a word and nothing else', () => {
  const folder = mkdtempSync(`${tmpdir()}/page-`);
  try {
    for (const [name, line] of Object.entries({
      ffmpeg: ':',
      tesseract: 'printf %s "$PAGE"',
      od: 'for i in 1 2 3; do echo " $COLOUR"; done',
      mktemp: `echo '${folder}/large.png'`,
      realpath: 'echo "$1"',
    })) {
      writeFileSync(`${folder}/${name}`, `#!/bin/sh\n${line}\n`);
      chmodSync(`${folder}/${name}`, 0o755);
    }
    const [background] = groups(read(`${SCREENS}style.css`), /--bg-primary: *#([0-9a-f]{6});/g);
    const look = (page: string, colour = background.match(/../g)!.join(' ')) => {
      const { status, stderr } = spawnSync('bash', [`${ROOT}${PACKAGING}linux/page.sh`, 'picture.png'], {
        env: { PATH: `${folder}:/usr/bin:/bin`, PAGE: page, COLOUR: colour }, encoding: 'utf8',
      });
      expect(status === 0).toBe(stderr === '');
      return stderr;
    };
    expect(look('Welcome to CashPilotClub\nLet it earn\nGet started\n')).toBe('');
    expect(look('Welcome to Cash PilotClub\nLet it earn\nGet\nstart ed\n')).toBe('');
    expect(look('Welcome to Cash Pilot\nGet started\n')).toContain('does not show "Welcome to CashPilotClub"');
    expect(look('Welcome to Cash PilotClub\nLet it earn\n')).toContain('does not show "Get started"');
    expect(look('')).toContain('does not show "Welcome to CashPilotClub"');
    expect(look('Welcome to CashPilotClub\nGet started\n', 'ff ff ff')).toContain('has the colour ffffff');
  } finally {
    rmSync(folder, { recursive: true });
  }
});
