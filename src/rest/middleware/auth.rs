//! The authorization layer.
//!
//! One `middleware::from_fn_with_state` layer decides every request. It runs
//! over the *composed* router - the documented API routes, the Swagger UI, and
//! the config-gated MCP transport routes - so no surface can be mounted outside
//! its reach.
//!
//! The decision is: resolve a principal from the request's credentials, look up
//! what the matched route requires, and compare. A route the table does not
//! know is **denied**, because an unclassified route is a bug and failing open
//! would make it an exploitable one.

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::auth::limits::Denial;
use crate::auth::oidc_bearer::{active_connections, challenge, metadata_url};
use crate::auth::scope::{required_access, Access, Principal};
use crate::auth::store::RateLimitDecision;
use crate::auth::tokens::{Claims, AUDIENCE_API, AUDIENCE_CALLBACK, AUDIENCE_TELEMETRY};
use crate::rest::dto::auth::{PrincipalKind, Scope};
use crate::rest::error::{ApiError, Rejection};
use crate::rest::state::ApiState;

/// Name of the browser session cookie.
///
/// The `__Host-` prefix is enforced *by the browser*: it refuses the cookie
/// unless it is `Secure`, carries no `Domain`, and has `Path=/`. That makes it
/// impossible for a sibling subdomain to set or overwrite the session.
pub const SESSION_COOKIE: &str = "__Host-operator_session";

/// Header carrying the CSRF token on cookie-authenticated mutations.
pub const CSRF_HEADER: &str = "x-operator-csrf";

/// Paths served to an unauthenticated browser so it can render the login, bootstrap, and device-approval screens.
///
/// This is the whole SPA bundle, unavoidably: the dashboard uses fragment
/// routing, so `#/login` and `#/config` are indistinguishable to the server.
/// The bundle carries no workspace data or credentials; everything it displays arrives over authenticated API calls.
fn is_public_asset(path: &str) -> bool {
    !(path.starts_with("/api/")
        || path.starts_with("/swagger-ui")
        || path.starts_with("/api-docs")
        || path.starts_with(crate::telemetry::OTLP_PATH_PREFIX))
}

/// Requirement for a path that matched no route.
///
/// Swagger UI and the raw OpenAPI document are served by `SwaggerUi`, not by a
/// `routes!` entry, so they never produce a `MatchedPath` and cannot be listed
/// in `ROUTE_RULES`. They still need classifying: the spec enumerates every
/// endpoint this server exposes, which is not something to hand out
/// anonymously - but an authenticated admin should be able to open it.
fn unmatched_access(path: &str) -> Option<Access> {
    if path.starts_with("/swagger-ui") || path.starts_with("/api-docs") {
        return Some(Access::Scoped(Scope::Read));
    }
    if is_public_asset(path) {
        // The SPA bundle. See the note on `is_public_asset`.
        return Some(Access::Public);
    }
    // An unknown /api/ path: deny, so a route mounted without a rule fails
    // closed rather than silently open.
    None
}

/// Extract a cookie value from a `Cookie` header.
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|part| part.split_once('='))
        .find(|(k, _)| k.trim() == name)
        .map(|(_, v)| v.trim().to_string())
}

