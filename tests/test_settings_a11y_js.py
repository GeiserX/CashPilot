"""Screen readers get the Settings page's names and states, not only its looks.

The real initSettingsIndex and inlineConfirm run in node against app.js with
a small fake DOM:

- the section index marks the section being read with aria-current="location"
  (an empty aria-current reads as false) and no other link;
- the inline confirmation is an alertdialog named by its title and described
  by its text, with ids that stay unique when one dialog replaces another.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[process.argv.length - 2], 'utf8');
const scenario = process.argv[process.argv.length - 1];
function grab(sig) {
  const i = src.indexOf(`  ${sig}(`);
  if (i < 0) throw new Error(`${sig} not found in app.js`);
  const rest = src.slice(i);
  return rest.slice(0, rest.indexOf('\n  }\n') + 4);
}
const escapeHtml = s => String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const t = key => key;

function element(extra = {}) {
  const attrs = {};
  return Object.assign({
    attrs,
    setAttribute(k, v) { attrs[k] = String(v); },
    removeAttribute(k) { delete attrs[k]; },
    toggleAttribute(k, on) { if (on) attrs[k] = ''; else delete attrs[k]; },
    hasAttribute(k) { return k in attrs; },
    getAttribute(k) { return k in attrs ? attrs[k] : null; },
    addEventListener() {},
  }, extra);
}

const scenarios = {
  index() {
    const links = ['set-a', 'set-b'].map(id => element({
      dataset: { idx: id },
      querySelector: () => ({ textContent: `label ${id}` }),
    }));
    const now = { textContent: '' };
    const sections = { 'set-a': { id: 'set-a' }, 'set-b': { id: 'set-b' } };
    const index = element({ querySelectorAll: () => links });
    const document = {
      getElementById: id => (id === 'settings-index' ? index : id === 'idx-bar-now' ? now : sections[id] || null),
      querySelector: () => null,
      addEventListener() {},
      documentElement: { style: { setProperty() {} } },
    };
    let observe;
    const IntersectionObserver = class { constructor(cb) { observe = cb; } observe() {} };
    const init = new Function('document', 'location', 'window', 'IntersectionObserver', 'toggleSettingsIndex',
      `let _finishCollectionAnchor = null; ${grab('function initSettingsIndex')}; return initSettingsIndex;`)(
      document, { hash: '' }, { addEventListener() {} }, IntersectionObserver, () => {});
    init();
    const state = () => links.map(a => a.getAttribute('aria-current'));
    observe([{ target: { id: 'set-a' }, isIntersecting: true }]);
    const first = state();
    observe([{ target: { id: 'set-a' }, isIntersecting: false }, { target: { id: 'set-b' }, isIntersecting: true }]);
    return { first, second: state(), now: now.textContent };
  },
  confirm() {
    const made = [];
    const document = {
      activeElement: null,
      body: {},
      querySelector: () => null,
      createElement: () => {
        const el = element({ querySelector: () => ({ focus() {} }), remove() { this.isConnected = false; } });
        made.push(el);
        return el;
      },
    };
    const MutationObserver = class { observe() {} disconnect() {} };
    const anchor = { closest: () => null, insertAdjacentElement(_where, el) { el.isConnected = true; } };
    const inlineConfirm = new Function('document', 'window', 'MutationObserver', 'escapeHtml', 't',
      `let _closeInlineConfirm = null; ${src.slice(src.indexOf('  let _closeInlineConfirm = null;') + '  let _closeInlineConfirm = null;'.length, src.indexOf('  function inlineConfirm('))}
       const _collectorGridObserver = null; const layoutCollectorsGrid = () => {};
       ${grab('function inlineConfirm')}; return inlineConfirm;`)(
      document, { confirm: () => true }, MutationObserver, escapeHtml, t);
    inlineConfirm(anchor, { title: 'Clear the password?', text: 'The collector stops.', ok: 'Clear' });
    inlineConfirm(anchor, { title: 'Forget it?', ok: 'Forget' });
    const ids = html => [...html.matchAll(/<p[^>]*\sid="([^"]+)"[^>]*>([^<]*)<\/p>/g)].map(m => [m[1], m[2]]);
    return made.map(el => ({ attrs: el.attrs, paragraphs: ids(el.innerHTML) }));
  },
  async copy() {
    // The Copy button next to a command: with no clipboard (plain http on a LAN
    // address) the whole block is selected for a copy by hand, line breaks kept.
    const pre = { textContent: 'docker run one\ndocker run two' };
    const button = { textContent: 'settings.copy', closest: sel => (sel === '.codebox' ? { querySelector: () => pre } : null) };
    const selected = [];
    const toasts = [];
    const document = { createRange: () => ({ selectNodeContents(node) { this.node = node; } }) };
    const window = { getSelection: () => ({ removeAllRanges() { selected.length = 0; }, addRange(r) { selected.push(r.node); } }) };
    const copyCode = clipboard => new Function('document', 'window', 'navigator', 'toast', 't', 'setTimeout',
      `${grab('async function copyCode')}; return copyCode;`)(
      document, window, { clipboard }, (msg, kind) => toasts.push([msg, kind]), t, () => {});
    await copyCode(undefined)(button);
    const without = { selected: selected.map(n => n.textContent), toasts: [...toasts], label: button.textContent };
    selected.length = 0;
    toasts.length = 0;
    const written = [];
    await copyCode({ writeText: async text => { written.push(text); } })(button);
    return { without, withClipboard: { written, selected: selected.length, toasts, label: button.textContent } };
  },
};
Promise.resolve(scenarios[scenario]()).then(out => console.log(JSON.stringify(out)));
"""


