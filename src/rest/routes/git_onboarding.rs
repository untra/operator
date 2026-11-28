use crate::rest::state::RequestState as State;
use axum::Json;

use crate::integrations::catalog::{onboardable, Vertical};
use crate::rest::dto::{
    GitOnboardingState, GitProviderOnboardingResponse, SetGitSessionEnvRequest,
    SetGitSessionEnvResponse, ValidateGitTokenRequest, ValidateGitTokenResponse,
    WriteGitConfigRequest, WriteGitConfigResponse,
};
use crate::rest::error::ApiError;
use crate::rest::state::ApiState;
use crate::services::git_onboarding::{
    self, configure_git_provider, resolve_onboarding_with_config, OnboardingStep,
};

#[utoipa::path(get, path = "/api/v1/git/config", tag = "Git", operation_id = "git_config_status",
    responses((status = 200, body = crate::rest::dto::GitStatusResponse)))]
pub async fn status(State(state): State<ApiState>) -> Json<crate::rest::dto::GitStatusResponse> {
    let config = state.config();
    let git = &config.git;
    let enabled_providers: Vec<_> = [
        ("github", git.github.enabled),
        ("gitlab", git.gitlab.enabled),
        ("forgejo", git.forgejo.enabled),
        ("gitea", git.gitea.enabled),
    ]
    .into_iter()
    .filter(|(_, enabled)| *enabled)
    .map(|(slug, _)| slug.to_owned())
    .collect();
    let provider = git
        .provider
        .map(|p| crate::types::pr::GitProvider::from(p).slug().to_owned());
    let active = provider.as_ref().or({
        if let [only] = enabled_providers.as_slice() {
            Some(only)
        } else {
            None
        }
    });
    let token_env = active.and_then(|slug| git_onboarding::token_env_for(&config, slug));
    Json(crate::rest::dto::GitStatusResponse {
        host: active
            .and_then(|slug| git_onboarding::provider_origin(&config, slug).ok())
            .map(|url| url.origin().ascii_serialization()),
        token_present: token_env
            .as_ref()
            .and_then(std::env::var_os)
            .is_some_and(|v| !v.is_empty()),
        token_env,
        provider,
        enabled_providers,
        branch_format: git.branch_format.clone(),
        use_worktrees: git.use_worktrees,
    })
}

fn provider_is_offered(provider: &str) -> bool {
    onboardable(Vertical::Git)
        .iter()
        .any(|entry| entry.slug == provider)
}

fn validate_env_name(name: &str) -> Result<(), ApiError> {
    let mut chars = name.chars();
    let valid_first = chars
        .next()
        .is_some_and(|character| character == '_' || character.is_ascii_alphabetic());
    if !valid_first || !chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
    {
        return Err(ApiError::ValidationError(format!(
            "'{name}' is not a valid environment variable name"
        )));
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/v1/git/providers",
    tag = "Git",
    operation_id = "git_providers",
    responses((status = 200, body = [GitProviderOnboardingResponse]))
)]
pub async fn providers(
    State(state): State<ApiState>,
) -> Result<Json<Vec<GitProviderOnboardingResponse>>, ApiError> {
    let config = state.config();
    tokio::task::spawn_blocking(move || {
        onboardable(Vertical::Git)
            .into_iter()
            .filter_map(|entry| {
                let step = resolve_onboarding_with_config(&config, entry.slug)?;
                let token_env = git_onboarding::token_env_for(&config, entry.slug)?;
                let command = crate::api::cli_detection::onboarding_spec_for_slug(entry.slug)?
                    .command
                    .to_string();
                let configured = git_onboarding::provider_is_configured(&config, entry.slug);
                let (state, action_url, username) = match step {
                    OnboardingStep::InstallCli { install_url, .. } => {
                        (GitOnboardingState::CliMissing, install_url, None)
                    }
                    OnboardingStep::CollectToken { pat_url, .. } => {
                        (GitOnboardingState::TokenRequired, pat_url, None)
                    }
                    OnboardingStep::AutoConfigured { username, .. } => (
                        GitOnboardingState::Authenticated,
                        entry.docs_url().unwrap_or_default(),
                        Some(username),
                    ),
                };
                Some(GitProviderOnboardingResponse {
                    host: git_onboarding::provider_origin(&config, entry.slug)
                        .ok()?
                        .origin()
                        .ascii_serialization(),
                    slug: entry.slug.to_string(),
                    label: entry.label.to_string(),
                    docs_url: entry.docs_url().unwrap_or_default(),
                    configured,
                    command,
                    token_env,
                    state,
                    action_url,
                    username,
                })
            })
            .collect()
    })
    .await
    .map(Json)
    .map_err(|error| ApiError::InternalError(format!("Git detection task failed: {error}")))
}

