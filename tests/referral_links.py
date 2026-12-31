"""Offline link policy for text shown alongside CashPilot's referral links."""

import pathlib
import re
from functools import lru_cache
from html import unescape
from urllib.parse import parse_qsl, urlsplit

import yaml

from app import catalog

# Match ordinary URLs and copyable hosts in Markdown, HTML, and plain text.
# An explicit http(s) scheme may follow a colon, as in a Markdown reference
# definition written without a space ("[signup]:https://..."). Bare hosts and
# protocol-relative links keep the stricter boundary.
LINK = re.compile(
    r"""(?:(?<![a-z0-9_@./-])https?://|(?<![a-z0-9_@./:-])(?://)?)(?:[a-z0-9-]+\.)+[a-z]{2,}"""
    r"""(?::[0-9]+)?(?:[/?#][^\s<>"'\x60()[\]{}，。；、！？）]+)?""",
    re.IGNORECASE | re.ASCII,
)

# These exact paths are reference material. Trailing slashes are interchangeable.
REFERENCE_PAGES = {
    "antgain.app": ("/privacy", "/terms"),  # AntGain privacy policy and terms.
    "api.proxybase.xyz": ("/",),  # The proxy client's API endpoint.
    "app.proxylite.ru": ("/legal/proxylite_android_user_agreement.pdf",),  # Android user agreement.
    "bytebenefit.io": ("/help", "/payouts", "/terms-of-use"),  # Help, payout information and terms.
    "bytelixir.com": ("/en/ethical-use", "/en/faq", "/en/license-agreement", "/en/privacy-policy", "/llms-full.txt"),
    "clore.ai": ("/terms-and-conditions",),  # Clore.ai terms.
    "docs.nodepay.ai": ("/nodecoin-usdnc/utility-of-usdnc",),  # Token utility guide.
    "docs.ur.io": ("/provider", "/archive/whitepaper"),  # Provider docs and whitepaper.
    "earnapp.com": ("/privacy", "/user-agreement"),  # EarnApp legal pages.
    "idlepay.io": ("/docs/docker", "/docs/payouts", "/privacy", "/sharing-agreement", "/terms"),
    "infrastructure.finance": ("/privacy", "/terms", "/blog-posts/introducing-the-dawn-validator-extension"),
    "legal.teneo.pro": ("/privacy", "/terms"),  # Teneo privacy policy and terms.
    "mystnodes.com": ("/legal/terms-and-conditions",),  # MystNodes legal terms.
    "nodepay.ai": ("/privacy-policy", "/terms-and-conditions"),  # Nodepay legal pages.
    "packetstream.io": ("/faq", "/privacy-policy", "/terms-of-service"),  # FAQ and legal pages.
    "pawns.app": ("/llm-info", "/privacy-policy", "/terms-of-use"),  # Product history and legal disclosure.
    "peer.proxybase.org": ("/privacy.html", "/terms.html"),  # ProxyBase Peer legal pages.
    "pool.kryptex.com": ("/device/gpu", "/etc/dag-size-calculator"),  # Hashrate and DAG-size reference tools.
    "proxylite.ru": ("/bonus.php", "/privacy_policy.php"),  # Daily bonus rules and privacy policy.
    "proxybase.xyz": ("/referrals",),  # Referral terms, commission and wallet attribution rules.
    "repocket.com": ("/payment-and-rewards-policy", "/privacy-policy", "/terms-and-conditions"),
    "shop.deeper.network": ("/pages/terms-of-service",),  # Deeper's shop terms.
    "spide.network": ("/terms-of-use.html",),  # Spide terms quoted in the device-limit research.
    "traffmonetizer.io": ("/privacy-policy", "/terms-of-service"),  # Traffmonetizer legal pages.
    "unmineable.com": ("/referrals",),  # Referral terms and fee schedule.
    "ur.io": ("/docs/api/other", "/docs/integrate-provider", "/docs/overview"),  # URnetwork docs.
    "vast.ai": ("/about", "/privacy"),  # Company history and privacy policy.
    "wipter.com": ("/en/support",),  # Wipter support.
    "www.capa.cloud": (
        "/gamers",
        "/legal/bans-and-appeals",
        "/legal/provider-terms",
        "/legal/renter-terms",
        "/legal/terms",
    ),  # CapaCloud host FAQ and legal pages.
    "www.ebesucher.com": ("/imprint", "/privacy-statement", "/terms"),  # eBesucher legal disclosures.
    "www.grass.io": ("/network-use-policy", "/privacy-policy", "/terms-and-conditions"),
    "www.honeygain.com": ("/press-area", "/privacy-policy", "/terms-of-use"),
    "www.kryptex.com": ("/en/fees", "/terms-and-conditions", "/privacy_policy"),
    "www.nodle.com": ("/eula", "/privacy"),  # Nodle legal pages.
    "www.passiveapp.com": ("/privacy-policy", "/terms-of-use"),  # PassiveApp legal pages.
    "www.proxyrack.com": (
        "/about",
        "/blog/best-residential-proxies",
        "/terms-of-use",
    ),  # Operator history, documented use cases and legal terms.
    "www.spide.network": ("/privacy-policy.html", "/terms-of-use.html"),  # Spide legal pages.
    "www.titannet.io": ("/titan_privacy_notice.html", "/titan_terms_of_use.html"),
    "www.trees.app": ("/llms.txt", "/privacy-policy", "/terms-of-service"),  # Product and legal reference.
    "www.wipter.com": ("/en/terms-and-conditions-of-use",),  # Wipter terms.
}

