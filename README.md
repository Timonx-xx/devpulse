<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="DevPulse" src="apps/desktop/src/brand/light.svg" width="76" height="76">
</picture>

# DevPulse

**Desktop AI Task-Dispatch Workbench for Engineering Teams & Solo Developers**

**English** · [简体中文](README.zh-CN.md)

</div>

---

## What is DevPulse?

**DevPulse** (`v2-rust`) is an all-Rust desktop workbench built with **Tauri 2 + React + SQLite** for dispatching, reviewing, and handing off AI coding tasks across local repositories and engineering teams.

It is built for teams and solo developers who want structured multi-task AI execution **without** running a fleet of chat bots, proxying personal model subscriptions, or forcing everyone into a single IDE or Git client:

- **Solo-First, Zero Server Required**: Install and start dispatching immediately. DevPulse talks to your local official `codex` CLI (`codex app-server` over stdio JSON-RPC) and stores everything in local SQLite (WAL). It never reads, copies, or proxies your model credentials.
- **Optional Self-Hosted Team Hub**: Deploy a single lightweight Rust binary (`devpulse-hub`) when your team needs accounts, invite codes, member presence, `#H-xx` handoff capsules, and shared task activity.
- **Sync State, Keep Execution Resident, Never Move Assets**: AI sessions always execute on the machine where the repository lives. Neither Team Hub nor personal multi-device sync ever uploads source code, prompts, conversation transcripts, diffs, or local filesystem paths.
- **Zero Disruption to Existing Git Workflows**: Keep using your preferred terminal, IDE, or Git GUI. DevPulse invokes system `git` directly and enforces no mandatory branch naming or employee telemetry.

> **Note on v1**: The legacy v1 codebase (Go backend + enterprise PDS integration) is archived at tag `v1-pds-final` / branch `archive/v1-pds` (see [`SEALED-V1.md`](SEALED-V1.md)). `v2-rust` is a clean-room Rust rewrite.

---

## Key Features

### 1. Solo AI Dispatch & Review Loop
- **Flexible Workspaces**: Dispatch tasks into an **isolated Git worktree** (`devpulse/<short-id>` branch, leaving your main checkout untouched), run **in-place** on the current directory, or open an **ephemeral scratch session** (promotable to a persistent task later with Git baseline preserved).
- **Multi-Turn Control**: Start tasks, send follow-up turns, **steer a running turn mid-flight** (`turn/steer`), stop execution, continue in a fresh context window, or resume after app restarts.
- **Structured Step Stream**: Inspect Markdown responses, reasoning summaries, collapsible command and file-edit groups, todo plans, file/image attachments (pick, drag-and-drop, or paste up to 10 files), and dynamic model + reasoning-effort selection pulled directly from `codex`.
- **Permission Profiles & Approvals**: Switch between `Supervised`, `Auto` (default workspace-write with on-request prompts), and `Full Access`. Approve commands or file changes once, for the current session, or deny them inline.
- **Task Buckets & Overview**: Organize tasks across `Pinned`, `Attention`, `Active`, `Done`, and `Archived` with agent badges, hover summary cards (branch, diff stats, latest commits), unfocused system notifications, a live execution topology map, 1-year token/task usage analytics, and read-only official Codex quota windows.

### 2. Self-Hosted Team Hub (`devpulse-hub`)
- **Single Binary + SQLite WAL**: Zero external database or Redis setup.
- **Invite-Only Onboarding**: The first user initializes the Hub from the desktop app and becomes `admin` (locking open registration); teammates join via time- and usage-bounded invite codes.
- **In-App Administration**: Manage member roles (`admin` / `member`), disable or re-enable accounts, revoke device tokens (`dph_*` SHA-256 hashed, 30-day TTL, Argon2id password hashing, login rate limiting), and view team-wide task metadata.

### 3. Structured Handoff Capsules (`#L-xx` / `#H-xx`)
- **Dual-Mode Context Relay**: Capture `#L-xx` local snapshots in solo mode or send `#H-xx` peer-to-peer handoff capsules through Team Hub (`open → accepted → done` / `declined`, with threaded replies and recipient-only visibility).
- **Automatic Scene Packing**: Collects normalized project remote, branch, `HEAD` commit, recent commits, changed file manifest, and bounded diff summary while **automatically skipping sensitive files** (`.env`, private keys, credential files).
- **One-Click Worktree Restore**: Recipients match the local project across SSH/HTTPS remotes and spin up an isolated Git worktree from the capsule's base ref to continue dispatching AI tasks immediately, or copy the capsule as structured Markdown.

