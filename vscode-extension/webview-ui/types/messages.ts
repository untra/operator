import type { ModelServerResponse } from "../../src/generated/ModelServerResponse";
import type { Config } from "../../src/generated/Config";
import type { IssueTypeSummary } from "../../src/generated/IssueTypeSummary";
import type { IssueTypeResponse } from "../../src/generated/IssueTypeResponse";
import type { CollectionResponse } from "../../src/generated/CollectionResponse";
import type { ExternalIssueTypeSummary } from "../../src/generated/ExternalIssueTypeSummary";
import type { ModelServerKindEntry } from "../../src/generated/ModelServerKindEntry";
import type { ModelServerModelsResponse } from "../../src/generated/ModelServerModelsResponse";
import type { DelegatorResponse } from "../../src/generated/DelegatorResponse";
import type { CreateDelegatorRequest } from "../../src/generated/CreateDelegatorRequest";
import type { CreateIssueTypeRequest } from "../../src/generated/CreateIssueTypeRequest";
import type { UpdateIssueTypeRequest } from "../../src/generated/UpdateIssueTypeRequest";

// Re-export generated types for consumers
export type { IssueTypeSummary, IssueTypeResponse, CollectionResponse, ExternalIssueTypeSummary };
export type {
  ModelServerKindEntry,
  ModelServerModelsResponse,
  DelegatorResponse,
  CreateDelegatorRequest,
};

/** Wrapper that pairs the generated Config with extension metadata */
export interface WebviewConfig {
  config_path: string;
  working_directory: string;
  /** True only when the config file exists on disk with non-empty content. */
  config_exists: boolean;
  config: Config;
}

/** Summary of a project from the Operator REST API */
export interface ProjectSummary {
  project_name: string;
  project_path: string;
  exists: boolean;
  has_catalog_info: boolean;
  has_project_context: boolean;
  kind: string | null;
  kind_confidence: number | null;
  kind_tier: string | null;
  languages: string[];
  frameworks: string[];
  databases: string[];
  has_docker: boolean | null;
  has_tests: boolean | null;
  ports: number[];
  env_var_count: number;
  entry_point_count: number;
  commands: string[];
}

/**
 * Optional payload carried by `navigateTo`. Only `createDelegator` exists
 * today (sent by the `operator.createDelegator` command).
 */
export interface NavigationPrefill {
  action?: string;
  tool?: string;
  model?: string;
}

/** Messages from the webview to the extension host */
export type WebviewToExtensionMessage =
  | { type: "ready" }
  | { type: "getConfig" }
  | {
      type: "updateConfig";
      section: string;
      key: string;
      value: unknown;
      rev: number;
      instanceKey?: string;
    }
  | { type: "browseFile"; field: string }
  | { type: "browseFolder"; field: string }
  | { type: "validateJira"; requestId: string; domain: string; email: string; apiToken: string }
  | { type: "validateLinear"; requestId: string; apiKey: string }
  | { type: "detectLlmTools" }
  | { type: "openExternal"; url: string }
  | { type: "openFile"; filePath: string }
  | { type: "openWalkthrough" }
  | { type: "checkApiHealth" }
  | { type: "getProjects" }
  | { type: "assessProject"; projectName: string }
  | { type: "openProjectFolder"; projectPath: string }
  | { type: "getIssueTypes" }
  | { type: "getIssueType"; key: string }
  | { type: "getCollections" }
  | { type: "activateCollection"; name: string }
  | {
      type: "getExternalIssueTypes";
      requestId: string;
      domain: string;
      provider: string;
      projectKey: string;
    }
  | {
      type: "getKanbanStatuses";
      requestId: string;
      domain: string;
      provider: string;
      projectKey: string;
    }
  | { type: "createIssueType"; request: CreateIssueTypeRequest }
  | { type: "updateIssueType"; key: string; request: UpdateIssueTypeRequest }
  | { type: "deleteIssueType"; key: string }
  | { type: "openOperatorUi"; route: "issuetypes" | "projects" | "new-workflow" }
  | { type: "getModelProviders" }
  | { type: "probeProvider"; slug: string }
  | { type: "connectProvider"; slug: string }
  | { type: "createDelegator"; request: CreateDelegatorRequest };

/** Messages from the extension host to the webview */
export type ExtensionToWebviewMessage =
  | { type: "configLoaded"; config: WebviewConfig; rev: number }
  | { type: "configUpdated"; config: WebviewConfig; rev: number }
  | { type: "configError"; error: string; rev?: number }
  | { type: "browseResult"; field: string; path: string }
  | { type: "jiraValidationResult"; requestId: string; result: JiraValidationInfo }
  | { type: "linearValidationResult"; requestId: string; result: LinearValidationInfo }
  | { type: "llmToolsDetected"; config: WebviewConfig; rev: number }
  | { type: "apiHealthResult"; reachable: boolean }
  | { type: "projectsLoaded"; projects: ProjectSummary[] }
  | { type: "projectsError"; error: string }
  | { type: "assessTicketCreated"; ticketId: string; projectName: string }
  | { type: "assessTicketError"; error: string; projectName: string }
  | { type: "issueTypesLoaded"; issueTypes: IssueTypeSummary[] }
  | { type: "issueTypeLoaded"; issueType: IssueTypeResponse }
  | { type: "issueTypeError"; error: string }
  | { type: "collectionsLoaded"; collections: CollectionResponse[] }
  | { type: "collectionActivated"; name: string }
  | { type: "collectionsError"; error: string }
  | {
      type: "externalIssueTypesLoaded";
      requestId: string;
      domain: string;
      provider: string;
      projectKey: string;
      types: ExternalIssueTypeSummary[];
    }
  | {
      type: "externalIssueTypesError";
      requestId: string;
      domain: string;
      provider: string;
      projectKey: string;
      error: string;
    }
  | {
      type: "kanbanStatusesLoaded";
      requestId: string;
      domain: string;
      provider: string;
      projectKey: string;
      statuses: string[];
    }
  | {
      type: "kanbanStatusesError";
      requestId: string;
      domain: string;
      provider: string;
      projectKey: string;
      error: string;
    }
  | { type: "issueTypeCreated"; issueType: IssueTypeResponse }
  | { type: "issueTypeUpdated"; issueType: IssueTypeResponse }
  | { type: "issueTypeDeleted"; key: string }
  | {
      type: "modelProvidersLoaded";
      servers: ModelServerResponse[];
      kinds: ModelServerKindEntry[];
      delegators: DelegatorResponse[];
    }
  | { type: "providerProbed"; slug: string; result: ModelServerModelsResponse }
  | { type: "delegatorCreated"; name: string }
  | { type: "delegatorCreateError"; error: string }
  | { type: "modelProvidersError"; error: string }
  | { type: "navigateTo"; section: string; prefill?: NavigationPrefill };

export interface JiraValidationInfo {
  valid: boolean;
  displayName: string;
  accountId: string;
  error?: string;
  projects?: Array<{ key: string; name: string }>;
}

export interface LinearValidationInfo {
  valid: boolean;
  userName: string;
  orgName: string;
  userId: string;
  error?: string;
  teams?: Array<{ id: string; name: string; key: string }>;
}
