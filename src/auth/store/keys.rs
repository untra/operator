use super::*;

impl AuthStore {
    /// Create an access key, returning `(summary, secret)`. The secret is
    /// returned once and is unrecoverable afterward.
    #[cfg(test)]
    pub fn create_access_key(
        &self,
        name: &str,
        scopes: &[Scope],
        expires_in_days: u64,
    ) -> Result<(AccessKeySummary, String)> {
        let name = name.trim();
        if name.is_empty() || name.len() > MAX_IDENTIFIER_LENGTH {
            return Err(anyhow!("access key name must contain 1 to 128 characters"));
        }
        if scopes.is_empty() {
            return Err(anyhow!("an access key must grant at least one scope"));
        }
        let unique_scopes: std::collections::HashSet<_> = scopes.iter().collect();
        if unique_scopes.len() != scopes.len() {
            return Err(anyhow!("access key scopes must be unique"));
        }
        if expires_in_days == 0 || expires_in_days > MAX_ACCESS_KEY_EXPIRY_DAYS {
            return Err(anyhow!("access key expiry must be between 1 and 365 days"));
        }

        let secret = generate_prefixed_secret(ACCESS_KEY_PREFIX)?;
        let id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let expires = now
            + Duration::try_days(i64::try_from(expires_in_days).unwrap_or(i64::MAX))
                .ok_or_else(|| anyhow!("expiry is too far in the future"))?;

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO access_key (id, name, key_hash, scopes, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    id,
                    name,
                    hash_secret(&secret),
                    encode_scopes(scopes),
                    now.to_rfc3339(),
                    expires.to_rfc3339(),
                ],
            )?;
            Ok(())
        })?;

        Ok((
            AccessKeySummary {
                id,
                name: name.to_string(),
                scopes: scopes.to_vec(),
                created_at: now,
                expires_at: expires,
                last_used_at: None,
                revoked_at: None,
            },
            secret,
        ))
    }

    /// Exchange an access key for its scopes, recording the use.
    #[cfg(test)]
    pub fn redeem_access_key(&self, secret: &str) -> Result<Option<Vec<Scope>>> {
        let hash = hash_secret(secret);
        let now = Utc::now();

        self.with_conn(|conn| {
            let row: Option<(String, String, String, Option<String>)> = conn
                .query_row(
                    "SELECT id, scopes, expires_at, revoked_at FROM access_key \
                     WHERE key_hash = ?1",
                    [&hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let Some((id, scopes, expires_at, revoked_at)) = row else {
                return Ok(None);
            };
            if revoked_at.is_some() || parse_time(&expires_at)? <= now {
                return Ok(None);
            }

            conn.execute(
                "UPDATE access_key SET last_used_at = ?1 WHERE id = ?2",
                rusqlite::params![now.to_rfc3339(), id],
            )?;
            Ok(Some(decode_scopes(&scopes)))
        })
    }

    /// Revoke an access key.
    #[cfg(test)]
    pub fn revoke_access_key(&self, id: &str) -> Result<Option<DateTime<Utc>>> {
        let now = Utc::now();
        self.with_conn(|conn| {
            let n = conn.execute(
                "UPDATE access_key SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                rusqlite::params![now.to_rfc3339(), id],
            )?;
            Ok((n > 0).then_some(now))
        })
    }

    /// All access keys, newest first.
    pub fn list_access_keys(&self) -> Result<Vec<AccessKeySummary>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, scopes, created_at, expires_at, last_used_at, revoked_at \
                 FROM access_key ORDER BY created_at DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;

            rows.into_iter()
                .map(|(id, name, scopes, created, expires, last_used, revoked)| {
                    Ok(AccessKeySummary {
                        id,
                        name,
                        scopes: decode_scopes(&scopes),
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