def _run(scenario: str):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(ROOT / "app/static/js/app.js"), scenario],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


def test_the_index_marks_only_the_section_being_read_with_a_real_value():
    out = _run("index")
    assert out["first"] == ["location", None]
    assert out["second"] == [None, "location"]
    assert out["now"] == "label set-b"


def test_the_confirmation_is_named_by_its_title_and_described_by_its_text():
    first, second = _run("confirm")
    assert first["attrs"]["role"] == "alertdialog"
    paragraphs = dict(first["paragraphs"])
    assert paragraphs[first["attrs"]["aria-labelledby"]] == "Clear the password?"
    assert paragraphs[first["attrs"]["aria-describedby"]] == "The collector stops."


def test_a_confirmation_without_text_has_a_name_and_no_dangling_description():
    _first, second = _run("confirm")
    paragraphs = dict(second["paragraphs"])
    assert paragraphs[second["attrs"]["aria-labelledby"]] == "Forget it?"
    assert "aria-describedby" not in second["attrs"]


def test_two_confirmations_never_share_an_id():
    first, second = _run("confirm")
    assert not {i for i, _ in first["paragraphs"]} & {i for i, _ in second["paragraphs"]}


def test_copy_without_a_clipboard_selects_the_whole_block():
    out = _run("copy")
    assert out["without"]["selected"] == ["docker run one\ndocker run two"], "nothing selected for a copy by hand"
    assert out["without"]["toasts"] == [["settings.copy_failed", "warning"]]
    assert out["without"]["label"] == "settings.copy"


def test_copy_with_a_clipboard_confirms_on_the_button():
    out = _run("copy")["withClipboard"]
    assert out["written"] == ["docker run one\ndocker run two"]
    assert out["selected"] == 0 and out["toasts"] == []
    assert out["label"] == "settings.copied"


def _rules(css: str, selector: str) -> list[str]:
    """Every declaration block whose selector list names `selector`, in file
    order, media queries included: a later rule at a narrower width wins there."""
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    bodies = [
        body
        for selectors, body in re.findall(r"([^{}]+)\{([^{}]*)\}", css)
        if selector in (part.strip() for part in selectors.split(","))
    ]
    assert bodies, f"{selector} has no rule in style.css"
    return bodies


def test_compact_settings_tables_keep_their_headers_for_screen_readers():
    """The stacked layouts hide the column headers from sight only: display:none
    would drop them from the accessibility tree, and data-label text does not
    put them back. Every rule counts, not only the first: a later one in a
    narrower media query would win at that width."""
    css = (ROOT / "app/static/css/style.css").read_text(encoding="utf-8")
    for selector in (".es-table thead", ".s-table.stack thead"):
        bodies = _rules(css, selector)
        for body in bodies:
            assert not re.search(r"display\s*:\s*none", body), selector
        assert any("clip:" in body and "position: absolute" in body for body in bodies), selector


def test_the_rule_scan_sees_a_later_override_in_a_narrower_query():
    """The guard reads every rule: an override appended in a 640px query is found."""
    css = (ROOT / "app/static/css/style.css").read_text(encoding="utf-8")
    planted = css + "\n@media (max-width: 640px) {\n  .x, .es-table thead { display: none; }\n}\n"
    assert any(re.search(r"display\s*:\s*none", body) for body in _rules(planted, ".es-table thead"))


def test_the_display_none_guard_also_catches_the_compact_spelling():
    """The guard above is a regex, so `display:none` fails like `display: none`."""
    for body in ("position: absolute; clip: rect(0 0 0 0); display:none", "display : none"):
        assert re.search(r"display\s*:\s*none", body)


def test_an_import_error_is_announced_where_focus_stays():
    """Preview writes its errors to #import-status and leaves focus on the
    button, so the container itself must be announced."""
    html = (ROOT / "app/templates/settings.html").read_text(encoding="utf-8")
    m = re.search(r'<p[^>]*id="import-status"[^>]*>', html)
    assert m and 'role="alert"' in m.group(0), m and m.group(0)
