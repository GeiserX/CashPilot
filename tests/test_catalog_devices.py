"""Catalog device support (CashPilot-6rv).

A service could declare `cap_add` but not a device, and Mysterium needs
`/dev/net/tun` to carry wireguard/dvpn traffic. Deployed without it the node
starts, registers, advertises itself to the network — and earns nothing. It
looks healthy from every angle CashPilot could see, which is why it took a
provider email to surface.

A device is a direct line to the kernel, so most of what follows tests the
refusals rather than the happy path.
"""

from __future__ import annotations

import os

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

from app import catalog  # noqa: E402
from app.worker_api import (  # noqa: E402
    _ALLOWED_DEVICES,
    DeploySpec,
    _catalog_allowed_devices,
    _validate_deploy_spec,
)


class TestCatalogDeclaration:
    def test_mysterium_declares_the_tun_device(self):
        assert catalog.get_service("mysterium")["docker"]["devices"] == ["/dev/net/tun"]

    def test_every_declared_device_is_on_the_allow_list(self):
        """The catalog must not be able to widen the ceiling on its own."""
        for svc in catalog.get_services():
            for dev in (svc.get("docker") or {}).get("devices") or []:
                assert dev.split(":")[0] in _ALLOWED_DEVICES, (
                    f"{svc['slug']} declares {dev!r}, which is not on the worker allow-list. "
                    "Adding one is a deliberate maintainer decision in app/worker_api.py."
                )


class TestPerSlugScoping:
    def test_a_service_gets_only_what_its_own_yaml_declares(self):
        assert _catalog_allowed_devices("mysterium") == {"/dev/net/tun"}

    def test_another_service_does_not_inherit_it(self):
        """The bug a union would create: one YAML widening it for all 50."""
        assert _catalog_allowed_devices("honeygain") == set()

    def test_an_unknown_slug_is_denied_not_defaulted(self):
        assert _catalog_allowed_devices("no-such-service") == set()


class TestValidationRefuses:
    def _spec(self, **kw):
        # Mysterium's pinned image: the worker refuses it any other.
        from app import catalog

        return DeploySpec(image=catalog.get_service("mysterium")["docker"]["image"], **kw)

    def test_the_declared_device_is_accepted(self):
        _validate_deploy_spec(self._spec(devices=["/dev/net/tun"]), slug="mysterium")

    def test_a_device_the_service_did_not_declare_is_refused(self):
        from fastapi import HTTPException

        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._spec(devices=["/dev/net/tun"]), slug="honeygain")
        assert exc.value.status_code == 403
        assert "Blocked devices" in exc.value.detail

    @pytest.mark.parametrize(
        "device",
        ["/dev/mem", "/dev/kmsg", "/dev/sda", "/dev/mapper/control", "/dev/kvm", "/dev/../dev/mem"],
    )
    def test_dangerous_devices_are_refused_even_for_a_service_that_has_one(self, device):
        """The allow-list is a ceiling, not a starting point."""
        from fastapi import HTTPException

        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._spec(devices=[device]), slug="mysterium")
        assert exc.value.status_code == 403

    def test_a_host_path_remap_cannot_smuggle_a_device_in(self):
        """`/dev/mem:/dev/net/tun` must be judged on the HOST path."""
        from fastapi import HTTPException

        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._spec(devices=["/dev/mem:/dev/net/tun"]), slug="mysterium")
        assert exc.value.status_code == 403
        assert "/dev/mem" in exc.value.detail

    def test_no_devices_requested_is_always_fine(self):
        _validate_deploy_spec(self._spec(), slug="honeygain")


class TestItReachesDocker:
    def test_the_deploy_spec_carries_the_catalog_devices(self):
        """A declaration nothing forwards would protect nobody."""
        import inspect

        from app import orchestrator

        assert "devices" in inspect.signature(orchestrator.deploy_raw).parameters
        source = inspect.getsource(orchestrator.deploy_raw)
        assert "devices=devices" in source, "deploy_raw must pass devices to containers.run"