/// Extract a bearer token from an `Authorization` header.
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Resolve the caller's identity from whatever credential they presented.
///
/// Order matters only in that a bearer token is checked before a cookie: an
/// explicit `Authorization` header is a deliberate act, while a cookie is sent
/// ambiently by the browser.
pub async fn resolve_principal(
    state: &ApiState,
    headers: &HeaderMap,
) -> Result<Option<Principal>, ApiError> {
    if let Some(token) = bearer_token(headers) {
        // The local-unlock token is a plain opaque string, not a JWT.
        if let Some(local) = state.auth.local_token.as_deref() {
            if crate::auth::local::matches(local, &token) {
                return Ok(Some(Principal::local(crate::auth::store::ADMIN_SUBJECT)));
            }
        }

        if let Ok(claims) = state.auth.signing_key.verify(&token, AUDIENCE_API) {
            let expected_version = if claims.device_family.is_some() {
                crate::auth::tokens::DEVICE_CREDENTIAL_VERSION
            } else {
                crate::auth::tokens::CREDENTIAL_VERSION
            };
            if claims.credential_version != expected_version {
                return Ok(None);
            }
            if let Some(id) = claims.endpoint_id.clone() {
                return endpoint_principal(state, id, &claims).await;
            }
            if let Some(id) = claims.device_family.clone() {
                let profile = state.config().profile.id;
                if state.auth.deployment_mode != crate::config::DeploymentMode::Hosted
                    || claims.profile_id != Some(profile)
                {
                    return Ok(None);
                }
                let store = state.auth.store.clone();
                let authority =
                    tokio::task::spawn_blocking(move || store.device_authority(&id, profile))
                        .await
                        .map_err(|_| {
                            ApiError::Unavailable("Credential validation unavailable".into())
                        })?
                        .map_err(|_| {
                            ApiError::Unavailable("Credential storage unavailable".into())
                        })?;
                return Ok(authority.filter(|a| a.user.id == claims.sub).and_then(|a| {
                    let expires = chrono::DateTime::from_timestamp(claims.exp, 0)?;
                    Some(Principal {
                        kind: PrincipalKind::AccessToken,
                        scopes: claims.scopes(),
                        ..a.principal(expires, None)
                    })
                }));
            }
            if let Some(id) = claims.key_id.clone() {
                if state.auth.deployment_mode != crate::config::DeploymentMode::Hosted {
                    return Ok(None);
                }
                crate::licensing::require_premium(
                    &state.config(),
                    crate::licensing::PremiumFeature::ApiKeys,
                )?;
                let store = state.auth.store.clone();
                let Some((authority, expiry)) =
                    tokio::task::spawn_blocking(move || store.key_authority(&id))
                        .await
                        .map_err(|_| {
                            ApiError::Unavailable("Credential validation unavailable".into())
                        })?
                        .map_err(|_| {
                            ApiError::Unavailable("Credential storage unavailable".into())
                        })?
                else {
                    return Ok(None);
                };
                if authority.user.id != claims.sub
                    || claims.profile_id != Some(authority.grants.profile_id)
                    || authority.grants.profile_id != state.config().profile.id
                {
                    return Ok(None);
                }
                let Some(jwt_expiry) = chrono::DateTime::from_timestamp(claims.exp, 0) else {
                    return Ok(None);
                };
                if let Some(id) = &authority.key_id {
                    state.auth.store.record_key_use(id);
                }
                return Ok(Some(authority.principal(expiry.min(jwt_expiry), None)));
            }
            if state.auth.deployment_mode == crate::config::DeploymentMode::Hosted {
                return Ok(None);
            }
            return Ok(Some(Principal {
                subject: claims.sub.clone(),
                scopes: claims.scopes(),
                kind: PrincipalKind::AccessToken,
                expires_at: chrono::DateTime::from_timestamp(claims.exp, 0),
                session_id: None,
                ticket_id: None,
                step: None,
                agent_session_id: None,
                endpoint_id: None,
                authority: None,
            }));
        }

        // An agent step-completion token. It verifies under a different
        // audience, so it can never satisfy an ordinary API route; the handler
        // additionally matches its ticket/step claims against the request path.
        if let Ok(claims) = state.auth.signing_key.verify(&token, AUDIENCE_CALLBACK) {
            return Ok(agent_principal(state, claims, PrincipalKind::AgentCallback));
        }

        // An agent session's OTLP ingest token. It carries no scopes, so it
        // fails every scoped route and is accepted only by `/otlp/v1/*`.
        if let Ok(claims) = state.auth.signing_key.verify(&token, AUDIENCE_TELEMETRY) {
            return Ok(agent_principal(
                state,
                claims,
                PrincipalKind::TelemetryIngest,
            ));
        }
        if state.auth.deployment_mode != crate::config::DeploymentMode::Hosted {
            return Ok(None);
        }
        let config = state.config();
        return crate::auth::oidc_bearer::authenticate(
            &state.auth.store,
            config.rest_api.public_base_url(),
            config.profile.id,
            &token,
        )
        .await
        .map_err(|_| ApiError::Unavailable("OIDC provider unavailable".into()));
    }

    if let Some(cookie) = cookie_value(headers, SESSION_COOKIE) {
        let store = state.auth.store.clone();
        let profile = state.config().profile.id;
        let hosted = state.auth.deployment_mode == crate::config::DeploymentMode::Hosted;
        return tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let Some(principal) = store.authenticate_session(&cookie)? else {
                return Ok(None);
            };
            Ok(store
                .resolve_user_session(principal, profile)?
                .filter(|p| hosted == p.authority.is_some()))
        })
        .await
        .map_err(|_| ApiError::Unavailable("Session validation unavailable".into()))?
        .map_err(|_| ApiError::Unavailable("Credential storage unavailable".into()));
    }

    Ok(None)
}

