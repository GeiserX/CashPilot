"""Deliberately broken, to prove the sharded gate goes red. Never merge."""


def test_the_gate_goes_red_on_a_failing_test():
    assert 1 + 1 == 3, "deliberate failure: the full-suite gate must turn red"
