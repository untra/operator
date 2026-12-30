use super::*;

impl AuthStore {
    /// Pair an endpoint: one transaction creates its scopeless refresh family,
    /// the family's first token, and the endpoint row. The endpoint id *is* the family id, so revoking either ends both.
    /// Returns `(endpoint_id, refresh_token)`.
    #[cfg(test)]
    pub fn create_endpoint_family(&self, client_id: &str) -> Result<(String, String)> {
        self.create_owned_endpoint_family(client_id, None)
    }

    pub fn create_owned_endpoint_family(
        &self,
        client_id: &str,
        owner: Option<&DeviceOwner>,
    ) -> Result<(String, String)> {
        let token = generate_secret()?;
        let now = Utc::now();
        let id = self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let id = insert_refresh_family(&tx, client_id, &[], &token, now, owner)?;
            let name: String = format!("{ENDPOINT_NAME_PREFIX}{}", &id[..ENDPOINT_NAME_ID_CHARS]);
            tx.execute(
                "INSERT INTO endpoint (id, name, created_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, name, now.to_rfc3339()],
            )?;
            tx.commit()?;
            Ok(id)
        })?;
        Ok((id, token))
    }

    /// The endpoint, if it and its refresh family are both unrevoked and the
    /// family has not passed its absolute deadline. Consulted on every request
    /// so revocation takes effect before the access token expires.
    pub fn endpoint_authority(&self, id: &str) -> Result<Option<EndpointRecord>> {
        let Some(record) = self.get_endpoint(id)? else {
            return Ok(None);
        };
        if record.revoked_at.is_some() {
            return Ok(None);
        }
        let family: Option<(String, Option<String>)> = self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT absolute_expires_at, revoked_at FROM refresh_family WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
        })?;
        match family {
            Some((expires, None)) if parse_time(&expires)? > Utc::now() => Ok(Some(record)),
            _ => Ok(None),
        }
    }

    pub fn get_endpoint(&self, id: &str) -> Result<Option<EndpointRecord>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, created_at, revoked_at, launch_enabled,
                    capabilities_json, capabilities_hash, last_seen_at FROM endpoint WHERE id = ?1",
                [id],
                endpoint_row,
            )
            .optional()?
            .map(EndpointRow::into_record)
            .transpose()
        })
    }

    /// Every endpoint ever paired, revoked ones included, newest first.
    pub fn list_endpoints(&self) -> Result<Vec<EndpointRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT id, name, created_at, revoked_at, launch_enabled,
                    capabilities_json, capabilities_hash, last_seen_at FROM endpoint ORDER BY created_at DESC")?;
            let rows = stmt
                .query_map([], endpoint_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows.into_iter().map(EndpointRow::into_record).collect()
        })
    }

    /// Rename and/or toggle launching. `None` leaves a field unchanged.
    /// Returns false for an unknown or revoked endpoint.
    pub fn update_endpoint(
        &self,
        id: &str,
        name: Option<&str>,
        launch_enabled: Option<bool>,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE endpoint SET name = COALESCE(?2, name), \
                 named_by_admin = named_by_admin OR ?2 IS NOT NULL, \
                 launch_enabled = COALESCE(?3, launch_enabled) \
                 WHERE id = ?1 AND revoked_at IS NULL",
                rusqlite::params![id, name, launch_enabled],
            )?;
            Ok(changed == 1)
        })
    }

    /// Name the endpoint after the hostname it reports, unless an admin has
    /// named it. Returns whether the name changed.
    pub fn adopt_endpoint_hostname(&self, id: &str, hostname: &str) -> Result<bool> {
        let hostname = hostname.trim();
        if hostname.is_empty() {
            return Ok(false);
        }
        let hostname: String = hostname.chars().take(ENDPOINT_NAME_MAX_CHARS).collect();
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE endpoint SET name = ?2 \
                 WHERE id = ?1 AND revoked_at IS NULL AND named_by_admin = 0 AND name <> ?2",
                rusqlite::params![id, hostname],
            )?;
            Ok(changed == 1)
        })
    }

    /// Revoke an endpoint and its refresh family together. Returns false when
    /// it is unknown or already revoked.
    pub fn revoke_endpoint(&self, id: &str, reason: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let changed = tx.execute(
                "UPDATE endpoint SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                rusqlite::params![id, now],
            )?;
            if changed == 1 {
                tx.execute(
                    "UPDATE refresh_family SET revoked_at = ?2, revoked_reason = ?3 \
                     WHERE id = ?1 AND revoked_at IS NULL",
                    rusqlite::params![id, now, reason],
                )?;
            }
            tx.commit()?;
            Ok(changed == 1)
        })
    }

    pub fn record_endpoint_capabilities(
        &self,
        id: &str,
        capabilities_json: &str,
        capabilities_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE endpoint SET capabilities_json = ?2, capabilities_hash = ?3, \
                 last_seen_at = ?4 WHERE id = ?1",
                rusqlite::params![id, capabilities_json, capabilities_hash, now.to_rfc3339()],
            )?;
            Ok(())
        })
    }

    pub fn touch_endpoint(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE endpoint SET last_seen_at = ?2 WHERE id = ?1",
                rusqlite::params![id, now.to_rfc3339()],
            )?;
            Ok(())
        })
    }
}
