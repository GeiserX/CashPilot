import json, os

seen = {}


def pytest_runtest_logreport(report):
    i = report.nodeid.split("::", 1)[1]
    if report.when == "call" or report.outcome != "passed":
        seen[i] = seen.get(i, True) and report.outcome == "passed"


def pytest_sessionfinish(session):
    with open(os.environ["Z5_OUT"], "w") as f:
        json.dump(seen, f)
