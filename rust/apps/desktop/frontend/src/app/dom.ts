// Small reads of the form on screen that more than one screen needs.
import { chosenAcks } from "../render/route";

// The owner's ticks for slug behind a proxy (proxies.Acknowledgements): the copy
// form's data-proxy-ack-for boxes, or the Route box's data-wizard-route-ack ones.
export function readAcks(attr: "data-proxy-ack-for" | "data-wizard-route-ack", slug: string): string[] {
  const ticks = [...document.querySelectorAll<HTMLInputElement>(`[${attr}]`)].map((el) => ({
    checked: el.checked,
    slug: el.getAttribute(attr) || "",
    value: el.value,
  }));
  return chosenAcks(ticks, slug);
}
