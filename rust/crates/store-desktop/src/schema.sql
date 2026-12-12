CREATE TABLE IF NOT EXISTS credentials (
    slug TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS service_details (
    slug TEXT PRIMARY KEY,
    detail TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deployments (
    slug TEXT PRIMARY KEY,
    container_id TEXT NOT NULL,
    name TEXT NOT NULL,
    image TEXT NOT NULL,
    status TEXT NOT NULL,
    runtime TEXT NOT NULL,
    cpu_percent REAL NOT NULL DEFAULT 0,
    memory_mb REAL NOT NULL DEFAULT 0,
    custom_image TEXT NOT NULL DEFAULT '',
    instances INTEGER NOT NULL DEFAULT 1,
    wallet_address TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    generation TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS earnings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    platform TEXT NOT NULL,
    balance REAL NOT NULL,
    currency TEXT NOT NULL,
    error TEXT NOT NULL DEFAULT '',
    error_kind TEXT NOT NULL DEFAULT '',
    pool_address_hash TEXT NOT NULL DEFAULT '',
    fx_rate_usd REAL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_earnings_platform_created ON earnings(platform, created_at);

CREATE TABLE IF NOT EXISTS earnings_currency_cutoffs (
    platform TEXT PRIMARY KEY,
    after_id INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS runtime_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    slug TEXT NOT NULL,
    event TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_runtime_events_slug_created ON runtime_events(slug, created_at);

CREATE TABLE IF NOT EXISTS fleet_devices (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    endpoint TEXT NOT NULL DEFAULT '',
    os TEXT NOT NULL DEFAULT '',
    arch TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'offline',
    services TEXT NOT NULL DEFAULT '[]',
    last_seen TEXT NOT NULL DEFAULT '',
    api_key_hash TEXT NOT NULL DEFAULT '',
    key_confirmed INTEGER NOT NULL DEFAULT 0,
    egress_ip TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS payouts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    platform TEXT NOT NULL,
    amount REAL NOT NULL,
    currency TEXT NOT NULL,
    fx_rate_usd REAL,
    method TEXT NOT NULL DEFAULT '',
    paid_on TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_payouts_platform ON payouts(platform);

CREATE TABLE IF NOT EXISTS state_backups (
    slug TEXT PRIMARY KEY,
    state_id TEXT NOT NULL DEFAULT '',
    method TEXT NOT NULL DEFAULT 'manual',
    confirmed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS exported_backups (
    sha256 TEXT PRIMARY KEY,
    slug TEXT NOT NULL,
    exported_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS restore_holds (
    slug TEXT PRIMARY KEY,
    volumes TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS custom_services (
    slug TEXT PRIMARY KEY,
    value TEXT NOT NULL DEFAULT '',
    deleted INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS proxies (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    value TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS proxied_copies (
    proxy_id INTEGER NOT NULL,
    slug TEXT NOT NULL,
    stopped_by_cap INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    acknowledged TEXT NOT NULL DEFAULT '',
    stopped_by_owner INTEGER NOT NULL DEFAULT 0,
    tripped INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (proxy_id, slug)
);

CREATE TABLE IF NOT EXISTS routes (
    slug TEXT PRIMARY KEY,
    proxy_id INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS pending_device_links (
    slug TEXT NOT NULL,
    device_id TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    first_at INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    gave_up INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (slug, device_id)
);

CREATE TABLE IF NOT EXISTS obligation_state (
    slug TEXT NOT NULL,
    rule TEXT NOT NULL,
    anchor_at TEXT,
    anchor_censored INTEGER NOT NULL DEFAULT 0,
    done_for TEXT,
    done_at TEXT,
    snoozed_until TEXT,
    muted INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, rule)
);

CREATE TABLE IF NOT EXISTS removed_services (
    slug TEXT PRIMARY KEY,
    removed_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS image_updates (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    slug TEXT NOT NULL,
    result TEXT NOT NULL,
    old_image TEXT NOT NULL DEFAULT '',
    new_image TEXT NOT NULL DEFAULT '',
    old_digest TEXT NOT NULL DEFAULT '',
    new_digest TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT '',
    cleared INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_image_updates_slug ON image_updates(slug, new_image, result);

CREATE TABLE IF NOT EXISTS securevm_sweeps (
    install_id TEXT PRIMARY KEY,
    swept_at INTEGER NOT NULL,
    removed TEXT NOT NULL DEFAULT '[]',
    others TEXT NOT NULL DEFAULT '[]',
    skipped TEXT NOT NULL DEFAULT '[]',
    done INTEGER NOT NULL DEFAULT 0,
    owed TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE IF NOT EXISTS securevm_placements (
    slug TEXT PRIMARY KEY,
    state TEXT NOT NULL CHECK (state IN ('deploying', 'placed', 'removing')),
    install_id TEXT NOT NULL,
    sent_at INTEGER,
    container_id TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS usage_hourly (
    container TEXT NOT NULL,
    hour INTEGER NOT NULL,
    slug TEXT NOT NULL,
    beats INTEGER NOT NULL DEFAULT 0,
    cpu_sum REAL NOT NULL DEFAULT 0,
    cpu_n INTEGER NOT NULL DEFAULT 0,
    mem_sum REAL NOT NULL DEFAULT 0,
    mem_n INTEGER NOT NULL DEFAULT 0,
    rx_bytes INTEGER,
    tx_bytes INTEGER,
    net_seconds REAL NOT NULL DEFAULT 0,
    no_counters INTEGER NOT NULL DEFAULT 0,
    traffic_lost INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (container, hour)
);

CREATE INDEX IF NOT EXISTS idx_usage_hourly_hour ON usage_hourly(hour);

CREATE TABLE IF NOT EXISTS usage_counters (
    container_id TEXT PRIMARY KEY,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    seen_at REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS activity_samples (
    container TEXT NOT NULL,
    window_end INTEGER NOT NULL,
    status TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    members TEXT NOT NULL DEFAULT '[]',
    network_mode TEXT NOT NULL DEFAULT '',
    opens INTEGER,
    passive_opens INTEGER,
    attempt_fails INTEGER,
    resets INTEGER,
    udp_in INTEGER,
    udp_out INTEGER,
    est_max INTEGER,
    syn_sent_max INTEGER,
    udp_bound INTEGER,
    listen_ports TEXT NOT NULL DEFAULT '[]',
    remotes_total INTEGER,
    truncated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (container, window_end)
);

CREATE INDEX IF NOT EXISTS idx_activity_samples_window ON activity_samples(window_end);

CREATE TABLE IF NOT EXISTS activity_dest_raw (
    container TEXT NOT NULL,
    window_end INTEGER NOT NULL,
    dir TEXT NOT NULL,
    proto TEXT NOT NULL,
    ip TEXT NOT NULL,
    port INTEGER NOT NULL,
    class TEXT NOT NULL,
    asn TEXT NOT NULL DEFAULT '',
    cc TEXT NOT NULL DEFAULT '',
    seen INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_activity_dest_raw_window ON activity_dest_raw(window_end);

CREATE INDEX IF NOT EXISTS idx_activity_dest_raw_container ON activity_dest_raw(container, window_end);

CREATE TABLE IF NOT EXISTS activity_hourly (
    container TEXT NOT NULL,
    hour INTEGER NOT NULL,
    dim TEXT NOT NULL CHECK (dim IN ('port', 'asn', 'cc', 'class', 'oclass', 'dir')),
    value TEXT NOT NULL,
    sightings INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (container, hour, dim, value)
);

CREATE INDEX IF NOT EXISTS idx_activity_hourly_hour ON activity_hourly(hour);

CREATE TABLE IF NOT EXISTS activity_alerts (
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    message TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_activity_alerts_subject ON activity_alerts(kind, subject, created_at);
