//! No page says what a service usually earns. Such a figure is true on the day somebody looks it
//! up, and then prices and demand move. The app measures what the own computers of a user earn.
//! Rates, minimum payouts, fees, costs and bonuses of a provider are terms, and they may stay.
use cashpilot_tools_docs::{files, re, read};
use regex::{Match, Regex};
use std::sync::LazyLock;

/// A pattern for text in any case.
fn any_case(pattern: &str) -> Regex {
    re(&format!("(?i){pattern}"))
}

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| any_case(&$pattern));
    };
}

// --- A row of a table with a range: "| Monthly range | $0 - $5 (estimate) |".

const NUMBER: &str = r"\d[\d,]*(?:\.\d+)?";
const CURRENCY: &str = r"(?:US\$|[$€£]|\bUSD\b|\bEUR\b)";
/// "to" or a dash in the 20 languages of the pages.
const TO: &str =
    r"(?:-|–|—|~|〜|to|bis|à|a|tot|do|до|ile|hingga|sampai|ถึง|hanggang|إلى|से|đến|到|至)";

pattern!(
    RANGE,
    format!(
        r"^\s*(?:{CURRENCY}\s?)?{NUMBER}(?:\s?{CURRENCY})?\s?{TO}\s?(?:{CURRENCY}\s?)?{NUMBER}(?:\s?{CURRENCY})?(?:\s|$|\(|,|،|arası)"
    )
);
pattern!(HAS_CURRENCY, CURRENCY);
pattern!(RANGE_LABEL, r"^\s*monthly\s+(?:range|earnings|estimate)\b");

/// They say that the amount is a cost, a fee or a price, in the 20 languages.
const COST_WORDS: &[&str] = &[
    r"\b(?:fees?|minimum|min|payouts?|withdrawals?|threshold|hardware|stake|",
    r"price[ds]?|bonus|costs?|rent|electricity|power|bill)\b|cost[oe]s?|",
    r"cuesta|precio|tarifa|comisi[oó]n|electricidad|kosten|kostet|preis|",
    r"geb[uü]hr|strom|co[uû]t(?:e|ent)?|prix|frais|[ée]lectricit[ée]|costa|",
    r"prezzo|commissione|elettricit[àa]|custos?|custa|pre[çc]o|taxa|energia|",
    r"kost\b|prijs|stroom|koszt\w*|cena|op[łl]at\w*|pr[aą]d|сто[иі]\w*|",
    r"цен\w*|комисси\w*|электричеств\w*|варт[іо]ст\w*|кошту\w*|ціна|",
    r"комісі\w*|електро\w*|maliyet\w*|fiyat\w*|[üu]cret\w*|elektrik|تكلف\w*|",
    r"سعر|رسوم|كهرباء|लागत|कीमत|शुल्क|बिजली|biaya|harga|listrik|gastos|",
    r"presyo|bayad|kuryente|費用|コスト|価格|料金|電気代|電力|비용|가격|요금|수수료|전기|ค่าใช้จ่าย|",
    r"ราคา|ค่าธรรมเนียม|ค่าไฟ|chi phí|tiền điện|giá|成本|费用|价格|电费|手续费",
];
pattern!(COST, COST_WORDS.concat());

/// The full-width signs of Chinese and Japanese text as ASCII.
fn ascii_signs(text: &str) -> String {
    let sign = |c| match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    };
    text.chars().map(sign).collect()
}

fn is_range(cell: &str) -> bool {
    let cell = ascii_signs(cell);
    RANGE
        .find(&cell)
        .is_some_and(|found| HAS_CURRENCY.is_match(found.as_str()))
}

fn range_rows(page: &str) -> Vec<&str> {
    page.lines()
        .map(str::trim)
        .filter(|line| line.starts_with('|'))
        .filter(|line| {
            let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
            let earns = cells[1..].iter().any(|cell| is_range(cell)) && !COST.is_match(cells[0]);
            earns || cells.iter().any(|cell| RANGE_LABEL.is_match(cell))
        })
        .collect()
}

// --- A usual amount, or one for a time, in a sentence.

