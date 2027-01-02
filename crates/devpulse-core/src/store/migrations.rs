//! 版本化迁移：`PRAGMA user_version` 记录已应用条数，只追加、永不改写已发布的迁移。

pub const MIGRATIONS: &[&str] = &[
    // 0001 —— v2 初始 schema
    r#"
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- 可同步元数据行公共列：id(UUIDv7) / created_at / updated_at / rev / origin_device / deleted_at(墓碑)
CREATE TABLE spaces (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL CHECK (kind IN ('local','team')),
  name          TEXT NOT NULL,
  hub_url       TEXT,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  rev           INTEGER NOT NULL DEFAULT 1,
  origin_device TEXT NOT NULL,
  deleted_at    INTEGER
);

CREATE TABLE projects (
  id            TEXT PRIMARY KEY,
  space_id      TEXT NOT NULL REFERENCES spaces(id),
  name          TEXT NOT NULL,
  remote_url    TEXT,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  rev           INTEGER NOT NULL DEFAULT 1,
  origin_device TEXT NOT NULL,
  deleted_at    INTEGER
);

-- 仅本机：项目在每台设备上的检出路径（不同步，“不搬资产”）
CREATE TABLE project_checkouts (
  project_id TEXT NOT NULL REFERENCES projects(id),
  device_id  TEXT NOT NULL,
  path       TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, device_id)
);

CREATE TABLE tasks (
  id               TEXT PRIMARY KEY,
  space_id         TEXT NOT NULL REFERENCES spaces(id),
  project_id       TEXT REFERENCES projects(id),
  title            TEXT NOT NULL,
  title_source     TEXT NOT NULL DEFAULT 'auto',
  status           TEXT NOT NULL DEFAULT 'active',
  scratch          INTEGER NOT NULL DEFAULT 0,
  pinned           INTEGER NOT NULL DEFAULT 0,
  archived_at      INTEGER,
  last_activity_at INTEGER NOT NULL,
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  rev              INTEGER NOT NULL DEFAULT 1,
  origin_device    TEXT NOT NULL,
  deleted_at       INTEGER
);
CREATE INDEX idx_tasks_activity ON tasks(space_id, archived_at, last_activity_at DESC);

CREATE TABLE sessions (
  id               TEXT PRIMARY KEY,
  task_id          TEXT NOT NULL REFERENCES tasks(id),
  engine           TEXT NOT NULL,
  engine_thread_id TEXT,
  exec_device      TEXT NOT NULL,
  workspace_mode   TEXT NOT NULL,
  cwd              TEXT,
  branch           TEXT,
  base_commit      TEXT,
  status           TEXT NOT NULL DEFAULT 'idle',
  item_seq         INTEGER NOT NULL DEFAULT 0,
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  rev              INTEGER NOT NULL DEFAULT 1,
  origin_device    TEXT NOT NULL,
  deleted_at       INTEGER
);
CREATE INDEX idx_sessions_task ON sessions(task_id);

CREATE TABLE turns (
  id              TEXT PRIMARY KEY,
  session_id      TEXT NOT NULL REFERENCES sessions(id),
  ordinal         INTEGER NOT NULL,
  intent          TEXT NOT NULL,
  status          TEXT NOT NULL,
  prompt          TEXT NOT NULL,
  engine_turn_id  TEXT,
  failure_kind    TEXT,
  failure_message TEXT,
  started_at      INTEGER,
  ended_at        INTEGER,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  rev             INTEGER NOT NULL DEFAULT 1,
  origin_device   TEXT NOT NULL,
  UNIQUE (session_id, ordinal)
);

-- 只追加：流式 delta 不落库，只存完成态条目
CREATE TABLE turn_items (
  id             TEXT PRIMARY KEY,
  session_id     TEXT NOT NULL REFERENCES sessions(id),
  turn_id        TEXT NOT NULL REFERENCES turns(id),
  seq            INTEGER NOT NULL,
  kind           TEXT NOT NULL,
  engine_item_id TEXT,
  payload        TEXT NOT NULL,
  created_at     INTEGER NOT NULL,
  origin_device  TEXT NOT NULL,
  UNIQUE (session_id, seq)
);
CREATE UNIQUE INDEX idx_items_engine ON turn_items(session_id, engine_item_id) WHERE engine_item_id IS NOT NULL;

