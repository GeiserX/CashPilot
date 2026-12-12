-- Single-sample path in app/database.py::upsert_earnings. The supplied UTC
-- clock also determines created_at for reproducible offline replay.
-- Incoming collector codes are already uppercase. Compare stored text
-- exactly as Python does in the update guard and both retention checks.
INSERT INTO earnings
    (platform, source, date, balance, currency, fx_rate_usd, payout_address, daily_low, created_at)
VALUES
    (?1, ?2, date(?3, 'unixepoch'), ?4, ?5, ?6, ?7, ?4, datetime(?3, 'unixepoch'))
ON CONFLICT(platform, source, date) DO UPDATE SET
    balance = excluded.balance,
    currency = excluded.currency,
    payout_address = CASE
        WHEN earnings.payout_address IS excluded.payout_address
         AND earnings.currency IS excluded.currency THEN earnings.payout_address
        ELSE '' END,
    daily_low = CASE
        WHEN earnings.daily_low IS NULL OR excluded.balance < earnings.balance THEN NULL
        ELSE MIN(earnings.daily_low, excluded.balance) END,
    fx_rate_usd = CASE
        WHEN earnings.currency IS excluded.currency
        THEN COALESCE(excluded.fx_rate_usd, earnings.fx_rate_usd)
        ELSE excluded.fx_rate_usd END,
    created_at = excluded.created_at
WHERE earnings.balance != excluded.balance
   OR earnings.fx_rate_usd IS NULL
   OR (earnings.payout_address IS NOT excluded.payout_address AND earnings.payout_address IS NOT '')
   OR earnings.currency IS NOT excluded.currency
