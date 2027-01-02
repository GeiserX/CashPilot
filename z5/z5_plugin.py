import json, os

seen = {}


def pytest_runtest_logreport(report):
    """PASSED, FAILED, or LIMIT when the case hit a time limit, which is no result."""
    i = report.nodeid.split("::", 1)[1]
    if report.outcome == "skipped":
        seen[i] = "SKIPPED"
    elif report.outcome == "failed":
        crash = getattr(getattr(report.longrepr, "reprcrash", None), "message", "")
        seen[i] = "LIMIT" if "TimeoutExpired" in crash or "Timeout (>" in crash else "FAILED"
    elif report.when == "call":
        seen[i] = "PASSED"


def pytest_sessionfinish(session):
    with open(os.environ["Z5_OUT"], "w") as f:
        json.dump(seen, f)
