"""The docs never state a typical or expected earnings figure.

The guides used to carry a "Monthly range" row such as "$0 - $300 (estimate)",
drawn from the catalogue's earnings.monthly_low and monthly_high, and prose such
as "RTX 3060 ~$1-3/day" or "about $0.57 in 30 days". Those figures were true on
the day someone looked them up, then went stale as token prices, difficulty and
demand moved. CashPilotClub does not state them. What a user's own nodes earn is
measured by the app.

Checked, in every page under docs/ (English and docs/i18n/<locale>/), except
the pages in SKIPPED:

* no table row holds an earnings range: a "Monthly range" row, or a cell that
  is a money range ("$0 - $5 (estimate)", "0 - 2 EUR"), in any language, unless
  the row's label names a cost ("| Hardware cost | $200-500 |");
* no sentence states a money amount per hour, day, week, month or year, or a
  "typical", "average", "estimate" or "ceiling" amount (the patterns of
  tests/test_catalog_no_typical_earnings.py, which guards the catalogue text);
* a translated page states no money amount next to a word for "a month", "a
  day", "an hour" or "a year" in its language (the English patterns above do
  not read other languages);
* no page says the catalogue shows a "monthly estimate";
* scripts/new_service_stub.py, which draws a new guide, writes no range.

Not flagged, because they are terms the provider publishes, not earnings: a
per-unit rate ("$0.10/GB", "$1.35/TB stored per month"), a minimum payout, a
fee, a cost (electricity, hardware, stake) and a sign-up or referral bonus.
"""

from __future__ import annotations

import re
import sys
import unicodedata
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "docs"

# Left out, with the reason:
# - docs/ratings.md and its translations: #1281 is editing that page. The
#   coordinator sweeps it after #1281 lands, then this entry goes.
# - changelogs and handwritten release history: they record what was true
#   then, and rewriting the past is not the fix.
SKIPPED = (
    re.compile(r"^(?:i18n/[^/]+/)?ratings\.md$"),
    re.compile(r"^(?:i18n/[^/]+/)?changelog[^/]*\.md$"),
)


def _skipped(path: Path) -> bool:
    rel = path.relative_to(DOCS).as_posix()
    return any(p.match(rel) for p in SKIPPED)


PAGES = sorted(p for p in DOCS.rglob("*.md") if not _skipped(p))
GUIDES = [p for p in PAGES if p.parent.name == "guides"]
TRANSLATED = [p for p in PAGES if p.relative_to(DOCS).parts[0] == "i18n"]

# --- The range row -----------------------------------------------------------

_NUM = r"\d[\d,]*(?:\.\d+)?"
_CUR = r"(?:US\$|[$€£]|\bUSD\b|\bEUR\b)"
# A money range at the start of a table cell: "$0 - $5 (estimate)", "0 - 2 EUR",
# "$0 bis $5", "0 à 5 $", "$0〜$3", "$0 đến $3", "＄０～＄３". The cell is NFKC-
# normalised first, so full-width digits, brackets and signs read as ASCII. The
# connector is "to" or a dash in any of the docs' 20 languages, and a currency
# must stand on one side or the other: "0 to 600 seconds" is not money.
_CONNECTOR = r"(?:-|–|—|~|〜|to|bis|à|a|tot|do|до|ile|hingga|sampai|ถึง|hanggang|إلى|से|đến|到|至)"
RANGE_CELL = re.compile(
    rf"^\s*(?:{_CUR}\s?)?{_NUM}(?:\s?{_CUR})?\s?{_CONNECTOR}\s?(?:{_CUR}\s?)?{_NUM}(?:\s?{_CUR})?(?=\s|$|\(|,|،|arası)",
    re.IGNORECASE,
)
_HAS_CUR = re.compile(_CUR, re.IGNORECASE)


def _range_cell(cell: str) -> bool:
    m = RANGE_CELL.match(unicodedata.normalize("NFKC", cell))
    return bool(m and _HAS_CUR.search(m.group(0)))


