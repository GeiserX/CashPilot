"""Offline link policy for text shown alongside CashPilot's referral links."""

import re
from html import unescape
from urllib.parse import urlsplit

from app import catalog

# Match ordinary URLs and copyable hosts in Markdown, HTML, and plain text.
LINK = re.compile(
    r"""(?<![a-z0-9_@./:-])(?:https?://|//)?(?:[a-z0-9-]+\.)+[a-z]{2,}"""
    r"""(?::[0-9]+)?(?:[/?#][^\s<>"'\x60()[\]{}，。；、！？）]+)?""",
    re.IGNORECASE | re.ASCII,
)

# Exact hosts and paths. A trailing slash in the path also permits child pages.
REFERENCE_PAGES = {
    "api.proxybase.xyz": ("/",),  # The proxy client's API endpoint has no sign-up page.
    "docs.nodepay.ai": ("/user-participation-and-rewards/",),  # Nodepay's rewards documentation.
    "docs.ur.io": ("/provider",),  # URnetwork's headless provider documentation.
    "help.uprock.com": ("/en/articles/", "/en/help/articles/"),  # UpRock's help centre articles.
    "pool.kryptex.com": (
        "/device/gpu",  # GPU hashrate database.
        "/en/articles/",  # Kryptex Pool knowledge base.
        "/etc/dag-size-calculator",  # Calculator for ETC's GPU memory requirements.
    ),
    "traffmonetizer.io": ("/terms-of-service",),  # Traffmonetizer's legal terms.
    "ur.io": ("/docs/api/other",),  # URnetwork settlement API reference.
    "www.kryptex.com": (
        "/en/fees",  # Kryptex withdrawal fees and limits.
        "/terms-and-conditions",  # Kryptex account terms.
    ),
    "www.titannet.io": ("/learn/resources/titan-network-q3-2026-in-review",),  # Titan's rewards update.
}

# These account hosts are on different domains from the catalogued websites.
ACCOUNT_DOMAINS = {
    "teneo": ("teneo-protocol.ai",),
    "traffmonetizer": ("traffmonetizer.com",),
}

# App listings on shared store hosts lead to account creation in the app.
STORE_LISTINGS = {
    "dawn": {("chromewebstore.google.com", "/detail/dawn-validator-chrome-ext/fpdkjdnhkakefebpekbdhillbhonfjjp", "")},
    "nodle": {
        ("apps.apple.com", "/app/nodle-cash/id1480763553", ""),
        ("play.google.com", "/store/apps/details", "id=io.nodle.cash"),
    },
    "trees-app": {
        ("apps.apple.com", "/app/id6758212191", ""),
        ("play.google.com", "/store/apps/details", "id=com.trees.treesapp"),
    },
}


def referral_services():
    services = catalog.get_services()
    assert services, "The catalog did not load any services"
    providers = [service for service in services if (service.get("referral") or {}).get("code")]
    assert providers, "The catalog has no providers with referral codes"
    return providers


def links_in(text):
    return sorted({match.group().rstrip(".,;:!?") for match in LINK.finditer(unescape(text))})


def split_link(link):
    if link.startswith("//"):
        link = f"https:{link}"
    elif "://" not in link:
        link = f"https://{link}"
    return urlsplit(link)


def other_signup_links(links, service):
    signup = split_link(service["referral"]["signup_url"])
    owned_domains = set(ACCOUNT_DOMAINS.get(service["slug"], ()))
    for url in (service.get("website"), service["referral"]["signup_url"]):
        if url:
            owned_domains.add(split_link(url).hostname)
            if domain := catalog._registrable_domain(url):
                owned_domains.add(domain)
    store_listings = STORE_LISTINGS.get(service["slug"], ())
    for link in links:
        parsed = split_link(link)
        host = parsed.hostname
        if (host, parsed.path, parsed.query) in store_listings:
            yield link
            continue
        if not host or not any(host == domain or host.endswith(f".{domain}") for domain in owned_domains):
            continue
        if parsed == signup:
            continue
        if any(
            (parsed.path or "/") == path or (path != "/" and path.endswith("/") and parsed.path.startswith(path))
            for path in REFERENCE_PAGES.get(host, ())
        ):
            continue
        yield link
