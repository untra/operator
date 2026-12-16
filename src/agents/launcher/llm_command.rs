//! LLM command building, docker wrapping, and permission configuration

use std::fs;
use std::path::PathBuf;

/// Embedded operator status line script, deployed per-session for Claude Code.
const STATUSLINE_SCRIPT: &str =
    include_str!("../../../scripts/runtime/shell/operator-statusline.sh");

/// TEMPORARILY DISABLED: JSON schema support causes command line length issues.
/// Even when writing schemas to files (rather than inline), the --json-schema flag
/// with large schema file paths can exceed OS command line limits.
///
/// TODO: Re-enable when Claude Code supports reading schema from a config file,
/// environment variable, or stdin.
#[allow(dead_code)]
const JSON_SCHEMA_ENABLED: bool = false;

use anyhow::{Context, Result};

use crate::config::{Config, DetectedTool};
use crate::permissions::{PermissionSet, TranslatorManager};
use crate::queue::Ticket;
use crate::templates::schema::PermissionMode;

use super::step_config::{get_step_config, load_project_permissions};

/// Build the LLM command for a specific tool with optional step permissions
pub fn build_llm_command_with_permissions_for_tool(
    config: &Config,
    tool_name: &str,
    model: &str,
    session_id: &str,
    prompt_file: &std::path::Path,
    ticket: Option<&Ticket>,
    project_path: Option<&str>,
    operator_relay: Option<bool>,
) -> Result<String> {
    build_llm_command_impl(
        config,
        tool_name,
        model,
        session_id,
        prompt_file,
        ticket,
        project_path,
        operator_relay,
        &crate::llm::verify_tool_health,
    )
}

/// Injectable-verifier variant so tests don't depend on what is installed locally.
#[allow(clippy::too_many_arguments)]
fn build_llm_command_impl(
    config: &Config,
    tool_name: &str,
    model: &str,
    session_id: &str,
    prompt_file: &std::path::Path,
    ticket: Option<&Ticket>,
    project_path: Option<&str>,
    operator_relay: Option<bool>,
    verify_health: &dyn Fn(&str) -> bool,
) -> Result<String> {
    // Find the specified tool
    let tool = get_detected_tool(config, tool_name).ok_or_else(|| {
        anyhow::anyhow!(
            "LLM tool '{tool_name}' not detected. Install it or choose a different provider."
        )
    })?;

    // A recorded pass is trusted; anything else is re-verified here rather than
    // failing on a value the launching process never checked (only the TUI runs
    // startup detection - `launch`, `api`, `mcp` and `acp` do not).
    if !tool.health_ok && !verify_health(tool_name) {
        anyhow::bail!(
            "LLM tool '{tool_name}' is not launchable: its health check failed. Check the binary is installed and on PATH, or fix its detection.health_command."
        );
    }

    let model_flag = model_flag_for(tool_name, model);

    // Generate config flags from permissions
    let config_flags = if let (Some(ticket), Some(project_path)) = (ticket, project_path) {
        generate_config_flags(
            config,
            &tool.name,
            ticket,
            project_path,
            session_id,
            operator_relay,
        )?
    } else {
        String::new()
    };

    // Build command from template
    let cmd = tool
        .command_template
        .replace("{{config_flags}}", &config_flags)
        .replace("{{model_flag}}", &model_flag)
        .replace("{{model}}", model)
        .replace("{{session_id}}", session_id)
        .replace("{{prompt_file}}", &prompt_file.display().to_string());

    Ok(cmd)
}

/// Apply YOLO (auto-accept) flags to the command for the given tool
pub fn apply_yolo_flags(config: &Config, cmd: &str, tool_name: &str) -> String {
    if let Some(tool) = get_detected_tool(config, tool_name) {
        if !tool.yolo_flags.is_empty() {
            // Insert YOLO flags after the tool name
            let yolo_flags_str = tool.yolo_flags.join(" ");
            // Find the tool name in the command and insert flags after it
            if let Some(pos) = cmd.find(tool_name) {
                let insert_pos = pos + tool_name.len();
                let mut result = cmd.to_string();
                result.insert_str(insert_pos, &format!(" {yolo_flags_str}"));
                return result;
            }
        }
    }
    cmd.to_string()
}

/// Wrap an inner LLM command for a resolved execution target.
///
/// `Local` is the identity; `Docker` wraps in `docker run`. `Ssh` and `Coder`
/// are NOT command wraps - they dispatch through the remote session launch
/// path before the command pipeline, so reaching them here is a bug.
pub fn wrap_for_target(
    config: &Config,
    inner_cmd: &str,
    working_dir: &str,
    target: &crate::config::TargetDef,
    operator_env: Option<&std::collections::HashMap<String, String>>,
) -> Result<String> {
    wrap_for_target_impl(
        config,
        inner_cmd,
        working_dir,
        target,
        operator_env,
        is_containerized(),
    )
}

fn wrap_for_target_impl(
    config: &Config,
    inner_cmd: &str,
    working_dir: &str,
    target: &crate::config::TargetDef,
    operator_env: Option<&std::collections::HashMap<String, String>>,
    containerized: bool,
) -> Result<String> {
    use crate::config::TargetKind;
    match &target.kind {
        TargetKind::Local => Ok(inner_cmd.to_string()),
        TargetKind::Docker(docker_config) => {
            if containerized {
                anyhow::bail!(
                    "Refusing docker target '{}' inside a container: when Operator runs \
                     containerised, the container IS the sandbox. Use a local target, or a \
                     coder/ssh target for brokered isolation.",
                    target.name
                );
            }
            build_docker_command(config, docker_config, inner_cmd, working_dir, operator_env)
        }
        TargetKind::Ssh(_) | TargetKind::Coder(_) => anyhow::bail!(
            "internal error: target '{}' reached the command-wrap pipeline; \
             remote targets dispatch via the session launch path",
            target.name
        ),
    }
}

/// Whether Operator itself is running inside a container (docker/podman).
fn is_containerized() -> bool {
    container_signals(
        std::path::Path::new("/.dockerenv").exists(),
        std::path::Path::new("/run/.containerenv").exists(),
        std::env::var_os("KUBERNETES_SERVICE_HOST").is_some(),
    )
}

fn container_signals(docker: bool, podman: bool, kubernetes: bool) -> bool {
    docker || podman || kubernetes
}

