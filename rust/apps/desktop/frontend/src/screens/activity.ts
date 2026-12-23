// The Activity page: what each container's network traffic looked like.
import { DeleteActivityData, GetActivity, GetActivityDetail, RefreshActivityNetworks, SetActivityEnabled } from "../bridge/app";
import { ask } from "../app/ask";
import { maybeResetScroll, pageFoot, pageHead, renderNotReady, root, topbar, wireShellNav } from "../app/shell";
import { activeView, drewDocker, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { renderActivityPage } from "../render/activity";
import { t } from "../render/i18n";
import type { ActivityDetail, ActivityView } from "../wails";

// The Activity page's window (1, 7 or 30 days) and its expanded rows, each with
// its detail once loaded (null while it loads).
let activityDays = 1;

// Moves on with every window change, switch or delete, so a page answer that
// arrives after a newer one is dropped instead of drawn over it.
let activityRequest = 0;

// Moves on with every page fetch, so of two fetches in one generation only the
// newer one is drawn.
let activityPage = 0;

// The Activity view last drawn: a late detail answer redraws this one, never
// the older view its click came from.
let activityShown: ActivityView | null = null;

let activityOpen: Record<string, ActivityDetail | null> = {};

// Deletes still running (switch-off or Delete data): rows do not open meanwhile.
let activityDeleting = 0;

export async function renderActivity(view?: ActivityView) {
  const request = activityRequest;
  const page = view ? activityPage : ++activityPage;
  let data: ActivityView;
  try {
    data = view || (await GetActivity(activityDays));
  } catch (error) {
    if (page !== activityPage || request !== activityRequest || activeView !== "activity") return;
    if (renderNotReady("activity", t("main.activity.title"), error)) return;
    showErrorToast({scope: "activity", error: String(error)});
    return;
  }
  if (!state || page !== activityPage || activeView !== "activity" || request !== activityRequest) return;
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
    activityRequest++;
    if (on) {
      void run(() => SetActivityEnabled(on));
      return;
    }
    // Off deletes the addresses: drop the open rows' copies, refuse to open a
    // row until the delete is done, then drop anything opened meanwhile.
    activityOpen = {};
    activityDeleting++;
    // Take the open rows' addresses off the screen now, not when the delete returns.
    void renderActivity({...data, enabled: false});
    void run(() => SetActivityEnabled(on)).finally(() => {
      activityDeleting--;
      activityOpen = {};
    });
  });
  document.querySelector<HTMLSelectElement>("#activity-days")?.addEventListener("change", (event) => {
    activityDays = Number((event.target as HTMLSelectElement).value) || 1;
    activityRequest++;
    activityOpen = {};
    void renderActivity();
  });
  document.querySelector("#activity-delete")?.addEventListener("click", async () => {
    if ((await ask(t("main.activity.deleteConfirm"))) !== "yes") return;
    activityRequest++;
    activityOpen = {};
    // As on switch-off: no row opens until the delete is done, and the open
    // rows' addresses leave the screen now.
    activityDeleting++;
    void renderActivity(data);
    void run(() => DeleteActivityData()).finally(() => {
      activityDeleting--;
      activityOpen = {};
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
        void renderActivity(data);
        return;
      }
      const open = activityOpen;
      open[name] = null;
      void renderActivity(data);
      let detail: ActivityDetail;
      try {
        detail = await GetActivityDetail(name, activityDays);
      } catch (error) {
        if (open !== activityOpen || open[name] !== null) return;
        delete open[name];
        showErrorToast({scope: "activity", error: String(error)});
        if (activeView === "activity" && activityShown) void renderActivity(activityShown);
        return;
      }
      // The window changed, the data was deleted or the row was closed meanwhile:
      // this answer belongs to a page that is gone.
      if (open !== activityOpen || open[name] !== null) return;
      open[name] = detail;
      // Redraw the newest view, not the one this click came from.
      if (activeView === "activity" && activityShown) void renderActivity(activityShown);
    });
  });
}

// Draw the Activity view again as it was last shown, after Docker changed.
export function redrawActivity() {
  if (activityShown) void renderActivity(activityShown);
}
