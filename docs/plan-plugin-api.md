---
category: architecture
search_only: true
tags: ["插件基座", "Miaomo", "扩展接口", "JSON-RPC", "ACP", "MCP", "共享中心", "轻量架构"]
covers:
  - "crates/devpulse-core/src/store_pkg.rs"
  - "crates/devpulse-core/src/store_scan.rs"
  - "crates/devpulse-core/src/crypto.rs"
  - "crates/devpulse-core/src/sanitize.rs"
  - "crates/devpulse-core/src/agent_layouts.json"
  - "crates/devpulse-runner/src/agents/mod.rs"
  - "crates/devpulse-runner/src/agents/acp.rs"
  - "crates/devpulse-runner/src/mcp_loopback.rs"
  - "crates/devpulse-runner/src/connectors/mod.rs"
  - "crates/devpulse-runner/src/knowledge.rs"
  - "crates/devpulse-runner/src/apifox.rs"
  - "crates/devpulse-runner/src/capsule.rs"
  - "crates/devpulse-hub/src/store.rs"
  - "crates/devpulse-hub/src/upgrade.rs"
  - "apps/desktop/src/pages/SettingsPage.tsx"
  - "apps/desktop/src/pages/StoreSection.tsx"
---
# devpulse：Miaomo（原 DevPulse）轻量标准插件基座方案

> **方案基线**：`main@79f1409`（`v0.2.137`，本机 SQLite 迁移 `0018`，Hub Schema `v10`）。
> **定调原则**：**只做轻量最小基座，让外部开发者低门槛接入，绝不做重。** 砍掉自建公共插件市场、WASM 虚拟机、复杂 UI 画布/沙箱 iframe 网桥与重型多级审批流；100% 聚焦 **「清单格式 + 进程外 `stdio` JSON-RPC 协议 + 权限与签名 + 薄 SDK/CLI 脚手架 + 复用现有团队共享中心」** 五项最小闭环。
> **范围约束**：本稿为架构定案方案，**不改动任何生产代码**；设置 `search_only: true` 避免本方案在常规派活时被误注入首轮上下文。新增契约统一用 `miaomo` 命名空间，读取层兼容存量 `devpulse` 前缀。

---

## 0. 结论与最小基座边界（做什么 vs 砍掉什么）

### 0.1 核心结论

Miaomo 现行代码已具备 **70% 的轻量插件基座**（`acp.rs` 的 `stdio` JSON-RPC 2.0 双向进程管理、`mcp_loopback.rs` 的单端口回环网关、`apifox.rs` 的虚拟知识库叠加层、`store_pkg.rs` + `store_scan.rs` 的确定性包校验扫描、`crypto.rs` 的纯 Rust Ed25519 签名、以及 Hub `store.rs` 团队共享中心）。

因此，无需引入任何第三方虚拟机或前端沙箱框架，**桌面安装包体积增量保持 `0 MiB`**，仅靠 **「1 份 `plugin.toml` 清单 + 1 套进程外 `stdio` JSON-RPC 2.0 托管底座」** 即可开放标准插件接入。

### 0.2 范围裁剪拍板表

