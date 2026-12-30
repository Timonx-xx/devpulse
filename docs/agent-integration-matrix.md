# DevPulse 全量 Agent 接入排查矩阵与真机验证清单

> 排查基准：macOS（Apple Silicon，实测本机已安装 `codex 0.177.4`、`claude 2.1.355`、`agy 1.6.4`、`grok 2.0.15`、`opencode 2.5.1`）+ 跨平台代码审计（Windows / macOS），基线含 `v0.2.83` 的 ACP 分阶段探活、代理自检与可配置冷启动超时，并叠加本次全量排查修复。
> 所有接入均恪守「零凭据触碰」原则：复用本机官方 CLI 登录态，不读取、不转存任何凭据文件，不在 UI 暴露原始邮箱或组织 ID。

---

## 一、核心 6 大 Agent 接入矩阵（逐环节状态 / 已知坑 / 已落地修复）

| Agent | 驱动类型 | 发现扫描 | 登录态检测 | 模型列表 | 原生 / ACP 握手 | 冷启动超时与重新检测 | Windows / macOS 差异 | 状态 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Codex** (`codex`) | 原生 `codex app-server` | 合并 PATH + 登录 Shell / 注册表 + npm 原生穿透；**已修**：Windows 穿透未命中时兜底 `.cmd`/`.bat` 垫片，不再丢弃报错；支持热刷新 PATH | `account/read {refreshToken:false}`；**已修**：自定义路径 Codex 补齐 `account/read` 校验；脱敏只显 ChatGPT/套餐 | 动态 `model/list` + `config/read`（实测 12 模型，耗时 ~5s）；空列表不死缓存 | 原生 JSON-RPC（`initialize` 201ms）；设置页开放原生/ACP 驱动切换 | `initialize` 30s / `account/read` 20s / 总探活 40s（实测 6.5s）；重检强刷 PATH 与清模型缓存 | **已修**：Codex 子进程统一继承代理（含登录 Shell / 系统代理）+ 强制回环 `NO_PROXY`；`config.toml` 支持一键备份修复 | **本机实测通过**（Windows 垫片待真机复核） |
| **Claude Code** (`claude`) | 原生 `stream-json`（双向长驻 + `set_permission_mode` 热切） | 合并 PATH + `.local/bin` / `.claude/local` / Windows `%LOCALAPPDATA%\Programs\Claude` | `claude auth status`；**已修**：解析新版 JSON（原代码取首行展示 `"{"` 且未判 `loggedIn:false`、超时伪造就绪）；脱敏绝不露邮箱/orgId | 内置别名 `sonnet`/`opus`/`haiku` 置顶 + **已修**：只读合入 `~/.claude/settings.json` 的 `model` 为默认 | 原生双向 `stream-json` + `can_use_tool` 审批回调；设置页可切 ACP（如配桥接） | `auth status` 放宽至 8s，超时判 `unavailable` 不误报已登录 | **已修**：全驱动继承代理 + 回环 `NO_PROXY`；Windows 一键安装补齐 `npm i -g @anthropic-ai/claude-code` + PowerShell 刷新注册表 PATH；首次需终端完成主题/信任目录确认 | **本机实测通过**（Windows 安装待真机复核） |
| **Antigravity** (`agy`) | ACP 统一驱动（`agy acp`） | 合并 PATH + `/Applications/Antigravity.app/.../bin` / `%LOCALAPPDATA%\Programs\Antigravity\bin` | 三阶段 ACP 探活（`spawn` → `initialize` → `session/new`）+ `agy login --status` 非交互检查，实测未登录准确命中 `-32000 Authentication required` 判 `not_logged_in` | 动态 `models.availableModels`（实测 23 模型，耗时 2.3s） | **已修（重大）**：实测同时返回 `models.availableModels`（含 `-high` 后缀）与 `configOptions`（家族名），原代码错走 `set_config_option` 导致选模型静默失败；现按来源对齐 `session/set_model` + 双向兜底，并支持 `mode=plan/accept-edits/auto/default` 热切 | 支持可配置超时 + 冷启动 2× 自动放宽 + 一键「放宽超时重试」 + 脱敏日志落盘 | 支持 `agy login` 浏览器 OAuth；GUI 继承登录 Shell / 系统代理 + `NO_PROXY` 保护本机语言服务与 MCP | **本机实测通过**（Windows 路径待真机复核） |
| **Grok** (`grok`) | 原生 `stream-json`（单轮 `-p` + `--rules` + `--resume`） | 合并 PATH + Homebrew + `.grok/bin` | **已修（重大）**：实测未登录时 `grok whoami` 返回**退出码 0 + `Not logged in`**，原代码误报「连通正常」并明文露出邮箱；现严格按正文拦截未登录并脱敏邮箱 | `grok models`（实测 4 模型）；**已修**：未登录返回占位 `default` 不再写入列表/缓存 | 原生流式参数全量核实（`-p`/`--output-format stream-json`/`--permission-mode`/`--disallowed-tools`/`--rules`/`--reasoning-effort`/`--always-approve`） | `whoami` 8s / `models` 10s，超时判 `unavailable` | **已修**：接入统一代理 + 回环 `NO_PROXY`；macOS `brew install grok`；首次运行可能触发 welcome screen（`--oauth` 浏览器登录），需先终端跑一次 | **本机实测通过**（Windows 视官方 CLI 发布情况） |
| **OpenCode** (`opencode`) | ACP 统一驱动（`opencode acp`） | 合并 PATH + Homebrew + `.opencode/bin` | 三阶段 ACP 探活（`initialize` 242ms + `session/new` 218ms）；无登录态时仍有内置免费模型可建会话，返回 `ready` | 优先 ACP `configOptions[category=model]`（实测 9 模型），回退 `opencode models`（51ms） | **已修**：支持 `configOptions[category=mode]` 在只读分析/执行阶段自动热切 `plan` / `build`；支持 `OPENCODE_CONFIG_CONTENT` 无损停用原生 MCP/Skill | 可配置超时 + 冷启动 2× 放宽 + 脱敏 `stderr` | **已修**：Windows 一键安装补齐 `npm i -g opencode-ai`；macOS 走 `brew install anomalyco/tap/opencode` | **本机实测通过**（Windows 安装待真机复核） |
| **CodeBuddy / WorkBuddy Code** (`codebuddy`) | ACP 统一驱动（`codebuddy --acp`） | 合并 PATH + `.codebuddy/bin` + **已修**：Windows 补充 `%LOCALAPPDATA%\Programs\{CodeBuddy,WorkBuddy}\bin` 与 `%APPDATA%\npm` | 三阶段 ACP 探活（`initialize` + `session/new`）；未登录或站点未选返回认证错误与脱敏 `stderr` 指引 | 动态 ACP `availableModels` / `configOptions`；支持设置页补充自定义模型 ID | 默认 `codebuddy --acp`；设置页支持修改参数（如部分网关/版本需 `--serve --acp`）及驱动切换 | 可配置超时 + 冷启动 2× 放宽，覆盖 Windows Defender + Node 冷启动 | Windows 走 `npm.cmd i -g @tencent-ai/codebuddy-code`（已补 PowerShell 注册表 PATH 刷新）；首次运行需交互选国内站/国际站/企业域/iOA 完成浏览器登录 | **本机未安装，需 Windows/macOS 真机验证** |

