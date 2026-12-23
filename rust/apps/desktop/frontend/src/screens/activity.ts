// The Activity page: what each container's network traffic looked like.
import { DeleteActivityData, GetActivity, GetActivityDetail, RefreshActivityNetworks, SetActivityEnabled } from "../bridge/app";
import { ask } from "../app/ask";
import { maybeResetScroll, pageFoot, pageHead, renderNotReady, root, topbar, wireShellNav } from "../app/shell";
import { activeView, drewDocker, Reads, ReadsByName, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { renderActivityPage } from "../render/activity";
import { t } from "../render/i18n";
import type { ActivityDetail, ActivityView } from "../wails";

// The Activity page's window (1, 7 or 30 days) and its expanded rows, each with
// its detail once loaded (null while it loads).
let activityDays = 1;

// The page's reads. A window change, a switch or a delete ends the ones that run.
const pageReads = new Reads();

// The reads of each row's detail. Closing the row ends them.
const rowReads = new ReadsByName();

// The Activity view last drawn: a late detail answer redraws this one, never
// the older view its click came from.
let activityShown: ActivityView | null = null;

let activityOpen: Record<string, ActivityDetail | null> = {};

function closeRows() {
  activityOpen = {};
  rowReads.end();
}

// Deletes still running (switch-off or Delete data): rows do not open meanwhile.
let activityDeleting = 0;

export async function renderActivity(view?: ActivityView) {
  let data: ActivityView;
  if (view) data = view;
  else {
    try {
      const read = await pageReads.ask(() => GetActivity(activityDays));
      if (!read) return;
      data = read.value;
    } catch (error) {
      if (activeView !== "activity" || renderNotReady("activity", t("main.activity.title"), error)) return;
      showErrorToast({scope: "activity", error: String(error)});
      return;
    }
  }
  if (!state || activeView !== "activity") return;
  activityShown = data;
  drewDocker(state.runtime);
  root.innerHTML = `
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
  `;
  wireShellNav();
  maybeResetScroll();
  // The actions answer with the 24-hour view; render the window the owner chose.
  const run = async (action: () => Promise<ActivityView>) => {
    try {
      await action();
      await renderActivity();
    } catch (error) {
      showErrorToast({scope: "activity", error: String(error)});
      void renderActivity();
    }
  };
  document.querySelector<HTMLInputElement>("#activity-toggle")?.addEventListener("change", (event) => {
    const on = (event.target as HTMLInputElement).checked;
    pageReads.end();
    if (on) {
      void run(() => SetActivityEnabled(on));
      return;
    }
    // Off deletes the addresses: drop the open rows' copies, refuse to open a
    // row until the delete is done, then drop anything opened meanwhile.
    closeRows();
    activityDeleting++;
    // Take the open rows' addresses off the screen now, not when the delete returns.
    void renderActivity({...data, enabled: false});
    void run(() => SetActivityEnabled(on)).finally(() => {
      activityDeleting--;
      closeRows();
    });
  });
  document.querySelector<HTMLSelectElement>("#activity-days")?.addEventListener("change", (event) => {
    activityDays = Number((event.target as HTMLSelectElement).value) || 1;
    pageReads.end();
    closeRows();
    void renderActivity();
  });
  document.querySelector("#activity-delete")?.addEventListener("click", async () => {
    if ((await ask(t("main.activity.deleteConfirm"))) !== "yes") return;
    pageReads.end();
    closeRows();
    // As on switch-off: no row opens until the delete is done, and the open
    // rows' addresses leave the screen now.
    activityDeleting++;
    void renderActivity(data);
    void run(() => DeleteActivityData()).finally(() => {
      activityDeleting--;
      closeRows();
    });
  });
  document.querySelector("#activity-networks")?.addEventListener("click", () => {
    showInfoToast({scope: "activity", message: t("main.activity.downloadingNetworks")});
    void run(() => RefreshActivityNetworks());
  });
  document.querySelectorAll<HTMLButtonElement>("[data-activity-expand]").forEach((button) => {
    button.addEventListener("click", async () => {
      const name = button.dataset.activityExpand || "";
      if (activityDeleting > 0) return;
      if (Object.hasOwn(activityOpen, name)) {
        delete activityOpen[name];
        rowReads.of(name).end();
        void renderActivity(data);
        return;
      }
      activityOpen[name] = null;
      void renderActivity(data);
      try {
        // Null: the window changed, the data was deleted, or the row was closed. This
        // answer belongs to a row that is gone, also when the same one is open again.
        const detail = await rowReads.of(name).ask(() => GetActivityDetail(name, activityDays));
        if (!detail) return;
        activityOpen[name] = detail.value;
      } catch (error) {
        delete activityOpen[name];
        if (activeView === "activity") showErrorToast({scope: "activity", error: String(error)});
      }
      // Redraw the newest view, not the one this click came from.
      if (activeView === "activity" && activityShown) void renderActivity(activityShown);
    });
  });
}

// Draw the Activity view again as it was last shown, after Docker changed.
export function redrawActivity() {
  if (activityShown) void renderActivity(activityShown);
}
