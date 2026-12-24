---
category: decision
search_only: true
tags: ["多分支知识库", "环境快照", "演进合一", "按需Diff", "影响分析", "冲突预警", "工时估算", "Token控制"]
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
  - "crates/devpulse-runner/src/history.rs"
  - "crates/devpulse-runner/src/commit_flow.rs"
  - "crates/devpulse-runner/src/guardrail.rs"
  - "crates/devpulse-runner/src/engine.rs"
  - "apps/desktop/src-tauri/src/hub.rs"
  - "apps/desktop/src/pages/DocsPage.tsx"
  - "apps/desktop/src/components/ProjectHistoryPanel.tsx"
  - "apps/desktop/src/pages/CapsulesPage.tsx"
  - "apps/desktop/src/pages/TeamPage.tsx"
  - "apps/desktop/src/pages/NewTaskPage.tsx"
---
# devpulse：多分支环境知识快照、演进动态合一、提单影响分析与工时闭环方案

> **方案基线**：`v2-rust@726173c0`（衔接已落地的 M1–M4 团队共享知识库、项目历史按端时间线、飞书提单/需求拆解与 `INJ-01~06` 上下文分级注入）。本稿合并**管理汇报要点**与**完整工程设计**，本回合不改动代码；设置 `search_only: true` 防止方案自身被派活误注入。

---

## 0. 汇报要点速览（一页纸决策摘要）

### 0.1 解决的核心矛盾
在大项目、多人、多端（用户端 / 管理端 / 后端 / 移动端）、多分支并行场景下，团队同时也有大量单分支中小项目，面临四组现实矛盾：
1. **分支知识隔离 vs 中小项目零冗余**：大项目 `test / 预发 / 生产` 分支的 `.ai/` 与 `docs/` 不同，单份覆写会导致免仓库运维/QA 看错环境口径；但单分支小项目若强塞三套环境槽位与切换器又会制造界面负担。
2. **跨端知情权 vs Hub 极致轻量**：`devpulse-hub` 坚持单二进制 + SQLite，**绝不直拉 Git、不存全量 Diff 补丁**；各端既要知道未映射功能分支最近改了什么，又要在需要细看改动时有顺畅的按需查看路径。
3. **知识库与历史记录双轨割裂**：`.ai/changes/` 变更记录与 Git 提交历史本质是同一套项目演进事实，若拆成两处孤立展示会双倍刷屏，若无差别塞入派活上下文又会烧光 Token。
4. **盲目排期撞车 vs Token 成本与反监工底线**：提单缺影响面与暗坑预警、认领易撞文件或基于落后基线开发；同时必须**严控 AI Token 消耗**，且工时数据**只做历史相似任务中位数排期参考、物理杜绝个人绩效监控**。

### 0.2 核心定调与落地口径总表

| 模块 | 用户定调 | 核心工程解法 | 关键护栏 |
| --- | --- | --- | --- |
| **① 环境分支按需映射快照** | **不预设三套槽位**；管理员按项目将分支映射到环境角色（`test` / `预发` / `生产` 均可缺省），按分支名自动猜测默认可改；**每环境只认唯一主分支**；**单分支项目一份快照无切换器**；未映射分支进动态层。 | `hub_project_env_branches` 对 `(project_id, env_key)` 与 `(project_id, branch_name)` 双唯一约束（禁通配多分支竞态）；正文按 `hub_kb_blobs` SHA-256 去重；`env_count <= 1` 时 UI 自动隐藏环境切换器。 | 桌面端从本地 Git 对象库零检出提取指定环境主分支；服务端校验 `commit_at` 单调防未 `fetch` 旧库倒退覆盖（`409`）。 |
| **② 轻量动态与三级按需拉 Diff** | 未映射分支不合入文档正文，动态条目**只存标题 / 摘要 / 文件清单 / 分支 / 作者 / 提交号**，**Hub 绝不存全量 Diff**；详情三级按需拉取。 | ① **本地有仓**：直接本地 `git show` 读 Diff；<br>② **免仓库**：按 `sanitized_remote` 自动拼 GitLab / GitHub 提交链接；<br>③ **打不开链接**：向该项目在线有仓节点瞬时请求**脱敏限长 Diff 摘要**（Hub 仅内存转发不落库）。 | 本地未 `push` 的草稿提交不上报；代读请求严格校验项目成员权限、合法已推送 SHA 与敏感文件/密钥过滤。 |
| **③ 知识库与演进记录合一** | **默认重合一份**：`.ai/changes/` 变更记录即知识库「演进」类条目；项目历史由 **Git 提交 + 变更记录按提交号去重合并**；搜索/问答全覆盖；界面支持 **`全部 / 规范 / 演进`** 筛选。 | 同一次提交产生的 Git commit 与 `.ai/changes/` 条目按 `commit_sha` 归一为单张演进卡（融合业务摘要、端徽标、文件清单与用时）；**派活注入时普通演进流水默认不进 L1**，仅放行**里程碑**与 **14 天内强相关最近条目**（`<= 3 条 / 120 tok`）。 | 彻底消灭“知识库一套、项目历史另一套”的双倍刷屏，同时保住「问知识库」可答近期改动且日常改码零流水噪音。 |
| **④ 提单只读影响分析 + 粗估工时** | 提需求/Bug 单时只读 Agent 分析**影响端 / 模块 / 接口 / 历史暗坑** + **粗估工时区间**，回写飞书卡片与 `#H-xx` 胶囊。 | 在线有仓 Runner 原子单节点抢占（无有仓在线降级跑基准环境快照，全员离线排队补跑）；新增 `TaskProfile::ImpactAnalysis`：0-Token Rust 前置预筛 + 首轮知识 `≤ 600 tok` + `effort=low` + **有仓 6/10 轮（免仓 3/5 轮）硬限轮**。 | 单单非缓存输入控制在 `~2k–6.5k tok`；指纹幂等防重跑；批量需求拆解默认走 0-Token 规则匹配 + 按需点选深析。 |
| **⑤ 认领冲突预警 & 用时中位数闭环** | 认领查进行中任务**文件/模块重叠**与**基线分支落后**（**只警告不阻断**）；任务完成自动粗记实际用时进 `.ai/changes/`，按历史相似任务**中位数区间**估时，**样本不足明示**。 | `hub_active_footprints` 维护活跃任务路径/模块足迹；本机按 30 分钟静默切片粗算活跃用时（一键提交可改/可清）入 `.ai/changes/`；同步提取**物理无 `user_id`** 匿名样本入 `hub_effort_samples` 算 `P25~P75 / P50`。 | 认领无冲突零弹窗直通，有冲突弹黄条不锁按钮；相似样本 `< 5` 条（冷启动 `< 3` 条）强制明示「样本不足」，严禁拍脑袋编精确小时数。 |

