CREATE TABLE IF NOT EXISTS earnings (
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
    -- Deltas are therefore taken per (platform, source) and only then summed.
    source     TEXT    NOT NULL DEFAULT 'server',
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
-- Each node's own figures, for a provider read node by node (issue #488).
-- Kept per node so a node that one collection could not read still counts
-- with what it last said, instead of its whole lifetime vanishing for an hour
-- and coming back as a day's earnings. `baseline` is the lifetime when
-- CashPilot first read the node: what it earned before then is lifetime, not
-- earnings of the day it was first seen.
CREATE TABLE IF NOT EXISTS node_earnings (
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
-- NOTE: the (platform, source, date) unique index is created in the MIGRATION,
-- not here. On an upgraded volume `CREATE TABLE IF NOT EXISTS earnings` is a
-- no-op, so an index declared here would reference `source` before the ALTER
-- adds it and every upgrade would fail on "no such column: source". The
-- existing fx-migration test models exactly that volume and caught it.

-- updated_at exists so a credential's AGE is knowable. Several collectors use
-- values copied out of a browser and some expire in hours; without a timestamp
-- the UI cannot say "this will stop working tonight" before it does, and a dead
-- collector looks identical to a provider outage.
-- updated_at is nullable with no default, deliberately, and this must MATCH
-- what an upgraded volume gets. SQLite's ALTER TABLE ADD COLUMN cannot add a
-- NOT NULL column without a default, and adding a default would back-fill --
-- which is exactly the thing the migration refuses to do, because stamping
-- every existing credential with the moment of the upgrade once made a
-- Bytelixir cookie that had expired days earlier report as fresh.
--
-- So a fresh install had NOT NULL DEFAULT (datetime('now')) and an upgraded one
-- had a plain nullable column, permanently. Nothing broke today because both
-- writers set the value explicitly — but the next writer to rely on the default
-- would store NULL on upgraded volumes only, and the credential-age report
-- filters WHERE updated_at IS NOT NULL, so those keys would quietly vanish from
-- it. A bug that only appears on volumes older than a given release is the
-- hardest kind to reproduce from a report (CashPilot-f62).
--
-- NULL is also the honest value: it means "nobody recorded when this was set",
-- which is what both consumers already assume.
CREATE TABLE IF NOT EXISTS config (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT
);

-- Internal outcome, independent of owner-writable settings.
CREATE TABLE IF NOT EXISTS collection_status (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    succeeded INTEGER NOT NULL CHECK (succeeded IN (0, 1))
);

-- spec_encrypted holds the FULL resolved container spec as it was actually
-- deployed (image, env, volumes, ports, command, resources), Fernet-encrypted
-- because env carries credentials. Without it a redeploy has to rebuild the
-- spec from the catalog and silently produces a different container whenever
-- the running one diverged - which is how node identities get orphaned.
-- env_vars_encrypted predates this and was never written; spec_encrypted
-- supersedes it.
CREATE TABLE IF NOT EXISTS deployments (
    slug               TEXT PRIMARY KEY,
    container_id       TEXT NOT NULL,
    env_vars_encrypted TEXT NOT NULL DEFAULT '',
    spec_encrypted     TEXT NOT NULL DEFAULT '',
    deployed_at        TEXT NOT NULL DEFAULT (datetime('now')),
    status             TEXT NOT NULL DEFAULT 'running'
);

-- The spec each WORKER was deployed with. deployments.spec_encrypted is one
-- row per service for the whole fleet, and a service's env is not the same on
-- every machine: two Storj nodes advertise different addresses and allocate
-- different space, two Honeygain devices carry different names. A redeploy
-- that read the fleet-wide row rebuilt one machine's node with another
-- machine's address, and the satellites then dialled the wrong node.
CREATE TABLE IF NOT EXISTS deployment_specs (
    slug           TEXT    NOT NULL,
    worker_id      INTEGER NOT NULL,
    spec_encrypted TEXT    NOT NULL,
    deployed_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    -- The spec this one replaced, until every copy runs the new one: a copy
    -- whose replacement failed still runs it (identity ledger, issue #740).
    prior_spec_encrypted TEXT,
    PRIMARY KEY (slug, worker_id)
);

-- A Desktop removal can keep the wallet while forgetting its deployment.
-- Hold any unconfirmed legacy phrases outside the active deploy records.
CREATE TABLE IF NOT EXISTS retained_wallet_phrases (
    slug               TEXT    NOT NULL,
    worker_id          INTEGER NOT NULL,
    phrases_encrypted  TEXT    NOT NULL,
    PRIMARY KEY (slug, worker_id)
);

-- Services the user added from an image reference (app/custom_services.py).
-- The whole definition is one Fernet-encrypted JSON blob, like a deployment
-- spec: its env holds credentials, and encrypting all of it means no value
-- depends on the user ticking "secret" to be safe at rest.
CREATE TABLE IF NOT EXISTS custom_services (
    slug                 TEXT PRIMARY KEY,
    definition_encrypted TEXT NOT NULL,
    created_at           TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at           TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Slugs of deleted custom services. A slug names the container and the data
-- volume, and a box may still hold that volume, so a new service must never
-- get a slug a deleted one had and mount its data.
CREATE TABLE IF NOT EXISTS custom_service_tombstones (
    slug       TEXT PRIMARY KEY,
    deleted_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Settings brought over from another tool (app/importers), one row per
-- service, kept so the owner can deploy them to more workers later. The env is
-- one Fernet-encrypted JSON blob: it holds the credentials. The pasted files
-- themselves are never stored.
CREATE TABLE IF NOT EXISTS import_drafts (
    slug          TEXT PRIMARY KEY,
    source        TEXT NOT NULL,
    env_encrypted TEXT NOT NULL,
    imported_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS users (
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

CREATE TABLE IF NOT EXISTS workers (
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

CREATE TABLE IF NOT EXISTS user_preferences (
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

-- Confirmed payouts and balance drops awaiting confirmation.
CREATE TABLE IF NOT EXISTS payouts (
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

CREATE INDEX IF NOT EXISTS idx_payouts_platform ON payouts(platform, confirmed);

-- Alerts worth a human's attention (collector failures today; container crashes and
-- earnings flatlines later). Persisted rather than kept in memory so they survive a
-- restart: passive income is unattended, and an alert that only exists in a running
-- process is an alert nobody ever sees.
CREATE TABLE IF NOT EXISTS alerts (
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

-- worker_id and instance: the worker a start/stop/restart/remove was sent to,
-- and the copy it named (NULL: every copy, as a deploy or a removal does).
-- NULL worker for check events and for rows written before the columns existed.
CREATE TABLE IF NOT EXISTS health_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    slug       TEXT    NOT NULL,
    event      TEXT    NOT NULL,
    detail     TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    worker_id  INTEGER,
    instance   INTEGER
);

-- Durable per-user session-revocation epochs. A signed session cookie whose iat
-- predates a user's revoked_before is rejected. DELIBERATELY has no FOREIGN KEY to
-- users: when a user is deleted the revocation MUST outlive the row, so the deleted
-- account's still-valid 30-day cookies keep being rejected across UI restarts
-- (otherwise the in-memory epoch resets on restart and a deleted/demoted user's old
-- cookie regains their old role). Warmed into auth's in-memory epoch cache at startup.
CREATE TABLE IF NOT EXISTS session_revocations (
    user_id        INTEGER PRIMARY KEY,
    revoked_before REAL    NOT NULL
);

-- The (platform, SOURCE, date) unique index is created in the MIGRATION, not
-- here, and this must stay that way. _SCHEMA is replayed on EVERY startup, and
-- on an upgraded volume `CREATE TABLE IF NOT EXISTS earnings` is a no-op -- so
-- an index declared here names `source` before the ALTER has added it and
-- init_db dies with "no such column: source", taking the whole app down on
-- upgrade. I made that mistake twice; the fx-migration test catches it both
-- times.
--
-- Source is part of the key because two machines may legitimately report the
-- same platform on the same day -- the normal case once a client pushes its
-- history -- while one machine reporting a platform twice for one day is still
-- a duplicate to be upserted away.

CREATE INDEX IF NOT EXISTS idx_earnings_created
    ON earnings (created_at);

CREATE INDEX IF NOT EXISTS idx_earnings_date
    ON earnings (date);

CREATE INDEX IF NOT EXISTS idx_workers_status
    ON workers (status);

CREATE INDEX IF NOT EXISTS idx_health_events_slug
    ON health_events (slug, created_at);

CREATE INDEX IF NOT EXISTS idx_health_events_created
    ON health_events (created_at);

CREATE INDEX IF NOT EXISTS idx_alerts_created
    ON alerts (created_at);

-- The per-day table the first usage panel kept (#497). The panel is now
-- hourly lines per container (usage_hourly), and the daily rows cannot be split
-- back into hours or containers, so they are dropped rather than kept unread.
DROP TABLE IF EXISTS usage_daily;

-- What each container used on each worker, per UTC hour (app/usage.py). Sums
-- plus sample counts, so an average is sum/n. Traffic is bytes over the
-- net_seconds the counted deltas cover, so the line is a rate and a half-hour
-- of readings is not drawn as half the traffic. NULL traffic means no reading
-- carried a usable delta, never zero traffic; an hour with no row at all is a
-- gap in the line.
CREATE TABLE IF NOT EXISTS usage_hourly (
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

CREATE INDEX IF NOT EXISTS idx_usage_hourly_hour
    ON usage_hourly (hour);

-- The last cumulative network counters seen per container, so the next
-- heartbeat can be differenced. Persisted so a UI restart does not lose a
-- minute of every service's traffic; app/usage.py refuses baselines older
-- than an hour.
-- The user's word that a service's irreplaceable state is backed up, per box
-- (the payouts page). `state_id` is the worker's fingerprint of where that
-- state lived when it was confirmed (orchestrator.state_id); NULL when the
-- worker did not report one. `method` is 'manual' (the button) or 'export'
-- (a backup downloaded from CashPilot).
CREATE TABLE IF NOT EXISTS state_backups (
    slug         TEXT    NOT NULL,
    worker_id    INTEGER NOT NULL,
    state_id     TEXT,
    method       TEXT    NOT NULL DEFAULT 'manual',
    confirmed_at TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, worker_id)
);

-- Proxies an owner can run copies of services through (app/proxies.py,
-- docs/proxies.md). What the owner set, credentials included, is one Fernet
-- blob like a custom service; `state` holds only what CashPilot measured
-- (traffic used against the cap, the last exit IP seen), never a secret.
CREATE TABLE IF NOT EXISTS proxies (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    definition_encrypted TEXT    NOT NULL,
    state                TEXT    NOT NULL DEFAULT '{}',
    created_at           TEXT    NOT NULL DEFAULT (datetime('now'))
);

-- Which service runs through which proxy on which worker. stopped_by_cap is
-- 1 when the traffic cap stopped it, so a reset starts only those and never
-- one the owner stopped by hand. removing_since is set when the owner asked to
-- remove it and the worker has not confirmed yet (it timed out or was
-- unreachable); the row goes once the worker confirms. rename_pending is 1
-- while the copy still has the device name its original had before a
-- confirmed rename: the redeploy that renames it failed or was skipped, so the
-- service page offers it again. acknowledged is a JSON list of what its owner
-- acknowledged lowers its isolation (app/proxies.ACK_KEYS), sent again on every
-- rebuild of the copy; '[]' for none.
CREATE TABLE IF NOT EXISTS proxied_copies (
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

-- A device_link registration the provider asked to retry later (a new
-- ProxyRack UUID is unknown for about five minutes). The scheduler retries it
-- with backoff until it is on the account, the device is gone, or a day has
-- passed (gave_up = 1, and the user is told to add it by hand).
CREATE TABLE IF NOT EXISTS pending_device_links (
    slug        TEXT    NOT NULL,
    device_id   TEXT    NOT NULL,
    name        TEXT    NOT NULL DEFAULT '',
    attempts    INTEGER NOT NULL DEFAULT 0,
    first_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    next_at     TEXT    NOT NULL,
    gave_up     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (slug, device_id)
);

CREATE TABLE IF NOT EXISTS usage_counters (
    worker_id    INTEGER NOT NULL,
    container_id TEXT    NOT NULL,
    rx_bytes     INTEGER NOT NULL,
    tx_bytes     INTEGER NOT NULL,
    seen_at      REAL    NOT NULL,
    PRIMARY KEY (worker_id, container_id)
);
-- Activity (app/activity.py, docs/activity.md): what each earner did on the
-- network, per 5-minute window. Opt-in per worker. Counts and socket peaks
-- only; no remote address is stored here. NULL counters mean the window had
-- no previous reading to difference against, never zero.
CREATE TABLE IF NOT EXISTS activity_samples (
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

CREATE INDEX IF NOT EXISTS idx_activity_samples_window
    ON activity_samples (window_end);

-- The sampled destinations themselves, with the remote address. Other
-- people's traffic: kept 24 hours, purged on every ingest and hourly.
CREATE TABLE IF NOT EXISTS activity_dest_raw (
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

CREATE INDEX IF NOT EXISTS idx_activity_dest_raw_window
    ON activity_dest_raw (window_end);
CREATE INDEX IF NOT EXISTS idx_activity_dest_raw_container
    ON activity_dest_raw (worker_id, container, window_end);

-- Destinations folded per hour and dimension (port, network, country, class,
-- direction), so history outlives the raw rows without keeping an address.
-- Bounded: one row per distinct value of one dimension.
CREATE TABLE IF NOT EXISTS activity_hourly (
    worker_id  INTEGER NOT NULL,
    container  TEXT    NOT NULL,
    hour       INTEGER NOT NULL,
    dim        TEXT    NOT NULL CHECK (dim IN ('port', 'asn', 'cc', 'class', 'oclass', 'dir')),
    value      TEXT    NOT NULL,
    sightings  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, hour, dim, value)
);

CREATE INDEX IF NOT EXISTS idx_activity_hourly_hour
    ON activity_hourly (hour);

-- Owner actions that guard something irreplaceable, and refusals of them
-- (app/step_up.py): a password step-up and its outcome, a worker refusing a
-- deploy onto another service's critical volume, the fleet key being revealed,
-- a critical volume deleted on purpose. Append-only: nothing updates a row.
-- `actor` is the username (or "api" for the admin key), `actor_uid` its id (0
-- for an API key, NULL when no user was involved). `detail` is a short reason,
-- never a secret or an env value.
CREATE TABLE IF NOT EXISTS audit_events (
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

CREATE INDEX IF NOT EXISTS idx_audit_events_created
    ON audit_events (created_at);

-- One-time tokens a new server enrols with (app/enrollment.py), so its setup
-- command never carries the shared fleet key. Only the SHA-256 of a token is
-- kept. A token is claimed once, by one client id, inside its hour; the claim
-- creates that worker's row and key in the same transaction. `upgrade_mode` is
-- what the owner chose in the wizard and is written for the worker on claim.
-- `created_by` is users.id. Rows are kept after use: the wizard and the audit
-- read which worker a token enrolled.
CREATE TABLE IF NOT EXISTS enrollment_tokens (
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

CREATE INDEX IF NOT EXISTS idx_enrollment_tokens_client
    ON enrollment_tokens (client_id);

-- Money waiting (app/obligations.py): what the household did with each
-- reminder, and the clock starts CashPilot saw. One row per (service, rule),
-- per install: the provider account is shared, so whoever handles it closes it
-- for everyone. `rule` is an obligations[].id, 'cash-out', 'credential:<field>'
-- or '*' (every rule of the service). anchor_at outlives the 400-day earnings
-- purge, which a 730-day clock needs. updated_by is users.id, NULL for the job.
CREATE TABLE IF NOT EXISTS obligation_state (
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

-- The identity ledger (issue #740): the device names and ids CashPilot deployed
-- a service with, per box and per copy, kept after the service is removed so
-- the owner can see them and reuse one. A row is `active` while that copy runs
-- with it and `retired` once it is removed or redeployed with another value;
-- nothing deletes a row except the owner. Only values the catalog marks
-- `per_device` or `identifier` (never a secret) ever land here, and only from
-- the spec CashPilot itself sent: never from a container's logs or files.
-- `value_encrypted` is Fernet like every credential, which guards a leaked
-- database file but not a compromised UI (the key sits in the same /data); the
-- real control is that no secret is kept here and only the owner reads it.
-- `instance` is the copy: '1' the service, '2'.. its extra copies, 'p<id>' the
-- copy through proxy <id>. `kind` is 'env' (`name` is the env key); a later
-- kind keeps the hashes of exported state backups here too (#741), so one
-- ledger answers "which identities did this box ever have". Kind 'manual' is an
-- id the owner typed in (source and status 'manual'): never active, so nothing
-- that reads which box runs which id ever sees it.
-- `holders` counts the deploys in flight that share an unconfirmed hold
-- ('u<n>'): two deploys of the same ids to one copy write one hold, and the
-- hold ends with the last answer, not the first (issue #759). 1 elsewhere.
CREATE TABLE IF NOT EXISTS device_identities (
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

CREATE INDEX IF NOT EXISTS idx_device_identities_slug
    ON device_identities (slug, worker_id);

-- What the automatic image updates did (app/image_updates.py): one row per
-- update, rollback, failure, available build or skip, newest kept. Image ids
-- decide (a rolled_back new_image is never tried again on that box); the
-- registry digests are what the page shows.
CREATE TABLE IF NOT EXISTS image_updates (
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

CREATE INDEX IF NOT EXISTS idx_image_updates_target
    ON image_updates (worker_id, slug, new_image);

-- Daily rewards (app/claims.py, docs/daily-rewards.md): per service, whether
-- the owner switched auto-claim on, why it is paused, when the job may try
-- next, and the provider's last status read. One row per service per install:
-- the provider account is shared, so the switch is the household's. `posts`
-- counts claim requests in the window named by `posts_window`.
-- `notify_pending` is the auto-claim event whose push has not gone out yet
-- (no target took it, or quiet hours held it): the job sends it again.
-- `login_fp` is a sha256 of the saved login's identity (the email, never a
-- password or a token) when the owner switched auto-claim on: a login for
-- another account ends that consent. `status_fp` is the same fingerprint for
-- the login the last status read used: another account's status is never
-- shown as this one's. No secret and no on-chain id is ever stored here.
CREATE TABLE IF NOT EXISTS claim_state (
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

-- What each claim did: one row per claim, open, skip and failed attempt.
-- `detail` is a short code CashPilotClub wrote (app/claim_adapters.py), never
-- a provider's answer. `actor` is users.id, NULL for the job. `login_fp` is
-- the saved login's fingerprint when the row was written (claim_state above),
-- NULL without a login: a claim made for one account never closes the window
-- of another.
CREATE TABLE IF NOT EXISTS claim_log (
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

CREATE INDEX IF NOT EXISTS idx_claim_log_slug_at ON claim_log (slug, at);