const AMOUNT: &str = r"(?:[$€£]\s?\d[\d,]*(?:\.\d+)?(?:\s?(?:-|–|to)\s?[$€£]?\d[\d,]*(?:\.\d+)?)?|\b(?:USD|EUR|US\$)\s?\d[\d,]*(?:\.\d+)?(?:\s?(?:-|–|to)\s?\d[\d,]*(?:\.\d+)?)?|\b\d[\d,]*(?:\.\d+)?\s?(?:USD|EUR|USDT|USDC|dollars?|cents?|bucks)\b|\b(?:one|a few|a couple of)\s+(?:cents?|dollars?|bucks|euros?)\b|\b(?:single|double|triple)[- ]digit dollars?\b)";
const COUNT: &str = r"(?:a|an|one|two|three|four|five|six|seven|eight|nine|ten|\d+)";
const TIME: &str = r"(?:hrs?|hours?|h|days?|weeks?|wks?|mo|mos|months?|years?|yrs?)\b";
const USUAL: &str =
    r"\b(?:typical(?:ly)?|averag(?:e|ed|es|ing)|estimat(?:e|ed|es|ing)|ceilings?)\b";

pattern!(
    PER_TIME,
    format!(
        r"{AMOUNT}(?:\s+(?:earned|made|paid))?\s*(?:/\s*|\bper\s+|\ba\s+|\ban\s+|\b(?:in|over)\s+{COUNT}(?:\s+to\s+{COUNT})?\s+){TIME}"
    )
);
pattern!(
    USUAL_BEFORE,
    format!(r"{USUAL}(?P<gap>[^.;:()]{{0,40}}?){AMOUNT}")
);
// The point in "Clore.ai" does not end the clause.
pattern!(
    USUAL_AFTER,
    format!(r"{AMOUNT}(?P<gap>(?:[^.;:()]|\.[^\s.;:()]){{0,30}}?){USUAL}")
);
pattern!(
    IN_BRACKETS,
    format!(r"{AMOUNT}\s*\(\s*~?\s*(?:{USUAL}|est\.|estimaci[oó]n|sch[aä]tzung|تقدير|tantya)")
);
const TERMS: &str = r"\b(?:fees?|minimum|min|payouts?|withdrawals?|threshold|hardware|stake|price[ds]?|bonus|costs?|rent)\b";
pattern!(TERM, TERMS);
pattern!(STARTS_WITH_A_TERM, format!(r"^\s*{TERMS}"));
pattern!(
    COST_BEFORE,
    r"\b(?:costs?|rent|fee|bill|electricity|power)\b[^.;:]{0,30}$"
);

/// At most `length` characters before or after a place.
fn before(text: &str, end: usize, length: usize) -> &str {
    let start = text[..end].char_indices().rev().nth(length - 1);
    &text[start.map_or(0, |(at, _)| at)..end]
}

fn after(text: &str, start: usize, length: usize) -> &str {
    let rest = &text[start..];
    let end = rest.char_indices().nth(length);
    &rest[..end.map_or(rest.len(), |(at, _)| at)]
}

fn figures(text: &str) -> Vec<String> {
    let found = |m: Match| m.as_str().to_owned();
    let per_time = PER_TIME
        .find_iter(text)
        .filter(|m| !COST_BEFORE.is_match(before(text, m.start(), 60)))
        .map(found);
    let usual_before = USUAL_BEFORE.captures_iter(text).filter_map(|m| {
        let all = m.get(0)?;
        let term =
            TERM.is_match(&m["gap"]) || STARTS_WITH_A_TERM.is_match(after(text, all.end(), 20));
        (!term).then(|| all.as_str().to_owned())
    });
    let usual_after = USUAL_AFTER
        .captures_iter(text)
        .filter(|m| !TERM.is_match(&m["gap"]))
        .map(|m| m[0].to_owned());
    let in_brackets = IN_BRACKETS.find_iter(text).map(found);
    per_time
        .chain(usual_before)
        .chain(usual_after)
        .chain(in_brackets)
        .collect()
}

// --- The catalog page shows no estimate for a month.

pattern!(MONTHLY_ESTIMATE, r"\bmonthly (?:earnings )?estimates?\b");
/// The same words in the translations.
const ESTIMATES: &[&str] = &[
    r"تقدير شهري|monatliche[n]? Schätzung|estimación mensual|",
    r"buwanang tantya|estimation mensuelle|मासिक अनुमान|perkiraan bulanan|",
    r"stima mensile|月ごとの見込み額|월 예상 수익|maandelijkse schatting|",
    r"miesięcznym? szacunk\w*|estimativa mensal|оценк\w* дохода за месяц|",
    r"ค่าประมาณรายเดือน|aylık (?:bir )?tahmin|місячн\w* оцінк\w*|",
    r"ước tính hằng tháng|每月估算",
];
pattern!(ESTIMATE, ESTIMATES.concat());

/// "CashPilot gives no monthly estimate" is true.
fn promises_an_estimate(text: &str) -> bool {
    MONTHLY_ESTIMATE
        .find_iter(text)
        .any(|m| !before(text, m.start(), 3).eq_ignore_ascii_case("no "))
}

