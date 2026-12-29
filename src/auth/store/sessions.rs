use super::*;

impl AuthStore {
    /// Create a session, returning `(session_token, csrf_token, expires_at)`.
    /// Only hashes are stored, so neither value can be read back out.
    pub fn create_session(&self) -> Result<(String, String, DateTime<Utc>)> {
        let token = generate_secret()?;
        let csrf = generate_secret()?;
        let now = Utc::now();
        let expires = now + SESSION_TTL;

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO session (id, token_hash, csrf_hash, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    hash_secret(&token),
                    hash_secret(&csrf),
                    now.to_rfc3339(),
                    expires.to_rfc3339(),
                ],
            )?;
            Ok(())
        })?;

        Ok((token, csrf, expires))
    }

    /// Resolve a session cookie to a principal, refreshing `last_used_at`.
    pub fn authenticate_session(&self, token: &str) -> Result<Option<Principal>> {
        let hash = hash_secret(token);
        let now = Utc::now();

        let principal = self.with_conn(|conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT id, expires_at FROM session \
                     WHERE token_hash = ?1 AND revoked_at IS NULL",
                    [&hash],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            let Some((id, expires_at)) = row else {
                return Ok(None);
            };
            let expires_at = parse_time(&expires_at)?;
            if expires_at <= now {
                return Ok(None);
            }

            Ok(Some(Principal {
                subject: ADMIN_SUBJECT.to_string(),
                scopes: Scope::ALL.to_vec(),
                kind: PrincipalKind::Session,
                expires_at: Some(expires_at),
                session_id: Some(id),
                ticket_id: None,
                step: None,
                agent_session_id: None,
                endpoint_id: None,
                authority: None,
            }))
        })?;
        if let Some(id) = principal.as_ref().and_then(|p| p.session_id.as_deref()) {
            self.usage
                .record(crate::auth::usage::CredentialTable::Session, id, now);
        }
        Ok(principal)
    }

    /// Whether `csrf` matches the session's current or immediately previous
    /// CSRF hash.
    pub fn verify_csrf(&self, session_id: &str, csrf: &str) -> Result<bool> {
        let provided = hash_secret(csrf);
        self.with_conn(|conn| {
            let stored: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT csrf_hash, csrf_prev_hash FROM session \
                     WHERE id = ?1 AND revoked_at IS NULL",
                    [session_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(stored.is_some_and(|(current, previous)| {
                let matches_current = crate::auth::secret::hashes_equal(&current, &provided);
                let matches_previous =
                    previous.is_some_and(|p| crate::auth::secret::hashes_equal(&p, &provided));
                matches_current || matches_previous
            }))
        })
    }

    /// Issue a fresh CSRF token for an existing session.
    ///
    /// The SPA needs this after a page reload: the session cookie survives, but
    /// the CSRF token was only ever held in memory. Rotating rather than
    /// returning the existing one means the stored value stays hash-only. The
    /// superseded hash is kept for exactly one more rotation, so another tab
    /// holding it is not broken by this one reloading.
    pub fn rotate_csrf(&self, session_id: &str) -> Result<Option<String>> {
        let csrf = generate_secret()?;
        let hash = hash_secret(&csrf);
        self.with_conn(|conn| {
            let n = conn.execute(
                "UPDATE session SET csrf_prev_hash = csrf_hash, csrf_hash = ?1 \
                 WHERE id = ?2 AND revoked_at IS NULL",
                rusqlite::params![hash, session_id],
            )?;
            Ok((n > 0).then_some(csrf))
        })
    }

    /// Revoke one session.
    pub fn revoke_session(&self, session_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE session SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                rusqlite::params![now, session_id],
            )?;
            Ok(())
        })
    }

    /// All sessions, newest first.
    pub fn list_sessions(&self, current_session_id: Option<&str>) -> Result<Vec<SessionSummary>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, created_at, expires_at, last_used_at, revoked_at \
                 FROM session ORDER BY created_at DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;

            rows.into_iter()
                .map(|(id, created, expires, last_used, revoked)| {
                    Ok(SessionSummary {
                        current: current_session_id == Some(id.as_str()),
                        id,
                        created_at: parse_time(&created)?,
                        expires_at: parse_time(&expires)?,
                        last_used_at: parse_opt_time(last_used.as_deref())?,
                        revoked_at: parse_opt_time(revoked.as_deref())?,
                    })
                })
                .collect()
        })
    }
}
