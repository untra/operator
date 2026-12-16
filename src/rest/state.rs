//! API state management for the REST server.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use std::sync::RwLock as StdRwLock;

use tokio::sync::{Mutex, RwLock};

const PHASE_RUNNING: u8 = 0;
const PHASE_DRAINING: u8 = 1;
const PHASE_STOPPING: u8 = 2;
type LiveConfig = StdRwLock<Arc<Config>>;

use crate::api::kanban_sync::KanbanBidirectionalSync;
use crate::auth::store::AuthStore;
use crate::auth::tokens::SigningKey;
use crate::config::Config;
use crate::issuetypes::IssueTypeRegistry;
use crate::rest::error::ApiError;
use crate::startup::templates::load_active_registry;

/// Shared state for the REST API
#[derive(Clone)]
pub struct ApiState {
    pub(crate) attachments: Arc<Mutex<crate::rest::routes::terminal_attach::AttachRegistry>>,
    pub authorization: Option<Arc<crate::auth::identity::UserAuthority>>,
    /// Issue type registry (thread-safe read-write access)
    pub registry: Arc<RwLock<IssueTypeRegistry>>,
    /// Live application configuration.
    config: Arc<LiveConfig>,
    /// Serializes read-modify-write configuration updates.
    config_update: Arc<Mutex<()>>,
    /// Path to tickets directory for persistence
    pub tickets_path: PathBuf,
    /// Active MCP SSE sessions, each bound to the principal that opened it.
    pub mcp_sessions: Arc<Mutex<HashMap<String, McpSession>>>,
    /// Whether the MCP SSE transport is mounted; fixed when the router is built.
    pub mcp_http_mounted: bool,
    /// Bidirectional kanban sync service (present only when at least one project has
    /// `bidirectional: true` in its sync config).
    pub kanban_sync: Option<Arc<KanbanBidirectionalSync>>,
    /// Authentication store and signing key.
    pub auth: Arc<AuthContext>,
    /// Live endpoint uplinks.
    pub endpoints: Arc<crate::endpoint::registry::EndpointRegistry>,
    /// OTLP ingest pipeline, built on first use so a disabled deployment pays nothing.
    telemetry: Arc<OnceLock<Arc<crate::telemetry::TelemetryHub>>>,
    lifecycle: Arc<LifecycleState>,
}

struct LifecycleState {
    configs: StdRwLock<Vec<std::sync::Weak<LiveConfig>>>,
    idle: tokio::sync::Notify,
    phase: AtomicU8,
    in_flight: AtomicUsize,
}

impl LifecycleState {
    fn release_operation(&self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.idle.notify_waiters();
    }
}

pub struct OperationPermit {
    lifecycle: Arc<LifecycleState>,
}

impl Drop for OperationPermit {
    fn drop(&mut self) {
        self.lifecycle.release_operation();
    }
}

/// An open MCP SSE session.
///
/// The principal is captured when the stream is established and re-checked on
/// every message: the session id alone is a bearer credential, and binding it
/// to an identity means a leaked id cannot be used by anyone else.
pub struct McpSession {
    /// Display identifier for observers, unrelated to the session credential.
    pub observation_id: String,
    /// Channel that relays JSON-RPC responses back over the SSE stream.
    pub tx: tokio::sync::mpsc::Sender<String>,
    /// Who opened the stream.
    pub subject: String,
    pub credential_id: Option<String>,
    pub authority_grants: Option<crate::auth::identity::PermissionGrant>,
    /// The client completed the `initialize` / `notifications/initialized` handshake.
    pub initialized: bool,
    /// The client sent an `initialize` request.
    pub initialize_received: bool,
    /// Operator's own connection check, hidden from client listings.
    pub diagnostic: bool,
    /// `clientInfo.name` from `initialize`, truncated.
    pub client_name: Option<String>,
    /// `clientInfo.version` from `initialize`, truncated.
    pub client_version: Option<String>,
    pub connected_at: chrono::DateTime<chrono::Utc>,
    pub last_activity_at: chrono::DateTime<chrono::Utc>,
}

