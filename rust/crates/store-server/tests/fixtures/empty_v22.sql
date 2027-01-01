-- Empty v22 store after app.database.init_db() at 93dda27bb.
PRAGMA auto_vacuum=INCREMENTAL;
PRAGMA journal_mode=WAL;
PRAGMA user_version=22;
BEGIN TRANSACTION;
CREATE TABLE account_rules (
    stream TEXT NOT NULL,
    effective TEXT NOT NULL,
    canonical TEXT NOT NULL,
    PRIMARY KEY(stream, effective)
);
CREATE TABLE activity_dest_raw (
    worker_id   INTEGER NOT NULL,
    container   TEXT    NOT NULL,
    window_end  INTEGER NOT NULL,
    dir         TEXT    NOT NULL,
    proto       TEXT    NOT NULL,
    ip          TEXT    NOT NULL,
    port        INTEGER NOT NULL,
    class       TEXT    NOT NULL,
    asn         TEXT    NOT NULL DEFAULT '',
    cc          TEXT    NOT NULL DEFAULT '',
    seen        INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE activity_hourly (
    worker_id  INTEGER NOT NULL,
    container  TEXT    NOT NULL,
    hour       INTEGER NOT NULL,
    dim        TEXT    NOT NULL CHECK (dim IN ('port', 'asn', 'cc', 'class', 'oclass', 'dir')),
    value      TEXT    NOT NULL,
    sightings  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, hour, dim, value)
);
CREATE TABLE activity_samples (
    worker_id      INTEGER NOT NULL,
    container      TEXT    NOT NULL,
    window_end     INTEGER NOT NULL,
    status         TEXT    NOT NULL,
    reason         TEXT    NOT NULL DEFAULT '',
    members        TEXT    NOT NULL DEFAULT '[]',
    network_mode   TEXT    NOT NULL DEFAULT '',
    opens          INTEGER,
    passive_opens  INTEGER,
    attempt_fails  INTEGER,
    resets         INTEGER,
    udp_in         INTEGER,
    udp_out        INTEGER,
    est_max        INTEGER,
    syn_sent_max   INTEGER,
    udp_bound      INTEGER,
    listen_ports   TEXT    NOT NULL DEFAULT '[]',
    remotes_total  INTEGER,
    truncated      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, window_end)
);
CREATE TABLE alerts (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT    NOT NULL,
    subject    TEXT    NOT NULL,
    message    TEXT    NOT NULL DEFAULT '',
    -- What KIND of failure the message describes: 'auth' | 'transient' |
    -- 'shape', or NULL when the collector could not tell. NULL means unknown,
    -- never transient -- the UI renders unknown as a plain failure, not as
    -- "will self-heal" (CashPilot-5bdm).
    category   TEXT,
    push_pending INTEGER NOT NULL DEFAULT 0,
    refused_at TEXT,
    account_evidence TEXT,
    created_at TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE audit_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at  TEXT    NOT NULL DEFAULT (datetime('now')),
    action      TEXT    NOT NULL,
    target      TEXT    NOT NULL DEFAULT '',
    outcome     TEXT    NOT NULL,
    actor       TEXT,
    actor_uid   INTEGER,
    worker_id   INTEGER,
    detail      TEXT    NOT NULL DEFAULT ''
);
CREATE TABLE claim_log (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    slug        TEXT    NOT NULL,
    at          TEXT    NOT NULL,
    trigger     TEXT    NOT NULL,
    result      TEXT    NOT NULL,
    amount      REAL,
    currency    TEXT,
    detail      TEXT    NOT NULL DEFAULT '',
    actor       INTEGER,
    login_fp    TEXT
);
CREATE TABLE claim_state (
    slug            TEXT    PRIMARY KEY,
    auto_enabled    INTEGER NOT NULL DEFAULT 0,
    enabled_by      INTEGER,
    enabled_at      TEXT,
    paused          TEXT,
    failures        INTEGER NOT NULL DEFAULT 0,
    posts           INTEGER NOT NULL DEFAULT 0,
    posts_window    TEXT,
    next_attempt_at TEXT,
    status_due      INTEGER,
    status_amount   REAL,
    status_currency TEXT,
    status_at       TEXT,
    hold_until      TEXT,
    notify_pending  TEXT,
    login_fp        TEXT,
    status_fp       TEXT,
    updated_at      TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE collection_status (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    succeeded INTEGER NOT NULL CHECK (succeeded IN (0, 1))
);
CREATE TABLE collector_accounts (
    platform TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    setting TEXT NOT NULL
);
CREATE TABLE config (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT
);
INSERT INTO "config" VALUES('image_updates','{"mode": "auto", "hour": 4}',NULL);
CREATE TABLE custom_service_tombstones (
    slug       TEXT PRIMARY KEY,
    deleted_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE custom_services (
    slug                 TEXT PRIMARY KEY,
    definition_encrypted TEXT NOT NULL,
    created_at           TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at           TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE deployment_specs (
    slug           TEXT    NOT NULL,
    worker_id      INTEGER NOT NULL,
    spec_encrypted TEXT    NOT NULL,
    deployed_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    -- The spec this one replaced, until every copy runs the new one: a copy
    -- whose replacement failed still runs it (identity ledger, issue #740).
    prior_spec_encrypted TEXT,
    PRIMARY KEY (slug, worker_id)
);
CREATE TABLE deployments (
    slug               TEXT PRIMARY KEY,
    container_id       TEXT NOT NULL,
    env_vars_encrypted TEXT NOT NULL DEFAULT '',
    spec_encrypted     TEXT NOT NULL DEFAULT '',
    deployed_at        TEXT NOT NULL DEFAULT (datetime('now')),
    status             TEXT NOT NULL DEFAULT 'running'
);
CREATE TABLE device_identities (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    slug            TEXT    NOT NULL,
    worker_id       INTEGER NOT NULL,
    instance        TEXT    NOT NULL DEFAULT '1',
    kind            TEXT    NOT NULL DEFAULT 'env',
    name            TEXT    NOT NULL,
    value_encrypted TEXT    NOT NULL,
    source          TEXT    NOT NULL DEFAULT 'deploy',
    status          TEXT    NOT NULL DEFAULT 'active',
    first_seen      TEXT    NOT NULL DEFAULT (datetime('now')),
    last_seen       TEXT    NOT NULL DEFAULT (datetime('now')),
    retired_at      TEXT,
    holders         INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE earnings (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    platform   TEXT    NOT NULL,
    balance    REAL    NOT NULL,
    currency   TEXT    NOT NULL DEFAULT 'USD',
    date       TEXT    NOT NULL,
    -- USD per 1 unit of `currency` when this reading was taken (so USD rows store
    -- 1.0). Rates are only cached live, so without storing it here the historical
    -- value of a non-USD balance (MYST, GRASS, ...) cannot be reconstructed later at
    -- any accuracy — which is what a net-profit or tax export needs. NULL only when
    -- the rate was genuinely unavailable, never a guess.
    fx_rate_usd REAL,
    -- WHO took this reading. 'server' is this CashPilot's own collectors; a
    -- paired client pushing its history uses its own worker client_id.
    --
    -- Load-bearing, not bookkeeping. A balance is a RUNNING TOTAL and earnings
    -- are the delta between CONSECUTIVE readings. Two samplers of one provider
    -- account interleaved into a single series oscillate -- server 10, desktop
    -- 9, server 11, desktop 10 -- and because a drop clamps to zero, the total
    -- comes out SYSTEMATICALLY UNDERSTATED while looking entirely plausible.
    -- Unmapped streams therefore keep separate deltas. Owner mappings first
    -- elect one reading per UTC day, then difference those winners.
    source     TEXT    NOT NULL DEFAULT 'server',
    account_id TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    -- A running total that never falls, for a provider whose balance drops by
    -- itself when it settles (Mysterium, issue #488): everything earned since
    -- CashPilot first read each node. Earned figures difference THIS when two
    -- consecutive readings both carry it, so a settlement is not a drop. NULL
    -- for every other provider, and for rows written before it existed.
    earned     REAL,
    -- The payout address this reading was taken for, when the collector reads
    -- the balance BY that address (a pool keyed by your payout address). NULL
    -- when the collector does not know it, and '' when the address changed
    -- during the day, so the day's readings belong to no single address.
    payout_address TEXT,
    -- The lowest balance read during the day. The row keeps only the LAST
    -- reading, which would hide a payout that dropped the balance and a
    -- refill the same day. NULL when the day's earlier readings are unknown
    -- (rows written before this column existed).
    daily_low  REAL
);
CREATE TABLE enrollment_tokens (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    token_hash    TEXT    NOT NULL UNIQUE,
    name          TEXT    NOT NULL,
    upgrade_mode  TEXT    NOT NULL DEFAULT 'announce',
    created_by    INTEGER,
    created_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    expires_at    TEXT    NOT NULL,
    used_at       TEXT,
    client_id     TEXT,
    revoked_at    TEXT
);
CREATE TABLE health_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    slug       TEXT    NOT NULL,
    event      TEXT    NOT NULL,
    detail     TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    worker_id  INTEGER,
    instance   INTEGER
);
CREATE TABLE image_updates (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at  TEXT    NOT NULL DEFAULT (datetime('now')),
    worker_id   INTEGER NOT NULL,
    slug        TEXT    NOT NULL,
    result      TEXT    NOT NULL,
    old_image   TEXT    NOT NULL DEFAULT '',
    new_image   TEXT    NOT NULL DEFAULT '',
    old_digest  TEXT    NOT NULL DEFAULT '',
    new_digest  TEXT    NOT NULL DEFAULT '',
    detail      TEXT    NOT NULL DEFAULT ''
);
CREATE TABLE import_drafts (
    slug          TEXT PRIMARY KEY,
    source        TEXT NOT NULL,
    env_encrypted TEXT NOT NULL,
    imported_at   TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE node_earnings (
    platform   TEXT NOT NULL,
    node       TEXT NOT NULL,
    balance    REAL NOT NULL,
    lifetime   REAL NOT NULL,
    baseline   REAL NOT NULL,
    currency   TEXT NOT NULL,
    -- The node's own settlement history, summed in any one unit: what reached
    -- the wallet and what the provider kept as fees. Only their ratio is used,
    -- to net the settled amount (lifetime and balance are gross). NULL until a
    -- history has been read.
    settled_net  REAL,
    settled_fees REAL,
    first_seen TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (platform, node)
);
CREATE TABLE node_sources (
    platform TEXT NOT NULL,
    worker_id INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    node TEXT NOT NULL,
    PRIMARY KEY (platform, worker_id, account_id, node)
);
CREATE TABLE obligation_state (
    slug            TEXT    NOT NULL,
    rule            TEXT    NOT NULL,
    anchor_at       TEXT,
    anchor_censored INTEGER NOT NULL DEFAULT 0,
    done_for        TEXT,
    done_at         TEXT,
    snoozed_until   TEXT,
    muted           INTEGER NOT NULL DEFAULT 0,
    updated_by      INTEGER,
    updated_at      TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, rule)
);
CREATE TABLE payouts (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    platform     TEXT    NOT NULL,
    amount       REAL    NOT NULL,
    currency     TEXT    NOT NULL DEFAULT 'USD',
    -- USD per 1 unit of `currency` WHEN THE PAYOUT LANDED, mirroring the
    -- earnings table. A MYST payout valued at today's rate would silently
    -- restate history every time the token moves.
    fx_rate_usd  REAL,
    -- 0 until a human says this really was a payout. A balance also falls for
    -- provider corrections and reset sessions, and recording a guess as income
    -- corrupts lifetime-earned in a way the user cannot see.
    confirmed    INTEGER NOT NULL DEFAULT 0,
    method       TEXT    NOT NULL DEFAULT '',
    detected_at  TEXT    NOT NULL DEFAULT (datetime('now')),
    confirmed_at TEXT
);
CREATE TABLE pending_device_links (
    slug        TEXT    NOT NULL,
    device_id   TEXT    NOT NULL,
    name        TEXT    NOT NULL DEFAULT '',
    attempts    INTEGER NOT NULL DEFAULT 0,
    first_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    next_at     TEXT    NOT NULL,
    gave_up     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (slug, device_id)
);
CREATE TABLE proxied_copies (
    proxy_id       INTEGER NOT NULL,
    worker_id      INTEGER NOT NULL,
    slug           TEXT    NOT NULL,
    stopped_by_cap INTEGER NOT NULL DEFAULT 0,
    removing_since TEXT,
    rename_pending INTEGER NOT NULL DEFAULT 0,
    acknowledged   TEXT    NOT NULL DEFAULT '[]',
    runs_alone     INTEGER,
    created_at     TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (proxy_id, worker_id, slug)
);
CREATE TABLE proxies (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    definition_encrypted TEXT    NOT NULL,
    state                TEXT    NOT NULL DEFAULT '{}',
    created_at           TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE retained_wallet_phrases (
    slug               TEXT    NOT NULL,
    worker_id          INTEGER NOT NULL,
    phrases_encrypted  TEXT    NOT NULL,
    PRIMARY KEY (slug, worker_id)
);
CREATE TABLE session_revocations (
    user_id        INTEGER PRIMARY KEY,
    revoked_before REAL    NOT NULL
);
CREATE TABLE source_accounts (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    platform TEXT NOT NULL,
    source TEXT NOT NULL,
    account_id TEXT NOT NULL,
    retired INTEGER NOT NULL DEFAULT 0,
    UNIQUE(platform, source, account_id)
);
CREATE TABLE state_backups (
    slug         TEXT    NOT NULL,
    worker_id    INTEGER NOT NULL,
    state_id     TEXT,
    method       TEXT    NOT NULL DEFAULT 'manual',
    confirmed_at TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, worker_id)
);
CREATE TABLE usage_counters (
    worker_id    INTEGER NOT NULL,
    container_id TEXT    NOT NULL,
    rx_bytes     INTEGER NOT NULL,
    tx_bytes     INTEGER NOT NULL,
    seen_at      REAL    NOT NULL,
    PRIMARY KEY (worker_id, container_id)
);
CREATE TABLE usage_hourly (
    worker_id    INTEGER NOT NULL,
    container    TEXT    NOT NULL,
    hour         INTEGER NOT NULL,
    slug         TEXT    NOT NULL,
    -- Heartbeats that saw the container running. cpu_n or mem_n below it means
    -- a stats read failed that hour, so a total without it is a floor.
    beats        INTEGER NOT NULL DEFAULT 0,
    cpu_sum      REAL    NOT NULL DEFAULT 0,
    cpu_n        INTEGER NOT NULL DEFAULT 0,
    mem_sum      REAL    NOT NULL DEFAULT 0,
    mem_n        INTEGER NOT NULL DEFAULT 0,
    rx_bytes     INTEGER,
    tx_bytes     INTEGER,
    net_seconds  REAL    NOT NULL DEFAULT 0,
    -- Heartbeats where the container had no counters (host network).
    no_counters  INTEGER NOT NULL DEFAULT 0,
    -- Heartbeats whose traffic since the last reading was lost (stale baseline).
    traffic_lost INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, hour)
);
CREATE TABLE user_preferences (
    user_id             INTEGER PRIMARY KEY,
    setup_mode          TEXT    NOT NULL DEFAULT 'fresh',
    selected_categories TEXT    NOT NULL DEFAULT '[]',
    timezone            TEXT    NOT NULL DEFAULT 'UTC',
    setup_completed     INTEGER NOT NULL DEFAULT 0,
    -- An id from app/themes.json. NULL = never chosen, so the default applies.
    -- Nullable with no default so fresh and upgraded match.
    theme               TEXT,
    -- A locale from app/i18n (NAMES). NULL = never chosen, or set back to
    -- automatic, so the browser's language applies.
    language            TEXT,
    created_at          TEXT    NOT NULL DEFAULT (datetime('now')),
    updated_at          TEXT    NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY(user_id) REFERENCES users(id) ON DELETE CASCADE
);
CREATE TABLE users (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    username   TEXT    NOT NULL UNIQUE,
    password   TEXT    NOT NULL,
    role       TEXT    NOT NULL DEFAULT 'viewer',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    -- Declared here as well as in the migration below, so a FRESH install does
    -- not run an ALTER TABLE it never needed. Found by the startup log added in
    -- CashPilot-sfbh: a brand-new database reported "Migrations applied this
    -- boot: users.password_changed_at", which is exactly the noise that makes an
    -- operator stop reading migration output.
    --
    -- Safe both ways: CREATE TABLE IF NOT EXISTS is a no-op on an existing
    -- database, so it still gets the column from the migration. (Unlike adding
    -- an INDEX here, which runs on existing tables and fails on a column they do
    -- not have yet -- that mistake broke the upgrade path twice.)
    password_changed_at REAL DEFAULT 0
);
CREATE TABLE workers (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id       TEXT    NOT NULL UNIQUE,
    name            TEXT    NOT NULL DEFAULT '',
    url             TEXT    NOT NULL DEFAULT '',
    status          TEXT    NOT NULL DEFAULT 'online',
    containers      TEXT    NOT NULL DEFAULT '[]',
    apps            TEXT    NOT NULL DEFAULT '[]',
    system_info     TEXT    NOT NULL DEFAULT '{}',
    last_heartbeat  TEXT,
    api_key_enc     TEXT,
    key_confirmed   INTEGER NOT NULL DEFAULT 0,
    key_issued_at   TEXT,
    registered_at   TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_payouts_platform ON payouts(platform, confirmed);
CREATE INDEX idx_earnings_created
    ON earnings (created_at);
CREATE INDEX idx_earnings_date
    ON earnings (date);
CREATE INDEX idx_workers_status
    ON workers (status);
CREATE INDEX idx_health_events_slug
    ON health_events (slug, created_at);
CREATE INDEX idx_health_events_created
    ON health_events (created_at);
CREATE INDEX idx_alerts_created
    ON alerts (created_at);
CREATE INDEX idx_usage_hourly_hour
    ON usage_hourly (hour);
CREATE INDEX idx_activity_samples_window
    ON activity_samples (window_end);
CREATE INDEX idx_activity_dest_raw_window
    ON activity_dest_raw (window_end);
CREATE INDEX idx_activity_dest_raw_container
    ON activity_dest_raw (worker_id, container, window_end);
CREATE INDEX idx_activity_hourly_hour
    ON activity_hourly (hour);
CREATE INDEX idx_audit_events_created
    ON audit_events (created_at);
CREATE INDEX idx_enrollment_tokens_client
    ON enrollment_tokens (client_id);
CREATE INDEX idx_device_identities_slug
    ON device_identities (slug, worker_id);
CREATE INDEX idx_image_updates_target
    ON image_updates (worker_id, slug, new_image);
CREATE INDEX idx_claim_log_slug_at ON claim_log (slug, at);
CREATE UNIQUE INDEX idx_earnings_platform_source_date
                        ON earnings(platform, source, account_id, date);
CREATE TRIGGER register_earning_account AFTER INSERT ON earnings BEGIN
          INSERT INTO source_accounts(platform,source,account_id)
          VALUES(NEW.platform,NEW.source,NEW.account_id)
          ON CONFLICT(platform,source,account_id) DO NOTHING;
        END;
CREATE TRIGGER retire_collector BEFORE DELETE ON collector_accounts BEGIN
          UPDATE source_accounts SET retired=1 WHERE platform=OLD.platform AND source='server'
              AND account_id=OLD.account_id;
        END;
CREATE TRIGGER rotate_collector_insert AFTER INSERT ON config BEGIN
          DELETE FROM collector_accounts WHERE setting=NEW.key;
        END;
CREATE TRIGGER rotate_collector_UPDATE AFTER UPDATE ON config BEGIN
              DELETE FROM collector_accounts WHERE setting=OLD.key AND NEW.value IS NOT OLD.value;
            END;
CREATE TRIGGER rotate_collector_DELETE AFTER DELETE ON config BEGIN
              DELETE FROM collector_accounts WHERE setting=OLD.key ;
            END;
DELETE FROM "sqlite_sequence";
COMMIT;
