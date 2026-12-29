CREATE TABLE calendars (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    color      TEXT,
    is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE INDEX calendars_user_id ON calendars(user_id);

-- Events (VEVENT) and tasks (VTODO). `data` is the JSON-encoded
-- torg_calendar::ItemData; the other columns are derived for querying.
CREATE TABLE cal_items (
    id            TEXT PRIMARY KEY,
    user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    calendar_id   TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK (kind IN ('event', 'task')),
    uid           TEXT NOT NULL,
    recurrence_id TEXT,              -- set on an edited instance of a recurring item
    summary       TEXT NOT NULL,
    data          TEXT NOT NULL,
    -- Conservative bounds (unix seconds) of every instance; NULL end = unbounded.
    span_start    INTEGER,
    span_end      INTEGER,
    has_alarms    INTEGER NOT NULL DEFAULT 0,
    done          INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX cal_items_identity ON cal_items(calendar_id, uid, IFNULL(recurrence_id, ''));
CREATE INDEX cal_items_user_span ON cal_items(user_id, kind, span_start);
CREATE INDEX cal_items_alarms ON cal_items(has_alarms, done) WHERE has_alarms = 1;

CREATE TABLE notes (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title      TEXT NOT NULL,
    body       TEXT NOT NULL,
    pinned     INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE INDEX notes_user_updated ON notes(user_id, updated_at DESC);

-- Fired reminders, so each (item, instance, alarm) notifies once.
CREATE TABLE reminder_log (
    item_id    TEXT NOT NULL REFERENCES cal_items(id) ON DELETE CASCADE,
    occurrence TEXT NOT NULL,
    alarm      INTEGER NOT NULL,
    fired_at   INTEGER NOT NULL,
    PRIMARY KEY (item_id, occurrence, alarm)
) STRICT;
