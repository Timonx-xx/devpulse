# Changelog / 变更记录

> 完整逐版技术变更明细维护在 **[docs/CHANGELOG.md](docs/CHANGELOG.md)**，预编译安装包与 Hub 产物见 **[GitHub Releases](https://github.com/Timonx-xx/devpulse/releases)**。

## 近期重点版本速览

### [v0.2.113](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.113)（建议升级 Hub · 顺序不限）
- **修复打开任务时界面崩溃**：任务详情尚未加载完就打开任务页会触发 React error #310，整页报错；v0.2.111 引入，建议 v0.2.111 / v0.2.112 用户尽快升级桌面端。
- **修复飞书验证卡片点击后无变化**：确认后卡片变为绿色「已通过」并移除按钮。个人版升级桌面端生效，团队版需升级 Hub。
- **修复「代码与分支」提交列表日期错乱**：严格按提交时间倒序，同一天只出现一组，提交图连线与列表顺序一致。

### [v0.2.112](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.112)（纯清理版 · 无需升级 Hub）
- **示例项目名脱敏与规范化**：测试样例、Rust/Tauri 单元测试与优化方案文档中的具体项目名称及示例仓库路径统一替换为通用示例（`示例项目` / `demo-project`），保持全部测试语义与断言完整。
- **公开仓历史重写清理**：重写公开仓主线提交历史以彻底清除历史提交中的残留示例名称，既有 Release 标签产物与客户端自动更新端点保持不变。

### [v0.2.111](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.111)（纯桌面端升级）
- **任务进度清单 UI**：复刻 Hermesh 进度清单体验，当前回合停靠于输入框上方常驻展示进度环、细进度轨、`已完成/总计` 等宽计数与折叠态当前步骤预览，全完成自动折叠为单行，历史回合以可折叠清单卡保留在步骤流中。
- **全引擎计划同步**：打通 Codex、ACP 与 Claude Code（`TodoWrite` / `TaskCreate` / `TaskUpdate`）实时计划同步与回合末快照落库。
- **仓库清理**：全仓移除历史旧版封存提及与无效残留文档。

### [v0.2.110](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.110)（需先升 Hub 再升桌面端）
- **概览「提交」Tab 优化**：仅统计本人 Git 提交（按仓库生效邮箱与 `.mailmap` 口径），分支筛选带上项目名。
- **团队中心 Hub 10 倍数据提速**：为胶囊评论、派活与收发人补齐索引，10 倍数据下列表响应降至毫秒级（首次启动自动补建，Schema 仍为 v9）。
- **释放回池与清理**：清掉群提单指定处理人残留元数据；删除 13 个无人调用的旧桌面命令与死代码。

### [v0.2.109](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.109)（需先升 Hub 再升桌面端）
- **审计日志按动作筛选**：支持按协作胶囊、越权被拒、成员等分组筛选，翻页保留条件。
- **飞书负责人回写回读核对**：写入多维表人员列后用同一飞书应用回读 `open_id` 校验一致才报成功。
- **自动化验证补强**：覆盖群提单 60 秒全文去重、六种飞书卡片被拒审计与自助解绑审计。

### [v0.2.108](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.108)（需先升 Hub 再升桌面端）
- 补齐卡片与桌面被拒操作审计、修复换人连续释放误写回、60 秒提单去重升级为比对全文、统一全局搜索「分支已合并」口径。

### [v0.2.107](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.107)（纯桌面端升级）
- 概览页新增本机只读 Git「提交」Tab，支持按今天 / 7 天 / 30 天、项目与多分支筛选。

### [v0.2.104](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.104)（纯桌面端升级）
- 新增顶栏铃铛「通知中心」（按时间分组、展示 Agent 头像、状态与 `+/-` 代码行数）及失焦系统横幅摘要。

---

查看更早版本的全部变更与回滚说明，请直接阅读 [docs/CHANGELOG.md](docs/CHANGELOG.md)。
