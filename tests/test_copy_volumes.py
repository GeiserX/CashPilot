"""Each copy of a service with docker.volume_per_copy keeps its own named volume.

Traffmonetizer keeps its device id in a file under $HOME. Without a volume, every
recreate (an image update, a redeploy) registers a new device. Copies cannot
share one volume either: the file maps the IP to one device id, so every copy
on the box would report as the same device. So copy N mounts ``<volume>-N``.
"""

from __future__ import annotations

from unittest.mock import MagicMock, patch

import pytest
from fastapi import HTTPException

from app import catalog, main, orchestrator
from app.constants import MAX_INSTANCES
from tests.test_scale_instances import SCALABLE, _deploy, _worker

PER_COPY = {
    **SCALABLE,
    "docker": {**SCALABLE["docker"], "volumes": ["demo-data:/var/lib/demo"], "volume_per_copy": True},
}
FEATURES = ("instances", "copy_volumes")


def _sources(spec):
    return sorted(spec["volumes"])


class TestTheCatalog:
    def test_traffmonetizer_keeps_its_home_in_a_volume(self):
        docker = catalog.get_service("traffmonetizer")["docker"]
        assert docker["volumes"] == ["traffmonetizer-data:/var/lib/tm"]
        assert docker["volume_per_copy"] is True
        home = next(v for v in docker["env"] if v["key"] == "HOME")
        assert home["default"] == "/var/lib/tm"

    def test_traffmonetizer_still_scales(self):
        assert main.scaling_limit(catalog.get_service("traffmonetizer"))[0] == MAX_INSTANCES

    def test_a_per_copy_service_with_a_host_folder_is_refused(self):
        errors = catalog.validate_volume_per_copy(
            {"docker": {"volumes": ["/srv/demo:/data"], "volume_per_copy": True}}, "demo.yml"
        )
        assert errors and "named volume" in errors[0]

    @pytest.mark.parametrize(
        ("docker", "says"),
        [
            ({"volumes": [], "volume_per_copy": True}, "needs docker.volumes"),
            ({"volumes": ["a:/b"], "volume_per_copy": True, "critical_volumes": [{"target": "/b"}]}, "critical"),
            ({"volumes": ["demo-data"], "volume_per_copy": True}, "name:/absolute/target"),
            ({"volumes": ["demo-${ID}:/data"], "volume_per_copy": True}, "name:/absolute/target"),
            ({"volumes": ["sub/dir:/data"], "volume_per_copy": True}, "name:/absolute/target"),
            ({"volumes": ["demo-data:data"], "volume_per_copy": True}, "name:/absolute/target"),
        ],
    )
    def test_a_malformed_per_copy_entry_is_refused(self, docker, says):
        errors = catalog.validate_volume_per_copy({"docker": docker}, "x.yml")
        assert errors and says in errors[0]

    def test_only_a_boolean_is_accepted(self):
        errors = catalog.validate_volume_per_copy({"docker": {"volumes": ["a:/b"], "volume_per_copy": "yes"}}, "x.yml")
        assert errors and "boolean" in errors[0]


class TestTheUI:
    def test_a_named_volume_per_copy_does_not_cap_the_copies(self):
        assert main.scaling_limit(PER_COPY) == (MAX_INSTANCES, "")

    def test_a_shared_volume_still_caps_the_copies(self):
        shared = {**SCALABLE, "docker": {**SCALABLE["docker"], "volumes": ["demo-data:/var/lib/demo"]}}
        assert main.scaling_limit(shared)[0] == 1

    def test_two_copies_get_two_volumes(self):
        deploys, _, _ = _deploy(2, svc=PER_COPY, worker=_worker(features=FEATURES))
        assert [_sources(d) for d in deploys] == [["demo-data"], ["demo-data-2"]]
        assert all(d["volumes"][s]["bind"] == "/var/lib/demo" for d in deploys for s in d["volumes"])

    def test_a_redeploy_keeps_each_copy_on_its_own_volume(self):
        recorded = {
            "image": "demo/demo",
            "env": {"TOKEN": "t"},
            "volumes": {"demo-data": {"bind": "/var/lib/demo", "mode": "rw"}},
            "instances": 3,
        }
        deploys, _, _ = _deploy(None, svc=PER_COPY, recorded=recorded, worker=_worker(FEATURES, copies=(1, 2, 3)))
        assert [_sources(d) for d in deploys] == [["demo-data"], ["demo-data-2"], ["demo-data-3"]]

    def test_an_older_worker_is_refused_rather_than_sent_a_shared_volume(self):
        with pytest.raises(HTTPException) as err:
            _deploy(2, svc=PER_COPY, worker=_worker(features=("instances",)))
        assert err.value.status_code == 409

    def test_an_older_worker_still_runs_the_first_copy(self):
        deploys, _, _ = _deploy(1, svc=PER_COPY, worker=_worker(features=("instances",)))
        assert [_sources(d) for d in deploys] == [["demo-data"]]