impl McpSession {
    /// An initialized, non-diagnostic client whose stream is still open.
    pub fn is_connected_client(&self) -> bool {
        self.initialized && !self.diagnostic && !self.tx.is_closed()
    }
}

/// Authentication state shared by every surface.
pub struct AuthContext {
    pub deployment_mode: crate::config::DeploymentMode,
    /// The credential database.
    pub store: AuthStore,
    /// Active token signing key.
    pub signing_key: SigningKey,
    /// The local-unlock token, when the server is bound to loopback.
    pub local_token: Option<String>,
}

impl AuthContext {
    pub(crate) fn validate_listener(
        config: &Config,
        mode: crate::config::DeploymentMode,
    ) -> anyhow::Result<()> {
        config.rest_api.validate_deployment()?;
        anyhow::ensure!(
            mode == config.rest_api.deployment_mode,
            "Restart Operator to change deployment mode"
        );
        if mode == crate::config::DeploymentMode::Hosted {
            crate::licensing::require_premium(
                config,
                crate::licensing::PremiumFeature::HostedServer,
            )?;
        }
        Ok(())
    }

    pub fn initialize(config: &Config) -> anyhow::Result<Self> {
        use crate::config::DeploymentMode;
        Self::validate_listener(config, config.rest_api.deployment_mode)?;
        let deployment_mode = config.rest_api.deployment_mode;
        let state_path = config.auth_state_path();
        let store = AuthStore::open(&state_path)?;
        if deployment_mode == DeploymentMode::Hosted {
            anyhow::ensure!(
                store.has_hosted_administrator()?,
                "provision a hosted OIDC administrator on the server before startup"
            );
        }
        let signing_key = store.load_or_create_signing_key()?;

        let local_token = if deployment_mode == DeploymentMode::Local {
            Some(crate::auth::local::issue(&state_path)?)
        } else {
            // Leaving a stale token behind would hand a local credential to a
            // publicly bound server.
            crate::auth::local::revoke(&state_path);
            None
        };

        Ok(Self {
            deployment_mode,
            store,
            signing_key,
            local_token,
        })
    }
}

impl ApiState {
    pub(crate) fn inherit_runtime(&mut self, primary: &Self) {
        self.lifecycle = Arc::clone(&primary.lifecycle);
        self.endpoints = Arc::clone(&primary.endpoints);
        self.lifecycle
            .configs
            .write()
            .expect("runtime configurations poisoned")
            .push(Arc::downgrade(&self.config));
    }

    pub(crate) fn runtime_configs(&self) -> Vec<Arc<Config>> {
        self.lifecycle
            .configs
            .read()
            .expect("runtime configurations poisoned")
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .map(|config| Arc::clone(&config.read().expect("configuration poisoned")))
            .collect()
    }
    /// Create new API state from config
    ///
    /// Loading priority:
    /// 1. Try to load from .tickets/templates/ directory (new collection-scoped structure)
    /// 2. If empty, initialize default templates from embedded files
    /// 3. Fallback to embedded builtins if filesystem loading fails
    pub fn try_new(mut config: Config, tickets_path: PathBuf) -> anyhow::Result<Self> {
        config.acquire_ownership()?;
        let mut auth = AuthContext::initialize(&config)?;
        auth.store.retain_ownership(config.ownership.clone());
        Self::try_with_auth(config, tickets_path, Arc::new(auth))
    }

    pub(crate) fn try_with_auth(
        mut config: Config,
        tickets_path: PathBuf,
        auth: Arc<AuthContext>,
    ) -> anyhow::Result<Self> {
        config.rest_api.deployment_mode = auth.deployment_mode;
        config.acquire_ownership()?;
        crate::startup::recovery::reconcile(&config)?;
        Ok(Self::with_auth(config, tickets_path, auth))
    }

