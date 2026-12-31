//! 多设备同步的领域层：状态导出、增量游标、整行/字段三方冲突合并、跨设备同仓项目归并与标题可选共享（与传输方式无关）。
//!
//! - 导出：读取 `change_log` 游标之后的实体，每个实体只取当前快照，且只含结构化状态字段。
//!   提示词、回复、步骤条目、失败详情、仓库地址、本机路径、自定义分支名一律不导出；
//!   任务标题默认不导出，仅在用户显式开启 `sync_share_task_titles` 开关后导出。
//! - 合并：基于共同基线（`sync_bases`）做三方合并：
//!   - 不同字段（行）并发改动自动合并，不丢失任何一方的改动；
//!   - 同字段（行）并发改为不同值时，按全序键 `(是否删除, rev, 写入设备)` 收敛暂态值，
//!     同时将本机与远端双版本写入 `sync_conflicts`，提示人工选择保留哪一侧；
//!   - 跨设备已各自登记的同仓库项目按归一化远端 URL 的单向标识（`repo_key`）识别并合并为同一个规范项目。
//! - 会话 / 回合为单写者：只接受执行设备自己写出的记录。
//! - 正常导入不写 `change_log`，不会产生回声；自动合并产生新组合态或人工裁决冲突时写回 `change_log` 以便传播收敛。

pub mod merge;

use std::collections::{BTreeMap, HashMap};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::ids::{new_id, now_ms};
use crate::model::*;
use crate::store::{Result, Store, StoreError, log_change};

pub use merge::{FieldSide, LineConflict, LineMergeResult, apply_line_conflict_choices, merge_lines_3way};

/// 同步记录格式版本；不兼容变化时递增，旧客户端跳过更高版本的设备目录。
pub const SYNC_FORMAT: i64 = 1;

/// 本地 meta 键：是否在多设备同步中共享任务标题（默认关闭，`"1"` 表示开启）。
pub const META_SHARE_TASK_TITLES: &str = "sync_share_task_titles";

/// 拒绝异常 rev，避免损坏的记录让后续自增溢出或永远获胜。
const MAX_REV: i64 = 1_000_000_000_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncRecord {
    /// 来源设备 `change_log.seq`，即该设备日志的增量游标。
    pub seq: i64,
    pub id: String,
    pub rev: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
    /// 本次修改所基于的已同步基线修订号（用于精确区分顺延更新与并发分支）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<i64>,
    /// 本次修改所基于的已同步基线写入设备。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_origin: Option<String>,
    #[serde(flatten)]
    pub data: SyncData,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "entity", content = "data", rename_all = "snake_case")]
pub enum SyncData {
    Project {
        name: String,
        /// 归一化仓库地址的单向标识（UUIDv5），仅用于匹配同一仓库。
        repo_key: Option<String>,
    },
    Task {
        project_id: Option<String>,
        status: TaskStatus,
        pinned: bool,
        archived_at: Option<i64>,
        last_activity_at: i64,
        /// 任务标题（仅开启「共享任务标题」开关时外发，默认 None）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Session {
        task_id: String,
        engine: String,
        exec_device: String,
        workspace_mode: WorkspaceMode,
        /// 仅 DevPulse 自动生成的 `devpulse/*` 分支。
        branch: Option<String>,
        status: SessionStatus,
    },
    Turn {
        session_id: String,
        ordinal: i64,
        intent: TurnIntent,
        status: TurnStatus,
        failure_kind: Option<String>,
        started_at: Option<i64>,
        ended_at: Option<i64>,
    },
}

/// 某台对端设备的拉取进度。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PeerDevice {
    pub seq: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub last_push_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SyncPeer {
    pub target: String,
    pub push_cursor: i64,
    pub devices: BTreeMap<String, PeerDevice>,
}

