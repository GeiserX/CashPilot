"""Print the local Python reference as one JSON record per line, for parity.rs."""

import json
import sys
from pathlib import Path


def offline(event, args):
    if event in {"socket.connect", "socket.getaddrinfo", "socket.sendto"}:
        raise RuntimeError("catalog tests must stay offline")


sys.addaudithook(offline)
sys.path.insert(0, str(Path(__file__).resolve().parents[4]))
from app import catalog, ratings  # noqa: E402


def emit(value):
    print(json.dumps(value, default=str, ensure_ascii=False, allow_nan=False))


services = catalog.load_services()
emit([s["slug"] for s in services])
emit([s["slug"] for s in services if s["status"] not in catalog._HIDDEN_STATUSES])
emit({key: [s["slug"] for s in group] for key, group in catalog.get_services_by_category().items()})
emit(catalog.catalog_strings())
for service in services:
    emit(service)
    emit(ratings.for_service(service))
emit(catalog.LOCALES)
for locale in catalog.LOCALES:
    for service in services:
        emit(catalog.localized_service(service, locale))