---

## 1. 总体架构与双轨数据流

```mermaid
flowchart LR
    subgraph DevNode["研发桌面端 (已绑本地 Git 仓 · Runner)"]
        GitObj["本地 Git 对象库 (已映射环境主分支 + 未映射功能分支)"]
        CommitFlow["一键提交 / pre-commit (.ai/changes 演进条目 + 粗计用时)"]
        ImpactRunner["只读影响分析 Agent (分级注入 · 6/10轮限轮)"]
        DiffResponder["只读脱敏 Diff 摘要响应器 (git show + 密钥过滤 + 32KiB限长)"]
    end

    subgraph Hub["DevPulse Hub (轻量单二进制 + SQLite · 不直拉 Git · 不存全量 Diff)"]
        EnvMap["项目环境按需映射 (0..N 个环境角色 · 1环境=1精确主分支)"]
        EnvKB["环境知识快照 (hub_kb_entries + SHA256 Blob去重池)"]
        UnifiedEvo["演进动态聚合表 (按 commit_sha 去重合并: 标题/摘要/文件清单/分支/作者)"]
        Footprint["进行中工作面表 (端 / 模块 / 候选与已改路径)"]
        EffortPool["去身份化工时样本池 (无 user_id · P25/P50/P75)"]
        Capsules["#H-xx 胶囊 & 影响分析快照 & 飞书卡片同步"]
    end

    subgraph Viewer["全员工作台视图 (研发有仓 / 运维·QA·PM 免仓库)"]
        KBUI["项目知识库: [全部 | 规范 | 演进] + 多环境时显示环境切换器"]
        DiffFetch["三级按需看 Diff: ①本地 git -> ②GitLab/GitHub 链接 -> ③在线节点代读摘要"]
        ClaimUI["认领/派活预检黄条 (文件模块重叠 + 分支落后警告 · 不阻断)"]
    end

    GitObj -- "仅已映射环境主分支: 零检出增量同步 Markdown" --> EnvKB
    CommitFlow -- "push 后按 commit_sha 归一上报 (演进摘要 + 文件清单, 无补丁)" --> UnifiedEvo
    CommitFlow -- "匿名提取 actual_mins 样本" --> EffortPool
    Capsules -- "单节点抢占只读分析 (附 Rust 算好的历史工时基线)" --> ImpactRunner
    ImpactRunner -- "回写影响端/模块/接口/暗坑/工时区间" --> Capsules
    EnvMap --> EnvKB
    EnvKB --> KBUI
    UnifiedEvo --> KBUI
    KBUI --> DiffFetch
    DiffFetch -. "内网无账号打不开链接时瞬时请求 (内存转发不落盘)" .-> DiffResponder
    Footprint -- "重叠预警" --> ClaimUI
```

### 1.1 五条架构硬边界
1. **Hub 不直拉 Git、不存全量 Diff**：Hub 不装 `git`、不存代码裸仓、不落盘任何 commit patch；动态表上限锁定在“文件相对路径清单 + 行数统计 + 文本摘要”。
2. **环境映射按需生长，1 环境 = 1 精确主分支**：不预设空白三套环境；未映射的分支天然流向动态层；单分支项目只存一份默认快照且界面不出现环境切换器。
3. **知识库与演进记录同源合一**：`.ai/changes/` 是知识库自身的 `evolution` 分类资产，与 Git 提交按 `commit_sha` 去重合并为同一条演进记录，搜索问答一网打尽，派活注入默认屏蔽流水。
4. **冲突与落后只做提醒、绝不锁死工作流**：文件/模块重叠与本地基线落后均为非阻断提示条，保留一键协调与一键 `fetch` 快捷动作。
5. **反监工物理隔离**：工时样本落 `.ai/changes/` 随代码留存，Hub 统计池物理无 `user_id` 列，无任何按人耗时或代码量排行接口。

---

## 2. 数据模型详细设计

所有表遵循现有约定：主键 `TEXT`（UUIDv7），业务时间戳 `INTEGER`（毫秒 Unix 时间戳 `now_ms()`）。

### 2.1 按项目配置的环境分支映射与共享知识库（补充定调①）

#### (1) `hub_projects` 扩展列与 `hub_project_env_branches` 映射表（Hub SQLite）
- **不预设三套空行**：新建团队项目时 `hub_project_env_branches` 初始为空（`0` 行）；待首次绑定仓库上报远端分支名列表或管理员打开配置时，按分支名自动猜测候选映射供确认，任一角色（`test` / `staging` / `prod`）均可缺省。
- **双唯一约束（每环境只认唯一精确主分支，每分支最多归属一个环境角色）**：

```sql
-- hub_projects 增补可选列：
--   default_env_key TEXT: 管理员指定的免仓库默认基准环境（单环境时自动取该唯一环境，未配置多环境时为 ''）
--   commit_url_template TEXT: 可选自定义提交链接模板（如 'https://git.corp.local/grp/app/-/commit/{sha}'，留空则由 sanitized_remote 自动推导）
--   impact_policy TEXT NOT NULL DEFAULT 'auto_on_intake' CHECK (impact_policy IN ('auto_on_intake','manual','rule_only'))

CREATE TABLE IF NOT EXISTS hub_project_env_branches (
  project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  env_key           TEXT NOT NULL CHECK (env_key IN ('prod','staging','test') OR length(env_key) BETWEEN 2 AND 24),
  label             TEXT NOT NULL, -- 如 '生产' | '预发' | '测试'
  branch_name       TEXT NOT NULL, -- 精确远端分支名（如 'main'、'gray'、'test'），严禁 '*' 通配多分支
  is_default        INTEGER NOT NULL DEFAULT 0, -- 免仓库默认基准（同项目最多 1 条为 1）
  auto_guessed      INTEGER NOT NULL DEFAULT 0, -- 1=由分支名启发式初始化，管理员随时可改/可删
  sort_order        INTEGER NOT NULL DEFAULT 0,
  head_commit       TEXT,          -- 当前快照对应的 Git Commit SHA
  head_commit_at    INTEGER,       -- 该 Commit 的提交毫秒时间戳（防旧分支倒退覆盖）
  doc_count         INTEGER NOT NULL DEFAULT 0,
  last_synced_at    INTEGER,
  last_synced_by    TEXT,
  updated_at        INTEGER NOT NULL,
  PRIMARY KEY (project_id, env_key),
  UNIQUE (project_id, branch_name)
);
CREATE INDEX IF NOT EXISTS idx_hub_proj_envs_order
  ON hub_project_env_branches(project_id, is_default DESC, sort_order ASC);
```