class TestSensorsCategoryAndOnocoy:
    def test_sensors_category_exists_and_contains_only_onocoy(self):
        assert "sensors" in catalog._CATEGORIES
        sensor_slugs = [s["slug"] for s in catalog.get_services() if s.get("category") == "sensors"]
        assert sensor_slugs == ["onocoy"]

    def test_onocoy_catalog_entry_properties(self):
        svc = catalog.get_service("onocoy")
        assert svc is not None
        assert svc["category"] == "sensors"
        assert svc["campaign_ends"] == "2027-01-02"
        docker = svc["docker"]
        assert docker["image"].startswith("simeononsecurity/docker-rtklib-onocoy-rtkdirect:")
        assert "@sha256:" in docker["image"]
        assert docker["serial_devices"] is True
        assert docker["privileged"] is False
        assert docker["ports"] == []
        assert docker["network_mode"] == ""
        notes = (svc.get("earnings") or {}).get("notes") or ""
        assert "80%" in notes
        assert "density" in notes.lower()

    def test_catalog_rejects_invalid_campaign_ends_and_serial_devices(self, tmp_path):
        bad = {
            "name": "BadSensor",
            "slug": "bad-sensor",
            "category": "sensors",
            "status": "beta",
            "description": "test",
            "campaign_ends": "not-a-date",
            "docker": {"image": "x/y:1", "serial_devices": "yes"},
        }
        errors = catalog._validate(bad, tmp_path / "bad-sensor.yml")
        assert any("campaign_ends" in e for e in errors)
        assert any("serial_devices" in e for e in errors)

    @pytest.mark.parametrize("value", ["20270102", "2027-W01-1", "2027-001", "2027-02-30", " 2027-01-02"])
    def test_campaign_ends_takes_only_a_real_yyyy_mm_dd_date(self, tmp_path, value):
        entry = {"name": "S", "slug": "s", "category": "sensors", "status": "beta", "description": "t"}
        errors = catalog._validate({**entry, "campaign_ends": value}, tmp_path / "s.yml")
        assert any("campaign_ends" in e for e in errors), value
        assert not any(
            "campaign_ends" in e
            for e in catalog._validate({**entry, "campaign_ends": "2027-01-02"}, tmp_path / "s.yml")
        )

    def test_onocoy_s_community_image_is_marked_third_party(self):
        svc = catalog.get_service("onocoy")
        assert catalog.is_third_party_image(svc)
        assert catalog.requires_third_party_secret_ack(svc)


