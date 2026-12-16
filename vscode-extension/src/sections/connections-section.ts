import * as vscode from "vscode";
import { assessConnection } from "../connection-assessment";

import { StatusItem } from "../status-item";
import type { SectionContext, StatusSection, WebhookStatus, ApiStatus } from "./types";
import type { SectionId, SectionHealth } from "../generated";

import { resolveWorkingDirectory } from "../config-paths";
import { pendingApproval } from "../auth/sign-in";
import { SIGN_IN_COMMAND_TITLE } from "../auth/errors";
import {
  CHOOSE_CONNECTION_COMMAND,
  type ConnectionSelection,
  normalizeFailureMessage,
  currentConnection,
  serverOrigin,
  PICK_LOCAL,
  PICK_REMOTE,
} from "../connection";
import { headerCommand } from "../command-policy";
import { getOperatorPath, getOperatorVersion } from "../operator-binary";
import * as mcpConnect from "../mcp-connect";
import { sessionWrapper } from "./config-section";

const CONNECTION_ICONS = {
  api: "operator-openapi",
  webUi: "device-desktop",
  webhook: "operator-webhook",
  mcp: "operator-mcp",
} as const;

const WEB_UI_TIMEOUT_MS = 3000;
type WebUiState = "ready" | "missing" | "placeholder" | "unknown";
interface McpRow {
  description: string;
  tooltip: string;
  command?: vscode.Command;
}
const API_REQUIRED = {
  description: "API required",
  tooltip: "Connect the Operator API to check MCP registration.",
};

interface BinaryStatus {
  path?: string;
  version?: string;
  error?: string;
}

interface ConnectionResult {
  selection: ConnectionSelection;
  hasWorkingDirectory: boolean;
  host: mcpConnect.HostApp;
  webhookStatus: WebhookStatus;
  apiStatus: ApiStatus;
  binary: BinaryStatus;
  mcp: McpRow;
  wrapperType: string;
  webUi: WebUiState;
}

function initialResult(selection: ConnectionSelection): ConnectionResult {
  return {
    selection,
    hasWorkingDirectory: !!resolveWorkingDirectory(),
    host: mcpConnect.detectHostApp(),
    webhookStatus: { running: false },
    apiStatus: { connected: false },
    binary: {},
    mcp: API_REQUIRED,
    wrapperType: "Unknown",
    webUi: "unknown",
  };
}

