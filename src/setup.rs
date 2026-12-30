//! Non-interactive setup for operator workspace initialization
//!
//! This module provides CLI-based setup functionality that mirrors
//! the TUI setup wizard but can be run non-interactively with flags.

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::PathBuf;

use crate::agents::{generate_status_script, generate_tmux_conf};
use crate::config::{CollectionPreset, Config, SessionWrapperType};
use crate::templates::TemplateType;

/// Common optional fields that can be configured for TASK and propagated to other types
pub const COMMON_OPTIONAL_FIELDS: &[&str] = &["priority", "points", "user_story"];

/// Options for workspace setup
#[derive(Debug, Clone, Default)]
pub struct SetupOptions {
    /// Collection preset to use
    pub preset: CollectionPreset,
    /// Overwrite existing files
    pub force: bool,
    /// Optional fields to include (propagated to all types)
    /// Only common fields (priority, points, `user_story`) are filtered
    pub task_fields: Vec<String>,
    /// Working directory (parent of .tickets/)
    pub working_dir: Option<PathBuf>,
    /// Kanban provider to configure: jira, linear
    pub kanban_provider: Option<String>,
    /// Preferred LLM tool (e.g., claude, codex, gemini, or any configured tool)
    pub llm_tool: Option<String>,
    /// Whether to use git worktrees for per-ticket isolation (default: false)
    pub use_worktrees: bool,
    /// Session wrapper chosen during setup; `None` leaves the configured value
    pub wrapper: Option<SessionWrapperType>,
    /// Acceptance criteria body; `None` writes the shipped template
    pub acceptance_criteria: Option<String>,
    /// Issue types for a `Custom` preset (e.g. a merged hosted selection)
    pub custom_collection: Vec<String>,
    /// Collection to activate after scaffolding
    pub active_collection: Option<String>,
    /// Hosted collections to scaffold: (manifest, files, `icon_svg`)
    pub hosted_collections: Vec<FetchedCollection>,
    /// Model providers declared during setup
    pub model_servers: Vec<crate::config::ModelServer>,
    /// Default execution target selected during setup.
    pub execution_target: Option<crate::config::TargetDef>,
}

/// A hosted collection resolved for scaffolding.
pub type FetchedCollection = (
    crate::collections::manifest::CollectionManifest,
    Vec<(String, String, Option<String>)>,
    Option<String>,
);

/// Result of setup operation
#[derive(Debug)]
pub struct SetupResult {
    pub directories_created: Vec<PathBuf>,
    pub files_created: Vec<PathBuf>,
    pub files_skipped: Vec<PathBuf>,
    pub config_path: PathBuf,
    /// Projects discovered during initialization, with git info
    pub discovered: Vec<crate::projects::DiscoveredProject>,
}

/// Parse collection preset from string
pub fn parse_collection_preset(s: &str) -> Result<CollectionPreset> {
    match s.to_lowercase().as_str() {
        "simple" => Ok(CollectionPreset::Simple),
        "dev-kanban" | "devkanban" | "dev_kanban" => Ok(CollectionPreset::DevKanban),
        "devops-kanban" | "devopskanban" | "devops_kanban" => Ok(CollectionPreset::DevopsKanban),
        other => bail!(
            "Unknown collection preset: '{other}'. Valid options: simple, dev-kanban, devops-kanban"
        ),
    }
}

