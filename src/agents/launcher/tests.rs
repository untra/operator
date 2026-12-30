//! Tests for the launcher module

use std::sync::Arc;

use tempfile::TempDir;
use uuid::Uuid;

use crate::agents::tmux::{sanitize_session_name, MockTmuxClient, TmuxError};
use crate::config::{Config, DetectedTool, PathsConfig};
use crate::queue::Ticket;

use super::prompt::{generate_session_uuid, shell_escape};
use super::{LaunchOptions, Launcher, SESSION_PREFIX};

/// Helper to read the command file content from a bash command sent to tmux.
/// The command format is: `bash /path/to/script.sh`
fn read_command_file_content(sent_cmd: &str) -> Option<String> {
    // Extract the script path from "bash /path/to/script.sh [Enter]"
    let cmd = sent_cmd.trim_end_matches(" [Enter]");
    let path = cmd.strip_prefix("bash ")?;
    std::fs::read_to_string(path).ok()
}

fn make_test_config(temp_dir: &TempDir) -> Config {
    let projects_path = temp_dir.path().join("projects");
    let tickets_path = temp_dir.path().join("tickets");
    let state_path = temp_dir.path().join("state");
    std::fs::create_dir_all(&projects_path).unwrap();
    std::fs::create_dir_all(tickets_path.join("queue")).unwrap();
    std::fs::create_dir_all(tickets_path.join("in-progress")).unwrap();
    std::fs::create_dir_all(tickets_path.join("completed")).unwrap();
    std::fs::create_dir_all(tickets_path.join("operator/prompts")).unwrap();
    std::fs::create_dir_all(&state_path).unwrap();

    // Create a test project
    let test_project = projects_path.join("test-project");
    std::fs::create_dir_all(&test_project).unwrap();
    std::fs::write(test_project.join("CLAUDE.md"), "# Test Project").unwrap();

    // Create mock detected tool for tests
    let detected_tool = DetectedTool {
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
    };

    Config {
        paths: PathsConfig {
            tickets: tickets_path.to_string_lossy().to_string(),
            projects: projects_path.to_string_lossy().to_string(),
            state: state_path.to_string_lossy().to_string(),
            worktrees: state_path.join("worktrees").to_string_lossy().to_string(),
        },
        projects: vec!["test-project".to_string()],
        llm_tools: crate::config::LlmToolsConfig {
            detected: vec![detected_tool],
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
        // Disable notifications in tests to avoid DBus requirement on Linux CI
        notifications: crate::config::NotificationsConfig {
            enabled: false,
            os: crate::config::OsNotificationConfig {
                enabled: false,
                sound: false,
                events: vec![],
            },
            webhook: None,
            webhooks: vec![],
            // Legacy fields
            on_agent_start: false,
            on_agent_complete: false,
            on_agent_needs_input: false,
            on_pr_created: false,
            on_investigation_created: false,
            sound: false,
        },
        ..Default::default()
    }
}

#[test]
fn test_shell_escape_simple() {
    assert_eq!(shell_escape("hello"), "'hello'");
}

#[test]
fn test_shell_escape_with_quotes() {
    assert_eq!(shell_escape("it's"), "'it'\"'\"'s'");
}

#[test]
fn test_shell_escape_multiline() {
    let input = "line1\nline2";
    let escaped = shell_escape(input);
    assert!(escaped.starts_with('\''));
    assert!(escaped.ends_with('\''));
    assert!(escaped.contains('\n'));
}

#[test]
fn test_attach_command() {
    assert_eq!(
        Launcher::attach_command("op-TASK-123"),
        "tmux attach -t op-TASK-123"
    );
}

#[test]
fn test_check_tmux_available() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    assert!(launcher.check_tmux().is_ok());
}

#[test]
fn test_check_tmux_not_installed() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::not_installed());

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    let result = launcher.check_tmux();
    assert!(matches!(result, Err(TmuxError::NotInstalled)));
}

#[test]
fn test_check_tmux_version_too_old() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = MockTmuxClient::new();
    *mock.version.lock().unwrap() = Some(crate::agents::tmux::TmuxVersion {
        major: 1,
        minor: 9,
        raw: "tmux 1.9".to_string(),
    });

    let launcher = Launcher::with_tmux_client(&config, Arc::new(mock)).unwrap();
    let result = launcher.check_tmux();
    assert!(matches!(result, Err(TmuxError::VersionTooOld(_, _))));
}

#[test]
fn test_list_sessions_empty() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    let sessions = launcher.list_sessions().unwrap();
    assert!(sessions.is_empty(), "{sessions:?}");
}

#[test]
fn test_list_sessions_filters_prefix() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    // Add some sessions
    mock.add_session("op-TASK-123", "/tmp");
    mock.add_session("op-FEAT-456", "/tmp");
    mock.add_session("other-session", "/tmp");

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    let sessions = launcher.list_sessions().unwrap();

    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|s| s.starts_with("op-")));
}

#[test]
fn test_list_sessions_tmux_not_installed() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::not_installed());

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    let sessions = launcher.list_sessions().unwrap();

    // Should return empty list, not error
    assert!(sessions.is_empty(), "{sessions:?}");
}

#[test]
fn test_session_alive() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    mock.add_session("op-TASK-123", "/tmp");

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();

    assert!(launcher.session_alive("op-TASK-123"));
    assert!(!launcher.session_alive("op-TASK-456"));
}

#[test]
fn test_kill_session() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    mock.add_session("op-TASK-123", "/tmp");

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();

    assert!(launcher.session_alive("op-TASK-123"));
    launcher.kill_session("op-TASK-123").unwrap();
    assert!(!launcher.session_alive("op-TASK-123"));
}

#[test]
fn test_kill_session_not_found() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    let result = launcher.kill_session("nonexistent");

    assert!(result.is_err());
}

#[test]
fn test_capture_session_content() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    mock.add_session("op-TASK-123", "/tmp");
    mock.set_session_content("op-TASK-123", "Hello from Claude!");

    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();
    let content = launcher.capture_session_content("op-TASK-123").unwrap();

    assert_eq!(content, "Hello from Claude!");
}