| 维度 | 保留的最小基座（Must-Have） | 明确砍掉的重件（不做清单 / Non-Goals） |
| --- | --- | --- |
| **运行时形态** | **纯声明式配置** + **进程外 `stdio` JSON-RPC 2.0**（原生兼容 ACP v1 与 MCP） | **砍掉**内嵌 Wasmtime/WIT 虚拟机（省去 `~10 MiB` 包体增量与插件端编译工具链负担）；**砍掉**后端内嵌 Node/V8 与原生动态库（`.dll`/`.dylib`/`.so`） |
| **UI 扩展边界** | 仅保留**基于 `config_schema` 由宿主原生自动渲染的插件设置表单** + 状态/报错摘要 + 可选 `⌘K` 快捷触发命令 | **砍掉**侧栏独立页面、任务详情自定义 Tab、步骤流富卡片渲染器、`null`-origin 沙箱 `<iframe>` 及 `postMessage` 双向前端网桥 |
| **插件分发与商店** | 单人：**本地 `.mpkg` 文件 / GitHub Release URL 直装 + 本地开发目录挂载**；团队：**直接复用现有 Hub「团队 → 共享中心」**（`store_items.kind` 扩充 `'plugin'`） | **砍掉**自建官方公共插件市场（Community Registry）、中心化 CI 可重现构建集群、独立外部 CRL 吊销服务器与重型人工审核工作流 |
| **安全与治理** | `[permissions]` 显式声明、安装预览与升级新增权限挂起确认、系统凭据库存储、纯 Rust **Ed25519 作者签名**、共享中心双端 `store_scan` 硬拦与 `security_flag` 自动停用 | **砍掉**多层分发方交叉复签证书链、跨平台自定义 OS 内核沙箱策略生成器、插件遥测与安装量统计 |
| **SDK 与工具链** | 1 份一页纸 JSON-RPC 协议规范 + **~200 行零依赖 TS/Rust 薄协议辅助包** + 极简 CLI（`init` / `dev` / `scan` / `pack`） | **砍掉**前端 React UI 组件 SDK、多语言重型框架封装与专用图形化报文调试抽屉（直接复用脱敏诊断日志查看插件 `stderr`/RPC 报错） |

---

## 1. 参考同类产品做法与轻量化取舍

| 参考对象 | 核心机制 | Miaomo 最小基座借鉴点 | Miaomo 明确舍弃点 |
| --- | --- | --- | --- |
| **Hermesh（ACP / MCP）** | 宿主掌管工作区、状态机与审批卡；Agent 走 `stdio` ACP，工具走 MCP | **直接作为核心基座**：把 ACP v1 与 MCP 立为一等公民协议；现成 MCP Server / ACP Adapter 补 15 行 `plugin.toml` 零代码改造即成插件，并将同一 `stdio` JSON-RPC 机制延伸到消息源、知识库源与钩子 | 不额外发明私有二进制传输层 |
| **VS Code 扩展** | `package.json` 静态贡献点 + `activationEvents` 按需懒激活 + 独立进程隔离 | **借“静态清单 + 懒启动”**：启动只读 `plugin.toml` 落库元数据，命中项目/渠道/钩子时才拉起子进程，空闲自动回收，不拖慢桌面冷启动 | **舍弃**捆绑完整 Node Extension Host 与复杂的 Webview API 体系 |
| **Obsidian 插件** | GitHub Release / 本地目录极简分发；但同进程裸跑 JS 直改宿主 DOM | **借“单包极简分发心智”**：单人模式直接导入 `.mpkg` 或填 GitHub Release 链接即可验签安装，无需官方建站运营 | **坚决规避**同进程无隔离裸跑与暴露宿主 DOM/内部 State（防止窃取本机代码仓与 AI CLI 凭据，且避免宿主改 UI 打碎插件） |

---

## 2. 插件能扩展什么（收敛后的五大后端能力 + 极简配置 UI）

所有扩展能力统一收敛到**进程外协议或纯声明式清单**，不侵入宿主前端渲染树：