/// A paired endpoint, re-checked against the store so revocation is immediate.
async fn endpoint_principal(
    state: &ApiState,
    endpoint_id: String,
    claims: &Claims,
) -> Result<Option<Principal>, ApiError> {
    if state.auth.deployment_mode != crate::config::DeploymentMode::Hosted {
        return Ok(None);
    }
    crate::licensing::require_premium(
        &state.config(),
        crate::licensing::PremiumFeature::RemoteTargets,
    )?;
    let profile = state.config().profile.id;
    let store = state.auth.store.clone();
    let id = endpoint_id.clone();
    let live = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        if !store
            .device_authority(&id, profile)?
            .is_some_and(|a| a.user.administrator)
        {
            return Ok(None);
        }
        store.endpoint_authority(&id)
    })
    .await
    .map_err(|_| ApiError::Unavailable("Credential validation unavailable".into()))?
    .map_err(|_| ApiError::Unavailable("Credential storage unavailable".into()))?;
    Ok(live.map(|_| Principal {
        subject: claims.sub.clone(),
        scopes: vec![],
        kind: PrincipalKind::Endpoint,
        expires_at: chrono::DateTime::from_timestamp(claims.exp, 0),
        session_id: None,
        ticket_id: None,
        step: None,
        agent_session_id: None,
        endpoint_id: Some(endpoint_id),
        authority: None,
    }))
}

/// A principal for a pinned agent token, rejected when minted for another profile.
fn agent_principal(state: &ApiState, claims: Claims, kind: PrincipalKind) -> Option<Principal> {
    let profile = state.config().profile.id;
    if claims.profile_id != Some(profile) && !(claims.profile_id.is_none() && profile.is_nil()) {
        return None;
    }
    Some(Principal {
        scopes: claims.scopes(),
        subject: claims.sub,
        kind,
        expires_at: chrono::DateTime::from_timestamp(claims.exp, 0),
        session_id: None,
        ticket_id: claims.ticket_id,
        step: claims.step,
        agent_session_id: claims.session_id,
        endpoint_id: None,
        authority: None,
    })
}

/// Whether a request method mutates.
fn is_mutation(method: &axum::http::Method) -> bool {
    !matches!(
        *method,
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    )
}

/// The `host[:port]` part of an origin, so `https://x.example:443` and a `Host`
/// header of `x.example:443` compare equal without guessing a scheme.
fn origin_authority(origin: &str) -> Option<&str> {
    origin
        .split_once("://")
        .map(|(_scheme, rest)| rest)
        .filter(|rest| !rest.is_empty())
}

