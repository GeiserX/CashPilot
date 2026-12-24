// The Activity page: what each container's network traffic looked like.
import { DeleteActivityData, GetActivity, GetActivityDetail, RefreshActivityNetworks, SetActivityEnabled } from "../bridge/app";
import { ask } from "../app/ask";
import { drawPage, pageFoot, pageHead, renderPageError, send, topbar } from "../app/shell";
import { activeView, drewDocker, Reads, ReadsByName, state, visit } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { renderActivityPage } from "../render/activity";
import { ht, t } from "../render/i18n";
import type { ActivityDetail, ActivityView } from "../wails";

// The Activity page's window (1, 7 or 30 days) and its expanded rows, each with
// its detail once loaded (null while it loads).
let activityDays = 1;

// The page's reads. A window change, a switch or a delete ends the ones that run.
const pageReads = new Reads("activity");

// The reads of each row's detail. Closing the row ends them.
const rowReads = new ReadsByName("activity");
// The visit the open rows belong to. Opening the page again starts with closed rows.
let rowsOf = visit;

// The Activity view last drawn: a late detail answer redraws this one, never
// the older view its click came from.
let activityShown: ActivityView | null = null;
// The visit it was drawn in. A page that was left is not drawn from an older one.
let shownIn = visit;

let activityOpen: Record<string, ActivityDetail | null> = {};

function closeRows() {
  activityOpen = {};
  rowReads.end();
}

// A switch or a delete failed, so whether Activity is on is unknown until a read works.
let activityUnknown = false;

export async function renderActivity() {
  if (rowsOf !== visit) {
    rowsOf = visit;
    closeRows();
  }
  await pageReads.read(() => GetActivity(activityDays), (data) => {
    activityUnknown = false;
    drawActivity(data);
  }, (error) => {
    // The page goes on showing the days it has, and the next read asks for those.
    if (activityShown && shownIn === visit) activityDays = activityShown.days;
    renderPageError("activity", t("main.activity.title"), error);
    redrawActivity();
  });
}

function drawActivity(data: ActivityView) {
  if (!state || activeView !== "activity") return;
  activityShown = data;
  shownIn = visit;
  drewDocker(state.runtime);
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("activity", state)}
        <main class="page-content">
          ${pageHead(t("main.activity.title"))}
          ${renderActivityPage(data, activityOpen, state.runtime)}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `, wireActivity);
}

const activityFailed = (error: unknown) => showErrorToast({scope: "activity", error: String(error)});
// The actions answer with the 24-hour view: the page reads the window that was chosen.
const refreshActivity = () => { if (activeView === "activity") void renderActivity(); };

// Switches Activity or deletes its data. No row opens until that is done, and the reads
// that began before it no longer count.
function changeActivity(write: () => Promise<unknown>) {
  pageReads.end();
  void send(".activity-intro, [data-activity-expand]", write, refreshActivity, (error) => {
    activityFailed(error);
    activityUnknown = true;
    redrawActivity();
    refreshActivity();
  }, { readAgain: () => GetActivity(activityDays) });
}

// The same, when it takes the addresses away: the open rows leave the screen now.
function deleteActivity(write: () => Promise<unknown>, enabled?: boolean) {
  closeRows();
  if (activityShown) drawActivity({...activityShown, ...(enabled !== undefined && { enabled })});
  changeActivity(write);
}

function wireActivity(page: ParentNode) {
  if (activityUnknown) {
    const toggle = page.querySelector(".activity-switch");
    if (toggle) toggle.outerHTML = `<span role="status">${ht("runtime_state.attention.tag.unknown")} <button class="secondary compact-btn" data-activity-read>${ht("runtimepage.checkAgain")}</button></span>`;
    page.querySelector("[data-activity-read]")?.addEventListener("click", refreshActivity);
  }
  page.querySelector<HTMLInputElement>("#activity-toggle")?.addEventListener("change", (event) => {
    if ((event.target as HTMLInputElement).checked) changeActivity(() => SetActivityEnabled(true));
    // Off deletes the addresses.
    else deleteActivity(() => SetActivityEnabled(false), false);
  });
  page.querySelector<HTMLSelectElement>("#activity-days")?.addEventListener("change", (event) => {
    activityDays = Number((event.target as HTMLSelectElement).value) || 1;
    pageReads.end();
    closeRows();
    void renderActivity();
  });
  page.querySelector("#activity-delete")?.addEventListener("click", async () => {
    if ((await ask(t("main.activity.deleteConfirm"))) === "yes") deleteActivity(DeleteActivityData);
  });
  page.querySelector("#activity-networks")?.addEventListener("click", () => {
    showInfoToast({scope: "activity", message: t("main.activity.downloadingNetworks")});
    // A download, which can take minutes. It changes nothing else on the page.
    void send("#activity-networks", RefreshActivityNetworks, refreshActivity, activityFailed);
  });
  page.querySelectorAll<HTMLButtonElement>("[data-activity-expand]").forEach((button) => {
    button.addEventListener("click", () => {
      const name = button.dataset.activityExpand || "";
      if (Object.hasOwn(activityOpen, name)) {
        delete activityOpen[name];
        rowReads.of(name).end();
        redrawActivity();
        return;
      }
      activityOpen[name] = null;
      redrawActivity();
      void rowReads.of(name).read(() => GetActivityDetail(name, activityDays), (detail) => {
        activityOpen[name] = detail;
        redrawActivity();
      }, (error) => {
        delete activityOpen[name];
        activityFailed(error);
        redrawActivity();
      });
    });
  });
}

// Draw the Activity view again as it was last shown, after Docker changed.
export function redrawActivity() {
  if (activityShown && shownIn === visit) drawActivity(activityShown);
}
