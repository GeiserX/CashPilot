"""A pasted list of proxies (app/proxy_import.py, POST /api/proxies/import)."""

from __future__ import annotations

import asyncio
import json
import random
import sqlite3
from unittest.mock import MagicMock, patch
from urllib.parse import quote

import aiosqlite
import pytest
from fastapi import HTTPException

from app import database, main, proxy_import
from app.deps import _require_owner

PASSWORD = "pa:ss@w/rd'$\"#,x"
USER = "user-country-us-sid-4f2a"


def _one(text: str, kind: str = "socks5") -> proxy_import.Line:
    lines = proxy_import.parse(text, kind)
    assert len(lines) == 1, lines
    return lines[0]


class TestShapes:
    @pytest.mark.parametrize(
        ("text", "kind", "host", "port", "user", "password"),
        [
            ("socks5://u:p@gate.example.net:7000", "socks5", "gate.example.net", 7000, "u", "p"),
            ("socks5h://u:p@gate.example.net:7000", "socks5", "gate.example.net", 7000, "u", "p"),
            ("SOCKS://203.0.113.10:1080", "socks5", "203.0.113.10", 1080, "", ""),
            ("http://u:p@203.0.113.10:8080/", "http", "203.0.113.10", 8080, "u", "p"),
            ("u:p@gate.example.net:7000", "socks5", "gate.example.net", 7000, "u", "p"),
            ("gate.example.net:7000", "socks5", "gate.example.net", 7000, "", ""),
            ("gate.example.net:7000:u:p", "socks5", "gate.example.net", 7000, "u", "p"),
            ("u:p:gate.example.net:7000", "socks5", "gate.example.net", 7000, "u", "p"),
            ("gate.example.net,7000,u,p", "socks5", "gate.example.net", 7000, "u", "p"),
            ("gate.example.net\t7000\tu\tp", "socks5", "gate.example.net", 7000, "u", "p"),
            ("gate.example.net 7000 u p", "socks5", "gate.example.net", 7000, "u", "p"),
            ("gate.example.net 7000", "socks5", "gate.example.net", 7000, "", ""),
        ],
    )
    def test_each_shape_reads_the_same_proxy(self, text, kind, host, port, user, password):
        line = _one(text)
        assert (line.error, line.kind, line.host, line.port, line.username, line.password) == (
            "",
            kind,
            host,
            port,
            user,
            password,
        )

    def test_a_line_with_no_scheme_takes_the_picked_kind(self):
        assert _one("gate.example.net:7000", "http").kind == "http"
        # A scheme on the line wins over the pick.
        assert _one("socks5://gate.example.net:7000", "http").kind == "socks5"

    def test_comments_blanks_bom_and_crlf_are_skipped(self):
        text = "\ufeff# my list\r\n\r\n  gate.example.net:7000  \r\n# done\r\n"
        lines = proxy_import.parse(text)
        assert [(x.number, x.host) for x in lines] == [(3, "gate.example.net")]

    def test_line_numbers_are_the_pasted_ones(self):
        lines = proxy_import.parse("a.example:1\n\n# x\nb.example:2\n")
        assert [x.number for x in lines] == [1, 4]


class TestSpecialCharacters:
    """InternetIncome #221, #436 and IGM's preflight: a password with / @ : ' " $ broke
    their parsers or their shell. Here it is data, split by fixed rules."""

    def test_url_userinfo_is_percent_decoded(self):
        line = _one(f"socks5://{quote(USER, safe='')}:{quote(PASSWORD, safe='')}@gate.example.net:7000")
        assert (line.username, line.password) == (USER, PASSWORD)

    def test_user_at_host_splits_on_the_last_at_and_the_first_colon(self):
        line = _one("u:p@ss:w@rd@gate.example.net:7000")
        assert (line.username, line.password, line.host) == ("u", "p@ss:w@rd", "gate.example.net")

    def test_host_port_user_pass_keeps_colons_in_the_password(self):
        line = _one("gate.example.net:7000:u:a:b:c")
        assert (line.username, line.password) == ("u", "a:b:c")

    def test_random_passwords_survive_every_shape(self):
        rng = random.Random(4)
        alphabet = "abcXYZ019/@:'\"$!%^&*()[]{}<>?=+~`|\\;-_."
        for _ in range(300):
            password = "".join(rng.choice(alphabet) for _ in range(rng.randint(1, 24)))
            user = "u" + "".join(rng.choice("abc019-_.") for _ in range(rng.randint(0, 12)))
            encoded = f"{quote(user, safe='')}:{quote(password, safe='')}"
            for text in (
                f"socks5://{encoded}@gate.example.net:7000",
                f"http://{encoded}@gate.example.net:7000",
                f"{user}:{password}@gate.example.net:7000",
                f"gate.example.net:7000:{user}:{password}",
            ):
                line = _one(text)
                assert (line.error, line.username, line.password) == ("", user, password), text


