# 参与贡献 DevPulse

欢迎参与 DevPulse 的问题反馈、文档完善与代码贡献。动手前建议先通读 [项目速览](docs/overview.md) 与 [仓库协作规范](AGENTS.md)。

## 反馈问题与提需求

- **报 Bug**：请使用 [Bug 反馈模板](https://github.com/Timonx-xx/devpulse/issues/new?template=bug_report.yml)。强烈建议在应用内通过「空间菜单 / 设置 → 关于 → 反馈与诊断」点击 **一键复制诊断信息**（已自动脱敏，不含源码、对话、路径用户名与密钥）粘贴到 Issue 中。
- **功能建议**：请使用 [功能建议模板](https://github.com/Timonx-xx/devpulse/issues/new?template=feature_request.yml)，尽量写清实际工作流与期望结果。
- **安全漏洞**：请勿在公开 Issue 中披露，参阅 [SECURITY.md](SECURITY.md) 私密上报。

## 开发环境要求

- Rust 1.95+（Workspace：`devpulse-core`、`devpulse-runner`、`devpulse-feishu`、`devpulse-hub`、`apps/desktop/src-tauri`）
- Node.js 22+ 与 pnpm 10+（前端工作台 `apps/desktop`）
- [Tauri 2 系统依赖](https://v2.tauri.app/start/prerequisites/)
- Git（Windows 建议开启 `git config --global core.longpaths true`）

首次克隆后建议启用仓库钩子，避免误提交敏感文件：

```bash
git config core.hooksPath .githooks
```

## 架构红线与工程约定

1. **本地优先，不搬运资产**：任务执行驻留在执行设备上；同步与团队中心仅交换状态与协作元数据，绝不上传代码仓库、对话全文或模型凭据。
2. **复用本机官方登录**：Agent 凭据由对应官方 CLI 自管，DevPulse 不读取、不转存外部 CLI 的认证文件。
3. **时间与 ID 口径**：业务时间统一使用 `i64` 毫秒 Unix 时间戳（`devpulse_core::ids::now_ms()`）；实体 ID 统一 UUIDv7。
4. **数据库迁移只追加**：`store/migrations.rs` 仅追加新迁移，永不修改已发布的迁移版本；若涉及 `devpulse-hub` 接口或索引/结构变更，请在 PR 与变更记录中明确标注是否需要**先升级 Hub 再升级桌面端**。
5. **严禁提交真实凭据**：不要将真实 Token、App Secret、内网地址或含个人隐私的日志写入代码、测试或截图。

## 本地运行与验证

```bash
# 1. 运行全部 Rust 单元测试与静态检查
cargo clippy --workspace --all-targets
cargo test --workspace

# 2. 运行前端单元测试与构建
pnpm --dir apps/desktop install
pnpm --dir apps/desktop test
pnpm --dir apps/desktop build

# 3. 启动桌面开发模式
pnpm --dir apps/desktop tauri dev
```

## 提交信息与 PR 规范

- 提交信息遵循 **Conventional Commits**：`<type>(<scope>): <中文摘要>`，例如：
  - `feat(desktop): 新增概览页本地 Git 提交统计`
  - `fix(hub): 修复释放回池后飞书负责人回写残留`
  - `docs(readme): 补充下载入口与界面截图`
- 每个 PR 尽量聚焦单一主题，附上本地测试结果；涉及 UI 改动请附深浅双主题脱敏截图。
- 涉及用户可见变更或 Hub 兼容变化时，请同步更新 [docs/CHANGELOG.md](docs/CHANGELOG.md)。
