CREATE TABLE IF NOT EXISTS log (
    seq BIGINT PRIMARY KEY,
    subject TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS log_subject ON log (subject, seq);

-- A guard against mistakes. Whoever owns the database can remove it; the signed tree is what detects that.
CREATE OR REPLACE FUNCTION log_is_append_only() RETURNS trigger LANGUAGE plpgsql AS
$$ BEGIN RAISE EXCEPTION 'the log is append-only'; END $$;
DROP TRIGGER IF EXISTS log_append_only ON log;
CREATE TRIGGER log_append_only BEFORE UPDATE OR DELETE OR TRUNCATE ON log
    FOR EACH STATEMENT EXECUTE FUNCTION log_is_append_only();

CREATE TABLE IF NOT EXISTS cases (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    hold_reason TEXT
);
CREATE TABLE IF NOT EXISTS members (
    case_id TEXT NOT NULL REFERENCES cases,
    user_id TEXT NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY (case_id, user_id)
);
CREATE TABLE IF NOT EXISTS uploads (
    id TEXT PRIMARY KEY,
    case_id TEXT NOT NULL REFERENCES cases,
    actor TEXT NOT NULL,
    name TEXT NOT NULL,
    media_type TEXT NOT NULL,
    length BIGINT NOT NULL,
    received BIGINT NOT NULL DEFAULT 0,
    done BOOLEAN NOT NULL DEFAULT FALSE
);
-- An upload that a camera signs second by second while it records.
CREATE TABLE IF NOT EXISTS recordings (
    upload_id TEXT PRIMARY KEY REFERENCES uploads (id) ON DELETE CASCADE,
    recording TEXT NOT NULL UNIQUE,
    camera TEXT NOT NULL,
    links BIGINT NOT NULL DEFAULT 0,
    closed BOOLEAN NOT NULL DEFAULT FALSE,
    head TEXT NOT NULL DEFAULT ''
);

-- Cameras whose key is in a TPM: what showed it, and the newest readings of their clocks.
CREATE TABLE IF NOT EXISTS cameras (
    key TEXT PRIMARY KEY,
    evidence TEXT NOT NULL,
    time_ms BIGINT NOT NULL,
    clock BIGINT NOT NULL,
    resets BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS camera_challenges (
    id TEXT PRIMARY KEY,
    actor TEXT NOT NULL,
    name TEXT NOT NULL,
    ek_certificate TEXT NOT NULL,
    attestation_key TEXT NOT NULL,
    secret_sha256 TEXT NOT NULL
);
ALTER TABLE recordings ADD COLUMN IF NOT EXISTS evidence TEXT;

CREATE TABLE IF NOT EXISTS links (
    upload_id TEXT NOT NULL,
    seq BIGINT NOT NULL,
    note TEXT NOT NULL,
    PRIMARY KEY (upload_id, seq)
);

CREATE TABLE IF NOT EXISTS chunks (
    item_id TEXT NOT NULL,
    idx BIGINT NOT NULL,
    hash BYTEA NOT NULL,
    PRIMARY KEY (item_id, idx)
);
CREATE TABLE IF NOT EXISTS items (
    id TEXT PRIMARY KEY,
    case_id TEXT NOT NULL REFERENCES cases,
    name TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size BIGINT NOT NULL,
    chunk_size INTEGER NOT NULL,
    root TEXT NOT NULL,
    source_item TEXT REFERENCES items,
    created_at TEXT NOT NULL,
    hold_reason TEXT,
    retain_until TEXT,
    deleted_at TEXT
);
CREATE TABLE IF NOT EXISTS exports (
    id TEXT PRIMARY KEY,
    case_id TEXT NOT NULL REFERENCES cases,
    actor TEXT NOT NULL,
    bundle TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    item_id TEXT NOT NULL REFERENCES items,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    result_item TEXT,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS regions (
    item_id TEXT PRIMARY KEY REFERENCES items,
    found TEXT,
    reviewed TEXT
);
-- What a speech model heard, with when each word was said.
CREATE TABLE IF NOT EXISTS transcripts (
    item_id TEXT PRIMARY KEY REFERENCES items,
    words TEXT NOT NULL
);

-- Which instance is doing a job or writing an upload, so that another can tell when it died.
ALTER TABLE jobs ADD COLUMN IF NOT EXISTS instance TEXT;
ALTER TABLE uploads ADD COLUMN IF NOT EXISTS writer TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS jobs_once ON jobs (item_id, kind) WHERE status IN ('queued', 'running');
