---
category: decision
search_only: true
tags: ["团队共享中心", "商店模式", "规则分发", "Skills", "MCP", "角色权限", "审计日志", "跨Agent渲染"]
covers:
  - "crates/devpulse-hub/src/main.rs"
  - "crates/devpulse-hub/src/projects.rs"
  - "crates/devpulse-hub/src/upgrade.rs"
  - "crates/devpulse-hub/src/stream.rs"
  - "crates/devpulse-hub/src/replica.rs"
  - "crates/devpulse-core/src/store/migrations.rs"
  - "crates/devpulse-runner/src/agents/discovery_cache.rs"
  - "crates/devpulse-runner/src/agents/dedup.rs"
  - "crates/devpulse-runner/src/agents/mcp_merge.rs"
  - "crates/devpulse-runner/src/connectors/mod.rs"
  - "apps/desktop/src/pages/TeamPage.tsx"
  - "apps/desktop/src/pages/AgentsSection.tsx"
---
# devpulse：团队共享中心方案

> 基线：`main@e570e94`（2026-12-25，Hub Schema v5）。第 11 节的五项已按建议确认。
>
> **进度**：三层角色、移交、审计，规则、技能与 MCP 模板的上架、作用域、发版、推荐、下架，以及本机导入、上架差异预览、两端安全扫描、版本历史与回滚已实现（Hub Schema v7）。安装、更新提示与钉版本已实现，项目目录写入、凭据及历史以[实际安装说明](store-install.md)为准。各产品目录尚未逐一实机验证。实际的 MCP 清单不含 `readonly`，另有 `headers`（只存名称）；安全扫描规则见 `crates/devpulse-core/src/store_scan.rs`。

## 1. 结论

团队共享中心是一个团队内的商店：成员上传规则（Rules）、技能（Skills）和 MCP 配置，其他人自己挑、自己装。

| 问题 | 决定 |
| --- | --- |
| 会不会自动装 | 不会。加入团队、管理员推荐、新版本发布都不触发安装 |
| 怎么更新 | 只提示，由用户点「更新」；可以钉住某个版本，钉住后不再提示 |
| 装之前能看到什么 | 将写入的每个文件与差异、脚本清单、MCP 命令和所需变量名 |
| 密钥放哪 | 只在本机填写和保存，Hub 只存变量名 |
| 谁能上传 | 所有成员权利相同，条目署上传者的名字 |
| 上架范围 | 上传时选「通用」或「项目专属」；专属条目只有该项目成员能看到 |
| 管理员能做什么 | 推荐、下架；**不能修改别人的内容** |
| 角色 | 超级管理员（唯一，可移交）、管理员（多个）、成员 |
| 怎么适配不同 Agent | 同一份规则，分别渲染成 Claude、Codex、Gemini 各自读取的文件 |

**不做**：强制安装、付费或跨团队市场、评分评论、上传即自动执行、从公网市场抓取。

### 1.1 与共享知识库的分工

Hub 里已有团队共享知识库（`hub_kb_entries`，本机表现为 `@team`）。两者都能放规则，但用途不同：

| | 共享知识库 `@team` | 共享中心 |
| --- | --- | --- |
| 性质 | 团队公共事实与规范 | 个人可选的工具和习惯 |
| 生效 | 同步后按现有策略参与派活 | 用户安装后才生效 |
| 适合 | 必须遵守的编码规范、接口约定 | 提交信息风格、审查技能、数据库 MCP |

所有人都必须遵守的内容继续放知识库。不自动迁移，也不双向同步；需要时由用户手动「从知识库另存上架」。

## 2. 用户怎么用

入口在「团队」页新增的「共享中心」分区。Hub 未升级或未连接团队时，显示原因和下一步，不显示空列表。

### 2.1 浏览与安装

