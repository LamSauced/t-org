-- Allow Google accounts (CalDAV with OAuth). SQLite can't alter a CHECK
-- constraint, so the table is rebuilt (the runner disables FK enforcement
-- while migrating and verifies references afterwards).
CREATE TABLE sync_accounts_new (
    id           TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL CHECK (kind IN ('caldav', 'google')),
    name         TEXT NOT NULL,
    base_url     TEXT NOT NULL,
    username     TEXT,
    secret_enc   BLOB,   -- caldav: password; google: JSON OAuth tokens
    status       TEXT NOT NULL DEFAULT 'ok' CHECK (status IN ('ok', 'error', 'needs_auth')),
    last_error   TEXT,
    last_sync_at INTEGER,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
) STRICT;

INSERT INTO sync_accounts_new
    SELECT id, user_id, kind, name, base_url, username, secret_enc, status, last_error, last_sync_at, created_at, updated_at
    FROM sync_accounts;
DROP TABLE sync_accounts;
ALTER TABLE sync_accounts_new RENAME TO sync_accounts;
CREATE INDEX sync_accounts_user_id ON sync_accounts(user_id);