class TestTheWorker:
    def _spec(self, **kw):
        from app.worker_api import DeploySpec

        return DeploySpec(image="demo/demo", **kw)

    def _validate(self, spec, svc=PER_COPY):
        from app import worker_api

        with patch.object(worker_api, "_catalog_service", return_value=svc):
            worker_api._validate_deploy_spec(spec, "demo")

    def test_a_copy_on_its_own_volume_is_accepted(self):
        self._validate(self._spec(instance=2, volumes={"demo-data-2": {"bind": "/var/lib/demo", "mode": "rw"}}))

    @pytest.mark.parametrize(
        "volumes",
        [
            {"demo-data": {"bind": "/var/lib/demo", "mode": "rw"}},  # copy 1's volume
            {"demo-data-3": {"bind": "/var/lib/demo", "mode": "rw"}},  # another copy's
            {"demo-data-2": {"bind": "/elsewhere", "mode": "rw"}},  # wrong target
            {"/srv/demo": {"bind": "/var/lib/demo", "mode": "rw"}},  # a host folder
            {"demo-data-2": {"bind": "/var/lib/demo"}, "extra": {"bind": "/x"}},  # one more
        ],
    )
    def test_a_copy_on_any_other_mount_is_refused(self, volumes):
        with pytest.raises(HTTPException) as err:
            self._validate(self._spec(instance=2, volumes=volumes))
        assert err.value.status_code == 400

    def test_a_service_without_the_flag_still_refuses_volumes_on_copies(self):
        with pytest.raises(HTTPException):
            self._validate(self._spec(instance=2, volumes={"demo-data-2": {"bind": "/var/lib/demo"}}), svc=SCALABLE)

    def test_the_heartbeat_advertises_copy_volumes(self):
        from pathlib import Path

        src = (Path(__file__).resolve().parents[1] / "app" / "worker_api.py").read_text(encoding="utf-8")
        # Outside every docker_ok branch: a worker always takes copy volumes.
        assert '\n    features.append("copy_volumes")\n' in src


class TestTheRemoval:
    def test_removing_a_copy_removes_its_own_volume(self):
        copy = MagicMock()
        copy.name = "cashpilot-demo-2"
        copy.attrs = {"Mounts": [{"Type": "volume", "Name": "demo-data-2", "Destination": "/var/lib/demo"}]}
        client = MagicMock()
        with (
            patch.object(orchestrator, "_find_container", return_value=copy),
            patch.object(orchestrator, "_identity_entry", return_value={}),
            patch.object(orchestrator, "_remove_container"),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "get_service", return_value=PER_COPY),
        ):
            orchestrator.remove_instance("demo", 2)
        client.volumes.get.assert_called_once_with("demo-data-2")
        client.volumes.get.return_value.remove.assert_called_once()

    def test_removing_a_copy_never_removes_the_first_copys_volume(self):
        copy = MagicMock()
        copy.attrs = {"Mounts": [{"Type": "volume", "Name": "demo-data", "Destination": "/var/lib/demo"}]}
        client = MagicMock()
        with (
            patch.object(orchestrator, "_find_container", return_value=copy),
            patch.object(orchestrator, "_identity_entry", return_value={}),
            patch.object(orchestrator, "_remove_container"),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "get_service", return_value=PER_COPY),
        ):
            orchestrator.remove_instance("demo", 2)
        client.volumes.get.assert_not_called()


