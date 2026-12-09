"""Fuzz the custom service validator (app/custom_services.py).

The owner sends a custom service as JSON from the UI, and the worker turns the
stored definition into a container. validate() must answer every input with a
definition or a ValueError meant for the user, never another exception. A
definition it accepts must hold only what the deploy path expects.
"""

import json
import posixpath
import sys

import atheris

with atheris.instrument_imports():
    from app import custom_services


IMAGES = ("honeygain/honeygain", "ghcr.io/a/b:1.2", "registry:5000/x/y@sha256:" + "a" * 64, "Bad Image")
PATHS = ("/data", "/data/../etc", "/", "relative", "/a//b", "/a/./b")
MEMS = ("512m", "1g", "16g", "17g", "31m", "", "1t")


def _value(fdp: atheris.FuzzedDataProvider, options: tuple) -> object:
    """A likely value, a random string, or a value of the wrong JSON type."""
    choice = fdp.ConsumeIntInRange(0, 5)
    if choice <= 2:
        return fdp.PickValueInList(list(options))
    if choice == 3:
        return fdp.ConsumeUnicodeNoSurrogates(300)
    if choice == 4:
        return None
    return fdp.PickValueInList([0, -1, 1.5, True, [], {}, ["x"], {"a": 1}])


def _payload(fdp: atheris.FuzzedDataProvider) -> object:
    if fdp.ConsumeIntInRange(0, 9) == 0:
        try:
            return json.loads(fdp.ConsumeUnicodeNoSurrogates(2048))
        except (ValueError, RecursionError):
            return None
    env = []
    for _ in range(fdp.ConsumeIntInRange(0, 6)):
        item = {
            "key": _value(fdp, ("A", "PATH", "CASHPILOT_GPU", "1BAD", "A" * 130)),
            "value": _value(fdp, ("", "x", "a\x00b", "v" * 5000)),
            "secret": fdp.ConsumeBool(),
        }
        env.append(item if fdp.ConsumeIntInRange(0, 9) else fdp.ConsumeUnicodeNoSurrogates(5))
    return {
        "name": _value(fdp, ("Worker", "", " ", "n" * 61, "tab\there")),
        "image": _value(fdp, IMAGES),
        "env": env if fdp.ConsumeIntInRange(0, 9) else _value(fdp, ((),)),
        "command": _value(fdp, ("", "run --flag", "a\nb", "c" * 1100)),
        "data_path": _value(fdp, PATHS),
        "mem_limit": _value(fdp, MEMS),
    }


def TestOneInput(data: bytes) -> None:
    fdp = atheris.FuzzedDataProvider(data)
    payload = _payload(fdp)
    try:
        definition, warnings = custom_services.validate(payload)
    except ValueError:
        return

    assert custom_services.IMAGE_REF.fullmatch(definition["image"]), definition["image"]
    assert 1 <= len(definition["name"]) <= custom_services.MAX_NAME_LEN
    assert "\x00" not in definition["command"] and "\n" not in definition["command"]
    path = definition["data_path"]
    if path:
        assert path.startswith("/") and posixpath.normpath(path) == path and ".." not in path.split("/"), path
    assert custom_services._MEM_LIMIT.fullmatch(definition["mem_limit"]), definition["mem_limit"]
    keys = [e["key"] for e in definition["env"]]
    assert len(keys) == len(set(keys)) <= custom_services.MAX_ENV
    for entry in definition["env"]:
        assert "\x00" not in entry["value"] and len(entry["value"]) <= custom_services.MAX_ENV_VALUE
    assert all(isinstance(w, str) for w in warnings)

    slug = custom_services.make_slug(definition["name"], frozenset())
    assert custom_services.is_custom_slug(slug), slug
    custom_services.split_image(definition["image"])


def main() -> None:
    atheris.instrument_all()
    atheris.Setup(sys.argv, TestOneInput)
    atheris.Fuzz()


if __name__ == "__main__":
    main()
