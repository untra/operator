---
title: "Antigravity CLI"
description: "Use Google Antigravity CLI (agy) as an Operator LLM tool."
layout: doc
---

[Antigravity CLI](https://antigravity.google/docs/getting-started) (`agy`) is Google's agentic CLI. In Operator it is an **LLM tool** (binary `agy`). Google the API is a separate [model provider](/getting-started/model-servers/google/).

## Status

Alpha. Catalog slug `agy`, binary `agy`.

## Install

Follow the [Antigravity CLI getting started guide](https://antigravity.google/docs/getting-started) so `agy` is available on your `PATH`.

Operator detects it with `which agy` and `agy --version`. `health_ok` means the binary is on **this host's** PATH.

## Authenticate

Locally, run `agy` and follow the on-screen Google sign-in prompts.

For API key probes against the Google model provider or remote sessions that need credentials in the environment:

```bash
export GEMINI_API_KEY="..."
```

## Launch

Pair the tool in a delegator. Omitting `model_server` resolves to the implicit `google-api` provider:

```toml
[[delegators]]
name = "agy-neon"
llm_tool = "agy"
model = "gemini-4-neon-medium"
# model_server omitted -> implicit google-api
```

Run `agy models` to see the models available to your account.

Project discovery looks for `AGENTS.md` (shared default) or `GEMINI.md` at the repo root.

Antigravity CLI speaks Google's protocol. Pointing it at Ollama or OpenRouter requires a protocol bridge, the same as Gemini CLI and Claude.

## Gaps (Alpha)

- Initial launch runs interactively (`agy --model ... -i "$(cat prompt)"`); caller-assigned session UUIDs are not passed at launch (resume uses `agy --resume <id>`).
- Relay MCP and permission translators are not implemented for Antigravity CLI yet.
