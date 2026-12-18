"""CashPilot-4le: the first page a new user reads contradicted the security page.

``docs/getting-started.md`` hand-copied a compose file that

* published the worker's Docker-socket API as ``"8081:8081"`` — on every
  interface — while ``docs/security-defaults.md`` says, in as many words,
  *"The worker API is equivalent to root on that machine. Never publish port
  8081."*
* pinned ``:latest`` for both images, which ``docker-compose.yml``'s own header
  identifies as the cause of issue #188.

Meanwhile the **shipped** ``docker-compose.yml`` binds ``127.0.0.1`` by default,
uses ``expose:`` for the worker so it is never published, and pins a release
series.

A copy drifts. The fix is not to correct the copy — it is to stop having one:
the page now includes the real file through ``pymdownx.snippets``, so the
quickstart and the shipped compose cannot disagree again.

Two smaller drifts fixed alongside:

* ``security-defaults.md`` advertised a "Known gap" about ``:latest`` that had
  been closed. A doc that overstates the project's insecurity costs trust the
  same way an understatement does.
* ``CASHPILOT_PORT`` was described in **three** places as the port the worker
  *listens on*. It is not — the listen port is fixed by the image's ``CMD`` and
  the variable only changes what the worker *advertises*.
"""

from __future__ import annotations

import re
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
GETTING_STARTED = ROOT / "docs" / "getting-started.md"
SECURITY = ROOT / "docs" / "security-defaults.md"


class TestTheQuickstartShowsTheRealComposeFile:
    def test_it_includes_rather_than_copies(self):
        assert '--8<-- "docker-compose.yml"' in GETTING_STARTED.read_text(encoding="utf-8"), (
            "the quickstart has gone back to hand-copying compose, which is how it drifted"
        )

    def test_the_include_is_enabled_in_the_docs_config(self):
        """Without the extension the marker renders literally as text."""
        config = tomllib.loads((ROOT / "zensical.toml").read_text(encoding="utf-8"))["project"]
        snippets = config["markdown_extensions"].get("pymdownx.snippets")
        assert snippets is not None
        assert snippets.get("check_paths") is True, (
            "a missing include would fail silently rather than failing the build"
        )

    def test_the_page_no_longer_publishes_the_worker_port(self):
        assert '"8081:8081"' not in GETTING_STARTED.read_text(encoding="utf-8")

    def test_the_page_no_longer_pins_latest(self):
        text = GETTING_STARTED.read_text(encoding="utf-8")
        assert not re.search(r"image:\s*drumsergio/\S+:latest", text)


class TestTheContainerTableNamesEveryPublishedPort:
    """F59: the table gave the UI only 8080, while the compose file also publishes the fleet port."""

    def test_the_ui_row_lists_every_port_the_ui_publishes(self):
        import yaml

        compose = yaml.safe_load((ROOT / "docker-compose.yml").read_text(encoding="utf-8"))
        # "${BIND:-127.0.0.1}:${PORT:-8080}:8080": the first numeric default is the host port.
        published = {
            re.findall(r"\$\{[A-Z_]+:-(\d+)\}", mapping)[0] for mapping in compose["services"]["cashpilot-ui"]["ports"]
        }
        # 4.0 docker-compose.yml keeps 8443 commented out by default so CASHPILOT_FLEET_PORT=off
        # in .env is safe; every port it publishes must still be listed in the getting-started table.
        assert published == {"8080"}, published
        row = next(
            line for line in GETTING_STARTED.read_text(encoding="utf-8").splitlines() if "**cashpilot-ui**" in line
        )
        port_cell = row.split("|")[2]
        for port in published:
            assert port in port_cell, f"the cashpilot-ui row does not name port {port}: {row}"


class TestTheShippedComposeIsActuallySafe:
    """The include is only an improvement if what it includes is right."""

    def _compose(self):
        return (ROOT / "docker-compose.yml").read_text(encoding="utf-8")

    def test_the_ui_binds_loopback_by_default(self):
        assert "${CASHPILOT_BIND_ADDR:-127.0.0.1}:${CASHPILOT_UI_PORT:-8080}:8080" in self._compose()

    @pytest.mark.parametrize("name", ["docker-compose.yml", "docker-compose.build.yml"])
    def test_the_ui_host_port_is_a_variable_with_the_old_default(self, name):
        """A taken 8080 is fixed in .env, not by editing the shipped file.

        The container side stays 8080: the image's CMD, HEALTHCHECK and the
        worker's CASHPILOT_UI_URL all use it.
        """
        text = (ROOT / name).read_text(encoding="utf-8")
        assert '"${CASHPILOT_BIND_ADDR:-127.0.0.1}:${CASHPILOT_UI_PORT:-8080}:8080"' in text
        assert not re.search(r":8080:8080", text.replace("${CASHPILOT_UI_PORT:-8080}:8080", "")), (
            f"{name} still hard-codes the UI's host port"
        )

    def test_the_worker_port_is_never_published(self):
        """`expose:` makes it reachable inside the Docker network only."""
        compose = self._compose()
        assert "expose:" in compose
        assert '"8081:8081"' not in compose

    def test_the_images_are_pinned(self):
        assert not re.search(r"image:\s*drumsergio/\S+:latest", self._compose())


