//! Auth database schema and migrations.
//!
//! There is no migration framework in this repo, so this is the smallest thing
//! that works: an ordered list of migrations applied inside one transaction and
//! tracked by `SQLite`'s own `user_version` pragma. Appending is the only legal
//! edit - editing a shipped migration would leave already-migrated databases
//! silently inconsistent with new ones.

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use std::time::{Duration, Instant};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WAL_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// Ordered schema migrations. **Append only.**
const MIGRATIONS: &[&str] = &[
    // v1 - initial schema.
    include_str!("migrations/001_initial.sql"),
    // v2 - one-previous-token CSRF grace window, so rotating the token from
    // one tab does not break mutations already in flight from another.
    include_str!("migrations/002_csrf.sql"),
    // v3 - telemetry installation key for keyed hashing of personal-class
    // attributes. Pinned to one row so concurrent first starts agree on a key.
    include_str!("migrations/003_telemetry.sql"),
    include_str!("migrations/004_identity.sql"),
    // v5 - strip whitespace stored around OIDC issuers.
    include_str!("migrations/005_issuers.sql"),
    // v6 - paired endpoint machines. The id is the endpoint's refresh-family
    // id, so the family's revocation and expiry govern the endpoint too.
    include_str!("migrations/006_endpoints.sql"),
    include_str!("migrations/007_device_owners.sql"),
];

/// Apply any migrations the database has not seen.
///
/// Two Operator processes can open the same workspace at once - the TUI runs an
/// embedded API server while `operator api` may already be running, and the
/// test suite opens many at once. So the version check and the migration must
/// be one atomic step.
///
/// `BEGIN IMMEDIATE` takes the write lock up front, before `user_version` is
/// read. A second starter blocks there, and by the time it acquires the lock
/// the first has committed, so it re-reads the *new* version and finds nothing
/// to do. Reading the version outside the transaction instead lets both see 0
/// and both try to create the same tables.
pub fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .context("beginning auth migration")?;

    let current: i64 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .context("reading user_version")?;

    let current = usize::try_from(current).unwrap_or(0);
    if current > MIGRATIONS.len() {
        anyhow::bail!(
            "auth database is at schema version {current}, but this build only knows {}. \
             Downgrading is not supported.",
            MIGRATIONS.len()
        );
    }
    if current >= 3 {
        let telemetry: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='telemetry_key')", [], |r| r.get(0))?;
        anyhow::ensure!(telemetry, "auth database has an incompatible draft schema; restore a pre-draft backup before upgrading");
    }
    if current == MIGRATIONS.len() {
        return Ok(());
    }

    for (index, migration) in MIGRATIONS.iter().enumerate().skip(current) {
        let version = index + 1;
        tx.execute_batch(migration)
            .with_context(|| format!("applying auth migration v{version}"))?;
        // `PRAGMA user_version` does not accept a bound parameter.
        tx.pragma_update(None, "user_version", i64::try_from(version)?)
            .with_context(|| format!("stamping auth schema version {version}"))?;
    }

    tx.commit().context("committing auth migrations")?;
    Ok(())
}

/// Connection pragmas applied on open.
pub fn apply_pragmas(conn: &Connection) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)
        .context("setting busy timeout")?;
    // WAL keeps a reader from blocking the writer, which matters because the
    // TUI reads auth state on the same database the API server writes.
    enable_wal(conn, BUSY_TIMEOUT).context("enabling WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .context("enabling foreign keys")?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .context("setting synchronous")?;
    Ok(())
}

