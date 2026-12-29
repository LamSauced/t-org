-- Model provider profiles. owner_id NULL = shared (admin-managed, usable by everyone).
CREATE TABLE providers (
    id            TEXT PRIMARY KEY,
    owner_id      TEXT REFERENCES users(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('openai_compat')),
    base_url      TEXT NOT NULL,
    api_key_enc   BLOB,
    default_model TEXT,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
) STRICT;

CREATE INDEX providers_owner_id ON providers(owner_id);

CREATE TABLE user_settings (
    user_id          TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    chat_provider_id TEXT REFERENCES providers(id) ON DELETE SET NULL,
    chat_model       TEXT,
    reasoning_effort TEXT,
    system_prompt    TEXT,
    timezone         TEXT,
    updated_at       INTEGER NOT NULL
) STRICT;

CREATE TABLE conversations (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title       TEXT NOT NULL,
    provider_id TEXT REFERENCES providers(id) ON DELETE SET NULL,
    model       TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;

CREATE INDEX conversations_user_updated ON conversations(user_id, updated_at DESC);

-- Ordered by rowid (insertion order).
CREATE TABLE messages (
    id              TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    role            TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
    content         TEXT NOT NULL,
    reasoning       TEXT,
    tool_calls      TEXT,  -- JSON array of {id, name, arguments}
    tool_call_id    TEXT,
    tool_name       TEXT,
    meta            TEXT,  -- JSON: model, usage, finish_reason, error, ...
    created_at      INTEGER NOT NULL
) STRICT;

CREATE INDEX messages_conversation_id ON messages(conversation_id);
