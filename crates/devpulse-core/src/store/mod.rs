//! SQLite（WAL）数据层。
//!
//! 单连接 + 外部互斥（调用方以 `Mutex<Store>` 持有）；所有写操作在事务内同时写业务行与
//! `change_log`（临时会话除外），保证“状态 + 增量游标”原子一致。

pub mod acceptance;
pub mod bitable;
pub mod bots;
mod drift;
mod feishu;
pub mod fork;
pub mod highlights;
pub mod hub_dispatch;
pub mod imports;
pub mod jobs;
pub mod migrations;
pub mod plugins;
mod project_merge;
pub mod race;
pub mod relay;
mod requirements;
pub mod sidechat;
pub mod usage;

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, params};

/// 跨平台预处理文件路径以兼容 Windows 长路径（>240 字符，为 SQLite `-wal`/`-shm`/`-journal` 预留余量）。
///
/// - 内存数据库（`:memory:`）原样返回；
/// - Windows 上当绝对路径达到 240 字符时自动附加 `\\?\`（或 `\\?\UNC\`）扩展路径前缀，避免 `CreateFileW` 触发 `MAX_PATH (260)` 导致 `SQLite CannotOpen (14)`；
/// - 非 Windows 平台直接返回原路径。
pub fn prepare_long_fs_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw == ":memory:" || raw.is_empty() {
        return path.to_path_buf();
    }
    #[cfg(windows)]
    {
        if raw.starts_with(r"\\?\") {
            return path.to_path_buf();
        }
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
        };
        let normalized = abs.to_string_lossy().replace('/', r"\");
        // 为 SQLite -journal / -wal / -shm（最多 8 字符）及临时 .tmp 后缀预留安全余量
        if normalized.len() >= 240 {
            if let Some(unc) = normalized.strip_prefix(r"\\") {
                return PathBuf::from(format!(r"\\?\UNC\{unc}"));
            }
            return PathBuf::from(format!(r"\\?\{normalized}"));
        }
        return PathBuf::from(normalized);
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// 以跨平台长路径安全方式打开 SQLite 连接（自动处理 Windows 超长路径 `CannotOpen (14)`）。
pub fn open_sqlite_connection(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    let prepared = prepare_long_fs_path(path.as_ref());
    Connection::open(&prepared)
}

/// 以指定标志和跨平台长路径安全方式打开 SQLite 连接。
pub fn open_sqlite_with_flags(path: impl AsRef<Path>, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let prepared = prepare_long_fs_path(path.as_ref());
    Connection::open_with_flags(&prepared, flags)
}

use crate::ids::{new_id, now_ms};
use crate::model::*;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) device_id: String,
    pub(crate) local_space_id: String,
}

/// 会话写入上下文（用于判断是否需要写 change_log）。
struct SessionCtx {
    task_id: String,
    scratch: bool,
}

const ONBOARDING_KEY: &str = "onboarding_state";

