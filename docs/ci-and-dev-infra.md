# 编译测试基建与本机资源纪律

本说明面向在本地开发机与可选远端 Linux 构建机上协同开发 DevPulse v2 的开发者与 AI Coding Agent，确保多 worktree 协作时**不打爆磁盘、不堵死 CPU/内存、缓存可复用、发版自动化且私钥不落盘/不经手 Agent**。

---

## 1. 本机资源纪律（推荐基线）

1. **派活前必查磁盘余量**
   - 开工或派发编译/打包任务前，先执行 `df -h /` 检查根分区可用空间。
   - **警戒线**：可用空间 `< 30 GiB` 时暂停重构建，先清理已归档/已合并会话 worktree 的 `target/` 与旧缓存；`< 15 GiB` 时禁止任何本地编译。
2. **并发与优先级纪律**
   - **同时编译限流 2 路**：同一时刻本地最多允许 **2 路** Rust/Tauri 编译任务并行（`ps aux | grep -E 'cargo|rustc'` 可查），避免多 worktree 并发吃满内存与磁盘 I/O。
   - **单路 Cargo 并行限流**：建议在全局 `~/.cargo/config.toml` 配置 `[build] jobs = 4`（按本机核数调整），防止单路编译吃满全部逻辑核。
   - **Git 打包线程限流**：建议 `~/.gitconfig` 配置 `[pack] threads = 4`，避免 `git gc` / `repack` 在多 worktree 共享 `.git` 时抢满 CPU。
   - **本地低优先级包装**：本地执行 `cargo` 时，统一通过 `./scripts/cargo-lowprio.sh`（macOS 使用 `taskpolicy -c utility` + `nice -n 10`，Linux 使用 `nice` + `ionice`）运行；后台批量重构建可加 `DEVPULSE_CARGO_BG=1` 切换为 `taskpolicy -b`。
   - 常规改代码后的 `cargo clippy`、`cargo test`、前端 `pnpm test / build` 可借助 `./scripts/sandbox-ci.sh`（需自行配置远端 SSH 构建机）或 GitHub Actions 执行。
3. **`dev` / `test` 调试信息轻量化**
   - 仓库根 `Cargo.toml` 已配置 `[profile.dev] debug = "line-tables-only"`（`[profile.test]` 自动继承），保留完整 panic/backtrace 文件行号与 `debug_assertions = true`，同时显著缩小 DWARF 体积与链接内存峰值；`[profile.release]` 独立不受影响。
4. **`sccache` 共享编译缓存（跨 worktree 复用）**
   - 配合关闭 Cargo 增量编译（`incremental = false`），显著提高跨 worktree 命中率并避免每个 worktree 生成臃肿的 `target/debug/incremental/`。
5. **会话完成即清 `target/`**
   - 单个功能/修复会话收尾提交并通过验证后，**立即清理当前 worktree 的 `target/`**（`rm -rf target`），不要将 GB 级可再生构建产物遗留在历史 worktree 中。

---

## 2. `sccache` 参考配置（本地与远端）

### 本地开发机（示例：macOS，20 GiB 上限）
- 安装：`brew install sccache`
- 配置文件（`~/.config/sccache/config`）：
  ```toml
  [cache.disk]
  dir = "$HOME/.cache/sccache"
  size = 21474836480
  ```
- 若会话 `TMPDIR` 路径过长导致 macOS Unix socket 触发 `SUN_LEN`（104 字节）报错，可用 `~/.local/bin/sccache-wrapper` 兜底（当 `${#TMPDIR} > 64` 时回退 `TMPDIR=/tmp`）：
  ```sh
  #!/bin/sh
  if [ "${#TMPDIR}" -gt 64 ]; then
    export TMPDIR="/tmp"
  fi
  export SCCACHE_DIR="${SCCACHE_DIR:-$HOME/.cache/sccache}"
  export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-20G}"
  exec sccache "$@"
  ```
- Cargo 配置示例（`~/.cargo/config.toml`，将 `<HOME>` 替换为实际用户目录）：
  ```toml
  [build]
  jobs = 4
  rustc-wrapper = "<HOME>/.local/bin/sccache-wrapper"
  incremental = false

  [env]
  SCCACHE_DIR = "<HOME>/.cache/sccache"
  SCCACHE_CACHE_SIZE = "20G"
  ```
- 本地低优先级 Cargo 包装脚本：`./scripts/cargo-lowprio.sh`：
  ```bash
  # 默认温和降优（macOS: taskpolicy -c utility + nice -n 10；Linux: nice -n 10 + ionice -c 2 -n 7）
  ./scripts/cargo-lowprio.sh check -p devpulse-core

  # macOS 严格后台/能效核模式
  DEVPULSE_CARGO_BG=1 ./scripts/cargo-lowprio.sh test -p devpulse-core

  # 低内存保护模式（强制 jobs=1、codegen-units=1 并附带链接器省内存参数）
  DEVPULSE_CARGO_LOW_MEM=1 ./scripts/cargo-lowprio.sh test -p devpulse-runner
  ```

