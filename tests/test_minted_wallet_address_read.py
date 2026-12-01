"""Tests for CashPilot-ha2b: narrow worker primitive for reading a minted wallet's address."""

from __future__ import annotations

import asyncio
import io
import json
import tarfile
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

import pytest

from app import catalog, payout_read, payout_registry

EVM_ADDRESS = "0x1111111111111111111111111111111111111111"
SOL_ADDRESS = "7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU"


def _make_tar(name: str, data: bytes, *, linkname: str | None = None) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        info = tarfile.TarInfo(name=name)
        if linkname is not None:
            info.type = tarfile.SYMTYPE
            info.linkname = linkname
            tf.addfile(info)
        else:
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


class _TrackingStream:
    """Chunked iterator that records whether close() was called."""

    def __init__(self, payload: bytes, chunk_size: int = 512):
        self._payload = payload
        self._chunk_size = chunk_size
        self.closed = False

    def __iter__(self):
        for i in range(0, len(self._payload), self._chunk_size):
            yield self._payload[i : i + self._chunk_size]

    def close(self) -> None:
        self.closed = True


def _minted_service(
    *,
    slug: str = "sample-minted",
    chain: str = "ethereum",
    target: str = "/home/node/.node",
    path: str = "/home/node/.node/wallet.json",
    fmt: str = "json",
    field: str = "address",
    critical_volumes: list[dict] | None = None,
) -> dict:
    vols = [{"target": target, "holds": "Node wallet keyfile"}] if critical_volumes is None else critical_volumes
    return {
        "slug": slug,
        "name": "Sample Minted",
        "category": "depin",
        "status": "live",
        "docker": {
            "image": "example/node:1.0.0",
            "critical_volumes": vols,
        },
        "payout": {
            "model": "minted",
            "chain": chain,
            "address_file": {
                "path": path,
                "format": fmt,
                "field": field,
            },
        },
    }


class TestCatalogValidation:
    def test_valid_address_file_inside_critical_volume_passes(self):
        svc = _minted_service()
        assert catalog.validate_payout_address_file(svc, "sample.yml") == []

    def test_path_outside_critical_volume_is_rejected(self):
        svc = _minted_service(path="/etc/passwd")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors
        assert any("critical_volumes" in e for e in errors)

    def test_path_equal_to_critical_volume_dir_is_rejected(self):
        svc = _minted_service(target="/home/node/.node", path="/home/node/.node")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_path_prefix_trap_is_rejected(self):
        # /home/node/.node-evil/wallet.json shares a string prefix with /home/node/.node
        # but is NOT inside it.
        svc = _minted_service(target="/home/node/.node", path="/home/node/.node-evil/wallet.json")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_dotdot_traversal_escaping_critical_volume_is_rejected(self):
        svc = _minted_service(target="/home/node/.node", path="/home/node/.node/../secret.json")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_relative_path_is_rejected(self):
        svc = _minted_service(path="wallet.json")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_no_critical_volumes_is_rejected(self):
        svc = _minted_service(critical_volumes=[])
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_unsupported_format_is_rejected(self):
        svc = _minted_service(fmt="raw")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_unknown_chain_is_rejected(self):
        svc = _minted_service(chain="not-a-chain")
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_unexpected_keys_are_rejected(self):
        svc = _minted_service()
        svc["payout"]["address_file"]["extra"] = "nope"
        errors = catalog.validate_payout_address_file(svc, "sample.yml")
        assert errors

    def test_shipped_catalog_has_no_unverified_address_file_declarations(self):
        """CashPilot-ha2b stays dormant until a real deployment confirms the keyfile shape."""
        catalog.load_services()
        declared = [
            svc["slug"]
            for svc in catalog.get_services()
            if isinstance((svc.get("payout") or {}).get("address_file"), dict)
        ]
        assert declared == []