class TestAmbiguity:
    """Design review 1, finding 4: a line that fits two shapes must never be guessed."""

    @pytest.mark.parametrize(
        ("text", "host", "port", "user", "password"),
        [
            # A numeric password: the bare word "alice" is no host.
            ("alice:12345:proxy.example.com:8080", "proxy.example.com", 8080, "alice", "12345"),
            # "@" in the password of host:port:user:pass.
            ("1.2.3.4:1080:myuser:p@ssword", "1.2.3.4", 1080, "myuser", "p@ssword"),
            # An e-mail user name in host:port:user:pass.
            ("1.2.3.4:1080:alice@example.com:8080", "1.2.3.4", 1080, "alice@example.com", "8080"),
            # A comma or a space inside a password of a colon line.
            ("1.2.3.4:1080:user:pa,ss", "1.2.3.4", 1080, "user", "pa,ss"),
            ("user:pa ss@1.2.3.4:1080", "1.2.3.4", 1080, "user", "pa ss"),
        ],
    )
    def test_the_only_sensible_reading_wins(self, text, host, port, user, password):
        line = _one(text)
        assert (line.error, line.host, line.port, line.username, line.password) == ("", host, port, user, password)

    @pytest.mark.parametrize(
        "text",
        [
            "user.name:12345:proxy.example.com:8080",
            # A dotted name first can be a user name too: host:port:user:pass or user:pass@host:port.
            "alice.example:1234:pw@gate.example.net:8080",
        ],
    )
    def test_a_line_that_fits_two_shapes_is_refused(self, text):
        with patch.object(proxy_import, "t", side_effect=lambda k, **_: k):
            line = _one(text)
        assert line.error == "err.proxy_import.ambiguous_shape" and not line.ok
        assert line.host == "" and line.username == ""

    @pytest.mark.parametrize(
        ("text", "password"),
        [
            ("gate.example.net,7000,u,pa,ss", "pa,ss"),
            ("gate.example.net 7000 u pa ss", "pa ss"),
            ("gate.example.net\t7000\tu\tpa\tss", "pa\tss"),
        ],
    )
    def test_a_delimited_password_keeps_the_separators_after_the_third(self, text, password):
        line = _one(text)
        assert (line.error, line.host, line.port, line.username, line.password) == (
            "",
            "gate.example.net",
            7000,
            "u",
            password,
        )


class TestRefusals:
    @pytest.mark.parametrize(
        ("text", "key"),
        [
            ("https://gate.example.net:443", "err.proxy_import.https_proxy"),
            ("socks4://gate.example.net:1080", "err.proxy_import.socks4"),
            ("ss://abc@gate.example.net:1080", "err.proxy_import.unknown_scheme"),
            ("socks5://gate.example.net:1080/path", "err.proxy_import.path_in_url"),
            ("socks5://gate.example.net", "err.proxy_import.no_port"),
            ("socks5://gate.example.net:70000", "err.proxy_import.no_port"),
            ("[2001:db8::1]:1080", "err.proxy_import.ipv6_host"),
            ("socks5://[2001:db8::1]:1080", "err.proxy_import.ipv6_host"),
            ("[::1]:1080", "err.proxy_import.ipv6_host"),
            ("gate_example.net:1080", "err.proxy_import.bad_host"),
            ("300.1.2.3:1080", "err.proxy_import.bad_host"),
            ("gate.example.net", "err.proxy_import.unknown_shape"),
            ("a,b,c", "err.proxy_import.unknown_shape"),
            ("socks5://:p@gate.example.net:1080", "err.proxy_import.password_without_user"),
        ],
    )
    def test_a_bad_line_says_why_and_is_not_ready(self, text, key):
        with patch.object(proxy_import, "t", side_effect=lambda k, **_: k):
            line = _one(text)
        assert line.error == key and not line.ok

    def test_an_error_never_quotes_the_line(self):
        for text in (f"https://u:{PASSWORD}@gate.example.net:443", f"{PASSWORD}", f"gate.example.net:x:{PASSWORD}"):
            line = _one(text)
            assert line.error and PASSWORD not in line.error and "pa:ss" not in line.error

    def test_limits(self):
        with pytest.raises(ValueError):
            proxy_import.parse("a.example:1\n" * (proxy_import.MAX_LINES + 1))
        with pytest.raises(ValueError):
            proxy_import.parse("x" * (proxy_import.MAX_CHARS + 1))
        with pytest.raises(ValueError):
            proxy_import.parse("a.example:1", "tailscale")
        # Comments do not count toward the line limit.
        assert len(proxy_import.parse("# c\n" * 600 + "a.example:1")) == 1


