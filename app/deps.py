"""Shared FastAPI dependencies and template environment for CashPilot.

These auth guards and the Jinja2 template environment are imported into
``app.main`` (via ``from app.deps import *``) so that ``app.main._require_owner``
et al. keep resolving for tests that patch/import them through ``app.main``.
Route handlers split into ``app.routers.*`` reference these through the
``app.main`` namespace so existing ``patch("app.main.auth.*")`` /
``patch("app.main.database.*")`` test seams keep landing.
"""

from __future__ import annotations

import ipaddress
import os
from typing import Any
from urllib.parse import unquote, urlencode, urlsplit

from fastapi import HTTPException, Request
from fastapi.responses import RedirectResponse
from fastapi.templating import Jinja2Templates

from app import auth, base_path, database, fleet_tls, i18n, login_rate_limit, setup_token, themes, version
from app.i18n import t

__all__ = [
    "templates",
    "_login_redirect",
    "_require_auth_api",
    "_require_reader",
    "_require_writer",
    "_require_owner",
    "_require_private_network",
    "_require_first_run_access",
    "client_ip",
]

# Opt-in: set CASHPILOT_TRUSTED_PROXY=1 only when the app sits behind exactly one
# reverse proxy you control. X-Forwarded-For is attacker-controlled, so we ignore
# it unless the operator asserts a trusted proxy is stripping/appending it.
_TRUST_PROXY = os.getenv("CASHPILOT_TRUSTED_PROXY", "").strip().lower() in ("1", "true", "yes", "on")


def _base_path_context(request: Request) -> dict[str, str]:
    """``base``: the prefix a trusted proxy serves this page under, "" otherwise.

    Every root-relative URL a template writes starts with ``{{ base }}``
    (app/base_path.py; tests/test_base_path.py fails on one that does not).
    """
    return {"base": base_path.of(request)}


templates = Jinja2Templates(directory="app/templates", context_processors=[_base_path_context])


def _csp_nonce(request) -> str:
    """The per-response CSP nonce, for stamping inline <script> blocks.

    Read from request.state so the value in the markup always matches the one in
    the header. If they ever diverged every inline script would be blocked and
    the UI would silently stop working, which is exactly the failure a template
    author would not think to test for.
    """
    return getattr(getattr(request, "state", None), "csp_nonce", "")


templates.env.globals["csp_nonce"] = _csp_nonce
# Registered as a GLOBAL so every template gets the running version without
# each handler threading it through, and so a new template cannot quietly
# reintroduce a hardcoded literal by copy-paste (CashPilot: the sidebar shipped
# "v0.2.49" for ~150 releases).
templates.env.globals["app_version"] = version.display
# The worker image to run beside this UI: its MAJOR.MINOR, as the compose files pin it.
# None when this build has no release version: no published tag matches it.
templates.env.globals["worker_image"] = lambda: (
    f"drumsergio/cashpilot-worker:{series}" if (series := version.series(version.current())) else None
)
# The UI's fleet key and the state of its fleet port (app/fleet_tls.py), for Add a box.
templates.env.globals["fleet_identity"] = lambda: fleet_tls.status()
# The built-in themes (app/themes.json): the picker lists them, and the pre-paint
# script gets the ids and the default so an unknown stored value falls back.
templates.env.globals["themes"] = themes.THEME_LIST
templates.env.globals["theme_default"] = themes.DEFAULT_THEME
templates.env.globals["theme_config"] = themes.CONFIG
# The Payouts page recomputes the Koinly accrual window, which needs the purge age.
templates.env.globals["earnings_retention_days"] = database.RETENTION_DAYS
# The welcome page names the log line that carries the setup token with the
# same words the log writes (app/setup_token.py).
templates.env.globals["setup_token_marker"] = setup_token.LOG_MARKER
# The page's language (app/i18n): t() looks a key up in it, lang() and
# lang_dir() go on <html>, languages() fills the picker. All of them read the
# request's current locale, which app.i18n.LocaleMiddleware sets from the
# cookie and Accept-Language and a signed-in page replaces with the saved choice.
templates.env.globals["t"] = i18n.t
templates.env.globals["lang"] = i18n.current
templates.env.globals["lang_dir"] = i18n.direction
templates.env.globals["languages"] = i18n.languages


