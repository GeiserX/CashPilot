// Events from Rust. A listener gets the payload, not Tauri's envelope around it.

interface Listener {
  start(): Promise<unknown>;
  /** Null after Tauri refused it: listening() asks again. */
  started: Promise<unknown> | null;
  /** Whether Tauri answered the last call. */
  answered: boolean;
}
const listeners: Listener[] = [];

export function EventsOn(event: string, listener: (payload: any) => void): void {
  const tauri = window.__TAURI_INTERNALS__;
  const handler = tauri.transformCallback((message: { payload: unknown }) => listener(message.payload));
  const start = () => tauri.invoke("plugin:event|listen", { event, target: { kind: "Any" }, handler });
  const entry: Listener = {
    answered: false,
    started: null,
    start: () => {
      entry.answered = false;
      return start().finally(() => { entry.answered = true; });
    },
  };
  entry.started = entry.start();
  listeners.push(entry);
}

/** Whether Tauri has not answered for a listener. Asking twice could give two of it. */
export function listenersHang(): boolean {
  return listeners.some((entry) => !entry.answered);
}

/**
 * Resolves when every listener of EventsOn is in place. Tauri starts listening a moment
 * after the call, so main.ts waits for this before the first read: an event sent in
 * between would be lost. It fails when Tauri refuses a listener. The next call then asks
 * for the refused ones again and leaves the others as they are, so none is there twice.
 */
export async function listening(): Promise<void> {
  const results = await Promise.allSettled(listeners.map((entry) => (entry.started ??= entry.start())));
  results.forEach((result, i) => {
    if (result.status === "rejected") listeners[i].started = null;
  });
  const refused = results.find((result) => result.status === "rejected");
  if (refused) throw refused.reason;
}
