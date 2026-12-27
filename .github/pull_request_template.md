## 改动摘要

<!-- 简述本 PR 解决的问题、改动点与设计取舍 -->

## Hub 同步升级说明

- [ ] 无需升级 Hub（纯桌面端 / 本机 Runner / 文档改动）
- [ ] **必须先升级 Hub，再升级桌面端**（涉及 `devpulse-hub` 接口、事件、索引或表结构变更）

## 验证清单

- [ ] `cargo clippy --workspace --all-targets` 与 `cargo test --workspace` 通过
- [ ] `pnpm --dir apps/desktop test` 与 `pnpm --dir apps/desktop build` 通过
- [ ] 如涉及 UI 改动，已检查深浅双主题与窄屏布局（附脱敏截图）
- [ ] 已核对未引入真实凭据、Token、本机用户名路径或私有业务信息
- [ ] 如有用户可见变更，已同步更新 `docs/CHANGELOG.md`
