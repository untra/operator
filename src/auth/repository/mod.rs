use super::identity::{OperatorUser, PermissionGrant};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

pub(super) enum GrantOwner {
    User,
    Key,
}

fn user_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperatorUser> {
    Ok(OperatorUser {
        id: row.get("id")?,
        connection_id: row.get("connection_id")?,
        issuer: row.get("issuer")?,
        subject: row.get("subject")?,
        enabled: row.get("enabled")?,
        administrator: row.get("administrator")?,
        grants: Vec::new(),
    })
}

pub(super) fn strings(
    conn: &rusqlite::Connection,
    sql: &'static str,
    parameters: impl rusqlite::Params,
) -> Result<Vec<String>> {
    Ok(conn
        .prepare(sql)?
        .query_map(parameters, |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn read_grants(
    conn: &rusqlite::Connection,
    id: &str,
    profile: Uuid,
    owner: GrantOwner,
) -> Result<PermissionGrant> {
    let profile_id = profile.to_string();
    if matches!(owner, GrantOwner::Key) {
        Ok(PermissionGrant {
            profile_id: profile,
            instance_wide: conn.query_row(
                "SELECT instance_operations FROM access_key WHERE id = ?1 AND profile_id = ?2",
                params![id, profile_id],
                |r| r.get(0),
            )?,
            capabilities: strings(
                conn,
                "SELECT capability FROM key_capability WHERE key_id = ?1 ORDER BY capability",
                [id],
            )?,
            projects: strings(
                conn,
                "SELECT project FROM key_project WHERE key_id = ?1 ORDER BY project",
                [id],
            )?,
        })
    } else {
        Ok(PermissionGrant {
            profile_id: profile,
            instance_wide: conn.query_row("SELECT instance_operations FROM user_profile WHERE user_id = ?1 AND profile_id = ?2", params![id, profile_id], |r| r.get(0)).optional()?.unwrap_or(false),
            capabilities: strings(conn, "SELECT capability FROM user_grant WHERE user_id = ?1 AND profile_id = ?2 ORDER BY capability", params![id, profile_id])?,
            projects: strings(conn, "SELECT project FROM user_project WHERE user_id = ?1 AND profile_id = ?2 ORDER BY project", params![id, profile_id])?,
        })
    }
}

pub(super) fn write_grants(
    conn: &rusqlite::Connection,
    id: &str,
    grants: &PermissionGrant,
    owner: GrantOwner,
) -> Result<()> {
    if matches!(owner, GrantOwner::Key) {
        for capability in &grants.capabilities {
            conn.execute(
                "INSERT INTO key_capability VALUES (?1, ?2)",
                params![id, capability],
            )?;
        }
        for project in &grants.projects {
            conn.execute(
                "INSERT INTO key_project VALUES (?1, ?2)",
                params![id, project],
            )?;
        }
    } else {
        let profile = grants.profile_id.to_string();
        conn.execute(
            include_str!("../queries/upsert_profile.sql"),
            params![id, profile, grants.instance_wide],
        )?;
        conn.execute(
            "DELETE FROM user_grant WHERE user_id = ?1 AND profile_id = ?2",
            params![id, profile],
        )?;
        conn.execute(
            "DELETE FROM user_project WHERE user_id = ?1 AND profile_id = ?2",
            params![id, profile],
        )?;
        for capability in &grants.capabilities {
            conn.execute(
                "INSERT INTO user_grant VALUES (?1, ?2, ?3)",
                params![id, profile, capability],
            )?;
        }
        for project in &grants.projects {
            conn.execute(
                "INSERT INTO user_project VALUES (?1, ?2, ?3)",
                params![id, profile, project],
            )?;
        }
    }
    Ok(())
}

pub(super) fn read_user(conn: &rusqlite::Connection, id: &str) -> Result<Option<OperatorUser>> {
    let user = conn
        .query_row(include_str!("../queries/read_user.sql"), [id], user_row)
        .optional()?;
    user.map(|mut user| {
        for profile in strings(
            conn,
            "SELECT profile_id FROM user_profile WHERE user_id = ?1 ORDER BY profile_id",
            [id],
        )? {
            user.grants.push(read_grants(
                conn,
                id,
                Uuid::parse_str(&profile)?,
                GrantOwner::User,
            )?);
        }
        Ok(user)
    })
    .transpose()
}
