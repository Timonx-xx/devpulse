---
category: decision
search_only: true
tags: ["多分支知识库", "环境快照", "项目动态时间线", "影响分析", "冲突预警", "工时估算", "Token控制"]
covers:
  - "crates/devpulse-hub/src/kb.rs"
  - "crates/devpulse-hub/src/projects.rs"
  - "crates/devpulse-hub/src/main.rs"
  - "crates/devpulse-hub/src/feishu_bot.rs"
  - "crates/devpulse-hub/src/feishu_sync.rs"
  - "crates/devpulse-hub/src/requirements.rs"
  - "crates/devpulse-core/src/capsule.rs"
  - "crates/devpulse-core/src/store/migrations.rs"
  - "crates/devpulse-runner/src/knowledge.rs"
  - "crates/devpulse-runner/src/commit_flow.rs"
  - "crates/devpulse-runner/src/guardrail.rs"
  - "crates/devpulse-runner/src/engine.rs"
  - "apps/desktop/src-tauri/src/hub.rs"
  - "apps/desktop/src/pages/DocsPage.tsx"
  - "apps/desktop/src/pages/CapsulesPage.tsx"
  - "apps/desktop/src/pages/TeamPage.tsx"
  - "apps/desktop/src/pages/NewTaskPage.tsx"
---
# devpulse：多分支环境知识快照、项目动态聚合、提单影响分析与工时闭环方案

> **方案基线**：`v2-rust@726173c0`（衔接已落地的 M1–M4 团队共享知识库、飞书提单/需求拆解与 `INJ-01~06` 上下文分级注入）。本稿合并**管理汇报要点**与**完整工程设计**，本回合不改动代码；设置 `search_only: true` 防止方案自身被派活误注入。

---

## 0. 汇报要点速览（一页纸决策摘要）

### 0.1 解决的核心矛盾
在大项目、多人、多端（用户端 / 管理端 / 后端 / 移动端）、多分支并行场景下，团队面临三组现实矛盾：
1. **分支文档差异 vs 免仓库成员查阅**：`.ai/` 与 `docs/` 随分支演进，现有 Hub 共享知识库按 `(project_id, path)` 单份覆写，任一开发在测试或功能分支点同步就会覆盖生产口径；运维、QA、PM 本地无代码仓，看错环境文档易引发排障与验收误判。
2. **并行开发黑盒 vs Hub 轻量边界**：`devpulse-hub` 坚持单二进制 + SQLite 轻量自托管，**绝不直拉 Git 仓库、不保管代码仓凭据**；但功能分支不进主库后，各端急需知道“别人最近改了哪、动了什么接口、会不会撞车”。
3. **盲目排期撞车 vs Token 成本与反监工底线**：提单缺少影响面与历史暗坑提示，认领易撞同一文件或基于落后分支开发；同时必须**严控 AI Token 消耗**，且工时记录**只做排期中位数参考、绝不做个人绩效监控**。

### 0.2 五项定调落地口径一览

| 序号 | 用户定调 | 核心工程解法 | 关键护栏 |
| --- | --- | --- | --- |
| **①** | **环境分支知识快照隔离** | Hub 共享知识库升级为 `项目 + 环境槽位（test / staging / prod）` 隔离存储（正文按 SHA-256 去重）；管理员配置环境对应分支并指定**默认基准环境**；免仓库成员顶栏切换环境查看对应快照与问答。 | 桌面端从本地 Git 对象库按环境分支 ref **零检出只读提取**；服务端带祖先/提交时间单调校验，杜绝旧本地分支倒退覆盖。 |
| **②** | **功能分支动态聚合时间线** | 功能分支**绝不向 Hub 同步文档正文**；仅在 `push` 后将 `.ai/changes/` 变更摘要、`#H-xx` 胶囊流转与最近提交摘要（归属端/模块/文件统计）聚合为**项目动态时间线**。 | 本地未推送草稿提交不上报；不传源码 Diff 补丁；支持按端（前端/后端/跨端）与分支筛选。 |
| **③** | **提单只读影响分析 + 粗估工时** | 提需求/Bug 单时自动派发 `ImpactAnalysis` 只读任务至在线项目 Runner（离线排队、免仓库可降级跑基准快照），产出**影响端、模块路径、接口、历史暗坑、粗估工时区间**回写飞书卡片与 `#H-xx` 胶囊。 | 复用 `ExplorerTier × TaskProfile` 分级注入（首轮附加 `≤ 870 tok`）+ `effort=low` + **6 轮收尾 / 10 轮硬停**，严控单单 Token 成本。 |
| **④** | **认领重叠冲突与分支落后预警** | 开发认领任务/胶囊或切分支派活前，自动比对同项目进行中任务的**活跃工作面（文件/模块前缀）**及本地基线相对 `origin/<基准分支>` 的落后提交数。 | **只警告、不阻断**：无异常零弹窗直通；有重叠或落后弹黄色提示条（提供一键协调/一键更新基线 +「知晓并继续」）。 |
| **⑤** | **完成粗记实际用时 + 历史中位数估时** | 任务按 30 分钟静默切片自动粗算活跃跨度（0.5h 步进，一键提交面板可改/可删），随提交写入 `.ai/changes/`；同步提取**去身份化**工时样本，估时取历史相似任务 **P25~P75 中位数区间**。 | **样本 `< 5` 条（冷启动 `< 3` 条）强制明示「样本不足」**，严禁大模型拍脑袋编造精确工时；样本表物理不含 `user_id`，根绝监工。 |

### 0.3 投入产出与分期节奏
- **架构零增重**：Hub 维持零 Git 依赖、零代码落盘、零模型密钥；正文内容寻址去重使三套环境快照仅占约 `1.2x` 单份存储。
- **Token 可控**：影响分析走 `0-Token Rust 预筛 + 极薄指针注入 + 10 轮封顶`，单单非缓存输入控制在 `~2k–6.5k tok`；批量拆解默认走 0-Token 规则预判 + 按需深析。
- **四期渐进交付**：**Phase 1** 环境分支快照隔离 → **Phase 2** 项目动态时间线与活跃工作面 → **Phase 3** 用时粗记入 `.ai` 与中位数估时引擎 → **Phase 4** 提单只读影响分析与认领非阻断预警闭环。

---

## 1. 总体架构与双轨数据流

