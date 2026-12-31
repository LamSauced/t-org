-- Telegram bot links (one private Telegram chat per user, one active conversation)
-- and one-time link codes.

CREATE TABLE telegram_links (
    user_id                TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    chat_id                INTEGER NOT NULL UNIQUE,
    telegram_username      TEXT,
    telegram_label         TEXT NOT NULL,
    active_conversation_id TEXT REFERENCES conversations(id) ON DELETE SET NULL,
    notify_reminders       INTEGER NOT NULL DEFAULT 1 CHECK (notify_reminders IN (0, 1)),
    created_at             INTEGER NOT NULL,
    last_seen_at           INTEGER
) STRICT;

CREATE TABLE telegram_link_codes (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash  TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
) STRICT;
