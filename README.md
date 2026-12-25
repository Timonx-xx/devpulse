<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="DevPulse" src="apps/desktop/src/brand/light.svg" width="76" height="76">
</picture>

# DevPulse

A local-first desktop workbench for dispatching coding agents, picking up tickets, and handing work over.

**English** · [简体中文](README.zh-CN.md)

[![CI](https://github.com/Timonx-xx/devpulse/actions/workflows/ci.yml/badge.svg)](https://github.com/Timonx-xx/devpulse/actions/workflows/ci.yml)

</div>

## What it is

DevPulse runs the coding agent CLIs already installed and signed in on your machine (Codex, Claude Code, Gemini CLI, Grok, OpenCode and others) against your local repositories. It adds the parts around them: task isolation, review, a project knowledge base, Feishu (Lark) tickets, and handoffs between teammates.

It does not provide models or resell quota. Solo use needs no server. Teams can self-host a small Hub for accounts, tickets, handoffs and shared knowledge.

## Problems it addresses

| Problem | What DevPulse does |
| --- | --- |
| Requests sent in chats or document mentions get buried | Puts tickets in a claim pool with an owner and a status |
| Vague tickets lead to the wrong change | Starts with read-only analysis, asks for missing details, and edits code only after confirmation |
| Every new agent session needs the same background | Attaches relevant project rules and documents at dispatch |
| Handoffs lose the branch, commit and reasoning | Packs them into a capsule the next person can restore from |
| Each agent has its own interface and history | Runs them in one task list with one review flow |

## Features

### Multi-agent dispatch

- 21 built-in agent definitions plus custom ACP or CLI agents. Codex, Claude Code and Grok use native drivers. The others use ACP.
- For WorkBuddy Code, select **CodeBuddy**. The driver runs `codebuddy --acp`. Sign in locally and verify that your CLI supports this flag.
- Run a task in an isolated Git worktree, directly in the project folder, or in a scratch session.
- Send follow-ups, steer a running turn, approve commands, or stop. Switching agents keeps the workspace but starts a new agent session.
- Review diffs, then commit. Likely secret files are excluded by default. Pushing is a separate step, and force push is not available.

### Feishu tickets and claiming

- Create a ticket by mentioning the bot in a group chat. Tickets can be written to a Feishu Bitable and enter the claim pool.
- Claim a ticket on its own, or claim it and open a prefilled agent task.
- Status changes sync back to the Bitable when write-back is enabled.
- Split a requirement document into items with acceptance criteria. Nothing is distributed until someone confirms the result.

### Project knowledge base

- Reads Markdown from `docs/` and `.ai/` in your repository, so documents are versioned and reviewed with the code.
- Full-text search, in-app editing, and read-only Q&A with source links.
- Documents can declare the code they cover. If that code changes later, the document is marked for review.
- Teams can share knowledge through the Hub, with separate snapshots per environment branch.

### Handoff capsules

- A capsule (`#H-xx` in a team, `#L-xx` locally) records the project, branch, commit, key files and notes.
- The recipient can restore an isolated worktree from it. The commits must already be pushed and the project must exist locally.

### Team Hub

- One Rust binary with SQLite. Docker Compose and bare-metal deployment are supported.
- Accounts, invite codes, roles, project access, the claim pool, capsules and shared knowledge.
- Product, QA and operations members can file tickets and read project knowledge without a local checkout.

### Global search

Press **Ctrl+K** (**⌘K** on macOS) to search tasks, capsules, knowledge documents, pending Feishu items and Shared Center entries. Narrow results by source, project, status or time and open the original item. Team results depend on your sign-in and project access.

### Shared Center

1. Choose a team-wide or project scope. Import rules and Skills from a directory, or create an MCP template using a form or JSON. Only environment variable names are retained.
2. Desktop previews and the Hub use the same scanner. The Hub rescans before publishing. Suspected secrets and high-risk scripts block publication. Warnings such as IP addresses, device identifiers and possible prompt injection require confirmation tied to the content.
3. Pick a version and product. Review the rule diff, Skill files and scripts, MCP command and conflicts before installing. Enter MCP credentials locally. Installation does not execute the scripts.
4. Inspect version history and actions on the listing. Use local installation records to pin or uninstall a version. Updates require a manual install.

[25 product layouts](crates/devpulse-core/src/agent_layouts.json) guide discovery, conflict checks and file placement. Supported content types vary by product. See [installation and scanning](docs/store-install.md).

### Team backups and recovery drills

In **Team → Backup**, an administrator sets a passphrase and saves an encrypted recovery file to initialize the first snapshot. Store the file and passphrase separately offline. Connected desktops check every 15 minutes, download the latest encrypted snapshot and acknowledge it after reading and verifying the local copy. Administrators create subsequent snapshots manually.

The panel lists snapshot time and size, passphrase status, health and holders. Counts use acknowledgements for the latest snapshot from the past 24 hours. Administrators can run a read-only local decryption drill. A drill leaves the server intact. Operators still need regular full-volume backups.

### Rule governance

- Shows which local agent rules, Skills and MCP servers apply to a project.
- Surfaces conflicts between rule sources, resolves them by priority, and allows Skills and MCP servers to be toggled per project.

### Quota and usage

- Review the context breakdown before dispatch to see which rules and documents are included.
- Token usage by task and model, stored locally.
- Quota windows, plan and reset time for agents that expose them through official interfaces. Unsupported agents are labelled as such.
- Tasks pause when an agent repeats the same error or action. Read-only analysis has configurable call limits.

## Technical notes

- **Rust core.** The domain model, task runner, Hub and desktop shell are written in Rust. The UI is React and TypeScript on Tauri 2.
- **Local-first.** Agents run on the machine that holds the repository. Tasks and conversations are stored in local SQLite.
- **Append-only device logs.** Optional multi-device sync uses a private GitHub repository. Each device writes only to its own log, and conflicting edits to the same field are kept for you to resolve.
- **Analysis before edits.** Read-only analysis is a separate phase from execution, enforced through each agent's permission controls.
- **Tiered context.** Required rules are attached as text within a budget. Other relevant documents are listed as an index and read on demand. The amount depends on the agent and the type of task.
- **Signed updates.** The app verifies the update signature before installing.

## Architecture

```text
 Feishu group / docs                       Teammates' desktops
          │                                         │
          ▼                                         ▼
┌──────────────────────────────────────────────────────────────┐
│ Team Hub (optional, self-hosted)               devpulse-hub  │
│ accounts · claim pool · capsules · shared knowledge · SQLite │
└──────────────────────────────┬───────────────────────────────┘
                               │ HTTP + event stream
┌──────────────────────────────▼───────────────────────────────┐
│ Desktop                                    Tauri 2 + React   │
│ tasks · review · knowledge · capsules · usage                │
├──────────────────────────────────────────────────────────────┤
│ devpulse-runner                                              │
│ agent drivers · worktrees · context · guardrails · commits   │
├──────────────────────────────────────────────────────────────┤
│ devpulse-core                                                │
│ domain model · SQLite storage · sync · redaction             │
└──────────────┬────────────────────────────────┬──────────────┘
               ▼                                ▼
     Local agent CLIs                 Local Git repositories
```

| Path | Contents |
| --- | --- |
| `crates/devpulse-core` | Domain model, storage, sync and redaction |
| `crates/devpulse-runner` | Agent drivers, Git, knowledge base and connectors |
| `crates/devpulse-feishu` | Feishu protocol, cards and long connection |
| `crates/devpulse-hub` | Team Hub server |
| `apps/desktop` | Tauri shell and React UI |

### Where data goes

- Your agent sends prompts and relevant code to its model provider, just as it does when run from a terminal.
- DevPulse uses the CLI's existing sign-in and does not read or copy its credential files.
- The Hub stores team accounts, tickets, capsules, knowledge documents, published packages, encrypted snapshots and replica acknowledgements. Capsules and Feishu result cards can contain file names or short code excerpts.

## Quick start

### Install on Windows

Prebuilt releases are currently **Windows x64 only**.

1. Install Git and at least one agent CLI, then sign in. For example, install and sign in to Codex with the following commands.
   ```bash
   npm install -g @openai/codex
   codex login
   ```
2. Download `DevPulse_…_x64-setup.exe` from [Releases](https://github.com/Timonx-xx/devpulse/releases). Administrator rights are not required.
3. The installer has no Windows code-signing certificate yet, so SmartScreen may warn you. Check that the file came from the page above, then choose **More info → Run anyway**.
4. Open DevPulse and follow the setup checklist. For a first task, add a project, turn on read-only analysis, and ask the agent to explain the project structure.

See the [setup guide](docs/getting-started.md) (Chinese) for other agents, invite codes and Feishu.

### Run from source

Requires Rust 1.95+, Node.js 22, pnpm 10 and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/). The desktop app can also be built from source on macOS.

```bash
git clone https://github.com/Timonx-xx/devpulse.git
cd devpulse/apps/desktop
pnpm install
pnpm tauri dev
```

Run the tests from the repository root:

```bash
cargo test --workspace
pnpm --dir apps/desktop test
```

### Deploy a Team Hub (optional)

```bash
docker compose up -d --build
curl http://127.0.0.1:7878/api/health
```

Then create the first administrator from the Team page in the desktop app. Use HTTPS outside a trusted network. See [Hub deployment](docs/hub-deploy.md).

For existing deployments, take a cold volume backup, update the Hub and check that `/api/health` lists `store_layouts` and `replica_backup` in `features`. Then update the desktops. See [panel, Compose and rollback steps](docs/hub-deploy.md#7-多端备份上线与回滚).

## Current limitations

- [v0.2.62 CI](https://github.com/Timonx-xx/devpulse/actions/runs/51786553746) covers automated tests and builds. The 25 layouts have not all been tested on actual installations. Live WorkBuddy Code dispatch, production multi-device distribution and a full host restore remain unverified.
- Agents run on your computer. It must be on, online and running DevPulse to accept work from Feishu.
- A running session cannot move to another device.
- There is no hard token cap, so large tasks can still use a lot of quota.

## Documentation

Most documents are in Chinese.

- [Project overview](docs/overview.md)
- [Knowledge base conventions](docs/knowledge-base.md)
- [Feishu integration](docs/feishu-docs.md)
- [Multi-device sync](docs/github-sync.md)
- [Usage and quota](docs/usage-and-quota.md)
- [Build and release](docs/build-and-release.md)
- [Contributor rules](AGENTS.md)

## Acknowledgments and license

Task dispatch and multi-agent workflows were inspired by [Hermesh](https://github.com/hermeshai/hermesh). See [NOTICE](NOTICE).

No open-source license has been chosen yet. The package is currently marked `UNLICENSED`.