/// 一台设备的一批待导入记录（按 seq 递增）。
#[derive(Debug, Clone, Default)]
pub struct DeviceBatch {
    pub device_id: String,
    pub name: String,
    pub last_push_at: i64,
    pub records: Vec<SyncRecord>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ImportStats {
    pub applied: usize,
    /// 不同字段（行）并发修改已自动合并。
    pub auto_merged: usize,
    /// 同字段（行）并发冲突已保留双版本，待人工选择。
    pub conflicts: usize,
    /// 按远端 URL 识别合并的跨设备同仓项目数。
    pub projects_merged: usize,
    /// 本机版本更新（或相同）而保留本机。
    pub kept_local: usize,
    /// 违反单写者规则、缺少父记录等被拒绝的记录。
    pub rejected: usize,
}

/// 持久化在本地的待人工选择同步冲突（保留本机与远端双版本）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncConflict {
    pub id: String,
    pub entity: String,
    pub entity_id: String,
    pub entity_label: String,
    pub conflict_fields: Vec<String>,
    pub base: Option<serde_json::Value>,
    pub local: serde_json::Value,
    pub remote: serde_json::Value,
    pub remote_device: String,
    pub remote_name: String,
    pub remote_rev: i64,
    pub remote_seq: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 人工裁决冲突的策略。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", content = "fields", rename_all = "snake_case")]
pub enum ConflictResolution {
    /// 保留本机版本。
    Local,
    /// 采用远端版本。
    Remote,
    /// 按冲突字段逐项选择本机或远端。
    Fields(BTreeMap<String, FieldSide>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ProjectSnapshot {
    name: String,
    repo_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct TaskSnapshot {
    project_id: Option<String>,
    status: TaskStatus,
    pinned: bool,
    archived_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

#[derive(Debug, Clone)]
struct BaseRow {
    snapshot_json: String,
    rev: i64,
    origin_device: String,
}

enum Outcome {
    Applied,
    AutoMerged,
    Conflicted,
    ProjectMerged,
    KeptLocal,
    /// 父实体（项目 / 任务 / 会话）尚未到达：本轮延迟，不越过对应设备的拉取游标。
    MissingParent,
    Rejected,
}

/// 是否为规范的小写 UUID（设备 ID 会用作仓库目录名，必须严格校验）。
pub fn valid_id(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::try_parse(id).is_ok() && !id.bytes().any(|b| b.is_ascii_uppercase())
}

/// 归一化仓库地址（忽略协议、用户名、默认端口、`.git`、大小写与尾斜杠）后的单向标识；本机路径返回 `None`。
pub fn repo_key(raw: &str) -> Option<String> {
    let s = raw.trim().replace('\\', "/");
    let (scheme, rest) = match s.split_once("://") {
        Some((scheme, r)) if !scheme.eq_ignore_ascii_case("file") => (Some(scheme.to_ascii_lowercase()), r.to_string()),
        Some(_) => return None,
        // scp 形式 host:path；单字母冒号是 Windows 盘符
        None => {
            let (host, path) = s.split_once(':')?;
            if host.len() < 2 || host.contains('/') {
                return None;
            }
            (None, format!("{host}/{path}"))
        }
    };
    let (host, path) = rest.split_once('/')?;
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = match scheme.as_deref() {
        Some("ssh" | "git+ssh" | "ssh+git") => host.strip_suffix(":22").unwrap_or(host),
        Some("https") => host.strip_suffix(":443").unwrap_or(host),
        Some("http") => host.strip_suffix(":80").unwrap_or(host),
        _ => host,
    };
    let path = path.split(['?', '#']).next().unwrap_or_default().trim_matches('/');
    let lower_path = path.to_lowercase();
    let clean_path = lower_path.strip_suffix(".git").unwrap_or(&lower_path).trim_end_matches('/');
    if host.is_empty() || clean_path.is_empty() {
        return None;
    }
    let norm = format!("{}/{}", host.to_lowercase(), clean_path);
    Some(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, norm.as_bytes()).to_string())
}

/// 引擎写入的失败分类是固定标识符；其他形态一律不外发。
fn slug(s: String) -> Option<String> {
    (s.len() <= 40 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).then_some(s)
}

/// 清洗可共享的任务标题：去掉控制字符与首尾空白，限长 200 字符。
fn sanitize_shared_title(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(200)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn is_auto_placeholder_title(title: &str) -> bool {
    title == "新任务" || title == "临时会话" || title.contains(" 的任务 #")
}

/// 新建本地项目时写入初始同步基线，便于后续跨设备离线并发修改三方合并。
pub(crate) fn record_initial_project_base(
    tx: &Transaction,
    id: &str,
    name: &str,
    repo_key: Option<&str>,
    device: &str,
    now: i64,
) -> Result<()> {
    let snap = ProjectSnapshot { name: name.to_string(), repo_key: repo_key.map(str::to_string) };
    upsert_base(tx, "project", id, &serde_json::to_string(&snap)?, 1, device, now)
}

/// 新建本地非临时任务时写入初始同步基线。
pub(crate) fn record_initial_task_base(
    tx: &Transaction,
    id: &str,
    project_id: Option<&str>,
    title: &str,
    device: &str,
    now: i64,
) -> Result<()> {
    let snap = TaskSnapshot {
        project_id: project_id.map(str::to_string),
        status: TaskStatus::Active,
        pinned: false,
        archived_at: None,
        title: sanitize_shared_title(title),
    };
    upsert_base(tx, "task", id, &serde_json::to_string(&snap)?, 1, device, now)
}

fn upsert_base(
    tx: &Transaction,
    entity: &str,
    entity_id: &str,
    snapshot_json: &str,
    rev: i64,
    origin_device: &str,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO sync_bases(entity,entity_id,snapshot_json,rev,origin_device,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(entity,entity_id) DO UPDATE SET
           snapshot_json=excluded.snapshot_json,
           rev=excluded.rev,
           origin_device=excluded.origin_device,
           updated_at=excluded.updated_at",
        params![entity, entity_id, snapshot_json, rev, origin_device, now],
    )?;
    Ok(())
}

fn get_base(tx: &Transaction, entity: &str, entity_id: &str) -> Result<Option<BaseRow>> {
    Ok(tx
        .query_row(
            "SELECT snapshot_json,rev,origin_device FROM sync_bases WHERE entity=?1 AND entity_id=?2",
            params![entity, entity_id],
            |r| Ok(BaseRow { snapshot_json: r.get(0)?, rev: r.get(1)?, origin_device: r.get(2)? }),
        )
        .optional()?)
}

impl Store {
    /// 是否开启任务标题共享（默认关闭）。
    pub fn sync_share_task_titles(&self) -> Result<bool> {
        Ok(self.meta_get(META_SHARE_TASK_TITLES)?.as_deref() == Some("1"))
    }

    /// 设置是否共享任务标题。由关闭切到开启时，自动将本机可同步任务入队待推送，使已有标题同步到其他设备。
    pub fn set_sync_share_task_titles(&mut self, enabled: bool) -> Result<usize> {
        let was_enabled = self.sync_share_task_titles()?;
        self.meta_set(META_SHARE_TASK_TITLES, enabled.then_some("1"))?;
        if !enabled || was_enabled {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let now = now_ms();
        let me = self.device_id.clone();
        let space = self.local_space_id.clone();
        let rows: Vec<(String, i64)> = {
            let mut st = tx.prepare(
                "SELECT id, rev FROM tasks
                 WHERE space_id=?1 AND deleted_at IS NULL AND scratch=0
                   AND (origin_device=?2
                        OR NOT EXISTS (SELECT 1 FROM sessions s WHERE s.task_id=tasks.id AND s.exec_device<>?2))",
            )?;
            st.query_map(params![space, me], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let count = rows.len();
        for (id, rev) in rows {
            let next_rev = rev + 1;
            tx.execute(
                "UPDATE tasks SET rev=?1, updated_at=?2, origin_device=?3 WHERE id=?4",
                params![next_rev, now, me, id],
            )?;
            log_change(&tx, "task", &id, "upsert", next_rev, &me)?;
        }
        tx.commit()?;
        Ok(count)
    }

    /// 推送成功后更新对应实体的已同步基线，保证下一轮并发编辑基于最新共同基线做三方合并。
    pub fn mark_records_pushed(&mut self, records: &[SyncRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let now = now_ms();
        let me = self.device_id.clone();
        for rec in records {
            if rec.deleted_at.is_some() {
                continue;
            }
            match &rec.data {
                SyncData::Project { name, repo_key } => {
                    let snap = ProjectSnapshot { name: name.clone(), repo_key: repo_key.clone() };
                    upsert_base(&tx, "project", &rec.id, &serde_json::to_string(&snap)?, rec.rev, &me, now)?;
                }
                SyncData::Task { project_id, status, pinned, archived_at, title, .. } => {
                    let effective_title = match title {
                        Some(t) => Some(t.clone()),
                        None => tx
                            .query_row("SELECT title FROM tasks WHERE id=?1", [&rec.id], |r| r.get::<_, String>(0))
                            .optional()?
                            .and_then(|t| sanitize_shared_title(&t)),
                    };
                    let snap = TaskSnapshot {
                        project_id: project_id.clone(),
                        status: *status,
                        pinned: *pinned,
                        archived_at: *archived_at,
                        title: effective_title,
                    };
                    upsert_base(&tx, "task", &rec.id, &serde_json::to_string(&snap)?, rec.rev, &me, now)?;
                }
                SyncData::Session { .. } | SyncData::Turn { .. } => {}
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 导出本机在 `after` 之后写入、且当前仍以本机版本为准的实体快照。
    pub fn export_since(&self, after: i64) -> Result<Vec<SyncRecord>> {
        let share_titles = self.sync_share_task_titles()?;
        let rows: Vec<(String, String, i64)> = {
            let mut st = self.conn.prepare(
                "SELECT entity, entity_id, MAX(seq) AS s FROM change_log
                 WHERE seq>?1 AND entity IN ('project','task','session','turn')
                 GROUP BY entity, entity_id ORDER BY s",
            )?;
            st.query_map([after], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (entity, id, seq) in rows {
            if let Some(rec) = self.export_one(&entity, id, seq, share_titles)? {
                out.push(rec);
            }
        }
        Ok(out)
    }

    fn export_one(&self, entity: &str, id: String, seq: i64, share_titles: bool) -> Result<Option<SyncRecord>> {
        if self.bot_private(entity, &id)? { return Ok(None); }
        let (table, deleted) = match entity {
            "project" => ("projects", "deleted_at"),
            "task" => ("tasks", "deleted_at"),
            "session" => ("sessions", "deleted_at"),
            _ => ("turns", "NULL"),
        };
        let head: Option<(i64, i64, i64, Option<i64>, String)> = self
            .conn
            .query_row(
                &format!("SELECT rev,created_at,updated_at,{deleted},origin_device FROM {table} WHERE id=?1"),
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((rev, created_at, updated_at, deleted_at, origin)) = head else { return Ok(None) };
        // 已被其他设备的新版本覆盖：由对方负责发布
        if origin != self.device_id {
            return Ok(None);
        }
        let base_meta: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT rev, origin_device FROM sync_bases WHERE entity=?1 AND entity_id=?2",
                params![entity, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (base_rev, base_origin) = match base_meta {
            Some((br, bo)) if br < rev || bo != self.device_id => (Some(br), Some(bo)),
            _ => (None, None),
        };
        let data = match entity {
            "project" => {
                let (name, remote, key): (String, Option<String>, Option<String>) = self.conn.query_row(
                    "SELECT name,remote_url,repo_key FROM projects WHERE id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                SyncData::Project { name, repo_key: remote.as_deref().and_then(repo_key).or(key) }
            }
            "task" => {
                let Some(t) = self.shared_task(&id)? else { return Ok(None) };
                let title = if share_titles {
                    let is_foreign_auto =
                        t.title_source == TitleSource::Auto && self.foreign_exec_device(&id)?.is_some();
                    if is_foreign_auto { None } else { sanitize_shared_title(&t.title) }
                } else {
                    None
                };
                SyncData::Task {
                    project_id: t.project_id,
                    status: t.status,
                    pinned: t.pinned,
                    archived_at: t.archived_at,
                    last_activity_at: t.last_activity_at,
                    title,
                }
            }
            "session" => {
                let s = self.get_session(&id)?;
                if self.shared_task(&s.task_id)?.is_none() {
                    return Ok(None);
                }
                SyncData::Session {
                    task_id: s.task_id,
                    engine: s.engine,
                    exec_device: s.exec_device,
                    workspace_mode: s.workspace_mode,
                    branch: s.branch.filter(|b| b.starts_with("devpulse/")),
                    status: s.status,
                }
            }
            _ => {
                let t = self.get_turn(&id)?;
                if self.shared_task(&self.get_session(&t.session_id)?.task_id)?.is_none() {
                    return Ok(None);
                }
                SyncData::Turn {
                    session_id: t.session_id,
                    ordinal: t.ordinal,
                    intent: t.intent,
                    status: t.status,
                    failure_kind: t.failure_kind.and_then(slug),
                    started_at: t.started_at,
                    ended_at: t.ended_at,
                }
            }
        };
        Ok(Some(SyncRecord { seq, id, rev, created_at, updated_at, deleted_at, base_rev, base_origin, data }))
    }

    /// 可同步任务（含墓碑）；临时会话返回 `None`。
    fn shared_task(&self, id: &str) -> Result<Option<Task>> {
        Ok(self.task_any(id)?.filter(|t| !t.scratch))
    }

    /// `change_log` 中某个 seq 对应的实体 ID；用于核对远端日志确实由本数据库写出。
    pub fn change_entity_at(&self, seq: i64) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT entity_id FROM change_log WHERE seq=?1", [seq], |r| r.get(0)).optional()?)
    }

    /// 任务若在其他设备上执行，返回该设备 ID。
    pub fn foreign_exec_device(&self, task_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT exec_device FROM sessions WHERE task_id=?1 AND deleted_at IS NULL AND exec_device<>?2 LIMIT 1",
                params![task_id, self.device_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    // ---------------------------------------------------------------- 对端与游标

    pub fn sync_peer(&self, id: &str) -> Result<Option<SyncPeer>> {
        let row: Option<(String, i64, Option<String>)> = self
            .conn
            .query_row("SELECT target,push_cursor,pull_cursor FROM sync_peers WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((target, push_cursor, cursor)) = row else { return Ok(None) };
        let devices = cursor.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        Ok(Some(SyncPeer { target, push_cursor, devices }))
    }

    /// 设置 GitHub 同步目标；目标变化时游标清零，从头全量对齐。
    pub fn set_sync_target(&mut self, id: &str, target: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_peers(id,kind,target,updated_at) VALUES (?1,'github',?2,?3)
             ON CONFLICT(id) DO UPDATE SET
               push_cursor=CASE WHEN target=excluded.target THEN push_cursor ELSE 0 END,
               pull_cursor=CASE WHEN target=excluded.target THEN pull_cursor ELSE NULL END,
               target=excluded.target, updated_at=excluded.updated_at",
            params![id, target, now_ms()],
        )?;
        Ok(())
    }

    pub fn remove_sync_peer(&mut self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM sync_peers WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn set_push_cursor(&mut self, id: &str, seq: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE sync_peers SET push_cursor=?1, updated_at=?2 WHERE id=?3",
            params![seq, now_ms(), id],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------------- 待人工选择冲突

    pub fn list_sync_conflicts(&self) -> Result<Vec<SyncConflict>> {
        let mut st = self.conn.prepare(
            "SELECT id,entity,entity_id,entity_label,conflict_fields,base_json,local_json,remote_json,
                    remote_device,remote_name,remote_rev,remote_seq,created_at,updated_at
             FROM sync_conflicts ORDER BY updated_at DESC",
        )?;
        let rows = st.query_map([], |r| {
            let fields_raw: String = r.get(4)?;
            let base_raw: Option<String> = r.get(5)?;
            let local_raw: String = r.get(6)?;
            let remote_raw: String = r.get(7)?;
            Ok(SyncConflict {
                id: r.get(0)?,
                entity: r.get(1)?,
                entity_id: r.get(2)?,
                entity_label: r.get(3)?,
                conflict_fields: serde_json::from_str(&fields_raw).unwrap_or_default(),
                base: base_raw.and_then(|s| serde_json::from_str(&s).ok()),
                local: serde_json::from_str(&local_raw).unwrap_or(serde_json::Value::Null),
                remote: serde_json::from_str(&remote_raw).unwrap_or(serde_json::Value::Null),
                remote_device: r.get(8)?,
                remote_name: r.get(9)?,
                remote_rev: r.get(10)?,
                remote_seq: r.get(11)?,
                created_at: r.get(12)?,
                updated_at: r.get(13)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 人工裁决一条待选择同步冲突，写入新修订号与变更日志，使所有设备收敛到人工选择的结果。
    pub fn resolve_sync_conflict(&mut self, conflict_id: &str, resolution: ConflictResolution) -> Result<()> {
        let conflict = self
            .list_sync_conflicts()?
            .into_iter()
            .find(|c| c.id == conflict_id)
            .ok_or_else(|| StoreError::NotFound(format!("sync conflict {conflict_id}")))?;

        let pick = |field: &str| -> FieldSide {
            match &resolution {
                ConflictResolution::Local => FieldSide::Local,
                ConflictResolution::Remote => FieldSide::Remote,
                ConflictResolution::Fields(map) => map.get(field).copied().unwrap_or(FieldSide::Local),
            }
        };

        let tx = self.conn.transaction()?;
        let now = now_ms();
        let me = self.device_id.clone();

        match conflict.entity.as_str() {
            "task" => {
                let local_snap: TaskSnapshot = serde_json::from_value(conflict.local.clone())?;
                let remote_snap: TaskSnapshot = serde_json::from_value(conflict.remote.clone())?;
                let cur: Option<(Option<String>, String, String, bool, Option<i64>, i64)> = tx
                    .query_row(
                        "SELECT project_id,title,status,pinned,archived_at,rev FROM tasks WHERE id=?1 AND deleted_at IS NULL",
                        [&conflict.entity_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                    )
                    .optional()?;
                let Some((cur_pid, cur_title, cur_status_s, cur_pinned, cur_archived, cur_rev)) = cur else {
                    tx.execute("DELETE FROM sync_conflicts WHERE id=?1", [conflict_id])?;
                    tx.commit()?;
                    return Ok(());
                };
                let mut project_id = cur_pid;
                let mut status = TaskStatus::parse(&cur_status_s).unwrap_or(TaskStatus::Active);
                let mut pinned = cur_pinned;
                let mut archived_at = cur_archived;
                let mut title = cur_title;
                let mut title_picked = false;

                for f in &conflict.conflict_fields {
                    let side = pick(f);
                    match f.as_str() {
                        "project_id" => {
                            let raw = if side == FieldSide::Local { &local_snap.project_id } else { &remote_snap.project_id };
                            project_id = match raw {
                                Some(pid) => Some(resolve_project_alias(&tx, pid)?),
                                None => None,
                            };
                        }
                        "status" => {
                            status = if side == FieldSide::Local { local_snap.status } else { remote_snap.status };
                        }
                        "pinned" => {
                            pinned = if side == FieldSide::Local { local_snap.pinned } else { remote_snap.pinned };
                        }
                        "archived_at" => {
                            archived_at = if side == FieldSide::Local { local_snap.archived_at } else { remote_snap.archived_at };
                        }
                        "title" => {
                            let chosen = if side == FieldSide::Local { &local_snap.title } else { &remote_snap.title };
                            if let Some(t) = chosen.as_deref().and_then(sanitize_shared_title) {
                                title = t;
                                title_picked = true;
                            }
                        }
                        _ => {}
                    }
                }
                let next_rev = cur_rev.max(conflict.remote_rev) + 1;
                if title_picked {
                    tx.execute(
                        "UPDATE tasks SET project_id=?1,status=?2,pinned=?3,archived_at=?4,title=?5,title_source='user',
                           updated_at=?6,rev=?7,origin_device=?8 WHERE id=?9",
                        params![project_id, status.as_str(), pinned, archived_at, title, now, next_rev, me, conflict.entity_id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE tasks SET project_id=?1,status=?2,pinned=?3,archived_at=?4,
                           updated_at=?5,rev=?6,origin_device=?7 WHERE id=?8",
                        params![project_id, status.as_str(), pinned, archived_at, now, next_rev, me, conflict.entity_id],
                    )?;
                }
                log_change(&tx, "task", &conflict.entity_id, "upsert", next_rev, &me)?;
                let resolved_snap = TaskSnapshot {
                    project_id,
                    status,
                    pinned,
                    archived_at,
                    title: sanitize_shared_title(&title),
                };
                upsert_base(&tx, "task", &conflict.entity_id, &serde_json::to_string(&resolved_snap)?, next_rev, &me, now)?;
            }
            "project" => {
                let local_snap: ProjectSnapshot = serde_json::from_value(conflict.local.clone())?;
                let remote_snap: ProjectSnapshot = serde_json::from_value(conflict.remote.clone())?;
                let cur: Option<(String, Option<String>, i64)> = tx
                    .query_row(
                        "SELECT name,repo_key,rev FROM projects WHERE id=?1 AND deleted_at IS NULL",
                        [&conflict.entity_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((mut name, mut rk, cur_rev)) = cur else {
                    tx.execute("DELETE FROM sync_conflicts WHERE id=?1", [conflict_id])?;
                    tx.commit()?;
                    return Ok(());
                };
                for f in &conflict.conflict_fields {
                    let side = pick(f);
                    match f.as_str() {
                        "name" => {
                            name = if side == FieldSide::Local { local_snap.name.clone() } else { remote_snap.name.clone() };
                        }
                        "repo_key" => {
                            rk = if side == FieldSide::Local { local_snap.repo_key.clone() } else { remote_snap.repo_key.clone() };
                        }
                        _ => {}
                    }
                }
                let next_rev = cur_rev.max(conflict.remote_rev) + 1;
                tx.execute(
                    "UPDATE projects SET name=?1,repo_key=?2,updated_at=?3,rev=?4,origin_device=?5 WHERE id=?6",
                    params![name, rk, now, next_rev, me, conflict.entity_id],
                )?;
                log_change(&tx, "project", &conflict.entity_id, "upsert", next_rev, &me)?;
                let resolved_snap = ProjectSnapshot { name, repo_key: rk };
                upsert_base(&tx, "project", &conflict.entity_id, &serde_json::to_string(&resolved_snap)?, next_rev, &me, now)?;
            }
            _ => {}
        }

        tx.execute("DELETE FROM sync_conflicts WHERE id=?1", [conflict_id])?;
        tx.commit()?;
        Ok(())
    }

    // ---------------------------------------------------------------- 导入

    /// 合并对端记录，并在同一事务内推进各设备的拉取游标。
    /// - 跨设备同仓库项目（同 `repo_key`）自动识别并归并为单一规范项目；
    /// - 同实体不同字段并发改动自动合并；同字段并发冲突保留双版本写入 `sync_conflicts`；
    /// - 若某设备的记录因缺少跨设备父实体暂不能落地，该设备的拉取游标停留在首条缺父记录之前以便下次重放补齐。
    pub fn import_batches(&mut self, peer_id: &str, batches: &[DeviceBatch]) -> Result<ImportStats> {
        let mut peer =
            self.sync_peer(peer_id)?.ok_or_else(|| StoreError::NotFound(format!("sync peer {peer_id}")))?;
        let mut stats = ImportStats::default();
        let mut all: Vec<(&DeviceBatch, &SyncRecord)> = Vec::new();
        let mut max_seen: BTreeMap<String, i64> = BTreeMap::new();
        for b in batches.iter().filter(|b| b.device_id != self.device_id && valid_id(&b.device_id)) {
            let cur = peer.devices.entry(b.device_id.clone()).or_default();
            cur.name = b.name.clone();
            cur.last_push_at = b.last_push_at;
            let prev_seq = cur.seq;
            all.extend(b.records.iter().filter(|r| r.seq > prev_seq).map(|r| (b, r)));
            let hi = b.records.iter().map(|r| r.seq).fold(prev_seq, i64::max);
            max_seen
                .entry(b.device_id.clone())
                .and_modify(|m| *m = (*m).max(hi))
                .or_insert(hi);
        }
        // 父实体先行：一次拉取是仓库的一致快照，跨设备的父子依赖靠分层顺序满足
        all.sort_by_key(|(_, r)| {
            let layer = match r.data {
                SyncData::Project { .. } => 0,
                SyncData::Task { .. } => 1,
                SyncData::Session { .. } => 2,
                SyncData::Turn { .. } => 3,
            };
            (layer, r.seq)
        });
        let me = self.device_id.clone();
        let space = self.local_space_id.clone();
        let mut first_missing: BTreeMap<String, i64> = BTreeMap::new();
        let tx = self.conn.transaction()?;

        // 回填旧项目缺失的 repo_key，并先收敛历史上已并存的跨设备同仓重复项目
        backfill_local_repo_keys(&tx, &space)?;
        stats.projects_merged += dedup_existing_projects(&tx, &me, &space)?;

        // 记录批次开始前的基线快照，避免同一批次内两台不同设备的并发记录互相覆盖基线
        let mut batch_bases: HashMap<(String, String), Option<BaseRow>> = HashMap::new();
        for (batch, rec) in all {
            match import_one(&tx, &me, &space, batch, rec, &mut batch_bases)? {
                Outcome::Applied => stats.applied += 1,
                Outcome::AutoMerged => {
                    stats.applied += 1;
                    stats.auto_merged += 1;
                }
                Outcome::Conflicted => {
                    stats.conflicts += 1;
                }
                Outcome::ProjectMerged => {
                    stats.applied += 1;
                    stats.projects_merged += 1;
                }
                Outcome::KeptLocal => stats.kept_local += 1,
                Outcome::MissingParent => {
                    stats.rejected += 1;
                    first_missing
                        .entry(batch.device_id.clone())
                        .and_modify(|m| *m = (*m).min(rec.seq))
                        .or_insert(rec.seq);
                }
                Outcome::Rejected => stats.rejected += 1,
            }
        }
        for (dev_id, hi) in max_seen {
            if let Some(cur) = peer.devices.get_mut(&dev_id) {
                cur.seq = match first_missing.get(&dev_id) {
                    Some(&missing_seq) => cur.seq.max(missing_seq.saturating_sub(1)),
                    None => cur.seq.max(hi),
                };
            }
        }
        tx.execute(
            "UPDATE sync_peers SET pull_cursor=?1, updated_at=?2 WHERE id=?3",
            params![serde_json::to_string(&peer.devices)?, now_ms(), peer_id],
        )?;
        tx.commit()?;
        Ok(stats)
    }
}

/// 本机已有版本是否胜过（或等于）传入记录（单写者实体 session / turn 使用）。
fn local_wins(tx: &Transaction, table: &str, source: &str, rec: &SyncRecord) -> Result<bool> {
    let deleted = if table == "turns" { "NULL" } else { "deleted_at" };
    let local: Option<(bool, i64, String)> = tx
        .query_row(
            &format!("SELECT {deleted} IS NOT NULL, rev, origin_device FROM {table} WHERE id=?1"),
            [&rec.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(local.is_some_and(|(d, rev, origin)| (d, rev, origin.as_str()) >= (rec.deleted_at.is_some(), rec.rev, source)))
}

fn exists(tx: &Transaction, sql: &str, args: impl rusqlite::Params) -> Result<bool> {
    Ok(tx.query_row(&format!("SELECT EXISTS({sql})"), args, |r| r.get(0))?)
}

pub(crate) fn resolve_project_alias(tx: &rusqlite::Connection, project_id: &str) -> Result<String> {
    let mut cur = project_id.to_string();
    for _ in 0..16 {
        let next: Option<String> = tx
            .query_row("SELECT canonical_id FROM sync_project_aliases WHERE alias_id=?1", [&cur], |r| r.get(0))
            .optional()?;
        match next {
            Some(c) if c != cur => cur = c,
            _ => break,
        }
    }
    Ok(cur)
}

fn backfill_local_repo_keys(tx: &Transaction, space: &str) -> Result<()> {
    let rows: Vec<(String, String)> = {
        let mut st = tx.prepare(
            "SELECT id, remote_url FROM projects
             WHERE space_id=?1 AND deleted_at IS NULL AND repo_key IS NULL AND remote_url IS NOT NULL",
        )?;
        st.query_map([space], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    for (id, remote) in rows {
        if let Some(rk) = repo_key(&remote) {
            tx.execute("UPDATE projects SET repo_key=?1 WHERE id=?2", params![rk, id])?;
        }
    }
    Ok(())
}

/// 归并本地空间中历史上已并存的同 `repo_key` 跨设备重复项目（至少一方无本机检出，避免误伤同机双目录检出）。
fn dedup_existing_projects(tx: &Transaction, me: &str, space: &str) -> Result<usize> {
    let rows: Vec<(String, String, i64, bool)> = {
        let mut st = tx.prepare(
            "SELECT p.id, p.repo_key, p.created_at,
                    EXISTS(SELECT 1 FROM project_checkouts c WHERE c.project_id=p.id AND c.device_id=?2)
             FROM projects p
             WHERE p.space_id=?1 AND p.deleted_at IS NULL AND p.repo_key IS NOT NULL
             ORDER BY p.repo_key, p.created_at ASC, p.id ASC",
        )?;
        st.query_map(params![space, me], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut by_key: BTreeMap<String, Vec<(String, i64, bool)>> = BTreeMap::new();
    for (id, rk, created_at, has_checkout) in rows {
        by_key.entry(rk).or_default().push((id, created_at, has_checkout));
    }
    let mut merged = 0usize;
    for (rk, group) in by_key {
        if group.len() < 2 {
            continue;
        }
        // 同机两个都有本机目录检出时视为用户有意登记两份目录，不强行合并
        let local_checkouts = group.iter().filter(|(_, _, has)| *has).count();
        if local_checkouts > 1 {
            continue;
        }
        let canon_id = &group[0].0;
        for (dup_id, _, _) in &group[1..] {
            merge_project_into(tx, me, dup_id, canon_id, &rk)?;
            merged += 1;
        }
    }
    Ok(merged)
}

/// 将重复项目 `dup_id` 合并进规范项目 `canon_id`：迁移本机检出、任务、飞书绑定、PDS 启用项，并软删 `dup_id`。
pub(crate) fn merge_project_into(tx: &Transaction, me: &str, dup_id: &str, canon_id: &str, rk: &str) -> Result<()> {
    if dup_id == canon_id {
        return Ok(());
    }
    let now = now_ms();
    // 1. 保留远端地址与 repo_key 到规范项目
    let dup_remote: Option<String> = tx
        .query_row("SELECT remote_url FROM projects WHERE id=?1", [dup_id], |r| r.get(0))
        .optional()?
        .flatten();
    if let Some(ref rem) = dup_remote {
        tx.execute(
            "UPDATE projects SET remote_url=COALESCE(remote_url, ?1), repo_key=COALESCE(repo_key, NULLIF(?2,'')) WHERE id=?3",
            params![rem, rk, canon_id],
        )?;
    }
    // 2. 迁移本机检出路径
    let dup_checkout: Option<String> = tx
        .query_row(
            "SELECT path FROM project_checkouts WHERE project_id=?1 AND device_id=?2",
            params![dup_id, me],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(path) = dup_checkout {
        let canon_has = exists(
            tx,
            "SELECT 1 FROM project_checkouts WHERE project_id=?1 AND device_id=?2",
            params![canon_id, me],
        )?;
        if !canon_has {
            tx.execute(
                "INSERT INTO project_checkouts(project_id,device_id,path,updated_at) VALUES (?1,?2,?3,?4)",
                params![canon_id, me, path, now],
            )?;
        }
        tx.execute(
            "DELETE FROM project_checkouts WHERE project_id=?1 AND device_id=?2",
            params![dup_id, me],
        )?;
    }
    // 3. 迁移关联任务：本机拥有的任务递增 rev 并写入 change_log，让对端也收敛到 canon_id
    let task_rows: Vec<(String, i64, String, bool, bool)> = {
        let mut st = tx.prepare(
            "SELECT t.id, t.rev, t.origin_device, t.scratch,
                    NOT EXISTS(SELECT 1 FROM sessions s WHERE s.task_id=t.id AND s.exec_device<>?2)
             FROM tasks t WHERE t.project_id=?1",
        )?;
        st.query_map(params![dup_id, me], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    for (tid, rev, origin, scratch, local_exec) in task_rows {
        if !scratch && (origin == me || local_exec) {
            let next_rev = rev + 1;
            tx.execute(
                "UPDATE tasks SET project_id=?1, updated_at=?2, rev=?3, origin_device=?4 WHERE id=?5",
                params![canon_id, now, next_rev, me, tid],
            )?;
            log_change(tx, "task", &tid, "upsert", next_rev, me)?;
        } else {
            tx.execute("UPDATE tasks SET project_id=?1 WHERE id=?2", params![canon_id, tid])?;
        }
        // 同步刷新基线里的 project_id，防止后续误报 project_id 冲突
        if let Some(base) = get_base(tx, "task", &tid)?
            && let Ok(mut snap) = serde_json::from_str::<TaskSnapshot>(&base.snapshot_json)
            && snap.project_id.as_deref() == Some(dup_id)
        {
            snap.project_id = Some(canon_id.to_string());
            upsert_base(tx, "task", &tid, &serde_json::to_string(&snap)?, base.rev, &base.origin_device, now)?;
        }
    }
    // 4. 迁移本机飞书绑定与条目（避免 UNIQUE(project_id, doc_token, table_id) 冲突）
    let bindings: Vec<(String, String, String)> = {
        let mut st = tx.prepare("SELECT id, doc_token, table_id FROM feishu_bindings WHERE project_id=?1")?;
        st.query_map([dup_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    for (bid, doc_token, table_id) in bindings {
        if let Some(target) = tx.query_row(
            "SELECT id FROM feishu_bindings WHERE project_id=?1 AND doc_token=?2 AND table_id=?3",
            params![canon_id, doc_token, table_id], |r| r.get::<_, String>(0),
        ).optional()? {
            // 删除旧绑定会级联删除条目。先迁移独有条目，再将重复条目的引用指向保留项。
            tx.execute("UPDATE requirement_batches SET target_binding_id=?1 WHERE target_binding_id=?2", params![target, bid])?;
            tx.execute("UPDATE requirement_items SET bitable_binding_id=?1 WHERE bitable_binding_id=?2", params![target, bid])?;
            tx.execute("UPDATE OR IGNORE feishu_items SET binding_id=?1 WHERE binding_id=?2", params![target, bid])?;
            tx.execute(
                "UPDATE task_requirement_links SET feishu_item_id=dst.id
                 FROM feishu_items src JOIN feishu_items dst USING(source_kind,external_id)
                 WHERE src.binding_id=?2 AND dst.binding_id=?1 AND feishu_item_id=src.id",
                params![target, bid],
            )?;
            tx.execute(
                "UPDATE feishu_items AS dst SET linked_task_id=src.linked_task_id, status=src.status
                 FROM feishu_items src WHERE src.binding_id=?2 AND dst.binding_id=?1
                 AND dst.source_kind=src.source_kind AND dst.external_id=src.external_id
                 AND dst.linked_task_id IS NULL AND src.linked_task_id IS NOT NULL",
                params![target, bid],
            )?;
            tx.execute("DELETE FROM feishu_bindings WHERE id=?1", [&bid])?;
        } else {
            tx.execute("UPDATE feishu_bindings SET project_id=?1 WHERE id=?2", params![canon_id, bid])?;
        }
    }
    tx.execute("UPDATE feishu_items SET project_id=?1 WHERE project_id=?2", params![canon_id, dup_id])?;
    // 5. 本机需求、审计与用量记录不参与同步，但必须跟随项目归并。
    for table in ["requirement_batches", "requirement_items", "task_drift_reports", "usage_runs"] {
        tx.execute(&format!("UPDATE {table} SET project_id=?1 WHERE project_id=?2"), params![canon_id, dup_id])?;
    }
    for key in ["pds_mcp_config", "grafana_loki_config"] {
        if let Some(raw) = tx
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get::<_, String>(0))
            .optional()?
            && let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(arr) = v.get_mut("enabled_project_ids").and_then(|x| x.as_array_mut())
        {
            let mut changed = false;
            let mut has_canon = arr.iter().any(|x| x.as_str() == Some(canon_id));
            arr.retain_mut(|x| {
                if x.as_str() == Some(dup_id) {
                    changed = true;
                    if has_canon {
                        return false;
                    }
                    *x = serde_json::Value::String(canon_id.to_string());
                    has_canon = true;
                }
                true
            });
            if changed {
                tx.execute("UPDATE meta SET value=?1 WHERE key=?2", params![v.to_string(), key])?;
            }
        }
    }
    if let Some(raw) = tx
        .query_row(
            "SELECT value FROM meta WHERE key='custom_connectors_v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        && let Ok(mut list) = serde_json::from_str::<Vec<serde_json::Value>>(&raw)
    {
        let mut changed = false;
        for item in &mut list {
            if let Some(arr) = item.get_mut("enabled_project_ids").and_then(|x| x.as_array_mut()) {
                let mut has_canon = arr.iter().any(|x| x.as_str() == Some(canon_id));
                arr.retain_mut(|x| {
                    if x.as_str() == Some(dup_id) {
                        changed = true;
                        if has_canon {
                            return false;
                        }
                        *x = serde_json::Value::String(canon_id.to_string());
                        has_canon = true;
                    }
                    true
                });
            }
        }
        if changed
            && let Ok(next) = serde_json::to_string(&list)
        {
            tx.execute(
                "UPDATE meta SET value=?1 WHERE key='custom_connectors_v1'",
                [next],
            )?;
        }
    }
    // 按项目 ID 存放的本机偏好：规范项目已有设置时以其为准
    let ends = |id: &str| format!("project_history_ends:{id}");
    tx.execute("UPDATE OR IGNORE meta SET key=?1 WHERE key=?2", params![ends(canon_id), ends(dup_id)])?;
    tx.execute(
        "UPDATE meta SET value=?1 WHERE key='feishu_bot_default_project_id' AND value=?2",
        params![canon_id, dup_id],
    )?;
    // 6. 写入项目别名映射并压缩传递链
    tx.execute(
        "INSERT INTO sync_project_aliases(alias_id,canonical_id,repo_key,merged_at) VALUES (?1,?2,?3,?4)
         ON CONFLICT(alias_id) DO UPDATE SET canonical_id=excluded.canonical_id, repo_key=excluded.repo_key, merged_at=excluded.merged_at",
        params![dup_id, canon_id, rk, now],
    )?;
    tx.execute(
        "UPDATE sync_project_aliases SET canonical_id=?1 WHERE canonical_id=?2",
        params![canon_id, dup_id],
    )?;
    // 7. 清理重复项目的冲突项并软删重复项目（若原项目由本机创建或持有，同步墓碑以便远端收敛）
    tx.execute("DELETE FROM sync_conflicts WHERE entity='project' AND entity_id=?1", [dup_id])?;
    let dup_meta: Option<(i64, String, Option<i64>)> = tx
        .query_row("SELECT rev, origin_device, deleted_at FROM projects WHERE id=?1", [dup_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    if let Some((rev, origin, None)) = dup_meta {
        let next_rev = rev + 1;
        tx.execute(
            "UPDATE projects SET deleted_at=?1, updated_at=?1, rev=?2, origin_device=?3 WHERE id=?4",
            params![now, next_rev, me, dup_id],
        )?;
        // 团队空间项目不参与个人多设备同步，不外发墓碑
        let personal = exists(
            tx,
            "SELECT 1 FROM projects p JOIN spaces s ON s.id=p.space_id WHERE p.id=?1 AND s.kind='local'",
            [dup_id],
        )?;
        if origin == me && personal {
            log_change(tx, "project", dup_id, "delete", next_rev, me)?;
        }
    }
    Ok(())
}

fn upsert_conflict(
    tx: &Transaction,
    entity: &str,
    entity_id: &str,
    entity_label: &str,
    conflict_fields: &[String],
    base: Option<&str>,
    local_json: &str,
    remote_json: &str,
    batch: &DeviceBatch,
    rec: &SyncRecord,
) -> Result<()> {
    let now = now_ms();
    let fields_json = serde_json::to_string(conflict_fields)?;
    let remote_name = if batch.name.is_empty() { "其他设备" } else { batch.name.as_str() };
    tx.execute(
        "INSERT INTO sync_conflicts(id,entity,entity_id,entity_label,conflict_fields,base_json,local_json,remote_json,
           remote_device,remote_name,remote_rev,remote_seq,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13)
         ON CONFLICT(entity,entity_id) DO UPDATE SET
           entity_label=excluded.entity_label,
           conflict_fields=excluded.conflict_fields,
           base_json=COALESCE(excluded.base_json, sync_conflicts.base_json),
           local_json=excluded.local_json,
           remote_json=excluded.remote_json,
           remote_device=excluded.remote_device,
           remote_name=excluded.remote_name,
           remote_rev=excluded.remote_rev,
           remote_seq=excluded.remote_seq,
           updated_at=excluded.updated_at",
        params![
            new_id(),
            entity,
            entity_id,
            entity_label,
            fields_json,
            base,
            local_json,
            remote_json,
            batch.device_id,
            remote_name,
            rec.rev,
            rec.seq,
            now,
        ],
    )?;
    Ok(())
}

fn clear_conflict(tx: &Transaction, entity: &str, entity_id: &str) -> Result<()> {
    tx.execute("DELETE FROM sync_conflicts WHERE entity=?1 AND entity_id=?2", params![entity, entity_id])?;
    Ok(())
}

fn get_batch_base<'a>(
    tx: &Transaction,
    cache: &'a mut HashMap<(String, String), Option<BaseRow>>,
    entity: &str,
    entity_id: &str,
) -> Result<&'a Option<BaseRow>> {
    let key = (entity.to_string(), entity_id.to_string());
    if !cache.contains_key(&key) {
        let base = get_base(tx, entity, entity_id)?;
        cache.insert(key.clone(), base);
    }
    Ok(&cache[&key])
}

fn import_one(
    tx: &Transaction,
    me: &str,
    space: &str,
    batch: &DeviceBatch,
    rec: &SyncRecord,
    batch_bases: &mut HashMap<(String, String), Option<BaseRow>>,
) -> Result<Outcome> {
    let source = batch.device_id.as_str();
    if !valid_id(&rec.id) || !(1..MAX_REV).contains(&rec.rev) {
        return Ok(Outcome::Rejected);
    }
    match &rec.data {
        SyncData::Project { name, repo_key: rk } => {
            import_project(tx, me, space, batch, rec, name, rk.as_deref(), batch_bases)
        }
        SyncData::Task { project_id, status, pinned, archived_at, last_activity_at, title } => import_task(
            tx,
            me,
            space,
            batch,
            rec,
            project_id.as_deref(),
            *status,
            *pinned,
            *archived_at,
            *last_activity_at,
            title.as_deref(),
            batch_bases,
        ),
        SyncData::Session { task_id, engine, exec_device, workspace_mode, branch, status } => {
            if local_wins(tx, "sessions", source, rec)? {
                return Ok(Outcome::KeptLocal);
            }
            if !valid_engine_id(engine) {
                return Ok(Outcome::Rejected);
            }
            let owner_changed = exists(
                tx,
                "SELECT 1 FROM sessions WHERE id=?1 AND (exec_device<>?2 OR task_id<>?3)",
                params![rec.id, source, task_id],
            )?;
            if exec_device != source || owner_changed {
                return Ok(Outcome::Rejected);
            }
            if !exists(tx, "SELECT 1 FROM tasks WHERE id=?1", [task_id])? {
                return Ok(Outcome::MissingParent);
            }
            tx.execute(
                "INSERT INTO sessions(id,task_id,engine,exec_device,workspace_mode,branch,status,created_at,updated_at,
                   rev,origin_device,deleted_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?4,?11)
                 ON CONFLICT(id) DO UPDATE SET workspace_mode=excluded.workspace_mode, branch=excluded.branch,
                   status=excluded.status, updated_at=excluded.updated_at, rev=excluded.rev,
                   deleted_at=excluded.deleted_at",
                params![
                    rec.id, task_id, engine.as_str(), exec_device, workspace_mode.as_str(), branch, status.as_str(),
                    rec.created_at, rec.updated_at, rec.rev, rec.deleted_at
                ],
            )?;
            Ok(Outcome::Applied)
        }
        SyncData::Turn { session_id, ordinal, intent, status, failure_kind, started_at, ended_at } => {
            if local_wins(tx, "turns", source, rec)? {
                return Ok(Outcome::KeptLocal);
            }
            if !exists(tx, "SELECT 1 FROM sessions WHERE id=?1", [session_id])? {
                return Ok(Outcome::MissingParent);
            }
            let owned = exists(
                tx,
                "SELECT 1 FROM sessions WHERE id=?1 AND exec_device=?2",
                params![session_id, source],
            )?;
            let clash = exists(
                tx,
                "SELECT 1 FROM turns WHERE (id=?1 AND session_id<>?2) OR (id<>?1 AND session_id=?2 AND ordinal=?3)",
                params![rec.id, session_id, ordinal],
            )?;
            if !owned || clash {
                return Ok(Outcome::Rejected);
            }
            tx.execute(
                "INSERT INTO turns(id,session_id,ordinal,intent,status,prompt,failure_kind,started_at,ended_at,
                   created_at,updated_at,rev,origin_device)
                 VALUES (?1,?2,?3,?4,?5,'',?6,?7,?8,?9,?10,?11,?12)
                 ON CONFLICT(id) DO UPDATE SET status=excluded.status, failure_kind=excluded.failure_kind,
                   started_at=excluded.started_at, ended_at=excluded.ended_at, updated_at=excluded.updated_at,
                   rev=excluded.rev",
                params![
                    rec.id, session_id, ordinal, intent.as_str(), status.as_str(), failure_kind, started_at, ended_at,
                    rec.created_at, rec.updated_at, rec.rev, source
                ],
            )?;
            Ok(Outcome::Applied)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn import_project(
    tx: &Transaction,
    me: &str,
    space: &str,
    batch: &DeviceBatch,
    rec: &SyncRecord,
    name: &str,
    rk: Option<&str>,
    batch_bases: &mut HashMap<(String, String), Option<BaseRow>>,
) -> Result<Outcome> {
    let source = batch.device_id.as_str();
    let now = now_ms();

    // 若该项目已被归并到其他规范项目，忽略其重复建项（仅回填缺失 repo_key）
    let canonical = resolve_project_alias(tx, &rec.id)?;
    if canonical != rec.id {
        if rec.deleted_at.is_none()
            && let Some(rk) = rk
        {
            tx.execute(
                "UPDATE projects SET repo_key=COALESCE(repo_key, ?1) WHERE id=?2",
                params![rk, canonical],
            )?;
        }
        return Ok(Outcome::KeptLocal);
    }

    let existing: Option<(String, Option<String>, i64, String, Option<i64>)> = tx
        .query_row(
            "SELECT name,repo_key,rev,origin_device,deleted_at FROM projects WHERE id=?1",
            [&rec.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    let remote_snap = ProjectSnapshot { name: name.to_string(), repo_key: rk.map(str::to_string) };
    let remote_json = serde_json::to_string(&remote_snap)?;

    let Some((local_name, local_rk, local_rev, local_origin, local_deleted)) = existing else {
        // 首次见到的项目 ID：先按 repo_key 检查本机是否已有同一仓库的项目
        if rec.deleted_at.is_none()
            && let Some(rk) = rk
        {
            let same_repo: Option<(String, i64)> = tx
                .query_row(
                    "SELECT id, created_at FROM projects
                     WHERE space_id=?1 AND repo_key=?2 AND deleted_at IS NULL AND id<>?3
                     ORDER BY created_at ASC, id ASC LIMIT 1",
                    params![space, rk, rec.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((exist_id, exist_created)) = same_repo {
                if (exist_created, exist_id.as_str()) < (rec.created_at, rec.id.as_str()) {
                    // 本地既有项目更早：保留本地为规范项目，登记别名映射（远端归属该项目的任务将自动改挂到 exist_id）
                    tx.execute(
                        "INSERT INTO sync_project_aliases(alias_id,canonical_id,repo_key,merged_at) VALUES (?1,?2,?3,?4)
                         ON CONFLICT(alias_id) DO UPDATE SET canonical_id=excluded.canonical_id, repo_key=excluded.repo_key, merged_at=excluded.merged_at",
                        params![rec.id, exist_id, rk, now],
                    )?;
                    return Ok(Outcome::ProjectMerged);
                } else {
                    // 远端项目更早：以远端项目为规范项目，把本地重复项目合并进来
                    tx.execute(
                        "INSERT INTO projects(id,space_id,name,repo_key,created_at,updated_at,rev,origin_device,deleted_at)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                        params![rec.id, space, name, rk, rec.created_at, rec.updated_at, rec.rev, source, rec.deleted_at],
                    )?;
                    upsert_base(tx, "project", &rec.id, &remote_json, rec.rev, source, now)?;
                    merge_project_into(tx, me, &exist_id, &rec.id, rk)?;
                    return Ok(Outcome::ProjectMerged);
                }
            }
        }
        // 常规新项目插入
        let checked_out = "SELECT 1 FROM project_checkouts WHERE project_id=?1 AND device_id=?2";
        if rec.deleted_at.is_some() && exists(tx, checked_out, params![rec.id, me])? {
            return Ok(Outcome::KeptLocal);
        }
        tx.execute(
            "INSERT INTO projects(id,space_id,name,repo_key,created_at,updated_at,rev,origin_device,deleted_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![rec.id, space, name, rk, rec.created_at, rec.updated_at, rec.rev, source, rec.deleted_at],
        )?;
        upsert_base(tx, "project", &rec.id, &remote_json, rec.rev, source, now)?;
        return Ok(Outcome::Applied);
    };

    // 已存在该项目行：先处理删除语义
    if local_deleted.is_some() {
        return Ok(Outcome::KeptLocal);
    }
    if rec.deleted_at.is_some() {
        // “移除项目”只是取消登记：本机仍有检出时不跟随其他设备移除
        let checked_out = "SELECT 1 FROM project_checkouts WHERE project_id=?1 AND device_id=?2";
        if exists(tx, checked_out, params![rec.id, me])? {
            return Ok(Outcome::KeptLocal);
        }
        tx.execute(
            "UPDATE projects SET name=?1, repo_key=COALESCE(?2, repo_key), updated_at=?3, rev=?4, origin_device=?5, deleted_at=?6 WHERE id=?7",
            params![name, rk, rec.updated_at, rec.rev, source, rec.deleted_at, rec.id],
        )?;
        clear_conflict(tx, "project", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    let local_snap = ProjectSnapshot { name: local_name, repo_key: local_rk };
    let local_json = serde_json::to_string(&local_snap)?;
    let base_row = get_batch_base(tx, batch_bases, "project", &rec.id)?.clone();

    // 1. 同源设备顺延更新或旧记录
    if local_origin == source {
        if rec.rev <= local_rev {
            return Ok(Outcome::KeptLocal);
        }
        tx.execute(
            "UPDATE projects SET name=?1, repo_key=COALESCE(?2, repo_key), updated_at=?3, rev=?4, origin_device=?5 WHERE id=?6",
            params![name, rk, rec.updated_at, rec.rev, source, rec.id],
        )?;
        upsert_base(tx, "project", &rec.id, &remote_json, rec.rev, source, now)?;
        clear_conflict(tx, "project", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    // 2. 远端明确基于本机当前版本演化（纯快进）
    let remote_built_on_local =
        rec.base_rev == Some(local_rev) && rec.base_origin.as_deref() == Some(local_origin.as_str());
    let local_unchanged_since_base = base_row.as_ref().is_some_and(|b| {
        b.rev == local_rev
            && b.origin_device == local_origin
            && serde_json::from_str::<ProjectSnapshot>(&b.snapshot_json).ok().as_ref() == Some(&local_snap)
    });
    if remote_built_on_local || (local_unchanged_since_base && (rec.rev, source) > (local_rev, local_origin.as_str())) {
        tx.execute(
            "UPDATE projects SET name=?1, repo_key=COALESCE(?2, repo_key), updated_at=?3, rev=?4, origin_device=?5 WHERE id=?6",
            params![name, rk, rec.updated_at, rec.rev, source, rec.id],
        )?;
        upsert_base(tx, "project", &rec.id, &remote_json, rec.rev, source, now)?;
        clear_conflict(tx, "project", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    // 3. 三方字段合并
    let base_snap = base_row
        .as_ref()
        .and_then(|b| serde_json::from_str::<ProjectSnapshot>(&b.snapshot_json).ok());
    let remote_wins_tie = (rec.rev, source) > (local_rev, local_origin.as_str());
    let mut conflict_fields = Vec::new();

    let merged_name = merge_field(
        "name",
        base_snap.as_ref().map(|b| &b.name),
        &local_snap.name,
        &remote_snap.name,
        remote_wins_tie,
        &mut conflict_fields,
    );
    let merged_rk = match (&local_snap.repo_key, &remote_snap.repo_key) {
        (Some(a), Some(b)) if a == b => Some(a.clone()),
        (Some(a), None) => Some(a.clone()),
        (None, Some(b)) => Some(b.clone()),
        (None, None) => None,
        (Some(_), Some(_)) => merge_field(
            "repo_key",
            base_snap.as_ref().map(|b| &b.repo_key),
            &local_snap.repo_key,
            &remote_snap.repo_key,
            remote_wins_tie,
            &mut conflict_fields,
        ),
    };
    let merged_snap = ProjectSnapshot { name: merged_name, repo_key: merged_rk };

    if !conflict_fields.is_empty() {
        let win_rev = local_rev.max(rec.rev);
        let win_origin = if remote_wins_tie { source } else { local_origin.as_str() };
        tx.execute(
            "UPDATE projects SET name=?1, repo_key=?2, updated_at=?3, rev=?4, origin_device=?5 WHERE id=?6",
            params![merged_snap.name, merged_snap.repo_key, rec.updated_at.max(now), win_rev, win_origin, rec.id],
        )?;
        upsert_conflict(
            tx,
            "project",
            &rec.id,
            &local_snap.name,
            &conflict_fields,
            base_row.as_ref().map(|b| b.snapshot_json.as_str()),
            &local_json,
            &remote_json,
            batch,
            rec,
        )?;
        return Ok(Outcome::Conflicted);
    }

    if merged_snap == remote_snap && remote_wins_tie {
        tx.execute(
            "UPDATE projects SET name=?1, repo_key=?2, updated_at=?3, rev=?4, origin_device=?5 WHERE id=?6",
            params![merged_snap.name, merged_snap.repo_key, rec.updated_at, rec.rev, source, rec.id],
        )?;
        upsert_base(tx, "project", &rec.id, &remote_json, rec.rev, source, now)?;
        clear_conflict(tx, "project", &rec.id)?;
        return Ok(Outcome::Applied);
    }
    if merged_snap == local_snap {
        if remote_wins_tie && local_origin != me {
            tx.execute(
                "UPDATE projects SET updated_at=?1, rev=?2, origin_device=?3 WHERE id=?4",
                params![rec.updated_at, rec.rev, source, rec.id],
            )?;
            upsert_base(tx, "project", &rec.id, &remote_json, rec.rev, source, now)?;
        }
        return Ok(Outcome::KeptLocal);
    }

    // 不同字段自动合并产生组合新态：递增 rev 并写入 change_log 传播给对端
    let next_rev = local_rev.max(rec.rev) + 1;
    tx.execute(
        "UPDATE projects SET name=?1, repo_key=?2, updated_at=?3, rev=?4, origin_device=?5 WHERE id=?6",
        params![merged_snap.name, merged_snap.repo_key, now, next_rev, me, rec.id],
    )?;
    log_change(tx, "project", &rec.id, "upsert", next_rev, me)?;
    clear_conflict(tx, "project", &rec.id)?;
    Ok(Outcome::AutoMerged)
}

#[allow(clippy::too_many_arguments)]
fn import_task(
    tx: &Transaction,
    me: &str,
    space: &str,
    batch: &DeviceBatch,
    rec: &SyncRecord,
    raw_project_id: Option<&str>,
    status: TaskStatus,
    pinned: bool,
    archived_at: Option<i64>,
    last_activity_at: i64,
    remote_title: Option<&str>,
    batch_bases: &mut HashMap<(String, String), Option<BaseRow>>,
) -> Result<Outcome> {
    let source = batch.device_id.as_str();
    let now = now_ms();

    // 跨设备同仓项目已合并时，自动将任务改挂到规范项目 ID
    let project_id = match raw_project_id {
        Some(pid) => Some(resolve_project_alias(tx, pid)?),
        None => None,
    };
    if let Some(ref pid) = project_id
        && !exists(tx, "SELECT 1 FROM projects WHERE id=?1", [pid])?
    {
        return Ok(Outcome::MissingParent);
    }
    // 删除只能由执行设备发起，避免他机删掉本机正在运行的任务与工作区登记
    let runs_here = "SELECT 1 FROM sessions WHERE task_id=?1 AND exec_device=?2";
    if rec.deleted_at.is_some() && exists(tx, runs_here, params![rec.id, me])? {
        return Ok(Outcome::Rejected);
    }

    let clean_remote_title = remote_title.and_then(sanitize_shared_title);
    let remote_snap = TaskSnapshot {
        project_id: project_id.clone(),
        status,
        pinned,
        archived_at,
        title: clean_remote_title.clone(),
    };
    let remote_json = serde_json::to_string(&remote_snap)?;

    let existing: Option<(Option<String>, String, String, String, bool, Option<i64>, i64, i64, String, Option<i64>)> = tx
        .query_row(
            "SELECT project_id,title,title_source,status,pinned,archived_at,last_activity_at,rev,origin_device,deleted_at
             FROM tasks WHERE id=?1",
            [&rec.id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()?;

    let Some((
        local_pid,
        local_title,
        local_title_source_s,
        local_status_s,
        local_pinned,
        local_archived,
        local_last_activity,
        local_rev,
        local_origin,
        local_deleted,
    )) = existing
    else {
        // 首次导入任务：若对端共享了标题则直接使用，否则生成本机占位标题
        let device = if batch.name.is_empty() { "其他设备" } else { &batch.name };
        let initial_title = clean_remote_title
            .clone()
            .unwrap_or_else(|| format!("{device} 的任务 #{}", &rec.id[rec.id.len() - 6..]));
        tx.execute(
            "INSERT INTO tasks(id,space_id,project_id,title,title_source,status,scratch,pinned,archived_at,
               last_activity_at,created_at,updated_at,rev,origin_device,deleted_at)
             VALUES (?1,?2,?3,?4,'auto',?5,0,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                rec.id,
                space,
                project_id,
                initial_title,
                status.as_str(),
                pinned,
                archived_at,
                last_activity_at,
                rec.created_at,
                rec.updated_at,
                rec.rev,
                source,
                rec.deleted_at
            ],
        )?;
        upsert_base(tx, "task", &rec.id, &remote_json, rec.rev, source, now)?;
        return Ok(Outcome::Applied);
    };

    // 删除语义优先
    if local_deleted.is_some() {
        return Ok(Outcome::KeptLocal);
    }
    if rec.deleted_at.is_some() {
        tx.execute(
            "UPDATE tasks SET project_id=?1, status=?2, pinned=?3, archived_at=?4,
               last_activity_at=MAX(last_activity_at, ?5), updated_at=?6, rev=?7, origin_device=?8, deleted_at=?9
             WHERE id=?10",
            params![
                project_id,
                status.as_str(),
                pinned,
                archived_at,
                last_activity_at,
                rec.updated_at,
                rec.rev,
                source,
                rec.deleted_at,
                rec.id
            ],
        )?;
        clear_conflict(tx, "task", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    let local_status = TaskStatus::parse(&local_status_s).unwrap_or(TaskStatus::Active);
    let local_title_source = TitleSource::parse(&local_title_source_s).unwrap_or(TitleSource::Auto);
    let local_snap = TaskSnapshot {
        project_id: local_pid.clone(),
        status: local_status,
        pinned: local_pinned,
        archived_at: local_archived,
        title: sanitize_shared_title(&local_title),
    };
    let local_json = serde_json::to_string(&local_snap)?;
    let base_row = get_batch_base(tx, batch_bases, "task", &rec.id)?.clone();
    let merged_activity = local_last_activity.max(last_activity_at);

    // 1. 同源设备顺延更新或旧记录
    if local_origin == source {
        if rec.rev <= local_rev {
            return Ok(Outcome::KeptLocal);
        }
        let next_title = apply_fast_forward_title(&local_title, local_title_source, clean_remote_title.as_deref());
        tx.execute(
            "UPDATE tasks SET project_id=?1, status=?2, pinned=?3, archived_at=?4, title=?5,
               last_activity_at=?6, updated_at=?7, rev=?8, origin_device=?9 WHERE id=?10",
            params![
                project_id,
                status.as_str(),
                pinned,
                archived_at,
                next_title,
                merged_activity,
                rec.updated_at,
                rec.rev,
                source,
                rec.id
            ],
        )?;
        let saved_snap = TaskSnapshot {
            project_id,
            status,
            pinned,
            archived_at,
            title: clean_remote_title.or_else(|| sanitize_shared_title(&next_title)),
        };
        upsert_base(tx, "task", &rec.id, &serde_json::to_string(&saved_snap)?, rec.rev, source, now)?;
        clear_conflict(tx, "task", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    // 2. 纯快进检查：远端基于本机当前版本，或本机自上次同步基线以来未做任何修改
    let remote_built_on_local =
        rec.base_rev == Some(local_rev) && rec.base_origin.as_deref() == Some(local_origin.as_str());
    let base_snap = base_row
        .as_ref()
        .and_then(|b| serde_json::from_str::<TaskSnapshot>(&b.snapshot_json).ok());
    let local_unchanged_since_base = base_row.as_ref().is_some_and(|b| {
        b.rev == local_rev
            && b.origin_device == local_origin
            && base_snap.as_ref().is_some_and(|bs| task_core_eq(bs, &local_snap))
    });
    let remote_wins_tie = (rec.rev, source) > (local_rev, local_origin.as_str());

    if remote_built_on_local || (local_unchanged_since_base && remote_wins_tie) {
        let next_title = apply_fast_forward_title(&local_title, local_title_source, clean_remote_title.as_deref());
        tx.execute(
            "UPDATE tasks SET project_id=?1, status=?2, pinned=?3, archived_at=?4, title=?5,
               last_activity_at=?6, updated_at=?7, rev=?8, origin_device=?9 WHERE id=?10",
            params![
                project_id,
                status.as_str(),
                pinned,
                archived_at,
                next_title,
                merged_activity,
                rec.updated_at,
                rec.rev,
                source,
                rec.id
            ],
        )?;
        let saved_snap = TaskSnapshot {
            project_id,
            status,
            pinned,
            archived_at,
            title: clean_remote_title.or_else(|| sanitize_shared_title(&next_title)),
        };
        upsert_base(tx, "task", &rec.id, &serde_json::to_string(&saved_snap)?, rec.rev, source, now)?;
        clear_conflict(tx, "task", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    // 3. 逐字段三方冲突合并
    let mut conflict_fields = Vec::new();
    let merged_pid = merge_field(
        "project_id",
        base_snap.as_ref().map(|b| &b.project_id),
        &local_snap.project_id,
        &remote_snap.project_id,
        remote_wins_tie,
        &mut conflict_fields,
    );
    let merged_status = merge_field(
        "status",
        base_snap.as_ref().map(|b| &b.status),
        &local_snap.status,
        &remote_snap.status,
        remote_wins_tie,
        &mut conflict_fields,
    );
    let merged_pinned = merge_field(
        "pinned",
        base_snap.as_ref().map(|b| &b.pinned),
        &local_snap.pinned,
        &remote_snap.pinned,
        remote_wins_tie,
        &mut conflict_fields,
    );
    let merged_archived = merge_field(
        "archived_at",
        base_snap.as_ref().map(|b| &b.archived_at),
        &local_snap.archived_at,
        &remote_snap.archived_at,
        remote_wins_tie,
        &mut conflict_fields,
    );

    // 标题仅在对端显式共享（Some）时参与合并；对端未共享（None）时绝不覆写本机标题
    let merged_title: String = match clean_remote_title.as_deref() {
        None => local_title.clone(),
        Some(rt) => {
            if local_title == rt {
                local_title.clone()
            } else if local_title_source == TitleSource::Auto && is_auto_placeholder_title(&local_title) {
                rt.to_string()
            } else {
                let b_title = base_snap.as_ref().and_then(|b| b.title.as_deref());
                if b_title == Some(local_title.as_str()) {
                    rt.to_string()
                } else if b_title == Some(rt) {
                    local_title.clone()
                } else {
                    conflict_fields.push("title".to_string());
                    if remote_wins_tie { rt.to_string() } else { local_title.clone() }
                }
            }
        }
    };

    let merged_snap = TaskSnapshot {
        project_id: merged_pid,
        status: merged_status,
        pinned: merged_pinned,
        archived_at: merged_archived,
        title: sanitize_shared_title(&merged_title),
    };

    if !conflict_fields.is_empty() {
        // 冲突字段暂态按全序键收敛（保持多端一致），同时把本机与远端完整双版本持久化到 sync_conflicts 提示人工选择
        let win_rev = local_rev.max(rec.rev);
        let win_origin = if remote_wins_tie { source } else { local_origin.as_str() };
        tx.execute(
            "UPDATE tasks SET project_id=?1, status=?2, pinned=?3, archived_at=?4, title=?5,
               last_activity_at=?6, updated_at=?7, rev=?8, origin_device=?9 WHERE id=?10",
            params![
                merged_snap.project_id,
                merged_snap.status.as_str(),
                merged_snap.pinned,
                merged_snap.archived_at,
                merged_title,
                merged_activity,
                rec.updated_at.max(now),
                win_rev,
                win_origin,
                rec.id
            ],
        )?;
        upsert_conflict(
            tx,
            "task",
            &rec.id,
            &local_title,
            &conflict_fields,
            base_row.as_ref().map(|b| b.snapshot_json.as_str()),
            &local_json,
            &remote_json,
            batch,
            rec,
        )?;
        return Ok(Outcome::Conflicted);
    }

    let title_changed_from_local = merged_title != local_title;
    let same_as_remote = task_core_eq(&merged_snap, &remote_snap)
        && (clean_remote_title.is_none() || clean_remote_title.as_deref() == Some(merged_title.as_str()));
    let same_as_local = task_core_eq(&merged_snap, &local_snap) && !title_changed_from_local;

    if same_as_remote && remote_wins_tie {
        tx.execute(
            "UPDATE tasks SET project_id=?1, status=?2, pinned=?3, archived_at=?4, title=?5,
               last_activity_at=?6, updated_at=?7, rev=?8, origin_device=?9 WHERE id=?10",
            params![
                merged_snap.project_id,
                merged_snap.status.as_str(),
                merged_snap.pinned,
                merged_snap.archived_at,
                merged_title,
                merged_activity,
                rec.updated_at,
                rec.rev,
                source,
                rec.id
            ],
        )?;
        upsert_base(tx, "task", &rec.id, &serde_json::to_string(&merged_snap)?, rec.rev, source, now)?;
        clear_conflict(tx, "task", &rec.id)?;
        return Ok(Outcome::Applied);
    }

    if same_as_local {
        if merged_activity > local_last_activity {
            tx.execute("UPDATE tasks SET last_activity_at=?1 WHERE id=?2", params![merged_activity, rec.id])?;
        }
        if remote_wins_tie && local_origin != me {
            tx.execute(
                "UPDATE tasks SET updated_at=?1, rev=?2, origin_device=?3 WHERE id=?4",
                params![rec.updated_at, rec.rev, source, rec.id],
            )?;
            upsert_base(tx, "task", &rec.id, &serde_json::to_string(&merged_snap)?, rec.rev, source, now)?;
        }
        return Ok(Outcome::KeptLocal);
    }

    // 不同字段自动合并产生了组合新态：递增 rev 并写入 change_log 传播给对端
    let next_rev = local_rev.max(rec.rev) + 1;
    tx.execute(
        "UPDATE tasks SET project_id=?1, status=?2, pinned=?3, archived_at=?4, title=?5,
           last_activity_at=?6, updated_at=?7, rev=?8, origin_device=?9 WHERE id=?10",
        params![
            merged_snap.project_id,
            merged_snap.status.as_str(),
            merged_snap.pinned,
            merged_snap.archived_at,
            merged_title,
            merged_activity,
            now,
            next_rev,
            me,
            rec.id
        ],
    )?;
    log_change(tx, "task", &rec.id, "upsert", next_rev, me)?;
    clear_conflict(tx, "task", &rec.id)?;
    Ok(Outcome::AutoMerged)
}

fn task_core_eq(a: &TaskSnapshot, b: &TaskSnapshot) -> bool {
    a.project_id == b.project_id
        && a.status == b.status
        && a.pinned == b.pinned
        && a.archived_at == b.archived_at
}

fn apply_fast_forward_title(local_title: &str, local_source: TitleSource, remote_title: Option<&str>) -> String {
    match remote_title {
        Some(rt) if local_source == TitleSource::Auto || is_auto_placeholder_title(local_title) => rt.to_string(),
        Some(rt) => rt.to_string(),
        None => local_title.to_string(),
    }
}

fn merge_field<T: PartialEq + Clone>(
    field: &str,
    base: Option<&T>,
    local: &T,
    remote: &T,
    remote_wins_tie: bool,
    conflicts: &mut Vec<String>,
) -> T {
    if local == remote {
        return local.clone();
    }
    if let Some(b) = base {
        if local == b {
            return remote.clone();
        }
        if remote == b {
            return local.clone();
        }
    }
    conflicts.push(field.to_string());
    if remote_wins_tie { remote.clone() } else { local.clone() }
}

#[cfg(test)]
mod tests;