class TestTheSecurityPageDescribesReality:
    def test_it_still_forbids_publishing_the_worker_port(self):
        """The rule the quickstart was breaking. If this goes, so does the point."""
        assert "Never publish port 8081" in SECURITY.read_text(encoding="utf-8")

    def test_it_no_longer_advertises_a_gap_that_is_closed(self):
        text = SECURITY.read_text(encoding="utf-8")
        assert "Known gap" not in text, "a doc that overstates the project's insecurity costs trust too"

    def test_and_the_gap_really_is_closed(self):
        """Do not just delete the sentence — prove the claim it made is false."""
        for name in ("docker-compose.yml",):
            assert not re.search(r"image:\s*drumsergio/\S+:latest", (ROOT / name).read_text(encoding="utf-8"))


class TestTheAdvertiseOnlyPortIsDescribedCorrectlyEverywhere:
    DOCS = ["README.md", "docs/getting-started.md", "docs/fleet.md"]

    @pytest.mark.parametrize("name", DOCS)
    def test_it_is_not_called_the_listen_port(self, name):
        text = (ROOT / name).read_text(encoding="utf-8")
        assert "Mini-UI/API port the worker listens on" not in text, (
            f"{name} still says CASHPILOT_PORT is the listen port; it only changes what is advertised"
        )

    @pytest.mark.parametrize("name", DOCS)
    def test_it_says_what_the_variable_really_does(self, name):
        text = (ROOT / name).read_text(encoding="utf-8")
        if "CASHPILOT_PORT" not in text:
            pytest.skip(f"{name} does not mention CASHPILOT_PORT")
        assert "advertises" in text

    def test_the_listen_port_really_is_fixed_by_the_image(self):
        """The correction is only right while this stays true."""
        assert '"--port", "8081"' in (ROOT / "Dockerfile.worker").read_text(encoding="utf-8")


# ---------------------------------------------------------------------------
# CashPilot-wqkd: the same defect survived in README.md, which is the file most
# people read FIRST.
#
# The two checks above were written against GETTING_STARTED by name. So when
# `docs/getting-started.md` was fixed, README.md's "Adding remote workers"
# snippet kept telling people to run `image: ...:latest` with a bare
# `"8081:8081"` -- publishing an API that can deploy, stop or remove any
# container on the host, to every interface.
#
# Naming one page was the bug. These check EVERY doc that ships a compose
# snippet.
# ---------------------------------------------------------------------------


#: Docs a user might copy from. CHANGELOG is excluded on purpose: it records
#: what WAS true at a point in time, and rewriting history to satisfy a linter
#: would make it useless.
def _shipped_docs() -> list[Path]:
    paths = sorted(ROOT.glob("*.md")) + sorted((ROOT / "docs").rglob("*.md"))
    return [p for p in paths if p.name != "CHANGELOG.md" and "changelog" not in p.name.lower()]


#: A ports entry with NO bind address in front of it. Docker reads that as
#: 0.0.0.0, so it is the difference between "reachable from this machine" and
#: "reachable from the whole network".
_UNBOUND_WORKER_PORT = re.compile(r'^\s*-\s*"?8081:8081"?\s*$', re.MULTILINE)
_LATEST_IMAGE = re.compile(r"image:\s*drumsergio/\S+:latest")


@pytest.mark.parametrize("path", _shipped_docs(), ids=lambda p: str(p.relative_to(ROOT)))
def test_no_doc_tells_the_user_to_publish_the_worker_api(path):
    """The worker API is root on that host. A doc that publishes it on 0.0.0.0
    is worse than no doc at all, because the reader trusts it."""
    text = path.read_text(encoding="utf-8")
    found = _UNBOUND_WORKER_PORT.findall(text)
    assert not found, (
        f"{path.relative_to(ROOT)} publishes the worker API on every interface: {found}. "
        'Bind it: "${CASHPILOT_WORKER_BIND_ADDR:-127.0.0.1}:8081:8081"'
    )