#[test]
fn test_session_name_sanitization() {
    // Test that session names are properly sanitized
    assert_eq!(
        format!("{}{}", SESSION_PREFIX, sanitize_session_name("TASK-123")),
        "op-TASK-123"
    );
    assert_eq!(
        format!("{}{}", SESSION_PREFIX, sanitize_session_name("FEAT-123.1")),
        "op-FEAT-123-1"
    );
    assert_eq!(
        format!(
            "{}{}",
            SESSION_PREFIX,
            sanitize_session_name("INV:critical")
        ),
        "op-INV-critical"
    );
}

#[test]
fn test_generate_session_uuid_is_valid() {
    let uuid_str = generate_session_uuid();

    // Should be a valid UUID format (36 chars with hyphens)
    assert_eq!(uuid_str.len(), 36);
    assert!(uuid_str.contains('-'));

    // Should parse as a valid UUID
    let parsed = Uuid::parse_str(&uuid_str);
    assert!(parsed.is_ok());
}

#[test]
fn test_generate_session_uuid_is_unique() {
    let uuid1 = generate_session_uuid();
    let uuid2 = generate_session_uuid();
    let uuid3 = generate_session_uuid();

    // Each UUID should be unique
    assert_ne!(uuid1, uuid2);
    assert_ne!(uuid2, uuid3);
    assert_ne!(uuid1, uuid3);
}

fn make_test_ticket(project: &str) -> Ticket {
    Ticket {
        depends_on: Vec::new(),
        campaign: None,
        external_parent: None,
        filename: format!("20241225-1200-TASK-{project}-test.md"),
        filepath: format!("/tmp/tickets/queue/20241225-1200-TASK-{project}-test.md"),
        timestamp: "20241225-1200".to_string(),
        ticket_type: "TASK".to_string(),
        project: project.to_string(),
        id: "TASK-1234".to_string(),
        summary: "Test ticket".to_string(),
        priority: "P2-medium".to_string(),
        status: "queued".to_string(),
        step: String::new(),
        content: "Test content".to_string(),
        sessions: std::collections::HashMap::new(),
        step_delegators: std::collections::HashMap::new(),
        llm_task: crate::queue::LlmTask::default(),
        worktree_path: None,
        branch: None,
        external_id: None,
        external_url: None,
        external_provider: None,
        collection: None,
    }
}

#[test]
fn test_get_project_path_for_project_ticket() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();

    let ticket = make_test_ticket("test-project");
    let path = launcher.get_project_path(&ticket).unwrap();

    // Should be projects_root/project_name
    let expected = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    assert_eq!(path, expected);
}

#[test]
fn test_get_project_path_for_global_ticket() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();

    let ticket = make_test_ticket("global");
    let path = launcher.get_project_path(&ticket).unwrap();

    // Should be projects_root (not projects_root/global)
    let expected = temp_dir
        .path()
        .join("projects")
        .to_string_lossy()
        .to_string();
    assert_eq!(path, expected);
}

#[test]
fn test_get_project_path_nonexistent_project_fails() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();

    let ticket = make_test_ticket("nonexistent-project");
    let result = launcher.get_project_path(&ticket);

    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("does not exist"));
}

#[tokio::test]
async fn test_launch_creates_session_with_correct_working_dir() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    // Create the ticket file in the queue
    let ticket = make_test_ticket("test-project");
    let queue_path = temp_dir.path().join("tickets").join("queue");
    let ticket_path = queue_path.join(&ticket.filename);
    std::fs::write(
        &ticket_path,
        "---\npriority: P2-medium\n---\n# Test\n\nTest content",
    )
    .unwrap();

    let launcher =
        Launcher::with_tmux_client(&config, Arc::<MockTmuxClient>::clone(&mock)).unwrap();
    let result = launcher.launch(&ticket).await;

    // The launch should succeed
    assert!(result.is_ok(), "Launch failed: {:?}", result.err());

    // Verify the tmux session was created with the correct working directory
    let session_name = format!("op-{}", ticket.id);
    let working_dir = mock.get_session_working_dir(&session_name);
    assert!(working_dir.is_some(), "Session should have been created");

    let expected_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    assert_eq!(working_dir.unwrap(), expected_path);
}

#[tokio::test]
async fn test_launch_command_includes_cd_to_project() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    // Create the ticket file in the queue
    let ticket = make_test_ticket("test-project");
    let queue_path = temp_dir.path().join("tickets").join("queue");
    let ticket_path = queue_path.join(&ticket.filename);
    std::fs::write(
        &ticket_path,
        "---\npriority: P2-medium\n---\n# Test\n\nTest content",
    )
    .unwrap();

    let launcher =
        Launcher::with_tmux_client(&config, Arc::<MockTmuxClient>::clone(&mock)).unwrap();
    let result = launcher.launch(&ticket).await;
    assert!(result.is_ok(), "Launch failed: {:?}", result.err());

    // Verify the command sent includes cd to the project directory
    let session_name = format!("op-{}", ticket.id);
    let keys_sent = mock.get_session_keys_sent(&session_name);
    assert!(keys_sent.is_some(), "Keys should have been sent");

    let keys = keys_sent.unwrap();
    assert!(!keys.is_empty(), "At least one command should be sent");

    // The sent command should be a bash script call, read the script content
    let sent_cmd = &keys[0];
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");

    // The script should contain cd to the project path
    let expected_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    assert!(
        script_content.contains(&format!("cd '{expected_path}'")),
        "Command file should include cd to project path, got: {script_content}"
    );
}

#[tokio::test]
async fn test_launch_global_ticket_uses_root() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());

    // Create the ticket file in the queue for global project
    let ticket = make_test_ticket("global");
    let queue_path = temp_dir.path().join("tickets").join("queue");
    let ticket_path = queue_path.join(&ticket.filename);
    std::fs::write(
        &ticket_path,
        "---\npriority: P2-medium\n---\n# Test\n\nTest content",
    )
    .unwrap();

    let launcher =
        Launcher::with_tmux_client(&config, Arc::<MockTmuxClient>::clone(&mock)).unwrap();
    let result = launcher.launch(&ticket).await;
    assert!(result.is_ok(), "Launch failed: {:?}", result.err());

    // Verify the tmux session was created with the projects root
    let session_name = format!("op-{}", ticket.id);
    let working_dir = mock.get_session_working_dir(&session_name);
    assert!(working_dir.is_some(), "Session should have been created");

    let expected_path = temp_dir
        .path()
        .join("projects")
        .to_string_lossy()
        .to_string();
    assert_eq!(working_dir.unwrap(), expected_path);
}

