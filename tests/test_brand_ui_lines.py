"""The product name in server-built sentences a user reads, run in process.

Each test reaches one sentence through its real code path, so the rename is
checked where the text is built, not only in the source file.
"""

import asyncio
from unittest.mock import AsyncMock, MagicMock, patch

from docker.errors import APIError

from app import credential_test, drift, main, orchestrator
from tests.test_drift import BITPING, _bitping_spec, _shape


def test_an_unknown_test_outcome_names_the_product():
    text = credential_test.message("something_new", "Honeygain")
    assert text.startswith("Honeygain answered in a way CashPilotClub did not understand.")


def test_a_service_without_a_collector_names_the_product():
    text = credential_test.message(credential_test.UNSUPPORTED, "Honeygain")
    assert text == "CashPilotClub has no earnings collector for Honeygain, so there is nothing to test."


def test_a_privileged_container_drift_names_the_product():
    spec = _bitping_spec()
    shape = _shape(spec)
    shape["privileged"] = True
    assert "runs privileged, which CashPilotClub no longer allows" in drift.container_drift(BITPING, shape, spec)


def test_a_custom_service_with_only_a_record_names_the_product():
    with (
        patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=[])),
        patch.object(main.database, "get_deployment", AsyncMock(return_value={"slug": "mine"})),
    ):
        names = asyncio.run(main._custom_deployed_on("mine"))
    assert names == ["a box CashPilotClub has a record for"]


def test_an_image_the_proxy_keeps_names_the_product():
    response = MagicMock(status_code=403)
    response.json.return_value = {"message": "request denied"}
    client = MagicMock()
    client.images.remove.side_effect = APIError("denied", response=response)
    assert orchestrator._remove_old_image(client, "sha256:abc") == (
        "the Docker socket proxy does not let CashPilotClub delete images"
    )
