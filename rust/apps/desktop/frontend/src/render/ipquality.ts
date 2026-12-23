// IP checks: how good an egress address is for earning, as the local engine
// (internal/ipquality) scored it from lists this computer downloaded in bulk.
//
// Pure: takes the score the backend sent, returns HTML, touches no global.
//
// Rules this file keeps:
//   - nothing is drawn while IP checks are off, or for an address that is not a
//     public exit (a private, CGNAT or tailnet address is a detection failure);
//   - the word follows the strongest finding: a Tor exit reads "Tor exit" whatever
//     its network type, then a VPN, then the type;
//   - the badge's title lists the reasons and says the score came from the local
//     lists only, so no one reads it as an online lookup.

import type { IPChecksView, IPScore } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, raw, t } from "./i18n.js";

/** True when there is something to draw: checks on and a public address. */
export function drawsScore(s?: IPScore | null): s is IPScore {
  return !!s && s.mode !== "off" && s.state !== "off" && s.state !== "not_public";
}

/** One reason code in the user's words, "" for a code this build does not know. */
export function reasonText(code: string): string {
  switch (code) {
    case "tor_exit": return t("ipq.reason.torExit");
    case "vpn": return t("ipq.reason.vpn");
    case "hosting_list": return t("ipq.reason.hostingList");
    case "worker_says_hosting": return t("ipq.reason.saysHosting");
    case "worker_says_residential": return t("ipq.reason.saysResidential");
    case "hosting_guess": return t("ipq.reason.hostingGuess");
    case "residential_asn": return t("ipq.reason.residentialAsn");
    case "drop_listed": return t("ipq.reason.dropListed");
    case "ipsum_listed": return t("ipq.reason.ipsumListed");
    case "no_data": return t("ipq.reason.noData");
    default: return "";
  }
}

/** The badge's word: Tor wins, then VPN, then the network type; "" for none. */
export function lineWord(s: IPScore): string {
  if (s.flags?.tor) return t("ipq.word.tor");
  if (s.flags?.vpn) return t("ipq.word.vpn");
  if (s.ipType === "hosting") return t("ipq.word.hosting");
  if (s.ipType === "residential") return t("ipq.word.residential");
  return "";
}

type Verdict = "good" | "fair" | "poor" | "unknown";

function verdictOf(s: IPScore): Verdict {
  return s.verdict === "good" || s.verdict === "fair" || s.verdict === "poor" ? s.verdict : "unknown";
}

function verdictWord(v: Verdict): string {
  switch (v) {
    case "good": return t("ipq.verdict.good");
    case "fair": return t("ipq.verdict.fair");
    case "poor": return t("ipq.verdict.poor");
    default: return t("ipq.verdict.unknown");
  }
}

const TONE: Record<Verdict, string> = { good: "tone-ok", fair: "", poor: "tone-warn", unknown: "tone-muted" };

/** The hover text: the reasons, where the score came from, and the network row. */
export function badgeTitle(s: IPScore): string {
  const reasons = (s.reasons || []).map(reasonText).filter(Boolean).join("; ");
  const asn = s.asn ? `\nAS${s.asn.number} ${s.asn.name}${s.asn.country ? ` (${s.asn.country})` : ""}` : "";
  return t("ipq.title", { reasons }) + asn;
}

/**
 * The badge for one address: its word, its verdict and its number, with the
 * reasons in the title. "" while IP checks are off or for a non-public address.
 */
export function ipBadge(s?: IPScore | null): string {
  if (!drawsScore(s)) return "";
  const verdict = verdictOf(s);
  let text = verdictWord(verdict);
  if (verdict !== "unknown") {
    const rated = typeof s.score === "number" ? `${text} ${s.score}` : text;
    text = [lineWord(s), rated].filter(Boolean).join(" · ");
  }
  return `<span class="badge ipq ipq-${verdict}${TONE[verdict] ? ` ${TONE[verdict]}` : ""}" data-ipq="${verdict}" title="${escapeHtml(badgeTitle(s))}">${escapeHtml(text)}</span>`;
}

/**
 * "This computer's line" on the Fleet page: this computer's public address and
 * its badge. Nothing when the address is not known yet, checks are off, the
 * address is not public, or the lists have nothing on it.
 */
export function renderThisLine(s?: IPScore | null): string {
  if (!drawsScore(s) || !s.ip || verdictOf(s) === "unknown") return "";
  return `<p class="muted compact-copy ipq-line" data-this-line>${ht("ipq.thisLine", { ip: raw(`<span class="mono">${escapeHtml(s.ip)}</span>`) })} ${ipBadge(s)}</p>`;
}

/** This computer's card holds the line in a holder that is there even while the
 * line is empty, so each Fleet poll can draw it in or refresh it (fleet.ts). */
export function thisLineHolder(s?: IPScore | null): string {
  return `<div data-this-line-holder>${renderThisLine(s)}</div>`;
}

/** Settings > IP checks: the two-way choice, one help line each, and the lists on disk. */
export function renderIPChecksCard(view: IPChecksView): string {
  const mode = view.mode === "off" ? "off" : "local";
  const lists = view.lists || [];
  const present = lists.filter((l) => l.present).length + (view.networks?.present ? 1 : 0);
  const option = (value: "local" | "off", label: string, help: string) => `
      <label class="ipq-option">
        <input type="radio" name="ip-checks" data-ip-checks value="${value}"${mode === value ? " checked" : ""} />
        <span><strong>${label}</strong><small class="muted">${help}</small></span>
      </label>`;
  return `
    <section class="card" data-ip-checks-card>
      <div class="card-header">
        <span class="card-title">${ht("ipq.settings.title")}</span>
      </div>
      <div class="ipq-options">
        ${option("local", ht("ipq.settings.local"), ht("ipq.settings.localHelp"))}
        ${option("off", ht("ipq.settings.off"), ht("ipq.settings.offHelp"))}
      </div>
      <p class="muted compact-copy" data-ip-checks-status>${ht("ipq.settings.status", { present: String(present), total: String(lists.length + 1) })}</p>
    </section>`;
}

/** The IP checks card a Settings draw shows. A draw reads the settings, waits on
 * other reads, then draws; a mode saved in that wait is newer than what it read.
 * began() is taken when the draw starts, saved() when a save of the mode ends,
 * and toDraw() gives the saved view when one ended since that draw began. */
export function ipChecksSaves() {
  let revision = 0;
  let latest: IPChecksView | null = null;
  return {
    began(): number {
      return revision;
    },
    saved(view: IPChecksView) {
      revision++;
      latest = view;
    },
    toDraw(began: number, read: IPChecksView | null | undefined): IPChecksView | null | undefined {
      return began !== revision && latest ? latest : read;
    },
  };
}
