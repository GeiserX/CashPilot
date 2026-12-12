"""Fixed public observations for both in-process adapters."""

import runpy
from dataclasses import replace
from pathlib import Path

roles = runpy.run_path(str(Path(__file__).resolve().parents[1] / "control-http/cases.py"))["roles"]
STATUS = "/api/settings/encryption-key"
EARNERS = "/api/settings/earner-secrets"


def workers():
    covered = dict(shaped=True, catalogued=True, has_secret=True)
    yield []
    yield [
        dict(
            online=True,
            mode_file=True,
            containers=[
                dict(covered, secrets_file=True),
                covered,
                dict(covered, secrets_file=True),
                dict(covered, custom=True),
                dict(covered, opted_out=True),
                dict(covered, has_secret=False),
                dict(covered, catalogued=False),
                {},
            ],
        ),
        dict(online=False, mode_env=True, desktop=True, containers=[{}, {}]),
        dict(os_android=True, desktop=True, mode_unavailable=True),
        dict(android=True, containers=[dict(shaped=True)]),
    ]
    yield [
        dict(containers=[{}, covered]),
        dict(mode_file=True, containers=[dict(covered, opted_out=True, secrets_file=True)]),
        dict(desktop=True, containers=[]),
    ]


def storage():
    same = dict(data_present=True, data_readable=True, data_matches=True)
    outside = dict(source_file=True, file_inside=False, file_matches=True)
    yield dict(source_data=True, **same)
    yield dict(source_data=True, env_matches=True, **same)
    yield dict(generated=True, data_present=True, data_readable=False)
    yield dict(source_env=True, data_present=False)
    yield dict(source_env=True, **same)
    yield dict(**outside, data_present=False)
    yield dict(**outside, **same)
    yield dict(**outside, data_present=True, data_readable=True, data_matches=False)
    yield dict(source_file=True, file_inside=True, file_matches=True, **same)
    yield dict(source_file=True, file_inside=False, file_matches=False, **same)


def recorded():
    for path, field, observations in [(EARNERS, "workers", workers()), (STATUS, "storage", storage())]:
        probes = list(roles("storage-status", "GET", path, "owner"))
        for probe in probes:
            if probe.role == "owner":
                for observation in observations:
                    yield replace(probe, fixture={field: observation})
            else:
                # Keep valid observations behind the guard, including for anonymous requests.
                fixture = {"storage": dict(source_env=True, data_present=False)} if path == STATUS else {"workers": []}
                yield replace(probe, fixture=fixture)


def select(suite):
    return [case for case in recorded() if suite == "all" or not case.incomplete]
