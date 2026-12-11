"""Platform names read as their makers write them: macOS and iOS, not "Macos" and "Ios".

The real platformName and renderWizardServiceCard run in node against the real
app.js, i18n.js and en.json.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

_HARNESS = r"""
const fs = require('fs');
const [appPath, i18nPath, enPath] = process.argv.slice(-3);
global.window = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } };
global.navigator = { languages: ['en'], language: 'en' };
global.document = { readyState: 'complete', querySelectorAll: () => [], cookie: '' };
new Function(fs.readFileSync(i18nPath, 'utf8'))();
const src = fs.readFileSync(appPath, 'utf8');
const cut = (a, b) => {
  const from = src.indexOf(a); const to = src.indexOf(b, from);
  if (from < 0 || to <= from) throw new Error(`block moved: ${a}`);
  return src.slice(from, to);
};
const code = [
  'const t = window.t;',
  "const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');",
  'const categoryLabel = c => c;',
  'const wizardState = { selectedServices: [] };',
  cut('  function capFirst(s)', '  // A container status as a label.'),
  cut('  function renderWizardServiceCard(svc)', '  function toggleWizardService(slug)'),
  'return { platformName, renderWizardServiceCard };',
].join('\n');
const { platformName, renderWizardServiceCard } = new Function(code)();
const card = renderWizardServiceCard({
  slug: 'grass', name: 'Grass', category: 'depin', manual_only: true,
  platforms: ['browser-extension', 'windows', 'macos', 'android', 'ios'],
});
const notice = (card.match(/<div class="manual-notice">([^<]*)<\/div>/) || [])[1];
const names = ['android', 'browser-extension', 'docker', 'ios', 'linux', 'macos', 'web', 'windows'].map(platformName);
console.log(JSON.stringify({ notice, names }));
"""


@pytest.fixture(scope="module")
def run():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [
            node,
            "-e",
            _HARNESS,
            str(ROOT / "app/static/js/app.js"),
            str(ROOT / "app/static/js/i18n.js"),
            str(ROOT / "app/i18n/en.json"),
        ],
        capture_output=True,
        text=True,
        timeout=60,
        check=True,
    )
    return json.loads(out.stdout)


def test_every_catalog_platform_reads_as_its_name(run):
    assert run["names"] == ["Android", "Browser extension", "Docker", "iOS", "Linux", "macOS", "Web", "Windows"]


def test_wizard_card_names_apple_platforms_correctly(run):
    assert run["notice"].startswith("Browser extension/Windows/macOS/Android/iOS only")


def test_no_platform_is_capitalised_by_hand():
    src = (ROOT / "app/static/js/app.js").read_text(encoding="utf-8")
    assert "p.charAt(0).toUpperCase() + p.slice(1)" not in src
