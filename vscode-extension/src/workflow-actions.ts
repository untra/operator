import * as vscode from "vscode";
import { StatusItem, type StatusItemOptions } from "./status-item";
import type { IssueTypeSummary } from "./generated/IssueTypeSummary";
import { openOperatorUi, type OperatorUiRoute } from "./open-operator-ui";

export type WorkflowIdentity = Pick<IssueTypeSummary, "key" | "collection">;

export class WorkflowItem extends StatusItem {
  constructor(
    readonly workflow: WorkflowIdentity,
    readonly online: boolean,
    options: StatusItemOptions,
  ) {
    super({
      ...options,
      contextValue: "workflow",
      command: {
        command: "operator.workflowActions",
        title: "Workflow actions",
        arguments: [{ key: workflow.key, collection: workflow.collection }, online],
      },
    });
  }
}

interface WorkflowAction extends vscode.QuickPickItem {
  command?: string;
  route?: OperatorUiRoute;
  query?: Record<string, string>;
}

export function workflowActionItems(
  { key, collection }: WorkflowIdentity,
  apiAvailable: boolean,
): WorkflowAction[] {
  if (!apiAvailable) {
    return [
      { label: "Connect to Operator to act on workflows", command: "operator.chooseConnection" },
    ];
  }
  return [
    {
      label: "Create ticket from this workflow",
      route: "create-tickets",
      query: collection ? { workflow: `${collection}/${key}` } : undefined,
    },
    { label: "View workflow", route: "issuetypes", query: { key } },
    {
      label: "View export formats",
      detail: "exports render per ticket",
      command: "operator.openWorkflows",
    },
    { label: "Manage workflows", command: "operator.openIssueTypes" },
  ];
}

export async function runWorkflowAction(
  action: WorkflowAction,
  dir: string | undefined,
): Promise<void> {
  if (action.command) {
    await vscode.commands.executeCommand(action.command);
  } else if (action.route) {
    await openOperatorUi(dir, action.route, undefined, action.query);
  }
}

export async function showWorkflowActions(
  workflow: WorkflowIdentity,
  online: boolean,
  dir: string | undefined,
): Promise<void> {
  const choice = await vscode.window.showQuickPick(workflowActionItems(workflow, online), {
    title: workflow.key,
  });
  if (choice) {
    await runWorkflowAction(choice, dir);
  }
}