| 扩展类别 | 扩展方式与协议契约 | 典型第三方接入场景 | 架构红线与预算约束 |
| --- | --- | --- | --- |
| **1. 新 Agent 引擎**<br>（`agent-driver`） | **零代码声明**（扩展 `agent_layouts.json` 目录映射与 CLI 探测）或 **标准 ACP v1 子进程**（复用 `AcpClient` 的 `initialize` / `session/*`） | 接入内部自研 Coding Agent、Ollama/vLLM 编排器、非标 CLI 桥接器 | **零凭据触碰**：严禁读取 `~/.codex`、`~/.claude` 等其他 CLI 凭据；写文件与命令执行审批统一回传宿主裁决 |
| **2. 新消息源渠道**<br>（`channel-provider`） | **Channel JSON-RPC（`stdio`）**：入站推 `channel/intake`（提单）与 `channel/card_action`（按钮动作）；出站收 `channel/render_card` 与 `channel/update_card` | 钉钉 Stream 机器人、企业微信、Slack Socket Mode、Telegram、Jira/GitHub Webhook（个人端 `runner` 或团队 `hub` 均可挂载） | 团队群无定向指派时**强制入待认领池（`status='pool'`），绝不自动启动成员本机 Agent**；复用外部用户 `external_id` 免绑取消/停止鉴权；出站正文必先经宿主 `sanitize` 脱敏 |
| **3. 新工具 MCP**<br>（`mcp-provider`） | **标准 MCP（`stdio` 或远程 HTTP）**：统一挂载至宿主 `LoopbackMcpGateway`（`127.0.0.1:43917/mcp/plugin/<16hex>`） | 企业内部监控查询、数据库只读探针、内部发布/工单系统工具集 | 密钥只存系统凭据库并优先由回环网关代注入 Header；按勾选项目按需挂载（防无关项目背负 Schema Token 税）；受 `env_guard` 约束禁止非生产单据穿透 `prod` |
| **4. 任务轻量钩子**<br>（`task-hook`） | **Hook JSON-RPC（或类 Claude Code 的单次 `stdin → stdout` JSON 退出码协议）**，只收敛 **4 个高价值挂载点**：<br>① `before_turn_start`（按单号补背景）<br>② `on_approval_request`（高危操作拦截）<br>③ `before_commit` / `before_merge`（自定义代码/规范门禁）<br>④ `before_outbound_share`（企业私有词脱敏增补） | 提交前检查许可证/单号格式、拦截高危目录修改、导出/发卡前替换公司内部代号 | `on_approval_request` **只能收紧（`deny` / `force_human`），严禁返回自动 `allow`**；单次钩子硬超时 `500ms ~ 5s`，超时或崩溃按策略降级告警，不卡死主流程 |
| **5. 外部知识库源**<br>（`kb-source`） | **KB Sync JSON-RPC（`stdio`）**：实现 `kb/sync` 输出带标准 Frontmatter 的 Markdown 数组，宿主校验后落盘为本机虚拟叠加层 `@plugin/<slug>/<doc>.md`（泛化 `apifox.rs`） | 同步 Notion、语雀、Confluence、GitHub Wiki、YApi/Swagger 接口文档供检索与「问知识库」使用 | 绝不写用户 Git 仓库目录；单篇 ≤512 KiB、落盘前过 `detect_secret_reason` 与隐藏控制字符扫描；虚拟条目不进跨设备同步 |
| **6. UI 呈现（极简收口）**<br>（`config & action`） | **不提供自定义画布**。仅支持在 `plugin.toml` 声明：<br>① `[config_schema]`：在「设置 → 插件」自动生成原生表单与凭据框；<br>② `[[contributes.commands]]`：在 `Ctrl+K / ⌘K` 注册触发插件后端动作的快捷命令（如“立即同步语雀文档”） | 用户填 API Token、选生效项目、看插件在线健康度与最近一条报错、用 `⌘K` 手动触发同步 | 100% 由宿主 React 原生组件渲染，严格遵循 `design-system.md`（深浅主题令牌、字号 ≥12px、无常亮无意义黄灯） |

---

## 3. 四种接口形态对比与“单轨进程外”选型依据