/// Initialize workspace with the given options
pub fn initialize_workspace(config: &mut Config, options: &SetupOptions) -> Result<SetupResult> {
    config.acquire_ownership()?;
    let tickets_path = config.tickets_path();
    let mut result = SetupResult {
        directories_created: Vec::new(),
        files_created: Vec::new(),
        files_skipped: Vec::new(),
        config_path: config.operator_config_path_for(),
        discovered: Vec::new(),
    };

    // Create directories
    let dirs = [
        tickets_path.join("queue"),
        tickets_path.join("in-progress"),
        tickets_path.join("completed"),
        tickets_path.join("templates"),
        tickets_path.join("operator"),
        tickets_path.join("operator").join("templates"),
    ];

    for dir in &dirs {
        if !dir.exists() {
            fs::create_dir_all(dir)
                .with_context(|| format!("Failed to create directory: {}", dir.display()))?;
            result.directories_created.push(dir.clone());
        }
    }

    // Get effective issue types from preset
    let issue_types = if options.preset == CollectionPreset::Custom {
        if options.custom_collection.is_empty() {
            config.templates.collection.clone()
        } else {
            options.custom_collection.clone()
        }
    } else {
        options.preset.issue_types()
    };

    // Write template files
    for template_type in TemplateType::all() {
        let type_str = template_type.as_str();
        if !issue_types.contains(&type_str.to_string()) {
            continue;
        }

        // Write markdown template
        let md_filename = template_filename(*template_type);
        let md_path = tickets_path.join("templates").join(md_filename);
        write_file_if_allowed(
            &md_path,
            template_type.template_content(),
            options.force,
            &mut result,
        )?;

        // Write JSON schema (with field filtering applied)
        let json_filename = schema_filename(*template_type);
        let json_path = tickets_path.join("templates").join(json_filename);
        let filtered_schema = filter_schema_fields(template_type.schema(), &options.task_fields)?;
        write_file_if_allowed(&json_path, &filtered_schema, options.force, &mut result)?;
    }

    // Write operator template files for interpolation
    let operator_templates = tickets_path.join("operator").join("templates");
    write_file_if_allowed(
        &operator_templates.join("ACCEPTANCE_CRITERIA.md"),
        options
            .acceptance_criteria
            .as_deref()
            .unwrap_or(include_str!("templates/ACCEPTANCE_CRITERIA.md")),
        options.force,
        &mut result,
    )?;
    write_file_if_allowed(
        &operator_templates.join("DEFINITION_OF_DONE.md"),
        include_str!("templates/DEFINITION_OF_DONE.md"),
        options.force,
        &mut result,
    )?;
    write_file_if_allowed(
        &operator_templates.join("DEFINITION_OF_READY.md"),
        include_str!("templates/DEFINITION_OF_READY.md"),
        options.force,
        &mut result,
    )?;

    for (manifest, files, icon_svg) in &options.hosted_collections {
        crate::startup::templates::write_fetched_collection(
            &tickets_path.join("templates"),
            manifest,
            files,
            icon_svg.as_deref(),
        )?;
    }

    config.templates.preset = options.preset;
    if options.preset == CollectionPreset::Custom {
        config.templates.collection = issue_types;
    } else {
        config.templates.collection.clear();
    }
    if let Some(active) = &options.active_collection {
        config.templates.active_collection = Some(active.clone());
    }

    config.git.use_worktrees = options.use_worktrees;

    if let Some(wrapper) = options.wrapper {
        config.sessions.wrapper = wrapper;
    }
    if let Some(tool) = &options.llm_tool {
        config.llm_tools.default_tool = Some(tool.clone());
    }
    for server in &options.model_servers {
        if !config.model_servers.iter().any(|s| s.name == server.name) {
            config.model_servers.push(server.clone());
        }
    }
    if let Some(target) = &options.execution_target {
        config.launch.target = Some(target.name.clone());
        if !matches!(target.kind, crate::config::TargetKind::Local) {
            if let Some(existing) = config.targets.iter_mut().find(|t| t.name == target.name) {
                existing.clone_from(target);
            } else {
                config.targets.push(target.clone());
            }
        }
    }

    generate_tmux_config(config)?;

    result.discovered = crate::projects::discover_projects_with_git(&config.projects_path());
    config.projects = result.discovered.iter().map(|p| p.name.clone()).collect();

    Ok(result)
}

/// Get template filename for a template type
fn template_filename(template_type: TemplateType) -> &'static str {
    match template_type {
        TemplateType::Feature => "feature.md",
        TemplateType::Fix => "fix.md",
        TemplateType::Task => "task.md",
        TemplateType::Spike => "spike.md",
        TemplateType::Investigation => "investigation.md",
        TemplateType::Assess => "assess.md",
        TemplateType::Sync => "sync.md",
        TemplateType::Init => "init.md",
    }
}

/// Get schema filename for a template type
fn schema_filename(template_type: TemplateType) -> &'static str {
    match template_type {
        TemplateType::Feature => "feature.json",
        TemplateType::Fix => "fix.json",
        TemplateType::Task => "task.json",
        TemplateType::Spike => "spike.json",
        TemplateType::Investigation => "investigation.json",
        TemplateType::Assess => "assess.json",
        TemplateType::Sync => "sync.json",
        TemplateType::Init => "init.json",
    }
}