-- 本地增量变更日志：seq 即推送游标；临时会话不写入
CREATE TABLE change_log (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  entity     TEXT NOT NULL,
  entity_id  TEXT NOT NULL,
  op         TEXT NOT NULL,
  rev        INTEGER NOT NULL,
  device_id  TEXT NOT NULL,
  changed_at INTEGER NOT NULL
);

-- 同步对端（GitHub 私有仓 / 自托管 hub）的游标
CREATE TABLE sync_peers (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL CHECK (kind IN ('github','hub')),
  target      TEXT NOT NULL,
  push_cursor INTEGER NOT NULL DEFAULT 0,
  pull_cursor TEXT,
  updated_at  INTEGER NOT NULL
);
"#,
    // 0002 —— 跨设备识别同一仓库的单向标识（由其他设备同步而来的项目没有 remote_url）
    "ALTER TABLE projects ADD COLUMN repo_key TEXT;",
    // 0003 —— 回合 Token 用量（引擎事件采集，只留本机，不进变更日志、不参与同步）
    r#"
CREATE TABLE turn_usage (
  turn_id    TEXT PRIMARY KEY REFERENCES turns(id) ON DELETE CASCADE,
  model      TEXT,
  effort     TEXT,
  input      INTEGER NOT NULL,
  cached     INTEGER NOT NULL,
  output     INTEGER NOT NULL,
  reasoning  INTEGER NOT NULL,
  total      INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
"#,
    // 0004 —— 项目级飞书文档绑定与轮询条目（本机表，不进变更日志、不存密钥与 OAuth Token）
    r#"
CREATE TABLE feishu_bindings (
  id              TEXT PRIMARY KEY,
  project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  doc_url         TEXT NOT NULL,
  doc_type        TEXT NOT NULL CHECK (doc_type IN ('docx','bitable','sheet','wiki')),
  doc_token       TEXT NOT NULL,
  table_id        TEXT NOT NULL DEFAULT '',
  view_id         TEXT,
  kind            TEXT NOT NULL CHECK (kind IN ('buglist','requirement','doc')),
  title           TEXT NOT NULL,
  sync_to_kb      INTEGER NOT NULL DEFAULT 1,
  kb_path         TEXT,
  poll_enabled    INTEGER NOT NULL DEFAULT 1,
  last_polled_at  INTEGER,
  last_synced_at  INTEGER,
  last_revision   TEXT,
  last_error      TEXT,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  UNIQUE (project_id, doc_token, table_id)
);
CREATE INDEX idx_feishu_bindings_project ON feishu_bindings(project_id);

CREATE TABLE feishu_items (
  id                TEXT PRIMARY KEY,
  binding_id        TEXT NOT NULL REFERENCES feishu_bindings(id) ON DELETE CASCADE,
  project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  source_kind       TEXT NOT NULL CHECK (source_kind IN ('comment','mention','record','section')),
  external_id       TEXT NOT NULL,
  item_type         TEXT NOT NULL CHECK (item_type IN ('bug','requirement','comment','mention')),
  title             TEXT NOT NULL,
  content           TEXT NOT NULL,
  author_name       TEXT,
  author_open_id    TEXT,
  mentioned_me      INTEGER NOT NULL DEFAULT 0,
  status            TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','converted','dismissed')),
  source_url        TEXT NOT NULL,
  revision_hash     TEXT NOT NULL,
  linked_task_id    TEXT REFERENCES tasks(id) ON DELETE SET NULL,
  raw_meta          TEXT,
  source_updated_at INTEGER NOT NULL,
  first_seen_at     INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL,
  UNIQUE (binding_id, source_kind, external_id)
);
CREATE INDEX idx_feishu_items_project ON feishu_items(project_id, status, updated_at DESC);
CREATE INDEX idx_feishu_items_binding ON feishu_items(binding_id, updated_at DESC);
"#,
    // 0005 —— 飞书多维表多子表枚举与条目所属子表元数据
    r#"
ALTER TABLE feishu_bindings ADD COLUMN tables_json TEXT;
ALTER TABLE feishu_items ADD COLUMN table_id TEXT;
ALTER TABLE feishu_items ADD COLUMN table_name TEXT;
CREATE INDEX idx_feishu_items_table ON feishu_items(binding_id, table_id, updated_at DESC);
"#,
    // 0006 —— 团队空间标识与中心项目映射（M1：一团队多项目 + 一人多团队）
    r#"
ALTER TABLE spaces ADD COLUMN team_id TEXT;
ALTER TABLE projects ADD COLUMN hub_project_id TEXT;
CREATE UNIQUE INDEX idx_projects_space_hub ON projects(space_id, hub_project_id) WHERE hub_project_id IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX idx_spaces_kind_hub ON spaces(kind, hub_url) WHERE deleted_at IS NULL;
"#,
    // 0007 —— 修正历史手动停止任务的任务状态（从误标的 done 纠正为 stopped）
    r#"
UPDATE tasks SET status = 'stopped'
WHERE status = 'done' AND deleted_at IS NULL
  AND (SELECT t.status FROM turns t
       JOIN sessions s ON s.id = t.session_id
       WHERE s.task_id = tasks.id AND s.deleted_at IS NULL
       ORDER BY s.created_at DESC, s.id DESC, t.ordinal DESC LIMIT 1) = 'interrupted';
"#,
    // 0008 —— 多设备同步增强：三方合并基线、待人工选择冲突记录与跨设备同仓项目别名映射
    r#"
CREATE TABLE sync_bases (
  entity        TEXT NOT NULL,
  entity_id     TEXT NOT NULL,
  snapshot_json TEXT NOT NULL,
  rev           INTEGER NOT NULL,
  origin_device TEXT NOT NULL,
  updated_at    INTEGER NOT NULL,
  PRIMARY KEY (entity, entity_id)
);

CREATE TABLE sync_conflicts (
  id              TEXT PRIMARY KEY,
  entity          TEXT NOT NULL,
  entity_id       TEXT NOT NULL,
  entity_label    TEXT NOT NULL,
  conflict_fields TEXT NOT NULL,
  base_json       TEXT,
  local_json      TEXT NOT NULL,
  remote_json     TEXT NOT NULL,
  remote_device   TEXT NOT NULL,
  remote_name     TEXT NOT NULL,
  remote_rev      INTEGER NOT NULL,
  remote_seq      INTEGER NOT NULL,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  UNIQUE (entity, entity_id)
);
CREATE INDEX idx_sync_conflicts_updated ON sync_conflicts(updated_at DESC);

CREATE TABLE sync_project_aliases (
  alias_id     TEXT PRIMARY KEY,
  canonical_id TEXT NOT NULL,
  repo_key     TEXT NOT NULL,
  merged_at    INTEGER NOT NULL
);
CREATE INDEX idx_sync_project_aliases_canonical ON sync_project_aliases(canonical_id);
"#,
    // 0009 —— 本机已确认需求拆解批次与条目（仅在人工确认闸通过后落库，不进 change_log）
    r#"
CREATE TABLE requirement_batches (
  id                TEXT PRIMARY KEY,
  project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  title             TEXT NOT NULL,
  source_kind       TEXT NOT NULL CHECK (source_kind IN ('local_file','feishu_doc')),
  source_title      TEXT NOT NULL,
  source_ref        TEXT,
  source_url        TEXT,
  agent             TEXT,
  target_binding_id TEXT,
  confirmed_at      INTEGER NOT NULL,
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);
CREATE INDEX idx_req_batches_project ON requirement_batches(project_id, confirmed_at DESC);

CREATE TABLE requirement_items (
  id                       TEXT PRIMARY KEY,
  batch_id                 TEXT NOT NULL REFERENCES requirement_batches(id) ON DELETE CASCADE,
  project_id               TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  code                     TEXT NOT NULL,
  title                    TEXT NOT NULL,
  description              TEXT NOT NULL DEFAULT '',
  acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
  source_quote             TEXT NOT NULL DEFAULT '',
  source_anchor            TEXT,
  suggested_end            TEXT NOT NULL DEFAULT '',
  suggested_module         TEXT NOT NULL DEFAULT '',
  priority                 TEXT NOT NULL DEFAULT 'P1',
  dispatch_mode            TEXT NOT NULL DEFAULT 'pool' CHECK (dispatch_mode IN ('pool','directed')),
  assignee_user_id         TEXT,
  assignee_name            TEXT,
  bitable_binding_id       TEXT,
  bitable_record_id        TEXT,
  bitable_url              TEXT,
  bitable_status           TEXT NOT NULL DEFAULT 'skipped',
  bitable_error            TEXT,
  capsule_id               TEXT,
  capsule_no               INTEGER,
  linked_task_id           TEXT REFERENCES tasks(id) ON DELETE SET NULL,
  status                   TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('pool','open','accepted','done','declined')),
  writeback_status         TEXT,
  created_at               INTEGER NOT NULL,
  updated_at               INTEGER NOT NULL
);
CREATE INDEX idx_req_items_batch ON requirement_items(batch_id, code ASC);
CREATE INDEX idx_req_items_project ON requirement_items(project_id, updated_at DESC);
"#,
    // 0010 —— 需求流程②：任务需求条目/验收标准关联与偏离检测报告（本机表，不进 change_log）
    r#"
