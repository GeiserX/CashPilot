// Where the keyboard and a screen reader stand after a page was replaced.

/**
 * Puts the focus on the heading of a page that replaced the old one. The control that had
 * the focus went away with the old page, and a screen reader would start at the top again.
 * A focus that is still somewhere stays there.
 */
export function focusHeading(scope: ParentNode): void {
  const heading = scope.querySelector<HTMLElement>("h1");
  if (!heading || (document.activeElement ?? document.body) !== document.body) return;
  heading.tabIndex = -1;
  heading.focus({ preventScroll: true });
}