class TestTheRealTraffmonetizer:
    def test_two_copies_reach_the_worker_on_their_own_volumes_with_home_set(self):
        from app import worker_api
        from app.worker_api import DeploySpec

        svc = catalog.get_service("traffmonetizer")
        deploys, _, _ = _deploy(2, svc=svc, worker=_worker(features=FEATURES), env={"TRAFFMONETIZER_TOKEN": "t"})
        assert [_sources(d) for d in deploys] == [["traffmonetizer-data"], ["traffmonetizer-data-2"]]
        assert [d["env"]["HOME"] for d in deploys] == ["/var/lib/tm", "/var/lib/tm"]
        names = [d["command"].split("--device-name ")[1] for d in deploys]
        assert names[1] == names[0] + "-2"
        for d in deploys:
            spec = DeploySpec(**{k: v for k, v in d.items() if k in DeploySpec.model_fields})
            worker_api._validate_deploy_spec(spec, "traffmonetizer")


class TestTheWholeServiceRemoval:
    def _copy(self):
        from app.constants import LABEL_INSTANCE

        extra = MagicMock()
        extra.name = "cashpilot-demo-2"
        extra.labels = {LABEL_INSTANCE: "2"}
        extra.attrs = {"Mounts": [{"Type": "volume", "Name": "demo-data-2", "Destination": "/var/lib/demo"}]}
        return extra

    def _remove(self, delete_volumes, fail=None):
        extra = self._copy()
        if fail is not None:
            extra.client.volumes.get.return_value.remove.side_effect = fail
        report = {}
        with (
            patch.object(orchestrator, "service_instances", return_value=[extra]),
            patch.object(orchestrator, "_instance_of", return_value=2),
            patch.object(orchestrator.secret_env, "volume_of", return_value=None),
            patch.object(orchestrator.secret_env, "remove_volume"),
            patch.object(orchestrator, "get_service", return_value=PER_COPY),
        ):
            assert orchestrator.remove_extra_instances("demo", delete_volumes, report) == ["cashpilot-demo-2"]
        return extra.client.volumes, report

    def test_deleting_the_data_deletes_each_copys_volume(self):
        volumes, report = self._remove(True)
        volumes.get.assert_called_once_with("demo-data-2")
        volumes.get.return_value.remove.assert_called_once()
        assert report == {"deleted_volumes": ["demo-data-2"]}

    def test_a_copys_volume_docker_refuses_is_reported(self):
        from docker.errors import APIError

        volumes, report = self._remove(True, fail=APIError("in use"))
        assert report == {"failed_volumes": ["demo-data-2"]}

    def test_keeping_the_data_keeps_each_copys_volume(self):
        volumes, report = self._remove(False)
        volumes.get.assert_not_called()
        assert report == {}


class TestAnUpgradedTraffmonetizer:
    """A deployment from before the volume existed: no HOME, no volumes, two copies."""

    RECORDED = {"image": "traffmonetizer/cli_v2", "env": {"TRAFFMONETIZER_TOKEN": "t"}, "volumes": {}, "instances": 2}

    def test_its_first_redeploy_gives_each_copy_home_and_its_own_volume(self):
        svc = catalog.get_service("traffmonetizer")
        deploys, _, record = _deploy(
            None, svc=svc, recorded=self.RECORDED, worker=_worker(FEATURES, copies=(1, 2)), env={}
        )
        assert [_sources(d) for d in deploys] == [["traffmonetizer-data"], ["traffmonetizer-data-2"]]
        assert [d["env"]["HOME"] for d in deploys] == ["/var/lib/tm", "/var/lib/tm"]
        assert record["volumes"] == {"traffmonetizer-data": {"bind": "/var/lib/tm", "mode": "rw"}}

    def test_a_blank_home_falls_back_to_the_default(self):
        svc = catalog.get_service("traffmonetizer")
        deploys, _, _ = _deploy(1, svc=svc, worker=_worker(FEATURES), env={"TRAFFMONETIZER_TOKEN": "t", "HOME": ""})
        assert deploys[0]["env"]["HOME"] == "/var/lib/tm"

    def test_another_home_is_refused(self):
        svc = catalog.get_service("traffmonetizer")
        with pytest.raises(HTTPException) as err:
            _deploy(1, svc=svc, worker=_worker(FEATURES), env={"TRAFFMONETIZER_TOKEN": "t", "HOME": "/root"})
        assert err.value.status_code == 400


