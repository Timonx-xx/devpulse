# 编译测试基建与本机资源纪律

本说明面向在 MacMini 与 `ai-sandbox` 玩具机上协同开发 DevPulse v2 的开发者与 AI Coding Agent，确保高并发多 worktree 协作时**不打爆磁盘、不堵死 CPU/内存、缓存可复用、发版自动化且私钥不落盘/不经手 Agent**。

---

## 1. MacMini 资源纪律（硬规则）

1. **派活前必查磁盘余量**
   - 开工或派发编译/打包任务前，先执行 `df -h /` 检查根分区可用空间。
   - **警戒线**：可用空间 `< 30 GiB` 时暂停重构建，先清理已归档/已合并会话 worktree 的 `target/` 与旧缓存；`< 15 GiB` 时禁止任何本地编译。
2. **MacMini 并发与优先级纪律**
   - **同时编译限流 2 路**：同一时刻 MacMini 上最多允许 **2 路** Rust/Tauri 编译任务并行（`ps aux | grep -E 'cargo|rustc'` 可查），避免多 worktree 并发吃满内存与磁盘 I/O。
   - **单路 Cargo 并行限 4**：MacMini 全局 `~/.cargo/config.toml` 配置 `[build] jobs = 4`（等效 `CARGO_BUILD_JOBS=4`），防止单路编译吃光全部 12 逻辑核。
   - **Git 打包线程限 4**：MacMini 全局 `~/.gitconfig` 配置 `[pack] threads = 4`，避免 `git gc` / `repack` 在多 worktree 共享大 `.git` 时抢满 CPU。
   - **本地低优先级包装**：本地确需执行 `cargo` 时，统一通过 `./scripts/cargo-lowprio.sh`（或软链 `~/.local/bin/cargo-lowprio`）以 `taskpolicy -c utility` + `nice -n 10` 运行；后台批量重构建可加 `DEVPULSE_CARGO_BG=1` 切换为 `taskpolicy -b`（纯后台/能效核 QoS）。
   - 常规改代码后的 `cargo clippy`、`cargo test`、前端 `pnpm test / build` **一律优先丢到 `ai-sandbox` 玩具机或 GitHub Actions**；MacMini 仅负责代码编辑、调度、UI 截图与必要的本地 macOS 打包。
3. **`dev` / `test` 调试信息轻量化**
   - 仓库根 `Cargo.toml` 已配置 `[profile.dev] debug = "line-tables-only"`（`[profile.test]` 自动继承），保留完整 panic/backtrace 文件行号与 `debug_assertions = true`（测试断言不受影响），同时显著缩小 DWARF 体积、降低链接内存峰值与磁盘写入；`[profile.release]` 独立不受影响。
4. **`sccache` 共享编译缓存（跨 worktree 复用）**
   - 配合关闭 Cargo 增量编译（`incremental = false`），既显著提高跨 worktree 命中率，也避免每个 worktree 生成臃肿的 `target/debug/incremental/`。
   - 缓存上限强制写死在配置文件中，防止缓存无限膨胀。
5. **会话完成即清 `target/`**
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
- Cargo 配置（`~/.cargo/config.toml`，修改前原文件已备份至 `~/.cargo/config.toml.bak-20261225`）：
  ```toml
  [build]
  jobs = 4
  rustc-wrapper = "/Users/timonx/.local/bin/sccache-wrapper"
  incremental = false

  [env]
  SCCACHE_DIR = "/Users/timonx/.cache/sccache"
  SCCACHE_CACHE_SIZE = "20G"
  ```
- Git 全局打包线程配置（`~/.gitconfig`，原文件已备份至 `~/.gitconfig.bak-20261225`）：
  ```ini
  [pack]
      threads = 4
  ```
