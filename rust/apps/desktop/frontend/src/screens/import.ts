// Settings > Import: read another tool's configuration, show what it would add,
// save it, and deploy what it found.
import { ApplyImport, DeployAdminStep, DeployService, DeployServiceWithAdminApproval, GetCredentials, PreflightService, PreviewImport, orWithout } from "../bridge/app";
import { ask } from "../app/ask";
import { askDeployConsent, isConsentPanelActive } from "../app/deploy_consent";
import { loadAppState } from "../app/hooks";
import { maybeResetScroll, pageFoot, pageHead, root, topbar, wireShellNav } from "../app/shell";
import { activeView, drewDocker, Reads, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { cancelledText, deployErrorText, type DeployFeedback, runCheckedDeploy } from "../render/deploy_consent";
import { deviceLinkText, deviceLinkValues } from "../render/details";
import { useStateOf } from "../render/domain";
import { serviceFormFields } from "../render/fields";
import { ht, t } from "../render/i18n";
import { IMPORT_MAX_BYTES, IMPORT_MAX_FILES, importChoices, importFilesProblem, renderImportInput, renderImportPreview, renderImportSaved } from "../render/importer";
import { localDockerGap } from "../render/preflight";
import { dockerBlockedNote } from "../render/runtime_state";
import { thirdPartyAckGiven } from "../render/third_party";
import type { AppState, ImportFile, ImportPreview, ImportRequest, ImportResult } from "../wails";

// Import from another tool. importRequest is what was last previewed: a save sends the
// same files again, so a masked value never has to come back from the page.
let importSource = "auto";

let importRequest: ImportRequest | null = null;

let importPreview: ImportPreview | null = null;

let importResult: ImportResult | null = null;

let importDeployed: string[] = [];

// The device-link step of each deployed import, shown under it (slug -> text).
// The device step's inputs per deployed slug; the step itself is drawn from the
// current state on every draw (deviceLinkText), so a removal takes it away.
let importLinks: Record<string, Record<string, string>> = {};

let importDeploys: Record<string, DeployFeedback> = {};

// The importDeploys generation that owns each active consent panel, so a new
// Apply (which replaces importDeploys) drops the old panel instead of
// reconnecting it, while eligibility-only redraws keep it.
const importConsentOwner = new WeakMap<HTMLElement, Record<string, DeployFeedback>>();

let importDeploying = new Set<string>();

// Bumped by each preview, so a slower earlier one cannot land over a later one.
const previewReads = new Reads();

// The preview the page last drew: a redraw of the same preview keeps the ticks and
// typed values, which live only in the page until Save.
let renderedImportPreview: ImportPreview | null = null;

// The import page: the files go to PreviewImport for a dry run, the ticked rows to
// ApplyImport, and each saved service deploys through the normal DeployService.
type ImportForm = { picks: [string, boolean][]; extras: [string, string][]; paste: string; fileInput: HTMLInputElement | null };

function readImportForm(): ImportForm {
  return {
    picks: Array.from(document.querySelectorAll<HTMLInputElement>(".import-pick")).map((el) => [el.dataset.importSlug || "", el.checked]),
    extras: Array.from(document.querySelectorAll<HTMLInputElement>(".import-extra")).map((el) => [`${el.dataset.importSlug}|${el.dataset.importKey}`, el.value]),
    paste: document.querySelector<HTMLTextAreaElement>("#import-paste")?.value || "",
    fileInput: document.querySelector<HTMLInputElement>("#import-files"),
  };
}

function restoreImportForm(form: ImportForm) {
  const picks = new Map(form.picks);
  const extras = new Map(form.extras);
  document.querySelectorAll<HTMLInputElement>(".import-pick").forEach((el) => {
    const checked = picks.get(el.dataset.importSlug || "");
    if (checked !== undefined && !el.disabled) el.checked = checked;
  });
  document.querySelectorAll<HTMLInputElement>(".import-extra").forEach((el) => {
    const value = extras.get(`${el.dataset.importSlug}|${el.dataset.importKey}`);
    if (value !== undefined) el.value = value;
  });
  const paste = document.querySelector<HTMLTextAreaElement>("#import-paste");
  if (paste && form.paste) paste.value = form.paste;
  if (form.fileInput && form.fileInput.files?.length) {
    const fresh = document.querySelector<HTMLInputElement>("#import-files");
    if (fresh) fresh.replaceWith(form.fileInput);
  }
}

export function renderImportIfShown() {
  if (state && activeView === "import") renderImport(state);
}

// Imported services that need Docker here while it cannot run them, each with the
// note that says why. A native app is never in it (localDockerGap).
function importWaitsForDocker(current: AppState): Record<string, string> {
  const waits: Record<string, string> = {};
  for (const slug of importResult?.saved || []) {
    const service = current.services?.find((item) => item.slug === slug);
    if (localDockerGap(service, current.runtime)) waits[slug] = dockerBlockedNote(current.runtime);
  }
  return waits;
}

export function renderImport(current: AppState) {
  const keep = renderedImportPreview === importPreview ? readImportForm() : null;
  const activeConsents = new Map<string, HTMLElement>();
  for (const panel of root.querySelectorAll<HTMLElement>("[data-import-deploy-panel]")) {
    if (isConsentPanelActive(panel) && importConsentOwner.get(panel) === importDeploys) {
      activeConsents.set(panel.dataset.importDeployPanel || "", panel);
    }
  }
  drewDocker(current.runtime);
  root.innerHTML = `
    <div class="app-layout">
      <div class="main-content">
        ${topbar("settings", current)}
        <main class="page-content">
          ${pageHead(t("main.import.title"), `<button class="compact-btn" data-view="settings">${ht("main.import.backToSettings")}</button>`)}
          ${renderImportInput(importSource)}
          ${importPreview ? renderImportPreview(importPreview) : ""}
          ${importResult && importResult.saved.length ? renderImportSaved(importResult, importPreview, importDeployed, importLinkTexts(current), importDeploys, importWaitsForDocker(current), current.services || []) : ""}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  for (const [slug, panel] of activeConsents) {
    const fresh = root.querySelector<HTMLElement>(`[data-import-deploy-panel="${CSS.escape(slug)}"]`);
    if (fresh) fresh.replaceWith(panel);
  }
  renderedImportPreview = importPreview;
  if (keep) restoreImportForm(keep);
  wireShellNav();
  maybeResetScroll();
  document.querySelector<HTMLSelectElement>("#import-source")?.addEventListener("change", (event) => {
    importSource = (event.target as HTMLSelectElement).value;
  });
  document.querySelector("#import-preview-btn")?.addEventListener("click", () => void runImportPreview());
  document.querySelector("#import-apply-btn")?.addEventListener("click", () => void runImportApply());
  document.querySelectorAll<HTMLButtonElement>("[data-import-deploy]").forEach((button) => {
    button.addEventListener("click", () => void runImportDeploy(button.dataset.importDeploy || ""));
  });
}

async function readImportFiles(): Promise<ImportFile[]> {
  const files: ImportFile[] = [];
  const picked = Array.from(document.querySelector<HTMLInputElement>("#import-files")?.files || []);
  // Refuse by count and size before reading, so a huge file is never loaded.
  if (picked.length > IMPORT_MAX_FILES) throw new Error(t("main.import.tooManyFiles", {n: IMPORT_MAX_FILES}));
  if (picked.reduce((n, f) => n + f.size, 0) > IMPORT_MAX_BYTES) {
    throw new Error(t("main.import.tooLarge", {kib: IMPORT_MAX_BYTES / 1024}));
  }
  // Strict UTF-8: file.text() would turn bad bytes into U+FFFD, which the
  // backend's UTF-8 check could then not see.
  const decoder = new TextDecoder("utf-8", { fatal: true });
  for (const file of picked) {
    // Refuse before reading a file that alone is over the limit.
    if (file.size > IMPORT_MAX_BYTES) throw new Error(t("main.import.fileTooLarge", {name: file.name}));
    let content: string;
    try {
      content = decoder.decode(await file.arrayBuffer());
    } catch {
      throw new Error(t("main.import.notUtf8", {name: file.name}));
    }
    files.push({ name: file.name, content });
  }
  const pasted = document.querySelector<HTMLTextAreaElement>("#import-paste")?.value || "";
  if (pasted.trim()) files.push({ name: t("main.import.pastedText"), content: pasted });
  // A redraw empties the file picker, so a second preview (another tool picked,
  // say) reuses the files last previewed when nothing new was added.
  if (!files.length && importRequest) files.push(...importRequest.files);
  const problem = importFilesProblem(files);
  if (problem) throw new Error(problem);
  return files;
}

async function runImportPreview() {
  const counts = previewReads.begin();
  let files: ImportFile[];
  try {
    files = await readImportFiles();
  } catch (error) {
    if (!counts() || activeView !== "import") return;
    showErrorToast({ scope: "import", error: error instanceof Error ? error.message : String(error) });
    return;
  }
  try {
    const preview = await PreviewImport({ source: importSource, files });
    if (!counts()) return;
    importRequest = { source: preview.source, files };
    importPreview = preview;
    importResult = null;
    importDeployed = [];
    importLinks = {};
    importDeploys = {};
    renderImportIfShown();
  } catch (error) {
    if (counts() && activeView === "import") showErrorToast({ scope: "import", error: String(error) });
  }
}

async function runImportApply() {
  if (!importRequest) return;
  const picks = Array.from(document.querySelectorAll<HTMLInputElement>(".import-pick")).map((el) => ({
    slug: el.dataset.importSlug || "", checked: el.checked,
  }));
  const inputs = Array.from(document.querySelectorAll<HTMLInputElement>(".import-extra"));
  const { slugs, extra } = importChoices(picks, inputs.map((el) => ({
    slug: el.dataset.importSlug || "", key: el.dataset.importKey || "", value: el.value,
  })));
  if (!slugs.length) {
    showErrorToast({ scope: "import", error: t("main.import.tickOne") });
    return;
  }
  for (const input of inputs) {
    // Check what is sent: importChoices trims, so the pattern sees the trimmed value.
    input.value = input.value.trim();
    if (slugs.includes(input.dataset.importSlug || "") && input.value && !input.checkValidity()) {
      input.reportValidity();
      return;
    }
  }
  try {
    importResult = await ApplyImport({ ...importRequest, slugs, extra });
    importDeployed = [];
    importLinks = {};
    importDeploys = {};
    await loadAppState();
    showInfoToast({ scope: "import", message: t("main.import.saved", {n: importResult.saved.length}) });
    renderImportIfShown();
  } catch (error) {
    showErrorToast({ scope: "import", error: String(error) });
  }
}

function importLinkTexts(current: AppState): Record<string, string> {
  return Object.fromEntries(Object.entries(importLinks).map(([slug, values]) => [slug, deviceLinkText(
    current.services?.find((service) => service.slug === slug), values,
    current.addedDevices?.[slug] || "", current.retryingDevices?.[slug] || "", useStateOf(current, slug),
  )]).filter(([, text]) => text));
}

async function runImportDeploy(slug: string) {
  if (!slug || importDeploying.has(slug)) return;
  importDeploying.add(slug);
  const statuses = importDeploys;
  const setFeedback = (status: DeployFeedback) => {
    statuses[slug] = status;
    if (statuses === importDeploys) renderImportIfShown();
  };
  const thirdPartyTicked = Boolean(document.querySelector<HTMLInputElement>(`[data-third-party-ack="${CSS.escape(slug)}"]`)?.checked);
  try {
    const name = importPreview?.rows.find((row) => row.slug === slug)?.name || slug;
    const service = state?.services?.find((item) => item.slug === slug);
    const fields = service ? serviceFormFields(service, state?.collectorFields) : [];
    const saved = await GetCredentials(slug);
    const report = await PreflightService(slug).catch(orWithout(null));
    if (statuses !== importDeploys || activeView !== "import") return;
    const gap = state && localDockerGap(service, state.runtime);
    if (gap) {
      setFeedback({ kind: "failed", text: gap });
      return;
    }
    const outcome = await runCheckedDeploy(fields, saved.values, true, t("main.deploy.deploying", {name}), {
      confirmReplace: (message) => {
        return ask(report?.summary ? `${message}\n\n${report.summary}` : message);
      },
      adminStep: () => DeployAdminStep(slug),
      askConsent: (step) => {
        if (statuses !== importDeploys) return Promise.resolve(false);
        const panel = document.querySelector<HTMLElement>(`[data-import-deploy-panel="${CSS.escape(slug)}"]`);
        if (panel) importConsentOwner.set(panel, statuses);
        return askDeployConsent(panel, name, step);
      },
      say: (kind, text) => setFeedback({ kind, text }),
      deploy: async (approval) => {
        if (approval) await DeployServiceWithAdminApproval(slug, {}, null, null, false, approval);
        else await DeployService(slug, {}, null, null);
        if (statuses === importDeploys) importDeployed = [...importDeployed, slug];
        return { kind: "ok", text: t("main.deploy.deployed") };
      },
    }, {
      savedSecrets: saved.savedSecrets,
      thirdPartyAck: thirdPartyAckGiven(service, thirdPartyTicked),
      localReplacement: t("main.import.replaceLocal", {name}),
    });
    if (outcome.kind === "missing") setFeedback(outcome);
    else if (outcome.kind === "blocked") setFeedback({ kind: "failed", text: outcome.message });
    else if (outcome.kind === "cancelled") setFeedback({ kind: "cancelled", text: cancelledText() });
    if (outcome.kind !== "done" || outcome.answer.kind !== "ok" || statuses !== importDeploys) return;
    await loadAppState().catch(() => {});
    const creds = await GetCredentials(slug).catch(() => null);
    const values = deviceLinkValues(state?.services?.find((service) => service.slug === slug), creds?.values || {});
    if (Object.keys(values).length && statuses === importDeploys) {
      importLinks = { ...importLinks, [slug]: values };
      renderImportIfShown();
    }
  } catch (error) {
    setFeedback({ kind: "failed", text: deployErrorText(error) });
  } finally {
    importDeploying.delete(slug);
  }
}
