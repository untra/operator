use super::*;

impl AuthStore {
    /// Append an audit record. Callers must never pass secret material.
    pub fn audit(
        &self,
        action: crate::auth::audit::AuditAction,
        detail: Option<&str>,
        succeeded: bool,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO audit_log (at, event, subject, detail, succeeded) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    Utc::now().to_rfc3339(),
                    action.as_str(),
                    ADMIN_SUBJECT,
                    detail,
                    i64::from(succeeded),
                ],
            )?;
            Ok(())
        })?;
        crate::telemetry::events::audit_event(action, succeeded, detail);
        Ok(())
    }

    /// Recent audit records, newest first, as `(at, event, detail, succeeded)`.
    pub fn recent_audit(&self, limit: u32) -> Result<Vec<(String, String, Option<String>, bool)>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT at, event, detail, succeeded FROM audit_log \
                 ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = stmt
                .query_map([limit], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)? != 0,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }
}
