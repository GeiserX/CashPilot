// The Copy buttons' feedback: "Copied" after a successful copy, then back to
// "Copy", so the button does not keep claiming a copy until the next redraw.
//
// Pure: takes the button and the timer, touches no global. main.ts passes the
// real button; the check passes a plain object and a fake timer.

import { t } from "./i18n.js"; // .js so the emitted ESM resolves in Node
import { clickedWith } from "./open_links.js";

/**
 * Copy the value of every [data-copy-text] button clicked inside root, with one
 * click listener on root, once per root (main.ts wires the document at start). A
 * button a partial redraw draws needs no wiring of its own (open_links.ts). Used
 * by the referral code a user types by hand (details.ts referralNote).
 */
const wiredCopy = new WeakSet<object>();

export function wireCopyText(
  root: Pick<EventTarget, "addEventListener">,
  write: (text: string) => Promise<void>,
  failed: (error: unknown) => void,
): void {
  if (wiredCopy.has(root)) return;
  wiredCopy.add(root);
  root.addEventListener("click", async (event) => {
    const button = clickedWith(event, "[data-copy-text]");
    if (!button) return;
    try {
      await write(button.dataset.copyText || "");
      flashCopied(button);
    } catch (error) {
      failed(error);
    }
  });
}

/** How long a Copy button says "Copied". */
export const COPIED_MS = 2000;

/** The last copy of each button: only its own timer takes the word back. */
const lastCopy = new WeakMap<object, object>();

export function flashCopied(
  button: { textContent: string | null },
  schedule: (reset: () => void, ms: number) => unknown = (reset, ms) => setTimeout(reset, ms),
): void {
  const copied = t("copy.copied");
  const copy = {};
  lastCopy.set(button, copy);
  button.textContent = copied;
  schedule(() => {
    if (lastCopy.get(button) === copy && button.textContent === copied) button.textContent = t("copy.copy");
  }, COPIED_MS);
}
