// The "Third-party image" badge, and the tick a deploy needs before it hands such
// an image a secret.
//
// A catalog entry sets docker.official: false when a third party, not the provider
// or CashPilot, maintains the image (speedshare, onocoy). The web app marks it the
// same way and asks the same tick (app/static/js/app.js isThirdPartyImage,
// requiresThirdPartySecretAck): the image runs with the password or token the user
// types, so the user says yes to that first.
//
// Pure: takes catalog data, returns HTML or a yes/no. main.ts reads the tick.

import type { Service } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht } from "./i18n.js";

type Entry = Pick<Service, "slug" | "docker">;

/** Whether the service runs an image a third party maintains. */
export function isThirdPartyImage(service: Entry | undefined): boolean {
  return Boolean(service?.docker?.image && service.docker.official === false);
}

/** Whether deploying the service passes a secret or a password to a third-party image. */
export function requiresThirdPartySecretAck(service: Entry | undefined): boolean {
  if (!isThirdPartyImage(service)) return false;
  return (service?.docker?.env || []).some((item) =>
    Boolean(item && (item.secret === true || String(item.key || "").toLowerCase().includes("password"))));
}

/** The badge beside the service's name, or "". */
export function thirdPartyBadge(service: Entry | undefined): string {
  if (!isThirdPartyImage(service)) return "";
  return `<span class="badge warn badge-third-party" title="${ht("thirdParty.imageTitle")}">${ht("thirdParty.image")}</span>`;
}

/** The tick on the setup card, or "" when the deploy needs none. */
export function thirdPartyAckSection(service: Entry): string {
  if (!requiresThirdPartySecretAck(service)) return "";
  return `
    <label class="compact-copy third-party-ack">
      <input type="checkbox" data-third-party-ack="${escapeHtml(service.slug)}" />
      <span>${ht("thirdParty.secretAck")}</span>
    </label>`;
}

/**
 * Whether the deploy may go ahead as far as the tick is concerned: true when the
 * service needs no tick, or when it is ticked.
 */
export function thirdPartyAckGiven(service: Entry | undefined, ticked: boolean): boolean {
  return !requiresThirdPartySecretAck(service) || ticked;
}
