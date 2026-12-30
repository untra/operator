export const DOCS_BASE_URL = "https://operator.untra.io";

export const SECTION_META = [
  {
    id: "section-primary",
    label: "Workspace Configuration",
    summary: "Set the working directory and session wrapper.",
    docsPath: "/configuration/",
    description: "The working directory contains your managed repositories.",
  },
  {
    id: "section-kanban",
    label: "Kanban Providers",
    summary: "Connect a board to manage tickets.",
    docsPath: "/getting-started/kanban/",
    description: "Map external projects, issue types, and statuses.",
  },
  {
    id: "section-workflows",
    label: "Workflows",
    summary: "Choose the issue type that defines a ticket's steps.",
    docsPath: "/getting-started/workflows/",
    description: "Collections group workflows by purpose.",
  },
  {
    id: "section-agents",
    label: "Coding Agents",
    summary: "Configure coding agent behavior and detected tools.",
    docsPath: "/getting-started/agents/",
    description: "Agent settings control parallel launches and worktrees.",
  },
  {
    id: "section-model-providers",
    label: "Model Providers",
    summary: "Connect model providers and create delegators from their live models.",
    docsPath: "/getting-started/model-servers/",
    description: "Delegators pair a coding agent with a model.",
  },
  {
    id: "section-git",
    label: "Git Repositories",
    summary: "Configure workspace Git provider and branch settings.",
    docsPath: "/getting-started/git/",
    description: "These settings apply to managed repository workflows.",
  },
  {
    id: "section-projects",
    label: "Operator Managed Projects",
    summary: "Browse, assess, and open managed projects.",
    docsPath: "/configuration/",
    description: "Manage your project list in the Operator UI.",
  },
] as const;

export type SectionMeta = (typeof SECTION_META)[number];
export const [primary, kanban, workflows, agents, modelProviders, git, projects] = SECTION_META;