// --- An amount next to "a month" or "a day" on a translated page.

const TIMES: &[&str] = &[
    r"al mes|por mes|al día|por día|por hora|al año|im Monat|pro Monat|",
    r"monatlich|am Tag|pro Tag|pro Stunde|im Jahr|par mois|par jour|",
    r"par heure|par an\b|al mese|al giorno|all'ora|all'anno|por mês|por dia|",
    r"por ano|per maand|per dag|per uur|per jaar|miesięcznie|na miesiąc|",
    r"dziennie|na godzinę|rocznie|в месяц|в день|в час|в год|на місяць|",
    r"на день|на годину|на рік|ayda|aylık|günde|saatte|yılda|شهري|في الشهر|",
    r"يومي|في اليوم|महीने में|हर महीने|प्रति माह|प्रति दिन|प्रति घंटे|",
    r"sebulan|per bulan|sehari|per hari|per jam|kada buwan|bawat buwan|",
    r"kada araw|bawat araw|月に|月額|毎月|1日あたり|1 日あたり|한 달에|매달|매월|하루에|ต่อเดือน|",
    r"ต่อวัน|ต่อชั่วโมง|mỗi tháng|hằng tháng|mỗi ngày|mỗi giờ|每月|每天|每小时|每年|",
    r"一个月",
];
const MONEY: &str = r"(?:[$€£]\s?\d[\d,]*(?:\.\d+)?|\d[\d,]*(?:\.\d+)?\s?[$€£]|\b(?:USD|EUR)\s?\d[\d,]*(?:\.\d+)?|\d[\d,]*(?:\.\d+)?\s?(?:USD|EUR)\b)";
pattern!(TIME_NEAR_MONEY, {
    let times = TIMES.concat();
    format!(r"(?:{MONEY}[^.。;；:：]{{0,25}}?(?:{times})|(?:{times})[^.。;；:：]{{0,25}}?{MONEY})")
});
pattern!(
    PER_UNIT,
    format!(r"{MONEY}\s*(?:/\s*|\b(?:per|pro|por|par|je|за|لكل)\s+)(?:[KMGT]i?B|kWh|Mbps|Gbps)\b")
);
const EARN_WORDS: &[&str] = &[
    r"earn|gana|verdien|gagn|guadagn|ganh|zarab|зарабат|приносит|заробля|",
    r"kazan|يكسب|يربح|कमा|menghasilkan|kumikita|稼|벌|ได้รับ|kiếm|赚",
];
pattern!(EARN, EARN_WORDS.concat());

fn translated_figures(text: &str) -> Vec<String> {
    let text = PER_UNIT.replace_all(text, " ");
    let last = |words: &Regex, clause: &str| words.find_iter(clause).last().map(|m| m.end());
    TIME_NEAR_MONEY
        .find_iter(&text)
        .filter(|m| {
            let clause = before(&text, m.start(), 40);
            let clause = clause
                .rsplit(['.', '。', ';', '；', ':', '：', '!', '?', '！', '？'])
                .next();
            let clause = clause.unwrap_or_default();
            // "Paga la electricidad y gana $30 al mes" names a cost, and then an earning.
            last(&COST, clause) <= last(&EARN, clause)
        })
        .map(|m| m.as_str().to_owned())
        .collect()
}

// --- The pages.

/// The text without code and comments, with each paragraph on one line.
fn paragraphs(page: &str) -> Vec<String> {
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<!--.*?-->"));
    static QUOTE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:>\s?)+"));
    let (mut text, mut fence) = (String::new(), None);
    for line in page.lines() {
        let mark = ["```", "~~~"]
            .into_iter()
            .find(|mark| line.trim_start().starts_with(mark));
        match (fence, mark) {
            (None, Some(_)) => fence = mark,
            (Some(open), Some(mark)) if open == mark => fence = None,
            (None, None) => {
                text.push_str(line);
                text.push('\n');
            }
            _ => {}
        }
    }
    let mut found = vec![String::new()];
    for line in COMMENT.replace_all(&text, "").lines() {
        let line = QUOTE.replace(line, "");
        match (line.trim(), found.last_mut()) {
            ("", _) => found.push(String::new()),
            (line, Some(last)) if !last.is_empty() => *last = format!("{last} {line}"),
            (line, Some(last)) => last.push_str(line),
            _ => {}
        }
    }
    found.retain(|paragraph| !paragraph.is_empty());
    found
}

fn translated(path: &str) -> bool {
    path.starts_with("docs/i18n/")
}

