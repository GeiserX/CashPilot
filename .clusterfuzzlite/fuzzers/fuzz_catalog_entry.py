"""Fuzz the catalog entry validator (app/catalog.py).

Every service is a YAML file under services/, and a pull request can add one.
The seed corpus is the catalog itself (build.sh zips services/*/*.yml).
The loader parses each file and runs _validate on it. _validate must answer
any mapping with a list of messages, so one bad entry is dropped with a
warning instead of stopping the whole catalog from loading.
"""

import sys
from pathlib import Path

import atheris
import yaml

# Only the app is instrumented: coverage of PyYAML and the standard library
# would slow each run down a hundredfold and is not what this target is for.
with atheris.instrument_imports():
    from app import catalog

# libyaml when the wheel has it, as the parser is not under test here.
LOADER = getattr(yaml, "CSafeLoader", yaml.SafeLoader)

PATH = catalog.SERVICES_DIR / "bandwidth" / "fuzz-entry.yml"


def TestOneInput(data: bytes) -> None:
    # Raw UTF-8, so the real service files work as the seed corpus.
    text = data.decode("utf-8", errors="replace")
    try:
        entry = yaml.load(text, Loader=LOADER)  # noqa: S506 - a safe loader
    except (yaml.YAMLError, RecursionError, ValueError, OverflowError):
        return
    if not isinstance(entry, dict):
        return
    errors = catalog._validate(entry, Path(PATH))
    assert isinstance(errors, list) and all(isinstance(e, str) for e in errors), errors


def main() -> None:
    atheris.Setup(sys.argv, TestOneInput)
    atheris.Fuzz()


if __name__ == "__main__":
    main()
