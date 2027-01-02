// Settings > Import: read another tool's configuration, show what it would add,
// save it, and deploy what it found.
import { ApplyImport, DeployAdminStep, DeployService, DeployServiceWithAdminApproval, GetCredentials, PreflightService, PreviewImport, lacks, orWithout } from "../bridge/app";
import { ask } from "../app/ask";
import { askDeployConsent } from "../app/deploy_consent";
import { loadAppState } from "../app/hooks";
import { closeForm, drawPage, pageFoot, pageHead, send, topbar } from "../app/shell";
import { activeView, drewDocker, Reads, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { cancelledText, deployErrorText, type DeployFeedback, runCheckedDeploy } from "../render/deploy_consent";
import { deviceLinkText, deviceLinkValues } from "../render/details";
import { useStateOf } from "../render/domain";
import { serviceFormFields } from "../render/fields";
import { ht, t } from "../render/i18n";
import { IMPORT_MAX_BYTES, IMPORT_MAX_FILES, importChoices, importFilesProblem, renderImportInput, renderImportPreview, renderImportSaved } from "../render/importer";
import { lacksLine } from "../render/not_ready";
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

// Another preview, or a change to what a preview would send, ends the one that runs: its
// answer would replace the text with rows that do not come from it.
const previewReads = new Reads("import");

// The import page: the files go to PreviewImport for a dry run, the ticked rows to
// ApplyImport, and each saved service deploys through the normal DeployService.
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
  drewDocker(current.runtime);
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("settings", current)}
        <main class="page-content">
          ${pageHead(t("main.import.title"), `<button class="compact-btn" data-view="settings">${ht("main.import.backToSettings")}</button>`)}
          ${lacks(PreviewImport) ? lacksLine(lacks(PreviewImport)) : renderImportInput(importSource)}
          ${importPreview ? renderImportPreview(importPreview) : ""}
          ${importResult && importResult.saved.length ? renderImportSaved(importResult, importPreview, importDeployed, importLinkTexts(current), importDeploys, importWaitsForDocker(current), current.services || []) : ""}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `, wireImport);
}

function wireImport(page: ParentNode) {
  page.querySelector<HTMLSelectElement>("#import-source")?.addEventListener("change", (event) => {
    importSource = (event.target as HTMLSelectElement).value;
  });
  // A change to what is checked, or to the rows that its answer would replace.
  page.querySelectorAll("#import-source, #import-paste, #import-files, .import-pick, .import-extra").forEach((field) => {
    for (const type of ["input", "change"]) field.addEventListener(type, () => previewReads.end());
  });
  page.querySelector("#import-preview-btn")?.addEventListener("click", () => void runImportPreview());
  page.querySelector("#import-apply-btn")?.addEventListener("click", runImportApply);
  page.querySelectorAll<HTMLButtonElement>("[data-import-deploy]").forEach((button) => {
    button.addEventListener("click", () => runImportDeploy(button.dataset.importDeploy || ""));
  });
}

// What was found, and what the deploys of the services saved before it said.
function setImportResult(next: ImportResult | null) {
  importResult = next;
  importDeployed = [];
  importLinks = {};
  importDeploys = {};
  closeForm("[data-import-deploy-panel], [data-third-party-ack]");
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
  // The page that was left and opened again has an empty file picker, so a second
  // preview (another tool picked, say) reuses the files last previewed.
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
    if (counts()) showErrorToast({ scope: "import", error: error instanceof Error ? error.message : String(error) });
    return;
  }
  if (!counts()) return;
  try {
    const preview = await PreviewImport({ source: importSource, files });
    if (!counts()) return;
    importRequest = { source: preview.source, files };
    importPreview = preview;
    setImportResult(null);
    closeForm("#import-preview");
    renderImportIfShown();
  } catch (error) {
    if (counts()) showErrorToast({ scope: "import", error: String(error) });
  }
}

function runImportApply() {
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
  const request = importRequest;
  const setUp = (preview: ImportPreview | null) => slugs.every((slug) => preview?.rows.some((row) => row.slug === slug && row.existing?.configured));
  const before = setUp(importPreview);
  // The rows that are sent stay: a check that still runs would replace them.
  previewReads.end();
  const readAgain = async () => {
    const [preview] = await Promise.all([PreviewImport(request), loadAppState()]);
    if (request === importRequest) importPreview = preview;
  };
  void send("#import-preview, #import-preview-btn", () => ApplyImport({ ...request, slugs, extra }), async (result) => {
    // A newer preview took over: the result belongs to rows that are gone.
    if (request === importRequest) {
      setImportResult(result);
      // As after Check again: what was typed in the rows is done, and the saved ones say so.
      closeForm("#import-preview");
      importPreview = importPreview && { ...importPreview, rows: importPreview.rows.map((row) =>
        (result.saved.includes(row.slug) ? { ...row, existing: { ...row.existing, configured: true } } : row)) };
    }
    showInfoToast({ scope: "import", message: t("main.import.saved", {n: result.saved.length}) });
    renderImportIfShown();
    await loadAppState().catch(importFailed);
    renderImportIfShown();
  }, async (error) => {
    importFailed(error);
    // Each app is saved by itself, so the ones before the one that failed are set up now.
    await readAgain().catch(importFailed);
    renderImportIfShown();
  }, { readAgain, stored: () => {
    // The rows were saved: what was typed in them is done.
    if (setUp(importPreview) && !before) closeForm("#import-preview");
  } });
}

const importFailed = (error: unknown) => showErrorToast({ scope: "import", error: String(error) });

function importLinkTexts(current: AppState): Record<string, string> {
  return Object.fromEntries(Object.entries(importLinks).map(([slug, values]) => [slug, deviceLinkText(
    current.services?.find((service) => service.slug === slug), values,
    current.addedDevices?.[slug] || "", current.retryingDevices?.[slug] || "", useStateOf(current, slug),
  )]).filter(([, text]) => text));
}

function runImportDeploy(slug: string) {
  const statuses = importDeploys;
  void send(`[data-import-deploy="${slug}"], [data-third-party-ack="${slug}"]`, () => deployImported(slug, statuses), async (deployed) => {
    if (!deployed) return;
    closeForm(`[data-third-party-ack="${slug}"]`);
    renderImportIfShown();
    await loadAppState().catch(() => {});
    const creds = await GetCredentials(slug).catch(() => null);
    const values = deviceLinkValues(state?.services?.find((service) => service.slug === slug), creds?.values || {});
    if (Object.keys(values).length && statuses === importDeploys) importLinks = { ...importLinks, [slug]: values };
    renderImportIfShown();
  }, importFailed);
}

// Deploys one saved service. True when it runs and its list is still the one on the page.
async function deployImported(slug: string, statuses: typeof importDeploys): Promise<boolean> {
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
    if (statuses !== importDeploys || activeView !== "import") return false;
    const gap = state && localDockerGap(service, state.runtime);
    if (gap) {
      setFeedback({ kind: "failed", text: gap });
      return false;
    }
    const outcome = await runCheckedDeploy(fields, saved.values, true, t("main.deploy.deploying", {name}), {
      confirmReplace: (message) => {
        return ask(report?.summary ? `${message}\n\n${report.summary}` : message);
      },
      adminStep: () => DeployAdminStep(slug),
      askConsent: (step) => {
        if (statuses !== importDeploys) return Promise.resolve(false);
        const panel = document.querySelector<HTMLElement>(`[data-import-deploy-panel="${CSS.escape(slug)}"]`);
        return askDeployConsent(panel, name, step);
      },
      say: (kind, text) => setFeedback({ kind, text }),
      deploy: async (approval) => {
        if (approval) await DeployServiceWithAdminApproval(slug, {}, null, null, null, approval);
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
    else if (outcome.kind === "cancelled") setFeedback({ kind: "cancelled", text: cancelledText(outcome.stepKind) });
    return outcome.kind === "done" && outcome.answer.kind === "ok" && statuses === importDeploys;
  } catch (error) {
    setFeedback({ kind: "failed", text: deployErrorText(error) });
    return false;
  }
}
