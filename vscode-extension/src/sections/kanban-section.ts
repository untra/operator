import * as vscode from "vscode";
import { StatusItem } from "../status-item";
import type { SectionContext, StatusSection, KanbanState, KanbanProviderState } from "./types";
import type { SectionId, SectionHealth } from "../generated";
import { getKanbanWorkspaces } from "../walkthrough";

/** Row label and icon per provider, keyed by the canonical slug. */
const PROVIDER_LABELS: Record<KanbanProviderState["provider"], string> = {
  operator: "Operator",
  jira: "Jira",
  linear: "Linear",
  github: "GitHub Projects",
  openspec: "OpenSpec",
};

const PROVIDER_ICONS: Record<KanbanProviderState["provider"], string> = {
  operator: "layout",
  jira: "operator-atlassian",
  linear: "operator-linear",
  github: "github",
  openspec: "checklist",
};

export class KanbanSection implements StatusSection {
  readonly sectionId: SectionId = "kanban";
  readonly prerequisites: SectionId[] = ["connections"];

  private state: KanbanState = { configured: false, providers: [] };

  isConfigured(): boolean {
    return this.state.configured;
  }

  health(): SectionHealth {
    return this.state.configured ? "Green" : "Red";
  }

  async check(ctx: SectionContext): Promise<void> {
    const config = await ctx.readConfigToml();
    const kanbanSection = config?.kanban as Record<string, unknown> | undefined;
    const providers: KanbanProviderState[] = [];

    if (kanbanSection) {
      // Parse Jira providers from config.toml
      const jiraSection = kanbanSection.jira as Record<string, unknown> | undefined;
      if (jiraSection) {
        for (const [domain, wsConfig] of Object.entries(jiraSection)) {
          const ws = wsConfig as Record<string, unknown>;
          if (ws.enabled === false) {
            continue;
          }
          const projects: KanbanProviderState["projects"] = [];
          const projectsSection = ws.projects as Record<string, unknown> | undefined;
          if (projectsSection) {
            for (const [projectKey, projConfig] of Object.entries(projectsSection)) {
              const proj = projConfig as Record<string, unknown>;
              projects.push({
                key: projectKey,
                collectionName: (proj.collection_name as string) || "dev_kanban",
                url: `https://${domain}/browse/${projectKey}`,
              });
            }
          }
          providers.push({
            provider: "jira",
            key: domain,
            enabled: ws.enabled !== false,
            displayName: domain,
            url: `https://${domain}`,
            projects,
          });
        }
      }

      // Parse Linear providers from config.toml
      const linearSection = kanbanSection.linear as Record<string, unknown> | undefined;
      if (linearSection) {
        for (const [teamId, wsConfig] of Object.entries(linearSection)) {
          const ws = wsConfig as Record<string, unknown>;
          if (ws.enabled === false) {
            continue;
          }
          const projects: KanbanProviderState["projects"] = [];
          const projectsSection = ws.projects as Record<string, unknown> | undefined;
          if (projectsSection) {
            for (const [projectKey, projConfig] of Object.entries(projectsSection)) {
              const proj = projConfig as Record<string, unknown>;
              projects.push({
                key: projectKey,
                collectionName: (proj.collection_name as string) || "dev_kanban",
                url: `https://linear.app/team/${projectKey}`,
              });
            }
          }
          providers.push({
            provider: "linear",
            key: teamId,
            enabled: ws.enabled !== false,
            displayName: teamId,
            url: "https://linear.app",
            projects,
          });
        }
      }

      // Parse GitHub Projects providers from config.toml
      const githubSection = kanbanSection.github as Record<string, unknown> | undefined;
      if (githubSection) {
        for (const [owner, wsConfig] of Object.entries(githubSection)) {
          const ws = wsConfig as Record<string, unknown>;
          if (ws.enabled === false) {
            continue;
          }
          const projects: KanbanProviderState["projects"] = [];
          const projectsSection = ws.projects as Record<string, unknown> | undefined;
          if (projectsSection) {
            for (const [projectKey, projConfig] of Object.entries(projectsSection)) {
              const proj = projConfig as Record<string, unknown>;
              // Project keys are GraphQL node IDs; we can't link directly to
              // them without the project number, so link to the owner's
              // projects index page.
              projects.push({
                key: projectKey,
                collectionName: (proj.collection_name as string) || "dev_kanban",
                url: `https://github.com/${owner}?tab=projects`,
              });
            }
          }
          providers.push({
            provider: "github",
            key: owner,
            enabled: ws.enabled !== false,
            displayName: owner,
            url: `https://github.com/${owner}?tab=projects`,
            projects,
          });
        }
      }

      // Parse OpenSpec roots from config.toml (experimental, pull-only;
      // no per-project sub-tables - the instance itself is the source)
      const openspecSection = kanbanSection.openspec as Record<string, unknown> | undefined;
      if (openspecSection) {
        for (const [instance, wsConfig] of Object.entries(openspecSection)) {
          const ws = wsConfig as Record<string, unknown>;
          if (ws.enabled === false) {
            continue;
          }
          providers.push({
            provider: "openspec",
            key: instance,
            enabled: ws.enabled !== false,
            displayName: (ws.root_path as string) || instance,
            url: "https://operator.untra.io/getting-started/kanban/openspec/",
            projects: [],
          });
        }
      }
    }

    // Fall back to env-var-based detection if config.toml has no kanban section
    if (providers.length === 0) {
      const workspaces = await getKanbanWorkspaces();
      for (const ws of workspaces) {
        providers.push({
          provider: ws.provider,
          key: ws.name,
          enabled: ws.configured,
          displayName: ws.name,
          url: ws.url,
          projects: [],
        });
      }
    }

    // The built-in board leads every list: it is always on, has no config
    // section to parse, and is what the other providers sync into.
    providers.unshift({
      provider: "operator",
      key: "operator",
      enabled: true,
      displayName: ".tickets",
      url: "https://operator.untra.io/getting-started/kanban/operator/",
      projects: [],
    });

    this.state = {
      configured: true,
      providers,
    };
  }