    #[cfg(test)]
    pub fn new(config: Config, tickets_path: PathBuf) -> Self {
        Self::try_new(config, tickets_path).expect("test API state")
    }

    /// State over an in-memory auth store and a throwaway tickets directory.
    #[cfg(test)]
    pub fn in_memory(config: Config) -> Self {
        let store = AuthStore::in_memory().expect("in-memory auth store");
        let signing_key = store
            .load_or_create_signing_key()
            .expect("in-memory signing key");
        let auth = AuthContext {
            deployment_mode: config.rest_api.deployment_mode,
            store,
            signing_key,
            local_token: None,
        };
        let tickets_path = tempfile::TempDir::new()
            .expect("temporary tickets directory")
            .keep();
        Self::with_auth(config, tickets_path, Arc::new(auth))
    }

    /// Build with a caller-supplied auth context, so tests and the TUI can share
    /// one already-open store instead of racing to open the same database file.
    fn with_auth(config: Config, tickets_path: PathBuf, auth: Arc<AuthContext>) -> Self {
        // Shared loader; keeps the API's issue-type resolution identical to the CLI/TUI `workflow export` produces the same output on every surface.
        let registry =
            load_active_registry(&tickets_path, config.templates.active_collection.as_deref());

        let mcp_http_mounted = config.mcp.http_enabled;
        let config_arc = Arc::new(config);
        let kanban_sync = {
            let ks = KanbanBidirectionalSync::new(Arc::clone(&config_arc));
            if ks.has_any_bidirectional() {
                Some(Arc::new(ks))
            } else {
                None
            }
        };

        let config = Arc::new(StdRwLock::new(config_arc));
        Self {
            attachments: Arc::default(),
            authorization: None,
            registry: Arc::new(RwLock::new(registry)),
            config: Arc::clone(&config),
            config_update: Arc::new(Mutex::new(())),
            tickets_path,
            mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
            mcp_http_mounted,
            kanban_sync,
            auth,
            endpoints: Arc::default(),
            telemetry: Arc::new(OnceLock::new()),
            lifecycle: Arc::new(LifecycleState {
                configs: StdRwLock::new(vec![Arc::downgrade(&config)]),
                idle: tokio::sync::Notify::new(),
                phase: AtomicU8::new(PHASE_RUNNING),
                in_flight: AtomicUsize::new(0),
            }),
        }
    }

    pub fn is_accepting_launches(&self) -> bool {
        self.lifecycle.phase.load(Ordering::Acquire) == PHASE_RUNNING
    }

    pub fn is_draining(&self) -> bool {
        self.lifecycle.phase.load(Ordering::Acquire) != PHASE_RUNNING
    }

    pub fn is_stopping(&self) -> bool {
        self.lifecycle.phase.load(Ordering::Acquire) == PHASE_STOPPING
    }

    pub fn begin_launch(&self) -> Result<OperationPermit, ApiError> {
        if !self.is_accepting_launches() {
            return Err(ApiError::Unavailable(
                "Operator is draining and is not accepting new launches".to_string(),
            ));
        }
        self.lifecycle.in_flight.fetch_add(1, Ordering::AcqRel);
        if !self.is_accepting_launches() {
            self.lifecycle.release_operation();
            return Err(ApiError::Unavailable(
                "Operator is draining and is not accepting new launches".to_string(),
            ));
        }
        Ok(OperationPermit {
            lifecycle: Arc::clone(&self.lifecycle),
        })
    }

    pub fn begin_callback(&self) -> Result<OperationPermit, ApiError> {
        if self.lifecycle.phase.load(Ordering::Acquire) == PHASE_STOPPING {
            return Err(ApiError::Unavailable(
                "Operator is stopping and cannot accept more completion callbacks".to_string(),
            ));
        }
        self.lifecycle.in_flight.fetch_add(1, Ordering::AcqRel);
        if self.lifecycle.phase.load(Ordering::Acquire) == PHASE_STOPPING {
            self.lifecycle.release_operation();
            return Err(ApiError::Unavailable(
                "Operator is stopping and cannot accept more completion callbacks".to_string(),
            ));
        }
        Ok(OperationPermit {
            lifecycle: Arc::clone(&self.lifecycle),
        })
    }

