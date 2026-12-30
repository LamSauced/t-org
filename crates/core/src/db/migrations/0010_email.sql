-- Sending email from the user's own mailbox over SMTP.
CREATE TABLE email_accounts (
    user_id       TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    from_address  TEXT NOT NULL,
    from_name     TEXT,
    smtp_host     TEXT NOT NULL,
    smtp_port     INTEGER NOT NULL,
    security      TEXT NOT NULL CHECK (security IN ('tls', 'starttls', 'none')),
    username      TEXT NOT NULL,
    password_enc  BLOB,
    updated_at    INTEGER NOT NULL
) STRICT;

-- Batches the assistant drafted; sent only by id, once, after approval.
CREATE TABLE email_batches (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status      TEXT NOT NULL CHECK (status IN ('draft', 'sending', 'sent', 'partial', 'failed', 'discarded')),
    messages    TEXT NOT NULL,          -- JSON [{to, cc, subject, body}]
    results     TEXT,                   -- JSON [{ok, error}] per message, after sending
    created_at  INTEGER NOT NULL,
    sent_at     INTEGER
) STRICT;
CREATE INDEX email_batches_user ON email_batches(user_id, created_at DESC);