# Where a sign-in may send the browser back to: a path on this server, never
# another site. "//host" and "/\host" are other sites to a browser, and a
# control character could split the Location header.
_NO_RETURN_TO = ("/login", "/logout", "/register", "/onboarding")
_MAX_RETURN_PATH = 512


def _names_another_site(value: str) -> bool:
    return (
        not value.startswith("/")
        or value.startswith("//")
        or "\\" in value
        or any(ord(c) < 0x20 or ord(c) == 0x7F for c in value)
    )


def safe_next(value: str | None) -> str | None:
    """``value`` if it is a path on this server a sign-in may return to, else None.

    Checked as sent and once decoded: a proxy or a browser that decodes
    "/%2F%2Fhost" or "/%5Chost" before following it would go to another site,
    and "%0d%0a" decoded splits a header.
    """
    if not value or len(value) > _MAX_RETURN_PATH:
        return None
    if _names_another_site(value) or _names_another_site(unquote(value)):
        return None
    parts = urlsplit(value)
    if parts.scheme or parts.netloc:
        return None
    if any(parts.path == p or parts.path.startswith(p + "/") for p in _NO_RETURN_TO):
        return None
    return value


def _login_redirect(request: Request | None = None) -> RedirectResponse:
    """To the sign-in page, naming the page asked for so the sign-in can return to it."""
    target = "/login"
    if request is not None and request.method == "GET":
        path = base_path.route_path(request)
        if request.url.query:
            path += "?" + request.url.query
        back = safe_next(path)
        if back and back != "/":
            target += "?" + urlencode({"next": back})
    return RedirectResponse(base_path.url(request, target), status_code=303)


# RFC 7235 section 3.1: a 401 names the scheme the client should use. Without
# it an API client had nothing in the answer to say it wants a Bearer key.
UNAUTHORIZED_HEADERS = {"WWW-Authenticate": "Bearer"}


def unauthorized(detail: str) -> HTTPException:
    """A 401 for an API caller, naming the Bearer scheme (UNAUTHORIZED_HEADERS).

    For API routes only: the sign-in form's wrong password is a page, and a
    Bearer challenge there would tell a browser to send a token instead.
    """
    return HTTPException(status_code=401, detail=detail, headers=dict(UNAUTHORIZED_HEADERS))


def _require_auth_api(request: Request) -> dict[str, Any]:
    """Return user dict or raise 401 for API routes.

    The read-only role is REFUSED here, and that refusal is the whole security
    model. An allowlist fails silently and in the direction of passing, so the
    reader must not be granted by the guard that ~40 endpoints already share --
    it has to be opted into, one endpoint at a time, via _require_reader below.

    The practical consequence is the one that matters: an endpoint added next
    year, by someone who has never read this file, denies the read-only token by
    default. Forgetting to think about it produces a 403, not a leak.
    """
    user = auth.get_current_user(request)
    if not user:
        raise unauthorized(t("api.not_authenticated"))
    if user.get("r") == "reader":
        raise HTTPException(status_code=403, detail=t("api.read_only_token"))
    _refuse_fleet_key(user)
    return user


def _refuse_fleet_key(user: dict[str, Any]) -> None:
    """The shared fleet key enrolls workers and reads nothing.

    Every worker host holds it, in its .env and in ``docker inspect``, so a
    dashboard read it was granted is a read by every machine in the fleet:
    earnings, payouts, the worker list. Workers, the Desktop and the Android
    app call only the heartbeat and the earnings import, which authenticate
    the key themselves (app/main.py::_authenticate_worker_heartbeat).
    """
    if user.get("r") == "fleet":
        raise HTTPException(status_code=403, detail=t("api.fleet_key_only_enrolls_workers"))


def _require_reader(request: Request) -> dict[str, Any]:
    """Allow the read-only token, plus every role that already outranks it.

    Use ONLY on GET endpoints that report state and expose no credential. A
    dashboard tile, a Grafana panel or the Home Assistant sensors need exactly
    this and nothing more; today they can only be wired up with a credential
    that also deploys containers or enrols workers.
    """
    user = auth.get_current_user(request)
    if not user:
        raise unauthorized(t("api.not_authenticated"))
    _refuse_fleet_key(user)
    return user