/// Reject a cross-origin `Origin` on a cookie-authenticated mutation.
///
/// Belt and braces alongside `SameSite=Strict`: the cookie should never be sent
/// cross-site in the first place, but `Origin` costs nothing to check and
/// covers flows where the cookie policy is weaker than expected.
///
/// Three cases count as acceptable, and the first is easy to forget: a browser
/// sends `Origin` on a **same-origin** POST too. Checking only the configured
/// CORS allowlist therefore blocked the dashboard's own mutations, since that
/// list is empty by default - and a curl test never catches it, because curl
/// sends no `Origin` at all.
fn origin_is_acceptable(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        // No Origin header: not a browser cross-site request.
        return true;
    };

    // Same-origin: the Origin's authority matches the Host being addressed.
    if let (Some(origin_authority), Some(host)) = (
        origin_authority(origin),
        headers.get(header::HOST).and_then(|v| v.to_str().ok()),
    ) {
        if origin_authority.eq_ignore_ascii_case(host) {
            return true;
        }
    }

    // Explicitly configured cross-origin caller.
    allowed.iter().any(|a| a == origin)
}

/// The authorization layer.
///
/// A `401` on an API path names the protected-resource metadata when OIDC discovery is active.
pub async fn authorize(State(state): State<ApiState>, request: Request, next: Next) -> Response {
    if state.is_stopping() {
        return (StatusCode::SERVICE_UNAVAILABLE, "Operator is stopping").into_response();
    }
    let api = request.uri().path().starts_with("/api/");
    let mut response = decide(state.clone(), request, next).await.into_response();
    if api && response.status() == StatusCode::UNAUTHORIZED {
        if let Some(value) = discovery_url(&state)
            .await
            .and_then(|url| HeaderValue::from_str(&challenge(Some(&url))).ok())
        {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, value);
        }
    }
    response
}

/// The metadata URL, when a public URL and an enabled OIDC connection exist.
pub async fn discovery_url(state: &ApiState) -> Option<String> {
    if state.auth.deployment_mode != crate::config::DeploymentMode::Hosted {
        return None;
    }
    let public = state.config().rest_api.public_base_url()?;
    let store = state.auth.store.clone();
    let conns = tokio::task::spawn_blocking(move || store.oidc_connections())
        .await
        .ok()?
        .ok()?;
    (!active_connections(Some(&public), conns).is_empty()).then(|| metadata_url(&public))
}

