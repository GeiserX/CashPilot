import re
from hashlib import sha256
from pathlib import Path

import pytest

from tests.referral_links import GRASS_CLAIM_HOST, links_in, other_signup_links, referral_services, split_link

MARKDOWN_LINK = re.compile(r"\[([^]\n]+)\]\(<?([^>\s)]+)>?")
ROOT = Path(__file__).resolve().parents[1]
GRASS_REMINDER = re.compile(rf"\bClaim only on {re.escape(GRASS_CLAIM_HOST)}(?=\.(?:\s|$))")

# Remove LEGACY_RATINGS, GENERATED_RATINGS, the sha256 import and
# LEGACY_AGENT_EXAMPLE once #1282 and #1285 are on main.
# A changed ratings block is scanned in full.
LEGACY_RATINGS = (
    "c817c207e798c5fc882ecc33830ecc71146e361ebe253c7921df79192cc0dd63"  # #1285 regenerates the ratings citations.
)
LEGACY_AGENT_EXAMPLE = "Do you want the referral link, or a plain link to honeygain.com?"  # #1282
GENERATED_RATINGS = re.compile(r"<!-- BEGIN GENERATED: ratings -->.*?<!-- END GENERATED: ratings -->", re.S)


def referral_text(page, body):
    if page == ROOT / "docs/ratings.md":
        generated = GENERATED_RATINGS.search(body)
        if generated and sha256(generated[0].encode()).hexdigest() == LEGACY_RATINGS:
            body = body[: generated.start()] + body[generated.end() :]
    if page == ROOT / "docs/for-ai-agents.md":
        body = body.replace(LEGACY_AGENT_EXAMPLE, "")
    if page == ROOT / "docs/guides/grass.md":
        body = GRASS_REMINDER.sub("", body)
    return body


def keep_distinct_link_labels(match):
    label, target = match.groups()
    if links_in(label) == [label] and split_link(label).hostname == split_link(target).hostname:
        return target
    return match[0]


def test_docs_offer_only_the_referral_signup_link():
    providers = referral_services()
    failures = []
    pages = [ROOT / "README.md", *sorted((ROOT / "docs").rglob("*.md"))]
    for page in pages:
        body = referral_text(page, page.read_text(encoding="utf-8"))
        links = links_in(MARKDOWN_LINK.sub(keep_distinct_link_labels, body))
        reported = set()
        for service in providers:
            for link in other_signup_links(links, service):
                if link not in reported:
                    failures.append(f"{page.relative_to(ROOT)} ({service['slug']}): {link}")
                    reported.add(link)
    assert not failures, f"{len(failures)} alternate sign-up links:\n" + "\n".join(failures)


@pytest.mark.parametrize("definition", ["[signup]: https://earnapp.com", "[signup]:https://earnapp.com"])
def test_reference_definitions_are_found_with_or_without_a_space(definition):
    assert links_in(f"[Create account][signup]\n\n{definition}\n") == ["https://earnapp.com"]
