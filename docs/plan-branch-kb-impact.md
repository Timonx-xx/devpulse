---
category: decision
search_only: true
tags: ["多分支知识库", "环境快照", "演进合一", "冲突预警", "工时估算", "影响分析", "Token控制", "审查修订版"]
covers:
  - "crates/devpulse-core/src/sanitize.rs"
  - "crates/devpulse-core/src/store/migrations.rs"
  - "crates/devpulse-core/src/capsule.rs"
  - "crates/devpulse-hub/src/kb.rs"
  - "crates/devpulse-hub/src/projects.rs"
  - "crates/devpulse-hub/src/main.rs"
  - "crates/devpulse-hub/src/feishu_bot.rs"
  - "crates/devpulse-hub/src/feishu_sync.rs"
  - "crates/devpulse-hub/src/requirements.rs"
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
# devpulse：多分支环境知识快照、演进动态合一、提单影响分析与工时闭环方案（审查修订定稿）

> **方案基线**：`v2-rust@726173c0`。本版已合入三项用户最终拍板及架构审查全部修订项（`H1–H8`、`M1–M12`、`L1–L3`），本回合不改动代码；设置 `search_only: true` 防止方案文档自身被派活误注入。

---

## 0. 汇报要点速览（一页纸决策与审查收口摘要）

### 0.1 三项用户拍板裁决（最高边界）
1. **在线节点代读 Diff 后置至 `P5` 单独验收（本期 `P0–P4` 不做）**：本期严守 `AGENTS.md`「同步只带元数据，绝不上传代码」红线，不经 Hub 中转任何代码补丁；演进详情仅提供 **① 本机有仓直读 `git show`** + **② 免仓库跳转 GitLab / GitHub / 自定义模板网页链接**（无仓库权限时查阅已同步的中文变更摘要与脱敏文件清单）。
2. **实际用时不进 Git，只留本机并按任务上传去标识统计样本**：个人任务用时**不写入 `.ai/changes/`、不随代码提交、不在演进卡展示**（切断 `git blame` 与提交指纹关联到人的路径）；仅保存在本机 SQLite 供个人回顾，并在任务/胶囊完结时可选按任务汇总上报**随机 ID + 自然月桶**的去标识样本至 Hub 供排期区间统计。
3. **提单 AI 深度影响分析默认「手动触发」，且仅使用「主动开启」的在线节点**：提单入库默认先跑 **0-Token 确定性规则版（`rule_only`）** 秒出初版影响卡；深度 Agent 分析默认需人工点击触发，且仅路由至在本机设置中**显式开启「空闲时协助项目只读分析」并处于日配额与单并发限额内**的在线研发节点，绝不静默消耗同事个人订阅额度。

### 0.2 五大模块落地口径与审查加固总表

| 模块 | 定调口径 | 关键工程与安全加固（对应 `H1–H8` / `M1–M12`） |
| --- | --- | --- |
| **① 环境分支按需映射快照** | 不预设空三套；分支名自动猜测仅存**待确认候选**，管理员确认后生效（`test/预发/生产` 可缺省）；每环境只认唯一精确主分支；单分支项目单快照隐藏切换器；未映射分支进动态层。 | **H1** 迁移前 `VACUUM INTO` 备份 + 关外键重建防 `ON DELETE CASCADE` 清零修订历史 + 修订表同入 `hub_kb_blobs` + 孤儿 GC；<br>**H2** 废弃纯时间戳防倒退，改用 `mapping_version + expected_head -> new_head` **比较并交换（CAS）**；<br>**H3** `env_key` 贯穿清理/游标分页/按哈希拉正文/本地分目录镜像/搜索/问答，启用环境映射后拒绝旧版无分支同步请求（`426`）。 |
| **② 演进动态与详情两级查看** | 动态条目在 Hub 只存**标题 / 摘要 / 脱敏文件清单 / 分支 / 作者 / 提交号**，0 字节 Diff；详情仅走**本机 `git`** 或 **远端提交网页链接**（代读后置 `P5`）。 | **H5** 建立 `devpulse-core::sanitize` 多行 PEM / URL 连接串凭据专用扫描脱敏管道，覆盖提交标题、摘要、分支名与影响分析文本；<br>**M3/M4** 拆为 `hub_project_commits` 主表 + `hub_commit_refs` 关联表，同一提交跨分支/跨环境流转只存 1 行、聚合展示多分支/环境徽标，快照同步不再重复插动态行。 |
| **③ 知识库与演进记录合一** | `.ai/changes/**` 强制归入知识库 `evolution` 分类；项目历史由 **Git 提交 ⊕ 变更记录按同一 `commit_sha` 去重合并**；搜索/问答全覆盖；界面支持 `全部 / 规范 / 演进` 三态筛选。 | **M6/M7/M8** 保留原 `devpulse-change-fp` 指纹行兼容旧去重、元数据另起第二行注释；`.ai/changes/**` 路径优先级高于旧文件头 `category: guide`；月度大文件按二级标题拆分为独立子条目索引；<br>**注入门禁**：普通演进流水默认不进 L1（`0 条`），仅放行里程碑与 14 天内强相关子条目（`<= 3 条 / <= 120 tok`）。 |
| **④ 认领冲突与落后预警** | 认领胶囊或新建任务时查同项目进行中任务**文件/模块重叠**及**本地基线落后远端提交数**，黄色横幅提醒、绝不硬阻断（`P2b` 零 Token 提前交付）。 | **H6** `hub_active_footprints` **不设开始/完成时间列、完结立即物理 `DELETE`、24h 自动过期**，查询接口不返回任何时间戳与时长，且无胶囊时不上传个人私有任务标题。 |
| **⑤ 用时采集 & 提单影响分析** | 本机采集活跃用时（不进 Git），按任务完结上报去标识样本，估时取相似任务区间（`5–9` 条标低置信、`>=10` 条常规 `P25–P75`、`<5` 条明示样本不足）；影响分析默认规则版 + 手动触发深析。 | **M9/M10/M11** 分开计量 Agent 运行并集与人工活跃窗（5 分钟步进、下限 15 分钟），按任务/胶囊汇总入样并展示样本覆盖率与“仅供参考”；<br>**H7/H8** 抢占带 `claim_token + lease_expires_at + attempt` 租约与 24h 队列过期；限轮**预留最后一轮禁用工具纯 JSON 汇总**，失败自动回落 `rule_only`；飞书输入按不可信数据沙箱隔离。 |

### 0.3 七阶段实施路线
**`P0 基础底座` → `P1 环境快照` → `P2a 演进合一` → `P2b 冲突预警（零 Token 提前交付）` → `P3 用时采集（先攒样本）` → `P4 影响分析（规则版→手动深析）` → `P5 在线代读 Diff（独立立项与红线评审）`**。

---

## 1. 总体架构与安全边界