CREATE TABLE IF NOT EXISTS task_requirement_links (
  task_id                  TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
  source                   TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('breakdown','manual','feishu')),
  requirement_id           TEXT NOT NULL DEFAULT '',
  requirement_title        TEXT NOT NULL DEFAULT '',
  requirement_summary      TEXT NOT NULL DEFAULT '',
  baseline_doc_path        TEXT,
  baseline_hash            TEXT,
  baseline_snapshot        TEXT,
  feishu_item_id           TEXT,
  acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
  allowed_paths_json       TEXT NOT NULL DEFAULT '[]',
  forbidden_paths_json     TEXT NOT NULL DEFAULT '[]',
  created_at               INTEGER NOT NULL,
  updated_at               INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS task_drift_reports (
  id                 TEXT PRIMARY KEY,
  task_id            TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  project_id         TEXT REFERENCES projects(id) ON DELETE SET NULL,
  trigger            TEXT NOT NULL CHECK (trigger IN ('pre_commit','pre_merge','manual')),
  requirement_id     TEXT,
  requirement_title  TEXT,
  target_branch      TEXT,
  base_commit        TEXT,
  head_commit        TEXT,
  changed_files_json TEXT NOT NULL DEFAULT '[]',
  deterministic_json TEXT NOT NULL DEFAULT '[]',
  ai_audit_json      TEXT,
  overall_status     TEXT NOT NULL CHECK (overall_status IN ('compliant','drifted','inconclusive')),
  enforcement_mode   TEXT NOT NULL DEFAULT 'warn_confirm' CHECK (enforcement_mode IN ('warn_confirm','block')),
  user_action        TEXT NOT NULL DEFAULT 'pending' CHECK (user_action IN ('pending','proceeded_with_ack','change_flow_started','blocked')),
  user_note          TEXT,
  kb_doc_path        TEXT,
  created_at         INTEGER NOT NULL,
  updated_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drift_reports_task ON task_drift_reports(task_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_drift_reports_project ON task_drift_reports(project_id, created_at DESC);
"#,
    // 0011 —— 回合 Token 用量补充调用次数、单次当前上下文占用、峰值上下文与真实窗口（TS-01）
    r#"
ALTER TABLE turn_usage ADD COLUMN calls INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn_usage ADD COLUMN last_context INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn_usage ADD COLUMN peak_context INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn_usage ADD COLUMN context_window INTEGER;
"#,
    // 0012 —— 飞书写入意图与逐条回执，仅本机使用
    super::bitable::SCHEMA,
    // 0013 —— 团队项目标识，用于归并同一项目的本地与团队两条登记
    "ALTER TABLE projects ADD COLUMN hub_slug TEXT;",
    // 0014 —— 作业登记（命令 / 子智能体的启动、结果、退出码与输出），仅本机使用
    super::jobs::SCHEMA,
    // 0015 —— 飞书源头已完成 / 已解决 / 已删除的条目不再算待处理；按已存的状态与解决标记补齐存量
    r#"
ALTER TABLE feishu_items ADD COLUMN source_closed INTEGER NOT NULL DEFAULT 0;
UPDATE feishu_items SET source_closed=1
WHERE json_valid(raw_meta) AND (
  COALESCE(json_extract(raw_meta,'$.solved'),0)=1
  OR COALESCE(json_extract(raw_meta,'$.done'),0)=1
  OR (source_kind='record' AND EXISTS (
    SELECT 1 FROM (
      SELECT '已解决' AS k UNION ALL SELECT '已关闭' UNION ALL SELECT '已完成' UNION ALL SELECT '已修复'
      UNION ALL SELECT '已上线' UNION ALL SELECT '已发布' UNION ALL SELECT '已验证' UNION ALL SELECT '已验收'
      UNION ALL SELECT '已取消' UNION ALL SELECT '已拒绝' UNION ALL SELECT '无需处理' UNION ALL SELECT '作废'
    ) WHERE instr(COALESCE(json_extract(raw_meta,'$.status'),''),k)>0)
    OR lower(trim(COALESCE(json_extract(raw_meta,'$.status'),''))) IN
      ('done','closed','resolved','fixed','completed','cancelled','canceled','rejected','wontfix','duplicate'))
);
"#,
    // 0016 —— 会话选字高亮标记，仅本机使用
    super::highlights::SCHEMA,
    // 0017 —— 团队飞书派活的本机关联与结果待发队列，仅本机使用
    super::hub_dispatch::SCHEMA,
    // 0018 —— 绑定目录时的独立工作区预检结果与默认工作方式（仅本机 project_checkouts，不同步）
    r#"
ALTER TABLE project_checkouts ADD COLUMN default_workspace_mode TEXT NOT NULL DEFAULT 'worktree';
ALTER TABLE project_checkouts ADD COLUMN worktree_preflight_json TEXT;
"#,
    // 0019 —— 同题赛马批次与参赛条目，仅本机使用
    super::race::SCHEMA,
    // 0020 —— 任务附属的只读边聊与消息，仅本机使用
    super::sidechat::SCHEMA,
    // 0021 —— 用量台账（任务回合与辅助调用的 Token 明细，仅本机使用），并回填已有回合
    super::usage::SCHEMA,
    // 0022 —— 私人 Bot 绑定、授权与信箱
    super::bots::SCHEMA,
    // 0023 —— 标准插件本机安装登记、权限确认与熔断状态，仅本机使用（不写 change_log）
    super::plugins::SCHEMA,
    // 0024 —— 接力链与各棒状态，仅本机使用
    super::relay::SCHEMA,
    // 0025 —— 私人 Bot v2（身份拆分、6 态信箱与租约、Wake 历史、自动事件序号去重），仅本机使用
    super::bots::SCHEMA_V2,
    // 0026 —— 私人 Bot 授权有效期与受信设备（手机签批、跨设备管理），仅本机使用
    super::bots::SCHEMA_V3,
    // 0027 —— 从本机 Claude Code / Codex 导入的原生会话登记，防止重复导入，仅本机使用
    super::imports::SCHEMA,
    // 0028 群聊仅驻留本机
    super::rooms::SCHEMA,
    // 0029 —— 核验交付：验收清单、核验状态与只追加的历史，仅本机使用（不写 change_log）
    super::acceptance::SCHEMA,
    // 0030 —— 核验清单支持范围与否定约束类型（scope），仅本机使用
    super::acceptance::SCHEMA_V2,
];