```mermaid
flowchart LR
    subgraph DevNode["研发桌面端 (已绑本地 Git 仓 · Runner)"]
        GitObj["本地 Git 对象库 (origin/test, staging, prod, feat/*)"]
        CommitFlow["一键提交 / pre-commit (.ai/changes + 粗计用时)"]
        ImpactRunner["只读影响分析 Agent (分级注入 · 6/10轮限轮)"]
        Precheck["认领/派活预检 (本地 rev-list 落后检查)"]
    end

    subgraph Hub["DevPulse Hub (轻量单二进制 + SQLite · 不直拉 Git)"]
        EnvKB["环境隔离知识库 (test / staging / prod + SHA256 Blob池)"]
        Pulse["项目动态聚合表 (变更摘要 / 胶囊 / 最近提交)"]
        Footprint["进行中工作面表 (端 / 模块 / 候选与已改路径)"]
        EffortPool["去身份化工时样本池 (P25 / P50 / P75 统计)"]
        Capsules["#H-xx 胶囊 & 影响分析快照 & 飞书卡片同步"]
    end

    subgraph RepoFree["运维 / QA / PM / 管理端 (免本地仓库 · Tier-C)"]
        EnvViewer["知识库阅读与问答 (按基准/所选环境切换)"]
        TimelineUI["项目动态时间线 (按端看各分支最近干了什么)"]
        IntakeUI["飞书 / 工作台提单 (看影响面、暗坑与工时区间)"]
    end

    GitObj -- "环境分支零检出提取 Markdown (脱敏增量)" --> EnvKB
    CommitFlow -- "push 后上报变更流水摘要 + 最近提交 (不含正文/补丁)" --> Pulse
    CommitFlow -- "匿名提取已完成任务工时样本" --> EffortPool
    Capsules -- "派发只读分析 (带历史工时统计基线)" --> ImpactRunner
    ImpactRunner -- "回写影响端/模块/接口/暗坑/工时区间" --> Capsules
    DevNode -- "认领/执行中同步模块与路径足迹" --> Footprint
    Footprint -- "重叠预警 (不阻断)" --> Precheck
    EnvKB --> EnvViewer
    Pulse --> TimelineUI
    Capsules --> IntakeUI
```

### 1.1 四条不可逾越的架构红线
1. **Hub 绝不直拉 Git**：不安装 `git` 客户端、不挂载裸仓库镜像、不在服务端保存 GitLab/GitHub 代码拉取 Token。所有 Git 信息由已授权研发桌面端从本机 Git 对象库只读提取并经双端脱敏门禁（`detect_secret_reason`）后上报。
2. **环境分支存“全量知识快照”，功能分支只传“动态事件摘要”**：严格隔离长生命周期环境真相与短生命周期开发分支动态，彻底消灭功能分支未定稿文档污染运维/测试知识库的问题。
3. **不搬源码、不传会话、不劫持订阅**：只读影响分析在研发本机复用官方已登录 CLI（`codex app-server` / `claude` 等）执行，Hub 仅接收结构化结论 JSON。
4. **反监工物理隔离**：工时样本落入 `.ai/changes/` 供工程复盘，同步至 Hub 的统计样本表**物理不设 `user_id` 字段**，不提供任何按成员统计耗时、提交量或效率排行的 API 与界面。

---

## 2. 数据模型详细设计

所有新增与扩展表均遵循现有约定：主键 `TEXT`（UUIDv7），业务时间戳 `INTEGER`（毫秒 Unix 时间戳 `now_ms()`），JSON 扩展列配默认值确保向后兼容。

### 2.1 Hub 共享知识库：按 `项目 + 环境分支` 隔离 + 内容寻址去重（定调①）

#### (1) 项目环境分支配置表 `hub_project_env_branches`（Hub SQLite）
并在 `hub_projects` 补列 `default_env_key TEXT NOT NULL DEFAULT 'prod'`、`impact_policy TEXT NOT NULL DEFAULT 'auto_on_intake'`。

```sql
-- 项目环境槽位与分支映射表（每项目默认初始化 test / staging / prod 三槽位，管理员可改）
CREATE TABLE IF NOT EXISTS hub_project_env_branches (
  project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  env_key           TEXT NOT NULL, -- 规范小写标识：'test' | 'staging' | 'prod' 或自定义如 'uat'
  label             TEXT NOT NULL, -- 展示名：'测试环境' | '灰度/预发' | '生产环境'
  branch_ref        TEXT NOT NULL, -- 绑定的远端分支名，如 'test' | 'gray' | 'main'（支持精确名或 'release/*' 取最新活跃分支）
  is_default        INTEGER NOT NULL DEFAULT 0, -- 是否为免仓库成员默认基准环境（同项目仅 1 条为 1）
  sort_order        INTEGER NOT NULL DEFAULT 0,
  head_commit       TEXT,          -- 最近一次成功同步知识快照的 Git Commit SHA
  head_commit_at    INTEGER,       -- 该 Commit 的 Git 提交毫秒时间戳（用于防旧分支倒退覆盖）
  doc_count         INTEGER NOT NULL DEFAULT 0,
  last_synced_at    INTEGER,
  last_synced_by    TEXT,
  updated_at        INTEGER NOT NULL,
  PRIMARY KEY (project_id, env_key)
);
CREATE INDEX IF NOT EXISTS idx_hub_proj_envs_default
  ON hub_project_env_branches(project_id, is_default DESC, sort_order ASC);
```

#### (2) 知识库正文内容寻址池 `hub_kb_blobs` 与 `hub_kb_entries` 环境维度升级（Hub SQLite）
由于 `test / staging / prod` 三个环境分支间约 75%~90% 的文档内容完全一致，引入 `hub_kb_blobs` 按 `content_sha256` 存储唯一正文，避免 SQLite 体积三倍膨胀；同时将 `hub_kb_entries` 的唯一键从 `(scope, project_id, path)` 升级为 **`(scope, project_id, env_key, path)`**：