| 评估维度 | **进程外 `stdio` JSON-RPC 2.0**<br>（本方案唯一入选运行时） | 本地随机端口 HTTP 子进程 | WASM 沙箱<br>（Wasmtime + WIT） | JS/TS 内嵌引擎（V8/QuickJS）或原生动态库（`.dll`/`.dylib`/`.so`） |
| --- | --- | --- | --- | --- |
| **宿主包体与编译负担** | **`+0 MiB`**，复用现成 `tokio` + `serde_json` | `+0 MiB` | `+6 ~ 12 MiB`，拉长 Rust 编译耗时 | V8 暴涨 `+45 ~ 70 MiB` 且破坏 Hub `musl` 静态编译；动态库 0 MiB 但需编 4 套平台二进制 |
| **外部开发者接入摩擦** | **极低**：Node/Python/Go/Rust/Shell 读写标准输入输出即可，无专属工具链 | 低，但需处理端口分配与鉴权头 | **高**：需配 WIT 绑定与 `wasm32-wasip2` 编译链，且难以直跑钉钉/Slack 官方长连接 SDK | 动态库门槛极高且 Rust 无稳定 ABI；QuickJS 缺完整网络生态 |
| **崩溃与通道安全性** | 子进程崩溃不伤宿主；**匿名管道仅父子进程可见，无端口暴露与 Windows 防火墙弹窗** | 本机其他网页/进程可扫描端口发起 Local SSRF，且 Windows `bind()` 易弹防火墙警告 | 内存与权限隔离最强 | **动态库与同进程 JS 零隔离**：一次空指针炸毁整个宿主，可直接读内存密钥 |
| **现有代码复用率** | **极高（>80%）**：`acp.rs` 已有帧解析、自适应超时、代理继承、`ProcessTreeGuard` 孤儿清理 | 中（仅 `LoopbackMcpGateway` 用于宿主自身固定端口代理 MCP） | 0%（需全新引入建设） | 0% |
| **定调裁决** | **采用**：统一承载 Agent、渠道、受管 MCP、知识库源与钩子 | **仅宿主单端口网关自用**，不让插件自开端口 | **砍掉**（重基座，现阶段性价比低） | **彻底淘汰** |

---

## 4. 与现有架构契合设计

### 4.1 模块分工（不新增重型子系统）

```mermaid
flowchart LR
    subgraph Desktop["apps/desktop (Tauri 2 + React)"]
        SettingsUI["设置 → 插件管理<br/>(Schema 原生配置表单 · 权限预览弹窗)"]
        StoreUI["团队 → 共享中心<br/>(复用现有 StoreSection 浏览/安装/上架)"]
    end

    subgraph Core["crates/devpulse-core (miaomo-core)"]
        Pkg["plugin_pkg.rs<br/>(plugin.toml · JCS digest · Ed25519 验签)"]
        Scan["store_scan.rs<br/>(复用密钥/隐藏字符/高危脚本双端扫描)"]
        DB["migrations.rs (0019)<br/>(local_plugin_installs_v1 纯本机表)"]
    end

    subgraph Runner["crates/devpulse-runner (miaomo-runner)"]
        Sup["plugins/supervisor.rs<br/>(复用 acp.rs 进程树监管与 stdio JSON-RPC)"]
        Loop["LoopbackMcpGateway<br/>(127.0.0.1:43917/mcp/plugin/...)"]
        KB["knowledge.rs + KbContextBill<br/>(@plugin/<slug>/*.md 虚拟叠加层)"]
    end

    subgraph Hub["crates/devpulse-hub (miaomo-hub)"]
        HubStore["store.rs (Schema v11)<br/>(store_items.kind 扩充 'plugin')"]
        HubChan["团队渠道插件托管<br/>(复用 capsules 待认领池与 sanitize)"]
    end

    SettingsUI --> Runner
    StoreUI --> HubStore
    Runner --> Core
    Hub --> Core
    Sup <-->|"stdio JSON-RPC 2.0"| ExtProc["第三方插件子进程<br/>(ACP / MCP / Channel / KB / Hook)"]
    Loop <--> ExtProc
    HubChan <-->|"stdio JSON-RPC 2.0"| ExtProc
```

- **`crates/devpulse-core`（改名后 `miaomo-core`）**：
  - 在 `store_pkg.rs` 旁新增轻量 `plugin_pkg.rs`：解析 `plugin.toml`、校验 `[permissions]`、用现成 `crypto::canonical_json`（RFC 8785）算 `digest`，并用现成 `ed25519_dalek` 校验作者签名；
  - 复用 `store_scan.rs` 双端同构扫描（密钥、URL 凭据、本机绝对路径、隐藏双向/标签控制字符、高危破坏命令）；
  - `store/migrations.rs` 追加 `0019` 纯本机表 `local_plugin_installs_v1`（记录已装版本、`digest`、作者公钥、用户已确认的 `granted_permissions_json`、项目生效范围与非敏感 `config_json`）。**不写 `change_log`，不随 GitHub 同步外传**。
