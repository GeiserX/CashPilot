"""Authentication + onboarding routes (login, register, logout, onboarding).

Imports its dependencies directly from ``app.deps`` and friends rather than
reaching through ``app.main``. That is what removes the main -> routers -> main
import cycle (bead sux): everything these handlers used from ``app.main`` was
already a re-export of something in ``app.deps``, except the login rate limiter,
which now lives in ``app.login_rate_limit``.

Test patches on ``app.database.*`` and ``app.auth.*`` still land, because those
name the same module objects this module holds references to.
"""

from __future__ import annotations

import logging
import re
import secrets
import time
from math import ceil

from fastapi import APIRouter, Form, HTTPException, Request
from fastapi.responses import HTMLResponse, RedirectResponse

# setup_token is aliased because it is ALSO a Form parameter name inside
# do_register, so importing it bare would be shadowed exactly where it is used.
from app import auth as auth_module
from app import base_path, captcha, database, deps, i18n, login_rate_limit, metrics
from app import setup_token as setup_token_module
from app.users import USERNAME_PATTERN

logger = logging.getLogger(__name__)

router = APIRouter()

# Checked against when the username does not exist, so an unknown name costs the
# same bcrypt run as a wrong password and the response time does not tell an
# outsider which usernames are real.
_DUMMY_HASH = auth_module.hash_password(secrets.token_urlsafe(16))


async def _rearm_setup_token() -> None:
    """Fail closed when first-run registration has no active setup token.

    Startup arms the token only when no users exist at that moment. If the users
    table empties while the app runs, no token is active, and without this the
    private-network check would be the only gate on creating an owner. So arm a
    new token, write it to the log the way startup does, and refuse this request.
    No await sits between the check and the set, so two requests cannot both
    arm a token.

    If the save fails, the token is dropped, because nobody could read it.
    After the save, check for users again: a concurrent request may have created
    the owner and cleared the token before this one armed it. Then drop the token
    and refuse without a log line.
    """
    if setup_token_module.active() is not None:
        return
    tok = setup_token_module.generate()
    setup_token_module.set_active(tok)
    try:
        await database.set_config("_setup_token", tok)
        owner_exists = await database.has_any_users()
    except Exception:
        setup_token_module.clear()
        raise
    if owner_exists:
        setup_token_module.clear()
        await database.delete_config_keys(["_setup_token"])
        raise HTTPException(status_code=409, detail=i18n.t("auth.error.exists"))
    setup_token_module.announce(logger, tok)
    raise HTTPException(status_code=403, detail=i18n.t("auth.setup_token.written"))


# Message keys, looked up per request so the page's language applies.
# Read at request time, so each message comes in the reader's language.
_CAPTCHA_ERRORS = {
    "missing": lambda: i18n.t("auth.captcha.retry"),
    "rejected": lambda: i18n.t("auth.captcha.retry"),
    "unavailable": lambda: i18n.t("auth.captcha.unavailable"),
}


def _login_page(
    request: Request, error: str = "", status_code: int = 200, next_path: str | None = None, *, username: str = ""
):
    """The sign-in page, with the CAPTCHA widget when one is configured.

    Setting ``request.state.captcha`` is what tells the security-headers
    middleware to widen this one response's CSP to the provider's origins.
    """
    cfg = captcha.config()
    if cfg is not None:
        request.state.captcha = cfg
    return deps.templates.TemplateResponse(
        request,
        "auth.html",
        {
            "title": i18n.t("auth.login.title"),
            "subtitle": i18n.t("auth.login.subtitle"),
            "mode": "login",
            "action": "/login",
            "button_text": i18n.t("auth.login.title"),
            "error": error,
            "username": username,
            "is_first": False,
            "captcha": cfg,
            # Where the sign-in returns to (deps.safe_next), carried by the form.
            "next_path": deps.safe_next(next_path),
        },
        status_code=status_code,
    )


