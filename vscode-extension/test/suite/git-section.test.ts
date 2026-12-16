import * as assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs/promises";
import * as path from "node:path";
import * as os from "node:os";
import * as vscode from "vscode";
import * as sinon from "sinon";
import { GitSection } from "../../src/sections/git-section";
import { OperatorApiClient } from "../../src/api-client";
import * as connection from "../../src/connection";
import * as paths from "../../src/config-paths";
import { gitProviderCatalog } from "../../src/generated/GitProviderCatalog";
import type { GitProviderOnboardingResponse, GitStatusResponse } from "../../src/generated";

function localContext(git: Record<string, unknown> = {}) {
  const partial = { readConfigToml: () => Promise.resolve({ git }) };
  return partial;
}
const cases = [
  { slug: "github", host: "https://github.com", cli: "gh" },
  { slug: "gitlab", host: "https://gitlab.test", cli: "glab" },
  { slug: "forgejo", host: "https://forgejo.test", cli: "tea" },
  { slug: "gitea", host: "https://gitea.test", cli: "tea" },
];
const supported = gitProviderCatalog.filter((p) => p.onboardable);
const origin = "https://operator.example";
function providerRow(slug: string, host: string, command: string): GitProviderOnboardingResponse {
  return {
    slug,
    label: slug,
    host,
    command,
    token_env: "CUSTOM_TOKEN",
    state: "token-required",
    configured: false,
    docs_url: "",
    action_url: "",
  };
}