class TestSerialDeviceAllowlist:
    def _onocoy_spec(self, **kw):
        # The deploy names the receiver it maps (main._build_deploy_devices).
        serial = [str(d).split(":")[0] for d in kw.get("devices") or [] if str(d).startswith("/dev/tty")]
        if serial and "env" not in kw:
            kw["env"] = {"SERIAL_DEVICE": serial[0]}
        return DeploySpec(image=catalog.get_service("onocoy")["docker"]["image"], **kw)

    @pytest.mark.parametrize(
        "device",
        [
            "/dev/ttyUSB0:/dev/ttyUSB0:rw",
            "/dev/ttyUSB1:/dev/ttyUSB1:rw",
            "/dev/ttyACM0:/dev/ttyACM0:rw",
            "/dev/ttyACM1:/dev/ttyACM1:w",
            "/dev/ttyUSB2:/dev/ttyUSB2:r",
        ],
    )
    def test_valid_serial_devices_allowed_when_opted_in(self, device):
        _validate_deploy_spec(self._onocoy_spec(devices=[device]), slug="onocoy")

    @pytest.mark.parametrize("slug", ["honeygain", "mysterium", "no-such-service"])
    @pytest.mark.parametrize("device", ["/dev/ttyUSB0:/dev/ttyUSB0:rw", "/dev/ttyACM0:/dev/ttyACM0:rw"])
    def test_serial_devices_refused_for_non_opted_in_services(self, slug, device):
        from fastapi import HTTPException

        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._onocoy_spec(devices=[device]), slug=slug)
        assert exc.value.status_code == 403

    @pytest.mark.parametrize(
        "device",
        [
            "/dev/mem",
            "/dev/sda",
            "/dev/ttyS0",
            "/dev/tty0",
            "/dev/ttyUSB*",
            "/dev/ttyUSB00",
            "/dev/ttyUSB0/",
            "/dev/ttyUSB0/../mem",
            "/dev/../dev/ttyUSB0",
            "/dev/ttyUSB0:/dev/mem",
            # Another serial path inside the container is a remap.
            "/dev/ttyUSB0:/dev/ttyACM1:rw",
            "/dev/ttyACM0:/dev/ttyACM1:r",
            "/dev/ttyACM0:/etc/passwd",
            "/dev/ttyUSB0:/dev/ttyUSB0:rwm",
            "/dev/ttyUSB0:/dev/ttyUSB0:m",
            # No permissions spelled out: Docker would grant rwm, mknod included.
            "/dev/ttyUSB0",
            "/dev/ttyACM0",
            "/dev/ttyUSB0:/dev/ttyUSB0",
            "/dev/ttyUSB0:/dev/ttyUSB0:",
            "/dev/ttyUSB0\x00",
            "/dev/net/tun",
        ],
    )
    def test_invalid_or_traversal_devices_refused_even_for_onocoy(self, device):
        from fastapi import HTTPException

        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._onocoy_spec(devices=[device]), slug="onocoy")
        assert exc.value.status_code == 403

    def test_privileged_still_refused_for_onocoy(self):
        from fastapi import HTTPException

        spec = self._onocoy_spec(devices=["/dev/ttyACM0:/dev/ttyACM0:rw"], privileged=True)
        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(spec, slug="onocoy")
        assert exc.value.status_code == 403
        from app.i18n import t

        assert exc.value.detail == t("worker.privileged_containers_not_allowed")

    def test_a_second_copy_never_takes_the_receiver(self):
        from fastapi import HTTPException

        from app import orchestrator

        device = "/dev/ttyUSB0:/dev/ttyUSB0:rw"
        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._onocoy_spec(devices=[device], instance=2), slug="onocoy")
        assert exc.value.status_code == 400
        with pytest.raises(orchestrator.ContainerRuntimeError) as err:
            orchestrator._validate_runtime_devices([device], "onocoy", instance=2)
        assert err.value.status_code == 400
        # The first copy keeps it.
        orchestrator._validate_runtime_devices([device], "onocoy", instance=1, env={"SERIAL_DEVICE": "/dev/ttyUSB0"})

    def test_one_receiver_per_service(self):
        from fastapi import HTTPException

        from app import orchestrator

        both = ["/dev/ttyUSB0:/dev/ttyUSB0:rw", "/dev/ttyACM0:/dev/ttyACM0:rw"]
        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._onocoy_spec(devices=both), slug="onocoy")
        assert exc.value.status_code == 403
        with pytest.raises(orchestrator.ContainerRuntimeError) as err:
            orchestrator._validate_runtime_devices(both, "onocoy")
        assert err.value.status_code == 403
        # One receiver beside a GPU grant is still fine.
        orchestrator._validate_runtime_devices(
            ["/dev/ttyUSB0:/dev/ttyUSB0:rw", "/dev/dri/renderD128"],
            "onocoy",
            ["/dev/dri/renderD128"],
            env={"SERIAL_DEVICE": "/dev/ttyUSB0"},
        )

    def test_orchestrator_runtime_device_guard(self):
        from app import orchestrator

        orchestrator._validate_runtime_devices(
            ["/dev/ttyUSB0:/dev/ttyUSB0:rw"], "onocoy", env={"SERIAL_DEVICE": "/dev/ttyUSB0"}
        )
        orchestrator._validate_runtime_devices(
            ["/dev/ttyACM0:/dev/ttyACM0:r"], "onocoy", env={"SERIAL_DEVICE": "/dev/ttyACM0"}
        )
        orchestrator._validate_runtime_devices(["/dev/net/tun"], "mysterium")
        with pytest.raises(orchestrator.ContainerRuntimeError):
            orchestrator._validate_runtime_devices(["/dev/ttyUSB0/../mem"], "onocoy")
        with pytest.raises(orchestrator.ContainerRuntimeError):
            orchestrator._validate_runtime_devices(["/dev/ttyUSB0:/dev/ttyUSB0:rw"], "honeygain")
        for bare in ("/dev/ttyACM0", "/dev/ttyUSB0:/dev/ttyUSB0", "/dev/ttyUSB0:/dev/ttyACM1:rw"):
            with pytest.raises(orchestrator.ContainerRuntimeError):
                orchestrator._validate_runtime_devices([bare], "onocoy")


