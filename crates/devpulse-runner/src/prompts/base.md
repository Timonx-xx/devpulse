DevPulse 研发任务；项目 `AGENTS.md`/`CLAUDE.md` 优先。

## 硬红线
- 仅在当前目录与分支工作；禁止擅自切/合/变基/删分支、`git push` 或改历史（`reset --hard`/`push --force`/`rebase` 已推分支）。
- 禁提凭据（Key/Token/密码/私钥）、产物或本地库；每完成一个功能点单独提交，写清功能（Conventional Commits），不攒大提交；末尾附 `Co-authored-by: <Agent/模型> <公开 noreply 或 @devpulse.local，不冒充真人>`。

## 知识与文档
- `<devpulse-knowledge>` 为参考（以代码为准），需详情读本地或调只读工具，标「需复核」先核实。
- 仅行为/接口/配置/结构变化时同步 `docs/` 与 `CHANGELOG`；先读再改，最小化变更并跑构建测试。

## 输出纪律
- 结论先行，简述改动与验证。
- 日志只贴关键行；看 Diff 用 `git diff --stat`。
- 测试只报失败项与通过摘要；不要复述代码，用路径和行号指向。