/// Build a docker command that wraps the LLM command.
///
/// `docker_config` is the resolved target's payload (not necessarily the
/// global `launch.docker`). Values are shell-escaped where they can contain
/// hostile characters; `extra_args` are passed verbatim - users may embed
/// their own quoting.
pub fn build_docker_command(
    config: &Config,
    docker_config: &crate::config::DockerConfig,
    inner_cmd: &str,
    project_path: &str,
    operator_env: Option<&std::collections::HashMap<String, String>>,
) -> Result<String> {
    use super::prompt::{shell_escape, shell_escape_if_needed};

    if docker_config.image.is_empty() {
        anyhow::bail!(
            "Docker mode is enabled but no image is configured. \
             Set launch.docker.image in your config."
        );
    }

    let mut docker_args = vec![
        "docker".to_string(),
        "run".to_string(),
        "--rm".to_string(),
        "-it".to_string(),
        "-v".to_string(),
        shell_escape_if_needed(&format!("{}:{}:rw", project_path, docker_config.mount_path)),
        "-w".to_string(),
        shell_escape_if_needed(&docker_config.mount_path),
    ];

    // Mount the tickets tree at its host path so prompt files, per-session
    // configs, and opr8r step payloads resolve inside the container.
    let tickets_path = config.tickets_path().to_string_lossy().to_string();
    docker_args.push("-v".to_string());
    docker_args.push(shell_escape_if_needed(&format!(
        "{tickets_path}:{tickets_path}:rw"
    )));

    // Add environment variables
    for env_var in &docker_config.env_vars {
        docker_args.push("-e".to_string());
        docker_args.push(shell_escape_if_needed(env_var));
    }

    // Add extra args from config (verbatim; see docstring)
    for arg in &docker_config.extra_args {
        docker_args.push(arg.clone());
    }

    // Route the containerised opr8r's completion POST to the host-side REST
    // API. On Linux the gateway alias must be mapped explicitly - omitting it
    // produces a silent stall, not an error. Injected before operator_env so
    // an explicit caller value (e.g. a callback URL) wins (last -e wins).
    #[cfg(target_os = "linux")]
    docker_args.push("--add-host=host.docker.internal:host-gateway".to_string());
    docker_args.push("-e".to_string());
    docker_args.push(format!(
        "OPERATOR_API_URL=http://host.docker.internal:{}",
        config.rest_api.port
    ));

    docker_args.extend(["-e".into(), "OPERATOR_API_TOKEN".into()]);

    // Add operator environment variables (if provided)
    if let Some(env) = operator_env {
        for (key, value) in env {
            docker_args.push("-e".to_string());
            docker_args.push(shell_escape_if_needed(&format!("{key}={value}")));
        }
    }

    if config.telemetry.enabled && config.telemetry.ingest.inject_agent_env {
        for name in [
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_EXPORTER_OTLP_PROTOCOL",
            "OTEL_RESOURCE_ATTRIBUTES",
            "TRACEPARENT",
            "OPERATOR_OTLP_TOKEN",
            "CLAUDE_CODE_ENABLE_TELEMETRY",
            "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA",
            "CLAUDE_CODE_PROPAGATE_TRACEPARENT",
            "OTEL_TRACES_EXPORTER",
            "OTEL_METRICS_EXPORTER",
            "OTEL_LOGS_EXPORTER",
            "GEMINI_TELEMETRY_ENABLED",
            "GEMINI_TELEMETRY_TARGET",
            "GEMINI_TELEMETRY_OTLP_PROTOCOL",
            "GEMINI_TELEMETRY_LOG_PROMPTS",
        ] {
            docker_args.extend(["-e".into(), name.into()]);
        }
        let api_url = operator_env
            .and_then(|env| env.get("OPERATOR_API_URL"))
            .cloned()
            .unwrap_or_else(|| format!("http://host.docker.internal:{}", config.rest_api.port));
        for name in [
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "GEMINI_TELEMETRY_OTLP_ENDPOINT",
        ] {
            docker_args.extend([
                "-e".into(),
                shell_escape_if_needed(&format!("{name}={}/otlp", api_url.trim_end_matches('/'))),
            ]);
        }
    }

    let git_enabled =
        config.git.identity.is_some() || config.delegators.iter().any(|d| d.git.is_some());
    if git_enabled {
        docker_args.push("${OPERATOR_GIT_RUNTIME:+-v}".into());
        docker_args.push(
            "${OPERATOR_GIT_RUNTIME:+\"$OPERATOR_GIT_RUNTIME:$OPERATOR_GIT_RUNTIME:ro\"}".into(),
        );
        docker_args.extend(["-e".into(), "OPERATOR_GIT_RUNTIME".into()]);
        for name in crate::git::identity::IDENTITY_ENV_NAMES {
            docker_args.extend(["-e".into(), (*name).into()]);
        }
    }

    // Add the image
    docker_args.push(docker_config.image.clone());

    // Add the inner command. Quoted as one argument to the container's shell -
    // unquoted, every flag after the binary name would bind to $0/$1 and be
    // silently dropped.
    docker_args.push("sh".to_string());
    docker_args.push("-c".to_string());
    let inner_cmd = if git_enabled {
        crate::runtime_scripts::render(
            crate::runtime_scripts::body(include_str!(
                "../../../scripts/runtime/shell/docker-git-launch.sh"
            )),
            &[("COMMAND", inner_cmd)],
        )
    } else {
        inner_cmd.to_string()
    };
    docker_args.push(shell_escape(&inner_cmd));

    Ok(docker_args.join(" "))
}

/// Determine whether to inject the relay MCP config for this launch.
///
/// - `delegator_setting`: per-ticket override from `LaunchOptions.operator_relay`
/// - `hub_available`: whether `RELAY_HUB_SOCKET` is set in the environment
/// - `global_default`: `config.relay.auto_inject_mcp` fallback
fn resolve_relay_injection(
    delegator_setting: Option<bool>,
    hub_available: bool,
    global_default: bool,
) -> bool {
    let effective = delegator_setting.unwrap_or(global_default);
    effective && hub_available
}

/// Generate config flags for the LLM command based on step permissions
fn generate_config_flags(
    config: &Config,
    provider: &str,
    ticket: &Ticket,
    project_path: &str,
    session_id: &str,
    operator_relay: Option<bool>,
) -> Result<String> {
    // Load project permissions
    let project_perms = load_project_permissions(config, project_path)?;

    // Get step configuration from template
    let step_config = get_step_config(ticket)?;

    // Add operator-level directory permissions (.tickets/ for reading ticket files)
    let mut operator_perms = step_config.permissions.clone();
    operator_perms
        .directories
        .allow
        .push(config.tickets_path().to_string_lossy().to_string());

    // Merge permissions (additive)
    let merged = PermissionSet::merge(&project_perms, &operator_perms, &step_config.cli_args);

    // Create session directory for storing configs
    let session_dir = config
        .tickets_path()
        .join("operator")
        .join("sessions")
        .join(&ticket.id);
    fs::create_dir_all(&session_dir)
        .with_context(|| format!("Failed to create session dir: {}", session_dir.display()))?;

    // Generate config using translator
    let translator = TranslatorManager::new();
    let generated = translator.generate_config(provider, &merged, &session_dir)?;

    // Save audit info
    let audit_command = format!("Session: {}\nTicket: {}\n", session_id, ticket.id);
    TranslatorManager::save_audit_info(&session_dir, provider, &generated, &audit_command)?;

    // Build CLI flags
    let mut cli_flags = generated.cli_flags;

    // Claude-specific flags
    if provider == "claude" {
        // Add permission mode flag (if not default)
        if step_config.permission_mode != PermissionMode::Default {
            let mode_str = match step_config.permission_mode {
                PermissionMode::Default => "default",
                PermissionMode::Plan => "plan",
                PermissionMode::AcceptEdits => "acceptEdits",
                PermissionMode::Delegate => "delegate",
            };
            cli_flags.push("--permission-mode".to_string());
            cli_flags.push(mode_str.to_string());
        }

        // Add worktrees base directory to allowed directories (only if worktrees enabled)
        if config.git.use_worktrees {
            let worktrees_path = config.worktrees_path();
            cli_flags.push("--add-dir".to_string());
            cli_flags.push(worktrees_path.to_string_lossy().to_string());
        }

        // Always add the working directory (project path or worktree path) to bypass CWD trust dialog
        // Claude Code checks if the CWD is trusted, not just parent directories
        cli_flags.push("--add-dir".to_string());
        cli_flags.push(project_path.to_string());

        // Inject operator status line settings
        if let Some(settings_path) = statusline_settings_flag(&session_dir) {
            cli_flags.push("--settings".to_string());
            cli_flags.push(settings_path);
        }

        // Inject relay MCP server based on effective relay setting
        let hub_available = crate::relay::active_hub_socket().is_some();
        if resolve_relay_injection(operator_relay, hub_available, config.relay.auto_inject_mcp) {
            if let Some(config_path) = relay_mcp_config_flag(&session_dir) {
                cli_flags.push("--mcp-config".to_string());
                cli_flags.push(config_path);
            }
        }

        // Inject external MCP servers (skip reserved names and duplicates)
        let mut seen_names = std::collections::HashSet::new();
        for server in &config.mcp.external_servers {
            if !server.enabled {
                continue;
            }
            if server.name == "relay" {
                tracing::warn!("external MCP server name \"relay\" is reserved; skipping");
                continue;
            }
            if !seen_names.insert(&server.name) {
                tracing::warn!(name = %server.name, "duplicate external MCP server name; skipping");
                continue;
            }
            if let Some(config_path) = external_mcp_config_flag(&session_dir, server, project_path)
            {
                cli_flags.push("--mcp-config".to_string());
                cli_flags.push(config_path);
            }
        }

        // Add JSON schema flag for structured output (when enabled)
        // Write schema to a file to avoid shell escaping issues with inline JSON
        // Inline jsonSchema takes precedence over jsonSchemaFile
        //
        // NOTE: JSON schema support is temporarily disabled due to command line length
        // issues. See JSON_SCHEMA_ENABLED constant at the top of this file.
        if JSON_SCHEMA_ENABLED {
            if let Some(ref schema) = step_config.json_schema {
                // Write inline schema to session_dir/schema.json
                let schema_file_path = session_dir.join("schema.json");
                let schema_str = serde_json::to_string_pretty(schema)
                    .context("Failed to serialize JSON schema")?;
                fs::write(&schema_file_path, &schema_str).with_context(|| {
                    format!(
                        "Failed to write JSON schema file: {}",
                        schema_file_path.display()
                    )
                })?;
                cli_flags.push("--json-schema".to_string());
                cli_flags.push(schema_file_path.to_string_lossy().to_string());
            } else if let Some(ref schema_file) = step_config.json_schema_file {
                // Resolve path - .tickets/ paths are relative to tickets parent dir, others to project
                let schema_path = if schema_file.starts_with(".tickets/")
                    || schema_file.starts_with(".tickets\\")
                {
                    if let Some(parent) = config.tickets_path().parent() {
                        parent.join(schema_file)
                    } else {
                        PathBuf::from(project_path).join(schema_file)
                    }
                } else {
                    PathBuf::from(project_path).join(schema_file)
                };
                // Verify schema file exists, then pass the path (not content)
                if !schema_path.exists() {
                    anyhow::bail!("JSON schema file not found: {}", schema_path.display());
                }
                cli_flags.push("--json-schema".to_string());
                cli_flags.push(schema_path.to_string_lossy().to_string());
            }
        }
    }

    // Format CLI flags as a space-separated string (with trailing space if non-empty)
    if cli_flags.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("{} ", cli_flags.join(" ")))
    }
}