REFERENCE_SECTIONS = {
    "bytelixir.com": ("/en/blog/",),  # Bytelixir articles.
    "docs.antgain.app": ("/faq", "/node/"),  # AntGain FAQ and node docs.
    "docs.blockcast.network": ("/main/getting-started/",),  # Blockcast BEACON setup and rewards docs.
    "docs.clore.ai": ("/for-hosts/", "/help/", "/legal/", "/proof-of-holding/"),
    "docs.gradient.network": ("/hide/", "/user-products/"),  # Gradient help and product docs.
    "docs.nodle.com": (
        "/nodle-app",
        "/smart-missions",
    ),  # Nodle app documentation.
    "docs.nodepay.ai": ("/user-participation-and-rewards/",),  # Nodepay rewards docs.
    "docs.vast.ai": ("/guides/", "/host/"),  # Vast.ai user and host documentation.
    "help.earn.fm": ("/portal/en/kb/articles/",),  # Earn.fm help articles.
    "help.earnapp.com": ("/hc/en-us/articles/",),  # EarnApp help articles.
    "help.mystnodes.com": ("/", "/en/articles/"),  # MystNodes help centre and articles.
    "help.proxyrack.com": ("/en/articles/",),  # ProxyRack help articles.
    "help.trees.app": ("/en/articles/",),  # Trees App help articles.
    "help.uprock.com": ("/en/articles/", "/en/help/articles/"),  # UpRock help articles.
    "pool.kryptex.com": ("/articles/", "/en/articles/"),  # Kryptex knowledge base.
    "shop.deeper.network": ("/blogs/newsletters/",),  # Deeper newsletters.
    "support.honeygain.com": ("/hc/en-us/articles/",),  # Honeygain help articles.
    "teneo-protocol.ai": ("/blog/",),  # Teneo articles.
    "unmineable.com": ("/support/article/",),  # unMineable help articles.
    "vast.ai": ("/article/",),  # Vast.ai articles.
    "www.ebesucher.com": ("/advertising/faq/", "/blog/", "/earn-money/beermoney", "/faq/"),
    "www.grass.io": ("/learn/",),  # Grass help and explanatory articles.
    "www.nodle.com": ("/post/",),  # Nodle case studies.
    "www.kryptex.com": ("/en/news/",),  # Kryptex news articles.
    "www.titannet.io": ("/learn/resources/",),  # Titan articles.
}

# Account hosts on domains other than the catalogued websites. They live in the
# referral rule's data file, which scripts/referral_text_lint.py reads too.
RULES_FILE = pathlib.Path(__file__).resolve().parents[1] / "services" / "_referral_rules.yml"
ACCOUNT_DOMAINS = {
    slug: tuple(hosts)
    for slug, hosts in (yaml.safe_load(RULES_FILE.read_text(encoding="utf-8"))["provider_domains"] or {}).items()
}

# App listings on shared store hosts lead to account creation in the app.
STORE_LISTINGS = {
    "dawn": {("chromewebstore.google.com", "/detail/dawn-validator-chrome-ext/fpdkjdnhkakefebpekbdhillbhonfjjp", "")},
    "earnfm": {("apps.apple.com", "id6459364793", "")},
    "nodle": {
        ("apps.apple.com", "id1480763553", ""),
        ("play.google.com", "/store/apps/details", "id=io.nodle.cash"),
    },
    "trees-app": {
        ("apps.apple.com", "id6758212191", ""),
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
    text = LEGAL_NAME.sub("", unescape(text))
    return sorted({match.group().rstrip(".,;:!?") for match in LINK.finditer(text)})


@lru_cache(maxsize=8192)
def split_link(link):
    if link.startswith("//"):
        link = f"https:{link}"
    elif "://" not in link:
        link = f"https://{link}"
    return urlsplit(link)


# Pawns.app is the former service's brand and the first part of its registered company name.
BRAND_ALIASES = {"iproyal": {"Pawns.app", "Pawns.App"}}
LEGAL_NAME = re.compile(r"(?<![/:.\w])PAWNS\.APP LTD\b")


def store_listing(parsed, listings):
    for host, path, query in listings:
        if parsed.hostname != host:
            continue
        if path.startswith("/") and parsed.path == path and set(parse_qsl(query)) <= set(parse_qsl(parsed.query)):
            return True
        if path in parsed.path.split("/"):
            return True
    return False


def other_signup_links(links, service):
    signup = split_link(service["referral"]["signup_url"])
    owned_domains = set(ACCOUNT_DOMAINS.get(service["slug"], ()))
    for url in (
        service.get("website"),
        service["referral"]["signup_url"],
        (service.get("cashout") or {}).get("dashboard_url"),
    ):
        if url:
            owned_domains.add(split_link(url).hostname)
            if domain := catalog._registrable_domain(url):
                owned_domains.add(domain)
    store_listings = STORE_LISTINGS.get(service["slug"], ())
    for link in links:
        if link == service["name"] or link in BRAND_ALIASES.get(service["slug"], ()):
            continue
        parsed = split_link(link)
        host = parsed.hostname
        if store_listing(parsed, store_listings):
            yield link
            continue
        if not host or not any(host == domain or host.endswith(f".{domain}") for domain in owned_domains):
            continue
        if parsed == signup:
            continue
        path = parsed.path or "/"
        if (path.rstrip("/") or "/") in REFERENCE_PAGES.get(host, ()):
            continue
        if any(
            path == prefix or (prefix not in ("/", "") and prefix.endswith("/") and path.startswith(prefix))
            for prefix in REFERENCE_SECTIONS.get(host, ())
        ):
            continue
        yield link
