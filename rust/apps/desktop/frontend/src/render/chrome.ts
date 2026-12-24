// The first-run page frame. The window's own title bar and its buttons are the OS's.
//
// Pure: returns HTML.

/** A first-run screen: the brand bar, then one panel. */
export function gatePage(bar: string, panel: string, opts: { wide?: boolean } = {}): string {
  return `
    <div class="gate">
      ${bar}
      <main class="gate-main">
        <section class="gate-panel${opts.wide ? " gate-panel-wide" : ""}">
          ${panel}
        </section>
      </main>
    </div>
  `;
}