/// Write a per-session MCP server config JSON and return the file path.
///
/// Produces `{ "mcpServers": { "<server_name>": <entry> } }` at
/// `<session_dir>/<server_name>-mcp.json`.
fn write_mcp_server_config(
    session_dir: &std::path::Path,
    server_name: &str,
    entry: serde_json::Value,
) -> Option<String> {
    let filename = format!("{server_name}-mcp.json");
    let config_path = session_dir.join(&filename);
    let config = serde_json::json!({ "mcpServers": { (server_name): entry } });
    let content = serde_json::to_string_pretty(&config).ok()?;
    fs::write(&config_path, content).ok()?;
    Some(config_path.display().to_string())
}

/// Expand `${VAR}` patterns using the process environment.
/// Unknown variables expand to the empty string. Single-pass scan so
/// self-referencing values (e.g. `VAR=${VAR}`) don't cause infinite loops.
fn expand_env_vars(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '$' {
            if let Some(&(_, '{')) = chars.peek() {
                chars.next(); // consume '{'
                if let Some(close) = input[i + 2..].find('}') {
                    let var_name = &input[i + 2..i + 2 + close];
                    let value = std::env::var(var_name).unwrap_or_default();
                    result.push_str(&value);
                    // skip chars until after the closing '}'
                    let end_pos = i + 2 + close;
                    while let Some(&(j, _)) = chars.peek() {
                        if j > end_pos {
                            break;
                        }
                        chars.next();
                    }
                    continue;
                }
                result.push('$');
                result.push('{');
                continue;
            }
        }
        result.push(ch);
    }
    result
}

/// Resolve an external MCP server config and write it to the session dir.
/// Returns `None` if the server cannot be resolved (missing sidecar, empty command).
fn external_mcp_config_flag(
    session_dir: &std::path::Path,
    server: &crate::config::ExternalMcpServer,
    project_path: &str,
) -> Option<String> {
    if let Some(ref discover_path) = server.discover_from {
        let resolved = if discover_path.starts_with('/') {
            PathBuf::from(discover_path)
        } else {
            PathBuf::from(project_path).join(discover_path)
        };
        if resolved.exists() {
            let contents = fs::read_to_string(&resolved).ok()?;
            let sidecar: serde_json::Value = serde_json::from_str(&contents).ok()?;
            if let Some(mcp_server) = sidecar.get("mcpServer") {
                return write_mcp_server_config(session_dir, &server.name, mcp_server.clone());
            }
        }
        if server.command.is_empty() {
            return None;
        }
    }

    let command = expand_env_vars(&server.command);
    if command.is_empty() {
        return None;
    }

    let args: Vec<String> = server.args.iter().map(|a| expand_env_vars(a)).collect();
    let env: std::collections::HashMap<String, String> = server
        .env
        .iter()
        .map(|(k, v)| (k.clone(), expand_env_vars(v)))
        .collect();

    let mut entry = serde_json::json!({
        "command": command,
        "type": "stdio",
    });
    if !args.is_empty() {
        entry["args"] = serde_json::json!(args);
    }
    if !env.is_empty() {
        entry["env"] = serde_json::json!(env);
    }

    write_mcp_server_config(session_dir, &server.name, entry)
}

/// Ensure the operator status line script is deployed in the session directory.
/// Returns the absolute path to the script, or `None` on failure.
fn ensure_statusline_script(session_dir: &std::path::Path) -> Option<PathBuf> {
    let script_path = session_dir.join("operator-statusline.sh");
    if !script_path.exists() {
        fs::write(&script_path, STATUSLINE_SCRIPT).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755));
        }
    }
    Some(script_path)
}

/// Write a per-session `operator-settings.json` that configures Claude Code's
/// status line to use the operator script, and return the file path.
fn statusline_settings_flag(session_dir: &std::path::Path) -> Option<String> {
    let script_path = ensure_statusline_script(session_dir)?;
    let settings = serde_json::json!({
        "statusLine": {
            "type": "command",
            "command": script_path.display().to_string()
        }
    });
    let settings_file = session_dir.join("operator-settings.json");
    let content = serde_json::to_string_pretty(&settings).ok()?;
    fs::write(&settings_file, &content).ok()?;
    Some(settings_file.display().to_string())
}

/// Write a per-session relay MCP config and return the path for `--mcp-config`.
/// Returns `None` if the relay command cannot be located.
fn relay_mcp_config_flag(session_dir: &std::path::Path) -> Option<String> {
    let (binary, args) = locate_relay_command()?;
    relay_mcp_config_flag_with_command(session_dir, binary, args)
}

fn relay_mcp_config_flag_with_command(
    session_dir: &std::path::Path,
    binary: PathBuf,
    args: Vec<String>,
) -> Option<String> {
    let relay_entry = if args.is_empty() {
        serde_json::json!({ "command": binary.display().to_string(), "type": "stdio" })
    } else {
        serde_json::json!({ "command": binary.display().to_string(), "args": args, "type": "stdio" })
    };
    write_mcp_server_config(session_dir, "relay", relay_entry)
}

/// Locate the opr8r binary itself - alongside the running operator binary
/// first (primary: signed distribution), then on PATH. Used by the step
/// wrapper. Distinct from `locate_relay_command`, which also accepts the
/// legacy standalone relay binary.
pub(crate) fn locate_opr8r_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("opr8r");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if std::process::Command::new("which")
        .arg("opr8r")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some(PathBuf::from("opr8r"));
    }
    None
}

/// Locate the relay command, returning `(binary_path, extra_args)`.
///
/// Discovery order:
/// 1. `opr8r` alongside the running operator binary > returns `(opr8r, ["relay"])`
/// 2. `OPERATOR_RELAY` env var > returns `(path, ["relay"])` (treated as opr8r)
/// 3. `opr8r` on PATH > returns `(opr8r, ["relay"])`
/// 4. Legacy `operator-relay` standalone binary alongside operator > returns `(operator-relay, [])`
/// 5. Legacy `operator-relay` on PATH > returns `(operator-relay, [])`
fn locate_relay_command() -> Option<(PathBuf, Vec<String>)> {
    // 1. opr8r alongside the running operator binary (primary: signed distribution)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("opr8r");
            if candidate.exists() {
                return Some((candidate, vec!["relay".to_string()]));
            }
            // 4. Legacy standalone operator-relay alongside operator
            let legacy = parent.join("operator-relay");
            if legacy.exists() {
                return Some((legacy, vec![]));
            }
        }
    }
    // 2. OPERATOR_RELAY env var (user override - treated as opr8r path)
    if let Ok(path) = std::env::var("OPERATOR_RELAY") {
        let p = PathBuf::from(&path);
        if p.exists() {
            return Some((p, vec!["relay".to_string()]));
        }
    }
    // 3. opr8r on PATH
    if std::process::Command::new("which")
        .arg("opr8r")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some((PathBuf::from("opr8r"), vec!["relay".to_string()]));
    }
    // 5. Legacy operator-relay on PATH
    if std::process::Command::new("which")
        .arg("operator-relay")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some((PathBuf::from("operator-relay"), vec![]));
    }
    None
}

/// Build `{{model_flag}}` from the tool config's `arg_mapping.model`.
///
/// Falls back to `--model` only when the tool has no config (or an empty mapping),
/// so a cached DetectedTool without a JSON still produces a usable command.
fn model_flag_for(tool_name: &str, model: &str) -> String {
    let flag = crate::llm::tool_config::load_all_tool_configs()
        .into_iter()
        .find(|config| config.tool_name == tool_name)
        .map(|config| config.arg_mapping.model)
        .filter(|flag| !flag.is_empty());
    match flag.as_deref() {
        Some(flag) => format!("{flag} {model} "),
        None => format!("--model {model} "),
    }
}

/// Get the detected tool for a given provider
fn get_detected_tool<'a>(config: &'a Config, tool_name: &str) -> Option<&'a DetectedTool> {
    config
        .llm_tools
        .detected
        .iter()
        .find(|t| t.name == tool_name)
}