```mermaid
flowchart LR
    subgraph DevNode["研发桌面端 (已绑本地 Git 仓 · Runner)"]
        GitObj["本地 Git 对象库 (fetch 确认快进后零检出读 Markdown)"]
        CommitFlow["一键提交 / pre-commit (.ai/changes 演进归档 · 不含个人用时)"]
        LocalTimer["本机 SQLite 活跃用时计量 (Agent运行并集 + 人工窗口 · 仅留本机)"]
        OptInRunner["只读影响分析执行器 (默认关闭 · 需节点主人主动开启 + 日配额)"]
    end

    subgraph Hub["DevPulse Hub (单二进制 + SQLite WAL 1写N读 · 不直拉 Git · 不中转代码)"]
        EnvMap["环境映射表 (候选猜测 -> 管理员确认生效 · mapping_version)"]
        BlobPool["hub_kb_blobs (正文+历史修订统一 SHA256 去重 + 孤儿 GC)"]
        EnvKB["hub_kb_entries (按 scope + project + env_key + path 隔离)"]
        Commits["hub_project_commits + hub_commit_refs (按 SHA 唯一 · 多分支/环境聚合)"]
        Footprint["hub_active_footprints (无起止时间 · 完成即物理 DELETE · 24h TTL)"]
        EffortPool["hub_effort_samples (随机 sample_id + 月桶 · 无 user_id / 无指纹)"]
        Impacts["capsule_impacts (默认 rule_only · 手动深析带 claim_token 租约)"]
    end

    subgraph Viewer["工作台客户端 (研发有仓 / 运维·QA·PM 免仓库运行态)"]
        KBUI["项目知识库: [全部 | 规范 | 演进] + (>=2 环境时显示环境切换器)"]
        Detail["改动详情两级查看: ①本机 git show | ②https 远端提交网页链接"]
        ClaimUI["认领/派活预检黄条 (文件/模块重叠 + 本地基线落后 · 不阻断)"]
    end

    GitObj -- "CAS (mapping_version + expected_head -> new_head)" --> EnvKB
    EnvKB --> BlobPool
    CommitFlow -- "push 后经 sanitize 扫描上报元数据与文件清单" --> Commits
    LocalTimer -- "任务/胶囊完结时汇总上报 1 条去标识样本 (可关)" --> EffortPool
    Impacts -- "仅派发给主动开启且未超额的在线节点 (带租约口令)" --> OptInRunner
    OptInRunner -- "预留禁工具汇总轮保底 JSON / 失败回落 rule_only" --> Impacts
    EnvMap --> EnvKB
    EnvKB --> KBUI
    Commits --> KBUI
    KBUI --> Detail
    Footprint -- "仅返重叠路径与分支, 不返时间" --> ClaimUI
```

---

## 2. 数据模型、安全迁移与容量治理

### 2.1 Hub 并发锁优化与安全迁移规程（解决 `H1`、`M12`）

#### (1) Hub SQLite 读写连接分离（`P0`）
- 现行 `Hub` 所有请求共用单把 `Arc<Mutex<Connection>>`，大项目分页拉取知识库或批量上报动态时会阻塞登录、心跳与胶囊操作。
- **改造方案**：保持 **1 条写连接 `Mutex<Connection>`** 串行执行 `TransactionBehavior::Immediate` 写事务；同时初始化 **4 条 `OpenFlags::SQLITE_OPEN_READ_ONLY` 只读连接池**（配 `PRAGMA query_only = ON; PRAGMA busy_timeout = 5000;`），承载 `GET /api/kb/entries`、`POST /api/kb/blobs/batch`、演进时间线查询与 `claim-precheck` 等纯读请求。

#### (2) 防修订级联清零的四步原子表迁移（`H1` 强制规程）
`hub_kb_revisions` 现行带有 `REFERENCES hub_kb_entries(id) ON DELETE CASCADE`，外键开启时重建 `hub_kb_entries` 会导致历史修订被 SQLite 级联清空。升级迁移 `kb_env_blobs_v1` 必须严格按以下顺序执行：
1. **迁移前一致性备份**：若 `hub_migrations` 中不存在 `kb_env_blobs_v1`，先执行 `PRAGMA wal_checkpoint(TRUNCATE)` 并通过 `VACUUM INTO '<db_path>.bak-kb-env-v1'` 生成完整物理备份（若备份已存在则校验可读，备份失败直接返回启动错误，不改动原库）；
2. **显式关闭连接外键**：在写连接上执行 `PRAGMA foreign_keys = OFF;`；
3. **单事务建表、抽 Blob、搬迁与计数核对**：
   - 开启 `BEGIN IMMEDIATE`；
   - 创建 `hub_kb_blobs`，将旧 `hub_kb_entries.content` 与旧 **`hub_kb_revisions.content` 全部按 `content_sha256` 去重写入 `hub_kb_blobs`**；
   - 创建新表 `hub_kb_entries_new`（旧 `repo_sync` 条目的 `env_key` 保持 `''` 单快照兼容态，直至管理员确认环境映射后原子迁入默认环境）与 **`hub_kb_revisions_new`（去掉 `content` 大字段，改为 `content_sha256 TEXT NOT NULL REFERENCES hub_kb_blobs(content_sha256)`）**；
   - 搬迁全部行并断言 `old_entries_count == new_entries_count` 且 `old_revisions_count == new_revisions_count`；
   - `DROP TABLE hub_kb_revisions; DROP TABLE hub_kb_entries;` → 重命名新表并重建索引；
   - 执行 `PRAGMA foreign_key_check;`，返回结果非空则立即 `ROLLBACK` 并报错退出；
   - 写入 `hub_migrations('kb_env_blobs_v1', now)` 并 `COMMIT`；
4. **恢复外键检查**：`PRAGMA foreign_keys = ON;`。

---

### 2.2 按需环境分支映射与共享知识库模型（解决 `H1–H3`、`M1`、`M2`、`L1`）