impl Store {
    /// 打开（必要时创建）数据库文件并执行迁移。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let prepared = prepare_long_fs_path(path.as_ref());
        if let Some(parent) = prepared.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(&prepared)?;
        backup_before_migrate(&conn, &prepared)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&mut conn)?;
        crate::remote::scrub_stored_remotes(&conn, false)?;
        let device_id = ensure_meta(&conn, "device_id", new_id)?;
        let local_space_id = match conn
            .query_row(
                "SELECT id FROM spaces WHERE kind='local' AND deleted_at IS NULL ORDER BY created_at LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            Some(id) => id,
            None => {
                let id = new_id();
                let now = now_ms();
                conn.execute(
                    "INSERT INTO spaces(id,kind,name,created_at,updated_at,origin_device) VALUES (?1,'local','个人空间',?2,?2,?3)",
                    params![id, now, device_id],
                )?;
                conn.execute(
                    "INSERT INTO change_log(entity,entity_id,op,rev,device_id,changed_at) VALUES ('space',?1,'upsert',1,?2,?3)",
                    params![id, device_id, now],
                )?;
                id
            }
        };
        let acceptances = acceptance::converge_running(&conn)?;
        converge_after_restart(&mut conn, &device_id)?;
        sidechat::converge_streaming(&conn)?;
        let relays = relay::converge_running(&conn)?;
        backfill_legacy_feishu_task_titles(&mut conn, &device_id)?;
        let mut store = Self { conn, device_id, local_space_id };
        for id in relays.into_iter().chain(acceptances) {
            // 停在两棒之间时没有回合可收敛，任务也要回到待处理
            let _ = store.set_task_status(&id, TaskStatus::Attention);
        }
        store.settle_finished_read_only()?;
        usage::settle_runs(&store.conn);
        Ok(store)
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn local_space_id(&self) -> &str {
        &self.local_space_id
    }

    /// 读取本机键值配置（不同步）。
    pub fn meta_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional()?)
    }

    /// 写入本机键值配置；`None` 删除。
    pub fn meta_set(&mut self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => self.conn.execute(
                "INSERT INTO meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, v],
            )?,
            None => self.conn.execute("DELETE FROM meta WHERE key=?1", [key])?,
        };
        Ok(())
    }

    /// 首装引导是否已完成。首次询问时定下初值：库里已有任务或项目即为老用户，补记完成；
    /// 标记随数据库保留，更新、重启或迁移数据目录都不会重新弹出引导。
    pub fn onboarding_done(&mut self) -> Result<bool> {
        if let Some(v) = self.meta_get(ONBOARDING_KEY)? {
            return Ok(v != "pending");
        }
        let used: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks) OR EXISTS(SELECT 1 FROM projects)",
            [],
            |r| r.get(0),
        )?;
        self.meta_set(ONBOARDING_KEY, Some(if used { "done" } else { "pending" }))?;
        Ok(used)
    }

    pub fn complete_onboarding(&mut self) -> Result<()> {
        self.meta_set(ONBOARDING_KEY, Some("done"))
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    /// 将当前数据库（含 WAL）一致地备份到目标单文件，原库保持只读不受破坏。
    pub fn backup_to(&self, dst: &Path) -> Result<()> {
        let prepared = prepare_long_fs_path(dst);
        if let Some(parent) = prepared.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let dst_str = prepared.to_string_lossy().into_owned();
        self.conn.execute("VACUUM INTO ?1", params![dst_str])?;
        Ok(())
    }

    /// 执行 SQLite 完整性校验。
    pub fn verify_integrity(&self) -> Result<()> {
        let res: String = self.conn.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
        if res.eq_ignore_ascii_case("ok") {
            Ok(())
        } else {
            Err(StoreError::Invalid(format!("数据库完整性校验失败：{res}")))
        }
    }

    /// 迁移数据目录后，批量改写库内指向旧数据目录的路径前缀（`sessions.cwd` 与附件通知路径）。
    /// 返回改写的会话数量。
    pub fn rewrite_data_dir_paths(&mut self, old_dir: &Path, new_dir: &Path) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut sessions_to_update: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id, cwd FROM sessions WHERE cwd IS NOT NULL")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, cwd) = row?;
                if let Some(next) = rebase_path(&cwd, old_dir, new_dir) {
                    sessions_to_update.push((id, next));
                }
            }
        }
        let updated_sessions = sessions_to_update.len();
        for (id, next_cwd) in sessions_to_update {
            tx.execute("UPDATE sessions SET cwd=?1 WHERE id=?2", params![next_cwd, id])?;
        }

        // 同步改写附件通知条目中记录的附件路径，确保迁移后仍可预览历史附件
        let mut items_to_update: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT id, payload FROM turn_items WHERE kind='notice' AND payload LIKE '%\"attachments\"%'")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, raw) = row?;
                if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw)
                    && v.get("type").and_then(|t| t.as_str()) == Some("attachments")
                    && let Some(files) = v.get_mut("files").and_then(|f| f.as_array_mut())
                {
                    let mut changed = false;
                    for f in files.iter_mut() {
                        if let Some(p) = f.get("path").and_then(|x| x.as_str())
                            && let Some(next) = rebase_path(p, old_dir, new_dir)
                        {
                            f["path"] = serde_json::Value::String(next);
                            changed = true;
                        }
                    }
                    if changed {
                        items_to_update.push((id, v.to_string()));
                    }
                }
            }
        }
        for (id, payload) in items_to_update {
            tx.execute("UPDATE turn_items SET payload=?1 WHERE id=?2", params![payload, id])?;
        }

        tx.commit()?;
        Ok(updated_sessions)
    }

    // ---------------------------------------------------------------- spaces

    pub fn list_spaces(&self) -> Result<Vec<Space>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SPACE_SELECT} WHERE deleted_at IS NULL ORDER BY (kind='local') DESC, created_at ASC"
        ))?;
        let rows = stmt.query_map([], space_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_space(&self, id: &str) -> Result<Space> {
        self.conn
            .query_row(&format!("{SPACE_SELECT} WHERE id=?1 AND deleted_at IS NULL"), [id], space_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("space {id}")))
    }

    /// 新建或复用团队空间（优先按 `team_id`，其次按归一化 `hub_url` 匹配）。
    pub fn upsert_team_space(&mut self, hub_url: &str, team_id: Option<&str>, name: &str) -> Result<Space> {
        let url = hub_url.trim().trim_end_matches('/');
        if url.is_empty() {
            return Err(StoreError::Invalid("团队中心地址不能为空".into()));
        }
        let clean_team_id = team_id.map(str::trim).filter(|s| !s.is_empty());
        let clean_name = name.trim();
        let fallback_name = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let display = if clean_name.is_empty() { fallback_name } else { clean_name };

        let existing_id: Option<String> = if let Some(tid) = clean_team_id {
            self.conn
                .query_row(
                    "SELECT id FROM spaces WHERE kind='team' AND deleted_at IS NULL AND (team_id=?1 OR (NULLIF(team_id,'') IS NULL AND lower(hub_url)=lower(?2)))
                     ORDER BY (team_id=?1) DESC, created_at ASC LIMIT 1",
                    params![tid, url],
                    |r| r.get(0),
                )
                .optional()?
        } else {
            self.conn
                .query_row(
                    "SELECT id FROM spaces WHERE kind='team' AND deleted_at IS NULL AND lower(hub_url)=lower(?1)
                     ORDER BY created_at ASC LIMIT 1",
                    [url],
                    |r| r.get(0),
                )
                .optional()?
        };

        let tx = self.conn.transaction()?;
        let now = now_ms();
        let id = if let Some(id) = existing_id {
            tx.execute(
                "UPDATE spaces SET hub_url=?1, team_id=COALESCE(?2, team_id), name=?3, updated_at=?4, rev=rev+1 WHERE id=?5",
                params![url, clean_team_id, display, now, id],
            )?;
            id
        } else {
            let id = new_id();
            tx.execute(
                "INSERT INTO spaces(id,kind,name,hub_url,team_id,created_at,updated_at,origin_device)
                 VALUES (?1,'team',?2,?3,?4,?5,?5,?6)",
                params![id, display, url, clean_team_id, now, self.device_id],
            )?;
            id
        };
        tx.commit()?;
        self.get_space(&id)
    }

    /// 原地更新指定团队空间的 Hub 地址（严格校验 `team_id` 一致性防连错团队，保留 `space_id`、本地项目与检出路径）。
    pub fn update_team_hub_url(
        &mut self,
        space_id: &str,
        new_hub_url: &str,
        verified_team_id: Option<&str>,
        team_name: Option<&str>,
    ) -> Result<Space> {
        let url = new_hub_url.trim().trim_end_matches('/');
        if url.is_empty() {
            return Err(StoreError::Invalid("团队中心地址不能为空".into()));
        }
        let current = self.get_space(space_id)?;
        if current.kind != SpaceKind::Team {
            return Err(StoreError::Invalid("仅团队空间支持更换 Hub 地址".into()));
        }
        let clean_tid = verified_team_id.map(str::trim).filter(|s| !s.is_empty());
        if let (Some(existing_tid), Some(incoming_tid)) = (current.team_id.as_deref(), clean_tid)
            && !existing_tid.is_empty()
            && existing_tid != incoming_tid
        {
            return Err(StoreError::Invalid(format!(
                "目标中心团队标识（{incoming_tid}）与当前团队（{existing_tid}）不一致，已拦截切换"
            )));
        }
        let next_name = team_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&current.name);
        let n = self.conn.execute(
            "UPDATE spaces SET hub_url=?1, team_id=COALESCE(?2, team_id), name=?3, updated_at=?4, rev=rev+1
             WHERE id=?5 AND kind='team' AND deleted_at IS NULL",
            params![url, clean_tid, next_name, now_ms(), space_id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("space {space_id}")));
        }
        self.get_space(space_id)
    }

    pub fn rename_space(&mut self, id: &str, name: &str) -> Result<Space> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StoreError::Invalid("空间名称不能为空".into()));
        }
        let n = self.conn.execute(
            "UPDATE spaces SET name=?1, updated_at=?2, rev=rev+1 WHERE id=?3 AND deleted_at IS NULL",
            params![name, now_ms(), id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("space {id}")));
        }
        self.get_space(id)
    }

    pub fn remove_team_space(&mut self, id: &str) -> Result<()> {
        if id == self.local_space_id {
            return Err(StoreError::Invalid("不能删除个人空间".into()));
        }
        let n = self.conn.execute(
            "UPDATE spaces SET deleted_at=?1, updated_at=?1, rev=rev+1 WHERE id=?2 AND kind='team' AND deleted_at IS NULL",
            params![now_ms(), id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("team space {id}")));
        }
        Ok(())
    }

    // ---------------------------------------------------------------- projects

    /// 登记本机项目到个人空间（按本机路径去重）。
    pub fn add_project(&mut self, name: &str, local_path: &str, remote_url: Option<&str>) -> Result<ProjectView> {
        let sid = self.local_space_id.clone();
        self.add_project_in_space(&sid, name, local_path, remote_url)
    }

    /// 登记本机项目到指定空间（空间内按本机路径去重）。
    pub fn add_project_in_space(&mut self, space_id: &str, name: &str, local_path: &str, remote_url: Option<&str>) -> Result<ProjectView> {
        self.get_space(space_id)?;
        if let Some(existing) = self
            .list_projects_in_space(space_id)?
            .into_iter()
            .find(|p| p.local_path.as_deref() == Some(local_path))
        {
            return Ok(existing);
        }
        let key = remote_url.and_then(crate::sync::repo_key);
        // 同空间内其他设备或 Hub 已登记同一仓库：复用其项目，只补本机检出路径
        if let Some(ref key) = key {
            let synced: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM projects p WHERE p.space_id=?1 AND p.repo_key=?2 AND p.deleted_at IS NULL AND NOT EXISTS (
                       SELECT 1 FROM project_checkouts c WHERE c.project_id=p.id AND c.device_id=?3)
                     ORDER BY p.created_at LIMIT 1",
                    params![space_id, key, self.device_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = synced {
                let sanitized = remote_url
                    .map(crate::remote::sanitize_remote)
                    .filter(|s| !s.is_empty());
                if let Some(ref clean) = sanitized {
                    self.conn.execute(
                        "UPDATE projects SET remote_url=COALESCE(remote_url, ?1) WHERE id=?2",
                        params![clean, id],
                    )?;
                }
                self.conn.execute(
                    "INSERT INTO project_checkouts(project_id,device_id,path,updated_at) VALUES (?1,?2,?3,?4)",
                    params![id, self.device_id, local_path, now_ms()],
                )?;
                return self.get_project(&id);
            }
        }
        let tx = self.conn.transaction()?;
        let id = new_id();
        let now = now_ms();
        let sanitized = remote_url.map(crate::remote::sanitize_remote);
        tx.execute(
            "INSERT INTO projects(id,space_id,name,remote_url,repo_key,created_at,updated_at,origin_device) VALUES (?1,?2,?3,?4,?5,?6,?6,?7)",
            params![id, space_id, name, sanitized, key, now, self.device_id],
        )?;
        tx.execute(
            "INSERT INTO project_checkouts(project_id,device_id,path,updated_at) VALUES (?1,?2,?3,?4)",
            params![id, self.device_id, local_path, now],
        )?;
        if space_id == self.local_space_id {
            log_change(&tx, "project", &id, "upsert", 1, &self.device_id)?;
            crate::sync::record_initial_project_base(&tx, &id, name, key.as_deref(), &self.device_id, now)?;
        }
        tx.commit()?;
        if space_id != self.local_space_id {
            // 与团队项目是同一项目时立即归并，避免选择器出现两条
            self.merge_duplicate_hub_projects(space_id)?;
            let canonical = crate::sync::resolve_project_alias(&self.conn, &id)?;
            return self.get_project(&canonical);
        }
        self.get_project(&id)
    }

    /// 同步 Hub 授权项目到指定团队空间，并按 `repo_key` / 远端地址自动匹配本机已有 Git 检出路径。
    pub fn upsert_hub_project(
        &mut self,
        space_id: &str,
        hub_project_id: &str,
        name: &str,
        remote_url: Option<&str>,
        repo_key_hint: Option<&str>,
    ) -> Result<ProjectView> {
        let space = self.get_space(space_id)?;
        if space.kind != SpaceKind::Team {
            return Err(StoreError::Invalid("仅团队空间可同步中心项目".into()));
        }
        let sanitized = remote_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::remote::sanitize_remote)
            .filter(|s| !s.is_empty());
        let rk = repo_key_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| sanitized.as_deref().and_then(crate::sync::repo_key));

        let tx = self.conn.transaction()?;
        let now = now_ms();
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM projects WHERE space_id=?1 AND hub_project_id=?2 AND deleted_at IS NULL LIMIT 1",
                params![space_id, hub_project_id],
                |r| r.get(0),
            )
            .optional()?;
        let id = if let Some(id) = existing {
            tx.execute(
                "UPDATE projects SET name=?1, remote_url=COALESCE(?2, remote_url), repo_key=COALESCE(?3, repo_key), updated_at=?4, rev=rev+1 WHERE id=?5",
                params![name, sanitized, rk, now, id],
            )?;
            id
        } else {
            let id = new_id();
            tx.execute(
                "INSERT INTO projects(id,space_id,name,remote_url,repo_key,hub_project_id,created_at,updated_at,origin_device)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?8)",
                params![id, space_id, name, sanitized, rk, hub_project_id, now, self.device_id],
            )?;
            id
        };

        // 若本机尚未为该团队项目绑定路径，尝试按 repo_key 自动匹配本机已有检出
        let has_checkout: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_checkouts WHERE project_id=?1 AND device_id=?2)",
            params![id, self.device_id],
            |r| r.get(0),
        )?;
        if !has_checkout && let Some(ref want_rk) = rk {
            let matched_path: Option<String> = {
                let mut st = tx.prepare(
                    "SELECT c.path, p.repo_key, p.remote_url
                     FROM project_checkouts c JOIN projects p ON p.id=c.project_id
                     WHERE c.device_id=?1 AND p.deleted_at IS NULL AND p.id<>?2
                     ORDER BY c.updated_at DESC",
                )?;
                let mut rows = st.query_map(params![self.device_id, id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
                })?;
                rows.find_map(|res| {
                    let (path, existing_rk, existing_rem) = res.ok()?;
                    let key = existing_rk.or_else(|| existing_rem.as_deref().and_then(crate::sync::repo_key));
                    (key.as_deref() == Some(want_rk.as_str())).then_some(path)
                })
            };
            if let Some(path) = matched_path {
                tx.execute(
                    "INSERT OR IGNORE INTO project_checkouts(project_id,device_id,path,updated_at) VALUES (?1,?2,?3,?4)",
                    params![id, self.device_id, path, now],
                )?;
            }
        }
        tx.commit()?;
        self.get_project(&id)
    }

    /// 为已有项目（例如未检出的团队项目）绑定或更新本机目录路径。
    pub fn bind_project_checkout(&mut self, project_id: &str, local_path: &str) -> Result<ProjectView> {
        self.get_project(project_id)?;
        self.conn.execute(
            "INSERT INTO project_checkouts(project_id,device_id,path,default_workspace_mode,worktree_preflight_json,updated_at)
             VALUES (?1,?2,?3,'worktree',NULL,?4)
             ON CONFLICT(project_id,device_id) DO UPDATE
               SET path=excluded.path,
                   default_workspace_mode=CASE WHEN project_checkouts.path=excluded.path THEN project_checkouts.default_workspace_mode ELSE 'worktree' END,
                   worktree_preflight_json=CASE WHEN project_checkouts.path=excluded.path THEN project_checkouts.worktree_preflight_json ELSE NULL END,
                   updated_at=excluded.updated_at",
            params![project_id, self.device_id, local_path, now_ms()],
        )?;
        self.get_project(project_id)
    }

    /// 保存本机项目目录的独立工作区预检结果与默认工作区模式（仅本机 `project_checkouts`，不同步）。
    pub fn set_project_worktree_preflight(
        &mut self,
        project_id: &str,
        preflight: &WorktreePreflight,
    ) -> Result<ProjectView> {
        let mode = match preflight.recommended_mode {
            WorkspaceMode::InPlace => WorkspaceMode::InPlace,
            _ => WorkspaceMode::Worktree,
        };
        let raw = serde_json::to_string(preflight)?;
        let n = self.conn.execute(
            "UPDATE project_checkouts
             SET default_workspace_mode=?1, worktree_preflight_json=?2, updated_at=?3
             WHERE project_id=?4 AND device_id=?5",
            params![mode.as_str(), raw, now_ms(), project_id, self.device_id],
        )?;
        if n == 0 {
            return Err(StoreError::Invalid("项目尚未绑定本机目录，无法写入工作区预检结果".into()));
        }
        self.get_project(project_id)
    }

    /// 解除已有项目在本机的可选代码目录绑定（保留逻辑项目、团队映射与历史任务，切回免仓库模式）。
    pub fn unbind_project_checkout(&mut self, project_id: &str) -> Result<ProjectView> {
        self.get_project(project_id)?;
        self.conn.execute(
            "DELETE FROM project_checkouts WHERE project_id=?1 AND device_id=?2",
            params![project_id, self.device_id],
        )?;
        self.get_project(project_id)
    }

    /// 清理团队空间中已无权访问或已归档的远端项目：无本地任务则软删，有本地任务则解绑 `hub_project_id` 停止上报。
    pub fn detach_stale_hub_projects(&mut self, space_id: &str, active_hub_ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut st = tx.prepare(
                "SELECT id, hub_project_id FROM projects WHERE space_id=?1 AND hub_project_id IS NOT NULL AND deleted_at IS NULL",
            )?;
            st.query_map([space_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let now = now_ms();
        for (local_id, hub_id) in rows {
            if active_hub_ids.iter().any(|x| x == &hub_id) {
                continue;
            }
            let has_tasks: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE project_id=?1 AND deleted_at IS NULL)",
                [&local_id],
                |r| r.get(0),
            )?;
            if has_tasks {
                tx.execute(
                    "UPDATE projects SET hub_project_id=NULL, updated_at=?1, rev=rev+1 WHERE id=?2",
                    params![now, local_id],
                )?;
            } else {
                tx.execute(
                    "UPDATE projects SET deleted_at=?1, updated_at=?1, rev=rev+1 WHERE id=?2",
                    params![now, local_id],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_projects_in_space(&self, space_id: &str) -> Result<Vec<ProjectView>> {
        let mut stmt = self.conn.prepare(&format!(
            "{PROJECT_SELECT} WHERE p.deleted_at IS NULL AND p.space_id=?2 ORDER BY p.name COLLATE NOCASE"
        ))?;
        let rows = stmt.query_map(params![self.device_id, space_id], project_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn list_local_tasks_in_space(&self, space_id: &str) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(&format!(
            "{TASK_SELECT} WHERE deleted_at IS NULL AND space_id=?2
               AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.task_id=tasks.id AND s.exec_device<>?1)
             ORDER BY (archived_at IS NOT NULL) ASC, pinned DESC, last_activity_at DESC"
        ))?;
        let rows = stmt.query_map(params![self.device_id, space_id], task_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_project(&self, id: &str) -> Result<ProjectView> {
        self.conn
            .query_row(
                &format!("{PROJECT_SELECT} WHERE p.id=?2"),
                params![self.device_id, id],
                project_from_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("project {id}")))
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectView>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{PROJECT_SELECT} WHERE p.deleted_at IS NULL ORDER BY p.name COLLATE NOCASE"))?;
        let rows = stmt.query_map(params![self.device_id], project_from_row)?;
        let mut list = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        self.annotate_project_groups(&mut list)?;
        Ok(list)
    }

    pub fn remove_project(&mut self, id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        let now = now_ms();
        let n = tx.execute(
            "UPDATE projects SET deleted_at=?1, updated_at=?1, rev=rev+1 WHERE id=?2 AND deleted_at IS NULL",
            params![now, id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("project {id}")));
        }
        let rev: i64 = tx.query_row("SELECT rev FROM projects WHERE id=?1", [id], |r| r.get(0))?;
        log_change(&tx, "project", id, "delete", rev, &self.device_id)?;
        tx.commit()?;
        Ok(())
    }

    // ---------------------------------------------------------------- tasks

    /// 新建任务及其首个会话（会话驻留本机执行）。工作目录由调用方准备好后经 [`Store::set_session_workspace`] 回填。
    pub fn create_task(&mut self, input: &NewTask) -> Result<TaskDetail> {
        let (space_id, has_local_checkout) = if let Some(pid) = &input.project_id {
            let proj = self.get_project(pid)?;
            let has_local = proj.local_path.as_deref().is_some_and(|p| !p.trim().is_empty());
            (proj.project.space_id, has_local)
        } else if !input.scratch {
            return Err(StoreError::Invalid("非临时会话必须选择项目".into()));
        } else if let Some(sid) = input.space_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            (self.get_space(sid)?.id, false)
        } else {
            (self.local_space_id.clone(), false)
        };
        let tx = self.conn.transaction()?;
        let now = now_ms();
        let task_id = new_id();
        let (title, source) = match input.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => (t.to_string(), TitleSource::User),
            None => (if input.scratch { "临时会话" } else { "新任务" }.to_string(), TitleSource::Auto),
        };
        tx.execute(
            "INSERT INTO tasks(id,space_id,project_id,title,title_source,status,scratch,last_activity_at,created_at,updated_at,origin_device)
             VALUES (?1,?2,?3,?4,?5,'active',?6,?7,?7,?7,?8)",
            params![task_id, space_id, input.project_id, title, source.as_str(), input.scratch, now, self.device_id],
        )?;
        let mode = if input.scratch {
            WorkspaceMode::ScratchDir
        } else if !has_local_checkout {
            WorkspaceMode::EmptyDir
        } else if input.in_place {
            WorkspaceMode::InPlace
        } else {
            WorkspaceMode::Worktree
        };
        let engine = input
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ENGINE);
        if !valid_engine_id(engine) {
            return Err(StoreError::Invalid(format!("非法的 Agent ID：{engine}")));
        }
        let session_id = new_id();
        tx.execute(
            "INSERT INTO sessions(id,task_id,engine,exec_device,workspace_mode,status,created_at,updated_at,origin_device)
             VALUES (?1,?2,?3,?4,?5,'idle',?6,?6,?4)",
            params![session_id, task_id, engine, self.device_id, mode.as_str(), now],
        )?;
        if !input.scratch && !engine.starts_with("bot:") && !input.source.as_ref().is_some_and(|s|s.kind=="private_bot") {
            log_change(&tx, "task", &task_id, "upsert", 1, &self.device_id)?;
            log_change(&tx, "session", &session_id, "upsert", 1, &self.device_id)?;
            if space_id == self.local_space_id {
                crate::sync::record_initial_task_base(
                    &tx,
                    &task_id,
                    input.project_id.as_deref(),
                    &title,
                    &self.device_id,
                    now,
                )?;
            }
        }
        if let Some(source) = &input.source {
            tx.execute("INSERT INTO meta(key,value) VALUES (?1,?2)",
                params![format!("task_source:{task_id}"), serde_json::to_string(source)?])?;
        }
        tx.commit()?;
        self.task_detail(&task_id)
    }

    pub fn get_task(&self, id: &str) -> Result<Task> {
        self.conn
            .query_row(&format!("{TASK_SELECT} WHERE id=?1 AND deleted_at IS NULL"), [id], task_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("task {id}")))
    }

    /// 含已删除（墓碑）任务，供同步导出。
    pub(crate) fn task_any(&self, id: &str) -> Result<Option<Task>> {
        Ok(self.conn.query_row(&format!("{TASK_SELECT} WHERE id=?1"), [id], task_from_row).optional()?)
    }

    /// 列出任务（含已归档，由前端分桶）。
    pub fn list_tasks(&self) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(&format!(
            "{TASK_SELECT} WHERE deleted_at IS NULL ORDER BY pinned DESC, last_activity_at DESC"
        ))?;
        let rows = stmt.query_map([], task_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 项目内各知识库文档的引用回合数：正文随派活附带，或被 Agent 展开阅读；仅列入索引的不计。
    pub fn kb_doc_uses(&self, project_id: &str) -> Result<std::collections::HashMap<String, usize>> {
        let mut st = self.conn.prepare(
            "WITH n AS (
               SELECT i.turn_id, i.payload, json_extract(i.payload,'$.type') AS ty
               FROM tasks k JOIN sessions s ON s.task_id=k.id JOIN turn_items i ON i.session_id=s.id
               WHERE k.project_id=?1 AND k.deleted_at IS NULL AND i.kind=?2
             )
             SELECT path, COUNT(DISTINCT turn_id) FROM (
               SELECT n.turn_id, json_extract(e.value,'$.path') AS path
               FROM n, json_each(n.payload,'$.entries') e
               WHERE n.ty='knowledge' AND COALESCE(json_extract(e.value,'$.mode'),'full') IN ('full','partial_pointer')
               UNION ALL
               SELECT turn_id, json_extract(payload,'$.path') FROM n WHERE ty='knowledge_expanded'
             ) WHERE path IS NOT NULL GROUP BY path",
        )?;
        let rows = st.query_map(params![project_id, ItemKind::Notice.as_str()], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 是否飞书提单任务：只有这类任务的只读分析需要确认后再执行。
    pub fn is_feishu_task(&self, task_id: &str) -> bool {
        self.meta_get(&format!("task_source:{task_id}"))
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str::<TaskSource>(&v).ok())
            .is_some_and(|s| s.kind == "feishu")
    }

    /// 旧版把所有只读任务都停在「待处理」等确认；非飞书任务补记为已完成。
    fn settle_finished_read_only(&mut self) -> Result<()> {
        let ids: Vec<String> = {
            let mut st = self.conn.prepare(
                "SELECT k.id FROM tasks k
                 JOIN sessions s ON s.id=(SELECT id FROM sessions WHERE task_id=k.id AND deleted_at IS NULL
                                          ORDER BY created_at DESC, id DESC LIMIT 1)
                 JOIN turns t ON t.id=(SELECT id FROM turns WHERE session_id=s.id ORDER BY ordinal DESC LIMIT 1)
                 WHERE k.deleted_at IS NULL AND k.status='attention' AND t.status='completed' AND s.exec_device=?1
                   AND NOT EXISTS (SELECT 1 FROM relay_chains rc WHERE rc.task_id=k.id AND rc.status IN ('awaiting','running'))
                   AND EXISTS (SELECT 1 FROM turn_items i WHERE i.turn_id=t.id AND i.kind='notice'
                               AND json_extract(i.payload,'$.type')='phase' AND json_extract(i.payload,'$.read_only')=1)",
            )?;
            st.query_map([&self.device_id], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
        };
        for id in ids {
            if !self.is_feishu_task(&id) {
                self.set_task_status(&id, TaskStatus::Done)?;
            }
        }
        Ok(())
    }

    /// 每个任务的最新会话 + 最新回合摘要。
    pub fn task_briefs(&self) -> Result<Vec<TaskBrief>> {
        let mut relays = self.relay_briefs()?;
        let mut acceptances = self.acceptance_briefs()?;
        let mut st = self.conn.prepare(
            "SELECT s.task_id, s.engine, s.exec_device, s.branch,
                    (SELECT COUNT(*) FROM turns c JOIN sessions cs ON cs.id=c.session_id WHERE cs.task_id=s.task_id),
                    t.status, t.started_at, t.ended_at, t.failure_message,
                    (SELECT u.model FROM turn_usage u JOIN turns m ON m.id=u.turn_id
                     WHERE m.session_id=s.id AND u.model IS NOT NULL ORDER BY m.ordinal DESC LIMIT 1),
                    (SELECT value FROM meta WHERE key='task_source:' || k.id),
                    k.archived_at IS NULL AND k.status='attention' AND (s.status='waiting_input' OR t.status='waiting_input' OR
                      EXISTS (SELECT 1 FROM relay_chains rc WHERE rc.task_id=k.id AND rc.status='awaiting') OR
                      (t.status IN ('completed','interrupted') AND EXISTS (
                        SELECT 1 FROM turn_items i WHERE i.session_id=s.id AND i.turn_id=t.id AND i.kind='notice'
                          AND ((t.status='completed' AND json_extract(i.payload,'$.type')='phase'
                               AND json_extract(i.payload,'$.read_only')=1
                               AND (SELECT json_extract(value,'$.kind') FROM meta WHERE key='task_source:' || k.id)='feishu')
                            OR (t.status='interrupted' AND json_extract(i.payload,'$.type')='guardrail_paused'))))),
                    (SELECT value FROM meta WHERE key='task_diff_totals:' || k.id)
             FROM tasks k
             JOIN sessions s ON s.id=(SELECT id FROM sessions WHERE task_id=k.id AND deleted_at IS NULL
                                      ORDER BY created_at DESC, id DESC LIMIT 1)
             LEFT JOIN turns t ON t.id=(SELECT id FROM turns WHERE session_id=s.id ORDER BY ordinal DESC LIMIT 1)
             WHERE k.deleted_at IS NULL",
        )?;
        let rows = st.query_map([], |r| {
            let diff_totals: Option<DiffLineTotals> = r
                .get::<_, Option<String>>(12)?
                .and_then(|v| serde_json::from_str(&v).ok());
            let task_id: String = r.get(0)?;
            Ok(TaskBrief {
                relay: relays.remove(&task_id),
                acceptance: acceptances.remove(&task_id),
                awaiting_confirmation: r.get::<_, Option<bool>>(11)?.unwrap_or(false),
                source: r.get::<_, Option<String>>(10)?.and_then(|v| serde_json::from_str(&v).ok()),
                task_id,
                engine: r.get(1)?,
                exec_device: r.get(2)?,
                branch: r.get(3)?,
                turns: r.get(4)?,
                turn_status: r.get(5)?,
                started_at: r.get(6)?,
                ended_at: r.get(7)?,
                failure_message: r.get(8)?,
                model: r.get(9)?,
                additions: diff_totals.map(|d| d.additions),
                deletions: diff_totals.map(|d| d.deletions),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 缓存任务最新一次探测到的代码增删行数，供通知列表与摘要快速展示（仅存数字，不含任何代码内容）。
    pub fn save_task_diff_totals(&mut self, task_id: &str, totals: DiffLineTotals) -> Result<()> {
        let key = format!("task_diff_totals:{task_id}");
        let raw = serde_json::to_string(&totals)?;
        self.meta_set(&key, Some(&raw))
    }

    /// 读取本机任务用户显式选择的合并目标分支（未指定时为 `None`，回退项目当前检出分支或默认主干）。
    pub fn task_merge_target(&self, task_id: &str) -> Result<Option<String>> {
        let key = format!("task_merge_target:{task_id}");
        Ok(self.meta_get(&key)?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
    }

    /// 设置或清除本机任务的合并目标分支偏好（仅本机持久化，不进同步负载）。
    pub fn set_task_merge_target(&mut self, task_id: &str, branch: Option<&str>) -> Result<()> {
        let key = format!("task_merge_target:{task_id}");
        let clean = branch.map(str::trim).filter(|s| !s.is_empty());
        self.meta_set(&key, clean)
    }

    /// 本机执行的所有未删除任务的最新会话 Git 定位信息（供侧栏批量计算已推送/已合并图标）。
    pub fn local_task_git_targets(&self) -> Result<Vec<LocalTaskGitTarget>> {
        let mut st = self.conn.prepare(
            "SELECT s.task_id, c.path, s.workspace_mode, s.cwd, s.branch, s.base_commit, m.value
             FROM tasks k
             JOIN sessions s ON s.id=(SELECT id FROM sessions WHERE task_id=k.id AND deleted_at IS NULL
                                      ORDER BY created_at DESC, id DESC LIMIT 1)
             LEFT JOIN project_checkouts c ON c.project_id=k.project_id AND c.device_id=?1
             LEFT JOIN meta m ON m.key='task_merge_target:' || k.id
             WHERE k.deleted_at IS NULL AND s.exec_device=?1",
        )?;
        let rows = st.query_map(params![self.device_id], |r| {
            let mode_raw: String = r.get(2)?;
            let workspace_mode = WorkspaceMode::parse(&mode_raw).ok_or_else(|| bad_enum(2, mode_raw))?;
            let target_branch: Option<String> = r.get(6)?;
            Ok(LocalTaskGitTarget {
                task_id: r.get(0)?,
                project_path: r.get(1)?,
                workspace_mode,
                cwd: r.get(3)?,
                branch: r.get(4)?,
                base_commit: r.get(5)?,
                target_branch: target_branch.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// `since_ms` 之后的运行（只含时间、归属与结果）；分叉复制来的历史回合不重复计入。
    /// 现存回合取自回合表（含其他设备同步来的）；辅助调用与已删除任务的回合取自用量台账。
    pub fn turn_activity(&self, since_ms: i64) -> Result<Vec<TurnActivity>> {
        let mut st = self.conn.prepare(
            &format!("SELECT 'turn', k.id, k.project_id, COALESCE(NULLIF(p.repo_key,''),k.project_id), s.engine, s.exec_device, k.status, t.status, t.created_at, t.started_at, t.ended_at, {USAGE_COLS}
             FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id LEFT JOIN turn_usage u ON u.turn_id=t.id
             LEFT JOIN projects p ON p.id=k.project_id
             WHERE t.created_at>=?1 AND k.deleted_at IS NULL
               AND NOT (t.created_at<k.created_at AND EXISTS(SELECT 1 FROM meta WHERE key='task_fork:' || k.id))
             UNION ALL
             SELECT r.purpose, COALESCE(r.task_key,''), r.project_id, COALESCE(NULLIF(p.repo_key,''),r.project_id), r.engine, ?2, 'deleted', r.status, r.started_at, r.started_at, r.ended_at,
               CASE WHEN n.run_id IS NOT NULL THEN '' END, n.model, n.effort,
               n.input_fresh+COALESCE(n.cache_read,0)+COALESCE(n.cache_write,0), COALESCE(n.cache_read,0), n.output, n.reasoning,
               n.input_fresh+COALESCE(n.cache_read,0)+COALESCE(n.cache_write,0)+n.output, COALESCE(n.requests,0), 0, 0, NULL, n.cache_write
             FROM usage_runs r LEFT JOIN usage_tokens n ON n.run_id=r.id LEFT JOIN projects p ON p.id=r.project_id
             WHERE r.turn_id IS NULL AND r.started_at>=?1
             ORDER BY 9"),
        )?;
        let rows = st.query_map(params![since_ms, self.device_id()], |r| {
            Ok(TurnActivity {
                purpose: r.get(0)?,
                task_id: r.get(1)?,
                project_id: r.get(2)?,
                project_key: r.get(3)?,
                engine: r.get(4)?,
                exec_device: r.get(5)?,
                task_status: r.get(6)?,
                status: r.get(7)?,
                created_at: r.get(8)?,
                started_at: r.get(9)?,
                ended_at: r.get(10)?,
                usage: usage_at(r, 11)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 写入（覆盖）某回合的 Token 用量，并同步到用量台账。台账写入失败只留日志，不影响任务。
    pub fn set_turn_usage(&mut self, u: &TurnUsage, evidence: usage::UsageEvidence) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO turn_usage(turn_id,model,effort,input,cached,output,reasoning,total,calls,last_context,peak_context,context_window,updated_at,cache_write)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
             ON CONFLICT(turn_id) DO UPDATE SET
               model=?2,effort=?3,input=?4,cached=?5,output=?6,reasoning=?7,total=?8,
               calls=?9,last_context=?10,peak_context=?11,context_window=?12,updated_at=?13,cache_write=?14",
            params![
                u.turn_id,
                u.model,
                u.effort,
                u.input,
                u.cached,
                u.output,
                u.reasoning,
                u.total,
                u.calls,
                u.last_context,
                u.peak_context,
                u.context_window,
                now_ms(),
                u.cache_write
            ],
        )?;
        if let Err(e) = usage::record_turn_tokens(&tx, u, evidence) {
            eprintln!("用量台账写入失败：{e}");
        }
        tx.commit()?;
        Ok(())
    }

    /// 统计某会话当前上下文中已落库注入过的知识库路径（跨重启与跨 Agent 通用，供 TS-03 去重）。
    ///
    /// 规则：
    /// - 按回合顺序重放：遇到 `fresh_context` 回合先清空集合，再计入该回合新注入的条目；
    /// - 遇到引擎内部 `contextCompaction` 通知条目后清空集合，使下一轮自动重注 L0/L1；
    /// - 尚未产生任何回复/工具条目的失败回合（如 CLI 启动即报错）不计入已注入，避免误跳过。
    pub fn session_injected_knowledge(&self, session_id: &str) -> Result<std::collections::HashSet<String>> {
        let mut st = self.conn.prepare(
            "SELECT id, intent, status FROM turns WHERE session_id=?1 ORDER BY ordinal ASC",
        )?;
        let turns: Vec<(String, String, String)> = st
            .query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;

        let mut item_st = self.conn.prepare(
            "SELECT kind, payload FROM turn_items WHERE turn_id=?1 ORDER BY seq ASC",
        )?;

        let mut injected = std::collections::HashSet::new();
        for (turn_id, intent, status) in turns {
            if intent == TurnIntent::FreshContext.as_str() {
                injected.clear();
            }
            let items: Vec<(String, String)> = item_st
                .query_map([&turn_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;

            let has_progress = items.iter().any(|(k, _)| {
                matches!(
                    k.as_str(),
                    "agent_message" | "reasoning" | "command" | "tool_call" | "file_change"
                )
            });
            if status == TurnStatus::Failed.as_str() && !has_progress {
                continue;
            }
            for (kind, raw) in items {
                if kind != ItemKind::Notice.as_str() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
                    continue;
                };
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("contextCompaction") => {
                        injected.clear();
                    }
                    Some("knowledge") => {
                        if let Some(arr) = v.pointer("/manifest/items").and_then(|x| x.as_array()) {
                            for it in arr {
                                if let Some(p) = it.get("path").and_then(|x| x.as_str()) {
                                    injected.insert(p.to_string());
                                }
                            }
                        } else if let Some(arr) = v.get("entries").and_then(|x| x.as_array()) {
                            for it in arr {
                                if let Some(p) = it.get("path").and_then(|x| x.as_str()) {
                                    injected.insert(p.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(injected)
    }

    /// 判断某会话最近一个已结束回合是否处于只读分析阶段（用于从只读切回执行时补发解除说明）。
    pub fn session_last_turn_was_read_only(&self, session_id: &str) -> Result<bool> {
        let last_turn: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM turns WHERE session_id=?1 ORDER BY ordinal DESC LIMIT 1",
                [session_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(turn_id) = last_turn else {
            return Ok(false);
        };
        let mut st = self.conn.prepare(
            "SELECT payload FROM turn_items WHERE turn_id=?1 AND kind='notice'",
        )?;
        let rows = st.query_map([&turn_id], |r| r.get::<_, String>(0))?;
        for raw in rows.flatten() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
                && v.get("type").and_then(|t| t.as_str()) == Some("phase")
                && v.get("read_only").and_then(|b| b.as_bool()) == Some(true)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 统计任务已完成历史回合的累计执行时长（毫秒，用于单任务时长上限超时提醒）。
    pub fn task_prior_active_ms(&self, task_id: &str) -> Result<i64> {
        let ms: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(CASE WHEN t.started_at IS NOT NULL AND t.ended_at IS NOT NULL AND t.ended_at > t.started_at
                                      THEN t.ended_at - t.started_at ELSE 0 END), 0)
             FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id
             WHERE s.task_id=?1 AND s.deleted_at IS NULL
               AND NOT (t.created_at<k.created_at AND EXISTS(SELECT 1 FROM meta WHERE key='task_fork:' || k.id))",
            [task_id],
            |r| r.get(0),
        )?;
        Ok(ms.max(0))
    }

    /// 仅本机执行的任务（团队动态按设备上报，不重复上报其他设备同步来的任务；未归档优先排前）。
    pub fn list_local_tasks(&self) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(&format!(
            "{TASK_SELECT} WHERE deleted_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.task_id=tasks.id AND s.exec_device<>?1)
             ORDER BY (archived_at IS NOT NULL) ASC, pinned DESC, last_activity_at DESC"
        ))?;
        let rows = stmt.query_map([&self.device_id], task_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn task_detail(&self, task_id: &str) -> Result<TaskDetail> {
        let task = self.get_task(task_id)?;
        let sessions = self.sessions_of(task_id)?;
        let mut turns = Vec::new();
        let mut items = Vec::new();
        let mut usage = Vec::new();
        for s in &sessions {
            let mut st = self.conn.prepare(&format!("{TURN_SELECT} WHERE session_id=?1 ORDER BY ordinal"))?;
            turns.extend(st.query_map([&s.id], turn_from_row)?.collect::<std::result::Result<Vec<_>, _>>()?);
            let mut si = self.conn.prepare(
                "SELECT id,session_id,turn_id,seq,kind,payload,created_at FROM turn_items WHERE session_id=?1 ORDER BY seq",
            )?;
            items.extend(si.query_map([&s.id], item_from_row)?.collect::<std::result::Result<Vec<_>, _>>()?);
            let mut su = self.conn.prepare(&format!("SELECT {USAGE_COLS} FROM turn_usage u JOIN turns t ON t.id=u.turn_id WHERE t.session_id=?1"))?;
            usage.extend(su.query_map([&s.id], |r| usage_at(r, 0))?.collect::<std::result::Result<Vec<_>, _>>()?.into_iter().flatten());
        }
        let source = self.meta_get(&format!("task_source:{task_id}"))?
            .and_then(|v| serde_json::from_str(&v).ok());
        let fork = self.task_fork_get(task_id)?;
        let workspace_fallback = sessions
            .last()
            .and_then(|s| self.get_session_workspace_fallback(&s.id).ok().flatten());
        let security_policy = self.task_security_policy_get(task_id)?;
        Ok(TaskDetail {
            source,
            fork,
            workspace_fallback,
            security_policy,
            live_progress: None,
            live_plan: None,
            pending_approvals: Vec::new(),
            task,
            sessions,
            turns,
            items,
            usage,
        })
    }

    /// 读取单任务安全策略覆盖（`read_only` / `supervised` / `auto` / `full_access`；未设置返回 `None`）。
    pub fn task_security_policy_get(&self, task_id: &str) -> Result<Option<String>> {
        let raw = self.meta_get(&format!("task_policy:{task_id}"))?;
        Ok(match raw.as_deref().map(str::trim) {
            Some("read_only") => Some("read_only".into()),
            Some("supervised") => Some("supervised".into()),
            Some("auto") => Some("auto".into()),
            Some("full_access") => Some("full_access".into()),
            _ => None,
        })
    }

    /// 设置或清除单任务安全策略覆盖（仅本机 `meta`，不改动同步协议与 Hub Schema）。
    pub fn task_security_policy_set(&mut self, task_id: &str, policy: Option<&str>) -> Result<Option<String>> {
        let key = format!("task_policy:{task_id}");
        let normalized = match policy.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(p @ ("read_only" | "supervised" | "auto" | "full_access")) => Some(p),
            Some(other) => return Err(StoreError::Invalid(format!("不支持的安全策略：{other}"))),
        };
        self.meta_set(&key, normalized)?;
        Ok(normalized.map(str::to_string))
    }

    pub fn rename_task(&mut self, id: &str, title: &str, source: TitleSource) -> Result<Task> {
        let title = title.trim();
        if title.is_empty() {
            return Err(StoreError::Invalid("标题不能为空".into()));
        }
        // 自动标题不覆盖用户手改标题
        let guard = if source == TitleSource::Auto { " AND title_source='auto'" } else { "" };
        self.update_task(id, &format!("title=?2, title_source='{}'", source.as_str()), guard, title)
    }

    /// 开了核验的任务在得出结论之前不能标为完成，任何路径都会改为待处理。
    pub fn set_task_status(&mut self, id: &str, status: TaskStatus) -> Result<Task> {
        let status = if status == TaskStatus::Done && self.acceptance_blocks_done(id)? { TaskStatus::Attention } else { status };
        self.update_task(id, "status=?2", "", status.as_str())
    }

    pub fn set_task_pinned(&mut self, id: &str, pinned: bool) -> Result<Task> {
        self.update_task(id, "pinned=?2", "", if pinned { "1" } else { "0" })
    }

    pub fn set_task_archived(&mut self, id: &str, archived: bool) -> Result<Task> {
        if archived {
            self.bot_archive(id)?;
            let v = now_ms().to_string();
            self.update_task(id, "archived_at=CAST(?2 AS INTEGER)", "", &v)
        } else {
            // 取消归档时刷新最近活跃时间，避免刚恢复的会话被自动归档立刻再次收走
            self.update_task(id, "archived_at=NULL, last_activity_at=?1", "", "")
        }
    }

    /// 设置任务最近活跃时间戳（毫秒）。
    pub fn set_task_last_activity_at(&mut self, id: &str, ts_ms: i64) -> Result<Task> {
        self.update_task(id, "last_activity_at=CAST(?2 AS INTEGER)", "", &ts_ms.to_string())
    }

    fn update_task(&mut self, id: &str, set: &str, guard: &str, value: &str) -> Result<Task> {
        let tx = self.conn.transaction()?;
        let now = now_ms();
        let n = tx.execute(
            &format!("UPDATE tasks SET {set}, updated_at=?1, rev=rev+1 WHERE id=?3 AND deleted_at IS NULL{guard}"),
            params![now, value, id],
        )?;
        if n > 0 {
            let (rev, scratch): (i64, bool) =
                tx.query_row("SELECT rev, scratch FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if !scratch {
                log_change(&tx, "task", id, "upsert", rev, &self.device_id)?;
            }
        }
        tx.commit()?;
        self.get_task(id)
    }

    /// 彻底删除任务（临时会话关闭即净场，用量一并删除）；非临时任务写墓碑并同步删除，用量去标识后保留。
    pub fn delete_task(&mut self, id: &str) -> Result<()> {
        let task = self.get_task(id)?;
        self.ensure_local_exec(id)?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM meta WHERE key IN (?1,?2,?3)",
            [format!("task_source:{id}"), format!("task_fork:{id}"), format!("hub_dispatch:{id}")],
        )?;
        tx.execute("DELETE FROM task_jobs WHERE task_id=?1", [id])?;
        // 项目任务只打删除标记，外键级联不会触发，附属的本机记录在此显式清理
        tx.execute("DELETE FROM race_entries WHERE task_id=?1", [id])?;
        tx.execute("DELETE FROM task_side_chats WHERE task_id=?1", [id])?;
        tx.execute("DELETE FROM relay_chains WHERE task_id=?1", [id])?;
        for t in ["acceptance_events", "acceptance_items", "task_acceptance"] {
            tx.execute(&format!("DELETE FROM {t} WHERE task_id=?1"), [id])?;
        }
        if task.scratch {
            tx.execute("DELETE FROM usage_runs WHERE task_id=?1", [id])?;
            tx.execute(
                "DELETE FROM turn_items WHERE session_id IN (SELECT id FROM sessions WHERE task_id=?1)",
                [id],
            )?;
            tx.execute("DELETE FROM turns WHERE session_id IN (SELECT id FROM sessions WHERE task_id=?1)", [id])?;
            tx.execute("DELETE FROM sessions WHERE task_id=?1", [id])?;
            tx.execute("DELETE FROM tasks WHERE id=?1", [id])?;
        } else {
            let now = now_ms();
            usage::forget_task(&tx, id)?;
            tx.execute("UPDATE tasks SET deleted_at=?1, updated_at=?1, rev=rev+1 WHERE id=?2", params![now, id])?;
            log_change(&tx, "task", id, "delete", task.rev + 1, &self.device_id)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn ensure_local_exec(&self, id: &str) -> Result<()> {
        if self.foreign_exec_device(id)?.is_some() {
            return Err(StoreError::Invalid("该任务在其他设备上执行，本机只同步状态；请到执行设备操作".into()));
        }
        Ok(())
    }

    pub fn is_task_busy(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s LEFT JOIN turns t ON t.session_id=s.id
             WHERE s.task_id=?1 AND s.deleted_at IS NULL
               AND (s.status IN ('running','waiting_input') OR t.status IN ('queued','running','waiting_input')))",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn ensure_task_idle(&self, id: &str) -> Result<()> {
        if self.is_task_busy(id)? {
            return Err(StoreError::Invalid("请等待回合结束再转正".into()));
        }
        Ok(())
    }

    /// 临时会话“转正”：之后的写入开始进入同步日志，并补记当前快照。
    pub fn promote_scratch(&mut self, id: &str, project_id: Option<&str>, cwd: &str) -> Result<Task> {
        self.ensure_task_idle(id)?;
        let next_space = match project_id {
            Some(pid) => Some(self.get_project(pid)?.project.space_id),
            None => None,
        };
        let tx = self.conn.transaction()?;
        let now = now_ms();
        if tx.execute(
            "UPDATE tasks SET scratch=0, project_id=COALESCE(?3, project_id), space_id=COALESCE(?4, space_id), updated_at=?1, rev=rev+1 WHERE id=?2 AND scratch=1 AND deleted_at IS NULL",
            params![now, id, project_id, next_space],
        )? != 1 {
            return Err(StoreError::Invalid("只能转换临时任务".into()));
        }
        tx.execute(
            "UPDATE sessions SET workspace_mode='in_place', cwd=?1, engine_thread_id=NULL, updated_at=?2, rev=rev+1
             WHERE task_id=?3 AND workspace_mode='scratch_dir'",
            params![cwd, now, id],
        )?;
        let rev: i64 = tx.query_row("SELECT rev FROM tasks WHERE id=?1", [id], |r| r.get(0))?;
        log_change(&tx, "task", id, "upsert", rev, &self.device_id)?;
        let sessions: Vec<(String, i64)> = {
            let mut st = tx.prepare("SELECT id, rev FROM sessions WHERE task_id=?1")?;
            st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?
        };
        for (sid, srev) in sessions {
            log_change(&tx, "session", &sid, "upsert", srev, &self.device_id)?;
            let turns: Vec<(String, i64)> = {
                let mut st = tx.prepare("SELECT id, rev FROM turns WHERE session_id=?1")?;
                st.query_map([&sid], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?
            };
            for (tid, trev) in turns {
                log_change(&tx, "turn", &tid, "upsert", trev, &self.device_id)?;
            }
            let items: Vec<String> = {
                let mut st = tx.prepare("SELECT id FROM turn_items WHERE session_id=?1 ORDER BY seq")?;
                st.query_map([&sid], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
            };
            for iid in items {
                log_change(&tx, "turn_item", &iid, "insert", 1, &self.device_id)?;
            }
        }
        let task = tx.query_row(&format!("{TASK_SELECT} WHERE id=?1"), [id], task_from_row)?;
        tx.commit()?;
        Ok(task)
    }

    // ---------------------------------------------------------------- sessions

    pub fn get_session(&self, id: &str) -> Result<Session> {
        self.conn
            .query_row(&format!("{SESSION_SELECT} WHERE id=?1"), [id], session_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("session {id}")))
    }

    pub fn sessions_of(&self, task_id: &str) -> Result<Vec<Session>> {
        let mut st = self
            .conn
            .prepare(&format!("{SESSION_SELECT} WHERE task_id=?1 AND deleted_at IS NULL ORDER BY created_at, id"))?;
        let rows = st.query_map([task_id], session_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 任务当前（最新）会话。
    pub fn current_session(&self, task_id: &str) -> Result<Session> {
        self.sessions_of(task_id)?
            .pop()
            .ok_or_else(|| StoreError::NotFound(format!("session of task {task_id}")))
    }

    /// 切换任务执行 Agent：保留当前工作区（目录、分支与基线），新建一条归属新 Agent 的会话。
    pub fn add_session_for_agent(&mut self, task_id: &str, engine: &str) -> Result<Session> {
        let engine = engine.trim();
        if !valid_engine_id(engine) {
            return Err(StoreError::Invalid(format!("非法的 Agent ID：{engine}")));
        }
        self.ensure_local_exec(task_id)?;
        let prev = self.current_session(task_id)?;
        let task = self.get_task(task_id)?;
        let tx = self.conn.transaction()?;
        let now = now_ms();
        let session_id = new_id();
        tx.execute(
            "INSERT INTO sessions(id,task_id,engine,exec_device,workspace_mode,cwd,branch,base_commit,status,created_at,updated_at,origin_device)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'idle',?9,?9,?4)",
            params![
                session_id,
                task_id,
                engine,
                self.device_id,
                if prev.workspace_mode == WorkspaceMode::RemoteBot { "worktree" } else { prev.workspace_mode.as_str() },
                prev.cwd,
                prev.branch,
                prev.base_commit,
                now,
            ],
        )?;
        if !task.scratch {
            log_change(&tx, "session", &session_id, "upsert", 1, &self.device_id)?;
        }
        tx.commit()?;
        self.get_session(&session_id)
    }

    pub fn set_session_workspace(
        &mut self,
        id: &str,
        cwd: &str,
        branch: Option<&str>,
        base_commit: Option<&str>,
    ) -> Result<Session> {
        self.update_session(id, |tx, now| {
            tx.execute(
                "UPDATE sessions SET cwd=?1, branch=?2, base_commit=?3, updated_at=?4, rev=rev+1 WHERE id=?5",
                params![cwd, branch, base_commit, now, id],
            )
        })
    }

    /// 原子更新会话工作区模式与目录/分支/基线（用于独立工作区自动降级为直接改原目录等场景）。
    pub fn set_session_workspace_with_mode(
        &mut self,
        id: &str,
        mode: WorkspaceMode,
        cwd: &str,
        branch: Option<&str>,
        base_commit: Option<&str>,
    ) -> Result<Session> {
        self.update_session(id, |tx, now| {
            tx.execute(
                "UPDATE sessions SET workspace_mode=?1, cwd=?2, branch=?3, base_commit=?4, updated_at=?5, rev=rev+1 WHERE id=?6",
                params![mode.as_str(), cwd, branch, base_commit, now, id],
            )
        })
    }

    /// 持久化会话的工作区自动降级说明（仅本机 `meta` 表，不进入同步日志）。
    pub fn set_session_workspace_fallback(
        &mut self,
        session_id: &str,
        info: Option<&WorkspaceFallbackInfo>,
    ) -> Result<()> {
        let key = format!("workspace_fallback:{session_id}");
        match info {
            Some(v) => self.meta_set(&key, Some(&serde_json::to_string(v)?)),
            None => self.meta_set(&key, None),
        }
    }

    pub fn get_session_workspace_fallback(&self, session_id: &str) -> Result<Option<WorkspaceFallbackInfo>> {
        let key = format!("workspace_fallback:{session_id}");
        Ok(self.meta_get(&key)?.and_then(|v| serde_json::from_str(&v).ok()))
    }

    pub fn set_session_branch(&mut self, id: &str, branch: Option<&str>) -> Result<Session> {
        self.update_session(id, |tx, now| {
            tx.execute(
                "UPDATE sessions SET branch=?1, updated_at=?2, rev=rev+1 WHERE id=?3",
                params![branch, now, id],
            )
        })
    }

    pub fn set_session_thread(&mut self, id: &str, thread_id: &str) -> Result<Session> {
        self.update_session(id, |tx, now| {
            tx.execute(
                "UPDATE sessions SET engine_thread_id=?1, updated_at=?2, rev=rev+1 WHERE id=?3",
                params![thread_id, now, id],
            )
        })
    }

    pub fn set_session_status(&mut self, id: &str, status: SessionStatus) -> Result<Session> {
        self.update_session(id, |tx, now| {
            tx.execute(
                "UPDATE sessions SET status=?1, updated_at=?2, rev=rev+1 WHERE id=?3",
                params![status.as_str(), now, id],
            )
        })
    }

    fn update_session(
        &mut self,
        id: &str,
        f: impl FnOnce(&Transaction, i64) -> rusqlite::Result<usize>,
    ) -> Result<Session> {
        let tx = self.conn.transaction()?;
        let ctx = session_ctx(&tx, id)?;
        let n = f(&tx, now_ms())?;
        if n > 0 && !ctx.scratch {
            let rev: i64 = tx.query_row("SELECT rev FROM sessions WHERE id=?1", [id], |r| r.get(0))?;
            log_change(&tx, "session", id, "upsert", rev, &self.device_id)?;
        }
        tx.commit()?;
        self.get_session(id)
    }

    // ---------------------------------------------------------------- turns & items

    /// 开启新回合（序号 = 会话内最大序号 + 1）。
    pub fn start_turn(&mut self, session_id: &str, intent: TurnIntent, prompt: &str) -> Result<Turn> {
        let tx = self.conn.transaction()?;
        let ctx = session_ctx(&tx, session_id)?;
        let now = now_ms();
        let ordinal: i64 = tx.query_row(
            "SELECT COALESCE(MAX(ordinal),0)+1 FROM turns WHERE session_id=?1",
            [session_id],
            |r| r.get(0),
        )?;
        let id = new_id();
        tx.execute(
            "INSERT INTO turns(id,session_id,ordinal,intent,status,prompt,started_at,created_at,updated_at,origin_device)
             VALUES (?1,?2,?3,?4,'running',?5,?6,?6,?6,?7)",
            params![id, session_id, ordinal, intent.as_str(), prompt, now, self.device_id],
        )?;
        if let Err(e) = usage::ensure_turn_run(&tx, &id) {
            eprintln!("用量台账写入失败：{e}");
        }
        tx.execute(
            "UPDATE tasks SET last_activity_at=?1, status='active', updated_at=?1, rev=rev+1 WHERE id=?2",
            params![now, ctx.task_id],
        )?;
        if !ctx.scratch {
            log_change(&tx, "turn", &id, "upsert", 1, &self.device_id)?;
            let rev: i64 = tx.query_row("SELECT rev FROM tasks WHERE id=?1", [&ctx.task_id], |r| r.get(0))?;
            log_change(&tx, "task", &ctx.task_id, "upsert", rev, &self.device_id)?;
        }
        tx.commit()?;
        self.get_turn(&id)
    }

    pub fn get_turn(&self, id: &str) -> Result<Turn> {
        self.conn
            .query_row(&format!("{TURN_SELECT} WHERE id=?1"), [id], turn_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("turn {id}")))
    }

    pub fn set_turn_engine_id(&mut self, id: &str, engine_turn_id: &str) -> Result<Turn> {
        self.update_turn(id, |tx, now| {
            tx.execute(
                "UPDATE turns SET engine_turn_id=?1, updated_at=?2, rev=rev+1 WHERE id=?3",
                params![engine_turn_id, now, id],
            )
        })
    }

    /// 结束回合（完成 / 失败 / 中断）。
    pub fn finish_turn(
        &mut self,
        id: &str,
        status: TurnStatus,
        failure: Option<(&str, &str)>,
    ) -> Result<Turn> {
        self.finish_turn_at(id, status, failure, None)
    }

    /// 结束回合并可指定冻结的结束时间戳（如点击终止时冻结计时），自动约束 `ended_at >= started_at`。
    /// 已是终态的回合保持不变，返回现有记录。
    pub fn finish_turn_at(
        &mut self,
        id: &str,
        status: TurnStatus,
        failure: Option<(&str, &str)>,
        ended_at: Option<i64>,
    ) -> Result<Turn> {
        match self.settle_turn_at(id, status, failure, ended_at)? {
            Some(t) => Ok(t),
            None => self.get_turn(id),
        }
    }

    /// 只允许从未结束更新到终态：回合已经结束时不写入并返回 `None`，调用方据此不再发事件，
    /// 避免迟到的结果覆盖先前的失败原因。
    pub fn settle_turn_at(
        &mut self,
        id: &str,
        status: TurnStatus,
        failure: Option<(&str, &str)>,
        ended_at: Option<i64>,
    ) -> Result<Option<Turn>> {
        let (fk, fm) = failure.map(|(k, m)| (Some(k), Some(m))).unwrap_or((None, None));
        let mut hit = false;
        let turn = self.update_turn(id, |tx, now| {
            let effective_end = match ended_at {
                Some(ts) => ts.min(now),
                None => now,
            };
            tx.execute(
                "UPDATE turns
                 SET status=?1, failure_kind=?2, failure_message=?3,
                     ended_at=CASE WHEN started_at IS NOT NULL AND ?4 < started_at THEN started_at ELSE ?4 END,
                     updated_at=?5, rev=rev+1
                 WHERE id=?6 AND status IN ('queued','running','waiting_input')",
                params![status.as_str(), fk, fm, effective_end, now, id],
            )
            .inspect(|n| {
                hit = *n > 0;
                usage::settle_runs(tx);
            })
        })?;
        Ok(hit.then_some(turn))
    }

    /// 本机还没有结束的回合：(任务, 会话, 回合)。
    pub fn unfinished_local_turns(&self) -> Result<Vec<(String, String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT s.task_id, s.id, t.id FROM turns t JOIN sessions s ON s.id=t.session_id
             WHERE t.status IN ('queued','running','waiting_input') AND s.exec_device=?1 AND s.engine NOT LIKE 'bot:%' ORDER BY t.created_at",
        )?;
        let rows = st.query_map([&self.device_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 原子收敛某任务为「已停止」：同事务结算该任务下全部未结束回合、活跃会话、运行中作业与任务主状态，
    /// 从根本上杜绝任务表已停但回合/会话仍处于 running 的状态分裂。已完成的任务保持「已完成」。
    pub fn converge_task_stopped(
        &mut self,
        task_id: &str,
        ended_at: Option<i64>,
        failure: Option<(&str, &str)>,
    ) -> Result<(Task, Vec<Session>, Vec<Turn>)> {
        let (fk, fm) = failure.map(|(k, m)| (Some(k), Some(m))).unwrap_or((None, None));
        let (settled_session_ids, settled_turn_ids) = {
            let tx = self.conn.transaction()?;
            let scratch: bool = tx
                .query_row("SELECT scratch FROM tasks WHERE id=?1 AND deleted_at IS NULL", [task_id], |r| r.get(0))
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("task {task_id}")))?;
            let now = now_ms();
            let effective_end = ended_at.map(|ts| ts.min(now)).unwrap_or(now);

            let turn_rows: Vec<(String, i64)> = {
                let mut st = tx.prepare(
                    "UPDATE turns
                     SET status='interrupted',
                         failure_kind=COALESCE(?1, failure_kind),
                         failure_message=COALESCE(?2, failure_message),
                         ended_at=CASE WHEN started_at IS NOT NULL AND ?3 < started_at THEN started_at ELSE ?3 END,
                         updated_at=?4, rev=rev+1
                     WHERE session_id IN (SELECT id FROM sessions WHERE task_id=?5 AND deleted_at IS NULL)
                       AND status IN ('queued','running','waiting_input')
                     RETURNING id, rev",
                )?;
                st.query_map(params![fk, fm, effective_end, now, task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<_, _>>()?
            };
            let mut turn_ids = Vec::with_capacity(turn_rows.len());
            for (tid, rev) in turn_rows {
                if !scratch {
                    log_change(&tx, "turn", &tid, "upsert", rev, &self.device_id)?;
                }
                turn_ids.push(tid);
            }

            // 补齐已终态但缺失 ended_at 的历史异常回合
            let fix_end_rows: Vec<(String, i64)> = {
                let mut st = tx.prepare(
                    "UPDATE turns
                     SET ended_at=COALESCE(updated_at, started_at, ?1), updated_at=?1, rev=rev+1
                     WHERE session_id IN (SELECT id FROM sessions WHERE task_id=?2 AND deleted_at IS NULL)
                       AND status IN ('completed','failed','interrupted')
                       AND ended_at IS NULL
                     RETURNING id, rev",
                )?;
                st.query_map(params![effective_end, task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<_, _>>()?
            };
            for (tid, rev) in fix_end_rows {
                if !scratch {
                    log_change(&tx, "turn", &tid, "upsert", rev, &self.device_id)?;
                }
                if !turn_ids.contains(&tid) {
                    turn_ids.push(tid);
                }
            }

            usage::settle_runs(&tx);
            let sess_rows: Vec<(String, i64)> = {
                let mut st = tx.prepare(
                    "UPDATE sessions
                     SET status='idle', updated_at=?1, rev=rev+1
                     WHERE task_id=?2 AND deleted_at IS NULL AND status IN ('running','waiting_input')
                     RETURNING id, rev",
                )?;
                st.query_map(params![now, task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<_, _>>()?
            };
            let mut sess_ids = Vec::with_capacity(sess_rows.len());
            for (sid, rev) in sess_rows {
                if !scratch {
                    log_change(&tx, "session", &sid, "upsert", rev, &self.device_id)?;
                }
                sess_ids.push(sid);
            }

            let task_rows: Vec<i64> = {
                let mut st = tx.prepare(
                    "UPDATE tasks
                     SET status='stopped', updated_at=?1, rev=rev+1
                     WHERE id=?2 AND deleted_at IS NULL AND status NOT IN ('stopped','done')
                     RETURNING rev",
                )?;
                st.query_map(params![now, task_id], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?
            };
            for rev in task_rows {
                if !scratch {
                    log_change(&tx, "task", task_id, "upsert", rev, &self.device_id)?;
                }
            }

            tx.execute(
                "UPDATE task_jobs SET status='stopped', ended_at=?1 WHERE task_id=?2 AND status='running'",
                params![effective_end, task_id],
            )?;
            tx.commit()?;
            (sess_ids, turn_ids)
        };

        let task = self.get_task(task_id)?;
        let mut sessions = Vec::with_capacity(settled_session_ids.len());
        for sid in settled_session_ids {
            if let Ok(s) = self.get_session(&sid) {
                sessions.push(s);
            }
        }
        let mut turns = Vec::with_capacity(settled_turn_ids.len());
        for tid in settled_turn_ids {
            if let Ok(t) = self.get_turn(&tid) {
                turns.push(t);
            }
        }
        Ok((task, sessions, turns))
    }
    fn update_turn(&mut self, id: &str, f: impl FnOnce(&Transaction, i64) -> rusqlite::Result<usize>) -> Result<Turn> {
        let tx = self.conn.transaction()?;
        let session_id: String = tx
            .query_row("SELECT session_id FROM turns WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("turn {id}")))?;
        let ctx = session_ctx(&tx, &session_id)?;
        let n = f(&tx, now_ms())?;
        if n > 0 && !ctx.scratch {
            let rev: i64 = tx.query_row("SELECT rev FROM turns WHERE id=?1", [id], |r| r.get(0))?;
            log_change(&tx, "turn", id, "upsert", rev, &self.device_id)?;
        }
        tx.commit()?;
        self.get_turn(id)
    }

    /// 追加步骤条目。`engine_item_id` 相同的条目幂等（重复完成通知不重复落库），返回 `None`。
    pub fn append_item(
        &mut self,
        turn_id: &str,
        kind: ItemKind,
        engine_item_id: Option<&str>,
        payload: &serde_json::Value,
    ) -> Result<Option<TurnItem>> {
        let tx = self.conn.transaction()?;
        let session_id: String = tx
            .query_row("SELECT session_id FROM turns WHERE id=?1", [turn_id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("turn {turn_id}")))?;
        let ctx = session_ctx(&tx, &session_id)?;
        if let Some(eid) = engine_item_id {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM turn_items WHERE session_id=?1 AND engine_item_id=?2)",
                params![session_id, eid],
                |r| r.get(0),
            )?;
            if exists {
                return Ok(None);
            }
        }
        let seq: i64 = tx.query_row(
            "UPDATE sessions SET item_seq=item_seq+1 WHERE id=?1 RETURNING item_seq",
            [&session_id],
            |r| r.get(0),
        )?;
        let id = new_id();
        let now = now_ms();
        tx.execute(
            "INSERT INTO turn_items(id,session_id,turn_id,seq,kind,engine_item_id,payload,created_at,origin_device)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![id, session_id, turn_id, seq, kind.as_str(), engine_item_id, serde_json::to_string(payload)?, now, self.device_id],
        )?;
        tx.execute("UPDATE tasks SET last_activity_at=?1 WHERE id=?2", params![now, ctx.task_id])?;
        if !ctx.scratch {
            log_change(&tx, "turn_item", &id, "insert", 1, &self.device_id)?;
        }
        tx.commit()?;
        Ok(Some(TurnItem {
            id,
            session_id,
            turn_id: turn_id.to_string(),
            seq,
            kind,
            payload: payload.clone(),
            created_at: now,
        }))
    }

    // ---------------------------------------------------------------- sync

    /// 读取指定团队空间持久化的 Hub SSE/事件游标（存于 `sync_peers`）。
    pub fn hub_cursor_get(&self, space_id: &str) -> Result<Option<i64>> {
        let key = format!("hub:{space_id}");
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT pull_cursor FROM sync_peers WHERE id=?1 AND kind='hub'",
                [&key],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.and_then(|s| s.trim().parse::<i64>().ok()))
    }

    /// 持久化指定团队空间的 Hub 事件游标。
    pub fn hub_cursor_set(&mut self, space_id: &str, hub_url: &str, seq: i64) -> Result<()> {
        let key = format!("hub:{space_id}");
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO sync_peers(id,kind,target,push_cursor,pull_cursor,updated_at)
             VALUES (?1,'hub',?2,0,?3,?4)
             ON CONFLICT(id) DO UPDATE SET target=excluded.target, pull_cursor=excluded.pull_cursor, updated_at=excluded.updated_at",
            params![key, hub_url, seq.to_string(), now],
        )?;
        Ok(())
    }

    /// 清除指定团队空间的 Hub 事件游标（断开/退团/换号时重置）。
    pub fn hub_cursor_clear(&mut self, space_id: &str) -> Result<()> {
        let key = format!("hub:{space_id}");
        self.conn
            .execute("DELETE FROM sync_peers WHERE id=?1 AND kind='hub'", [&key])?;
        Ok(())
    }

    /// 读取本地增量变更（游标 `after_seq` 之后，至多 `limit` 条）。
    pub fn changes_since(&self, after_seq: i64, limit: i64) -> Result<Vec<Change>> {
        let mut st = self.conn.prepare(
            "SELECT seq,entity,entity_id,op,rev,device_id,changed_at FROM change_log WHERE seq>?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = st.query_map(params![after_seq, limit], |r| {
            Ok(Change {
                seq: r.get(0)?,
                entity: r.get(1)?,
                entity_id: r.get(2)?,
                op: r.get(3)?,
                rev: r.get(4)?,
                device_id: r.get(5)?,
                changed_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

// -------------------------------------------------------------------- helpers

/// 升级前备份最多保留的份数。
const MIGRATION_BACKUPS: usize = 2;

/// 旧版本数据库升级前先在同目录留一份完整备份 `<库名>.pre-v<旧版本>.bak`；备份失败则不升级。
fn backup_before_migrate(conn: &Connection, path: &Path) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Ok(());
    };
    if current == 0 || current >= migrations::MIGRATIONS.len() as i64 {
        return Ok(());
    }
    let fail = |e: String| StoreError::Invalid(format!("升级数据库前备份失败，数据未改动：{e}"));
    let dst = dir.join(format!("{name}.pre-v{current}.bak"));
    let tmp = dir.join(format!("{name}.pre-v{current}.bak.tmp"));
    let _ = std::fs::remove_file(&tmp);
    conn.execute("VACUUM INTO ?1", params![tmp.to_string_lossy()]).map_err(|e| fail(e.to_string()))?;
    let _ = std::fs::remove_file(&dst);
    std::fs::rename(&tmp, &dst).map_err(|e| fail(e.to_string()))?;

    let prefix = format!("{name}.pre-v");
    let mut old: Vec<(i64, std::path::PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| {
            let v = f.file_name().to_str()?.strip_prefix(&prefix)?.strip_suffix(".bak")?.parse().ok()?;
            Some((v, f.path()))
        })
        .collect();
    old.sort_by_key(|(v, _)| std::cmp::Reverse(*v));
    for (_, p) in old.into_iter().skip(MIGRATION_BACKUPS) {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let total = migrations::MIGRATIONS.len() as i64;
    if current > total {
        return Err(StoreError::Invalid(format!(
            "数据库版本 {current} 高于本程序支持的 {total}，请升级 DevPulse"
        )));
    }
    for (i, sql) in migrations::MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

/// 进程重启后，本机上次运行中或历史卡死的会话/回合/任务不可能还活着：全面清理结算，避免任务栏与详情页永远“运行中/无限计时”。
/// 只处理本机执行的会话（同步来的可能仍在其他设备运行），并写入 change_log 让其他设备一起收敛。
fn converge_after_restart(conn: &mut Connection, device_id: &str) -> Result<()> {
    const STEPS: [(&str, &str, &str); 6] = [
        // 1) 收敛全部未结束回合（含已标 stopped/done/archived 但回合残留 running/queued/waiting_input 的分裂脏数据）
        (
            "turn",
            "UPDATE turns SET status='interrupted', failure_kind='agent_crashed', failure_message='应用重启，回合已中止',
                 ended_at=CASE WHEN started_at IS NOT NULL AND ?1 < started_at THEN started_at ELSE ?1 END,
                 updated_at=?1, rev=rev+1
             WHERE status IN ('queued','running','waiting_input')
               AND session_id IN (SELECT id FROM sessions WHERE exec_device=?2 AND engine NOT LIKE 'bot:%') RETURNING id, rev",
            "SELECT k.scratch FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id WHERE t.id=?1",
        ),
        // 2) 补齐本机已终态但缺失 ended_at 的历史异常回合，防止计时器继续读秒
        (
            "turn",
            "UPDATE turns SET ended_at=COALESCE(updated_at, started_at, ?1), updated_at=?1, rev=rev+1
             WHERE status IN ('completed','failed','interrupted') AND ended_at IS NULL
               AND session_id IN (SELECT id FROM sessions WHERE exec_device=?2) RETURNING id, rev",
            "SELECT k.scratch FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id WHERE t.id=?1",
        ),
        // 3) 收敛全部本机未归位的 running/waiting_input 会话为 idle
        (
            "session",
            "UPDATE sessions SET status='idle', updated_at=?1, rev=rev+1
             WHERE status IN ('running','waiting_input') AND exec_device=?2 AND engine NOT LIKE 'bot:%' RETURNING id, rev",
            "SELECT k.scratch FROM sessions s JOIN tasks k ON k.id=s.task_id WHERE s.id=?1",
        ),
        // 4) 本次重启刚因崩溃中止回合的 active 任务收敛为 attention（提示用户关注/重试）
        (
            "task",
            "UPDATE tasks SET status='attention', updated_at=?1, rev=rev+1
             WHERE status='active' AND archived_at IS NULL AND deleted_at IS NULL AND id IN (
               SELECT s.task_id FROM sessions s JOIN turns t ON t.session_id=s.id
               WHERE t.failure_kind='agent_crashed' AND t.ended_at=?1 AND s.exec_device=?2) RETURNING id, rev",
            "SELECT scratch FROM tasks WHERE id=?1",
        ),
        // 5) 历史 0 回合卡死在 active 的本机任务（如准备/启动阶段崩溃），直接结算为 stopped，避免永久显示“正在工作/无限计时”
        (
            "task",
            "UPDATE tasks SET status='stopped', updated_at=?1, rev=rev+1
             WHERE status='active' AND deleted_at IS NULL
               AND EXISTS (SELECT 1 FROM sessions s WHERE s.task_id=tasks.id AND s.exec_device=?2 AND s.deleted_at IS NULL)
               AND NOT EXISTS (
                 SELECT 1 FROM sessions s JOIN turns t ON t.session_id=s.id
                 WHERE s.task_id=tasks.id AND s.deleted_at IS NULL
               ) RETURNING id, rev",
            "SELECT scratch FROM tasks WHERE id=?1",
        ),
        // 6) 历史孤儿 active 任务（本机所有回合均已终态，但任务主状态遗留 active）：按末回合真实结果对齐结算
        (
            "task",
            "UPDATE tasks
             SET status=CASE
                   WHEN (SELECT t.status FROM sessions s JOIN turns t ON t.session_id=s.id
                         WHERE s.task_id=tasks.id AND s.deleted_at IS NULL
                         ORDER BY s.created_at DESC, s.id DESC, t.ordinal DESC LIMIT 1) = 'completed'
                    AND NOT EXISTS (
                         SELECT 1 FROM sessions s JOIN turns t ON t.session_id=s.id JOIN turn_items i ON i.turn_id=t.id
                         WHERE s.task_id=tasks.id AND s.deleted_at IS NULL
                           AND t.id=(SELECT t2.id FROM sessions s2 JOIN turns t2 ON t2.session_id=s2.id
                                     WHERE s2.task_id=tasks.id AND s2.deleted_at IS NULL
                                     ORDER BY s2.created_at DESC, s2.id DESC, t2.ordinal DESC LIMIT 1)
                           AND i.kind='notice' AND json_extract(i.payload,'$.type')='phase'
                           AND json_extract(i.payload,'$.read_only')=1
                    ) THEN 'done'
                   WHEN (SELECT t.status FROM sessions s JOIN turns t ON t.session_id=s.id
                         WHERE s.task_id=tasks.id AND s.deleted_at IS NULL
                         ORDER BY s.created_at DESC, s.id DESC, t.ordinal DESC LIMIT 1) = 'interrupted'
                    AND NOT EXISTS (
                         SELECT 1 FROM sessions s JOIN turns t ON t.session_id=s.id JOIN turn_items i ON i.turn_id=t.id
                         WHERE s.task_id=tasks.id AND s.deleted_at IS NULL
                           AND t.id=(SELECT t2.id FROM sessions s2 JOIN turns t2 ON t2.session_id=s2.id
                                     WHERE s2.task_id=tasks.id AND s2.deleted_at IS NULL
                                     ORDER BY s2.created_at DESC, s2.id DESC, t2.ordinal DESC LIMIT 1)
                           AND i.kind='notice' AND json_extract(i.payload,'$.type')='guardrail_paused'
                    ) THEN 'stopped'
                   ELSE 'attention'
                 END,
                 updated_at=?1, rev=rev+1
             WHERE status='active' AND deleted_at IS NULL
               AND EXISTS (SELECT 1 FROM sessions s WHERE s.task_id=tasks.id AND s.exec_device=?2 AND s.deleted_at IS NULL)
               AND NOT EXISTS (
                 SELECT 1 FROM sessions s JOIN turns t ON t.session_id=s.id
                 WHERE s.task_id=tasks.id AND s.deleted_at IS NULL
                   AND t.status IN ('queued','running','waiting_input')
               ) RETURNING id, rev",
            "SELECT scratch FROM tasks WHERE id=?1",
        ),
    ];
    let tx = conn.transaction()?;
    let now = now_ms();
    for (entity, update, is_scratch) in STEPS {
        let rows: Vec<(String, i64)> = {
            let mut st = tx.prepare(update)?;
            st.query_map(params![now, device_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        for (id, rev) in rows {
            if !tx.query_row(is_scratch, [&id], |r| r.get::<_, bool>(0))? {
                log_change(&tx, entity, &id, "upsert", rev, device_id)?;
            }
        }
    }
    // 作业是上个进程的子进程，随应用退出而终止
    tx.execute("UPDATE task_jobs SET status='stopped', ended_at=?1 WHERE status='running'", [now])?;
    tx.commit()?;
    Ok(())
}

fn ensure_meta(conn: &Connection, key: &str, init: impl FnOnce() -> String) -> Result<String> {
    if let Some(v) = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get::<_, String>(0))
        .optional()?
    {
        return Ok(v);
    }
    let v = init();
    conn.execute("INSERT INTO meta(key,value) VALUES (?1,?2)", params![key, v])?;
    Ok(v)
}

pub(crate) fn log_change(tx: &Transaction, entity: &str, id: &str, op: &str, rev: i64, device: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO change_log(entity,entity_id,op,rev,device_id,changed_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![entity, id, op, rev, device, now_ms()],
    )?;
    // origin_device = 当前版本的写入设备，是 LWW 平局时的决胜键
    let table = match entity {
        "project" => "projects",
        "task" => "tasks",
        "session" => "sessions",
        "turn" => "turns",
        _ => return Ok(()),
    };
    tx.execute(&format!("UPDATE {table} SET origin_device=?1 WHERE id=?2"), params![device, id])?;
    Ok(())
}

fn session_ctx(tx: &Transaction, session_id: &str) -> Result<SessionCtx> {
    tx.query_row(
        "SELECT t.id, t.scratch FROM sessions s JOIN tasks t ON t.id=s.task_id WHERE s.id=?1",
        [session_id],
        |r| Ok(SessionCtx { task_id: r.get(0)?, scratch: r.get(1)? }),
    )
    .optional()?
    .ok_or_else(|| StoreError::NotFound(format!("session {session_id}")))
}

const USAGE_COLS: &str = "u.turn_id,u.model,u.effort,u.input,u.cached,u.output,u.reasoning,u.total,u.calls,u.last_context,u.peak_context,u.context_window,u.cache_write";

/// 从第 `at` 列起读取用量；左连接未命中时为空。
fn usage_at(r: &Row, at: usize) -> rusqlite::Result<Option<TurnUsage>> {
    let Some(turn_id) = r.get(at)? else { return Ok(None) };
    Ok(Some(TurnUsage {
        turn_id,
        model: r.get(at + 1)?,
        effort: r.get(at + 2)?,
        input: r.get(at + 3)?,
        cached: r.get(at + 4)?,
        output: r.get(at + 5)?,
        reasoning: r.get(at + 6)?,
        total: r.get(at + 7)?,
        calls: r.get(at + 8)?,
        last_context: r.get(at + 9)?,
        peak_context: r.get(at + 10)?,
        context_window: r.get(at + 11)?,
        cache_write: r.get(at + 12)?,
    }))
}

fn bad_enum(col: usize, v: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, format!("unknown enum {v}").into())
}

macro_rules! enum_col {
    ($row:expr, $idx:expr, $ty:ty) => {{
        let v: String = $row.get($idx)?;
        <$ty>::parse(&v).ok_or_else(|| bad_enum($idx, v))?
    }};
}

const SPACE_SELECT: &str = "SELECT id,kind,name,hub_url,team_id,created_at,updated_at,rev FROM spaces";

fn space_from_row(r: &Row) -> rusqlite::Result<Space> {
    Ok(Space {
        id: r.get(0)?,
        kind: enum_col!(r, 1, SpaceKind),
        name: r.get(2)?,
        hub_url: r.get(3)?,
        team_id: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
        rev: r.get(7)?,
    })
}

const PROJECT_SELECT: &str = "SELECT p.id,p.space_id,p.name,p.remote_url,p.hub_project_id,p.created_at,p.updated_at,p.rev,c.path,p.hub_slug,c.default_workspace_mode,c.worktree_preflight_json
  FROM projects p LEFT JOIN project_checkouts c ON c.project_id=p.id AND c.device_id=?1";

fn project_from_row(r: &Row) -> rusqlite::Result<ProjectView> {
    let local_path: Option<String> = r.get(8)?;
    let default_mode_raw: Option<String> = r.get(10)?;
    let preflight_raw: Option<String> = r.get(11)?;
    let default_workspace_mode = if local_path.is_some() {
        default_mode_raw
            .as_deref()
            .and_then(WorkspaceMode::parse)
            .or(Some(WorkspaceMode::Worktree))
    } else {
        None
    };
    let worktree_preflight = if local_path.is_some() {
        preflight_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<WorktreePreflight>(raw).ok())
    } else {
        None
    };
    Ok(ProjectView {
        project: Project {
            id: r.get(0)?,
            space_id: r.get(1)?,
            name: r.get(2)?,
            remote_url: r.get(3)?,
            hub_project_id: r.get(4)?,
            created_at: r.get(5)?,
            updated_at: r.get(6)?,
            rev: r.get(7)?,
            hub_slug: r.get(9)?,
        },
        local_path,
        default_workspace_mode,
        worktree_preflight,
        group_id: None,
        merged_ids: Vec::new(),
    })
}

const TASK_SELECT: &str = "SELECT id,space_id,project_id,title,title_source,status,scratch,pinned,archived_at,
  last_activity_at,created_at,updated_at,rev,origin_device FROM tasks";

fn task_from_row(r: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        space_id: r.get(1)?,
        project_id: r.get(2)?,
        title: r.get(3)?,
        title_source: enum_col!(r, 4, TitleSource),
        status: enum_col!(r, 5, TaskStatus),
        scratch: r.get(6)?,
        pinned: r.get(7)?,
        archived_at: r.get(8)?,
        last_activity_at: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        rev: r.get(12)?,
        origin_device: r.get(13)?,
    })
}

const SESSION_SELECT: &str = "SELECT id,task_id,engine,engine_thread_id,exec_device,workspace_mode,cwd,branch,
  base_commit,status,created_at,updated_at,rev FROM sessions";

fn session_from_row(r: &Row) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        task_id: r.get(1)?,
        engine: r.get(2)?,
        engine_thread_id: r.get(3)?,
        exec_device: r.get(4)?,
        workspace_mode: enum_col!(r, 5, WorkspaceMode),
        cwd: r.get(6)?,
        branch: r.get(7)?,
        base_commit: r.get(8)?,
        status: enum_col!(r, 9, SessionStatus),
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        rev: r.get(12)?,
    })
}

const TURN_SELECT: &str = "SELECT id,session_id,ordinal,intent,status,prompt,engine_turn_id,failure_kind,
  failure_message,started_at,ended_at,created_at,updated_at,rev FROM turns";

fn turn_from_row(r: &Row) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: r.get(0)?,
        session_id: r.get(1)?,
        ordinal: r.get(2)?,
        intent: enum_col!(r, 3, TurnIntent),
        status: enum_col!(r, 4, TurnStatus),
        prompt: r.get(5)?,
        engine_turn_id: r.get(6)?,
        failure_kind: r.get(7)?,
        failure_message: r.get(8)?,
        started_at: r.get(9)?,
        ended_at: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        rev: r.get(13)?,
    })
}

fn item_from_row(r: &Row) -> rusqlite::Result<TurnItem> {
    let payload: String = r.get(5)?;
    Ok(TurnItem {
        id: r.get(0)?,
        session_id: r.get(1)?,
        turn_id: r.get(2)?,
        seq: r.get(3)?,
        kind: enum_col!(r, 4, ItemKind),
        payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
        created_at: r.get(6)?,
    })
}

fn strip_win_verbatim(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest;
        }
    } else if let Some(rest) = s.strip_prefix("//?/") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest;
        }
    }
    s
}

fn rebase_path(raw: &str, old_dir: &Path, new_dir: &Path) -> Option<String> {
    let raw_clean = strip_win_verbatim(raw);
    let old_str = old_dir.to_string_lossy();
    let old_clean = Path::new(strip_win_verbatim(&old_str));
    let p = Path::new(raw_clean);
    if let Ok(rel) = p.strip_prefix(old_clean) {
        return Some(new_dir.join(rel).to_string_lossy().into_owned());
    }
    // 兼容斜杠风格差异（例如 Windows 混合 `/` 与 `\`）
    let norm_raw = raw_clean.replace('\\', "/");
    let norm_old = old_clean.to_string_lossy().replace('\\', "/");
    let norm_old = norm_old.trim_end_matches('/');
    if norm_raw == norm_old {
        return Some(new_dir.to_string_lossy().into_owned());
    }
    if let Some(rest) = norm_raw.strip_prefix(&format!("{norm_old}/")) {
        return Some(new_dir.join(rest).to_string_lossy().into_owned());
    }
    None
}

fn backfill_legacy_feishu_task_titles(conn: &mut Connection, device_id: &str) -> Result<()> {
    const BACKFILL_KEY: &str = "feishu_title_backfill_v1";
    let done: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [BACKFILL_KEY], |r| r.get(0))
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }
    let tx = conn.transaction()?;
    let now = now_ms();
    let tasks: Vec<(String, String, bool, i64)> = {
        let mut st = tx.prepare("SELECT id, title, scratch, rev FROM tasks WHERE deleted_at IS NULL")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    for (id, title, scratch, rev) in tasks {
        let src_key = format!("task_source:{id}");
        let existing_source: Option<TaskSource> = tx
            .query_row("SELECT value FROM meta WHERE key=?1", [&src_key], |r| r.get::<_, String>(0))
            .optional()?
            .and_then(|raw| serde_json::from_str(&raw).ok());
        let first_prompt: Option<String> = tx
            .query_row(
                "SELECT t.prompt FROM turns t JOIN sessions s ON s.id=t.session_id
                 WHERE s.task_id=?1 ORDER BY s.created_at ASC, t.ordinal ASC LIMIT 1",
                [&id],
                |r| r.get(0),
            )
            .optional()?;
        let prompt_src = first_prompt
            .as_deref()
            .and_then(crate::feishu::parse_legacy_feishu_prompt_source);
        let trimmed = title.trim();
        let has_feishu_prefix = trimmed.starts_with("[团队飞书]")
            || trimmed.starts_with("[飞书]")
            || trimmed.starts_with("[飞书提单]")
            || trimmed.starts_with("[飞书评论]")
            || trimmed.starts_with("[飞书@提及]")
            || trimmed.starts_with("【飞书提单】")
            || trimmed.starts_with("[团队飞书群")
            || trimmed.starts_with("[飞书群")
            || trimmed == "飞书派活任务";
        let is_feishu = existing_source.as_ref().is_some_and(|s| s.kind == "feishu")
            || has_feishu_prefix
            || prompt_src.is_some();
        if !is_feishu {
            continue;
        }
        let mut next_source = match existing_source.as_ref() {
            Some(s) if s.kind == "feishu" => s.clone(),
            _ => TaskSource::feishu(None, None),
        };
        if let Some((pname, pgroup)) = prompt_src {
            if next_source.name.as_deref().map(str::trim).unwrap_or("").is_empty() && pname.is_some() {
                next_source.name = pname;
            }
            if next_source.group.as_deref().map(str::trim).unwrap_or("").is_empty() && pgroup.is_some() {
                next_source.group = pgroup;
            }
        }
        if existing_source.as_ref() != Some(&next_source) {
            tx.execute(
                "INSERT INTO meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![src_key, serde_json::to_string(&next_source)?],
            )?;
        }
        if crate::feishu::title_needs_feishu_cleanup(&title) {
            let cleaned = crate::feishu::clean_legacy_feishu_task_title(&title, first_prompt.as_deref(), 48);
            if !cleaned.trim().is_empty() && cleaned != title {
                let next_rev = rev + 1;
                tx.execute(
                    "UPDATE tasks SET title=?1, updated_at=?2, rev=?3 WHERE id=?4",
                    params![cleaned, now, next_rev, id],
                )?;
                if !scratch {
                    log_change(&tx, "task", &id, "upsert", next_rev, device_id)?;
                }
            }
        }
    }
    tx.execute(
        "INSERT INTO meta(key,value) VALUES (?1,'1') ON CONFLICT(key) DO UPDATE SET value='1'",
        [BACKFILL_KEY],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests;
pub mod rooms;