```sql
-- 正文去重存储池：多环境相同 SHA-256 的 Markdown 仅存 1 份物理文本
CREATE TABLE IF NOT EXISTS hub_kb_blobs (
  content_sha256 TEXT PRIMARY KEY,
  content        TEXT NOT NULL,
  byte_len       INTEGER NOT NULL,
  created_at     INTEGER NOT NULL
);

-- 重建升级后的 hub_kb_entries（旧库迁移时将既有 repo_sync 条目的 env_key 回填为项目 default_env_key，其余保留 ''）
CREATE TABLE IF NOT EXISTS hub_kb_entries (
  id             TEXT PRIMARY KEY,
  scope          TEXT NOT NULL CHECK (scope IN ('team','project')),
  project_id     TEXT NOT NULL DEFAULT '',
  -- env_key 规则：
  --   scope='team' -> ''（全局共用）
  --   source_kind IN ('feishu','capsule') -> ''（项目全环境共享叠加层）
  --   source_kind='manual' -> ''（默认全环境可见）或指定 'test'/'staging'/'prod'（环境专属运维文档）
  --   source_kind='repo_sync' -> 必填目标环境槽位，如 'test' | 'staging' | 'prod'
  env_key        TEXT NOT NULL DEFAULT '',
  source_branch  TEXT, -- repo_sync 对应的实际分支名（如 'release/2026-12'）
  path           TEXT NOT NULL,
  source_kind    TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
  title          TEXT NOT NULL,
  category       TEXT NOT NULL DEFAULT 'guide',
  policy         TEXT NOT NULL DEFAULT 'normal',
  covers_json    TEXT NOT NULL DEFAULT '[]', -- 解析自 frontmatter covers，供 Hub/免仓库快速匹配暗坑与契约
  tags_json      TEXT NOT NULL DEFAULT '[]',
  content_sha256 TEXT NOT NULL REFERENCES hub_kb_blobs(content_sha256),
  git_commit     TEXT,
  source_ref     TEXT,
  source_url     TEXT,
  version        INTEGER NOT NULL DEFAULT 1,
  updated_by     TEXT NOT NULL,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  deleted_at     INTEGER,
  UNIQUE(scope, project_id, env_key, path)
);
CREATE INDEX IF NOT EXISTS idx_hub_kb_proj_env
  ON hub_kb_entries(scope, project_id, env_key, updated_at DESC);
```
> **平滑兼容**：`GET /api/kb/entries` 返回 JSON 时通过 `JOIN hub_kb_blobs` 拼回 `content` 字段，老版本桌面端未传 `env_key` 参数时自动回退读取该项目的 `default_env_key` + `env_key=''` 共享层，前后端协议 100% 兼容。

---

### 2.2 项目动态聚合表 `hub_project_activities`（定调②）

功能分支不入 `hub_kb_entries`，而是将 **`.ai/changes/` 变更流水条目**、**最近推送提交摘要**、**`#H-xx` 胶囊事件**与**环境快照更新**统一写入 `hub_project_activities`，支撑按项目、按端、按分支、按事件类型的高速游标时间线查询：

```sql
CREATE TABLE IF NOT EXISTS hub_project_activities (
  id              TEXT PRIMARY KEY,
  project_id      TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  dedup_key       TEXT NOT NULL, -- 幂等去重键：'chg:<fp>' | 'commit:<sha>' | 'cap:<cap_id>:<ev>' | 'kb:<env>:<sha>'
  kind            TEXT NOT NULL CHECK (kind IN ('change_record','git_commit','capsule_event','kb_snapshot')),
  branch          TEXT,          -- 如 'feat/order-partial-refund' 或 'test'
  env_key         TEXT,          -- 若该分支命中环境槽位则填 'test'|'staging'|'prod'，功能分支为 NULL
  commit_sha      TEXT,
  capsule_id      TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no      INTEGER,
  actor_user_id   TEXT,          -- Hub 成员 ID（未映射的 Git 提交人可为空）
  actor_name      TEXT NOT NULL, -- 展示名（成员名或 Git author name，不含邮箱防抓取）
  title           TEXT NOT NULL, -- 一句话摘要（如提交首行或胶囊动作标题，<= 200 字）
  summary         TEXT NOT NULL DEFAULT '', -- 精炼中文说明（如变更记录摘要、影响面简述，<= 600 字，绝不含源码补丁）
  ends_json       TEXT NOT NULL DEFAULT '[]', -- 归属端列表，如 ["backend","frontend-admin"]
  modules_json    TEXT NOT NULL DEFAULT '[]', -- 涉及的 2~3 级模块目录，如 ["backend/src/order"]（最多 8 个）
  files_count     INTEGER NOT NULL DEFAULT 0,
  additions       INTEGER NOT NULL DEFAULT 0,
  deletions       INTEGER NOT NULL DEFAULT 0,
  source_url      TEXT,          -- 可选关联飞书单据链接
  occurred_at     INTEGER NOT NULL, -- 业务发生毫秒时间（提交时间 / 胶囊动作时间）
  created_at      INTEGER NOT NULL,
  UNIQUE(project_id, dedup_key)
);
CREATE INDEX IF NOT EXISTS idx_hub_proj_act_timeline
  ON hub_project_activities(project_id, occurred_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_hub_proj_act_branch
  ON hub_project_activities(project_id, branch, occurred_at DESC) WHERE branch IS NOT NULL;
```
- **自动保留策略**：`prune_events` 每小时定时清理 `occurred_at < now - 90 * 86_400_000`（90 天前）的 `git_commit` 类高频动态，保留 `change_record` 与 `capsule_event` 180 天，确保表体积恒定轻量。

---

### 2.3 提单影响分析与粗估工时模型 `capsule_impacts`（定调③）

在 Hub 为 `#H-xx` 胶囊建立 1:1 影响分析表 `capsule_impacts`（同时序列化注入 `GET /api/capsules` 的 `impact` 字段与 `CapsuleContext.impact` 跨端结构）：