- **分支名自动猜测规则（`guess_env_mappings(remote_branches)`，纯确定性、管理员可改可删）**：
  - 生产（`prod`，排序 1）：按优先级匹配精确分支 `prod` → `production` → `main` → `master`（命中首个即止，未命中则缺省）；
  - 预发（`staging`，排序 2）：按优先级匹配 `staging` → `pre` → `pre-prod` → `gray` → `grey` → `uat`（未命中则缺省）；
  - 测试（`test`，排序 3）：按优先级匹配 `test` → `testing` → `qa` → `sit` →（仅当已存在 `main/master` 时匹配 `develop` / `dev`，避免纯 `dev` 单分支项目被误判为双环境）；
  - **基准默认选中**：自动将已命中集合中最高稳定级（优先 `prod`，无 `prod` 取 `staging`，再无取 `test`）置为 `is_default = 1`；若全仓仅识别出 1 个主分支（如仅 `main`），则仅生成 1 条记录，前端判定 `envs.len() <= 1` **自动进入单快照无切换器模式**。

#### (2) 正文去重池 `hub_kb_blobs` 与 `hub_kb_entries` 四维键
多环境快照间大量未改规范文档共享同一份物理正文，避免多分支存储膨胀：

```sql
CREATE TABLE IF NOT EXISTS hub_kb_blobs (
  content_sha256 TEXT PRIMARY KEY,
  content        TEXT NOT NULL,
  byte_len       INTEGER NOT NULL,
  created_at     INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS hub_kb_entries (
  id             TEXT PRIMARY KEY,
  scope          TEXT NOT NULL CHECK (scope IN ('team','project')),
  project_id     TEXT NOT NULL DEFAULT '',
  -- env_key 取值约定：
  --   '' : 团队公共层（scope='team'）、@feishu、@capsules、跨环境通用 manual，以及零环境配置单分支项目的默认快照
  --   'prod' | 'staging' | 'test' : 对应已配置环境主分支的 repo_sync 快照（或环境专属运维 manual）
  env_key        TEXT NOT NULL DEFAULT '',
  source_branch  TEXT, -- 实际同步来源分支名，如 'main' 或 'test'
  path           TEXT NOT NULL,
  source_kind    TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
  title          TEXT NOT NULL,
  -- 新增正式分类 'evolution'（演进记录：覆盖 .ai/changes/**、CHANGELOG.md、guides/evolution-*.md）
  category       TEXT NOT NULL DEFAULT 'guide'
                 CHECK (category IN ('rule','sop','contract','architecture','decision','pitfall','guide','evolution')),
  policy         TEXT NOT NULL DEFAULT 'normal'
                 CHECK (policy IN ('priority','normal','demoted','search_only')),
  is_milestone   INTEGER NOT NULL DEFAULT 0, -- 演进条目是否为阶段总结/版本里程碑（决定能否豁免进 L1）
  covers_json    TEXT NOT NULL DEFAULT '[]',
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
CREATE INDEX IF NOT EXISTS idx_hub_kb_proj_env_cat
  ON hub_kb_entries(scope, project_id, env_key, category, updated_at DESC);
```

---

### 2.2 知识库与演进记录合一 + 轻量动态聚合模型（补充定调②、③）

#### (1) 知识库与演进记录的「同源合一」规则
1. **文档分类合一**：
   - `.ai/changes/<end>/YYYY-MM.md`（及子目录 `<end>/.ai/changes/YYYY-MM.md`）、`docs/CHANGELOG.md`、`docs/guides/evolution-*.md` 不再被视作游离在知识库外的副产物，统一识别为 `KbCategory::Evolution`（`category: evolution`）。
   - 在知识库浏览页提供顶层范围筛选 **`全部 | 规范 | 演进`**：
     - `规范` = `rule | sop | contract | architecture | decision | pitfall | guide`（7 类现行静态规范与参考文档）；
     - `演进` = 去重合并后的统一项目演进时间线 + 阶段演进总结文档（`evolution-*.md`）；
     - `全部` = 统一检索与问答作用域（同时覆盖静态规范与历史演进）。
2. **Git 提交 ⊕ `.ai/changes/` 变更记录按 `commit_sha` 去重合并规则**：
   - **本机绑定关系采集**：当研发使用「一键提交」或含 `pre-commit` 的 `git commit` 提交时，`.ai/changes/.../YYYY-MM.md` 内写入指纹 `<!-- devpulse-change-fp: <fp> | ... -->` 并随同一次 commit 入库；提交完成后（或 `push` / 扫描历史时通过 `git log` 新增行匹配 `<fp>`），系统将该变更记录段落精确绑定到对应的 **`commit_sha`**。
   - **归一合并（Deduplicated Merge）**：无论在本机 `history.rs` 还是团队 Hub `hub_project_activities`，同一 `(project_id, commit_sha)` **永远只生成 1 条演进记录**：
     - `title`：取规范化 Commit 首行标题（如 `feat(backend,admin): 支持订单部分退款`）；
     - `summary`：若该提交含 `.ai/changes/` 条目，提取其结构化业务变更摘要与关联任务说明；若为无 `.ai/changes/` 的纯 Git 提交，取 commit body 摘要（无则留空）；
     - `files_json`：取该 `commit_sha` 真实变更的文件清单（自动过滤 `.ai/changes/` 自身落盘行在统计上的噪音干扰，或折叠标注“含演进归档”）；
     - `actual_mins` / `capsule_no`：合并自 `.ai/changes/` 元数据与分支关联胶囊。