#[utoipa::path(
    post,
    path = "/api/v1/git/validate",
    tag = "Git",
    operation_id = "git_validate",
    request_body = ValidateGitTokenRequest,
    responses((status = 200, body = ValidateGitTokenResponse))
)]
pub async fn validate(
    State(state): State<ApiState>,
    Json(request): Json<ValidateGitTokenRequest>,
) -> Result<Json<ValidateGitTokenResponse>, ApiError> {
    if !provider_is_offered(&request.provider) {
        return Err(ApiError::ValidationError(format!(
            "Git provider '{}' is not available for onboarding",
            request.provider
        )));
    }
    let config = state.config();
    let provider = request.provider;
    let token = request.token;
    let result = tokio::task::spawn_blocking(move || {
        git_onboarding::validate_token_with_config(&config, &provider, &token)
    })
    .await
    .map_err(|error| ApiError::InternalError(format!("Git validation task failed: {error}")))?;
    Ok(Json(match result {
        Ok(username) => ValidateGitTokenResponse {
            valid: true,
            username: Some(username),
            error: None,
        },
        Err(error) => ValidateGitTokenResponse {
            valid: false,
            username: None,
            error: Some(error.to_string()),
        },
    }))
}

#[utoipa::path(
    put,
    path = "/api/v1/git/config",
    tag = "Git",
    operation_id = "git_write_config",
    request_body = WriteGitConfigRequest,
    responses((status = 200, body = WriteGitConfigResponse))
)]
pub async fn write_config(
    State(state): State<ApiState>,
    Json(request): Json<WriteGitConfigRequest>,
) -> Result<Json<WriteGitConfigResponse>, ApiError> {
    if !provider_is_offered(&request.provider) {
        return Err(ApiError::ValidationError(format!(
            "Git provider '{}' is not available for onboarding",
            request.provider
        )));
    }
    validate_env_name(&request.token_env)?;

    let mut detection_config = (*state.config()).clone();
    let host = request.host;
    if request.token.is_some()
        && (host.is_none()
            || git_onboarding::token_env_for(&detection_config, &request.provider).as_deref()
                != Some(request.token_env.as_str()))
    {
        return Err(ApiError::ValidationError(
            "Use the configured provider token variable and an explicit host".into(),
        ));
    }
    if let Some(host) = &host {
        git_onboarding::set_provider_host(&mut detection_config, &request.provider, host)
            .map_err(|error| ApiError::ValidationError(error.to_string()))?;
    }
    let detection_provider = request.provider.clone();
    let native = host.is_some();
    let adopted = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        if let Some(token) = request.token {
            let username = git_onboarding::validate_token_with_config(
                &detection_config,
                &detection_provider,
                &token,
            )
            .map_err(|error| ApiError::ValidationError(error.to_string()))?;
            return Ok(Some((username, token)));
        }
        match resolve_onboarding_with_config(&detection_config, &detection_provider) {
            Some(OnboardingStep::AutoConfigured {
                username, token, ..
            }) => Ok(Some((username, token))),
            _ if native => Err(ApiError::ValidationError(
                "Provider authentication required".into(),
            )),
            _ => Ok(None),
        }
    })
    .await
    .map_err(|error| ApiError::InternalError(format!("Git detection task failed: {error}")))??;
    let (username, token) = adopted.unzip();
    let provider = request.provider;
    let token_env = request.token_env;

    let response = state
        .mutate_config(move |config| {
            if let Some(host) = host {
                git_onboarding::set_provider_host(config, &provider, &host)
                    .map_err(|error| ApiError::ValidationError(error.to_string()))?;
            }
            configure_git_provider(config, &provider, &token_env)
                .map_err(|error| ApiError::ValidationError(error.to_string()))?;
            Ok(WriteGitConfigResponse {
                provider,
                shell_export_block: git_onboarding::shell_export_block(&token_env),
                token_env,
                username,
            })
        })
        .await?;
    if let Some(token) = token {
        std::env::set_var(&response.token_env, token);
    }
    Ok(Json(response))
}