1. 列表按类型（规则 / 技能 / MCP）、范围（通用 / 某项目）和「已安装」筛选，推荐条目排在前面。
2. 每行显示名称、一句说明、作者、当前版本、适用 Agent 和安装状态。
3. 点「安装」先选目标 Agent（只列本机已启用的），再进入预览。
4. 预览页列出全部改动，确认后才写入。没有「跳过预览」的选项。
5. 安装对新会话生效，运行中的会话不变。

### 2.2 安装前预览

| 类型 | 必须展示 | 需要用户处理的情况 |
| --- | --- | --- |
| 规则 | 每个目标 Agent 一份差异：写到哪个文件、新增或变更哪些行 | 目标文件会被 Agent 忽略或截断；与现有规则冲突 |
| 技能 | 完整文件清单（路径、大小）；脚本单独列出并可查看全文；`SKILL.md` 正文 | 含脚本时单独提醒；同名技能已存在 |
| MCP | 传输方式、完整命令与参数或 URL、变量名及用途、是否只读 | 命令未固定版本（如 `npx` 未写版本号）；变量未填 |

预览和安装使用同一个内容摘要（`digest`）。下载后重新计算，与预览不一致就中止，避免「看的是 A、装的是 B」。

脚本的识别不能只看扩展名：同时检查扩展名、`#!` 开头和上传时的可执行标记。识别结果是提醒，不是安全保证，界面不写「已通过安全检测」。

**安装过程不执行任何脚本，也不启动 MCP 命令。** 技能文件默认去掉可执行权限。MCP 首次启动发生在用户点「测试连接」或主动启用之后。

### 2.3 上架扫描与 MCP 模板

桌面预览及 Hub 共用 `devpulse_core::store_scan`。命中密钥、本机用户路径或破坏系统的命令会阻止发布。公网或内网 IP、设备标识、风险命令、疑似提示词注入与不透明文件需要确认。报告只显示位置与原因。确认摘要由清单（含文件哈希）、提交的文字字段和命中项计算。修改后重新预览，Hub 对每次写入重新计算，恢复上架时复查已存内容。扫描为启发式检测，发布前仍需人工检查脚本和参数。

当前 MCP 条目使用清单的 `mcp` 字段，文件列表为空。支持本地命令和 HTTP(S) 地址两种格式。

```json
{"transport":"stdio","command":"npx","args":["-y","example-mcp"],"env":[{"key":"API_KEY","note":"","required":true}]}
```

```json
{"transport":"http","url":"https://example.org/mcp","env":[]}
```

原生 JSON 在本机解析，可选择单个服务或从服务表中挑选。环境变量只取键名，忽略请求头和其他额外配置。提交模板时不允许未知字段、变量值、含身份信息或明文查询参数值的服务地址。升级自托管 Hub 后才能使用服务端复扫和 MCP 上架。

#### 安装阶段规划

- 上传包里只有变量名、用途说明和是否必填，**没有值字段**；带值的请求由 Hub 直接拒绝。
- 安装时逐个选择来源：读取本机环境变量，或填写后存入系统凭据库。
- 必填变量缺失时可以完成安装，但保持停用，并列出缺哪几个。
- 命令参数和 URL 里常藏着令牌，上传时桌面端和 Hub 各扫描一次。命中即拒绝，指出位置，不回显内容。

### 2.4 更新与钉版本

| 状态 | 有新版本时 |
| --- | --- |
| 跟随（默认） | 条目旁显示「有更新」，点开看版本说明和差异，确认后更新 |
| 钉住 | 不提示；详情页仍能看到最新版本号 |

- 更新重走一遍预览。新增脚本、MCP 命令变化或新增变量放在最前面。
- 可以装回任何未撤回的旧版本，装回后自动钉住。
- 用户改过本机文件时不直接覆盖，给出三个选择：保留我的、备份后覆盖、取消。
- 下架和安全撤回是例外：钉住的条目也会提示（见 4.3）。

### 2.5 卸载

只删除 DevPulse 写入、且内容未被改过的文件；改过的文件列出来由用户决定。MCP 卸载时一并删除凭据库里对应的密钥，若其他条目仍在使用则保留。