RANGE_LABEL = re.compile(r"^\s*monthly\s+(?:range|earnings|estimate)\b", re.IGNORECASE)

# Words that say an amount is a cost, a fee or a price, not earnings, in the
# docs' 20 languages. A table row whose label holds one ("| Hardware cost |
# $200-500 |") may state a range, and a translated sentence that holds one just
# before its amount ("Strom kostet 20 $ im Monat") may state a monthly figure.
COST_WORDS = re.compile(
    r"\b(?:fees?|minimum|min|payouts?|withdrawals?|threshold|hardware|stake|price[ds]?|bonus|costs?|rent"
    r"|electricity|power|bill)\b"  # en
    r"|cost[oe]s?|cuesta|precio|tarifa|comisi[oó]n|electricidad"  # es
    r"|kosten|kostet|preis|geb[uü]hr|strom"  # de
    r"|co[uû]t(?:e|ent)?|prix|frais|[ée]lectricit[ée]"  # fr
    r"|costa|prezzo|commissione|elettricit[àa]"  # it
    r"|custos?|custa|pre[çc]o|taxa|energia"  # pt-BR
    r"|kost\b|prijs|stroom"  # nl
    r"|koszt\w*|cena|op[łl]at\w*|pr[aą]d"  # pl
    r"|сто[иі]\w*|цен\w*|комисси\w*|электричеств\w*"  # ru
    r"|варт[іо]ст\w*|кошту\w*|ціна|комісі\w*|електро\w*"  # uk
    r"|maliyet\w*|fiyat\w*|[üu]cret\w*|elektrik"  # tr
    r"|تكلف\w*|سعر|رسوم|كهرباء"  # ar
    r"|लागत|कीमत|शुल्क|बिजली"  # hi
    r"|biaya|harga|listrik"  # id
    r"|gastos|presyo|bayad|kuryente"  # fil
    r"|費用|コスト|価格|料金|電気代|電力"  # ja
    r"|비용|가격|요금|수수료|전기"  # ko
    r"|ค่าใช้จ่าย|ราคา|ค่าธรรมเนียม|ค่าไฟ"  # th
    r"|chi phí|tiền điện|giá"  # vi
    r"|成本|费用|价格|电费|手续费",  # zh-Hans
    re.IGNORECASE,
)


def range_rows(markdown: str) -> list[str]:
    """Every table row of ``markdown`` that states an earnings range."""
    rows = []
    for line in markdown.splitlines():
        if not line.lstrip().startswith("|"):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        earnings_range = not COST_WORDS.search(cells[0]) and any(_range_cell(c) for c in cells[1:])
        if earnings_range or any(RANGE_LABEL.match(c) for c in cells):
            rows.append(line.strip())
    return rows


# --- Typical or time-based figures in prose ----------------------------------
# The same shapes tests/test_catalog_no_typical_earnings.py flags in the
# catalogue, so a figure taken out of one does not come back through the other.

