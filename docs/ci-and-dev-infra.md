# 编译测试基建与本机资源纪律

本说明面向在 MacMini 与 `ai-sandbox` 玩具机上协同开发 DevPulse v2 的开发者与 AI Coding Agent，确保高并发多 worktree 协作时**不打爆磁盘、不堵死 CPU/内存、缓存可复用、发版自动化且私钥不落盘/不经手 Agent**。

---

## 1. MacMini 资源纪律（硬规则）

1. **派活前必查磁盘余量**
   - 开工或派发编译/打包任务前，先执行 `df -h /` 检查根分区可用空间。
   - **警戒线**：可用空间 `< 30 GiB` 时暂停重构建，先清理已归档/已合并会话 worktree 的 `target/` 与旧缓存；`< 15 GiB` 时禁止任何本地编译。
2. **MacMini 同时编译限流 2 路**
   - 同一时刻 MacMini 上最多允许 **2 路** Rust/Tauri 编译任务并行（`ps aux | grep -E 'cargo|rustc'` 可查），避免多 worktree 并发吃满内存与磁盘 I/O。
   - 常规改代码后的 `cargo clippy`、`cargo test`、前端 `pnpm test / build` **一律优先丢到 `ai-sandbox` 玩具机或 GitHub Actions**；MacMini 仅负责代码编辑、调度、UI 截图与必要的本地 macOS 打包。
3. **`sccache` 共享编译缓存（跨 worktree 复用）**
   - 配合关闭 Cargo 增量编译（`incremental = false`），既显著提高跨 worktree 命中率，也避免每个 worktree 生成臃肿的 `target/debug/incremental/`。
   - 缓存上限强制写死在配置文件中，防止缓存无限膨胀。
4. **会话完成即清 `target/`**
   - 单个功能/修复会话收尾提交并通过验证后，**立即清理当前 worktree 的 `target/`**（`rm -rf target`），不要将 GB 级可再生构建产物遗留在历史 worktree 中。

---

## 2. `sccache` 配置规范（MacMini + `ai-sandbox`）

### MacMini（20 GiB 上限）
- 安装：`brew install sccache`
- 配置文件：`~/Library/Application Support/Mozilla.sccache/config`（与 `~/.config/sccache/config` 保持一致）：
  ```toml
  [cache.disk]
  dir = "/Users/timonx/.cache/sccache"
  size = 21474836480
  ```
- Hermesh 会话的 `TMPDIR` 路径常超过 macOS Unix socket `SUN_LEN`（104 字节）导致 `sccache` 启服报 `path must be shorter than SUN_LEN`，因此通过 `~/.local/bin/sccache-wrapper` 兜底（当 `${#TMPDIR} > 64` 时自动回退 `TMPDIR=/tmp`）：
  ```sh
  #!/bin/sh
  if [ "${#TMPDIR}" -gt 64 ]; then
    export TMPDIR="/tmp"
  fi
  export SCCACHE_DIR="${SCCACHE_DIR:-$HOME/.cache/sccache}"
  export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-20G}"
  exec /opt/homebrew/bin/sccache "$@"
  ```
- Cargo 配置（`~/.cargo/config.toml`）：
  ```toml
  [build]
  rustc-wrapper = "/Users/timonx/.local/bin/sccache-wrapper"
  incremental = false

  [env]
  SCCACHE_DIR = "/Users/timonx/.cache/sccache"
  SCCACHE_CACHE_SIZE = "20G"
  ```

### `ai-sandbox` 玩具机（15 GiB 上限，纯用户级免 sudo）
- 环境：`rustup`（stable + `clippy` + `rustfmt`）、`~/bin/sccache`、用户级 GNU GCC 工具链（`~/tools/c-toolchain` 软链至 `~/bin/{cc,gcc,ar,ld}`）、`pnpm`。
- 配置文件：`~/.config/sccache/config`：
  ```toml
  [cache.disk]
  dir = "/home/timonx/.cache/sccache"
  size = 16106127360
  ```