class TestTheReceiverSettingMatchesItsMapping:
    """SERIAL_DEVICE names the receiver the service reads; the mapping must be that one."""

    def _spec(self, devices, env):
        return DeploySpec(image=catalog.get_service("onocoy")["docker"]["image"], devices=devices, env=env)

    @pytest.mark.parametrize(
        ("devices", "env"),
        [
            # Another device than the one the setting names.
            (["/dev/ttyUSB0:/dev/ttyUSB0:rw"], {"SERIAL_DEVICE": "/dev/ttyACM0"}),
            # A setting with no device mapped.
            ([], {"SERIAL_DEVICE": "/dev/ttyACM0"}),
            # A device mapped with no setting.
            (["/dev/ttyACM0:/dev/ttyACM0:rw"], {}),
            # Leading or trailing whitespace would stay in the container env.
            (["/dev/ttyACM0:/dev/ttyACM0:rw"], {"SERIAL_DEVICE": " /dev/ttyACM0"}),
            (["/dev/ttyACM0:/dev/ttyACM0:rw"], {"SERIAL_DEVICE": "/dev/ttyACM0 "}),
            ([], {"SERIAL_DEVICE": "   "}),
        ],
    )
    def test_a_mismatch_is_refused_by_the_worker_api_and_the_orchestrator(self, devices, env):
        from fastapi import HTTPException

        from app import orchestrator

        with pytest.raises(HTTPException) as exc:
            _validate_deploy_spec(self._spec(devices, env), slug="onocoy")
        assert exc.value.status_code == 403
        assert "SERIAL_DEVICE=" in exc.value.detail
        with pytest.raises(orchestrator.ContainerRuntimeError) as err:
            orchestrator._validate_runtime_devices(devices, "onocoy", env=env)
        assert err.value.status_code == 403

    def test_the_matching_receiver_passes(self):
        from app import orchestrator

        env = {"SERIAL_DEVICE": "/dev/ttyACM0"}
        _validate_deploy_spec(self._spec(["/dev/ttyACM0:/dev/ttyACM0:rw"], env), slug="onocoy")
        orchestrator._validate_runtime_devices(["/dev/ttyACM0:/dev/ttyACM0:rw"], "onocoy", env=env)

    def test_a_service_without_the_opt_in_ignores_the_setting(self):
        _validate_deploy_spec(DeploySpec(image="x/y:1", env={"SERIAL_DEVICE": "/dev/ttyACM0"}), slug="honeygain")


class TestSerialDevicesPassTheSocketProxy:
    """The proxy's device list must admit exactly what the worker lets a sensor service map."""

    @staticmethod
    def _sockguard_admits(device, allowed):
        # sockguard 2.4.10 bindPathAllowed (internal/filter/container_create.go):
        # an entry admits itself and paths under it after a "/".
        return any(a == "/" or device == a or device.startswith(a + "/") for a in allowed)

    def _allowed(self):
        import yaml

        from app import socket_policy

        return yaml.safe_load(socket_policy.policy())["request_body"]["container_create"]["allowed_devices"]

    @pytest.mark.parametrize("family", ["USB", "ACM"])
    @pytest.mark.parametrize("n", range(10))
    def test_every_serial_device_the_worker_accepts_passes_the_proxy(self, family, n):
        from app.worker_api import is_valid_serial_device

        device = f"/dev/tty{family}{n}"
        assert is_valid_serial_device(device)
        assert self._sockguard_admits(device, self._allowed())

    @pytest.mark.parametrize("device", ["/dev/ttyUSB10", "/dev/ttyACM42", "/dev/ttyS0", "/dev/tty0", "/dev/ttyUSB"])
    def test_what_the_worker_refuses_the_proxy_refuses_too(self, device):
        from app.worker_api import is_valid_serial_device

        assert not is_valid_serial_device(device)
        assert not self._sockguard_admits(device, self._allowed())

    def test_the_serial_entries_open_no_other_device_family(self):
        from app import socket_policy

        assert len(socket_policy.SERIAL_DEVICES) == 20
        assert not any(p.rstrip("/") in {"/dev", "/dev/tty"} for p in socket_policy.ALLOWED_DEVICES)


