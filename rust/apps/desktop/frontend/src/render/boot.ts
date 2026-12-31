// The first draw of the window: wait while Rust is still starting, then show
// the first screen, or a failed page with a way to try again.
//
// A command can answer STILL_STARTING until Rust has set up the config, the store, the
// catalog and the runtimes. The window can load before that,
// most on a first start, when the PC scans the new program and sets up WebView2. A
// single GetAppState lost that race and drew a dead failed page. bootWhenReady asks
// again with a short backoff, for a bounded time, and only a real error, or a start
// that never ends, reaches the failed page. Behind a failed page for a slow start
// it keeps asking, so the window moves on by itself when the start does finish. A read
// that never answers reaches the failed page the same way.
//
// createBoot holds the whole boot main.ts runs: the starting and failed pages in
// #app, and Try again. main.ts passes only its bindings and
// its draw functions, so the checks run the boot the window runs.

import { focusHeading } from "./focus.js";
import { escapeHtml } from "./format.js";
import { currentLocale, ht, t } from "./i18n.js";
import type { TakeoverStatus } from "../wails";

/**
 * The exact text of the error while Rust starts. A command rejects with an Error whose
 * message is the error's text, so this text is the signal.
 * tests/test_desktop_screens.py compares it with the text in Rust.
 */
export const STILL_STARTING = "app is still starting";

/** How long the window waits for Rust to finish starting. */
export const BOOT_WAIT_MS = 60_000;

/**
 * How long a page that is known waits for its language. Rust reads one small file for it,
 * which takes milliseconds. Longer than this, the folder hangs, and what the page says
 * matters more than its language.
 */
export const EARLY_WAIT_MS = 1_000;

const FIRST_DELAY_MS = 200;
const MAX_DELAY_MS = 2_000;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Whether a rejected call means Rust has not finished starting. */
export function isStillStarting(error: unknown): boolean {
  return errorText(error) === STILL_STARTING;
}

/** Rust is starting and waits for something that the user should know, in their language. */
export class StillWaiting extends Error {
  constructor(readonly waitsFor: string) {
    super(STILL_STARTING);
  }
}

function waitsFor(error: unknown): string {
  return error instanceof StillWaiting ? error.waitsFor : "";
}

/** Rust will not start with the data it found. Asking again gives the same answer. */
export class StartRefused extends Error {
  /** cannotReplace: this version leaves the folder to the earlier one, on purpose. */
  constructor(message: string, readonly cannotReplace = false) {
    super(message);
  }
}

/** The reasons of a refusal on purpose (handover/guard.rs). Their text says everything. */
const CANNOT_REPLACE = ["feature_missing", "feature_unknown"];

/**
 * The start has three ends. Still running: the boot waits and asks again, so no event
 * can be missed. Done: the note for the user, "" when there is none. Refused: an error.
 */
export function startNote(start: TakeoverStatus): string {
  if (start.state === "done") return start.detail;
  if (start.state === "pending") {
    throw start.reason === "waits" ? new StillWaiting(start.detail) : new Error(STILL_STARTING);
  }
  if (CANNOT_REPLACE.includes(start.reason) && start.detail) throw new StartRefused(start.detail, true);
  throw new StartRefused([start.reason, start.detail].filter(Boolean).join(": "));
}

/** The calm page shown while Rust starts. waits says what for, "" when that is only itself. */
export function renderStarting(waits = ""): string {
  return `<main class="center" data-boot="starting"><section class="panel"><h1>${ht("boot.starting.title")}</h1><p role="status">${waits ? escapeHtml(waits) : ht("boot.starting.body")}</p></section></main>`;
}

/** The failed page, with the error, and a Try again button when that can help. */
export function renderFailed(error: unknown): string {
  const slow = isStillStarting(error);
  const text = slow
    ? t("boot.failed.slow", { seconds: BOOT_WAIT_MS / 1000 })
    : errorText(error);
  const refused = error instanceof StartRefused;
  // A slow start has not failed: a user who reads that could close the app in the middle of it.
  const cannotReplace = error instanceof StartRefused && error.cannotReplace;
  const heading = ht(slow ? "boot.starting.title" : cannotReplace ? "boot.refused.cannotReplace" : "boot.failed.title");
  return `<main class="center" data-boot="failed"><section class="panel"><h1>${heading}</h1><div role="alert">${refused ? `<p>${ht("boot.refused.body")}</p>` : ""}<pre>${escapeHtml(text)}</pre></div>${refused ? "" : `<div class="gate-actions"><button class="btn btn-primary" type="button" data-boot-retry>${ht("boot.failed.retry")}</button></div>`}</section></main>`;
}

export interface BootSteps {
  /**
   * Read the state, and answer the step that draws the first screen. Rejects as the
   * bindings do. It changes nothing on the page itself: a newer boot can take over while
   * it reads. beforePage takes what must hold before this boot draws any page of its own,
   * such as the language. Each read goes through stillMine: it rejects when a newer boot
   * took over, so the older one asks for nothing more. early asks for the language of a page
   * that comes before the start is done. It waits EARLY_WAIT_MS at most: a later answer
   * draws the page on screen again, unless that has a Try again button.
   */
  load(
    beforePage: (run: () => void) => void,
    stillMine: <T>(read: Promise<T>) => Promise<T>,
    early: (read: () => Promise<() => void>) => Promise<void>,
  ): Promise<() => void>;
  /**
   * Draw the starting page. Called on the first STILL_STARTING, and when what the start waits
   * for or the language changes.
   */
  showStarting(waits: string): void;
  /** Draw the failed page for error. Try again runs leave before the newer boot. */
  showFailed(error: unknown, leave: () => void): void;
  sleep(ms: number): Promise<void>;
  /** Run fn once after ms, whatever the boot waits for then. */
  after(ms: number, fn: () => void): void;
  /** The wait before the failed page; BOOT_WAIT_MS when unset. */
  waitMs?: number;
  /** False once a newer boot (Try again) has taken over: this one then stops. */
  isCurrent?: () => boolean;
}