/// Write file if it doesn't exist or force is true
fn write_file_if_allowed(
    path: &PathBuf,
    content: &str,
    force: bool,
    result: &mut SetupResult,
) -> Result<()> {
    if path.exists() && !force {
        result.files_skipped.push(path.clone());
        return Ok(());
    }

    fs::write(path, content)
        .with_context(|| format!("Failed to write file: {}", path.display()))?;
    result.files_created.push(path.clone());
    Ok(())
}

/// Filter out disabled common fields from a JSON schema
/// Only filters common optional fields (priority, context)
/// Type-specific fields (severity, scope, etc.) are preserved
pub fn filter_schema_fields(schema_json: &str, enabled_fields: &[String]) -> Result<String> {
    let mut schema: serde_json::Value =
        serde_json::from_str(schema_json).context("Failed to parse schema JSON")?;

    if let Some(fields) = schema.get_mut("fields").and_then(|f| f.as_array_mut()) {
        fields.retain(|field| {
            if let Some(name) = field.get("name").and_then(|n| n.as_str()) {
                // Keep if not a common optional field, or if it's enabled
                if COMMON_OPTIONAL_FIELDS.contains(&name) {
                    enabled_fields.contains(&name.to_string())
                } else {
                    true // Keep type-specific fields
                }
            } else {
                true // Keep if no name (shouldn't happen)
            }
        });

        // Renumber display_order to be consecutive
        for (i, field) in fields.iter_mut().enumerate() {
            if let Some(obj) = field.as_object_mut() {
                obj.insert("display_order".to_string(), serde_json::json!(i));
            }
        }
    }

    serde_json::to_string_pretty(&schema).context("Failed to serialize filtered schema")
}