## 3. 上架

1. 选择来源：本机已有的规则 / 技能 / MCP，或上传目录、直接填写。
2. 填写名称、说明、适用 Agent。
3. 选择范围：**通用**（全团队可见），或**项目专属**（只能选自己所在的项目）。
4. 预览别人将看到的内容，确认发布。

规则如下：

- **署名**：条目显示作者，每个版本记录发布者和时间。名字在发布时存快照，作者注销后仍显示原名并标「已离开」。
- **版本不可变**：发布后不能改内容，只能发新版本。版本号从 1 递增，另附版本说明。
- **只有作者能发新版本和改说明**。其他人想改，用「另存为新条目」，自动标注来源条目与原作者。
- **范围创建后不能改**。通用改专属收不回已公开的内容，专属改通用可能泄露历史版本。需要换范围时另存一份，只带当前版本。
- **作者离开团队**：条目保留、可继续安装，标为「无人维护」。需要更新的人另存一份。

### 3.1 包格式与限制

每个版本是一份清单加若干文件，文件按 SHA-256 存储：

```json
{
  "format": 1,
  "kind": "rule | skill | mcp",
  "agents": ["claude", "codex", "gemini"],
  "files": [{ "path": "SKILL.md", "sha256": "…", "size": 1234, "script": false }],
  "mcp": {
    "transport": "stdio",
    "command": "npx",
    "args": ["-y", "some-mcp@1.2.3"],
    "env": [{ "key": "DB_DSN", "note": "只读账号连接串", "required": true }],
    "readonly": true
  }
}
```

| 限制 | 拟定值 |
| --- | --- |
| 单条规则 | 64 KiB，超过 8 KiB 时提示会占用较多上下文 |
| 单个技能 | 200 个文件、合计 5 MiB、单文件 1 MiB |
| 路径 | 只允许相对路径；拒绝 `..`、绝对路径、符号链接、Windows 保留名和仅大小写不同的重名 |

`digest` 是规范化清单（键排序、文件按路径排序）的 SHA-256。桌面端和 Hub 共用 `devpulse-core` 里的同一段校验代码，避免两边标准不同。

## 4. 角色与权限

### 4.1 现状与差距

- 现状：`users.role` 只有 `admin` 和 `member`。任何管理员都能提升、降级、停用另一位管理员，没有唯一的最高负责人。
- 现状：`/api/members/{id}/transfer` 单方面立即生效，发起人直接降为普通成员，对方不需要确认。
- 项目内另有 `maintainer` 与 `developer`，与团队角色相互独立，继续保留。

### 4.2 三层角色

| 角色 | 数量 | 产生方式 |
| --- | --- | --- |
| 超级管理员 | 恰好一位 | 初始化团队的人；之后只能移交 |
| 管理员 | 不限 | 由超级管理员任命 |
| 成员 | 不限 | 邀请码注册 |

**存储**：超级管理员记在 `team_meta.owner_user_id`，其 `users.role` 仍为 `admin`。不新增第三种 `role` 值，原因有两个：

- 单个字段只能存一个人，唯一性不靠应用层维护；
- 现有代码和旧桌面端都按 `role == 'admin'` 判断，超级管理员在旧端仍显示为管理员，不会丢权限。

**移交需要双方确认**：

1. 超级管理员选择一位已启用的成员或管理员，重新输入密码后发起。
2. 对方收到通知，72 小时内接受或拒绝；发起人可随时取消。同一时间只有一笔待处理的移交。
3. 接受时在一个事务内完成：校验双方仍有效 → 换 `owner_user_id` → 对方设为 `admin` → 原超级管理员保留为管理员 → 写审计。
4. 双方的登录令牌失效，需重新登录。

超级管理员在移交前不能退出团队，也不能被停用、降级或注销。关闭团队只有超级管理员能做。

超级管理员失联时，不提供线上抢占入口。由服务器维护者停服备份后，执行 `devpulse-hub owner set <用户名>`（拟新增），并写入审计。