```sql
CREATE TABLE IF NOT EXISTS capsule_impacts (
  capsule_id           TEXT PRIMARY KEY REFERENCES capsules(id) ON DELETE CASCADE,
  project_id           TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  status               TEXT NOT NULL CHECK (status IN ('queued','running','done','failed','skipped')),
  analysis_basis       TEXT NOT NULL DEFAULT 'repo_full'
                       CHECK (analysis_basis IN ('repo_full','hub_kb_only','rule_only')),
  base_env_key         TEXT, -- 分析所依据的基准环境，如 'prod' 或 'test'
  base_commit          TEXT, -- 分析时的基准分支 SHA
  runner_user_id       TEXT, -- 实际执行本次只读分析的桌面端节点所属成员（仅排障审计用）
  input_fingerprint    TEXT NOT NULL, -- sha256(project_id + base_commit + title + body) 防重跑
  affected_ends_json   TEXT NOT NULL DEFAULT '[]', -- [{"id":"backend","name":"后端"},{"id":"admin","name":"管理端"}]
  affected_modules_json TEXT NOT NULL DEFAULT '[]', -- ["backend/src/order", "frontend-admin/src/pages/order"]
  candidate_paths_json TEXT NOT NULL DEFAULT '[]', -- 预判大概率触及的相对文件路径（最多 20 条，供认领冲突预检）
  affected_apis_json   TEXT NOT NULL DEFAULT '[]', -- [{"method":"POST","path":"/api/orders/refund","doc":"@apifox/..."}]
  pitfalls_json        TEXT NOT NULL DEFAULT '[]', -- [{"title":"退款幂等锁失效","doc_path":"docs/pitfalls/refund.md","note":"..."}]
  missing_questions_json TEXT NOT NULL DEFAULT '[]', -- 信息缺失追问（最多 3 条）
  complexity_tier      TEXT CHECK (complexity_tier IN ('S','M','L','XL')),
  est_min_mins         INTEGER, -- 预计工时下限（分钟），样本不足且无法区间化时可由经验粗区间填充并标明
  est_median_mins      INTEGER, -- 历史相似任务中位数（分钟），样本不足时为 NULL
  est_max_mins         INTEGER, -- 预计工时上限（分钟）
  est_sample_count     INTEGER NOT NULL DEFAULT 0, -- 命中的有效历史相似任务样本数
  est_confidence       TEXT NOT NULL DEFAULT 'insufficient_sample'
                       CHECK (est_confidence IN ('historical_median','project_fallback','insufficient_sample')),
  est_basis_note       TEXT NOT NULL DEFAULT '', -- 人类可读依据，如 '基于同模块 7 条历史任务中位数' 或 '历史同类样本仅 2 条（不足 5 条），仅展示复杂度参考'
  summary_markdown     TEXT NOT NULL DEFAULT '', -- 精炼影响结论（<= 800 字，直接嵌入飞书卡片与胶囊头部）
  token_non_cached     INTEGER, -- 本次只读分析实耗非缓存输入 Token（用于成本监控）
  tool_calls           INTEGER, -- 本次只读分析调用工具轮数
  started_at           INTEGER,
  completed_at         INTEGER,
  updated_at           INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_capsule_impacts_queue
  ON capsule_impacts(project_id, status, updated_at ASC) WHERE status IN ('queued','running');
```

---

### 2.4 进行中任务活跃工作面表 `hub_active_footprints`（定调④）

用于认领胶囊或新建任务时的**文件/模块重叠冲突检测**（仅保存进行中状态，任务一旦标记完成/归档/取消或超过 14 天无心跳即自动移出活跃检测集）：

```sql
CREATE TABLE IF NOT EXISTS hub_active_footprints (
  id                 TEXT PRIMARY KEY, -- 对应客户端本地 task_id 或 'cap:<capsule_id>'
  project_id         TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  user_id            TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  capsule_id         TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no         INTEGER,
  display_label      TEXT NOT NULL, -- 优先 '#H-42 订单部分退款'，无胶囊时为脱敏任务简称（成员可设仅暴露模块不暴露标题）
  work_branch        TEXT,          -- 如 'feat/order-partial-refund'
  base_branch        TEXT,          -- 切出基线分支，如 'test'
  base_commit        TEXT,          -- 切出时的基线 SHA
  status             TEXT NOT NULL CHECK (status IN ('claimed','running','idle_dirty','done')),
  ends_json          TEXT NOT NULL DEFAULT '[]',
  modules_json       TEXT NOT NULL DEFAULT '[]', -- 2~3 级模块路径前缀
  paths_json         TEXT NOT NULL DEFAULT '[]', -- 已改动 + 计划触及的相对文件路径（过滤敏感路径，最多 60 条）
  started_at         INTEGER NOT NULL,
  last_heartbeat_at  INTEGER NOT NULL,
  completed_at       INTEGER
);
CREATE INDEX IF NOT EXISTS idx_hub_footprints_active
  ON hub_active_footprints(project_id, status, last_heartbeat_at DESC) WHERE status <> 'done';
```

---

### 2.5 实际用时记录与去身份化工时样本模型（定调⑤）

分为**本机任务活跃计时（SQLite 迁移 `0014`）**、**Git 仓库 `.ai/changes/` 归档格式**与**Hub 去身份化样本池 `hub_effort_samples`** 三层：

#### (1) 本机 SQLite 追加迁移 `0014_task_effort_tracking`（`crates/devpulse-core/src/store/migrations.rs`）
```sql
-- 记录任务的活跃工作段心跳与最终确认粗计用时（仅留本机，不进 change_log 个人同步）
ALTER TABLE tasks ADD COLUMN linked_capsule_id TEXT;
ALTER TABLE tasks ADD COLUMN linked_capsule_no INTEGER;
ALTER TABLE tasks ADD COLUMN active_duration_mins INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN manual_duration_mins INTEGER; -- 用户在一键提交面板手改覆盖值（NULL 表示用自动粗计值）
ALTER TABLE tasks ADD COLUMN last_active_seg_at INTEGER;
```
- **本机活跃跨度粗算规则（零后台键鼠监控）**：
  - 仅在发生以下**本机工程事件**时打点更新活跃段：① `turn` 启动/运行/结束（`turns.started_at ~ ended_at`）；② 任务工作区检测到文件保存 diff 变化；③ 任务内执行一键提交或 Git 提交。
  - 相邻事件间隔 `<= 30 分钟` 归入同一连续活跃段；间隔 `> 30 分钟` 自动切段剔除空档；每段首事件补偿 `+10 分钟` 读码理解缓冲（单次独立提交下限 `15 分钟`），按 `15 分钟 / 0.5h` 步进取整。

#### (2) `.ai/changes/<end>/YYYY-MM.md` 变更记录扩展契约（向下兼容 `commit_flow.rs`）
在现有变更条目上新增一行人类可读的 `- **实际用时**：...`，并在底部 HTML 指纹注释追加键值元数据（不影响 Markdown 渲染，且天然带有 `policy: demoted` 不挤占日常派活预算）：

```markdown
## 2026-12-24 19:30 · feat(backend,admin): 订单部分退款与状态回写

- **归属端**：跨端（后端、管理端）
- **关联任务**：#H-45 订单部分退款支持（REQ-108）
- **分支**：`feat/order-partial-refund`
- **变更统计**：6 个文件（+184 / -32）
- **实际用时**：约 2.5h（活跃粗计）
- **主要文件**：`backend/src/order/refund.rs` (M)、`frontend-admin/src/pages/OrderRefund.tsx` (M) 等共 6 个文件
<!-- devpulse-change-fp: 9f3a1c2e8b4d7012 | kind=feat | ends=backend,frontend-admin | modules=backend/src/order,frontend-admin/src/pages/order | files=6 | loc=216 | actual_mins=150 | ref=H-45 -->
```

