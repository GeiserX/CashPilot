// The deploy consent question, which the wizard and Import both ask before a
// deploy that needs one.
import { adminConsentScreen } from "../render/deploy_consent";
import type { AdminStep } from "../wails";
import { root } from "./shell";

// True while panel is showing an active consent prompt waiting for a user click.
export function isConsentPanelActive(panel: Element | null | undefined): boolean {
  return panel instanceof HTMLElement && panel.dataset.consentActive === "true";
}

// A redraw or navigation can remove the screen while it waits for an answer.
export function askDeployConsent(panel: HTMLElement | null, name: string, step: AdminStep): Promise<boolean> {
  if (!panel?.isConnected) return Promise.resolve(false);
  return new Promise((resolve) => {
    const finish = (approved: boolean) => {
      delete panel.dataset.consentActive;
      observer.disconnect();
      resolve(approved);
    };
    const observer = new MutationObserver(() => {
      if (!panel.isConnected) finish(false);
    });
    observer.observe(root, { childList: true, subtree: true });
    panel.dataset.consentActive = "true";
    panel.innerHTML = adminConsentScreen(name, step);
    panel.scrollIntoView({ block: "nearest" });
    panel.querySelectorAll<HTMLButtonElement>("[data-deploy-consent]").forEach((button) => {
      button.addEventListener("click", () => finish(panel.isConnected && button.dataset.deployConsent === "go"), { once: true });
    });
    panel.querySelector<HTMLButtonElement>('[data-deploy-consent="go"]')?.focus();
  });
}