// ========================================
// launch_in_tmux_with_options() tests
// ========================================

use super::options::RelaunchOptions;
use super::prompt::OperatorEnvVars;
use super::tmux_session::{launch_in_tmux_with_options, launch_in_tmux_with_relaunch_options};
use crate::agents::tmux::TmuxClient;

fn make_test_operator_env() -> OperatorEnvVars {
    OperatorEnvVars {
        telemetry_env: std::collections::HashMap::new(),
        profile_id: Uuid::nil(),
        git_context: None,
        agent_id: Uuid::new_v4().to_string(),
        ticket_id: "TEST-001".to_string(),
        project: "test-project".to_string(),
        step: "initial".to_string(),
        ui_url: "http://localhost:7008/#/agent/test".to_string(),
        ui_port: 7008,
        callback_token: String::new(),
    }
}

fn make_test_config_with_docker(temp_dir: &TempDir, image: &str) -> Config {
    let mut config = make_test_config(temp_dir);
    config.launch.docker.image = image.to_string();
    config.launch.docker.mount_path = "/workspace".to_string();
    config
}

fn make_test_config_no_yolo(temp_dir: &TempDir) -> Config {
    let mut config = make_test_config(temp_dir);
    config.llm_tools.detected[0].yolo_flags = vec![];
    config
}

#[test]
fn test_launch_in_tmux_session_uses_prefix() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = mock;
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok(), "Launch failed: {:?}", result.err());
    let session_name = result.unwrap();
    assert!(
        session_name.starts_with("op-"),
        "Session should use op- prefix, got: {session_name}"
    );
}

#[test]
fn test_launch_in_tmux_existing_session_returns_error() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    // Pre-add a session with the expected name
    let expected_session = format!("op-{}", ticket.id);
    mock.add_session(&expected_session, &project_path);

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("already exists"),
        "Error should mention session exists, got: {err}"
    );
}

#[test]
fn test_launch_in_tmux_sends_cd_command() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    assert!(keys_sent.is_some(), "Keys should have been sent");
    let sent_cmd = &keys_sent.unwrap()[0];

    // Command should be a bash script execution
    assert!(
        sent_cmd.starts_with("bash "),
        "Command should be a bash script execution, got: {sent_cmd}"
    );

    // Read the script content and verify it contains cd
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("cd "),
        "Command file should contain cd, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_remote_host_sends_wrapper_and_skips_relay() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        target: crate::config::TargetDef::from_host(&crate::config::RemoteHost {
            name: "gpu-vm".to_string(),
            ssh_alias: "gpu-alias".to_string(),
            workdir: "/srv/agents/proj".to_string(),
            display_name: None,
            ssh_config_path: None,
        }),
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok(), "Remote launch failed: {:?}", result.err());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name).unwrap();

    // Exactly one command typed into the pane: the remote wrapper. No relay
    // export line - the relay unix socket is meaningless on a remote host.
    assert_eq!(keys_sent.len(), 1, "got: {keys_sent:?}");
    let sent_cmd = keys_sent[0].trim_end_matches(" [Enter]");
    assert!(
        sent_cmd.starts_with("bash ") && sent_cmd.ends_with("-remote.sh"),
        "pane must run the remote wrapper, got: {sent_cmd}"
    );

    // The wrapper ships files then execs tunneled ssh into remote tmux.
    let wrapper_content = read_command_file_content(sent_cmd).expect("wrapper script should exist");
    assert!(wrapper_content.contains("exec ssh -t -R 7008:localhost:7008"));
    assert!(wrapper_content.contains("gpu-alias"));
    assert!(wrapper_content.contains("tmux new-session -A -s "));
    assert!(wrapper_content.contains(&session_name));

    // The shipped payload cds to the REMOTE workdir and exports the tunneled
    // API URL; its llm command uses the bare tool name and the REMOTE prompt path.
    let payload_path = sent_cmd
        .trim_start_matches("bash ")
        .replace("-remote.sh", ".sh");
    let payload = std::fs::read_to_string(&payload_path).expect("payload script should exist");
    assert!(
        payload.contains("cd '/srv/agents/proj'"),
        "payload must cd to remote workdir, got: {payload}"
    );
    assert!(payload.contains("export OPERATOR_API_URL='http://localhost:7008'"));
    assert!(payload.contains("/srv/agents/proj/.tickets/operator/prompts/"));
    assert!(payload.contains("exec claude "));
}

#[test]
fn test_launch_in_tmux_sends_llm_command() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains the LLM command
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("claude"),
        "Command file should contain claude, got: {script_content}"
    );
    assert!(
        script_content.contains("--session-id"),
        "Command file should contain --session-id, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_yolo_mode_applies_flags() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        yolo_mode: true,
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains the YOLO flag
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("--dangerously-skip-permissions"),
        "Command file should contain YOLO flag, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_yolo_mode_disabled_no_flags() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        yolo_mode: false,
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify doesn't contain the YOLO flag
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        !script_content.contains("--dangerously-skip-permissions"),
        "Command file should NOT contain YOLO flag when disabled, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_docker_mode_wraps() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config_with_docker(&temp_dir, "my-claude:latest");
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        target: crate::config::TargetDef::docker(config.launch.docker.clone()),
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains docker run
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("docker run"),
        "Command file should contain docker run, got: {script_content}"
    );
}

/// FEAT ticket positioned on "plan", the first step of the embedded FEAT
/// schema - satisfies `step_command::chain_step` so the launch wraps in opr8r.
fn make_chain_ticket(project: &str) -> Ticket {
    Ticket {
        ticket_type: "FEAT".to_string(),
        step: "plan".to_string(),
        ..make_test_ticket(project)
    }
}

