//! 多设备同步的领域层：状态导出、增量游标与冲突合并（与传输方式无关）。
//!
//! - 导出：读取 `change_log` 游标之后的实体，每个实体只取当前快照，且只含结构化状态字段。
//!   任务标题、提示词、回复、步骤条目、失败详情、仓库地址、本机路径、自定义分支名一律不导出，
//!   因此无需对自由文本做内容识别。唯一的人工命名是项目名与设备名。
//! - 合并：全序键 `(是否删除, rev, 写入设备)`，大者胜；与到达顺序无关，重复导入幂等。
//! - 会话 / 回合为单写者：只接受执行设备自己写出的记录。
//! - 导入不写 `change_log`，因此不会回声。

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::ids::now_ms;
use crate::model::*;
use crate::store::{Result, Store, StoreError};

/// 同步记录格式版本；不兼容变化时递增，旧客户端跳过更高版本的设备目录。
pub const SYNC_FORMAT: i64 = 1;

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
    /// 本机版本更新（或相同）而保留本机。
    pub kept_local: usize,
    /// 违反单写者规则、缺少父记录等被拒绝的记录。
    pub rejected: usize,
}

enum Outcome {
    Applied,
    KeptLocal,
    /// 父实体（项目 / 任务 / 会话）尚未到达：本轮延迟，不越过对应设备的拉取游标。
    MissingParent,
    Rejected,
}

/// 是否为规范的小写 UUID（设备 ID 会用作仓库目录名，必须严格校验）。
pub fn valid_id(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::try_parse(id).is_ok() && !id.bytes().any(|b| b.is_ascii_uppercase())
}

/// 归一化仓库地址（忽略协议、用户名、`.git`、大小写）后的单向标识；本机路径返回 `None`。
pub fn repo_key(raw: &str) -> Option<String> {
    let s = raw.trim().replace('\\', "/");
    let rest = match s.split_once("://") {
        Some((scheme, r)) if !scheme.eq_ignore_ascii_case("file") => r.to_string(),
        Some(_) => return None,
        // scp 形式 host:path；单字母冒号是 Windows 盘符
        None => {
            let (host, path) = s.split_once(':')?;
            if host.len() < 2 || host.contains('/') {
                return None;
            }
            format!("{host}/{path}")
        }
    };
    let (host, path) = rest.split_once('/')?;
    let host = host.rsplit('@').next().unwrap_or(host);
    let path = path.split(['?', '#']).next().unwrap_or_default().trim_matches('/');
    let norm = format!("{host}/{}", path.trim_end_matches(".git")).to_lowercase();
    Some(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, norm.as_bytes()).to_string())
}

/// 引擎写入的失败分类是固定标识符；其他形态一律不外发。
fn slug(s: String) -> Option<String> {
    (s.len() <= 40 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).then_some(s)
}

