"""Run the pinned pure functions in an isolated interpreter, using synthetic rates."""

import json
import runpy
import sys
from datetime import date, timedelta
from types import ModuleType, SimpleNamespace

FIAT = {"USD": 1.0, "EUR": 0.8}
TOKENS = {"STORJ": 0.25}


def to_usd(amount, currency):
    if currency in FIAT:
        return amount / FIAT[currency]
    if currency in TOKENS:
        return amount * TOKENS[currency]
    return None


# Never load app startup, translation files, an exchange client or storage.
app = ModuleType("app")
app.exchange_rates = SimpleNamespace(
    is_fiat=lambda unit: (unit or "USD").strip().upper() in FIAT,
    to_usd=to_usd,
)
app.catalog = SimpleNamespace()
sys.modules["app"] = app
sys.modules["app.i18n"] = SimpleNamespace(t=lambda key, **values: [key, values], current=lambda: "en")
rules = SimpleNamespace(**runpy.run_path(sys.argv[1]))


def compare(case):
    service = {"cashout": case["cashout"]}
    currency = case["currency"]
    balance = case["balance"]
    after_first = case.get("after_first", False)
    history = [
        {
            "date": None if day is None else (date(2026, 1, 1) + timedelta(days=day)).isoformat(),
            "balance": value,
            "earned": earned,
        }
        for day, value, earned in case["history"]
    ]
    result = rules.project(balance, service, history, currency, after_first=after_first)
    drop = rules.detect(case["previous"], balance, service, currency, case.get("reported"))
    payouts = [
        {"amount": 0.00012345, "confirmed": True},
        {"amount": 10.0, "confirmed": False},
    ]
    return {
        "eligibility": rules.cashout_eligibility(balance, service, currency, after_first=after_first),
        "rate": rules.daily_rate(history),
        "state": result["state"],
        "days": None if result.get("days") is None else float(result["days"]),
        "remaining": result.get("remaining"),
        "rate_per_day": result.get("rate_per_day"),
        "summary": result["summary"],
        "change": rules.balance_change(case["previous"], balance),
        "drop": None if drop is None else [drop["amount"], drop["confirmed"], drop["reason"][1]],
        "amount": rules.format_amount(balance, currency),
        "lifetime": rules.lifetime_earned(balance, payouts),
    }


print(json.dumps([compare(case) for case in json.load(sys.stdin)], allow_nan=False))
