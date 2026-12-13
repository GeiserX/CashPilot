-- A supplied daily_low marks a single observation. Worker history has
-- neither low nor address. Neither path computes or replaces earned.
INSERT INTO main.earnings
    (platform, source, account_id, date, balance, currency, fx_rate_usd,
     created_at, payout_address, daily_low)
VALUES
    (?1, ?2, ?3, date(?4, 'unixepoch'), ?5, ?6, ?7,
     datetime(?8, 'unixepoch'), ?9, ?10)
ON CONFLICT(platform, source, account_id, date) DO UPDATE SET
    balance = excluded.balance,
    currency = excluded.currency,
    fx_rate_usd = CASE
        WHEN earnings.currency IS excluded.currency
        THEN COALESCE(excluded.fx_rate_usd, earnings.fx_rate_usd)
        ELSE excluded.fx_rate_usd END,
    payout_address = CASE
        WHEN excluded.daily_low IS NULL AND earnings.payout_address IS NULL THEN NULL
        WHEN earnings.payout_address IS excluded.payout_address
         AND earnings.currency IS excluded.currency THEN earnings.payout_address
        ELSE '' END,
    daily_low = CASE
        WHEN excluded.daily_low IS NULL OR earnings.daily_low IS NULL
          OR excluded.balance < earnings.balance THEN NULL
        ELSE MIN(earnings.daily_low, excluded.balance) END,
    created_at = excluded.created_at
WHERE earnings.balance != excluded.balance
   OR earnings.fx_rate_usd IS NULL
   OR earnings.currency IS NOT excluded.currency
   OR (excluded.daily_low IS NOT NULL
       AND earnings.payout_address IS NOT excluded.payout_address
       AND earnings.payout_address IS NOT '')