AMOUNT = (
    r"(?:"
    rf"[$€£]\s?{_NUM}(?:\s?(?:-|–|to)\s?[$€£]?{_NUM})?"
    rf"|\b(?:USD|EUR|US\$)\s?{_NUM}(?:\s?(?:-|–|to)\s?{_NUM})?"
    rf"|\b{_NUM}\s?(?:USD|EUR|USDT|USDC|dollars?|cents?|bucks)\b"
    r"|\b(?:one|a few|a couple of)\s+(?:cents?|dollars?|bucks|euros?)\b"
    r"|\b(?:single|double|triple)[- ]digit dollars?\b"
    r")"
)
_COUNT = r"(?:a|an|one|two|three|four|five|six|seven|eight|nine|ten|\d+)"
PERIOD = r"(?:hrs?|hours?|h|days?|weeks?|wks?|mo|mos|months?|years?|yrs?)\b"
PER_TIME = re.compile(
    rf"{AMOUNT}(?:\s+(?:earned|made|paid))?\s*(?:/\s*|\bper\s+|\ba\s+|\ban\s+|\b(?:in|over)\s+{_COUNT}(?:\s+to\s+{_COUNT})?\s+){PERIOD}",
    re.IGNORECASE,
)
TYPICAL = r"\b(?:typical(?:ly)?|averag(?:e|ed|es|ing)|estimat(?:e|ed|es|ing)|ceilings?)\b"
TYPICAL_BEFORE = re.compile(rf"{TYPICAL}(?P<gap>[^.;:()]{{0,40}}?){AMOUNT}", re.IGNORECASE)
# "$490 is Clore.ai's own ceiling": the word can also follow the amount, a few words on.
# A dot inside a name ("Clore.ai") does not end the clause.
TYPICAL_AFTER = re.compile(rf"{AMOUNT}(?P<gap>(?:[^.;:()]|\.(?=\S)){{0,30}}?){TYPICAL}", re.IGNORECASE)
# "$0 - $300 (estimate)": the old range's marker, in brackets after the amount.
# TYPICAL_AFTER stops at "(", so the bracket needs its own pattern. The words are
# the ones the old range rows used in each language.
PAREN_ESTIMATE = re.compile(
    rf"{AMOUNT}\s*\(\s*~?\s*(?:{TYPICAL}|est\.|estimaci[oó]n|sch[aä]tzung|تقدير|tantya)",
    re.IGNORECASE,
)
NOT_EARNINGS = re.compile(
    r"\b(?:fees?|minimum|min|payouts?|withdrawals?|threshold|hardware|stake|price[ds]?|bonus|costs?|rent)\b",
    re.IGNORECASE,
)
# A time-based amount that a guide states as a cost, not as earnings: "At
# $0.20/kWh that costs about $20 a month". The clause before the amount says so.
COST_BEFORE = re.compile(r"\b(?:costs?|rent|fee|bill|electricity|power)\b[^.;:]{0,30}$", re.IGNORECASE)

# Published per-unit rates and reward rules a guide quotes as a fact of the
# offer, not a forecast. None of them matches the patterns above today; they
# are listed so a later widening of the patterns keeps them, and so the choice
# to keep them is written down.
PUBLISHED_RATES = (
    "$0.10/GB",  # PacketStream, IdlePay (home connection)
    "$0.05/GB",  # IdlePay (datacenter or VPS)
    "$0.10 per GB",  # Trees App help centre
    "$1.35/TB stored",  # Storj, since 1 September 2026
    "$1/TB egress",  # Storj
    "$1/TB audit/repair",  # Storj
    "$1 per TB stored per month",  # Sia's recommended host price
    "0.1 NODR for each hour",  # Noderr's published testnet reward rule
    "2.4 NODR a day per wallet",  # Noderr's published testnet cap
)

# "a monthly estimate" for each catalogue row: the catalogue shows none since #1289.
# "CashPilot gives no monthly estimate" says the opposite, so "no" before it passes.
MONTHLY_ESTIMATE = re.compile(r"(?<!\bno )\bmonthly (?:earnings )?estimates?\b", re.IGNORECASE)
# The same words in the translations of getting-started.md, one per language.
MONTHLY_ESTIMATE_TRANSLATED = re.compile(
    r"تقدير شهري|monatliche[n]? Schätzung|estimación mensual|buwanang tantya|estimation mensuelle"
    r"|मासिक अनुमान|perkiraan bulanan|stima mensile|月ごとの見込み額|월 예상 수익|maandelijkse schatting"
    r"|miesięcznym? szacunk\w*|estimativa mensal|оценк\w* дохода за месяц|ค่าประมาณรายเดือน"
    r"|aylık (?:bir )?tahmin|місячн\w* оцінк\w*|ước tính hằng tháng|每月估算",
    re.IGNORECASE,
)

