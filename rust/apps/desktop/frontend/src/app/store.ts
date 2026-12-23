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

export function setActiveView(next: View) {
  if (next !== activeView) {
    visit++;
    // The old page stays until the new one has its data. Its buttons would act there.
    // The next page is another element, and the views above it stay usable.
    document.querySelector("main")?.setAttribute("inert", "");
  }
  activeView = next;
}

// Counts the changes of the page, so that a page left and opened again is another visit.
let visit = 0;
const running = new Set<string>();

/**
 * Runs what a click started, once per visit of the page: null while the same one still
 * runs. here() is false after the user left the page, so a late answer opens no question.
 */
export async function onceHere<T>(what: string, run: (here: () => boolean) => Promise<T>): Promise<T | null> {
  const mine = visit;
  const key = `${mine} ${what}`;
  if (running.has(key)) return null;
  running.add(key);
  try {
    return await run(() => visit === mine);
  } finally {
    running.delete(key);
  }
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