### 4. Feishu Docs Integration (Personal Direct & Team Hub Reserved)
- **Encrypted Local Vault**: Connect a self-built Feishu open-platform app with **read-only** scopes (`docx`, `bitable`, `sheets`, `drive`, `wiki`, `contact:user.base`). `app_secret` and OAuth tokens are encrypted via Encrypt-then-MAC in `.feishu-vault.enc` (`0600`), never stored in SQLite, logs, or sync repos.
- **Sub-Table & `@Mention` Awareness**: Complete local loopback OAuth (`127.0.0.1:17879`), bind Bitable bases (auto-enumerating all sub-tables for Buglists and PRDs), Cloud Docs, Sheets, or Wiki pages, and poll locally to detect comments, `@me` mentions (resolving `ou_*` IDs to real names), and record updates.
- **One-Click Task Conversion & KB Sync**: Turn any bug, requirement, or `@mention` card into a DevPulse task prefilled with sub-table, status, assignee, and source link context, and optionally mirror document content into `docs/feishu/*.md`. `devpulse-hub` also reserves `/api/feishu/*` endpoints for team OAuth binding and signed event callbacks. See [`docs/feishu-docs.md`](docs/feishu-docs.md).

### 5. Repo-Native Project Knowledge Base
- **Git as Single Source of Truth**: Reads Markdown directly from your repository (`docs/`, `.ai/`, and nested sub-project doc directories) — versioned and reviewed alongside code, with no external vector database.
- **Templates & Freshness Tracking**: Built-in full-text search, tag filters, in-app editor, four templates (`Decision`, `Architecture`, `Pitfall`, `Contract`), and `covers` path tracking that marks docs as **stale** whenever covered code changes without a matching doc update.
- **Context Injection on Dispatch**: Automatically attaches up to 4 relevant entries when starting or following up on a task (prioritizing engineering rules and SOPs over changelogs and archives). See [`docs/knowledge-base.md`](docs/knowledge-base.md).

### 6. Visual Git & Pre-Merge Guards
- **Clean Commit & Branch Graph**: Date-grouped commit graph (hiding `devpulse/*` session branches by default), prefix-grouped branches, ahead/behind counts, and fetch/pull/push operations with live step timing, update details, and one-click retry.
- **Safe Undo Points**: Creates `refs/devpulse/undo/*` and `refs/devpulse/restore/*` refs before merges, pulls, and branch deletions so operations can be rolled back cleanly.
- **Pre-Merge Hooks**: Checks Conventional Commits formatting, blocks suspected hardcoded secrets, warns on stale `covers` docs, and runs custom `.devpulse/hooks/pre-merge*` scripts before merging task branches back into your main checkout.

---

## Screenshots

> UI screenshots (Light & Dark themes) are reserved in `docs/screenshots/`. Replace the commented `<img>` tags below once final release captures are added.

| Task Dispatch & Step Stream | Overview, Topology & Quota |
| --- | --- |
| _Placeholder: `docs/screenshots/01-task-dispatch.png`_<br>Multi-turn `codex` step stream, live steering, inline command/file approvals, and side-by-side baseline Diff review.<!-- <img src="docs/screenshots/01-task-dispatch.png" alt="Task Dispatch & Step Stream"> --> | _Placeholder: `docs/screenshots/02-overview-topology.png`_<br>Execution link map (`Me → Local Codex → Project`), pending approvals, 1-year token heatmap, and Codex quota window.<!-- <img src="docs/screenshots/02-overview-topology.png" alt="Overview, Topology & Quota"> --> |

| `#H-xx` / `#L-xx` Handoff Capsules | Feishu Docs & One-Click Dispatch |
| --- | --- |
| _Placeholder: `docs/screenshots/03-handoff-capsules.png`_<br>Structured branch/commit/diff scene cards with sensitive-file filtering and one-click isolated worktree restore.<!-- <img src="docs/screenshots/03-handoff-capsules.png" alt="Handoff Capsules"> --> | _Placeholder: `docs/screenshots/04-feishu-docs.png`_<br>Bitable multi-table grouping, `@me` filter, KB mirroring (`docs/feishu/`), and one-click bug/PRD to task conversion.<!-- <img src="docs/screenshots/04-feishu-docs.png" alt="Feishu Docs Integration"> --> |

| Project Knowledge Base | Visual Git & Branch Operations |
| --- | --- |
| _Placeholder: `docs/screenshots/05-knowledge-base.png`_<br>Repo-native `docs/` search, Decision/Architecture/Pitfall/Contract templates, and `covers` code-freshness badges.<!-- <img src="docs/screenshots/05-knowledge-base.png" alt="Project Knowledge Base"> --> | _Placeholder: `docs/screenshots/06-git-branches.png`_<br>Commit history graph, grouped branches, guarded worktree merge, undo refs, and fetch/pull/push progress bar.<!-- <img src="docs/screenshots/06-git-branches.png" alt="Visual Git & Branches"> --> |

---

## Installation

### Prerequisites

Every machine running the DevPulse desktop workbench needs:

