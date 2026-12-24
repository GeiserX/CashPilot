// The language: what Rust says to use, the Settings picker's choice, and the
// locale the render functions draw in.
import { GetLanguageState, SetLanguage } from "../bridge/app";
import { currentLocale, setLocale, textDirection } from "../render/i18n";
import type { LanguageState } from "../wails";
import { loadAppState, render } from "./hooks";
import { showErrorToast } from "./toast";

// The language picker's state, from Rust. null until the first read.
export let languageState: LanguageState | null = null;

// The language comes from Rust: the saved choice, else the OS language, else the
// webview's. A failed read keeps English, which is bundled.
export async function loadLanguage() {
  applyLanguage(await readLanguage());
}

/** What Rust says now, or null. It switches nothing: that is applyLanguage. */
export async function readLanguage(): Promise<LanguageState | null> {
  try {
    return await GetLanguageState(webviewLanguages());
  } catch {
    return null;
  }
}

function webviewLanguages(): string[] {
  return [...(navigator.languages ?? [])];
}

export function applyLanguage(next: LanguageState | null) {
  languageState = next;
  setLocale(next?.active ?? "en", next?.messages ?? {});
  const html = document.documentElement;
  if (html) {
    html.lang = currentLocale();
    html.dir = textDirection();
  }
}

// Picks reach Rust one at a time and in order, so the saved choice is always
// the last one made. A pick that a later one has superseded is not drawn.
let languageRequest = 0;

let languageQueue: Promise<void> = Promise.resolve();

export function chooseLanguage(code: string) {
  const request = ++languageRequest;
  languageQueue = languageQueue.then(() => pickLanguage(code, request));
  return languageQueue;
}

async function pickLanguage(code: string, request: number) {
  let next: LanguageState;
  try {
    next = await SetLanguage(code, webviewLanguages());
  } catch (error) {
    showErrorToast({scope: "language", error: String(error)});
    // Draw what Rust holds now, so the picker and the page match the saved choice.
    if (request === languageRequest) {
      await loadLanguage();
      render();
    }
    return;
  }
  if (request !== languageRequest) return;
  applyLanguage(next);
  // The catalog text and the reminders come from Rust in the language Rust holds,
  // so read the state again: without this they stay in the old language until
  // the next background refresh. A failed read still switches the page.
  try {
    await loadAppState();
  } catch {
    // The next state read brings the catalog text in the new language.
  }
  if (request !== languageRequest) return;
  // Everything on screen is drawn from the new language at once.
  render();
}
