// Settings > Environment Variables: one row per setting the backend reports.
//
// Pure: takes the setting the backend sent, returns HTML, touches no global.

import type { EnvSetting } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, raw } from "./i18n.js";

/**
 * Rust keeps these two keys when their box comes empty, so Remove sends another name.
 * The pairing key has none: an empty one removes the key. A computer that has joined the
 * same server already goes on reporting to it.
 */
const CLEAR_NAMES: Record<string, string> = {
  earnfmSupabaseAnonKey: "clearEarnfmSupabaseAnonKey",
  repocketFirebaseKey: "clearRepocketFirebaseKey",
};

/** One setting row. extra is HTML drawn under the help, such as the fence's state now. */
export function renderEnvSetting(item: EnvSetting, extra = "") {
  return `
    <label class="setting-row">
      <span>
        <strong>${escapeHtml(item.label)}</strong>
        <small>${escapeHtml(item.key)} · ${escapeHtml(item.source)}</small>
      </span>
      ${item.secret ? secretInput(item) : `<input data-setting="${escapeHtml(item.key)}" value="${escapeHtml(item.value)}" data-initial="${escapeHtml(item.value)}" ${item.readOnly ? "readonly" : ""} />`}
      <small>${escapeHtml(item.help)}</small>${extra}
    </label>
  `;
}

// The stored value of a Secret setting never comes to the window. The box starts
// empty and its placeholder says whether a value is saved. Show reveals only what
// the user types; Rust copies a read-only secret (screens/settings.ts).
function secretInput(item: EnvSetting): string {
  const saved = item.saved === true;
  // No answer is not "no key": the user would type a new one over the saved one.
  const missing = item.saved === undefined ? ht("settings.secret.unreadable") : ht("settings.secret.notSet");
  const common = `type="password" autocomplete="new-password" spellcheck="false" aria-label="${escapeHtml(item.label)}"`;
  if (item.readOnly) {
    return `<span class="secret-field">
        <input ${common} readonly placeholder="${saved ? ht("settings.secret.savedCopy") : missing}" />
        ${saved ? `<button type="button" class="secondary compact-btn" data-secret-copy="${escapeHtml(item.key)}">${ht("settings.secret.copy")}</button>` : ""}
      </span>`;
  }
  const placeholder = saved ? ht("settings.secret.savedKeep") : missing;
  return `<span class="secret-field">
        <input data-setting="${escapeHtml(item.key)}" data-secret ${common} placeholder="${placeholder}" />
        <button type="button" class="secondary compact-btn" data-secret-toggle aria-pressed="false">${ht("settings.secret.show")}</button>
        ${saved ? `<button type="button" class="secondary compact-btn" data-secret-clear aria-pressed="false">${ht("settings.secret.remove")}</button>` : ""}
      </span>`;
}

/**
 * One input of the settings form, as saveSettingsFromForm reads it. `initial` is
 * the value a plain field was drawn with; secrets have none.
 */
export interface SettingField { name: string; value: string; readOnly: boolean; secret: boolean; clear: boolean; initial?: string }

/** The parts of a settings input that settingField reads. An HTMLInputElement has them all. */
export interface SettingInput {
  value: string;
  readOnly: boolean;
  dataset: { setting?: string; clear?: string; initial?: string };
  hasAttribute(name: string): boolean;
}

/**
 * Reads one drawn input of the settings form as Save sees it. `initial` comes
 * from the data-initial renderEnvSetting draws a plain field with, so a field
 * the user did not touch is left out of the save.
 */
export function settingField(input: SettingInput): SettingField {
  return {
    name: input.dataset.setting || "",
    value: input.value,
    readOnly: input.readOnly,
    secret: input.hasAttribute("data-secret"),
    clear: input.dataset.clear === "true",
    initial: input.dataset.initial,
  };
}

/**
 * What Save sends to SaveSettings. A secret box left blank is left out, so the
 * backend keeps the saved value; only Remove sends it empty, or sends the name
 * that clears it (CLEAR_NAMES).
 * A plain field still holding the value it was drawn with is left out too: the
 * backend keeps every key Save does not send. So a form drawn before a join or
 * a leave in the "How this computer runs" card cannot put the old server address
 * or hub setting back.
 */
export function settingsSaveValues(fields: SettingField[]): Record<string, string> {
  const values: Record<string, string> = {};
  for (const f of fields) {
    if (f.readOnly) continue;
    if (f.secret && f.value === "") {
      if (f.clear) values[CLEAR_NAMES[f.name] ?? f.name] = CLEAR_NAMES[f.name] ? "true" : "";
      continue;
    }
    if (!f.secret && f.initial !== undefined && f.value === f.initial) continue;
    values[f.name] = f.value;
  }
  return values;
}

/** The two places people who like the app can support it. Opened in the system browser. */
export const SUPPORT_LINKS = {
  sponsors: "https://github.com/sponsors/GeiserX",
  coffee: "https://www.buymeacoffee.com/geiser",
} as const;

/** One plain line at the foot of Settings: where to support the project. No card, no badge. */
export function renderSupportLine() {
  const link = (url: string, label: string) => `<button class="footer-link" data-url="${escapeHtml(url)}">${escapeHtml(label)}</button>`;
  return `<p class="muted compact-copy settings-support">${ht("main.settings.support", {
    sponsors: raw(link(SUPPORT_LINKS.sponsors, "GitHub Sponsors")),
    coffee: raw(link(SUPPORT_LINKS.coffee, "Buy Me a Coffee")),
  })}</p>`;
}

/** `value` as Rust stores it and shows it again (`apply_settings` in settings.rs). */
function asStored(name: string, value: string): string {
  const text = value.trim();
  const lower = text.toLowerCase();
  switch (name) {
    case "displayCurrency": return text.toUpperCase();
    case "isolation": return lower || "auto";
    case "earnerSecrets": return lower || "file";
    case "fleetServerEnabled": return String(lower === "true");
    case "driftWarnings":
    case "updateCheck":
    case "proxiedOnly": return String(!["off", "false", "0", "no"].includes(lower));
    case "collectIntervalMinutes":
    case "fleetPort":
    case "pidsLimit": return /^\+?\d+$/.test(text) ? String(Number(text)) : text;
    default: return text;
  }
}

/** Whether `environment`, read after a Save without an answer, holds what the Save sent under `name`. */
export function holdsSetting(environment: EnvSetting[], name: string, value: string): boolean {
  return environment.some((item) => {
    if (!item.secret) return item.key === name && item.value === asStored(name, value);
    // Only a removed key can be told. No answer about a key is not "no key".
    const removed = CLEAR_NAMES[item.key] ? name === CLEAR_NAMES[item.key] : item.key === name && !value;
    return removed && item.saved === false;
  });
}
