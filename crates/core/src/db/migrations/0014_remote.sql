-- Remote access: devices paired with this server (each has its own key pair),
-- one-time pairing codes and the requests waiting for the user's OK.

CREATE TABLE remote_devices (
    id           TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    public_key   TEXT NOT NULL UNIQUE,   -- hex, BIP-340 x-only (secp256k1)
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER
) STRICT;
CREATE INDEX remote_devices_user ON remote_devices(user_id);

CREATE TABLE pairing_codes (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash   TEXT NOT NULL UNIQUE,    -- sha256 hex; the code itself is never stored
    preapproved INTEGER NOT NULL DEFAULT 0 CHECK (preapproved IN (0, 1)),
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER
) STRICT;

CREATE TABLE pairing_requests (
    id          TEXT PRIMARY KEY,
    code_id     TEXT NOT NULL REFERENCES pairing_codes(id) ON DELETE CASCADE,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_name TEXT NOT NULL,
    public_key  TEXT NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'denied')),
    device_id   TEXT,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    decided_at  INTEGER
) STRICT;
CREATE INDEX pairing_requests_user ON pairing_requests(user_id, status);