#[test]
fn test_launch_in_tmux_wraps_command_in_opr8r() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_chain_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok(), "Launch failed: {:?}", result.err());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("--ticket-id="),
        "Command file should carry the opr8r ticket id flag, got: {script_content}"
    );
    assert!(
        script_content.contains("--step="),
        "Command file should carry the opr8r step flag, got: {script_content}"
    );
    assert!(
        script_content.contains("--session-id="),
        "Command file should carry the opr8r session id flag, got: {script_content}"
    );
    assert!(
        script_content.contains("-- claude"),
        "Command file should separate the opr8r wrapper from the LLM command, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_docker_wrap_is_outermost() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config_with_docker(&temp_dir, "my-claude:latest");
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_chain_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        target: crate::config::TargetDef::docker(config.launch.docker.clone()),
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok(), "Launch failed: {:?}", result.err());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    let docker_idx = script_content
        .find("docker run")
        .expect("Command file should contain docker run");
    let opr8r_idx = script_content
        .find("opr8r --ticket-id=")
        .expect("Command file should contain the containerized opr8r invocation");
    assert!(
        docker_idx < opr8r_idx,
        "docker run must wrap OUTSIDE the opr8r invocation, got: {script_content}"
    );

    // The token immediately preceding "--ticket-id=" must be the bare literal
    // "opr8r" (per resolve_opr8r_invocation(true)), not an absolute host path
    // like "/Users/x/operator/opr8r" - `contains("opr8r --ticket-id=")` alone
    // would match either, since a path only has safe characters and isn't
    // quoted by escape_if_needed.
    let before_ticket_id = script_content
        .split(" --ticket-id=")
        .next()
        .expect("script should contain --ticket-id=");
    let opr8r_token = before_ticket_id
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("")
        .trim_matches('\'');
    assert_eq!(
        opr8r_token, "opr8r",
        "containerized opr8r invocation must be the literal bare command, not an absolute host path: {script_content}"
    );
}

/// The launch context persisted for a new agent must carry the session uuid
/// the backend actually minted, so `complete_step` can match this agent by
/// session id on the very first transition.
#[test]
fn test_launched_session_uuid_returns_backend_minted_uuid() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_chain_ticket("test-project");

    // The backend records the uuid on the in-progress ticket file.
    let in_progress = config
        .tickets_path()
        .join("in-progress")
        .join(&ticket.filename);
    std::fs::write(
        &in_progress,
        "---\nid: TASK-1234\nstatus: running\nstep: plan\n---\n\n# Chain ticket\n",
    )
    .unwrap();
    assert!(
        super::launched_session_uuid(&config, &ticket).is_none(),
        "nothing minted before the launch"
    );

    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let session_name = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &LaunchOptions::default(),
        &make_test_operator_env(),
    )
    .expect("launch should succeed");

    let keys_sent = mock.get_session_keys_sent(&session_name).unwrap();
    let script_content = read_command_file_content(&keys_sent[0]).expect("command file readable");

    let uuid = super::launched_session_uuid(&config, &ticket)
        .expect("the minted session uuid must be readable after launch");
    assert!(
        script_content.contains(&format!("--session-id={uuid}")),
        "readback uuid must be the one the backend wrapped the step with: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_no_wrap_for_unknown_ticket_type() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = Ticket {
        ticket_type: "UNKNOWNTYPE".to_string(),
        ..make_test_ticket("test-project")
    };
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok(), "Launch failed: {:?}", result.err());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        !script_content.contains("--ticket-id="),
        "Unknown ticket type must launch unwrapped (legacy path), got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_both_modes() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config_with_docker(&temp_dir, "my-claude:latest");
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        yolo_mode: true,
        target: crate::config::TargetDef::docker(config.launch.docker.clone()),
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains both docker and YOLO flag
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("docker run"),
        "Command file should contain docker run, got: {script_content}"
    );
    assert!(
        script_content.contains("--dangerously-skip-permissions"),
        "Command file should contain YOLO flag, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_uses_provider_from_options() {
    let temp_dir = TempDir::new().unwrap();
    // Add a second tool
    let mut config = make_test_config(&temp_dir);
    config.llm_tools.detected.push(crate::config::DetectedTool {
        name: "gemini".to_string(),
        path: "/usr/bin/gemini".to_string(),
        version: "1.0.0".to_string(),
        min_version: None,
        version_ok: true,
        model_aliases: vec!["pro".to_string()],
        command_template:
            "gemini {{config_flags}}{{model_flag}}--session {{session_id}} --prompt {{prompt_file}}"
                .to_string(),
        capabilities: crate::config::ToolCapabilities::default(),
        yolo_flags: vec![],
        health_ok: true,
    });
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions {
        provider: Some(crate::config::LlmProvider {
            tool: "gemini".to_string(),
            model: "pro".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it uses the gemini tool
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("gemini"),
        "Command file should use gemini tool, got: {script_content}"
    );
    assert!(
        script_content.contains("--model pro"),
        "Command file should use pro model, got: {script_content}"
    );
}

#[test]
fn test_launch_in_tmux_writes_prompt_file() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = mock;
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt content",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());

    // Verify a prompt file was created
    let prompts_dir = temp_dir
        .path()
        .join("tickets")
        .join("operator")
        .join("prompts");
    let prompt_files: Vec<_> = std::fs::read_dir(&prompts_dir)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .collect();
    assert!(
        !prompt_files.is_empty(),
        "At least one prompt file should have been created"
    );
}

#[test]
fn test_launch_in_tmux_tmux_not_installed() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::not_installed());
    let tmux: Arc<dyn TmuxClient> = mock;
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("tmux is not installed"),
        "Error should mention tmux not installed, got: {err}"
    );
}

// ========================================
// launch_in_tmux_with_relaunch_options() tests
// ========================================

#[test]
fn test_relaunch_fresh_start_new_uuid() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = mock;
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = RelaunchOptions {
        resume_session_id: None, // Fresh start
        ..Default::default()
    };

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    assert!(session_name.starts_with("op-"));
}

#[test]
fn test_relaunch_remote_resume_reuses_session_and_adds_resume_flag() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    // Pre-existing prompt file so resume mode is taken.
    let prompts_dir = config.tickets_path().join("operator").join("prompts");
    std::fs::create_dir_all(&prompts_dir).unwrap();
    std::fs::write(prompts_dir.join("resume-uuid-1.txt"), "Old prompt").unwrap();

    let options = RelaunchOptions {
        launch_options: LaunchOptions {
            target: crate::config::TargetDef::from_host(&crate::config::RemoteHost {
                name: "gpu-vm".to_string(),
                ssh_alias: "gpu-alias".to_string(),
                workdir: "/srv/agents/proj".to_string(),
                display_name: None,
                ssh_config_path: None,
            }),
            ..Default::default()
        },
        resume_session_id: Some("resume-uuid-1".to_string()),
        retry_reason: None,
    };

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok(), "Remote relaunch failed: {:?}", result.err());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name).unwrap();

    // The pane runs the regenerated remote wrapper
    assert_eq!(keys_sent.len(), 1, "got: {keys_sent:?}");
    let sent_cmd = keys_sent[0].trim_end_matches(" [Enter]");
    assert!(
        sent_cmd.ends_with("resume-uuid-1-remote.sh"),
        "wrapper keyed by resumed uuid, got: {sent_cmd}"
    );

    // The shipped payload resumes the existing agent session if the remote
    // session died and the command actually runs fresh.
    let payload_path = sent_cmd
        .trim_start_matches("bash ")
        .replace("-remote.sh", ".sh");
    let payload = std::fs::read_to_string(&payload_path).unwrap();
    assert!(
        payload.contains("--resume resume-uuid-1"),
        "payload must carry the resume flag, got: {payload}"
    );
    assert!(payload.contains("cd '/srv/agents/proj'"));
}

