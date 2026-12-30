-- Files users upload (in chat), e.g. to attach to emails.
CREATE TABLE files (
    id            TEXT PRIMARY KEY,
    user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    filename      TEXT NOT NULL,
    content_type  TEXT NOT NULL,
    size          INTEGER NOT NULL,
    sha256        TEXT NOT NULL,
    data          BLOB NOT NULL,
    created_at    INTEGER NOT NULL
) STRICT;
CREATE INDEX files_user ON files(user_id, created_at DESC);

-- Attachments copied into an email draft (what's approved is what's sent).
CREATE TABLE email_attachments (
    batch_id      TEXT NOT NULL REFERENCES email_batches(id) ON DELETE CASCADE,
    message_idx   INTEGER NOT NULL,
    idx           INTEGER NOT NULL,
    filename      TEXT NOT NULL,
    content_type  TEXT NOT NULL,
    data          BLOB NOT NULL,
    PRIMARY KEY (batch_id, message_idx, idx)
) STRICT;