@pytest.mark.parametrize("path", _shipped_docs(), ids=lambda p: str(p.relative_to(ROOT)))
def test_no_doc_pins_latest_for_a_cashpilot_image(path):
    text = path.read_text(encoding="utf-8")
    found = _LATEST_IMAGE.findall(text)
    assert not found, (
        f"{path.relative_to(ROOT)} pins :latest ({found}), which SECURITY.md says makes what you "
        "are running unknowable. Pin the major.minor series like the shipped compose files."
    )


class TestTheseChecksCanActuallyFail:
    """CONTROLS. Both patterns above must match the real defect, or the sweep is
    decoration -- and a decorative security check is worse than none, because it
    is cited as evidence."""

    def test_the_port_pattern_matches_a_bare_publish(self):
        assert _UNBOUND_WORKER_PORT.search('    ports:\n      - "8081:8081"\n')
        assert _UNBOUND_WORKER_PORT.search("    ports:\n      - 8081:8081\n")

    def test_the_port_pattern_accepts_an_address_scoped_publish(self):
        assert not _UNBOUND_WORKER_PORT.search('      - "${CASHPILOT_WORKER_BIND_ADDR:-127.0.0.1}:8081:8081"\n')
        assert not _UNBOUND_WORKER_PORT.search('      - "127.0.0.1:8081:8081"\n')

    def test_the_port_pattern_ignores_prose_mentioning_the_port(self):
        """A table row or sentence naming 8081 is not a publish instruction."""
        assert not _UNBOUND_WORKER_PORT.search("| cashpilot-worker | 8081 | Docker agent |\n")
        assert not _UNBOUND_WORKER_PORT.search("reach it at http://server-b:8081\n")

    def test_the_latest_pattern_matches_a_real_image_line(self):
        assert _LATEST_IMAGE.search("    image: drumsergio/cashpilot-worker:latest\n")

    def test_the_latest_pattern_ignores_prose_about_latest(self):
        """SECURITY.md discusses `:latest` in order to warn about it. Flagging
        that would force the docs to stop naming the thing they warn about."""
        assert not _LATEST_IMAGE.search("`:latest` is published but deliberately not used\n")

    def test_the_latest_pattern_accepts_a_pinned_image(self):
        assert not _LATEST_IMAGE.search("    image: drumsergio/cashpilot-worker:1.19\n")


def test_the_image_cleanup_section_links_to_where_the_refusal_is_explained():
    """#739: the cleanup section sends the reader to the page that says why the
    worker cannot delete or list images, and that page must actually say so."""
    section = GETTING_STARTED.read_text(encoding="utf-8").split("### Cleaning up old images", 1)[1]
    section = section.split("\n## ", 1)[0]
    assert "security-defaults.md#docker-socket-proxy" in section
    proxy = SECURITY.read_text(encoding="utf-8").split("## Docker socket proxy", 1)[1].split("\n## ", 1)[0]
    assert "image delete" in proxy
    assert "no list of the host's images" in proxy
    assert "getting-started.md#cleaning-up-old-images" in proxy


def test_the_image_cleanup_section_keeps_the_rollback_image():
    """CodeRabbit on #746: "remove tags older than the one you run" also removes
    the previous version, the only local image to go back to."""
    section = GETTING_STARTED.read_text(encoding="utf-8").split("### Cleaning up old images", 1)[1]
    section = " ".join(section.split("\n## ", 1)[0].split())
    assert "Remove only tags older than the one you run" not in section
    assert "the tag you ran before it" in section


def test_the_image_cleanup_section_names_the_containerd_image_store():
    """CodeRabbit on #746: with the containerd image store, images live under
    containerd's root, not DockerRootDir, so the disk check must say so."""
    section = GETTING_STARTED.read_text(encoding="utf-8").split("### Cleaning up old images", 1)[1]
    section = " ".join(section.split("\n## ", 1)[0].split())
    assert "/var/lib/containerd" in section
    assert "containerd image store" in section


def test_the_prune_step_warns_it_takes_the_previous_moving_tag_image():
    """CodeRabbit on #746: after an update over a moving tag the old image has no
    tag, so step 1's prune deletes it; the doc must say how to keep a way back."""
    section = GETTING_STARTED.read_text(encoding="utf-8").split("### Cleaning up old images", 1)[1]
    step1 = " ".join(section.split("**Step 2", 1)[0].split())
    assert "write down the exact version before you update" in step1
    assert "X.Y.Z" in step1
