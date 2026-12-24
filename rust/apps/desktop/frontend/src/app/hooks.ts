// The router's entry points, for code that main.ts imports.
//
// main.ts owns the router: it knows every screen, so it draws the right one.
// The shell and the screens need to ask it to draw, to read the state again or
// to open a view, but they cannot import main.ts without a cycle. main.ts hands
// its functions over once at start-up, with setAppHooks, and these call them.
import type { AppState } from "../wails";
import type { View } from "./store";

export interface AppHooks {
  render(): void;
  loadAppState(scope?: "all" | "runtime"): Promise<void>;
  // Read the earnings summary again, for a change that touches nothing else.
  loadSummary(): Promise<void>;
  // Publish a state this screen knows before the backend's next read says it (a
  // join that just went through). Every full read still out started before the
  // change, so none of them may land over it; the next read may.
  publishState(next: AppState): void;
  // Open a view from a navigation button: what a click on a tab does.
  navigate(view: View): void;
  // Read the runtime again, for the surfaces that show it.
  refreshRuntimeSnapshot(): Promise<void>;
  // Show a view as it is, without what a tab click resets.
  showView(view: View): void;
  // Open the wizard, at a service when given its slug.
  openWizard(input?: string | Event): void;
}

let hooks: AppHooks | null = null;

export function setAppHooks(next: AppHooks) {
  hooks = next;
}

function current(): AppHooks {
  if (!hooks) throw Error("setAppHooks was not called");
  return hooks;
}

export function render() {
  current().render();
}

export function loadAppState(scope: "all" | "runtime" = "all") {
  return current().loadAppState(scope);
}

export function loadSummary() {
  return current().loadSummary();
}

export function publishState(next: AppState) {
  current().publishState(next);
}

export function navigate(view: View) {
  current().navigate(view);
}

export function refreshRuntimeSnapshot() {
  return current().refreshRuntimeSnapshot();
}

export function openWizard(input?: string | Event) {
  current().openWizard(input);
}

export function showView(view: View) {
  current().showView(view);
}
