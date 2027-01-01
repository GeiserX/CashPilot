// What is wrong with the translations of a folder of locale files.
import { createHash } from 'node:crypto';
import type { Texts } from './repo';

export const sourceHash = (english: string) => createHash('sha256').update(english).digest('hex').slice(0, 12);

/** The parts of a text that the app fills in or reads: {name}, plurals, choices, and tags with their links. */
export function placeholders(text: string): string {
  const found = new Set<string>();
  let at = 0;
  const message = (inside: boolean): void => {
    while (at < text.length && !(inside && text[at] === '}')) {
      if (text[at] === '{') argument();
      else at++;
    }
  };
  const argument = (): void => {
    const [whole, name, kind] = /^\{\s*(\w+)\s*(?:,\s*(\w+)\s*,|(?=\}))/.exec(text.slice(at)) ?? [];
    if (!whole) throw new Error('broken braces');
    at += whole.length;
    found.add(`{${name}}`);
    const words: string[] = [];
    while (kind && text[at] !== '}') {
      const [start, word] = /^\s*(=?\w+)\s*\{/.exec(text.slice(at)) ?? [];
      if (!start) throw new Error('broken braces');
      at += start.length;
      words.push(word);
      message(true);
      at++;
      at += /^\s*/.exec(text.slice(at))![0].length;
    }
    if (kind && !words.includes('other')) throw new Error('no "other"');
    // Languages have different plural forms. The words of a choice come from the program.
    if (kind) found.add(`{${name}, ${kind}${kind === 'select' ? ` ${words.sort()}` : ''}}`);
    if (text[at] !== '}') throw new Error('broken braces');
    at++;
  };
  try {
    message(false);
    if (text.replace(/[^{}]/g, '').length % 2) throw new Error('broken braces');
  } catch (error) {
    return (error as Error).message;
  }
  for (const [, tag, attributes] of text.matchAll(/<(\/?\w+)([^>]*)>/g)) {
    found.add(`<${tag} ${/href="([^"]*)"/.exec(attributes)?.[1] ?? ''}>`);
  }
  return [...found].sort().join(' ');
}

/**
 * A stale translation is no problem: the app shows the English for it. Its placeholders are those
 * of the old English, so they count only for a translation that is not stale. One without a source
 * hash would stay when its English changes, and an extra one is never shown.
 */
export function translationProblems(
  english: Texts, translations: Record<string, Texts>, hashes: Record<string, Texts>,
): string[] {
  return Object.entries(translations).flatMap(([language, texts]) => {
    const problems: string[] = [];
    for (const [key, source] of Object.entries(english)) {
      const say = (kind: string) => problems.push(`${language}: ${kind} ${key}`);
      const hash = hashes[language]?.[key];
      if (typeof texts[key] !== 'string' || !texts[key].trim()) say('missing');
      else if (!hash) say('unstamped');
      else if (hash === sourceHash(source) && placeholders(texts[key]) !== placeholders(source)) say('placeholder');
    }
    for (const key of Object.keys(texts)) if (!(key in english)) problems.push(`${language}: extra ${key}`);
    return problems;
  });
}