---

## 二、其余 15 个内置 Agent 审计摘要

| Agent ID | 驱动 / 默认参数 | 本次审计发现与修复 | 验证状态 |
| :--- | :--- | :--- | :--- |
| `gemini` | ACP · **`--acp`**（原 `--experimental-acp`） | **已修**：默认升级为官方标准 `--acp`，并在 `AcpClient::spawn_with_timeout` 内置 `--acp` ↔ `--experimental-acp` 未知参数自动回退，双向兼容新旧版 `@google/gemini-cli` | 需本机装 CLI 真机复核 |
| `cursor` | ACP · `acp` | **已修**：候选二进制增补 `agent`（`["cursor-agent", "agent"]`），适配新版 Cursor CLI 别名 | 需真机复核 |
| `copilot` | ACP · `--acp` | 三阶段 ACP 探活 + 代理继承 + `stderr` 捕获；支持 `copilot auth login` | 需真机复核 |
| `goose` / `cline` / `kilo` / `amp` / `kiro` / `qwen` / `kimi` / `deepseek` (`dsh`) / `droid` / `auggie` / `junie` / `aider` | ACP（各自默认 `acp` / `--acp`） | 统一受益于：① 可刷新 PATH 与跨平台代理/`NO_PROXY` 全驱动继承；② 三阶段 ACP 探活与冷启动 2× 放宽；③ 负缓存修复；④ 空模型列表不死缓存；⑤ 设置页双驱动/参数配置。<br>注：标准 `aider` 原生未必内置 `--acp`，如需对接可通过 ACP 适配器并在「配置 → 启动参数」调整 | 需按实际安装的 CLI 真机复核 |

