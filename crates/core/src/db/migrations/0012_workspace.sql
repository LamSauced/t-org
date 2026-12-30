-- Each user's working folder for the assistant. `path` NULL = a folder t-org
-- manages in its data directory; otherwise a directory on this machine
-- (admins only, when the operator allows it).
CREATE TABLE workspaces (
    user_id     TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    enabled     INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    path        TEXT,
    updated_at  INTEGER NOT NULL
) STRICT;