class TestDuplicates:
    def test_same_server_and_user_is_one_exit_whatever_the_kind(self):
        lines = proxy_import.parse("socks5://u:p@gate.example.net:7000\nhttp://u:p@GATE.example.net:7000")
        assert lines[1].duplicate_of_line == 1 and not lines[1].ok

    def test_another_session_user_on_one_gateway_is_another_exit(self):
        lines = proxy_import.parse("gate.example.net:7000:user-sid-a:p\ngate.example.net:7000:user-sid-b:p")
        assert all(x.ok for x in lines)

    def test_a_session_in_the_password_is_another_exit_too(self):
        lines = proxy_import.parse("gate.example.net:7000:u:p_session-01\ngate.example.net:7000:u:p_session-02")
        assert all(x.ok for x in lines)

    def test_stored_proxies_are_matched_by_the_same_key(self):
        lines = proxy_import.parse("gate.example.net:7000:u:p\ngate.example.net:7001:u:p")
        stored = {
            4: {"kind": "http", "host": "Gate.Example.net", "port": 7000, "username": "u", "password": "p"},
            5: {"kind": "tailscale", "host": "", "port": 0},
        }
        proxy_import.mark_stored(lines, proxy_import.existing_keys(stored))
        assert lines[0].duplicate_of_proxy == 4 and lines[1].ok


class TestViewsAndNames:
    def test_a_view_holds_no_secret(self):
        line = _one(f"socks5://{quote(USER, safe='')}:{quote(PASSWORD, safe='')}@gate.example.net:7000")
        text = json.dumps(line.view())
        assert USER not in text and PASSWORD not in text
        assert line.view()["has_user"] and line.view()["has_password"]

    def test_names_hold_no_user_and_number_one_gateway(self):
        lines = proxy_import.parse(
            "gate.example.net:7000:user-sid-a:p\ngate.example.net:7000:user-sid-b:p\nother.example:1"
        )
        names = proxy_import.names(lines, "")
        assert names == {1: "gate.example.net:7000", 2: "gate.example.net:7000 #2", 3: "other.example:1"}
        assert proxy_import.names(lines, " isp ") == {1: "isp 1", 2: "isp 2", 3: "isp 3"}

    def test_names_skip_the_ones_already_stored(self):
        lines = proxy_import.parse("a.example:1\nb.example:2\na.example:1:u:p")
        assert proxy_import.names(lines, "isp", {"ISP 1", "isp 3"}) == {1: "isp 2", 2: "isp 4", 3: "isp 5"}
        assert proxy_import.names(lines, "", {"a.example:1"}) == {
            1: "a.example:1 #2",
            2: "b.example:2",
            3: "a.example:1 #3",
        }

    def test_a_long_host_still_gets_a_new_name_for_each_line(self):
        host = "a" * 70 + ".example.net"  # 82 characters: host:port alone is past 80
        lines = proxy_import.parse("\n".join(f"{host}:8080:user{n}:pw" for n in range(3)))
        names = proxy_import.names(lines, "", {f"{host}:8080"[:80]})
        assert len(set(names.values())) == 3
        assert all(len(n) <= 80 for n in names.values())
        assert [n[-3:] for n in names.values()] == [" #2", " #3", " #4"]

    @pytest.mark.parametrize(
        "text",
        ["sk_live_TOKEN123@gate.example.net:8080", "user pa55word:8080", "user:pa55word"],
    )
    def test_a_refused_line_shows_none_of_its_text(self, text):
        line = _one(text)
        assert line.error and not line.ok
        view = json.dumps(line.view())
        for part in ("TOKEN123", "pa55word", "user", "sk_live"):
            assert part not in view.replace('"has_user"', "")
        assert (line.host, line.port, line.username, line.password) == ("", 0, "", "")


@pytest.fixture
def db(tmp_path):
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
    ):
        yield tmp_path


def _run(fn):
    async def go():
        await database.init_db()
        try:
            return await fn()
        finally:
            await database.close_shared()

    return asyncio.run(go())


class _Req:
    def __init__(self, body):
        self._body = body
        self.url = MagicMock(path="/api/proxies/import")

    async def json(self):
        return self._body


LIST = "\n".join(
    [
        f"socks5://{quote(USER, safe='')}:{quote(PASSWORD, safe='')}@gate.example.net:7000",
        "gate.example.net:7000:user-sid-b:pw",
        "gate.example.net:7000:user-sid-b:pw",
        "https://gate.example.net:443",
        "203.0.113.20:8080",
    ]
)


