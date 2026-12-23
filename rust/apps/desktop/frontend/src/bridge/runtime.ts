// Events from Rust. A listener gets the payload, not Tauri's envelope around it.

const starting: Promise<unknown>[] = [];

export function EventsOn(event: string, listener: (payload: any) => void): void {
  const tauri = window.__TAURI_INTERNALS__;
  const handler = tauri.transformCallback((message: { payload: unknown }) => listener(message.payload));
  starting.push(tauri.invoke("plugin:event|listen", { event, target: { kind: "Any" }, handler }));
}

/**
 * Resolves when every listener of EventsOn is in place. Tauri starts listening a moment
 * after the call, so main.ts waits for this before the first read: an event sent in
 * between would be lost. It fails when Tauri refuses a listener.
 */
export async function listening(): Promise<void> {
  await Promise.all(starting);
}
