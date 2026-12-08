"""ProxyLite must not run behind docker-init (init: true).

ProxyLite's pinned dotnet build writes /mnt/app/process.pid and leaves it behind
on SIGTERM. With init: true, dotnet gets the same low PID (7 or 8) on every
start, sees that PID alive (itself), and SIGKILLs itself (exit 137) in a
restart loop. Setting docker.init: false in the catalog puts the main process
at PID 1 (where Linux ignores self-SIGKILL) on every container-creation path
without overriding ENTRYPOINT.
"""

from __future__ import annotations

from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest
import yaml

from app import catalog, compose_generator, orchestrator


def _run_kwargs(**deploy_kwargs):
    container = MagicMock()
    container.id = "abc"
    container.short_id = "short"
    client = MagicMock()
    client.containers.get.side_effect = orchestrator.NotFound("nope")
    client.containers.run.return_value = container
    with patch.object(orchestrator, "_get_client", return_value=client):
        orchestrator.deploy_raw(**deploy_kwargs)
    return client.containers.run.call_args.kwargs


class TestProxyliteDisablesDockerInit:
    def test_catalog_declares_init_false(self):
        svc = catalog.get_service("proxylite")
        assert svc is not None
        assert svc["docker"].get("init") is False

    def test_worker_deploy_creates_proxylite_without_init(self):
        kwargs = _run_kwargs(slug="proxylite", image="proxylite/proxyservice")
        assert kwargs["init"] is False

    def test_worker_deploy_keeps_init_for_other_services(self):
        kwargs = _run_kwargs(slug="honeygain", image="honeygain/honeygain")
        assert kwargs["init"] is True

    def test_compose_export_sets_init_false_for_proxylite(self):
        exported = yaml.safe_load(compose_generator.generate_compose_single("proxylite"))
        svc = exported["services"]["cashpilot-proxylite"]
        assert svc.get("init") is False

    def test_compose_export_keeps_init_for_other_services(self):
        exported = yaml.safe_load(compose_generator.generate_compose_single("honeygain"))
        svc = exported["services"]["cashpilot-honeygain"]
        assert svc.get("init") is True

    @pytest.mark.parametrize("bad_value", ["false", 0, 1, "no"])
    def test_catalog_validation_rejects_non_boolean_init(self, bad_value):
        entry = {
            "name": "Example",
            "slug": "example",
            "category": "bandwidth",
            "status": "active",
            "docker": {"image": "example/example:1.0", "init": bad_value},
        }
        errors = catalog._validate(entry, Path("example.yml"))
        assert any("docker.init" in err for err in errors)
