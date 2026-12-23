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