```sql
-- hub_projects 补列：
--   default_env_key TEXT NOT NULL DEFAULT '' -- 未确认环境映射时为 ''；确认后与 is_default=1 的 env_key 保持同步
--   commit_url_template TEXT                 -- 可选提交页模板（含 {sha}），默认仅允许 https://
--   allow_http_commit_url INTEGER NOT NULL DEFAULT 0 -- 内网自建纯 HTTP GitLab 须管理员显式置 1（L2）
--   impact_policy TEXT NOT NULL DEFAULT 'manual' CHECK (impact_policy IN ('manual','rule_only','auto_on_intake'))

CREATE TABLE IF NOT EXISTS hub_project_env_branches (
  project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  -- M2: 仅允许小写字母开头 + 字母/数字/_/-（2~24 位），且服务端代码拦截保留字 ('_team','_shared','envs','all','default','local')
  env_key           TEXT NOT NULL,
  label             TEXT NOT NULL, -- '生产' | '预发' | '测试' 或自定义名称
  branch_name       TEXT NOT NULL, -- 精确单分支名（严禁通配符）
  -- M1: 'candidate'=按分支名自动猜测的待确认建议（不生效）；'active'=管理员/维护者已确认生效
  state             TEXT NOT NULL DEFAULT 'candidate' CHECK (state IN ('candidate','active')),
  is_default        INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  mapping_version   INTEGER NOT NULL DEFAULT 1, -- H2: 每次确认或更改 branch_name 时 +1，用于 CAS 防旧配置并发写入
  sync_seq          INTEGER NOT NULL DEFAULT 0,
  sort_order        INTEGER NOT NULL DEFAULT 0,
  head_commit       TEXT,          -- 当前快照对应的 40 位 Git Commit SHA
  head_commit_at    INTEGER,       -- 仅作界面展示与时钟偏差提示，不作防倒退唯一依据（H2）
  doc_count         INTEGER NOT NULL DEFAULT 0,
  last_synced_at    INTEGER,
  last_synced_by    TEXT,
  updated_at        INTEGER NOT NULL,
  PRIMARY KEY (project_id, env_key),
  UNIQUE (project_id, branch_name)
);

-- M2: 数据库级强制同一项目最多只有 1 个 active 默认基准环境
CREATE UNIQUE INDEX IF NOT EXISTS idx_hub_proj_envs_one_default
  ON hub_project_env_branches(project_id)
  WHERE state = 'active' AND is_default = 1;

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
  -- '' 表示全局/跨环境共享层（team、feishu、capsule、跨环境 manual）或尚未激活环境映射项目的单份快照；
  -- 激活环境映射后，repo_sync 必须填入具体 active env_key
  env_key        TEXT NOT NULL DEFAULT '',
  source_branch  TEXT,
  path           TEXT NOT NULL,
  source_kind    TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
  title          TEXT NOT NULL,
  -- M7: 正式包含 'evolution'，且对 .ai/changes/** 路径强制覆盖为 'evolution'
  category       TEXT NOT NULL DEFAULT 'guide'
                 CHECK (category IN ('rule','sop','contract','architecture','decision','pitfall','guide','evolution')),
  policy         TEXT NOT NULL DEFAULT 'normal'
                 CHECK (policy IN ('priority','normal','demoted','search_only')),
  is_milestone   INTEGER NOT NULL DEFAULT 0,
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
CREATE INDEX IF NOT EXISTS idx_hub_kb_cursor
  ON hub_kb_entries(scope, project_id, env_key, updated_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS hub_kb_revisions (
  id             TEXT PRIMARY KEY,
  entry_id       TEXT NOT NULL REFERENCES hub_kb_entries(id) ON DELETE CASCADE,
  version        INTEGER NOT NULL,
  title          TEXT NOT NULL,
  content_sha256 TEXT NOT NULL REFERENCES hub_kb_blobs(content_sha256),
  updated_by     TEXT NOT NULL,
  created_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_kb_rev_entry ON hub_kb_revisions(entry_id, version DESC);
```

- **候选猜测 → 管理员确认 → `''` 快照原子搬迁规则（`M1`、`H3`）**：
  1. 仅项目 `maintainer`（或已加入该项目的 `admin`）上传远端分支名列表触发 `guess_env_mappings`，生成的记录以 `state = 'candidate'` 暂存；**只要某项目 `state = 'active'` 的环境行数为 `0`，该项目严格保持单快照模式（`env_key = ''`），界面无切换器**；
  2. 管理员在「团队 → 项目设置」点击「确认并启用环境映射」时：将所选行转为 `state = 'active'`（至少 1 个且必有唯一 `is_default = 1`），并在**同一事务**内将既有 `scope='project' AND project_id=?pid AND env_key='' AND source_kind='repo_sync'` 的历史条目原子 `UPDATE` 迁入新设的 `default_env_key`（同时将该环境 `head_commit` 置 `NULL` 触发下次完整快进对齐），消除 `''` 残留旧快照；
  3. **UI 说明（`L1`）**：每个环境槽位对应唯一构建分支；若团队生产与预发共用同一分支（如均从 `main` 部署），只需保留 1 条基准映射，无需重复建两个环境。

---

### 2.3 知识库演进合一与多分支/多环境提交模型（解决 `M3–M8`）

#### (1) `.ai/changes/` 双行注释兼容与路径强制归类（`M6`、`M7`、`M8`）
- **双行注释防去重失效（`M6`）**：**原封不动保留第一行 `<!-- devpulse-change-fp: <16位hex> -->`**，确保旧版与新版 `commit_flow.rs` 的精确字符串包含去重继续有效；结构化元数据另起独立第二行（且按拍板 2 **绝不写入用时**）：
  ```markdown
  ## 2026-12-24 19:30 · feat(backend,admin): 支持订单部分退款状态流转

  - **归属端**：跨端（后端、管理端）
  - **关联任务**：#H-45 订单部分退款（REQ-108）
  - **分支**：`feat/order-partial-refund`
  - **变更统计**：6 个文件（+184 / -32）
  - **主要文件**：`backend/src/order/refund.rs` (M)、`frontend-admin/src/pages/OrderRefund.tsx` (M) 等共 6 个文件
  <!-- devpulse-change-fp: 9f3a1c2e8b4d7012 -->
  <!-- devpulse-change-meta: v=1 kind=feat ends=backend,frontend-admin modules=backend/src/order,frontend-admin/src/pages/order capsule=H-45 -->
  ```
- **路径优先归类（`M7`）**：`knowledge.rs` 与 `hub::kb` 对匹配 `(^|/)\.ai/changes/.+\.md$`、`(?i)^docs/changelog\.md$`、`(^|/)guides/evolution-[^/]+\.md$` 的文档，**无条件强制设置 `category = "evolution"`**（覆盖旧月度文件头存量的 `category: guide`）。
- **月度文件按条目切分索引（`M8`）**：本地知识库索引器对 `.ai/changes/**/YYYY-MM.md` 按 `^## YYYY-MM-DD HH:MM · ` 切分为子条目（携带各自时间戳、改动路径样本与 `change_fp`），供 14 天近期强相关 L1 筛选与搜索按 `commit_sha / change_fp` 去重。

#### (2) 提交演进主表 `hub_project_commits` + 分支/环境关联表 `hub_commit_refs`（`M3`、`M4`、`M5`）
解决“同一提交先后推到功能分支、`test`、`prod` 时单列 `branch / env_key` 被覆盖”及“`commit:` 与 `kb:` 双行重复”问题：

