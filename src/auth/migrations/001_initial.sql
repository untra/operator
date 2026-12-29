-- The single admin account. `id` is pinned to 1 by CHECK, so a second
-- INSERT fails on the primary key rather than creating a second admin.
-- This is what makes concurrent bootstrap resolve to exactly one winner
-- without any application-level locking.
CREATE TABLE admin_account (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    subject         TEXT    NOT NULL,
    password_hash   TEXT    NOT NULL,
    -- Set while a mounted bootstrap secret has been accepted but the
    -- operator has not yet chosen their own password.
    awaiting_reset  INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL
);

-- Ed25519 signing keys. Keyed by `kid` so a rotation can verify tokens
-- issued under the previous key until they expire.
CREATE TABLE signing_key (
    kid         TEXT PRIMARY KEY,
    private_pem TEXT NOT NULL,
    public_pem  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    retired_at  TEXT
);

-- Opaque browser sessions. Only the hash of the cookie value is stored, so
-- a database read does not yield a usable cookie.
CREATE TABLE session (
    id           TEXT PRIMARY KEY,
    token_hash   TEXT NOT NULL UNIQUE,
    csrf_hash    TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    expires_at   TEXT NOT NULL,
    last_used_at TEXT,
    revoked_at   TEXT
);
CREATE INDEX idx_session_token_hash ON session(token_hash);

-- A refresh-token family is one continuous client authorization. Rotation
-- replaces the token within the family; presenting a retired token revokes
-- the whole family, which is why the family is a first-class row.
CREATE TABLE refresh_family (
    id            TEXT PRIMARY KEY,
    client_id     TEXT NOT NULL,
    scopes        TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    -- Absolute deadline, fixed at issuance and never extended by rotation.
    absolute_expires_at TEXT NOT NULL,
    last_used_at  TEXT,
    revoked_at    TEXT,
    revoked_reason TEXT
);

CREATE TABLE refresh_token (
    id          TEXT PRIMARY KEY,
    family_id   TEXT NOT NULL REFERENCES refresh_family(id) ON DELETE CASCADE,
    token_hash  TEXT NOT NULL UNIQUE,
    created_at  TEXT NOT NULL,
    -- Idle deadline for this particular token in the chain.
    expires_at  TEXT NOT NULL,
    -- Set when redeemed. A redeemed token presented again is reuse.
    consumed_at TEXT
);
CREATE INDEX idx_refresh_token_hash ON refresh_token(token_hash);
CREATE INDEX idx_refresh_token_family ON refresh_token(family_id);

-- In-flight device authorizations (RFC 8628).
CREATE TABLE device_authorization (
    id               TEXT PRIMARY KEY,
    device_code_hash TEXT NOT NULL UNIQUE,
    user_code        TEXT NOT NULL UNIQUE,
    client_id        TEXT NOT NULL,
    scopes           TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    expires_at       TEXT NOT NULL,
    approved_at      TEXT,
    denied_at        TEXT,
    -- Set once exchanged, so a device code cannot be redeemed twice.
    consumed_at      TEXT,
    -- Enforces the poll interval without trusting the client.
    last_polled_at   TEXT
);
CREATE INDEX idx_device_user_code ON device_authorization(user_code);

-- Service access keys. Hash-only: the secret is shown once at creation.
CREATE TABLE access_key (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    key_hash     TEXT NOT NULL UNIQUE,
    scopes       TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    expires_at   TEXT NOT NULL,
    last_used_at TEXT,
    revoked_at   TEXT
);
CREATE INDEX idx_access_key_hash ON access_key(key_hash);

-- Append-only audit trail. Never contains secrets.
CREATE TABLE audit_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    at         TEXT NOT NULL,
    event      TEXT NOT NULL,
    subject    TEXT,
    detail     TEXT,
    succeeded  INTEGER NOT NULL
);
CREATE INDEX idx_audit_at ON audit_log(at);

-- Persisted rate limiting, so restarting the process does not reset an
-- attacker's budget. Keyed by bucket name (e.g. "login").
CREATE TABLE rate_limit (
    bucket        TEXT PRIMARY KEY,
    attempts      INTEGER NOT NULL DEFAULT 0,
    first_at      TEXT NOT NULL,
    last_at       TEXT NOT NULL,
    -- Backoff only; never a permanent lockout. A permanent lockout on a
    -- single-account system is a denial-of-service against the only human
    -- who could undo it.
    retry_after   TEXT
);
