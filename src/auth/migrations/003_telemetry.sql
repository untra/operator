CREATE TABLE telemetry_key (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    key         BLOB NOT NULL CHECK (length(key) = 32),
    created_at  TEXT NOT NULL
);