### 4.3 权限表

「项目成员」指 `hub_project_members` 中有记录的人。

| 操作 | 超级管理员 | 管理员 | 成员 |
| --- | :-: | :-: | :-: |
| 浏览、安装通用条目 | ✓ | ✓ | ✓ |
| 上传通用条目 | ✓ | ✓ | ✓ |
| 浏览、安装、上传项目专属条目 | 限所在项目 | 限所在项目 | 限所在项目 |
| 给自己的条目发新版本、改说明、撤回 | ✓ | ✓ | ✓ |
| 修改别人的条目内容或说明 | ✗ | ✗ | ✗ |
| 推荐、取消推荐通用条目 | ✓ | ✓ | ✗ |
| 下架、恢复通用条目 | ✓ | ✓ | ✗ |
| 推荐专属条目 | 限所在项目 | 限所在项目 | 仅该项目维护者 |
| 下架、恢复专属条目 | ✓（未加入时只见标题与发布者） | ✓（同左） | 仅该项目维护者 |
| 查看团队审计日志 | ✓ | ✓ | 仅与自己相关的 |
| 生成成员邀请码、停用普通成员 | ✓ | ✓ | ✗ |
| 任命或撤销管理员、生成管理员邀请码 | ✓ | ✗ | ✗ |
| 停用或注销管理员 | ✓ | ✗ | ✗ |
| 移交超级管理员、关闭团队 | ✓ | ✗ | ✗ |

**项目专属的可见性比现有项目权限更严。** 现有 `can_access_project` 对「团队可见」的项目会放行所有人，不能直接用。共享中心新增 `is_project_member`，只看成员表：

- 团队可见项目的专属条目，未加入该项目的人同样看不到；
- 管理员未加入项目时在目录中也看不到；仅在下架入口可见标题与发布者，不含说明、正文、版本和项目名；
- 越权访问统一返回 404，不透露条目是否存在。

管理员需要查看专属条目正文时，先把自己加入项目。这一步会写审计，项目成员可见。

**下架与撤回**：

| 动作 | 谁 | 结果 |
| --- | --- | --- |
| 作者撤回条目 | 作者 | 不再出现在列表；作者可恢复 |
| 管理员下架 | 见上表 | 必填理由并通知作者；只有管理员侧能恢复 |
| 标记安全问题 | 同下架权限 | 在下架基础上，对已安装者显示醒目提示，建议停用 |

三种情况都**不会远程删除或停用**已安装的内容，只提示。Hub 也没有能力确认本机是否已移除，界面文案不能暗示已经处理。

### 4.4 对现有行为的改变

以下变化需要在升级说明里写明：

- 管理员不能再任免其他管理员，也不能停用或注销其他管理员；
- 管理员不能再生成管理员邀请码，已有且未使用的管理员邀请码在升级时作废；
- 旧的 `transfer` 接口停用，返回「请升级桌面端后使用移交」。

## 5. 审计日志

| 类别 | 记录的动作 |
| --- | --- |
| 角色与成员 | 任命、撤销管理员；停用、启用、注销；发起、接受、拒绝、取消、过期移交；命令行重设 |
| 条目 | 上架、发布版本、改说明、撤回、恢复、推荐、下架、标记安全问题 |
| 项目 | 成员增减、角色变更（含管理员把自己加入项目） |

- 每条含时间、操作者 ID 与当时的名字、动作、对象、理由和关键差异（如旧角色 → 新角色）。
- 与业务写入在同一事务内提交：审计写失败，操作也不生效。
- 不记录条目正文、密钥、令牌、邀请码原文和本机路径。
- 安装、卸载不上报 Hub，因此没有「谁装了什么」的记录和安装人数。
- 专属条目的记录只对该项目成员显示；未加入的管理员只能看到下架、恢复类记录。
- 没有修改和删除接口，表上加触发器拒绝 `UPDATE` 和 `DELETE`。能直接操作数据库文件的服务器维护者仍可绕过，这一点在部署文档中说明，不宣称防篡改。