@router.get("/login", response_class=HTMLResponse)
async def page_login(request: Request):
    # If no users exist, redirect to onboarding
    if not await database.has_any_users():
        return RedirectResponse(base_path.url(request, "/onboarding"), status_code=303)
    back = deps.safe_next(request.query_params.get("next"))
    # If already logged in, go where the link asked for, or to the dashboard
    if auth_module.get_current_user(request):
        return RedirectResponse(base_path.url(request, back or "/"), status_code=303)
    return _login_page(request, next_path=back)


@router.post("/login")
async def do_login(
    request: Request,
    username: str = Form(...),
    password: str = Form(...),
    next: str = Form(""),  # noqa: A002 - the form field's name
):
    client_ip = deps.client_ip(request) or "unknown"
    # One bucket per (IP, username), and the attempt is counted before the
    # password check: a success then clears only its own bucket, a parallel
    # burst cannot slip past the limit, and failures against one account never
    # lock out another account on the same IP (or behind the same proxy). A
    # looser per-IP budget on top stops one client from rotating usernames to
    # get unlimited guesses and bcrypt runs.
    rate_key = login_rate_limit.key_for(client_ip, username)
    try:
        login_rate_limit.reserve_attempt(rate_key, ip=client_ip)
    except HTTPException as exc:
        metrics.record_rate_limit()
        if exc.status_code != 429:
            raise
        # The sign-in page with the wait in words, not the bare JSON error: a
        # browser posted this form and has no other way back to it.
        headers = dict(exc.headers or {})
        seconds = int(headers.get("Retry-After") or login_rate_limit.WINDOW_SECONDS)
        page = _login_page(
            request,
            error=i18n.t("auth.error.locked", minutes=max(1, ceil(seconds / 60))),
            status_code=429,
            username=username,
            # The page the sign-in is for survives the wait (deps.safe_next).
            next_path=next,
        )
        page.headers.update(headers)
        return page
    # The CAPTCHA after the rate limit, so a flood cannot make this server call
    # the provider without limit, and before the password, so a bot that did
    # not solve it never costs a bcrypt run. A failure stays counted as an
    # attempt: the bucket is cleared only by a successful sign-in.
    if captcha.required():
        cfg = captcha.config()
        form = await request.form()
        token = form.get(cfg.provider.response_field) if cfg is not None else None
        result = await captcha.verify(token if isinstance(token, str) else None, deps.client_ip(request))
        if not result.ok:
            metrics.record_login(success=False)
            metrics.record_captcha_failure(result.reason)
            return _login_page(
                request, username=username, error=_CAPTCHA_ERRORS[result.reason](), status_code=400, next_path=next
            )
    user = await database.get_user_by_username(username)
    if user:
        ok = await auth_module.verify_password_async(password, user["password"])
    else:
        await auth_module.verify_password_async(password, _DUMMY_HASH)
        ok = False
    if not ok:
        metrics.record_login(success=False)
        return _login_page(
            request, username=username, error=i18n.t("auth.error.login"), status_code=401, next_path=next
        )

    login_rate_limit.clear(rate_key)
    metrics.record_login(success=True)
    token = auth_module.create_session_token(user["id"], user["username"], user["role"])
    response = RedirectResponse(base_path.url(request, deps.safe_next(next) or "/"), status_code=303)
    return auth_module.set_session_cookie(response, token, request)


@router.get("/register", response_class=HTMLResponse)
async def page_register(request: Request):
    is_first = not await database.has_any_users()
    # Only allow registration if first user OR if requester is owner
    if not is_first:
        user = auth_module.get_current_user(request)
        if not user or user.get("r") != "owner":
            return RedirectResponse(base_path.url(request, "/login"), status_code=303)
    # The GET page is gated only by the network check so the operator can reach the
    # form; the setup token is entered into a form field and verified on POST (never
    # via URL, which would leak it into access logs / browser history).
    if is_first:
        deps._require_private_network(request)

    return deps.templates.TemplateResponse(
        request,
        "auth.html",
        {
            "title": i18n.t("auth.register.first.title") if is_first else i18n.t("auth.register.add.title"),
            "subtitle": i18n.t("auth.register.first.subtitle") if is_first else i18n.t("auth.register.add.subtitle"),
            "mode": "register",
            "action": "/register",
            "button_text": i18n.t("auth.register.button"),
            "error": "",
            "is_first": is_first,
        },
    )