fn enable_wal(conn: &Connection, timeout: Duration) -> rusqlite::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                // WAL conversion can bypass SQLite's busy handler to avoid deadlock.
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                std::thread::sleep(WAL_RETRY_INTERVAL.min(remaining));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrated() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_pragmas(&conn).unwrap();
        migrate(&mut conn).unwrap();
        conn
    }

    #[test]
    fn test_identity_migration_preserves_telemetry_and_binds_key_profile() {
        let conn = migrated();
        for table in [
            "telemetry_key",
            "oidc_connection",
            "operator_user",
            "user_grant",
            "user_project",
            "key_capability",
            "key_project",
        ] {
            assert_eq!(
                conn.query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                1,
                "{table}"
            );
        }
        conn.prepare("SELECT profile_id, user_id FROM access_key")
            .unwrap();
    }

    #[test]
    fn test_migration_trims_padded_oidc_issuers() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_pragmas(&conn).unwrap();
        for migration in &MIGRATIONS[..4] {
            conn.execute_batch(migration).unwrap();
        }
        conn.execute_batch("PRAGMA user_version = 4").unwrap();
        conn.execute_batch(
            "INSERT INTO oidc_connection (id, provider, issuer, client_id, redirect_uri, created_at) \
             VALUES ('c', 'keycloak', ' https://identity.example/realm', 'operator', 'https://operator.example/cb', 0); \
             INSERT INTO operator_user (id, connection_id, issuer, subject, created_at) \
             VALUES ('u', 'c', ' https://identity.example/realm', 'subject', 0);",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        for query in [
            "SELECT issuer FROM oidc_connection",
            "SELECT issuer FROM operator_user",
        ] {
            let issuer: String = conn.query_row(query, [], |r| r.get(0)).unwrap();
            assert_eq!(issuer, "https://identity.example/realm", "{query}");
        }
    }

    #[test]
    fn test_migrate_creates_every_table() {
        let conn = migrated();
        for table in [
            "admin_account",
            "signing_key",
            "session",
            "refresh_family",
            "refresh_token",
            "device_authorization",
            "access_key",
            "audit_log",
            "rate_limit",
            "telemetry_key",
        ] {
            let count: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "migration should create {table}");
        }
    }

    #[test]
    fn test_migrate_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_pragmas(&conn).unwrap();
        migrate(&mut conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();

        // Running again must be a no-op, not an error and not a re-apply.
        migrate(&mut conn).unwrap();
        let after: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, after);
        assert_eq!(after as usize, MIGRATIONS.len());
    }

    #[test]
    fn test_admin_account_is_a_singleton() {
        // This constraint is what makes concurrent bootstrap safe: the second
        // insert fails rather than creating a second admin.
        let conn = migrated();
        let insert =
            "INSERT INTO admin_account (id, subject, password_hash, created_at, updated_at) \
                      VALUES (?1, 'admin', 'hash', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')";
        conn.execute(insert, [1]).unwrap();

        assert!(
            conn.execute(insert, [1]).is_err(),
            "a second admin row with id=1 must be rejected"
        );
        assert!(
            conn.execute(insert, [2]).is_err(),
            "the CHECK must reject any id other than 1"
        );
    }

    #[test]
    fn test_refresh_tokens_cascade_with_their_family() {
        // Revoking a family must not leave orphaned tokens behind that could
        // still be looked up by hash.
        let conn = migrated();
        conn.execute(
            "INSERT INTO refresh_family (id, client_id, scopes, created_at, absolute_expires_at) \
             VALUES ('fam1', 'vscode', 'read', '2026-01-01T00:00:00Z', '2026-04-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO refresh_token (id, family_id, token_hash, created_at, expires_at) \
             VALUES ('rt1', 'fam1', 'hash1', '2026-01-01T00:00:00Z', '2026-02-01T00:00:00Z')",
            [],
        )
        .unwrap();

        conn.execute("DELETE FROM refresh_family WHERE id = 'fam1'", [])
            .unwrap();
        let remaining: i64 = conn
            .query_row("SELECT count(*) FROM refresh_token", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0, "tokens must cascade with their family");
    }

    #[test]
    fn test_credential_hashes_are_unique() {
        let conn = migrated();
        conn.execute(
            "INSERT INTO access_key (id, name, key_hash, scopes, created_at, expires_at) \
             VALUES ('k1', 'ci', 'samehash', 'read', '2026-01-01T00:00:00Z', '2026-04-01T00:00:00Z')",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO access_key (id, name, key_hash, scopes, created_at, expires_at) \
                 VALUES ('k2', 'other', 'samehash', 'read', '2026-01-01T00:00:00Z', '2026-04-01T00:00:00Z')",
                [],
            )
            .is_err(),
            "two keys must never share a hash"
        );
    }

    #[test]
    fn test_concurrent_migration_of_one_database_is_safe() {
        // Regression: reading `user_version` outside the transaction let two
        // starters both see 0 and both run migration v1, and the loser died
        // with "table admin_account already exists". The TUI's embedded server
        // and a separate `operator api` really do race here.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.sqlite3");

        let failures: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let path = path.clone();
                    scope.spawn(move || {
                        let mut conn = Connection::open(&path)?;
                        apply_pragmas(&conn)?;
                        migrate(&mut conn)
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().expect("thread should not panic").err())
                .map(|e| format!("{e:#}"))
                .collect()
        });

        assert!(
            failures.is_empty(),
            "concurrent migration must be safe, got: {failures:#?}"
        );

        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version as usize, MIGRATIONS.len());
    }

    #[test]
    fn test_simultaneous_first_opens_all_reach_wal() {
        // The one-time WAL conversion takes an exclusive lock and reports
        // `SQLITE_BUSY` without consulting the busy handler, so `busy_timeout`
        // does not cover it. Repeat synchronized first opens to exercise retries.
        const OPENERS: usize = 16;
        const ROUNDS: usize = 30;

        let mut failures: Vec<String> = Vec::new();
        for _ in 0..ROUNDS {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("auth.sqlite3");
            let start = std::sync::Barrier::new(OPENERS);

            failures.extend(std::thread::scope(|scope| {
                let handles: Vec<_> = (0..OPENERS)
                    .map(|_| {
                        let path = path.clone();
                        let start = &start;
                        scope.spawn(move || {
                            let conn = Connection::open(&path);
                            start.wait();
                            let conn = conn?;
                            apply_pragmas(&conn)?;
                            let mode: String =
                                conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                            anyhow::ensure!(mode == "wal", "journal_mode is {mode}, not wal");
                            anyhow::Ok(())
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|h| h.join().expect("thread should not panic").err())
                    .map(|e| format!("{e:#}"))
                    .collect::<Vec<_>>()
            }));
        }

        assert!(
            failures.is_empty(),
            "every simultaneous opener must reach WAL, got: {failures:#?}"
        );
    }

    #[test]
    fn test_wal_retry_expires_and_recovers_after_lock_release() {
        const RETRY_TIMEOUT: Duration = Duration::from_millis(30);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.sqlite3");
        let mut holder = Connection::open(&path).unwrap();
        holder
            .execute_batch("CREATE TABLE lock_test (id INTEGER)")
            .unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();
        let tx = holder
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .unwrap();

        let started = Instant::now();
        let error = enable_wal(&conn, RETRY_TIMEOUT).unwrap_err();
        assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        assert!(started.elapsed() >= RETRY_TIMEOUT);

        tx.commit().unwrap();
        apply_pragmas(&conn).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn test_downgrade_is_refused_rather_than_silently_accepted() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_pragmas(&conn).unwrap();
        conn.execute_batch("PRAGMA user_version = 999").unwrap();

        let err = migrate(&mut conn).expect_err("a future schema must not be opened");
        assert!(err.to_string().contains("Downgrading is not supported"));
    }

    #[test]
    fn test_embedded_queries_prepare_against_current_schema() {
        let conn = migrated();
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/auth/queries");
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "sql") {
                let sql = std::fs::read_to_string(&path).unwrap();
                conn.prepare(&sql)
                    .unwrap_or_else(|error| panic!("{} {error}", path.display()));
            }
        }
    }
}
