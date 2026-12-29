use anyhow::{ensure, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

use super::audit::AuditAction;
use super::identity::{insert_connection, record_audit, CreateOidcConnection};
use super::store::AuthStore;

const HOST_ADMIN: &str = "host administrator";

impl AuthStore {
    pub fn has_hosted_administrator(&self) -> Result<bool> {
        self.with_conn(|conn| Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM operator_user u JOIN oidc_connection c ON u.connection_id = c.id
             WHERE u.enabled AND u.administrator AND NOT c.disabled)", [], |r| r.get(0),
        )?))
    }

    pub fn provision_hosted_admin(
        &self,
        request: &CreateOidcConnection,
        subject: &str,
        premium: bool,
    ) -> Result<String> {
        ensure!(!subject.trim().is_empty(), "OIDC subject is required");
        ensure!(
            !request.client_id.trim().is_empty() && request.client_id.len() <= 128,
            "Invalid client ID"
        );
        let issuer = request.issuer.trim();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let connection: Option<(String, bool)> = tx.query_row(
                "SELECT id, client_id = ?2 AND redirect_uri = ?3 AND client_secret_file IS ?4
                 AND provider = ?5 AND NOT disabled FROM oidc_connection WHERE issuer = ?1",
                params![issuer, request.client_id, request.redirect_uri, request.client_secret_file,
                    request.provider.as_str()], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            if !premium {
                let allowed: bool = tx.query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM oidc_connection)
                     OR (EXISTS (SELECT 1 FROM oidc_connection WHERE issuer = ?1)
                         AND NOT EXISTS (SELECT 1 FROM operator_user WHERE administrator))
                     OR EXISTS (SELECT 1 FROM operator_user WHERE issuer = ?1 AND subject = ?2
                                AND administrator AND enabled)",
                    params![issuer, subject],
                    |row| row.get(0),
                )?;
                ensure!(allowed, "Additional hosted administrators or connections require Premium");
            }
            let connection_id = match connection {
                Some((id, true)) => id,
                Some((_, false)) => anyhow::bail!("Existing OIDC connection is disabled or has different settings"),
                None => {
                    let id = Uuid::new_v4().to_string();
                    insert_connection(&tx, HOST_ADMIN, &id, request)?;
                    id
                }
            };
            let id: String = tx.query_row(
                "INSERT INTO operator_user (id, connection_id, issuer, subject, enabled, administrator, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 1, ?5) ON CONFLICT (issuer, subject) DO UPDATE
                 SET enabled = 1, administrator = 1 WHERE connection_id = excluded.connection_id RETURNING id",
                params![Uuid::new_v4().to_string(), connection_id, issuer, subject, Utc::now().timestamp()],
                |row| row.get(0),
            )?;
            record_audit(&tx, HOST_ADMIN, AuditAction::UserPermissionsChanged, &id)?;
            tx.commit()?;
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::auth::identity::{CreateOidcConnection, OidcProvider};
    use crate::auth::store::AuthStore;

    fn connection() -> CreateOidcConnection {
        CreateOidcConnection {
            provider: OidcProvider::Keycloak,
            issuer: "https://id.example/realm".into(),
            client_id: "operator".into(),
            redirect_uri: "https://operator.example/api/v1/auth/oidc/callback".into(),
            client_secret_file: None,
        }
    }

    #[test]
    fn test_hosted_startup_without_license_requires_admin() {
        use crate::rest::state::AuthContext;
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.paths.state = dir.path().display().to_string();
        config.rest_api.deployment_mode = crate::config::DeploymentMode::Hosted;
        config.rest_api.public_url = Some("https://operator.example".into());
        assert!(AuthContext::initialize(&config)
            .err()
            .unwrap()
            .to_string()
            .contains("provision"));
        let store = AuthStore::open(&config.auth_state_path()).unwrap();
        store
            .provision_hosted_admin(&connection(), "sub-1", false)
            .unwrap();
        assert!(AuthContext::initialize(&config)
            .unwrap()
            .local_token
            .is_none());
        std::fs::write(config.state_path().join("license.key"), "invalid").unwrap();
        AuthContext::initialize(&config).unwrap();
        crate::licensing::remove(&config).unwrap();
        AuthContext::initialize(&config).unwrap();
    }

    #[test]
    fn test_provision_hosted_admin_reuses_existing_connection() {
        let store = AuthStore::in_memory().unwrap();
        store.add_oidc_connection("host", &connection()).unwrap();
        let mut other = connection();
        other.issuer = "https://other.example".into();
        assert!(store
            .provision_hosted_admin(&other, "sub-1", false)
            .is_err());
        store
            .provision_hosted_admin(&connection(), "sub-1", false)
            .unwrap();
        assert!(store.has_hosted_administrator().unwrap());
        assert_eq!(store.oidc_connections().unwrap().len(), 1);
    }

    #[test]
    fn test_provision_hosted_admin_retry_preserves_identity() {
        let store = AuthStore::in_memory().unwrap();
        assert!(!store.has_hosted_administrator().unwrap());
        let first = store
            .provision_hosted_admin(&connection(), "sub-1", false)
            .unwrap();
        assert_eq!(
            first,
            store
                .provision_hosted_admin(&connection(), "sub-1", false)
                .unwrap()
        );
        assert!(store.has_hosted_administrator().unwrap());
        assert!(store
            .provision_hosted_admin(&connection(), "sub-2", false)
            .is_err());
        let mut other = connection();
        other.issuer = "https://other.example".into();
        assert!(store
            .provision_hosted_admin(&other, "sub-1", false)
            .is_err());
        let users = store.operator_users(0).unwrap();
        assert_eq!(users.len(), 1);
        assert!(users[0].enabled && users[0].administrator);
        store
            .provision_hosted_admin(&connection(), "sub-2", true)
            .unwrap();
    }

    #[test]
    fn test_provision_hosted_admin_conflicting_client_preserves_provider() {
        let store = AuthStore::in_memory().unwrap();
        store
            .provision_hosted_admin(&connection(), "sub-1", false)
            .unwrap();
        let mut other = connection();
        other.client_id = "another-client".into();
        assert!(store
            .provision_hosted_admin(&other, "sub-2", false)
            .is_err());
        assert_eq!(store.operator_users(0).unwrap().len(), 1);
    }
}
