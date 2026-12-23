// The Catalog page: every service there is to add, the filter and search, and the
// custom services the user defined.
import { DeleteCustomService, ListCustomServices, SaveCustomService } from "../bridge/app";
import { ask } from "../app/ask";
import { loadAppState, openWizard, render } from "../app/hooks";
import { capitalize, maybeResetScroll, pageFoot, pageHead, root, topbar, wireShellNav } from "../app/shell";
import { activeView, Reads, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { catalogFilterTabs, kindLabel, renderCatalogTable } from "../render/catalog";
import { wireCatalogRows } from "../render/catalog_open";
import { customDefinitionFrom, customEnvRow, keepsLiveEditor, renderCustomServicesSection } from "../render/custom";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import type { AppState, CustomEnv, CustomServiceView } from "../wails";

let catalogFilter = "all";

let catalogSearch = "";

// Custom services on the Catalog page: the list as last loaded (null before the first
// load), the one open in the editor ("new" for the add form), and a load failure.
let customViews: CustomServiceView[] | null = null;

let customEditing: CustomServiceView | "new" | null = null;

let customLoadError = "";

export function renderCatalog(current: AppState) {
  const services = (current.services || []).filter((service) => {
    const matchesCategory = catalogFilter === "all" || service.category === catalogFilter;
    const haystack = `${service.name} ${service.shortDescription} ${service.description}`.toLowerCase();
    return matchesCategory && haystack.includes(catalogSearch.toLowerCase());
  });
  const categories = catalogFilterTabs(current.services || []);
  // The open editor's typed values live only in the DOM. Search, the filter tabs and
  // any refresh redraw this page, so the live form is put back over the redrawn copy.
  const liveEditor = document.querySelector<HTMLFormElement>("[data-custom-editor]");
  root.innerHTML = `
    <div class="app-layout">
      <div class="main-content">
        ${topbar("catalog", current)}
        <main class="page-content">
          ${pageHead(t("main.catalog.title"))}
          ${renderCustomServicesSection(customViews, current.deployments || [], customEditing, customLoadError)}
          <div class="filter-bar">
            <div class="filter-tabs">
              ${categories.map((category) => `<button class="filter-tab ${catalogFilter === category ? "active" : ""}" data-filter="${category}">${escapeHtml(category === "all" ? t("main.catalog.all") : kindLabel(category) || capitalize(category))}</button>`).join("")}
            </div>
            <input class="catalog-search" id="catalog-search" type="search" placeholder="${ht("main.catalog.search")}" aria-label="${ht("main.catalog.search")}" value="${escapeHtml(catalogSearch)}" />
          </div>
          <section class="catalog-block">
            <div class="table-scroll">
              ${renderCatalogTable(services, current.deployments || [], current.outdatedServices, current)}
            </div>
            <p class="referral-note">${ht("main.catalog.referralNote")}</p>
          </section>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  wireShellNav();
  maybeResetScroll();
  document.querySelector<HTMLInputElement>("#catalog-search")?.addEventListener("input", (event) => {
    const input = event.target as HTMLInputElement;
    catalogSearch = input.value;
    const caret = input.selectionStart ?? catalogSearch.length;
    render();
    // render() replaces the page, input included: put the cursor back, or every
    // keystroke after the first lands nowhere.
    const next = document.querySelector<HTMLInputElement>("#catalog-search");
    next?.focus();
    next?.setSelectionRange(caret, caret);
  });
  document.querySelectorAll<HTMLButtonElement>("[data-filter]").forEach((button) => {
    button.addEventListener("click", () => {
      catalogFilter = button.dataset.filter || "all";
      render();
    });
  });
  document.querySelectorAll<HTMLButtonElement>("[data-service]").forEach((button) => {
    button.addEventListener("click", () => openWizard(button.dataset.service));
  });
  wireCatalogRows(document, (slug) => openWizard(slug));
  wireCustomServices();
  const freshEditor = document.querySelector<HTMLFormElement>("[data-custom-editor]");
  if (liveEditor && freshEditor && keepsLiveEditor(liveEditor.dataset.customEditor, freshEditor.dataset.customEditor)) {
    freshEditor.replaceWith(liveEditor);
  }
  if (customViews === null && !customLoadError) void loadCustomViews();
}

// The list is read when the page opens, and again after a save or a removal.
const customReads = new Reads();

/** False when a newer read took over. */
async function readCustomViews(): Promise<boolean> {
  const read = await customReads.ask(ListCustomServices);
  if (!read) return false;
  customViews = read.value;
  customLoadError = "";
  return true;
}

async function loadCustomViews() {
  try {
    if (!await readCustomViews()) return;
  } catch (error) {
    customViews = [];
    customLoadError = t("main.custom.loadFailed", {error: String(error)});
  }
  if (activeView === "catalog") render();
}

// The custom-service list and editor above the catalog. The editor's typed values
// live only in the DOM until Save; renderCatalog carries the live form over a redraw.
function wireCustomServices() {
  document.querySelector<HTMLButtonElement>("[data-custom-new]")?.addEventListener("click", () => {
    customEditing = "new";
    render();
  });
  document.querySelectorAll<HTMLButtonElement>("[data-custom-edit]").forEach((button) => {
    button.addEventListener("click", () => {
      customEditing = customViews?.find((view) => view.slug === button.dataset.customEdit) || null;
      render();
    });
  });
  document.querySelectorAll<HTMLButtonElement>("[data-custom-delete]").forEach((button) => {
    button.addEventListener("click", () => void deleteCustomService(button.dataset.customDelete || ""));
  });
  const editor = document.querySelector<HTMLFormElement>("[data-custom-editor]");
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
  editor.querySelector("[data-custom-cancel]")?.addEventListener("click", () => {
    customEditing = null;
    render();
  });
  editor.querySelector("[data-custom-save]")?.addEventListener("click", () => void saveCustomService(editor));
}

async function saveCustomService(editor: HTMLFormElement) {
  const output = editor.querySelector<HTMLPreElement>("[data-custom-output]");
  const fields: Record<string, string> = {};
  editor.querySelectorAll<HTMLInputElement>("[data-custom-field]").forEach((input) => {
    fields[input.dataset.customField || ""] = input.value;
  });
  const rows: CustomEnv[] = [...editor.querySelectorAll<HTMLElement>("[data-custom-env-row]")].map((row) => ({
    key: row.querySelector<HTMLInputElement>("[data-custom-env-key]")?.value || "",
    value: row.querySelector<HTMLInputElement>("[data-custom-env-value]")?.value || "",
    secret: Boolean(row.querySelector<HTMLInputElement>("[data-custom-env-secret]")?.checked),
  }));
  try {
    const saved = await SaveCustomService(editor.dataset.customEditor || "", customDefinitionFrom(fields, rows));
    // From here the service exists: if the refresh below fails, a retry from this
    // form must update it, not add a second one.
    editor.dataset.customEditor = saved.slug;
    customEditing = saved;
    await readCustomViews();
    await loadAppState();
    customEditing = null;
    render();
    const deployed = state?.deployments?.some((dep) => dep.slug === saved.slug);
    showInfoToast({scope: "custom service", message: `${t("main.custom.saved", {name: saved.name})}${saved.warnings?.length ? ` ${saved.warnings.join(" ")}` : ""}${deployed ? ` ${t("main.custom.redeployToApply")}` : ""}`});
  } catch (error) {
    if (output) output.textContent = String(error);
  }
}

async function deleteCustomService(slug: string) {
  const view = customViews?.find((item) => item.slug === slug);
  if (!view) return;
  const question = view.volume
    ? t("main.custom.deleteConfirmVolume", {name: view.name, volume: view.volume})
    : t("main.custom.deleteConfirm", {name: view.name});
  if ((await ask(question)) !== "yes") return;
  try {
    await DeleteCustomService(slug);
    showInfoToast({ scope: "custom service", message: t("main.custom.deleted", { name: view.name }) });
    await readCustomViews();
    await loadAppState();
    render();
  } catch (error) {
    showErrorToast({scope: "custom service", error: String(error)});
  }
}