    pub fn start_draining(&self) -> bool {
        self.lifecycle
            .phase
            .compare_exchange(
                PHASE_RUNNING,
                PHASE_DRAINING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub fn start_stopping(&self) {
        self.endpoints.shutdown();
        self.lifecycle
            .phase
            .store(PHASE_STOPPING, Ordering::Release);
    }

    pub fn in_flight_operations(&self) -> usize {
        self.lifecycle.in_flight.load(Ordering::Acquire)
    }

    pub(crate) async fn wait_until_idle(&self) {
        loop {
            let idle = self.lifecycle.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.in_flight_operations() == 0 {
                return;
            }
            idle.await;
        }
    }

    /// A snapshot of the live configuration.
    ///
    /// Clones the inner `Arc` so a handler reads a consistent view for the duration of a request.
    pub fn config(&self) -> Arc<Config> {
        match self.config.read() {
            Ok(guard) => Arc::clone(&guard),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }

    /// Replace the live configuration after a successful write to disk.
    ///
    /// This is the other half of fixing the stale-snapshot bug: writing
    /// `config.toml` without calling this leaves every handler reading the
    /// values the process started with.
    pub fn replace_config(&self, mut config: Config) -> Result<(), ApiError> {
        self.check_deployment_mode(&config)?;
        if let Some(ownership) = &self.config().ownership {
            ownership
                .validate(&config)
                .map_err(|error| ApiError::Conflict(error.to_string()))?;
            config.ownership = Some(Arc::clone(ownership));
        }
        let next = Arc::new(config);
        match self.config.write() {
            Ok(mut guard) => *guard = next,
            Err(poisoned) => *poisoned.into_inner() = next,
        }
        Ok(())
    }

    fn check_deployment_mode(&self, config: &Config) -> Result<(), ApiError> {
        if config.rest_api.deployment_mode != self.auth.deployment_mode {
            return Err(ApiError::Conflict(
                "Deployment mode changes require a server restart".into(),
            ));
        }
        Ok(())
    }

    /// Mutate and persist the latest live configuration as one serialized operation.
    pub async fn mutate_config<T>(
        &self,
        mutate: impl FnOnce(&mut Config) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let _permit = self.begin_launch()?;
        let _guard = self.config_update.lock().await;
        let mut config = (*self.config()).clone();
        let result = mutate(&mut config)?;
        self.check_deployment_mode(&config)?;
        if let Some(ownership) = &config.ownership {
            ownership
                .validate(&config)
                .map_err(|error| ApiError::Conflict(error.to_string()))?;
        }
        config
            .save()
            .map_err(|error| ApiError::InternalError(format!("Failed to save config: {error}")))?;
        self.replace_config(config)?;
        Ok(result)
    }

    /// The telemetry hub when telemetry is enabled in the live configuration.
    ///
    /// Policies and capacities are taken from the configuration at first use.
    pub fn telemetry(&self) -> Result<Option<Arc<crate::telemetry::TelemetryHub>>, ApiError> {
        let config = self.config();
        if !config.telemetry.enabled {
            return Ok(None);
        }
        if let Some(hub) = self.telemetry.get() {
            return Ok(Some(Arc::clone(hub)));
        }
        let key = self
            .auth
            .store
            .load_or_create_telemetry_key()
            .map_err(|e| {
                ApiError::InternalError(format!("loading the telemetry installation key: {e}"))
            })?;
        let hub = crate::telemetry::TelemetryHub::new(
            &config.telemetry,
            &key,
            crate::telemetry::sink::installed(),
        )
        .map_err(|e| ApiError::InternalError(format!("building the telemetry hub: {e}")))?;
        let hub = self.telemetry.get_or_init(|| Arc::new(hub));
        crate::telemetry::metrics::attach_hub_stats(&hub.stats);
        Ok(Some(Arc::clone(hub)))
    }

    /// Get the templates directory path
    pub fn templates_path(&self) -> PathBuf {
        self.tickets_path.join("templates")
    }
}

pub struct RequestState<T>(pub T);

impl axum::extract::FromRequestParts<ApiState> for RequestState<ApiState> {
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &ApiState,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        let mut state = state.clone();
        if let Some(principal) = parts.extensions.get::<crate::auth::scope::Principal>() {
            state.authorization = principal.authority.clone().map(Arc::new);
        }
        std::future::ready(Ok(Self(state)))
    }
}

impl ApiState {
    pub fn may_access_project(&self, project: &str) -> bool {
        crate::auth::policy::project_allowed(self.authorization.as_deref(), project)
    }

    pub fn require_project(&self, project: &str) -> Result<(), ApiError> {
        if self.may_access_project(project) {
            Ok(())
        } else {
            Err(ApiError::NotFound("Resource not found".into()))
        }
    }

    pub fn project_filter(&self) -> Option<Vec<String>> {
        self.authorization
            .as_ref()
            .filter(|a| a.key_id.is_some() || !a.user.administrator)
            .map(|a| a.grants.projects.clone())
    }

    pub fn queue(&self) -> anyhow::Result<crate::queue::Queue> {
        Ok(crate::queue::Queue::new(&self.config())?.restrict_projects(self.project_filter()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_api_state_new() {
        let config = Config::default();
        let state = ApiState::new(config, PathBuf::from("/tmp/test"));

        // Registry should have builtins loaded
        let registry = state.registry.blocking_read();
        assert!(registry.type_count() >= 5); // At least builtin types
    }

    #[test]
    fn test_kanban_sync_none_when_no_bidirectional_projects() {
        // Default config has no kanban projects configured, so kanban_sync is None.
        let config = Config::default();
        let state = ApiState::new(config, PathBuf::from("/tmp/test"));
        assert!(
            state.kanban_sync.is_none(),
            "kanban_sync should be None when no bidirectional projects are configured"
        );
    }

    #[test]
    fn test_kanban_sync_some_when_bidirectional_project_configured() {
        use crate::config::{JiraConfig, KanbanConfig, ProjectSyncConfig};
        use std::collections::HashMap;

        let mut project_sync = ProjectSyncConfig {
            sync_user_id: String::new(),
            status_mapping: crate::config::KanbanStatusMapping::default(),
            collection_name: None,
            type_mappings: HashMap::new(),
            bidirectional: true,
            ticket_project: None,
            scope: None,
        };
        let _ = &mut project_sync; // suppress unused_mut if needed

        let mut projects = HashMap::new();
        projects.insert("MY-PROJECT".to_string(), project_sync);

        let jira_config = JiraConfig {
            enabled: true,
            api_key_env: "OPERATOR_JIRA_API_KEY".to_string(),
            email: "test@example.com".to_string(),
            projects,
        };

        let mut jira_map = HashMap::new();
        jira_map.insert("test.atlassian.net".to_string(), jira_config);

        let config = Config {
            kanban: KanbanConfig {
                jira: jira_map,
                ..Default::default()
            },
            ..Default::default()
        };

        let state = ApiState::new(config, PathBuf::from("/tmp/test"));
        assert!(
            state.kanban_sync.is_some(),
            "kanban_sync should be Some when at least one project has bidirectional: true"
        );
    }

    fn lifecycle_state(temp: &tempfile::TempDir) -> ApiState {
        let mut config = Config::default();
        config.paths.state = temp.path().join("state").display().to_string();
        config.paths.tickets = temp.path().join("tickets").display().to_string();
        ApiState::new(config, temp.path().join("tickets"))
    }

    /// A launch admitted moments before the drain begins must stay counted
    /// until it finishes; the drain waits for it rather than racing past.
    #[test]
    fn admitted_launch_keeps_the_drain_waiting_until_it_finishes() {
        let temp = tempfile::TempDir::new().unwrap();
        let state = lifecycle_state(&temp);

        let permit = state.begin_launch().unwrap();
        assert!(state.start_draining());
        assert_eq!(
            state.in_flight_operations(),
            1,
            "draining must not discard an already-admitted launch"
        );

        drop(permit);
        assert_eq!(state.in_flight_operations(), 0);
    }

    /// Repeated signals must not reopen admission or restart the deadline; only
    /// the first transition out of Running wins.
    #[test]
    fn repeated_drain_signals_do_not_reopen_admission() {
        let temp = tempfile::TempDir::new().unwrap();
        let state = lifecycle_state(&temp);

        assert!(state.start_draining(), "first signal starts the drain");
        assert!(
            !state.start_draining(),
            "a second signal must not restart the drain"
        );
        assert!(!state.start_draining());
        assert!(state.is_draining());
        assert!(state.begin_launch().is_err());
    }

    /// Callbacks stay open through the drain window so work in flight can report
    /// completion; only the stopping phase closes them.
    #[test]
    fn callbacks_stay_open_through_draining_and_close_on_stopping() {
        let temp = tempfile::TempDir::new().unwrap();
        let state = lifecycle_state(&temp);

        state.start_draining();
        let callback = state
            .begin_callback()
            .expect("a completion callback must still be accepted while draining");
        assert_eq!(state.in_flight_operations(), 1);
        drop(callback);

        state.start_stopping();
        assert!(matches!(
            state.begin_callback(),
            Err(ApiError::Unavailable(_))
        ));
    }

    /// Permits are counted, not boolean: concurrent launches must each be
    /// tracked, and the count must return to zero exactly.
    #[test]
    fn concurrent_permits_are_counted_independently() {
        let temp = tempfile::TempDir::new().unwrap();
        let state = lifecycle_state(&temp);

        let permits: Vec<_> = (0..5).map(|_| state.begin_launch().unwrap()).collect();
        assert_eq!(state.in_flight_operations(), 5);

        state.start_draining();
        drop(permits);
        assert_eq!(state.in_flight_operations(), 0);
    }

    /// Admission is checked again after the counter is incremented, so a drain
    /// landing between the two cannot leak an uncounted permit.
    #[test]
    fn launch_admission_under_concurrent_drain_never_leaks_a_permit() {
        let temp = tempfile::TempDir::new().unwrap();
        let state = lifecycle_state(&temp);

        std::thread::scope(|scope| {
            let drainer = {
                let state = state.clone();
                scope.spawn(move || state.start_draining())
            };
            let launchers: Vec<_> = (0..16)
                .map(|_| {
                    let state = state.clone();
                    scope.spawn(move || state.begin_launch().ok())
                })
                .collect();

            drainer.join().unwrap();
            for launcher in launchers {
                drop(launcher.join().unwrap());
            }
        });

        assert_eq!(
            state.in_flight_operations(),
            0,
            "every admitted permit must be released and every rejection must not count"
        );
        assert!(state.begin_launch().is_err());
    }

    #[test]
    fn draining_closes_launch_admission_without_losing_in_flight_tracking() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut config = Config::default();
        config.paths.state = temp.path().join("state").display().to_string();
        config.paths.tickets = temp.path().join("tickets").display().to_string();
        let state = ApiState::new(config, temp.path().join("tickets"));

        let permit = state.begin_launch().unwrap();
        assert_eq!(state.in_flight_operations(), 1);
        assert!(state.start_draining());
        assert!(matches!(
            state.begin_launch(),
            Err(ApiError::Unavailable(_))
        ));
        assert!(state.begin_callback().is_ok());
        drop(permit);
        assert_eq!(state.in_flight_operations(), 0);

        state.start_stopping();
        assert!(matches!(
            state.begin_callback(),
            Err(ApiError::Unavailable(_))
        ));
    }
}