# Words for "a month", "a day", "an hour" and "a year" in the docs' 19 other
# languages. A money amount within a few words of one is a time-based figure.
PERIOD_WORDS = (
    r"al mes|por mes|al día|por día|por hora|al año"  # es
    r"|im Monat|pro Monat|monatlich|am Tag|pro Tag|pro Stunde|im Jahr"  # de
    r"|par mois|par jour|par heure|par an\b"  # fr
    r"|al mese|al giorno|all'ora|all'anno"  # it
    r"|por mês|por dia|por ano"  # pt-BR
    r"|per maand|per dag|per uur|per jaar"  # nl
    r"|miesięcznie|na miesiąc|dziennie|na godzinę|rocznie"  # pl
    r"|в месяц|в день|в час|в год"  # ru
    r"|на місяць|на день|на годину|на рік"  # uk
    r"|ayda|aylık|günde|saatte|yılda"  # tr
    r"|شهري|في الشهر|يومي|في اليوم"  # ar
    r"|महीने में|हर महीने|प्रति माह|प्रति दिन|प्रति घंटे"  # hi ("24 महीने बाद" is "24 months later")
    r"|sebulan|per bulan|sehari|per hari|per jam"  # id
    r"|kada buwan|bawat buwan|kada araw|bawat araw"  # fil
    r"|月に|月額|毎月|1日あたり|1 日あたり"  # ja
    r"|한 달에|매달|매월|하루에"  # ko
    r"|ต่อเดือน|ต่อวัน|ต่อชั่วโมง"  # th
    r"|mỗi tháng|hằng tháng|mỗi ngày|mỗi giờ"  # vi
    r"|每月|每天|每小时|每年|一个月"  # zh-Hans
)
_MONEY = rf"(?:[$€£]\s?{_NUM}|{_NUM}\s?[$€£]|\b(?:USD|EUR)\s?{_NUM}|{_NUM}\s?(?:USD|EUR)\b)"
PERIOD_NEAR_MONEY = re.compile(
    rf"(?:{_MONEY}[^.。;；:：]{{0,25}}?(?:{PERIOD_WORDS})|(?:{PERIOD_WORDS})[^.。;；:：]{{0,25}}?{_MONEY})",
    re.IGNORECASE,
)


# A published per-unit rate ("$1.35/TB", "$0.10 pro GB"): the amount is for a
# unit of service, not a period, so it is taken out before the period check.
PER_UNIT_MONEY = re.compile(
    rf"{_MONEY}\s*(?:/\s*|\b(?:per|pro|por|par|je|за|لكل)\s+)(?:[KMGT]i?B|kWh|Mbps|Gbps)\b",
    re.IGNORECASE,
)


# Words for "earns" in the same languages. "Paga la electricidad y gana $30 al
# mes" names a cost, then an earning: the amount is the earning.
EARN_WORDS = re.compile(
    r"earn|gana|verdien|gagn|guadagn|ganh|zarab|зарабат|приносит|заробля|kazan|يكسب|يربح|कमा"
    r"|menghasilkan|kumikita|稼|벌|ได้รับ|kiếm|赚",
    re.IGNORECASE,
)


def _named_a_cost(clause: str) -> bool:
    """Whether ``clause`` calls the amount after it a cost, not an earning."""
    costs = [m.end() for m in COST_WORDS.finditer(clause)]
    earns = [m.end() for m in EARN_WORDS.finditer(clause)]
    return bool(costs) and (not earns or costs[-1] > earns[-1])


def translated_figures(text: str) -> list[str]:
    """Every money amount next to a word for a period, in a translated page.

    A per-unit rate is not one, and neither is an amount the same clause calls
    a cost, fee or price ("Strom kostet 20 $ im Monat").
    """
    text = PER_UNIT_MONEY.sub(" ", text)
    found = []
    for m in PERIOD_NEAR_MONEY.finditer(text):
        clause = re.split(r"[.。;；:：!?！？]", text[max(0, m.start() - 40) : m.start()])[-1]
        if _named_a_cost(clause):
            continue
        found.append(m.group(0))
    return found