```sql
CREATE TABLE IF NOT EXISTS hub_project_commits (
  project_id      TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  commit_sha      TEXT NOT NULL, -- 40 位小写十六进制 SHA
  change_fp       TEXT,          -- 可选关联 devpulse-change-fp（供 squash/cherry-pick 跨 SHA 弱关联折叠，M5）
  author_name     TEXT NOT NULL, -- 经 sanitize 扫描的展示名
  title           TEXT NOT NULL, -- 经 sanitize 扫描的提交首行（<= 200 字）
  summary         TEXT NOT NULL DEFAULT '', -- 融合自 .ai/changes 子条目的业务摘要（<= 800 字，经 sanitize 扫描）
  -- 脱敏文件清单（已剔除敏感路径，<= 100 项）：[{"path":"src/a.rs","status":"M","add":18,"del":4}]
  files_json      TEXT NOT NULL DEFAULT '[]',
  files_total     INTEGER NOT NULL DEFAULT 0,
  additions       INTEGER NOT NULL DEFAULT 0,
  deletions       INTEGER NOT NULL DEFAULT 0,
  ends_json       TEXT NOT NULL DEFAULT '[]',
  is_milestone    INTEGER NOT NULL DEFAULT 0,
  has_change_doc  INTEGER NOT NULL DEFAULT 0,
  touched_kb      INTEGER NOT NULL DEFAULT 0, -- M3: 标记该提交是否包含 docs/ 或 .ai/ 知识库更新（替代独立 kb_snapshot 动态行）
  capsule_id      TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no      INTEGER,
  committed_at    INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  PRIMARY KEY (project_id, commit_sha)
);
CREATE INDEX IF NOT EXISTS idx_hub_commits_time
  ON hub_project_commits(project_id, committed_at DESC);
CREATE INDEX IF NOT EXISTS idx_hub_commits_fp
  ON hub_project_commits(project_id, change_fp) WHERE change_fp IS NOT NULL;

-- M4: 同一 commit_sha 可同时关联多个分支与多个已合入环境，互不覆盖
CREATE TABLE IF NOT EXISTS hub_commit_refs (
  project_id      TEXT NOT NULL,
  commit_sha      TEXT NOT NULL,
  ref_kind        TEXT NOT NULL CHECK (ref_kind IN ('branch','env')),
  ref_name        TEXT NOT NULL, -- branch 名（如 'feat/refund'）或 env_key（如 'test'、'prod'）
  superseded      INTEGER NOT NULL DEFAULT 0, -- M5: 分支强推改写历史后旧不可达提交置 1 默认折叠
  first_seen_at   INTEGER NOT NULL,
  PRIMARY KEY (project_id, commit_sha, ref_kind, ref_name),
  FOREIGN KEY (project_id, commit_sha) REFERENCES hub_project_commits(project_id, commit_sha) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_hub_commit_refs_filter
  ON hub_commit_refs(project_id, ref_kind, ref_name, superseded);
```
- **Squash / Rebase / 强推语义边界（`M5`）**：严格按**同一 `commit_sha` 唯一主键合并为 1 行**；若功能分支经 Squash Merge 生成新主干 SHA 且两者 `change_fp` 相同，查询层将原功能分支 SHA 作为新主干记录的折叠关联子项展示；客户端推送分支时附带该分支最新 `head_sha` 与近 N 个祖先列表，若检测到曾上报的同分支未合入旧 SHA 已不在祖先链上（强推变基），将其 `hub_commit_refs.superseded` 置 `1` 默认隐藏。

---

### 2.4 零时长泄漏的活跃工作面表 `hub_active_footprints`（解决 `H6`）

```sql
CREATE TABLE IF NOT EXISTS hub_active_footprints (
  id                 TEXT PRIMARY KEY, -- 'cap:<capsule_id>' 或显式开启防撞共享的本地工作面随机令牌
  project_id         TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  user_id            TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  capsule_id         TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no         INTEGER,
  -- H6: 严禁写入本机私有任务标题；关联胶囊填 '#H-42'，无胶囊仅填分支简称或 '分支开发中'
  display_label      TEXT NOT NULL,
  work_branch        TEXT,
  base_branch        TEXT,
  ends_json          TEXT NOT NULL DEFAULT '[]',
  modules_json       TEXT NOT NULL DEFAULT '[]',
  paths_json         TEXT NOT NULL DEFAULT '[]', -- 过滤敏感路径后的相对路径（<= 60 条）
  -- H6: 物理不设 started_at / completed_at 列！仅保留滑动过期时间（每次心跳置为 now + 86_400_000）
  expires_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_footprints_proj
  ON hub_active_footprints(project_id, expires_at);
```
- **完成即删**：任务提交合入、胶囊标记 `done / declined / pool` 或取消时，**直接执行 `DELETE FROM hub_active_footprints WHERE id=?1` 物理删除**；`prune_events` 定时执行 `DELETE FROM hub_active_footprints WHERE expires_at <= ?now`。`claim-precheck` 接口仅返回成员名、胶囊号、分支与重叠路径，不返回任何时间字段。

---

### 2.5 本机活跃用时与去标识样本池（拍板 2 + 解决 `H6`、`M9–M11`）

1. **本机 SQLite 追加迁移 `0014_local_task_effort`（仅留本机，不进 `change_log`、不进 Git）**：
   ```sql
   ALTER TABLE tasks ADD COLUMN linked_capsule_id TEXT;
   ALTER TABLE tasks ADD COLUMN linked_capsule_no INTEGER;
   ALTER TABLE tasks ADD COLUMN agent_run_mins INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE tasks ADD COLUMN human_active_mins INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE tasks ADD COLUMN total_active_mins INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE tasks ADD COLUMN manual_override_mins INTEGER;
   ALTER TABLE tasks ADD COLUMN effort_sample_reported INTEGER NOT NULL DEFAULT 0;
   ```
   - **双轨并集计时公式（`M10`）**：
     - **Agent 运行区间**：取该任务下全部 `turns` 的 `[started_at, ended_at]` 时间段并集（单轮运行超过 30 分钟亦完整保留，零漏算）；
     - **人工活跃窗口**：取工作区文件修改保存、打开 Diff 审阅、发送消息、提交代码等本机离散时间点 `t`，每点展开为 `[t - 5min, t + 10min]` 窗口（间隔 `<= 30min` 连续窗口合并）；
     - **总活跃分钟** = `Agent 区间 ∪ 人工窗口` 的并集总分钟数，向上对齐到 **`5 分钟` 步进**，下限 **`15 分钟`**、上限 `4800 分钟`（一键提交或完结胶囊时仅在本机展示给本人，可手改或关闭上报）。