async fn decide(state: ApiState, request: Request, next: Next) -> Result<Response, Rejection> {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let headers = request.headers().clone();
    if state.auth.deployment_mode == crate::config::DeploymentMode::Hosted
        && method == axum::http::Method::POST
        && matches!(
            path.as_str(),
            "/api/v1/auth/bootstrap"
                | "/api/v1/auth/login"
                | "/api/v1/auth/forgot-password"
                | "/api/v1/auth/reset-password"
        )
    {
        return Err(ApiError::Forbidden("Hosted deployments require OIDC".into()).into());
    }

    // The route pattern axum matched (`/api/v1/tickets/{id}`), not the concrete
    // path, so the table is written once per route rather than per request.
    let matched = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str().to_string());

    // Prefer the route table. Fall back to path-based classification when the
    // table has no entry: `SwaggerUi` mounts its own wildcard route, so it does
    // produce a `MatchedPath` - just not one that can appear in `ROUTE_RULES`.
    // The fallback still denies any unclassified `/api/` path.
    let access = matched
        .as_deref()
        .and_then(|pattern| required_access(method.as_str(), pattern))
        .or_else(|| unmatched_access(&path));

    let Some(access) = access else {
        // Unknown or unclassified: deny. `tests/it/suites/route_scope_parity.rs` makes
        // this unreachable for mounted routes.
        return Err(
            ApiError::Unauthorized("this endpoint requires authentication".to_string()).into(),
        );
    };

    if path == "/api/v1/auth/token"
        || (path.starts_with("/api/") && headers.contains_key(header::AUTHORIZATION))
    {
        let peer = request
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map_or_else(|| "unknown".to_string(), |peer| peer.ip().to_string());
        let (bucket, limit) = if path == "/api/v1/auth/token" {
            ("exchange", crate::auth::limits::EXCHANGES_PER_MINUTE)
        } else {
            ("authentication", crate::auth::limits::REQUESTS_PER_OWNER)
        };
        if let Err(retry) = state
            .auth
            .store
            .limits
            .check(&[(format!("{bucket}:{peer}"), limit)])
        {
            return Err(rate_limited(retry).into());
        }
    }

    let required = match access {
        Access::Public => {
            let mut response = next.run(request).await;
            if path.starts_with("/api/v1/auth/") {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
            }
            return Ok(response);
        }
        Access::Scoped(scope) => Some(scope),
        Access::TelemetryIngest | Access::Endpoint => None,
    };

    let Some(principal) = resolve_principal(&state, &headers).await? else {
        state
            .auth
            .store
            .limits
            .record_denial(Denial::Authentication);
        return Err(ApiError::Unauthorized("no valid credential was presented".to_string()).into());
    };

    if crate::auth::policy::browser_identity_route(&path)
        && principal.kind != PrincipalKind::Session
    {
        state.auth.store.limits.record_denial(Denial::Authorization);
        return Err(ApiError::Forbidden("Use an authenticated browser session".into()).into());
    }

    if let Some(authority) = principal.authority.as_ref() {
        if let Some(id) = authority.key_id.as_ref() {
            if let Err(retry) = state.auth.store.limits.check(&[
                (format!("key:{id}"), crate::auth::limits::REQUESTS_PER_KEY),
                (
                    format!("owner:{}", authority.user.id),
                    crate::auth::limits::REQUESTS_PER_OWNER,
                ),
            ]) {
                return Err(rate_limited(retry).into());
            }
        }
    }

    if access == Access::Endpoint {
        if !principal.is_paired_endpoint() {
            state.auth.store.limits.record_denial(Denial::Authorization);
            return Err(ApiError::Forbidden(
                "this endpoint requires a paired endpoint credential".to_string(),
            )
            .into());
        }
        let mut request = request;
        request.extensions_mut().insert(principal);
        return Ok(next.run(request).await);
    }

    let Some(required) = required else {
        if !principal.may_ingest_telemetry() {
            return Err(ApiError::Forbidden(
                "OTLP ingest requires an agent ingest token or an admin credential".to_string(),
            )
            .into_response()
            .into());
        }
        let mut request = request;
        request.extensions_mut().insert(principal);
        return Ok(next.run(request).await);
    };

    if let Some(authority) = principal.authority.as_ref() {
        if authority.device_family.is_some() && !principal.scopes.contains(&required) {
            return Err(ApiError::Forbidden("Device did not request this scope".into()).into());
        }
        crate::auth::policy::AuthorizationContext {
            authority,
            profile_id: state.config().profile.id,
        }
        .authorize(method.as_str(), matched.as_deref().unwrap_or(&path))
        .inspect_err(|_| state.auth.store.limits.record_denial(Denial::Authorization))?;
    } else if !principal.has_scope(required) {
        state.auth.store.limits.record_denial(Denial::Authorization);
        return Err(
            ApiError::Forbidden(format!("this endpoint requires the `{required}` scope")).into(),
        );
    }

    // A cookie is sent automatically by the browser, so a cookie-authenticated
    // mutation needs proof the request was intended. A bearer token is never
    // sent ambiently, so it needs no such proof.
    if principal.kind == PrincipalKind::Session && is_mutation(&method) {
        let config = state.config();
        if !origin_is_acceptable(&headers, &config.rest_api.cors_origins) {
            return Err(ApiError::CsrfFailed("request Origin is not allowed".to_string()).into());
        }

        let Some(session_id) = principal.session_id.clone() else {
            return Err(ApiError::CsrfFailed("session is not identifiable".to_string()).into());
        };
        let Some(csrf) = headers
            .get(CSRF_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
        else {
            return Err(ApiError::CsrfFailed(format!(
                "cookie-authenticated mutations require the `{CSRF_HEADER}` header"
            ))
            .into());
        };

        let store = state.auth.store.clone();
        let ok = tokio::task::spawn_blocking(move || store.verify_csrf(&session_id, &csrf))
            .await
            .map_err(|_| ApiError::InternalError("CSRF verification task failed".to_string()))?
            .unwrap_or(false);
        if !ok {
            return Err(ApiError::CsrfFailed("CSRF token is invalid".to_string()).into());
        }
    }

    let mut request = request;
    request.extensions_mut().insert(principal);
    let mut response = next.run(request).await;
    if path.starts_with("/api/v1/auth/") {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    Ok(response)
}

/// Apply persisted backoff to a credential-issuing endpoint.
///
/// Returns the `Retry-After` response when the caller must wait.
pub async fn enforce_backoff(state: &ApiState, bucket: &str) -> Option<Response> {
    let store = state.auth.store.clone();
    let owned = bucket.to_string();
    let decision = tokio::task::spawn_blocking(move || store.check_rate_limit(&owned))
        .await
        .ok()?
        .ok()?;

    match decision {
        RateLimitDecision::Allow => None,
        RateLimitDecision::Backoff { retry_after_secs } => Some(
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, retry_after_secs.to_string())],
                axum::Json(serde_json::json!({
                    "error": "rate_limited",
                    "message": format!("too many attempts; retry in {retry_after_secs}s"),
                })),
            )
                .into_response(),
        ),
    }
}