#### (2) Hub 演进动态聚合表 `hub_project_activities`（只存元数据与文件清单，0 字节 Diff）
未映射的功能分支（及已映射的环境分支）在 `push` 后，以及 `#H-xx` 胶囊流转时，统一汇入此表：

```sql
CREATE TABLE IF NOT EXISTS hub_project_activities (
  id              TEXT PRIMARY KEY,
  project_id      TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  -- 按提交号优先去重：有 commit_sha 的提交与同次 .ai/changes 记录共用 'commit:<commit_sha>' 原地合并；
  -- 纯胶囊协作事件用 'cap:<capsule_id>:<event_kind>:<ts_bucket>'；环境快照同步用 'kb:<env_key>:<commit_sha>'
  dedup_key       TEXT NOT NULL,
  kind            TEXT NOT NULL CHECK (kind IN ('commit_evolution','capsule_event','kb_snapshot')),
  commit_sha      TEXT,          -- Git 40 位完整提交号（展示取前 7~8 位，拼链接与按需拉 Diff 用完整 SHA）
  branch          TEXT,          -- 推送时的分支名，如 'feat/order-refund' 或 'test'
  env_key         TEXT,          -- 若分支已映射到环境角色则标记 'prod'|'staging'|'test'，未映射功能分支为 NULL
  author_name     TEXT NOT NULL, -- 提交作者或协作动作执行人展示名
  actor_user_id   TEXT,          -- 可选关联 Hub 用户 ID
  title           TEXT NOT NULL, -- 提交首行或事件标题（<= 200 字）
  summary         TEXT NOT NULL DEFAULT '', -- 来自 .ai/changes 或胶囊的精炼中文摘要（<= 800 字，严禁塞 Diff）
  -- 只存轻量文件清单（脱敏过滤敏感路径，最多 100 项）：[{"path":"src/a.rs","status":"M","add":18,"del":4}]
  files_json      TEXT NOT NULL DEFAULT '[]',
  files_total     INTEGER NOT NULL DEFAULT 0, -- 真实总改动文件数（超出 100 项时可据此提示省略数）
  additions       INTEGER NOT NULL DEFAULT 0,
  deletions       INTEGER NOT NULL DEFAULT 0,
  ends_json       TEXT NOT NULL DEFAULT '[]', -- 归属端 ID 列表，如 ["backend","frontend-admin"]
  is_milestone    INTEGER NOT NULL DEFAULT 0, -- 1=命中版本 Tag / BREAKING / 跨端重大里程碑
  has_change_doc  INTEGER NOT NULL DEFAULT 0, -- 1=已融合 .ai/changes 变更记录
  capsule_id      TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no      INTEGER,
  source_url      TEXT,          -- 飞书单据链接（如有）
  occurred_at     INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  UNIQUE(project_id, dedup_key)
);
CREATE INDEX IF NOT EXISTS idx_hub_act_proj_time
  ON hub_project_activities(project_id, occurred_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_hub_act_proj_commit
  ON hub_project_activities(project_id, commit_sha) WHERE commit_sha IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_hub_act_proj_branch
  ON hub_project_activities(project_id, branch, occurred_at DESC) WHERE branch IS NOT NULL;
```
> **合并幂等策略**：当同一 `commit:<commit_sha>` 被二次上报（例如先上报了裸 commit，随后补充了 `.ai/changes/` 摘要，或功能分支后来合入 `test` 环境分支更新了 `env_key`），`ON CONFLICT(project_id, dedup_key) DO UPDATE` 自动保留更丰富的 `summary`、`has_change_doc=1` 并补齐 `env_key`，绝不产生重复行。

---

### 2.3 提单影响分析结果表 `capsule_impacts`（定调③）

```sql
CREATE TABLE IF NOT EXISTS capsule_impacts (
  capsule_id             TEXT PRIMARY KEY REFERENCES capsules(id) ON DELETE CASCADE,
  project_id             TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  status                 TEXT NOT NULL CHECK (status IN ('queued','running','done','failed','skipped')),
  analysis_basis         TEXT NOT NULL DEFAULT 'repo_full'
                         CHECK (analysis_basis IN ('repo_full','hub_kb_only','rule_only')),
  base_env_key           TEXT,
  base_commit            TEXT,
  runner_user_id         TEXT,
  input_fingerprint      TEXT NOT NULL,
  affected_ends_json     TEXT NOT NULL DEFAULT '[]',
  affected_modules_json  TEXT NOT NULL DEFAULT '[]',
  candidate_paths_json   TEXT NOT NULL DEFAULT '[]', -- 预判触及路径（最多 20 条，供认领重叠预检）
  affected_apis_json     TEXT NOT NULL DEFAULT '[]',
  pitfalls_json          TEXT NOT NULL DEFAULT '[]', -- 命中的历史暗坑 / rejected / @capsules 指针
  missing_questions_json TEXT NOT NULL DEFAULT '[]',
  complexity_tier        TEXT CHECK (complexity_tier IN ('S','M','L','XL')),
  est_min_mins           INTEGER,
  est_median_mins        INTEGER, -- 样本不足时为 NULL
  est_max_mins           INTEGER,
  est_sample_count       INTEGER NOT NULL DEFAULT 0,
  est_confidence         TEXT NOT NULL DEFAULT 'insufficient_sample'
                         CHECK (est_confidence IN ('historical_median','project_fallback','insufficient_sample')),
  est_basis_note         TEXT NOT NULL DEFAULT '',
  summary_markdown       TEXT NOT NULL DEFAULT '',
  token_non_cached       INTEGER,
  tool_calls             INTEGER,
  started_at             INTEGER,
  completed_at           INTEGER,
  updated_at             INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_capsule_impacts_queue
  ON capsule_impacts(project_id, status, updated_at ASC) WHERE status IN ('queued','running');
```

---

### 2.4 进行中任务活跃工作面表 `hub_active_footprints`（定调④）