impl Store {
    /// 导出本机在 `after` 之后写入、且当前仍以本机版本为准的实体快照。
    pub fn export_since(&self, after: i64) -> Result<Vec<SyncRecord>> {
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
            if let Some(rec) = self.export_one(&entity, id, seq)? {
                out.push(rec);
            }
        }
        Ok(out)
    }

    fn export_one(&self, entity: &str, id: String, seq: i64) -> Result<Option<SyncRecord>> {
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
                SyncData::Task {
                    project_id: t.project_id,
                    status: t.status,
                    pinned: t.pinned,
                    archived_at: t.archived_at,
                    last_activity_at: t.last_activity_at,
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
        Ok(Some(SyncRecord { seq, id, rev, created_at, updated_at, deleted_at, data }))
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

    // ---------------------------------------------------------------- 导入

    /// 合并对端记录，并在同一事务内推进各设备的拉取游标。
    /// 若某设备的记录因缺少跨设备父实体暂不能落地，该设备的拉取游标停留在首条缺父记录之前以便下次重放补齐。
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
        for (batch, rec) in all {
            match import_one(&tx, &me, &space, batch, rec)? {
                Outcome::Applied => stats.applied += 1,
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

/// 本机已有版本是否胜过（或等于）传入记录。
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

fn import_one(tx: &Transaction, me: &str, space: &str, batch: &DeviceBatch, rec: &SyncRecord) -> Result<Outcome> {
    let source = batch.device_id.as_str();
    if !valid_id(&rec.id) || !(1..MAX_REV).contains(&rec.rev) {
        return Ok(Outcome::Rejected);
    }
    let table = match rec.data {
        SyncData::Project { .. } => "projects",
        SyncData::Task { .. } => "tasks",
        SyncData::Session { .. } => "sessions",
        SyncData::Turn { .. } => "turns",
    };
    if local_wins(tx, table, source, rec)? {
        return Ok(Outcome::KeptLocal);
    }
    match &rec.data {
        SyncData::Project { name, repo_key } => {
            // “移除项目”只是取消登记：本机仍有检出时不跟随其他设备移除
            let checked_out = "SELECT 1 FROM project_checkouts WHERE project_id=?1 AND device_id=?2";
            if rec.deleted_at.is_some() && exists(tx, checked_out, params![rec.id, me])? {
                return Ok(Outcome::KeptLocal);
            }
            tx.execute(
                "INSERT INTO projects(id,space_id,name,repo_key,created_at,updated_at,rev,origin_device,deleted_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
                 ON CONFLICT(id) DO UPDATE SET name=excluded.name, repo_key=COALESCE(excluded.repo_key, repo_key),
                   updated_at=excluded.updated_at, rev=excluded.rev, origin_device=excluded.origin_device,
                   deleted_at=excluded.deleted_at",
                params![rec.id, space, name, repo_key, rec.created_at, rec.updated_at, rec.rev, source, rec.deleted_at],
            )?;
        }
        SyncData::Task { project_id, status, pinned, archived_at, last_activity_at } => {
            if let Some(pid) = project_id
                && !exists(tx, "SELECT 1 FROM projects WHERE id=?1", [pid])?
            {
                return Ok(Outcome::MissingParent);
            }
            // 删除只能由执行设备发起，避免他机删掉本机正在运行的任务与工作区登记
            let runs_here = "SELECT 1 FROM sessions WHERE task_id=?1 AND exec_device=?2";
            if rec.deleted_at.is_some() && exists(tx, runs_here, params![rec.id, me])? {
                return Ok(Outcome::Rejected);
            }
            // 标题不同步：首次导入用占位标题，之后保留本机标题（含用户在本机起的别名）
            let device = if batch.name.is_empty() { "其他设备" } else { &batch.name };
            let title = format!("{device} 的任务 #{}", &rec.id[rec.id.len() - 6..]);
            tx.execute(
                "INSERT INTO tasks(id,space_id,project_id,title,title_source,status,scratch,pinned,archived_at,
                   last_activity_at,created_at,updated_at,rev,origin_device,deleted_at)
                 VALUES (?1,?2,?3,?4,'auto',?5,0,?6,?7,?8,?9,?10,?11,?12,?13)
                 ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id, status=excluded.status,
                   pinned=excluded.pinned, archived_at=excluded.archived_at,
                   last_activity_at=MAX(last_activity_at, excluded.last_activity_at),
                   updated_at=excluded.updated_at, rev=excluded.rev, origin_device=excluded.origin_device,
                   deleted_at=excluded.deleted_at",
                params![
                    rec.id, space, project_id, title, status.as_str(), pinned, archived_at, last_activity_at,
                    rec.created_at, rec.updated_at, rec.rev, source, rec.deleted_at
                ],
            )?;
        }
        SyncData::Session { task_id, engine, exec_device, workspace_mode, branch, status } => {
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
        }
        SyncData::Turn { session_id, ordinal, intent, status, failure_kind, started_at, ended_at } => {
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
        }
    }
    Ok(Outcome::Applied)
}

#[cfg(test)]
mod tests;
