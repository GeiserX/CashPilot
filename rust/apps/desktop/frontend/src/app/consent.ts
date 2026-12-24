// Session consent: the Accept and Withdraw buttons of every screen that shows
// them, behind one queue, so answers reach Rust in order.
import { AcceptSessionRisk, RevokeSessionRisk } from "../bridge/app";
import { ask } from "./ask";
import { tracksBalance } from "../render/actions";
import { t } from "../render/i18n";
import { renderSessionConsentCard, renderSessionSlot } from "../render/session";
import { oneAtATime, wireSessionConsent as wireSessionConsentGate } from "../render/session_wire";
import type { SessionConsent } from "../wails";
import { loadAppState } from "./hooks";
import { send, showLocks } from "./shell";
import { setState, state } from "./store";
import { showErrorToast } from "./toast";

// The desktop-app risk disclosure (render/session.ts). The tickbox gate itself is in
// render/session_wire.ts. Accept and Withdraw record the choice in the config, then
// redraw only that app's slot and the Settings card, never the whole page, which
// would drop credentials typed in the other cards but not saved yet.
export function wireSessionConsent(scope: ParentNode) {
  wireSessionConsentGate(scope, {
    accept: (slug, textVersion) => changeConsent(slug, () => AcceptSessionRisk(slug, textVersion)),
    revoke: async (slug) => {
      const name = state?.services.find((svc) => svc.slug === slug)?.name || slug;
      if ((await ask(t("main.consent.withdrawConfirm", {name}))) === "yes") changeConsent(slug, () => RevokeSessionRisk(slug));
    },
  });
}

// Accept and Withdraw run one after the other (render/session_wire.ts, oneAtATime).
const queue = oneAtATime();

function changeConsent(slug: string, write: () => Promise<Record<string, SessionConsent> | null>) {
  void send(`[data-session-slot="${slug}"], [data-session-consent="${slug}"]`,
    () => new Promise<Record<string, SessionConsent> | null>((resolve, reject) => void queue(() => write().then(resolve, reject))),
    (consents) => applySessionConsents(consents, slug),
    (error) => showErrorToast({scope: "consent", error: String(error)}), {readAgain: async () => {
      await loadAppState();
      applySessionConsents(state?.config.sessionConsent ?? null, slug);
    }});
}

function applySessionConsents(consents: Record<string, SessionConsent> | null, slug: string) {
  if (state) setState({...state, config: {...state.config, sessionConsent: consents}});
  const service = state?.services.find((svc) => svc.slug === slug);
  const slot = document.querySelector<HTMLElement>(`[data-session-slot="${CSS.escape(slug)}"]`);
  if (slot && service) {
    slot.innerHTML = renderSessionSlot(service, consents?.[slug], false, tracksBalance(slug, state?.balanceReaders, Boolean(state?.pairing)));
    wireSessionConsent(slot);
  }
  const card = document.querySelector<HTMLElement>("[data-session-consent-card]");
  if (card) {
    card.insertAdjacentHTML("afterend", renderSessionConsentCard(consents, state?.services));
    const fresh = card.nextElementSibling;
    card.remove();
    if (fresh) wireSessionConsent(fresh);
  }
  // Another choice that is still being sent stays locked in the new markup.
  showLocks();
}
