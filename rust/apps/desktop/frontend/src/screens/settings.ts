// The Settings page: language, how this computer runs, the runtime, variables,
// collectors, image updates, restore and the background helper.
import { BackgroundHelperStatus, ChooseRestoreFile, CopySecret, DiscardPartialRestore, GetImageUpdates, GetModeState, GetSettingsState, InstallBackgroundHelper, RemoveBackgroundHelper, RestoreStateBackup, RetryServerCommandsFirewallRemoval, RunImageUpdates, SaveImageUpdates, SaveSettings, SwitchToLead, UnfinishedRestores } from "../bridge/app";
import { ask } from "../app/ask";
import { wireSessionConsent } from "../app/consent";
import { loadAppState, openWizard, refreshRuntimeSnapshot, render } from "../app/hooks";
import { wireJoinForm } from "../app/join";
import { chooseLanguage, languageState } from "../app/language";
import { refreshState } from "../app/refresh";
import { maybeResetScroll, pageFoot, pageHead, renderNotReady, root, topbar, wireShellNav } from "../app/shell";
import { activeView, Reads, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { flashCopied } from "../render/copy";
import { renderFenceStatusLine } from "../render/fence_status";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import { draftOf, drawsOver, ImageUpdateEdits, renderImageUpdatesCard } from "../render/imageupdates";
import { ipChecksSaves, renderIPChecksCard } from "../render/ipquality";
import { renderLanguageCard } from "../render/language";
import { type ModeCardView, renderModeCard } from "../render/mode";
import { renderRestoreCard, renderRestorePreview, restoreResultText } from "../render/restore";
import { renderRuntimeSettings, runtimeProviderNote } from "../render/runtime_state";
import { runSave, saveNoteSlot } from "../render/savenote";
import { renderSessionConsentCard } from "../render/session";
import { renderEnvSetting, renderSupportLine, settingField, type SettingField, settingsSaveValues, unsavedDrafts } from "../render/settings";
import type { AppState, BackgroundStatus, LeaveResult, ModeState, SecretName, SettingsState, UnfinishedRestore } from "../wails";

// The Settings card "How this computer runs": its screen, its state, and what the
// last switch to Run everything here said to do on the server.
let modeCardView: ModeCardView = "summary";

let modeState: ModeState | null = null;

let modeLeft: LeaveResult | null = null;

// Moves on with every Settings draw, so an answer that arrives after the user left
// Settings, or after a newer draw began, is dropped instead of drawn over the page.
const settingsReads = new Reads();
// A mode saved while a Settings draw waits on its reads wins over what it read.
const ipChecksSaved = ipChecksSaves();

function drawnSettingFields() {
  return Array.from(document.querySelectorAll<HTMLInputElement>("[data-setting]")).map(settingField);
}

function restoreSettingDrafts(before: SettingField[]) {
  const keep = unsavedDrafts(before, drawnSettingFields());
  for (const input of document.querySelectorAll<HTMLInputElement>("[data-setting]")) {
    const value = keep.get(input.dataset.setting || "");
    if (value !== undefined) input.value = value;
  }
}

export async function renderSettings(current: AppState) {
  const newest = settingsReads.begin();
  const counts = () => newest() && activeView === "settings";
  const ipChecksBegan = ipChecksSaved.began();
  let settings: SettingsState;
  try {
    settings = await GetSettingsState();
  } catch (error) {
    if (!counts() || renderNotReady("settings", t("main.settings.title"), error)) return;
    showErrorToast({scope: "settings", error: String(error)});
    return;
  }
  // Background-helper state is derived live from the OS (not a stored preference):
  // installed = a login agent is registered, running = the service manager reports it
  // alive. Reject only if the app isn't ready yet, in which case the toggle is disabled.
  let background: BackgroundStatus | null = null;
  let backgroundError = "";
  try {
    background = await BackgroundHelperStatus();
  } catch (error) {
    backgroundError = String(error);
  }
  // A restore that did not finish holds its service; the card lists it. An error
  // reading the list is shown, never read as "none".
  let unfinished: UnfinishedRestore[] = [];
  try {
    unfinished = (await UnfinishedRestores()) || [];
  } catch (error) {
    if (counts()) showErrorToast({scope: "restore", error: String(error)});
  }
  let mode: ModeState | null = null;
  try {
    mode = await GetModeState();
  } catch (error) {
    if (counts()) showErrorToast({scope: "mode", error: String(error)});
  }
  // Kept local until here: a newer draw's mode must not be replaced by an older one.
  if (!counts()) return;
  modeState = mode;
  await refreshRuntimeSnapshot();
  if (!counts()) return;
  current = state ?? current;
  const { runtime } = current;
  // A redraw on this page (a language change, the background-helper toggle)
  // keeps what the user typed and did not save yet.
  const drafts = drawnSettingFields();
  const imageDraft = imageUpdateDraft();
  const ipChecks = ipChecksSaved.toDraw(ipChecksBegan, settings.ipChecks);
  // The consents are read from the live state, not from `current`: a Withdraw
  // during the awaits above already changed them, and drawing the older map would
  // bring the withdrawn row back.
  root.innerHTML = `
    <div class="app-layout">
      <div class="main-content">
        ${topbar("settings", current)}
        <main class="page-content">
          ${pageHead(t("main.settings.title"))}
          ${languageState ? renderLanguageCard(languageState) : ""}
          <div id="mode-card-slot">${modeState ? renderModeCard(modeState, modeCardView, modeLeft) : ""}</div>
          <div id="runtime-settings-slot">${renderRuntimeSettings(runtime)}</div>
          <section class="card">
            <div class="card-header">
              <div>
                <span class="card-title">${ht("main.settings.env.title")}</span>
                <p class="muted compact-copy">${ht("main.settings.env.help")}</p>
              </div>
              <div class="save-row">${saveNoteSlot("save-settings-note")}<button class="primary compact-btn" id="save-settings">${ht("main.settings.env.save")}</button></div>
            </div>
            <div class="settings-list">
              ${settings.environment.map((item) => renderEnvSetting(item, item.key === "CASHPILOT_ISOLATION" ? renderFenceStatusLine(current.isolation, runtime, "small") : item.key === "CASHPILOT_RUNTIME_PROVIDER" ? runtimeProviderNote(runtime) : "")).join("")}
            </div>
          </section>

          <section class="card">
            <div class="card-header">
              <div>
                <span class="card-title">${ht("main.settings.collection.title")}</span>
                <p class="muted compact-copy">${ht("main.settings.collection.help")}</p>
              </div>
            </div>
            <div class="collector-grid">
              ${settings.collectors.map(renderCollectorSetting).join("")}
            </div>
          </section>

          <div id="image-updates-slot"></div>

          <div id="ip-checks-slot">${ipChecks ? renderIPChecksCard(ipChecks) : ""}</div>

          <section class="card">
            <div class="card-header">
              <div>
                <span class="card-title">${ht("main.import.title")}</span>
                <p class="muted compact-copy">${ht("main.settings.import.help")}</p>
              </div>
              <button class="compact-btn" data-view="import">${ht("main.settings.import.open")}</button>
            </div>
          </section>

          ${renderSessionConsentCard((state ?? current).config?.sessionConsent, current.services)}

          ${renderRestoreCard(unfinished)}

          ${renderBackgroundCard(background, backgroundError)}

          ${renderSupportLine()}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  restoreSettingDrafts(drafts);
  void loadImageUpdates(imageDraft);
  wireShellNav();
  maybeResetScroll();
  document.querySelector("#save-settings")?.addEventListener("click", () => void saveSettingsFromForm());
  document.querySelector<HTMLSelectElement>("#language-select")?.addEventListener("change", (event) => void chooseLanguage((event.target as HTMLSelectElement).value));
  wireSecretSettings();
  wireIPChecks();
  document.querySelector<HTMLInputElement>("#bg-helper-toggle")?.addEventListener("change", (event) => void toggleBackgroundHelper(event));
  wireRestore();
  wireModeCard();
  wireSessionConsent(document);
  document.querySelectorAll<HTMLButtonElement>("[data-service]").forEach((button) => {
    button.addEventListener("click", () => openWizard(button.dataset.service));
  });
}

// Settings > App image updates (render/imageupdates.ts). A reload draws the card
// again only when every choice the owner changed is saved; a redraw of the whole
// page carries the unsaved ones over (imageUpdateDraft).
const imageUpdateEdits = new ImageUpdateEdits();

function imageUpdateDraft(): Record<string, string> | null {
  if (imageUpdateEdits.canRedraw()) return null;
  const selects = document.querySelectorAll<HTMLSelectElement>("#image-updates-slot select");
  return draftOf([...selects].map((el): [string, string] => [el.id || `app:${el.dataset.imageUpdatesApp}`, el.value]));
}

export async function loadImageUpdates(draft: Record<string, string> | null = null) {
  imageUpdateEdits.holdDraft(draft);
  const load = imageUpdateEdits.beginLoad();
  let html: string;
  let failed = false;
  try {
    html = renderImageUpdatesCard(await GetImageUpdates());
  } catch (error) {
    html = renderImageUpdatesCard(null, String(error));
    failed = true;
  }
  // A newer load started meanwhile: its answer is the one to draw.
  if (!imageUpdateEdits.isLatest(load)) return;
  const slot = document.querySelector<HTMLElement>("#image-updates-slot");
  if (!slot) return;
  // A card on screen stays when a change on it is not saved yet, and when a
  // reload failed. An error card gives way to the next answer.
  const shown = slot.childElementCount === 0 ? "empty" : slot.querySelector("[data-image-updates-error]") ? "error" : "card";
  if (!drawsOver(shown, failed, imageUpdateEdits.canRedraw())) return;
  slot.innerHTML = html;
  // An error card has no choices: the draft waits for the card.
  const kept = failed ? null : imageUpdateEdits.takeDraft();
  if (kept) {
    slot.querySelectorAll<HTMLSelectElement>("select").forEach((el) => {
      const key = el.id || `app:${el.dataset.imageUpdatesApp}`;
      if (key in kept) el.value = kept[key];
    });
  }
  if (slot.dataset.wired) return;
  slot.dataset.wired = "1";
  slot.addEventListener("change", () => imageUpdateEdits.change());
  slot.addEventListener("click", (event) => {
    const button = (event.target as HTMLElement).closest<HTMLButtonElement>("[data-image-updates-action]");
    if (!button) return;
    const action = button.dataset.imageUpdatesAction;
    if (action === "save") void saveImageUpdates();
    else if (action === "enable") void saveImageUpdates("auto");
    else if (action === "run") void runImageUpdatesNow();
  });
}

async function saveImageUpdates(mode?: string) {
  const slot = document.querySelector<HTMLElement>("#image-updates-slot");
  if (!slot) return;
  const apps: Record<string, string> = {};
  slot.querySelectorAll<HTMLSelectElement>("[data-image-updates-app]").forEach((el) => {
    apps[el.dataset.imageUpdatesApp || ""] = el.value;
  });
  const modeSelect = slot.querySelector<HTMLSelectElement>("#image-updates-mode");
  // Enable saves Update automatically: the select shows it too, so a page
  // redraw before the answer carries that choice, not the old one.
  if (mode && modeSelect) modeSelect.value = mode;
  const chosen = mode || modeSelect?.value || "off";
  const hour = Number(slot.querySelector<HTMLSelectElement>("#image-updates-hour")?.value ?? 4);
  const sent = imageUpdateEdits.sent();
  try {
    await SaveImageUpdates(chosen, hour, apps);
    imageUpdateEdits.saved(sent);
    showInfoToast({ scope: "image updates", message: t("imageUpdates.saved") });
  } catch (error) {
    showErrorToast({ scope: "image updates", error: String(error) });
  }
  await loadImageUpdates();
}

async function runImageUpdatesNow() {
  try {
    await RunImageUpdates();
    showInfoToast({ scope: "image updates", message: t("imageUpdates.started") });
  } catch (error) {
    showErrorToast({ scope: "image updates", error: String(error) });
  }
  await loadImageUpdates();
}

// Settings > How this computer runs: each switch shows its confirm screen first.
function redrawModeCard() {
  const slot = document.querySelector<HTMLElement>("#mode-card-slot");
  if (!slot || !modeState) return;
  slot.innerHTML = renderModeCard(modeState, modeCardView, modeLeft);
  wireModeCard();
}

function wireModeCard() {
  const slot = document.querySelector<HTMLElement>("#mode-card-slot");
  if (!slot) return;
  const backToSummary = () => {
    modeCardView = "summary";
    redrawModeCard();
  };
  slot.querySelectorAll<HTMLButtonElement>("[data-mode-action]").forEach((button) => {
    button.addEventListener("click", async () => {
      const action = button.dataset.modeAction as ModeCardView | "leave" | "firewall-cleanup";
      if (action !== "leave" && action !== "firewall-cleanup") {
        if (action === "summary") modeLeft = null;
        modeCardView = action;
        redrawModeCard();
        return;
      }
      button.disabled = true;
      try {
        if (action === "firewall-cleanup") {
          await RetryServerCommandsFirewallRemoval();
          if (modeLeft) modeLeft = {...modeLeft, firewallError: ""};
        } else {
          modeLeft = await SwitchToLead();
          modeCardView = "left";
        }
        await loadAppState();
      } catch (error) {
        showErrorToast({scope: "mode", error: String(error)});
        button.disabled = false;
        return;
      }
      // Redraw the whole page, which reads the mode again. The card alone is not enough:
      // the Environment Variables form below still holds the server address and hub
      // setting from before the leave.
      render();
    });
  });
  if (modeCardView === "join") {
    wireJoinForm(slot, backToSummary, async () => {
      modeCardView = "summary";
      await loadAppState();
      render();
    });
  }
}

// Settings > Restore from a backup: choose a file, read its preview, confirm, restore.
// The Rust side holds every rule; a refused restore makes nothing.
function wireRestore() {
  document.querySelector<HTMLButtonElement>("#restore-choose")?.addEventListener("click", async (event) => {
    const button = event.currentTarget as HTMLButtonElement;
    const out = document.querySelector<HTMLElement>("#restore-preview");
    if (!out) return;
    button.disabled = true;
    try {
      const preview = await ChooseRestoreFile();
      out.innerHTML = preview ? renderRestorePreview(preview) : "";
      if (preview) wireRestoreForm(out.querySelector<HTMLFormElement>(".restore-form"), preview.needsName || !preview.known);
    } catch (error) {
      out.innerHTML = "";
      showErrorToast({scope: "restore", error: String(error)});
    } finally {
      button.disabled = false;
    }
  });
  document.querySelectorAll<HTMLButtonElement>("[data-restore-discard]").forEach((button) => {
    button.addEventListener("click", async () => {
      const slug = button.dataset.restoreDiscard || "";
      if ((await ask(t("main.restore.discardConfirm", {slug}))) !== "yes") return;
      button.disabled = true;
      try {
        await DiscardPartialRestore(slug);
        showInfoToast({scope: "restore", message: t("main.restore.discarded", {slug})});
      } catch (error) {
        showErrorToast({scope: "restore", error: String(error)});
      }
      render();
    });
  });
}

function wireRestoreForm(form: HTMLFormElement | null, needsName: boolean) {
  if (!form) return;
  const passphrase = form.querySelector<HTMLInputElement>("input[name=passphrase]")!;
  const typed = form.querySelector<HTMLInputElement>("input[name=confirm_name]");
  (typed || passphrase).focus();
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const service = form.dataset.service || "";
    if (needsName && !typed?.value.trim()) {
      showErrorToast(t("main.restore.typeName", {service}));
      return;
    }
    // Desktop has one user: this confirm takes the place of the web's password step.
    if ((await ask(t("main.restore.confirm", {service}))) !== "yes") return;
    const secret = passphrase.value;
    passphrase.value = "";
    const button = form.querySelector<HTMLButtonElement>("button[type=submit]")!;
    button.disabled = true;
    button.textContent = t("main.restore.writing");
    try {
      const result = await RestoreStateBackup(form.dataset.token || "", secret, typed?.value || "");
      showInfoToast({scope: "restore", message: restoreResultText(service, result)});
      await refreshState();
    } catch (error) {
      // The file was used: a retry chooses it again and sees a fresh preview.
      showErrorToast({scope: "restore", error: String(error)});
    }
    render();
  });
}

// The names Rust knows the secret settings by when it copies one.
const SECRET_NAMES: Record<string, SecretName> = {
  CASHPILOT_API_KEY: "fleet-key",
  CASHPILOT_UPSTREAM_KEY: "pairing-key",
};

// The Secret rows of Settings (render/settings.ts) carry no stored value in the
// page. Show reveals what the user types, Remove marks the saved value for
// deletion on Save, and Copy asks Rust to copy a read-only secret.
function wireSecretSettings() {
  document.querySelectorAll<HTMLButtonElement>("[data-secret-toggle]").forEach((button) => {
    const input = button.parentElement?.querySelector<HTMLInputElement>("input");
    button.addEventListener("click", () => {
      if (!input) return;
      const show = input.type === "password";
      input.type = show ? "text" : "password";
      button.textContent = show ? t("main.secret.hide") : t("main.secret.show");
      button.setAttribute("aria-pressed", String(show));
    });
  });
  document.querySelectorAll<HTMLButtonElement>("[data-secret-clear]").forEach((button) => {
    const input = button.parentElement?.querySelector<HTMLInputElement>("input[data-secret]");
    if (!input) return;
    const savedPlaceholder = input.placeholder;
    button.addEventListener("click", () => {
      const clear = input.dataset.clear !== "true";
      if (clear) {
        input.value = "";
        input.dataset.clear = "true";
        input.placeholder = t("main.secret.removedOnSave");
      } else {
        delete input.dataset.clear;
        input.placeholder = savedPlaceholder;
      }
      button.textContent = clear ? t("main.secret.keep") : t("main.secret.remove");
      button.setAttribute("aria-pressed", String(clear));
    });
  });
  document.querySelectorAll<HTMLButtonElement>("[data-secret-copy]").forEach((button) => {
    button.addEventListener("click", async () => {
      try {
        const name = SECRET_NAMES[button.dataset.secretCopy || ""];
        if (name) await CopySecret(name);
        else throw new Error(`${button.dataset.secretCopy} cannot be copied`);
        flashCopied(button);
      } catch (error) {
        showErrorToast({scope: "clipboard", error: String(error)});
      }
    });
  });
}

function renderCollectorSetting(item: SettingsState["collectors"][number]) {
  return `
    <button class="collector-row" data-service="${escapeHtml(item.slug)}">
      <span>${escapeHtml(item.name)}</span>
      <small>${escapeHtml(item.collector || t("main.collector.manual"))}</small>
      <strong class="${item.configured ? "configured" : ""}">${item.configured ? ht("main.collector.configured") : ht("main.collector.notConfigured")}</strong>
    </button>
  `;
}

// Settings > IP checks: a choice saves at once, like the language picker, and the
// card is drawn again from what the backend saved.
function wireIPChecks() {
  document.querySelectorAll<HTMLInputElement>("[data-ip-checks]").forEach((input) => {
    input.addEventListener("change", () => void saveIPChecks(input.value));
  });
}

// One save runs after the other, so the last choice is the one that stays. The read after
// a save that failed waits for nobody: it only shows what is saved, until the next choice.
const ipChoices = new Reads();
let ipSaves: Promise<unknown> = Promise.resolve();

async function saveIPChecks(mode: string) {
  const counts = ipChoices.begin();
  const save = ipSaves.then(() => SaveSettings({ ipChecks: mode }));
  ipSaves = save.catch(() => undefined);
  let saved: SettingsState | null = null;
  try {
    saved = await save;
  } catch (error) {
    if (!counts()) return;
    showErrorToast({scope: "settings", error: String(error)});
    try {
      saved = await GetSettingsState();
    } catch {
      return;
    }
  }
  if (!counts()) return;
  if (saved?.ipChecks) ipChecksSaved.saved(saved.ipChecks);
  const slot = document.querySelector<HTMLElement>("#ip-checks-slot");
  if (!slot || activeView !== "settings" || !saved?.ipChecks) return;
  slot.innerHTML = renderIPChecksCard(saved.ipChecks);
  wireIPChecks();
}

// Save Variables: a note next to the button says Saving…, then Saved or Not saved
// with the error (render/savenote.ts).
async function saveSettingsFromForm() {
  const fields = Array.from(document.querySelectorAll<HTMLInputElement>("[data-setting]")).map(settingField);
  const values = settingsSaveValues(fields);
  await runSave({
    save: async () => {
      await SaveSettings(values);
    },
    refresh: async () => {
      await loadAppState();
      if (activeView === "settings" && state) await renderSettings(state);
      else render();
    },
    show: (html) => {
      const slot = document.querySelector("#save-settings-note");
      if (slot) slot.innerHTML = html;
    },
    busy: (on) => {
      const button = document.querySelector<HTMLButtonElement>("#save-settings");
      if (button) button.disabled = on;
    },
    refreshFailed: (error) => showErrorToast({scope: "settings", error: String(error)}),
  });
}

// renderBackgroundCard renders the "Background Earning" settings card. The toggle
// reflects the live OS state (background.installed); when the status call rejected
// (app not ready), the toggle is disabled and the reason is shown.
function renderBackgroundCard(background: BackgroundStatus | null, backgroundError: string) {
  const unavailable = background === null;
  const on = Boolean(background?.installed);
  const running = Boolean(background?.running);
  let title: string;
  let detail: string;
  if (unavailable) {
    title = t("main.background.unavailable.title");
    detail = backgroundError || t("main.background.unavailable.detail");
  } else if (on && running) {
    title = t("main.background.on.title");
    detail = t("main.background.on.detail");
  } else if (on) {
    title = t("main.background.starting.title");
    detail = t("main.background.starting.detail");
  } else {
    title = t("main.background.off.title");
    detail = t("main.background.off.detail");
  }
  const statusClass = unavailable ? "is-unavailable" : on && running ? "is-on" : "";
  return `
    <section class="card">
      <div class="card-header">
        <div>
          <span class="card-title">${ht("main.background.title")}</span>
          <p class="muted compact-copy">${ht("main.background.help")}</p>
        </div>
      </div>
      <div class="bg-toggle-row">
        <label class="switch" title="${ht("main.background.toggle")}">
          <input type="checkbox" id="bg-helper-toggle" role="switch" ${on ? "checked" : ""} ${unavailable ? "disabled" : ""} aria-label="${ht("main.background.toggle")}" />
          <span class="switch-track"><span class="switch-thumb"></span></span>
        </label>
        <div class="bg-toggle-status ${statusClass}">
          <strong>${escapeHtml(title)}</strong>
          <small>${escapeHtml(detail)}</small>
        </div>
      </div>
    </section>
  `;
}

// toggleBackgroundHelper installs or removes the OS login agent when the switch is
// flipped, then re-renders Settings so the card reflects the true OS state. On failure
// the switch is reverted and the error surfaced.
async function toggleBackgroundHelper(event: Event) {
  const input = event.target as HTMLInputElement;
  const enable = input.checked;
  input.disabled = true;
  try {
    if (enable) {
      await InstallBackgroundHelper();
      showInfoToast({scope: "background", message: t("main.background.turnedOn")});
    } else {
      await RemoveBackgroundHelper();
      showInfoToast({scope: "background", message: t("main.background.turnedOff")});
    }
    // Re-render the active (Settings) view so the card reflects fresh OS state;
    // render() null-guards module state, then re-invokes renderSettings.
    render();
  } catch (error) {
    input.checked = !enable;
    input.disabled = false;
    showErrorToast({scope: "background", error: String(error)});
  }
}
