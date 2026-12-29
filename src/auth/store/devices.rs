use super::*;

impl AuthStore {
    /// Device-flow clients, for the security settings screen.
    pub fn list_devices(&self) -> Result<Vec<DeviceSummary>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, client_id, scopes, created_at, absolute_expires_at, \
                        last_used_at, revoked_at \
                 FROM refresh_family ORDER BY created_at DESC",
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
                .map(
                    |(id, client_id, scopes, created, expires, last_used, revoked)| {
                        Ok(DeviceSummary {
                            id,
                            client_id,
                            scopes: decode_scopes(&scopes),
                            created_at: parse_time(&created)?,
                            expires_at: parse_time(&expires)?,
                            last_used_at: parse_opt_time(last_used.as_deref())?,
                            revoked_at: parse_opt_time(revoked.as_deref())?,
                        })
                    },
                )
                .collect()
        })
    }

    /// Create a device authorization, returning `(device_code, user_code)`.
    pub fn create_device_authorization(
        &self,
        client_id: &str,
        scopes: &[Scope],
    ) -> Result<(String, String)> {
        let device_code = generate_secret()?;
        let user_code = generate_user_code()?;
        let now = Utc::now();

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO device_authorization \
                 (id, device_code_hash, user_code, client_id, scopes, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    hash_secret(&device_code),
                    user_code,
                    client_id,
                    encode_scopes(scopes),
                    now.to_rfc3339(),
                    (now + Duration::seconds(DEVICE_CODE_TTL_SECS as i64)).to_rfc3339(),
                ],
            )?;
            Ok(())
        })?;

        Ok((device_code, user_code))
    }

    /// Approve a pending device authorization by its user code.
    #[cfg(test)]
    pub fn approve_device(&self, user_code: &str) -> Result<Option<(String, Vec<Scope>)>> {
        self.approve_device_for(user_code, None, true)
    }

    pub fn approve_device_for(
        &self,
        user_code: &str,
        owner: Option<&DeviceOwner>,
        allow_endpoint: bool,
    ) -> Result<Option<(String, Vec<Scope>)>> {
        let now = Utc::now();
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let row: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT id, client_id, scopes, expires_at FROM device_authorization \
                     WHERE user_code = ?1 AND approved_at IS NULL AND denied_at IS NULL",
                    [user_code],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let Some((id, client_id, scopes, expires_at)) = row else {
                return Ok(None);
            };
            if parse_time(&expires_at)? <= now {
                return Ok(None);
            }

            if client_id == crate::auth::tokens::ENDPOINT_CLIENT_ID && !allow_endpoint {
                return Ok(None);
            }
            tx.execute(
                "UPDATE device_authorization SET approved_at=?1, user_id=?2, profile_id=?3 WHERE id=?4",
                rusqlite::params![now.to_rfc3339(), owner.map(|o| &o.user_id), owner.map(|o| o.profile_id.to_string()), id],
            )?;
            tx.commit()?;
            Ok(Some((client_id, decode_scopes(&scopes))))
        })
    }

    /// Poll a device authorization, consuming it once approved.
    ///
    /// The poll interval is enforced here rather than trusted to the client,
    /// which is the only way it actually bounds anything.
    pub fn poll_device(
        &self,
        device_code: &str,
        requesting_client_id: &str,
    ) -> Result<DevicePollOutcome> {
        let hash = hash_secret(device_code);
        let now = Utc::now();

        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let row: Option<DeviceAuthorizationRow> = tx
                .query_row(
                    "SELECT id, client_id, scopes, expires_at, approved_at, denied_at, \
                            consumed_at, last_polled_at, user_id, profile_id \
                     FROM device_authorization WHERE device_code_hash = ?1",
                    [&hash],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                id,
                client_id,
                scopes,
                expires_at,
                approved_at,
                denied_at,
                consumed_at,
                last_polled_at,
                user_id,
                profile_id,
            )) = row
            else {
                return Ok(DevicePollOutcome::Expired);
            };

            if client_id != requesting_client_id {
                return Ok(DevicePollOutcome::Expired);
            }

            if consumed_at.is_some() || parse_time(&expires_at)? <= now {
                return Ok(DevicePollOutcome::Expired);
            }
            if denied_at.is_some() {
                return Ok(DevicePollOutcome::Denied);
            }

            if let Some(last) = parse_opt_time(last_polled_at.as_deref())? {
                if (now - last).num_seconds() < DEVICE_POLL_INTERVAL_SECS as i64 {
                    return Ok(DevicePollOutcome::SlowDown);
                }
            }
            tx.execute(
                "UPDATE device_authorization SET last_polled_at = ?1 WHERE id = ?2",
                rusqlite::params![now.to_rfc3339(), id],
            )?;

            if approved_at.is_none() {
                tx.commit()?;
                return Ok(DevicePollOutcome::Pending);
            }

            let owner = user_id
                .zip(profile_id)
                .map(|(user_id, profile_id)| {
                    Uuid::parse_str(&profile_id).map(|profile_id| DeviceOwner {
                        user_id,
                        profile_id,
                    })
                })
                .transpose()?;
            // Consume on success so a device code is single-use.
            tx.execute(
                "UPDATE device_authorization SET consumed_at = ?1 WHERE id = ?2",
                rusqlite::params![now.to_rfc3339(), id],
            )?;
            tx.commit()?;

            Ok(DevicePollOutcome::Approved {
                owner,
                client_id,
                scopes: decode_scopes(&scopes),
            })
        })
    }
}
