// The Catalog page: every service there is to add, the filter and search, and the
// custom services the user defined.
import { DeleteCustomService, DeployService, ListCustomServices, SaveCustomService, lacks } from "../bridge/app";
import { ask } from "../app/ask";
import { loadAppState, openWizard, render } from "../app/hooks";
import { capitalize, closeForm, drawPage, pageFoot, pageHead, send, topbar } from "../app/shell";
import { activeView, Reads, state, visit } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { catalogFilterTabs, kindLabel, renderCatalogTable } from "../render/catalog";
import { wireCatalogRows } from "../render/catalog_open";
import { customDefinitionFrom, customEnvRow, renderCustomServicesSection } from "../render/custom";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import { notReady, notReadyLine } from "../render/not_ready";
import type { AppState, CustomEnv, CustomServiceView } from "../wails";

let catalogFilter = "all";

let catalogSearch = "";

// Custom services on the Catalog page: the list as last loaded (null before the first
// load), the one open in the editor ("new" for the add form), and a load failure.
let customViews: CustomServiceView[] | null = null;

let customEditing: CustomServiceView | "new" | null = null;

let customLoadError = "";

// The visit the page was drawn in. Opening it again closes the editor, whose typed values
// went with the page, and reads the list again, also after a read that failed.
let catalogOf = -1;

