"""First-run setup-token gate.

The very first account created on a fresh install becomes the ``owner``. The
private-network check in :mod:`app.deps` is not enough on its own: behind a
reverse proxy ``request.client`` is the *proxy* (a loopback/private address), so
the network check always passes and the first person to reach ``/register`` from
the public internet could seize the owner account.

This module adds a proxy-independent second factor: a one-time token generated at
startup while no users exist, printed to the container logs. Only someone who can
read the server logs (i.e. already has host access) can complete first-run setup.
Once the owner account is created the token is cleared and never required again
(further users are added by an authenticated owner).

The active token is held in a module global so the synchronous request guard can
check it without a DB round-trip; it is also persisted in the ``config`` table so
it survives restarts until consumed.
"""

from __future__ import annotations

import hmac
import logging
import secrets

# The start of the log line that carries the token. The welcome page names it
# through the {marker} placeholder of onboarding.token.*, so the hint and the
# log read the same words and cannot drift apart again. Keep it English: the
# log is English whatever language the page is in.
LOG_MARKER = "Setup token to create the owner account"

# The token currently required for first-run registration, or ``None`` when no
# first-run gate is active (owner already exists, or not yet initialised).
_active: str | None = None


def announce(logger: logging.Logger, token: str) -> None:
    """Write the one log line that carries the setup token.

    Startup and ``/register`` both call this, so there is one wording to find.
    The line starts with :data:`LOG_MARKER`, which is what the welcome page
    tells the user to look for.
    """
    logger.warning(
        "%s: %s  (first run: no account exists yet. Enter it on the welcome page or at /register. "
        "It is shown only here and never put in a URL, so it stays out of proxy logs and browser history.)",
        LOG_MARKER,
        token,
    )


def generate() -> str:
    """Return a fresh, URL-safe setup token."""
    return secrets.token_urlsafe(24)


def set_active(token: str | None) -> None:
    """Install (or clear, with ``None``) the token required for first-run setup."""
    global _active
    _active = token or None


def clear() -> None:
    """Drop the first-run gate — called once the owner account exists."""
    set_active(None)


def active() -> str | None:
    """Return the currently required setup token, or ``None`` if none is active."""
    return _active


def verify(provided: str | None) -> bool:
    """Check a caller-supplied token against the active one.

    Returns ``True`` only when a token is active and the supplied value matches
    in constant time. With no active token it returns ``False``: first-run setup
    fails closed (issue #721), and ``/register`` arms a new token instead.
    """
    current = _active
    if current is None:
        return False
    if not provided:
        return False
    # Compare bytes: compare_digest on str raises TypeError for non-ASCII input,
    # which turned a pasted typo into a 500 instead of a refusal.
    return hmac.compare_digest(current.encode(), provided.encode())