class TestNamesThatCannotCollide:
    """Copy N mounts <volume>-N, so no declared volume may be another's copy name."""

    @pytest.mark.parametrize(
        "volumes",
        [
            ["a:/one", "a-2:/two"],  # copy 2 of a would mount a-2, copy 1's second volume
            ["a-17:/two", "a:/one"],  # any copy number, in any order
            ["a:/one", "a:/two"],  # one name twice: copy 1 would mount it at one target only
        ],
    )
    def test_a_name_another_copy_would_take_is_refused(self, volumes):
        errors = catalog.validate_volume_per_copy({"docker": {"volumes": volumes, "volume_per_copy": True}}, "x.yml")
        assert errors and "collide" in errors[0]

    @pytest.mark.parametrize(
        "volumes",
        [
            ["a:/one"],
            ["a:/one", "b:/two"],
            ["a:/one", "a-b:/two"],  # not a copy number
            ["a-2:/one"],  # alone, a-2 is a plain name: its copies are a-2-2, a-2-3
        ],
    )
    def test_names_that_never_meet_are_accepted(self, volumes):
        assert (
            catalog.validate_volume_per_copy({"docker": {"volumes": volumes, "volume_per_copy": True}}, "x.yml") == []
        )


class TestOnlyPlainMappings:
    """The same rule as CashPilot-Desktop's volumePerCopyProblem: name:/target[:ro|rw], nothing else."""

    @pytest.mark.parametrize(
        "mapping",
        [
            "C:/data:/var/lib/tm",  # a Windows folder would read as volume "C" at /data
            "C:\\data:/var/lib/tm",
            "tm-data:/var/lib/tm\\x",
            "tm-data:/var/lib/tm:/x",  # an unknown mode
            "tm-data:/var/lib/tm:z",
            "tm-data:/var/lib/tm:ro:rw",
            "tm-data:/var/lib/tm:",
        ],
    )
    def test_an_odd_mapping_is_refused(self, mapping):
        errors = catalog.validate_volume_per_copy({"docker": {"volumes": [mapping], "volume_per_copy": True}}, "x.yml")
        assert errors and "name:/absolute/target" in errors[0]

    @pytest.mark.parametrize("mapping", ["tm-data:/var/lib/tm", "tm_data.1:/var/lib/tm:ro", "tm-data:/var/lib/tm:rw"])
    def test_a_plain_mapping_is_accepted(self, mapping):
        assert (
            catalog.validate_volume_per_copy({"docker": {"volumes": [mapping], "volume_per_copy": True}}, "x.yml") == []
        )


class TestARecordOfOneCopy:
    """A raw deploy of copy 2 saves copy 2's spec as the worker's record.

    The next normal deploy must still put copy 1 on the catalogue's volume and
    copy 2 on <volume>-2, never derive a name from copy 2's.
    """

    RECORDED = {
        "image": "demo/demo",
        "env": {"TOKEN": "t"},
        "instance": 2,
        "volumes": {"demo-data-2": {"bind": "/var/lib/demo", "mode": "rw"}},
    }

    def test_the_next_deploy_puts_each_copy_on_its_own_volume(self):
        deploys, _, record = _deploy(2, svc=PER_COPY, recorded=self.RECORDED, worker=_worker(FEATURES, copies=(1, 2)))
        assert [_sources(d) for d in deploys] == [["demo-data"], ["demo-data-2"]]
        assert record["volumes"] == {"demo-data": {"bind": "/var/lib/demo", "mode": "rw"}}

    def test_each_copy_passes_the_workers_check(self):
        from app import worker_api
        from app.worker_api import DeploySpec

        deploys, _, _ = _deploy(3, svc=PER_COPY, recorded=self.RECORDED, worker=_worker(FEATURES, copies=(1, 2)))
        for d in deploys[1:]:
            spec = DeploySpec(**{k: v for k, v in d.items() if k in DeploySpec.model_fields})
            with patch.object(worker_api, "_catalog_service", return_value=PER_COPY):
                worker_api._validate_deploy_spec(spec, "demo")

    def test_a_copy_spec_already_renamed_is_not_renamed_again(self):
        copy = main._instance_spec(
            {"env": {}, "volumes": {"demo-data-2": {"bind": "/var/lib/demo", "mode": "rw"}}}, 3, PER_COPY["docker"]
        )
        assert _sources(copy) == ["demo-data-3"]