2. **Hub 去标识任务级样本表 `hub_effort_samples`（`H6`、`M9`）**：
   ```sql
   CREATE TABLE IF NOT EXISTS hub_effort_samples (
     sample_id      TEXT PRIMARY KEY, -- 随机 UUIDv4（禁止用带毫秒时间戳的 UUIDv7）
     project_id     TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
     period_ym      TEXT NOT NULL,    -- 自然月桶，如 '2026-12'（不存精确日/时/毫秒时间戳，防与提交时间交叉重识别）
     task_kind      TEXT NOT NULL CHECK (task_kind IN ('bug','feat','refactor','other')),
     end_count      INTEGER NOT NULL CHECK (end_count BETWEEN 1 AND 10),
     ends_json      TEXT NOT NULL DEFAULT '[]', -- 仅存一级端角色 ID（不存精确子目录路径组合）
     scale_tier     TEXT NOT NULL CHECK (scale_tier IN ('S','M','L','XL')), -- S:1-2文件 / M:3-6 / L:7-15 / XL:>15
     actual_mins    INTEGER NOT NULL CHECK (actual_mins BETWEEN 15 AND 4800)
   );
   CREATE INDEX IF NOT EXISTS idx_hub_effort_query
     ON hub_effort_samples(project_id, period_ym DESC, task_kind, end_count, scale_tier);

   -- 项目月度完结基数计数（同样无 user_id，仅用于计算样本覆盖率 M9）
   CREATE TABLE IF NOT EXISTS hub_effort_counters (
     project_id      TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
     period_ym       TEXT NOT NULL,
     completed_total INTEGER NOT NULL DEFAULT 0,
     sampled_total   INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY (project_id, period_ym)
   );
   ```
   - **任务级单次汇总入样（`M9`）**：由本机 `tasks.effort_sample_reported = 0 -> 1` 保证**每个完结任务/胶囊最多入样 1 次**（汇总该任务跨所有提交的总改动文件规模与总活跃分钟），彻底消除“1 个任务拆 3 次提交变成 3 条碎片低估样本”。
3. **相似任务匹配阶梯与置信度三档规则（`M11`）**：
   - 仅检索近 `6 个自然月`（`period_ym >= cutoff_ym`）样本：
     - **第一阶（精确匹配）**：同 `project_id` + 同 `task_kind` + 同单端/跨端属性（`end_count == 1` vs `> 1`）+ `ends_json` 有交集 + `scale_tier` 同档（不足 10 条时扩展至相邻 1 档）；
     - **第二阶（项目同类回退）**：若第一阶 `< 5` 条，放宽端交集与规模档，按同 `project_id` + 同 `task_kind` + 同单端/跨端属性匹配；
   - **输出三档门槛**：
     - **`N >= 10`（常规置信度 `standard`）**：输出 `[P25, P75]` 区间 + `P50` 中位数 + 覆盖率（`sampled_total / completed_total`）+ `近 6 个月 N 条相似任务 · 仅供参考`；
     - **`5 <= N <= 9`（低置信度 `low_confidence`）**：输出去极值修剪范围 `[第2小值, 第2大值]` + `P50` 中位数，显式标注 **`样本较少（N 条，低置信度粗参，仅供参考）`**；
     - **`N < 5`（样本不足 `insufficient_sample`）**：**严禁输出小时数区间**，固定显示 `历史同类样本不足（当前 N/5 条）· 规模初判 <S/M/L/XL>`。

---

### 2.6 带租约与队列过期的提单影响分析表 `capsule_impacts`（拍板 3 + 解决 `H7`）

```sql
CREATE TABLE IF NOT EXISTS capsule_impacts (
  capsule_id             TEXT PRIMARY KEY REFERENCES capsules(id) ON DELETE CASCADE,
  project_id             TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  -- 默认提单创建即填入 'done' + analysis_basis='rule_only'；用户点「AI 深度分析」才转 'queued'
  status                 TEXT NOT NULL CHECK (status IN ('queued','running','done','failed','skipped')),
  analysis_basis         TEXT NOT NULL DEFAULT 'rule_only'
                         CHECK (analysis_basis IN ('rule_only','repo_full','hub_kb_only')),
  fallback_reason        TEXT,
  base_env_key           TEXT,
  base_commit            TEXT,
  input_fingerprint      TEXT NOT NULL,
  -- H7: 租约抢占三件套 + 队列过期时间
  runner_user_id         TEXT,
  claim_token            TEXT,
  lease_expires_at       INTEGER,
  attempt                INTEGER NOT NULL DEFAULT 0,
  max_attempts           INTEGER NOT NULL DEFAULT 2,
  queue_expires_at       INTEGER, -- 入队 + 24h 后未执行自动转 done(rule_only) 防开机积压雪崩
  -- 结构化分析结果（回写前全部经 Schema 强校验 + H5 sanitize 扫描）
  affected_ends_json     TEXT NOT NULL DEFAULT '[]',
  affected_modules_json  TEXT NOT NULL DEFAULT '[]',
  candidate_paths_json   TEXT NOT NULL DEFAULT '[]',
  affected_apis_json     TEXT NOT NULL DEFAULT '[]',
  pitfalls_json          TEXT NOT NULL DEFAULT '[]',
  missing_questions_json TEXT NOT NULL DEFAULT '[]',
  complexity_tier        TEXT CHECK (complexity_tier IN ('S','M','L','XL')),
  est_min_mins           INTEGER,
  est_median_mins        INTEGER,
  est_max_mins           INTEGER,
  est_sample_count       INTEGER NOT NULL DEFAULT 0,
  est_coverage_pct       INTEGER,
  est_confidence         TEXT NOT NULL DEFAULT 'insufficient_sample'
                         CHECK (est_confidence IN ('standard','low_confidence','insufficient_sample')),
  est_basis_note         TEXT NOT NULL DEFAULT '',
  summary_markdown       TEXT NOT NULL DEFAULT '',
  agent_engine           TEXT,
  token_non_cached       INTEGER,
  tool_calls             INTEGER,
  updated_at             INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_capsule_impacts_lease
  ON capsule_impacts(project_id, status, lease_expires_at, updated_at ASC)
  WHERE status IN ('queued','running');
```

---

### 2.7 全表保留期（TTL）与单次载荷上限汇总（解决 `M12`）

| 表名 / 接口 | 保留期限（由 `prune_events` 定时分批清理） | 单次载荷 / 批量硬上限 |
| --- | --- | --- |
| `hub_kb_entries` / `revisions` | 软删墓碑 `deleted_at` 保留 **30 天**后清理；单篇历史修订最多保留最近 **20 版** | 单篇 `<= 512 KiB`；单批同步 `<= 200 篇`；列表单页 `<= 200 条`（默认不含正文） |
| `hub_kb_blobs` | 无 `entries` 且无 `revisions` 引用、创建满 **1 小时**的孤儿 Blob 每次清理 `LIMIT 200` | `POST /api/kb/blobs/batch` 单批 `<= 50 个 SHA` 且响应总字节 `<= 4 MiB` |
| `hub_project_commits` / `refs` | 普通提交保留 **90 天**；`is_milestone=1` 保留 **365 天** | 单次 `push` 上报 `<= 50 个提交`；单提交 `files_json <= 100 项` |
| `hub_active_footprints` | 完结**立即物理 `DELETE`**；无心跳满 **24 小时**物理 `DELETE` | `paths_json <= 60 条`、`modules_json <= 16 条` |
| `hub_effort_samples` | 按 `period_ym` 保留最近 **6 个自然月** | 每完结任务最多 `1 条` |
| `capsule_impacts` | `queued` 超 **24 小时**自动停止排队并保留 `rule_only` 结果；随胶囊删除级联清理 | `summary_markdown <= 800 字`，`candidate_paths <= 20 条` |