#### (3) Hub 去身份化工时样本池 `hub_effort_samples`（物理无 `user_id` 列）
```sql
CREATE TABLE IF NOT EXISTS hub_effort_samples (
  project_id     TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  change_fp      TEXT NOT NULL, -- 对应 devpulse-change-fp，幂等防重复统计
  task_kind      TEXT NOT NULL CHECK (task_kind IN ('feat','fix','refactor','perf','other')),
  end_count      INTEGER NOT NULL DEFAULT 1,
  ends_json      TEXT NOT NULL DEFAULT '[]',
  modules_json   TEXT NOT NULL DEFAULT '[]',
  files_count    INTEGER NOT NULL DEFAULT 1,
  loc_changed    INTEGER NOT NULL DEFAULT 0,
  actual_mins    INTEGER NOT NULL CHECK (actual_mins BETWEEN 10 AND 4800), -- 过滤 <10m 琐碎提交与 >80h 异常脏值
  recorded_at    INTEGER NOT NULL,
  PRIMARY KEY (project_id, change_fp)
);
CREATE INDEX IF NOT EXISTS idx_hub_effort_lookup
  ON hub_effort_samples(project_id, task_kind, end_count, recorded_at DESC);
```

---

## 3. 同步协议与权限体系

### 3.1 环境分支知识快照同步协议（零检出提取 + 防倒退门禁）

```mermaid
sequenceDiagram
    participant Git as "本地 Git 对象库"
    participant Desktop as "研发桌面端 (Runner)"
    participant Hub as "DevPulse Hub"
    participant Ops as "免仓库成员 (运维/QA/PM)"

    Desktop->>Hub: "1. GET /api/projects/{id}/envs (获取 test/staging/prod 分支映射与当前 head_commit)"
    Hub-->>Desktop: "envs: [{env_key:'prod', branch_ref:'main', head_commit:'a1b2', head_commit_at:1766...}]"
    Desktop->>Git: "2. 只读解析 refs/remotes/origin/main (git merge-base --is-ancestor a1b2 local_sha)"
    alt "本地远端跟踪引用落后于 Hub head_commit"
        Desktop-->>Desktop: "跳过该环境上报 (防未 fetch 的旧仓库倒退覆盖团队快照)"
    else "本地引用更新或首次同步"
        Desktop->>Git: "3. git ls-tree + cat-file --batch 零检出读取 docs/ 与 .ai/ 并跑敏感扫描"
        Desktop->>Hub: "4. POST /api/kb/sync {project_id, env_key:'prod', source_branch:'main', git_commit, commit_at, prune_repo_paths:true, entries}"
        Hub->>Hub: "校验权限 + 敏感内容二次拦截 + commit_at 防倒退 + hub_kb_blobs 去重落库"
        Hub-->>Ops: "5. SSE 广播 kb.updated (project_id, env_key:'prod')"
    end
```

1. **触发时机**：
   - 研发在桌面端完成 **一键推送（`git push`）** 且推送目标分支命中任一环境槽位（如推了 `test` 或合入 `main` 推送）时，后台静默增量同步该环境槽位；
   - 研发在「项目知识库」点「同步共享知识库」时，自动遍历本机已存在的各环境跟踪分支（`origin/test`、`origin/gray`、`origin/main`），一次性把本地领先的环境槽位全部增量对齐到 Hub，**完全无需切换当前正在写代码的功能分支工作区**！
2. **防倒退并发冲突规则（`409 StaleSnapshot`）**：
   - 若请求未带 `force_reset: true`，而 `req.commit_at < db.head_commit_at`：Hub 返回 `409 Conflict`（提示先 `git fetch`）；
   - 当环境分支发生真实的 `git revert`（新提交回滚，此时新 commit 的 `commit_at > db.head_commit_at`）可正常通过；若发生极罕见的管理员强推回滚历史（`reset --hard` 导致时间戳变小），仅允许 `admin / maintainer` 显式勾选「强制重置此环境快照（`force_reset: true`）」覆写。

### 3.2 功能分支动态与工时样本上报协议
- **`POST /api/projects/{id}/activities/batch`**：
  - 触发时机：桌面端执行「推送（Push）」成功后，或后台检测到当前分支 `origin/<branch>` 游标推进时（**本地未推送的 commit 默认不上报**）；
  - 上报载荷：本次新推送的最近 `<= 20` 条非琐碎 `git_commit` 元数据 + 本次涉及的 `.ai/changes/` 新增条目摘要（`change_record`）+ 从 `devpulse-change-fp` 提取的匿名 `effort_samples`；
  - 服务端按 `(project_id, dedup_key)` `INSERT OR IGNORE` 幂等落库，并向该项目在线成员广播 SSE `activity.updated`。

### 3.3 提单只读影响分析与认领冲突预检协议
1. **影响分析派发与回传**：
   - 提单入库（飞书 `@机器人 提单` / 网页或桌面新建待认领胶囊 / 需求拆解确认）→ Hub 同事务插入 `capsule_impacts(status='queued')` 并通过 SSE `impact.queued` 唤醒该项目一个最优在线 Runner；
   - Runner 原子抢占：`POST /api/capsules/{id}/impact/claim`（`queued -> running`，防多台研发电脑重复跑同一单浪费 Token！超时 180 秒未回传自动释放回 `queued`）；
   - Runner 完成只读分析后回传：`POST /api/capsules/{id}/impact/result` → Hub 更新 `capsule_impacts`、写入一条动态流、若有飞书关联卡片则调用 `api.patch_card` 原位刷新影响面与工时区间。
2. **认领与派活冲突预检**：
   - **`GET /api/capsules/{id}/claim-precheck`**：返回①同项目 `hub_active_footprints` 中与本胶囊 `candidate_paths / affected_modules` 重叠的活跃任务列表（区分 `file_overlap` 与 `module_overlap`）；②该项目各环境分支在 Hub 记录的最新 `head_commit` 与更新时间（供客户端结合本地 `git rev-list` 联合判定本地基线是否落后）；
   - **`POST /api/projects/{id}/footprints/heartbeat`**：研发认领胶囊（服务端已自动创建初始 `claimed` 足迹）后，桌面端绑定任务/分支时幂等更新 `work_branch / base_commit / modules / paths`，任务完成或归档时发送 `status='done'` 立即释放足迹。

