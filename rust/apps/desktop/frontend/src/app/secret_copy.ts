// The Copy buttons of a saved key, in Settings and on Fleet. Rust copies the key, and the
// message says how long it stays in the clipboard.
import { CopySecret } from "../bridge/app";
import { flashCopied } from "../render/copy";
import { t } from "../render/i18n";
import type { SecretName } from "../wails";
import { showErrorToast, showInfoToast } from "./toast";

export async function copySecret(name: SecretName, button: HTMLElement) {
  try {
    const answer = await CopySecret(name);
    flashCopied(button);
    showInfoToast({ scope: "clipboard", message: answer === "copied" ? t("copy.secret.copied") : t("copy.secret.notMarked") });
  } catch (error) {
    showErrorToast({ scope: "clipboard", error: String(error) });
  }
}