suite("Git provider experiences", () => {
  let controller: AbortController;
  let snapshot: ReturnType<typeof connection.currentConnection>;
  setup(() => {
    controller = new AbortController();
    snapshot = {
      selection: { kind: "local" },
      origin: "",
      signal: controller.signal,
      assessment: undefined,
    };
    sinon.stub(connection, "currentConnection").callsFake(() => snapshot);
  });
  teardown(() => sinon.restore());
  function hosted() {
    snapshot = {
      selection: { kind: "hosted", origin },
      origin,
      signal: controller.signal,
      assessment: { connected: true, url: origin },
    };
  }
  test("every catalog provider at Alpha or above has a named behavior case and direct tree action", async () => {
    assert.deepEqual(
      cases.map((c) => c.slug),
      supported.map((p) => p.slug),
    );
    const section = new GitSection();
    const ctx = localContext();
    await section.check(ctx);
    const rows = section.getChildren(ctx);
    assert.deepEqual(
      rows.map((r) => r.label),
      supported.map((p) => p.label),
    );
    assert.deepEqual(
      rows.map((r) => r.command?.arguments),
      supported.map((p) => [p.slug]),
    );
    assert.deepEqual(
      rows.map((r) => r.iconPath instanceof vscode.ThemeIcon && r.iconPath.id),
      supported.map((p) => p.icon),
    );
  });
  for (const { slug, host, cli } of cases) {
    test(`${slug} tree command prompts, saves on the selected server, and refreshes its status`, async () => {
      hosted();
      const ctx = localContext({ provider: "bitbucket" });
      const section = new GitSection();
      const state: GitStatusResponse = {
        provider: null,
        enabled_providers: [],
        host: null,
        token_env: null,
        token_present: false,
        branch_format: "ticket",
        use_worktrees: true,
      };
      sinon.stub(OperatorApiClient.prototype, "gitStatus").callsFake(() => Promise.resolve(state));
      sinon
        .stub(OperatorApiClient.prototype, "listGitProviders")
        .resolves([providerRow(slug, host, cli)]);
      const save = sinon.stub(OperatorApiClient.prototype, "saveGitProvider").callsFake((req) => {
        assert.deepEqual(req, {
          provider: slug,
          host,
          token_env: "CUSTOM_TOKEN",
          token: "candidate",
        });
        Object.assign(state, {
          provider: slug,
          host,
          token_env: "CUSTOM_TOKEN",
          token_present: true,
        });
        return Promise.resolve({
          provider: slug,
          token_env: "CUSTOM_TOKEN",
          shell_export_block: "",
        });
      });
      sinon
        .stub(vscode.window, "showInputBox")
        .callsFake((opts) => Promise.resolve(opts?.password ? "candidate" : host));
      const picker = sinon.stub(vscode.window, "showQuickPick");
      sinon.stub(vscode.window, "showInformationMessage").resolves(undefined);
      await section.check(ctx);
      const row = section.getChildren(ctx).find((r) => r.command?.arguments?.[0] === slug);
      assert.ok(row?.command);
      assert.equal(row.command.command, "operator.startGitOnboarding");
      await vscode.commands.executeCommand(row.command.command, ...(row.command.arguments ?? []));
      assert.ok(save.calledOnce);
      assert.ok(picker.notCalled);
      await section.check(ctx);
      assert.equal(section.getTopLevelItem(ctx).description, row.label);
      assert.equal(
        section.getChildren(ctx).find((r) => r.label === "CUSTOM_TOKEN")?.description,
        "Set on Operator",
      );
    });
  }
  test("an unavailable hosted Operator does not report the workspace Git configuration", async () => {
    hosted();
    sinon.stub(OperatorApiClient.prototype, "gitStatus").rejects(new Error("unavailable"));
    const ctx = localContext({ provider: "github" });
    const section = new GitSection();
    await section.check(ctx);
    assert.equal(section.getTopLevelItem(ctx).description, "Operator unavailable");
    assert.equal(section.isConfigured(), false);
  });
  for (const entry of gitProviderCatalog.filter((p) => !p.onboardable)) {
    test(`${entry.label} is detection-only using its TOML key`, async () => {
      const section = new GitSection();
      const ctx = localContext({ provider: entry.configKey });
      await section.check(ctx);
      assert.equal(section.getTopLevelItem(ctx).description, entry.label);
      assert.equal(section.health(), "Gray");
      assert.equal(section.getChildren(ctx)[0]?.command, undefined);
    });
  }
  test("legacy enabled subsections and missing tokens preserve provider identity", async () => {
    const section = new GitSection();
    for (const provider of supported) {
      const ctx = localContext({
        [provider.slug]: { enabled: true, token_env: "UNSET_EXAMPLE_TOKEN" },
      });
      await section.check(ctx);
      assert.equal(section.getTopLevelItem(ctx).description, provider.label);
      assert.deepEqual(
        section.getChildren(ctx).find((r) => r.label === "UNSET_EXAMPLE_TOKEN")?.command?.arguments,
        [provider.slug],
      );
    }
    const ctx = localContext({ github: { enabled: true }, forgejo: { enabled: true } });
    await section.check(ctx);
    assert.equal(section.getTopLevelItem(ctx).description, "Choose provider");
  });
  test("local Forgejo validates the selected host before merging config and adopting the token", async () => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), "operator-forge-"));
    const file = path.join(dir, "config.toml");
    const original =
      '[git]\nprovider="github"\nbranch_format="custom"\n[git.forgejo]\ntoken_env="OPERATOR_TEST_GIT_SECTION_TOKEN"\n';
    const variable = "OPERATOR_TEST_GIT_SECTION_TOKEN";
    const previous = process.env[variable];
    const previousPath = process.env.PATH;
    try {
      if (process.platform === "win32") {
        await fs.copyFile(
          execFileSync("node", ["-p", "process.execPath"], { encoding: "utf8" }).trim(),
          path.join(dir, "tea.exe"),
        );
      } else {
        await fs.writeFile(path.join(dir, "tea"), "#!/bin/sh\necho 1.0\n", { mode: 0o755 });
      }
      process.env.PATH = [dir, previousPath].join(path.delimiter);
      await fs.writeFile(file, original);
      sinon.stub(paths, "getResolvedConfigPath").returns(file);
      sinon
        .stub(vscode.window, "showInputBox")
        .callsFake((opts) =>
          Promise.resolve(opts?.password ? "candidate" : "https://forgejo.test"),
        );
      sinon.stub(vscode.window, "showInformationMessage").resolves(undefined);
      const reported = sinon.stub(vscode.window, "showErrorMessage").resolves(undefined);
      const fetch = sinon.stub(globalThis, "fetch");
      fetch.onFirstCall().resolves(new Response(null, { status: 403 }));
      fetch.onSecondCall().resolves(Response.json({ login: "operator" }));
      const { startGitOnboarding } = await import("../../src/git-onboarding.js");
      await startGitOnboarding("forgejo");
      assert.equal(await fs.readFile(file, "utf8"), original);
      assert.equal(process.env[variable], previous);
      await startGitOnboarding("forgejo");
      assert.equal(fetch.callCount, 2, JSON.stringify(reported.args));
      assert.equal(fetch.secondCall.args[0], "https://forgejo.test/api/v1/user");
      const saved = await fs.readFile(file, "utf8");
      assert.ok(!saved.includes("candidate"));
      const { parse } = await import("smol-toml");
      assert.deepEqual(JSON.parse(JSON.stringify(parse(saved).git)), {
        provider: "forgejo",
        branch_format: "custom",
        forgejo: { enabled: true, host: "https://forgejo.test", token_env: variable },
      });
      assert.equal(process.env[variable], "candidate");
    } finally {
      if (previousPath === undefined) {
        delete process.env.PATH;
      } else {
        process.env.PATH = previousPath;
      }
      if (previous === undefined) {
        delete process.env[variable];
      } else {
        process.env[variable] = previous;
      }
      await fs.rm(dir, { recursive: true, force: true });
    }
  });
  for (const scenario of ["cancel", "cli-missing", "connection-change", "rejected", "forbidden"]) {
    test(`hosted ${scenario} preserves configuration`, async () => {
      hosted();
      const local = sinon.stub(paths, "getResolvedConfigPath").throws();
      const row = providerRow("forgejo", "https://forgejo.test", "tea");
      if (scenario === "cli-missing") {
        row.state = "cli-missing";
      }
      sinon.stub(OperatorApiClient.prototype, "listGitProviders").resolves([row]);
      const save = sinon
        .stub(OperatorApiClient.prototype, "saveGitProvider")
        .rejects(new Error(scenario === "forbidden" ? "HTTP 403" : "HTTP 401"));
      sinon.stub(vscode.window, "showInputBox").callsFake((opts) => {
        if (scenario === "connection-change") {
          controller.abort();
        }
        return Promise.resolve(
          scenario === "cancel" ? undefined : opts?.password ? "invalid" : row.host,
        );
      });
      const errors = sinon.stub(vscode.window, "showErrorMessage").resolves(undefined);
      const { startGitOnboarding } = await import("../../src/git-onboarding.js");
      await startGitOnboarding("forgejo");
      assert.equal(local.callCount, 0);
      assert.equal(save.callCount, ["rejected", "forbidden"].includes(scenario) ? 1 : 0);
      assert.equal(
        errors.callCount,
        ["cli-missing", "rejected", "forbidden"].includes(scenario) ? 1 : 0,
      );
    });
  }
});
