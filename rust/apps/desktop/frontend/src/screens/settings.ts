// The Settings page: language, how this computer runs, the runtime, variables,
// collectors, image updates, restore and the background helper.
import { BackgroundHelperStatus, ChooseRestoreFile, DiscardPartialRestore, GetImageUpdates, GetModeState, GetSettingsState, InstallBackgroundHelper, lacks, NotReady, RemoveBackgroundHelper, RestoreStateBackup, RetryServerCommandsFirewallRemoval, RevokeSessionRisk, RunImageUpdates, SaveImageUpdates, SaveSettings, SwitchToLead, UnfinishedRestores } from "../bridge/app";
import { ask } from "../app/ask";
import { wireSessionConsent } from "../app/consent";
import { loadAppState, openWizard, refreshRuntimeSnapshot, render } from "../app/hooks";
import { wireJoinForm } from "../app/join";
import { chooseLanguage, languageState } from "../app/language";
import { refreshState } from "../app/refresh";
import { copySecret } from "../app/secret_copy";
import { closeForm, draw, drawPage, formSaved, pageFoot, pageHead, renderPageError, send, topbar } from "../app/shell";
import { Reads, state, visit } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { renderFenceStatusLine } from "../render/fence_status";
import { offeredFence } from "../render/not_offered";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import { renderImageUpdatesCard } from "../render/imageupdates";
import { renderIPChecksCard } from "../render/ipquality";
import { renderLanguageCard } from "../render/language";
import { lacksLine, notReady, notReadyLine } from "../render/not_ready";
import { type ModeCardView, renderModeCard, renderModeCardMissing } from "../render/mode";
import { renderRestoreCard, renderRestorePreview, restoreResultText } from "../render/restore";
import { renderRuntimeSettings, runtimeProviderNote } from "../render/runtime_state";
import { renderSaveNote, type SaveNote, saveNoteSlot } from "../render/savenote";
import { renderSessionConsentCard } from "../render/session";
import { holdsSetting, renderEnvSetting, renderSupportLine, settingField, settingsSaveValues } from "../render/settings";
import type { AppState, BackgroundStatus, ImageUpdateSettings, IPChecksView, LeaveResult, ModeState, SettingsState, UnfinishedRestore } from "../wails";

// The Settings card "How this computer runs": its screen, its state, and what the
// last switch to Run everything here said to do on the server.
let modeCardView: ModeCardView = "summary";

let modeState: ModeState | null = null;

let modeLeft: LeaveResult | null = null;

// Moves on with every Settings draw, so an answer that arrives after the user left
// Settings, or after a newer draw began, is dropped instead of drawn over the page.
const settingsReads = new Reads("settings");
const backgroundReads = new Reads("settings");
let background: BackgroundStatus | null = null;
let backgroundError = "";
const restoreReads = new Reads("settings");
const imageReads = new Reads("settings");
// What is stored for the IP checks: undefined before the first read, null when unknown.
let ipChecks: IPChecksView | null | undefined;
// The choice that is being saved.
let ipChecksChosen = "";
// What the last Save Variables came to, and the visit it belongs to.
let saveNote: SaveNote | null = null;
let noteOf = visit;

