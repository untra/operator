import "../test-dom";
import React from "react";
import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render } from "@testing-library/react";
import manifest from "../../package.json";
import { SectionHeader } from "./SectionHeader";
import { DOCS_BASE_URL, SECTION_META } from "./sectionMeta";
import { WorkflowsSection } from "./sections/WorkflowsSection";

const noop = () => {};

const action = <button>Action</button>;
afterEach(cleanup);

test("queue actions and walkthrough expose creation commands", () => {
  const menus = manifest.contributes.menus["view/title"];
  expect(
    menus
      .filter((m) => m.when === "view == operator-queue")
      .toSorted((a, b) => a.group.localeCompare(b.group))
      .map((m) => m.command),
  ).toEqual([
    "operator.createTicket",
    "operator.createWorkflow",
    "operator.openQueue",
    "operator.refreshTickets",
  ]);
  expect(
    manifest.contributes.viewsWelcome
      .find((v) => v.view === "operator-queue")
      ?.contents.split("\n")[0],
  ).toBe("[Create Ticket](command:operator.createTicket)");
  const steps = manifest.contributes.walkthroughs[0].steps;
  expect(steps[steps.findIndex((s) => s.id === "connect-kanban") + 1]?.id).toBe("choose-workflow");
});

test("section headers render metadata and actions", () => {
  for (const meta of SECTION_META) {
    const view = render(<SectionHeader meta={meta} actions={action} />);
    expect(view.getByRole("heading", { name: meta.label }).id).toBe(meta.id);
    expect(view.getByRole("link").getAttribute("href")).toBe(DOCS_BASE_URL + meta.docsPath);
    expect(view.getByText(meta.summary)).toBeTruthy();
    expect(view.getByText(meta.description)).toBeTruthy();
    expect(view.getByRole("button")).toBeTruthy();
    cleanup();
  }
});

test("workflow settings show step counts and open hosted routes", () => {
  const routes: string[] = [];
  const props = {
    apiReachable: true,
    collections: [
      { name: "standard", description: "", types: ["FEAT"], is_active: true, tier: "official" },
    ],
    issueTypes: [
      {
        key: "FEAT",
        name: "Feature",
        description: "",
        mode: "autonomous",
        glyph: "",
        source: "",
        stepCount: 2,
      },
    ],
    onOpenOperatorUi: (route: string) => routes.push(route),
  };
  const view = render(<WorkflowsSection {...props} />);
  expect(view.getByText("Active collection: standard")).toBeTruthy();
  expect(view.getByText("FEAT · Feature · 2 steps")).toBeTruthy();
  fireEvent.click(view.getByRole("button", { name: "Browse workflows" }));
  fireEvent.click(view.getByRole("button", { name: "New workflow" }));
  expect(routes).toEqual(["issuetypes", "new-workflow"]);
});

test("settings navigation targets follow rendered section order and availability", async () => {
  const { ConfigPage } = await import("./ConfigPage");
  const { DEFAULT_WEBVIEW_CONFIG } = await import("../types/defaults");
  const props = {
    config: { ...DEFAULT_WEBVIEW_CONFIG, working_directory: "/workspace", config_exists: true },
    apiReachable: true,
    issueTypes: [],
    collections: [],
    externalIssueTypes: new Map(),
    kanbanStatuses: new Map(),
    onUpdate: noop,
    onBrowseFolder: noop,
    onOpenFile: noop,
    onStartSetup: noop,
    onDetectTools: noop,
    onGetExternalIssueTypes: noop,
    onGetKanbanStatuses: noop,
    onOpenOperatorUi: noop,
  };
  const { renderToString } = await import("react-dom/server");
  for (const state of [
    props,
    { ...props, config: DEFAULT_WEBVIEW_CONFIG },
    { ...props, apiReachable: false },
  ]) {
    const html = new DOMParser().parseFromString(
      renderToString(<ConfigPage {...state} />),
      "text/html",
    );
    const headings = [...html.getElementsByTagName("h2")].map((h) => h.id);
    const buttons = [...html.getElementsByTagName("nav")[0].getElementsByTagName("button")];
    expect(buttons.map((b) => b.dataset.sectionId)).toEqual(SECTION_META.map((m) => m.id));
    const enabled = buttons.filter((b) => !b.disabled).map((b) => b.dataset.sectionId);
    expect(headings.filter((id) => enabled.includes(id))).toEqual(enabled);
    if (state === props) {
      expect(headings).toEqual(enabled);
    }
  }
});