---

## 3. 同步协议、专用脱敏与真实权限矩阵

### 3.1 环境快照 CAS 比较并交换同步与分页镜像协议（`H2`、`H3`）
1. **CAS 快进同步（`POST /api/kb/sync`）**：
   - 客户端先调 `GET /api/projects/{id}/envs` 拿到全部 `state = 'active'` 的 `(env_key, branch_name, mapping_version, head_commit)`；
   - 本机执行 `git fetch origin <branch_name>` 获取最新 `new_head`：
     - 若 `head_commit == Some(new_head)` → 无变化跳过；
     - 若 `head_commit == Some(old)` → 本机必须验证 `git merge-base --is-ancestor <old> <new_head>` 通过才允许上传（非快进祖先时跳过并提示管理员核查远端是否强推）；
   - 请求携带 `{ project_id, env_key, source_branch, mapping_version, expected_head, new_head, commit_at, entries, is_final_batch, all_repo_paths }`（大库超 200 篇时分批上传，仅最后一批 `is_final_batch=true` 携带全量路径集执行同 `env_key` 清理与 `head_commit` 原子推进，或总篇数 `<= 200` 单事务一次完成）；
   - 服务端在**单一 `Immediate` 写事务**中校验 `state == 'active' && mapping_version == req.mapping_version && head_commit IS req.expected_head`，不满足立即返回 `409`；若该项目已有 `active` 环境映射而请求未带 `env_key / mapping_version`（旧版客户端），直接返回 **`426 Upgrade Required`**。
2. **游标分页拉取 + 完整拉完后按环境目录清理（`write_kb_mirror`）**：
   - 客户端调用 `GET /api/kb/entries?project_id=<pid>&env_key=<env>&include_content=false&cursor=<c>&limit=200` 循环翻页直至 `has_more == false`；
   - 比对本地 `<data_dir>/hub-kb/<space>/<proj>/envs/<env>/`（共享层为 `_shared/`）已有文件的 SHA-256，仅对新增或变更的 `content_sha256` 分批请求 `POST /api/kb/blobs/batch` 落盘；
   - **铁律**：仅在 `has_more == false` 且所有缺失 Blob 全部写盘成功后，才删除该 `<env>` 目录内不在本次完整清单中的旧文件；任何一页网络中断均保留旧文件不动，彻底杜绝截断误删。

### 3.2 多行/连接串专用出站脱敏管道（`H5`）
在 `crates/devpulse-core/src/sanitize.rs` 构建独立于布尔阻断函数的全文扫描与脱敏器 `scan_and_redact_text(full_text)`（客户端出站前 + Hub 入库前双端执行，且**必须在长度截断前对完整原文扫描**）：
1. **跨行块级状态机**：识别 `-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----`（含未闭合块直至文末或空行）整段替换为 `[REDACTED:PEM_KEY]`；
2. **URI / DSN 连接串凭据**：匹配 `[a-zA-Z][a-zA-Z0-9+.-]*://[^/\s:@]+:[^@\s/]+@` 及无引号 KV 连接串中的 `password / passwd / pwd / secret / token / access_key`（不设 16 位最低长度门槛，短密码同样捕获，仅放行明确占位词 `changeme / example / placeholder / <secret>`）；
3. **主流令牌与密钥**：GitHub (`gh[pousr]_*`, `github_pat_*`)、云厂商 `AKIA* / LTAI*`、OpenAI/Anthropic `sk-*`、Slack `xox*`、三段式 JWT `eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+` 及 `Bearer` 令牌；
4. **分场景策略**：
   - `hub_kb_entries` 知识文档入库：命中任一规则**整篇拒绝入库**并列入 `blocked_sensitive` 报告；
   - 提交标题/变更摘要/分支名/影响分析结论：命中片段执行 `[REDACTED]` 掩码替换后入库；`files_json` / `candidate_paths` / `footprints.paths_json` 命中 `sensitive_reason(path)` 直接**整条路径剔除**。

### 3.3 对齐现行 `can_access_project` 的真实权限矩阵（修正 `H4`）

> 说明：服务端不存在独立的“免仓库角色”；成员权限严格由团队角色（`admin | member`）、项目可见性（`private | team`）与 `hub_project_members`（`maintainer | developer`）共同决定。**注意：按 `projects.rs:195` 现行红线，未加入 `private` 项目的团队 `admin` 无权读写该私有项目的知识库、动态与胶囊资产。**

| 资源 / 动作 | 已加入项目的 `admin` 或项目 `maintainer` | 项目 `developer`（含绑定本地仓与免仓库运行态） | `visibility='team'` 项目的普通团队成员 | **未加入 `private` 项目的团队 `admin` 或其他成员** |
| --- | :---: | :---: | :---: | :---: |
| 查看候选分支猜测、确认/修改环境映射与基准、配提交 URL 模板 | ✅ | ❌（只读） | ❌（只读） | ❌ (`403`) |
| 强制重置回滚某环境快照（`force_reset: true`） | ✅ | ❌ | ❌ | ❌ (`403`) |
| CAS 上报环境分支知识快照、`push` 上报提交演进与去标识工时样本 | ✅（需本机绑仓） | ✅（需本机绑仓） | ✅（需本机绑仓） | ❌ (`403`) |
| 分页拉取知识库、切换环境阅读、`全部/规范/演进` 筛选与跳网页链接 | ✅ | ✅ | ✅ | ❌ (`403`) |
| 手动触发提单「AI 深度影响分析」、查看重叠冲突预警 | ✅ | ✅ | ✅ | ❌ (`403`) |
| 主动开启本机承接项目只读影响分析（抢占租约） | ✅（需本机开启+绑仓） | ✅（需本机开启+绑仓） | ❌（仅显式项目成员可承接） | ❌ (`403`) |
| 查看按人汇总的工时或代码量统计 | **🚫 物理无此数据与接口** | **🚫 物理无此数据与接口** | **🚫 物理无此数据与接口** | **🚫** |

---

## 4. UI 入口与交互细节

1. **「项目知识库」页（`DocsPage.tsx`）**：
   - **环境切换器**：仅当该项目 `state == 'active'` 的环境数 **`>= 2`** 时渲染（如 `[生产 · 基准] [测试]`）；`<= 1` 个环境时隐藏切换器，仅在副标题显示当前快照分支与短 SHA；
   - **`[全部] [规范] [演进]` 三态主筛选**：「规范」只看 7 类现行静态文档；「演进」合并原「项目历史」，按时间轴展示 `hub_project_commits`（带多分支/环境流转徽标 `[生产] [测试]` 与 `📚 含知识库更新` 标记，**不展示任何用时字段**）；
   - **详情两级查看（`L2`）**：展开演进卡即见中文摘要与脱敏文件清单；本机有该仓直接内联渲染 `DiffView`；免仓库时若项目配置了 `https://` `commit_url_template`（或显式放行内网 `http://` 模板），或 `sanitized_remote` 明确匹配 `github.com / gitlab.* / gitee.com`，显示 `[↗ 在浏览器打开提交页]`，未知自建域名提示管理员配置提交链接模板。