- **`crates/devpulse-runner`（改名后 `miaomo-runner`）**：
  - 从 `agents/acp.rs` 提炼 300 行通用 `ProcessSupervisor`（`stdio` 换行 JSON-RPC 收发、超时控制、Windows/macOS 代理与 `NO_PROXY` 继承、`ProcessTreeGuard` 进程树清理、有界脱敏 `stderr` 缓冲、连续 3 次崩溃自动停用熔断）；
  - 按插件声明把能力挂入现有扩展口：`agents` 注册表、`LoopbackMcpGateway`（`/mcp/plugin/<16hex>`）、`knowledge.rs` 虚拟路径 `@plugin/<slug>/...`、`engine.rs`/`commit_flow.rs` 的 4 个轻量钩子点及个人版 `channel-provider`。
- **`crates/devpulse-hub`（改名后 `miaomo-hub`）**：
  - **100% 复用现有共享中心（`store.rs`）**，不另造新接口：Hub `upgrade::VERSION` 升至 `11`，仅把 `store_items.kind` 的 SQL `CHECK` 约束从 `('rule','skill','mcp')` 扩为 `('rule','skill','mcp','plugin')`（单包上限放宽至 `15 MiB` 以容纳脚本与依赖 bundle）；
  - 完全沿用共享中心现成规则：**成员署名直发、版本不可变、通用 vs 项目专属（严格走 `projects::is_project_member`，越权 404）、安装永不自动触发、管理员可推荐/下架/标记 `security_flag`、全操作同事务写不可变 `audit_logs`**；
  - `/api/health` 的 `features` 增加 `"store_plugins"`，旧客户端自动忽略新类型，协议号保持 `1`。
- **改名期双读兼容（DevPulse → Miaomo）**：
  - 新增协议头、清单与虚拟路径用 `miaomo`（`plugin.toml`、`X-Miaomo-Task-Id`、`@plugin/...`、`.miaomo/hooks/`），网关与解析层同时兼容读取 `X-DevPulse-Task-Id`、`devpulse-store:` 与 `.devpulse/hooks/`。

### 4.2 胶囊与知识库注入协同（严守 Token 预算与瘦身 v2）

1. **知识库注入受账单封顶**：`@plugin/<slug>/*.md` 与 `before_turn_start` 钩子补充的文本统一汇入 `knowledge.rs` 现行二维分级预算器；单轮所有插件合计动态注入硬限 **≤ 1,200 Token**（超出降级为 1 行标题路径索引，由 Agent 按需经 `devpulse_kb` 回环 MCP 读取），并在派活前 `KbContextBill` 明确列出插件占用 Token 数、支持随时开关。
2. **胶囊流转受瘦身 v2 约束**：`channel-provider` 入站单据按现有飞书同款规则生成待认领池或定向胶囊；插件往跨成员胶囊附加外部关联单据时，只允许在 `capsules.context_json`（`version = 2`）写入轻量指针 `plugin_refs: [{ slug, ref_id, title, url }]`（纳入单仓 `≤ 2 KiB` 配额压缩与 `sanitize` 脱敏，严禁塞入大段日志原文或本机路径，Hub SSE 依旧零正文上总线）。

---

## 5. 轻量安全模型（权限声明、进程隔离、签名与下架）

不做重型人工审批后台，靠 **确定性静态拦截 + 显式授权边界 + 凭据代持 + 公钥钉住** 四项低成本机制兜底安全：

