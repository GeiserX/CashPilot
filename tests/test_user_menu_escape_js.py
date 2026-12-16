"""Escape closes the user menu.

The menu behind the avatar button opened on click and closed only on a
click elsewhere. Escape, which closes every modal and the phone More menu,
left it open over the page. initAvatarDropdown now closes it on Escape and
gives the focus back to the avatar button.

initAvatarDropdown is cut out of app.js and run in node against a fake page.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
const start = src.indexOf('  function initAvatarDropdown()');
const end = src.indexOf('\n  }\n', start) + 4;
const code = src.slice(start, end);
const listeners = {};
const classes = new Set();
let active = null;
const toggle = { id: 'avatar-toggle', addEventListener: (type, fn) => (toggle[type] = fn), focus() { active = toggle; } };
const item = { id: 'menu-item' };
const dropdown = { id: 'avatar-dropdown', contains: n => n === item,
  classList: { add: c => classes.add(c), remove: c => classes.delete(c), contains: c => classes.has(c),
               toggle: c => (classes.has(c) ? classes.delete(c) : classes.add(c)) } };
const document = {
  getElementById: id => ({ 'avatar-toggle': toggle, 'avatar-dropdown': dropdown })[id] || null,
  addEventListener: (type, fn) => (listeners[type] ||= []).push(fn),
  get activeElement() { return active; },
};
new Function('document', 'submitPasswordChange', code + '; initAvatarDropdown();')(document, () => {});
const press = key => (listeners.keydown || []).forEach(fn => fn({ key }));
toggle.click({ stopPropagation() {} });
const opened = classes.has('open');
active = item;
press('Tab');
const afterTab = classes.has('open');
press('Escape');
console.log(JSON.stringify({ opened, afterTab, afterEscape: classes.has('open'), focus: active && active.id }));
"""


def test_escape_closes_the_user_menu_and_focuses_its_button():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run([node, "-e", _HARNESS, str(APP_JS)], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    assert json.loads(out.stdout) == {"opened": True, "afterTab": True, "afterEscape": False, "focus": "avatar-toggle"}
