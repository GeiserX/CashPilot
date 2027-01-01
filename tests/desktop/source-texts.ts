// The texts in the source files of the Desktop, without the comments and the tests.

const RUST_TOKEN = new RegExp(
  [
    String.raw`(?<comment>//[^\n]*|/\*.*?\*/)`,
    String.raw`\b[bc]?r(?<hashes>#*)"(?<raw>.*?)"\k<hashes>`,
    String.raw`"(?<text>(?:[^"\\]|\\.)*)"`,
    String.raw`(?<char>'(?:[^'\\]|\\(?:u\{[^}]*\}|x..|.))')`,
    String.raw`(?<code>[^/"'brc]+|.)`,
  ].join('|'),
  'gsu',
);

/** The next #[cfg(...)] that needs a test build: `test` alone or in all(...), not in any or not. */
function nextTestOnly(code: string, at: number): { start: number; end: number } | undefined {
  const cfg = /#\[cfg\((.*?)\)\]/gs;
  cfg.lastIndex = at;
  for (let found; (found = cfg.exec(code)); ) {
    let condition = found[1];
    for (let before = ''; before !== condition; ) {
      before = condition;
      condition = condition.replace(/(\w+)\(([^()]*)\)/g, (_, word, inner) => (word === 'all' ? inner : ''));
    }
    if (condition.split(/[\s,]+/).includes('test')) return { start: found.index, end: cfg.lastIndex };
  }
}

/** The strings of the product, with their lines, and the modules that only tests have. */
export function rustTexts(source: string): { texts: { line: number; text: string }[]; modules: string[] } {
  const strings: { at: number; line: number; text: string }[] = [];
  let code = '';
  let line = 1;
  for (const { 0: token, groups } of source.matchAll(RUST_TOKEN)) {
    const text = groups!.raw ?? groups!.text?.replace(/\\\n\s*/g, '');
    if (groups!.code) code += token;
    else if (text !== undefined) {
      strings.push({ at: code.length, line, text });
      code += '""';
    }
    line += token.split('\n').length - 1;
  }
  // What follows #[cfg(test)] ends with its block, or with a semicolon before any block.
  const skipped: [number, number][] = [];
  const modules: string[] = [];
  for (let found = nextTestOnly(code, 0); found; ) {
    let { start, end } = found;
    for (let depth = 0; end < code.length; ) {
      const char = code[end++];
      if ('{(['.includes(char)) depth++;
      if ('})]'.includes(char)) depth--;
      if (depth === 0 && ';}'.includes(char)) break;
    }
    skipped.push([start, end]);
    const module = /\bmod (\w+);$/.exec(code.slice(start, end));
    if (module) modules.push(module[1]);
    found = nextTestOnly(code, end);
  }
  return { texts: strings.filter(({ at }) => !skipped.some(([start, end]) => start <= at && at < end)), modules };
}

// A string or a regular expression is read as a whole, so "//" in it starts no comment.
const TS_TOKEN = new RegExp(
  [
    String.raw`(?<comment>//[^\n]*|/\*.*?\*/)`,
    String.raw`"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'`,
    String.raw`(?:(?<=[(,=:\[!&|?{};>+])|(?<![\w$.])(?:return|case|throw|typeof|yield|await|in|of)\b)\s*/(?![*/])(?:[^/\\\n\[]|\\.|\[(?:[^\]\\\n]|\\.)*\])+/`,
    '.',
  ].join('|'),
  'sy',
);
const TS_TEMPLATE = /(?:[^`\\$]|\\.|\$(?!\{))*(`|\$\{)/sy;

export function tsWithoutComments(source: string): string {
  let out = '';
  let at = 0;
  const inside: number[] = []; // the open braces of each ${ that is not closed yet
  const next = (pattern: RegExp) => {
    pattern.lastIndex = at;
    const found = pattern.exec(source)!;
    at = pattern.lastIndex;
    return found;
  };
  while (at < source.length) {
    const { 0: text, groups } = next(TS_TOKEN);
    if (groups!.comment) {
      out += '\n'.repeat(text.split('\n').length - 1);
      continue;
    }
    out += text;
    if (inside.length && text === '{') inside[inside.length - 1]++;
    if (inside.length && text === '}') inside[inside.length - 1]--;
    if (text === '`' || inside.at(-1) === 0) {
      if (text === '}') inside.pop();
      const rest = next(TS_TEMPLATE);
      out += rest[0];
      if (rest[1] === '${') inside.push(1);
    }
  }
  return out;
}
