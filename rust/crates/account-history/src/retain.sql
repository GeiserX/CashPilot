-- Expiry follows write time. Predecessors follow observation dates, even
-- when a backfill leaves several disjoint retained intervals in one series.
DELETE FROM main.earnings WHERE created_at < ?1 AND id NOT IN (
    WITH intervals AS (
        SELECT stream, effective, canonical,
               lag(canonical) OVER changes AS prior,
               lead(effective) OVER changes AS until
        FROM main.account_rules
        WINDOW changes AS (PARTITION BY stream ORDER BY effective)
    ), registered AS (
        -- Unmapped legacy gains are separate per stream. Retirement only
        -- affects current holdings, never historical accruals.
        SELECT e.id, e.platform, e.date, e.created_at, e.source, e.account_id, e.earned,
               coalesce(r.canonical, a.id) AS series,
               coalesce(r.prior, a.id) AS prior_series, r.effective AS boundary
        FROM main.earnings e JOIN main.source_accounts a USING(platform, source, account_id)
        LEFT JOIN intervals r ON r.stream = a.id AND r.effective <= e.date
                              AND (r.until IS NULL OR e.date < r.until)
    ), ranked AS (
        SELECT *, row_number() OVER (
            PARTITION BY platform, series, date
            ORDER BY CASE WHEN series = 'legacy' THEN id END DESC,
                     (source = 'server') DESC, (earned IS NOT NULL) DESC,
                     source, account_id, id DESC
        ) AS position
        FROM registered
    ), daily AS MATERIALIZED (
        SELECT id, platform, date, created_at, series, prior_series, boundary
        FROM ranked WHERE position = 1
    ), history AS (
        SELECT *, lag(id) OVER (PARTITION BY platform, series ORDER BY date) AS prev
        FROM daily
    ), anchors AS (
        -- A late split inherits the last winner before the rule took effect,
        -- even if a different observer supplied it and the old group advanced.
        SELECT coalesce(prev, CASE WHEN boundary > '0001-01-01' THEN (
            SELECT d.id FROM daily d
            WHERE d.platform = h.platform AND d.series = h.prior_series
              AND d.date < h.boundary
            ORDER BY d.date DESC LIMIT 1
        ) END) AS anchor
        FROM history h WHERE h.created_at >= ?1
    )
    SELECT anchor FROM anchors WHERE anchor IS NOT NULL
)