class TestNarrowWorkerPrimitive:
    def test_extracts_valid_evm_address_and_drops_private_key(self):
        keyfile = json.dumps(
            {
                "address": EVM_ADDRESS,
                "private_key": "0x" + "ab" * 32,
                "mnemonic": "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            }
        ).encode()
        tar_bytes = _make_tar("wallet.json", keyfile)
        stream = _TrackingStream(tar_bytes)
        container = SimpleNamespace(
            status="running",
            labels={"cashpilot.instance": "1"},
            get_archive=lambda path: (stream, {"size": len(keyfile)}),
        )
        svc = _minted_service()

        with (
            patch.object(payout_read.orchestrator, "service_instances", return_value=[container]),
            patch.object(payout_read.orchestrator, "_instance_of", return_value=1),
        ):
            rows = payout_read.read_all([svc])

        assert stream.closed
        assert rows == [{"slug": "sample-minted", "instance": 1, "address": EVM_ADDRESS}]
        assert "ab" * 32 not in json.dumps(rows)
        assert "abandon" not in json.dumps(rows)

    def test_extracts_nested_dotted_field_for_solana(self):
        keyfile = json.dumps({"wallet": {"publicKey": SOL_ADDRESS}, "secretKey": [1, 2, 3]}).encode()
        tar_bytes = _make_tar("wallet.json", keyfile)
        stream = _TrackingStream(tar_bytes)
        container = SimpleNamespace(
            status="running",
            labels={"cashpilot.instance": "1"},
            get_archive=lambda path: (stream, {"size": len(keyfile)}),
        )
        svc = _minted_service(chain="solana", field="wallet.publicKey")

        with (
            patch.object(payout_read.orchestrator, "service_instances", return_value=[container]),
            patch.object(payout_read.orchestrator, "_instance_of", return_value=1),
        ):
            rows = payout_read.read_all([svc])

        assert rows == [{"slug": "sample-minted", "instance": 1, "address": SOL_ADDRESS}]

    @pytest.mark.parametrize(
        "bad_address",
        [
            "0x" + "de" * 32,  # 32-byte hex private key
            "deadbeef" * 8,  # bare 64-hex private key
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            "5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ",  # WIF private key
            "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----",
            "",
        ],
    )
    def test_key_shaped_material_in_address_field_is_rejected(self, bad_address):
        """A keyfile whose 'address' field holds key-shaped material must be rejected, never passed through."""
        keyfile = json.dumps({"address": bad_address}).encode()
        tar_bytes = _make_tar("wallet.json", keyfile)
        stream = _TrackingStream(tar_bytes)
        container = SimpleNamespace(
            status="running",
            labels={"cashpilot.instance": "1"},
            get_archive=lambda path: (stream, {"size": len(keyfile)}),
        )
        svc = _minted_service(chain="ethereum")

        with (
            patch.object(payout_read.orchestrator, "service_instances", return_value=[container]),
            patch.object(payout_read.orchestrator, "_instance_of", return_value=1),
        ):
            rows = payout_read.read_all([svc])

        assert rows == [{"slug": "sample-minted", "instance": 1, "address": None, "error": "unreadable"}]
        assert bad_address not in json.dumps(rows) or bad_address == ""

    def test_symlink_in_archive_is_rejected(self):
        tar_bytes = _make_tar("wallet.json", b"", linkname="/etc/shadow")
        stream = _TrackingStream(tar_bytes)
        container = SimpleNamespace(
            status="running",
            labels={"cashpilot.instance": "1"},
            get_archive=lambda path: (stream, {"size": 0}),
        )
        svc = _minted_service()

        with (
            patch.object(payout_read.orchestrator, "service_instances", return_value=[container]),
            patch.object(payout_read.orchestrator, "_instance_of", return_value=1),
        ):
            rows = payout_read.read_all([svc])

        assert stream.closed
        assert rows == [{"slug": "sample-minted", "instance": 1, "address": None, "error": "unreadable"}]

    def test_oversized_file_is_rejected_and_stream_closed(self):
        huge = b"{" + b" " * (payout_read.MAX_ADDRESS_FILE_ARCHIVE_BYTES + 4096) + b"}"
        tar_bytes = _make_tar("wallet.json", huge)
        stream = _TrackingStream(tar_bytes)
        container = SimpleNamespace(
            status="running",
            labels={"cashpilot.instance": "1"},
            get_archive=lambda path: (stream, {"size": len(huge)}),
        )
        svc = _minted_service()

        with (
            patch.object(payout_read.orchestrator, "service_instances", return_value=[container]),
            patch.object(payout_read.orchestrator, "_instance_of", return_value=1),
        ):
            rows = payout_read.read_all([svc])

        assert stream.closed
        assert rows == [{"slug": "sample-minted", "instance": 1, "address": None, "error": "unreadable"}]

    def test_file_readers_refuses_path_outside_critical_volumes(self):
        svc = _minted_service(path="/etc/passwd")
        assert payout_read.file_readers([svc]) == {}


class TestRegistryIntegration:
    def test_registry_surfaces_read_minted_address(self):
        svc = _minted_service()
        workers = [
            {
                "id": 1,
                "name": "box-a",
                "status": "online",
                "system_info": json.dumps({"os": "Linux", "docker_available": True}),
                "containers": json.dumps([{"slug": "sample-minted", "status": "running"}]),
                "apps": "[]",
            }
        ]
        read_addresses = AsyncMock(return_value=[{"slug": "sample-minted", "instance": 1, "address": EVM_ADDRESS}])

        async def go():
            with (
                patch.object(payout_registry.catalog, "get_services", return_value=[svc]),
                patch.object(payout_registry.database, "get_deployments", AsyncMock(return_value=[])),
                patch.object(payout_registry.database, "list_workers", AsyncMock(return_value=workers)),
                patch.object(payout_registry.database, "get_state_backups", AsyncMock(return_value={})),
                patch.object(payout_registry.database, "get_config", AsyncMock(return_value={})),
            ):
                return await payout_registry.registry(read_addresses=read_addresses)

        result = asyncio.run(go())
        entry = result["entries"][0]
        assert entry["model"] == "minted"
        assert entry["address"] == EVM_ADDRESS
        assert entry["addresses"] == [{"address": EVM_ADDRESS, "servers": ["box-a"]}]
        assert entry["address_missing"] is False

    def test_registry_keeps_unreadable_minted_address_blank(self):
        svc = _minted_service()
        workers = [
            {
                "id": 1,
                "name": "box-a",
                "status": "online",
                "system_info": json.dumps({"os": "Linux", "docker_available": True}),
                "containers": json.dumps([{"slug": "sample-minted", "status": "running"}]),
                "apps": "[]",
            }
        ]
        read_addresses = AsyncMock(
            return_value=[{"slug": "sample-minted", "instance": 1, "address": None, "error": "unreadable"}]
        )

        async def go():
            with (
                patch.object(payout_registry.catalog, "get_services", return_value=[svc]),
                patch.object(payout_registry.database, "get_deployments", AsyncMock(return_value=[])),
                patch.object(payout_registry.database, "list_workers", AsyncMock(return_value=workers)),
                patch.object(payout_registry.database, "get_state_backups", AsyncMock(return_value={})),
                patch.object(payout_registry.database, "get_config", AsyncMock(return_value={})),
            ):
                return await payout_registry.registry(read_addresses=read_addresses)

        result = asyncio.run(go())
        entry = result["entries"][0]
        assert entry["model"] == "minted"
        assert entry["address"] is None
        assert entry["addresses"] == []
        assert entry["address_missing"] is False
