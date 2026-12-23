// Session consent: the Accept and Withdraw buttons of every screen that shows
// them, behind one queue, so answers reach Rust in order.
import { AcceptSessionRisk, RevokeSessionRisk } from "../bridge/app";
import { ask } from "./ask";
import { tracksBalance } from "../render/actions";
import { t } from "../render/i18n";
import { renderSessionConsentCard, renderSessionSlot } from "../render/session";
import { oneAtATime, wireSessionConsent as wireSessionConsentGate } from "../render/session_wire";
import type { SessionConsent } from "../wails";
import { setState, state } from "./store";
import { showErrorToast } from "./toast";

// The desktop-app risk disclosure (render/session.ts). The tickbox gate itself is in
// render/session_wire.ts. Accept and Withdraw record the choice in the config, then
// redraw only that app's slot and the Settings card, never the whole page, which
// would drop credentials typed in the other cards but not saved yet.
export function wireSessionConsent(scope: ParentNode) {
  wireSessionConsentGate(scope, {
    accept: (slug, textVersion) => queueSessionConsent(() => acceptSessionRisk(slug, textVersion)),
    revoke: (slug) => queueSessionConsent(() => revokeSessionRisk(slug)),
  });
}

// Accept and Withdraw run one after the other (render/session_wire.ts, oneAtATime).
const queueSessionConsent = oneAtATime();

async function acceptSessionRisk(slug: string, textVersion: string) {
  try {
    applySessionConsents(await AcceptSessionRisk(slug, textVersion), slug);
  } catch (error) {
    showErrorToast({scope: "consent", error: String(error)});
  }
}

async function revokeSessionRisk(slug: string) {
  const name = state?.services.find((svc) => svc.slug === slug)?.name || slug;
  if ((await ask(t("main.consent.withdrawConfirm", {name}))) !== "yes") return;
  try {
    applySessionConsents(await RevokeSessionRisk(slug), slug);
  } catch (error) {
    showErrorToast({scope: "consent", error: String(error)});
  }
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
}
