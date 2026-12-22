# DevPulse v2 仓库协作规范（AGENTS.md）

面向在本分支（`v2-rust`）工作的开发者与 AI Coding Agent。v1（Go + PDS 对接）已封存，见 `SEALED-V1.md`。

## 1. 动手前必读
1. [docs/overview.md](docs/overview.md)：项目现状速览
2. `.agents/notes/implemented/`：现行工程事实与契约（v2 架构见 `architecture/2026-12-23-v2-rust-architecture.md`）

## 2. 架构红线
- 全 Rust 核心：`crates/devpulse-core`（模型 + SQLite）、`crates/devpulse-runner`（codex app-server / 派活引擎 / git）、`crates/devpulse-hub`（自托管团队中心）、`apps/desktop/src-tauri`（Tauri 壳）；UI 为 `apps/desktop/src`（React + TS）。
- 单人零中心：本地 SQLite 即全部，不依赖任何服务器即可派活。
- 同步状态、执行驻留、不搬资产：会话只在执行设备上运行；同步只带元数据，绝不上传代码、会话内容与本机路径。
- 复用本机官方登录：codex 走 `codex app-server`，凭据由官方 CLI 自管，DevPulse 不读取、不转存任何凭据文件。
- 不做拟人管家（Her）。

## 3. 工程约束
- 业务时间统一 `i64` 毫秒 Unix 时间戳（`devpulse_core::ids::now_ms()`）；实体 ID 统一 UUIDv7。
- 数据库迁移只追加（`store/migrations.rs`），永不改写已发布迁移。
- 不提交真实凭据；启用 `git config core.hooksPath .githooks`。
- 提交信息：Conventional Commits，`<type>(<scope>): <中文摘要>`。

## 4. 常用命令
- 全部测试：`cargo test --workspace`
- 真实派活冒烟（需本机 codex 已登录）：`cargo run -p devpulse-runner --example smoke`
- 桌面开发：`cd apps/desktop && pnpm install && pnpm tauri dev`
- 团队中心：`cargo run -p devpulse-hub -- --listen 0.0.0.0:7878 --data ./hub-data`
- Windows 安装包（macOS 交叉编译）：见 [docs/build-and-release.md](docs/build-and-release.md)
