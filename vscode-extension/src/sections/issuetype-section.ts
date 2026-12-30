import { WorkflowItem } from "../workflow-actions";
import * as vscode from "vscode";
import { StatusItem } from "../status-item";
import type { SectionContext, StatusSection } from "./types";
import type { SectionId, SectionHealth } from "../generated";
import type { IssueTypeSummary } from "../generated/IssueTypeSummary";
import { DEFAULT_ISSUE_TYPES, GLYPH_TO_ICON, COLOR_TO_THEME } from "../issuetype-service";
import { discoverApiUrl, OperatorApiClient } from "../api-client";

interface IssueTypeState {
  apiAvailable: boolean;
  types: IssueTypeSummary[];
}

export class IssueTypeSection implements StatusSection {
  readonly sectionId: SectionId = "issuetypes";
  readonly prerequisites: SectionId[] = ["kanban"];

  private state: IssueTypeState = { apiAvailable: false, types: [] };

  health(): SectionHealth {
    if (!this.state.apiAvailable) {
      return "Yellow";
    }
    return this.state.types.length > 0 ? "Green" : "Yellow";
  }

  async check(ctx: SectionContext): Promise<void> {
    // Try fetching from API
    try {
      const client = new OperatorApiClient(await discoverApiUrl(ctx.ticketsDir));
      const types: IssueTypeSummary[] = await client.listIssueTypes();
      this.state = { apiAvailable: true, types };
      return;
    } catch {
      // API not available
    }

    // Fall back to defaults
    this.state = { apiAvailable: false, types: [...DEFAULT_ISSUE_TYPES] };
  }

  getTopLevelItem(_ctx: SectionContext): StatusItem {
    const count = this.state.types.length;
    if (this.state.apiAvailable) {
      return new StatusItem({
        label: "Workflows",
        tooltip: "Workflows are issue types: each defines the step graph a ticket runs.",
        description: `${count} workflow${count !== 1 ? "s" : ""}`,
        icon: "check",
        collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
        sectionId: this.sectionId,
        health: this.health(),
      });
    }

    return new StatusItem({
      label: "Workflows",
      tooltip: "Workflows are issue types: each defines the step graph a ticket runs.",
      description: "built-in defaults (API offline)",
      icon: "warning",
      collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
      sectionId: this.sectionId,
      health: this.health(),
    });
  }

  getChildren(_ctx: SectionContext, _element?: StatusItem): StatusItem[] {
    const items: StatusItem[] = [];

    for (const type of this.state.types) {
      const iconName = GLYPH_TO_ICON[type.glyph] ?? "file";
      const themeColorId = type.color ? COLOR_TO_THEME[type.color] : undefined;
      const modeLabel = type.mode === "autonomous" ? "autonomous" : "paired";

      items.push(
        new WorkflowItem(type, this.state.apiAvailable, {
          label: type.key,
          description: `${type.name} · ${modeLabel}`,
          icon: iconName,
          tooltip: `${type.description}\nSource: ${type.source} · ${type.stepCount} steps`,
          sectionId: this.sectionId,
        }),
      );

      // Apply color to the icon if available
      const item = items[items.length - 1]!;
      if (themeColorId) {
        item.iconPath = new vscode.ThemeIcon(iconName, new vscode.ThemeColor(themeColorId));
      }
    }

    if (this.state.apiAvailable) {
      items.push(
        new StatusItem({
          label: "Manage Workflows",
          icon: "gear",
          command: {
            command: "operator.openIssueTypes",
            title: "Manage Workflows",
          },
          sectionId: this.sectionId,
        }),
      );
    }

    return items;
  }
}