## 6. 跨 Agent 渲染

规则只写一份 Markdown，安装时渲染到各 Agent 自己的位置。

### 6.1 通用条目：写入用户级目录

| Agent | 规则 | 技能 |
| --- | --- | --- |
| Claude Code | `~/.claude/rules/devpulse-<slug>.md`（独立文件） | `~/.claude/skills/<name>/` |
| Codex | `~/.codex/AGENTS.md` 内的标记段落 | `~/.codex/skills/<name>/` |
| Gemini / Antigravity | `~/.gemini/config/rules/devpulse-<slug>.md`（独立文件） | `~/.gemini/config/skills/<name>/` |
| 其他 Agent | 首版不写文件，仅在 DevPulse 派活时随会话提供 | 不支持，安装时说明 |

路径沿用 `discovery_cache.rs` 现有的扫描位置，并遵守 `CLAUDE_CONFIG_DIR` 和 `CODEX_HOME`。**各 CLI 是否真的加载这些位置，须在 P0 用真实 CLI 逐个验证**，尤其是独立的 Gemini CLI 与 Antigravity 是否使用同一目录。验证不通过的改为随会话提供，不写无效文件。

Codex 没有独立规则目录，只能写入共享文件，用标记圈定范围：

```markdown
<!-- devpulse-store:begin id=<item_id> v=<version> -->
……规则正文……
<!-- devpulse-store:end id=<item_id> -->
```

写入约束：

- 只增删自己标记内的内容，标记外逐字节不变。标记缺失、重复或嵌套时停止并提示，不猜测修复。
- 写前备份，写入用「临时文件 + 原子替换」；写前复核文件哈希，与预览时不同就重新预览。
- 目标文件是符号链接时停止，由用户决定是否修改其指向的文件。
- `AGENTS.override.md` 存在时 Codex 会忽略 `AGENTS.md`，预览中明确提示该规则不会生效。
- 合并后超过 Codex 约 32 KiB 的读取上限时，沿用现有截断检测给出警告。
- 正文里若出现同样的标记字符串，上传时拒绝。

### 6.2 项目专属条目：随会话提供，不写仓库

DevPulse 派活多在新建的 worktree 里进行，未提交的文件不会带过去；直接写仓库又会弄脏工作区，或被误提交而泄露专属内容。因此：

| 类型 | 做法 |
| --- | --- |
| 规则 | 派活时作为项目规则注入，与现有规则一起去重 |
| 技能 | 派活前放入任务工作区的 `.claude/skills` 或 `.agents/skills`，并写入仓库本地的 `info/exclude`；已有同名受控文件时不覆盖 |
| MCP | 复用连接器的「指定项目」范围 |

限制：在终端里直接运行 Agent 时，专属规则不生效。需要时可用「导出到仓库」生成文件，由用户自己审阅和提交。

### 6.3 内容差异

默认所有 Agent 用同一份正文。确有差异时，包内可提供 `overrides/<agent>.md` 整份替换，不做模板语法和条件语句，以保证预览就是最终内容。

## 7. 与现有规则治理衔接

现状：DevPulse 只读扫描本机原生规则、技能和 MCP；启停与裁决写在本机 `agent_extension_overrides_v1`，**从不写回原生配置**。共享中心会第一次写入用户级目录，边界定为：

> 只有用户在预览页确认后，才写入 DevPulse 自己的独立文件或标记段落。用户原有内容、`settings.json`、`config.toml` 和原生 MCP 配置仍然一律不改。

