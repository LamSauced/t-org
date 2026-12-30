-- Web Push subscriptions: one per browser/app install that asked for push.
-- Tied to the session that created it, so signing out of a device stops its pushes.
CREATE TABLE push_subscriptions (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id  TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    endpoint    TEXT NOT NULL UNIQUE,
    p256dh      BLOB NOT NULL,       -- the browser's ECDH public key (65 bytes)
    auth        BLOB NOT NULL,       -- the browser's auth secret (16 bytes)
    label       TEXT NOT NULL,       -- device description, e.g. the session's device name
    created_at  INTEGER NOT NULL,
    last_ok_at  INTEGER,
    failures    INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX push_subscriptions_user ON push_subscriptions(user_id);
