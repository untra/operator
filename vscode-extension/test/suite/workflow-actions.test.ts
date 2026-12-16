import * as vscode from "vscode";
import * as sinon from "sinon";
import { openSettingsRoute } from "../../src/config-panel";
import * as api from "../../src/api-client";
import { openOperatorUi } from "../../src/open-operator-ui";
import * as assert from "node:assert/strict";
import { WorkflowItem, showWorkflowActions, workflowActionItems } from "../../src/workflow-actions";
import { remoteCommandTarget } from "../../src/command-policy";

suite("workflow actions", () => {
  teardown(() => sinon.restore());
  test("webview workflow links dispatch the matching commands", async () => {
    const execute = sinon.stub(vscode.commands, "executeCommand").resolves();
    await openSettingsRoute("new-workflow");
    await openSettingsRoute("issuetypes");
    assert.deepEqual(execute.args, [["operator.createWorkflow"], ["operator.openIssueTypes"]]);
  });

  test("cancelling the workflow picker leaves the UI closed", async () => {
    sinon.stub(vscode.window, "showQuickPick").resolves(undefined);
    const execute = sinon.stub(vscode.commands, "executeCommand");
    await showWorkflowActions(workflow, true, undefined);
    assert.equal(execute.called, false);
  });

  test("hosted workflow links preserve reserved characters inside the route query", async () => {
    sinon.stub(api, "discoverApiUrl").resolves("https://operator.example");
    sinon.stub(api.OperatorApiClient.prototype, "isReachable").resolves(true);
    const open = sinon.stub(vscode.env, "openExternal").resolves(true);
    await openOperatorUi(undefined, "create-tickets", undefined, {
      workflow: "sample & test/READ",
    });
    const [uri] = open.firstCall.args;
    assert.equal(uri.fragment, "/tickets/create?workflow=sample+%26+test%2FREAD");
  });
  test("forwarded links keep the encoded workflow and ticket detail", async () => {
    sinon.stub(api, "discoverApiUrl").resolves("http://localhost:8080");
    sinon.stub(api.OperatorApiClient.prototype, "isReachable").resolves(true);
    sinon.stub(vscode.env, "asExternalUri").resolves(vscode.Uri.parse("https://forwarded.example"));
    const execute = sinon.stub(vscode.commands, "executeCommand").resolves();
    await openOperatorUi(undefined, "create-tickets", undefined, {
      workflow: "sample & test/READ",
    });
    await openOperatorUi(undefined, "tickets", "a/b");
    assert.deepEqual(execute.args, [
      [
        "simpleBrowser.show",
        "https://forwarded.example/#/tickets/create?workflow=sample+%26+test%2FREAD",
      ],
      ["simpleBrowser.show", "https://forwarded.example/#/tickets/a%2Fb"],
    ]);
  });
  const workflow = { key: "READ", collection: "sample & test" };
  test("row and inline actions share the workflow identity", () => {
    const row = new WorkflowItem(workflow, true, { label: "READ", icon: "file" });
    assert.equal(row.contextValue, "workflow");
    assert.equal(row.command?.command, "operator.workflowActions");
    assert.deepEqual(row.command?.arguments, [row.workflow, true]);
    const actions = workflowActionItems(row.workflow, true);
    assert.equal(
      new URLSearchParams(actions[0]?.query).toString(),
      "workflow=sample+%26+test%2FREAD",
    );
    assert.deepEqual(actions[1]?.query, { key: "READ" });
    assert.equal(actions[2]?.command, "operator.openWorkflows");
    assert.equal(actions[3]?.command, "operator.openIssueTypes");
  });
  test("offline defaults reconnect and unowned workflows open an unselected planner", () => {
    assert.deepEqual(
      workflowActionItems(workflow, false).map((a) => a.command),
      ["operator.chooseConnection"],
    );
    assert.equal(workflowActionItems({ key: "READ" }, true)[0]?.query, undefined);
  });
  test("creation commands resolve for local and hosted connections", () => {
    for (const [command, route] of Object.entries({
      "operator.createTicket": "create-tickets",
      "operator.createWorkflow": "new-workflow",
    })) {
      assert.deepEqual(remoteCommandTarget(command, true), { kind: "ui", route });
      assert.deepEqual(remoteCommandTarget(command, false), { kind: "local" });
    }
  });
});
