import re
from pathlib import Path

from tests.referral_links import links_in, other_signup_links, referral_services, split_link

LINK_LABEL = re.compile(r"\[[^]\n]+\](?=\()")

ROOT = Path(__file__).resolve().parents[1]


def test_docs_offer_only_the_referral_signup_link():
    providers = referral_services()
    failures = []
    pages = [ROOT / "README.md", *sorted((ROOT / "docs").rglob("*.md"))]
    for page in pages:
        if page.name == "income-export.md":  # The income-export links are handled by PR #1202.
            continue
        body = page.read_text(encoding="utf-8")
        # A Markdown label opens its link target. A host elsewhere is copyable on its own.
        links = links_in(LINK_LABEL.sub("", body))
        reported = set()
        destinations = {split_link(link) for link in links}
        for service in providers:
            if split_link(service["referral"]["signup_url"]) in destinations:
                for link in other_signup_links(links, service):
                    if link not in reported:
                        failures.append(f"{page.relative_to(ROOT)} ({service['slug']}): {link}")
                        reported.add(link)
    assert not failures, f"{len(failures)} alternate sign-up links:\n" + "\n".join(failures)
