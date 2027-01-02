<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="Miaomo" src="apps/desktop/src/brand/light.svg" width="80" height="80">
</picture>

# Miaomo

**A local-first desktop workbench for orchestrating coding agents.**
Dispatch your local agent CLIs in isolated workspaces, review diffs safely, run multi-agent relays and races, and optionally add self-hosted team collaboration.

[简体中文](README.md) · **English** · [Visual Guide (中文)](https://timonx-xx.github.io/miaomo/) · [Latest Release](https://github.com/Timonx-xx/miaomo/releases/latest) · [Changelog](CHANGELOG.md)

[![CI](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml/badge.svg)](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Timonx-xx/miaomo?label=latest)](https://github.com/Timonx-xx/miaomo/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%28source%29-blue)](#quick-start)
[![Stack](https://img.shields.io/badge/built%20with-Rust%20%2B%20Tauri%202%20%2B%20React-orange)](#architecture)
[![License](https://img.shields.io/badge/license-UNLICENSED-lightgrey)](#acknowledgments--license)

[Why Miaomo](#why-miaomo) · [Key Features](#key-features) · [Screenshots](#screenshots) · [Quick Start](#quick-start) · [Supported Agents](#supported-agents) · [Architecture](#architecture) · [Privacy & Security](#privacy--security) · [Documentation](#documentation)

</div>

---

## Why Miaomo

Running Codex, Claude Code, or Gemini CLI directly in a terminal is great for single tasks, but real-world parallel development quickly runs into friction: overlapping edits in the same working tree, scattered approvals and diff reviews, no structured way to compare or chain multiple agents, and no handoff path across a team.

**Miaomo** drives the coding agent CLIs already installed and signed in on your machine against your local Git repositories, adding the missing workbench layer around them:

- **Bring your own CLIs & accounts**: Miaomo never provides models, resells quota, or reads/copies your CLI credential files.
- **Zero-server solo use**: Everything runs locally with SQLite and Git worktrees—no backend required.
- **Optional self-hosted Team Hub**: Teams can deploy a single Rust + SQLite binary for accounts, Feishu (Lark) tickets, handoff capsules, shared knowledge, and a Shared Center.

| Capability | Solo / Local (Default, Zero Server) | Team Mode (Optional Self-Hosted Hub) |
| --- | --- | --- |
| **Execution & Storage** | Runs locally; tasks, sessions & reviews stay in local SQLite | Agents still run on each member's machine; Hub stores collaboration metadata & encrypted snapshots |
| **Multi-Agent Orchestration** | 21 built-in agents, worktree isolation, split view, relay, race mode, verified delivery, side chat | Full local orchestration plus repo-free ticket intake & read-only analysis for PM / QA / Ops |
| **Bots & Extensions** | Local private bots, private multi-bot rooms, 2-step personal Feishu bot, local `.mpkg` plugins | Cross-device E2EE mailbox & rooms, remote device management & phone approval, Team Shared Center |
| **Knowledge & Delivery** | Git-versioned `docs/` & `.ai/` KB, requirement splitting, drift detection, safe commit & push | Shared team KB, Feishu Bitable & claim pool, handoff capsules, tamper-evident audit logs |

---

## Key Features

### 1. Multi-Agent Dispatch & Workspace Isolation

- **Safe workspace isolation**: Tasks run in isolated Git worktrees by default (or in-place / scratch sessions). Repository binding automatically preflights Git/worktree readiness, lock files, permissions, and disk space, falling back visibly rather than silently if worktrees are unavailable.
- **Read-only analysis & granular approvals**: Analyze first before editing. The latest pending approval stays docked above the composer with **Allow Once / Allow for Session / Allow All in Session / Decline**, alongside a per-task security policy picker (**Read-Only / Ask Every Time / Workspace Auto / Allow All**).
- **End-to-end delivery flow**: Live task progress checklists, follow-ups, mid-turn steering, and agent switching on the same workspace. End-of-turn diff review excludes suspected secret files by default and keeps push as a separate, non-force step.
- **Environment convenience**: Scan local Git repositories, install/upgrade supported agents in-app, configure per-agent proxies, and import existing Claude Code / Codex terminal sessions.

### 2. Multi-Agent Orchestration: Relay, Race Mode, Verification & Split View

- **Relay**: Chain multiple agents in one workspace—e.g. `@Gemini规划→@Claude执行→@Grok检查 fix login timeout` (plan → execute → review)—with automatic rework rounds, runner-executed verification commands, semi-auto handoff review, and rollback to any leg. See [Relay Mode (Chinese)](docs/relay.md).
- **Race Mode**: Send the same prompt to 2–4 agents or models in parallel isolated worktrees from the same base commit. Compare diffs file by file, merge the winner, and clean up the rest—no black-box AI scoring.
- **Verified Delivery**: Enable verification so an agent's "done" claim is checked against a generated checklist, runner-executed tests, file-scope constraints, and a second agent's read-only audit. Standard turns also catch premature wrap-ups with unfinished steps.
- **Split View & Side Chat**: Pin up to 4 concurrent sessions side by side (`⌘\` / `Ctrl+\`), and open a read-only **Side Chat** (`⌘⇧;` / `Ctrl+Shift+;`) to ask questions about the codebase without interrupting the active turn.

### 3. Private Bots, Multi-Bot Group Chat & Remote Use

- **Private bound bots**: Connect personal bots via a 3-step wizard under **Settings → Bot** with project whitelists, allowed-agent whitelists, `0600` local credential files, real liveness checks, streamlined Webhook wake setup, and proxy approval (dangerous actions stay locked to desktop confirmation). See [Private Bots Guide (Chinese)](docs/private-bots.md).
- **Multi-bot group chat**: Invite bound bots into private rooms with a designated lead bot, `@` mentions, and roundtable discussions. Rooms are strictly private to their owner, work offline locally or over E2EE Hub sync, and only open task drafts upon explicit approval. See [Group Chat Guide (Chinese)](docs/rooms.md).
- **Remote use**: Manage agents across your own machines over E2EE, approve or decline requests from your phone via QR code, and optionally enable a Remote MCP connector for clients such as claude.ai. See [Remote Use (Chinese)](docs/private-bots.md#8-远程使用).

### 4. Project Knowledge Base, Requirement Splitting & Drift Detection

- **Versioned Markdown KB**: Indexes `docs/` and `.ai/` right inside your repositories using a Skills-style static title catalog with agent-driven on-demand reading (cache-stable static prefix, hierarchical directory folding for large KBs, strict manual exclusion without re-adding), plus full-text search, in-app editing, indexability health checks, cited read-only Q&A, and automatic staleness alerts when covered code changes. See [Knowledge Base Conventions (Chinese)](docs/knowledge-base.md).
- **Requirement splitting & drift detection**: Import local or Feishu documents, split them locally in read-only mode into structured acceptance criteria, and run deterministic (ID, path scope, baseline SHA-256) + read-only AI diff audits before committing or merging.

### 5. Optional Team Collaboration: Self-Hosted Hub & Feishu Integration

- **Lightweight Team Hub**: A single Rust binary + SQLite (`devpulse-hub`) providing accounts, invite codes, roles, project access control, claim pool, handoff capsules (`#H-xx`), audit logs, scheduled multi-device encrypted backups, and a guided server-migration wizard. See [Hub Deployment Guide (Chinese)](docs/hub-deploy.md).
- **Feishu (Lark) tickets & claiming**: Unified onboarding under **Settings → Feishu** (2-step personal / 2-step member / 3-step admin). Mention the bot in group chats to file tickets into Feishu Bitable and the claim pool without auto-starting any member's local AI, or mention 2–8 teammates in one message to split a requirement into tracked subtasks. Non-developers can work without cloning any repository. See [Feishu Integration (Chinese)](docs/feishu-docs.md).

### 6. Standard Plugins (`.mpkg`) & Shared Center

- **Out-of-process standard plugins**: Install Ed25519-signed `.mpkg` packages locally, via HTTPS URL, or hot-reload from a local dev folder. Extend agent drivers, chat channels, MCP tools, virtual KB overlays (hard-capped at ≤ 1,200 tokens/turn), and task hooks using `@miaomo/plugin-sdk`, `miaomo-plugin-sdk`, and the `miaomo-plugin` CLI. See [Plugin API Guide (Chinese)](docs/plugin-api.md).
- **Team Shared Center**: Distribute rules, Skills, MCP templates, and signed plugins across [25 product config layouts](crates/devpulse-core/src/agent_layouts.json) with dual-side security scanning and OS keychain secret isolation. See [Install Boundaries (Chinese)](docs/store-install.md).

### 7. Desktop Widget, Global Search & Usage Insights

- **Desktop status widget (macOS + Windows)**: A click-through animated cat-and-yarn widget showing active agents, pending approvals, failures, and completed tasks at a glance; hover to inspect progress and click to jump straight into the task.
- **Global search & notifications**: Press `⌘K` / `Ctrl+K` to search across tasks, capsules, Feishu items, knowledge docs, and Shared Center listings; time-grouped notifications include `+/-` line counts.
- **Overview, usage sharing & diagnostics**: Track real-time activity, per-model context window occupancy (e.g., 1M window for Opus 4.x), local token usage (exportable as a 5× high-res masked PNG card), local Git commits, and supported official agent quotas, plus one-click redacted diagnostic bundles. See [Usage & Quota (Chinese)](docs/usage-and-quota.md).

---

## Screenshots

> All screenshots below use anonymized sandbox demo data.

<table>
  <tr>
    <td colspan="2">
      <img src="docs/assets/desktop-widget.png" alt="Desktop widget for macOS and Windows" />
      <br /><sub><strong>Desktop Widget (macOS + Windows)</strong>: yarn balls display each agent's logo; batting means running, looking up means awaiting approval, and hovering opens Cloud or Tag progress previews.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/new-task-home-light.png" alt="New Task Home (Light)" />
      <br /><sub><strong>New Task Home (Light)</strong>: bottom-anchored composer combining project/branch, workspace mode, agent/model, security policy, race mode, and relay.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/new-task-home-dark.png" alt="New Task Home (Dark)" />
      <br /><sub><strong>New Task Home (Dark)</strong>: neutral dark theme following system preference, focused on clean dispatch.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/overview-notifications.png" alt="Overview and Notification Center" />
      <br /><sub><strong>Overview &amp; Notification Center</strong>: route graph across devices, spaces, and projects alongside time-grouped notifications with <code>+/-</code> diff counts.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/task-analysis.png" alt="Task detail with read-only analysis" />
      <br /><sub><strong>Read-Only Analysis First</strong>: isolated worktree execution with structured findings, branch changes, origin metadata, and usage.</sub>
    </td>
  </tr>
</table>

<details>
<summary><strong>More screenshots (Relay, Race Mode, Side Chat, Group Chat, Capsules, Drift Detection, Usage Card, Onboarding &amp; macOS)</strong></summary>

<table>
  <tr>
    <td colspan="2">
      <img src="docs/assets/widget-idle.png" alt="Idle desktop cat widget" />
      <br /><sub><strong>Idle Desktop Cat</strong>: raises its head and tail on hover; click to launch a new task.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/relay-plan.png" alt="Planning a relay" />
      <br /><sub><strong>Relay Plan</strong>: chain plan, execute, and review legs in one prompt; fully automatic by default.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/relay-stop.png" alt="Relay paused on out-of-scope change" />
      <br /><sub><strong>Stops Only When Needed</strong>: flags out-of-scope edits so you can revert specific files or continue.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/race-compare.png" alt="Race mode diff comparison" />
      <br /><sub><strong>Race Mode</strong>: run multiple agents on the same task, compare file-by-file diffs, and merge your pick.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/side-chat.png" alt="Read-only side chat" />
      <br /><sub><strong>Side Chat</strong>: ask read-only questions alongside a running task and reuse answers in the main thread.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/rooms/rooms-light.png" alt="Multi-bot group chat (Light)" />
      <br /><sub><strong>Multi-Bot Group Chat (Light)</strong>: invite bound bots for private collaboration with lead bot and <code>@</code> mentions.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/rooms/rooms-dark.png" alt="Multi-bot group chat (Dark)" />
      <br /><sub><strong>Multi-Bot Group Chat (Dark)</strong>: strictly private to the owner; works locally offline or over E2EE Hub sync.</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/usage-card.png" alt="Usage share card" />
      <br /><sub><strong>Usage Share Card</strong>: export local token usage as a crisp 5× PNG (4400px wide, project names masked by default).</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/capsules-pool.png" alt="Handoff capsules and claim pool" />
      <br /><sub><strong>Handoff Capsules &amp; Claim Pool</strong>: claim tickets, restore isolated workspaces, release back to the pool, or archive to the KB.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/requirement-drift.png" alt="Requirement drift detection report" />
      <br /><sub><strong>Requirement Drift Detection</strong>: deterministic path/hash verification paired with read-only AI diff auditing.</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/capsules-collab.png" alt="Multi-owner requirement splitting" />
      <br /><sub><strong>One Message, Several Owners</strong>: mention multiple teammates in Feishu to create a requirement with tracked per-owner subtasks.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/onboarding-gate.png" alt="First-run onboarding" />
      <br /><sub><strong>First-Run Onboarding</strong>: guided 3-step setup for picking an agent, binding a repo, and trying a read-only sample task.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/update-dialog.png" alt="In-app update dialog" />
      <br /><sub><strong>Signed In-App Updates</strong>: Ed25519-verified updates with release notes and one-click install.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/macos-task-light.png" alt="macOS light theme awaiting approval" />
      <br /><sub><strong>macOS (Light)</strong>: inline pending approval with command and reason; collapsible workspace sidebar.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/macos-task-dark.png" alt="macOS dark theme running task" />
      <br /><sub><strong>macOS (Dark)</strong>: live execution view with retry, cancel, and redacted diagnostic export when stalled.</sub>
    </td>
  </tr>
</table>

</details>

---

## Quick Start

### Downloads

| Component | Artifacts / Platforms | Link |
| --- | --- | --- |
| **Desktop (Windows)** | `Miaomo_<ver>_x64-setup.exe` (no admin required) | [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) |
| **Desktop (macOS 13+)** | Apple Silicon `aarch64.dmg` / Intel `x64.dmg` | [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) |
| **Desktop (Linux)** | Build and run from source | [Run from Source](#run-from-source-including-linux) |
| **Companion CLIs** | `miaomo-bot`, `miaomo-plugin` (Linux / macOS / Windows) | [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) |
| **Team Hub (Optional)** | One-line Docker Compose, GHCR image, Linux static binaries | [Deploy Guide (Chinese)](docs/hub-deploy.md) |
| **Visual Guide** | Step-by-step walkthrough with screenshots (Chinese) | [Read Online](https://timonx-xx.github.io/miaomo/) |

### Install on Windows

1. Install Git and at least one coding agent CLI, then sign in (e.g. Codex):
   ```bash
   npm install -g @openai/codex
   codex login
   ```
2. Download and run `Miaomo_<ver>_x64-setup.exe` from [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) (no administrator rights needed).
3. Because the installer is not yet commercially code-signed, click **More info → Run anyway** if Windows SmartScreen prompts.
4. Complete the 3-step first-run guide to select a detected local agent and repository (see [Setup Guide](docs/getting-started.md)).

### Install on macOS

Supports Apple Silicon (`aarch64`) and Intel (`x64`) on macOS 13 or later.

1. Install Git (`xcode-select --install`) and at least one coding agent CLI, then sign in.
2. Download the matching `.dmg` from [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) and drag **Miaomo** into Applications.
3. Because the bundle is not notarized with an Apple Developer ID, approve it once on first launch:
   - **macOS 15+**: try opening Miaomo, dismiss the alert, then go to **System Settings → Privacy & Security** and click **Open Anyway**.
   - **macOS 13 / 14**: Control-click Miaomo in Applications → **Open**.
   - **Or via Terminal**: `xattr -dr com.apple.quarantine /Applications/Miaomo.app`
4. Subsequent releases update in-app via Ed25519-signed bundles without repeating Gatekeeper approval (macOS may ask for Keychain access after an ad-hoc-signed update—click **Always Allow**).

### Run from Source (Including Linux)

**Prerequisites**: Rust 1.95+, Node.js 22+, pnpm 10+, and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
git clone https://github.com/Timonx-xx/miaomo.git
cd miaomo

# Start desktop dev mode
pnpm --dir apps/desktop install
pnpm --dir apps/desktop tauri dev
```

Run the test suite:

```bash
cargo test --workspace
pnpm --dir apps/desktop test
```

### Deploy a Self-Hosted Team Hub (Optional)

Miaomo does not offer a hosted Hub; solo use needs no server. For multi-device or team use, point a domain at a Linux server with Docker Compose v2 and open TCP ports 80 and 443:

```bash
curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh \
  && bash install-hub.sh hub.example.com
```

Native Linux static binaries (`x86_64` / `aarch64`) are also published on [Releases](https://github.com/Timonx-xx/miaomo/releases/latest). After startup, create the initial administrator in **Settings → Hub** and pair additional devices with one-time pairing codes; personal and team Hubs stay isolated side by side. See [Deployment & Pairing (Chinese)](docs/hub-deploy.md#pairing) and [Shared Wake Settings (Chinese)](docs/private-bots.md#shared-wake).

---

## Supported Agents

Miaomo includes **21 built-in agent definitions** plus custom ACP/CLI and private bot support. All built-in agents reuse your existing local CLI login without touching credential files.

| Transport | Agents |
| --- | --- |
| **Native Drivers (3)** | **Codex** (`codex app-server`), **Claude Code** (`stream-json`), **Grok** (`stream-json`) |
| **Unified ACP Driver (18)** | **Antigravity**, **Gemini CLI**, **OpenCode**, **Cursor**, **GitHub Copilot**, **Goose**, **Cline**, **Kilo**, **Amp**, **Kiro**, **Qwen**, **Kimi**, **DeepSeek**, **Droid**, **Auggie**, **CodeBuddy** (WorkBuddy Code via `codebuddy --acp`), **Junie**, **Aider** |
| **Custom & Extensions** | Custom ACP / CLI agents, Private Bound Bots (`miaomo-bot`), Standard Plugin Drivers (`.mpkg`) |

> For detailed per-agent capabilities (approvals, resume, usage, reasoning effort), see [Agent Integration Matrix (Chinese)](docs/agent-integration-matrix.md).

---

## Architecture

```text
 Feishu Chats / Docs                         Teammates' Desktops
         │                                            │
         ▼                                            ▼
┌──────────────────────────────────────────────────────────────┐
│ Team Hub (optional, self-hosted)               devpulse-hub  │
│ Accounts · Claim Pool · Capsules · Shared KB · Store · SQLite│
└──────────────────────────────┬───────────────────────────────┘
                               │ HTTP + Event Stream
┌──────────────────────────────▼───────────────────────────────┐
│ Desktop App                                Tauri 2 + React   │
│ Tasks · Diff Review · KB · Splitting · Capsules · Overview   │
├──────────────────────────────────────────────────────────────┤
│ devpulse-runner                                              │
│ Agent Drivers · Worktrees · KB Injection · Drift · Plugins   │
├──────────────────────────────────────────────────────────────┤
│ devpulse-core                                                │
│ Domain Model · SQLite Store · Sync · Signing · Redaction     │
└──────────────┬────────────────────────────────┬──────────────┘
               ▼                                ▼
       Local Agent CLIs                    Local Git Repos
```

### Workspace Layout

| Path | Responsibility |
| --- | --- |
| `crates/devpulse-core` | Domain model, SQLite storage & migrations, plugin manifest/Ed25519 verification, sync, and credential redaction |
| `crates/devpulse-runner` | Agent drivers, out-of-process plugin supervisor, `miaomo-plugin` CLI, Git, KB, verification/relay/race engines, and drift detection |
| `crates/devpulse-feishu` | Feishu protocol, interactive cards, and long-connection client |
| `crates/miaomo-bot` | Standalone CLI for private bound bots (pairing, remote dispatch, E2EE mailbox, wake) |
| `crates/devpulse-hub` | Self-hosted Team Hub server |
| `crates/miaomo-telemetry` | Minimal anonymous telemetry collector (HTTPS rate-limited, zero IP storage, built-in dashboard) |
| `crates/miaomo-plugin-sdk` | Thin Rust SDK for out-of-process standard plugins |
| `packages/plugin-sdk` | Zero-dependency Node/TS plugin SDK (`@miaomo/plugin-sdk`) and webhook channel sample |
| `apps/desktop` | Tauri 2 desktop shell and React + TypeScript workbench UI |

---

## Privacy & Security

| Area | Data Boundary |
| --- | --- |
| **Model Providers & CLI Auth** | Local agent CLIs send prompts and relevant code directly to their configured providers, identical to terminal usage. Miaomo reuses existing CLI sign-in sessions and **never reads or copies CLI credential files**. |
| **Local Sessions & Repos** | Regular desktop tasks, full reasoning/tool logs, Git repositories, and local paths stay on the executing machine in SQLite (`miaomo.db`, reusing legacy `devpulse.db` on upgrade) and are not uploaded to the Hub. |
| **Self-Hosted Hub & Remote Use** | The Hub stores accounts, tickets, capsules, shared docs, Shared Center packages, and encrypted snapshots. Cross-device remote management, group chat, and phone approval are end-to-end encrypted (Hub relays ciphertext only). **Remote MCP exception**: disabled by default; when enabled, the Hub holds the connector key, so a Hub admin could technically inspect routed task content and results are returned to the connected client. |
| **Team Feishu Dispatch** | Only when a turn is triggered via team Feishu dispatch does the desktop send the agent's **final turn reply** and approval description—after **dual-side outbound + Hub credential redaction**—to render Feishu cards and update linked capsules. Source code, local paths, and intermediate tool logs are not uploaded, and full-result retrieval is restricted to the executing owner (`403` otherwise). |
| **Anonymous Basic Telemetry (Opt-out anytime)** | Enabled by default to understand overall installs and OS/hardware distribution for prioritizing cross-platform work. Strictly reports **4 fields only**: **device model** (no hostname/serial), **OS version & arch**, **Miaomo version**, and a **local random UUIDv4 install ID** (isolated from device/team IDs). **Never collects** code, prompts, project names, paths, usernames, usage, or IP logs. Disable anytime in **Settings → About → Anonymous Usage Statistics** (where you can inspect the exact 4 values) or via `MIAOMO_TELEMETRY_DISABLED=1`. See [Telemetry (Chinese)](docs/telemetry.md). |

> Please report security vulnerabilities privately rather than in public issues. See [SECURITY.md](SECURITY.md).

---

## Current Limitations

- Prebuilt installers currently ship for Windows x64 and macOS (Apple Silicon / Intel); Linux desktop requires building from source, and installers are not yet commercially code-signed.
- Agents execute on your machine—receiving Feishu dispatches or remote tasks requires the machine to stay online with Miaomo running.
- Active turns cannot be migrated to another machine mid-flight.
- Mobile web approvals do not send push notifications; remote dispatch requires a private bot or Remote MCP rather than device management.
- There is no hard token-count cutoff, though stall detection and read-only analysis call caps are built in.

---

## Documentation

Most detailed guides are currently written in Chinese.

| Category | Guides |
| --- | --- |
| **Getting Started** | [Online Visual Guide (中文)](https://timonx-xx.github.io/miaomo/) · [Setup Guide](docs/getting-started.md) · [Project Overview](docs/overview.md) · [Relay Mode](docs/relay.md) · [Group Chat](docs/rooms.md) |
| **Integrations & Plugins** | [Private Bots & Remote Use](docs/private-bots.md) · [Plugin API & CLI](docs/plugin-api.md) · [Shared Center Boundaries](docs/store-install.md) · [Feishu Integration](docs/feishu-docs.md) · [Knowledge Base](docs/knowledge-base.md) |
| **Deployment & Ops** | [Hub Deployment & Migration](docs/hub-deploy.md) · [Build & Release](docs/build-and-release.md) · [Usage & Quota](docs/usage-and-quota.md) · [Anonymous Telemetry](docs/telemetry.md) · [Multi-Device Sync](docs/github-sync.md) |
| **Project & Governance** | [Changelog Highlights](CHANGELOG.md) · [Full Changelog](docs/CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security Policy](SECURITY.md) · [Contributor Rules](AGENTS.md) |

---

## Contributing

Contributions, bug reports, and feature ideas are welcome:

- **Bug reports**: use the [Bug Report template](https://github.com/Timonx-xx/miaomo/issues/new?template=bug_report.yml) and attach the redacted diagnostics copied from **Settings → About → Feedback & Diagnostics**.
- **Feature requests**: use the [Feature Request template](https://github.com/Timonx-xx/miaomo/issues/new?template=feature_request.yml).
- **Pull requests**: read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) first, and enable repository hooks with `git config core.hooksPath .githooks`.

---

## Acknowledgments & License

- Task dispatch and multi-agent workflows were inspired by [Hermesh](https://github.com/hermeshai/hermesh). See [NOTICE](NOTICE).
- No open-source license has been selected yet; the workspace is currently marked `UNLICENSED`.
