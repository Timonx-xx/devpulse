<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="Miaomo" src="apps/desktop/src/brand/light.svg" width="76" height="76">
</picture>

# Miaomo


A local-first desktop workbench for dispatching coding agents, picking up tickets, splitting requirements, and handing work over.

[简体中文](README.md) · **English** · [Beginner's Visual Guide (中文)](https://timonx-xx.github.io/miaomo/) · [Latest Release](https://github.com/Timonx-xx/miaomo/releases/latest) · [Changelog](CHANGELOG.md)

[![CI](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml/badge.svg)](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Timonx-xx/miaomo?label=latest)](https://github.com/Timonx-xx/miaomo/releases/latest)

</div>

## Group chat

Invite bound bots, see participating official bot brand logos (Doubao, Grok, HermesAgent, MiniMax, Muse, OpenClaw, Zhipu, etc.) stacked next to the room name, choose a lead (unmentioned messages default to the lead bot, and typing `@` opens a quick-pick bot menu), start a roundtable, or archive and delete rooms via the sidebar right-click menu or header. Follow-up mentions default to two rounds per room. Personal rooms require explicit approval before opening a task draft. All rooms are private to their owner. Teammates and administrators cannot join or read them. Members can bind their own bots. Only accessible projects registered locally in the current team are preselected. Local rooms work offline. Cross-device rooms require Hub schema 15 and use end-to-end encrypted messages (older Hubs show a clear upgrade prompt with a one-click return to local rooms). See the [illustrated guide](docs/rooms.md).

## Private bots & standard plugins

- **Private bots (3-step binding, auto-carried wake setup during pairing, real liveness verification, default `0600` file credentials, permission isolation & proxy approval)**: click **Connect Bot** under **Settings → Bot** to complete a focused 3-step wizard: (1) configure strict **project whitelist**, local task toggle, **allowed local agent whitelist**, and **approval cap** (`auto` or `supervised`, always isolated worktrees); (2) one-click copy a ready-to-paste **Bot onboarding prompt** or raw **CLI command** (supports switching between macOS / Linux and Windows PowerShell; Windows desktop automatically installs `miaomo-bot` to `%LOCALAPPDATA%\miaomo-bot` and registers User `PATH`, with a one-click install button under **Settings → Bot** when missing)—bots can attach `--wake-url` (or set `MIAOMO_WAKE_URL`) during `miaomo-bot pair` to carry encrypted wake notification settings automatically, with live handshake detection and clean invite cancellation; (3) manually enter the **6-digit confirmation code** shown on the Bot side (never auto-filled in desktop UI; atomic Hub v2 confirm/grant before local commit, automatically activating any paired wake config once confirmed) followed by **real liveness verification** (`Awaiting First Handshake` / `Connected` / `Connection Error`). Each bound Bot card provides a streamlined **Wake Setup** dialog that exposes only the **Webhook URL** by default (auto-generating/reusing the 48-char HMAC secret and auto-detecting loopback/LAN/Tailscale URLs), while collapsing signing secret, optional `Authorization` header, role filter, private-network toggle, 30-minute single-use web links (`/wake/{ticket}` & `miaomo-bot wake --link`), and wake history into advanced sections. Authorized bots can start, answer, steer, inspect, and proxy-approve pending actions inside whitelisted projects via `miaomo-bot remote start|answer|steer|approvals|approve` (with no per-bot or global concurrency cap; `remote start --title` and remote MCP `start_task` accept an optional standalone `title` field and strip leading model/agent prefixes when auto-extracting titles): routine in-workspace actions are auto-approved by default without desktop interruptions, while dangerous actions (recursive delete, privilege escalation, `git push`/`reset --hard`, out-of-scope or secret-path writes, etc.) remain locked to desktop confirmation and reject bot approvals; in strict mode routine approvals can be handled by the bot and **Allow for Session** sticks for subsequent routine actions in the same session; premature wrap-ups with unfinished steps are automatically caught and flagged unclosed rather than reported done (HTTP `429` rate limits, `403` auth errors, forwarded business errors, and local CLI sign-in prompts are clearly distinguished; pending approvals block silent `turn/steer` false-success and require explicit `remote approve` or `remote answer` approval decisions, returning the updated `pending_approval` state). Credentials **default to `0600` files** (`~/.miaomo-bot/profiles/` and desktop `0600` key files), with automatic migration of existing keychain entries plus `miaomo-bot auth migrate`. Zero-Hub local direct remains default; Hub **Bidirectional E2EE Mailbox v2** (Schema v13) adds 1-pair multi-device per-machine scoped authorization, offline catalogs/outbox, 6-state idempotent `ack/nack`, and Wake 2.0. [Pairing, wake & CLI guide (Chinese)](docs/private-bots.md)
- **Remote use (v0.2.170, requires Hub schema v14)**: manage agents on your other computers, approve or decline requests from your phone after scanning a QR code, and dispatch work from claude.ai and similar clients over remote MCP. Bot onboarding installs the CLI per brand, Claude Code / Codex hooks bring in new messages automatically, and grants last 30 days by default. Phone approval has no push notifications. [Guide (Chinese)](docs/private-bots.md#8-远程使用)
- **Standard plugins (`.mpkg`)**: install Ed25519-signed out-of-process plugins from a local `.mpkg` file, an HTTPS URL, or mount a local folder with zero-pack hot reload under Settings → Plugins. Extend agent drivers, chat channels (e.g. DingTalk/Webhook), MCP tools, virtual knowledge overlays (`@plugin/<slug>/*.md`), and task hooks with OS-keychain secret isolation and a hard ≤ 1,200-token per-turn injection cap; prebuilt `miaomo-plugin` CLI binaries are published alongside every release (Linux / Windows / macOS). **Local plugins require no Hub; only publishing plugins to the Team Shared Center, syncing security auto-disable flags, or Hub-hosted team channel plugins requires Hub schema v12.** [Plugin SDK & CLI quickstart (Chinese)](docs/plugin-api.md)

## Downloads & Quick Links

| What you need | Link | Notes |
| --- | --- | --- |
| **Windows Desktop Installer** | [Download latest x64 setup from Releases](https://github.com/Timonx-xx/miaomo/releases/latest) | Grab `Miaomo_<ver>_x64-setup.exe` (no admin rights needed) |
| **macOS Desktop Installer** | [Download Apple Silicon / Intel dmg from Releases](https://github.com/Timonx-xx/miaomo/releases/latest) | Grab `Miaomo_<ver>_aarch64.dmg` (Apple Silicon) or `Miaomo_<ver>_x64.dmg` (Intel), macOS 13+; needs a [one-time approval](#install-on-macos) on first launch |
| **Beginner's Visual Guide** | [Read online guide (Chinese, with screenshots)](https://timonx-xx.github.io/miaomo/) | Step-by-step walkthrough for setup, agents, Feishu 3-path onboarding (personal / member / admin), capsules, requirement splitting & drift detection; also one-click accessible via **Settings → About** |
| **Bot & Plugin CLIs** | [Prebuilt binaries on Releases](https://github.com/Timonx-xx/miaomo/releases/latest) | Prebuilt `miaomo-bot-*` and `miaomo-plugin-*` for Linux musl, macOS Apple Silicon & Intel, and Windows x64 |
| **Team Hub (Optional)** | [Native Linux binaries on Releases](https://github.com/Timonx-xx/miaomo/releases/latest) · [Deploy guide](docs/hub-deploy.md) | Solo use needs no server; teams can run static binaries (`x86_64` / `aarch64`, tarball includes `devpulse-hub` and `miaomo-hub` symlink) or Docker / GHCR images |
| **Changelog** | [Release highlights](CHANGELOG.md) · [Full changelog](docs/CHANGELOG.md) | Check whether a release requires upgrading the Hub before desktop clients |

## Screenshots

> All screenshots below use anonymized sandbox demo data.

<table>
  <tr>
    <td colspan="2">
      <img src="docs/assets/widget-idle.png" alt="Idle cat" />
      <br /><sub><strong>Idle cat</strong>　Between tasks, the cat watches a blue ball of yarn. Hover to see it raise its head and tail. Click the action in the bubble to start a task.</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/desktop-widget.png" alt="Agent logos on yarn balls with Cloud and Tag views for progress, approval, failure and completion" />
      <br /><sub><strong>Desktop widget for macOS and Windows</strong>　Each yarn ball carries its agent’s logo. The cat bats the ball while the agent works and looks up when approval is needed. The ball rolls away on failure and returns to the paw on completion. Hover to pause and see progress in a Cloud or Tag. Click to open the task.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/new-task-home-light.png" alt="New task home (light): Miaomo centerpiece and bottom-anchored monolith composer" />
      <br /><sub><strong>New Task Home (Light)</strong>: playful kitten-and-yarn centerpiece (matching the desktop widget) with repository path and workspace mode, paired with a bottom-anchored single-layer composer.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/new-task-home-dark.png" alt="New task home (dark): Miaomo centerpiece and bottom-anchored monolith composer" />
      <br /><sub><strong>New Task Home (Dark)</strong>: neutral matte graphite with project/branch, workspace mode, agent/model, race mode, advanced options, and attachments in one card.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/overview-notifications.png" alt="Overview, notification center, and sidebar status lights" />
      <br /><sub><strong>Overview &amp; Notification Center</strong>: time-grouped notifications with agent avatars and <code>+/-</code> diff counts alongside Git delivery indicators.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/task-analysis.png" alt="Task detail view with read-only analysis" />
      <br /><sub><strong>Read-Only Analysis First</strong>: isolated worktree execution with clear root-cause findings, execution plan, and ticket origin.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/relay-plan.png" alt="Planning a relay on the new task page" />
      <br /><sub><strong>Relay plan</strong>: line up plan, execute and review legs in one sentence; fully automatic by default.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/relay-stop.png" alt="A relay stopped by an out-of-scope change" />
      <br /><sub><strong>Stops only when needed</strong>: out-of-scope files are listed; restore just those, or accept and continue.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/race-compare.png" alt="Comparing changes from two agents on the same task" />
      <br /><sub><strong>Race mode</strong>: give several agents the same task, compare changes file by file, and pick the one to merge.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/side-chat.png" alt="Side chat next to a running task" />
      <br /><sub><strong>Side chat</strong>: ask read-only questions without interrupting the task, then bring the answer back or turn it into a new task.</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/usage-card.png" alt="Miaomo usage share page" />
      <br /><sub><strong>Usage share page</strong>: click Share on the Usage view to export local token usage as a crisp 5× high-res long PNG (4400px wide by default). Project names are masked by default.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/capsules-pool.png" alt="Collaboration capsule detail with release-to-pool and restore" />
      <br /><sub><strong>Handoff Capsules &amp; Pool</strong>: claim, restore an isolated workspace, release back to the pool, cancel, or archive to the knowledge base.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/requirement-drift.png" alt="Requirement drift detection report" />
      <br /><sub><strong>Requirement Drift Detection</strong>: deterministic path/hash checks plus read-only AI diff auditing against each acceptance criterion.</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/capsules-collab.png" alt="Shared requirement list with subtask progress" />
      <br /><sub><strong>One message, several owners</strong>: mention several teammates in a Feishu group to create a requirement with subtasks; the list shows progress and closes the requirement when all are done.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/macos-task-light.png" alt="macOS light theme: task awaiting approval" />
      <br /><sub><strong>macOS, light</strong>: a task awaiting approval shows the command and reason inline; collapse the sidebar's Workspace group to give tasks more room.</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/macos-task-dark.png" alt="macOS dark theme: running task" />
      <br /><sub><strong>macOS, dark</strong>: a running task; when output stalls you can retry, cancel, or export diagnostics.</sub>
    </td>
  </tr>
</table>

## What it is

Miaomo runs the coding agent CLIs already installed and signed in on your machine (Codex, Claude Code, Gemini CLI, Grok, OpenCode and others) against your local repositories. It adds the parts around them: task isolation, diff review, a project knowledge base, requirement splitting & drift detection, Feishu (Lark) tickets, and handoffs between teammates.

It does not provide models or resell quota. Solo use needs no server. Teams can self-host a small Hub for accounts, tickets, handoffs, shared knowledge, and a Shared Center.

## Features

### Multi-agent dispatch

- 21 built-in agent definitions plus custom ACP or CLI agents. Codex, Claude Code and Grok use native drivers; the others connect through ACP. No default agent (no silent Codex fallback): before creating or dispatching a task, Miaomo reuses local CLI discovery and login probes to verify readiness—if no agent is selected or the selected agent is not enabled/installed/signed in, it clearly prompts you to switch to a ready agent or jump to **Settings → Agent** instead of failing mid-start.
- For WorkBuddy Code, select **CodeBuddy** (`codebuddy --acp`). Sign in locally and verify that your CLI supports this flag.
- Run tasks in an isolated Git worktree by default, directly in the project folder, or in a scratch session. Binding a local repository immediately preflights worktree readiness (Git/worktree support, lock files, path permissions, free disk space) to pick the default mode, with a second safeguard check at task creation; if worktrees are unavailable, Miaomo automatically falls back to in-place editing without failing the turn, clearly displays machine, branch, active mode, fallback reason, and branch-protection notice, and lets you re-check to restore worktree isolation once fixed.
- Pick a default model and reasoning effort when you enable an agent, or let it follow the agent's own settings.
- Send follow-ups, steer a running turn, approve commands, or stop: **the latest pending approval card stays pinned/docked right above the composer** (backed by live in-memory `pending_approvals` snapshots with race-safe reconciliation on focus, pane switch, and refresh, Claude tool command display, anti-clipping dock bounds, a right-side **Awaiting Approval** card, and inline approve actions in Overview's **Needs Attention** list; concurrent approvals page cleanly while resolved cards remain in the timeline) with **Allow Once / Allow for Session / Allow All in Session / Decline**. **Allow for Session** sticks for subsequent routine operations in the session (still blocking dangerous actions), and clicking **Allow All in Session** (including desktop-owner confirmation on private-Bot-initiated tasks) switches the session to `full_access`, approves all pending concurrent requests for that task, and immediately auto-approves subsequent non-read-only requests in the same turn across ACP / Codex / Claude. Every conversation footer includes a Hermesh-aligned **security policy picker** (**Read-Only / Ask Every Time / Workspace Auto / Allow All**) persisted per task; the task progress checklist syncs live across Codex, ACP (native `plan` and `update_steps` progress tool calls), and Claude Code with in-memory `live_plan` snapshot hydration and end-of-turn persistence; active turns cache and stream live model and reasoning effort snapshots across the live status card, footer, and right-side **Context & Run** card, paired with animated progress bars that pause during approvals or reduced motion. Switching agents keeps the workspace and starts a fresh agent session.
- At the end of each turn, the session footer shows a diff summary with a single primary action (View Changes / Commit / Merge); the changes card, merge confirmation, and drift gate display the **actual merge target branch** and let you switch target branches inline or inside the dialog (with merged-state detection covering merge, rebase, cherry-pick, and squash commits); suspected secret files are excluded by default, and pushing is a separate step with force push disabled. You can also scan local Git repositories for one-click import and export any session to redacted Markdown.
- **Install, proxy and history**: install supported agents in-app, auto-recheck after a terminal login, upgrade when idle, set a proxy per agent, and import existing Claude Code / Codex terminal sessions as tasks.

### Relay, split view, race mode and side chat

- **Split view**: show up to 4 sessions side by side. Press `⌘\` / `Ctrl+\`, `Alt`-click a task in the sidebar, or drag it to an edge of the main area. Closing a pane only hides the view; the task keeps running.
- **New task home**: pairs a playful kitten-and-yarn centerpiece (matching the desktop widget) with a bottom-anchored single-layer composer—pick project (including scratch session), live branch, workspace mode, agent, and model in the fused top collar, choose security policy (**Read-Only / Ask Every Time / Workspace Auto / Allow All**) and race/relay modes in the footer, and expand requirement linking & project knowledge inside **Advanced** with zero duplicate toggles.
- **Race mode** (「同题赛马」 on the new task page): give the same task to 2–4 agents or models. Every lane starts from the same commit in its own worktree. Three lanes sit side by side; four become a 2×2 grid. Compare changes file by file, pick one to merge, and clean up the rest; a merge can be undone and re-picked. Miaomo does not score or recommend. Each lane uses its own quota.
- **Verified delivery**: turn on 核验 for a new task (always labeled with a clear active state even in narrow panes) and "done" from the agent is not enough. Miaomo builds a checklist from your request (stripping staging/deferral qualifiers and verifying file-scope constraints against the Git diff), runs the tests itself, then asks a second agent for a read-only review. Anything missing or untested is listed as unverified so you can send it back, confirm you tested it, or accept the task while keeping unfinished items for later. Standard turns also run deterministic premature-wrapup checks to catch unfinished steps.
- **Relay** (「接力」): type `@Gemini规划→@Claude执行→@Grok检查 fix the login timeout` (plan → execute → review) and several agents work through the task in turn, in the same workspace. It is fully automatic by default, including up to two rework rounds when the review fails. It stops for you on out-of-scope changes, exhausted quota, a plan that does not match the code, or failing verification. Semi-automatic mode pauses after every leg so you can read and edit the handoff first. Miaomo runs the verification commands itself, and you can roll back to before any leg. The overview and the desktop widget show which leg is running. Typing `@` lists agents and models, with brand names and fuzzy matching. See [relay mode](docs/relay.md) (Chinese).
- **Side chat** (「边聊」): press `⌘⇧;` / `Ctrl+Shift+;` to ask about the code while a task runs. It is read-only and never interrupts the task. Bring an answer back to the main chat or turn it into a separate task.
- **Open folder and terminal**: from the task page, open the project folder or worktree in Finder / File Explorer, or start a terminal in the project root.

### Feishu binding, tickets and claiming

- **One entry point**: everything lives under **Settings → Feishu** (the Team page no longer mounts a duplicate Feishu tab; binding links jump straight to the matching team in Settings). Choose solo or team use first; in a personal space, the sidebar **Feishu Docs** item stays hidden until Feishu is bound (or a pending `@me` mention arrives; `⌘4`/`Ctrl+4` opens Feishu settings directly), and **Capsules** (`⌘5`/`Ctrl+5`) is shown in team spaces only. Team members can switch between the team bot and a personal bot at the top of the page. The guide shows one step at a time, turns green on its own when a step is really done, and can be postponed at any point.
- **Personal (2 steps)**: scan a QR code with Feishu on your phone, then tap the confirmation card in Feishu. The same bot handles chat tasks and reads your Feishu tables and docs.
- **Team**: an admin enables one shared bot in 3 steps (scan, open it to colleagues, add it to a group). Members never create their own bot and bind in 2 steps: send the prepared phrase to the bot, then confirm their identity. Feishu nicknames are filled in automatically, falling back to the existing display name.
- **Linking tables and docs**: add the bot to the document, then paste the link. Miaomo checks access immediately and offers a direct fix when something is missing.
- Mention the bot in a group chat to file a ticket into the Feishu Bitable and the team claim pool without starting any local agent automatically; mention both the bot and a teammate to assign directly.
- **Split one message across people**: mention the bot plus 2–8 teammates to create one requirement with one subtask per person. Everyone claims and delivers their own part, and the requirement completes once all remaining subtasks are done. The Bitable keeps a single row listing every owner. Write `cc @someone` for people who only need to know. On by default; turn it off per project from the **Team** page. Requires Hub v0.2.130 or later.
- Claim a ticket on its own or claim and launch read-only analysis immediately; release it back to the pool anytime with full read-back verification. When starting a task from Feishu or claiming a capsule/pool item to work on while the claimer has no ready local agent, both the Feishu card and desktop app prompt to bind/sign in an agent first (preserving the claim with a direct **Settings → Agent** entry and a **Claim only** / **Ready, start analysis** option) instead of starting and failing.
- Even teammates who have not bound a Miaomo account can supplement details via reply or cancel their own ticket.

### Requirement splitting & drift detection

- **Requirement splitting**: import local docs or Feishu documents, split them locally in read-only mode into structured items with acceptance criteria, review/merge drafts, then dispatch to Bitable and capsules only after explicit confirmation.
- **Drift detection**: bind tasks to requirements and acceptance criteria; before commit or merge, run deterministic checks (ID, path scope, baseline SHA-256 hash) and read-only AI diff audits, with an optional change-request flow or admin-enforced blocking. Personal tasks without a linked requirement use a standard merge confirmation and never auto-write drift files into your repo.

### Project knowledge base

- Reads Markdown from `docs/` and root/subproject `.ai/` directories so documentation stays versioned with code.
- Full-text search, in-app editing, tiered context injection, and read-only Q&A with source citations.
- Marks docs as needing review when covered code paths change.

### Handoff capsules & Team Hub

- Single Rust binary + SQLite (`devpulse-hub`), deployable via static binary, Docker Compose, or GHCR.
- Accounts, invite codes, roles, admin password reset & self password change, project permissions, claim pool, encrypted capsule attachments, shared knowledge, action-filtered audit logs, multi-device encrypted backups, and a guided server-migration wizard.
- Non-developer teammates (PM / QA / Ops) can file tickets, split requirements, and browse shared knowledge without cloning any repository.

### Global search, notifications & Shared Center

- Press **Ctrl+K** (**⌘K** on macOS) to search tasks, capsules, pending Feishu items, knowledge docs, and Shared Center listings.
- Notification center groups updates by time with agent icons and `+/-` line counts, while transient in-app toasts appear uniformly at the top-right below the toolbar across macOS and Windows. Both platforms share the streamlined layout (Workspace sidebar group, In-Progress/Finished task sections, flattened right inspector); Overview adds an execution-device column to the collapsible route graph and running task cards, **Settings → Hub** provides a dedicated entry for personal & team multi-Hub passwordless pairing, and the legacy GitHub multi-device sync UI entry is temporarily hidden while keeping the underlying sync engine intact for redesign.
- **Overview → Usage** charts tasks and tokens recorded on this machine. **Share** opens a usage card by vendor, model, reasoning effort, and project, from today to 365 days or a custom range, exporting crisp 5× high-res PNGs (4400px wide by default). It covers runs started from Miaomo only and does not estimate cost.
- Share rules, Skills, MCP templates, and Ed25519-signed `.mpkg` standard plugins across [25 product layouts](crates/devpulse-core/src/agent_layouts.json) with dual-side security scanning and admin risk auto-disable; MCP and plugin secrets stay strictly in the local OS credential store. See [store-install.md](docs/store-install.md) and [plugin-api.md](docs/plugin-api.md).

## Architecture

| Path | Contents |
| --- | --- |
| `crates/devpulse-core` | Domain model, SQLite storage, plugin manifest/signing, sync and redaction |
| `crates/devpulse-runner` | Agent drivers, out-of-process plugin supervisor, `miaomo-plugin` CLI, Git, knowledge base, drift detection and connectors |
| `crates/devpulse-feishu` | Feishu protocol, interactive cards and long connection |
| `crates/miaomo-bot` | Standalone CLI for private bound bots |
| `crates/devpulse-hub` | Self-hosted Team Hub server |
| `crates/miaomo-telemetry` | Minimal anonymous telemetry service (HTTPS rate-limited, no IP logs/storage, built-in admin dashboard) |
| `crates/miaomo-plugin-sdk` | Thin Rust SDK for out-of-process standard plugins |
| `packages/plugin-sdk` | Zero-dependency Node/TS plugin SDK (`@miaomo/plugin-sdk`) and webhook channel sample |
| `apps/desktop` | Tauri 2 shell and React/TS workbench UI |

## Data & Privacy

- **Model providers**: local agent CLIs send prompts and relevant code directly to their configured model providers, identical to using those CLIs in a terminal. Miaomo reuses existing CLI sign-in sessions and never reads or copies CLI credential files.
- **Local desktop sessions**: regular local tasks, multi-turn thinking traces, intermediate tool logs, Git repositories, and local file paths stay on the executing machine in SQLite (`miaomo.db`, automatically reusing legacy `devpulse.db` on upgrade) and are not uploaded to the Hub.
- **Remote use**: managing other computers and phone approval are end-to-end encrypted; the Hub only relays ciphertext. **Remote MCP is the exception**: the Hub holds the connector key, so a Hub admin could technically see task content passing through it, and results are returned to the connected client. It is off until you create a connector.
- **Anonymous basic telemetry (enabled by default, opt-out anytime)**:
  - *What is reported*: strictly 4 fields only—**device model** (e.g., `Mac15,12`, never hostname or serial number), **OS version & arch** (e.g., `macOS 15.3 (aarch64)` or `Windows 11 24H2 (x86_64)`), **Miaomo app version**, and a **locally generated random anonymous install ID** (UUIDv4, strictly separate from sync/Hub `device_id`). **Never collected**: code, prompts, chats, project names, local paths, usernames, agents/models, or any personal data. The HTTPS collector enforces rate limiting and **never stores IP details** (access logs disabled and no IP column in SQLite).
  - *Why it is collected*: to understand overall installs, active usage, and OS/device/version distribution so we can **prioritize future platform support and optimization work**.
  - *How to disable*: toggle off **Settings → About → Anonymous Usage Statistics** at any time (where you can also preview the exact 4 values from your machine), or set `MIAOMO_TELEMETRY_DISABLED=1`. See [docs/telemetry.md](docs/telemetry.md).
- **Team Feishu dispatch (what is uploaded, redacted, and stored)**:
  - *Uploaded*: when a turn is triggered via team Feishu dispatch, the desktop client sends the agent's **final reply for that turn** (analysis report, completion message, or error summary) and approval action descriptions to your self-hosted Hub so it can render/split Feishu cards and update linked capsules. Full reasoning traces, intermediate tool logs, source repos, and local absolute paths are not uploaded.
  - *Redacted*: both desktop outbound and Hub ingress run credential redaction (masking PEM private key blocks, URI/DSN credentials, GitHub/AWS/Alibaba Cloud/OpenAI/Anthropic/Slack/JWT/Bearer tokens, and hardcoded KV secret/password assignments). Short summaries written back to capsules and Bitable also strip fenced code blocks and unified diffs (≤300 chars). Ordinary technical text, filenames, or short code snippets remain intact.
  - *Stored*: redacted full replies are stored in your self-hosted Hub's `hub.db` (`feishu_dispatches.result_full`, plus `feishu_dispatch_actions.summary` while awaiting confirmation) with strict owner-only read access (`GET /api/feishu/dispatches/{id}/result` returns `403` to others); short summaries are stored in `result_summary` / `capsule_events`; rendered cards are delivered to the originating Feishu chat.

## Quick start

### Install on Windows

1. Install Git and at least one agent CLI, then sign in (e.g. `npm install -g @openai/codex && codex login`).
2. Download `Miaomo_…_x64-setup.exe` from [Releases](https://github.com/Timonx-xx/miaomo/releases/latest).
3. Because the installer is not yet code-signed, click **More info → Run anyway** if SmartScreen prompts.
4. Follow the full-screen first-run guide: pick any detected local agent on Step 1 (selecting an installed agent enables it automatically; macOS ignores the Claude Desktop app binary so only Claude Code CLI is detected), pick or scan local Git repos, then run a read-only sample task (skippable and reopenable from Settings). See the [online visual guide](https://timonx-xx.github.io/miaomo/) or [setup guide](docs/getting-started.md).

### Install on macOS

For both Apple Silicon (M-series) and Intel (`x86_64`) Macs on macOS 13 or later.

1. Install Git (`xcode-select --install`) and at least one agent CLI, then sign in.
2. Download the matching `.dmg` from [Releases](https://github.com/Timonx-xx/miaomo/releases/latest): `Miaomo_…_aarch64.dmg` for Apple Silicon or `Miaomo_…_x64.dmg` for Intel. Open it and drag Miaomo into Applications.
3. The app is not signed with an Apple Developer ID or notarized, so macOS blocks the first launch. Once you have confirmed the file came from the page above, approve it once:
   - **macOS 15 or later**: try to open the app, dismiss the alert, then go to **System Settings → Privacy & Security**, scroll down and click **Open Anyway**.
   - **macOS 13 / 14**: Control-click Miaomo in Applications, choose **Open**, then click **Open**.
   - **Or remove the quarantine attribute** in Terminal (any version): `xattr -dr com.apple.quarantine /Applications/Miaomo.app`
4. Later versions update in-app on both Apple Silicon and Intel Macs (matching `darwin-aarch64` / `darwin-x86_64` in `latest.json`, verified with an Ed25519 signature and unpacked without `com.apple.quarantine`, so no repeated Gatekeeper approval is required; because the bundle uses free ad-hoc signing, macOS may ask for Keychain access again—click **Always Allow**). If you ever need to upgrade manually, download the latest matching `.dmg` from Releases, drag Miaomo into Applications to replace it, and approve once; your local database and settings remain intact.

### Run from source

Requires Rust 1.95+, Node.js 22, pnpm 10 and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
git clone https://github.com/Timonx-xx/miaomo.git
cd miaomo/apps/desktop
pnpm install
pnpm tauri dev
```

Run tests from the repository root:

```bash
cargo test --workspace
pnpm --dir apps/desktop test
```

### Deploy a Team Hub (optional)

Miaomo offers no hosted Hub. Local use needs no server. For multiple devices, point a domain at your Linux server with Docker Compose v2 and open TCP ports 80 and 443. Replace the example domain below.

```bash
curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh && bash install-hub.sh hub.example.com
```

The installer sets up HTTPS and prints the setup token. Create the first administrator in **Settings → Hub** (passwordless pairing and personal/team multi-Hub isolation are supported on Hub schema 17), then pair additional computers using a 5-minute one-time pairing code with per-device revocation. Grant each device access to the same Hub v2 Bot so its wake webhook is shared across devices. See [deployment & pairing](docs/hub-deploy.md#pairing) and [wake settings](docs/private-bots.md#shared-wake).

Native static binaries are also published on [Releases](https://github.com/Timonx-xx/miaomo/releases/latest). `MIAOMO_HUB_SETUP_TOKEN` (legacy alias `DEVPULSE_HUB_SETUP_TOKEN`) is optional: **you may leave it unset for trusted intranet deployments**, and **setting a strong random token is recommended for public-facing deployments or before server migration**. See [Hub deployment](docs/hub-deploy.md).

## Documentation & Community

Most detailed docs are in Chinese.

- [Beginner's visual guide (online, Chinese)](https://timonx-xx.github.io/miaomo/)
- [Changelog highlights](CHANGELOG.md) · [Full changelog](docs/CHANGELOG.md)
- [Contributing](CONTRIBUTING.md) · [Security policy](SECURITY.md)
- [Project overview](docs/overview.md)
- [Plugin API & CLI quickstart](docs/plugin-api.md)
- [Private bots guide](docs/private-bots.md)
- [Knowledge base conventions](docs/knowledge-base.md)
- [Feishu integration](docs/feishu-docs.md)
- [Multi-device sync](docs/github-sync.md)
- [Usage and quota](docs/usage-and-quota.md)
- [Build and release](docs/build-and-release.md)
- [Contributor rules](AGENTS.md)

## Acknowledgments and license

Task dispatch and multi-agent workflows were inspired by [Hermesh](https://github.com/hermeshai/hermesh). See [NOTICE](NOTICE).

No open-source license has been chosen yet. The package is currently marked `UNLICENSED`.