export function renderCatalog(current: AppState) {
  const opened = catalogOf !== visit;
  if (opened) {
    catalogOf = visit;
    customEditing = null;
  }
  const services = (current.services || []).filter((service) => {
    const matchesCategory = catalogFilter === "all" || service.category === catalogFilter;
    const haystack = `${service.name} ${service.shortDescription} ${service.description}`.toLowerCase();
    return matchesCategory && haystack.includes(catalogSearch.toLowerCase());
  });
  const categories = catalogFilterTabs(current.services || []);
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("catalog", current)}
        <main class="page-content">
          ${pageHead(t("main.catalog.title"))}
          ${renderCustomServicesSection(customViews, current.deployments || [], customEditing, customLoadError, lacks(ListCustomServices))}
          ${notReady(current, "services") ? notReadyLine() : `<div class="filter-bar">
            <div class="filter-tabs">
              ${categories.map((category) => `<button class="filter-tab ${catalogFilter === category ? "active" : ""}" data-filter="${category}">${escapeHtml(category === "all" ? t("main.catalog.all") : kindLabel(category) || capitalize(category))}</button>`).join("")}
            </div>
            <input class="catalog-search" id="catalog-search" type="search" placeholder="${ht("main.catalog.search")}" aria-label="${ht("main.catalog.search")}" value="${escapeHtml(catalogSearch)}" />
          </div>
          <section class="catalog-block">
            <div class="table-scroll">
              ${renderCatalogTable(services, current.deployments || [], current.outdatedServices, current, !lacks(DeployService))}
            </div>
            <p class="referral-note">${ht("main.catalog.referralNote")}</p>
          </section>`}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `, wireCatalog);
  if (!lacks(ListCustomServices) && (opened || customViews === null)) loadCustomViews();
}

function wireCatalog(page: ParentNode) {
  page.querySelector<HTMLInputElement>("#catalog-search")?.addEventListener("input", (event) => {
    catalogSearch = (event.target as HTMLInputElement).value;
    render();
  });
  page.querySelectorAll<HTMLButtonElement>("[data-filter]").forEach((button) => {
    button.addEventListener("click", () => {
      catalogFilter = button.dataset.filter || "all";
      render();
    });
  });
  page.querySelectorAll<HTMLButtonElement>("[data-service]").forEach((button) => {
    button.addEventListener("click", () => openWizard(button.dataset.service));
  });
  wireCatalogRows(page, (slug) => openWizard(slug));
  wireCustomServices(page);
}

// The list is read when the page opens, and again after a save or a removal.
const customReads = new Reads("catalog");

function takeCustomViews(views: typeof customViews) {
  customViews = views ?? [];
  customLoadError = "";
  // The service of the open editor is gone, and its editor with it.
  const edited = customEditing;
  if (edited && edited !== "new" && !customViews.some((view) => view.slug === edited.slug)) customEditing = null;
}

// What a save or a removal without an answer came to: the list, and the services.
async function readCustomAgain() {
  const counts = customReads.begin();
  const [views] = await Promise.all([ListCustomServices(), loadAppState()]);
  if (counts()) takeCustomViews(views);
}

function loadCustomViews() {
  void customReads.read(ListCustomServices, (views) => {
    takeCustomViews(views);
    render();
  }, (error) => {
    // A list that was read before stays.
    customViews ??= [];
    customLoadError = t("main.custom.loadFailed", {error: String(error)});
    render();
  });
}

// After a change: the list, and the state with the deployments of the services.
async function refreshCustom() {
  if (activeView === "catalog") render();
  loadCustomViews();
  await loadAppState().catch(customFailed);
  if (activeView === "catalog") render();
}

const customFailed = (error: unknown) => showErrorToast({scope: "custom service", error: String(error)});

// The custom-service list and editor above the catalog. One editor is open at a time, and
// one that is being saved stays until that is done.
function wireCustomServices(page: ParentNode) {
  const edit = (view: typeof customEditing) => {
    if (document.querySelector("[data-custom-editor][inert]")) return;
    closeForm("[data-custom-editor]");
    customEditing = view;
    render();
  };
  page.querySelector<HTMLButtonElement>("[data-custom-new]")?.addEventListener("click", () => edit("new"));
  page.querySelectorAll<HTMLButtonElement>("[data-custom-edit]").forEach((button) => {
    button.addEventListener("click", () => edit(customViews?.find((view) => view.slug === button.dataset.customEdit) || null));
  });
  page.querySelectorAll<HTMLButtonElement>("[data-custom-delete]").forEach((button) => {
    button.addEventListener("click", () => deleteCustomService(button.dataset.customDelete || ""));
  });
  const editor = page.querySelector<HTMLFormElement>("[data-custom-editor]");
  if (!editor) return;
  const wireRow = (row: HTMLElement) => {
    row.querySelector("[data-custom-env-remove]")?.addEventListener("click", () => row.remove());
    const secret = row.querySelector<HTMLInputElement>("[data-custom-env-secret]");
    const value = row.querySelector<HTMLInputElement>("[data-custom-env-value]");
    secret?.addEventListener("change", () => {
      if (value) value.type = secret.checked ? "password" : "text";
    });
  };
  editor.querySelectorAll<HTMLElement>("[data-custom-env-row]").forEach(wireRow);
  editor.querySelector("[data-custom-env-add]")?.addEventListener("click", () => {
    const list = editor.querySelector<HTMLElement>("[data-custom-env]");
    if (!list) return;
    list.insertAdjacentHTML("beforeend", customEnvRow());
    const rows = list.querySelectorAll<HTMLElement>("[data-custom-env-row]");
    wireRow(rows[rows.length - 1]);
  });
  editor.querySelector("[data-custom-cancel]")?.addEventListener("click", () => edit(null));
  editor.querySelector("[data-custom-save]")?.addEventListener("click", () => saveCustomService(editor));
}

// What the editor holds: its fields and its rows of variables.
function readCustomEditor(editor: HTMLFormElement) {
  const fields: Record<string, string> = {};
  editor.querySelectorAll<HTMLInputElement>("[data-custom-field]").forEach((input) => {
    fields[input.dataset.customField || ""] = input.value;
  });
  const rows: CustomEnv[] = [...editor.querySelectorAll<HTMLElement>("[data-custom-env-row]")].map((row) => ({
    key: row.querySelector<HTMLInputElement>("[data-custom-env-key]")?.value || "",
    value: row.querySelector<HTMLInputElement>("[data-custom-env-value]")?.value || "",
    secret: Boolean(row.querySelector<HTMLInputElement>("[data-custom-env-secret]")?.checked),
  }));
  return { fields, rows };
}

// The editor of a service, by its slug. That of a new one has none.
const editorOf = (slug: string) => `[data-custom-editor="${slug}"]`;

function saveCustomService(editor: HTMLFormElement) {
  const slug = editor.dataset.customEditor || "";
  const { fields, rows } = readCustomEditor(editor);
  const output = () => document.querySelector<HTMLPreElement>(`${editorOf(slug)} [data-custom-output]`);
  void send(editorOf(slug), () => SaveCustomService(slug, customDefinitionFrom(fields, rows)), (saved) => {
    const known = customViews?.some((view) => view.slug === saved.slug);
    // In the list at once: the editor can be opened again before the list is read.
    customViews = known ? customViews!.map((view) => (view.slug === saved.slug ? saved : view)) : [...(customViews ?? []), saved];
    // After the page was left and opened again, another editor can be open.
    if (document.querySelector(editorOf(slug))) {
      closeForm(editorOf(slug));
      customEditing = null;
    }
    const deployed = state?.deployments?.some((dep) => dep.slug === saved.slug);
    showInfoToast({scope: "custom service", message: `${t("main.custom.saved", {name: saved.name})}${saved.warnings?.length ? ` ${saved.warnings.join(" ")}` : ""}${deployed ? ` ${t("main.custom.redeployToApply")}` : ""}`});
    return refreshCustom();
  }, (error) => {
    const shown = output();
    if (shown) shown.textContent = String(error);
    else customFailed(error);
  }, { readAgain: readCustomAgain });
}

async function deleteCustomService(slug: string) {
  const view = customViews?.find((item) => item.slug === slug);
  if (!view) return;
  const question = view.volume
    ? t("main.custom.deleteConfirmVolume", {name: view.name, volume: view.volume})
    : t("main.custom.deleteConfirm", {name: view.name});
  if ((await ask(question)) !== "yes") return;
  void send(`[data-custom-delete="${slug}"], [data-custom-edit="${slug}"], .custom-services [data-service="${slug}"], ${editorOf(slug)}`, () => DeleteCustomService(slug), () => {
    customViews = customViews?.filter((item) => item.slug !== slug) ?? null;
    if (document.querySelector(editorOf(slug))) {
      closeForm(editorOf(slug));
      customEditing = null;
    }
    showInfoToast({ scope: "custom service", message: t("main.custom.deleted", { name: view.name }) });
    return refreshCustom();
  }, customFailed, { readAgain: readCustomAgain });
}