```sql
CREATE TABLE IF NOT EXISTS hub_active_footprints (
  id                 TEXT PRIMARY KEY, -- 本地 task_id 或 'cap:<capsule_id>'
  project_id         TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  user_id            TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  capsule_id         TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no         INTEGER,
  display_label      TEXT NOT NULL,
  work_branch        TEXT,
  base_branch        TEXT,
  base_commit        TEXT,
  status             TEXT NOT NULL CHECK (status IN ('claimed','running','idle_dirty','done')),
  ends_json          TEXT NOT NULL DEFAULT '[]',
  modules_json       TEXT NOT NULL DEFAULT '[]',
  paths_json         TEXT NOT NULL DEFAULT '[]', -- 已改 + 拟改相对文件路径（过滤敏感路径，<= 60 条）
  started_at         INTEGER NOT NULL,
  last_heartbeat_at  INTEGER NOT NULL,
  completed_at       INTEGER
);
CREATE INDEX IF NOT EXISTS idx_hub_footprints_active
  ON hub_active_footprints(project_id, status, last_heartbeat_at DESC) WHERE status <> 'done';
```

---

### 2.5 本机任务活跃计时、`.ai/changes/` 用时归档与去身份化样本池（定调⑤）

1. **本机 SQLite 迁移 `0014_task_effort_tracking`（`crates/devpulse-core/src/store/migrations.rs` 只追加）**：
   ```sql
   ALTER TABLE tasks ADD COLUMN linked_capsule_id TEXT;
   ALTER TABLE tasks ADD COLUMN linked_capsule_no INTEGER;
   ALTER TABLE tasks ADD COLUMN active_duration_mins INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE tasks ADD COLUMN manual_duration_mins INTEGER;
   ALTER TABLE tasks ADD COLUMN last_active_seg_at INTEGER;
   ```
   - **30 分钟静默切段粗算**：仅基于 `turn` 起止、工作区文件保存与本地提交事件累加连续活跃跨度，间隔 `> 30 min` 自动切段剔除午休/跨夜/挂起空档，按 `0.5h` 粗粒度取整；一键提交面板支持手改或点 `×` 清空。
2. **`.ai/changes/<end>/YYYY-MM.md` 条目标准格式**：
   ```markdown
   ## 2026-12-24 19:30 · feat(backend,admin): 支持订单部分退款与流水对账

   - **归属端**：跨端（后端、管理端）
   - **关联任务**：#H-45 订单部分退款（REQ-108）
   - **分支**：`feat/order-partial-refund`
   - **变更统计**：6 个文件（+184 / -32）
   - **实际用时**：约 2.5h（活跃粗计）
   - **主要文件**：`backend/src/order/refund.rs` (M)、`frontend-admin/src/pages/OrderRefund.tsx` (M) 等共 6 个文件
   <!-- devpulse-change-fp: 9f3a1c2e8b4d7012 | kind=feat | ends=backend,frontend-admin | modules=backend/src/order,frontend-admin/src/pages/order | files=6 | loc=216 | actual_mins=150 | ref=H-45 -->
   ```
3. **Hub 去身份化样本池 `hub_effort_samples`（物理不含 `user_id` 列）**：
   ```sql
   CREATE TABLE IF NOT EXISTS hub_effort_samples (
     project_id     TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
     change_fp      TEXT NOT NULL,
     task_kind      TEXT NOT NULL CHECK (task_kind IN ('feat','fix','refactor','perf','other')),
     end_count      INTEGER NOT NULL DEFAULT 1,
     ends_json      TEXT NOT NULL DEFAULT '[]',
     modules_json   TEXT NOT NULL DEFAULT '[]',
     files_count    INTEGER NOT NULL DEFAULT 1,
     loc_changed    INTEGER NOT NULL DEFAULT 0,
     actual_mins    INTEGER NOT NULL CHECK (actual_mins BETWEEN 10 AND 4800),
     recorded_at    INTEGER NOT NULL,
     PRIMARY KEY (project_id, change_fp)
   );
   CREATE INDEX IF NOT EXISTS idx_hub_effort_lookup
     ON hub_effort_samples(project_id, task_kind, end_count, recorded_at DESC);
   ```

---

## 3. 同步协议、按需拉 Diff 链路与权限体系

### 3.1 环境分支按需映射与快照同步协议（补充定调①）
1. **远端分支发现与自动猜测初始化（`POST /api/projects/{id}/branches/discover`）**：
   - 首个已绑本地仓的 `admin / maintainer`（或任意成员上报候选分支名）上传脱敏后的 `refs/remotes/origin/*` 分支名列表（仅分支名字符串，最多 200 个）；
   - 若该项目 `hub_project_env_branches` 尚无人工配置记录，服务端运行 `guess_env_mappings` 生成初始映射建议（`auto_guessed=1`）；管理员可在「团队 → 项目设置 → 环境分支」一键增删改或清空某角色：
     - **单分支项目**（如仅有 `main`）：生成唯一 1 条 `prod -> main (is_default=1)`；
     - **缺省环境项目**（如仅有 `main` + `test`，无预发）：仅存在 `prod -> main` 与 `test -> test` 两行，`staging` 缺省不建；
     - **未映射分支**（所有不在 `hub_project_env_branches.branch_name` 中的分支）：全部走 3.2 动态协议，**服务端 `POST /api/kb/sync` 拒收未映射分支的 `repo_sync` 请求（零配置项目首次兜底仅允许同步 `HEAD` 默认主分支进 `env_key=''` 单快照）**。
2. **零检出环境快照提取与防倒退（`POST /api/kb/sync`）**：
   - 研发桌面端无需 `git checkout`，直接针对 `hub_project_env_branches` 中的精确 `branch_name` 读取 `refs/remotes/origin/<branch_name>`（刚完成本机 `git push` 时允许读已对齐远端的本地 `refs/heads/<branch_name>`），用 `git ls-tree -r` + `git cat-file --batch` 抽取 `docs/` 与 `.ai/` Markdown；
   - **客户端前置跳过 + 服务端 `commit_at` 单调门禁**：若本地该环境引用的 `commit_at < hub.head_commit_at`（或本地存在 `hub.head_commit` 且非快进祖先），客户端自动跳过避免旧快照倒退覆写；服务端兜底校验拦截并返回 `409 StaleSnapshot`（仅 `admin / maintainer` 带 `force_reset: true` 可在强推回滚场景下重置）。

### 3.2 动态条目按需三级拉取 Diff 协议（补充定调②）

