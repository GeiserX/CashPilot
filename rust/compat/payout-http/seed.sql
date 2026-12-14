-- One account boundary, two questions and one earlier confirmed payment.
INSERT INTO config(key, value, updated_at) VALUES ('demo_email', '', '2024-02-27 12:00:00');

INSERT INTO earnings(platform, balance, currency, date, created_at) VALUES
    ('demo', 1, 'EUR', '2024-02-28', '2024-02-28 19:00:00'),
    ('demo', 2, 'EUR', '2024-02-29', '2024-02-29 19:00:00'),
    ('demo', 3, 'EUR', '2024-03-01', '2024-03-01 19:00:00'),
    ('points', 200, 'GRASS', '2024-03-01', '2024-03-01 19:00:00');

INSERT INTO payouts(id, platform, amount, currency, fx_rate_usd, confirmed, detected_at, confirmed_at) VALUES
    (1, 'demo', 8, 'EUR', 1.1, 0, '2024-02-28 09:08:07', NULL),
    (2, 'points', 7, 'OLD', 0.13, 0, '2024-02-29 14:15:16', NULL),
    (3, 'demo', 2, 'EUR', 1.2, 1, '2024-02-27 12:00:00', '2024-02-27 18:00:00');

INSERT INTO alerts(kind, subject, created_at) VALUES
    ('payout', 'demo', '2024-02-28 09:08:07'),
    ('payout', 'points', '2024-02-29 14:15:16');