FENCE = re.compile(r"^(\s*)(```|~~~).*?^\1\2[^\n]*$", re.MULTILINE | re.DOTALL)
COMMENT = re.compile(r"<!--.*?-->", re.DOTALL)


def prose(markdown: str) -> str:
    """``markdown`` without code blocks and comments, one wrapped paragraph per line."""
    text = COMMENT.sub("", FENCE.sub("", markdown))
    lines = [re.sub(r"^\s*(?:>\s?)+", "", line).strip() for line in text.splitlines()]
    paragraphs, current = [], []
    for line in lines:
        if line:
            current.append(line)
        elif current:
            paragraphs.append(" ".join(current))
            current = []
    if current:
        paragraphs.append(" ".join(current))
    return "\n".join(paragraphs)


def earnings_figures(text: str) -> list[str]:
    """Every typical or time-based earnings figure in ``text``, as quoted from it."""
    for rate in PUBLISHED_RATES:
        text = text.replace(rate, " ")
    found = []
    for m in PER_TIME.finditer(text):
        if COST_BEFORE.search(text[max(0, m.start() - 60) : m.start()]):
            continue
        found.append(m.group(0))
    for m in TYPICAL_BEFORE.finditer(text):
        after = text[m.end() : m.end() + 20]
        if NOT_EARNINGS.search(m.group("gap")) or NOT_EARNINGS.match(after.lstrip()):
            continue
        found.append(m.group(0))
    found += [m.group(0) for m in TYPICAL_AFTER.finditer(text) if not NOT_EARNINGS.search(m.group("gap"))]
    found += [m.group(0) for m in PAREN_ESTIMATE.finditer(text)]
    return found


def _rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def test_the_pages_were_found():
    assert len([p for p in GUIDES if p.parent == DOCS / "guides"]) > 50
    assert len(TRANSLATED) > 100
    assert (DOCS / "faq.md") in PAGES
    assert (DOCS / "ratings.md") not in PAGES


@pytest.mark.parametrize("path", PAGES, ids=_rel)
def test_no_earnings_range_row(path: Path):
    rows = range_rows(path.read_text(encoding="utf-8"))
    assert not rows, (
        f"{_rel(path)} states an earnings range. It goes stale, so drop the row; the payout "
        "minimum, methods and frequency stay:\n" + "\n".join(rows)
    )


@pytest.mark.parametrize("path", PAGES, ids=_rel)
def test_no_typical_or_time_based_earnings_figure(path: Path):
    hits = []
    translated = path in TRANSLATED
    for paragraph in prose(path.read_text(encoding="utf-8")).splitlines():
        figures = earnings_figures(paragraph) + (translated_figures(paragraph) if translated else [])
        figures += [m.group(0) for m in MONTHLY_ESTIMATE.finditer(paragraph)]
        if translated:
            figures += [m.group(0) for m in MONTHLY_ESTIMATE_TRANSLATED.finditer(paragraph)]
        hits += [f"{figure!r} in {paragraph[:200]!r}" for figure in figures]
    assert not hits, (
        f"{_rel(path)} states a typical or time-based earnings figure. It goes stale, so say what "
        "earnings depend on instead (per-unit rates, minimums, fees, costs and bonuses are fine):\n" + "\n".join(hits)
    )


def test_the_guide_stub_writes_no_range():
    sys.path.insert(0, str(ROOT / "scripts"))
    import new_service_stub

    assert "monthly" not in new_service_stub.TEMPLATE.lower()
    assert "{earnings}" not in new_service_stub.TEMPLATE
    # A catalogue entry with a non-zero range still draws a guide without it.
    from app import catalog

    slugs = [s["slug"] for s in catalog.get_services() if (s.get("earnings") or {}).get("monthly_high")]
    assert slugs, "no catalogue entry has a monthly_high to test the stub with"
    for slug in slugs:
        guide = new_service_stub.render(slug)
        assert not range_rows(guide), (slug, range_rows(guide))
        assert "(estimate)" not in guide, slug