```mermaid
sequenceDiagram
    participant User as "查看者 (桌面端 UI)"
    participant LocalGit as "本地 Git 仓库 (如有)"
    participant WebGit as "GitLab / GitHub 提交页"
    participant Hub as "DevPulse Hub (内存瞬时中转 · 不落库)"
    participant Peer as "在线有仓研发节点 (Runner)"

    User->>User: "点击演进/动态卡片 (已直接展示标题、摘要、作者、分支、提交号、文件清单)"
    alt "Tier 1: 本机已绑该项目 Git 仓库"
        User->>LocalGit: "git show <commit_sha> (若缺对象可一键 git fetch origin <branch>)"
        LocalGit-->>User: "本地直接渲染语法高亮 DiffView (0 Hub 流量)"
    else "Tier 2: 免仓库成员 (运维 / QA / PM)"
        User->>User: "根据 sanitized_remote / commit_url_template 拼出提交链接"
        User->>WebGit: "优先点击「在 GitLab/GitHub 打开提交」"
        opt "Tier 3: 无 GitLab 账号或内网打不开链接 -> 点击「请求改动摘要」"
            User->>Hub: "POST /api/projects/{id}/commits/{sha}/diff-summary"
            Hub->>Peer: "SSE 唤醒 1 台持有该项目的在线有仓 Runner (校验 sha 为合法十六进制)"
            Peer->>Peer: "只读 git show <sha> -> 剔除敏感文件 + 密钥掩码 + 32KiB/hunk 浓缩限长"
            Peer->>Hub: "POST /api/projects/{id}/commits/{sha}/diff-reply {request_id, summary_diff}"
            Hub-->>User: "返回脱敏 Diff 摘要渲染只读视图 (Hub SQLite 0 落盘, 仅内存短缓存 <=10min)"
        end
    end
```

- **链接自动拼接规则（`build_remote_commit_url(sanitized_remote, commit_url_template, sha)`）**：
  1. 若管理员配置了 `commit_url_template`（含 `{sha}` 占位符，强制校验 `https://` 或 `http://` 协议防 `javascript:` XSS），直接替换 `{sha}`；
  2. 否则解析 `sanitized_remote`（已剥离 `user:token@` 凭据）：
     - `github.com` / `gitee.com` / 含 `gitea` 特征 → `https://<host>/<path>/commit/<sha>`；
     - `gitlab.*` 或含多层 subgroup 的企业内网 Git 地址 → 默认拼 `https://<host>/<path>/-/commit/<sha>`（GitLab 路由规范，且兼容旧版 `/commit/<sha>` 302 跳转）。
- **Tier 3 在线节点代读安全边界**：
  1. `sha` 强制正则 `^[0-9a-f]{7,40}$`，调用 `git` 时使用 `--` 与独立参数槽（`git show --no-color --unified=3 <sha> --`），100% 免疫参数注入；
  2. 仅允许读取已存在于 Git 对象库的已提交 `commit`（绝不读取研发机未提交的工作区脏文件）；
  3. 经过 `commit_flow::sensitive_reason` 排除 `.env` / 密钥配置等敏感路径，并经 `kb::detect_secret_reason` 对正文行做二次密钥扫描掩码；
  4. 单次响应载荷硬上限 **`32 KiB`**（优先保留变更函数头 `@@ ... @@` 与核心前 N 个业务文件 hunk，超出部分标记 `已截断，完整补丁含 M 个文件`），超时 `12 秒` 无在线节点应答即优雅降级提示。

### 3.3 角色与权限控制矩阵

| 资源 / 动作 | 团队管理员 (`admin`) | 项目维护者 (`maintainer`) | 项目研发 (`developer`) | 项目免仓库成员（运维/QA/PM） | 非该项目成员（`private` 项目） |
| --- | :---: | :---: | :---: | :---: | :---: |
| 配置环境分支映射、默认基准与提交 URL 模板 | ✅ | ✅ | ❌（只读） | ❌（只读） | ❌ (`403`) |
| 上报已映射环境主分支 `repo_sync` 知识快照 | ✅ | ✅ | ✅（防倒退校验） | ❌（无本地仓） | ❌ (`403`) |
| `push` 后上报 `commit_sha` 归一演进动态与匿名工时样本 | ✅ | ✅ | ✅ | ❌ | ❌ (`403`) |
| 浏览知识库（`全部 / 规范 / 演进`）与多环境切换 | ✅ | ✅ | ✅ | ✅ | ❌ (`403`) |
| 按需请求在线有仓节点代读某 `commit_sha` 脱敏 Diff 摘要 | ✅ | ✅ | ✅ | ✅（限频 20 次/分钟） | ❌ (`403`) |
| 提单触发只读影响分析、查看重叠冲突预警 | ✅ | ✅ | ✅ | ✅ | ❌ (`403`) |
| 查看按人汇总的工时/代码量排行 | **🚫 物理无此接口** | **🚫 物理无此接口** | **🚫 物理无此接口** | **🚫 物理无此接口** | **🚫** |

---

## 4. UI 入口与交互设计

### 4.1 「项目知识库」页（`DocsPage.tsx`：三态合一 + 按需环境切换器）
1. **按需渲染的环境切换器（单分支项目零打扰）**：
   - 当该项目映射的环境角色数 **`<= 1`**（单分支项目或未配多环境）时：**完全不显示环境切换分段条**，仅在项目名旁轻灰字提示快照来源（如 `main @ 726173c · 10 分钟前`）；
   - 当映射的环境角色数 **`>= 2`**（如同时配了 `生产 -> main` 与 `测试 -> test`）时：顶栏项目选择器右侧展示环境胶囊 **`[生产 · 基准] [测试]`**（缺省未配的 `预发` 不渲染灰置死按钮）；免仓库成员进入默认停在 `基准` 环境，研发有仓成员额外多一个最左项 `[本地工作区]`。
2. **`[全部]  [规范]  [演进]` 一级视图范围筛选**：
   - **`规范`（阅读文档首选）**：只展示 7 类现行有效规范/架构/接口/暗坑文档，彻底隐去 `.ai/changes/` 流水噪音；
   - **`演进`（原「项目历史」升级合一）**：展示 **`Git 提交 ⊕ .ai/changes/ 按提交号去重合并`** 的统一项目演进时间线（顶部置顶阶段里程碑文档 `evolution-*.md` 与版本 Tag 速览条，支持按端、按分支、按是否含里程碑筛选），本地有仓与免仓库成员使用同一套交互入口；
   - **`全部`**：全文检索框与右侧「问知识库」默认跨 `规范 + 演进` 全量检索（问答面板支持同时引用规范文档与近期演进条目）。