1. **权限最小化声明与升级差分拦截**：
   - `plugin.toml` 的 `[permissions]`（开启 `deny_unknown_fields`）必须显式列出：
     - `fs`：默认仅分配独立数据目录 `<data_dir>/plugin-data/<slug>/`；可选申请 `"project_kb_read"` 或 `"workspace_read"` / `"workspace_write"`。**敏感路径永久硬黑名单**：`~/.ssh`、`~/.aws`、`~/.codex`、`~/.claude`、`~/.gemini`、系统 Keychain 及 Miaomo 自身数据库/保险箱文件一律禁止访问；
     - `net`：声明所需访问的域名列表（用于预览公示与回环代理核验，禁止裸 `*`）；
     - `secrets`：只声明变量槽位名（`key = "DINGTALK_SECRET"`），**包内含任何真实密钥值直接由 `store_scan` 硬拦拒绝上架/打包**；密钥值由用户在本机填入 OS 系统凭据库（macOS Keychain / Windows Credential Manager），HTTP 类 MCP 优先由回环网关代注入请求头（零明文下发子进程）；
     - `process`：声明启动命令（如 `node` / `python3` / 包内脚本），安装预览页醒目提示「将以受管本地子进程运行」。
   - **永不静默提权**：插件版本更新时，只要新旧 `[permissions]` 差集非空（哪怕多申请一个域名或目录），自动置为停用挂起，必须用户在差异预览窗点确认后才放行激活。
2. **受控子进程环境与故障熔断**：
   - 启动插件子进程前先执行 `env_clear()` 剥离宿主环境，仅按白名单注入基础工具 `PATH`、系统代理、`NO_PROXY=127.0.0.1,localhost` 及该插件自身申请的凭据槽位；
   - 工作目录固定在插件私有数据目录（除非显式获授当前任务 `workspace`）；
   - 纳入 `ProcessTreeGuard`（Windows Job Object / Unix 进程组）防孤儿进程；单插件连续 3 次超时或崩溃立即自动停用并弹 Toast 告警，**绝不阻塞核心派活、提交与合并流程**。
3. **零成本纯 Rust Ed25519 签名（防篡改与盗号换钥）**：
   - 直接复用 `crates/devpulse-core/src/crypto.rs`：开发者用 CLI 生成免费 Ed25519 密钥对，打包时对 `(slug, version, manifest_jcs_digest)` 签名写入 `SIGNATURE.json`；
   - 客户端校验文件 SHA-256 清单与签名，并在首次安装该 `slug` 时记录 `author_pubkey`（TOFU 钉住）：后续更新若公钥发生变化，硬拦截并警告“作者签名密钥变更，疑似供应链篡改”；本地 `dev_link` 调试目录需在设置页显式开启「开发者模式」方可免签挂载。
4. **共享中心扫描与安全标记自动停用**：
   - 桌面上架预览与 Hub 入库前共用 `store_scan`（新增校验：未声明 `process` 的包内严禁含任何脚本或二进制文件）；
   - 复用共享中心现有的管理员「下架（`removed`）」与「标记安全问题（`security_flag = 1`）」：普通下架仅隐藏列表、不强停本机；**一旦管理员对恶意/问题插件勾选 `security_flag = 1`**，成员客户端经 SSE `store.updated` 或 `/api/store/updates` 同步后**立即自动终止该插件子进程并置 `enabled = 0` 停用**，弹窗提示原因（数据保留不物理删盘）。

---

## 6. 清单规范、版本兼容与薄 SDK / CLI 脚手架

### 6.1 标准插件包（`.mpkg`）与 `plugin.toml` 示例

`.mpkg` 本质是根含 `plugin.toml` + `SIGNATURE.json` 的标准 `tar.gz` / `zip` 归档（文件按路径字典序规范化计算 `digest`）：