| 现有机制 | 衔接方式 |
| --- | --- |
| 规则发现（`discovery_cache.rs`） | 识别 DevPulse 写入的文件，标「共享中心 · 作者 · 版本」，与用户自己的规则区分 |
| 五层优先级（`dedup.rs`） | 不加新层：通用条目属 P4 用户全局，专属条目属 P3 项目规则。P1 安全红线和 P2 任务约束始终优先，条目不能覆盖 |
| 三档裁决模式 | 沿用。「DevPulse 优先」不因此把用户自选的条目抬成团队规范 |
| 注入去重 | 已由 Agent 原生加载的条目不再注入；按安装记录和内容哈希判断 |
| 上下文账单 | 条目单独列出，显示占用的 Token |
| 技能启停 | 沿用 `disabled_skills`；停用不等于卸载 |
| MCP | 安装为一条自定义连接器，走现有的合并、去重和只读拦截，不写原生 MCP 配置 |

MCP 有一处要扩展：现有 `ConnectorConfig` 只支持**一个**环境变量名。需要新增 `env_bindings`（变量名 + 来源：环境变量或凭据库），旧字段继续可读。条目声明的「只读」仅作展示，实际是否放行仍由现有的工具探测决定。

密钥扫描复用 `knowledge.rs` 的 `scan_secret_reason`，移到 `devpulse-core` 供两端共用。

## 8. 数据模型

### 8.1 Hub：Schema v5 → v6

编号以动工时的 `main` 为准。沿用 `upgrade.rs`：升级前自动备份，失败自动回滚。

```sql
-- 超级管理员
ALTER TABLE team_meta ADD COLUMN owner_user_id TEXT;

CREATE TABLE owner_transfers (
  id          TEXT PRIMARY KEY,
  from_user   TEXT NOT NULL,
  to_user     TEXT NOT NULL,
  status      TEXT NOT NULL CHECK (status IN ('pending','accepted','declined','cancelled','expired')),
  expires_at  INTEGER NOT NULL,
  created_at  INTEGER NOT NULL,
  resolved_at INTEGER
);
CREATE UNIQUE INDEX idx_owner_transfer_pending ON owner_transfers(status) WHERE status='pending';

-- 条目。author_id 不设外键：现有注销流程会硬删 users 行
CREATE TABLE store_items (
  id             TEXT PRIMARY KEY,
  kind           TEXT NOT NULL CHECK (kind IN ('rule','skill','mcp')),
  scope          TEXT NOT NULL CHECK (scope IN ('general','project')),
  project_id     TEXT REFERENCES hub_projects(id),
  slug           TEXT NOT NULL,
  name           TEXT NOT NULL,
  summary        TEXT NOT NULL DEFAULT '',
  author_id      TEXT NOT NULL,
  author_name    TEXT NOT NULL,
  forked_from    TEXT,
  forked_credit  TEXT,
  latest_version INTEGER NOT NULL,
  status         TEXT NOT NULL DEFAULT 'listed' CHECK (status IN ('listed','withdrawn','removed')),
  security_flag  INTEGER NOT NULL DEFAULT 0,
  status_reason  TEXT,
  recommended_at INTEGER,
  recommended_by TEXT,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  CHECK ((scope='project') = (project_id IS NOT NULL))
);
CREATE UNIQUE INDEX idx_store_items_slug ON store_items(kind, scope, COALESCE(project_id,''), slug);

CREATE TABLE store_versions (
  item_id       TEXT NOT NULL REFERENCES store_items(id),
  version       INTEGER NOT NULL,
  manifest_json TEXT NOT NULL,
  digest        TEXT NOT NULL,
  changelog     TEXT NOT NULL DEFAULT '',
  published_by  TEXT NOT NULL,
  published_at  INTEGER NOT NULL,
  withdrawn_at  INTEGER,
  PRIMARY KEY (item_id, version)
);

CREATE TABLE store_blobs (
  sha256     TEXT PRIMARY KEY,
  content    BLOB NOT NULL,
  size       INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

-- 审计
CREATE TABLE audit_logs (
  seq         INTEGER PRIMARY KEY AUTOINCREMENT,
  at          INTEGER NOT NULL,
  actor_id    TEXT NOT NULL,
  actor_name  TEXT NOT NULL,
  action      TEXT NOT NULL,
  target_kind TEXT NOT NULL,
  target_id   TEXT NOT NULL,
  project_id  TEXT,
  detail_json TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX idx_audit_project ON audit_logs(project_id, seq);
CREATE TRIGGER audit_no_update BEFORE UPDATE ON audit_logs BEGIN SELECT RAISE(ABORT,'audit is append-only'); END;
CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit_logs BEGIN SELECT RAISE(ABORT,'audit is append-only'); END;
```

