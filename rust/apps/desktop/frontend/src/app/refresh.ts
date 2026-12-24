// Read the deployments and the state again, then draw: what an action on a
// service does when it finishes.
import { lacks, RefreshDeployments } from "../bridge/app";
import { loadAppState, render } from "./hooks";
import { state } from "./store";

export async function refreshState(manual = false) {
  if (!state) return;
  // The backend reads the runtime again; the full read after it carries each
  // deployment's live status. This answer is older than that read, so it never
  // replaces it: a recovered service was drawn as still restarting. An explicit
  // Refresh still needs the backend to answer; an automatic redraw goes on. A version
  // that cannot look at the runtime reads again what is stored.
  let refreshError: unknown = null;
  let hasError = false;
  if (!lacks(RefreshDeployments)) await RefreshDeployments().catch((error) => {
    if (manual) {
      refreshError = error;
      hasError = true;
    }
  });
  if (hasError) {
    // Still read app state so the UI reflects an unavailable runtime before
    // propagating the reconciliation error for the toast.
    await loadAppState().catch(() => undefined);
    render();
    throw refreshError;
  }
  await loadAppState();
  render();
}