```toml
schema_version = 1
slug = "yuque-kb-sync"
name = "语雀知识库同步源"
version = "0.1.0"
plugin_api_version = "1.0"
min_miaomo_version = "0.3.0"
summary = "按需拉取语雀团队知识库文档为本地虚拟叠加层，支持派活检索与问知识库"
author = "timonx"

# 按需懒启动：仅在开启该插件的项目中执行同步或触发命令时唤醒子进程
activation_events = ["onKbSync:yuque", "onCommand:yuque.syncNow"]

[permissions]
fs = ["plugin_data"]
net = ["https://www.yuque.com:443"]

[[permissions.secrets]]
key = "YUQUE_TOKEN"
label = "语雀个人访问令牌（只读）"
required = true

[permissions.process]
runtime = "node"
entrypoint = "dist/index.mjs"

[[contributes.kb_sources]]
id = "yuque"
title = "语雀文档"

[[contributes.commands]]
id = "yuque.syncNow"
title = "语雀：立即刷新当前项目文档缓存"

# 宿主据此在「设置 → 插件」自动渲染配置表单，插件零前端代码
[config_schema.properties.namespace]
type = "string"
title = "语雀知识库路径（如 group/repo）"
default = ""
```

### 6.2 协议版本兼容

- **契约号独立**：`plugin_api_version = "1.0"` 与桌面端小版本号解耦；宿主日常发版只要不删改 `1.x` JSON-RPC 方法名与必填字段，插件永久免改。
- **握手协商**：子进程启动首条消息固定为 `miaomo/initialize`（双向交换 `api_version` 与 `capabilities`），业务载荷遵循“忽略未知可选字段”，主版本不兼容时优雅挂起插件并提示升级，绝不导致宿主崩溃。
- **存量生态零代码直通**：任何现成的标准 MCP Server 或 ACP Agent，只需写一份 15 行 `plugin.toml`（声明 `[[contributes.mcp]]` 或 `[[contributes.agents]]`），**一行桥接代码都不用写**即可直接打包为 `.mpkg` 分享。

### 6.3 极简 SDK 与 CLI 脚手架（`miaomo-plugin`）

保持极度克制，只提供**类型定义 + 200 行 `stdio` 收发包装 + 打包扫描工具**：

1. **薄协议 SDK**：
   - `@miaomo/plugin-sdk`（TypeScript，零第三方重依赖）：导出 `ChannelProvider`、`KbSourceProvider`、`TaskHook` 的完整 TS 类型定义与 `runStdioPlugin({ ...handlers })` 换行 JSON-RPC 辅助器；
   - `miaomo-plugin-sdk`（Rust 轻量 crate）：导出协议 `serde` 结构体与 `tokio` `stdio` 循环宏；
   - Python / Go / 其他语言：直接照协议文档读写单行 JSON-RPC 2.0 即可，不到 50 行代码就能写完一个钩子或知识库插件。
2. **CLI 脚手架命令**（可直接作为 `miaomo-runner` 附带的轻量开发命令或独立小工具）：
   - `miaomo-plugin keygen`：生成作者 Ed25519 签名密钥对；
   - `miaomo-plugin init <slug> --kind <mcp | acp | channel | kb | hook>`：生成带 `plugin.toml` 的最小单文件可运行模板；
   - `miaomo-plugin dev <dir>`：注册为本机 `dev_link` 开发目录，修改保存后自动重启插件子进程，报错直接输出在终端与桌面诊断面板；
   - `miaomo-plugin pack <dir> --sign <key>`：调用同源 `miaomo-core::store_scan` 静态扫描，通过后生成带签名的 `<slug>-<ver>.mpkg`。

---

## 7. 分期与人日重估（精简后仅 2 期）

砍掉自建公共市场、WASM 虚拟机与复杂沙箱 UI 插槽后，整体工程量较重型方案**削减约 60%**，拆为 **2 个紧凑阶段** 即可全部闭环：