- 本地低优先级 Cargo 包装脚本：`./scripts/cargo-lowprio.sh`（本机亦可调用 `~/.local/bin/cargo-lowprio`）：
  ```bash
  # 默认温和降优（macOS: taskpolicy -c utility + nice -n 10；Linux: nice -n 10 + ionice -c 2 -n 7）
  ./scripts/cargo-lowprio.sh check -p devpulse-core

  # macOS 严格后台/能效核模式（不抢占交互 P 核）
  DEVPULSE_CARGO_BG=1 ./scripts/cargo-lowprio.sh test -p devpulse-core

  # 低内存保护模式（强制 jobs=1、codegen-units=1 并附带链接器省内存参数）
  DEVPULSE_CARGO_LOW_MEM=1 ./scripts/cargo-lowprio.sh test -p devpulse-runner
  ```
  > 联动保护：`cargo-lowprio.sh` 会自动读取 MacMini 性能看门狗的状态目录（`~/.local/state/devpulse-watchdog/`）。当持续超载或磁盘低于危急线触发 `compile-pause.flag` 时，会立即以退出码 `75` 暂停新编译并引导改走 `./scripts/sandbox-ci.sh`；若触发并行降级 `compile-jobs.override`，会自动收紧 `CARGO_BUILD_JOBS`。详见 [macmini-watchdog.md](macmini-watchdog.md)。

### MacMini 性能与可用性看门狗（`launchd` 自动巡检与防失联）
- 安装与运行详见 [macmini-watchdog.md](macmini-watchdog.md)（含与 Mole `mo clean` / `mo optimize` 分工、`pmset` 管理员命令清单与出差前检查清单）：
  ```bash
  ./scripts/install-macmini-watchdog.sh install
  devpulse-macmini-watchdog --status
  devpulse-macmini-watchdog --audit-pmset
  ```

### `ai-sandbox` 玩具机（2 核 / 8 GiB RAM · 15 GiB sccache 上限，纯用户级免 sudo）
- 环境：`rustup`（stable + `clippy` + `rustfmt`）、`~/bin/sccache`、用户级 GNU GCC 工具链（`~/tools/c-toolchain` 软链至 `~/bin/{cc,gcc,ar,ld}`）、`pnpm`。
- 配置文件：`~/.config/sccache/config`：
  ```toml
  [cache.disk]
  dir = "/home/timonx/.cache/sccache"
  size = 16106127360
  ```
- Cargo 配置（`~/.cargo/config.toml`，原文件已备份至 `~/.cargo/config.toml.bak-20261225`）：
  ```toml
  [build]
  jobs = 2
  rustc-wrapper = "/home/timonx/bin/sccache"
  incremental = false

  [profile.dev]
  debug = "line-tables-only"

  [target.x86_64-unknown-linux-gnu]
  linker = "/home/timonx/bin/cc"

  [env]
  SCCACHE_DIR = "/home/timonx/.cache/sccache"
  SCCACHE_CACHE_SIZE = "15G"
  CC = "/home/timonx/bin/cc"
  AR = "/home/timonx/bin/ar"
  ```
- Git 全局打包线程：`~/.gitconfig` 设 `[pack] threads = 2`（匹配 2 核）。
- 玩具机本地低优先级包装：`~/bin/cargo-lowprio`（与仓库 `scripts/cargo-lowprio.sh` 同源，默认 `nice -n 10` + `ionice -c 2 -n 7`，支持 `DEVPULSE_CARGO_LOW_MEM=1`）。
- 随时查看命中率：`sccache --show-stats`（MacMini 上若在 Hermesh 会话内执行，用 `~/.local/bin/sccache-wrapper --show-stats`）。
- 仓库 `.git` 大对象只读审计与空间治理参考：[git-blob-audit-2026-12-25.md](git-blob-audit-2026-12-25.md)。

---

## 3. 玩具机优先编译测试流水线（`scripts/sandbox-ci.sh`）

脚本面向 `ai-sandbox`（2 核 / 8 GiB）内置四重防爆机保护：
1. **串行排队锁（`flock`）**：远端使用 `~/.cache/devpulse-sandbox-ci.lock` 保证同一时刻仅跑 **1 个构建**，多 Agent/多 worktree 同时触发时自动排队并打印当前锁持有者（支持 `--lock-timeout <sec>` 与 `--no-wait`）。
2. **后台低优先级**：所有 `cargo clippy` / `cargo test` / `pnpm` 阶段统一经 `nice -n 10`（可由 `--nice` 调整）与 `ionice -c 2 -n 7` 运行。
3. **内存不足自适应降载**：编译前检测 `/proc/meminfo` 的 `MemAvailable`（默认阈值 `3072 MiB`，支持 `--low-mem-mb` 调整或 `--low-mem` 强制开启）。低于阈值时自动将 `jobs` 压到 `1`、导出 `CARGO_PROFILE_DEV_CODEGEN_UNITS=1` / `CARGO_PROFILE_TEST_CODEGEN_UNITS=1`，并按远端链接器类型追加低内存/单线程参数（`lld`/`mold` 加 `-Wl,--threads=1`；GNU `ld.bfd` 加 `-Wl,--no-keep-memory -Wl,--reduce-memory-overheads`；`gold` 加 `-Wl,--no-threads -Wl,--no-keep-memory`）。
4. **轻量调试信息 + 共享 `sccache`**：配合仓库与玩具机 `debug = "line-tables-only"` 及 `sccache`，自动排除 `.git/`、`target/`、`node_modules/`、`*.key`、`.env`，并回传排锁耗时、低内存状态、逐阶段耗时、命中率与磁盘/内存余量。

