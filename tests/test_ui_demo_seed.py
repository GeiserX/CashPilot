from __future__ import annotations

import sys
from pathlib import Path
from unittest.mock import AsyncMock, Mock

import pytest

from scripts import ui_demo_seed as demo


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
