import re
import unicodedata
from pathlib import Path

import pytest

from tests.referral_links import links_in, other_signup_links, referral_services, split_link

MARKDOWN_LINK = re.compile(r"\[([^]\n]+)\]\(<?([^>\s)]+)>?")
ROOT = Path(__file__).resolve().parents[1]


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
        body = page.read_text(encoding="utf-8")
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


# Turkish puts the percent sign first. Translations also use decimal commas,
# full-width symbols, and non-breaking spaces before the unit.
_UNIT = r"(?:[%٪$€£¥₹₩₽₴₺₱฿₫]|USD|EUR|GBP|dollars?|euros?|percent)"
_AMOUNT = re.compile(rf"{_UNIT}\s*\d|\d\s*{_UNIT}", re.I)
# A translated disclosure can appear on a page without the original link.
_COMMISSION = re.compile(
    r"commission|comisión|komisyon|provision|комисси|комісі|prowizj|comissão|commissie|komisi|"
    r"عمولة|कमीशन|紹介料|수수료|ค่าคอมมิชชัน|hoa hồng|佣金",
    re.I,
)
_RECIPIENT = re.compile(r"CashPilot(?:Club)?|\b(?:maintainer|author|the project|we|us)\b", re.I)
_PAYMENT = re.compile(
    r"\b(?:paid|rewarded|referral link|affiliate link)\b"
    r"|\bpays?\s+(?:the\s+|our\s+)?(?:CashPilot|project|maintainer|author|us|code['’]s owner|[$€£]|\d)"
    r"|\b(?:CashPilot(?:Club)?|maintainer|author|project|we)\s+(?:(?:may|can|will)\s+)?(?:earns?|receives?|gets?|keeps?)\b",
    re.I,
)
_REFERRAL_COMMISSION = re.compile(r"\breferral commissions?\b", re.I)
_DISCLOSED_LINK = re.compile(r"https?://(?:[\w-]+\.)*(?:unraid\.net|cointracking\.info)(?![\w.-])", re.I)


def _publishes_commission(text: str) -> bool:
    # Keep the discount before a signup URL separate from the disclosure after
    # it, even in languages that do not put a full stop between them.
    text = unicodedata.normalize("NFKC", text)
    for paragraph in re.split(r"\n\s*\n|\n(?=[|*-])", text):
        if not _AMOUNT.search(paragraph):
            continue
        linked = _DISCLOSED_LINK.search(paragraph)
        for sentence in re.split(r"https?://[^\s)>]+|\.(?!\d)|[!?。！？।]", paragraph):
            sentence = re.sub(
                rf"(?:{_UNIT}\s*\d+(?:[.,]\d+)?|\d+(?:[.,]\d+)?\s*{_UNIT})\s+"
                r"(?:off|discount|(?:platform |pool )fee)\b",
                "",
                sentence,
                flags=re.I,
            )
            sentence = re.sub(
                rf"\byou (?:get|receive) (?:an? )?(?:{_UNIT}\s*\d+(?:[.,]\d+)?|\d+(?:[.,]\d+)?\s*{_UNIT})\s+"
                r"(?:starting balance|(?:sign-?up |starting |welcome )?bonus)\b",
                "",
                sentence,
                flags=re.I,
            )
            if not _AMOUNT.search(sentence):
                continue
            if _REFERRAL_COMMISSION.search(sentence):
                return True
            if re.search(r"\b(?:referrer|the person who referred you)\b", sentence, re.I):
                return True
            if _RECIPIENT.search(sentence) and (linked or _COMMISSION.search(sentence) or _PAYMENT.search(sentence)):
                return True
    return False


def test_public_disclosures_do_not_publish_commission_amounts():
    docs = ROOT / "docs"
    pages = [ROOT / "README.md", *sorted(docs.rglob("*.md")), *sorted(docs.rglob("*.html"))]
    assert docs / "app-stores.md" in pages
    assert len(list(docs.glob("i18n/*/app-stores.md"))) >= 19
    offenders = [str(p.relative_to(ROOT)) for p in pages if _publishes_commission(p.read_text(encoding="utf-8"))]
    assert not offenders, "Remove the referral payout from:\n" + "\n".join(offenders)


@pytest.mark.parametrize(
    "text",
    [
        "Referral link: CashPilotClub earns\n12.5% of each sale.",
        "The maintainer may receive $8 per signup.",
        "The author gets 5 EUR per licence.",
        "An affiliate pays the project a 3,5 % commission.",
        "[Link](https://unraid.net/pricing) CashPilotClub %１０ kazanır.",
        "CashPilotClub receives ٣٪.",
        "CashPilotClub puede recibir una comisión de 15 €.",
        "CashPilotClub 可能会获得 ５％ 的佣金。",
        'referrer: "4% of the signup fee"',
        "The provider pays the maintainer 0.25% of your rewards.",
        "The referrer gets 5% of each deposit.",
        "| The person who referred you | 10% of your points |",
        "Offers a generous 15% lifetime referral commission.",
        "You get a $5 starting balance and CashPilotClub earns a 10% commission.",
    ],
)
def test_commission_amounts_are_detected(text):
    assert _publishes_commission(text)


@pytest.mark.parametrize(
    "text",
    [
        "Get 10% off. CashPilotClub may earn a commission.",
        "Get 10% off and CashPilotClub may earn a commission.",
        "You get $10 off and the maintainer may earn a commission.",
        "You get 10% off: https://cointracking.info?ref=example CashPilotClub may earn a commission.",
        "With CashPilotClub's referral code it charges a 0.75% platform fee.",
        "The maintainer gets a reward. You get a $5 starting balance.",
        "You get a $5 starting balance and CashPilotClub may earn a commission.",
    ],
)
def test_buyer_discounts_bonuses_and_pool_fees_are_allowed(text):
    assert not _publishes_commission(text)
