---
title: "Supported Git Repositories"
description: "Git hosting integrations for Operator."
layout: doc
---

Operator integrates with Git hosting platforms to manage branches and pull/merge requests.

Gitea's official CLI is [gt](https://docs.gitea.com/cli/). Operator uses [Tea](https://gitea.com/gitea/tea) for its Gitea and Forgejo integrations. Install Tea 0.13 or later with the `tea api` command on execution targets that perform PR operations.

## Prerequisites

All providers require:

| Requirement | Purpose | Verification |
|------------|---------|--------------|
| `git` | Version control operations | `git --version` |

## Available Integrations

Statuses follow the [feature maturity](/maturity/) scale; see
[Provider Support](/getting-started/git/provider-support/) for the full tier
table and architecture.

| Platform | Status | CLI Tool | Notes |
|----------|--------|----------|-------|
| [GitHub](/getting-started/git/github/) | Beta | `gh` | Full PR integration |
| [GitLab](/getting-started/git/gitlab/) | Alpha | `glab` | Full MR integration |
| [Forgejo](/getting-started/git/forgejo/) | Alpha | `tea` | Full PR integration via `tea api` |
| [Gitea](/getting-started/git/gitea/) | Alpha | `tea` | Full PR integration via `tea api` |

## Connect a provider in VS Code

Expand **Git** in the Operator status tree and select your provider. For GitLab, Forgejo, and Gitea, confirm the HTTPS origin of your instance. Follow the authentication prompt. With a hosted connection, Operator checks the server's CLI and saves the configuration on the server. Set the displayed token environment variable there for persistence across restarts.

With a local configuration and the daemon offline, setup saves to the workspace. The tree labels locally visible credentials as unverified by Operator. Select the token row to run setup again. Existing Bitbucket and Azure DevOps configurations appear as detection-only.

## Provider Auto-Detection

Operator detects your Git provider from the remote URL automatically. You can override this in config:

```toml
[git]
provider = "github"   # or "gitlab", "gitea", "forgejo"
```

## Shared Git Configuration

These settings apply regardless of provider:

```toml
[git]
branch_format = "{type}/{ticket_id}"   # Branch naming pattern
use_worktrees = false                   # Per-ticket worktree isolation
```

**Branch format variables:** `{type}` is the ticket type prefix (e.g., `feature`, `fix`, `spike`, `investigation`), `{ticket_id}` is the ticket identifier.

**Worktrees:** When enabled, Operator creates isolated git worktrees per ticket, allowing parallel development without branch switching.

## How It Works

When an agent completes work on a ticket:

1. **Branch**: Creates a feature branch from main
2. **Commit**: Commits changes with ticket reference
3. **Push**: Pushes branch to remote
4. **PR/MR**: Opens a pull request or merge request for review

## Local Git

Even without platform integration, Operator manages local Git operations:

- Branch creation and checkout
- Commit formatting with ticket IDs
- Branch cleanup after completion
- Worktree management for parallel development

Local git operations require only the `git` binary-no provider CLI or tokens needed.

## Adding Provider Support

See the [Provider Support](/getting-started/git/provider-support/) guide for architecture details on implementing new providers.