class TestRoute:
    def test_the_route_is_owner_only(self):
        route = next(r for r in main.app.routes if getattr(r, "path", "") == "/api/proxies/import")
        assert any(d.call is _require_owner for d in route.dependant.dependencies)

    def test_a_dry_run_is_the_default_and_adds_nothing(self, db):
        async def go():
            out = await main.api_import_proxies(_Req({"text": LIST}), {})
            return out, await database.list_proxies()

        out, stored = _run(go)
        assert stored == [] and out["added"] == []
        assert out["counts"] == {"ok": 3, "duplicate": 1, "error": 1, "added": 0}
        assert [x["line"] for x in out["lines"]] == [1, 2, 3, 4, 5]

    def test_apply_adds_the_ready_lines_encrypted_with_shared_settings(self, db):
        async def go():
            out = await main.api_import_proxies(
                _Req({"text": LIST, "dry_run": False, "name_prefix": "isp", "cap_gb": 5, "reset_day": 3}), {}
            )
            return out, await database.list_proxies()

        out, stored = _run(go)
        assert out["counts"]["added"] == 3 and len(stored) == 3
        by_name = {p["definition"]["name"]: p for p in stored}
        assert set(by_name) == {"isp 1", "isp 2", "isp 3"}
        first = by_name["isp 1"]["definition"]
        assert (first["username"], first["password"], first["cap_gb"], first["reset_day"]) == (USER, PASSWORD, 5.0, 3)
        assert all(p["state"].get("period_start") for p in stored), "a reset day starts its first period now"
        text = json.dumps(out)
        assert PASSWORD not in text and USER not in text
        blobs = b"".join(p.read_bytes() for p in db.iterdir() if p.name.startswith("cashpilot.db"))
        assert b"proxies" in blobs and PASSWORD.encode() not in blobs and USER.encode() not in blobs

    def test_a_second_paste_finds_the_first(self, db):
        async def go():
            await main.api_import_proxies(_Req({"text": LIST, "dry_run": False}), {})
            return await main.api_import_proxies(_Req({"text": LIST, "dry_run": False}), {})

        out = _run(go)
        assert out["counts"]["added"] == 0
        assert all(x["duplicate_of_proxy"] for x in out["lines"] if x["line"] in (1, 2, 5))

    def test_bad_shared_settings_refuse_the_whole_paste(self, db):
        async def go():
            with pytest.raises(HTTPException) as err:
                await main.api_import_proxies(_Req({"text": LIST, "dry_run": False, "cap_threshold_pct": 5}), {})
            return err.value, await database.list_proxies()

        err, stored = _run(go)
        assert err.status_code == 400 and stored == []

    def test_a_failed_insert_adds_none(self, db):
        real = database.encrypt_value
        calls = []

        def flaky(value):
            calls.append(1)
            if len(calls) == 2:
                raise RuntimeError("disk full")
            return real(value)

        async def go():
            with patch.object(database, "encrypt_value", side_effect=flaky), pytest.raises(RuntimeError):
                await main.api_import_proxies(_Req({"text": LIST, "dry_run": False}), {})
            return await database.list_proxies()

        assert _run(go) == []

    def test_a_failed_second_insert_rolls_back_the_first(self, db):
        # The case above fails before the batch writes anything. Here the
        # first row is written, and only the rollback takes it away again.
        async def go():
            async with aiosqlite.connect(str(database.DB_PATH)) as conn:
                await conn.execute(
                    "CREATE TRIGGER fail_marked BEFORE INSERT ON proxies"
                    " WHEN NEW.state LIKE '%\"fail\"%' BEGIN SELECT RAISE(ABORT, 'disk full'); END"
                )
                await conn.commit()
            with pytest.raises(sqlite3.Error):
                await database.create_proxies([({"name": "a"}, {}), ({"name": "b"}, {"fail": True})])
            return await database.list_proxies()

        assert _run(go) == []

    def test_two_adds_at_once_add_the_list_once(self, db):
        async def go():
            body = {"text": LIST, "dry_run": False}
            outs = await asyncio.gather(
                main.api_import_proxies(_Req(dict(body)), {}), main.api_import_proxies(_Req(dict(body)), {})
            )
            return outs, await database.list_proxies()

        outs, stored = _run(go)
        assert sorted(o["counts"]["added"] for o in outs) == [0, 3] and len(stored) == 3

    def test_the_batch_writes_on_a_connection_of_its_own(self, db):
        # On the shared one, another task's commit would commit half a batch,
        # and the batch's rollback would drop that task's pending write.
        async def go():
            with patch.object(database, "_get_db", side_effect=AssertionError("the shared connection")):
                ids = await database.create_proxies([({"name": "a", "kind": "socks5"}, {}), ({"name": "b"}, {})])
            return ids, [p["definition"]["name"] for p in await database.list_proxies()]

        ids, names = _run(go)
        assert len(ids) == 2 and names == ["a", "b"]

    @pytest.mark.parametrize("body", [[], {"text": 5}, {}])
    def test_a_body_without_text_is_refused(self, db, body):
        async def go():
            with pytest.raises(HTTPException) as err:
                await main.api_import_proxies(_Req(body), {})
            return err.value.status_code

        assert _run(go) == 400
