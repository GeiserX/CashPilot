"""What the Remove dialog and the upgrade guide say about a worker's own key."""

import pytest

from tests.i18n_source import NODE_T, english_source


class TestTheRecoveryIsDocumentedWhereItIsNeeded:
    """The bead is as much about the two false promises as about the code."""

    def test_the_upgrade_doc_no_longer_promises_the_shared_key_is_accepted(self):
        from pathlib import Path

        text = Path(__file__).resolve().parents[1].joinpath("UPGRADING.md").read_text(encoding="utf-8")
        text = text[text.index("\n## v1.0.0:") :]
        text = text[: text.find("\n## ", 1)]
        assert "so the shared key is accepted again" not in text
        assert "/data/.worker_key" in text, "the manual recovery must be written down somewhere"

    def test_the_confirm_dialog_tells_a_desktop_how_it_joins_again(self):
        """A Desktop never re-enrols by itself and has no /data/.worker_key."""
        import json
        import shutil
        import subprocess
        from pathlib import Path

        node = shutil.which("node")
        if not node:
            pytest.skip("node is not installed")
        html = Path(__file__).resolve().parents[1].joinpath("app/templates/fleet.html").read_text(encoding="utf-8")
        start = html.index("  async function removeWorker(")
        body = html[start : html.index("\n  }\n", start) + 4]
        harness = (
            "const asked = []; const CP = { askConfirm: async (m) => { asked.push(m); return false; } };"
            f"const fn = new Function('CP', {json.dumps(body)} + '; return removeWorker;')(CP);"
            "(async () => { await fn(1, 'mac', 'c1', true); await fn(2, 'srv', 'c2', false);"
            "console.log(JSON.stringify(asked)); })();"
        )
        desktop, server = json.loads(
            subprocess.run([node, *NODE_T, "-e", harness], capture_output=True, text=True, check=True).stdout
        )
        assert not desktop.get("help")
        assert server.get("help") == {
            "label": "To remove this box permanently, uninstall the worker on that machine.",
            "href": "https://geiserx.github.io/CashPilot/uninstall/#a-fleet-every-machine-runs-its-own-uninstall",
        }
        desktop, server = desktop["text"], server["text"]
        assert "Join my CashPilot" in desktop
        assert "/data/.worker_key" not in desktop and "re-enrol on its own" not in desktop
        assert "re-enrol on its own" in server and "/data/.worker_key" in server
        assert 'data-worker-desktop="1"' in html and "btn.dataset.workerDesktop === '1'" in html

    def test_the_confirm_dialog_says_the_worker_keeps_running(self):

        text = english_source("app/templates/fleet.html")
        assert "This will unregister it from the fleet." not in text
        assert "re-enrol on its own" in text