3. **演进 / 动态卡片展开交互（三级按需看 Diff）**：
   - 折叠态与首屏展开直接秒开 Hub 已存的：**标题、`.ai/changes/` 业务摘要、归属端徽标、分支、作者、短提交号、粗计用时（如有）及改动文件清单（`path + M/A/D + +add/-del`）**；
   - 文件清单下方动作栏按当前客户端环境自适应：
     - 本机有该仓：直接内联展开现有 `DiffView` 查看单文件/全量 Diff；
     - 免仓库且能拼出远端 URL：展示主按钮 `[↗ 在 GitLab/GitHub 查看提交]` + 次按钮 `[请求在线节点 Diff 摘要]`（若项目未登记 `remote_url` 或用户点击次按钮，即刻走 3.2 Tier 3 拉取脱敏 Diff 摘要内联渲染）。

### 4.2 「团队 → 项目设置」弹窗（`TeamPage.tsx`）
- **环境分支映射表（动态行数，0～N 行）**：
  - 打开时若尚未配置且已有上报分支，顶部提示 `已按常见分支名自动预填候选映射，可增删修改或留空`：
    - 每行：`[环境角色：生产 / 预发 / 测试 / 自定义 ▾]` ↔ `[精确主分支名：下拉选已发现分支或手输]` · `(•) 设为免仓库基准` · `[删除]`；
    - 底部说明文案：`未列入上表的分支（如 feat/*）不生成知识库快照，自动归入项目「演进」动态；仅保留 1 个或 0 个环境时，知识库不显示环境切换器。`
  - 可选折叠项：`自定义提交链接模板`（留空默认按仓库地址自动生成 GitLab / GitHub 链接）与 `提单影响分析策略`。

### 4.3 「协作胶囊 / 待认领池」（`CapsulesPage.tsx`）、飞书卡片与认领预检
- **卡片头部影响分析区**：结构化展示 `🎯 影响端`、`📦 涉及模块与候选文件`、`🔌 关联接口`、`⚠️ 历史暗坑（可点跳知识库复盘词条）` 与 `⏱️ 粗估工时区间`（`N >= 5` 显示 `P25~P75` 及中位数与样本条数；`N < 5` 醒目明示 `历史样本不足（k/5 条）` + `S/M/L` 复杂度初判）。
- **认领 / 转任务非阻断预警条（`CapsulesPage.tsx` & `NewTaskPage.tsx`）**：无重叠且基线最新时零弹窗直通；命中同项目进行中任务文件/模块重叠或本地基线落后远端提交时，展开琥珀色预警横幅（提供 `[去 #H-xx 留言协调]`、默认勾选 `[✓ 先 fetch 最新基线再建隔离分支]` 与不加锁的 **`[知晓并继续]`**）。
- **一键提交用时胶囊（`TaskPage.tsx` / `GitPage.tsx`）**：提交预览框显示自动粗算的活跃用时（如 `约 1.5h`），支持点选微调或 `×` 本次不记，随 `.ai/changes/` 同次 commit 入库。

---

## 5. Token 成本控制方案（演进流水限流 + 分级注入只读限轮）

在 `INJ-01~06`（`ExplorerTier × TaskProfile`）基础上，同时管住**日常所有任务的演进流水膨胀**与**提单影响分析的单次成本**：

### 5.1 演进记录的派活注入硬门禁（补充定调③：默认不进 L1）
随着项目运行，`.ai/changes/` 与演进动态会累积数百上千条记录。在 `knowledge.rs::build_layered_plan` 中对 `category == "evolution"` 实施**默认零注入 + 双豁免白名单**：

| 知识库能力通道 | `规范` 类条目（`rule/sop/contract/pitfall/...`） | `演进` 类条目（`.ai/changes/**`、`CHANGELOG`、`evolution-*.md`） |
| --- | --- | --- |
| **站内搜索 & `search_project_docs`** | 全量参与（高基础权重） | **全量参与**（问答/查改历史一查即中） |
| **「问知识库」（`kb_qa`）** | 按问题相关性选入 | **全量参与**（问“最近改了什么/版本演进”自动召回） |
| **派活注入 L0（全文/节选必读层）** | 按 `ExplorerTier × TaskProfile` 注入 | **`0 tok`（永不进入 L0）** |
| **派活注入 L1（目录指针层）** | 按强相关性与 `covers` 注入 | **普通演进流水默认 `0 条`（不进 L1）**；<br>仅放行两类高信号指针（合计硬顶 **`<= 3 条 / <= 120 tok`**）：<br>① **里程碑条目**（`is_milestone == true` 或 `evolution-*.md` 阶段总结且命中当前端/词元）；<br>② **14 天内强相关最近演进**（距今 `<= 14 天` 且改动路径/模块与当前任务目标路径或核心词元强重合）。 |

### 5.2 提单影响分析（`TaskProfile::ImpactAnalysis`）四道省 Token 闸门
1. **启动前 0-Token Rust 确定性预筛（`< 15ms`）**：
   - Rust 先跑完 `history::detect_ends` 端/2级模块骨架裁剪、暗坑 `pitfall/rejected` 与接口 `contract/@apifox` 的 `covers` 强门槛匹配，以及 **`hub_effort_samples` 相似任务 `P25/P50/P75` 确定性统计**（绝不让大模型翻读 `.ai/changes/` 猜工时）。
2. **极薄首轮注入预算**：
   - **Tier-A 有仓（Codex / Claude）**：写码与提交规范 `L0 = 0 tok`；仅注端模块表（`≤ 250 tok`）+ 强命中暗坑/接口/近 14 天同模块演进指针（`≤ 350 tok`）+ JSON 直出指令（`~220 tok`）；无远端专有 overlay 时**不挂 `devpulse_kb` MCP（省 `~750 tok`）** → 首轮额外非缓存开销 **`≤ 820 tok`**。
   - **Tier-C 免仓降级**：基准环境 `overview` + 端模块表（`≤ 600 tok`）+ 相关架构/契约/暗坑 L1（`≤ 500 tok`），挂载限定基准 `env_key` 的精简只读 MCP。