#[test]
fn test_relaunch_inherits_yolo_mode() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = RelaunchOptions {
        launch_options: LaunchOptions {
            yolo_mode: true,
            ..Default::default()
        },
        resume_session_id: None,
        retry_reason: None,
    };

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains the YOLO flag
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("--dangerously-skip-permissions"),
        "Relaunch command file should apply YOLO flags, got: {script_content}"
    );
}

#[test]
fn test_relaunch_inherits_docker_mode() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config_with_docker(&temp_dir, "my-claude:latest");
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = RelaunchOptions {
        launch_options: LaunchOptions {
            target: crate::config::TargetDef::docker(config.launch.docker.clone()),
            ..Default::default()
        },
        resume_session_id: None,
        retry_reason: None,
    };

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains docker run
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("docker run"),
        "Relaunch command file should apply Docker wrapping, got: {script_content}"
    );
}

#[test]
fn test_relaunch_existing_session_errors() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    // Pre-add a session with the expected name
    let expected_session = format!("op-{}", ticket.id);
    mock.add_session(&expected_session, &project_path);

    let options = RelaunchOptions::default();

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("already exists"),
        "Relaunch should fail if session exists, got: {err}"
    );
}

#[test]
fn test_relaunch_with_resume_adds_flag() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    // Create a prompt file for the resume session
    let resume_uuid = "test-resume-uuid-12345";
    let prompts_dir = temp_dir
        .path()
        .join("tickets")
        .join("operator")
        .join("prompts");
    std::fs::create_dir_all(&prompts_dir).unwrap();
    std::fs::write(
        prompts_dir.join(format!("{resume_uuid}.txt")),
        "Previous prompt",
    )
    .unwrap();

    let options = RelaunchOptions {
        launch_options: LaunchOptions::default(),
        resume_session_id: Some(resume_uuid.to_string()),
        retry_reason: None,
    };

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify it contains the resume flag
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    assert!(
        script_content.contains("--resume"),
        "Resume mode command file should add --resume flag, got: {script_content}"
    );
    assert!(
        script_content.contains(resume_uuid),
        "Resume should use the provided session ID, got: {script_content}"
    );
}

#[test]
fn test_relaunch_missing_prompt_fresh_start() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    // Don't create the prompt file - it should fall back to fresh start
    let resume_uuid = "nonexistent-uuid-12345";
    let options = RelaunchOptions {
        launch_options: LaunchOptions::default(),
        resume_session_id: Some(resume_uuid.to_string()),
        retry_reason: None,
    };

    let result = launch_in_tmux_with_relaunch_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Fallback prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    // Read the script content and verify NO resume flag
    let script_content =
        read_command_file_content(sent_cmd).expect("Should be able to read command file content");
    // Should NOT have resume flag since prompt file doesn't exist
    assert!(
        !script_content.contains("--resume"),
        "Should fall back to fresh start when prompt file missing, got: {script_content}"
    );
}

#[test]
fn test_apply_prompt_wrapping_both() {
    let options = LaunchOptions {
        prompt_prefix: Some("PREFIX".to_string()),
        prompt_suffix: Some("SUFFIX".to_string()),
        ..Default::default()
    };
    let result = super::apply_prompt_wrapping("BODY".to_string(), &options);
    assert_eq!(result, "PREFIX\n\nBODY\n\nSUFFIX");
}

#[test]
fn test_apply_prompt_wrapping_prefix_only() {
    let options = LaunchOptions {
        prompt_prefix: Some("PREFIX".to_string()),
        ..Default::default()
    };
    let result = super::apply_prompt_wrapping("BODY".to_string(), &options);
    assert_eq!(result, "PREFIX\n\nBODY");
}

#[test]
fn test_apply_prompt_wrapping_suffix_only() {
    let options = LaunchOptions {
        prompt_suffix: Some("SUFFIX".to_string()),
        ..Default::default()
    };
    let result = super::apply_prompt_wrapping("BODY".to_string(), &options);
    assert_eq!(result, "BODY\n\nSUFFIX");
}

#[test]
fn test_apply_prompt_wrapping_none() {
    let options = LaunchOptions::default();
    let result = super::apply_prompt_wrapping("BODY".to_string(), &options);
    assert_eq!(result, "BODY");
}

// --- Project directory and permission layering tests ---

#[test]
fn test_launch_correct_project_directory_from_ticket() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn crate::agents::tmux::TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();
    let options = LaunchOptions::default();

    let result = super::tmux_session::launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let working_dir = mock.get_session_working_dir(&session_name);
    assert!(working_dir.is_some(), "Session should have been created");
    assert_eq!(working_dir.unwrap(), project_path);
}

#[test]
fn test_launch_with_different_project_directories() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);

    // Create a second project
    let second_project = temp_dir.path().join("projects").join("second-project");
    std::fs::create_dir_all(&second_project).unwrap();
    std::fs::write(second_project.join("CLAUDE.md"), "# Second").unwrap();

    let mock = Arc::new(MockTmuxClient::new());
    let launcher = Launcher::with_tmux_client(&config, mock).unwrap();

    let ticket_a = make_test_ticket("test-project");
    let ticket_b = make_test_ticket("second-project");

    let path_a = launcher.get_project_path(&ticket_a).unwrap();
    let path_b = launcher.get_project_path(&ticket_b).unwrap();

    assert_ne!(path_a, path_b);
    assert!(path_a.ends_with("test-project"));
    assert!(path_b.ends_with("second-project"));
}

