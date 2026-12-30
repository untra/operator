import { openApiSpec } from "../../src/open-operator-ui";
import * as assert from "node:assert";
import * as sinon from "sinon";
import * as vscode from "vscode";
import { fakeCredentials, MemorySecrets } from "./helpers/credentials";
import { TokenStore } from "../../src/auth/token-store";
import { openApprovalPage, signIn, pendingApproval } from "../../src/auth/sign-in";
import {
  approvalTarget,
  gateRemoteMcp,
  localAdoptMismatch,
  normalizeFailureMessage,
  normalizeRemoteOrigin,
  resolveConnection,
} from "../../src/connection";

suite("connection", () => {
  teardown(() => {
    sinon.restore();
  });

  suite("normalizeRemoteOrigin()", () => {
    test("accepts a public https origin and drops a trailing slash", () => {
      const result = normalizeRemoteOrigin("https://operator.kube.untra.casa/");
      assert.deepStrictEqual(result, { ok: true, origin: "https://operator.kube.untra.casa" });
    });

    test("adds https when the scheme is omitted", () => {
      const result = normalizeRemoteOrigin("operator.kube.untra.casa");
      assert.deepStrictEqual(result, { ok: true, origin: "https://operator.kube.untra.casa" });
    });

    test("keeps a non-default port", () => {
      const result = normalizeRemoteOrigin("https://operator.example.com:8443");
      assert.deepStrictEqual(result, {
        ok: true,
        origin: "https://operator.example.com:8443",
      });
    });

    test("rejects http, userinfo, a path, and loopback", () => {
      const http = normalizeRemoteOrigin("http://operator.example.com");
      const userinfo = normalizeRemoteOrigin("https://user:secret@operator.example.com");
      const path = normalizeRemoteOrigin("https://operator.example.com/api");
      const localhost = normalizeRemoteOrigin("https://localhost:7008");
      const loopback = normalizeRemoteOrigin("https://127.0.0.1:7008");
      assert.strictEqual(http.ok, false);
      assert.strictEqual(userinfo.ok, false);
      assert.strictEqual(path.ok, false);
      assert.strictEqual(localhost.ok, false);
      assert.strictEqual(loopback.ok, false);
      if (!http.ok) {
        assert.strictEqual(http.reason, "http");
      }
    });

    test("failure copy names the rule that failed", () => {
      assert.match(normalizeFailureMessage("http"), /https/);
      assert.match(normalizeFailureMessage("userinfo"), /password/);
      assert.match(normalizeFailureMessage("loopback"), /local mode/);
    });
  });

  suite("resolveConnection()", () => {
    const hosted = "https://operator.example.com";
    const suggested = "https://workspace.example.com";

    test("user settings alone never attach a workspace", () => {
      assert.deepStrictEqual(resolveConnection({ userUrl: hosted }), { kind: "undecided" });
      assert.deepStrictEqual(resolveConnection({}), { kind: "undecided" });
    });

    test("a configuration root attaches locally unless disconnected", () => {
      assert.deepStrictEqual(resolveConnection({ configRoot: true, userUrl: hosted }), {
        kind: "local",
      });
      assert.deepStrictEqual(resolveConnection({ configRoot: true, choice: { kind: "off" } }), {
        kind: "undecided",
      });
    });

    test("approved workspace suggestions must still match", () => {
      assert.deepStrictEqual(
        resolveConnection({ suggestion: suggested, approvedOrigin: suggested }),
        { kind: "hosted", origin: suggested },
      );
      assert.deepStrictEqual(resolveConnection({ suggestion: hosted, approvedOrigin: suggested }), {
        kind: "undecided",
      });
    });

    test("an explicitly entered origin belongs to the workspace", () => {
      assert.deepStrictEqual(
        resolveConnection({ choice: { kind: "hosted", origin: suggested }, userUrl: hosted }),
        { kind: "hosted", origin: suggested },
      );
    });
  });

  suite("adopt and links", () => {
    test("local mode still refuses a different binary version", () => {
      const mismatch = localAdoptMismatch({
        remote: false,
        expectedVersion: "0.2.16",
        foundVersion: "0.2.0",
      });
      assert.strictEqual(mismatch?.kind, "version");
    });

    test("remote mode accepts a different version and directory name", () => {
      assert.strictEqual(
        localAdoptMismatch({
          remote: true,
          expectedVersion: "0.0.1",
          foundVersion: "0.2.16",
          localDirectoryName: "laptop",
          foundDirectoryName: "casa",
        }),
        undefined,
      );
    });
  });

  test("opens the raw specification in the browser with local port forwarding", async () => {
    const local = "http://127.0.0.1:7040";
    const remote = "https://operator.example.com";
    const forwarded = vscode.Uri.parse("https://forwarded.example.com/api-docs/openapi.json");
    const map = sinon.stub(vscode.env, "asExternalUri").resolves(forwarded);
    const open = sinon.stub(vscode.env, "openExternal").resolves(true);
    try {
      await openApiSpec(local);
      assert.equal(map.firstCall.args[0].toString(), `${local}/api-docs/openapi.json`);
      assert.equal(open.firstCall.args[0], forwarded);
      await openApiSpec(remote);
      assert.equal(open.secondCall.args[0].toString(), `${remote}/api-docs/openapi.json`);
      sinon.assert.calledOnce(map);
    } finally {
      map.restore();
      open.restore();
    }
  });

  suite("approval and MCP", () => {
    test("a matching remote sign-in link is opened as itself", () => {
      const target = approvalTarget(
        "https://operator.kube.untra.casa",
        "https://operator.kube.untra.casa/#/device?user_code=ABCD",
      );
      assert.strictEqual(target.ok, true);
      if (target.ok) {
        assert.strictEqual(target.portForward, false);
        assert.strictEqual(target.host, "operator.kube.untra.casa");
      }
    });

    test("loopback sign-in still uses port forwarding", () => {
      const target = approvalTarget(
        "http://localhost:7008",
        "http://localhost:7008/#/device?user_code=ABCD",
      );
      assert.strictEqual(target.ok, true);
      if (target.ok) {
        assert.strictEqual(target.portForward, true);
      }
    });

    test("a sign-in link on a different origin is refused", () => {
      const target = approvalTarget(
        "https://operator.kube.untra.casa",
        "http://10.0.0.5:7008/#/device?user_code=ABCD",
      );
      assert.strictEqual(target.ok, false);
      if (!target.ok) {
        assert.match(target.message, /public_url/);
      }
    });

    test("remote MCP requires the saved https origin and ignores a server-local path", () => {
      const refused = gateRemoteMcp(
        "https://operator.kube.untra.casa",
        "http://127.0.0.1:7008/api/v1/mcp/sse",
      );
      assert.strictEqual(refused.ok, false);

      const accepted = gateRemoteMcp(
        "https://operator.kube.untra.casa",
        "https://operator.kube.untra.casa/api/v1/mcp/sse",
      );
      assert.deepStrictEqual(accepted, {
        ok: true,
        transportUrl: "https://operator.kube.untra.casa/api/v1/mcp/sse",
      });
    });

    test("a declined browser launch keeps the same code available for reopening until cancelled", async () => {
      const origin = "https://operator.example.com";
      const credentials = fakeCredentials();
      credentials.token = undefined;
      const manual = `${origin}/#/device`;
      const complete = `${manual}?user_code=ABCD-EFGH`;
      const code = {
        user_code: "ABCD-EFGH",
        device_code: "private",
        verification_uri: manual,
        verification_uri_complete: complete,
        interval: 0,
        expires_in: 600,
      };
      const fetcher = sinon.stub(globalThis, "fetch");
      fetcher
        .withArgs(`${origin}/api/v1/auth/device/code`, sinon.match.any)
        .resolves(Response.json(code));
      fetcher
        .withArgs(manual, sinon.match.any)
        .resolves(new Response("<html></html>", { headers: { "content-type": "text/html" } }));
      const open = sinon.stub(vscode.env, "openExternal").resolves(false);
      const notified = sinon.promise<boolean>();
      sinon.stub(vscode.window, "showWarningMessage").callsFake(() => {
        if (notified.status === "pending") {
          void notified.resolve(true);
        }
        return Promise.resolve(undefined);
      });
      const attempt = signIn(origin, credentials, new TokenStore(new MemorySecrets()));
      await notified;
      const approval = pendingApproval();
      assert.ok(approval);
      assert.equal(approval.code, code.user_code);
      assert.equal(approval.address, manual);
      await approval.reopen();
      assert.equal(open.callCount, 2);
      approval.cancel();
      assert.equal((await attempt)?.status, "cancelled");
      assert.equal(pendingApproval(), undefined);
      assert.equal(fetcher.callCount, 2);
    });

    test("openApprovalPage leaves a public origin unchanged", async () => {
      const asExternal = sinon.stub(vscode.env, "asExternalUri");
      const open = sinon.stub(vscode.env, "openExternal").resolves(true);
      await openApprovalPage(
        "https://operator.kube.untra.casa",
        "https://operator.kube.untra.casa/#/device?user_code=ABCD",
      );
      assert.strictEqual(asExternal.called, false);
      assert.strictEqual(open.calledOnce, true);
      const opened = open.firstCall.args[0];
      assert.ok(opened);
      assert.strictEqual(opened.authority, "operator.kube.untra.casa");
    });

    test("openApprovalPage refuses a sign-in link on a different origin", async () => {
      const open = sinon.stub(vscode.env, "openExternal").resolves(true);
      await assert.rejects(() =>
        openApprovalPage(
          "https://operator.kube.untra.casa",
          "http://10.0.0.5:7008/#/device?user_code=ABCD",
        ),
      );
      assert.strictEqual(open.called, false);
    });
  });
});
