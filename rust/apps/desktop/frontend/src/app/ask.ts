// The app's own question, in place of the browser's: that one does nothing in a macOS
// window, so a Remove button would look broken.
//
// The answer is a word, never true or false. A call that forgets to wait for it
// compares a promise with "yes", which does not compile and is never a yes.
import { focusHeading } from "../render/focus";
import { escapeHtml } from "../render/format";
import { ht } from "../render/i18n";

export type Answer = "yes" | "no";

let last: Promise<unknown> = Promise.resolve();

/** Asks and waits. Only a click on OK is a yes; two questions come one after the other. */
export function ask(message: string): Promise<Answer> {
  // A question that cannot be shown is a no, and the next one is still asked.
  const answer = last.then(() => show(message)).catch((): Answer => "no");
  last = answer;
  return answer;
}

function show(message: string): Promise<Answer> {
  return new Promise((resolve) => {
    const dialog = document.createElement("dialog");
    dialog.className = "question";
    dialog.setAttribute("aria-labelledby", "question-text");
    dialog.innerHTML = `
      <p id="question-text">${escapeHtml(message)}</p>
      <div class="question-actions">
        <button type="button" class="btn btn-ghost" data-answer="no" autofocus>${ht("mode.cancel")}</button>
        <button type="button" class="btn btn-primary" data-answer="yes">${ht("mode.ok")}</button>
      </div>`;
    const opener = document.activeElement;
    const finish = (answer: Answer) => {
      dialog.close(); // The browser puts the focus back on the opener,
      dialog.remove();
      // unless the page was drawn again meanwhile and has it no longer.
      if (opener && !opener.isConnected) focusHeading(document);
      resolve(answer);
    };
    dialog.querySelectorAll<HTMLButtonElement>("[data-answer]").forEach((button) => {
      button.addEventListener("click", () => finish(button.dataset.answer === "yes" ? "yes" : "no"));
    });
    // Closed in another way, with Escape for example: that is a no.
    dialog.addEventListener("close", () => finish("no"));
    document.body.appendChild(dialog);
    try {
      dialog.showModal();
    } catch {
      finish("no");
    }
  });
}
