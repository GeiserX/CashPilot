// A provider's grade, as the web catalog shows it (app.js gradeBadge and
// ratingBlock in GeiserX/CashPilot#572).
//
// The grade is computed in Go (internal/catalog/rating.go) from the published
// criteria in services/_ratings.yml; nothing here decides a letter. A is the top
// grade, and a provider without valid evidence says "not rated", never a neutral grade.
//
// Every con and pro shows the date it was checked. Source links use data-url
// when a source is available.
//
// Pure: takes catalog data, returns HTML.

import { citationLink } from "./citation.js";
import type { RatingItem, RatingResult, Service } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, t } from "./i18n.js";

/** The published method, on the web docs. */
export const RATINGS_URL = "https://geiserx.github.io/CashPilot/ratings/";

const GRADES = new Set(["A", "B", "C", "D", "F"]);

/**
 * The score, in the one form every screen prints it: "13 of 20 points". Never Go's
 * English summary ("C, 13 of 20"), which repeats the badge's letter and is not
 * translated. "" when no maximum came with it.
 */
export function scoreText(r: Pick<RatingResult, "score" | "max">): string {
  return r.max ? t("rating.score", { score: r.score, max: r.max }) : "";
}

/**
 * The one line that says what a grade is, for a list of grades. "" when no service
 * in it is rated, as there is no grade to explain.
 */
export function gradeLegend(services: Pick<Service, "ratingResult">[]): string {
  const max = services.map((service) => service.ratingResult).find((r) => r?.rated && GRADES.has(r.grade) && r.max)?.max;
  return max ? `<p class="muted compact-copy grade-legend">${ht("rating.legend", { max })}</p>` : "";
}

/** The letter as a badge; its tooltip is the thin-evidence note and the worst con. */
export function gradeBadge(r: RatingResult | null | undefined): string {
  if (!r || !r.rated || !GRADES.has(r.grade)) return `<span class="muted">${ht("rating.notRated")}</span>`;
  const top = [
    r.thinEvidence ? t("rating.thinEvidence", { n: r.unknownCount }) : "",
    r.topCons?.[0]?.text || "",
  ].filter(Boolean).join(" ");
  return `<span class="grade-badge grade-${r.grade.toLowerCase()}" title="${escapeHtml(top)}">${escapeHtml(r.grade)}</span>`;
}

function cited(item: RatingItem): string {
  const source = item.source?.startsWith("https://")
    ? `${citationLink(item.source, ht("rating.source"), "source")}, `
    : "";
  return `<li>${escapeHtml(item.text)} <span class="rating-src">${source}${ht("rating.checked", { day: item.checkedOn })}</span></li>`;
}

/** The rating block of a service card. Empty for a service the user added. */
export function ratingBlock(service: Service): string {
  if (service.custom) return "";
  const r = service.ratingResult;
  const how = `<button class="text-link" data-url="${escapeHtml(RATINGS_URL + "#" + encodeURIComponent(service.slug || ""))}">${ht("rating.how")}</button>`;
  if (!r || !r.rated || !GRADES.has(r.grade)) {
    return `
      <div class="detail-block rating-block">
        <strong class="detail-title">${ht("rating.title")}</strong>
        <p class="muted">${ht("rating.notRatedYet")} ${how}</p>
      </div>`;
  }
  const caps = (r.caps || []).map((c) => `<li>${escapeHtml(c.reason)}</li>`).join("");
  const cons = (r.topCons || []).map(cited).join("");
  const pros = (r.pros || []).map(cited).join("");
  return `
    <div class="detail-block rating-block">
      <strong class="detail-title">${ht("rating.title")}</strong>
      <div class="rating-head">${gradeBadge(r)} <span class="rating-score">${escapeHtml([scoreText(r), r.thinEvidence ? t("rating.thinEvidence", { n: r.unknownCount }) : ""].filter(Boolean).join(" · "))}</span> ${how}</div>
      ${caps ? `<ul class="rating-caps">${caps}</ul>` : ""}
      ${cons ? `<div class="rating-label">${ht("rating.topCons")}</div><ul class="rating-list">${cons}</ul>` : ""}
      ${pros ? `<details class="rating-pros"><summary>${ht("rating.pros", { n: (r.pros || []).length })}</summary><ul class="rating-list">${pros}</ul></details>` : ""}
    </div>`;
}