2. **「团队 → 项目设置」弹窗（`TeamPage.tsx`）**：
   - 展示 `state='candidate'` 的自动猜测环境分支建议条，管理员点「确认并启用」后才激活多环境隔离；附一行说明：`每环境对应一个独立分支；多环境共用同一分支发布时保留单行即可`。
   - 影响分析策略默认选中 `手动点击触发深度分析（默认提供零 Token 规则预判）`。
3. **「设置 → 团队协同」页（`SettingsPage.tsx`）**：
   - 新增两个默认保护隐私与额度的显式开关：
     - `空闲时协助执行已加入项目的只读影响分析`：**默认关闭**（开启后可设每日上限，默认 `15 次/天`、本机无运行中任务时单并发接单）；
     - `任务完结时向项目贡献去标识工时统计样本（仅自然月与规模分桶，不含身份与代码指纹）`：默认开启，可随时一键关闭。
4. **「协作胶囊 / 待认领池」（`CapsulesPage.tsx`）与 `NewTaskPage.tsx`**：
   - 胶囊详情头部默认秒出 `rule_only` 规则预判卡（命中端、模块、`covers` 暗坑与含覆盖率/置信度标注的历史工时区间），右上角提供 **`[✨ AI 深度分析]`** 按钮（点击后入队并实时显示租约执行状态）；
   - 认领或转任务时触发 `claim-precheck` + 本机 `git rev-list`：发现文件/模块重叠或本地基线落后时展示黄色提示横幅（不展示对方开始时间与时长，提供一键留言、默认勾选先 `fetch` 最新基线建 worktree 及不加锁的 **`[知晓并继续]`**）。

---

## 5. Token 成本控制与安全收敛（解决 `H7`、`H8`）

### 5.1 演进记录派活注入硬门禁（日常全任务省 Token）
- `category == "evolution"` 条目**永不进入 L0（`0 tok`）**；
- **普通演进流水默认不进 L1（`0 条`）**；仅当满足① `is_milestone == true`（或 `evolution-*.md` 阶段总结）且词元相关，或② 切分后的月度子条目时间在 **14 天内**且改动路径/模块与当前任务目标路径或核心词元强重合时，才允许进入 L1，且全局硬顶 **`<= 3 条 / <= 120 tok`**。

### 5.2 提单影响分析的「探索 + 禁用工具汇总终轮」保底机制（`H8`）
1. **默认零 Token 规则先行**：所有新提单默认先由纯 Rust 规则引擎（端路径关键词 + 知识库 `covers/tags` 倒排匹配 + `hub_effort_samples` 统计）在 `< 15ms` 内生成 `rule_only` 初版结果，日常 80% 简单单据无需启动大模型。
2. **手动触发深析时的两段式预算（拒绝硬杀丢结果）**：
   - **首轮极简注入**：采用 `TaskProfile::ImpactAnalysis`（写码/Git 规范 `L0 = 0 tok`，仅带端模块目录树 `<= 250 tok` + 强命中暗坑/契约 L1 `<= 350 tok` + 专用 JSON Schema 指令 `~220 tok`，本地无专有 overlay 时卸载 `devpulse_kb` MCP）；推理强度默认 `effort = low`；
   - **阶段 A（只读工具探索，有仓上限 `5` 次调用，免仓 `2` 次）**：允许模型执行只读文件检索；若在上限内已返回合法 JSON 则直接完成；
   - **阶段 B（预留最后 1 轮禁用工具纯汇总）**：一旦探索达到上限仍未产出 JSON，**不直接强杀作废**——Codex 发送专用禁用工具 JSON 收尾 `turn/steer`（不使用 `guardrail.rs` 旧版三段文本提示词）；Claude Code / 流式 CLI 则停止探索子进程，提取已获取的只读线索摘要发起 **1 次禁用全部工具（`tools=[]` / `--max-turns 1`）的纯 JSON 格式化汇总调用**；
   - **结构校验与无缝回落**：输出经严格 JSON Schema 反序列化 + 相对路径规范化 + `H5` 脱敏扫描；若终轮仍超时或格式非法，**自动保留/回落至 `rule_only` 规则结果并记录 `fallback_reason`**，确保已消耗 Token 不造成空白坏卡。
3. **飞书/外部单据不可信输入隔离**：提单标题与正文置于 `<untrusted-ticket-content>` 数据围栏内，执行进程强制开启 `ReadOnly` 沙箱、工作目录锁死在绑定仓库根目录（拒绝 `..` 与外部绝对路径读取），不挂载任何具备写副作用的自定义连接器。

---

## 6. 七阶段实施顺序与可测试验收标准

```mermaid
flowchart LR
    P0["P0: 基础底座 (读写分离 + 安全迁移备份 + 分页 + 专用脱敏 + 权限校正)"] --> P1["P1: 环境快照 (候选确认 + CAS防倒退 + env_key全链路 + 旧端426)"]
    P1 --> P2a["P2a: 演进合一 (双行指纹 + 按SHA多引用合并 + 三态筛选 + 网页链接)"]
    P1 --> P2b["P2b: 冲突预警 (零Token提前交付 · 无时长足迹即删 + 基线落后黄条)"]
    P2a --> P3["P3: 用时采集 (本机双轨计时 · 不进Git · 任务级去标识月桶攒样本)"]
    P2b --> P4["P4: 影响分析 (规则版默认 -> 节点Opt-in租约抢占 -> 预留汇总轮深析)"]
    P3 --> P4
    P4 -. "远期独立评审 AGENTS.md 红线后再启动" .-> P5["P5: 在线节点代读脱敏 Diff (独立验收)"]
```

### P0：基础底座（表迁移、分页、脱敏、并发锁与权限基线）
- **交付内容**：Hub SQLite 1 写 4 读连接池；`VACUUM INTO` 备份 + 关外键防修订清零迁移 `kb_env_blobs_v1` + 孤儿 Blob GC + 全表 TTL；`GET /api/kb/entries` 游标分页 + `POST /api/kb/blobs/batch`；`devpulse-core::sanitize` 多行 PEM / DSN 脱敏器；核对私有项目未加入 `admin` 的 `403` 守卫。
- **验收用例**：
  1. 构造含 50 条词条与 120 条 `hub_kb_revisions` 的旧库执行迁移：迁移后备份文件可读、`entries` 与 `revisions` 行数只字不差、`PRAGMA foreign_key_check` 返回 0 行；模拟中途失败回滚与重复启动均幂等无损；
  2. 构造 650 篇文档项目走游标分页拉取：客户端完整拉取 650 篇无截断；模拟第 2 页断网报错时，本地既有镜像文件 **0 误删**；
  3. 单元测试覆盖跨行闭合/未闭合 PEM、带短密码的 `postgres://` / `redis://` DSN、JWT 与敏感路径剔除。

