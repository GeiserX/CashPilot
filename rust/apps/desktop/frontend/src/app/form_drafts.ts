// What the owner typed or picked in a page's forms, kept across a redraw that draws
// those forms again. A full Fleet redraw follows every Fleet action (a proxy test
// that ends, pass or fail, among them), and it used to wipe an unsaved Add Worker
// entry and the Run a copy choices, and drop the focus.

type Field = HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement;

// A field is known by its id, or else its name; one with neither is not kept.
function draftKey(field: Element): string {
  if (field.id) return `id:${field.id}`;
  const name = field.getAttribute("name");
  return name ? `name:${name}` : "";
}

const FIELD = "input, select, textarea";

// The fields in, or matching, every element the selector (or selector list) finds.
function fieldsIn(scope: ParentNode, form: string): Field[] {
  return [...scope.querySelectorAll(form)]
    .flatMap((holder) => holder.matches(FIELD) ? [holder as Field] : [...holder.querySelectorAll<Field>(FIELD)])
    .filter((field) => draftKey(field) && !(field instanceof HTMLInputElement && field.type === "password"));
}

/**
 * Records every field in the forms matching `form` (a selector list; a field may
 * match it itself) inside scope (its value, or
 * whether it is checked) and which one has the focus. The function it returns puts
 * them back on the same fields after the redraw, in `into` (scope by default). A
 * field that is no longer drawn is skipped, and so is a choice the new list no
 * longer offers. Password fields are never kept.
 *
 * A tick is consent to the choices it was given with. So when any kept choice
 * cannot be put back (its list no longer offers it, or the list is gone), no tick
 * is put back: one ticked for a proxy that went away must never send a copy
 * through another.
 */
export function keepFormDrafts(scope: ParentNode, form: string): (into?: ParentNode) => void {
  const kept = new Map<string, { value: string; checked: boolean; choice: boolean; sig: string }>();
  for (const field of fieldsIn(scope, form)) {
    const selected = field instanceof HTMLSelectElement ? [...field.options].find((option) => option.value === field.value) : undefined;
    kept.set(draftKey(field), {
      value: field.value,
      checked: field instanceof HTMLInputElement && field.checked,
      choice: field instanceof HTMLSelectElement,
      sig: selected?.getAttribute("data-draft-sig") ?? "",
    });
  }
  const active = document.activeElement;
  const focused = active && fieldsIn(scope, form).includes(active as Field) ? draftKey(active) : "";
  return (into: ParentNode = scope) => {
    let focus: Field | null = null;
    const fields = fieldsIn(into, form);
    const choices = new Map<string, Field>();
    for (const field of fields) if (field instanceof HTMLSelectElement) choices.set(draftKey(field), field);
    const choiceLost = [...kept].some(([key, draft]) => {
      if (!draft.choice) return false;
      const field = choices.get(key) as HTMLSelectElement | undefined;
      const match = field ? [...field.options].find((option) => option.value === draft.value && !option.disabled) : undefined;
      if (!match) return true;
      return (match.getAttribute("data-draft-sig") ?? "") !== draft.sig;
    });
    for (const field of fields) {
      const key = draftKey(field);
      const draft = kept.get(key);
      if (!draft) continue;
      if (field instanceof HTMLSelectElement) {
        if ([...field.options].some((option) => option.value === draft.value && !option.disabled)) field.value = draft.value;
      } else if (field instanceof HTMLInputElement && (field.type === "checkbox" || field.type === "radio")) {
        if (!choiceLost) field.checked = draft.checked;
      } else {
        field.value = draft.value;
      }
      if (key === focused) focus = field;
    }
    focus?.focus({ preventScroll: true });
  };
}