- Cargo 配置（`~/.cargo/config.toml`）：
  ```toml
  [build]
  rustc-wrapper = "/home/timonx/bin/sccache"
  incremental = false

  [target.x86_64-unknown-linux-gnu]
  linker = "/home/timonx/bin/cc"

  [env]
  SCCACHE_DIR = "/home/timonx/.cache/sccache"
  SCCACHE_CACHE_SIZE = "15G"
  CC = "/home/timonx/bin/cc"
  AR = "/home/timonx/bin/ar"
  ```
- 随时查看命中率：`sccache --show-stats`（MacMini 上若在 Hermesh 会话内执行，用 `~/.local/bin/sccache-wrapper --show-stats`）。

---

## 3. 玩具机优先编译测试流水线（`scripts/sandbox-ci.sh`）

脚本会自动检查 `ai-sandbox` 磁盘余量、用 `rsync` 同步当前工作树（含未提交改动，自动排除 `.git/`、`target/`、`node_modules/`、`*.key`、`.env`），在远端复用 `sccache` 跑完检查后回传逐阶段耗时、失败尾部日志、`sccache` 命中率与磁盘余量。

常用命令：
```bash
# 1. 全量验证（全部 4 个核心 Rust crates + 桌面前端 pnpm test/build）
./scripts/sandbox-ci.sh

# 2. 快速冒烟（仅跑单个 crate + 前端，或加 --only-rust 跳过前端）
./scripts/sandbox-ci.sh -p devpulse-core
./scripts/sandbox-ci.sh -p devpulse-hub -p devpulse-runner --only-rust

# 3. 仅验证前端测试与构建
./scripts/sandbox-ci.sh --only-frontend

# 4. 跑完后立刻清理远端本次工作区 target/（sccache 缓存保留）
./scripts/sandbox-ci.sh --clean-target
```

> 说明：`apps/desktop/src-tauri` 依赖平台桌面 WebView/GTK 系统库，`ai-sandbox` 默认跑 `crates/*`（`devpulse-core`、`devpulse-feishu`、`devpulse-hub`、`devpulse-runner`）与 `apps/desktop` React/TS 前端测试构建；`devpulse-desktop` 的 Rust 测试与 Windows 打包统一由 GitHub Actions 承接，UI 截图与 macOS 本地验证留在 MacMini。

---

## 4. GitHub Actions 流水线

仓库已配置两条标准流水线：

| 流水线 | 文件 | 触发时机 | 职责 |
| :--- | :--- | :--- | :--- |
| 每提交持续集成 | `.github/workflows/ci.yml` | `push`（`v2-rust` / `main` / `feat/**` / `fix/**` / `chore/**` / `docs/**`）、PR、手动触发 | `ubuntu-latest` 并行跑：① 4 个核心 Rust crates 的 `clippy` + `test`；② `apps/desktop` 前端 `tsc` + `vitest` + `vite build`；③ `devpulse-desktop` Tauri Rust 单元测试 |
| Windows 发版流水线 | `.github/workflows/release.yml` | 推送 `v*` SemVer 标签（排除 `v1-*`）或手动 `workflow_dispatch` | `windows-latest` 原生 MSVC 构建签名版 NSIS 安装包（`.exe` + `.sig`），自动合并/生成 `latest.json`，创建或更新 GitHub Release |

### 签名私钥配置（仅由管理员配置 Secrets，绝不经手 Agent）
`release.yml` 通过 GitHub Repository Secrets 注入签名环境变量，代码与 Agent **绝不读取或接触真实私钥**：
1. 打开 GitHub 仓库 → **Settings → Secrets and variables → Actions → New repository secret**；
2. 配置以下两项：
   - `TAURI_SIGNING_PRIVATE_KEY`（**必填**）：本机 `~/.tauri/devpulse-updater.key` 的完整原文内容；
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（**可选**）：私钥口令，无口令私钥留空即可。
3. 若尚未配置该 Secret，触发 `release.yml` 会在构建前直接失败并给出中文提示，不会产出未签名安装包。详细发版与双平台合并说明见 [build-and-release.md](build-and-release.md)。
