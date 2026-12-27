# devpulse：主流 AI 编程产品配置结构调研与共享中心适配设计

> 调研日期：2026-12-25 · 代码基线：`main@27c2550` · 性质：只读调研与架构设计（未改动任何功能代码）

## 1. 结论与核心洞察

1. **三项底层标准已形成事实趋同**：
   - **项目规则**：`AGENTS.md`（[agents.md](https://agents.md/)）成为跨工具“AI 编码 README”公约数，绝大多数现代 CLI / IDE（Codex、OpenCode、Cursor、Copilot、Windsurf、Kimi Code、Qwen Code、Zed、Antigravity 等）均已原生读取或回退读取。
   - **模块化技能**：`.agents/skills/<name>/SKILL.md`（及全局 `~/.agents/skills/`）遵循 **Agent Skills** 规范（[agentskills.io](https://agent-skills.mintlify.site/specification)），采用 `name` + `description` YAML Frontmatter 实现“启动只读索引、按需渐进加载”。
   - **外部工具（MCP）**：`mcp.json` / `.mcp.json` 搭配顶层 `"mcpServers"` 键构成 JSON 事实标准，但在细节上仍存在 5 套不兼容方言（Codex TOML `[mcp_servers.*]`、OpenCode JSONC `mcp.servers` + 命令数组、Zed `context_servers`、Continue YAML `mcpServers`、标准 JSON `mcpServers`）。
2. **规则与扩展的真正差异不在文件格式，而在“加载语义与遮蔽边界”**：
   - **排他/回退**（如 Claude Code 默认 `CLAUDE.md` 与 `AGENTS.md` 的回退机制、Codex `AGENTS.override.md` 覆盖同目录 `AGENTS.md`、Zed 按固定顺序取首个命中文件）与 **层级拼接/条件触发**（如 Codex 自顶向下拼接且默认 32 KiB 截断、Cursor `.mdc` 的 `alwaysApply`/`globs`、Windsurf 的 `always_on`/`glob`/`model_decision`、Copilot 的 `applyTo`）并存。
   - **Skills 与 Commands 正在合流**：Cursor 已将 `.cursor/commands` 并入 Skills，Codex 将 `~/.codex/prompts` 标记弃用转向 Skills，但 Claude Code、OpenCode、Roo Code、Gemini CLI 仍保留独立 Commands 目录。
   - **Subagents（子代理）格式尚未统一**：Claude / OpenCode / Cursor / Qwen 用带 Frontmatter 的 `.md`，Codex 用 `.toml`，Copilot 用 `.agent.md`，Roo Code 用 `.roomodes`。
3. **DevPulse 共享中心当前实现存在明显“三家硬编码”与路径漂移缺口**：
   - 共享中心包校验（[`crates/devpulse-core/src/store_pkg.rs`](../crates/devpulse-core/src/store_pkg.rs#L11)）硬编码 `AGENTS = ["claude", "codex", "gemini"]`；
   - 原生发现与 MCP 合并（[`discovery_cache.rs`](../crates/devpulse-runner/src/agents/discovery_cache.rs)、[`mcp_merge.rs`](../crates/devpulse-runner/src/agents/mcp_merge.rs)、[`mod.rs`](../crates/devpulse-runner/src/agents/mod.rs)）虽然注册了 21 个内置 Agent，但配置扫描仅用 `match agent_id` 覆盖 6–7 家，且未覆盖 Windsurf、Cline、Roo Code、Qwen Code、Kimi Code、Continue、Zed 等，也未把 Gemini CLI 与 Antigravity 的官方目录（`~/.gemini/` vs `~/.gemini/antigravity/` vs `.gemini/settings.json`）彻底拆清。
4. **建议演进路线**：用**单一声明式 `AgentConfigLayout` 映射表**替换分散在 `mod.rs` / `discovery_cache.rs` / `mcp_merge.rs` / `store_pkg.rs` 中的硬编码分支，使“标准路径优先探测 + 专属映射覆盖 + 按能力渲染写入 + 全口径冲突扫描”全部数据驱动——**新增产品只需加一行结构化映射即可接入发现、安装渲染与冲突检测**。

---

## 2. 趋同开放标准盘点

### 2.1 `AGENTS.md`（项目与全局指令标准）
- **定位**：Agentic AI 生态的通用指令文件（[agents.md](https://agents.md/)），充当“面向编码 Agent 的 README”。
- **格式约定**：纯 Markdown 文本，无强制 YAML Frontmatter；鼓励按章节提供构建/测试命令、目录边界、代码风格、PR 规范与安全禁忌。
- **发现与合并惯例**：支持全局级（放在各工具全局目录下）与项目级（仓库根目录 + 子目录嵌套）；多数工具按“从根向下或就近优先”的层级生效，子目录规则覆盖上层通用约定。
- **当前局限**：纯 Markdown 缺少统一的路径过滤（glob）与按需触发字段，各家不得不在专属规则目录（`.cursor/rules/*.mdc`、`.claude/rules/*.md`、`.github/instructions/*.instructions.md`、`.windsurf/rules/*.md`）中各自发明 Frontmatter 元数据。

### 2.2 `.agents/skills/` 与 `SKILL.md`（Agent Skills 开放规范）
- **官方规范**：[agentskills.io/specification](https://agent-skills.mintlify.site/specification)
- **标准目录骨架**：
  ```text
  <scope>/.agents/skills/<skill-name>/
  ├── SKILL.md          # 必需：YAML Frontmatter + Markdown 操作指引
  ├── scripts/          # 可选：可执行脚本
  ├── references/       # 可选：按需读取的参考文档
  └── assets/           # 可选：模板与静态资源
  ```
- **`SKILL.md` Frontmatter 规范字段**：
  | 字段 | 必填 | 约束与用途 |
  | --- | :-: | --- |
  | `name` | 是 | 最长 64 字符，仅允许小写字母、数字与 `-`（不以 `-` 开头或结尾），需与目录名一致或作为调用标识 |
  | `description` | 是 | 最长 1024 字符，非空，说明技能用途及**触发时机**；Agent 启动时仅读取此摘要用于意图匹配 |
  | `license` | 否 | 许可证名称或随包附带的许可证文件引用 |
  | `compatibility` | 否 | 最长 500 字符，声明适用的产品、系统依赖或网络前提 |
  | `metadata` | 否 | 任意字符串键值对（如 `author`、`version`） |
  | `allowed-tools` | 否 | 实验性字段，空格分隔的预授权工具列表 |
- **渐进式披露（Progressive Disclosure）**：启动时仅注入所有 Skill 的 `name` + `description`（约数十 Token/个），命中后才按需读取 `SKILL.md` 正文与 `references/`，有效控制前缀上下文税。
- **目录趋同现状**：`.agents/skills/`（项目级）与 `~/.agents/skills/`（用户级）已被 Codex、Gemini CLI / Antigravity、GitHub Copilot、Cursor（兼容扩展）、OpenCode、Kimi Code、Zed 等多家采纳为跨工具共享技能目录。

### 2.3 `mcp.json` / `.mcp.json`（Model Context Protocol 配置约定）
- **事实结构**：以 JSON 为主流，顶层对象键多为 `"mcpServers"`，按服务名映射 `stdio`（`command` + `args` + `env`）或远程 `http` / `sse`（`url` / `serverUrl` / `httpUrl` + `headers`）。
- **典型标准片段**：
  ```json
  {
    "mcpServers": {
      "example": {
        "command": "npx",
        "args": ["-y", "@example/mcp-server@1.0.0"],
        "env": { "API_TOKEN": "${API_TOKEN}" }
      }
    }
  }
  ```
- **核心分裂点**：各家在**文件名**（`.mcp.json` vs `mcp.json` vs `mcp_config.json` vs `settings.json` vs `config.toml`）、**顶层键**（`mcpServers` vs `mcp.servers` vs `context_servers` vs `[mcp_servers.*]`）、**环境变量插值语法**（`${VAR}` vs `${env:VAR}` vs `{env:VAR}` vs 隐式继承）与**命令行数组形式**上仍不统一。

---

## 3. 主流 AI 编程产品配置结构全景对比

> 注：下表仅收录已从官方文档或官方仓库确认的布局；无法从公开官方文档确认的细节统一标注为 **`未核实`**，不存在原生机制的标注为 **`无原生支持`**。

### 3.1 横向总览表

| 产品 | 全局目录（含环境变量覆盖） | 项目目录 | 规则文件（标准/专属） | Skills 目录（用户 / 项目） | MCP 配置与格式 | 命令 / 子代理目录 |
| --- | --- | --- | --- | --- | --- | --- |
| **Claude Code** | `~/.claude/`（`CLAUDE_CONFIG_DIR`）+ `~/.claude.json` | `.claude/` | `CLAUDE.md`、`CLAUDE.local.md`、`.claude/CLAUDE.md`、`.claude/rules/*.md`（可配置/回退 `AGENTS.md`） | `~/.claude/skills/`<br>`.claude/skills/` | `~/.claude.json`、`.mcp.json`（JSON `mcpServers`） | 命令：`commands/*.md`<br>子代理：`agents/*.md` |
| **Codex CLI** | `~/.codex/`（`CODEX_HOME`）+ `~/.agents/` | `.codex/` + `.agents/` | `AGENTS.override.md` > `AGENTS.md`（逐级拼接，默认 32 KiB） | `~/.agents/skills/`、`~/.codex/skills/`<br>`.agents/skills/`、`.codex/skills/` | `~/.codex/config.toml`、`.codex/config.toml`（TOML `[mcp_servers.*]`） | 命令：`prompts/*.md`（已弃用，转向 Skills）<br>子代理：`agents/*.toml` |
| **Gemini CLI** | `~/.gemini/` | `.gemini/` + `.agents/` | `GEMINI.md`（可在 `settings.json` 配 `context.fileName` 读 `AGENTS.md`） | `~/.gemini/skills/`、`~/.agents/skills/`<br>`.gemini/skills/`、`.agents/skills/` | `~/.gemini/settings.json`、`.gemini/settings.json`（JSON `mcpServers`） | 命令：`~/.gemini/commands/`、`.gemini/commands/`（TOML）<br>子代理：`.gemini/agents/`（实验/详情部分未核实） |
| **Antigravity** | `~/.gemini/` 与 `~/.gemini/antigravity/` | `.agents/` | `~/.gemini/GEMINI.md`、`GEMINI.md`、`AGENTS.md`、`.agents/rules/*.md` | `~/.gemini/antigravity/skills/`、`~/.agents/skills/`<br>`.agents/skills/` | `~/.gemini/antigravity/mcp_config.json`（项目级 `未核实`；JSON `mcpServers`） | 工作流：`.agents/workflows/`<br>子代理：支持，文件目录 `未核实` |
| **Cursor** | `~/.cursor/` | `.cursor/` | `.cursor/rules/*.mdc`、`AGENTS.md`、`.cursorrules`（旧） | `~/.cursor/skills/`、`.cursor/skills/`（亦兼容 `.agents/skills/`） | `~/.cursor/mcp.json`、`.cursor/mcp.json`（JSON `mcpServers`） | 命令：`.cursor/commands`（官方已并入 Skills）<br>子代理：`~/.cursor/agents/`、`.cursor/agents/*.md` |
| **GitHub Copilot** | `~/.copilot/`（`COPILOT_HOME`，CLI） | `.github/` + `.vscode/` | `.github/copilot-instructions.md`、`.github/instructions/*.instructions.md`、`AGENTS.md` | `~/.copilot/skills/`、`~/.agents/skills/`<br>`.github/skills/`、`.agents/skills/` | `~/.copilot/mcp-config.json`、`.vscode/mcp.json` / `.mcp.json` / `.github/mcp.json`（JSON） | 命令：并入 Skills / Prompt 文件<br>子代理：`.github/agents/*.agent.md`、`~/.copilot/agents/` |
| **Windsurf** | `~/.codeium/windsurf/` | `.windsurf/`（过渡期含 `.devin/rules/`） | `~/.codeium/windsurf/memories/global_rules.md`、`.windsurf/rules/*.md`、`.windsurfrules`（旧）、`AGENTS.md` | `~/.codeium/windsurf/skills/`<br>`.windsurf/skills/` | `~/.codeium/windsurf/mcp_config.json`（项目级 `mcp.json` 支持情况 `未核实`；JSON `mcpServers`） | 工作流：`.windsurf/workflows/*.md`<br>子代理：`未核实` |
| **Cline** | `~/.cline/` + `~/Documents/Cline/`（兼容） | `.cline/` + `.clinerules/` | `~/Documents/Cline/Rules/`、`~/.cline/rules/`、`.clinerules/`、`.cline/rules/` | `~/.cline/skills/`<br>`.cline/skills/` | `~/.cline/data/settings/cline_mcp_settings.json`（`CLINE_MCP_SETTINGS_PATH`；JSON `mcpServers`） | 工作流：`~/.cline/workflows/`、`.cline/workflows/`<br>子代理：`无原生文件目录` |
| **Roo Code** | `~/.roo/` | `.roo/` | `~/.roo/rules/`、`~/.roo/rules-{mode}/`、`.roo/rules/`、`.roo/rules-{mode}/`、`.roorules`（回退） | `~/.roo/skills/`<br>`.roo/skills/` | `.roo/mcp.json`（JSON `mcpServers`；全局路径因 VS Code 存储而异，部分 `未核实`） | 命令：`~/.roo/commands/`、`.roo/commands/`<br>模式/子角色：`.roomodes` |
| **OpenCode** | `~/.config/opencode/`（`XDG_CONFIG_HOME`） | `.opencode/` + 根 `opencode.json(c)` | `~/.config/opencode/AGENTS.md`、`AGENTS.md`、回退 `CLAUDE.md`、`opencode.json` `instructions` | `~/.config/opencode/skills/`<br>`.opencode/skills/`、`.claude/skills/`、`.agents/skills/` | `~/.config/opencode/opencode.json(c)`、`opencode.json(c)`（JSONC `mcp.servers` / `mcp`） | 命令：`commands/*.md`<br>子代理：`agents/*.md` |
| **WorkBuddy Code** | `~/.codebuddy/`（`CODEBUDDY_CONFIG_DIR`；`~/.workbuddy` 演进关系部分 `未核实`） | `.codebuddy/` | `~/.codebuddy/rules/`、`.codebuddy/rules/`、`CODEBUDDY.md`、`AGENTS.md` | `~/.codebuddy/skills/`<br>`.codebuddy/skills/` | `~/.codebuddy/.mcp.json`、`.codebuddy/mcp.json` / `.mcp.json`（JSON `mcpServers`） | 子代理：`.codebuddy/agents/`<br>命令：`未核实` |
| **Qwen Code** | `~/.qwen/` | `.qwen/` | `~/.qwen/QWEN.md`（推测/以文档为准）、`QWEN.md`、`AGENTS.md` | `~/.qwen/skills/`<br>`.qwen/skills/` | `~/.qwen/settings.json`、`.qwen/settings.json`（JSON `mcpServers`） | 子代理：`~/.qwen/agents/`、`.qwen/agents/`<br>命令：独立文件目录 `未核实` |
| **Kimi CLI / Kimi Code** | `~/.kimi/`（旧） / `~/.kimi-code/`（新） | `.kimi-code/`（旧 `.kimi/`） | `~/.kimi/AGENTS.md`、`AGENTS.md` | `~/.kimi/skills/`、`~/.config/agents/skills/`<br>项目 `skills/`（目录位置按 `.kimi-code/skills/` 或 `.agents/skills/`，细节 `未核实`） | `~/.kimi/mcp.json` / `~/.kimi-code/mcp.json`、`.kimi-code/mcp.json` / `.mcp.json`（JSON `mcpServers`） | 子代理：内置 `coder`/`explore`/`plan`（自定义文件目录 `未核实`）<br>命令：内置 TUI `/` 命令 |
| **Aider** | `~/`（`~/.aider.conf.yml`） | 仓库根 `.aider.conf.yml` | 无自动加载，需通过 `CONVENTIONS.md` 或 `AGENTS.md` + `read:` 配置引入 | `无原生支持` | `无原生支持`（社区经 `aider-mcp-server` / `mcpm-aider` 桥接） | 命令：内置交互 `/` 命令（无文件自定义命令目录）<br>子代理：`无原生支持` |
| **Continue** | `~/.continue/` | `.continue/` | `~/.continue/rules/`、`.continue/rules/`、`config.yaml` `rules` | `.continue/skills/`（部分社区/新版兼容 `SKILL.md`，官方全路径 `未核实`） | `~/.continue/config.yaml`、`.continue/mcpServers/*.yaml`（YAML `mcpServers`） | 提示词/命令：`.continue/prompts/`（`invokable: true`）<br>助手：`.continue/assistants/` |
| **Zed** | `~/.config/zed/`（Windows `%APPDATA%\Zed`）+ `~/.agents/` | `.agents/`（兼容多种根文件） | `~/.config/zed/AGENTS.md`；项目按 `.rules` > `.cursorrules`/... > `AGENTS.md`/`CLAUDE.md`/`GEMINI.md` 取首个 | `~/.agents/skills/`<br>`.agents/skills/` | `~/.config/zed/settings.json`（项目 `.zed/settings.json` 支持情况 `未核实`；JSON `context_servers`） | 命令：Agent 面板 `/` 触发内置或 Skills<br>子代理：线程内动态派生（独立文件目录 `未核实`） |

---

### 3.2 分产品详表与官方文档链接

#### 1. Claude Code（Anthropic）
- **全局目录**：`~/.claude/`（可通过环境变量 `CLAUDE_CONFIG_DIR` 重定向）；全局用户状态与个人 MCP 另存 `~/.claude.json`。
- **项目目录**：`.claude/`（另含项目根 `.mcp.json`）。
- **规则文件**：`~/.claude/CLAUDE.md`、`~/.claude/rules/*.md`、`./CLAUDE.md`、`./CLAUDE.local.md`、`./.claude/CLAUDE.md`、`./.claude/rules/*.md`。支持通过 `@path/to/file` 语法在 `CLAUDE.md` 中导入其他文件（如 `@AGENTS.md`）；新版支持在 `/config` 中设置读取 `AGENTS.md` 的回退/并存模式，默认存在 `CLAUDE.md` 时优先前者。另含自动记忆 `MEMORY.md`（启动加载前 200 行 / 25 KB 索引）。
- **Skills 目录与格式**：`~/.claude/skills/<name>/SKILL.md` 与 `.claude/skills/<name>/SKILL.md`，支持插件打包 `.claude-plugin/plugin.json`；遵循 YAML Frontmatter + Markdown 正文，支持 `/` 手动触发或模型自动匹配。
- **MCP 配置文件与格式**：用户个人 MCP 存 `~/.claude.json`；项目共享 MCP 存项目根 `.mcp.json`，JSON 格式，顶层键 `"mcpServers"`，支持 `stdio` / `http` / `sse`。
- **命令 / 子代理目录**：自定义命令 `~/.claude/commands/*.md` 与 `.claude/commands/*.md`；自定义子代理 `~/.claude/agents/*.md` 与 `.claude/agents/*.md`。
- **官方文档**：
  - 内存与规则：https://code.claude.com/docs/en/memory
  - Skills：https://code.claude.com/docs/en/skills
  - MCP：https://code.claude.com/docs/en/mcp
  - 子代理：https://code.claude.com/docs/en/sub-agents
  - 命令：https://code.claude.com/docs/en/commands

#### 2. OpenAI Codex CLI
- **全局目录**：`~/.codex/`（可通过环境变量 `CODEX_HOME` 重定向）及标准用户目录 `~/.agents/`。
- **项目目录**：`.codex/`（仅在项目被标记为受信任时加载其 `config.toml`）及 `.agents/`。
- **规则文件**：同目录内 `AGENTS.override.md` 优先于 `AGENTS.md`（每层目录至多取一份）；自全局 → Git 根 → 当前工作目录依次向下拼接，总字节上限由 `project_doc_max_bytes` 控制（默认 32 KiB）。**不加载 `CLAUDE.md`**。
- **Skills 目录与格式**：从当前目录向上遍历至仓库根扫描 `.agents/skills/<name>/SKILL.md` 与 `.codex/skills/<name>/SKILL.md`，以及全局 `~/.agents/skills/`、`~/.codex/skills/`。遵循 `SKILL.md` 标准 Frontmatter，按需加载，CLI 中用 `$<skill-name>` 触发。
- **MCP 配置文件与格式**：`~/.codex/config.toml` 与 `.codex/config.toml`，**TOML 格式**，节名 `[mcp_servers.<name>]`，支持 `url`（HTTP）或 `command` + `args`（Stdio），附 `env` / `http_headers` / `enabled_tools` / `enabled` 等字段。
- **命令 / 子代理目录**：自定义提示词 `~/.codex/prompts/*.md`（及 `.codex/prompts/`，调用为 `/prompts:<name>`，新版已标记弃用并转向 Skills）；子代理 `~/.codex/agents/*.toml` 与 `.codex/agents/*.toml`（**TOML 格式**，含 `name`、`description`、`model`、`model_reasoning_effort`、`sandbox_mode`、`developer_instructions`）。
- **官方文档**：
  - 官网入口：https://developers.openai.com/codex （子页路径含 `AGENTS.md` / `Skills` / `MCP` / `config.toml` / `Subagents`，对应参考：https://learn.chatgpt.com/docs/agent-configuration/agents-md 、https://learn.chatgpt.com/docs/build-skills 、https://learn.chatgpt.com/docs/mcp-server 、https://learn.chatgpt.com/docs/config-file/config-reference 、https://learn.chatgpt.com/docs/agent-configuration/subagents ）

#### 3. Gemini CLI（Google 独立终端 CLI）
- **全局目录**：`~/.gemini/`。
- **项目目录**：`.gemini/` 及标准 `.agents/`。
- **规则文件**：默认加载 `~/.gemini/GEMINI.md`、自当前目录向上至 `.git` 根的 `GEMINI.md` 及子目录上下文。可通过 `settings.json` 的 `"context": { "fileName": ["AGENTS.md", "GEMINI.md"] }` 原生开启 `AGENTS.md` 读取。
- **Skills 目录与格式**：`~/.gemini/skills/<name>/SKILL.md`、`~/.agents/skills/<name>/SKILL.md`、`.gemini/skills/<name>/SKILL.md`、`.agents/skills/<name>/SKILL.md`；遵循 `SKILL.md` 规范，渐进式加载。
- **MCP 配置文件与格式**：`~/.gemini/settings.json` 与 `.gemini/settings.json`，JSON 格式，顶层键 `"mcpServers"`。
- **命令 / 子代理目录**：自定义命令 `~/.gemini/commands/` 与 `.gemini/commands/`（TOML 定义）；`.gemini/agents/` 用于自定义子代理（细节配置字段 `未核实`）。
- **官方文档**：
  - 官网与仓库：https://geminicli.com/docs/ 、https://github.com/google-gemini/gemini-cli

#### 4. Antigravity（Google IDE / Desktop / CLI `agy`）
- **全局目录**：`~/.gemini/` 与 `~/.gemini/antigravity/`（注：部分桌面/本地包装环境亦见 `~/.gemini/config/` 子路径，属定制或旧迁移路径）。
- **项目目录**：`.agents/`。
- **规则文件**：`~/.gemini/GEMINI.md` / `~/.gemini/AGENTS.md`、项目根 `GEMINI.md` / `AGENTS.md` 与 `.agents/rules/*.md`（支持常驻与按需触发）。
- **Skills 目录与格式**：`~/.gemini/antigravity/skills/<name>/SKILL.md`、`~/.agents/skills/<name>/SKILL.md` 及项目级 `.agents/skills/<name>/SKILL.md`；按 `SKILL.md` 规范一层深扫描，支持渐进式披露。
- **MCP 配置文件与格式**：`~/.gemini/antigravity/mcp_config.json`（及 `~/.gemini/config/mcp_config.json`），JSON 格式，顶层键 `"mcpServers"`；项目级 `.agents/mcp_config.json` 支持状态在不同版本中存在差异，标 `未核实`。
- **命令 / 子代理目录**：工作流目录 `.agents/workflows/`；支持子代理编排，但全局/项目独立子代理配置目录结构 `未核实`。
- **官方文档**：
  - 官网文档：https://antigravity.google/docs （具体子路径以官方导航为准）

#### 5. Cursor
- **全局目录**：`~/.cursor/`（部分个人规则亦存在编辑器全局设置存储中）。
- **项目目录**：`.cursor/`。
- **规则文件**：`.cursor/rules/*.mdc`（**强制 `.mdc` 扩展名**，YAML Frontmatter 支持 `alwaysApply`、`globs`、`description`；纯 `.md` 在该目录下会被规则引擎忽略）、项目根 `AGENTS.md`（纯文本常驻）、旧版 `.cursorrules`；全局目录 `~/.cursor/rules/` 亦见文档支持。
- **Skills 目录与格式**：`~/.cursor/skills/<name>/SKILL.md` 与 `.cursor/skills/<name>/SKILL.md`（兼容通用 `.agents/skills/`），遵循 `SKILL.md` 规范，支持 `/` 菜单触发或模型自动匹配。
- **MCP 配置文件与格式**：`~/.cursor/mcp.json` 与 `.cursor/mcp.json`，JSON 格式，顶层键 `"mcpServers"`，支持动态按需加载工具 Schema。
- **命令 / 子代理目录**：旧版 `.cursor/commands` **已被官方正式并入 Skills**；自定义子代理位于 `~/.cursor/agents/` 与 `.cursor/agents/`（Markdown 文件定义独立提示词、工具限制与模型）。
- **官方文档**：
  - 文档入口：https://cursor.com/docs （Context / Rules / Skills / Subagents / MCP 章节）

#### 6. GitHub Copilot（VS Code / IDE 与 Copilot CLI）
- **全局目录**：Copilot CLI 为 `~/.copilot/`（可通过 `COPILOT_HOME` 环境变量重定向）及 `~/.agents/`；IDE 侧依赖宿主（VS Code User Profile）。
- **项目目录**：`.github/`、`.vscode/`、`.agents/`。
- **规则文件**：`.github/copilot-instructions.md`（仓库全局常驻）、`.github/instructions/**/*.instructions.md`（YAML Frontmatter `applyTo` glob 路径匹配）、项目根 `AGENTS.md`（Copilot Coding Agent 原生支持，亦兼容 `CLAUDE.md` / `GEMINI.md`）；Copilot CLI 全局 `~/.copilot/copilot-instructions.md`。
- **Skills 目录与格式**：`.github/skills/<name>/SKILL.md`、`.agents/skills/` 及 CLI 全局 `~/.copilot/skills/`、`~/.agents/skills/`；遵循 Agent Skills 规范，动态加载。
- **MCP 配置文件与格式**：Copilot CLI 全局 `~/.copilot/mcp-config.json`（JSON `mcpServers`），项目级 `.mcp.json` 或 `.github/mcp.json`；VS Code Copilot 工作区用 `.vscode/mcp.json`（注：VS Code 传统 `mcp.json` 顶层键为 `servers`，Copilot CLI 文档亦记载 `mcpServers`，跨端使用时需注意键名差异）。
- **命令 / 子代理目录**：自定义 Agent 位于 `.github/agents/*.agent.md` 及 CLI 全局 `~/.copilot/agents/`（YAML Frontmatter + Markdown 人设与工具权限约束）；独立自定义 slash command 目录已并入 Skills 与 `.github/prompts/*.prompt.md`。
- **官方文档**：
  - 自定义指令：https://docs.github.com/en/copilot/how-tos/configure-custom-instructions
  - Agents 概念：https://docs.github.com/en/copilot/concepts/agents

#### 7. Windsurf（Codeium / Devin Desktop 集成）
- **全局目录**：`~/.codeium/windsurf/`。
- **项目目录**：`.windsurf/`（向 Devin 过渡环境中同时兼容 `.devin/rules/`）。
- **规则文件**：全局 `~/.codeium/windsurf/memories/global_rules.md`；项目 `.windsurf/rules/*.md`（Frontmatter 激活模式：`always_on`、`glob`、`model_decision`、`manual`）、旧版 `.windsurfrules`、标准 `AGENTS.md`（支持根目录常驻与子目录就近覆盖）。
- **Skills 目录与格式**：`~/.codeium/windsurf/skills/` 与 `.windsurf/skills/`（包含 `SKILL.md`）。
- **MCP 配置文件与格式**：全局 `~/.codeium/windsurf/mcp_config.json`，JSON 格式 `mcpServers`，支持 `${env:VAR_NAME}` 插值与 `stdio` / `http` / `sse`；项目级独立 MCP 配置文件是否存在或稳定加载 `未核实`。
- **命令 / 子代理目录**：工作流（Slash 触发）位于 `.windsurf/workflows/*.md`；独立自定义子代理文件目录 `未核实`。
- **官方文档**：
  - 记忆与规则：https://docs.windsurf.com/windsurf/cascade/memories
  - MCP：https://docs.windsurf.com/windsurf/cascade/mcp
  - 工作流：https://docs.windsurf.com/windsurf/cascade/workflows

#### 8. Cline
- **全局目录**：`~/.cline/`，同时为兼容跨平台同步读取 `~/Documents/Cline/`（Windows 为 `Documents\Cline`）。
- **项目目录**：`.cline/` 与 `.clinerules/`。
- **规则文件**：全局 `~/.cline/rules/`、`~/Documents/Cline/Rules/`；项目 `.clinerules/`（目录内多个 `.md`）与 `.cline/rules/`；Cline 启动时将其注入系统提示。对根目录 `AGENTS.md` 的自动读取与否在不同版本间有变化，此处标 `未核实`。
- **Skills 目录与格式**：`~/.cline/skills/<name>/SKILL.md` 与 `.cline/skills/<name>/SKILL.md`，支持渐进式加载与 `/<skill-name>` 调用。
- **MCP 配置文件与格式**：`~/.cline/data/settings/cline_mcp_settings.json`（可通过 `CLINE_MCP_SETTINGS_PATH` 环境变量覆盖），JSON 格式，顶层键 `"mcpServers"`；另有兼容目录 `~/Documents/Cline/MCP/`。项目级独立 `.cline/mcp.json` 是否受支持 `未核实`。
- **命令 / 子代理目录**：工作流 `~/.cline/workflows/` 与 `.cline/workflows/`（亦支持 `~/Documents/Cline/Workflows/`），供 `/` 调用多步脚本提示；独立 Hooks 目录 `~/.cline/hooks/`；无独立自定义子代理目录。
- **官方文档**：
  - 规则：https://docs.cline.bot/configurations/rules
  - Skills：https://docs.cline.bot/configurations/skills
  - MCP：https://docs.cline.bot/configurations/mcp

#### 9. Roo Code
- **全局目录**：`~/.roo/`（Windows `%USERPROFILE%\.roo\`）。
- **项目目录**：`.roo/`。
- **规则文件**：全局 `~/.roo/rules/` 与按模式隔离的 `~/.roo/rules-{modeSlug}/`（如 `rules-code/`）；项目 `.roo/rules/`、`.roo/rules-{modeSlug}/`，以及目录为空时回退的 `.roorules`；支持递归读取目录内 Markdown 文件。
- **Skills 目录与格式**：`~/.roo/skills/<name>/SKILL.md` 与 `.roo/skills/<name>/SKILL.md`。
- **MCP 配置文件与格式**：项目级 `.roo/mcp.json`（JSON 格式 `mcpServers`，同名服务优先级高于全局）；全局 MCP 配置由扩展设置界面及 VS Code 扩展存储管理，固定文件绝对路径随宿主变化，部分 `未核实`。
- **命令 / 子代理目录**：斜杠命令 `~/.roo/commands/*.md` 与 `.roo/commands/*.md`；自定义模式/角色（Custom Modes，相当于子角色与权限边界）定义于 `.roomodes`（JSON 或 YAML，配置 `roleDefinition`、`groups` 工具权限等）。
- **官方文档**：
  - 官网入口：https://docs.roocode.com/ （自定义指令：`features/custom-instructions`、Skills：`features/skills`、MCP：`features/mcp`）

#### 10. OpenCode（`opencode`）
- **全局目录**：`$XDG_CONFIG_HOME/opencode/`（默认 `~/.config/opencode/`）。
- **项目目录**：`.opencode/` 及项目根 `opencode.json` / `opencode.jsonc`。
- **规则文件**：`~/.config/opencode/AGENTS.md`、项目 `AGENTS.md`（不存在 `AGENTS.md` 时回退 `CLAUDE.md`），并在运行中支持文件变更热加载；亦可在 `opencode.json(c)` 中通过 `"instructions": [...]` 显式追加文件路径/glob。
- **Skills 目录与格式**：`~/.config/opencode/skills/<name>/SKILL.md`、`.opencode/skills/<name>/SKILL.md`，并兼容 `.claude/skills/` 与 `.agents/skills/`。
- **MCP 配置文件与格式**：统一写于 `~/.config/opencode/opencode.json(c)` 与项目 `./opencode.json(c)` / `.opencode/opencode.json(c)`；**JSON/JSONC 格式**，在 v2 配置结构下放在 `"mcp": { "servers": { ... } }`（或旧版 `"mcp"`）下，本地命令为字符串数组 `"command": ["npx", "-y", "..."]`。
- **命令 / 子代理目录**：自定义命令 `~/.config/opencode/commands/*.md` 与 `.opencode/commands/*.md`（支持嵌套目录如 `/team/review`）；自定义子代理 `~/.config/opencode/agents/<name>.md` 与 `.opencode/agents/<name>.md`（Frontmatter 指定 `description`、`mode: subagent`、`model`、`permissions`）。
- **官方文档**：
  - 指令/规则：https://opencode.ai/docs/instructions
  - Skills：https://opencode.ai/docs/skills
  - 命令：https://opencode.ai/docs/commands
  - Agents：https://opencode.ai/docs/agents
  - MCP：https://opencode.ai/docs/mcp-servers

#### 11. WorkBuddy Code（腾讯云 WorkBuddy / CodeBuddy Code 体系）
- **说明**：WorkBuddy Code 源自腾讯云 CodeBuddy / CodeBuddy Code 并演进为 WorkBuddy 工作区；官方文档与 CLI 仍以 `.codebuddy` 为主配置前缀（`~/.workbuddy` 与 `~/.codebuddy` 在不同发行版之间的符号链接/切换细节部分 `未核实`）。
- **全局目录**：`~/.codebuddy/`（支持环境变量 `CODEBUDDY_CONFIG_DIR` 覆盖）。
- **项目目录**：`.codebuddy/`。
- **规则文件**：`~/.codebuddy/rules/`、`.codebuddy/rules/`（Frontmatter 支持 `alwaysApply: true`、Agent Requested、Manual `@` 引用），以及 `CODEBUDDY.md` / `.codebuddy/CODEBUDDY.md` / `AGENTS.md`。
- **Skills 目录与格式**：`~/.codebuddy/skills/<name>/SKILL.md` 与 `.codebuddy/skills/<name>/SKILL.md`（YAML Frontmatter 含 `name`、`description`、`user-invocable` 及工具权限等）。
- **MCP 配置文件与格式**：`~/.codebuddy/.mcp.json`（`user` 作用域）、`.codebuddy/mcp.json` 或项目根 `.mcp.json`（`project` 作用域），JSON 格式 `mcpServers`，支持 `stdio` / `sse` / `http`。
- **命令 / 子代理目录**：自定义子代理位于 `.codebuddy/agents/`（全局 `~/.codebuddy/agents/` 是否自动扫描及独立自定义命令目录格式 `未核实`）。
- **官方文档**：
  - 产品官网：https://www.workbuddy.ai/
  - 腾讯云产品文档入口：https://intl.cloud.tencent.com/document/product/1703

#### 12. Qwen Code（阿里巴巴）
- **全局目录**：`~/.qwen/`。
- **项目目录**：`.qwen/`。
- **规则文件**：项目根 `QWEN.md`（`/init` 可自动生成）与 `AGENTS.md`（跨工具原生兼容），配套 `.qwenignore` 排除索引文件；全局 `~/.qwen/QWEN.md` 是否默认加载 `未核实`。
- **Skills 目录与格式**：`~/.qwen/skills/<name>/SKILL.md` 与 `.qwen/skills/<name>/SKILL.md`；启动只读 `name` + `description`，支持 `/skills` 面板或 `/<skill-name>`（含命名空间如 `/rust:pdf`）调用，支持 `/learn` 从文档提炼 Skill。
- **MCP 配置文件与格式**：`~/.qwen/settings.json` 与 `.qwen/settings.json`，JSON 格式，顶层键 `"mcpServers"`；支持 `qwen mcp add` CLI 管理与 `/mcp auth` OAuth。
- **命令 / 子代理目录**：自定义子代理 `~/.qwen/agents/` 与 `.qwen/agents/`（支持 `/agents create`）；是否有独立非 Skill 自定义命令目录 `未核实`。
- **官方文档**：
  - 官方文档站点：https://qwenlm.github.io/qwen-code-docs/
  - 官方仓库：https://github.com/QwenLM/qwen-code

#### 13. Kimi CLI / Kimi Code CLI（Moonshot AI）
- **说明**：早期 Python 版 `MoonshotAI/kimi-cli` 已归档，当前官方主推重写后的 **Kimi Code CLI**（`MoonshotAI/kimi-code`），首次启动可从 `~/.kimi/` 自动迁移配置。
- **全局目录**：`~/.kimi/`（旧）与 `~/.kimi-code/`（新）。
- **项目目录**：`.kimi-code/`（及项目根 `AGENTS.md`、`.mcp.json`）。
- **规则文件**：`~/.kimi/AGENTS.md` 与项目根 `AGENTS.md`（可通过 `/init` 生成）。
- **Skills 目录与格式**：用户级 `~/.kimi/skills/` 与标准 `~/.config/agents/skills/`（`SKILL.md` 带 YAML Frontmatter，支持 `${KIMI_SKILL_DIR}` 变量引用同目录脚本/参考文件）；优先级为 `Project > User > Extra > Built-in`；项目级精确子目录名（`.kimi-code/skills/` vs `.agents/skills/`）在归档迁移文档中未全部展开，标 `未核实`。
- **MCP 配置文件与格式**：用户级 `~/.kimi/mcp.json` 或 `~/.kimi-code/mcp.json`，项目级 `.kimi-code/mcp.json` 或 `.mcp.json`，JSON 格式 `mcpServers`（支持 `stdio`/`http`/`sse`，TUI 内 `/mcp-config` 可编辑）；主配置另有 `~/.kimi/config.toml` / `~/.kimi-code/config.toml`。
- **命令 / 子代理目录**：内置 `coder`、`explore`、`plan` 子代理与内置 `/` 控制命令；用户自定义命令/子代理文件目录位置 `未核实`。
- **官方文档**：
  - Kimi Code 文档：https://www.kimi.com/coding/docs
  - 仓库与旧版存档：https://github.com/MoonshotAI/kimi-code 、https://moonshotai.github.io/kimi-cli

#### 14. Aider
- **全局目录**：无独立配置目录，全局配置直接放用户主目录 `~/.aider.conf.yml`。
- **项目目录**：无 `.aider/` 约定配置目录（仅仓库根 `.aider.conf.yml` 与 `.aiderignore` / `.aider.model.settings.yml` 等）。
- **规则文件**：无隐式自动加载规则文件；官方推荐编写 `CONVENTIONS.md` 或 `AGENTS.md`，并通过命令行 `aider --read AGENTS.md` 或 `.aider.conf.yml` 中的 `read: [AGENTS.md]` 显式以只读方式注入会话。
- **Skills 目录与格式**：**无原生支持**（仅社区索引模板）。
- **MCP 配置文件与格式**：**无原生支持**（社区通过 `aider-mcp-server` 包装 Aider 或 `mcpm-aider` 外部桥接）。
- **命令 / 子代理目录**：仅内置交互式 `/` 命令（`/add`、`/read-only`、`/architect`、`/ask`、`/commit` 等），无文件化自定义命令或子代理目录。
- **官方文档**：
  - 配置文档：https://aider.chat/docs/config/aider_conf.html
  - 规范文件用法：https://aider.chat/docs/usage/conventions.html

#### 15. Continue（Continue.dev）
- **全局目录**：`~/.continue/`（Windows `%USERPROFILE%\.continue\`）。
- **项目目录**：`.continue/`。
- **规则文件**：`~/.continue/rules/` 与 `.continue/rules/`（Markdown/规则块，作用于 Agent/Chat/Edit 模式），也可在 `config.yaml` 中通过 `rules:` 引用本地或 Continue Hub 规则。
- **Skills 目录与格式**：官方以 Rules + Prompts + Hub Blocks 为核心；部分新版/社区用法支持 `.continue/skills/<name>/SKILL.md`，但其正式加载优先级与全局路径在官方文档中尚不够明确，标 `未核实`。
- **MCP 配置文件与格式**：主配置 `~/.continue/config.yaml`（`config.json` 已废弃）中声明 `mcpServers:` 列表，或项目内 `.continue/mcpServers/*.yaml`（**YAML 格式**），仅在 Agent 模式下生效。
- **命令 / 子代理目录**：自定义提示词/斜杠命令放 `.continue/prompts/`（Markdown 设置 `invokable: true` 即成 `/` 命令）；自定义助手配置于 `config.yaml` 或 `.continue/assistants/`。
- **官方文档**：
  - 文档入口：https://docs.continue.dev/ （含 `config.yaml`、`.continue/rules`、`.continue/prompts`、`.continue/mcpServers`）

#### 16. Zed（Zed Agent）
- **全局目录**：`~/.config/zed/`（Windows `%APPDATA%\Zed`）与标准技能目录 `~/.agents/`。
- **项目目录**：`.agents/`（MCP 或编辑器项目配置另可使用 `.zed/settings.json`，但项目级 `context_servers` 细节 `未核实`）。
- **规则文件**：全局个人指令 `~/.config/zed/AGENTS.md`；项目按固定优先级**取首个命中文件**：`.rules` → `.cursorrules` / `.windsurfrules` / `.clinerules` → `.github/copilot-instructions.md` → `AGENT.md` / `AGENTS.md` / `CLAUDE.md` / `GEMINI.md`。
- **Skills 目录与格式**：全局 `~/.agents/skills/<name>/SKILL.md`、项目 `.agents/skills/<name>/SKILL.md`，由内置 Skills Manager（`ctrl-alt-l`）管理，并可在面板中使用 `/` 触发。
- **MCP 配置文件与格式**：`~/.config/zed/settings.json`，JSON 格式，使用 **`"context_servers"`** 键（而非 `"mcpServers"`）定义 MCP 进程或扩展。
- **命令 / 子代理目录**：Agent 面板支持 `/` 调用内置命令（如 `/create-skill`）或已安装 Skills；支持在线程中派生子代理，但独立文件化自定义命令/子代理目录 `未核实`。
- **官方文档**：
  - 指令：https://zed.dev/docs/ai/instructions
  - Skills：https://zed.dev/docs/ai/skills
  - MCP：https://zed.dev/docs/ai/mcp
  - Agent 面板：https://zed.dev/docs/ai/agent-panel

---

## 4. 跨产品核心差异归纳

1. **规则加载语义分四大流派**：
   - **拼接流**（Codex、Gemini CLI）：从全局到工作目录全部串联注入，需警惕截断上限（Codex 32 KiB 链式上限；Antigravity 单文件 24 KB 警告）。
   - **排他/回退流**（Zed、Claude Code 默认、OpenCode、Roo Code）：例如 Zed 命中 `.rules` 就不再看 `AGENTS.md`；OpenCode 命中 `AGENTS.md` 就不再回退 `CLAUDE.md`；Claude Code 默认有 `CLAUDE.md` 时忽略 `AGENTS.md`；Codex 同目录有 `AGENTS.override.md` 时忽略 `AGENTS.md`。
   - **条件触发流**（Cursor `.mdc` `alwaysApply`/`globs`、Claude `.claude/rules/*.md` `paths:`、Copilot `applyTo:`、Windsurf `always_on`/`glob`/`model_decision`）：不同产品对 Frontmatter 键名不互通。
   - **显式声明流**（Aider `read:`、OpenCode `instructions:` 数组）：不扫描约定文件，必须写入主配置文件。
2. **Skills 优先级方向存在反转**：
   - 多数产品（Codex、OpenCode、Kimi、Gemini CLI）遵循**项目级覆盖用户级**（`Project > User`）；
   - **Claude Code** 在当前实测中为**用户级优先于项目级**（DevPulse [`discovery_cache.rs`](../crates/devpulse-runner/src/agents/discovery_cache.rs#L1040) 已专门为此做分支排序）。
3. **MCP 配置与 DevPulse 安全红线**：
   - 存在 5 种配置载体：标准 JSON `mcpServers`、VS Code `.vscode/mcp.json` (`servers`)、OpenCode JSONC (`mcp.servers` + 数组 `command`)、Zed JSON (`context_servers`)、Codex TOML (`[mcp_servers.*]`)、Continue YAML (`mcpServers`)。
   - 不少原生配置文件允许直接写明文 `env` 或 `headers` 或 URL 查询参数，DevPulse 必须坚持 **Parse-Time 强脱敏 + 不写原生配置文件**（密钥只进系统凭据库或操作系统环境变量）。
4. **Commands / Workflows / Modes / Subagents 高度碎片化**：
   - 跨产品复用价值最高的是 **Rules（Markdown）**、**Skills（`SKILL.md` 目录）** 与 **MCP（传输描述）**；Commands 与 Subagents 因 Frontmatter、模型字段、工具权限语法各异，现阶段不宜作为共享中心强制跨 Agent 渲染的通用格式。

---

## 5. DevPulse 共享中心适配设计

### 5.1 现状与缺口诊断

对照当前仓库实现：
- `devpulse-runner` 已内置 21 个 Agent（[`BUILTIN_AGENTS`](../crates/devpulse-runner/src/agents/mod.rs#L241)），覆盖原生驱动 + ACP 统一驱动，但：
  1. [`store_pkg.rs`](../crates/devpulse-core/src/store_pkg.rs#L11) 仍硬编码 `AGENTS = ["claude", "codex", "gemini"]`；
  2. [`discovery_cache.rs`](../crates/devpulse-runner/src/agents/discovery_cache.rs)（`global_watch_paths` / 规则 / Skills 扫描）、[`mod.rs`](../crates/devpulse-runner/src/agents/mod.rs#L589)（`resolve_actual_native_rule_paths`）与 [`mcp_merge.rs`](../crates/devpulse-runner/src/agents/mcp_merge.rs#L1073)（`discover_native_mcps_layered`）三处各自维护一份 `match agent_id`；
  3. 实际未覆盖 Copilot（`.github/skills`、`~/.copilot/`）、Cline（`~/.cline/`、`~/Documents/Cline/`）、Roo Code（`~/.roo/`、`.roo/`）、Qwen Code（`~/.qwen/`、`.qwen/`）、Kimi Code（`~/.kimi/`、`~/.kimi-code/`）、Aider（`.aider.conf.yml`）、Windsurf / Continue / Zed 等，且 Gemini CLI（`~/.gemini/`）与 Antigravity（`~/.gemini/antigravity/` + `.agents/`）在现有代码里合写成了 `~/.gemini/config/`；
  4. [`docs/plan-team-store.md`](plan-team-store.md) 第 6 节仅设计了 3 家的原生写入路径，其余全部停留在“不支持”。

### 5.2 总体原则：声明式映射表驱动（新产品加一行映射即可）

把“路径发现、安装渲染、冲突扫描”从分散的 `match agent_id` 收敛为 `devpulse-core`（或共用契约模块）中一张静态可扩的 **`AgentConfigLayout` 描述表**（自定义 Agent 可在 `agent_configs` 中复用或指定模板 ID）：

```rust
pub struct AgentConfigLayout {
    pub id: &'static str,
    /// 全局目录环境变量覆盖（如 "CODEX_HOME" / "CLAUDE_CONFIG_DIR" / "COPILOT_HOME" / "CODEBUDDY_CONFIG_DIR"）
    pub home_env: Option<&'static str>,
    /// 全局基础目录（相对 $HOME，如 ".codex" / ".claude" / ".config/opencode"）
    pub global_dir: &'static str,
    /// 规则加载策略与路径清单（按优先级排列，含标准 AGENTS.md 与专属路径）
    pub rule_load_mode: RuleLoadMode,          // LayeredConcat | Fallback | FirstMatch | ExplicitReadOnly
    pub global_rule_files: &'static [&'static str],
    pub global_rule_dirs: &'static [(&'static str, &'static str)], // (dir, ext)
    pub project_rule_files: &'static [&'static str],
    pub project_rule_dirs: &'static [(&'static str, &'static str)],
    pub rule_bytes_cap: Option<usize>,         // 如 Codex 32 KiB、Antigravity 24 KiB
    /// Skills 扫描与优先级方向（通用标准 .agents/skills 自动纳入优先或并列候选）
    pub user_first_skills: bool,               // 仅 Claude = true；其余 false（项目优先）
    pub supports_standard_agents_skills: bool, // 是否原生读取 .agents/skills 与 ~/.agents/skills
    pub global_skill_dirs: &'static [&'static str],
    pub project_skill_dirs: &'static [&'static str],
    /// MCP 读取源与格式（全部 Parse-Time 强脱敏）
    pub mcp_sources: &'static [McpSourceSpec], // (scope, rel_path, McpConfigFormat)
    /// 共享中心安装渲染策略
    pub rule_install: RuleInstallTarget,       // DedicatedDir(...) | MarkedFile(...) | SessionInjectOnly
    pub skill_install: SkillInstallTarget,     // StandardAgentsDir | DedicatedDir(...) | SessionWorkspaceOnly
}
```

> 效果：以后接入新产品（如 Windsurf、Roo Code、Qwen Code、Kimi Code 等），**只需在静态表 `AGENT_CONFIG_LAYOUTS` 中追加一条记录**，发现层、指纹缓存、渲染预览、卸载校验和冲突扫描全部自动生效，无需再改 4 处 `match` 代码。

### 5.3 通用发现层设计（标准路径优先 + 映射表可扩展）

1. **两阶段合并发现**：
   - **第一阶段（标准基准层）**：无论目标 Agent 是谁，先检测开放标准位置（`AGENTS.md`、`~/.agents/skills/`、`.agents/skills/`、`.mcp.json`）的元数据与指纹；
   - **第二阶段（映射表特化层）**：按 `AgentConfigLayout` 的 `rule_load_mode` 与各家专属路径，精确判定**哪些文件真正被该 Agent 加载**（例如：若项目同时存在 `.rules` 与 `AGENTS.md`，Zed 仅标记 `.rules` 为 `actually_loaded = true`，而把 `AGENTS.md` 标为被遮蔽；若项目同时存在 `CLAUDE.md` 与 `AGENTS.md`，Claude 默认仅标 `CLAUDE.md`）。
2. **MCP 多方言 Parse-Time 统一解析器**：
   - 在现有 `parse_codex_config_toml_mcp` 与 `parse_json_mcp_servers` 基础上，抽离 `McpConfigFormat` 枚举：
     - `JsonKey("mcpServers")`（Claude、Gemini、Antigravity、Cursor、Copilot CLI、Windsurf、Cline、Roo Code、WorkBuddy、Qwen、Kimi）
     - `JsonKey("servers")`（VS Code `.vscode/mcp.json`）
     - `JsonKey("mcp.servers")`（OpenCode `opencode.json(c)`，同时兼容 `"mcp"` 与数组 `command`）
     - `JsonKey("context_servers")`（Zed `settings.json`）
     - `TomlTable("mcp_servers")`（Codex `config.toml`）
     - `YamlList("mcpServers")`（Continue `config.yaml` / `.continue/mcpServers/*.yaml`）
   - 所有解析器共享同一条红线：**只读结构与变量键名，丢弃所有值、查询串、userinfo 与请求头值**。
3. **环境变量与跨平台兼容**：
   - `home_env` 优先于 `global_dir`（`CODEX_HOME`、`CLAUDE_CONFIG_DIR`、`COPILOT_HOME`、`CODEBUDDY_CONFIG_DIR`、`CLINE_MCP_SETTINGS_PATH`、`XDG_CONFIG_HOME`），Cline 兼容附加 `~/Documents/Cline/`。

### 5.4 安装渲染映射设计（共享中心 → 多 Agent）

为彻底打破 `store_pkg::AGENTS = ["claude", "codex", "gemini"]` 的限制：

1. **包规范解耦**：
   - 条目包内的 `agents` 字段改为声明“作者测试/推荐的适用 Agent ID 列表”（允许任意注册表 ID 或 `"all"` 通配）；
   - 安装时，桌面端根据目标 Agent 在 `AgentConfigLayout` 中的 `rule_install` / `skill_install` 能力自动选择“原生文件落盘”或“会话期动态注入”，**不再因为条目只写了三家而拒绝其他已启用 Agent 使用**。
2. **通用规则渲染矩阵（按 `RuleInstallTarget` 三选一）**：
   | 渲染策略 | 适用产品 | 写入目标 | 边界与防污染 |
   | --- | --- | --- | --- |
   | **独立规则文件**（首选，零侵入用户文件） | Claude Code、Cursor（自动加 `.mdc` + `alwaysApply: true` 头）、Windsurf（加 `always_on` 头）、Cline、Roo Code、WorkBuddy/CodeBuddy、Continue | `<global_dir>/rules/devpulse-<slug>.md(c)` | 不碰用户已有规则；卸载直接删除哈希一致的文件 |
   | **共享文件标记段**（`<!-- devpulse-store:begin/end -->`） | Codex、Gemini CLI、Antigravity、OpenCode、Zed、Kimi Code、Qwen Code | `<global_dir>/AGENTS.md` 或 `GEMINI.md`（按各家真实加载文件） | 严格原子写、标记外逐字节不变；Codex 若存在 `AGENTS.override.md` 则写入前预警 |
   | **仅会话注入**（不写本机文件） | Aider（无自动加载机制）、Grok、其他无原生规则目录的 ACP/自定义 Agent | 由 DevPulse 派活引擎作为项目/全局规则随会话注入（P4 层） | 明确提示“仅在 DevPulse 内派活生效，终端直接运行不生效” |
3. **项目专属规则**：维持 [`plan-team-store.md`](plan-team-store.md#L273) 定案——**不写仓库工作树**（防止弄脏 worktree 或误提交泄露项目私密规则），统一走派活会话注入并参与去重。
4. **Skills 安装去重映射（标准目录优先）**：
   - 只要目标 Agent 集合里包含支持 `~/.agents/skills/`（用户级通用）或工作区 `.agents/skills/`（项目专属）的产品（Codex、Gemini CLI、Antigravity、Copilot、OpenCode、Cursor、Kimi、Zed），**只落盘一份**到 `~/.agents/skills/<slug>/`（或任务隔离工作区的 `.agents/skills/<slug>/` + `.git/info/exclude`），避免同一技能在多个点目录下复制 N 份；
   - 仅当选定了不加载 `~/.agents/skills/` 的目标 Agent（如 Claude Code、Windsurf、Cline、Roo Code、Qwen Code、WorkBuddy）时，才额外向其 `skill_install` 专属目录写一份，并在 `store_install_files` 记录全部写入路径以便统一升级和卸载；
   - 保留现有强安全门禁：去可执行位、安装前禁止运行任何脚本、强制校验 `digest` 一致与 `SKILL.md` Frontmatter 合法性。
5. **MCP 渲染映射（连接器优先 + 可选只读导出）**：
   - **默认不写回原生 MCP 配置**：按 [`plan-team-store.md`](plan-team-store.md#L303)，共享中心 MCP 条目在本机安装为 DevPulse 自定义连接器（`ConnectorConfig` + 多变量 `env_bindings`），由 `mcp_merge.rs` 在派活时经本机回环按需挂载，密钥只存系统凭据库或操作系统环境变量；
   - **可选“导出片段”给终端用户**：当用户需要在 IDE/终端直接运行而脱离 DevPulse 时，根据目标 `McpConfigFormat` 渲染预览片段（如标准 `.mcp.json`、Codex TOML、OpenCode JSONC、Zed `context_servers`），**值位一律渲染为 `${VAR_NAME}` 占位符，绝不输出明文密钥**。

### 5.5 冲突扫描范围扩展设计

在现有 [`conflicts.rs`](../crates/devpulse-runner/src/agents/conflicts.rs) 的 6 种冲突（`rule_slot`、`rule_duplicate`、`skill_shadowed`、`mcp_shadowed`、`mcp_same_target`、`mcp_devpulse_name`）基础上，随映射表扩展至全产品与跨标准目录：

1. **白名单指纹扩容**：`compute_watch_fingerprint` 遍历全部已启用 Agent 的 `AgentConfigLayout` 路径 + 标准路径（`AGENTS.md`、`.agents/rules`、`.agents/skills`、`.mcp.json`），保持“只 `stat` 白名单、绝不递归全仓”。
2. **新增三类跨产品高频冲突检测**：
   - **规则遮蔽冲突（`rule_shadowed`）**：
     - 项目同时存在 `AGENTS.override.md` 与 `AGENTS.md`（Codex 忽略后者）；
     - 项目同时存在 `CLAUDE.md` 与 `AGENTS.md`（Claude 默认忽略后者，建议在 `CLAUDE.md` 中 `@AGENTS.md` 或知晓仅前者生效）；
     - 项目同时存在 `.rules` / `.cursorrules` 与 `AGENTS.md`（Zed 仅取首个命中）；
     - OpenCode 同时存在 `AGENTS.md` 与 `CLAUDE.md`（仅前者生效）。
   - **标准目录与专属目录 Skill 碰撞（`skill_shadowed` 跨目录版）**：
     - 当 `.agents/skills/<name>` 与 `.codex/skills/<name>` / `.opencode/skills/<name>` / `.claude/skills/<name>` 并存时，标出实际胜出路径（特别注意 Claude 个人级胜过项目级）。
   - **大小上限与前缀税预警**：
     - Codex `AGENTS` 拼接链总和 > 32 KiB、Antigravity 单规则 > 24 KB 标出尾部截断风险；
     - 同一物理文件在多个入口（如 `AGENTS.md` 同时作为 Codex、Cursor、OpenCode 的规则）被扫描时，按规范路径去重展示并标注“跨 Agent 共用”。
3. **跨载体 MCP 碰撞检测**：
   - 统一经由 `target_key`（脱敏后的 HTTP `scheme://host[:port]/path` 或 Stdio 命令参数 SHA-256）识别“多份配置（如 `.mcp.json` + `.cursor/mcp.json` + `opencode.json` + DevPulse 连接器）指向同一上游服务”，在设置页一次提示、一键会话级停用，不碰宿主磁盘文件。

### 5.6 落地与实机验证建议

1. **P0（文档先行后的实机验证）**：在 macOS / Windows 针对已安装的真实 CLI 验证 3.1 节中标有差异或 `未核实` 的路径（优先验证 **Gemini CLI vs Antigravity** 是否共用 `~/.gemini/GEMINI.md`、`agy` 是否读取 `~/.gemini/antigravity/mcp_config.json` 与 `.agents/rules/`、以及 Claude 新版对 `AGENTS.md` 的实际加载版本阈值）。
2. **P1（配置布局表收口）**：在 `devpulse-core` 引入 `AgentConfigLayout` 静态表，替换 `store_pkg::AGENTS`、`discovery_cache.rs`、`mod.rs`、`mcp_merge.rs` 中的散落分支。
3. **P2（共享中心多 Agent 安装上线）**：依据 `AgentConfigLayout` 渲染规则与标准 `.agents/skills/`，开启“目标 Agent 自由多选 + 预览差异 + 原子写入 + 扩展冲突扫描”。

---

## 6. 官方参考资料索引

| 主题 / 产品 | 官方文档 / 仓库链接 |
| --- | --- |
| `AGENTS.md` 开放标准 | https://agents.md/ |
| Agent Skills (`SKILL.md`) 规范 | https://agent-skills.mintlify.site/specification |
| Claude Code | https://code.claude.com/docs/en/memory 、https://code.claude.com/docs/en/skills 、https://code.claude.com/docs/en/mcp 、https://code.claude.com/docs/en/sub-agents 、https://code.claude.com/docs/en/commands |
| OpenAI Codex CLI | https://developers.openai.com/codex （配套参考：https://learn.chatgpt.com/docs/agent-configuration/agents-md 、https://learn.chatgpt.com/docs/build-skills 、https://learn.chatgpt.com/docs/mcp-server 、https://learn.chatgpt.com/docs/config-file/config-reference 、https://learn.chatgpt.com/docs/agent-configuration/subagents ） |
| Gemini CLI | https://geminicli.com/docs/ 、https://github.com/google-gemini/gemini-cli |
| Google Antigravity | https://antigravity.google/docs |
| Cursor | https://cursor.com/docs |
| GitHub Copilot | https://docs.github.com/en/copilot/how-tos/configure-custom-instructions 、https://docs.github.com/en/copilot/concepts/agents |
| Windsurf | https://docs.windsurf.com/windsurf/cascade/memories 、https://docs.windsurf.com/windsurf/cascade/mcp 、https://docs.windsurf.com/windsurf/cascade/workflows |
| Cline | https://docs.cline.bot/configurations/rules 、https://docs.cline.bot/configurations/skills 、https://docs.cline.bot/configurations/mcp |
| Roo Code | https://docs.roocode.com/ |
| OpenCode | https://opencode.ai/docs/instructions 、https://opencode.ai/docs/skills 、https://opencode.ai/docs/commands 、https://opencode.ai/docs/agents 、https://opencode.ai/docs/mcp-servers |
| WorkBuddy / CodeBuddy Code | https://www.workbuddy.ai/ 、https://intl.cloud.tencent.com/document/product/1703 |
| Qwen Code | https://qwenlm.github.io/qwen-code-docs/ 、https://github.com/QwenLM/qwen-code |
| Kimi Code / Kimi CLI | https://www.kimi.com/coding/docs 、https://github.com/MoonshotAI/kimi-code 、https://moonshotai.github.io/kimi-cli |
| Aider | https://aider.chat/docs/config/aider_conf.html 、https://aider.chat/docs/usage/conventions.html |
| Continue | https://docs.continue.dev/ |
| Zed | https://zed.dev/docs/ai/instructions 、https://zed.dev/docs/ai/skills 、https://zed.dev/docs/ai/mcp 、https://zed.dev/docs/ai/agent-panel |