### 3.4 角色与权限控制矩阵

| 资源 / 动作 | 团队管理员 (`admin`) | 项目维护者 (`maintainer`) | 项目研发 (`developer`) | 项目免仓库成员（运维/QA/PM） | 非该项目成员（`private` 项目） |
| --- | :---: | :---: | :---: | :---: | :---: |
| 配置环境分支映射与**默认基准环境** | ✅ | ✅ | ❌（只读） | ❌（只读） | ❌ (`403`) |
| 强制重置回滚环境快照 (`force_reset`) | ✅ | ✅ | ❌ | ❌ | ❌ (`403`) |
| 上报环境分支 `repo_sync` 知识快照 | ✅ | ✅ | ✅（防倒退校验） | ❌（无本地仓） | ❌ (`403`) |
| 切换环境阅读知识库 / 问知识库 | ✅ | ✅ | ✅ | ✅（默认打开基准环境） | ❌ (`403`) |
| 查看项目动态时间线（按端/分支） | ✅ | ✅ | ✅ | ✅ | ❌ (`403`) |
| 提单并触发/重跑只读影响分析 | ✅ | ✅ | ✅ | ✅ | ❌ (`403`) |
| 认领胶囊、查看重叠冲突预警与上报足迹 | ✅ | ✅ | ✅ | 仅提单/评论（可认领免仓跟进单） | ❌ (`403`) |
| 查看按人汇总的工时/代码量排行 | **🚫 物理无此接口** | **🚫 物理无此接口** | **🚫 物理无此接口** | **🚫 物理无此接口** | **🚫** |

---

## 4. UI 入口与关键交互设计

全部嵌入现有桌面端页面骨架，**不增加顶层一级导航项**，保持工作台清爽克制：

### 4.1 「项目知识库」页（`DocsPage.tsx`）
1. **顶栏环境快照切换器（紧邻项目下拉框右侧）**：
   - 胶囊分段控件：`[生产 prod · 基准] [灰度预发 staging] [测试 test]`（若已绑本地仓库，最左侧带 `[本地工作区]` 视图，方便研发对比本地当前分支与线上各环境快照）；
   - **免仓库成员（运维/QA/PM）**：进入页面默认自动选中管理员设定的 `基准` 环境（如 `生产 prod`），副标题清晰展示 `当前口径：生产环境 (main @ 726173c · 15 分钟前同步)`，彻底杜绝看错分支文档；
   - **「问知识库」联动**：右侧问答面板顶部同步高亮当前回答所基于的环境徽标（如 `基于：灰度预发快照 + 团队公共规范`），切换环境可一键重问对比差异。
2. **「项目动态」子视图（升级原仅限本地仓的「项目历史」）**：
   - 原 `ProjectHistoryPanel` 仅绑定本地 Git 仓可用；现为所有团队项目成员（含免仓库成员）开放 **「项目动态」** 页签：
   - 顶部支持按 **端筛选（全部 / 用户端 / 管理端 / 后端 / 跨端）**、**来源筛选（变更记录 / 协作胶囊 / 最近提交 / 环境快照）** 与 **分支筛选**；
   - 按天时间轴展示各端刚推上来的功能分支变更摘要与胶囊进展，运维和前端一眼看清“后端 10 分钟前在 `feat/pay-v2` 改了退款回调接口”。

### 4.2 「团队 → 项目管理」页（`TeamPage.tsx`）
- 在项目卡片的「管理 / 设置」弹窗中新增 **「环境分支与影响分析策略」** 分组：
  - 环境槽位表格：可编辑 `test / staging / prod` 对应的分支名（如 `test`、`gray`、`main`）、单选设为 **「免仓库默认基准」**、查看各环境当前快照 Commit 与文档篇数；
  - 提单影响分析模式单选：`提单自动只读分析（推荐）` / `仅手动点击触发` / `仅零 Token 规则与历史工时匹配`。

### 4.3 「协作胶囊 / 待认领池」（`CapsulesPage.tsx`）与飞书交互卡片
1. **影响分析与工时区间结构化摘要卡（位于胶囊详情正文上方 & 飞书提单回复卡中部）**：
   - **影响面行**：`🎯 影响端：[后端] [管理端]` · `📦 模块：backend/src/order 等 2 处` · `🔌 接口：POST /api/orders/refund`；
   - **历史暗坑高亮条（命中时醒目琥珀色展示）**：`⚠️ 历史暗坑：退款幂等锁曾在并发回调下失效（点击查看 docs/pitfalls/refund-lock.md / #H-12）`；
   - **粗估工时胶囊**：
     - 样本充足时：`⏱️ 预计 1.5h ~ 3.5h（中位数 2.2h · 基于同模块 8 条历史任务）`；
     - 样本不足时：`⏱️ 历史样本不足（同类仅 2/5 条）· 规模初判 M（跨 2 端 / 约 3~5 文件，经验参考半天~1天）`；
   - 右上角提供轻量 `↻ 重新分析` 按钮（需求描述补充后可手动刷一次）。
2. **认领 / 转任务时的非阻断冲突与分支落后提示条（`ClaimConflictBanner`）**：
   - 点击「认领并派活」或从胶囊跳往 `NewTaskPage.tsx` 时，若预检发现重叠或落后，展开嵌入式黄色提示卡片（不锁按钮）：
     - `⚠️ 文件重叠提醒：与 爱丽丝 进行中的 #H-42（分支 feat/order-audit）在 backend/src/order/refund.rs 重叠` → 附 `[给 #H-42 留评协调]`；
     - `⚠️ 基线落后提醒：本机 origin/test 落后团队最新快照 9 个提交` → 附默认勾选 `[✓ 先 git fetch 并基于最新 origin/test 创建隔离分支]`；
     - 主操作按钮始终可用：**`[知晓并继续认领派活]`**。

### 4.4 「任务改动面板 → 一键提交」（`TaskPage.tsx` / `GitPage.tsx`）
- 在一键提交预览区（`.ai/changes/` 归档预览上方）新增一行轻量胶囊：
  - `⏱️ 本次实际用时（写入 .ai 变更记录供排期估算）：[ 约 2.0h ▾ ]  [× 本次不记]`；
  - 默认填入自动粗算的活跃跨度，研发可 1 秒点选调整（`0.5h / 1h / 2h / 4h / 1d / 自定义`）或点 `×` 跳过，确认提交后随 `.ai/changes/<end>/YYYY-MM.md` 同一次 commit 落盘。

