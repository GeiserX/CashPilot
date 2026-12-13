"""Check the platform names in the setup wizard and catalog with the real JavaScript renderers."""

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
const { runInNewContext } = require('node:vm');
const browser = {
  window: { _userRole: 'owner', CP_I18N: { lang: 'en', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } },
  navigator: { language: 'en' },
  document: { readyState: 'loading', addEventListener() {} },
  MutationObserver: class { observe() {} },
};
runInNewContext(fs.readFileSync(i18nPath, 'utf8'), browser);
browser.t = browser.window.t;
const src = fs.readFileSync(appPath, 'utf8');
// Expose the renderers only inside the test, as in test_provider_signup_links.
const code = src.slice(0, src.lastIndexOf('  return {'))
  + 'return { platformName, renderWizardServiceCard, renderCatalogCard }; })(); CP;';
const { platformName, renderWizardServiceCard, renderCatalogCard } = runInNewContext(code, browser);
const service = {
  slug: 'grass', name: 'Grass', category: 'depin', manual_only: true,
  platforms: ['browser-extension', 'windows', 'macos', 'android', 'ios'],
};
const card = renderWizardServiceCard(service);
const row = renderCatalogCard({ ...service, deployed: true });
const notice = (card.match(/<div class="manual-notice">([^<]*)<\/div>/) || [])[1];
const names = ['android', 'browser-extension', 'docker', 'ios', 'linux', 'macos', 'web', 'windows'].map(platformName);
console.log(JSON.stringify({ notice, names, row }));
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


def test_catalog_row_names_the_same_platforms_as_the_wizard(run):
    assert '<td class="cat-plat">Browser extension, Windows, macOS, Android, iOS</td>' in run["row"]


def test_no_platform_is_capitalised_by_hand():
    src = (ROOT / "app/static/js/app.js").read_text(encoding="utf-8")
    assert "p.charAt(0).toUpperCase() + p.slice(1)" not in src
