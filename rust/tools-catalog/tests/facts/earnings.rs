use super::*;

// Money per unit of storage or traffic, fees and withdrawal terms are provider
// facts. A monthly estimate can go stale even while all those facts stay true.
fn promises(text: &str) -> bool {
    const MONEY: &str = r"(?:[$€£]\s?\d[\d,]*(?:\.\d+)?(?:\s?(?:-|–|to)\s?[$€£]?\d[\d,]*(?:\.\d+)?)?|\b(?:USD|EUR|US\$)\s?\d[\d,]*(?:\.\d+)?(?:\s?(?:-|–|to)\s?\d[\d,]*(?:\.\d+)?)?|\b\d[\d,]*(?:\.\d+)?\s?(?:USD|EUR|USDT|USDC|dollars?|cents?|bucks)\b|\b(?:one|a few|a couple of)\s+(?:cents?|dollars?|bucks)\b|\b(?:single|double|triple)[- ]digit dollars?\b)";
    const COUNT: &str = r"(?:a|an|one|two|three|four|five|six|seven|eight|nine|ten|\d+)";
    const PERIOD: &str = r"(?:hrs?|hours?|h|days?|weeks?|wks?|mo|mos|months?|years?|yrs?)\b";
    const TYPICAL: &str =
        r"\b(?:typical(?:ly)?|expected|averag(?:e|ed|es|ing)|estimat(?:e|ed|es|ing)|ceilings?)\b";
    const TERM: &str = r"\b(?:fees?|minimum|min|payouts?|withdrawals?|threshold|hardware|stake|price[ds]?|bonus|costs?)\b";
    fn re(p: &str) -> Regex {
        Regex::new(&format!("(?i){p}")).unwrap()
    }
    static RATE: LazyLock<Regex> = LazyLock::new(|| {
        re(&format!(
            r"{MONEY}(?:\s+(?:earned|made|paid))?\s*(?:/\s*|\bper\s+|\ba\s+|\ban\s+|\b(?:in|over)\s+{COUNT}(?:\s+to\s+{COUNT})?\s+){PERIOD}"
        ))
    });
    static BEFORE: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"{TYPICAL}([^.;:()]{{0,40}}?){MONEY}")));
    static AFTER: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"{MONEY}\s+{TYPICAL}")));
    static UNIT: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:/|per\s+)\s*(?:[KMGT]i?B|bytes?)\b"));
    static FEE: LazyLock<Regex> = LazyLock::new(|| {
        re(&format!(
            r"^(?:\s*(?:/|per\s+){PERIOD})?\s+(?:(?:subscription|service|network|transaction)\s+)?(?:fees?|costs?|price)\b"
        ))
    });
    static PRICE: LazyLock<Regex> =
        LazyLock::new(|| re(r"\b(?:fees?|costs?|price)\s*(?:(?:is|are|of|:)\s*)?$"));
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"{TERM}\s*(?:(?:is|are|of|:)\s*)?$")));
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| re(&format!("^{TERM}")));
    static DEDUCTION: LazyLock<Regex> = LazyLock::new(|| {
        re(r"\b(?:after|before|minus|less|net of|excluding|including)\s+(?:\w+\s+)?$")
    });
    let labelled = |before: &str, label: &Regex| {
        label
            .find(before)
            .is_some_and(|m| !DEDUCTION.is_match(&before[..m.start()]))
    };
    RATE.find_iter(text)
        .any(|m| !labelled(&text[..m.start()], &PRICE) && !FEE.is_match(&text[m.end()..]))
        || BEFORE.captures_iter(text).any(|m| {
            let after = &text[m.get(0).unwrap().end()..];
            !labelled(&m[1], &PREFIX)
                && !FEE.is_match(after)
                && !SUFFIX.is_match(after.trim_start())
                && !UNIT.is_match(after.trim_start())
        })
        || AFTER
            .find_iter(text)
            .any(|m| !SUFFIX.is_match(text[m.end()..].trim_start()))
}

#[test]
fn no_promised_earnings_in_user_visible_text() {
    for svc in CATALOG.services() {
        assert!(!any_text(svc.data(), &promises), "{}", svc.slug());
    }
    for bad in [
        json!({"docker":{"setup":"Earn $5/month and pay a $2/month subscription fee."}}),
        json!({"docker":{"env":[{"description":"Typical $5"}]}}),
    ] {
        assert!(any_text(&bad, &promises));
    }
}
#[test]
fn estimates_are_flagged() {
    for sample in [
        "An RTX 3060 earns approximately $0.048/hr.",
        "RTX 3060 ~$1-3/day.",
        "Earnings vary by location ($2-50/month).",
        "ROI has dropped significantly - typical $4-8/month.",
        "RTX 4090 claims of $500-1000/mo (likely lower in practice).",
        "a ceiling (\"up to ~$490/month\") for a single card",
        "hashrate.no estimated about $2.45 a day on Pearl",
        "1 kH/s was worth about $1 a month",
        "The site's llms.txt claims $10-30 a month per device.",
        "about $0.57 in 30 days",
        "such as one cent a day across four devices",
        "made $5 in three days and cashed out",
        "about $3 earned over three to four years",
        "nodes averaged 11.14 xBZZ per month (under $1/month at observed prices)",
        "An RTX 3090 typically earns $0.20-0.40/hr when rented.",
        "Our estimate is about $0.02 for a 60 MH/s card",
        "season 2 estimates in the single to low double-digit dollar range",
        "The $1 ceiling is a cautious placeholder",
        "Expected earnings are $5.",
        "Expected earnings after fees are $5.",
        "Expected earnings before costs are $5.",
        "Expected earnings after transaction fees are $5/month.",
        "Earn $5/month after paying a subscription fee.",
        "against a typical USD 3-6 a month",
    ] {
        assert!(promises(sample), "{sample}")
    }
}
#[test]
fn terms_are_allowed() {
    for sample in [
        "The help centre gives $0.10 per GB shared on a desktop.",
        "The typical rate is $0.10/GB.",
        "An average of $1 per TB stored per month.",
        "There is a subscription fee of $2/month.",
        "A $2/month subscription fee applies.",
        "A $2/month fee applies.",
        "A typical $2/month subscription fee applies.",
        "The expected subscription fee is $2.",
        "The average cost is $2/month.",
        "A $5 average fee applies.",
        "Wipter claims to pay up to $1/GB.",
        "get paid $1.35/TB stored per month plus $1/TB egress",
        "Sia recommends pricing storage at $1 per TB per month",
        "The typical TRC-20 fee takes 30% of the $10 minimum withdrawal.",
        "Tipalti charges $2.02 per payment.",
        "Requires dedicated hardware ($500+).",
        "Requires 4,000 PRE stake (~$100-200).",
        "$3 sign-up bonus with this link",
        "Withdrawals are in crypto from $5.",
        "Up to 2.4 NODR a day per wallet.",
        "3 GiB a day of free UR data per friend",
        "Check your actual power costs before relying on a profit estimate.",
        "Clore publishes ceilings, not averages.",
    ] {
        assert!(!promises(sample), "{sample}")
    }
}
