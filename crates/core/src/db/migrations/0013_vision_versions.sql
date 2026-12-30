-- Providers: whether the model accepts images (vision).
ALTER TABLE providers ADD COLUMN vision INTEGER NOT NULL DEFAULT 0 CHECK (vision IN (0, 1));

-- Earlier versions of working-folder files, kept before an edit, delete, move
-- or restore. The content is a file named by id in <data dir>/workspace-history/<user>.
CREATE TABLE workspace_versions (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,
    reason     TEXT NOT NULL CHECK (reason IN ('edit', 'delete', 'move', 'restore')),
    size       INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX workspace_versions_user ON workspace_versions(user_id, created_at);
CREATE INDEX workspace_versions_path ON workspace_versions(user_id, path, created_at);

-- Memory: working-folder files become a source (rebuild for the CHECK).
CREATE TABLE memory_sources_new (
    kind      TEXT NOT NULL CHECK (kind IN ('note', 'item', 'message', 'file')),
    source_id TEXT NOT NULL,
    user_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    version   INTEGER NOT NULL,
    PRIMARY KEY (kind, source_id)
) STRICT;
INSERT INTO memory_sources_new (kind, source_id, user_id, version)
    SELECT kind, source_id, user_id, version FROM memory_sources;
DROP TABLE memory_sources;
ALTER TABLE memory_sources_new RENAME TO memory_sources;
CREATE INDEX memory_sources_user ON memory_sources(user_id, kind);
