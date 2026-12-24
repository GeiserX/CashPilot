// The copy buttons of a wallet's address and seed phrase, on the dashboard and in
// the wizard's new-wallet panel.
import { flashCopied } from "../render/copy";
import { showErrorToast } from "./toast";

export function wireWalletCopy(scope: ParentNode) {
  scope.querySelectorAll<HTMLButtonElement>("[data-wallet-copy]").forEach((button) => {
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(button.dataset.walletCopy || "");
        flashCopied(button);
      } catch (error) {
        showErrorToast({scope: "clipboard", error: String(error)});
      }
    });
  });
}