@pytest.mark.parametrize(
    "row",
    [
        "| Monthly range | $0 - $300 (estimate) |",
        "| Earnings | $50-200 |",
        "| Monthly range | $0 today |",
        "| Monthly range | 0 - 2 EUR (estimate) |",
        "| Monthly range | $0 - $2 per TB stored (estimate) |",
        "| Rango mensual | $0 - $5 (estimación) |",
        "| النطاق الشهري | $0 - $3 (تقدير) |",
        "| Buwanang saklaw | $0 - $3 (tantya) |",
        "| Monatliche Spanne | 0 - 2 EUR (Schätzung) |",
        "| Monatliche Spanne | $0 bis $5 (Schätzung) |",
        "| Fourchette mensuelle | 0 à 5 $ (estimation) |",
        "| 月ごとの範囲 | $0〜$3(見込み) |",
        "| Phạm vi hằng tháng | $0 đến $3 (ước tính) |",
        "| 每月范围 | ＄０～＄３（估算） |",
        "| 每月范围 | $0 到 $3（估算） |",
        "| Rango mensual | $0 a $5 (estimación) |",
        "| Intervallo mensile | 0-5 $ (stima) |",
        "| Intervallo mensile | $0 a $5 (stima) |",
        "| Faixa mensal | $0 a $5 (estimativa) |",
        "| Maandelijkse spreiding | $0 tot $5 (schatting) |",
        "| Zakres miesięczny | $0 do $5 (szacunek) |",
        "| Zakres miesięczny | $0–$5 (szacunek) |",
        "| Месячный диапазон | $0 до $5 (оценка) |",
        "| Місячний діапазон | $0–$5 (оцінка) |",
        "| Aylık aralık | $0 ile $5 arası (tahmin) |",
        "| النطاق الشهري | $0 إلى $3 (تقدير) |",
        "| मासिक सीमा | $0 से $5 (अनुमान) |",
        "| Kisaran bulanan | $0 hingga $5 (perkiraan) |",
        "| Kisaran bulanan | $0 sampai $5 (perkiraan) |",
        "| 월 범위 | $0~$5 (예상) |",
        "| ช่วงรายเดือน | $0 ถึง $5 (ประมาณการ) |",
        "| Buwanang saklaw | $0 hanggang $5 (tantya) |",
    ],
)
def test_the_row_guard_flags(row: str):
    assert range_rows(row), row


@pytest.mark.parametrize(
    "row",
    [
        "| Minimum payout | $0 (no threshold, funds land in your own wallet) |",
        "| Minimum payout | $4 ($2 after the first payout) |",
        "| Minimum payout | 200 CLORE (or 0.0001 BTC, or 10 USDT/USDC) |",
        "| Devices per IP | 1 |",
        "| `PersistentKeepalive` | 0 to 600 seconds. 25 when the file has none, says off or says 0. |",
        "| Requirement | 2 to 4 GB RAM |",
        "| Storj | $1.35/TB stored, $1/TB egress |",
        "| [Sia (hostd)](sia-hostd.md) | Storage 256GB | Docker | $0 | active |",
        "| Payout frequency | On request (auto-redeem available: PayPal $10 min, Wise $10 min, Amazon $50 min) |",
        "| Hardware cost | $200-500 |",
        "| Hardware | $350-400 (Deeper Connect router) |",
        "| Hardware-Kosten | 200-500 $ |",
    ],
)
def test_the_row_guard_keeps(row: str):
    assert not range_rows(row), row


