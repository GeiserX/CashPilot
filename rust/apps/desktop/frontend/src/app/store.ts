// What every screen shares: the state Rust last sent, and the screen on show.
//
// Both are exported as live bindings, so a screen reads `state` and always sees
// the newest one. Only the setters write them. A screen never keeps its own copy
// of the state: it reads this one each time it draws.
import { runtimeState } from "../render/runtime_state";
import type { AppState, RuntimeStatus } from "../wails";

export type View = "dashboard" | "wizard" | "catalog" | "settings" | "fleet" | "activity" | "import" | "runtime" | "security";

export let state: AppState | null = null;

export function setState(next: AppState | null) {
  state = next;
}

export let activeView: View = "dashboard";

/** Counts the changes of the page: one that was left and opened again is another visit. */
export let visit = 0;

export function setActiveView(next: View) {
  if (next !== activeView) {
    visit++;
    // The old page stays until the new one has its data. Its buttons would act there.
    // The next page is another element, and the views above it stay usable.
    document.querySelector("main")?.setAttribute("inert", "");
  }
  activeView = next;
}

// The Docker status Import, Fleet and Activity were last drawn with. Their Docker
// controls and lines follow it, so a change redraws them (updateRuntimeSurfaces).
let dockerDrawn = "";

function dockerKey(runtime: RuntimeStatus) {
  return `${runtime.available}|${runtimeState(runtime).kind}|${(runtime.nativeServices || []).join(",")}`;
}

export function drewDocker(runtime: RuntimeStatus) {
  dockerDrawn = dockerKey(runtime);
}

export function dockerChanged(runtime: RuntimeStatus) {
  return dockerKey(runtime) !== dockerDrawn;
}

/**
 * The reads of one kind of data for one page, whoever asks: a draw, the refresh after an
 * action or a second try. A read counts while it is the last one that began, its page was
 * not left and nobody ended it. An answer or an error that does not count runs no code.
 *
 * This covers reads only. What a change did (a save, a deploy, a removal) is told to the
 * user on every page. Kept elsewhere, with an order of their own: the app state and its
 * summary (main.ts), the miner rows on Fleet and the language.
 */
export class Reads {
  private readonly page: View;
  private last = 0;

  constructor(page: View) {
    this.page = page;
  }

  /** Starts a read of several steps. The function says whether it still counts. */
  begin(): () => boolean {
    const mine = ++this.last;
    const opened = activeView === this.page ? visit : -1;
    return () => mine === this.last && opened === visit;
  }

  /** What still runs no longer counts: its form was closed or changed, or its data is gone. */
  end(): void {
    this.last++;
  }

  /** Runs one read, and then use or fail, in the same step as the check that it counts. */
  async read<T>(ask: () => Promise<T>, use: (value: T) => void, fail: (error: unknown) => void): Promise<void> {
    const counts = this.begin();
    let value: T;
    try {
      value = await ask();
    } catch (error) {
      if (counts()) fail(error);
      return;
    }
    if (counts()) use(value);
  }
}

/** The reads of the same data for each name: a service, a container, a proxy. */
export class ReadsByName {
  private readonly page: View;
  private readonly all = new Map<string, Reads>();

  constructor(page: View) {
    this.page = page;
  }

  of(name: string): Reads {
    let reads = this.all.get(name);
    if (!reads) this.all.set(name, reads = new Reads(this.page));
    return reads;
  }

  end(): void {
    for (const reads of this.all.values()) reads.end();
  }
}