class TestAScaleDownThatLeavesAVolume:
    def _remove_instance(self, fail):
        copy = MagicMock()
        copy.name = "cashpilot-demo-2"
        copy.attrs = {"Mounts": [{"Type": "volume", "Name": "demo-data-2", "Destination": "/var/lib/demo"}]}
        client = MagicMock()
        client.volumes.get.return_value.remove.side_effect = fail
        with (
            patch.object(orchestrator, "_find_container", return_value=copy),
            patch.object(orchestrator, "_identity_entry", return_value={}),
            patch.object(orchestrator, "_remove_container"),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "get_service", return_value=PER_COPY),
        ):
            return orchestrator.remove_instance("demo", 2)

    def test_a_volume_docker_refuses_is_reported(self):
        from docker.errors import APIError

        result = self._remove_instance(APIError("in use"))
        assert result["failed_volumes"] == ["demo-data-2"]
        assert "deleted_volumes" not in result

    def test_a_volume_already_gone_counts_as_deleted(self):
        from docker.errors import NotFound

        result = self._remove_instance(NotFound("gone"))
        assert result["deleted_volumes"] == ["demo-data-2"]
        assert "failed_volumes" not in result

    def test_a_deleted_volume_is_reported(self):
        result = self._remove_instance(None)
        assert result["deleted_volumes"] == ["demo-data-2"]

    def test_a_transport_error_is_reported_not_raised(self):
        import requests

        result = self._remove_instance(requests.exceptions.ReadTimeout("slow"))
        assert result["failed_volumes"] == ["demo-data-2"]

    def test_the_deploy_says_which_volume_stayed(self):
        recorded = {
            "image": "demo/demo",
            "env": {"TOKEN": "t"},
            "volumes": {"demo-data": {"bind": "/var/lib/demo", "mode": "rw"}},
            "instances": 2,
        }
        response = {}
        _deploy(
            1,
            svc=PER_COPY,
            recorded=recorded,
            worker=_worker(FEATURES, copies=(1, 2)),
            removed={"failed_volumes": ["demo-data-2"]},
            response=response,
        )
        assert response["failed_volumes"] == ["demo-data-2"]
        assert any("demo-data-2" in note for note in response["kept_from_previous_deployment"])


class TestAWholeServiceRemovalOverASlowDocker:
    def test_a_transport_error_is_reported_and_the_next_copy_still_goes(self):
        import requests

        from app.constants import LABEL_INSTANCE

        copies = []
        for n in (2, 3):
            extra = MagicMock()
            extra.name = f"cashpilot-demo-{n}"
            extra.labels = {LABEL_INSTANCE: str(n)}
            extra.attrs = {"Mounts": [{"Type": "volume", "Name": f"demo-data-{n}", "Destination": "/var/lib/demo"}]}
            copies.append(extra)
        copies[0].client.volumes.get.return_value.remove.side_effect = requests.exceptions.ReadTimeout("slow")
        report = {}
        with (
            patch.object(orchestrator, "service_instances", return_value=copies),
            patch.object(orchestrator, "_instance_of", side_effect=lambda c: int(c.labels["cashpilot.instance"])),
            patch.object(orchestrator.secret_env, "volume_of", return_value=None),
            patch.object(orchestrator.secret_env, "remove_volume"),
            patch.object(orchestrator, "get_service", return_value=PER_COPY),
        ):
            removed = orchestrator.remove_extra_instances("demo", True, report)
        assert removed == ["cashpilot-demo-2", "cashpilot-demo-3"]
        assert report == {"failed_volumes": ["demo-data-2"], "deleted_volumes": ["demo-data-3"]}