### P1：环境分支快照隔离（候选确认、CAS 防倒退、全链路 `env_key`）
- **交付内容**：`hub_project_env_branches`（`candidate -> active` 管理员确认流、`is_default` 部分唯一索引、`env_key` 保留字拦截、`''` 快照原子迁入默认环境）；`mapping_version + expected_head` CAS 同步；旧客户端 `426` 拦截；本地 `_shared` / `envs/<env_key>` 镜像隔离；搜索/问答/MCP 贯穿 `env_key`；`>= 2` 个激活环境才显示切换器。
- **验收用例**：
  1. 两台节点并发基于同一 `expected_head` 同步 `test` 环境：仅 1 台 `200` 成功，另 1 台稳定返回 `409 HeadConflict`；构造带未来 `commit_at` 的历史提交、远端强推与管理员改绑分支（`mapping_version + 1`），均按 CAS 规则正确放行或拦截，不发生永久死锁；
  2. 同步并清理 `test` 环境删减文档时，`prod` 环境与 `_shared` 同名文档不受任何影响；不带 `env_key` 的旧版同步请求被返回 `426`。

### P2a：知识库与演进记录合一（去重、三态筛选、L1 门禁、本机 Diff + 网页链接）
- **交付内容**：`.ai/changes/` 双行注释格式与存量兼容；路径强制归类 `evolution` 与月度文件按二级标题切分子条目；`hub_project_commits + hub_commit_refs` 多分支/环境聚合与强推 `superseded` 折叠；`DocsPage` `全部 / 规范 / 演进` 三态筛选；L1 普通演进流水禁入（仅里程碑与 14 天强相关 `<= 3 条 / 120 tok`）；详情本机 `git show` + `https` 优先网页链接。
- **验收用例**：
  1. 同一 `commit_sha` 同时含代码改动、`.ai/changes/` 条目与 `docs/` 更新，且先后推送到 `feat/x`、`test`、`main`：`hub_project_commits` 查询行数恒为 `1`，`hub_commit_refs` 准确聚合 3 个徽标，无 `commit:` 与 `kb:` 双行重复；
  2. 新旧两种 `devpulse-change-fp` 格式混排在同一月度文件时，一键提交与 `pre-commit` 均零重复追加；
  3. 注入账单单测断言：含 300 条普通演进子条目时常规任务 `L1 演进条目数 == 0`；构造 1 条 3 天前同文件演进子条目时精确召回 1 条且 `<= 120 tok`。

### P2b：认领冲突与分支落后非阻断预警（零 Token 提前交付）
- **交付内容**：`hub_active_footprints`（无起止时间列、完成即物理 `DELETE`、24h 过期清理、不传私有任务标题）；基于知识库 `covers` / 模块路径与本机 `git rev-list` 的 `claim-precheck` 黄色预警横幅。
- **验收用例**：
  1. 任务完成或释放胶囊后查询数据库，`hub_active_footprints` 对应行数为 `0`；`claim-precheck` 响应 JSON 不含任何时间戳或时长字段；
  2. 命中同文件/同模块活跃足迹及本地落后远端提交时弹出黄条，点击「知晓并继续」零阻断顺畅创建任务。

### P3：本机用时双轨采集与去标识样本积累（先攒样本，达标再展）
- **交付内容**：本机 `0014` 迁移；Agent 运行并集 ⊕ 人工活跃窗计时（5 分钟步进、下限 15 分钟）；**确认 `.ai/changes/` 零用时写入**；任务/胶囊完结汇总上报随机 UUIDv4 + `period_ym` 去标识样本与覆盖率计数器；实现 `N < 5`（样本不足不展小时）、`5 <= N <= 9`（低置信去极值范围）、`N >= 10`（常规 `P25–P75`）统计器。
- **验收用例**：
  1. 模拟单轮运行 45 分钟的 Agent 任务 + 跨夜 10 小时静默：45 分钟运行时间无遗漏，10 小时静默被剔除，生成提交后 `git diff` 中 `.ai/changes/` 不含任何用时字样；
  2. 同一任务分 3 次 commit 提交后完结，`hub_effort_samples` 仅新增 `1` 行，且表内无 `user_id / change_fp / commit_sha / 毫秒时间戳`。

### P4：提单影响分析（规则版默认 → 节点 Opt-in 租约深析）
- **交付内容**：默认 0-Token `rule_only` 规则预判；客户端显式 Opt-in 开关（默认关）+ 日配额 + 空闲单并发接单；`claim_token + lease_expires_at + attempt + 24h queue_expires_at` 租约状态机；预留最后 1 轮禁用工具纯 JSON 汇总与失败回落 `rule_only`；`<untrusted-ticket-content>` 只读沙箱隔离。
- **验收用例**：
  1. **抢占与租约容错**：模拟接单 Runner 进程崩溃断联，租约到期后第 2 台开启共享的节点成功接管重跑，原节点恢复后迟到的旧 `claim_token` 回写被 `409` 拒绝；未加入私有项目的管理员或未开启共享开关的节点无法领取任务；
  2. **跨 Agent 实测与保底门禁**：在 `Codex` 与 `Claude Code` 上各用 `>= 8` 张真实单据（含触达探索轮上限的复杂单）实测——验证探索达上限时禁用工具汇总终轮正常触发，**有效结构化产率（合法 JSON 或平滑回落 `rule_only` 非空卡）达到 `100%`（其中原生有效 JSON 率 `>= 90%`）**，同步记录双 Agent 各自的 `P50 / P90` 非缓存输入基线并写入账单监控，且工作区 `git status --porcelain` 输出为空。

### P5：在线有仓节点代读脱敏 Diff（后置独立立项，本期不做）
- **启动前置门禁**：仅在 `P0–P4` 稳定运行且团队确有高频“内网无 GitLab 账号急需看补丁”诉求时，先提交 `AGENTS.md` 红线例外评审，通过后单独实施：
  1. 项目级开关默认关闭 + 节点主人本机单独同意开启 + 仅限该项目显式成员（`hub_project_members`）请求，拒绝 `visibility='team'` 泛全员调用；
  2. 仅接受已登记在 `hub_project_commits` 的 40 位完整 SHA，响应节点本机核验仓库 `repo_key` 并通过 `git branch -r --contains <sha>` 确认该提交可从 `refs/remotes/origin/*` 到达（杜绝读取未推送草稿或撤销点）；
  3. 请求绑定 `(requester_id, target_runner_id, sha, one_time_token, expires_at)` 定向投递与验签（防伪造回复），内存短期缓存每次读取重验当前请求者项目权限，留审计元数据但不落盘补丁；
  4. 调用 `git show --no-ext-diff --no-textconv --first-parent` 规避外部 git 配置脚本执行并明确合并提交与首父对比；截断前跑 `H5` 全文扫描，**凡单文件命中任何疑似密钥，该文件整段补丁不予返回**。
