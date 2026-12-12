"""Compare successful direct, checked and self-update POST responses.

The Python handlers validate requests and assemble replies. Only synthetic
operation results reach them. The catalog lookup stays in memory and the
post-success network refresh is inert. These probes exercise no runtime,
mounts, wallets, credentials, update helpers or command generation.
"""

from unittest.mock import patch


def cases(add):
    for suffix in ("deploy", "deploy-checked"):
        operation = f"POST /api/containers/{{slug}}/{suffix}"
        checked = suffix == "deploy-checked"
        instance = 10 if checked else 1
        body = {"image": "demo"}
        if checked:
            body.update(instance=instance, expected_container="none")
        add(
            operation,
            body=body,
            fixture={"_scenario": "plan_success", "deployment": {"outcome": {"container_id": "created"}}},
        )

        outcome = {"container_id": "replacement", "identity_digest": "synthetic-digest"}
        replacement = {**body, "expected_container": "previous"}
        if checked:
            replacement["settle_seconds"] = 10
            outcome["image_update"] = {"old_image": "before", "new_image": "after", "old_kept": ""}
        deployment = {"targets": {"demo": {str(instance): "previous"}}, "running": True, "outcome": outcome}
        add(operation, body=replacement, fixture={"_scenario": "plan_success", "deployment": deployment})

    for with_ui in (False, True):
        updates = {
            "version": "3.5.0",
            "worker": {"project": "demo", "working_dir": "/sample", "service": "worker", "image": "worker:3.5.0"},
            "resolved": {"worker": {"image": "worker:3.5.1"}},
            "helper": {"id": "1234567890abcdef"},
        }
        if with_ui:
            updates["ui"] = {"project": "demo", "service": "ui"}
            updates["resolved"]["ui"] = {"image": "ui:3.5.1"}
        add("POST /api/update/self", fixture={"_scenario": "plan_success", "updates": updates})


def configure(stack, worker, probe):
    fixture = probe["fixture"]
    if "updates" in fixture:
        services = ["worker", "ui"] if "ui" in fixture["updates"] else ["worker"]
        result = {"updater_id": "1234567890ab", "working_dir": "/sample", "services": services}
        stack.enter_context(patch.object(worker.orchestrator, "spawn_self_update", return_value=result))
        return

    outcome = fixture["deployment"]["outcome"]

    def deploy_result(*, replaced_identity, image_update, **kwargs):
        if "identity_digest" in outcome:
            replaced_identity["identity_digest"] = outcome["identity_digest"]
        if "image_update" in outcome:
            image_update.update(outcome["image_update"])
        return outcome["container_id"]

    # gpu.grant imports this lookup directly from the catalog at call time.
    stack.enter_context(patch.object(worker._catalog, "get_service", return_value=None))
    stack.enter_context(patch.object(worker.orchestrator, "deploy_raw", side_effect=deploy_result))
    stack.enter_context(patch.object(worker.lan_fence, "refresh_outside", return_value=None))