@router.post("/register")
async def do_register(
    request: Request,
    username: str = Form(...),
    password: str = Form(...),
    password_confirm: str = Form(...),
    setup_token: str = Form(""),
):
    is_first = not await database.has_any_users()

    # Only allow registration if first user or owner
    if not is_first:
        user = auth_module.get_current_user(request)
        if not user or user.get("r") != "owner":
            raise HTTPException(status_code=403, detail=i18n.t("auth.error.owner_only"))

    if is_first:
        deps._require_private_network(request)
        await _rearm_setup_token()
        deps._require_first_run_access(request, setup_token)

    if not re.fullmatch(USERNAME_PATTERN, username):
        return deps.templates.TemplateResponse(
            request,
            "auth.html",
            {
                "title": i18n.t("auth.register.first.title") if is_first else i18n.t("auth.register.add.title"),
                "subtitle": i18n.t("auth.register.first.subtitle")
                if is_first
                else i18n.t("auth.register.add.subtitle_short"),
                "mode": "register",
                "action": "/register",
                "button_text": i18n.t("auth.register.button"),
                "error": i18n.t("auth.error.username"),
                "is_first": is_first,
                "setup_token": setup_token if is_first else "",
            },
            status_code=400,
        )

    if password != password_confirm:
        return deps.templates.TemplateResponse(
            request,
            "auth.html",
            {
                "title": i18n.t("auth.register.first.title") if is_first else i18n.t("auth.register.add.title"),
                "subtitle": i18n.t("auth.register.first.subtitle")
                if is_first
                else i18n.t("auth.register.add.subtitle_short"),
                "mode": "register",
                "action": "/register",
                "button_text": i18n.t("auth.register.button"),
                "error": i18n.t("auth.error.mismatch"),
                "is_first": is_first,
                "setup_token": setup_token if is_first else "",
            },
            status_code=400,
        )

    if len(password) < 10:
        return deps.templates.TemplateResponse(
            request,
            "auth.html",
            {
                "title": i18n.t("auth.register.first.title") if is_first else i18n.t("auth.register.add.title"),
                "subtitle": i18n.t("auth.register.first.subtitle")
                if is_first
                else i18n.t("auth.register.add.subtitle_short"),
                "mode": "register",
                "action": "/register",
                "button_text": i18n.t("auth.register.button"),
                "error": i18n.t("auth.error.short"),
                "is_first": is_first,
                "setup_token": setup_token if is_first else "",
            },
            status_code=400,
        )

    existing = await database.get_user_by_username(username)
    if existing:
        return deps.templates.TemplateResponse(
            request,
            "auth.html",
            {
                "title": i18n.t("auth.register.first.title") if is_first else i18n.t("auth.register.add.title"),
                "subtitle": i18n.t("auth.register.first.subtitle")
                if is_first
                else i18n.t("auth.register.add.subtitle_short"),
                "mode": "register",
                "action": "/register",
                "button_text": i18n.t("auth.register.button"),
                "error": i18n.t("auth.error.taken"),
                "is_first": is_first,
                "setup_token": setup_token if is_first else "",
            },
            status_code=400,
        )

    # First user is always owner
    role = "owner" if is_first else "viewer"
    hashed = await auth_module.hash_password_async(password)
    if is_first:
        # Atomic: only one concurrent first-run registration can win, so a single
        # setup token can't be raced into minting two owners.
        user_id = await database.create_first_owner(username, hashed)
        if user_id is None:
            return deps.templates.TemplateResponse(
                request,
                "auth.html",
                {
                    "title": i18n.t("auth.register.first.title"),
                    "subtitle": i18n.t("auth.register.first.subtitle"),
                    "mode": "register",
                    "action": "/register",
                    "button_text": i18n.t("auth.register.button"),
                    "error": i18n.t("auth.error.exists"),
                    "is_first": False,
                    "setup_token": "",
                },
                status_code=409,
            )
    else:
        user_id = await database.create_user(username, hashed, role)

    if is_first:
        # Owner now exists — retire the one-time setup token permanently.
        await database.delete_config_keys(["_setup_token"])
        setup_token_module.clear()

    if not is_first:
        # An owner adding a user must STAY the owner.
        #
        # This minted a session for the account just created and set it as the
        # caller's cookie, so an owner who added a viewer was silently demoted
        # into that viewer's session — losing their own access, with no sign
        # anything had happened beyond landing on the dashboard.
        #
        # Only the first-run owner gets signed in here, which is the case this
        # code was written for.
        # There is no users page, so the form returns to Settings (/users was a 404).
        return RedirectResponse(base_path.url(request, "/settings"), status_code=303)

    token = auth_module.create_session_token(user_id, username, role)
    response = RedirectResponse(base_path.url(request, "/setup"), status_code=303)
    return auth_module.set_session_cookie(response, token, request)