---

## 5. Token 成本控制方案（分级注入 + 只读硬限轮）

直接建立在 `v2-rust` 已落地的 `INJ-01~06`（`ExplorerTier × TaskProfile` 二维分级注入）底座之上，新增第 6 个任务档位 **`TaskProfile::ImpactAnalysis`**，通过**四道成本闸门**把单次提单分析的 Token 压到极致：

### 5.1 第一道闸：Agent 启动前 0-Token Rust 确定性预筛（`< 15ms`）
在调用任何大模型前，Runner 先用纯 Rust 完成 3 件事：
1. **端映射与目录骨架预裁剪**：调用 `history::detect_ends` 生成项目的端前缀表与 2 级模块目录清单（约 `180 tok`），让模型无需跑 `ls / find` 盲扫全仓目录；
2. **暗坑与接口契约强门槛预筛**：按提单标题/正文词元扫描 `pitfall / rejected / @capsules` 与 `contract / @apifox` 的 `covers + tags + title`（执行 `INJ-02` 强门槛 `hc >= 1 && idf_score >= 5.0`），仅提取 Top-4 暗坑指针与 Top-5 接口指针；
3. **工时统计 100% 零 Token 化**：由 Rust 直接查询 `hub_effort_samples`（及本地 `.ai/changes/` 索引）算出 `P25 / P50 / P75 / N`；**绝不把 `.ai/changes/` 历史流水喂给大模型去算工时**，大模型只输出复杂度档位 `S/M/L/XL` 与受影响端/模块，最终工时区间由 Rust 确定性合成！

### 5.2 第二道闸：`TaskProfile::ImpactAnalysis` 专属极简注入预算表

| 执行运行态 | L0 规范注入 | L1 索引注入 | 首轮知识总顶 (`first_turn_max`) | 系统/阶段指令 | `devpulse_kb` MCP 挂载 |
| --- | --- | --- | ---: | --- | --- |
| **Tier-A 本地有仓**<br>*(Codex / Claude 等)* | **`0 tok` 写码/Git规范**<br>仅注端映射+2级模块表 (`≤ 250 tok`) | **`0 ~ 350 tok`**<br>*(仅强命中暗坑 ≤4 + 接口契约 ≤5)* | **`600 tok`** | 专用只读 JSON 直出指令 (`~220 tok`) | **无远端专有 overlay 时不挂 (`0 tok`)**，直接本地 `rg` 基准分支 |
| **Tier-B 弱探索有仓** | `overview` 摘要 + 端映射 (`≤ 450 tok`) | Top-8 相关架构/契约/暗坑 (`≤ 450 tok`) | **`900 tok`** | 同上 (`~220 tok`) | 挂载只读子集 |
| **Tier-C 免仓库降级**<br>*(仅查基准环境快照)* | 基准环境 `overview` + 端模块表 (`≤ 600 tok`) | Top-10 基准环境架构/契约/暗坑 (`≤ 500 tok`) | **`1,100 tok`** | 免仓粗分析 JSON 指令 (`~220 tok`) | 挂载（限定当前基准 `env_key`，省去 `read_incremental_diff` 工具 Schema） |

### 5.3 第三道闸：专属低推理强度与只读硬限轮（`guardrail.rs` 扩展）
相比普通只读定位任务（默认 25 轮收尾 / 40 轮停止），提单影响分析只求**定位到端、模块、关键接口与入口文件**，无需深追每一行实现细节，因此施加强限轮：

| 护栏参数 | 普通只读定位 (`Locate`) 现值 | **提单影响分析 (`ImpactAnalysis` · 有仓)** | **提单影响分析 (`ImpactAnalysis` · 免仓)** |
| --- | :---: | :---: | :---: |
| 默认推理强度 (`effort`) | `low` | **`low`**（锁死默认，省 60%+ 思考 Token） | **`low`** |
| 软收尾阈值 (`readonly_wrap_up_calls`) | `25` 次 | **`6` 次**（触发 `turn/steer` 立即输出 JSON） | **`3` 次** |
| 硬停止上限 (`readonly_stop_calls`) | `40` 次 | **`10` 次**（强制截断并提取已命中模块/路径） | **`5` 次** |
| 单单预期非缓存输入 (`input - cached`) | `~8k – 18k tok` | **`~3,500 – 6,500 tok`** | **`~2,000 – 3,500 tok`** |

### 5.4 第四道闸：防重复与批量防风暴机制
1. **输入指纹去重**：`input_fingerprint = sha256(project_id + base_commit + normalized_title + normalized_body)` 一致时直接复用已有分析结果，`0 Token`；
2. **原子单节点抢占**：同一张单在 Hub 仅允许 1 台在线 Runner `claim` 执行，杜绝群聊广播导致多台开发机并发跑同一单；
3. **批量需求拆解免二次烧钱**：在 `RequirementSplitPanel` 批量确认分发 N 条子需求时，默认直接复用拆解阶段已产出的 `suggested_end / suggested_module` + **0-Token Rust 暗坑 `covers` 匹配与历史中位数工时合成**生成初始影响卡；仅对用户单独点击「深度源码分析」的条目启动只读 Agent。

---

## 6. 分期实施顺序与验收标准

按模块解耦与依赖先后拆为 **4 个可独立合入、每期均可单独验收的阶段**：

```mermaid
flowchart LR
    P1["Phase 1: 环境分支知识快照隔离 (Hub KB + 零检出同步 + 环境切换 UI)"] --> P2["Phase 2: 项目动态聚合时间线 & 进行中工作面底座"]
    P2 --> P3["Phase 3: 任务用时粗记入 .ai/changes & 去身份化中位数估时引擎"]
    P3 --> P4["Phase 4: 提单只读影响分析闭环 & 认领冲突/落后非阻断预警"]
```

