// External links. Every button with data-url opens its URL in the system browser.
//
// One click listener on the document opens them all (main.ts wires it once at
// start). A button needs no wiring of its own, so a button a partial redraw puts
// on the page (a card's provider links after a save, a slot redrawn every few
// seconds) opens its link like one drawn by a full render. Before, each draw wired
// its own buttons: a redraw that forgot left dead buttons, and a page that wired
// twice opened the browser twice.

const wired = new WeakSet<object>();

type ClickRoot = Pick<EventTarget, "addEventListener">;

/** The closest element with attribute selector at or above the click's target. */
export function clickedWith(event: Pick<Event, "target">, selector: string): HTMLElement | null {
  const target = event.target as (Partial<Pick<Element, "closest">> | null);
  return (target && typeof target.closest === "function" ? target.closest<HTMLElement>(selector) : null);
}

/** Open the data-url of every [data-url] button clicked inside root, once per root. */
export function wireOpenLinks(root: ClickRoot, open: (url: string) => void): void {
  if (wired.has(root)) return;
  wired.add(root);
  root.addEventListener("click", (event) => {
    const url = clickedWith(event, "[data-url]")?.dataset.url;
    if (url) open(url);
  });
}