### 低配 Linux 远端构建机（示例：2 核 / 8 GiB RAM）
- Cargo 配置参考（`~/.cargo/config.toml`）：
  ```toml
  [build]
  jobs = 2
  rustc-wrapper = "<HOME>/bin/sccache"
  incremental = false

  [profile.dev]
  debug = "line-tables-only"

  [env]
  SCCACHE_DIR = "<HOME>/.cache/sccache"
  SCCACHE_CACHE_SIZE = "15G"
  ```
- 随时查看命中率：`sccache --show-stats`。

---

## 3. 远端构建机编译测试流水线（`scripts/sandbox-ci.sh`）

脚本支持同步到任意已配置 SSH 免密的 Linux 构建机（通过 `DEVPULSE_SANDBOX_HOST` 或 `--host` 指定），内置四重防爆机保护：
1. **串行排队锁（`flock`）**：远端使用 `~/.cache/devpulse-sandbox-ci.lock` 保证同一时刻仅跑 **1 个构建**（支持 `--lock-timeout <sec>` 与 `--no-wait`）。
2. **后台低优先级**：所有 `cargo clippy` / `cargo test` / `pnpm` 阶段统一经 `nice -n 10` 与 `ionice -c 2 -n 7` 运行。
3. **内存不足自适应降载**：编译前检测 `/proc/meminfo` 的 `MemAvailable`（默认阈值 `3072 MiB`），低于阈值时自动将 `jobs` 压到 `1`、导出 `codegen-units=1` 并按链接器类型追加省内存参数。
4. **轻量调试信息 + 共享 `sccache`**：自动排除 `.git/`、`target/`、`node_modules/`、`*.key`、`.env`，回传逐阶段耗时、命中率与磁盘/内存余量。

常用命令：
```bash
# 指定远端 SSH 主机并全量验证
DEVPULSE_SANDBOX_HOST=my-build-host ./scripts/sandbox-ci.sh

# 快速冒烟单个 crate
DEVPULSE_SANDBOX_HOST=my-build-host ./scripts/sandbox-ci.sh -p devpulse-core --only-rust

# 仅验证前端测试与构建
DEVPULSE_SANDBOX_HOST=my-build-host ./scripts/sandbox-ci.sh --only-frontend

# 强制低内存模式并在跑完后清理远端工作区 target/
DEVPULSE_SANDBOX_HOST=my-build-host ./scripts/sandbox-ci.sh --low-mem --clean-target
```

---

## 4. GitHub Actions 流水线

仓库已配置两条标准流水线：

| 流水线 | 文件 | 触发时机 | 职责 |
| :--- | :--- | :--- | :--- |
| 每提交持续集成 | `.github/workflows/ci.yml` | `push`（`main` / `feat/**` / `fix/**` / `chore/**` / `docs/**`）、PR、手动触发 | `ubuntu-latest` 并行跑：① 4 个核心 Rust crates 的 `clippy` + `test`；② `apps/desktop` 前端 `tsc` + `vitest` + `vite build`；③ `devpulse-desktop` Tauri Rust 单元测试；`macos-26-intel`（macOS 26 SDK，避开 arm64 池排队拥堵）跑 `devpulse-desktop` 单元测试、`aarch64-apple-darwin` 交叉编译检查、打包 `.app` 并校验签名封装、动态库与真实启动 |
| 桌面与 Hub 发版流水线 | `.github/workflows/release.yml` | 推送 `v*` SemVer 标签或手动 `workflow_dispatch` | 并行执行：① `windows-latest` 构建签名版 NSIS 安装包（`.exe` + `.sig` + `latest.json`）；② `macos-26-intel` 矩阵并行构建 Apple Silicon（交叉编译 `aarch64-apple-darwin`）与 Intel（原生 `x86_64-apple-darwin` + 启动冒烟）`.dmg`、签名更新包及 Bot/Plugin CLI；③ `ubuntu-24.04` / `ubuntu-24.04-arm` 构建 `devpulse-hub` `x86_64`/`aarch64` musl 纯静态二进制并实跑 `/api/health` 冒烟；最终原子汇总 `devpulse-hub-manifest.json`、`devpulse-hub-SHA256SUMS.txt` 并发布 GitHub Release，macOS 双架构产物完成后再合并 `darwin-aarch64` / `darwin-x86_64` 至 `latest.json` 并按 SemVer 提升 `Latest` |

### 签名私钥配置（仅由管理员配置 Secrets，绝不经手 Agent）
`release.yml` 通过 GitHub Repository Secrets 注入签名环境变量，代码与 Agent **绝不读取或接触真实私钥**：
1. 打开 GitHub 仓库 → **Settings → Secrets and variables → Actions → New repository secret**；
2. 配置以下两项：
   - `TAURI_SIGNING_PRIVATE_KEY`（**必填**）：本地签名私钥的完整原文内容；
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（**可选**）：私钥口令，无口令私钥留空即可。
3. 若尚未配置该 Secret，触发 `release.yml` 会在构建前直接失败并给出中文提示，不会产出未签名安装包。详细发版与双平台合并说明见 [build-and-release.md](build-and-release.md)。