class TestSerialDevicesEverywhereElse:
    """Compose export, proxied copies and the guides index treat the receiver like the deploy does."""

    def _onocoy(self):
        return catalog.get_service("onocoy")

    def test_the_compose_export_maps_the_receiver_as_the_worker_does(self):
        from app import compose_generator

        block = compose_generator._service_to_compose(self._onocoy(), {"SERIAL_DEVICE": "/dev/ttyUSB1"})
        assert block["devices"] == ["/dev/ttyUSB1:/dev/ttyUSB1:rw"]
        assert not block.get("privileged")

    @pytest.mark.parametrize("device", ["/dev/sda", "/dev/ttyUSB0/../mem", "/dev/ttyS0"])
    def test_the_compose_export_maps_no_device_outside_the_serial_families(self, device):
        from app import compose_generator

        block = compose_generator._service_to_compose(self._onocoy(), {"SERIAL_DEVICE": device})
        assert "devices" not in block

    def test_a_service_without_the_flag_exports_no_serial_device(self):
        from app import compose_generator

        block = compose_generator._service_to_compose(
            catalog.get_service("honeygain"), {"SERIAL_DEVICE": "/dev/ttyUSB0", "HONEYGAIN_EMAIL": "a@b.c"}
        )
        assert not any("tty" in str(d) for d in block.get("devices") or [])

    def test_a_proxied_copy_is_refused_for_a_serial_device_service(self):
        from app import proxies

        assert proxies.refusal(self._onocoy())

    def test_the_guides_index_says_it_needs_a_receiver(self):
        import importlib.util
        from pathlib import Path

        path = Path(__file__).resolve().parent.parent / "scripts" / "sync_docs_nav.py"
        spec = importlib.util.spec_from_file_location("sync_docs_nav", path)
        nav = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(nav)
        onocoy = next(svc for svc in nav.load_services() if svc["slug"] == "onocoy")
        assert "USB receiver" in nav.needs(onocoy)


class TestOnocoyRunsTheImageItPins:
    """The receiver and credentials reach the image under the names it reads."""

    def _docker(self):
        return catalog.get_service("onocoy")["docker"]

    def test_the_credentials_use_the_image_s_variable_names(self):
        # docker-init.sh of simeononsecurity/docker-rtklib-onocoy-rtkdirect
        # streams only when ONOCOY_USERNAME and ONOCOY_PASSWORD are both set.
        keys = {var["key"] for var in self._docker()["env"]}
        assert {"SERIAL_DEVICE", "BAUD_RATE", "ONOCOY_USERNAME", "ONOCOY_PASSWORD"} <= keys
        assert not any(key.startswith("NTRIP_") for key in keys)

    def _run_entrypoint(self, tmp_path, env, init_body):
        import shutil
        import subprocess

        sh = shutil.which("sh")
        if not sh or not shutil.which("mkfifo") or not shutil.which("awk"):
            pytest.skip("needs sh, mkfifo and awk")
        entrypoint = self._docker()["entrypoint"]
        assert entrypoint[:2] == ["/bin/sh", "-c"]
        assert "exec /app/docker-init.sh" in entrypoint[2]
        init = tmp_path / "docker-init.sh"
        init.write_text("#!/bin/sh\n" + init_body)
        init.chmod(0o755)
        script = (
            entrypoint[2].replace("/app/docker-init.sh", str(init)).replace("/tmp/onocoy-log", str(tmp_path / "log"))
        )
        out = subprocess.run(
            [sh, "-c", script], env={"PATH": "/usr/bin:/bin", **env}, capture_output=True, text=True, timeout=20
        )
        return out.stdout + out.stderr

    @pytest.mark.parametrize(("device", "port"), [("/dev/ttyACM0", "ttyACM0"), ("/dev/ttyUSB7", "ttyUSB7")])
    def test_the_entrypoint_hands_the_image_the_device_name_without_dev(self, tmp_path, device, port):
        out = self._run_entrypoint(tmp_path, {"SERIAL_DEVICE": device}, 'printf "port=%s\\n" "$USB_PORT"\n')
        assert out.strip() == f"port={port}"

    def test_a_restart_with_the_last_run_s_fifo_still_there_starts(self, tmp_path):
        import os

        os.mkfifo(tmp_path / "log")
        out = self._run_entrypoint(tmp_path, {"SERIAL_DEVICE": "/dev/ttyUSB3"}, 'printf "port=%s\\n" "$USB_PORT"\n')
        assert out.strip() == "port=ttyUSB3"

    def test_the_station_credential_must_be_one_line(self):
        import re

        var = next(v for v in self._docker()["env"] if v["key"] == "ONOCOY_" + "PASSWORD")
        assert re.fullmatch(var["pattern"], "x|y.z*w&v\\u[t]s$")
        for value in ("first\nsecond", "first\rsecond", "one\n"):
            assert not re.fullmatch(var["pattern"], value)

    @pytest.mark.parametrize("value", ["first\nsecond", "first\rsecond", "one\n"])
    def test_the_wrapper_refuses_a_credential_that_spans_lines(self, tmp_path, value):
        # A Compose export runs the wrapper without the deploy check, and the
        # log filter matches the value only within one line.
        env = {"SERIAL_DEVICE": "/dev/ttyUSB0", "ONOCOY_" + "PASSWORD": value}
        out = self._run_entrypoint(tmp_path, env, 'echo "$ONOCOY_PASSWORD"\necho started\n')
        assert "started" not in out
        assert "first" not in out and "one" not in out.replace("on one line", "")
        assert "must be on one line" in out

    # Placeholder station values, chosen to include regex and sed metacharacters.
    @pytest.mark.parametrize("value", ["opaque42", "a", "x|y.z*w&v\\u[t]s$", "redacted"])
    def test_the_container_log_never_carries_the_station_credential(self, tmp_path, value):
        # What the pinned docker-init.sh prints: the value on its own line,
        # and again in each command line its retry loop logs, on stderr.
        init = (
            'echo "ONOCOY_PASSWORD: $ONOCOY_PASSWORD"\n'
            'echo "ntrips://:${ONOCOY_PASSWORD}@servers.onocoy.com:2101/user#rtcm3 -c $ONOCOY_PASSWORD" >&2\n'
            "echo done\n"
        )
        env = {"SERIAL_DEVICE": "/dev/ttyUSB0", "ONOCOY_" + "PASSWORD": value}
        out = self._run_entrypoint(tmp_path, env, init)
        assert "done" in out
        assert out.count("[redacted]") == 3
        assert value not in out.replace("[redacted]", "")


