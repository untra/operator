import * as vscode from "vscode";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { randomUUID } from "node:crypto";
import { OperatorApiClient } from "./api-client";
import { currentConnection } from "./connection";
import { getResolvedConfigPath } from "./config-paths";
import { gitProviderCatalog } from "./generated/GitProviderCatalog";
import { showEnvVarInstructions } from "./kanban-onboarding";
import { SerialQueue } from "./serial-queue";

const runFile = promisify(execFile);
const writes = new SerialQueue();
export const gitChoices = gitProviderCatalog.filter((provider) => provider.onboardable);
type GitChoice = (typeof gitChoices)[number];
const localTools = {
  github: { host: "github.com", cli: "gh" },
  gitlab: { host: "gitlab.com", cli: "glab" },
  forgejo: { host: "codeberg.org", cli: "tea" },
  gitea: { host: "gitea.com", cli: "tea" },
} satisfies Record<GitChoice["slug"], { host: string; cli: string }>;

function origin(value: string): URL {
  const url = new URL(value.includes("://") ? value : `https://${value}`);
  if (
    url.protocol !== "https:" ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    url.pathname !== "/"
  ) {
    throw new Error("Enter an HTTPS origin without credentials or a path.");
  }
  return url;
}

async function readConfig(file: string) {
  const { parse } = await import("smol-toml");
  try {
    return parse(await fs.readFile(file, "utf8"));
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") {
      return {};
    }
    throw error;
  }
}

function table(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? { ...value } : {};
}

async function configure(provider: GitChoice, connection: ReturnType<typeof currentConnection>) {
  const { slug, label } = provider;
  const tool = localTools[slug];
  const { selection, assessment, signal } = connection;
  const connected = Boolean(assessment?.connected);
  if (!connected && selection.kind === "hosted") {
    await vscode.commands.executeCommand("operator.chooseConnection");
    return;
  }
  const client = connected ? new OperatorApiClient(connection.origin) : undefined;
  const file = client ? undefined : getResolvedConfigPath();
  if (!client && !file) {
    throw new Error("Select an Operator working directory before configuring Git.");
  }
  const server = client
    ? (await client.listGitProviders()).find((row) => row.slug === slug)
    : undefined;
  if (client && !server?.host) {
    throw new Error("Update Operator to use native Git setup on this connection.");
  }
  const previous = file ? table(table((await readConfig(file)).git)[slug]) : {};
  const defaultHost =
    server?.host ?? (typeof previous.host === "string" ? previous.host : tool.host);
  if (server?.state === "cli-missing") {
    throw new Error(`Install ${server.command} on Operator and retry. ${server.action_url}`);
  }
  if (file) {
    try {
      await runFile(tool.cli, ["--version"]);
    } catch {
      throw new Error(`Install ${tool.cli} on this machine and retry.`);
    }
  }
  const input =
    slug === "github"
      ? defaultHost
      : await vscode.window.showInputBox({
          title: `${label} host`,
          value: defaultHost,
          ignoreFocusOut: true,
        });
  if (!input || signal.aborted) {
    return;
  }
  const url = origin(input);
  const tokenEnv =
    server?.token_env ||
    (typeof previous.token_env === "string" && previous.token_env) ||
    `${slug.toUpperCase()}_TOKEN`;
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(tokenEnv)) {
    throw new Error("Invalid configured token variable name.");
  }
  let token: string | undefined;
  const useServerLogin =
    server?.state === "authenticated" && url.origin === origin(defaultHost).origin;
  if (!useServerLogin) {
    if (file && (slug === "github" || slug === "gitlab")) {
      token = (
        await runFile(tool.cli, ["auth", "token", "--hostname", url.host]).catch(() => undefined)
      )?.stdout.trim();
    }
    token ||= await vscode.window.showInputBox({
      title: `${label} authentication`,
      prompt: `Enter a personal access token for ${url.origin} (${tokenEnv}).`,
      password: true,
      ignoreFocusOut: true,
    });
    if (!token || signal.aborted) {
      return;
    }
  }
  signal.throwIfAborted();
  if (client) {
    await client.saveGitProvider({ provider: slug, host: url.origin, token_env: tokenEnv, token });
  } else if (file && token) {
    const target =
      slug === "github"
        ? "https://api.github.com/user"
        : new URL(slug === "gitlab" ? "/api/v4/user" : "/api/v1/user", url).href;
    const headers =
      slug === "gitlab"
        ? { "Private-Token": token }
        : { Authorization: `${slug === "github" ? "Bearer" : "token"} ${token}` };
    const response = await fetch(target, {
      headers: new Headers(Object.entries(headers)),
      redirect: "error",
      signal,
    });
    if (!response.ok) {
      throw new Error(`${label} rejected authentication at ${url.host} (HTTP ${response.status}).`);
    }
    const account = table(await response.json());
    if (typeof account[slug === "gitlab" ? "username" : "login"] !== "string") {
      throw new Error("Unexpected provider authentication response.");
    }
    await writes.run(async () => {
      const config = await readConfig(file);
      const git = table(config.git);
      const forge = {
        ...table(git[slug]),
        enabled: true,
        token_env: tokenEnv,
        ...(slug === "github" ? {} : { host: slug === "gitlab" ? url.host : url.origin }),
      };
      const { stringify } = await import("smol-toml");
      const data = stringify({ ...config, git: { ...git, provider: slug, [slug]: forge } });
      await fs.mkdir(path.dirname(file), { recursive: true });
      const tmp = `${file}.${randomUUID()}`;
      try {
        await fs.writeFile(tmp, data, { flag: "wx", mode: 0o600 });
        signal.throwIfAborted();
        await fs.rename(tmp, file);
      } finally {
        await fs.rm(tmp, { force: true });
      }
    });
    process.env[tokenEnv] = token;
  }
  if (!signal.aborted) {
    void vscode.window.showInformationMessage(`${label} configuration saved for ${url.host}.`);
    if (client) {
      void vscode.window.showInformationMessage(
        `Set ${tokenEnv} in the Operator server environment to keep credentials across restarts.`,
      );
    } else {
      await showEnvVarInstructions(`export ${tokenEnv}="<your-token>"`);
    }
  }
}

export async function startGitOnboarding(slug?: string): Promise<void> {
  const connection = currentConnection();
  if (connection.selection.kind === "undecided" || connection.selection.kind === "invalid") {
    await vscode.commands.executeCommand("operator.chooseConnection");
    return;
  }
  const choice =
    slug === undefined
      ? await vscode.window.showQuickPick(gitChoices, { title: "Connect Git Provider" })
      : gitChoices.find((provider) => provider.slug === slug);
  if (!choice || connection.signal.aborted) {
    return;
  }
  try {
    await configure(choice, connection);
  } catch (error) {
    if (!connection.signal.aborted) {
      void vscode.window.showErrorMessage(
        error instanceof Error ? error.message : "Git setup failed.",
      );
    }
  }
}