### Phase 1：环境分支知识快照隔离与基准切换（覆盖定调①）
- **改动范围**：
  - `crates/devpulse-hub/src/{kb.rs, projects.rs, main.rs}`：新增 `hub_project_env_branches`、`hub_kb_blobs`，升级 `hub_kb_entries` 四维唯一键与旧库平滑迁移，实现 `commit_at` 防倒退 `409` 校验与 `/api/projects/{id}/envs` 接口；
  - `crates/devpulse-runner/src/{git.rs, knowledge.rs}`：实现基于 `git ls-tree` + `git cat-file --batch` 从指定环境分支 ref 零检出提取已提交 Markdown，升级本地 `hub-kb/<space>/<proj>/envs/<env_key>` 镜像结构；
  - `apps/desktop/src-tauri/src/hub.rs`、`apps/desktop/src/pages/{DocsPage.tsx, TeamPage.tsx}`：团队项目环境映射配置 UI、知识库顶栏环境切换器与免仓库默认基准加载。
- **验收红线**：
  1. 同一项目 `test`、`staging`、`prod` 分支拥有不同内容的 `docs/api.md` 时，同步后三份快照互不覆盖，相同未改文档在 `hub_kb_blobs` 仅存 1 份；
  2. 研发当前停留在未提交脏改动的 `feat/xxx` 分支点同步或推送时，`feat/xxx` 的文档正文 **0 篇**进入 Hub，且各环境快照从对应远端跟踪分支准确提取；
  3. 模拟未 `git fetch` 的旧本地仓库同步环境快照，客户端自动跳过、服务端直调返回 `409`，线上新快照不被旧版本倒退覆盖；
  4. 免仓库账号打开知识库与「问知识库」，默认严格命中管理员设定的基准环境，切换至 `test` 后检索与问答结果即时切至 `test` 口径。

### Phase 2：功能分支动态聚合时间线与工作面足迹底座（覆盖定调② + ④底座）
- **改动范围**：
  - `crates/devpulse-hub/src/main.rs`（或抽独立 `crates/devpulse-hub/src/activity.rs`）：新增 `hub_project_activities` 与 `hub_active_footprints` 表、批量幂等上报接口、按端/分支/类型游标查询接口；
  - `crates/devpulse-runner/src/commit_flow.rs`、`apps/desktop/src-tauri/src/hub.rs`：在 `push` 完成后上报最近非琐碎提交与 `.ai/changes/` 条目摘要（不含源码补丁，本地未 push 提交不上报）；
  - `apps/desktop/src/components/ProjectHistoryPanel.tsx`、`DocsPage.tsx`、`TeamPage.tsx`：新增免仓库可用的「项目动态」时间线视图（支持按端、按分支、按事件类型筛选）。
- **验收红线**：
  1. 研发在 `feat/pay-v2` 提交但未 `push` 时，Hub 动态表无记录；执行一键推送后，免仓库成员与前端同事在 3 秒内（SSE）从「项目动态」看到对应端徽标、分支名、变更摘要与文件统计；
  2. 重复推送或多次同步同一分支，依赖 `dedup_key` 严格幂等零重复条目；全表抓包核验不含任何源码行与敏感路径。

### Phase 3：任务实际用时粗记入 `.ai` 与历史中位数估时引擎（覆盖定调⑤）
- **改动范围**：
  - `crates/devpulse-core/src/store/migrations.rs`：追加 `0014` 迁移记录本机活跃工作段；
  - `crates/devpulse-runner/src/{engine.rs, commit_flow.rs}`：实现 30 分钟静默切段的活跃跨度粗算、一键提交面板用时胶囊可改/可清、写入 `.ai/changes/<end>/YYYY-MM.md` 正文与 `actual_mins` 指纹元数据；
  - `crates/devpulse-hub/src/effort.rs`（新增）：`hub_effort_samples` 去身份化入库与相似任务 `P25 / P50 / P75` 分级统计器（含 `< 5` 条样本不足明示逻辑）。
- **验收红线**：
  1. 跨午休/跨夜挂起的任务，中间 `> 30min` 静默空档被准确剔除；一键提交面板可手动修改或点 `×` 不记用时；
  2. `hub_effort_samples` Schema 审查确认无 `user_id / actor` 字段，且无任何按人查询工时接口；
  3. 单测覆盖 3 类统计态：同模块样本 `>= 5` 输出准确 `[P25, P75]` 与 `P50`；同模块 `< 5` 但项目同类 `>= 5` 回退项目同类并明示；样本 `< 5`（尤其 `< 3`）强制返回 `insufficient_sample` 与中文样本不足说明，零伪造精确小时数。

### Phase 4：提单只读影响分析与认领冲突/落后非阻断预警（覆盖定调③ + ④闭环 + Token 验收）
- **改动范围**：
  - `crates/devpulse-runner/src/{knowledge.rs, guardrail.rs, engine.rs}`：新增 `TaskProfile::ImpactAnalysis` 分级注入档位、0-Token 前置暗坑/接口/工时预筛器、有仓 `6/10` 轮（免仓 `3/5` 轮）硬限轮与结构化 JSON 解析；
  - `crates/devpulse-hub/src/{feishu_bot.rs, feishu_sync.rs, requirements.rs, main.rs}`：`capsule_impacts` 队列派发、单节点原子抢占、结果回写胶囊与飞书卡片原位更新、`GET /api/capsules/{id}/claim-precheck`；
  - `apps/desktop/src/pages/{CapsulesPage.tsx, NewTaskPage.tsx}`：胶囊影响分析卡片展示、认领与新建任务时的文件/模块重叠与本地分支落后非阻断提示条（含一键 `fetch` 更新基线创建 worktree）。
- **验收红线**：
  1. **影响分析准确性与回写**：飞书或工作台提单后，在线 Runner 自动完成只读分析（工作区 `git status --porcelain` 保持 100% 干净），飞书卡片与 `#H-xx` 胶囊准确展示受影响端、模块、接口、命中的 `pitfall` 暗坑及含样本依据的工时区间；全员离线提单时状态为 `queued`，节点上线后自动补跑回填；
  2. **Token 成本红线**：实测 5 张真实业务提单（含单端 Bug 与跨端需求），Tier-A 单单工具调用中位数 `<= 6` 次（硬上限 `<= 10` 次），首轮知识与指令附加非缓存输入 `<= 900 tok`，单单总非缓存输入中位数 `<= 6,500 tok`；重复相同提单指纹 `0 Token` 复用；
  3. **非阻断冲突与落后预警**：构造研发 A 正在修改 `order/refund.rs`、研发 B 本地基线落后远端 3 个提交并认领触及同文件的胶囊——界面准确弹出文件重叠对象（`#H-xx` + 成员名）与落后 3 个提交的黄色警告条，且点击「知晓并继续」或「先更新基线并继续」均可顺畅创建任务，全程零硬阻断。