/// Generate tmux configuration files
fn generate_tmux_config(config: &mut Config) -> Result<()> {
    let state_path = config.state_path();
    let tmux_conf_path = config.tmux_config_path();
    let status_script_path = config.tmux_status_script_path();

    // Ensure parent directory exists
    if let Some(parent) = tmux_conf_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmux_conf_content = generate_tmux_conf(&status_script_path, &state_path);
    fs::write(&tmux_conf_path, tmux_conf_content)?;

    let status_script_content = generate_status_script();
    fs::write(&status_script_path, status_script_content)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&status_script_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&status_script_path, perms)?;
    }

    config.tmux.config_generated = true;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_parse_collection_preset_simple() {
        assert_eq!(
            parse_collection_preset("simple").unwrap(),
            CollectionPreset::Simple
        );
        assert_eq!(
            parse_collection_preset("SIMPLE").unwrap(),
            CollectionPreset::Simple
        );
    }

    #[test]
    fn test_parse_collection_preset_dev_kanban() {
        assert_eq!(
            parse_collection_preset("dev-kanban").unwrap(),
            CollectionPreset::DevKanban
        );
        assert_eq!(
            parse_collection_preset("devkanban").unwrap(),
            CollectionPreset::DevKanban
        );
        assert_eq!(
            parse_collection_preset("dev_kanban").unwrap(),
            CollectionPreset::DevKanban
        );
    }

    #[test]
    fn test_parse_collection_preset_devops_kanban() {
        assert_eq!(
            parse_collection_preset("devops-kanban").unwrap(),
            CollectionPreset::DevopsKanban
        );
        assert_eq!(
            parse_collection_preset("devopskanban").unwrap(),
            CollectionPreset::DevopsKanban
        );
    }

    #[test]
    fn test_parse_collection_preset_invalid() {
        assert!(parse_collection_preset("invalid").is_err());
    }

    #[test]
    fn test_setup_options_default() {
        let options = SetupOptions::default();
        // CollectionPreset defaults to DevKanban via its #[default] attribute
        assert_eq!(options.preset, CollectionPreset::DevKanban);
        assert!(!options.force);
        assert!(options.working_dir.is_none());
        assert!(options.kanban_provider.is_none());
        assert!(options.llm_tool.is_none());
    }

    #[test]
    fn test_template_filename() {
        assert_eq!(template_filename(TemplateType::Feature), "feature.md");
        assert_eq!(template_filename(TemplateType::Fix), "fix.md");
        assert_eq!(template_filename(TemplateType::Task), "task.md");
        assert_eq!(template_filename(TemplateType::Spike), "spike.md");
        assert_eq!(
            template_filename(TemplateType::Investigation),
            "investigation.md"
        );
    }

    #[test]
    fn test_schema_filename() {
        assert_eq!(schema_filename(TemplateType::Feature), "feature.json");
        assert_eq!(schema_filename(TemplateType::Fix), "fix.json");
        assert_eq!(schema_filename(TemplateType::Task), "task.json");
    }

    #[test]
    fn test_initialize_workspace_creates_directories() {
        let temp_dir = TempDir::new().unwrap();
        let tickets_path = temp_dir.path().join(".tickets");

        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();

        let options = SetupOptions::default();
        let result = initialize_workspace(&mut config, &options).unwrap();

        assert!(!result.directories_created.is_empty(), "expected non-empty");
        assert!(tickets_path.join("queue").exists());
        assert!(tickets_path.join("in-progress").exists());
        assert!(tickets_path.join("completed").exists());
        assert!(tickets_path.join("templates").exists());
        assert!(tickets_path.join("operator").exists());
    }

    #[test]
    fn test_initialize_workspace_creates_task_template() {
        let temp_dir = TempDir::new().unwrap();
        let tickets_path = temp_dir.path().join(".tickets");

        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();

        let options = SetupOptions {
            preset: CollectionPreset::Simple,
            ..Default::default()
        };
        initialize_workspace(&mut config, &options).unwrap();

        // Simple preset should create TASK template
        assert!(tickets_path.join("templates/task.md").exists());
        assert!(tickets_path.join("templates/task.json").exists());
    }

    #[test]
    fn test_initialize_workspace_skips_existing_without_force() {
        let temp_dir = TempDir::new().unwrap();
        let tickets_path = temp_dir.path().join(".tickets");
        fs::create_dir_all(tickets_path.join("templates")).unwrap();

        // Create an existing file
        let existing_file = tickets_path.join("templates/task.md");
        fs::write(&existing_file, "existing content").unwrap();

        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();

        let options = SetupOptions {
            force: false,
            ..Default::default()
        };
        let result = initialize_workspace(&mut config, &options).unwrap();

        // File should be in skipped list
        assert!(result.files_skipped.iter().any(|p| p.ends_with("task.md")));

        // Content should be unchanged
        let content = fs::read_to_string(&existing_file).unwrap();
        assert_eq!(content, "existing content");
    }

    #[test]
    fn test_initialize_workspace_overwrites_with_force() {
        let temp_dir = TempDir::new().unwrap();
        let tickets_path = temp_dir.path().join(".tickets");
        fs::create_dir_all(tickets_path.join("templates")).unwrap();

        // Create an existing file
        let existing_file = tickets_path.join("templates/task.md");
        fs::write(&existing_file, "existing content").unwrap();

        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();

        let options = SetupOptions {
            force: true,
            ..Default::default()
        };
        let result = initialize_workspace(&mut config, &options).unwrap();

        // File should be in created list
        assert!(result.files_created.iter().any(|p| p.ends_with("task.md")));

        // Content should be overwritten
        let content = fs::read_to_string(&existing_file).unwrap();
        assert_ne!(content, "existing content");
    }

    #[test]
    fn test_initialize_workspace_discovers_projects() {
        let temp_dir = TempDir::new().unwrap();
        let tickets_path = temp_dir.path().join(".tickets");

        // Create some project directories with .git and/or CLAUDE.md
        let project_a = temp_dir.path().join("project-a");
        fs::create_dir(&project_a).unwrap();
        fs::create_dir(project_a.join(".git")).unwrap();
        fs::File::create(project_a.join("CLAUDE.md")).unwrap();

        let project_b = temp_dir.path().join("project-b");
        fs::create_dir(&project_b).unwrap();
        fs::create_dir(project_b.join(".git")).unwrap();
        // No CLAUDE.md - should still be discovered (git repo)

        let project_c = temp_dir.path().join("project-c");
        fs::create_dir(&project_c).unwrap();
        fs::File::create(project_c.join("CLAUDE.md")).unwrap();
        // No .git - should still be discovered (LLM marker)

        let project_d = temp_dir.path().join("project-d");
        fs::create_dir(&project_d).unwrap();
        // No .git, no CLAUDE.md - should NOT be discovered

        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();
        // Projects path is the temp dir root (where project subdirs are)
        config.paths.projects = temp_dir.path().to_string_lossy().to_string();

        let options = SetupOptions::default();
        initialize_workspace(&mut config, &options).unwrap();

        // Should discover project-a, project-b, project-c but NOT project-d
        assert_eq!(config.projects.len(), 3);
        assert!(config.projects.contains(&"project-a".to_string()));
        assert!(config.projects.contains(&"project-b".to_string()));
        assert!(config.projects.contains(&"project-c".to_string()));
        assert!(!config.projects.contains(&"project-d".to_string()));
    }

    #[test]
    fn test_initialize_workspace_discovers_no_projects_in_empty_dir() {
        let temp_dir = TempDir::new().unwrap();
        let tickets_path = temp_dir.path().join(".tickets");

        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();
        config.paths.projects = temp_dir.path().to_string_lossy().to_string();

        let options = SetupOptions::default();
        initialize_workspace(&mut config, &options).unwrap();

        // No projects should be discovered
        assert!(config.projects.is_empty(), "{:?}", config.projects);
    }

    // --- Wizard choices that were previously collected and dropped ---

    fn workspace_config(temp_dir: &TempDir) -> Config {
        let tickets_path = temp_dir.path().join(".tickets");
        let mut config = Config::default();
        config.paths.tickets = tickets_path.to_string_lossy().to_string();
        config.paths.state = tickets_path.join("operator").to_string_lossy().to_string();
        config.paths.projects = temp_dir.path().to_string_lossy().to_string();
        config
    }

    #[test]
    fn test_initialize_workspace_persists_session_wrapper() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);

        let options = SetupOptions {
            wrapper: Some(SessionWrapperType::Zellij),
            ..Default::default()
        };
        initialize_workspace(&mut config, &options).unwrap();

        assert_eq!(config.sessions.wrapper, SessionWrapperType::Zellij);
    }

    #[test]
    fn test_initialize_workspace_leaves_wrapper_untouched_when_unset() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);
        config.sessions.wrapper = SessionWrapperType::Cmux;

        initialize_workspace(&mut config, &SetupOptions::default()).unwrap();

        assert_eq!(config.sessions.wrapper, SessionWrapperType::Cmux);
    }

    #[test]
    fn test_initialize_workspace_persists_use_worktrees() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);

        let options = SetupOptions {
            use_worktrees: true,
            ..Default::default()
        };
        initialize_workspace(&mut config, &options).unwrap();

        assert!(config.git.use_worktrees);
    }

    #[test]
    fn test_initialize_workspace_writes_custom_acceptance_criteria() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);

        let options = SetupOptions {
            acceptance_criteria: Some("- ships on a tuesday".to_string()),
            ..Default::default()
        };
        initialize_workspace(&mut config, &options).unwrap();

        let written = fs::read_to_string(
            temp_dir
                .path()
                .join(".tickets/operator/templates/ACCEPTANCE_CRITERIA.md"),
        )
        .unwrap();
        assert_eq!(written, "- ships on a tuesday");
    }

    #[test]
    fn test_initialize_workspace_applies_llm_tool() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);

        let options = SetupOptions {
            llm_tool: Some("claude".to_string()),
            ..Default::default()
        };
        initialize_workspace(&mut config, &options).unwrap();

        assert_eq!(config.llm_tools.default_tool.as_deref(), Some("claude"));
    }

    #[test]
    fn test_initialize_workspace_upserts_default_coder_target() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);
        let target = crate::config::TargetDef {
            name: crate::config::DEFAULT_CODER_TARGET_NAME.to_string(),
            display_name: Some("Coder".to_string()),
            kind: crate::config::TargetKind::Coder(crate::config::CoderConfig {
                template: "operator-agent".to_string(),
                ..Default::default()
            }),
        };

        for _ in 0..2 {
            initialize_workspace(
                &mut config,
                &SetupOptions {
                    execution_target: Some(target.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        assert_eq!(
            config.launch.target.as_deref(),
            Some(crate::config::DEFAULT_CODER_TARGET_NAME)
        );
        assert_eq!(config.targets, [target]);
    }

    #[test]
    fn test_initialize_workspace_does_not_save() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = workspace_config(&temp_dir);

        initialize_workspace(&mut config, &SetupOptions::default()).unwrap();

        assert!(
            !config.operator_config_path_for().exists(),
            "initialize_workspace must leave persistence to the caller"
        );
    }
}
