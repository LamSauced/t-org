-- Memory: text chunks of each user's notes, calendar items and chat messages,
-- with embeddings (when an embedding model is configured) and a full-text index.

-- What has been indexed, and at which version of the source (its updated_at).
CREATE TABLE memory_sources (
    kind      TEXT NOT NULL CHECK (kind IN ('note', 'item', 'message')),
    source_id TEXT NOT NULL,
    user_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    version   INTEGER NOT NULL,
    PRIMARY KEY (kind, source_id)
) STRICT;
CREATE INDEX memory_sources_user ON memory_sources(user_id, kind);

CREATE TABLE memory_chunks (
    id              INTEGER PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    conversation_id TEXT,            -- messages: their conversation
    title           TEXT NOT NULL,   -- label shown to people and the model
    text            TEXT NOT NULL,
    source_time     INTEGER NOT NULL, -- when the source was written (ms)
    model           TEXT,            -- embedding model fingerprint; NULL = not embedded
    embedding       BLOB             -- little-endian f32, L2-normalized
) STRICT;
CREATE INDEX memory_chunks_source ON memory_chunks(kind, source_id);
CREATE INDEX memory_chunks_user_model ON memory_chunks(user_id, model);
CREATE INDEX memory_chunks_model ON memory_chunks(model);

CREATE VIRTUAL TABLE memory_fts USING fts5(
    title, text,
    content = 'memory_chunks', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER memory_chunks_ai AFTER INSERT ON memory_chunks BEGIN
    INSERT INTO memory_fts (rowid, title, text) VALUES (new.id, new.title, new.text);
END;
CREATE TRIGGER memory_chunks_ad AFTER DELETE ON memory_chunks BEGIN
    INSERT INTO memory_fts (memory_fts, rowid, title, text) VALUES ('delete', old.id, old.title, old.text);
END;
CREATE TRIGGER memory_chunks_au AFTER UPDATE OF title, text ON memory_chunks BEGIN
    INSERT INTO memory_fts (memory_fts, rowid, title, text) VALUES ('delete', old.id, old.title, old.text);
    INSERT INTO memory_fts (rowid, title, text) VALUES (new.id, new.title, new.text);
END;

-- Per-user switch for recalling memory automatically in chat.
ALTER TABLE user_settings ADD COLUMN recall INTEGER NOT NULL DEFAULT 1 CHECK (recall IN (0, 1));
