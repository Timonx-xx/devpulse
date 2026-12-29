# DevPulse v2 仓库协作规范（AGENTS.md）

面向在 `main` 分支工作的开发者与 AI Coding Agent。

## 1. 动手前必读
1. [docs/overview.md](docs/overview.md)：项目现状速览
2. `.agents/notes/implemented/`：现行工程事实与契约（v2 架构见 `architecture/2026-12-23-v2-rust-architecture.md`）

## 2. 架构红线
- 全 Rust 核心：`crates/devpulse-core`（模型 + SQLite）、`crates/devpulse-runner`（codex app-server / 派活引擎 / git）、`crates/devpulse-hub`（自托管团队中心）、`apps/desktop/src-tauri`（Tauri 壳）；UI 为 `apps/desktop/src`（React + TS）。
- 单人零中心：本地 SQLite 即全部，不依赖任何服务器即可派活。
- 同步状态、执行驻留、不搬资产：会话只在执行设备上运行；常规同步只带元数据，绝不上传代码仓、本地普通对话与本机绝对路径（仅团队飞书派活会将 Agent 本轮最终回复与审批描述经 `devpulse-core::sanitize` 凭据脱敏后回传自托管 Hub 的 `feishu_dispatches` 以渲染飞书卡片，完整结果接口仅限执行人本人读取）。
- 复用本机官方登录：codex 走 `codex app-server`，凭据由官方 CLI 自管，DevPulse 不读取、不转存任何凭据文件。
- 不做拟人管家（Her）。

## 3. 工程约束
- 业务时间统一 `i64` 毫秒 Unix 时间戳（`devpulse_core::ids::now_ms()`）；实体 ID 统一 UUIDv7。
- 数据库迁移只追加（`store/migrations.rs`），永不改写已发布迁移。
- 不提交真实凭据；启用 `git config core.hooksPath .githooks`。
- 提交信息：Conventional Commits，`<type>(<scope>): <中文摘要>`。

## 4. 编译测试与本机资源纪律（强制）
详见 [docs/ci-and-dev-infra.md](docs/ci-and-dev-infra.md)：
- **派活前查磁盘余量**：开工/派活前先看 `df -h /`；可用 `< 30 GiB` 先清理旧缓存再开工，`< 15 GiB` 禁止本地编译。
- **优先远端构建机与 GitHub Actions**：常规 `cargo clippy` / `cargo test` / 前端测试构建可走 `./scripts/sandbox-ci.sh`（配置 `DEVPULSE_SANDBOX_HOST` 后同步到远端 Linux 构建机串行排锁 + `nice`/`ionice` 降优 + 低内存保护执行）与 GitHub Actions（`.github/workflows/ci.yml`、`release.yml`）；本地开发机侧重编辑、调度、UI 截图与必要本地打包。
- **并行与调度限流**：本地开发机同一时刻最多 2 路编译、单路建议 `build.jobs = 4`、`git pack.threads = 4`；本地执行 `cargo` 优先走 `./scripts/cargo-lowprio.sh`（`taskpolicy` + `nice` 降优先级）。低配远端构建机建议 `build.jobs = 2`、流水线 `flock` 单任务串行，低内存时自动压至 `jobs=1`、`codegen-units=1` 与链接器省内存参数。
- **轻量调试信息与 `sccache` 共享缓存**：仓库 `[profile.dev]`（及 `test`）设 `debug = "line-tables-only"`（不影响 `release` 与测试断言）；本地与远端均建议通过 `~/.cargo/config.toml` 启用 `sccache` 并设 `incremental = false`。
- **会话完成即清 `target/`**：任务验证并提交收尾后，立即执行 `rm -rf target`（仅清可再生缓存，不碰源码与未提交改动）。

## 5. 常用命令
- 远端构建机编译测试（需设置 `DEVPULSE_SANDBOX_HOST` 或 `--host`）：`./scripts/sandbox-ci.sh`（单 crate 快验：`./scripts/sandbox-ci.sh -p devpulse-core`）
- 本地低优先级编译测试（遵守限流 2 路与收尾清 `target/`）：`./scripts/cargo-lowprio.sh test --workspace`
- 真实派活冒烟（需本机 codex 已登录）：`cargo run -p devpulse-runner --example smoke`
- 桌面开发：`cd apps/desktop && pnpm install && pnpm tauri dev`
- 团队中心：`cargo run -p devpulse-hub -- --listen 0.0.0.0:7878 --data ./hub-data`
- Windows / macOS 安装包与 CI 自动发版：见 [docs/build-and-release.md](docs/build-and-release.md)
