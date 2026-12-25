// Whether a service can run on this computer: a short mark in its Catalog row, and the
// whole reason on its setup card. "Not known" has its own words and is never left out,
// because a row without a mark says that nothing stands in the way.
//
// Pure: takes a catalog entry, returns HTML.

import type { Service } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { t } from "./i18n.js";

type Entry = Pick<Service, "name" | "manualOnly" | "requirements" | "thisComputer">;

/** A processor family as a person reads it. */
function processor(family: string): string {
  switch (family) {
    case "amd64":
      return "x86-64";
    case "arm64":
      return t("go.preflight.arch.arm64");
    case "arm":
      return t("go.preflight.arch.arm");
    default:
      return family || t("go.preflight.arch.unknown");
  }
}

const SYSTEMS: Record<string, string> = { windows: "Windows", macos: "macOS", linux: "Linux", android: "Android", ios: "iOS" };

function reasons({ name, manualOnly, requirements, thisComputer: here }: Entry): { mark: string; why: string; tone: string }[] {
  const out = [];
  if (here?.build === "no" && manualOnly) {
    const systems = here.builds.map((system) => SYSTEMS[system] ?? system).join(", ");
    out.push({ mark: t("catalog.here.otherSystem"), why: t("catalog.here.otherSystemWhy", { name, systems }), tone: "warn" });
  } else if (here?.build === "no") {
    const builds = here.builds.map(processor).join(", ");
    out.push({ mark: t("catalog.here.noBuild"), why: t("go.preflight.arch.noBuild", { family: processor(here.arch), arch: here.arch, name, builds }), tone: "warn" });
  } else if (here?.build !== "yes") {
    out.push({ mark: t("catalog.here.unknown"), why: t("catalog.here.unknownWhy", { name }), tone: "badge-external" });
  }
  // Without an image nothing runs in a container, so only the mark is true there.
  if (requirements?.gpu) out.push({ mark: t("catalog.here.gpu"), why: manualOnly ? "" : t("go.preflight.gpu"), tone: "badge-external" });
  return out;
}

/** The marks for a Catalog row, or "" when nothing stands in the way. */
export function thisComputerMarks(service: Entry): string {
  return reasons(service).map(({ mark, why, tone }) => `<span class="badge ${tone}" data-here${why ? ` title="${escapeHtml(why)}"` : ""}>${escapeHtml(mark)}</span>`).join(" ");
}

/** The reasons in full, for the setup card. */
export function thisComputerTips(service: Entry): string {
  return reasons(service).map(({ mark, why }) => `<p class="tip" data-here>${escapeHtml(why || mark)}</p>`).join("");
}
