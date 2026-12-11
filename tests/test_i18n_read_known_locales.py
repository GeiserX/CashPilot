"""The locale loader reads only the files of the locales the UI knows.

The locale comes from a cookie, a saved preference or Accept-Language, and
app/i18n builds a file path from it. CodeQL flagged that path as user-controlled
(py/path-injection, alerts #42 and #43). Callers already check the locale
against NAMES, but the loader itself must refuse anything else, so a new caller
cannot read a file outside app/i18n.
"""

from __future__ import annotations

import json

import pytest

from app import i18n


@pytest.fixture
def tree(tmp_path, monkeypatch):
    directory = tmp_path / "i18n"
    directory.mkdir()
    (directory / "es.json").write_text(json.dumps({"a": {"text": "hola", "source": "x"}}), encoding="utf-8")
    (directory / "xx.json").write_text(json.dumps({"a": "unknown locale"}), encoding="utf-8")
    (tmp_path / "secret.json").write_text(json.dumps({"a": "outside app/i18n"}), encoding="utf-8")
    monkeypatch.setattr(i18n, "DIR", directory)
    return directory


@pytest.mark.parametrize("locale", ["../secret", "..\\secret", "/etc/passwd", "es/../../secret", "xx", "", "ES"])
def test_a_locale_outside_the_known_set_reads_nothing(tree, locale):
    assert i18n._read(locale) == {}


def test_a_known_locale_still_reads_its_file(tree):
    assert i18n._read("es") == {"a": {"text": "hola", "source": "x"}}