/// Get the model for the first available provider
pub fn get_default_model(config: &Config) -> Option<String> {
    config.llm_tools.providers.first().map(|p| p.model.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn make_test_config_with_tool(tool: DetectedTool) -> Config {
        Config {
            llm_tools: crate::config::LlmToolsConfig {
                detected: vec![tool],
                providers: vec![crate::config::LlmProvider {
                    tool: "claude".to_string(),
                    model: "sonnet".to_string(),
                    display_name: None,
                    ..Default::default()
                }],
                detection_complete: true,
                skill_directory_overrides: std::collections::HashMap::new(),
                default_tool: None,
                default_model: None,
            },
            ..Default::default()
        }
    }

    fn make_detected_tool() -> DetectedTool {
        DetectedTool {
            name: "claude".to_string(),
            path: "/usr/bin/claude".to_string(),
            version: "1.0.0".to_string(),
            min_version: Some("1.0.0".to_string()),
            version_ok: true,
            model_aliases: vec!["sonnet".to_string()],
            command_template: "claude {{config_flags}}{{model_flag}}--session-id {{session_id}} --print-prompt-path {{prompt_file}}".to_string(),
            capabilities: crate::config::ToolCapabilities {
                supports_sessions: true,
                supports_headless: true,
            },
            yolo_flags: vec!["--dangerously-skip-permissions".to_string()],
            health_ok: true,
        }
    }

    #[test]
    fn test_apply_yolo_flags_inserts_after_tool_name() {
        let tool = make_detected_tool();
        let config = make_test_config_with_tool(tool);
        let cmd = "claude --model sonnet --session-id abc123";

        let result = apply_yolo_flags(&config, cmd, "claude");

        assert!(
            result.contains("claude --dangerously-skip-permissions --model"),
            "YOLO flag should be inserted after tool name, got: {result}"
        );
    }

    #[test]
    fn test_apply_yolo_flags_multiple_flags() {
        let mut tool = make_detected_tool();
        tool.yolo_flags = vec![
            "--dangerously-skip-permissions".to_string(),
            "--no-confirm".to_string(),
        ];
        let config = make_test_config_with_tool(tool);
        let cmd = "claude --model sonnet";

        let result = apply_yolo_flags(&config, cmd, "claude");

        assert!(
            result.contains("--dangerously-skip-permissions --no-confirm"),
            "Multiple YOLO flags should be joined with spaces, got: {result}"
        );
    }

    #[test]
    fn test_apply_yolo_flags_empty_when_no_flags() {
        let mut tool = make_detected_tool();
        tool.yolo_flags = vec![];
        let config = make_test_config_with_tool(tool);
        let cmd = "claude --model sonnet";

        let result = apply_yolo_flags(&config, cmd, "claude");

        assert_eq!(
            result, cmd,
            "Command should be unchanged when no YOLO flags"
        );
    }

    #[test]
    fn test_apply_yolo_flags_unknown_tool_unchanged() {
        let tool = make_detected_tool();
        let config = make_test_config_with_tool(tool);
        let cmd = "gemini --model pro";

        let result = apply_yolo_flags(&config, cmd, "gemini");

        assert_eq!(result, cmd, "Command should be unchanged for unknown tool");
    }

    #[test]
    fn test_apply_yolo_flags_preserves_command_args() {
        let tool = make_detected_tool();
        let config = make_test_config_with_tool(tool);
        let cmd = "claude --model sonnet --session-id abc --print-prompt-path /tmp/p.md";

        let result = apply_yolo_flags(&config, cmd, "claude");

        assert!(
            result.contains("--session-id abc"),
            "Should preserve session-id arg"
        );
        assert!(
            result.contains("--print-prompt-path /tmp/p.md"),
            "Should preserve prompt-path arg"
        );
    }

    // ========================================
    // build_docker_command() tests
    // ========================================

    #[test]
    fn test_build_docker_command_basic_structure() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.launch.docker.mount_path = "/workspace".to_string();

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude --model sonnet",
            "/home/user/project",
            None,
        );

        assert!(result.is_ok());
        let cmd = result.unwrap();
        assert!(cmd.starts_with("docker run --rm -it"));
    }

    #[test]
    fn test_build_docker_command_volume_mount() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.launch.docker.mount_path = "/workspace".to_string();

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/home/user/project",
            None,
        );

        let cmd = result.unwrap();
        assert!(
            cmd.contains("-v /home/user/project:/workspace:rw"),
            "Should mount project path with :rw, got: {cmd}"
        );
    }

    #[test]
    fn test_build_docker_command_working_dir() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.launch.docker.mount_path = "/workspace".to_string();

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/home/user/project",
            None,
        );

        let cmd = result.unwrap();
        assert!(
            cmd.contains("-w /workspace"),
            "Should set working dir to mount path, got: {cmd}"
        );
    }

    #[test]
    fn test_build_docker_command_env_vars() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.launch.docker.mount_path = "/workspace".to_string();
        config.launch.docker.env_vars =
            vec!["ANTHROPIC_API_KEY".to_string(), "HOME=/root".to_string()];

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/project",
            None,
        );

        let cmd = result.unwrap();
        assert!(
            cmd.contains("-e ANTHROPIC_API_KEY"),
            "Should pass first env var, got: {cmd}"
        );
        assert!(
            cmd.contains("-e HOME=/root"),
            "Should pass second env var, got: {cmd}"
        );
    }

    #[test]
    fn test_docker_command_injects_operator_api_url() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.rest_api.port = 7008;

        let cmd = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/project",
            None,
        )
        .unwrap();

        assert!(
            cmd.contains("-e OPERATOR_API_URL=http://host.docker.internal:7008"),
            "containerised opr8r must reach the host API via the gateway, got: {cmd}"
        );
    }

    #[test]
    fn test_docker_command_adds_host_gateway_on_linux() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();

        let cmd = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/project",
            None,
        )
        .unwrap();

        #[cfg(target_os = "linux")]
        assert!(
            cmd.contains("--add-host=host.docker.internal:host-gateway"),
            "Linux docker needs the host gateway mapped explicitly, got: {cmd}"
        );
        #[cfg(not(target_os = "linux"))]
        assert!(
            !cmd.contains("--add-host=host.docker.internal"),
            "host.docker.internal is native off Linux; no --add-host, got: {cmd}"
        );
    }

    #[test]
    fn test_docker_command_caller_env_overrides_api_url() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        let mut env = std::collections::HashMap::new();
        env.insert(
            "OPERATOR_API_URL".to_string(),
            "http://callback.example:9999".to_string(),
        );

        let cmd = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/project",
            Some(&env),
        )
        .unwrap();

        let injected = cmd
            .find("OPERATOR_API_URL=http://host.docker.internal")
            .unwrap();
        let caller = cmd
            .find("OPERATOR_API_URL=http://callback.example:9999")
            .unwrap();
        assert!(
            caller > injected,
            "caller-supplied OPERATOR_API_URL must come later (docker: last -e wins): {cmd}"
        );
    }

    #[test]
    fn test_docker_telemetry_uses_callback_url_and_forwards_credentials() {
        let mut config = Config::default();
        config.launch.docker.image = "agent:latest".into();
        config.telemetry.enabled = true;
        let env = std::collections::HashMap::from([(
            "OPERATOR_API_URL".into(),
            "https://callback.example/operator/".into(),
        )]);
        let cmd = build_docker_command(
            &config,
            &config.launch.docker,
            "opr8r",
            "/project",
            Some(&env),
        )
        .unwrap();
        assert!(cmd.contains("-e OPERATOR_API_TOKEN"));
        assert!(cmd.contains("-e OPERATOR_OTLP_TOKEN"));
        assert!(cmd.contains("OTEL_EXPORTER_OTLP_ENDPOINT=https://callback.example/operator/otlp"));
        assert!(
            cmd.contains("GEMINI_TELEMETRY_OTLP_ENDPOINT=https://callback.example/operator/otlp")
        );
    }

    #[test]
    fn test_build_docker_command_extra_args() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.launch.docker.mount_path = "/workspace".to_string();
        config.launch.docker.extra_args =
            vec!["--network=host".to_string(), "--privileged".to_string()];

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/project",
            None,
        );

        let cmd = result.unwrap();
        assert!(cmd.contains("--network=host"), "Should include extra arg 1");
        assert!(cmd.contains("--privileged"), "Should include extra arg 2");
    }

    #[test]
    fn test_build_docker_command_no_image_errors() {
        let config = Config::default(); // image is empty by default

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/project",
            None,
        );

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("no image is configured"),
            "Error should mention missing image, got: {err}"
        );
    }

    #[test]
    fn test_build_docker_command_wraps_inner_cmd() {
        let mut config = Config::default();
        config.launch.docker.image = "my-claude:latest".to_string();
        config.launch.docker.mount_path = "/workspace".to_string();

        let result = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude --model sonnet",
            "/project",
            None,
        );

        let cmd = result.unwrap();
        assert!(
            cmd.contains("sh -c 'claude --model sonnet'"),
            "inner command must be quoted as ONE sh -c argument - unquoted, every \
             flag after the binary binds to $0/$1 and is silently dropped, got: {cmd}"
        );
    }

    #[test]
    fn test_build_docker_command_flags_survive_quoting() {
        let mut config = Config::default();
        config.launch.docker.image = "img:1".to_string();
        let inner = "opr8r --ticket-id=FEAT-1 -- claude --model sonnet \"$(cat /p/f.txt)\"";

        let cmd =
            build_docker_command(&config, &config.launch.docker.clone(), inner, "/proj", None)
                .unwrap();

        assert!(
            cmd.ends_with(&format!("sh -c '{inner}'")),
            "full inner command incl. flags and command substitution must survive as one \
             argument, got: {cmd}"
        );
    }

    #[test]
    fn test_build_docker_command_escapes_env_with_spaces() {
        let mut config = Config::default();
        config.launch.docker.image = "img:1".to_string();
        let mut env = std::collections::HashMap::new();
        env.insert("GREETING".to_string(), "hello world".to_string());

        let cmd = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/proj",
            Some(&env),
        )
        .unwrap();

        assert!(
            cmd.contains("-e 'GREETING=hello world'"),
            "env values with spaces must be quoted, got: {cmd}"
        );
    }

    #[test]
    fn test_build_docker_command_mounts_tickets_tree() {
        let mut config = Config::default();
        config.launch.docker.image = "img:1".to_string();

        let cmd = build_docker_command(
            &config,
            &config.launch.docker.clone(),
            "claude",
            "/proj",
            None,
        )
        .unwrap();

        let tickets = config.tickets_path().to_string_lossy().to_string();
        assert!(
            cmd.contains(&format!("{tickets}:{tickets}:rw")),
            "tickets tree must be mounted at its host path so prompts/configs/payloads \
             resolve inside the container, got: {cmd}"
        );
    }

    #[test]
    fn test_wrap_for_target_local_is_identity() {
        let config = Config::default();
        let target = crate::config::TargetDef::local();
        let cmd =
            wrap_for_target(&config, "claude --model sonnet", "/proj", &target, None).unwrap();
        assert_eq!(cmd, "claude --model sonnet");
    }

    #[test]
    fn test_wrap_for_target_ssh_is_internal_error() {
        let config = Config::default();
        let target = crate::config::TargetDef {
            name: "gpu".to_string(),
            display_name: None,
            kind: crate::config::TargetKind::Ssh(crate::config::SshTarget {
                ssh_alias: "gpu".to_string(),
                workdir: "/p".to_string(),
                ssh_config_path: None,
                remote_callback_port: None,
            }),
        };
        let err = wrap_for_target(&config, "claude", "/proj", &target, None).unwrap_err();
        assert!(err.to_string().contains("session launch path"), "{err}");
    }

    #[test]
    fn test_wrap_for_target_docker_inside_container_errors() {
        // DinD is an enforced non-goal: when Operator runs containerised, the
        // container IS the sandbox.
        let mut config = Config::default();
        config.launch.docker.image = "img:1".to_string();
        let target = crate::config::TargetDef::docker(config.launch.docker.clone());
        let err =
            wrap_for_target_impl(&config, "claude", "/proj", &target, None, true).unwrap_err();
        assert!(
            err.to_string().contains("container IS the sandbox"),
            "{err}"
        );
    }

    #[test]
    fn test_container_signals_include_kubernetes() {
        assert!(container_signals(true, false, false));
        assert!(container_signals(false, true, false));
        assert!(container_signals(false, false, true));
        assert!(!container_signals(false, false, false));
    }

    // ========================================
    // get_default_model() tests
    // ========================================

    #[test]
    fn test_get_default_model_returns_first() {
        let mut config = Config::default();
        config.llm_tools.providers = vec![crate::config::LlmProvider {
            tool: "claude".to_string(),
            model: "opus".to_string(),
            ..Default::default()
        }];

        let result = get_default_model(&config);

        assert_eq!(result, Some("opus".to_string()));
    }

    #[test]
    fn test_get_default_model_empty_returns_none() {
        let mut config = Config::default();
        config.llm_tools.providers = vec![];

        let result = get_default_model(&config);

        assert_eq!(result, None);
    }

    #[test]
    fn test_get_default_model_multiple_uses_first() {
        let mut config = Config::default();
        config.llm_tools.providers = vec![
            crate::config::LlmProvider {
                tool: "claude".to_string(),
                model: "sonnet".to_string(),
                ..Default::default()
            },
            crate::config::LlmProvider {
                tool: "gemini".to_string(),
                model: "pro".to_string(),
                ..Default::default()
            },
        ];

        let result = get_default_model(&config);

        assert_eq!(
            result,
            Some("sonnet".to_string()),
            "Should return first provider's model"
        );
    }

    // ========================================
    // build_llm_command_with_permissions_for_tool() tests
    // ========================================

    #[test]
    fn test_build_llm_command_unknown_tool_errors() {
        let config = Config::default(); // No detected tools

        let result = build_llm_command_with_permissions_for_tool(
            &config,
            "nonexistent",
            "sonnet",
            "session-123",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
        );

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not detected"),
            "Error should mention tool not detected, got: {err}"
        );
    }

    #[test]
    fn test_build_llm_command_unhealthy_tool_errors() {
        let mut tool = make_detected_tool();
        tool.health_ok = false;
        let config = make_test_config_with_tool(tool);

        let result = build_llm_command_impl(
            &config,
            "claude",
            "opus",
            "sess-abc",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
            &|_| false,
        );

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("health check"),
            "Error should mention the failed health check, got: {err}"
        );
    }

    #[test]
    fn test_build_llm_command_stale_health_revalidates() {
        // A config written before `health_ok` existed (or by a stale run) must
        // not permanently block launching a tool that is actually healthy.
        let mut tool = make_detected_tool();
        tool.health_ok = false;
        let config = make_test_config_with_tool(tool);

        let result = build_llm_command_impl(
            &config,
            "claude",
            "opus",
            "sess-abc",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
            &|_| true,
        );

        assert!(
            result.is_ok(),
            "Live verification should override a stale health_ok, got: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_build_llm_command_uses_tool_arg_mapping_for_model_flag() {
        // Codex's builtin arg_mapping.model is `-m`. A template that uses
        // {{model_flag}} must not get the hardcoded `--model` the local path
        // used to inject.
        let tool = DetectedTool {
            name: "codex".to_string(),
            path: "/usr/bin/codex".to_string(),
            version: "0.1.0".to_string(),
            min_version: None,
            version_ok: true,
            model_aliases: vec!["gpt-4o".to_string()],
            command_template: "codex {{model_flag}}exec \"$(cat {{prompt_file}})\"".to_string(),
            capabilities: crate::config::ToolCapabilities::default(),
            yolo_flags: vec![],
            health_ok: true,
        };
        let config = make_test_config_with_tool(tool);

        let cmd = build_llm_command_impl(
            &config,
            "codex",
            "gpt-4o",
            "sess-1",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
            &|_| true,
        )
        .expect("codex is detected and healthy");

        assert!(
            cmd.contains("-m gpt-4o"),
            "model flag should come from arg_mapping, got: {cmd}"
        );
        assert!(
            !cmd.contains("--model gpt-4o"),
            "must not hardcode --model, got: {cmd}"
        );
    }

    #[test]
    fn test_build_llm_command_grok_uses_dash_m_and_session_id() {
        let tool = DetectedTool {
            name: "grok".to_string(),
            path: "/usr/bin/grok".to_string(),
            version: "0.1.0".to_string(),
            min_version: None,
            version_ok: true,
            model_aliases: vec!["grok-4".to_string()],
            command_template:
                "grok {{config_flags}}{{model_flag}}--session-id {{session_id}} \"$(cat {{prompt_file}})\""
                    .to_string(),
            capabilities: crate::config::ToolCapabilities::default(),
            yolo_flags: vec!["--always-approve".to_string()],
            health_ok: true,
        };
        let config = make_test_config_with_tool(tool);
        let cmd = build_llm_command_impl(
            &config,
            "grok",
            "grok-4",
            "sess-g",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
            &|_| true,
        )
        .expect("grok is detected");
        assert!(cmd.contains("-m grok-4"), "got: {cmd}");
        assert!(cmd.contains("--session-id sess-g"), "got: {cmd}");
        assert!(cmd.starts_with("grok "), "got: {cmd}");
    }

    #[test]
    fn test_build_llm_command_agy_uses_model_and_interactive_prompt() {
        let tool = DetectedTool {
            name: "agy".to_string(),
            path: "/usr/local/bin/agy".to_string(),
            version: "1.5.27".to_string(),
            min_version: Some("1.0.0".to_string()),
            version_ok: true,
            model_aliases: vec!["gemini-4-neon-medium".to_string()],
            command_template: "agy {{config_flags}}{{model_flag}}-i \"$(cat {{prompt_file}})\""
                .to_string(),
            capabilities: crate::config::ToolCapabilities::default(),
            yolo_flags: vec!["--dangerously-skip-permissions".to_string()],
            health_ok: true,
        };
        let config = make_test_config_with_tool(tool);
        let cmd = build_llm_command_impl(
            &config,
            "agy",
            "gemini-4-neon-medium",
            "sess-a",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
            &|_| true,
        )
        .expect("agy is detected");
        assert!(cmd.starts_with("agy "), "got: {cmd}");
        assert!(cmd.contains("--model gemini-4-neon-medium "), "got: {cmd}");
        assert!(cmd.contains("-i \"$(cat /tmp/prompt.md)\""), "got: {cmd}");

        let yolo = apply_yolo_flags(&config, &cmd, "agy");
        assert!(
            yolo.starts_with("agy --dangerously-skip-permissions "),
            "got: {yolo}"
        );
    }

    #[test]
    fn test_build_llm_command_template_interpolation() {
        let tool = make_detected_tool();
        let config = make_test_config_with_tool(tool);

        let result = build_llm_command_with_permissions_for_tool(
            &config,
            "claude",
            "opus",
            "sess-abc",
            Path::new("/tmp/prompt.md"),
            None,
            None,
            None,
        );

        assert!(result.is_ok());
        let cmd = result.unwrap();
        assert!(
            cmd.contains("--model opus"),
            "Should interpolate model, got: {cmd}"
        );
        assert!(
            cmd.contains("--session-id sess-abc"),
            "Should interpolate session_id, got: {cmd}"
        );
        assert!(
            cmd.contains("/tmp/prompt.md"),
            "Should interpolate prompt_file, got: {cmd}"
        );
    }

    #[test]
    fn test_build_llm_command_no_ticket_empty_config_flags() {
        let tool = make_detected_tool();
        let config = make_test_config_with_tool(tool);

        let result = build_llm_command_with_permissions_for_tool(
            &config,
            "claude",
            "sonnet",
            "sess-123",
            Path::new("/tmp/prompt.md"),
            None, // No ticket
            None, // No project path
            None,
        );

        assert!(result.is_ok());
        let cmd = result.unwrap();
        // When no ticket, config_flags should be empty, so command starts with "claude --model"
        assert!(
            cmd.starts_with("claude --model"),
            "Should have empty config_flags when no ticket, got: {cmd}"
        );
    }

    #[test]
    fn test_build_llm_command_model_flag_format() {
        let tool = make_detected_tool();
        let config = make_test_config_with_tool(tool);

        let result = build_llm_command_with_permissions_for_tool(
            &config,
            "claude",
            "haiku",
            "sess-xyz",
            Path::new("/tmp/p.md"),
            None,
            None,
            None,
        );

        assert!(result.is_ok());
        let cmd = result.unwrap();
        // Model flag should have trailing space per the code
        assert!(
            cmd.contains("--model haiku "),
            "Model flag should have trailing space, got: {cmd}"
        );
    }

    // ========================================
    // Step permissions tests
    // ========================================

    /// Tests for step permission handling across providers.
    /// These tests verify that stepPermissions from issuetype schemas
    /// are correctly translated to provider-specific CLI args and configs.
    mod step_permissions {
        use crate::permissions::{
            PermissionSet, ProviderCliArgs, StepPermissions, ToolPattern, ToolPermissions,
            TranslatorManager,
        };
        use crate::templates::schema::PermissionMode;

        // ========================================
        // Claude step permission tests
        // ========================================

        #[test]
        fn test_claude_permission_mode_plan_generates_flag() {
            // Permission mode is handled in generate_config_flags, not in translator
            // This test verifies the permission mode string mapping
            let mode = PermissionMode::Plan;
            let mode_str = match mode {
                PermissionMode::Default => "default",
                PermissionMode::Plan => "plan",
                PermissionMode::AcceptEdits => "acceptEdits",
                PermissionMode::Delegate => "delegate",
            };
            assert_eq!(mode_str, "plan");
        }

        #[test]
        fn test_claude_permission_mode_accept_edits_generates_flag() {
            let mode = PermissionMode::AcceptEdits;
            let mode_str = match mode {
                PermissionMode::Default => "default",
                PermissionMode::Plan => "plan",
                PermissionMode::AcceptEdits => "acceptEdits",
                PermissionMode::Delegate => "delegate",
            };
            assert_eq!(mode_str, "acceptEdits");
        }

        #[test]
        fn test_claude_permission_mode_delegate_generates_flag() {
            let mode = PermissionMode::Delegate;
            let mode_str = match mode {
                PermissionMode::Default => "default",
                PermissionMode::Plan => "plan",
                PermissionMode::AcceptEdits => "acceptEdits",
                PermissionMode::Delegate => "delegate",
            };
            assert_eq!(mode_str, "delegate");
        }

        #[test]
        fn test_claude_tool_permissions_generate_correct_flags() {
            let manager = TranslatorManager::new();
            let claude = manager.get("claude").unwrap();

            let step = StepPermissions {
                tools: ToolPermissions {
                    allow: vec![
                        ToolPattern::new("Read"),
                        ToolPattern::with_pattern("Bash", "cargo:*"),
                    ],
                    deny: vec![ToolPattern::with_pattern("Bash", "rm:*")],
                },
                ..Default::default()
            };
            let permissions = PermissionSet::from_step(&step, &ProviderCliArgs::default());
            let flags = claude.generate_cli_flags(&permissions);

            // Verify allow flags
            assert!(flags.contains(&"--allowedTools".to_string()));
            assert!(flags.contains(&"Read".to_string()));
            assert!(flags.contains(&"Bash(cargo:*)".to_string()));

            // Verify deny flags
            assert!(flags.contains(&"--disallowedTools".to_string()));
            assert!(flags.contains(&"Bash(rm:*)".to_string()));
        }

        // ========================================
        // Gemini step permission tests
        // ========================================

        #[test]
        fn test_gemini_tool_mapping_correct() {
            let manager = TranslatorManager::new();
            let gemini = manager.get("gemini").unwrap();

            let step = StepPermissions {
                tools: ToolPermissions {
                    allow: vec![
                        ToolPattern::new("Bash"),
                        ToolPattern::new("Read"),
                        ToolPattern::new("Write"),
                    ],
                    ..Default::default()
                },
                ..Default::default()
            };
            let permissions = PermissionSet::from_step(&step, &ProviderCliArgs::default());
            let content = gemini
                .generate_config_content(&permissions)
                .expect("Should generate config");

            // Verify tool name mappings
            assert!(
                content.contains("ShellTool"),
                "Bash should map to ShellTool"
            );
            assert!(
                content.contains("ReadFileTool"),
                "Read should map to ReadFileTool"
            );
            assert!(
                content.contains("WriteFileTool"),
                "Write should map to WriteFileTool"
            );
        }

        #[test]
        fn test_gemini_config_dir_flag_added() {
            let manager = TranslatorManager::new();
            let gemini = manager.get("gemini").unwrap();

            // Verify Gemini uses config file
            assert!(!gemini.uses_cli_only());
            assert_eq!(gemini.config_path(), Some(".gemini/settings.json"));
        }

        // ========================================
        // Codex step permission tests
        // ========================================

        #[test]
        fn test_codex_tool_mapping_correct() {
            let manager = TranslatorManager::new();
            let codex = manager.get("codex").unwrap();

            // Codex only generates config when patterns have a pattern string
            let step = StepPermissions {
                tools: ToolPermissions {
                    allow: vec![
                        ToolPattern::with_pattern("Bash", "cargo:*"),
                        ToolPattern::with_pattern("Read", "./src/**"),
                        ToolPattern::with_pattern("Edit", "./src/**"),
                    ],
                    ..Default::default()
                },
                ..Default::default()
            };
            let permissions = PermissionSet::from_step(&step, &ProviderCliArgs::default());
            let content = codex
                .generate_config_content(&permissions)
                .expect("Should generate config");

            // Verify tool name mappings in TOML
            assert!(content.contains("exec"), "Bash should map to exec");
            assert!(
                content.contains("apply_patch"),
                "Edit should map to apply_patch"
            );
        }

        #[test]
        fn test_codex_creates_toml_config() {
            let manager = TranslatorManager::new();
            let codex = manager.get("codex").unwrap();

            // Verify Codex uses TOML config file
            assert!(!codex.uses_cli_only());
            assert_eq!(codex.config_path(), Some(".codex/config.toml"));
        }

        // ========================================
        // Cross-provider tests
        // ========================================

        #[test]
        fn test_provider_specific_cli_args_added() {
            let manager = TranslatorManager::new();

            // Test that provider-specific CLI args are available
            let cli_args = ProviderCliArgs {
                claude: vec!["--custom-claude-flag".to_string()],
                gemini: vec!["--custom-gemini-flag".to_string()],
                codex: vec!["--custom-codex-flag".to_string()],
            };

            // Verify each provider can access its CLI args
            assert_eq!(cli_args.claude, vec!["--custom-claude-flag"]);
            assert_eq!(cli_args.gemini, vec!["--custom-gemini-flag"]);
            assert_eq!(cli_args.codex, vec!["--custom-codex-flag"]);

            // Verify TranslatorManager has all three providers
            assert!(manager.get("claude").is_some());
            assert!(manager.get("gemini").is_some());
            assert!(manager.get("codex").is_some());
        }

        #[test]
        fn test_same_permissions_different_provider_output() {
            let manager = TranslatorManager::new();

            // Use patterns with pattern strings so all providers generate output
            let step = StepPermissions {
                tools: ToolPermissions {
                    allow: vec![
                        ToolPattern::with_pattern("Read", "./src/**"),
                        ToolPattern::with_pattern("Write", "./src/**"),
                    ],
                    deny: vec![ToolPattern::with_pattern("Bash", "rm:*")],
                },
                ..Default::default()
            };
            let permissions = PermissionSet::from_step(&step, &ProviderCliArgs::default());

            // Claude uses CLI flags
            let claude = manager.get("claude").unwrap();
            let claude_flags = claude.generate_cli_flags(&permissions);
            assert!(!claude_flags.is_empty(), "Claude should generate CLI flags");
            assert!(claude.uses_cli_only());

            // Gemini uses config file
            let gemini = manager.get("gemini").unwrap();
            let gemini_content = gemini.generate_config_content(&permissions);
            assert!(
                gemini_content.is_some(),
                "Gemini should generate config content"
            );
            assert!(!gemini.uses_cli_only());

            // Codex uses config file (needs pattern strings to generate content)
            let codex = manager.get("codex").unwrap();
            let codex_content = codex.generate_config_content(&permissions);
            assert!(
                codex_content.is_some(),
                "Codex should generate config content when patterns have pattern strings"
            );
            assert!(!codex.uses_cli_only());
        }

        #[test]
        fn test_permission_set_merge_additive() {
            let project_perms = StepPermissions {
                tools: ToolPermissions {
                    allow: vec![ToolPattern::new("Read")],
                    deny: vec![],
                },
                ..Default::default()
            };

            let step_perms = StepPermissions {
                tools: ToolPermissions {
                    allow: vec![ToolPattern::new("Write")],
                    deny: vec![ToolPattern::with_pattern("Bash", "rm:*")],
                },
                ..Default::default()
            };

            let merged =
                PermissionSet::merge(&project_perms, &step_perms, &ProviderCliArgs::default());

            // Verify merge is additive
            assert_eq!(
                merged.tools_allow.len(),
                2,
                "Should have 2 allowed tools after merge"
            );
            assert_eq!(
                merged.tools_deny.len(),
                1,
                "Should have 1 denied tool after merge"
            );
        }
    }

    // ========================================
    // Relay MCP config injection tests
    // ========================================

    #[test]
    fn test_relay_mcp_config_flag_writes_json() {
        let dir = tempfile::tempdir().unwrap();
        let result =
            relay_mcp_config_flag_with_command(dir.path(), PathBuf::from("/usr/bin/true"), vec![]);
        assert!(result.is_some(), "Should return config path");
        let returned_path = result.unwrap();
        assert!(
            returned_path.contains("relay-mcp.json"),
            "Path should contain relay-mcp.json"
        );
        let config_path = dir.path().join("relay-mcp.json");
        let contents = std::fs::read_to_string(config_path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&contents).unwrap();
        assert!(
            json["mcpServers"]["relay"]["command"].is_string(),
            "command should be a string"
        );
        assert_eq!(json["mcpServers"]["relay"]["type"].as_str(), Some("stdio"));
        assert_eq!(
            json["mcpServers"]["relay"]["command"].as_str(),
            Some("/usr/bin/true")
        );
    }

    // ========================================
    // JSON schema file path tests
    // ========================================
    mod json_schema {
        use std::path::PathBuf;
        use tempfile::TempDir;

        /// Test helper: verify that a JSON schema file is written correctly
        #[test]
        #[ignore = "JSON schema flag temporarily disabled - see JSON_SCHEMA_ENABLED"]
        fn test_json_schema_written_to_file_is_valid_json() {
            use serde_json::json;

            let temp_dir = TempDir::new().unwrap();
            let schema_path = temp_dir.path().join("schema.json");

            // Simulate what generate_config_flags does for inline schema
            let schema = json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "summary": { "type": "string" },
                    "items": { "type": "array" }
                },
                "required": ["summary"]
            });

            let schema_str = serde_json::to_string_pretty(&schema).unwrap();
            std::fs::write(&schema_path, &schema_str).unwrap();

            // Verify the file was written and is valid JSON
            let content = std::fs::read_to_string(&schema_path).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert_eq!(parsed["type"], "object");
            assert!(parsed["properties"]["summary"].is_object());
        }

        /// Test that file path string conversion preserves the path
        #[test]
        #[ignore = "JSON schema flag temporarily disabled - see JSON_SCHEMA_ENABLED"]
        fn test_schema_file_path_to_string() {
            let path = PathBuf::from("/tmp/test/.tickets/operator/sessions/TEST-001/schema.json");
            let path_str = path.to_string_lossy().to_string();

            assert!(path_str.contains("schema.json"));
            assert!(path_str.contains("sessions"));
            assert!(!path_str.contains('{')); // No JSON content
        }

        /// Test that `json_schema_file` path existence check works
        #[test]
        #[ignore = "JSON schema flag temporarily disabled - see JSON_SCHEMA_ENABLED"]
        fn test_schema_file_path_exists_check() {
            let temp_dir = TempDir::new().unwrap();

            // Create a schema file
            let schema_path = temp_dir.path().join("test.schema.json");
            std::fs::write(&schema_path, r#"{"type": "object"}"#).unwrap();

            // Exists check should pass
            assert!(schema_path.exists());

            // Non-existent path should fail
            let missing_path = temp_dir.path().join("nonexistent.json");
            assert!(!missing_path.exists());
        }

        /// Test that a complex JSON schema with special characters is handled correctly
        #[test]
        #[ignore = "JSON schema flag temporarily disabled - see JSON_SCHEMA_ENABLED"]
        fn test_complex_schema_with_special_chars() {
            use serde_json::json;

            let temp_dir = TempDir::new().unwrap();
            let schema_path = temp_dir.path().join("schema.json");

            // Schema with characters that would break shell if passed inline
            let schema = json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "title": "Test Schema with \"quotes\" and 'apostrophes'",
                "description": "Contains special chars: $HOME, `backticks`, $(subshell)",
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "pattern": "^[a-z]+\\{.*\\}$"
                    }
                }
            });

            let schema_str = serde_json::to_string_pretty(&schema).unwrap();
            std::fs::write(&schema_path, &schema_str).unwrap();

            // Verify the path is simple and safe for shell
            let path_str = schema_path.to_string_lossy().to_string();
            assert!(!path_str.contains('\n'));
            assert!(!path_str.contains('"'));
            assert!(!path_str.contains('\''));

            // Verify content is preserved
            let content = std::fs::read_to_string(&schema_path).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert!(parsed["description"]
                .as_str()
                .unwrap()
                .contains("$(subshell)"));
        }
    }

    // ========================================
    // relay MCP config tests
    // ========================================

    #[test]
    fn test_relay_mcp_config_with_opr8r_includes_relay_arg() {
        let dir = tempfile::tempdir().unwrap();
        let result = relay_mcp_config_flag_with_command(
            dir.path(),
            PathBuf::from("/usr/local/bin/opr8r"),
            vec!["relay".to_string()],
        );
        assert!(result.is_some(), "Config path should be returned");
        let config_path = result.unwrap();
        let content = std::fs::read_to_string(&config_path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            v["mcpServers"]["relay"]["args"][0].as_str(),
            Some("relay"),
            "First arg must be relay: {content}"
        );
        assert_eq!(
            v["mcpServers"]["relay"]["command"].as_str(),
            Some("/usr/local/bin/opr8r"),
            "Command must be opr8r path: {content}"
        );
    }

    #[test]
    fn test_relay_mcp_config_with_empty_args_has_no_args_key() {
        let dir = tempfile::tempdir().unwrap();
        let result = relay_mcp_config_flag_with_command(
            dir.path(),
            PathBuf::from("/usr/local/bin/operator-relay"),
            vec![],
        );
        assert!(result.is_some());
        let config_path = result.unwrap();
        let content = std::fs::read_to_string(&config_path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&content).unwrap();
        // No "args" key when args are empty (backward compat with standalone binary)
        assert!(
            v["mcpServers"]["relay"].get("args").is_none(),
            "No args key for standalone binary: {content}"
        );
    }

    // ========================================
    // resolve_relay_injection() tests
    // ========================================

    #[test]
    fn test_relay_injection_disabled_by_delegator() {
        let result = resolve_relay_injection(Some(false), true, true);
        assert!(!result);
    }

    #[test]
    fn test_relay_injection_enabled_by_delegator_with_hub() {
        let result = resolve_relay_injection(Some(true), true, true);
        assert!(result);
    }

    #[test]
    fn test_relay_injection_enabled_by_delegator_without_hub() {
        let result = resolve_relay_injection(Some(true), false, true);
        assert!(!result);
    }

    #[test]
    fn test_relay_injection_none_uses_global_default_false() {
        let result = resolve_relay_injection(None, true, false);
        assert!(!result);
    }

    #[test]
    fn test_relay_injection_none_uses_global_default_true() {
        let result = resolve_relay_injection(None, true, true);
        assert!(result);
    }

    // ========================================
    // expand_env_vars() tests
    // ========================================

    #[test]
    fn test_expand_env_vars_known_var() {
        std::env::set_var("_TEST_EXPAND_VAR", "hello");
        let result = expand_env_vars("prefix-${_TEST_EXPAND_VAR}-suffix");
        assert_eq!(result, "prefix-hello-suffix");
        std::env::remove_var("_TEST_EXPAND_VAR");
    }

    #[test]
    fn test_expand_env_vars_unknown_var_expands_to_empty() {
        std::env::remove_var("_TEST_NONEXISTENT_VAR");
        let result = expand_env_vars("before-${_TEST_NONEXISTENT_VAR}-after");
        assert_eq!(result, "before--after");
    }

    #[test]
    fn test_expand_env_vars_no_vars_unchanged() {
        let result = expand_env_vars("plain string without vars");
        assert_eq!(result, "plain string without vars");
    }

    #[test]
    fn test_expand_env_vars_multiple_vars() {
        std::env::set_var("_TEST_A", "alpha");
        std::env::set_var("_TEST_B", "beta");
        let result = expand_env_vars("${_TEST_A}/${_TEST_B}");
        assert_eq!(result, "alpha/beta");
        std::env::remove_var("_TEST_A");
        std::env::remove_var("_TEST_B");
    }

    #[test]
    fn test_expand_env_vars_empty_string() {
        let result = expand_env_vars("");
        assert_eq!(result, "");
    }

    #[test]
    fn test_expand_env_vars_self_referencing_does_not_loop() {
        std::env::set_var("_TEST_SELF_REF", "${_TEST_SELF_REF}");
        let result = expand_env_vars("${_TEST_SELF_REF}");
        assert_eq!(
            result, "${_TEST_SELF_REF}",
            "Should expand once, not infinitely"
        );
        std::env::remove_var("_TEST_SELF_REF");
    }

    #[test]
    fn test_expand_env_vars_unclosed_brace() {
        let result = expand_env_vars("prefix-${UNCLOSED");
        assert_eq!(result, "prefix-${UNCLOSED");
    }

    // ========================================
    // write_mcp_server_config() tests
    // ========================================

    #[test]
    fn test_write_mcp_server_config_creates_named_file() {
        let dir = tempfile::tempdir().unwrap();
        let entry = serde_json::json!({
            "command": "/usr/bin/test",
            "type": "stdio"
        });
        let result = write_mcp_server_config(dir.path(), "myserver", entry);
        assert!(result.is_some());
        let path = result.unwrap();
        assert!(path.contains("myserver-mcp.json"));
        assert!(std::path::Path::new(&path).exists());
    }

    #[test]
    fn test_write_mcp_server_config_json_structure() {
        let dir = tempfile::tempdir().unwrap();
        let entry = serde_json::json!({
            "command": "/bin/foo",
            "args": ["--bar"],
            "env": { "KEY": "val" },
            "type": "stdio"
        });
        let path = write_mcp_server_config(dir.path(), "testsvr", entry).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            json["mcpServers"]["testsvr"]["command"].as_str(),
            Some("/bin/foo")
        );
        assert_eq!(
            json["mcpServers"]["testsvr"]["args"][0].as_str(),
            Some("--bar")
        );
        assert_eq!(
            json["mcpServers"]["testsvr"]["env"]["KEY"].as_str(),
            Some("val")
        );
    }

    // ========================================
    // external_mcp_config_flag() tests
    // ========================================

    #[test]
    fn test_external_mcp_config_flag_static_config() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("_TEST_EXT_KEY", "secret123");
        let server = crate::config::ExternalMcpServer {
            name: "mytools".to_string(),
            command: "/usr/bin/my-mcp".to_string(),
            args: vec!["--port".to_string(), "9090".to_string()],
            env: std::collections::HashMap::from([(
                "API_KEY".to_string(),
                "${_TEST_EXT_KEY}".to_string(),
            )]),
            enabled: true,
            discover_from: None,
        };
        let result = external_mcp_config_flag(dir.path(), &server, "/project");
        assert!(result.is_some());
        let path = result.unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            json["mcpServers"]["mytools"]["command"].as_str(),
            Some("/usr/bin/my-mcp")
        );
        assert_eq!(
            json["mcpServers"]["mytools"]["args"][0].as_str(),
            Some("--port")
        );
        assert_eq!(
            json["mcpServers"]["mytools"]["args"][1].as_str(),
            Some("9090")
        );
        assert_eq!(
            json["mcpServers"]["mytools"]["env"]["API_KEY"].as_str(),
            Some("secret123")
        );
        std::env::remove_var("_TEST_EXT_KEY");
    }

    #[test]
    fn test_external_mcp_config_flag_sidecar_discovery() {
        let session_dir = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let sidecar_path = project_dir.path().join(".kanbots");
        std::fs::create_dir_all(&sidecar_path).unwrap();
        let sidecar_file = sidecar_path.join("active-session.json");
        let sidecar_content = serde_json::json!({
            "mcpServer": {
                "command": "/usr/bin/node",
                "args": ["/path/to/server.js"],
                "env": {
                    "BRIDGE_URL": "http://127.0.0.1:54321",
                    "BRIDGE_TOKEN": "abc123"
                }
            },
            "pid": 12345
        });
        std::fs::write(
            &sidecar_file,
            serde_json::to_string_pretty(&sidecar_content).unwrap(),
        )
        .unwrap();

        let server = crate::config::ExternalMcpServer {
            name: "kanbots".to_string(),
            command: String::new(),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
            discover_from: Some(".kanbots/active-session.json".to_string()),
        };
        let result = external_mcp_config_flag(
            session_dir.path(),
            &server,
            &project_dir.path().to_string_lossy(),
        );
        assert!(result.is_some());
        let path = result.unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            json["mcpServers"]["kanbots"]["command"].as_str(),
            Some("/usr/bin/node")
        );
        assert_eq!(
            json["mcpServers"]["kanbots"]["args"][0].as_str(),
            Some("/path/to/server.js")
        );
        assert_eq!(
            json["mcpServers"]["kanbots"]["env"]["BRIDGE_TOKEN"].as_str(),
            Some("abc123")
        );
    }

    #[test]
    fn test_external_mcp_config_flag_missing_sidecar_empty_command_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::config::ExternalMcpServer {
            name: "kanbots".to_string(),
            command: String::new(),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
            discover_from: Some(".kanbots/active-session.json".to_string()),
        };
        let result = external_mcp_config_flag(dir.path(), &server, "/nonexistent/project");
        assert!(
            result.is_none(),
            "Should return None when sidecar missing and command empty"
        );
    }

    #[test]
    fn test_external_mcp_config_flag_missing_sidecar_static_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::config::ExternalMcpServer {
            name: "kanbots".to_string(),
            command: "kanbots-mcp-server".to_string(),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
            discover_from: Some(".kanbots/active-session.json".to_string()),
        };
        let result = external_mcp_config_flag(dir.path(), &server, "/nonexistent/project");
        assert!(
            result.is_some(),
            "Should fall back to static command when sidecar missing"
        );
        let path = result.unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            json["mcpServers"]["kanbots"]["command"].as_str(),
            Some("kanbots-mcp-server")
        );
    }

    #[test]
    fn test_external_mcp_config_flag_disabled_server_not_called() {
        // This is tested at the generate_config_flags level, but we verify
        // the function itself handles empty command correctly
        let dir = tempfile::tempdir().unwrap();
        let server = crate::config::ExternalMcpServer {
            name: "disabled".to_string(),
            command: String::new(),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
            discover_from: None,
        };
        let result = external_mcp_config_flag(dir.path(), &server, "/project");
        assert!(
            result.is_none(),
            "Empty command without discover_from should return None"
        );
    }

    // ========================================
    // statusline script + settings tests
    // ========================================

    #[test]
    fn test_ensure_statusline_script_creates_executable_file() {
        let dir = tempfile::tempdir().unwrap();
        let result = ensure_statusline_script(dir.path());
        assert!(result.is_some());
        let path = result.unwrap();
        assert!(path.exists());
        assert!(path.to_string_lossy().contains("operator-statusline.sh"));

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("#!/usr/bin/env bash"));
        assert!(content.contains("OPERATOR_"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::metadata(&path).unwrap().permissions();
            assert_eq!(perms.mode() & 0o111, 0o111, "Script should be executable");
        }
    }

    #[test]
    fn test_ensure_statusline_script_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path1 = ensure_statusline_script(dir.path()).unwrap();
        let content1 = std::fs::read_to_string(&path1).unwrap();

        let path2 = ensure_statusline_script(dir.path()).unwrap();
        let content2 = std::fs::read_to_string(&path2).unwrap();

        assert_eq!(path1, path2);
        assert_eq!(content1, content2);
    }

    #[test]
    fn test_statusline_settings_flag_creates_valid_json() {
        let dir = tempfile::tempdir().unwrap();
        let result = statusline_settings_flag(dir.path());
        assert!(result.is_some());
        let settings_path = result.unwrap();
        assert!(settings_path.contains("operator-settings.json"));

        let content = std::fs::read_to_string(&settings_path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(json["statusLine"]["type"].as_str(), Some("command"));
        assert!(json["statusLine"]["command"]
            .as_str()
            .unwrap()
            .contains("operator-statusline.sh"));
    }
}