  getTopLevelItem(_ctx: SectionContext): StatusItem {
    return new StatusItem({
      label: "Kanban",
      description: this.state.configured ? this.getKanbanSummary() : "No provider connected",
      icon: this.state.configured ? "check" : "warning",
      collapsibleState: this.state.configured
        ? vscode.TreeItemCollapsibleState.Collapsed
        : vscode.TreeItemCollapsibleState.Expanded,
      sectionId: this.sectionId,
      command: this.state.configured
        ? undefined
        : {
            command: "operator.startKanbanOnboarding",
            title: "Configure Kanban",
          },
      health: this.health(),
    });
  }

  getChildren(_ctx: SectionContext, element?: StatusItem): StatusItem[] {
    // Workspace-level expansion: show project children
    if (element?.provider && element.workspaceKey && !element.projectKey) {
      return this.getKanbanProjectChildren(element.provider, element.workspaceKey);
    }

    // Top-level kanban children
    const items: StatusItem[] = [];

    if (this.state.configured) {
      for (const prov of this.state.providers) {
        const providerLabel = PROVIDER_LABELS[prov.provider];
        const providerIcon = PROVIDER_ICONS[prov.provider];
        items.push(
          new StatusItem({
            label: providerLabel,
            description: prov.displayName,
            icon: providerIcon,
            tooltip: prov.url,
            collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
            command: {
              command: "vscode.open",
              title: "Open in Browser",
              arguments: [vscode.Uri.parse(prov.url)],
            },
            contextValue: "kanbanWorkspace",
            provider: prov.provider,
            workspaceKey: prov.key,
            sectionId: this.sectionId,
          }),
        );
      }

      items.push(
        new StatusItem({
          label: "Add Provider",
          icon: "add",
          command: {
            command: "operator.startKanbanOnboarding",
            title: "Add Kanban Provider",
          },
          sectionId: this.sectionId,
        }),
      );
    } else {
      items.push(
        new StatusItem({
          label: "Configure Jira",
          icon: "operator-atlassian",
          command: {
            command: "operator.configureJira",
            title: "Configure Jira",
          },
          sectionId: this.sectionId,
        }),
      );
      items.push(
        new StatusItem({
          label: "Configure Linear",
          icon: "operator-linear",
          command: {
            command: "operator.configureLinear",
            title: "Configure Linear",
          },
          sectionId: this.sectionId,
        }),
      );
    }

    return items;
  }

  private getKanbanProjectChildren(provider: string, workspaceKey: string): StatusItem[] {
    const items: StatusItem[] = [];
    const prov = this.state.providers.find(
      (p) => p.provider === provider && p.key === workspaceKey,
    );
    if (!prov) {
      return items;
    }

    for (const proj of prov.projects) {
      items.push(
        new StatusItem({
          label: proj.key,
          description: proj.collectionName,
          icon: "project",
          tooltip: proj.url,
          command: {
            command: "vscode.open",
            title: "Open in Browser",
            arguments: [vscode.Uri.parse(proj.url)],
          },
          contextValue: "kanbanSyncConfig",
          provider: prov.provider,
          workspaceKey: prov.key,
          projectKey: proj.key,
          sectionId: this.sectionId,
        }),
      );
    }

    const addLabel =
      provider === "jira"
        ? "Add Jira Project"
        : provider === "linear"
          ? "Add Linear Workspace"
          : "Add GitHub Project";
    const addCommand =
      provider === "jira"
        ? "operator.addJiraProject"
        : provider === "linear"
          ? "operator.addLinearTeam"
          : "operator.addGithubProject";
    items.push(
      new StatusItem({
        label: addLabel,
        icon: "add",
        command: {
          command: addCommand,
          title: addLabel,
          arguments: [workspaceKey],
        },
        sectionId: this.sectionId,
      }),
    );

    return items;
  }

  private getKanbanSummary(): string {
    const prov = this.state.providers[0];
    if (!prov) {
      return "";
    }
    const provider =
      prov.provider === "jira" ? "Jira" : prov.provider === "linear" ? "Linear" : "GitHub";
    return `${provider}: ${prov.displayName}`;
  }
}