---

## 三、无法在当前 macOS 开发机 本机验证的真机验证清单

### 1. Windows 11 真机（公司主力环境）
1. **全驱动代理继承与回环 MCP 验证**
   - 仅在 Windows「设置 → 网络和 Internet → 代理」开启本地代理（不配终端环境变量），从开始菜单启动 DevPulse。
   - 分别测试 Codex / Claude / Antigravity / Grok / OpenCode / CodeBuddy 探活，确认均能穿过系统代理连通；并发起一次挂载本地知识库 MCP 的任务，确认 `127.0.0.1` 回环 MCP 正常放行（无 502）。
2. **热安装 + 重新检测免重启验证**
   - 未安装某 CLI 时打开 DevPulse → 点击「安装 · 在终端执行」（验证 PowerShell 自动刷新注册表 PATH）→ **不重启 DevPulse** 点击「重新检测」或「重新扫描」，确认立即识别路径与版本。
3. **Codex 非标准 npm 垫片（pnpm / Volta / Scoop）验证**
   - 使用 pnpm/Volta/Scoop 安装的 `codex.cmd`，验证 DevPulse 可正常扫描、`account/read` 探活与派活。
4. **CodeBuddy (`@tencent-ai/codebuddy-code`) 全链路验证**
   - 终端执行 `npm i -g @tencent-ai/codebuddy-code`，首次交互运行 `codebuddy` 选择站点（国内站/国际站/企业域/iOA）完成浏览器登录与欢迎确认。
   - 在 DevPulse「设置 → Agent」展开 CodeBuddy 点「测试探测」，核对三阶段状态（`进程启动 → ACP 握手 → session/new`）与模型列表；如版本需 `--serve --acp` 在配置面板修改后复测；派发只读任务核对流式输出、停止按钮与多轮续接。
5. **Claude Code & OpenCode Windows 一键安装验证**
   - 通过 DevPulse「在终端执行」分别验证 `npm.cmd i -g @anthropic-ai/claude-code` 与 `npm.cmd i -g opencode-ai`，随后执行 `claude auth login` 完成浏览器登录与目录信任，回 DevPulse 核对 `Claude.ai (...)` 摘要且无邮箱泄露。

### 2. 未安装内置 CLI 的 macOS / Windows 复核
1. **Gemini CLI**：安装 `@google/gemini-cli`（新旧任一版本），终端先跑 `gemini` 完成 Google OAuth 登录，回 DevPulse 核对 `--acp` 正常握手（旧版自动回退 `--experimental-acp`）。
2. **Cursor Agent**：安装 `cursor-agent` 或 `agent` 别名，登录后核对发现扫描与 ACP 握手。
3. **未登录态回归**：未登录 `agy` / `claude` / `grok` / `codebuddy` 时点击「重新检测 / 测试探测」，确认均精准报「未登录」及对应登录命令，不误报「连通正常」、不泄露邮箱、不缓存占位 `default` 模型。
