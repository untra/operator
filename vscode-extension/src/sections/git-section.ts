import * as vscode from "vscode";
import { StatusItem } from "../status-item";
import type { SectionContext, StatusSection } from "./types";
import type { GitStatusResponse, SectionHealth, SectionId } from "../generated";
import { gitProviderCatalog } from "../generated/GitProviderCatalog";
import { currentConnection } from "../connection";
import { OperatorApiClient } from "../api-client";

type Provider = (typeof gitProviderCatalog)[number];

function connect(provider?: Provider): vscode.Command {
  return {
    command: "operator.startGitOnboarding",
    title: provider ? `Configure ${provider.label}` : "Choose Git provider",
    arguments: provider ? [provider.slug] : [],
  };
}

function object(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null ? { ...value } : {};
}

function localStatus(raw: unknown): GitStatusResponse {
  const git = object(raw);
  const enabled = gitProviderCatalog.filter(
    (p) => p.onboardable && object(git[p.configKey]).enabled === true,
  );
  const provider =
    gitProviderCatalog.find((p) => p.configKey === git.provider) ??
    (git.provider === undefined && enabled.length === 1 ? enabled[0] : undefined);
  const forge = provider ? object(git[provider.configKey]) : {};
  const tokenEnv = provider?.onboardable
    ? typeof forge.token_env === "string"
      ? forge.token_env
      : `${provider.slug.toUpperCase()}_TOKEN`
    : null;
  return {
    provider: provider?.slug ?? null,
    enabled_providers: enabled.map((p) => p.slug),
    host: typeof forge.host === "string" ? forge.host : null,
    token_env: tokenEnv,
    token_present: Boolean(tokenEnv && process.env[tokenEnv]),
    branch_format: typeof git.branch_format === "string" ? git.branch_format : "",
    use_worktrees: git.use_worktrees === true,
  };
}

export class GitSection implements StatusSection {
  readonly sectionId: SectionId = "git";
  readonly prerequisites: SectionId[] = ["connections"];
  private state?: GitStatusResponse;
  private offline = false;

  private get provider() {
    const enabled = this.state?.enabled_providers;
    const slug = this.state?.provider ?? (enabled?.length === 1 ? enabled[0] : undefined);
    return gitProviderCatalog.find((p) => p.slug === slug);
  }

  isConfigured(): boolean {
    return Boolean(this.provider);
  }

  health(): SectionHealth {
    if (!this.provider) {
      return "Red";
    }
    if (!this.provider.onboardable) {
      return "Gray";
    }
    return this.state?.token_present && !this.offline ? "Green" : "Yellow";
  }

  async check(ctx: Pick<SectionContext, "readConfigToml">): Promise<void> {
    const { origin, assessment, selection } = currentConnection();
    if (assessment?.connected && origin) {
      try {
        this.state = await new OperatorApiClient(origin).gitStatus();
        this.offline = false;
        return;
      } catch {
        this.state = undefined;
      }
    }
    this.offline = true;
    if (selection.kind !== "hosted") {
      this.state = localStatus((await ctx.readConfigToml())?.git);
    } else {
      this.state = undefined;
    }
  }

  getTopLevelItem(_ctx: Pick<SectionContext, "readConfigToml">): StatusItem {
    const provider = this.provider;
    return new StatusItem({
      label: "Git",
      description: provider
        ? provider.label
        : this.state?.enabled_providers.length
          ? "Choose provider"
          : this.state
            ? "Not configured"
            : "Operator unavailable",
      icon: provider ? provider.icon : "source-control",
      sectionId: this.sectionId,
      collapsibleState: provider
        ? vscode.TreeItemCollapsibleState.Collapsed
        : vscode.TreeItemCollapsibleState.Expanded,
      command: provider ? undefined : connect(),
      health: this.health(),
    });
  }

  getChildren(_ctx: Pick<SectionContext, "readConfigToml">): StatusItem[] {
    const provider = this.provider;
    const state = this.state;
    if (!provider || !state) {
      return gitProviderCatalog
        .filter((p) => p.onboardable)
        .map(
          (p) =>
            new StatusItem({
              label: p.label,
              icon: p.icon,
              sectionId: this.sectionId,
              command: connect(p),
            }),
        );
    }
    const command = provider.onboardable ? connect(provider) : undefined;
    const items = [
      new StatusItem({
        label: "Provider",
        description: provider.onboardable ? provider.label : `${provider.label} (detection only)`,
        icon: provider.icon,
        sectionId: this.sectionId,
        command,
      }),
    ];
    if (state.host) {
      items.push(
        new StatusItem({
          label: "Host",
          description: state.host,
          icon: "globe",
          sectionId: this.sectionId,
          command,
        }),
      );
    }
    if (state.token_env && provider.onboardable) {
      const availability = state.token_present ? "Set" : "Missing";
      items.push(
        new StatusItem({
          label: state.token_env,
          description: this.offline
            ? `${availability} locally (Operator unverified)`
            : `${availability} on Operator`,
          icon: state.token_present ? "key" : "warning",
          sectionId: this.sectionId,
          command,
        }),
      );
    }
    if (state.branch_format) {
      items.push(
        new StatusItem({
          label: "Branch Format",
          description: state.branch_format,
          icon: "git-branch",
          sectionId: this.sectionId,
        }),
      );
    }
    items.push(
      new StatusItem({
        label: "Worktrees",
        description: state.use_worktrees ? "Enabled" : "Disabled",
        icon: "git-merge",
        sectionId: this.sectionId,
      }),
    );
    return items;
  }
}