#[utoipa::path(
    post,
    path = "/api/v1/git/session-env",
    tag = "Git",
    operation_id = "git_set_session_env",
    request_body = SetGitSessionEnvRequest,
    responses((status = 200, body = SetGitSessionEnvResponse))
)]
pub async fn set_session_env(
    State(state): State<ApiState>,
    Json(request): Json<SetGitSessionEnvRequest>,
) -> Result<Json<SetGitSessionEnvResponse>, ApiError> {
    if !provider_is_offered(&request.provider) {
        return Err(ApiError::ValidationError(format!(
            "Git provider '{}' is not available for onboarding",
            request.provider
        )));
    }
    let token_env = git_onboarding::token_env_for(&state.config(), &request.provider)
        .ok_or_else(|| ApiError::ValidationError("Unsupported git provider".to_string()))?;
    validate_env_name(&token_env)?;
    tokio::task::spawn_blocking({
        let token_env = token_env.clone();
        move || std::env::set_var(token_env, request.token)
    })
    .await
    .map_err(|error| ApiError::InternalError(format!("Git environment task failed: {error}")))?;
    Ok(Json(SetGitSessionEnvResponse {
        shell_export_block: git_onboarding::shell_export_block(&token_env),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_native_git_write_rejects_invalid_host_without_changing_provider() {
        let config = crate::config::Config::default();
        let old = config.git.provider;
        let state = ApiState::new(config, std::path::PathBuf::from("/tmp/test-git"));
        let request = WriteGitConfigRequest {
            provider: "forgejo".into(),
            host: Some("http://wrong.example".into()),
            token_env: "FORGEJO_TOKEN".into(),
            token: Some("candidate".into()),
        };
        assert!(write_config(State(state.clone()), Json(request))
            .await
            .is_err());
        assert_eq!(state.config().git.provider, old);
    }

    #[tokio::test]
    async fn test_git_status_uses_legacy_forge_and_custom_token_variable() {
        let mut config = crate::config::Config::default();
        config.git.provider = None;
        config.git.github.enabled = false;
        config.git.forgejo.enabled = true;
        config.git.forgejo.host = Some("https://forge.example".into());
        config.git.forgejo.token_env = "OPERATOR_TEST_FORGE_STATUS".into();
        let state = ApiState::new(config, std::path::PathBuf::from("/tmp/test-git"));
        let Json(row) = status(State(state)).await;
        assert_eq!(row.enabled_providers, ["forgejo"]);
        assert_eq!(row.host.as_deref(), Some("https://forge.example"));
        assert_eq!(row.token_env.as_deref(), Some("OPERATOR_TEST_FORGE_STATUS"));
    }

    #[test]
    fn test_validate_env_name_rejects_shell_syntax() {
        assert!(validate_env_name("TOKEN;echo").is_err());
        assert!(validate_env_name("9TOKEN").is_err());
        assert!(validate_env_name("TOKEN_NAME").is_ok());
    }

    #[tokio::test]
    async fn test_git_provider_set_matches_catalog() {
        let offered: Vec<_> = onboardable(Vertical::Git)
            .into_iter()
            .map(|entry| entry.slug)
            .collect();
        let state = ApiState::new(
            crate::config::Config::default(),
            std::path::PathBuf::from("/tmp/test-git-providers"),
        );
        let Json(rows) = providers(State(state)).await.unwrap();
        assert_eq!(
            rows.iter().map(|row| row.slug.as_str()).collect::<Vec<_>>(),
            offered
        );
    }
}