说明：

- **回填超级管理员**：取最早创建的已启用管理员，写一条审计，并在首次登录时告知全部管理员。没有已启用管理员时留空，由 `owner set` 指定。
- **不复用 `hub_kb_blobs`**：它只存文本，且会清理知识库不再引用的内容，混用会误删条目文件。
- **不存密钥值**：清单结构里没有值字段，带未知字段的清单直接拒绝。

### 8.2 桌面端：两张本机表

沿用 `migrations.rs` 只追加的约定，编号以动工时为准。

| 表 | 内容 |
| --- | --- |
| `store_installs` | 团队、条目、已装版本与 `digest`、目标 Agent、本机项目、是否钉住、是否启用、连接器 ID、安装时间 |
| `store_install_files` | 安装 ID、绝对路径、写入方式（独立文件 / 标记段落）、写入后的哈希 |

两张表含本机路径，**不写 `change_log`，不参与任何同步**。安装包缓存在 `<data_dir>/store/<团队>/<条目>/<版本>/`，断开 Hub 后已安装内容照常可用。

同一人在多台设备上各装各的，首版不同步安装清单。

### 8.3 接口

| 方法与路径 | 用途 |
| --- | --- |
| `GET /api/store/items` | 列表，服务端按可见性过滤并分页 |
| `POST /api/store/items` | 上架（同时创建版本 1） |
| `GET /api/store/items/{id}` | 详情与版本列表 |
| `PUT /api/store/items/{id}` | 作者改名称、说明 |
| `POST /api/store/items/{id}/versions` | 作者发新版本 |
| `GET /api/store/items/{id}/versions/{v}` | 清单与文件，供预览和安装 |
| `POST /api/store/items/{id}/rollback/scan` | 按当前规则预检旧版本并返回警告摘要 |
| `POST /api/store/items/{id}/rollback` | 作者确认后将旧版内容作为新版本发布，服务端复扫并校验警告摘要 |
| `POST /api/store/items/{id}/status` | 撤回、恢复、下架、标记安全问题 |
| `POST /api/store/items/{id}/recommend` | 推荐或取消推荐 |
| `POST /api/store/updates` | 提交「条目 ID + 已装版本」，返回有更新、已下架或失去访问权的条目；Hub 不落库 |
| `GET /api/audit` | 审计日志，按角色与项目过滤 |
| `GET/POST /api/team/owner/transfer` | 查看、发起、接受、拒绝、取消移交 |

- 权限在写事务内重新校验，沿用现有 `auth_db` 的写法，不信任客户端传来的角色。
- 实时提醒沿用 SSE。通用条目用 `notify_team`，专属条目必须用 `notify_projects` 并只投递给项目成员，信号里不带标题。
- 下载单个文件必须经由条目版本接口，不提供按哈希直取，避免凭哈希绕过项目权限。
- 接口只增不改，协议号保持 1。`/api/health` 增加 `features: ["store","owner"]`，桌面端据此决定是否显示入口。

## 9. 边界情况

