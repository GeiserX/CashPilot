INSERT INTO health_events (slug, event, created_at, worker_id, instance) VALUES
    ('older', 'crash', '2026-10-22 10:20:29', NULL, NULL),
    ('edge', 'restart', '2026-10-22 10:20:30', NULL, NULL),
    ('alpha', 'restart', '2026-10-28 10:20:30', 1, 1),
    ('alpha', 'crash', '2026-10-29 01:00:00', 2, 2),
    ('alpha', 'stop', '2026-10-29 02:00:00', NULL, NULL),
    ('alpha', 'check_ok', '2026-10-29 03:00:00', 1, 1),
    ('alpha', 'check_down', '2026-10-29 04:00:00', 2, 2),
    ('alpha', 'check_ok', '2026-10-29 05:00:00', 2, 2),
    ('beta', 'start', '2026-10-29 06:00:00', NULL, NULL),
    ('future', 'check_down', '2026-10-30 00:00:00', NULL, NULL);

-- Deliberately out of order. Source z wins the final tie on "daily".
WITH readings(platform, source, date, balance, currency) AS (VALUES
    ('stale', 'server', '2026-09-01', 5, 'USD'),
    ('stale', 'server', '2026-10-28', 5, 'USD'),
    ('daily', 'z', '2026-10-29', 101, 'eur'),
    ('daily', 'server', '2026-10-21', 10, 'usd'),
    ('daily', 'server', '2026-10-22', 11, 'USD'),
    ('daily', 'server', '2026-10-23', 12, 'USD'),
    ('daily', 'server', '2026-10-29', 0.25, 'USD'),
    ('daily', 'z', '2026-10-22', 101, 'EUR'),
    ('never', 'server', '2026-10-21', 0, ''),
    ('never', 'server', '2026-10-29', 0, ''),
    ('switch', '', '2026-10-10', 1, 'USD'),
    ('switch', 'server', '2026-10-29', 100, 'pts'),
    ('slow', 'server', '2026-10-09', 0, 'USD'),
    ('slow', 'server', '2026-10-29', 0, 'USD'),
    ('moving', 'server', '2026-10-10', 5, 'USD'),
    ('moving', 'server', '2026-10-29', 5, 'USD'),
    ('moving', 'worker', '2026-10-10', 7, 'USD'),
    ('moving', 'worker', '2026-10-29', 8, 'USD')
)
INSERT INTO earnings (platform, source, date, balance, currency, created_at)
SELECT platform, source, date, balance, currency, date || ' 00:00:00' FROM readings;