async function checkBinary(ctx: SectionContext): Promise<BinaryStatus> {
  try {
    const path = await getOperatorPath(ctx.extensionContext);
    return path ? { path, version: await getOperatorVersion(path) } : {};
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

function checkWebhook(server: SectionContext["webhookServer"]): WebhookStatus {
  return server?.isRunning() ? { running: true, port: server.getPort() } : { running: false };
}

async function checkWebUi(url: string, signal: AbortSignal): Promise<WebUiState> {
  try {
    const res = await fetch(url, {
      signal: AbortSignal.any([signal, AbortSignal.timeout(WEB_UI_TIMEOUT_MS)]),
    });
    if (res.status === 404) {
      return "missing";
    }
    if (!res.ok || !res.headers.get("content-type")?.includes("text/html")) {
      return "unknown";
    }
    const html = await res.text();
    if (html.includes("operator:placeholder")) {
      return "placeholder";
    }
    return html.includes("<title>Operator</title>") && html.includes('id="root"')
      ? "ready"
      : "unknown";
  } catch {
    return "unknown";
  }
}

async function checkMcp(
  api: ApiStatus,
  remote: boolean,
  host: mcpConnect.HostApp,
): Promise<McpRow> {
  if (!api.connected || !api.url) {
    return API_REQUIRED;
  }
  if (remote && host === "cursor") {
    return {
      description: "Unsupported in Cursor",
      tooltip: "Remote Operator uses SSE. The Cursor integration requires stdio.",
    };
  }
  try {
    const descriptor = await mcpConnect.fetchMcpDescriptor(api.url);
    if (host === "cursor" && !descriptor.stdio) {
      return {
        description: "Stdio required",
        tooltip: "Enable the Operator stdio entrypoint to register MCP in Cursor.",
      };
    }
    const presence = await mcpConnect.inspectMcpRegistration(
      remote ? { ...descriptor, stdio: undefined } : descriptor,
      host,
    );
    const status = mcpConnect.mcpStatusDescription(
      presence,
      host,
      mcpConnect.isVscodeWorkspaceStdio(),
    );
    return {
      description: status.connected ? `Registered · ${status.description}` : status.description,
      tooltip: status.tooltip,
      command: {
        command: "operator.connectMcpServer",
        title: status.connected ? "Reconnect MCP Server" : "Connect MCP Server",
      },
    };
  } catch {
    return {
      description: "Couldn't check",
      tooltip: "Could not read the MCP descriptor or registration.",
      command: { command: "operator.retryConnection", title: "Retry MCP check" },
    };
  }
}

async function checkConnection(
  { selection, origin, assessment, signal }: ReturnType<typeof currentConnection>,
  ctx: SectionContext,
): Promise<ConnectionResult> {
  const result = initialResult(selection);
  if (selection.kind === "undecided" || selection.kind === "invalid") {
    return result;
  }
  if (selection.kind === "local") {
    result.binary = await checkBinary(ctx);
    result.webhookStatus = checkWebhook(ctx.webhookServer);
    result.wrapperType = sessionWrapper(await ctx.readConfigToml());
  }
  if (origin) {
    result.apiStatus =
      assessment ??
      (await assessConnection(selection, origin, ctx.ticketsDir, ctx.extensionContext));
    if (result.apiStatus.connected) {
      [result.webUi, result.mcp] = await Promise.all([
        checkWebUi(origin, signal),
        checkMcp(result.apiStatus, selection.kind === "hosted", result.host),
      ]);
    }
  }
  return result;
}

export class ConnectionsSection implements StatusSection {
  readonly sectionId: SectionId = "connections";
  readonly prerequisites: SectionId[] = [];
  private result = initialResult(currentConnection().selection);

  get isApiConnected(): boolean {
    return this.result.apiStatus.connected;
  }

  isConfigured(): boolean {
    return this.isApiConnected || this.result.webhookStatus.running;
  }

  health(): SectionHealth {
    const { selection, webhookStatus } = this.result;
    if (this.isApiConnected && (selection.kind === "hosted" || webhookStatus.running)) {
      return "Green";
    }
    if (this.isConfigured()) {
      return "Yellow";
    }
    return selection.kind === "undecided" ? "Gray" : "Red";
  }

  async check(ctx: SectionContext): Promise<void> {
    this.result = await checkConnection(currentConnection(), ctx);
  }

  getTopLevelItem(ctx: SectionContext): StatusItem {
    const { selection, hasWorkingDirectory } = this.result;
    const health = this.health();
    const services = [];
    if (this.isApiConnected) {
      services.push("API");
    }
    if (this.result.webhookStatus.running) {
      services.push(services.length ? "webhook" : "Webhook");
    }
    return new StatusItem({
      label: "Connections",
      ...(ctx.configReady
        ? {
            description: services.length ? `${services.join(" and ")} connected` : "Disconnected",
            icon: health === "Green" ? "pass" : health === "Yellow" ? "warning" : "error",
          }
        : { description: "Not Ready", icon: "debug-configure" }),
      collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
      sectionId: this.sectionId,
      command: ["undecided", "invalid"].includes(selection.kind)
        ? { command: CHOOSE_CONNECTION_COMMAND, title: "Choose Connection" }
        : ctx.configReady
          ? undefined
          : headerCommand(selection.kind === "hosted", hasWorkingDirectory),
      health,
    });
  }

  getChildren(ctx: SectionContext, _element?: StatusItem): StatusItem[] {
    const { selection, wrapperType, apiStatus, binary, webUi, webhookStatus, mcp } = this.result;
    const remote = selection.kind === "hosted";
    const choose = new StatusItem({
      label:
        selection.kind === "undecided" ? "Connect Operator to This Workspace" : "Choose Connection",
      icon: "plug",
      description:
        selection.kind === "invalid"
          ? normalizeFailureMessage(selection.reason)
          : remote
            ? PICK_REMOTE
            : selection.kind === "local"
              ? PICK_LOCAL
              : undefined,
      command: { command: CHOOSE_CONNECTION_COMMAND, title: "Choose Connection" },
      sectionId: this.sectionId,
    });
    if (selection.kind === "undecided" || selection.kind === "invalid") {
      return [choose];
    }
    const configuredBoth = ctx.configReady;

    // 1. Session Wrapper
    const isVscodeWrapper = wrapperType === "vscode";
    const wrapperItem = new StatusItem({
      label: "Session Wrapper",
      description: isVscodeWrapper ? "VS Code Terminal" : wrapperType,
      icon: isVscodeWrapper ? "pass" : "terminal",
      tooltip: isVscodeWrapper
        ? "Sessions route through the VS Code webhook to managed terminals"
        : wrapperType === "Unknown"
          ? "Could not read the session wrapper from the Operator configuration."
          : `CLI launches use ${wrapperType}. Extension launches use VS Code terminals.`,
      sectionId: this.sectionId,
    });

    // 2. API Version
    let versionItem: StatusItem;
    const origin = apiStatus.url ? serverOrigin(apiStatus.url) : undefined;
    if (apiStatus.connected && apiStatus.version) {
      versionItem = new StatusItem({
        label: "Operator",
        description: `Version ${apiStatus.version}`,
        icon: "versions",
        sectionId: this.sectionId,
      });
    } else if (remote) {
      versionItem = new StatusItem({
        label: "Operator",
        description: origin ?? "Remote",
        icon: "cloud",
        tooltip: "This window uses a remote Operator and does not download a binary.",
        command: {
          command: CHOOSE_CONNECTION_COMMAND,
          title: "Choose Connection",
        },
        sectionId: this.sectionId,
      });
    } else {
      versionItem = new StatusItem({
        label: "Operator Version",
        description: binary.error
          ? "Check operator.operatorPath"
          : binary.version
            ? `Version ${binary.version}`
            : "Not installed",
        icon: "versions",
        tooltip:
          binary.error ??
          (binary.version
            ? `Installed: ${binary.path} (v${binary.version}) - click to update`
            : "Click to download Operator"),
        command: binary.error
          ? {
              command: "workbench.action.openSettings",
              title: "Configure Operator executable",
              arguments: ["operator.operatorPath"],
            }
          : {
              command: "operator.downloadOperator",
              title: "Download Operator",
            },
        sectionId: this.sectionId,
      });
    }

    // 3. API Connection
    let apiItem: StatusItem;
    if (apiStatus.connected) {
      apiItem = new StatusItem({
        label: "API",
        description: remote
          ? [apiStatus.subject, apiStatus.url].filter(Boolean).join(" · ")
          : `Connected locally · ${ctx.ticketsDir ?? apiStatus.url}`,
        icon: CONNECTION_ICONS.api,
        command: { command: "operator.openApiSpec", title: "Open OpenAPI specification" },
        tooltip: apiStatus.directoryName
          ? `Operator REST API at ${apiStatus.url} (serves '${apiStatus.directoryName}')`
          : `Operator REST API at ${apiStatus.url}`,
        sectionId: this.sectionId,
      });
    } else if (apiStatus.mismatch?.kind === "auth") {
      apiItem = new StatusItem({
        label: "API",
        description: remote ? `Sign in to ${apiStatus.url}` : "Retry Local Connection",
        icon: CONNECTION_ICONS.api,
        tooltip: !remote
          ? `Check the daemon registration in ${ctx.ticketsDir ?? "the selected configuration"} and retry.`
          : `The Operator API ${apiStatus.mismatch.detail}. ` +
            `Run "${SIGN_IN_COMMAND_TITLE}" to authorize this editor.`,
        command: remote
          ? { command: "operator.signIn", title: SIGN_IN_COMMAND_TITLE }
          : { command: "operator.retryConnection", title: "Retry Local Connection" },
        sectionId: this.sectionId,
      });
    } else if (apiStatus.mismatch?.kind === "forbidden") {
      apiItem = new StatusItem({
        label: "API",
        description: "Access required",
        tooltip: apiStatus.mismatch.detail,
        icon: CONNECTION_ICONS.api,
        sectionId: this.sectionId,
      });
    } else if (apiStatus.mismatch) {
      // An API answered on the port but is not adoptable as ours.
      const mismatch = apiStatus.mismatch;
      apiItem = new StatusItem({
        label: "API",
        description: mismatch.kind === "version" ? "Version mismatch" : "Different configuration",
        icon: CONNECTION_ICONS.api,
        tooltip: `An Operator API on this port ${mismatch.detail}. ${
          mismatch.kind === "version"
            ? "Check the configured Operator executable and server version."
            : "Choose the connection for this workspace or select the correct Operator configuration."
        }`,
        command: {
          command: CHOOSE_CONNECTION_COMMAND,
          title: "Choose Connection",
        },
        sectionId: this.sectionId,
      });
    } else if (apiStatus.reachable) {
      apiItem = new StatusItem({
        label: "API",
        description: "Server responded · check failed",
        icon: CONNECTION_ICONS.api,
        tooltip: apiStatus.failedCheck ?? "Could not verify the API connection.",
        command: { command: "operator.retryConnection", title: "Retry connection" },
        sectionId: this.sectionId,
      });
    } else if (remote) {
      apiItem = new StatusItem({
        label: "API",
        description: apiStatus.url ? "Can't reach" : "Not configured",
        icon: CONNECTION_ICONS.api,
        tooltip: apiStatus.url
          ? `Can't reach Operator at ${apiStatus.url}.`
          : "Run Operator: Choose Connection and enter the server's https address.",
        command: { command: "operator.retryConnection", title: "Retry connection" },
        sectionId: this.sectionId,
      });
    } else {
      apiItem = new StatusItem({
        label: "API",
        description: configuredBoth ? "Start Local Operator" : "Not Ready",
        icon: CONNECTION_ICONS.api,
        tooltip: configuredBoth
          ? "Click to start Operator API server"
          : "Complete configuration first",
        command: configuredBoth
          ? {
              command: "operator.startOperatorServer",
              title: "Start Operator Server",
            }
          : undefined,
        sectionId: this.sectionId,
      });
    }

    // 4. Web UI
    const webUiLabels = {
      ready: origin,
      unknown: "Couldn't verify Web UI",
      missing: "Not available",
      placeholder: "Placeholder",
    };
    const canOpenUi = apiStatus.connected && (webUi === "ready" || webUi === "unknown");
    const webUiItem = new StatusItem({
      label: "Web UI",
      description: apiStatus.connected ? webUiLabels[webUi] : "API required",
      icon: CONNECTION_ICONS.webUi,
      tooltip:
        webUi === "placeholder"
          ? "The server includes a placeholder. Build the Operator web UI to enable the dashboard."
          : undefined,
      command: canOpenUi ? { command: "operator.openUi", title: "Open Web UI" } : undefined,
      sectionId: this.sectionId,
    });

    // 5. Webhook Connection
    const webhookItem = webhookStatus.running
      ? new StatusItem({
          label: "Webhook",
          description: `Running${webhookStatus.port ? ` :${webhookStatus.port}` : ""}`,
          icon: CONNECTION_ICONS.webhook,
          tooltip:
            "Configure the preferred webhook port. Changes take effect after reloading the window.",
          command: {
            command: "workbench.action.openSettings",
            title: "Configure preferred webhook port",
            arguments: ["operator.webhookPort"],
          },
          sectionId: this.sectionId,
        })
      : new StatusItem({
          label: "Webhook",
          description: configuredBoth ? `Stopped` : "Not Ready",
          icon: CONNECTION_ICONS.webhook,
          tooltip: configuredBoth
            ? "Click to start webhook server"
            : "Complete configuration first",
          command: configuredBoth
            ? {
                command: "operator.startWebhookServer",
                title: "Start Webhook Server",
              }
            : undefined,
          sectionId: this.sectionId,
        });

    const mcpItem = new StatusItem({
      label: "MCP",
      icon: CONNECTION_ICONS.mcp,
      sectionId: this.sectionId,
      ...mcp,
    });

    const action = (label: string, command: string, description?: string) =>
      new StatusItem({
        label,
        icon: "plug",
        description,
        sectionId: this.sectionId,
        command: { command, title: label },
      });
    const items = remote
      ? [choose, versionItem, apiItem, webUiItem, mcpItem]
      : [choose, wrapperItem, versionItem, apiItem, webUiItem, webhookItem, mcpItem];
    if (!remote && apiStatus.mismatch?.kind === "auth") {
      items.push(action("Choose Configuration", "operator.selectWorkingDirectory"));
    }
    const approval = pendingApproval();
    if (approval) {
      items.unshift(
        action("Open Approval Page", "operator.signIn", approval.address),
        action("Copy Code", "operator.copyApprovalCode", approval.code),
        action("Cancel Sign-in", "operator.cancelApproval"),
      );
    }
    items.push(action("Disconnect This Workspace", "operator.disconnectWorkspace"));
    return items;
  }
}