| 情况 | 处理 |
| --- | --- |
| 被移出项目 | 专属条目在下次联网检查后停止用于新会话，并提示卸载。离线期间无法得知，不承诺立即失效 |
| 退出或断开团队 | 通用条目保留可用，标「不再接收更新」；专属条目停用并提示卸载 |
| 项目归档 | 专属条目从列表隐藏；项目恢复后重新出现 |
| 安装写到一半失败 | 按安装记录恢复全部文件，不留半套；恢复失败时列出备份位置 |
| 两个条目的技能同名 | 后装的停止并提示，不自动改名（技能名会影响调用） |
| 两条规则内容冲突 | 预览中提示现有检测能识别的冲突；其余不判断 |
| 恶意提示词或脚本 | 靠署名、预览、下架和审计追责，不能杜绝。首次安装含脚本的技能或 stdio MCP 时明确说明「将以你的权限运行」 |
| Hub 被攻破 | 已安装内容不变，新下载有风险。首版不做作者签名，后续可复用灾备方案的设备签名密钥 |

### 9.1 与灾备副本的关系

- `team_meta.owner_user_id` 在 P0 就要进入灾备快照与恢复流程，否则重建后的 Hub 没有超级管理员。
- 条目与审计首版不进入全员加密副本，只随 `hub.db` 备份，部署文档需写明。
- 后续纳入时，专属条目必须走项目密钥加密的数据流。L1 层所有成员都能解开，放进去会让非项目成员看到专属内容。

## 10. 分期实施

每期可独立发布，先升级 Hub，再升级桌面端。

### P0：角色、审计与验证

- 超级管理员字段、回填、移交、`owner set` 命令；收紧管理员权限；灾备快照带上超级管理员。
- 审计表与查询页面，先覆盖角色、成员和项目操作。
- 用真实 Claude Code、Codex、Gemini / Antigravity 验证 6.1 的每个位置，记录 CLI 版本与结果。

验收：

- 并发发起或接受移交，始终只有一位超级管理员；
- 管理员无法通过任何接口影响超级管理员或其他管理员；
- 旧桌面端可正常登录和使用原有功能；
- v5 库升级、失败回滚和灾备重建均通过测试。

### P1：规则

- 条目、版本、文件表与接口；上架、列表、详情、推荐、下架。
- 规则的预览、三个 Agent 的渲染、更新提示、钉版本、卸载。
- 与规则发现、优先级、去重、上下文账单衔接。

验收：

- 非项目成员（含管理员）从列表、详情、下载、更新检查、SSE 和审计都得不到专属条目的任何信息；
- 安装后卸载，用户原有文件逐字节一致；用户改过的文件不被覆盖或删除；
- 发布新版本后本机文件不变，直到用户确认；
- 同一条规则不会既被原生加载又被重复注入。

### P2：技能与 MCP

- 技能包上传、脚本识别与查看、专属技能放入任务工作区。
- 连接器支持多个变量；MCP 上架、本机填写密钥、测试连接。

验收：

- 路径穿越、符号链接、超限和大小写重名的包在两端都被拒绝；
- 安装过程没有启动任何子进程；
- Hub 数据库、日志、审计和请求体中均检索不到测试密钥；
- 专属技能不出现在 `git status`，一键提交不会带上。

### P3：完善

- 从本机扩展和知识库快捷上架；审计筛选与导出。
- 条目与审计纳入加密灾备副本；作者签名。
- 按需要扩展到 OpenCode、Grok、Cursor 等的原生文件渲染。

建议提交拆分：Hub 角色与移交 → Hub 审计 → Hub 条目与权限 → 共用校验（core）→ 本机安装与渲染（runner）→ 桌面界面 → 文档。每个提交带对应测试。

## 11. 已确认的决定

| 问题 | 决定 | 影响 |
| --- | --- | --- |
| 管理员能否任免其他管理员 | 不能，只有超级管理员可以 | 比现状更严，已有团队会感知到 |
| 移交后原超级管理员的角色 | 保留为管理员 | 现状是降为普通成员 |
| 未加入项目的管理员能否看到专属条目 | 不能；下架时仅可见标题与发布者 | 需看正文时先加入项目并留下审计 |
| 是否统计安装人数 | 首版不统计 | 作者看不到使用情况，成员隐私更好 |
| 通用规则是否写入用户级目录 | 写入，终端直接运行 Agent 也能生效 | 首次突破「不写原生目录」，范围见第 7 节 |