class TestOneReceiverOneCopy:
    def test_a_serial_device_service_runs_one_copy_per_worker(self):
        from app import main

        limit, reason = main.scaling_limit(catalog.get_service("onocoy"))
        assert limit == 1
        assert "onocoy" in reason


class TestDriftKnowsTheReceiver:
    SHAPE = {"devices": ["/dev/ttyUSB1"], "cap_add": [], "privileged": False, "network_mode": "", "ports": []}

    def _device_findings(self, recorded, shape=None):
        from app import drift

        found = drift.container_drift(catalog.get_service("onocoy"), dict(shape or self.SHAPE), recorded)
        return [f for f in found if "device" in f]

    def test_the_recorded_receiver_is_not_drift(self):
        assert self._device_findings({"env": {"SERIAL_DEVICE": "/dev/ttyUSB1"}}) == []

    def test_another_receiver_than_the_record_names_is_drift(self):
        found = self._device_findings({"env": {"SERIAL_DEVICE": "/dev/ttyACM0"}})
        assert any("/dev/ttyUSB1" in f for f in found)
        assert any("/dev/ttyACM0" in f for f in found)

    def test_with_no_record_the_receiver_is_left_unjudged(self):
        assert self._device_findings(None) == []

    def test_a_record_without_serial_device_falls_back_to_the_catalog_default(self):
        default_shape = {**self.SHAPE, "devices": ["/dev/ttyACM0"]}
        assert self._device_findings({"env": {}}, shape=default_shape) == []
        assert self._device_findings({}, shape=default_shape) == []
        found = self._device_findings({"env": {}})
        assert any("/dev/ttyUSB1" in f for f in found)
        assert any("/dev/ttyACM0" in f for f in found)

    def test_a_record_with_empty_serial_device_does_not_fall_back_to_default(self):
        default_shape = {**self.SHAPE, "devices": ["/dev/ttyACM0"]}
        found = self._device_findings({"env": {"SERIAL_DEVICE": ""}}, shape=default_shape)
        assert any("/dev/ttyACM0" in f for f in found)

    def test_a_service_without_the_flag_still_flags_a_serial_device(self):
        from app import drift

        found = drift.container_drift(catalog.get_service("honeygain"), dict(self.SHAPE), None)
        assert any("/dev/ttyUSB1" in f for f in found)


def test_the_setup_wizard_offers_every_catalog_category():
    from pathlib import Path

    html = (Path(__file__).resolve().parent.parent / "app" / "templates" / "setup.html").read_text()
    for category in catalog._CATEGORIES:
        # Each checkbox is named by its visible label, so a screen reader reads it.
        assert (
            f'<input type="checkbox" value="{category}" aria-labelledby="setup-cat-{category}" '
            f'aria-describedby="setup-cat-{category}-desc">'
        ) in html, category
        assert f"id=\"setup-cat-{category}\">{{{{ t('setup.category.{category}') }}}}" in html, category
        assert f"id=\"setup-cat-{category}-desc\">{{{{ t('setup.category.{category}.desc') }}}}" in html, category