export async function renderSettings(current: AppState) {
  const counts = settingsReads.begin();
  backgroundReads.end();
  let settings: SettingsState;
  try {
    settings = await GetSettingsState();
  } catch (error) {
    if (counts()) renderPageError("settings", t("main.settings.title"), error);
    return;
  }
  if (!counts()) return;
  // Shown at once: the rest of the page can take longer.
  ipChecks = settings.ipChecks;
  drawIPChecks();
  // Background-helper state is derived live from the OS (not a stored preference):
  // installed = a login agent is registered, running = the service manager reports it
  // alive. Reject only if the app isn't ready yet, in which case the toggle is disabled.
  await readBackground();
  if (!counts()) return;
  // A restore that did not finish holds its service; the card lists it. An error
  // reading the list is shown, never read as "none". A command that this version does
  // not have leaves just the link to the backup guide.
  let unfinished: UnfinishedRestore[] = [];
  let restoreMissing = "";
  let modeMissing = "";
  try {
    unfinished = (await UnfinishedRestores()) || [];
  } catch (error) {
    if (error instanceof NotReady) restoreMissing = error.message;
    else if (counts()) showErrorToast({scope: "restore", error: String(error)});
  }
  // One that cannot be read again stays, and with it a join form that is open.
  let mode = modeState;
  try {
    mode = await GetModeState();
  } catch (error) {
    if (error instanceof NotReady) modeMissing = error.message;
    else if (counts()) showErrorToast({scope: "mode", error: String(error)});
  }
  // Kept local until here: a newer draw's mode must not be replaced by an older one.
  if (!counts()) return;
  modeState = mode;
  await refreshRuntimeSnapshot();
  if (!counts()) return;
  current = state ?? current;
  const { runtime } = current;
  if (noteOf !== visit) saveNote = null;
  noteOf = visit;
  // The consents are read from the live state, not from `current`: a Withdraw
  // during the awaits above already changed them, and drawing the older map would
  // bring the withdrawn row back.
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("settings", current)}
        <main class="page-content">
          ${pageHead(t("main.settings.title"))}
          ${languageState ? renderLanguageCard(languageState) : ""}
          <div id="mode-card-slot">${modeState ? modeCard(modeState, current) : modeMissing ? renderModeCardMissing(modeMissing) : ""}</div>
          <div id="runtime-settings-slot">${renderRuntimeSettings(runtime)}</div>
          <section class="card" id="settings-variables">
            <div class="card-header">
              <div>
                <span class="card-title">${ht("main.settings.env.title")}</span>
                <p class="muted compact-copy">${ht("main.settings.env.help")}</p>
              </div>
              <div class="save-row">${saveNoteSlot("save-settings-note")}<button class="primary compact-btn" id="save-settings">${ht("main.settings.env.save")}</button></div>
            </div>
            <div class="settings-list">
              ${settings.environment.map((item) => renderEnvSetting(item, item.key === "isolation" ? renderFenceStatusLine(offeredFence(current.isolation, current), runtime, "small") : item.key === "runtimeProvider" ? runtimeProviderNote(runtime) : "")).join("")}
            </div>
          </section>

          <section class="card">
            <div class="card-header">
              <div>
                <span class="card-title">${ht("main.settings.collection.title")}</span>
                <p class="muted compact-copy">${ht("main.settings.collection.help")}</p>
              </div>
            </div>
            ${notReady(current, "services", "collection") ? notReadyLine() : `<div class="collector-grid">
              ${settings.collectors.map(renderCollectorSetting).join("")}
            </div>`}
          </section>

          <div id="image-updates-slot"></div>

          <div id="ip-checks-slot">${ipChecksHtml()}</div>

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

          ${renderRestoreCard(unfinished, restoreMissing)}

          <section class="card" id="background-card">
            ${renderBackgroundCard(background, backgroundError, notReady(current, "backgroundHelper"))}
          </section>

          ${renderSupportLine()}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `, (page) => {
    wireSettings(page);
    const noWithdraw = lacks(RevokeSessionRisk);
    if (noWithdraw && page.querySelector("[data-session-revoke]")) close(page.querySelector("[data-session-consent-card]"), "withdraw-closed", lacksLine(noWithdraw));
  });
  void loadImageUpdates();
}

/** Turns off every control in one part of the page and says why under it. */
function close(place: Element | null | undefined, id: string, why: string) {
  if (!place) return;
  place.insertAdjacentHTML("beforeend", why);
  place.lastElementChild!.id = id;
  place.querySelectorAll<HTMLInputElement | HTMLButtonElement>("input, button").forEach((control) => {
    control.disabled = true;
    control.setAttribute("aria-describedby", id);
  });
}

function wireSettings(page: ParentNode) {
  showSaveNote(page);
  page.querySelector("#save-settings")?.addEventListener("click", saveSettingsFromForm);
  page.querySelector<HTMLSelectElement>("#language-select")?.addEventListener("change", (event) => void chooseLanguage((event.target as HTMLSelectElement).value));
  wireSecretSettings(page);
  wireIPChecks(page);
  wireBackground(page);
  wireRestore(page);
  wireModeCard(page);
  wireSessionConsent(page);
  page.querySelectorAll<HTMLButtonElement>("[data-service]").forEach((button) => {
    button.addEventListener("click", () => openWizard(button.dataset.service));
  });
}

// Settings > App image updates (render/imageupdates.ts), read after the page is drawn.
export async function loadImageUpdates() {
  const show = (html: string) => {
    const slot = document.querySelector<HTMLElement>("#image-updates-slot");
    if (slot) draw(slot, html, wireImageUpdates);
  };
  await imageReads.read(GetImageUpdates, (view) => show(renderImageUpdatesCard(view)), (error) => {
    // A card on screen stays when it could not be read again.
    if (!document.querySelector("#image-updates-slot select")) show(error instanceof NotReady ? renderImageUpdatesCard(null, error.message, true) : renderImageUpdatesCard(null, String(error)));
  });
}

function wireImageUpdates(slot: ParentNode) {
  slot.querySelectorAll<HTMLButtonElement>("[data-image-updates-action]").forEach((button) => {
    button.addEventListener("click", () => {
      const action = button.dataset.imageUpdatesAction;
      if (action === "run") sendImageUpdates(RunImageUpdates, () => t("imageUpdates.started"));
      else saveImageUpdates(action === "enable" ? "auto" : "");
    });
  });
}

function sendImageUpdates(write: () => Promise<unknown>, done: () => string, isStored?: (settings: ImageUpdateSettings) => boolean) {
  const show = (toast: () => void) => () => {
    toast();
    return loadImageUpdates();
  };
  void send("#image-updates-slot", write, show(() => showInfoToast({ scope: "image updates", message: done() })),
    (error) => show(() => showErrorToast({ scope: "image updates", error: String(error) }))(), { readAgain: GetImageUpdates, stored: ({ settings }) => {
      if (isStored?.(settings)) formSaved("#image-updates-slot");
    } });
}

function saveImageUpdates(mode: string) {
  const slot = document.querySelector<HTMLElement>("#image-updates-slot");
  const modeSelect = slot?.querySelector<HTMLSelectElement>("#image-updates-mode");
  if (!slot || !modeSelect) return;
  const apps: Record<string, string> = {};
  slot.querySelectorAll<HTMLSelectElement>("[data-image-updates-app]").forEach((el) => {
    apps[el.dataset.imageUpdatesApp || ""] = el.value;
  });
  // Enable saves Update automatically: the select shows it too.
  if (mode) modeSelect.value = mode;
  const chosen = modeSelect.value;
  const hour = Number(slot.querySelector<HTMLSelectElement>("#image-updates-hour")?.value ?? 4);
  sendImageUpdates(() => SaveImageUpdates(chosen, hour, apps), () => {
    formSaved("#image-updates-slot");
    return t("imageUpdates.saved");
  }, (stored) => stored.mode === chosen && stored.hour === hour && Object.entries(apps).every(([slug, choice]) => (stored.services?.[slug] || "") === choice));
}

// Settings > How this computer runs: each switch shows its confirm screen first.
const modeCard = (mode: ModeState, app: Parameters<typeof renderModeCard>[3]) =>
  renderModeCard(mode, modeCardView, modeLeft, app, Date.now(), Boolean(lacks(RetryServerCommandsFirewallRemoval)));

function redrawModeCard() {
  const slot = document.querySelector<HTMLElement>("#mode-card-slot");
  if (!slot || !modeState) return;
  draw(slot, modeCard(modeState, state), wireModeCard);
}

function wireModeCard(page: ParentNode) {
  const show = (view: ModeCardView) => {
    modeCardView = view;
    closeForm("#join-form");
    redrawModeCard();
  };
  page.querySelectorAll<HTMLButtonElement>("[data-mode-action]").forEach((button) => {
    button.addEventListener("click", () => {
      const action = button.dataset.modeAction as ModeCardView | "leave" | "firewall-cleanup";
      if (action !== "leave" && action !== "firewall-cleanup") {
        if (action === "summary") modeLeft = null;
        show(action);
        return;
      }
      // The firewall asks for the administrator, so this waits for the user.
      void send("#mode-card-slot", async () => {
        if (action === "leave") return SwitchToLead();
        await RetryServerCommandsFirewallRemoval();
        return modeLeft && {...modeLeft, firewallError: ""};
      }, async (left) => {
        modeLeft = left;
        if (action === "leave") modeCardView = "left";
        redrawModeCard();
        await loadAppState().catch(modeFailed);
        // The whole page: the variables below show the server address and the hub setting.
        render();
      }, modeFailed);
    });
  });
  wireJoinForm(page, () => show("summary"), async () => {
    show("summary");
    await loadAppState();
    render();
  });
}

const modeFailed = (error: unknown) => showErrorToast({scope: "mode", error: String(error)});

// Settings > Restore from a backup: choose a file, read its preview, confirm, restore.
// The Rust side holds every rule; a refused restore makes nothing.
function wireRestore(page: ParentNode) {
  page.querySelector<HTMLButtonElement>("#restore-choose")?.addEventListener("click", async (event) => {
    const button = event.currentTarget as HTMLButtonElement;
    const show = (html: string) => {
      const out = document.querySelector<HTMLElement>("#restore-preview");
      if (out) out.innerHTML = html;
      return out?.querySelector<HTMLFormElement>(".restore-form") ?? null;
    };
    button.disabled = true;
    await restoreReads.read(ChooseRestoreFile, (preview) => {
      // No file was chosen: a form that is open stays as it is.
      if (preview) wireRestoreForm(show(renderRestorePreview(preview)), preview.needsName || !preview.known);
    }, restoreFailed);
    button.disabled = false;
  });
  page.querySelectorAll<HTMLButtonElement>("[data-restore-discard]").forEach((button) => {
    button.addEventListener("click", async () => {
      const slug = button.dataset.restoreDiscard || "";
      if ((await ask(t("main.restore.discardConfirm", {slug}))) !== "yes") return;
      void send(`[data-restore-unfinished="${slug}"]`, () => DiscardPartialRestore(slug), () => {
        showInfoToast({scope: "restore", message: t("main.restore.discarded", {slug})});
        render();
      }, (error) => {
        restoreFailed(error);
        render();
      }, { readAgain: UnfinishedRestores });
    });
  });
}

const restoreFailed = (error: unknown) => showErrorToast({scope: "restore", error: String(error)});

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
    // A file that is still being chosen is not the one that is restored.
    restoreReads.end();
    const secret = passphrase.value;
    passphrase.value = "";
    void send("#restore-choose, #restore-preview", () => RestoreStateBackup(form.dataset.token || "", secret, typed?.value || ""), async (result) => {
      form.remove();
      showInfoToast({scope: "restore", message: restoreResultText(service, result)});
      await refreshState().catch(restoreFailed);
    }, (error) => {
      // The file was used: a retry chooses it again and sees a fresh preview.
      form.remove();
      restoreFailed(error);
      render();
    }, { say: t("main.restore.writing") });
  });
}

// The Secret rows of Settings (render/settings.ts) carry no stored value in the
// page. Show reveals what the user types, Remove marks the saved value for
// deletion on Save, and Copy asks Rust to copy a read-only secret.
function wireSecretSettings(page: ParentNode) {
  page.querySelectorAll<HTMLButtonElement>("[data-secret-toggle]").forEach((button) => {
    const input = button.parentElement?.querySelector<HTMLInputElement>("input");
    button.addEventListener("click", () => {
      if (!input) return;
      const show = input.type === "password";
      input.type = show ? "text" : "password";
      button.textContent = show ? t("main.secret.hide") : t("main.secret.show");
      button.setAttribute("aria-pressed", String(show));
    });
  });
  page.querySelectorAll<HTMLButtonElement>("[data-secret-clear]").forEach((button) => {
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
  page.querySelectorAll<HTMLButtonElement>("[data-secret-copy]").forEach((button) => {
    // The fleet key is the one read-only secret of this page.
    button.addEventListener("click", () => void copySecret("fleet-key", button));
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

// Settings > IP checks. A choice saves at once. Then the card shows what is stored: the
// choice, or what the page reads again after a save that failed. Until that read works the
// stored value is unknown, and the card says so.
function ipChecksHtml() {
  if (ipChecks === undefined) return "";
  return renderIPChecksCard({ ...(ipChecks ?? { mode: "", lists: [], networks: { present: false, ageSeconds: null, rows: null } }), ...(ipChecksChosen && { mode: ipChecksChosen }) });
}

function wireIPChecks(page: ParentNode) {
  page.querySelectorAll<HTMLInputElement>("[data-ip-checks]").forEach((input) => {
    input.addEventListener("change", () => saveIPChecks(input.value));
    if (ipChecks !== null || ipChecksChosen) return;
    input.disabled = true;
    input.checked = false;
  });
  const status = page.querySelector<HTMLElement>("[data-ip-checks-status]");
  if (!status || ipChecks !== null || ipChecksChosen) return;
  status.setAttribute("role", "status");
  status.textContent = t("runtime_state.attention.tag.unknown");
  status.insertAdjacentHTML("afterend", `<button class="secondary compact-btn" data-ip-checks-read>${ht("runtimepage.checkAgain")}</button>`);
  page.querySelector("[data-ip-checks-read]")?.addEventListener("click", render);
}

function drawIPChecks() {
  const slot = document.querySelector<HTMLElement>("#ip-checks-slot");
  if (slot) draw(slot, ipChecksHtml(), wireIPChecks);
}

function saveIPChecks(mode: string) {
  ipChecksChosen = mode;
  const stored = (next: IPChecksView | null | undefined) => {
    ipChecks = next ?? null;
    ipChecksChosen = "";
    drawIPChecks();
  };
  void send("#ip-checks-slot", () => SaveSettings({ ipChecks: mode }), (config) => {
    stored(config.ipChecks);
    // An answer that was read before this save is not drawn any more.
    render();
  }, (error) => {
    stored(null);
    showErrorToast({scope: "settings", error: String(error)});
    render();
  }, { readAgain: GetSettingsState, stored: (read) => stored(read.ipChecks) });
}

// Save Variables: beside the button stands Saving… and then Saved, or Not saved with the
// error (render/savenote.ts).
function showSaveNote(page: ParentNode) {
  const slot = page.querySelector("#save-settings-note");
  if (slot) slot.innerHTML = renderSaveNote(saveNote);
}

function saveSettingsFromForm() {
  const inputs = [...document.querySelectorAll<HTMLInputElement>("[data-setting]")];
  const values = settingsSaveValues(inputs.map(settingField));
  const ended = (note: SaveNote | null) => {
    saveNote = note;
    showSaveNote(document);
  };
  const saved = () => {
    // A page that was read before this save would bring back the older values.
    settingsReads.end();
    formSaved("#settings-variables");
    for (const input of inputs) if (input.dataset.initial !== undefined) input.dataset.initial = input.value;
    ended({ state: "saved" });
  };
  ended(null);
  void send("#save-settings, #settings-variables .settings-list", () => SaveSettings(values), async () => {
    saved();
    await loadAppState().catch((error) => showErrorToast({scope: "settings", error: String(error)}));
    render();
  }, (error) => ended({ state: "failed", error: String(error) }), { readAgain: GetSettingsState, stored: ({ environment }) => {
    // Rust does not tell the value of a secret, so a new one stays typed.
    if (Object.entries(values).every(([name, value]) => holdsSetting(environment, name, value))) saved();
  } });
}

// renderBackgroundCard renders the "Background Earning" settings card. The toggle
// reflects the live OS state (background.installed); when the status call rejected
// (app not ready), the toggle is disabled and the reason is shown.
// yet: this version's helper does no work, so it cannot be turned on. One that is
// installed, by the takeover of an earlier version or for another data folder, can be
// turned off.
function renderBackgroundCard(background: BackgroundStatus | null, backgroundError: string, yet: boolean) {
  const unavailable = background === null;
  const on = Boolean(background?.installed);
  const running = Boolean(background?.running);
  let title: string;
  let detail: string;
  if (unavailable) {
    title = t("main.background.unavailable.title");
    detail = backgroundError || t("main.background.unavailable.detail");
  } else if (yet) {
    title = on ? t("notReady.helperOn") : t("notReady.short");
    detail = t("notReady.background");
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
  const statusClass = unavailable ? "is-unavailable" : on && running && !yet ? "is-on" : "";
  // Only a running helper tells its version. After an update the old one runs until the
  // next sign-in.
  const other = !background?.running || background.sameVersion || background.version === null ? "" : background.version ? ht("notReady.helperOther", { version: background.version }) : ht("notReady.helperUnknown");
  return `
      <div class="card-header">
        <div>
          <span class="card-title">${ht("main.background.title")}</span>
          <p class="muted compact-copy">${ht("main.background.help")}</p>
        </div>
      </div>
      <div class="bg-toggle-row">
        <label class="switch" title="${ht("main.background.toggle")}">
          <input type="checkbox" id="bg-helper-toggle" role="switch" ${on ? "checked" : ""} ${unavailable || (yet && !on) ? "disabled" : ""} aria-label="${ht("main.background.toggle")}" />
          <span class="switch-track"><span class="switch-thumb"></span></span>
        </label>
        <div class="bg-toggle-status ${statusClass}">
          <strong>${escapeHtml(title)}</strong>
          <small>${escapeHtml(detail)}</small>
          ${other ? `<small data-helper-version>${other}</small>` : ""}
        </div>
      </div>
  `;
}

function wireBackground(page: ParentNode) {
  page.querySelector<HTMLInputElement>("#bg-helper-toggle")?.addEventListener("change", toggleBackgroundHelper);
}

// A page draw and a switch change can overlap. Both use the latest OS status.
function readBackground(redrawCard = false) {
  const keep = (status: BackgroundStatus | null, error = "") => {
    background = status;
    backgroundError = error;
    if (!redrawCard) return;
    const card = document.getElementById("background-card");
    if (card) draw(card, renderBackgroundCard(status, error, notReady(state, "backgroundHelper")), wireBackground);
  };
  return backgroundReads.read(BackgroundHelperStatus, keep, (error) => keep(null, String(error)));
}

function toggleBackgroundHelper(event: Event) {
  const input = event.target as HTMLInputElement;
  const enable = input.checked;
  backgroundReads.end();
  void send("#background-card", enable ? InstallBackgroundHelper : RemoveBackgroundHelper, () => {
    showInfoToast({scope: "background", message: enable ? t("main.background.turnedOn") : t("main.background.turnedOff")});
    return readBackground(true);
  }, (error) => {
    input.checked = !enable;
    showErrorToast({scope: "background", error: String(error)});
    return readBackground(true);
  }, { readAgain: BackgroundHelperStatus });
}