3. **低推理强度 + 只读硬限轮（`guardrail.rs`）**：
   - 默认锁定 **`effort = low`**；
   - **有仓模式**：**`6` 次工具调用软收尾**（`turn/steer` 催出 JSON）、**`10` 次硬封顶**（单单非缓存输入预期 `~3,500 – 6,500 tok`）；
   - **免仓模式**：**`3` 次软收尾**、**`5` 次硬封顶**（单单非缓存输入预期 `~2,000 – 3,500 tok`）。
4. **幂等去重与批量拆解防风暴**：同 `(project_id, base_commit, title+body 指纹)` 直接复用 `0 Token`；单节点 `claim` 防多机重跑；`RequirementSplitPanel` 批量分发子需求默认走 0-Token 规则预判 + 按需点选深度源码分析。

---

## 6. 分期实施顺序与验收标准

```mermaid
flowchart LR
    P1["Phase 1: 按需环境分支映射与单/多环境知识快照隔离"] --> P2["Phase 2: 知识库与演进合一 (commit_sha 去重 + 三态筛选 + 三级按需拉 Diff)"]
    P2 --> P3["Phase 3: 活跃用时粗记入 .ai/changes & 去身份化中位数估时引擎"]
    P3 --> P4["Phase 4: 提单只读限轮影响分析 & 认领冲突/落后非阻断预警"]
```

### Phase 1：按需环境分支映射与知识快照隔离（覆盖补充定调①）
- **改动模块**：`crates/devpulse-hub/src/{projects.rs, kb.rs}`、`crates/devpulse-runner/src/{git.rs, knowledge.rs}`、`apps/desktop/src-tauri/src/hub.rs`、`apps/desktop/src/pages/{DocsPage.tsx, TeamPage.tsx}`。
- **验收标准**：
  1. 新项目不预设空白三套环境；上报 `["main"]` 单分支时自动猜为单环境快照，`DocsPage` **不渲染环境切换器**；上报 `["main", "test", "feat/login"]` 时自动猜出 `生产->main (基准)` 与 `测试->test`（`预发` 缺省），管理员可随时修改或增删；
  2. 数据库层 `(project_id, env_key)` 与 `(project_id, branch_name)` 双唯一约束生效，每个环境只认唯一精确主分支；相同正文在 `hub_kb_blobs` 仅存 1 份；
  3. 研发停留在 `feat/login` 点同步或推送时，`feat/login` 文档正文 0 篇进 `hub_kb_entries`，`main` 与 `test` 快照零检出准确提取且旧 `commit_at` 倒退请求被 `409` 拦截。

### Phase 2：知识库与演进记录合一 + 三级按需拉 Diff（覆盖补充定调②、③）
- **改动模块**：`crates/devpulse-runner/src/{knowledge.rs, history.rs, commit_flow.rs}`、`crates/devpulse-hub/src/main.rs`（新增 `activity.rs`）、`apps/desktop/src/pages/DocsPage.tsx`、`apps/desktop/src/components/ProjectHistoryPanel.tsx`。
- **验收标准**：
  1. 同一次提交产生的 Git commit 与 `.ai/changes/` 条目在本机演进视图及 Hub `hub_project_activities` 中按 `commit_sha` 100% 合并为 **1 条**记录（无双倍刷屏），且 Hub 库表不含任何 Diff 补丁字段；
  2. `DocsPage` 的 `全部 / 规范 / 演进` 三态筛选正常切换；搜索与「问知识库」可检索并引用演进条目；日常派活构建 `KnowledgeManifest` 时普通演进流水 `L1 = 0 条`，仅里程碑与 14 天内路径/词元强命中条目可进入 L1（`<= 3 条 / <= 120 tok`）；
  3. 点击演进条目看改动详情：有仓端本机 `git show` 秒开；免仓端自动拼出正确的 GitLab（`/-/commit/<sha>`）/ GitHub（`/commit/<sha>`）链接；点击「请求改动摘要」可从在线有仓节点拉回剔除敏感文件与密钥、限长 `<= 32 KiB` 的只读 Diff 摘要，Hub SQLite 零落盘，非项目成员请求返回 `403`。

### Phase 3：任务用时粗记入 `.ai/changes/` 与去身份化中位数估时（覆盖定调⑤）
- **改动模块**：`crates/devpulse-core/src/store/migrations.rs`（`0014`）、`crates/devpulse-runner/src/{engine.rs, commit_flow.rs}`、`crates/devpulse-hub/src/effort.rs`。
- **验收标准**：
  1. 跨夜/挂起 `> 30min` 空档自动剔除，一键提交面板可微调或 `×` 跳过用时，提交后 `.ai/changes/` 准确写入可读用时与 `actual_mins` 元数据；
  2. `hub_effort_samples` 表结构无 `user_id` 且无按人查询接口；相似任务样本 `>= 5` 输出准确 `P25~P75` 与 `P50`，样本 `< 5`（尤其 `< 3`）强制返回 `insufficient_sample` 并明示样本不足。

### Phase 4：提单只读影响分析闭环与认领冲突/落后非阻断预警（覆盖定调③、④）
- **改动模块**：`crates/devpulse-runner/src/{knowledge.rs, guardrail.rs, engine.rs}`、`crates/devpulse-hub/src/{feishu_bot.rs, feishu_sync.rs, requirements.rs, main.rs}`、`apps/desktop/src/pages/{CapsulesPage.tsx, NewTaskPage.tsx}`。
- **验收标准**：
  1. 提单后在线 Runner 单节点抢占完成只读影响分析（工作区 100% 干净），飞书卡片与胶囊回写影响端、模块、接口、命中暗坑与带样本依据的工时区间；离线排队上线自动补跑；
  2. 实测 5 张真实提单，Tier-A 工具调用中位数 `<= 6` 次（硬顶 `<= 10` 次），首轮知识与指令附加非缓存输入 `<= 850 tok`，单单总非缓存输入中位数 `<= 6,500 tok`；
  3. 认领与进行中任务同文件/同模块重叠或本地基线落后远端提交时，准确弹出黄色预警条与一键 `fetch` 选项，点击「知晓并继续」零阻断顺畅派活。
