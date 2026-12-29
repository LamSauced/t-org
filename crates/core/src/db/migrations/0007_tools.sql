-- Per-user tool preferences --------------------------------------------------
-- NULL means "use the tool's default".
CREATE TABLE tool_prefs (
    user_id  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tool     TEXT NOT NULL,
    enabled  INTEGER CHECK (enabled IN (0, 1)),
    confirm  INTEGER CHECK (confirm IN (0, 1)),
    PRIMARY KEY (user_id, tool)
) STRICT;

-- MCP servers ----------------------------------------------------------------
-- owner_id NULL = available to every user (added by an admin).
CREATE TABLE mcp_servers (
    id          TEXT PRIMARY KEY,
    owner_id    TEXT REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,          -- short slug, prefixes tool names
    transport   TEXT NOT NULL CHECK (transport IN ('http', 'stdio')),
    url         TEXT,                   -- http
    command     TEXT,                   -- stdio
    args        TEXT NOT NULL DEFAULT '[]',   -- stdio: JSON array of strings
    secrets_enc BLOB,                   -- encrypted JSON {"headers": {...}, "env": {...}}
    secret_keys TEXT NOT NULL DEFAULT '[]',   -- names of stored headers/env vars (values hidden)
    enabled     INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    CHECK ((transport = 'http' AND url IS NOT NULL) OR (transport = 'stdio' AND command IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX mcp_servers_name ON mcp_servers(COALESCE(owner_id, ''), name);

-- Custom tools ---------------------------------------------------------------
CREATE TABLE custom_tools (
    id          TEXT PRIMARY KEY,
    owner_id    TEXT REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('http', 'shell')),
    description TEXT NOT NULL,
    spec        TEXT NOT NULL,          -- JSON, see tools/custom.rs
    secrets_enc BLOB,                   -- encrypted JSON {"headers": {...}}
    secret_keys TEXT NOT NULL DEFAULT '[]',
    enabled     INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    CHECK (kind = 'http' OR owner_id IS NULL)   -- shell tools are server-wide (admins only)
) STRICT;
CREATE UNIQUE INDEX custom_tools_name ON custom_tools(COALESCE(owner_id, ''), name);
