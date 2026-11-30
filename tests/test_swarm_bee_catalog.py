"""Swarm Bee: the node can only pay out to an address the operator listed."""

import re

from app import catalog


def _var(key):
    env = catalog.get_service("swarm-bee")["docker"]["env"]
    return next(v for v in env if v["key"] == key)


def test_the_withdrawal_whitelist_is_offered_and_optional():
    # Bee 2.8.3 refuses POST /wallet/withdraw to an address not in this list,
    # and its default is empty, so without the field no withdrawal can work.
    var = _var("BEE_WITHDRAWAL_ADDRESSES_WHITELIST")
    assert var.get("required") is False
    assert var.get("default") == ""


def test_the_whitelist_takes_addresses_separated_by_spaces_only():
    # Bee reads the env value with viper's GetStringSlice, which splits on
    # whitespace: a comma-separated list would arrive as one bad address.
    pattern = _var("BEE_WITHDRAWAL_ADDRESSES_WHITELIST")["pattern"]
    one = "0x" + "a" * 40
    two = "0x" + "B" * 40
    assert re.fullmatch(pattern, one)
    assert re.fullmatch(pattern, f"{one} {two}")
    assert not re.fullmatch(pattern, f"{one},{two}")
    assert not re.fullmatch(pattern, "0x" + "a" * 39)
    assert not re.fullmatch(pattern, "a" * 40)
