CREATE TABLE endpoint (
    id                TEXT PRIMARY KEY REFERENCES refresh_family(id),
    name              TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    revoked_at        TEXT,
    launch_enabled    INTEGER NOT NULL DEFAULT 0,
    named_by_admin    INTEGER NOT NULL DEFAULT 0,
    capabilities_json TEXT,
    capabilities_hash TEXT,
    last_seen_at      TEXT
);
