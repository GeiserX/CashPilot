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
    const anchor = { insertAdjacentElement(_where, el) { el.isConnected = true; } };
    const inlineConfirm = new Function('document', 'window', 'MutationObserver', 'escapeHtml', 't',
      `let _closeInlineConfirm = null; ${src.slice(src.indexOf('  let _closeInlineConfirm = null;') + '  let _closeInlineConfirm = null;'.length, src.indexOf('  function inlineConfirm('))}
       ${grab('function inlineConfirm')}; return inlineConfirm;`)(
      document, { confirm: () => true }, MutationObserver, escapeHtml, t);
    inlineConfirm(anchor, { title: 'Clear the password?', text: 'The collector stops.', ok: 'Clear' });
    inlineConfirm(anchor, { title: 'Forget it?', ok: 'Forget' });
    const ids = html => [...html.matchAll(/<p[^>]*\sid="([^"]+)"[^>]*>([^<]*)<\/p>/g)].map(m => [m[1], m[2]]);
    return made.map(el => ({ attrs: el.attrs, paragraphs: ids(el.innerHTML) }));
  },
};
console.log(JSON.stringify(scenarios[scenario]()));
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


def _rule(css: str, selector: str) -> str:
    m = re.search(re.escape(selector) + r"\s*\{([^}]*)\}", css)
    assert m, f"{selector} has no rule in style.css"
    return m.group(1)


def test_compact_settings_tables_keep_their_headers_for_screen_readers():
    """The stacked layouts hide the column headers from sight only: display:none
    would drop them from the accessibility tree, and data-label text does not
    put them back."""
    css = (ROOT / "app/static/css/style.css").read_text(encoding="utf-8")
    for selector in (".es-table thead", ".s-table.stack thead"):
        body = _rule(css, selector)
        assert not re.search(r"display\s*:\s*none", body), selector
        assert "clip:" in body and "position: absolute" in body, selector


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
