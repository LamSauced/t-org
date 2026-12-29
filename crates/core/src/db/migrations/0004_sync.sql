-- Local change tracking for sync -------------------------------------------

-- Pull-only synced calendars (and later, subscriptions) cannot be edited locally.
ALTER TABLE calendars ADD COLUMN read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1));

-- Every write to an item takes the next value of this counter, so "changed
-- since last sync" is `rev > synced rev`.
ALTER TABLE cal_items ADD COLUMN rev INTEGER NOT NULL DEFAULT 0;
CREATE INDEX cal_items_calendar_uid ON cal_items(calendar_id, uid);

CREATE TABLE counters (
    name  TEXT PRIMARY KEY,
    value INTEGER NOT NULL
) STRICT;
INSERT INTO counters (name, value) VALUES ('item_rev', 0);

-- UIDs deleted locally from a synced calendar, waiting to be deleted remotely.
CREATE TABLE cal_tombstones (
    calendar_id TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    uid         TEXT NOT NULL,
    deleted_at  INTEGER NOT NULL,
    PRIMARY KEY (calendar_id, uid)
) STRICT;

-- Accounts and links ---------------------------------------------------------

CREATE TABLE sync_accounts (
    id           TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL CHECK (kind IN ('caldav')),
    name         TEXT NOT NULL,
    base_url     TEXT NOT NULL,
    username     TEXT,
    secret_enc   BLOB,
    status       TEXT NOT NULL DEFAULT 'ok' CHECK (status IN ('ok', 'error', 'needs_auth')),
    last_error   TEXT,
    last_sync_at INTEGER,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
) STRICT;

CREATE INDEX sync_accounts_user_id ON sync_accounts(user_id);

-- A local calendar mirrored to one remote collection.
CREATE TABLE sync_links (
    id           TEXT PRIMARY KEY,
    account_id   TEXT NOT NULL REFERENCES sync_accounts(id) ON DELETE CASCADE,
    calendar_id  TEXT NOT NULL UNIQUE REFERENCES calendars(id) ON DELETE CASCADE,
    remote_url   TEXT NOT NULL,
    remote_name  TEXT,
    mode         TEXT NOT NULL CHECK (mode IN ('two_way', 'pull_only')),
    sync_token   TEXT,
    last_sync_at INTEGER,
    last_error   TEXT,
    UNIQUE (account_id, remote_url)
) STRICT;

-- One remote resource (.ics) per UID in a linked calendar.
CREATE TABLE sync_resources (
    link_id    TEXT NOT NULL REFERENCES sync_links(id) ON DELETE CASCADE,
    uid        TEXT NOT NULL,
    href       TEXT NOT NULL,
    etag       TEXT,
    synced_rev INTEGER NOT NULL,
    PRIMARY KEY (link_id, uid)
) STRICT;

CREATE INDEX sync_resources_href ON sync_resources(link_id, href);

-- Local versions replaced by a remote change (remote wins); restorable.
CREATE TABLE sync_conflicts (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    calendar_id TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    uid         TEXT NOT NULL,
    summary     TEXT NOT NULL,
    reason      TEXT NOT NULL,
    local_ics   TEXT NOT NULL,
    created_at  INTEGER NOT NULL
) STRICT;

CREATE INDEX sync_conflicts_user ON sync_conflicts(user_id, created_at DESC);
