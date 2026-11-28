/**
 * Tests for api-client.ts
 *
 * Group 2: Service Logic - Requires fetch mock
 * Tests OperatorApiClient class methods and discoverApiUrl function.
 */

import * as assert from "node:assert";
import * as sinon from "sinon";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import * as os from "node:os";
import type {
  QueueControlResponse,
  KanbanSyncResponse,
  ReviewResponse,
} from "../../src/api-client";
import {
  AuthRequiredError,
  LIVEZ_PATH,
  OperatorApiClient,
  discoverApiUrl,
  discoverLocalApiUrl,
  localProfileId,
  profileApiPath,
  toJson,
} from "../../src/api-client";
import { clearCredentialProvider, setCredentialProvider } from "../../src/auth/credentials";
import { currentConnection, resetConnection, setConnectionOrigin } from "../../src/connection";
import type { FakeCredentials } from "./helpers/credentials";
import { fakeCredentials } from "./helpers/credentials";
import type {
  HealthResponse,
  LaunchTicketRequest,
  LaunchTicketResponse,
} from "../../src/generated";

// Path to fixtures relative to the workspace root
// __dirname in compiled code is out/test/suite, so we go up 3 levels to workspace root
const fixturesDir = path.join(__dirname, "..", "..", "..", "test", "fixtures", "api");

/** Shape of the fetch init argument captured from sinon stubs */
interface FetchInit {
  method: string;
  headers: Record<string, string>;
  body: string;
}

/** Shape of the request body sent in launchTicket calls */
interface LaunchRequestBody {
  provider: string | null;
  model: string | null;
  yolo_mode: boolean;
  wrapper: string | null;
}

/** Shape of the request body sent in rejectReview calls */
interface RejectRequestBody {
  reason: string;
}

suite("Profile-scoped routing", () => {
  test("routes a request at the configuration the daemon serves", () => {
    assert.strictEqual(
      profileApiPath("/api/v1/tickets", "abc-123"),
      "/api/v1/profiles/abc-123/tickets",
    );
  });

  test("leaves server-level routes unscoped", () => {
    // These are served by the server itself, not by any one configuration;
    // scoping them would 404 against the tenant dispatcher.
    for (const serverPath of [
      "/api/v1/auth/session",
      "/api/v1/health",
      "/api/v1/integrations",
      "/api/v1/profiles",
    ]) {
      assert.strictEqual(profileApiPath(serverPath, "abc-123"), serverPath);
    }
  });

  test("leaves every path alone when the daemon reported no configuration", () => {
    // An older daemon writes no profile_id; its routes are the unscoped ones.
    assert.strictEqual(profileApiPath("/api/v1/tickets", undefined), "/api/v1/tickets");
  });

  test("leaves the public liveness probe alone", () => {
    assert.strictEqual(profileApiPath(LIVEZ_PATH, "abc-123"), LIVEZ_PATH);
  });
});