/// Extractor for the principal the [`authorize`] layer attached.
///
/// Infallible by construction: a handler only runs after `authorize` inserted a
/// principal, or the route was public. A public route that asks for one gets
/// the anonymous fallback rather than a 500.
pub struct Authenticated(pub Principal);

impl<S> axum::extract::FromRequestParts<S> for Authenticated
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> {
        std::future::ready(Ok(Authenticated(
            parts
                .extensions
                .get::<Principal>()
                .cloned()
                .unwrap_or_else(|| Principal {
                    subject: String::new(),
                    scopes: Vec::new(),
                    kind: PrincipalKind::AccessToken,
                    expires_at: None,
                    session_id: None,
                    ticket_id: None,
                    step: None,
                    agent_session_id: None,
                    endpoint_id: None,
                    authority: None,
                }),
        )))
    }
}

fn rate_limited(seconds: u64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, seconds.to_string())],
        axum::Json(serde_json::json!({"error": "rate_limited"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    mod endpoint_tokens {
        use super::*;
        use crate::auth::scope::ROUTE_RULES;
        use crate::auth::tokens::{api_claims, endpoint_claims, ENDPOINT_CLIENT_ID};
        use crate::config::Config;

        fn state() -> (tempfile::TempDir, ApiState) {
            let dir = tempfile::tempdir().unwrap();
            let mut config = Config::default();
            config.paths.state = dir.path().to_string_lossy().into_owned();
            config.rest_api.deployment_mode = crate::config::DeploymentMode::Hosted;
            config.profile.id = uuid::Uuid::new_v4();
            crate::licensing::tests::install_test_license(&config);
            let state = ApiState::in_memory(config);
            (dir, state)
        }

        fn bearer(state: &ApiState, claims: &Claims) -> HeaderMap {
            let token = state.auth.signing_key.sign(claims).unwrap();
            headers(&[("authorization", &format!("Bearer {token}"))])
        }

        fn paired(state: &ApiState) -> String {
            let admin = crate::auth::identity::tests::device_admin(state);
            let owner = crate::auth::store::DeviceOwner {
                user_id: admin.subject,
                profile_id: state.config().profile.id,
            };
            state
                .auth
                .store
                .create_owned_endpoint_family(ENDPOINT_CLIENT_ID, Some(&owner))
                .unwrap()
                .0
        }

        #[tokio::test]
        async fn an_endpoint_token_resolves_to_its_endpoint_only() {
            let (_dir, state) = state();
            let id = paired(&state);
            let h = bearer(
                &state,
                &endpoint_claims(&id, chrono::Utc::now(), "j".into()),
            );
            let p = resolve_principal(&state, &h)
                .await
                .unwrap()
                .expect("principal");
            assert_eq!(p.kind, PrincipalKind::Endpoint);
            assert!(p.scopes.is_empty(), "{:?}", p.scopes);
            assert!(p.is_paired_endpoint());
            assert_eq!(p.endpoint_id.as_deref(), Some(id.as_str()));
        }

        #[tokio::test]
        async fn revocation_takes_effect_before_the_token_expires() {
            let (_dir, state) = state();
            let id = paired(&state);
            let h = bearer(
                &state,
                &endpoint_claims(&id, chrono::Utc::now(), "j".into()),
            );
            assert!(state.auth.store.revoke_endpoint(&id, "test").unwrap());
            assert!(resolve_principal(&state, &h).await.unwrap().is_none());
        }

        #[tokio::test]
        async fn an_unknown_endpoint_is_rejected() {
            let (_dir, state) = state();
            let h = bearer(
                &state,
                &endpoint_claims("nope", chrono::Utc::now(), "j".into()),
            );
            assert!(resolve_principal(&state, &h).await.unwrap().is_none());
        }

        #[tokio::test]
        async fn a_legacy_endpoint_scope_claim_grants_nothing() {
            let (_dir, state) = state();
            let mut claims = api_claims("admin", &[Scope::Read], chrono::Utc::now(), "j".into());
            claims.scope = "read endpoint".into();
            assert!(resolve_principal(&state, &bearer(&state, &claims))
                .await
                .unwrap()
                .is_none());
        }

        #[tokio::test]
        async fn an_endpoint_principal_satisfies_no_other_route() {
            let (_dir, state) = state();
            let id = paired(&state);
            let h = bearer(
                &state,
                &endpoint_claims(&id, chrono::Utc::now(), "j".into()),
            );
            let p = resolve_principal(&state, &h).await.unwrap().unwrap();
            for rule in ROUTE_RULES {
                match rule.access {
                    Access::Endpoint | Access::Public => {}
                    Access::Scoped(scope) => assert!(
                        !p.has_scope(scope),
                        "{} {} must deny an endpoint",
                        rule.method,
                        rule.path
                    ),
                    Access::TelemetryIngest => assert!(!p.may_ingest_telemetry()),
                }
            }
        }
    }

    #[test]
    fn test_bearer_token_parsing() {
        assert_eq!(
            bearer_token(&headers(&[("authorization", "Bearer abc123")])).as_deref(),
            Some("abc123")
        );
        // Scheme is case-insensitive per RFC 7235.
        assert_eq!(
            bearer_token(&headers(&[("authorization", "bearer abc123")])).as_deref(),
            Some("abc123")
        );
        assert!(bearer_token(&headers(&[("authorization", "Basic abc123")])).is_none());
        assert!(bearer_token(&headers(&[("authorization", "Bearer")])).is_none());
        assert!(bearer_token(&headers(&[("authorization", "Bearer ")])).is_none());
        assert!(bearer_token(&HeaderMap::new()).is_none());
    }

    #[test]
    fn test_cookie_extraction_finds_the_named_cookie_among_others() {
        let h = headers(&[(
            "cookie",
            "theme=dark; __Host-operator_session=sess-value; other=x",
        )]);
        assert_eq!(
            cookie_value(&h, SESSION_COOKIE).as_deref(),
            Some("sess-value")
        );
        assert!(cookie_value(&h, "nonexistent").is_none());
    }

    #[test]
    fn test_cookie_name_keeps_the_host_prefix() {
        // The browser enforces Secure + no Domain + Path=/ on this prefix;
        // renaming it silently drops those guarantees.
        assert_eq!(SESSION_COOKIE, "__Host-operator_session");
    }

    #[test]
    fn test_api_surfaces_are_never_treated_as_public_assets() {
        for path in [
            "/api/v1/health",
            "/api/v1/configuration",
            "/swagger-ui",
            "/swagger-ui/index.html",
            "/api-docs/openapi.json",
        ] {
            assert!(
                !is_public_asset(path),
                "{path} must not be reachable as a static asset"
            );
        }
    }

    #[test]
    fn test_spa_assets_are_public_so_the_login_screen_can_render() {
        for path in ["/", "/index.html", "/assets/index-abc123.js"] {
            assert!(is_public_asset(path));
            assert_eq!(unmatched_access(path), Some(Access::Public));
        }
    }

    #[test]
    fn test_swagger_needs_a_credential_but_is_reachable_with_one() {
        // It is served by SwaggerUi rather than a `routes!` entry, so it never
        // produces a MatchedPath and cannot live in ROUTE_RULES. Denying it
        // outright would make the API docs unusable for the admin.
        for path in [
            "/swagger-ui/",
            "/swagger-ui/index.html",
            "/api-docs/openapi.json",
        ] {
            assert_eq!(
                unmatched_access(path),
                Some(Access::Scoped(Scope::Read)),
                "{path} should require a credential but remain reachable"
            );
        }
    }

    #[test]
    fn test_an_unknown_api_path_fails_closed() {
        // A route mounted without a ROUTE_RULES entry must be denied, not
        // silently served.
        assert_eq!(unmatched_access("/api/v1/not-a-route"), None);
    }

    #[test]
    fn test_mutation_classification() {
        use axum::http::Method;
        assert!(!is_mutation(&Method::GET));
        assert!(!is_mutation(&Method::HEAD));
        assert!(!is_mutation(&Method::OPTIONS));
        assert!(is_mutation(&Method::POST));
        assert!(is_mutation(&Method::PUT));
        assert!(is_mutation(&Method::DELETE));
        assert!(is_mutation(&Method::PATCH));
    }

    #[test]
    fn test_absent_origin_is_accepted_but_a_foreign_one_is_not() {
        let allowed = vec!["https://operator.example.com".to_string()];
        // A non-browser client sends no Origin at all.
        assert!(origin_is_acceptable(&HeaderMap::new(), &allowed));
        assert!(origin_is_acceptable(
            &headers(&[("origin", "https://operator.example.com")]),
            &allowed
        ));
        assert!(!origin_is_acceptable(
            &headers(&[("origin", "https://evil.example.com")]),
            &allowed
        ));
    }

    #[test]
    fn test_same_origin_mutation_is_accepted_with_no_configured_origins() {
        // Regression: the dashboard's own POSTs were rejected because browsers
        // send `Origin` on same-origin mutations too and the default
        // `cors_origins` list is empty. curl never reproduced it - curl sends
        // no Origin header, so the check passed there.
        for (origin, host) in [
            ("http://127.0.0.1:7008", "127.0.0.1:7008"),
            ("http://localhost:7008", "localhost:7008"),
            ("https://operator.example.com", "operator.example.com"),
        ] {
            assert!(
                origin_is_acceptable(&headers(&[("origin", origin), ("host", host)]), &[]),
                "same-origin mutation from {origin} must be allowed"
            );
        }
    }

    #[test]
    fn test_a_different_host_is_still_rejected_without_configuration() {
        assert!(!origin_is_acceptable(
            &headers(&[
                ("origin", "https://evil.example.com"),
                ("host", "operator.example.com")
            ]),
            &[]
        ));
        // A port mismatch is a different origin.
        assert!(!origin_is_acceptable(
            &headers(&[
                ("origin", "http://127.0.0.1:9999"),
                ("host", "127.0.0.1:7008")
            ]),
            &[]
        ));
    }

    #[test]
    fn test_origin_authority_extraction() {
        assert_eq!(
            origin_authority("https://operator.example.com"),
            Some("operator.example.com")
        );
        assert_eq!(
            origin_authority("http://127.0.0.1:7008"),
            Some("127.0.0.1:7008")
        );
        // `null` is what a sandboxed iframe or a file:// page sends; it has no
        // authority and must not match anything.
        assert_eq!(origin_authority("null"), None);
    }
}