@pytest.mark.parametrize(
    "text",
    [
        "Earnings depend on GPU model and availability of work. RTX 3060 ~$1-3/day.",
        "Requires NVIDIA GPU with 8GB+ VRAM. RTX 4090 claims of $500-1000/mo (likely lower in practice).",
        "$490 is Clore.ai's own ceiling for one RTX 4090 listed by the minute",
        "That is about $0.02 a day, or about $0.57 in 30 days, before the 1% pool fee",
        "The site's llms.txt claims $10-30 a month per device.",
        "active staking nodes averaged 11.14 xBZZ per month (under $1/month at observed prices)",
        "A machine that earns about $3 a month breaks even on electricity at about $0.10/kWh",
        "Users report around $5 a month per device.",
        "Earnings: $0 - $300 (estimate).",
        "Earnings: $0 - $300 ( estimated ).",
        "Ganancias: $0 - $5 (estimación).",
        "About $3 (est.) for a home connection.",
    ],
)
def test_the_prose_guard_flags(text: str):
    assert earnings_figures(text), text


@pytest.mark.parametrize(
    "text",
    [
        "Pays $0.10/GB for bandwidth shared. Earnings depend heavily on demand for your IP's location.",
        "IdlePay pays a fixed rate per GB: $0.10/GB on a home connection and $0.05/GB on a datacenter or VPS address.",
        "get paid $1.35/TB stored per month plus $1/TB egress (rates since 1 September 2026)",
        "$1.35/TB stored + $1/TB egress + $1/TB audit/repair since 1 September 2026.",
        "Sia recommends $1 per TB stored per month and more than $5 per TB downloaded",
        "up to 0.1 NODR for each hour your node is online, and up to 2.4 NODR a day per wallet.",
        "Trees App pays $0.10 per GB shared on a desktop, by its help centre.",
        "At $0.20/kWh that costs about $20 a month.",
        "Requires 4,000 PRE stake (~$100-200).",
        "Requires Deeper Connect hardware ($200-500).",
        "Minimum $15. Methods: USDT on BEP20 or Polygon ($1 fee) or TRC20 ($3 fee).",
        "signing up through this link gives you a $1 (10,000 Coins) welcome bonus.",
        "What you earn depends only on your hashrate. CashPilot gives no monthly estimate.",
        "Minimum payout $4 ($2 after the first payout).",
        "Cash out from $10 (PayPal) or $5 (crypto).",
    ],
)
def test_the_prose_guard_keeps(text: str):
    assert not earnings_figures(text), earnings_figures(text)


@pytest.mark.parametrize(
    "text",
    [
        "un servidor doméstico con 10 a 15 servicios gana unos $30 a $100 al mes",
        "rapporte environ 30 à 100 $ par mois",
        "приносит примерно $30–100 в месяц",
        "自宅のサーバー 1 台で月に約 $30〜$100 になり",
        "每月大约能赚 $30 到 $100",
        "홈 서버 한 대는 한 달에 약 $30~$100를 벌며",
        "Gana $30 al mes.",
        "Paga la electricidad y gana $30 al mes.",
    ],
)
def test_the_translated_guard_flags(text: str):
    assert translated_figures(text), text


@pytest.mark.parametrize(
    "text",
    [
        "| Honeygain | अपने बैलेंस की निकासी करें | पहली बार $20 तक पहुँचने के 24 महीने बाद |",
        "Pago mínimo de $20. PayPal cobra una comisión.",
        "Los pagos se envían cada mes a partir de 5 MYST.",
        "Strom kostet 20 $ im Monat.",
        "$1.35/TB gespeichert pro Monat",
        "La electricidad cuesta unos $20 al mes.",
    ],
)
def test_the_translated_guard_keeps(text: str):
    assert not translated_figures(text), translated_figures(text)


@pytest.mark.parametrize(
    "text",
    [
        "The Catalog page lists every service with its platforms, a monthly estimate and what it needs.",
        "each row with what it runs on, its monthly estimate, what it needs",
    ],
)
def test_the_estimate_guard_flags(text: str):
    assert MONTHLY_ESTIMATE.search(text), text


def test_the_estimate_guard_keeps_a_denial():
    assert not MONTHLY_ESTIMATE.search("Earnings depend on your hashrate. CashPilot gives no monthly estimate.")