suite("API Client Test Suite", () => {
  let fetchStub: sinon.SinonStub;
  let credentials: FakeCredentials;

  setup(() => {
    // Stub global fetch
    fetchStub = sinon.stub(global, "fetch");
    credentials = fakeCredentials("test-token");
    setCredentialProvider(credentials);
  });

  teardown(() => {
    sinon.restore();
    clearCredentialProvider();
  });

  suite("authentication", () => {
    test("sends the provider credential as a bearer token", async () => {
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.resolves(new Response(JSON.stringify([]), { status: 200 }));

      await client.listIssueTypes();

      const [, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(init.headers.Authorization, "Bearer test-token");
    });

    test("keeps Content-Type alongside the bearer token on bodied requests", async () => {
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.resolves(new Response(JSON.stringify({}), { status: 200 }));

      await client.rejectReview("agent-1", "reason");

      const [, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(init.headers.Authorization, "Bearer test-token");
      assert.strictEqual(init.headers["Content-Type"], "application/json");
    });

    test("sends no Authorization header when the provider has nothing", async () => {
      credentials.token = undefined;
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.resolves(new Response(JSON.stringify([]), { status: 200 }));

      await client.listIssueTypes();

      const [, init] = fetchStub.firstCall.args as [string, Partial<FetchInit> | undefined];
      assert.strictEqual(init?.headers?.Authorization, undefined);
    });

    test("refreshes once and retries after a 401", async () => {
      credentials.refreshed = "fresh-token";
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.onFirstCall().resolves(new Response("{}", { status: 401 }));
      fetchStub.onSecondCall().resolves(new Response(JSON.stringify([]), { status: 200 }));

      await client.listIssueTypes();

      assert.strictEqual(fetchStub.callCount, 2);
      assert.strictEqual(credentials.refreshCalls, 1);
      const [, init] = fetchStub.secondCall.args as [string, FetchInit];
      assert.strictEqual(init.headers.Authorization, "Bearer fresh-token");
    });

    test("throws AuthRequiredError when the retry is also rejected", async () => {
      credentials.refreshed = "fresh-token";
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.resolves(new Response("{}", { status: 401 }));

      await assert.rejects(
        () => client.listIssueTypes(),
        (err: unknown) =>
          err instanceof AuthRequiredError &&
          err.status === 401 &&
          /Operator: Sign In/.test(err.message),
      );
      assert.strictEqual(fetchStub.callCount, 2);
    });

    test("does not retry when refresh yields nothing new", async () => {
      credentials.refreshed = undefined;
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.resolves(new Response("{}", { status: 401 }));

      await assert.rejects(() => client.listIssueTypes(), AuthRequiredError);
      assert.strictEqual(fetchStub.callCount, 1);
    });

    test("fails loudly when no provider is configured", async () => {
      clearCredentialProvider();
      const client = new OperatorApiClient("http://localhost:7008");
      await assert.rejects(() => client.listIssueTypes(), /setCredentialProvider/);
      assert.ok(fetchStub.notCalled);
    });
  });

  suite("isReachable()", () => {
    test("probes the public liveness route without a credential", async () => {
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.resolves(new Response("ok", { status: 200 }));

      assert.strictEqual(await client.isReachable(), true);
      assert.strictEqual(fetchStub.firstCall.args[0], `http://localhost:7008${LIVEZ_PATH}`);
      assert.deepStrictEqual(fetchStub.firstCall.args[1], { redirect: "error", signal: undefined });
    });

    test("is false when nothing is listening", async () => {
      const client = new OperatorApiClient("http://localhost:7008");
      fetchStub.rejects(new TypeError("fetch failed"));
      assert.strictEqual(await client.isReachable(), false);
    });
  });

  suite("toJson()", () => {
    test("serializes bigint fields as numbers", () => {
      assert.strictEqual(
        toJson({ expires_in_days: 30n, name: "k" }),
        '{"expires_in_days":30,"name":"k"}',
      );
    });
  });

  suite("discoverApiUrl()", () => {
    let tempDir: string;

    setup(async () => {
      tempDir = await fs.mkdtemp(path.join(os.tmpdir(), "api-client-test-"));
    });

    teardown(async () => {
      try {
        await fs.rm(tempDir, { recursive: true });
      } catch {
        // Ignore cleanup errors
      }
    });

    test("reads port from api-session.json when available", async () => {
      // Create the operator directory and session file
      const operatorDir = path.join(tempDir, "operator");
      await fs.mkdir(operatorDir, { recursive: true });
      await fs.writeFile(
        path.join(operatorDir, "api-session.json"),
        JSON.stringify({
          port: 9999,
          pid: 12345,
          started_at: "2024-01-01T00:00:00Z",
          version: "0.1.14",
        }),
      );

      const url = await discoverLocalApiUrl(tempDir);
      assert.strictEqual(url, "http://localhost:9999");
    });

    test("recognizes a profile replacement at the same local origin", async () => {
      const dir = path.join(tempDir, "operator");
      await fs.mkdir(dir, { recursive: true });
      for (const id of ["premium-profile", "free-profile"]) {
        await fs.writeFile(
          path.join(dir, "api-session.json"),
          JSON.stringify({ port: 9999, profile_id: id }),
        );
        const origin = await discoverLocalApiUrl(tempDir);
        assert.strictEqual(localProfileId(origin), id);
      }
      await discoverLocalApiUrl(undefined);
      assert.strictEqual(localProfileId("http://localhost:9999"), undefined);
    });

    test("falls back to configured URL when session file missing", async () => {
      // No session file exists
      const url = await discoverLocalApiUrl(tempDir);
      // Falls back to default from vscode config (mocked to http://localhost:7008)
      assert.strictEqual(url, "http://localhost:7008");
    });

    test("falls back to configured URL when session file is invalid JSON", async () => {
      const operatorDir = path.join(tempDir, "operator");
      await fs.mkdir(operatorDir, { recursive: true });
      await fs.writeFile(path.join(operatorDir, "api-session.json"), "not valid json");

      const url = await discoverLocalApiUrl(tempDir);
      assert.strictEqual(url, "http://localhost:7008");
    });

    test("falls back to configured URL when ticketsDir is undefined", async () => {
      const url = await discoverLocalApiUrl(undefined);
      assert.strictEqual(url, "http://localhost:7008");
    });

    test("remote mode ignores local discovery and uses the selected origin", async () => {
      const previous = currentConnection();
      const origin = "https://operator.kube.untra.casa";
      try {
        resetConnection({ kind: "hosted", origin });
        setConnectionOrigin(origin);
        assert.strictEqual(await discoverApiUrl(tempDir), origin);
      } finally {
        resetConnection(previous.selection);
        setConnectionOrigin(previous.origin);
      }
    });
  });

  suite("OperatorApiClient constructor", () => {
    test("uses provided baseUrl", async () => {
      const client = new OperatorApiClient("http://custom:9000");

      // Verify by making a request
      fetchStub.resolves(
        new Response(JSON.stringify({ status: "healthy", version: "1.0.0" }), {
          status: 200,
        }),
      );

      await client.health();

      assert.ok(fetchStub.calledWith("http://custom:9000/api/v1/health"), "Should use custom URL");
    });

    test("requires a selected destination before sending requests", async () => {
      await assert.rejects(new OperatorApiClient("").health(), /Choose an Operator connection/);
      sinon.assert.notCalled(fetchStub);
    });
  });

  suite("health()", () => {
    test("returns health response on success", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const healthResponse: HealthResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "health-response.json"), "utf-8"),
      ) as HealthResponse;

      fetchStub.resolves(new Response(JSON.stringify(healthResponse), { status: 200 }));

      const result = await client.health();

      assert.strictEqual(result.status, "healthy");
      assert.strictEqual(result.version, "0.1.14");
    });

    test("throws error when API not available", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(new Response("Service Unavailable", { status: 503 }));

      await assert.rejects(() => client.health(), /Operator API not available/);
    });

    test("throws error on network failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.rejects(new Error("Network error"));

      await assert.rejects(() => client.health(), /Network error/);
    });
  });

  suite("launchTicket()", () => {
    test("sends POST request with correct body", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const launchResponse: LaunchTicketResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "launch-response.json"), "utf-8"),
      ) as LaunchTicketResponse;

      fetchStub.resolves(new Response(JSON.stringify(launchResponse), { status: 200 }));

      const options: LaunchTicketRequest = {
        delegator: null,
        provider: "claude",
        model: "sonnet",
        model_server: null,
        yolo_mode: true,
        wrapper: "vscode",
        retry_reason: null,
        resume_session_id: null,
        target: null,
      };

      const result = await client.launchTicket("FEAT-123", options);

      // Verify the fetch call
      assert.ok(fetchStub.calledOnce);
      const [url, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(url, "http://localhost:7008/api/v1/tickets/FEAT-123/launch");
      assert.strictEqual(init.method, "POST");
      assert.strictEqual(init.headers["Content-Type"], "application/json");

      const body = JSON.parse(init.body) as LaunchRequestBody;
      assert.strictEqual(body.provider, "claude");
      assert.strictEqual(body.model, "sonnet");
      assert.strictEqual(body.yolo_mode, true);
      assert.strictEqual(body.wrapper, "vscode");

      // Verify response
      assert.strictEqual(result.ticket_id, "FEAT-123");
      assert.strictEqual(result.terminal_name, "op-FEAT-123");
      assert.strictEqual(result.worktree_created, true);
    });

    test("URL-encodes ticket ID", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            agent_id: "agent-1",
            ticket_id: "FEAT-123/sub",
            working_directory: "/path",
            command: "cmd",
            terminal_name: "term",
            tmux_session_name: "tmux",
            session_id: "sess",
            worktree_created: false,
            branch: null,
          }),
          { status: 200 },
        ),
      );

      const options: LaunchTicketRequest = {
        delegator: null,
        provider: null,
        model: null,
        model_server: null,
        yolo_mode: false,
        wrapper: null,
        retry_reason: null,
        resume_session_id: null,
        target: null,
      };

      await client.launchTicket("FEAT-123/sub", options);

      const [url] = fetchStub.firstCall.args as [string];
      assert.ok(url.includes("FEAT-123%2Fsub"), "Should URL-encode slash");
    });

    test("throws error with message on HTTP error", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "not_found",
            message: "Ticket FEAT-999 not found",
          }),
          { status: 404 },
        ),
      );

      const options: LaunchTicketRequest = {
        delegator: null,
        provider: null,
        model: null,
        model_server: null,
        yolo_mode: false,
        wrapper: null,
        retry_reason: null,
        resume_session_id: null,
        target: null,
      };

      await assert.rejects(
        () => client.launchTicket("FEAT-999", options),
        /Ticket FEAT-999 not found/,
      );
    });

    test("handles non-JSON error response", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(new Response("Internal Server Error", { status: 500 }));

      const options: LaunchTicketRequest = {
        delegator: null,
        provider: null,
        model: null,
        model_server: null,
        yolo_mode: false,
        wrapper: null,
        retry_reason: null,
        resume_session_id: null,
        target: null,
      };

      await assert.rejects(() => client.launchTicket("FEAT-123", options), /HTTP 500/);
    });

    test("defaults yolo_mode to false", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            agent_id: "agent-1",
            ticket_id: "FEAT-123",
            working_directory: "/path",
            command: "cmd",
            terminal_name: "term",
            tmux_session_name: "tmux",
            session_id: "sess",
            worktree_created: false,
            branch: null,
          }),
          { status: 200 },
        ),
      );

      // Note: yolo_mode is undefined in options
      const options: Partial<LaunchTicketRequest> = {
        provider: "claude",
        model: "sonnet",
        model_server: null,
        wrapper: null,
      };

      await client.launchTicket("FEAT-123", options as LaunchTicketRequest);

      const [, init] = fetchStub.firstCall.args as [string, FetchInit];
      const body = JSON.parse(init.body) as LaunchRequestBody;
      assert.strictEqual(body.yolo_mode, false);
    });
  });

  suite("pauseQueue()", () => {
    test("sends POST request and returns response", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const pauseResponse: QueueControlResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "queue-paused-response.json"), "utf-8"),
      ) as QueueControlResponse;

      fetchStub.resolves(new Response(JSON.stringify(pauseResponse), { status: 200 }));

      const result = await client.pauseQueue();

      assert.ok(fetchStub.calledOnce);
      const [url, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(url, "http://localhost:7008/api/v1/queue/pause");
      assert.strictEqual(init.method, "POST");

      assert.strictEqual(result.paused, true);
      assert.strictEqual(result.message, "Queue processing paused");
    });

    test("throws error on failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "failed",
            message: "Cannot pause queue",
          }),
          { status: 500 },
        ),
      );

      await assert.rejects(() => client.pauseQueue(), /Cannot pause queue/);
    });
  });

  suite("resumeQueue()", () => {
    test("sends POST request and returns response", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const resumeResponse: QueueControlResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "queue-resumed-response.json"), "utf-8"),
      ) as QueueControlResponse;

      fetchStub.resolves(new Response(JSON.stringify(resumeResponse), { status: 200 }));

      const result = await client.resumeQueue();

      assert.ok(fetchStub.calledOnce);
      const [url, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(url, "http://localhost:7008/api/v1/queue/resume");
      assert.strictEqual(init.method, "POST");

      assert.strictEqual(result.paused, false);
      assert.strictEqual(result.message, "Queue processing resumed");
    });

    test("throws error on failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "failed",
            message: "Cannot resume queue",
          }),
          { status: 500 },
        ),
      );

      await assert.rejects(() => client.resumeQueue(), /Cannot resume queue/);
    });
  });

  suite("syncKanban()", () => {
    test("sends POST request and returns sync response", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const syncResponse: KanbanSyncResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "sync-response.json"), "utf-8"),
      ) as KanbanSyncResponse;

      fetchStub.resolves(new Response(JSON.stringify(syncResponse), { status: 200 }));

      const result = await client.syncKanban();

      assert.ok(fetchStub.calledOnce);
      const [url, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(url, "http://localhost:7008/api/v1/queue/sync");
      assert.strictEqual(init.method, "POST");

      assert.deepStrictEqual(result.created, ["FEAT-201", "FIX-202"]);
      assert.deepStrictEqual(result.skipped, ["FEAT-100"]);
      assert.deepStrictEqual(result.errors, []);
      assert.strictEqual(result.total_processed, 3);
    });

    test("throws error on failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "sync_failed",
            message: "Kanban sync failed: connection error",
          }),
          { status: 500 },
        ),
      );

      await assert.rejects(() => client.syncKanban(), /Kanban sync failed: connection error/);
    });
  });

  suite("approveReview()", () => {
    test("sends POST request with agent ID", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const approveResponse: ReviewResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "review-approved-response.json"), "utf-8"),
      ) as ReviewResponse;

      fetchStub.resolves(new Response(JSON.stringify(approveResponse), { status: 200 }));

      const result = await client.approveReview("agent-abc123");

      assert.ok(fetchStub.calledOnce);
      const [url, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(url, "http://localhost:7008/api/v1/agents/agent-abc123/approve");
      assert.strictEqual(init.method, "POST");

      assert.strictEqual(result.agent_id, "agent-abc123");
      assert.strictEqual(result.status, "approved");
    });

    test("URL-encodes agent ID", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            agent_id: "agent/special",
            status: "approved",
            message: "ok",
          }),
          { status: 200 },
        ),
      );

      await client.approveReview("agent/special");

      const [url] = fetchStub.firstCall.args as [string];
      assert.ok(url.includes("agent%2Fspecial"), "Should URL-encode slash");
    });

    test("throws error on failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "not_found",
            message: "Agent not found",
          }),
          { status: 404 },
        ),
      );

      await assert.rejects(() => client.approveReview("nonexistent"), /Agent not found/);
    });
  });

  suite("rejectReview()", () => {
    test("sends POST request with agent ID and reason", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const rejectResponse: ReviewResponse = JSON.parse(
        await fs.readFile(path.join(fixturesDir, "review-rejected-response.json"), "utf-8"),
      ) as ReviewResponse;

      fetchStub.resolves(new Response(JSON.stringify(rejectResponse), { status: 200 }));

      const result = await client.rejectReview("agent-abc123", "Tests are failing");

      assert.ok(fetchStub.calledOnce);
      const [url, init] = fetchStub.firstCall.args as [string, FetchInit];
      assert.strictEqual(url, "http://localhost:7008/api/v1/agents/agent-abc123/reject");
      assert.strictEqual(init.method, "POST");
      assert.strictEqual(init.headers["Content-Type"], "application/json");

      const body = JSON.parse(init.body) as RejectRequestBody;
      assert.strictEqual(body.reason, "Tests are failing");

      assert.strictEqual(result.agent_id, "agent-abc123");
      assert.strictEqual(result.status, "rejected");
    });

    test("handles empty reason", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            agent_id: "agent-abc123",
            status: "rejected",
            message: "Review rejected",
          }),
          { status: 200 },
        ),
      );

      await client.rejectReview("agent-abc123", "");

      const [, init] = fetchStub.firstCall.args as [string, FetchInit];
      const body = JSON.parse(init.body) as RejectRequestBody;
      assert.strictEqual(body.reason, "");
    });

    test("throws error on failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "not_found",
            message: "Agent not found",
          }),
          { status: 404 },
        ),
      );

      await assert.rejects(() => client.rejectReview("nonexistent", "reason"), /Agent not found/);
    });
  });

  suite("error handling edge cases", () => {
    test("handles network timeout", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      const timeoutError = new Error("timeout");
      timeoutError.name = "TimeoutError";
      fetchStub.rejects(timeoutError);

      await assert.rejects(() => client.health(), /timeout/);
    });

    test("handles response.json() failure", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      // Mock response where json() throws
      const mockResponse = {
        ok: true,
        json: () => Promise.reject(new Error("Invalid JSON")),
      };
      fetchStub.resolves(mockResponse);

      await assert.rejects(() => client.health(), /Invalid JSON/);
    });

    test("handles HTTP 401 Unauthorized", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "unauthorized",
            message: "Authentication required",
          }),
          { status: 401 },
        ),
      );

      // The server's wording is replaced by the actionable sign-in hint.
      await assert.rejects(() => client.pauseQueue(), AuthRequiredError);
    });

    test("handles HTTP 403 Forbidden", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "forbidden",
            message: "Permission denied",
          }),
          { status: 403 },
        ),
      );

      await assert.rejects(() => client.resumeQueue(), /Permission denied/);
    });

    test("handles HTTP 429 Rate Limited", async () => {
      const client = new OperatorApiClient("http://localhost:7008");

      fetchStub.resolves(
        new Response(
          JSON.stringify({
            error: "rate_limited",
            message: "Too many requests",
          }),
          { status: 429 },
        ),
      );

      await assert.rejects(() => client.syncKanban(), /Too many requests/);
    });
  });
});