#[test]
fn test_launch_provider_from_delegator_determines_tool() {
    let temp_dir = TempDir::new().unwrap();
    let mut config = make_test_config(&temp_dir);
    // Add codex as a detected tool
    config.llm_tools.detected.push(crate::config::DetectedTool {
        name: "codex".to_string(),
        path: "/usr/bin/codex".to_string(),
        version: "1.0.0".to_string(),
        min_version: None,
        version_ok: true,
        model_aliases: vec!["o3".to_string()],
        command_template:
            "codex {{config_flags}}{{model_flag}}--session {{session_id}} --prompt {{prompt_file}}"
                .to_string(),
        capabilities: crate::config::ToolCapabilities::default(),
        yolo_flags: vec!["--full-auto".to_string()],
        health_ok: true,
    });

    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn crate::agents::tmux::TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    // Launch with codex provider (simulating a delegator that maps to codex)
    let options = LaunchOptions {
        provider: Some(crate::config::LlmProvider {
            tool: "codex".to_string(),
            model: "o3".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };

    let result = super::tmux_session::launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    let script_content = read_command_file_content(sent_cmd).expect("Should read command file");
    assert!(
        script_content.contains("codex"),
        "Command should use codex tool, got: {script_content}"
    );
    assert!(
        script_content.contains("-m o3"),
        "Command should use o3 model, got: {script_content}"
    );
}

#[test]
fn test_launch_yolo_flags_per_tool() {
    let temp_dir = TempDir::new().unwrap();
    let config = make_test_config(&temp_dir);
    let mock = Arc::new(MockTmuxClient::new());
    let tmux: Arc<dyn crate::agents::tmux::TmuxClient> = Arc::<MockTmuxClient>::clone(&mock);
    let ticket = make_test_ticket("test-project");
    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    // Claude's yolo flag is --dangerously-skip-permissions
    let options = LaunchOptions {
        yolo_mode: true,
        ..Default::default()
    };

    let result = super::tmux_session::launch_in_tmux_with_options(
        &config,
        &tmux,
        &ticket,
        &project_path,
        "Test prompt",
        &options,
        &make_test_operator_env(),
    );

    assert!(result.is_ok());
    let session_name = result.unwrap();
    let keys_sent = mock.get_session_keys_sent(&session_name);
    let sent_cmd = &keys_sent.unwrap()[0];

    let script_content = read_command_file_content(sent_cmd).expect("Should read command file");
    assert!(
        script_content.contains("--dangerously-skip-permissions"),
        "Claude yolo should use --dangerously-skip-permissions, got: {script_content}"
    );
}

// ========================================
// Multi-agent fan-out tests
// ========================================

use crate::config::Delegator;
use crate::state::{PendingSubAgent, State};

fn add_delegators(config: &mut Config, names: &[&str]) {
    for name in names {
        config.delegators.push(Delegator {
            governance: None,
            git: None,
            name: (*name).to_string(),
            llm_tool: "claude".to_string(),
            model: "sonnet".to_string(),
            display_name: None,
            model_properties: std::collections::HashMap::new(),
            model_server: None,
            launch_config: None,
            remote_agent: None,
            x_agnt: None,
            x_openai: None,
            unmapped_core: None,
        });
    }
}

#[tokio::test]
async fn test_launch_pending_sub_agents_launches_all_when_slots_allow() {
    let temp_dir = TempDir::new().unwrap();
    let mut config = make_test_config(&temp_dir);
    config.agents.max_parallel = 10;
    config.agents.cores_reserved = 0;
    config.agents.max_agents_per_repo = 10;
    add_delegators(&mut config, &["claude-opus", "gemini-pro"]);

    let mock = Arc::new(MockTmuxClient::new());
    let launcher =
        Launcher::with_tmux_client(&config, Arc::<MockTmuxClient>::clone(&mock)).unwrap();
    let ticket = make_test_ticket("test-project");

    // Seed a group with 2 pending sub-agents
    let group_id = {
        let mut state = State::load(&config).unwrap();
        state
            .create_multi_agent_group(
                &ticket.id,
                "review",
                "multi_model",
                vec![
                    PendingSubAgent {
                        delegator_name: "claude-opus".to_string(),
                        prompt: "do the thing".to_string(),
                        variant_key: "claude-opus".to_string(),
                    },
                    PendingSubAgent {
                        delegator_name: "gemini-pro".to_string(),
                        prompt: "do the thing".to_string(),
                        variant_key: "gemini-pro".to_string(),
                    },
                ],
            )
            .unwrap()
    };

    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    launcher
        .launch_pending_sub_agents(&ticket, &group_id, &project_path, &LaunchOptions::default())
        .await
        .unwrap();

    // Both sub-agents launched
    let state = State::load(&config).unwrap();
    let group = state
        .multi_agent_groups
        .iter()
        .find(|g| g.group_id == group_id)
        .unwrap();
    assert_eq!(group.agent_ids.len(), 2);
    assert!(group.pending_launches.is_empty());
    assert_eq!(group.expected_total, 2);
    assert_eq!(group.agent_variant_keys.len(), 2);

    // Distinct tmux sessions created (op-{id}-{variant})
    let base = format!("{}{}", SESSION_PREFIX, sanitize_session_name(&ticket.id));
    let s1 = format!("{base}-{}", sanitize_session_name("claude-opus"));
    let s2 = format!("{base}-{}", sanitize_session_name("gemini-pro"));
    assert!(
        mock.get_session_working_dir(&s1).is_some(),
        "session {s1} should exist"
    );
    assert!(
        mock.get_session_working_dir(&s2).is_some(),
        "session {s2} should exist"
    );
}

#[tokio::test]
async fn test_launch_pending_sub_agents_respects_slot_budget() {
    let temp_dir = TempDir::new().unwrap();
    let mut config = make_test_config(&temp_dir);
    // Budget of exactly 1 global slot (per-repo cap is high so only max_parallel constrains)
    config.agents.max_parallel = 1;
    config.agents.cores_reserved = 0;
    config.agents.max_agents_per_repo = 10;
    add_delegators(&mut config, &["claude-opus", "gemini-pro"]);

    let mock = Arc::new(MockTmuxClient::new());
    let launcher =
        Launcher::with_tmux_client(&config, Arc::<MockTmuxClient>::clone(&mock)).unwrap();
    let ticket = make_test_ticket("test-project");

    let group_id = {
        let mut state = State::load(&config).unwrap();
        state
            .create_multi_agent_group(
                &ticket.id,
                "review",
                "multi_model",
                vec![
                    PendingSubAgent {
                        delegator_name: "claude-opus".to_string(),
                        prompt: "p".to_string(),
                        variant_key: "claude-opus".to_string(),
                    },
                    PendingSubAgent {
                        delegator_name: "gemini-pro".to_string(),
                        prompt: "p".to_string(),
                        variant_key: "gemini-pro".to_string(),
                    },
                ],
            )
            .unwrap()
    };

    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    launcher
        .launch_pending_sub_agents(&ticket, &group_id, &project_path, &LaunchOptions::default())
        .await
        .unwrap();

    let state = State::load(&config).unwrap();
    let group = state
        .multi_agent_groups
        .iter()
        .find(|g| g.group_id == group_id)
        .unwrap();
    assert_eq!(group.agent_ids.len(), 1, "only 1 slot, 1 agent launched");
    assert_eq!(
        group.pending_launches.len(),
        1,
        "1 sub-agent should stay pending"
    );
    // The first pending (claude-opus) should have been launched; gemini-pro is still pending
    assert_eq!(group.pending_launches[0].variant_key, "gemini-pro");
}

#[tokio::test]
async fn test_launch_pending_sub_agents_errors_on_unknown_delegator() {
    let temp_dir = TempDir::new().unwrap();
    let mut config = make_test_config(&temp_dir);
    config.agents.max_parallel = 10;
    // Intentionally do NOT add any delegators.

    let mock = Arc::new(MockTmuxClient::new());
    let launcher =
        Launcher::with_tmux_client(&config, Arc::<MockTmuxClient>::clone(&mock)).unwrap();
    let ticket = make_test_ticket("test-project");

    let group_id = {
        let mut state = State::load(&config).unwrap();
        state
            .create_multi_agent_group(
                &ticket.id,
                "review",
                "multi_model",
                vec![PendingSubAgent {
                    delegator_name: "does-not-exist".to_string(),
                    prompt: "p".to_string(),
                    variant_key: "does-not-exist".to_string(),
                }],
            )
            .unwrap()
    };

    let project_path = temp_dir
        .path()
        .join("projects")
        .join("test-project")
        .to_string_lossy()
        .to_string();

    let err = launcher
        .launch_pending_sub_agents(&ticket, &group_id, &project_path, &LaunchOptions::default())
        .await
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("does-not-exist"),
        "error should mention missing delegator name, got: {msg}"
    );
}

mod zellij_launch {
    use super::super::zellij_session::{
        launch_in_zellij_with_options, launch_in_zellij_with_relaunch_options,
    };
    use super::*;
    use crate::agents::zellij::{MockZellijClient, ZellijClient, ZellijError};
    use crate::config::LlmProvider;

    const PROMPT: &str = "Inspect the project and implement the ticket";

    fn project_path(config: &Config) -> String {
        config
            .projects_path()
            .join("test-project")
            .to_string_lossy()
            .into_owned()
    }

    fn command_file(config: &Config, uuid: &str) -> std::path::PathBuf {
        config
            .tickets_path()
            .join("operator/commands")
            .join(format!("{uuid}.sh"))
    }

    #[test]
    fn test_zellij_launch_writes_artifacts_and_persists_session() {
        let temp = TempDir::new().unwrap();
        let config = make_test_config(&temp);
        let mut ticket = make_test_ticket("test-project");
        ticket.ticket_type = "CUSTOM".into();
        let ticket_path = config
            .tickets_path()
            .join("in-progress")
            .join(&ticket.filename);
        std::fs::write(
            &ticket_path,
            format!(
                "---\nid: {}\nstatus: in-progress\n---\n\n{}\n",
                ticket.id, ticket.content
            ),
        )
        .unwrap();
        let client = Arc::new(MockZellijClient::new());
        let boundary: Arc<dyn ZellijClient> = Arc::<MockZellijClient>::clone(&client);
        let result = launch_in_zellij_with_options(
            &config,
            &boundary,
            &ticket,
            &project_path(&config),
            PROMPT,
            &LaunchOptions::default(),
            &make_test_operator_env(),
        )
        .unwrap();

        assert_eq!(result.session_name, "op:test-project:TASK-1234");
        assert_eq!(result.tab_name, result.session_name);
        Uuid::parse_str(&result.session_uuid).unwrap();
        let persisted = Ticket::from_file(&ticket_path).unwrap();
        assert_eq!(
            persisted.sessions.get("initial"),
            Some(&result.session_uuid)
        );
        let prompt_path = config
            .tickets_path()
            .join("operator/prompts")
            .join(format!("{}.txt", result.session_uuid));
        assert!(std::fs::read_to_string(&prompt_path)
            .unwrap()
            .contains(PROMPT));
        let script_path = command_file(&config, &result.session_uuid);
        let script = std::fs::read_to_string(&script_path).unwrap();
        assert!(script.contains(&project_path(&config)));
        assert!(script.contains("claude"));
        assert!(script.contains("sonnet"));
        assert!(script.contains(&result.session_uuid));
        assert!(script.contains(prompt_path.to_str().unwrap()));
        assert!(client
            .sent_texts()
            .contains(&(result.tab_name, format!("bash {}\n", script_path.display()))));
    }

    #[test]
    fn test_zellij_launch_sanitizes_names_and_distinguishes_subagents() {
        let temp = TempDir::new().unwrap();
        let config = make_test_config(&temp);
        let mut ticket = make_test_ticket("project.name");
        ticket.id = "TASK:1234".into();
        let boundary: Arc<dyn ZellijClient> = Arc::new(MockZellijClient::new());
        for (suffix, expected) in [
            (None, "op:project-name:TASK-1234"),
            (Some("agent.a"), "op:project-name:TASK-1234:agent-a"),
            (Some("agent.b"), "op:project-name:TASK-1234:agent-b"),
        ] {
            let options = LaunchOptions {
                session_suffix: suffix.map(str::to_owned),
                ..Default::default()
            };
            let result = launch_in_zellij_with_options(
                &config,
                &boundary,
                &ticket,
                &project_path(&config),
                PROMPT,
                &options,
                &make_test_operator_env(),
            )
            .unwrap();
            assert_eq!(result.tab_name, expected);
            assert_eq!(result.session_name, expected);
        }
    }

    #[test]
    fn test_zellij_launch_uses_provider_and_permission_options() {
        let temp = TempDir::new().unwrap();
        let mut config = make_test_config(&temp);
        let mut tool = config.llm_tools.detected[0].clone();
        tool.name = "codex".into();
        tool.command_template =
            "codex {{model_flag}}--session-id {{session_id}} --print-prompt-path {{prompt_file}}"
                .into();
        tool.yolo_flags = vec!["--full-auto".into()];
        config.llm_tools.detected.push(tool);
        for yolo_mode in [false, true] {
            let boundary: Arc<dyn ZellijClient> = Arc::new(MockZellijClient::new());
            let options = LaunchOptions {
                provider: Some(LlmProvider {
                    tool: "codex".into(),
                    model: "selected-model".into(),
                    ..Default::default()
                }),
                yolo_mode,
                ..Default::default()
            };
            let result = launch_in_zellij_with_options(
                &config,
                &boundary,
                &make_test_ticket("test-project"),
                &project_path(&config),
                PROMPT,
                &options,
                &make_test_operator_env(),
            )
            .unwrap();
            let script =
                std::fs::read_to_string(command_file(&config, &result.session_uuid)).unwrap();
            assert!(script.contains("codex"));
            assert!(script.contains("selected-model"));
            assert_eq!(script.contains("--full-auto"), yolo_mode);
        }
    }

    #[test]
    fn test_zellij_launch_rejects_unavailable_environment_before_side_effects() {
        for installed in [false, true] {
            let temp = TempDir::new().unwrap();
            let config = make_test_config(&temp);
            let client = Arc::new(MockZellijClient::new());
            client.set_available(installed);
            client.set_in_zellij(false);
            let boundary: Arc<dyn ZellijClient> = Arc::<MockZellijClient>::clone(&client);
            let error = launch_in_zellij_with_options(
                &config,
                &boundary,
                &make_test_ticket("test-project"),
                &project_path(&config),
                PROMPT,
                &LaunchOptions::default(),
                &make_test_operator_env(),
            )
            .unwrap_err();
            assert!(error.to_string().contains(if installed {
                "Not running inside zellij"
            } else {
                "zellij is not available"
            }));
            assert!(
                client.list_tab_names().unwrap().is_empty(),
                "expected empty"
            );
            assert_eq!(
                std::fs::read_dir(config.tickets_path().join("operator/prompts"))
                    .unwrap()
                    .count(),
                0
            );
            assert!(!config.tickets_path().join("operator/commands").exists());
        }
    }

    struct RejectCommandClient(MockZellijClient);

    impl ZellijClient for RejectCommandClient {
        fn check_available(&self) -> Result<(), ZellijError> {
            self.0.check_available()
        }
        fn check_in_zellij(&self) -> Result<(), ZellijError> {
            self.0.check_in_zellij()
        }
        fn list_tab_names(&self) -> Result<Vec<String>, ZellijError> {
            self.0.list_tab_names()
        }
        fn create_tab(&self, name: &str, cwd: &str) -> Result<(), ZellijError> {
            self.0.create_tab(name, cwd)
        }
        fn send_text(&self, tab: &str, text: &str) -> Result<(), ZellijError> {
            if text.starts_with("bash ") {
                Err(ZellijError::CommandFailed(
                    "command submission rejected".into(),
                ))
            } else {
                self.0.send_text(tab, text)
            }
        }
        fn read_screen(&self, tab: &str) -> Result<String, ZellijError> {
            self.0.read_screen(tab)
        }
        fn focus_tab(&self, tab: &str) -> Result<(), ZellijError> {
            self.0.focus_tab(tab)
        }
        fn close_tab(&self, tab: &str) -> Result<(), ZellijError> {
            self.0.close_tab(tab)
        }
    }

    #[test]
    fn test_zellij_launch_closes_tab_when_command_submission_fails() {
        let temp = TempDir::new().unwrap();
        let config = make_test_config(&temp);
        let boundary: Arc<dyn ZellijClient> =
            Arc::new(RejectCommandClient(MockZellijClient::new()));
        let error = launch_in_zellij_with_options(
            &config,
            &boundary,
            &make_test_ticket("test-project"),
            &project_path(&config),
            PROMPT,
            &LaunchOptions::default(),
            &make_test_operator_env(),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Failed to start LLM agent in zellij tab"));
        assert!(error.to_string().contains("command submission rejected"));
        assert!(
            boundary.list_tab_names().unwrap().is_empty(),
            "expected empty"
        );
    }

    #[test]
    fn test_zellij_relaunch_resumes_only_when_previous_prompt_exists() {
        for prompt_exists in [true, false] {
            let temp = TempDir::new().unwrap();
            let config = make_test_config(&temp);
            let resume_id = Uuid::new_v4().to_string();
            let prompts = config.tickets_path().join("operator/prompts");
            if prompt_exists {
                std::fs::write(prompts.join(format!("{resume_id}.txt")), "Previous prompt")
                    .unwrap();
            }
            let boundary: Arc<dyn ZellijClient> = Arc::new(MockZellijClient::new());
            let options = RelaunchOptions {
                launch_options: LaunchOptions::default(),
                resume_session_id: Some(resume_id.clone()),
                retry_reason: None,
            };
            let result = launch_in_zellij_with_relaunch_options(
                &config,
                &boundary,
                &make_test_ticket("test-project"),
                &project_path(&config),
                PROMPT,
                &options,
                &make_test_operator_env(),
            )
            .unwrap();
            assert_eq!(result.session_uuid == resume_id, prompt_exists);
            Uuid::parse_str(&result.session_uuid).unwrap();
            let script =
                std::fs::read_to_string(command_file(&config, &result.session_uuid)).unwrap();
            assert_eq!(script.contains("--resume"), prompt_exists);
            if prompt_exists {
                assert!(script.contains(&format!("--resume {resume_id}")));
            }
            let prompt_path = prompts.join(format!("{}.txt", result.session_uuid));
            assert!(script.contains(prompt_path.to_str().unwrap()));
            assert_eq!(
                std::fs::read_to_string(prompt_path).unwrap(),
                if prompt_exists {
                    "Previous prompt"
                } else {
                    PROMPT
                }
            );
        }
    }
}