1. **Git** installed and available in `PATH`.
2. **OpenAI Codex CLI** installed and authenticated:
   ```bash
   npm install -g @openai/codex
   codex login
   ```
   *(DevPulse automatically locates `codex` from your login shell / Windows registry `PATH` and npm vendor binaries, or via `DEVPULSE_CODEX_BIN`.)*

### Option A: Prebuilt Installers (macOS & Windows)

First-time setup (SmartScreen, picking ChatGPT / Gemini / Grok / OpenCode, invite codes, and Feishu binding) is in the Chinese guide: [docs/getting-started.md](docs/getting-started.md).

Download the latest installer from [**GitHub Releases**](https://github.com/Timonx-xx/devpulse/releases):

- **macOS**: `DevPulse_<version>_aarch64.dmg` (Apple Silicon) or `DevPulse_<version>_x64.dmg` (Intel).
- **Windows**: `DevPulse_<version>_x64-setup.exe` (per-user NSIS installer, no administrator privileges required; automatically bootstraps WebView2 if missing).
  - *Note*: Current Windows builds are unsigned. On first launch, if Windows SmartScreen appears, click **More info → Run anyway**.

Once installed, DevPulse can check for updates and verify download SHA-256 checksums directly under **Settings → About**.

### Option B: Build from Source

Requirements:
- **Rust 1.95+** (Edition 2024)
- **Node.js 20+** and **pnpm**
- Platform [Tauri v2 prerequisites](https://v2.tauri.app/start/prerequisites/) (Xcode Command Line Tools on macOS; MSVC Build Tools + WebView2 on Windows)

```bash
git clone -b v2-rust https://github.com/Timonx-xx/devpulse.git
cd devpulse

# Run workspace unit & integration tests
cargo test --workspace

# Launch desktop workbench in development mode
cd apps/desktop
pnpm install
pnpm tauri dev
```

To package native desktop bundles (macOS `.app`/`.dmg`, or cross-compile the Windows `.exe` NSIS installer from macOS via `cargo-xwin`), see [`docs/build-and-release.md`](docs/build-and-release.md).

---

## Deploying Team Hub with Docker

`devpulse-hub` is completely optional. Deploy it on a LAN host or cloud VM when your team wants shared accounts, invite codes, `#H-xx` handoff capsules, and team task status feeds.

> **Privacy guarantee**: Hub stores only accounts, invite codes, capsules, and task status metadata in `/data/hub.db` (SQLite WAL). It never receives source code, prompts, transcripts, or model API keys.

### 1. Start with Docker Compose (Recommended)

From the repository root (`v2-rust` branch):

```bash
docker compose up -d --build
```

Verify the container is healthy:

```bash
docker compose ps
curl -s http://127.0.0.1:7878/api/health
# Expected on fresh boot:
# {"initialized":false,"ok":true,"service":"devpulse-hub","version":"0.1.0"}
```

Default container behavior:
- Listens on `0.0.0.0:7878` inside the container, mapped to host port `7878` (override with `DEVPULSE_HUB_PORT=17878 docker compose up -d`).
- Runs as non-root user `devpulse` (`UID/GID 10001`) and persists SQLite WAL files in the named volume `devpulse-hub-data:/data`.
  - If mounting a host directory instead (`./hub-data:/data`), grant write ownership to UID `10001` first:
    ```bash
    mkdir -p ./hub-data && sudo chown -R 10001:10001 ./hub-data
    ```
- Optional Team Feishu integration (App ID, App Secret, Verification Token, Encrypt Key) is configured directly inside DevPulse by Hub admins (**Team → Feishu Config** or **Settings → Feishu Docs**), stored encrypted (Encrypt-then-MAC) in `/data/hub.db` with the master key in `/data/.hub-secret.key` (`0600`) — no environment variables required.

### 2. Standalone `docker build` & `docker run`

```bash
docker build -t devpulse-hub:local .

docker run -d \
  --name devpulse-hub \
  --restart unless-stopped \
  -p 7878:7878 \
  -v devpulse-hub-data:/data \
  devpulse-hub:local
```

*(Alternatively, run natively without Docker: `cargo run --release -p devpulse-hub -- --listen 0.0.0.0:7878 --data ./hub-data`.)*

### 3. Reverse Proxy & First-Time Admin Setup

- **HTTPS**: On a trusted LAN, clients can connect to `http://<server-ip>:7878`. Across public networks, bind Hub to `127.0.0.1:7878:7878` and terminate TLS with Caddy or Nginx.
- **Initialize First Admin**:
  1. Open the DevPulse desktop app → **Team** → **Initialize Hub**.
  2. Enter your Hub URL (e.g. `https://hub.example.com`), username, display name, and password (6+ characters), then click **Connect**.
  3. The first account becomes **Admin** and `/api/setup` locks automatically.
  4. Generate invite codes under **Team → Invite Codes** (or **Roster**) for teammates to join via **Team → Join with Invite Code**.

---

## Personal Multi-Device Sync (Serverless via Private GitHub Repo)

If you work across multiple computers (for example, an office Windows workstation and a home Mac), DevPulse can use a dedicated **private GitHub repository** as an asynchronous state mailbox — no server required, and devices do not need to be online simultaneously.

### What Gets Synced vs. What Stays Local

Sync uses a strict **structural whitelist** (not best-effort text scrubbing):

| Synced Across Your Devices | Never Leaves the Local Machine |
| --- | --- |
| Project name & one-way repository UUIDv5 (`repo_key`) | Repository URLs & local filesystem paths |
| Task status, pin, archive state & activity timestamps | Task titles |
| Session state, executing device name & `devpulse/*` auto-branch | Custom branch names, engine thread IDs & baseline commits |
| Turn sequence number, status, failure category & timestamps | Prompts, AI replies, step streams, attachments, Diffs & source code |
| Your configured device display name | Anything from ephemeral scratch sessions |

### Setup in 3 Steps

1. **Create an empty Private repository on GitHub** (e.g. `devpulse-sync`, Visibility set to **Private**). Do not reuse a code repository.
   - *Safety check*: DevPulse probes the repo anonymously before every push and **refuses to sync** if it detects a public repository.
2. **Ensure system `git` can access it non-interactively** on each device (DevPulse calls system `git` and stores zero Git credentials):
   - **SSH**: Add your SSH key to GitHub and load passphrases into `ssh-agent` (`git@github.com:<you>/devpulse-sync.git`), or
   - **HTTPS**: Authenticate via `gh auth login && gh auth setup-git` or Git Credential Manager (`https://github.com/<you>/devpulse-sync.git`). Never embed tokens in the URL.
   - Test in terminal: `git ls-remote git@github.com:<you>/devpulse-sync.git`
3. **Enable in DevPulse** on each device:
   - Go to **Settings → Multi-Device Sync**, enter the private repo URL and a device name (e.g. `Office PC`, `Home Mac`), and click **Enable Sync**.
   - DevPulse syncs every 2 minutes while running (or immediately via **Sync Now**). Each device writes exclusively to `devices/<device-id>/` append-only logs, avoiding Git merge conflicts while converging deterministically.

For conflict resolution rules and device recovery steps, see [`docs/github-sync.md`](docs/github-sync.md).

---

## Architecture & Repository Layout

```text
.
├── crates/
│   ├── devpulse-core/     # Domain models (Space/Project/Task/Session/Turn), UUIDv7, SQLite WAL & change_log
│   ├── devpulse-runner/   # Codex app-server JSON-RPC engine, Git worktrees/hooks, KB indexer, Feishu & GitHub sync
│   └── devpulse-hub/      # Self-hosted Team Hub server (Axum + SQLite WAL, Argon2, #H-xx capsules, events)
├── apps/
│   └── desktop/           # Tauri 2 Rust shell (src-tauri) + React 19 / TypeScript UI (src)
└── docs/                  # Living project documentation & setup guides
```

### Documentation

- [`docs/getting-started.md`](docs/getting-started.md) — First-run guide (Chinese): install, SmartScreen, agent choice, team invite code, Feishu QR and availability scope
- [`docs/overview.md`](docs/overview.md) — 1-minute architectural overview & current status
- [`docs/build-and-release.md`](docs/build-and-release.md) — macOS packaging, Windows cross-compilation (`cargo-xwin`), and Hub build commands
- [`docs/knowledge-base.md`](docs/knowledge-base.md) — Repo-native `docs/` frontmatter contract, `covers` freshness rules, and dispatch attachment
- [`docs/feishu-docs.md`](docs/feishu-docs.md) — Feishu self-built app scopes, local OAuth setup, Bitable sub-tables, and Hub reserved endpoints
- [`docs/github-sync.md`](docs/github-sync.md) — Private GitHub repo multi-device sync guide & troubleshooting
- [`docs/usage-and-quota.md`](docs/usage-and-quota.md) — Model selection, attachments, token accounting, and credential-boundary guarantees

---

## Acknowledgments

Thanks to the [Hermesh](https://github.com/hermeshai/hermesh) contributors for the design inspiration behind task dispatch and multi-agent workflows. DevPulse implements these interactions independently and does not copy Hermesh artwork, logos or branding. Hermesh is licensed under [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0). This attribution applies to Hermesh only. See [NOTICE](NOTICE).

## License

Open-source license to be finalized prior to public release (currently marked `UNLICENSED` in [`Cargo.toml`](Cargo.toml); add a root `LICENSE` file such as MIT or Apache-2.0 and update `workspace.package.license` when publishing).