def _require_writer(request: Request) -> dict[str, Any]:
    user = _require_auth_api(request)
    if not auth.require_role(user, "owner", "writer"):
        raise HTTPException(status_code=403, detail=t("api.insufficient_permissions"))
    return user


def _require_owner(request: Request) -> dict[str, Any]:
    user = _require_auth_api(request)
    if not auth.require_role(user, "owner"):
        raise HTTPException(status_code=403, detail=t("api.owner_access_required"))
    return user


def client_ip(request: Request) -> str | None:
    """Best-effort real client IP.

    Behind a trusted reverse proxy (opt-in via ``CASHPILOT_TRUSTED_PROXY``) the
    real peer is the right-most ``X-Forwarded-For`` entry — the value appended by
    the trusted proxy, which a client cannot forge by prepending its own. Without
    that opt-in we never trust the header and use the direct peer.
    """
    if _TRUST_PROXY:
        xff = request.headers.get("x-forwarded-for", "")
        parts = [p.strip() for p in xff.split(",") if p.strip()]
        if parts:
            return parts[-1]
    return request.client.host if request.client else None


def _require_private_network(request: Request) -> None:
    """Block requests whose real client IP is public (first-run defense in depth)."""
    ip_str = client_ip(request)
    if not ip_str:
        return
    try:
        ip = ipaddress.ip_address(ip_str)
    except ValueError:
        return
    if not (ip.is_loopback or ip.is_private):
        raise HTTPException(status_code=403, detail=t("api.first_run_setup_only_allowed"))


def _require_first_run_access(request: Request, setup_token_value: str | None = None) -> None:
    """Gate first-run owner creation: private network AND the one-time setup token.

    The network check alone is spoofable behind a reverse proxy (the peer is then
    the proxy), so the setup token — printed to the server logs, readable only
    with host access — is the real gate. The token is accepted from the explicit
    argument (the registration form field) or the ``X-Setup-Token`` header.

    Deliberately NOT read from the query string: a ``?setup_token=`` URL leaks the
    secret into reverse-proxy access logs and browser history. The form field
    (typed into the setup page) and the header keep it out of URLs.
    """
    _require_private_network(request)
    token = setup_token_value or request.headers.get("x-setup-token")
    if not setup_token.verify(token):
        raise HTTPException(
            status_code=403,
            detail=t("api.first_run_setup_requires_setup"),
        )


async def require_step_up(request: Any, password: str | None, *, action: str, target: str) -> dict[str, Any]:
    """Password step-up: check the signed-in owner's password for ``action`` on ``target``.

    See app/step_up.py for what it is for and how the worker side checks it.

    Returns the user. Raises HTTPException: 403 for an API-key caller or a wrong
    password, 429 when the login rate limit is spent. Every outcome but the rate
    limit writes an audit row.
    """
    user = _require_owner(request)
    uid = user.get("uid")
    if not isinstance(uid, int) or uid == 0:
        # The admin API key resolves to uid 0 and has no password, so it can
        # never pass a step-up. Refusing it is the point: that key may sit in a
        # dashboard or a script, and alone it must not move a wallet.
        await database.add_audit_event(
            action, target, "refused", actor=user, detail="an API key cannot confirm with a password"
        )
        raise HTTPException(
            status_code=403,
            detail={
                "error": "step_up_api_key",
                "message": t("api.needs_owner_s_password_cannot"),
            },
        )
    ip = client_ip(request) or "unknown"
    # Its own bucket per user, inside the login's per-IP budget: a stolen
    # session must not get more guesses at the password here than at /login.
    rate_key = login_rate_limit.key_for(ip, f"step-up:{user.get('u') or uid}")
    login_rate_limit.reserve_attempt(rate_key, ip=ip)
    record = await database.get_user_by_id(uid)
    if not password or not record or not await auth.verify_password_async(password, record["password"]):
        await database.add_audit_event(action, target, "failed", actor=user, detail="wrong password")
        raise HTTPException(
            status_code=403,
            detail={"error": "step_up_failed", "message": t("api.password_not_correct")},
        )
    login_rate_limit.clear(rate_key)
    await database.add_audit_event(action, target, "confirmed", actor=user)
    return user
