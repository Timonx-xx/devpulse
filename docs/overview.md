# DevPulse v2 项目速览

> 给没有 bot 的团队与个人的 AI 研发工作台。一分钟读懂：定位、架构、怎么跑、现状。

## 定位
- **单人**：装上就能用。复用本机已登录的 codex，在本地派活、看步骤流、审阅 Diff、合并分支，数据只在本机 SQLite。
- **团队**：可选连接自托管 DevPulse Hub，获得账号、通讯录、邀请码、`#H-xx` 协作胶囊（工作接力）与团队任务动态。
- 研发侧无感：任何 Git 客户端照常使用；DevPulse 只调用本机 `git` 与官方 `codex`。

## 架构
| 模块 | 路径 | 职责 |
| --- | --- | --- |
| core | `crates/devpulse-core` | 领域模型（空间/项目/任务/会话/回合/步骤条目）、SQLite WAL 存储、变更日志游标 |
| runner | `crates/devpulse-runner` | codex 定位与 app-server JSON-RPC、派活引擎（多轮/纠偏/审批/步骤流）、git 操作、内置提示词与合并前钩子 |
| hub | `crates/devpulse-hub` | 自托管团队中心：账号、邀请、通讯录在线、胶囊、任务状态同步、事件游标 |
| desktop | `apps/desktop` | Tauri 2 壳（命令层、系统通知）+ React/TS 工作台 UI |

## 主要能力
- 派活：新建任务（隔离 worktree 新分支 / 直接改目录 / 临时会话）→ 多轮追问 → 运行中纠偏（steer）→ 停止 → 新上下文继续。
- 步骤流：回复 Markdown、思考摘要、命令与文件修改折叠组、计划清单、审批卡（允许一次 / 本会话 / 拒绝）。
- 任务栏：置顶 / 待处理 / 进行中 / 已完成 / 已归档分桶，运行/待处理/未读指示；窗口失焦时系统通知。
- 改动面板：相对基线的文件统计与单文件 Diff，提交改动，合并到项目主检出（合并前钩子检查）。
- 代码与分支：提交图、本地/远程分支领先落后、切换/合并/删除/撤销点、fetch/pull/push。
- 项目百科：渲染 `docs/` Markdown；缺失时一键生成 docs 骨架与 AGENTS.md。
- 内置提示词：git 规范 + 文档规范 + 工作方式，派活时注入（可在设置追加团队规范）。

## 本地运行
```bash
cargo test --workspace
cd apps/desktop && pnpm install && pnpm tauri dev
```

## 现状（2026-12-23）
- 已完成：上述能力全部可用；真实 codex 两轮派活冒烟通过；Windows NSIS 安装包可在 macOS 交叉编译（未签名）。
- 未完成：GitHub 私有仓异步多设备同步（change_log 已就绪，传输层未做）；hub 实时推送目前为轮询（8 秒）；会话从一台设备迁移到另一台。