常用命令：
```bash
# 1. 全量验证（全部 4 个核心 Rust crates + 桌面前端 pnpm test/build）
./scripts/sandbox-ci.sh

# 2. 快速冒烟（仅跑单个 crate + 前端，或加 --only-rust 跳过前端）
./scripts/sandbox-ci.sh -p devpulse-core
./scripts/sandbox-ci.sh -p devpulse-hub -p devpulse-runner --only-rust

# 3. 仅验证前端测试与构建
./scripts/sandbox-ci.sh --only-frontend

# 4. 强制低内存模式（jobs=1 + codegen-units=1 + 链接器省内存），或正忙时立即返回
./scripts/sandbox-ci.sh -p devpulse-runner --only-rust --low-mem
./scripts/sandbox-ci.sh -p devpulse-core --no-wait

# 5. 跑完后立刻清理远端本次工作区 target/（sccache 缓存保留）
./scripts/sandbox-ci.sh --clean-target
```

> 说明：`apps/desktop/src-tauri` 依赖平台桌面 WebView/GTK 系统库，`ai-sandbox` 默认跑 `crates/*`（`devpulse-core`、`devpulse-feishu`、`devpulse-hub`、`devpulse-runner`）与 `apps/desktop` React/TS 前端测试构建；`devpulse-desktop` 的 Rust 测试与 Windows 打包统一由 GitHub Actions 承接，UI 截图与 macOS 本地验证留在 MacMini。

---

## 4. GitHub Actions 流水线

仓库已配置两条标准流水线：

| 流水线 | 文件 | 触发时机 | 职责 |
| :--- | :--- | :--- | :--- |
| 每提交持续集成 | `.github/workflows/ci.yml` | `push`（`main` / `feat/**` / `fix/**` / `chore/**` / `docs/**`）、PR、手动触发 | `ubuntu-latest` 并行跑：① 4 个核心 Rust crates 的 `clippy` + `test`；② `apps/desktop` 前端 `tsc` + `vitest` + `vite build`；③ `devpulse-desktop` Tauri Rust 单元测试 |
| 桌面与 Hub 发版流水线 | `.github/workflows/release.yml` | 推送 `v*` SemVer 标签（排除 `v1-*`）或手动 `workflow_dispatch` | 并行执行：① `windows-latest` 构建签名版 NSIS 安装包（`.exe` + `.sig` + `latest.json`）；② `ubuntu-24.04` / `ubuntu-24.04-arm` 构建 `devpulse-hub` `x86_64`/`aarch64` musl 纯静态二进制并实跑 `/api/health` 冒烟；最终原子汇总 `devpulse-hub-manifest.json`、`devpulse-hub-SHA256SUMS.txt` 并发布 GitHub Release |

### 签名私钥配置（仅由管理员配置 Secrets，绝不经手 Agent）
`release.yml` 通过 GitHub Repository Secrets 注入签名环境变量，代码与 Agent **绝不读取或接触真实私钥**：
1. 打开 GitHub 仓库 → **Settings → Secrets and variables → Actions → New repository secret**；
2. 配置以下两项：
   - `TAURI_SIGNING_PRIVATE_KEY`（**必填**）：本机 `~/.tauri/devpulse-updater.key` 的完整原文内容；
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（**可选**）：私钥口令，无口令私钥留空即可。
3. 若尚未配置该 Secret，触发 `release.yml` 会在构建前直接失败并给出中文提示，不会产出未签名安装包。详细发版与双平台合并说明见 [build-and-release.md](build-and-release.md)。
