// The note that a newer CashPilotClub Desktop release is out (app_release_check.go).
// A strip under the top bar, never a modal: "what's new" opens the release page in
// the browser and × closes it until the next release. Nothing is installed.
import { escapeHtml } from "./format.js";
import { ht } from "./i18n.js";
import type { ReleaseNotice } from "../wails";

export function renderReleaseNotice(notice: ReleaseNotice | null | undefined): string {
  if (!notice?.version || !notice.url) return "";
  return `
    <div class="release-notice" role="status">
      <span>${ht("release.notice.text", {version: notice.version})}</span>
      <button type="button" class="footer-link" data-url="${escapeHtml(notice.url)}">${ht("release.notice.whatsNew")}</button>
      <button type="button" class="release-notice-close" data-release-dismiss="${escapeHtml(notice.version)}" aria-label="${ht("release.notice.dismiss")}" title="${ht("release.notice.dismiss")}">×</button>
    </div>
  `;
}

// What a redraw of only the top bar does with the note, given the one on the page
// (its version and link, or null) and the one in the state. "keep" leaves the
// element and its wiring alone; "remove" takes it out; "replace" puts html in its
// place, or under the top bar when none is shown.
export type ReleaseNoticeChange = {action: "keep"} | {action: "remove"} | {action: "replace", html: string};

export function releaseNoticeChange(shown: ReleaseNotice | null, notice: ReleaseNotice | null | undefined): ReleaseNoticeChange {
  const html = renderReleaseNotice(notice).trim();
  if (!html) return shown ? {action: "remove"} : {action: "keep"};
  if (shown && notice && shown.version === notice.version && shown.url === notice.url) return {action: "keep"};
  return {action: "replace", html};
}
