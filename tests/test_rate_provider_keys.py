"""The rate job keeps only currency-shaped keys from the provider."""

from app.exchange_rates import _FIAT_CODE


def test_only_currency_shaped_keys_pass():
    assert _FIAT_CODE.fullmatch("USD")
    assert _FIAT_CODE.fullmatch("EUR")
    assert _FIAT_CODE.fullmatch("P2P")
    assert not _FIAT_CODE.fullmatch("<b>")
    assert not _FIAT_CODE.fullmatch("")
    assert not _FIAT_CODE.fullmatch("a b")