/**
 * Run load until it succeeds, then draw what it read. While it rejects with STILL_STARTING, show the
 * starting page and try again with a backoff. Any other error shows the failed
 * page and stops. After waitMs without an end, and without a word on what the start waits
 * for, the failed page shows once, also when a read hangs. The boot goes on behind it, so a start that finishes later still reaches
 * the first screen.
 * Resolves true when the first screen is drawn, false when it stops.
 */
export async function bootWhenReady(steps: BootSteps): Promise<boolean> {
  const current = steps.isCurrent ?? (() => true);
  let delay = FIRST_DELAY_MS;
  let ended = false;
  let shown: "" | "starting" | "failed" = "";
  let waits = "";
  let prepare = () => {};
  const stillMine = async <T>(read: Promise<T>): Promise<T> => {
    const value = await read;
    if (!current()) throw new Error("a newer start took over"); // never shown: see the catch below
    return value;
  };
  // Draws the page on screen once more. Null for a page with Try again: the button may be
  // in use, so that page stays as it is, and the next try begins with the new language.
  let redraw: (() => void) | null = null;
  const showFailed = (error: unknown) => {
    prepare();
    const draw = () => steps.showFailed(error, () => prepare());
    redraw = error instanceof StartRefused ? draw : null;
    draw();
  };
  // One question at a time: a folder that hangs would hold every further one as well.
  let question: Promise<void> | null = null;
  let late = false;
  let started = false;
  const early = async (read: () => Promise<() => void>): Promise<void> => {
    question ??= read().then((run) => {
      const wasLate = late;
      question = null;
      late = false;
      // The started app has said its language, or a newer boot draws.
      if (started || !current()) return;
      prepare = run;
      if (!wasLate || !redraw) return;
      const spoken = currentLocale();
      prepare();
      if (currentLocale() !== spoken) redraw();
    });
    if (late) return;
    const asked = question;
    await Promise.race([asked, new Promise<void>((resolve) => steps.after(EARLY_WAIT_MS, resolve))]);
    late = question === asked;
  };
  const beforePage = (run: () => void) => {
    started = true;
    prepare = run;
  };
  let limits = 0;
  const limit = () => {
    const mine = ++limits;
    steps.after(steps.waitMs ?? BOOT_WAIT_MS, () => {
      if (ended || !current() || mine !== limits) return;
      shown = "failed";
      waits = "";
      showFailed(new Error(STILL_STARTING));
    });
  };
  limit();
  for (;;) {
    if (!current()) return false;
    try {
      const draw = await steps.load(beforePage, stillMine, early);
      // Try again started a newer boot during the read: that one draws.
      if (!current()) return false;
      ended = true;
      prepare();
      draw();
      return true;
    } catch (error) {
      if (!current()) return false;
      if (!isStillStarting(error)) {
        ended = true;
        showFailed(error);
        return false;
      }
      // The page says what the start waits for, and Rust gives up by itself. So the limit
      // begins with the last such answer, and what is read after the wait has one too.
      if (waitsFor(error)) limit();
      const changed = !shown || waitsFor(error) !== waits;
      const spoken = currentLocale();
      // The settings can be read a moment later than the first page is drawn. A failed page
      // stays as it is, with its button.
      if (changed || shown === "starting") prepare();
      if (changed || currentLocale() !== spoken) {
        waits = waitsFor(error);
        redraw = () => steps.showStarting(waits);
        steps.showStarting(waits);
        shown = "starting";
      }
      await steps.sleep(delay);
      delay = Math.min(delay * 2, MAX_DELAY_MS);
    }
  }
}

/** What createBoot needs from main.ts. */
export interface BootPage {
  /** #app: the boot's pages go here. */
  root: ParentNode & { innerHTML: string };
  /** Read the state, and answer the step that draws the first screen (BootSteps.load). */
  load: BootSteps["load"];
  /** What Try again does when asking again cannot help. True: it did, so no new boot. */
  reload?(): boolean;
  sleep(ms: number): Promise<void>;
  after(ms: number, fn: () => void): void;
  waitMs?: number;
}

/**
 * The window's boot: returns boot(), which draws the starting page while Rust
 * starts, the failed page with Try again when it fails, and the first screen
 * when it is ready. Try again calls boot() again, and a newer boot stops the older
 * one, so two never poll at once.
 */
export function createBoot(page: BootPage): () => Promise<boolean> {
  let generation = 0;
  const boot = (): Promise<boolean> => {
    const mine = ++generation;
    return bootWhenReady({
      load: page.load,
      showStarting: (waits) => {
        page.root.innerHTML = renderStarting(waits);
        focusHeading(page.root);
      },
      showFailed: (error, leave) => {
        page.root.innerHTML = renderFailed(error);
        focusHeading(page.root);
        wireBootRetry(page.root, () => {
          leave();
          void (page.reload?.() || boot());
        });
      },
      sleep: page.sleep,
      after: page.after,
      waitMs: page.waitMs,
      isCurrent: () => mine === generation,
    });
  };
  return boot;
}

/** Wire the failed page's Try again button inside scope. */
export function wireBootRetry(scope: ParentNode, retry: () => void): void {
  scope.querySelectorAll<HTMLButtonElement>("[data-boot-retry]").forEach((button) => {
    button.addEventListener("click", () => {
      button.disabled = true;
      retry();
    });
  });
}
