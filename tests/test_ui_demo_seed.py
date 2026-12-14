from __future__ import annotations

import signal
import sys
from pathlib import Path
from unittest.mock import AsyncMock, Mock

import pytest
import uvicorn

from scripts import ui_demo_seed as demo


def test_failed_main_demo_startup_exits_nonzero(monkeypatch, tmp_path):
    from app import collectors, exchange_rates, main, update_check

    with monkeypatch.context() as isolated:
        for module, names in (
            (collectors, ["build_one"]),
            (exchange_rates, ["refresh"]),
            (main, ["_run_collection", "_check_stale_workers"]),
            (update_check, ["refresh", "refresh_android", "refresh_security"]),
        ):
            for name in names:
                isolated.setattr(module, name, getattr(module, name))
        isolated.setattr(uvicorn.Server, "run", lambda self: None)
        with pytest.raises(SystemExit) as exc:
            demo.serve(8100, tmp_path)
    assert exc.value.code != 0


@pytest.mark.parametrize("failed_companion", [None, 8101, 8102])
def test_the_demo_announces_only_companions_that_started(monkeypatch, tmp_path, capsys, failed_companion):
    data_dir = tmp_path / "demo"
    monkeypatch.setattr(sys, "argv", [demo.__file__, str(data_dir), "--serve", "8100"])
    monkeypatch.setattr(sys, "path", sys.path.copy())
    monkeypatch.setattr(demo, "_prepare_env", Mock())
    monkeypatch.setattr(demo, "seed", AsyncMock())
    serve = Mock()
    monkeypatch.setattr(demo, "serve", serve)
    children = []

    def launch(command):
        port = int(command[command.index("--serve") + 1])
        child = Mock()
        child.poll.return_value = 1 if port == failed_companion else None
        children.append(child)
        if port != failed_companion and "--ready-file" in command:
            Path(command[command.index("--ready-file") + 1]).touch()
        return child

    monkeypatch.setattr("subprocess.Popen", launch)
    if failed_companion is None:
        demo.main_cli()
        serve.assert_called_once_with(8100, data_dir)
        output = capsys.readouterr().out
        assert all(f"http://127.0.0.1:{port}" in output for port in (8100, 8101, 8102))
    else:
        with pytest.raises(SystemExit, match=rf"http://127\.0\.0\.1:{failed_companion} exited"):
            demo.main_cli()
        serve.assert_not_called()
        assert "http://127.0.0.1" not in capsys.readouterr().out
    assert len(children) == 2
    for child in children:
        child.terminate.assert_called_once()
        child.wait.assert_called_once()


def test_termination_while_starting_a_companion_reaps_it(monkeypatch, tmp_path):
    data_dir = tmp_path / "demo"
    monkeypatch.setattr(sys, "argv", [demo.__file__, str(data_dir), "--serve", "8100"])
    monkeypatch.setattr(sys, "path", sys.path.copy())
    monkeypatch.setattr(demo, "_prepare_env", Mock())
    monkeypatch.setattr(demo, "seed", AsyncMock())
    child = Mock()
    original_handler = signal.getsignal(signal.SIGTERM)

    def launch(command):
        handler = signal.getsignal(signal.SIGTERM)
        assert callable(handler)
        handler(signal.SIGTERM, None)
        return child

    monkeypatch.setattr("subprocess.Popen", launch)
    with pytest.raises(SystemExit) as exc:
        demo.main_cli()
    assert exc.value.code == 128 + signal.SIGTERM
    child.terminate.assert_called_once()
    child.wait.assert_called_once()
    assert signal.getsignal(signal.SIGTERM) == original_handler


def test_a_second_termination_during_unwind_allows_cleanup(monkeypatch, tmp_path):
    monkeypatch.setattr(sys, "argv", [demo.__file__, str(tmp_path / "demo"), "--serve", "8100"])
    monkeypatch.setattr(sys, "path", sys.path.copy())
    monkeypatch.setattr(demo, "_prepare_env", Mock())
    monkeypatch.setattr(demo, "seed", AsyncMock())
    children = [Mock(), Mock()]
    monkeypatch.setattr("subprocess.Popen", Mock(side_effect=children))
    second_returned = False

    def wait(*args):
        nonlocal second_returned
        handler = signal.getsignal(signal.SIGTERM)
        try:
            handler(signal.SIGTERM, None)
        finally:
            handler(signal.SIGTERM, None)
            second_returned = True

    monkeypatch.setattr(demo, "_wait_for_companion", wait)
    with pytest.raises(SystemExit):
        demo.main_cli()
    assert second_returned
    for child in children:
        child.terminate.assert_called_once()
        child.wait.assert_called_once()


def _demo_slugs() -> set[str]:
    return set(demo.SERVICES) | set(demo.EXTERNAL) | {s for w in demo.WORKERS.values() for s, *_ in w["containers"]}


def test_the_demo_shows_no_dead_provider():
    # The README, the site hero and the web demo are made from this seed: a dead
    # provider in it is a dead provider on every first impression.
    from app import catalog

    catalog.load_services()
    for slug in _demo_slugs():
        svc = catalog.get_service(slug)
        assert svc, f"{slug} is not in the catalog"
        assert svc.get("status") != "dead", f"{slug} is dead in the catalog"


def test_every_demo_earner_is_fenced():
    from app import catalog, layers_ui

    catalog.load_services()
    assert demo.FENCE_NETWORK == layers_ui.FENCE_NETWORK
    for name, w in demo.WORKERS.items():
        for i, (slug, status, cpu, mem) in enumerate(w["containers"]):
            container = demo._container(slug, status, cpu, mem, name, i)
            assert layers_ui.fence(container, w["system_info"]) is True, f"{slug} on {name}"