/// Each earnings figure of a page.
fn on_page(path: &str, page: &str) -> Vec<String> {
    static MONEY_WORDS: LazyLock<Regex> =
        LazyLock::new(|| any_case(r"[$€£]|USD|EUR|dollar|cent|buck"));
    let mut found: Vec<_> = range_rows(page).into_iter().map(str::to_owned).collect();
    for paragraph in paragraphs(page) {
        if MONEY_WORDS.is_match(&paragraph) {
            found.extend(figures(&paragraph));
            if translated(path) {
                found.extend(translated_figures(&paragraph));
            }
        }
        if promises_an_estimate(&paragraph) || (translated(path) && ESTIMATE.is_match(&paragraph)) {
            found.push(paragraph);
        }
    }
    found
}

/// The page with the ratings has its own text, and a changelog says what was true once.
fn pages() -> Vec<String> {
    let mut pages = files("docs", &[".md"]);
    pages.retain(|path| {
        let name = path.rsplit('/').next().unwrap_or_default();
        name != "ratings.md" && !name.starts_with("changelog")
    });
    pages
}

#[test]
fn no_page_says_what_a_service_earns() {
    let pages = pages();
    let count = |folder: &str| pages.iter().filter(|path| path.starts_with(folder)).count();
    assert!(count("docs/guides/") > 50 && count("docs/i18n/") > 100);
    assert!(pages.contains(&"docs/faq.md".to_owned()));
    let wrong: Vec<_> = pages
        .iter()
        .flat_map(|path| {
            let found = on_page(path, &read(path));
            found.into_iter().map(move |text| format!("{path}: {text}"))
        })
        .collect();
    assert_eq!(wrong, [""; 0], "say what the earnings depend on instead");
}

#[test]
fn a_figure_is_found_in_a_page_and_not_in_its_code() {
    let page = "# A\n\n> It earns about\n> $3 a month.\n\n```sh\necho '$5 a day'\n```\n<!-- $7 a day -->\n";
    assert_eq!(on_page("docs/a.md", page), ["$3 a month"]);
    let spanish = "Gana unos\n$30 al mes.\n";
    assert_eq!(on_page("docs/a.md", spanish), [""; 0]);
    assert_eq!(on_page("docs/i18n/es/a.md", spanish), ["$30 al mes"]);
}

#[test]
fn a_row_with_a_range_is_found() {
    for row in [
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
    ] {
        assert_eq!(range_rows(row), [row]);
    }
    for row in [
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
    ] {
        assert_eq!(range_rows(row), [""; 0]);
    }
}

#[test]
fn a_usual_amount_is_found() {
    for text in [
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
    ] {
        assert!(!figures(text).is_empty(), "{text}");
    }
    for text in [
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
        // Rates that a provider publishes.
        "IdlePay pays $0.05/GB.",
        "Storj pays $1/TB egress and $1/TB audit/repair.",
    ] {
        assert_eq!(figures(text), [""; 0], "{text}");
    }
}

#[test]
fn an_amount_for_a_time_is_found_in_the_other_languages() {
    for text in [
        "un servidor doméstico con 10 a 15 servicios gana unos $30 a $100 al mes",
        "rapporte environ 30 à 100 $ par mois",
        "приносит примерно $30–100 в месяц",
        "自宅のサーバー 1 台で月に約 $30〜$100 になり",
        "每月大约能赚 $30 到 $100",
        "홈 서버 한 대는 한 달에 약 $30~$100를 벌며",
        "Gana $30 al mes.",
        "Paga la electricidad y gana $30 al mes.",
    ] {
        assert!(!translated_figures(text).is_empty(), "{text}");
    }
    for text in [
        "| Honeygain | अपने बैलेंस की निकासी करें | पहली बार $20 तक पहुँचने के 24 महीने बाद |",
        "Pago mínimo de $20. PayPal cobra una comisión.",
        "Los pagos se envían cada mes a partir de 5 MYST.",
        "Strom kostet 20 $ im Monat.",
        "$1.35/TB gespeichert pro Monat",
        "La electricidad cuesta unos $20 al mes.",
    ] {
        assert_eq!(translated_figures(text), [""; 0], "{text}");
    }
}

#[test]
fn an_estimate_for_a_month_is_found() {
    for text in [
        "The Catalog page lists every service with its platforms, a monthly estimate and what it needs.",
        "each row with what it runs on, its monthly estimate, what it needs",
    ] {
        assert!(promises_an_estimate(text), "{text}");
    }
    let true_one = "Earnings depend on your hashrate. CashPilot gives no monthly estimate.";
    assert!(!promises_an_estimate(true_one));
}
