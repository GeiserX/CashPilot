"""F13: the no-KVM line makes no claim about gVisor's state.

Fleet printed "Secure VM: no KVM" with "gVisor and the LAN fence still work
here." beside "gVisor: not installed" on the same box. The line is chosen by
KVM alone, so it cannot know whether gVisor is installed; it now says only
what is always true, that neither needs KVM, and leaves the state to the
gVisor chip.
"""

from __future__ import annotations

import json
from pathlib import Path

from app import i18n

ROOT = Path(__file__).resolve().parents[1]


def test_the_english_line_states_no_gvisor_state():
    text = i18n.t("secure_vm.no_kvm")
    assert "work here" not in text
    assert "do not need KVM" in text


def test_every_translation_follows_the_new_english():
    # A stale source hash would keep the old claim in that language.
    from app.i18n import source_hash

    want = source_hash(json.loads((ROOT / "app/i18n/en.json").read_text(encoding="utf-8"))["secure_vm.no_kvm"])
    for path in sorted((ROOT / "app/i18n").glob("*.json")):
        if path.name == "en.json":
            continue
        entry = json.loads(path.read_text(encoding="utf-8"))["secure_vm.no_kvm"]
        assert entry["source"] == want, path.name
