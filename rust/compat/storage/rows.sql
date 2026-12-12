-- All column values are invented. Opaque text is never decrypted.
INSERT INTO workers (id, client_id, name, registered_at)
VALUES (42, 'fixture-42', 'shared', '2025-01-01'), (43, 'fixture-43', 'shared', '2025-01-01');
INSERT INTO users (id, username, password, created_at, password_changed_at)
VALUES (12, 'fixture', 'inert-placeholder', '2025-01-01', 1735700000.125);
INSERT INTO user_preferences (user_id, theme, language, created_at, updated_at)
VALUES (12, 'dark', 'es', '2025-01-01', '2025-01-02');
INSERT INTO earnings (id, platform, source, date, balance, currency, fx_rate_usd, earned, payout_address, daily_low, created_at)
VALUES (51, 'demo', 'server', '2025-01-02', 0.123456789, 'XYZ', 0.00000001, 19.75, 'example', 0.1, '2025-01-02'),
       (52, 'demo', '42', '2025-01-02', 0.0, 'XYZ', NULL, NULL, '', NULL, '2025-01-02');
INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees, first_seen, updated_at)
VALUES ('demo', '001', 3.125, 4.25, 1.125, 'XYZ', 1.0, 0.125, '2025-01-01', '2025-01-02');
INSERT INTO payouts (id, platform, amount, currency, fx_rate_usd, confirmed, method, detected_at, confirmed_at)
VALUES (75, 'demo', 7.005, 'EUR', 1.125, 1, 'manual', '2025-01-02', '2025-01-03'),
       (76, 'demo', 0.00000001, 'XYZ', NULL, 0, '', '2025-01-04', NULL);
INSERT INTO device_identities (id, slug, worker_id, instance, name, value_encrypted, status, holders, first_seen, last_seen, retired_at)
VALUES (80, 'demo', 42, '1', 'ID', 'opaque-a', 'active', 1, '2025-01-01', '2025-01-02', NULL),
       (81, 'demo', 43, '1', 'ID', 'opaque-b', 'retired', 1, '2025-01-01', '2025-01-02', '2025-01-02'),
       (82, 'demo', 42, 'u2', 'ID', 'opaque-c', 'pending', 2, '2025-01-01', '2025-01-02', NULL);
INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, prior_spec_encrypted, deployed_at)
VALUES ('demo', 42, 'opaque-v2', 'opaque-v1', '2025-01-01');
INSERT INTO usage_counters VALUES (42, 'demo-1', 9007199254740993, 0, 1735700000.5);