@router.post("/logout")
async def do_logout(request: Request):
    """Sign out, and end the session on the server too.

    Deleting the cookie alone left a copied cookie valid for its full 30 days.
    The token carries no per-session id, so this revokes every session of the
    user issued up to now, through the same durable per-user epoch a role change
    uses. That signs the user out on every device.

    POST, not GET: a GET let any cross-site link or redirect sign a user out.
    """
    user = auth_module.get_current_user(request)
    if user and isinstance(user.get("uid"), int) and user["uid"] > 0:
        revoked_at = time.time()
        await database.revoke_user_sessions(user["uid"], revoked_at)
        auth_module.set_user_pwd_epoch(user["uid"], revoked_at)
    response = RedirectResponse(base_path.url(request, "/login"), status_code=303)
    return auth_module.clear_session_cookie(response, request)


def onboarding_signup_providers(locale: str | None = None) -> list[dict[str, object]]:
    """Active/beta account-based providers for first-run onboarding, in the
    Catalog page order (catalog.catalog_order_key), as Desktop's first-run step.
    """
    from app import catalog, ratings

    providers: list[dict[str, object]] = []
    for svc in sorted(catalog.get_services(), key=catalog.catalog_order_key):
        if svc.get("status") not in ("active", "beta"):
            continue
        reqs = svc.get("requirements") or {}
        if reqs.get("container_prohibited") is True:
            continue
        ref = svc.get("referral") or {}
        if ref.get("account") is False:
            continue
        signup_url = ref.get("signup_url") or svc.get("website") or ""
        if not signup_url:
            continue

        rating = ratings.for_service(svc)
        grade = str(rating.get("grade") or "") if rating.get("rated") else ""

        has_referral = bool(ref.get("code") and ref.get("signup_url"))
        bonus = ref.get("bonus") if isinstance(ref.get("bonus"), dict) else {}
        referee_bonus = str(bonus.get("referee") or "") if has_referral else ""
        if referee_bonus:
            key = f"{svc.get('slug')}.referral.bonus.referee"
            referee_bonus = catalog.translate(key, referee_bonus, locale).strip()

        providers.append(
            {
                "slug": svc.get("slug") or "",
                "name": svc.get("name") or svc.get("slug") or "",
                "category": svc.get("category") or "",
                "grade": grade,
                "signup_url": signup_url,
                "referee_bonus": referee_bonus,
                "code_entry": str(ref.get("code_entry") or "").strip(),
            }
        )
    return providers


@router.get("/onboarding", response_class=HTMLResponse)
async def page_onboarding(request: Request):
    if await database.has_any_users():
        return RedirectResponse(base_path.url(request, "/login"), status_code=303)
    return deps.templates.TemplateResponse(
        request,
        "onboarding.html",
        {"providers": onboarding_signup_providers(i18n.current())},
    )