| 阶段与任务拆解 | 涉及模块 | 乐观（人日） | 基准（人日） | 悲观（人日） | 交付验收标准 |
| --- | --- | ---: | ---: | ---: | --- |
| **Phase 1：最小插件内核 + 本机接入闭环（MVP）** | | **4.5** | **6.0** | **8.0** | |
| 1. `plugin.toml` 解析、`[permissions]` 校验、Ed25519 验签、`store_scan` 增补与本机表迁移 `0019` | `devpulse-core` | 1.5 | 2.0 | 2.5 | 篡改文件、含明文密钥、公钥突变或路径越界的 `.mpkg` 100% 拦截；本机插件表不进 `change_log` |
| 2. 提炼通用 `ProcessSupervisor` + 接入 `agent-driver`(ACP) / `mcp-provider`(回环网关) / `kb-source`（`@plugin/` 虚拟层） | `devpulse-runner` | 2.0 | 2.5 | 3.5 | 外部开发者写的 Node/Python 脚本可作为知识库源或受管 MCP 懒启动运行，连续崩溃 3 次自动熔断 |
| 3. 「设置 → 插件」本地导入/`dev_link`、权限预览确认与 `config_schema` 自动设置表单 | `apps/desktop` | 1.0 | 1.5 | 2.0 | 零自定义前端代码自动渲染配置项与系统凭据库输入框；升级新增权限必挂起确认 |
| **Phase 2：复用共享中心上架 + 渠道/钩子协议 + 脚手架** | | **5.0** | **7.0** | **9.5** | |
| 1. Hub `store.rs`（Schema `v11`）扩充 `kind='plugin'` 上架、版本差异预览与 `security_flag` 自动停用 | `devpulse-hub`, `desktop` | 1.5 | 2.0 | 2.5 | 团队成员可在共享中心上传/安装插件；项目专属插件对非成员严格 404；标安全问题后客户端自动停用 |
| 2. 进程外 `task-hook`（4 个拦截点）与双端 `channel-provider` JSON-RPC 协议（含 1 个钉钉/Webhook 极简样板） | `runner`, `hub` | 2.0 | 3.0 | 4.5 | 钩子无法越权放行审批，注入量受 `KbContextBill` 封顶；第三方渠道提单正常入待认领池并脱敏回卡 |
| 3. `@miaomo/plugin-sdk` 薄类型包、`miaomo-plugin` CLI（`init/dev/pack`）与一页纸接入文档 | `sdk`, `cli`, `docs/` | 1.5 | 2.0 | 2.5 | 外部开发者按文档 10 分钟内从 `init` 跑通一个自定义插件并打包产出签名 `.mpkg` |
| **全量合计（Phase 1 + Phase 2）** | **全套轻量基座** | **9.5** | **13.0** | **17.5** | **桌面包体 0 MiB 运行时膨胀；结合多 Agent 流水线约 1 ~ 1.5 周可全部落地** |

---

## 8. 风险与应对

| 风险点 | 严重度 | 轻量应对措施 |
| --- | :-: | --- |
| **进程外插件越权读本机凭据或更新投毒** | 高 | ① 敏感目录硬黑名单 + `store_scan` 阻断访问凭据路径的脚本；② `env_clear()` 净空环境变量 + 系统凭据库存储 + 回环网关优先代注入 Header；③ 禁止自动更新，Ed25519 作者公钥钉住，新增权限强制挂起确认；④ 共享中心 `security_flag = 1` 触发客户端立即停用。 |
| **第三方插件卡死或刷爆首轮上下文 Token** | 中 | ① 所有 `stdio` RPC 与钩子均设硬超时与连续 3 次异常自动熔断，主流程失败降级不阻塞；② 插件知识与钩子注入统一纳入 `KbContextBill`（单轮合计硬封顶 ≤ 1,200 Token，超限转单行索引按需读取）。 |
| **Windows 与 macOS 外部脚本运行环境差异** | 中 | ① `ProcessSupervisor` 直接复用 `acp.rs` 已在双端验证的注册表/登录 Shell `PATH` 探测、系统代理继承、回环 `NO_PROXY` 与 `ProcessTreeGuard`；② 宿主缺失 `node`/`python3` 运行时时，安装预览直接给出明确环境提示而非静默失败。 |
| **Miaomo 核心重构导致早期插件失效** | 中 | ① 绝不暴露 SQLite 表结构、Rust 内部类型与 React DOM；② 只开放窄而稳定的 JSON-RPC 方法与 JSON Schema 配置项，`plugin_api_version = "1.0"` 独立演进。 |
