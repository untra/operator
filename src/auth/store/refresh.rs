use super::*;

impl AuthStore {
    /// Start a refresh-token family and issue its first token.
    #[cfg(test)]
    pub fn create_refresh_family(&self, client_id: &str, scopes: &[Scope]) -> Result<String> {
        self.create_device_family(client_id, scopes, None)
            .map(|(_, token)| token)
    }

    pub fn create_device_family(
        &self,
        client_id: &str,
        scopes: &[Scope],
        owner: Option<&DeviceOwner>,
    ) -> Result<(String, String)> {
        let token = generate_secret()?;
        let id = self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let id = insert_refresh_family(&tx, client_id, scopes, &token, Utc::now(), owner)?;
            tx.commit()?;
            Ok(id)
        })?;
        Ok((id, token))
    }

    /// Redeem a refresh token, rotating it.
    ///
    /// Presenting an **already-consumed** token means two parties hold the same
    /// credential - the legitimate client and a thief - and there is no way to
    /// tell which is calling. The whole family is revoked rather than guessing:
    /// a forced re-authentication is a far better outcome than silently serving
    /// an attacker.
    #[cfg(test)]
    pub fn redeem_refresh_token(&self, token: &str, client_id: &str) -> Result<RefreshOutcome> {
        self.redeem_device_refresh(token, client_id, None)
    }

    pub fn redeem_device_refresh(
        &self,
        token: &str,
        client_id: &str,
        profile: Option<Uuid>,
    ) -> Result<RefreshOutcome> {
        let hash = hash_secret(token);
        let now = Utc::now();
        let replacement = generate_secret()?;

        self.with_conn(|conn| {
            let tx = conn.transaction()?;

            let row: Option<(String, String, Option<String>, String)> = tx
                .query_row(
                    "SELECT t.id, t.family_id, t.consumed_at, t.expires_at FROM refresh_token t \
                     JOIN refresh_family f ON f.id = t.family_id \
                     WHERE t.token_hash = ?1 AND f.client_id = ?2 AND f.profile_id IS ?3",
                    rusqlite::params![hash, client_id, profile.map(|id| id.to_string())],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let Some((token_id, family_id, consumed_at, expires_at)) = row else {
                return Ok(RefreshOutcome::Invalid);
            };

            if consumed_at.is_some() {
                tx.execute(
                    "UPDATE refresh_family SET revoked_at = ?1, revoked_reason = 'token reuse' \
                     WHERE id = ?2 AND revoked_at IS NULL",
                    rusqlite::params![now.to_rfc3339(), family_id],
                )?;
                tx.commit()?;
                return Ok(RefreshOutcome::Reused);
            }

            let family: Option<(String, String, String, Option<String>)> = tx
                .query_row(
                    "SELECT client_id, scopes, absolute_expires_at, revoked_at FROM refresh_family \
                     WHERE id = ?1",
                    [&family_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let Some((registered_client_id, scopes, absolute_expires_at, revoked_at)) = family
            else {
                return Ok(RefreshOutcome::Invalid);
            };
            if registered_client_id != client_id {
                return Ok(RefreshOutcome::Invalid);
            }

            // Idle expiry, absolute expiry, and revocation each end the family.
            if revoked_at.is_some()
                || parse_time(&expires_at)? <= now
                || parse_time(&absolute_expires_at)? <= now
            {
                return Ok(RefreshOutcome::Invalid);
            }

            tx.execute(
                "UPDATE refresh_token SET consumed_at = ?1 WHERE id = ?2",
                rusqlite::params![now.to_rfc3339(), token_id],
            )?;
            tx.execute(
                "INSERT INTO refresh_token (id, family_id, token_hash, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    family_id,
                    hash_secret(&replacement),
                    now.to_rfc3339(),
                    // Rotation resets the idle clock but never the absolute one.
                    (now + REFRESH_IDLE_TTL).to_rfc3339(),
                ],
            )?;
            tx.execute(
                "UPDATE refresh_family SET last_used_at = ?1 WHERE id = ?2",
                rusqlite::params![now.to_rfc3339(), family_id],
            )?;
            tx.commit()?;

            Ok(RefreshOutcome::Rotated {
                refresh_token: replacement,
                scopes: decode_scopes(&scopes),
                family_id,
            })
        })
    }
}
