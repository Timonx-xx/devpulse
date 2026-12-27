//! Hub 两级共享知识库与按需环境分支快照（M4 + P0/P1）。
//!
//! 职责：
//! - 团队公共层（`scope='team', project_id='', env_key=''`）：全团队共享规范/SOP（管理员维护、全员只读）；
//! - 项目隔离层（`scope='project', project_id=<hub_project_id>`）：
//!   - `env_key=''`：跨环境共享层（`@feishu/*`、`@capsules/*`、跨环境 `manual`）或尚未启用环境映射项目的单份快照；
//!   - `env_key=<active_env>`：经管理员确认激活的环境分支快照（每环境唯一精确单分支，`mapping_version + expected_head` CAS 防倒退）；
//! - 统一内容去重池 `hub_kb_blobs`：现行词条与历史修订共同引用 `content_sha256`，配 1 小时孤儿 GC 与 30 天墓碑清理；
//! - 游标分页拉取（`GET /api/kb/entries`，单页 `<= 200`、默认不含正文）+ 批量按哈希拉正文（`POST /api/kb/blobs/batch`，`<= 50` 个哈希且 `<= 4 MiB`）；
//! - 严格权限边界（H4）：未加入 `private` 项目的团队 `admin` 亦不得读写/管理其知识库与环境映射（`403`）。

use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::sanitize::detect_secret_reason;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ApiError, ApiResult, Hub, bad, load_capsule, projects, require_admin};

pub const MIGRATION_KB_ENV_BLOBS_V1: &str = "kb_env_blobs_v1";

pub const HUB_KB_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_project_env_branches (
  project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  env_key           TEXT NOT NULL,
  label             TEXT NOT NULL,
  branch_name       TEXT NOT NULL,
  state             TEXT NOT NULL DEFAULT 'candidate' CHECK (state IN ('candidate','active')),
  is_default        INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  mapping_version   INTEGER NOT NULL DEFAULT 1,
  sync_seq          INTEGER NOT NULL DEFAULT 0,
  sort_order        INTEGER NOT NULL DEFAULT 0,
  head_commit       TEXT,
  head_commit_at    INTEGER,
  doc_count         INTEGER NOT NULL DEFAULT 0,
  last_synced_at    INTEGER,
  last_synced_by    TEXT,
  updated_at        INTEGER NOT NULL,
  PRIMARY KEY (project_id, env_key),
  UNIQUE (project_id, branch_name)
);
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
  env_key        TEXT NOT NULL DEFAULT '',
  source_branch  TEXT,
  path           TEXT NOT NULL,
  source_kind    TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
  title          TEXT NOT NULL,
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
CREATE INDEX IF NOT EXISTS idx_hub_kb_source_ref
  ON hub_kb_entries(project_id, source_ref) WHERE source_ref IS NOT NULL;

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
"#;

const MAX_KB_CONTENT_BYTES: usize = 512 * 1024;
const MAX_SYNC_BATCH: usize = 200;
const MAX_LIST_LIMIT: usize = 200;
const MAX_BLOB_BATCH_HASHES: usize = 50;
const MAX_BLOB_BATCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_REVISIONS_PER_ENTRY: i64 = 20;
const TOMBSTONE_TTL_MS: i64 = 30 * 86_400_000;
const ORPHAN_BLOB_GRACE_MS: i64 = 3_600_000;

const RESERVED_ENV_KEYS: &[&str] = &["_team", "_shared", "envs", "all", "default", "local"];

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}

fn table_has_column(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut st = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let found = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|name| name == col);
    Ok(found)
}

pub fn backup_path_for(db_path: &FsPath) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".bak-kb-env-v1");
    PathBuf::from(os)
}

/// 四步安全原子迁移（H1）：
/// 1. `wal_checkpoint(TRUNCATE)` + `VACUUM INTO '<db>.bak-kb-env-v1'`（文件型旧库迁移前强制一致性备份）；
/// 2. 显式 `PRAGMA foreign_keys = OFF` 防重建 `hub_kb_entries` 时 `ON DELETE CASCADE` 清零修订表；
/// 3. 单 `BEGIN IMMEDIATE` 事务将旧词条与旧修订正文统一抽入 `hub_kb_blobs`、重建两表、核对行数与 `PRAGMA foreign_key_check`；
/// 4. 无论成功或失败均恢复 `PRAGMA foreign_keys = ON`。
pub fn ensure_kb_migrations(conn: &mut Connection, db_path: &FsPath) -> Result<(), String> {
    let already_applied: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM hub_migrations WHERE name=?1)",
            [MIGRATION_KB_ENV_BLOBS_V1],
            |r| r.get(0),
        )
        .map_err(|e| format!("检查知识库迁移状态失败：{e}"))?;

    if already_applied {
        conn.execute_batch(HUB_KB_SCHEMA)
            .map_err(|e| format!("校验知识库新表结构失败：{e}"))?;
        return Ok(());
    }

    let has_legacy_entries = table_exists(conn, "hub_kb_entries")
        .map_err(|e| format!("检查旧知识库表失败：{e}"))?
        && table_has_column(conn, "hub_kb_entries", "content")
            .map_err(|e| format!("检查旧知识库列失败：{e}"))?;

    if !has_legacy_entries {
        // 全新库或已完成新结构：直接建新表并记录迁移标记
        conn.execute_batch(HUB_KB_SCHEMA)
            .map_err(|e| format!("初始化共享知识库表失败：{e}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO hub_migrations(name, applied_at) VALUES (?1, ?2)",
            params![MIGRATION_KB_ENV_BLOBS_V1, now_ms()],
        )
        .map_err(|e| format!("写入知识库迁移标记失败：{e}"))?;
        return Ok(());
    }

    // Step 1: 迁移前一致性备份（仅对真实文件数据库执行）
    let path_str = db_path.to_string_lossy();
    if path_str != ":memory:" && !path_str.is_empty() && db_path.exists() {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| format!("迁移前 WAL 检查点失败：{e}"))?;
        let bak = devpulse_core::store::prepare_long_fs_path(&backup_path_for(db_path));
        if bak.exists() {
            // 若备份已存在则校验可读，不可读直接拒绝迁移避免破坏原库
            let chk_conn = devpulse_core::store::open_sqlite_with_flags(
                &bak,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|e| format!("已有迁移备份不可读（{}）：{e}", bak.display()))?;
            let qc: String = chk_conn
                .query_row("PRAGMA quick_check", [], |r| r.get(0))
                .map_err(|e| format!("校验已有迁移备份失败：{e}"))?;
            if qc != "ok" {
                return Err(format!("已有迁移备份损坏（quick_check={qc}），已中止迁移"));
            }
        } else {
            let bak_str = bak.to_string_lossy().to_string();
            conn.execute("VACUUM INTO ?1", [&bak_str])
                .map_err(|e| format!("迁移前 VACUUM INTO 备份失败（{bak_str}）：{e}"))?;
        }
    }

    // Step 2: 显式关闭外键检查
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .map_err(|e| format!("迁移前关闭外键失败：{e}"))?;

    // Step 3: 单事务原子搬迁（确保退出前必恢复外键检查）
    let migrate_res = migrate_legacy_kb_in_tx(conn);

    // Step 4: 无论成功或失败，始终恢复外键检查
    let fk_restore = conn.execute_batch("PRAGMA foreign_keys = ON;");
    if let Err(e) = migrate_res {
        let _ = fk_restore;
        return Err(e);
    }
    fk_restore.map_err(|e| format!("迁移后恢复外键失败：{e}"))?;
    Ok(())
}

fn migrate_legacy_kb_in_tx(conn: &mut Connection) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("开启迁移写事务失败：{e}"))?;

    let now = now_ms();
    let old_entries_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM hub_kb_entries", [], |r| r.get(0))
        .map_err(|e| format!("统计旧词条数失败：{e}"))?;
    let has_revs = table_exists(&tx, "hub_kb_revisions").map_err(|e| format!("检查旧修订表失败：{e}"))?;
    let old_revisions_count: i64 = if has_revs {
        tx.query_row("SELECT COUNT(*) FROM hub_kb_revisions", [], |r| r.get(0))
            .map_err(|e| format!("统计旧修订数失败：{e}"))?
    } else {
        0
    };

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS hub_project_env_branches (
          project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
          env_key           TEXT NOT NULL,
          label             TEXT NOT NULL,
          branch_name       TEXT NOT NULL,
          state             TEXT NOT NULL DEFAULT 'candidate' CHECK (state IN ('candidate','active')),
          is_default        INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
          mapping_version   INTEGER NOT NULL DEFAULT 1,
          sync_seq          INTEGER NOT NULL DEFAULT 0,
          sort_order        INTEGER NOT NULL DEFAULT 0,
          head_commit       TEXT,
          head_commit_at    INTEGER,
          doc_count         INTEGER NOT NULL DEFAULT 0,
          last_synced_at    INTEGER,
          last_synced_by    TEXT,
          updated_at        INTEGER NOT NULL,
          PRIMARY KEY (project_id, env_key),
          UNIQUE (project_id, branch_name)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_hub_proj_envs_one_default
          ON hub_project_env_branches(project_id)
          WHERE state = 'active' AND is_default = 1;

        CREATE TABLE IF NOT EXISTS hub_kb_blobs (
          content_sha256 TEXT PRIMARY KEY,
          content        TEXT NOT NULL,
          byte_len       INTEGER NOT NULL,
          created_at     INTEGER NOT NULL
        );

        DROP TABLE IF EXISTS hub_kb_revisions_new;
        DROP TABLE IF EXISTS hub_kb_entries_new;

        CREATE TABLE hub_kb_entries_new (
          id             TEXT PRIMARY KEY,
          scope          TEXT NOT NULL CHECK (scope IN ('team','project')),
          project_id     TEXT NOT NULL DEFAULT '',
          env_key        TEXT NOT NULL DEFAULT '',
          source_branch  TEXT,
          path           TEXT NOT NULL,
          source_kind    TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
          title          TEXT NOT NULL,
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

        CREATE TABLE hub_kb_revisions_new (
          id             TEXT PRIMARY KEY,
          entry_id       TEXT NOT NULL REFERENCES hub_kb_entries(id) ON DELETE CASCADE,
          version        INTEGER NOT NULL,
          title          TEXT NOT NULL,
          content_sha256 TEXT NOT NULL REFERENCES hub_kb_blobs(content_sha256),
          updated_by     TEXT NOT NULL,
          created_at     INTEGER NOT NULL
        );
        "#,
    )
    .map_err(|e| format!("创建知识库迁移目标表失败：{e}"))?;

    // 1) 搬迁 hub_kb_entries（正文统一抽入 hub_kb_blobs；旧条目 env_key 统一为 '' 单快照兼容态）
    {
        let mut st = tx
            .prepare(
                "SELECT id, scope, project_id, path, source_kind, title, category, policy, tags_json,
                        content, content_sha256, git_commit, source_ref, source_url, version,
                        updated_by, created_at, updated_at, deleted_at
                 FROM hub_kb_entries",
            )
            .map_err(|e| format!("读取旧知识库词条失败：{e}"))?;
        let mut rows = st.query([]).map_err(|e| format!("遍历旧知识库词条失败：{e}"))?;
        let mut ins_blob = tx
            .prepare("INSERT OR IGNORE INTO hub_kb_blobs(content_sha256, content, byte_len, created_at) VALUES (?1,?2,?3,?4)")
            .map_err(|e| format!("准备写入 Blob 语句失败：{e}"))?;
        let mut ins_entry = tx
            .prepare(
                "INSERT INTO hub_kb_entries_new
                 (id, scope, project_id, env_key, source_branch, path, source_kind, title, category, policy,
                  is_milestone, covers_json, tags_json, content_sha256, git_commit, source_ref, source_url,
                  version, updated_by, created_at, updated_at, deleted_at)
                 VALUES (?1,?2,?3,'',NULL,?4,?5,?6,?7,?8,0,'[]',?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            )
            .map_err(|e| format!("准备写入新词条语句失败：{e}"))?;

        while let Some(r) = rows.next().map_err(|e| format!("读取旧词条行失败：{e}"))? {
            let id: String = r.get(0).map_err(|e| e.to_string())?;
            let scope: String = r.get(1).map_err(|e| e.to_string())?;
            let project_id: String = r.get(2).map_err(|e| e.to_string())?;
            let path: String = r.get(3).map_err(|e| e.to_string())?;
            let source_kind: String = r.get(4).map_err(|e| e.to_string())?;
            let title: String = r.get(5).map_err(|e| e.to_string())?;
            let raw_cat: String = r.get(6).map_err(|e| e.to_string())?;
            let raw_pol: String = r.get(7).map_err(|e| e.to_string())?;
            let tags_json: String = r.get(8).map_err(|e| e.to_string())?;
            let content: String = r.get(9).map_err(|e| e.to_string())?;
            let _old_sha: String = r.get(10).map_err(|e| e.to_string())?;
            let git_commit: Option<String> = r.get(11).map_err(|e| e.to_string())?;
            let source_ref: Option<String> = r.get(12).map_err(|e| e.to_string())?;
            let source_url: Option<String> = r.get(13).map_err(|e| e.to_string())?;
            let version: i64 = r.get(14).map_err(|e| e.to_string())?;
            let updated_by: String = r.get(15).map_err(|e| e.to_string())?;
            let created_at: i64 = r.get(16).map_err(|e| e.to_string())?;
            let updated_at: i64 = r.get(17).map_err(|e| e.to_string())?;
            let deleted_at: Option<i64> = r.get(18).map_err(|e| e.to_string())?;

            // 统一以真实 SHA-256 为主键，确保去重一致性且不因旧脏哈希冲突
            let sha = sha256_hex(&content);
            let cat = normalize_category(Some(&raw_cat));
            let pol = normalize_policy(Some(&raw_pol), &cat);

            ins_blob
                .execute(params![sha, content, content.len() as i64, created_at])
                .map_err(|e| format!("写入词条 Blob 失败：{e}"))?;
            ins_entry
                .execute(params![
                    id,
                    scope,
                    project_id,
                    path,
                    source_kind,
                    title,
                    cat,
                    pol,
                    tags_json,
                    sha,
                    git_commit,
                    source_ref,
                    source_url,
                    version,
                    updated_by,
                    created_at,
                    updated_at,
                    deleted_at
                ])
                .map_err(|e| format!("写入新词条失败：{e}"))?;
        }
    }

    // 2) 搬迁 hub_kb_revisions（旧修订正文同步抽入 hub_kb_blobs，绝不清零历史）
    if has_revs {
        let mut st = tx
            .prepare("SELECT id, entry_id, version, title, content, content_sha256, updated_by, created_at FROM hub_kb_revisions")
            .map_err(|e| format!("读取旧修订记录失败：{e}"))?;
        let mut rows = st.query([]).map_err(|e| format!("遍历旧修订记录失败：{e}"))?;
        let mut ins_blob = tx
            .prepare("INSERT OR IGNORE INTO hub_kb_blobs(content_sha256, content, byte_len, created_at) VALUES (?1,?2,?3,?4)")
            .map_err(|e| format!("准备写入修订 Blob 失败：{e}"))?;
        let mut ins_rev = tx
            .prepare(
                "INSERT INTO hub_kb_revisions_new(id, entry_id, version, title, content_sha256, updated_by, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
            )
            .map_err(|e| format!("准备写入新修订失败：{e}"))?;

        while let Some(r) = rows.next().map_err(|e| format!("读取旧修订行失败：{e}"))? {
            let id: String = r.get(0).map_err(|e| e.to_string())?;
            let entry_id: String = r.get(1).map_err(|e| e.to_string())?;
            let version: i64 = r.get(2).map_err(|e| e.to_string())?;
            let title: String = r.get(3).map_err(|e| e.to_string())?;
            let content: String = r.get(4).map_err(|e| e.to_string())?;
            let _old_sha: String = r.get(5).map_err(|e| e.to_string())?;
            let updated_by: String = r.get(6).map_err(|e| e.to_string())?;
            let created_at: i64 = r.get(7).map_err(|e| e.to_string())?;

            let sha = sha256_hex(&content);
            ins_blob
                .execute(params![sha, content, content.len() as i64, created_at])
                .map_err(|e| format!("写入修订 Blob 失败：{e}"))?;
            ins_rev
                .execute(params![id, entry_id, version, title, sha, updated_by, created_at])
                .map_err(|e| format!("写入新修订失败：{e}"))?;
        }
    }

    // 3) 行数严格核对
    let new_entries_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM hub_kb_entries_new", [], |r| r.get(0))
        .map_err(|e| format!("统计新词条数失败：{e}"))?;
    let new_revisions_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM hub_kb_revisions_new", [], |r| r.get(0))
        .map_err(|e| format!("统计新修订数失败：{e}"))?;
    if new_entries_count != old_entries_count || new_revisions_count != old_revisions_count {
        return Err(format!(
            "知识库迁移行数核对失败：entries {old_entries_count}->{new_entries_count}, revisions {old_revisions_count}->{new_revisions_count}"
        ));
    }

    // 4) 替换旧表并重建索引
    tx.execute_batch(
        r#"
        DROP TABLE IF EXISTS hub_kb_revisions;
        DROP TABLE IF EXISTS hub_kb_entries;
        ALTER TABLE hub_kb_entries_new RENAME TO hub_kb_entries;
        ALTER TABLE hub_kb_revisions_new RENAME TO hub_kb_revisions;
        CREATE INDEX IF NOT EXISTS idx_hub_kb_cursor
          ON hub_kb_entries(scope, project_id, env_key, updated_at DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_hub_kb_source_ref
          ON hub_kb_entries(project_id, source_ref) WHERE source_ref IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_hub_kb_rev_entry
          ON hub_kb_revisions(entry_id, version DESC);
        "#,
    )
    .map_err(|e| format!("替换知识库新表与重建索引失败：{e}"))?;

    // 5) 全库外键完整性检查（非空立即回滚）
    let mut fk_violations = Vec::new();
    {
        let mut st = tx
            .prepare("PRAGMA foreign_key_check")
            .map_err(|e| format!("执行外键完整性检查失败：{e}"))?;
        let mut rows = st.query([]).map_err(|e| format!("读取外键检查结果失败：{e}"))?;
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            let tbl: String = r.get(0).unwrap_or_default();
            let rowid: i64 = r.get(1).unwrap_or_default();
            let parent: String = r.get(2).unwrap_or_default();
            fk_violations.push(format!("{tbl}[rowid={rowid}]->{parent}"));
        }
    }
    if !fk_violations.is_empty() {
        return Err(format!(
            "迁移后外键完整性校验未通过（共 {} 条违例，示例：{}），已自动回滚",
            fk_violations.len(),
            fk_violations.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    tx.execute(
        "INSERT INTO hub_migrations(name, applied_at) VALUES (?1, ?2)",
        params![MIGRATION_KB_ENV_BLOBS_V1, now],
    )
    .map_err(|e| format!("写入知识库迁移完成标记失败：{e}"))?;

    tx.commit().map_err(|e| format!("提交知识库迁移事务失败：{e}"))?;
    Ok(())
}

/// 定时清理（M12）：
/// - 物理清理软删除满 30 天的墓碑条目（`LIMIT 200`）；
/// - 清理无任何词条与修订引用且创建满 1 小时的孤儿 Blob（`LIMIT 200`）。
pub fn prune_kb_and_blobs(db: &Connection, now: i64) -> rusqlite::Result<(usize, usize)> {
    let tomb_cutoff = now - TOMBSTONE_TTL_MS;
    let purged_entries = db.execute(
        "DELETE FROM hub_kb_entries
         WHERE id IN (
           SELECT id FROM hub_kb_entries
           WHERE deleted_at IS NOT NULL AND deleted_at < ?1
           LIMIT 200
         )",
        [tomb_cutoff],
    )?;
    let purged_blobs = gc_orphan_blobs(db, now - ORPHAN_BLOB_GRACE_MS, 200)?;
    Ok((purged_entries, purged_blobs))
}

/// 孤儿 Blob 分批回收：删除既不被 `hub_kb_entries` 也不被 `hub_kb_revisions` 引用且 `created_at < cutoff_ms` 的 Blob。
pub fn gc_orphan_blobs(db: &Connection, cutoff_ms: i64, limit: usize) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM hub_kb_blobs
         WHERE content_sha256 IN (
           SELECT b.content_sha256
           FROM hub_kb_blobs b
           WHERE b.created_at < ?1
             AND NOT EXISTS (SELECT 1 FROM hub_kb_entries e WHERE e.content_sha256 = b.content_sha256)
             AND NOT EXISTS (SELECT 1 FROM hub_kb_revisions r WHERE r.content_sha256 = b.content_sha256)
           LIMIT ?2
         )",
        params![cutoff_ms, limit as i64],
    )
}

// ---------------------------------------------------------------- 工具与校验函数

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// M2: `env_key` 仅允许小写字母开头 + 字母/数字/_/-（2~24 位），且拦截保留字。
pub fn validate_env_key(raw: &str) -> Result<String, ApiError> {
    let k = raw.trim().to_ascii_lowercase();
    if k.len() < 2 || k.len() > 24 {
        return Err(bad("环境标识 env_key 需为 2-24 位小写字母、数字、_ 或 -"));
    }
    let mut chars = k.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    if !first_ok || !rest_ok {
        return Err(bad("环境标识 env_key 须以小写字母开头，仅含小写字母、数字、_ 或 -"));
    }
    if RESERVED_ENV_KEYS.contains(&k.as_str()) {
        return Err(bad(&format!("环境标识 `{k}` 为系统保留字，请更换名称")));
    }
    Ok(k)
}

/// M1/M2: 精确单分支名校验（严禁通配符与危险字符）。
pub fn validate_branch_name(raw: &str) -> Result<String, ApiError> {
    let b = raw.trim();
    if b.is_empty() || b.len() > 128 {
        return Err(bad("分支名长度需为 1-128 个字符"));
    }
    if b.starts_with('/')
        || b.ends_with('/')
        || b.starts_with('.')
        || b.ends_with('.')
        || b.ends_with(".lock")
        || b.contains("..")
        || b.contains("//")
        || b.contains("@{")
        || b.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '*' | '?' | '[' | ']' | '~' | '^' | ':' | '\\')
        })
    {
        return Err(bad(&format!("分支名 `{b}` 非法（必须为精确单分支名，不支持通配符）")));
    }
    Ok(b.to_string())
}

fn normalize_kb_path(raw: &str, scope: &str) -> Result<String, ApiError> {
    let cleaned = raw.trim().replace('\\', "/").trim_start_matches('/').to_string();
    if cleaned.is_empty() || cleaned.len() > 240 {
        return Err(bad("知识库路径长度非法"));
    }
    if cleaned.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return Err(bad("知识库路径包含非法片段"));
    }
    if cleaned.chars().any(|c| c.is_control()) {
        return Err(bad("知识库路径包含非法控制字符"));
    }
    let with_md = if cleaned.to_ascii_lowercase().ends_with(".md") {
        cleaned
    } else {
        format!("{cleaned}.md")
    };
    if scope == "team" && !with_md.starts_with("@team/") {
        Ok(format!("@team/{with_md}"))
    } else {
        Ok(with_md)
    }
}

fn normalize_category(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("guide").to_lowercase().as_str() {
        "rule" | "sop" | "decision" | "architecture" | "pitfall" | "contract" | "guide" | "evolution" => {
            raw.unwrap_or("guide").trim().to_lowercase()
        }
        _ => "guide".into(),
    }
}

fn normalize_policy(raw: Option<&str>, category: &str) -> String {
    match raw.map(str::trim).unwrap_or("").to_lowercase().as_str() {
        "priority" | "normal" | "demoted" | "search_only" => raw.unwrap().trim().to_lowercase(),
        _ => {
            if matches!(category, "rule" | "sop") {
                "priority".into()
            } else {
                "normal".into()
            }
        }
    }
}

fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        let s = t.trim();
        if !s.is_empty() && s.chars().count() <= 32 && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out.truncate(16);
    out
}

fn clean_covers(covers: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for c in covers {
        let s = c.trim().replace('\\', "/");
        if !s.is_empty() && s.len() <= 240 && !out.iter().any(|x| x == &s) {
            out.push(s);
        }
    }
    out.truncate(32);
    out
}

fn parse_cursor(raw: Option<&str>) -> Result<Option<(i64, String)>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|x| !x.is_empty()) else {
        return Ok(None);
    };
    let (ts_str, id) = s
        .split_once(':')
        .ok_or_else(|| bad("游标格式无效"))?;
    let ts: i64 = ts_str.parse().map_err(|_| bad("游标时间戳格式无效"))?;
    if id.is_empty() || id.len() > 128 {
        return Err(bad("游标 ID 格式无效"));
    }
    Ok(Some((ts, id.to_string())))
}

fn format_cursor(updated_at: i64, id: &str) -> String {
    format!("{updated_at}:{id}")
}

fn entry_row_json(r: &rusqlite::Row, include_content: bool) -> rusqlite::Result<Value> {
    let scope: String = r.get(1)?;
    let pid: String = r.get(2)?;
    let env_key: String = r.get(3)?;
    let source_branch: Option<String> = r.get(4)?;
    let tags_raw: String = r.get(10)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
    let covers_raw: String = r.get(11)?;
    let covers: Vec<String> = serde_json::from_str(&covers_raw).unwrap_or_default();
    let content: Option<String> = r.get(12)?;
    let mut obj = json!({
        "id": r.get::<_, String>(0)?,
        "scope": scope,
        "project_id": if pid.is_empty() { Value::Null } else { json!(pid) },
        "project_name": r.get::<_, Option<String>>(21)?,
        "env_key": env_key,
        "source_branch": source_branch,
        "path": r.get::<_, String>(5)?,
        "source_kind": r.get::<_, String>(6)?,
        "title": r.get::<_, String>(7)?,
        "category": r.get::<_, String>(8)?,
        "policy": r.get::<_, String>(9)?,
        "tags": tags,
        "covers": covers,
        "content_sha256": r.get::<_, String>(13)?,
        "git_commit": r.get::<_, Option<String>>(14)?,
        "source_ref": r.get::<_, Option<String>>(15)?,
        "source_url": r.get::<_, Option<String>>(16)?,
        "version": r.get::<_, i64>(17)?,
        "updated_by": r.get::<_, String>(18)?,
        "updated_by_name": r.get::<_, String>(22)?,
        "created_at": r.get::<_, i64>(19)?,
        "updated_at": r.get::<_, i64>(20)?,
        "deleted_at": r.get::<_, Option<i64>>(23)?,
    });
    if include_content {
        obj["content"] = json!(content.unwrap_or_default());
    }
    Ok(obj)
}

const KB_SELECT_META: &str = "
SELECT k.id, k.scope, k.project_id, k.env_key, k.source_branch, k.path, k.source_kind, k.title,
       k.category, k.policy, k.tags_json, k.covers_json, NULL, k.content_sha256, k.git_commit,
       k.source_ref, k.source_url, k.version, k.updated_by, k.created_at, k.updated_at,
       hp.name,
       CASE WHEN k.updated_by='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name, '已注销成员') END,
       k.deleted_at
FROM hub_kb_entries k
LEFT JOIN hub_projects hp ON hp.id = k.project_id AND k.project_id <> ''
LEFT JOIN users u ON u.id = k.updated_by
";

const KB_SELECT_FULL: &str = "
SELECT k.id, k.scope, k.project_id, k.env_key, k.source_branch, k.path, k.source_kind, k.title,
       k.category, k.policy, k.tags_json, k.covers_json, b.content, k.content_sha256, k.git_commit,
       k.source_ref, k.source_url, k.version, k.updated_by, k.created_at, k.updated_at,
       hp.name,
       CASE WHEN k.updated_by='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name, '已注销成员') END,
       k.deleted_at
FROM hub_kb_entries k
JOIN hub_kb_blobs b ON b.content_sha256 = k.content_sha256
LEFT JOIN hub_projects hp ON hp.id = k.project_id AND k.project_id <> ''
LEFT JOIN users u ON u.id = k.updated_by
";

// ---------------------------------------------------------------- 共享写入原语

#[derive(Debug, Clone)]
pub struct UpsertHubKbInput {
    pub scope: String,
    pub project_id: String,
    pub env_key: String,
    pub source_branch: Option<String>,
    pub path: String,
    pub source_kind: String,
    pub title: String,
    pub category: String,
    pub policy: String,
    pub tags: Vec<String>,
    pub covers: Vec<String>,
    pub content: String,
    pub git_commit: Option<String>,
    pub source_ref: Option<String>,
    pub source_url: Option<String>,
    pub actor_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    Created,
    Updated,
    Unchanged,
}

pub fn upsert_kb_entry_tx(tx: &Connection, input: &UpsertHubKbInput, now: i64) -> Result<(String, UpsertOutcome), ApiError> {
    if input.content.len() > MAX_KB_CONTENT_BYTES {
        return Err(bad("知识库单篇内容超出 512 KiB 上限"));
    }
    if let Some(reason) = detect_secret_reason(&input.path, &input.content) {
        return Err(bad(&format!("拦截疑似敏感内容（{reason}），禁止写入共享知识库")));
    }
    let sha = sha256_hex(&input.content);
    let tags_json = serde_json::to_string(&clean_tags(&input.tags)).unwrap_or_else(|_| "[]".into());
    let covers_json = serde_json::to_string(&clean_covers(&input.covers)).unwrap_or_else(|_| "[]".into());

    tx.execute(
        "INSERT OR IGNORE INTO hub_kb_blobs(content_sha256, content, byte_len, created_at) VALUES (?1,?2,?3,?4)",
        params![sha, input.content, input.content.len() as i64, now],
    )?;

    let existing: Option<(String, String, String, String, String, String, String, i64, Option<i64>)> = tx
        .query_row(
            "SELECT id, title, category, policy, tags_json, covers_json, content_sha256, version, deleted_at
             FROM hub_kb_entries
             WHERE scope=?1 AND project_id=?2 AND env_key=?3 AND path=?4",
            params![input.scope, input.project_id, input.env_key, input.path],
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
                ))
            },
        )
        .optional()?;

    match existing {
        None => {
            let id = new_id();
            tx.execute(
                "INSERT INTO hub_kb_entries
                 (id, scope, project_id, env_key, source_branch, path, source_kind, title, category, policy,
                  is_milestone, covers_json, tags_json, content_sha256, git_commit, source_ref, source_url,
                  version, updated_by, created_at, updated_at, deleted_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,?11,?12,?13,?14,?15,?16,1,?17,?18,?18,NULL)",
                params![
                    id,
                    input.scope,
                    input.project_id,
                    input.env_key,
                    input.source_branch,
                    input.path,
                    input.source_kind,
                    input.title,
                    input.category,
                    input.policy,
                    covers_json,
                    tags_json,
                    sha,
                    input.git_commit,
                    input.source_ref,
                    input.source_url,
                    input.actor_id,
                    now
                ],
            )?;
            Ok((id, UpsertOutcome::Created))
        }
        Some((id, cur_title, cur_cat, cur_pol, cur_tags, cur_covers, cur_sha, cur_ver, cur_del)) => {
            if cur_del.is_none()
                && cur_sha == sha
                && cur_title == input.title
                && cur_cat == input.category
                && cur_pol == input.policy
                && cur_tags == tags_json
                && cur_covers == covers_json
            {
                return Ok((id, UpsertOutcome::Unchanged));
            }
            if cur_sha != sha {
                tx.execute(
                    "INSERT INTO hub_kb_revisions(id, entry_id, version, title, content_sha256, updated_by, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![new_id(), id, cur_ver, cur_title, cur_sha, input.actor_id, now],
                )?;
                // 单篇历史修订最多保留最近 20 版（M12）
                tx.execute(
                    "DELETE FROM hub_kb_revisions
                     WHERE entry_id=?1 AND id NOT IN (
                       SELECT id FROM hub_kb_revisions WHERE entry_id=?1 ORDER BY version DESC LIMIT ?2
                     )",
                    params![id, MAX_REVISIONS_PER_ENTRY],
                )?;
            }
            let next_ver = cur_ver + 1;
            tx.execute(
                "UPDATE hub_kb_entries
                 SET source_kind=?1, source_branch=COALESCE(?2, source_branch), title=?3, category=?4, policy=?5,
                     tags_json=?6, covers_json=?7, content_sha256=?8, git_commit=COALESCE(?9, git_commit),
                     source_ref=COALESCE(?10, source_ref), source_url=COALESCE(?11, source_url),
                     version=?12, updated_by=?13, updated_at=?14, deleted_at=NULL
                 WHERE id=?15",
                params![
                    input.source_kind,
                    input.source_branch,
                    input.title,
                    input.category,
                    input.policy,
                    tags_json,
                    covers_json,
                    sha,
                    input.git_commit,
                    input.source_ref,
                    input.source_url,
                    next_ver,
                    input.actor_id,
                    now,
                    id
                ],
            )?;
            Ok((id, UpsertOutcome::Updated))
        }
    }
}

/// 供 M3 飞书源同步调用：把飞书文档/多维表摘要幂等沉淀到项目跨环境共享层（`env_key=''`）`@feishu/*.md`。
pub fn upsert_feishu_kb_digest(
    hub: &Hub,
    project_id: &str,
    doc_token: &str,
    title: &str,
    doc_url: &str,
    kind: &str,
    markdown_body: &str,
) -> Result<UpsertOutcome, ApiError> {
    if markdown_body.trim().is_empty() {
        return Ok(UpsertOutcome::Unchanged);
    }
    let category = match kind {
        "requirement" => "contract",
        "buglist" => "pitfall",
        _ => "guide",
    };
    let short_tok: String = doc_token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    let path = format!("@feishu/{}.md", if short_tok.is_empty() { "doc".into() } else { short_tok });
    let front = format!(
        "---\ntitle: \"{}\"\ncategory: {category}\ntags: [\"feishu\", \"{kind}\"]\n---\n\n> 飞书源文档（只读镜像）：{doc_url}\n\n{}\n",
        title.replace('"', "'"),
        markdown_body.trim()
    );
    if detect_secret_reason(&path, &front).is_some() {
        return Ok(UpsertOutcome::Unchanged);
    }
    let now = now_ms();
    let outcome = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (_, outcome) = upsert_kb_entry_tx(
            &tx,
            &UpsertHubKbInput {
                scope: "project".into(),
                project_id: project_id.to_string(),
                env_key: String::new(),
                source_branch: None,
                path,
                source_kind: "feishu".into(),
                title: title.to_string(),
                category: category.into(),
                policy: "normal".into(),
                tags: vec!["feishu".into(), kind.to_string()],
                covers: Vec::new(),
                content: front,
                git_commit: None,
                source_ref: Some(doc_token.to_string()),
                source_url: Some(doc_url.to_string()),
                actor_id: "feishu-sync".into(),
            },
            now,
        )?;
        tx.commit()?;
        outcome
    };
    if outcome != UpsertOutcome::Unchanged {
        hub.stream
            .notify_projects(vec![project_id.to_string()], "kb.updated", "feishu-sync");
    }
    Ok(outcome)
}

// ---------------------------------------------------------------- P1: 环境分支按需映射

fn env_row_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "project_id": r.get::<_, String>(0)?,
        "env_key": r.get::<_, String>(1)?,
        "label": r.get::<_, String>(2)?,
        "branch_name": r.get::<_, String>(3)?,
        "state": r.get::<_, String>(4)?,
        "is_default": r.get::<_, i64>(5)? != 0,
        "mapping_version": r.get::<_, i64>(6)?,
        "sync_seq": r.get::<_, i64>(7)?,
        "sort_order": r.get::<_, i64>(8)?,
        "head_commit": r.get::<_, Option<String>>(9)?,
        "head_commit_at": r.get::<_, Option<i64>>(10)?,
        "doc_count": r.get::<_, i64>(11)?,
        "last_synced_at": r.get::<_, Option<i64>>(12)?,
        "last_synced_by": r.get::<_, Option<String>>(13)?,
        "updated_at": r.get::<_, i64>(14)?,
    }))
}

fn load_project_envs_payload(
    db: &Connection,
    project_id: &str,
    can_manage: bool,
) -> rusqlite::Result<Value> {
    let default_env_key: String = db
        .query_row(
            "SELECT default_env_key FROM hub_projects WHERE id=?1",
            [project_id],
            |r| r.get(0),
        )
        .unwrap_or_default();
    let mut st = db.prepare(
        "SELECT project_id, env_key, label, branch_name, state, is_default, mapping_version,
                sync_seq, sort_order, head_commit, head_commit_at, doc_count,
                last_synced_at, last_synced_by, updated_at
         FROM hub_project_env_branches
         WHERE project_id=?1
         ORDER BY (state='active') DESC, is_default DESC, sort_order ASC, env_key ASC",
    )?;
    let rows: Vec<Value> = st.query_map([project_id], env_row_json)?.collect::<Result<_, _>>()?;
    let mut active_envs = Vec::new();
    let mut candidate_envs = Vec::new();
    for row in rows {
        if row["state"] == "active" {
            active_envs.push(row);
        } else if can_manage {
            candidate_envs.push(row);
        }
    }
    Ok(json!({
        "project_id": project_id,
        "default_env_key": default_env_key,
        "can_manage": can_manage,
        "active_envs": active_envs,
        "candidate_envs": candidate_envs,
    }))
}

/// 查询项目环境映射（普通成员仅见已激活环境；已加入项目的管理员/维护者另可见待确认候选猜测）。
pub async fn list_project_envs(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> ApiResult {
    let db = hub.read_db();
    let user = hub.auth_readonly(&db, &headers)?;
    if !projects::can_access_project(&db, &user.id, &project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该项目环境分支配置".into()));
    }
    let can_manage = projects::can_manage_project_assets(&db, &user, &project_id)?;
    let payload = load_project_envs_payload(&db, &project_id, can_manage)?;
    Ok(Json(payload))
}

#[derive(Deserialize)]
pub struct GuessEnvsReq {
    pub branches: Vec<String>,
}

/// 按分支名常见约定生成候选环境建议（严格仅落 `state='candidate'`，绝不自动激活生效）。
fn guess_env_candidates(branches: &[String]) -> Vec<(&'static str, &'static str, String, i64)> {
    let mut clean: Vec<String> = Vec::new();
    for raw in branches {
        let stripped = raw
            .trim()
            .strip_prefix("refs/remotes/origin/")
            .or_else(|| raw.trim().strip_prefix("origin/"))
            .or_else(|| raw.trim().strip_prefix("refs/heads/"))
            .unwrap_or(raw.trim());
        if stripped.is_empty() || stripped == "HEAD" || stripped.contains("->") {
            continue;
        }
        if validate_branch_name(stripped).is_ok() && !clean.iter().any(|x| x == stripped) {
            clean.push(stripped.to_string());
        }
    }

    let pick = |priorities: &[&str], used: &HashSet<String>| -> Option<String> {
        for wanted in priorities {
            if let Some(found) = clean
                .iter()
                .find(|b| b.eq_ignore_ascii_case(wanted) && !used.contains(*b))
            {
                return Some(found.clone());
            }
        }
        None
    };

    let mut used = HashSet::new();
    let mut out = Vec::new();
    let specs: &[(&str, &str, &[&str], i64)] = &[
        ("prod", "生产", &["main", "master", "prod", "production", "release"], 0),
        ("staging", "预发", &["staging", "stage", "pre", "preprod", "uat", "release/pre", "release/staging"], 1),
        ("test", "测试", &["test", "testing", "qa", "sit", "dev", "develop"], 2),
    ];
    for &(env_key, label, priorities, order) in specs {
        if let Some(branch) = pick(priorities, &used) {
            used.insert(branch.clone());
            out.push((env_key, label, branch, order));
        }
    }
    out
}

/// 仅已加入项目的管理员或维护者可上报远端分支名列表生成待确认候选（绝不自动激活）。
pub async fn guess_project_envs(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<GuessEnvsReq>,
) -> ApiResult {
    let candidates = guess_env_candidates(&req.branches);
    let payload = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if !projects::can_manage_project_assets(&tx, &actor, &project_id)? {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "仅已加入该项目的管理员或维护者可生成环境分支候选".into(),
            ));
        }

        // 读取已激活的 env_key 与 branch_name，候选绝不覆盖已激活项
        let mut active_keys = HashSet::new();
        let mut active_branches = HashSet::new();
        {
            let mut st = tx.prepare(
                "SELECT env_key, branch_name FROM hub_project_env_branches WHERE project_id=?1 AND state='active'",
            )?;
            for row in st.query_map([&project_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (ek, br) = row?;
                active_keys.insert(ek);
                active_branches.insert(br);
            }
        }

        // 清理旧的未确认候选后写入本次新候选
        tx.execute(
            "DELETE FROM hub_project_env_branches WHERE project_id=?1 AND state='candidate'",
            [&project_id],
        )?;
        let now = now_ms();
        for (ek, label, branch, order) in candidates {
            if active_keys.contains(ek) || active_branches.contains(&branch) {
                continue;
            }
            tx.execute(
                "INSERT OR IGNORE INTO hub_project_env_branches
                 (project_id, env_key, label, branch_name, state, is_default, mapping_version, sync_seq, sort_order, updated_at)
                 VALUES (?1,?2,?3,?4,'candidate',0,1,0,?5,?6)",
                params![project_id, ek, label, branch, order, now],
            )?;
        }
        let payload = load_project_envs_payload(&tx, &project_id, true)?;
        tx.commit()?;
        payload
    };
    Ok(Json(payload))
}

#[derive(Deserialize)]
pub struct SaveEnvItem {
    pub env_key: String,
    pub label: String,
    pub branch_name: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub sort_order: Option<i64>,
}

#[derive(Deserialize)]
pub struct SaveEnvsReq {
    pub envs: Vec<SaveEnvItem>,
    #[serde(default = "default_true")]
    pub clear_candidates: bool,
}

fn default_true() -> bool {
    true
}

/// 管理员/项目维护者确认并生效环境分支映射：
/// - 若从 0 个激活环境首次激活：同一事务内将 `env_key=''` 的既有 `repo_sync` 条目原子迁入新 `default_env_key`；
/// - 每次确认候选或修改 `branch_name` 时 `mapping_version + 1` 并清空 `head_commit`，防止旧配置并发写脏。
pub async fn save_project_envs(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<SaveEnvsReq>,
) -> ApiResult {
    if req.envs.len() > 12 {
        return Err(bad("单个项目最多配置 12 个环境映射"));
    }

    let mut normalized = Vec::with_capacity(req.envs.len());
    let mut seen_keys = HashSet::new();
    let mut seen_branches = HashSet::new();
    let mut default_count = 0usize;
    let mut default_key = String::new();

    for (idx, item) in req.envs.iter().enumerate() {
        let ek = validate_env_key(&item.env_key)?;
        let br = validate_branch_name(&item.branch_name)?;
        let label = item.label.trim();
        if label.is_empty() || label.chars().count() > 24 {
            return Err(bad("环境展示名称需为 1-24 个字符"));
        }
        if !seen_keys.insert(ek.clone()) {
            return Err(bad(&format!("环境标识 `{ek}` 重复")));
        }
        if !seen_branches.insert(br.clone()) {
            return Err(bad(&format!("分支 `{br}` 不能同时绑定多个环境（共用分支请保留单行）")));
        }
        if item.is_default {
            default_count += 1;
            default_key = ek.clone();
        }
        normalized.push((ek, label.to_string(), br, item.is_default, item.sort_order.unwrap_or(idx as i64)));
    }

    if !normalized.is_empty() && default_count != 1 {
        return Err(bad("启用环境映射时必须且只能指定 1 个默认基准环境"));
    }

    let (actor_id, payload) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if !projects::can_manage_project_assets(&tx, &actor, &project_id)? {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "仅已加入该项目的管理员或维护者可修改环境分支映射".into(),
            ));
        }

        let prev_default: String = tx
            .query_row(
                "SELECT default_env_key FROM hub_projects WHERE id=?1",
                [&project_id],
                |r| r.get(0),
            )
            .unwrap_or_default();

        // 读取旧映射状态以便保留未变更环境的 head_commit 与递增 mapping_version
        #[derive(Clone)]
        struct OldEnv {
            state: String,
            branch_name: String,
            mapping_version: i64,
            sync_seq: i64,
            head_commit: Option<String>,
            head_commit_at: Option<i64>,
            doc_count: i64,
            last_synced_at: Option<i64>,
            last_synced_by: Option<String>,
        }
        let mut old_map: HashMap<String, OldEnv> = HashMap::new();
        {
            let mut st = tx.prepare(
                "SELECT env_key, state, branch_name, mapping_version, sync_seq, head_commit,
                        head_commit_at, doc_count, last_synced_at, last_synced_by
                 FROM hub_project_env_branches WHERE project_id=?1",
            )?;
            for row in st.query_map([&project_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    OldEnv {
                        state: r.get(1)?,
                        branch_name: r.get(2)?,
                        mapping_version: r.get(3)?,
                        sync_seq: r.get(4)?,
                        head_commit: r.get(5)?,
                        head_commit_at: r.get(6)?,
                        doc_count: r.get(7)?,
                        last_synced_at: r.get(8)?,
                        last_synced_by: r.get(9)?,
                    },
                ))
            })? {
                let (ek, info) = row?;
                old_map.insert(ek, info);
            }
        }
        let had_active_before = old_map.values().any(|v| v.state == "active");
        let now = now_ms();

        // 先删除将被替换或移除的行（避免分支互换或切换默认基准时触发瞬时唯一索引冲突）
        let keep_set: HashSet<&str> = normalized.iter().map(|x| x.0.as_str()).collect();
        for (ek, info) in &old_map {
            if info.state == "active" && !keep_set.contains(ek.as_str()) {
                // 被移除环境的 repo_sync 条目做软删清理
                tx.execute(
                    "UPDATE hub_kb_entries SET deleted_at=?1, updated_at=?1
                     WHERE scope='project' AND project_id=?2 AND env_key=?3 AND source_kind='repo_sync' AND deleted_at IS NULL",
                    params![now, project_id, ek],
                )?;
            }
        }
        if req.clear_candidates {
            tx.execute("DELETE FROM hub_project_env_branches WHERE project_id=?1", [&project_id])?;
        } else {
            tx.execute(
                "DELETE FROM hub_project_env_branches WHERE project_id=?1 AND state='active'",
                [&project_id],
            )?;
            for (ek, _, _, _, _) in &normalized {
                tx.execute(
                    "DELETE FROM hub_project_env_branches WHERE project_id=?1 AND env_key=?2",
                    params![project_id, ek],
                )?;
            }
        }

        // 写入新激活映射
        for (ek, label, br, is_def, sort_order) in &normalized {
            let (mv, sync_seq, head_commit, head_commit_at, doc_count, last_synced_at, last_synced_by) =
                match old_map.get(ek) {
                    Some(prev) if prev.state == "active" && prev.branch_name == *br => (
                        prev.mapping_version,
                        prev.sync_seq,
                        prev.head_commit.clone(),
                        prev.head_commit_at,
                        prev.doc_count,
                        prev.last_synced_at,
                        prev.last_synced_by.clone(),
                    ),
                    Some(prev) => (prev.mapping_version + 1, prev.sync_seq, None, None, 0, None, None),
                    None => (1, 0, None, None, 0, None, None),
                };

            tx.execute(
                "INSERT INTO hub_project_env_branches
                 (project_id, env_key, label, branch_name, state, is_default, mapping_version, sync_seq,
                  sort_order, head_commit, head_commit_at, doc_count, last_synced_at, last_synced_by, updated_at)
                 VALUES (?1,?2,?3,?4,'active',?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    project_id,
                    ek,
                    label,
                    br,
                    if *is_def { 1i64 } else { 0i64 },
                    mv,
                    sync_seq,
                    sort_order,
                    head_commit,
                    head_commit_at,
                    doc_count,
                    last_synced_at,
                    last_synced_by,
                    now
                ],
            )?;
        }

        // M1/H3: 首次从单快照模式（0 个 active）激活环境映射时，将既有 env_key='' 的 repo_sync 条目原子迁入默认环境
        if !had_active_before && !default_key.is_empty() {
            // 若目标默认环境已有残留同路径软删行先移除避免 UNIQUE 冲突
            tx.execute(
                "DELETE FROM hub_kb_entries
                 WHERE scope='project' AND project_id=?1 AND env_key=?2
                   AND path IN (
                     SELECT path FROM hub_kb_entries
                     WHERE scope='project' AND project_id=?1 AND env_key='' AND source_kind='repo_sync'
                   )",
                params![project_id, default_key],
            )?;
            let migrated_cnt = tx.execute(
                "UPDATE hub_kb_entries SET env_key=?1, updated_at=?2
                 WHERE scope='project' AND project_id=?3 AND env_key='' AND source_kind='repo_sync'",
                params![default_key, now, project_id],
            )?;
            let live_cnt: i64 = tx.query_row(
                "SELECT COUNT(*) FROM hub_kb_entries
                 WHERE scope='project' AND project_id=?1 AND env_key=?2 AND deleted_at IS NULL",
                params![project_id, default_key],
                |r| r.get(0),
            )?;
            // 置 head_commit = NULL 触发下次完整快进对齐
            tx.execute(
                "UPDATE hub_project_env_branches SET head_commit=NULL, head_commit_at=NULL, doc_count=?1
                 WHERE project_id=?2 AND env_key=?3",
                params![live_cnt.max(migrated_cnt as i64), project_id, default_key],
            )?;
        }

        if prev_default != default_key {
            tx.execute(
                "UPDATE hub_projects SET default_env_key=?1, updated_at=?2 WHERE id=?3",
                params![default_key, now, project_id],
            )?;
        }

        let payload = load_project_envs_payload(&tx, &project_id, true)?;
        tx.commit()?;
        (actor.id, payload)
    };

    hub.stream
        .notify_projects(vec![project_id.clone()], "projects.updated", &actor_id);
    hub.stream.notify_projects(vec![project_id], "kb.updated", &actor_id);
    Ok(Json(payload))
}

/// 删除单个环境映射（若移除当前默认环境且仍有其他激活环境则拒绝，要求先改设默认）。
pub async fn delete_project_env(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((project_id, env_key)): Path<(String, String)>,
) -> ApiResult {
    let ek = env_key.trim().to_ascii_lowercase();
    let (actor_id, payload) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if !projects::can_manage_project_assets(&tx, &actor, &project_id)? {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "仅已加入该项目的管理员或维护者可删除环境映射".into(),
            ));
        }

        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT state, is_default FROM hub_project_env_branches WHERE project_id=?1 AND env_key=?2",
                params![project_id, ek],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((state, is_default)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "环境映射不存在".into()));
        };

        let now = now_ms();
        if state == "active" {
            let other_active: i64 = tx.query_row(
                "SELECT COUNT(*) FROM hub_project_env_branches WHERE project_id=?1 AND state='active' AND env_key<>?2",
                params![project_id, ek],
                |r| r.get(0),
            )?;
            if is_default != 0 && other_active > 0 {
                return Err(bad("请先将其他环境设为默认基准，再删除当前默认环境"));
            }
            tx.execute(
                "UPDATE hub_kb_entries SET deleted_at=?1, updated_at=?1
                 WHERE scope='project' AND project_id=?2 AND env_key=?3 AND source_kind='repo_sync' AND deleted_at IS NULL",
                params![now, project_id, ek],
            )?;
            if other_active == 0 {
                tx.execute(
                    "UPDATE hub_projects SET default_env_key='', updated_at=?1 WHERE id=?2",
                    params![now, project_id],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM hub_project_env_branches WHERE project_id=?1 AND env_key=?2",
            params![project_id, ek],
        )?;
        let payload = load_project_envs_payload(&tx, &project_id, true)?;
        tx.commit()?;
        (actor.id, payload)
    };

    hub.stream
        .notify_projects(vec![project_id.clone()], "projects.updated", &actor_id);
    hub.stream.notify_projects(vec![project_id], "kb.updated", &actor_id);
    Ok(Json(payload))
}

// ---------------------------------------------------------------- REST 接口（分页、批量 Blob、CAS 同步）

#[derive(Deserialize, Default)]
pub struct ListKbQuery {
    /// `all`（默认，团队公共层 + 全部授权项目）| `team` | `project`
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    /// 环境过滤：`None`=不限环境；`""` 或 `"_shared"`=仅跨环境共享层；`"<env>"`=该环境快照 + 跨环境共享层（`''`）
    #[serde(default)]
    pub env_key: Option<String>,
    #[serde(default)]
    pub since: Option<i64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// 默认 `false`（列表不带正文，客户端按需调 `POST /api/kb/blobs/batch` 拉取）
    #[serde(default, deserialize_with = "crate::de_opt_bool")]
    pub include_content: Option<bool>,
}

pub async fn list_entries(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<ListKbQuery>) -> ApiResult {
    let db = hub.read_db();
    let user = hub.auth_readonly(&db, &headers)?;
    let scope_mode = q.scope.as_deref().unwrap_or("all");
    let include_content = q.include_content.unwrap_or(false);
    let since = q.since.unwrap_or(0);
    let include_deleted = since > 0;
    let limit = q.limit.unwrap_or(MAX_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let cursor = parse_cursor(q.cursor.as_deref())?;

    let pid_opt = q.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(pid) = pid_opt
        && !projects::can_access_project(&db, &user.id, pid)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目共享知识库".into()));
    }

    let select_head = if include_content { KB_SELECT_FULL } else { KB_SELECT_META };
    let mut conds: Vec<String> = Vec::new();
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
    let push_val = |vals: &mut Vec<rusqlite::types::Value>, v: rusqlite::types::Value| -> usize {
        vals.push(v);
        vals.len()
    };

    // 权限与 scope 过滤
    match (scope_mode, pid_opt) {
        ("team", _) => {
            conds.push("k.scope='team'".into());
        }
        ("project", Some(pid)) => {
            let p_idx = push_val(&mut bind_vals, rusqlite::types::Value::Text(pid.to_string()));
            conds.push(format!("k.scope='project' AND k.project_id=?{p_idx}"));
        }
        (_, Some(pid)) => {
            let p_idx = push_val(&mut bind_vals, rusqlite::types::Value::Text(pid.to_string()));
            conds.push(format!("(k.scope='team' OR (k.scope='project' AND k.project_id=?{p_idx}))"));
        }
        ("project", None) => {
            let u_idx = push_val(&mut bind_vals, rusqlite::types::Value::Text(user.id.clone()));
            conds.push(format!(
                "k.scope='project' AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=k.project_id AND p.archived_at IS NULL
                 AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?{u_idx})))"
            ));
        }
        _ => {
            let u_idx = push_val(&mut bind_vals, rusqlite::types::Value::Text(user.id.clone()));
            conds.push(format!(
                "(k.scope='team' OR (k.scope='project' AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=k.project_id AND p.archived_at IS NULL
                 AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?{u_idx})))))"
            ));
        }
    }

    // env_key 过滤（仅作用于 project 作用域；team 作用域 env_key 恒为 ''）
    if let Some(raw_env) = q.env_key.as_deref() {
        let trimmed = raw_env.trim();
        if trimmed.is_empty() || trimmed == "_shared" {
            conds.push("k.env_key=''".into());
        } else {
            let e_idx = push_val(&mut bind_vals, rusqlite::types::Value::Text(trimmed.to_ascii_lowercase()));
            conds.push(format!("(k.scope='team' OR k.env_key='' OR k.env_key=?{e_idx})"));
        }
    }

    if !include_deleted {
        conds.push("k.deleted_at IS NULL".into());
    }
    if since > 0 {
        let s_idx = push_val(&mut bind_vals, rusqlite::types::Value::Integer(since));
        conds.push(format!("k.updated_at > ?{s_idx}"));
    }
    if let Some((c_ts, c_id)) = cursor {
        let ts_idx = push_val(&mut bind_vals, rusqlite::types::Value::Integer(c_ts));
        let id_idx = push_val(&mut bind_vals, rusqlite::types::Value::Text(c_id));
        conds.push(format!("(k.updated_at < ?{ts_idx} OR (k.updated_at = ?{ts_idx} AND k.id < ?{id_idx}))"));
    }

    let lim_idx = push_val(&mut bind_vals, rusqlite::types::Value::Integer((limit + 1) as i64));
    let sql = format!(
        "{select_head} WHERE {} ORDER BY k.updated_at DESC, k.id DESC LIMIT ?{lim_idx}",
        conds.join(" AND ")
    );

    let mut st = db.prepare(&sql)?;
    let mut entries: Vec<Value> = st
        .query_map(rusqlite::params_from_iter(bind_vals.iter()), |r| {
            entry_row_json(r, include_content)
        })?
        .collect::<Result<_, _>>()?;

    let has_more = entries.len() > limit;
    if has_more {
        entries.truncate(limit);
    }
    let next_cursor = if has_more {
        entries.last().and_then(|e| {
            Some(format_cursor(
                e["updated_at"].as_i64()?,
                e["id"].as_str()?,
            ))
        })
    } else {
        None
    };

    Ok(Json(json!({
        "entries": entries,
        "has_more": has_more,
        "next_cursor": next_cursor,
        "server_time": now_ms(),
    })))
}

#[derive(Deserialize)]
pub struct BatchBlobsReq {
    pub hashes: Vec<String>,
}

/// 批量按内容 SHA-256 拉取正文（单批 `<= 50` 个哈希，单次响应 `<= 4 MiB`；严格校验用户对对应词条的访问权限，防止凭哈希探测私有项目正文）。
pub async fn batch_blobs(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<BatchBlobsReq>,
) -> ApiResult {
    let mut unique_hashes = Vec::new();
    let mut seen = HashSet::new();
    for raw in &req.hashes {
        let h = raw.trim().to_ascii_lowercase();
        if !h.is_empty() && h.len() <= 128 && seen.insert(h.clone()) {
            unique_hashes.push(h);
        }
    }
    if unique_hashes.len() > MAX_BLOB_BATCH_HASHES {
        return Err(bad("单批最多请求 50 个内容哈希"));
    }
    if unique_hashes.is_empty() {
        return Ok(Json(json!({ "blobs": {}, "truncated": false, "remaining_hashes": [] })));
    }

    let db = hub.read_db();
    let user = hub.auth_readonly(&db, &headers)?;

    let mut blobs = serde_json::Map::new();
    let mut remaining = Vec::new();
    let mut total_bytes = 0usize;
    let mut truncated = false;

    let mut st = db.prepare(
        "SELECT b.content, b.byte_len
         FROM hub_kb_blobs b
         WHERE b.content_sha256 = ?1
           AND (
             EXISTS (
               SELECT 1 FROM hub_kb_entries k
               WHERE k.content_sha256 = b.content_sha256
                 AND (k.scope = 'team'
                      OR (k.scope = 'project' AND EXISTS(
                            SELECT 1 FROM hub_projects p
                            WHERE p.id = k.project_id AND p.archived_at IS NULL
                              AND (p.visibility = 'team'
                                   OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id = p.id AND m.user_id = ?2))
                          )))
             )
             OR EXISTS (
               SELECT 1 FROM hub_kb_revisions r
               JOIN hub_kb_entries k ON k.id = r.entry_id
               WHERE r.content_sha256 = b.content_sha256
                 AND (k.scope = 'team'
                      OR (k.scope = 'project' AND EXISTS(
                            SELECT 1 FROM hub_projects p
                            WHERE p.id = k.project_id AND p.archived_at IS NULL
                              AND (p.visibility = 'team'
                                   OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id = p.id AND m.user_id = ?2))
                          )))
             )
           )",
    )?;

    for h in unique_hashes {
        if truncated {
            remaining.push(h);
            continue;
        }
        if let Some((content, byte_len)) = st
            .query_row(params![&h, &user.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .optional()?
        {
            let size = (byte_len.max(0) as usize).max(content.len());
            if !blobs.is_empty() && total_bytes + size > MAX_BLOB_BATCH_BYTES {
                truncated = true;
                remaining.push(h);
                continue;
            }
            total_bytes += size;
            blobs.insert(h, json!(content));
        }
    }

    Ok(Json(json!({
        "blobs": blobs,
        "truncated": truncated,
        "remaining_hashes": remaining,
    })))
}

pub async fn get_entry(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let db = hub.read_db();
    let user = hub.auth_readonly(&db, &headers)?;
    let entry = db
        .query_row(&format!("{KB_SELECT_FULL} WHERE k.id=?1 AND k.deleted_at IS NULL"), [&id], |r| {
            entry_row_json(r, true)
        })
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "知识词条不存在".into()))?;
    if entry["scope"] == "project"
        && let Some(pid) = entry["project_id"].as_str()
        && !projects::can_access_project(&db, &user.id, pid)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目共享知识词条".into()));
    }
    let mut st = db.prepare(
        "SELECT r.id, r.version, r.title, r.content_sha256, r.created_at,
                CASE WHEN r.updated_by='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name, '已注销成员') END
         FROM hub_kb_revisions r
         LEFT JOIN users u ON u.id = r.updated_by
         WHERE r.entry_id=?1
         ORDER BY r.version DESC LIMIT 20",
    )?;
    let revisions: Vec<Value> = st
        .query_map([&id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "version": r.get::<_, i64>(1)?,
                "title": r.get::<_, String>(2)?,
                "content_sha256": r.get::<_, String>(3)?,
                "created_at": r.get::<_, i64>(4)?,
                "updated_by_name": r.get::<_, String>(5)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({ "entry": entry, "revisions": revisions })))
}

#[derive(Deserialize)]
pub struct UpsertEntryReq {
    /// `team` | `project`
    pub scope: String,
    #[serde(default)]
    pub project_id: Option<String>,
    /// 项目词条可选所属环境；省略或空串表示跨环境共享层（`_shared`）
    #[serde(default)]
    pub env_key: Option<String>,
    pub path: String,
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub policy: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub covers: Vec<String>,
    pub content: String,
}

pub async fn upsert_entry(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<UpsertEntryReq>) -> ApiResult {
    let scope = req.scope.trim();
    if !matches!(scope, "team" | "project") {
        return Err(bad("scope 仅支持 team 或 project"));
    }
    let title = req.title.trim();
    if title.is_empty() || title.chars().count() > 160 {
        return Err(bad("标题需为 1-160 个字符"));
    }
    let path = normalize_kb_path(&req.path, scope)?;
    let category = normalize_category(req.category.as_deref());
    let policy = normalize_policy(req.policy.as_deref(), &category);
    let project_id = if scope == "team" {
        String::new()
    } else {
        req.project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("项目知识词条必须指定 project_id"))?
            .to_string()
    };
    let env_key = if scope == "team" {
        String::new()
    } else {
        match req.env_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => String::new(),
            Some(ek) => validate_env_key(ek)?,
        }
    };

    let (actor_id, entry, notify_pid) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if scope == "team" {
            require_admin(&actor)?;
        } else {
            if !projects::is_project_member(&tx, &actor.id, &project_id)? {
                return Err(ApiError(StatusCode::FORBIDDEN, "仅项目成员可写入该项目共享知识库，请联系项目维护者加入".into()));
            }
            if !env_key.is_empty() {
                let active: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hub_project_env_branches WHERE project_id=?1 AND env_key=?2 AND state='active')",
                    params![project_id, env_key],
                    |r| r.get(0),
                )?;
                if !active {
                    return Err(bad(&format!("目标环境 `{env_key}` 未配置或未激活")));
                }
            }
        }
        let now = now_ms();
        let (id, _) = upsert_kb_entry_tx(
            &tx,
            &UpsertHubKbInput {
                scope: scope.to_string(),
                project_id: project_id.clone(),
                env_key,
                source_branch: None,
                path,
                source_kind: "manual".into(),
                title: title.to_string(),
                category,
                policy,
                tags: req.tags,
                covers: req.covers,
                content: req.content,
                git_commit: None,
                source_ref: None,
                source_url: None,
                actor_id: actor.id.clone(),
            },
            now,
        )?;
        let saved = tx.query_row(&format!("{KB_SELECT_FULL} WHERE k.id=?1"), [&id], |r| entry_row_json(r, true))?;
        tx.commit()?;
        (actor.id, saved, (!project_id.is_empty()).then_some(project_id))
    };

    if let Some(pid) = notify_pid {
        hub.stream.notify_projects(vec![pid], "kb.updated", &actor_id);
    } else {
        hub.stream.notify_team("kb.updated", &actor_id);
    }
    Ok(Json(json!({ "ok": true, "entry": entry })))
}

pub async fn delete_entry(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let (actor_id, scope, project_id) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT scope, project_id, updated_by FROM hub_kb_entries WHERE id=?1 AND deleted_at IS NULL",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((scope, pid, author)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "知识词条不存在".into()));
        };
        if scope == "team" {
            require_admin(&actor)?;
        } else {
            // H4: 未加入 private 项目的团队管理员不得删除其知识词条
            if !projects::can_access_project(&tx, &actor.id, &pid)? {
                return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目共享知识库".into()));
            }
            let can_del = author == actor.id || projects::can_manage_project_assets(&tx, &actor, &pid)?;
            if !can_del {
                return Err(ApiError(StatusCode::FORBIDDEN, "仅作者或已加入项目的维护者可删除该知识词条".into()));
            }
        }
        let now = now_ms();
        tx.execute("UPDATE hub_kb_entries SET deleted_at=?1, updated_at=?1 WHERE id=?2", params![now, id])?;
        tx.commit()?;
        (actor.id, scope, pid)
    };
    if scope == "project" && !project_id.is_empty() {
        hub.stream.notify_projects(vec![project_id], "kb.updated", &actor_id);
    } else {
        hub.stream.notify_team("kb.updated", &actor_id);
    }
    Ok(Json(json!({ "ok": true, "deleted_id": id })))
}

#[derive(Deserialize)]
pub struct SyncKbEntryInput {
    pub path: String,
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub policy: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub covers: Vec<String>,
    pub content: String,
}

#[derive(Deserialize)]
pub struct SyncKbReq {
    pub project_id: String,
    /// 目标环境标识；项目启用环境映射后必填（否则返回 426 Upgrade Required）
    #[serde(default)]
    pub env_key: Option<String>,
    #[serde(default)]
    pub source_branch: Option<String>,
    #[serde(default)]
    pub mapping_version: Option<i64>,
    #[serde(default)]
    pub expected_head: Option<String>,
    #[serde(default)]
    pub new_head: Option<String>,
    /// 仅用于展示与时钟偏差提示，绝不作为防倒退阻断依据（H2）
    #[serde(default)]
    pub commit_at: Option<i64>,
    /// 兼容未启用环境映射时的旧字段
    #[serde(default)]
    pub git_commit: Option<String>,
    /// 强制重置该环境快照（仅已加入项目的管理员/维护者允许，绕过 expected_head 校验）
    #[serde(default)]
    pub force_reset: bool,
    pub entries: Vec<SyncKbEntryInput>,
    #[serde(default)]
    pub prune_repo_paths: bool,
    /// 分批同步时仅最后一批置 true（默认 true），原子执行同 env_key 清理与 head_commit 推进
    #[serde(default = "default_true")]
    pub is_final_batch: bool,
    /// 分批同步最后一批携带的完整仓库路径集，用于清理被删除的文档而不误伤前序批次
    #[serde(default)]
    pub all_repo_paths: Option<Vec<String>>,
}

/// 普通项目成员一次同步最多可清理的文档数。
const MEMBER_PRUNE_LIMIT: usize = 10;

#[derive(Serialize, Default)]
pub struct SyncKbReport {
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub pruned: usize,
    /// 清理数量超出普通成员权限而保留的文档数
    pub prune_skipped: usize,
    pub blocked_sensitive: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_seq: Option<i64>,
}

/// 桌面端将项目指定环境分支（或未映射单快照）的已提交 `docs/` 与 `.ai/` 脱敏哈希增量同步至团队中心。
///
/// 安全与并发约束：
/// - 单批最多 `200` 篇（大库分批上传，仅最后一批 `is_final_batch=true` 推进 `head_commit` 并按同 `env_key` 清理）；
/// - 启用环境映射后拒绝未携带 `env_key` 或 `mapping_version` 的旧客户端请求（`426 Upgrade Required`）；
/// - 严格执行 `mapping_version + expected_head -> new_head` CAS 原子推进，并发冲突或配置版本过期返回 `409 Conflict`；
/// - `commit_at` 仅作展示元数据，绝不因未来时钟戳导致防倒退永久死锁。
pub async fn sync_project_kb(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<SyncKbReq>) -> ApiResult {
    if req.entries.len() > MAX_SYNC_BATCH {
        return Err(bad("单次最多同步 200 篇文档，请分批上传"));
    }
    let pid = req.project_id.trim().to_string();
    if pid.is_empty() {
        return Err(bad("缺少 project_id"));
    }

    let (actor_id, report, changed) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if !projects::is_project_member(&tx, &actor.id, &pid)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅项目成员可同步该项目共享知识库，请联系项目维护者加入".into()));
        }

        let active_env_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM hub_project_env_branches WHERE project_id=?1 AND state='active'",
            [&pid],
            |r| r.get(0),
        )?;

        let (target_env_key, resolved_branch, resolved_commit, cas_env_meta) = if active_env_count > 0 {
            // H3: 启用环境映射后，拒绝旧版无分支/无版本同步请求（426 Upgrade Required）
            let raw_ek = req.env_key.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let Some(raw_ek) = raw_ek else {
                return Err(ApiError(
                    StatusCode::UPGRADE_REQUIRED,
                    "该项目已启用多环境分支知识快照，请升级 DevPulse 客户端后再同步（缺少 env_key）".into(),
                ));
            };
            let Some(req_mv) = req.mapping_version else {
                return Err(ApiError(
                    StatusCode::UPGRADE_REQUIRED,
                    "该项目已启用多环境分支知识快照，请升级 DevPulse 客户端后再同步（缺少 mapping_version）".into(),
                ));
            };
            let ek = validate_env_key(raw_ek)?;

            let env_row: Option<(String, i64, Option<String>, i64)> = tx
                .query_row(
                    "SELECT branch_name, mapping_version, head_commit, sync_seq
                     FROM hub_project_env_branches
                     WHERE project_id=?1 AND env_key=?2 AND state='active'",
                    params![pid, ek],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((db_branch, db_mv, db_head, db_sync_seq)) = env_row else {
                return Err(ApiError(
                    StatusCode::NOT_FOUND,
                    format!("目标环境 `{ek}` 未在项目中配置或未激活"),
                ));
            };

            // H2: mapping_version 校验（管理员改绑分支后旧配置节点被立即拦截）
            if req_mv != db_mv {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("MAPPING_VERSION_MISMATCH: 环境 `{ek}` 分支配置已更新（当前版本 v{db_mv}，请求版本 v{req_mv}），请刷新后重试"),
                ));
            }
            if let Some(sb) = req.source_branch.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && sb != db_branch
            {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("BRANCH_MISMATCH: 环境 `{ek}` 绑定分支为 `{db_branch}`，与请求的 `{sb}` 不一致"),
                ));
            }

            let new_head = req
                .new_head
                .as_deref()
                .or(req.git_commit.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| bad("环境快照同步必须提供 new_head（目标提交哈希）"))?
                .to_string();

            // H2: CAS 校验 expected_head（force_reset 仅限已加入项目的管理员/维护者）
            if req.force_reset {
                if !projects::can_manage_project_assets(&tx, &actor, &pid)? {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        "仅已加入该项目的管理员或维护者可执行强制重置快照".into(),
                    ));
                }
            } else {
                let req_expected = req
                    .expected_head
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if req_expected != db_head.as_deref() {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        format!(
                            "HEAD_CONFLICT: 环境 `{ek}` 快照已被其他节点更新（当前头 {}，预期 {}），请先拉取远端分支重试",
                            db_head.as_deref().unwrap_or("<空>"),
                            req_expected.unwrap_or("<空>")
                        ),
                    ));
                }
            }

            (
                ek,
                Some(db_branch),
                Some(new_head.clone()),
                Some((db_mv, db_sync_seq, new_head)),
            )
        } else {
            // 未激活环境映射：保持单快照模式（env_key = ''）
            if req.env_key.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
                return Err(bad("该项目尚未启用环境分支映射，请使用默认单快照模式或联系管理员先确认环境配置"));
            }
            let commit = req
                .new_head
                .as_deref()
                .or(req.git_commit.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (String::new(), req.source_branch.clone(), commit, None)
        };

        let now = now_ms();
        let mut rep = SyncKbReport::default();
        let mut kept_paths = HashSet::new();

        for item in &req.entries {
            let Ok(norm_path) = normalize_kb_path(&item.path, "project") else {
                continue;
            };
            if let Some(reason) = detect_secret_reason(&norm_path, &item.content) {
                rep.blocked_sensitive.push(format!("{norm_path}（{reason}）"));
                continue;
            }
            if item.content.len() > MAX_KB_CONTENT_BYTES {
                continue;
            }
            kept_paths.insert(norm_path.clone());
            let category = normalize_category(item.category.as_deref());
            let policy = normalize_policy(item.policy.as_deref(), &category);
            let title = if item.title.trim().is_empty() {
                norm_path.clone()
            } else {
                item.title.trim().to_string()
            };
            let (_, outcome) = upsert_kb_entry_tx(
                &tx,
                &UpsertHubKbInput {
                    scope: "project".into(),
                    project_id: pid.clone(),
                    env_key: target_env_key.clone(),
                    source_branch: resolved_branch.clone(),
                    path: norm_path,
                    source_kind: "repo_sync".into(),
                    title,
                    category,
                    policy,
                    tags: item.tags.clone(),
                    covers: item.covers.clone(),
                    content: item.content.clone(),
                    git_commit: resolved_commit.clone(),
                    source_ref: None,
                    source_url: None,
                    actor_id: actor.id.clone(),
                },
                now,
            )?;
            match outcome {
                UpsertOutcome::Created => rep.created += 1,
                UpsertOutcome::Updated => rep.updated += 1,
                UpsertOutcome::Unchanged => rep.unchanged += 1,
            }
        }

        // 仅在最后一批执行同 env_key 清理与 head_commit 原子推进，绝不误伤其他环境与跨环境 _shared 层
        if req.is_final_batch {
            if req.prune_repo_paths {
                let mut full_keep = kept_paths;
                if let Some(all_paths) = &req.all_repo_paths {
                    for p in all_paths {
                        if let Ok(np) = normalize_kb_path(p, "project") {
                            full_keep.insert(np);
                        }
                    }
                }
                let mut st = tx.prepare(
                    "SELECT id, path FROM hub_kb_entries
                     WHERE scope='project' AND project_id=?1 AND env_key=?2 AND source_kind='repo_sync' AND deleted_at IS NULL",
                )?;
                let existing_repo: Vec<(String, String)> = st
                    .query_map(params![pid, target_env_key], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                drop(st);
                let gone: Vec<(String, String)> = existing_repo.into_iter().filter(|(_, p)| !full_keep.contains(p)).collect();
                // 日常删几篇文档照常同步；一次清掉很多时只认维护者，其他人的这部分留着
                let allowed = gone.len() <= MEMBER_PRUNE_LIMIT || projects::can_manage_project_assets(&tx, &actor, &pid)?;
                if allowed {
                    for (eid, _) in &gone {
                        tx.execute(
                            "UPDATE hub_kb_entries SET deleted_at=?1, updated_at=?1 WHERE id=?2",
                            params![now, eid],
                        )?;
                    }
                    rep.pruned = gone.len();
                } else {
                    rep.prune_skipped = gone.len();
                }
                if !gone.is_empty() {
                    let sample: Vec<&String> = gone.iter().map(|(_, p)| p).take(20).collect();
                    crate::audit::log(
                        &tx,
                        &actor,
                        if allowed { "kb.prune" } else { "kb.prune_skipped" },
                        ("project", &pid),
                        Some(&pid),
                        json!({ "project_name": tx.query_row("SELECT name FROM hub_projects WHERE id=?1", [&pid], |r| r.get::<_, String>(0))?, "count": gone.len(), "env_key": target_env_key, "paths": sample }),
                    )?;
                }
            }

            if let Some((db_mv, db_sync_seq, new_head)) = cas_env_meta {
                let doc_count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM hub_kb_entries
                     WHERE scope='project' AND project_id=?1 AND env_key=?2 AND deleted_at IS NULL",
                    params![pid, target_env_key],
                    |r| r.get(0),
                )?;
                let next_seq = db_sync_seq + 1;
                let updated = tx.execute(
                    "UPDATE hub_project_env_branches
                     SET head_commit=?1, head_commit_at=?2, doc_count=?3, sync_seq=?4,
                         last_synced_at=?5, last_synced_by=?6, updated_at=?5
                     WHERE project_id=?7 AND env_key=?8 AND state='active' AND mapping_version=?9",
                    params![
                        new_head,
                        req.commit_at,
                        doc_count,
                        next_seq,
                        now,
                        actor.id,
                        pid,
                        target_env_key,
                        db_mv
                    ],
                )?;
                if updated == 0 {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "HEAD_CONFLICT: 环境快照并发更新冲突，请重试".into(),
                    ));
                }
                rep.env_key = Some(target_env_key.clone());
                rep.head_commit = Some(new_head);
                rep.sync_seq = Some(next_seq);
            }
        } else if !target_env_key.is_empty() {
            rep.env_key = Some(target_env_key.clone());
        }

        let changed = rep.created > 0 || rep.updated > 0 || rep.pruned > 0 || rep.head_commit.is_some();
        tx.commit()?;
        (actor.id, rep, changed)
    };

    if changed {
        hub.stream.notify_projects(vec![pid], "kb.updated", &actor_id);
    }
    Ok(Json(json!({ "ok": true, "report": report })))
}

#[derive(Deserialize, Default)]
pub struct DistillCapsuleReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

/// 将已完结（或处理中）的 `#H-xx` 协作胶囊一键脱敏沉淀为项目跨环境共享层词条（`env_key=''`，默认 `pitfall`）。
pub async fn distill_capsule(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(capsule_id): Path<String>,
    Json(req): Json<DistillCapsuleReq>,
) -> ApiResult {
    let (actor_id, project_id, entry) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        let cap = load_capsule(&tx, &capsule_id, &actor)?;
        let pid = cap["project_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("该胶囊未关联具体团队项目，无法沉淀至项目知识库"))?
            .to_string();

        let cap_no = cap["no"].as_i64().unwrap_or(0);
        let cap_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cap["title"].as_str().unwrap_or("协作胶囊沉淀"))
            .to_string();
        let category = normalize_category(req.category.as_deref().or(Some("pitfall")));
        let policy = normalize_policy(None, &category);

        let mut tags = req.tags;
        if !tags.iter().any(|t| t == "capsule") {
            tags.push("capsule".into());
        }
        tags.push(format!("H-{cap_no}"));
        let tags = clean_tags(&tags);

        let mut st = tx.prepare(
            "SELECT CASE WHEN e.user_id='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name,'已注销成员') END,
                    e.kind, e.body
             FROM capsule_events e
             LEFT JOIN users u ON u.id = e.user_id
             WHERE e.capsule_id=?1 AND e.kind='comment'
             ORDER BY e.created_at ASC LIMIT 30",
        )?;
        let comments: Vec<(String, String)> = st
            .query_map([&capsule_id], |r| Ok((r.get(0)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        drop(st);

        let mut md = format!(
            "---\ntitle: \"{}\"\ncategory: {category}\ntags: [{}]\n---\n\n# #H-{cap_no} {cap_title}\n",
            cap_title.replace('"', "'"),
            tags.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ")
        );
        if let Some(src_url) = cap["source_url"].as_str().filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n- 飞书源链接：{src_url}\n"));
        }
        if let Some(sum) = req.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n## 沉淀结论\n\n{sum}\n"));
        }
        if let Some(body) = cap["body"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n## 问题背景\n\n{body}\n"));
        }
        if let Some(last_sum) = cap
            .pointer("/context/task/last_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            md.push_str(&format!("\n## 任务处理摘要\n\n{last_sum}\n"));
        }
        if !comments.is_empty() {
            md.push_str("\n## 协作记录与排障结论\n\n");
            for (who, text) in comments {
                md.push_str(&format!("- **{who}**：{text}\n"));
            }
        }

        let path = format!("@capsules/H-{cap_no}.md");
        let now = now_ms();
        let (entry_id, _) = upsert_kb_entry_tx(
            &tx,
            &UpsertHubKbInput {
                scope: "project".into(),
                project_id: pid.clone(),
                env_key: String::new(),
                source_branch: None,
                path: path.clone(),
                source_kind: "capsule".into(),
                title: format!("#H-{cap_no} {cap_title}"),
                category,
                policy,
                tags,
                covers: Vec::new(),
                content: md,
                git_commit: None,
                source_ref: Some(capsule_id.clone()),
                source_url: cap["source_url"].as_str().map(str::to_string),
                actor_id: actor.id.clone(),
            },
            now,
        )?;
        tx.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,?3,'comment',?4,?5)",
            params![new_id(), capsule_id, actor.id, format!("已沉淀为项目共享知识词条 `{path}`"), now],
        )?;
        let saved = tx.query_row(&format!("{KB_SELECT_FULL} WHERE k.id=?1"), [&entry_id], |r| entry_row_json(r, true))?;
        tx.commit()?;
        (actor.id, pid, saved)
    };

    hub.stream.notify_projects(vec![project_id], "kb.updated", &actor_id);
    Ok(Json(json!({ "ok": true, "entry": entry })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoxQuery;

    fn auth_header(tok: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        h
    }

    fn seed_hub() -> (Hub, HeaderMap, HeaderMap, HeaderMap) {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let db = hub.db();
        db.execute("INSERT INTO users VALUES ('admin','admin','管理员','h','admin',1,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('bob','bob','小博','h','member',3,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_sec','sec','机密项目','private','admin',1,1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('p_sec','admin','maintainer',1)", []).unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('p_sec','alice','developer',1)", []).unwrap();
        let ta = hub.issue_token(&db, "admin", None).unwrap();
        let t1 = hub.issue_token(&db, "alice", None).unwrap();
        let t2 = hub.issue_token(&db, "bob", None).unwrap();
        drop(db);
        (hub, auth_header(&ta), auth_header(&t1), auth_header(&t2))
    }

    fn default_sync_req(project_id: &str, entries: Vec<SyncKbEntryInput>) -> SyncKbReq {
        SyncKbReq {
            project_id: project_id.into(),
            env_key: None,
            source_branch: None,
            mapping_version: None,
            expected_head: None,
            new_head: None,
            commit_at: None,
            git_commit: None,
            force_reset: false,
            entries,
            prune_repo_paths: false,
            is_final_batch: true,
            all_repo_paths: None,
        }
    }

    #[tokio::test]
    async fn two_tier_kb_isolation_secret_gate_and_revision_history() {
        let (hub, admin_h, alice_h, bob_h) = seed_hub();

        let non_admin_write = upsert_entry(
            State(hub.clone()),
            alice_h.clone(),
            Json(UpsertEntryReq {
                scope: "team".into(),
                project_id: None,
                env_key: None,
                path: "rules/coding.md".into(),
                title: "研发规范".into(),
                category: Some("rule".into()),
                policy: Some("priority".into()),
                tags: vec!["rust".into()],
                covers: vec![],
                content: "# 规范\n禁止硬编码密钥".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(non_admin_write.0, StatusCode::FORBIDDEN);

        let team_doc = upsert_entry(
            State(hub.clone()),
            admin_h.clone(),
            Json(UpsertEntryReq {
                scope: "team".into(),
                project_id: None,
                env_key: None,
                path: "rules/coding.md".into(),
                title: "研发规范".into(),
                category: Some("rule".into()),
                policy: Some("priority".into()),
                tags: vec!["rust".into()],
                covers: vec![],
                content: "# 规范 v1\n禁止硬编码密钥".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(team_doc["entry"]["path"], "@team/rules/coding.md");

        let mut req1 = default_sync_req(
            "p_sec",
            vec![
                SyncKbEntryInput {
                    path: "docs/overview.md".into(),
                    title: "机密项目概览".into(),
                    category: Some("architecture".into()),
                    policy: Some("normal".into()),
                    tags: vec!["core".into()],
                    covers: vec![],
                    content: "# 机密项目\n核心支付架构".into(),
                },
                SyncKbEntryInput {
                    path: ".env.production".into(),
                    title: "环境变量".into(),
                    category: None,
                    policy: None,
                    tags: vec![],
                    covers: vec![],
                    content: "DATABASE_URL=postgres://user:pass@host/db".into(),
                },
                SyncKbEntryInput {
                    path: "docs/leak.md".into(),
                    title: "误贴密钥".into(),
                    category: None,
                    policy: None,
                    tags: vec![],
                    covers: vec![],
                    content: "token: ghp_1234567890abcdef1234567890abcdef".into(),
                },
            ],
        );
        req1.git_commit = Some("abc1234".into());
        req1.prune_repo_paths = true;
        let sync_res = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(req1)).await.unwrap();
        assert_eq!(sync_res["report"]["created"], 1);
        assert_eq!(sync_res["report"]["blocked_sensitive"].as_array().unwrap().len(), 2);

        let mut req2 = default_sync_req(
            "p_sec",
            vec![SyncKbEntryInput {
                path: "docs/overview.md".into(),
                title: "机密项目概览".into(),
                category: Some("architecture".into()),
                policy: Some("normal".into()),
                tags: vec!["core".into()],
                covers: vec![],
                content: "# 机密项目 v2\n新增分库分表方案".into(),
            }],
        );
        req2.git_commit = Some("def5678".into());
        let sync2 = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(req2)).await.unwrap();
        assert_eq!(sync2["report"]["updated"], 1);

        let bob_forbid = list_entries(
            State(hub.clone()),
            bob_h.clone(),
            Query(ListKbQuery {
                scope: Some("project".into()),
                project_id: Some("p_sec".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(bob_forbid.0, StatusCode::FORBIDDEN);

        let bob_all = list_entries(State(hub.clone()), bob_h, Query(ListKbQuery::default())).await.unwrap();
        let bob_paths: Vec<&str> = bob_all["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert_eq!(bob_paths, vec!["@team/rules/coding.md"]);

        let alice_all = list_entries(State(hub.clone()), alice_h.clone(), Query(ListKbQuery::default())).await.unwrap();
        assert_eq!(alice_all["entries"].as_array().unwrap().len(), 2);
        let proj_doc_id = alice_all["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == "docs/overview.md")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let detail = get_entry(State(hub.clone()), alice_h, Path(proj_doc_id)).await.unwrap();
        assert_eq!(detail["entry"]["version"], 2);
        assert_eq!(detail["revisions"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn capsule_distill_and_feishu_digest_create_project_kb_entries() {
        let (hub, admin_h, alice_h, _bob_h) = seed_hub();

        let created = crate::create_capsule(
            State(hub.clone()),
            admin_h.clone(),
            Json(
                serde_json::from_value(json!({
                    "to_user": "alice",
                    "project_id": "p_sec",
                    "title": "Redis 分布式锁续期失效排查",
                    "body": "高并发下 watchdog 未续期导致并发写脏"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        let cap_id = created["capsule"]["id"].as_str().unwrap().to_string();
        let _ = crate::capsule_status(
            State(hub.clone()),
            alice_h.clone(),
            Path(cap_id.clone()),
            Json(crate::StatusReq { status: "accepted".into(), note: None }),
        )
        .await
        .unwrap();
        let _ = crate::capsule_status(
            State(hub.clone()),
            alice_h.clone(),
            Path(cap_id.clone()),
            Json(crate::StatusReq {
                status: "done".into(),
                note: Some("改用 Redisson 看门狗 + Lua 原子解锁".into()),
            }),
        )
        .await
        .unwrap();

        let distilled = distill_capsule(
            State(hub.clone()),
            alice_h.clone(),
            Path(cap_id),
            Json(DistillCapsuleReq {
                summary: Some("核心根因是解锁未校验 token".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(distilled["entry"]["source_kind"], "capsule");
        assert_eq!(distilled["entry"]["category"], "pitfall");
        assert_eq!(distilled["entry"]["path"], "@capsules/H-1.md");
        assert_eq!(distilled["entry"]["env_key"], "");
        assert!(distilled["entry"]["content"].as_str().unwrap().contains("核心根因是解锁未校验 token"));

        let out = upsert_feishu_kb_digest(
            &hub,
            "p_sec",
            "doxcnSpec01",
            "支付结算需求说明",
            "https://acme.feishu.cn/docx/doxcnSpec01",
            "requirement",
            "## 结算周期\nT+1 凌晨自动对账。",
        )
        .unwrap();
        assert_eq!(out, UpsertOutcome::Created);

        let out2 = upsert_feishu_kb_digest(
            &hub,
            "p_sec",
            "doxcnSpec01",
            "支付结算需求说明",
            "https://acme.feishu.cn/docx/doxcnSpec01",
            "requirement",
            "## 结算周期\nT+1 凌晨自动对账。",
        )
        .unwrap();
        assert_eq!(out2, UpsertOutcome::Unchanged);

        let listed = list_entries(
            State(hub.clone()),
            alice_h,
            Query(ListKbQuery {
                scope: Some("project".into()),
                project_id: Some("p_sec".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let _ = BoxQuery::default();
        assert_eq!(listed["entries"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn p0_migration_preserves_50_entries_and_120_revisions_with_backup_and_fk_check() {
        let dir = std::env::temp_dir().join(format!("dp-hub-p0-mig-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");

        // 构造含 50 条词条与 120 条 hub_kb_revisions 的旧版库（开启 ON DELETE CASCADE）
        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute_batch(crate::SCHEMA).unwrap();
            conn.execute_batch(crate::ACCESS_SCHEMA).unwrap();
            conn.execute_batch(crate::feishu::FEISHU_SCHEMA).unwrap();
            crate::feishu::ensure_feishu_bot_columns(&conn).unwrap();
            crate::ensure_capsule_context_column(&conn).unwrap();
            crate::ensure_invite_revoked_column(&conn).unwrap();
            crate::projects::ensure_project_migrations(&conn).unwrap();
            crate::feishu_sync::ensure_m3_migrations(&mut conn).unwrap();
            crate::requirements::ensure_requirement_migrations(&conn).unwrap();

            // 模拟旧版建表（含 content 列与 ON DELETE CASCADE）
            conn.execute_batch(
                r#"
                CREATE TABLE hub_kb_entries (
                  id TEXT PRIMARY KEY,
                  scope TEXT NOT NULL CHECK (scope IN ('team','project')),
                  project_id TEXT NOT NULL DEFAULT '',
                  path TEXT NOT NULL,
                  source_kind TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
                  title TEXT NOT NULL,
                  category TEXT NOT NULL DEFAULT 'guide',
                  policy TEXT NOT NULL DEFAULT 'normal',
                  tags_json TEXT NOT NULL DEFAULT '[]',
                  content TEXT NOT NULL,
                  content_sha256 TEXT NOT NULL,
                  git_commit TEXT,
                  source_ref TEXT,
                  source_url TEXT,
                  version INTEGER NOT NULL DEFAULT 1,
                  updated_by TEXT NOT NULL,
                  created_at INTEGER NOT NULL,
                  updated_at INTEGER NOT NULL,
                  deleted_at INTEGER,
                  UNIQUE(scope, project_id, path)
                );
                CREATE TABLE hub_kb_revisions (
                  id TEXT PRIMARY KEY,
                  entry_id TEXT NOT NULL REFERENCES hub_kb_entries(id) ON DELETE CASCADE,
                  version INTEGER NOT NULL,
                  title TEXT NOT NULL,
                  content TEXT NOT NULL,
                  content_sha256 TEXT NOT NULL,
                  updated_by TEXT NOT NULL,
                  created_at INTEGER NOT NULL
                );
                "#,
            )
            .unwrap();
            conn.execute("INSERT INTO users VALUES ('u1','admin','管理员','h','admin',1,NULL)", []).unwrap();
            conn.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p1','proj1','项目一','private','u1',1,1)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO hub_project_members VALUES ('p1','u1','maintainer',1)", []).unwrap();

            for i in 0..50 {
                let eid = format!("e{i:03}");
                let body = format!("# 文档 {i}\n正文内容 v_latest");
                let sha = sha256_hex(&body);
                conn.execute(
                    "INSERT INTO hub_kb_entries(id,scope,project_id,path,source_kind,title,content,content_sha256,version,updated_by,created_at,updated_at)
                     VALUES (?1,'project','p1',?2,'repo_sync',?3,?4,?5,4,'u1',1000,2000)",
                    params![eid, format!("docs/doc-{i:03}.md"), format!("文档 {i}"), body, sha],
                )
                .unwrap();
            }
            for r in 0..120 {
                let eid = format!("e{:03}", r % 50);
                let ver = (r / 50) as i64 + 1;
                let rev_body = format!("# 旧版本修订 {r}");
                let rev_sha = sha256_hex(&rev_body);
                conn.execute(
                    "INSERT INTO hub_kb_revisions(id,entry_id,version,title,content,content_sha256,updated_by,created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,'u1',1500)",
                    params![format!("rev{r:03}"), eid, ver, format!("旧标题 {r}"), rev_body, rev_sha],
                )
                .unwrap();
            }
        }

        // 启动 Hub 执行四步迁移
        let hub = Hub::open(&db_path).unwrap();
        let bak = backup_path_for(&db_path);
        assert!(bak.exists(), "迁移前 VACUUM INTO 备份文件必须存在");
        {
            let bak_conn = Connection::open_with_flags(&bak, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let qc: String = bak_conn.query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
            assert_eq!(qc, "ok");
            let bak_revs: i64 = bak_conn.query_row("SELECT COUNT(*) FROM hub_kb_revisions", [], |r| r.get(0)).unwrap();
            assert_eq!(bak_revs, 120);
        }

        {
            let db = hub.db();
            let entries_cnt: i64 = db.query_row("SELECT COUNT(*) FROM hub_kb_entries", [], |r| r.get(0)).unwrap();
            let revs_cnt: i64 = db.query_row("SELECT COUNT(*) FROM hub_kb_revisions", [], |r| r.get(0)).unwrap();
            assert_eq!(entries_cnt, 50, "词条数只字不差");
            assert_eq!(revs_cnt, 120, "修订历史绝不被 ON DELETE CASCADE 清零");

            let fk_rows: usize = db
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query_map([], |_| Ok(()))
                .unwrap()
                .count();
            assert_eq!(fk_rows, 0, "PRAGMA foreign_key_check 必须返回 0 行");

            let fk_on: i64 = db.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
            assert_eq!(fk_on, 1, "迁移后必须恢复 PRAGMA foreign_keys = ON");

            // 验证旧修订正文已完整落入 hub_kb_blobs
            let rev_blob_ok: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM hub_kb_revisions r JOIN hub_kb_blobs b ON b.content_sha256=r.content_sha256",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rev_blob_ok, 120);
        }

        // 重复启动严格幂等
        drop(hub);
        let hub2 = Hub::open(&db_path).unwrap();
        let revs_cnt2: i64 = hub2.db().query_row("SELECT COUNT(*) FROM hub_kb_revisions", [], |r| r.get(0)).unwrap();
        assert_eq!(revs_cnt2, 120);
        assert!(hub2.read_pool.is_some(), "文件型 DB 应初始化 4 连接只读池");
        drop(hub2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_cursor_pagination_650_entries_batch_blobs_and_privacy_isolation() {
        let dir = std::env::temp_dir().join(format!("dp-hub-p0-page-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");
        let hub = Hub::open(&db_path).unwrap();

        let (alice_h, unjoined_admin_h) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('admin','admin','团队管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_priv','priv','私有项目','private','alice',1,1)",
                [],
            )
            .unwrap();
            // 注意：故意只加 alice 为 maintainer，团队 admin 未加入该 private 项目（H4）
            db.execute("INSERT INTO hub_project_members VALUES ('p_priv','alice','maintainer',1)", []).unwrap();
            let ta = hub.issue_token(&db, "admin", None).unwrap();
            let t1 = hub.issue_token(&db, "alice", None).unwrap();
            (auth_header(&t1), auth_header(&ta))
        };

        // 写入 650 篇文档（分 4 批，每批 <= 200）
        for chunk_idx in 0..4 {
            let start = chunk_idx * 200;
            let end = ((chunk_idx + 1) * 200).min(650);
            let items: Vec<SyncKbEntryInput> = (start..end)
                .map(|i| SyncKbEntryInput {
                    path: format!("docs/p-{i:04}.md"),
                    title: format!("文档 {i}"),
                    category: Some("guide".into()),
                    policy: Some("normal".into()),
                    tags: vec![],
                    covers: vec![],
                    content: format!("# 文档 {i}\n这是第 {i} 篇私有内容"),
                })
                .collect();
            let mut req = default_sync_req("p_priv", items);
            req.is_final_batch = end == 650;
            let res = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(req)).await.unwrap();
            assert_eq!(res["report"]["created"], end - start);
        }

        // H4: 未加入 private 项目的团队 admin 必须被 403 拦截（列表/环境/删除/Blob 探测全禁）
        let admin_list_err = list_entries(
            State(hub.clone()),
            unjoined_admin_h.clone(),
            Query(ListKbQuery {
                scope: Some("project".into()),
                project_id: Some("p_priv".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(admin_list_err.0, StatusCode::FORBIDDEN);

        let admin_env_err = list_project_envs(State(hub.clone()), unjoined_admin_h.clone(), Path("p_priv".into()))
            .await
            .unwrap_err();
        assert_eq!(admin_env_err.0, StatusCode::FORBIDDEN);

        // Alice 游标分页拉取全部 650 篇（默认 include_content=false）
        let mut collected = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        loop {
            pages += 1;
            let resp = list_entries(
                State(hub.clone()),
                alice_h.clone(),
                Query(ListKbQuery {
                    scope: Some("project".into()),
                    project_id: Some("p_priv".into()),
                    cursor: cursor.clone(),
                    limit: Some(200),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
            let batch = resp["entries"].as_array().unwrap();
            assert!(batch.len() <= 200);
            for item in batch {
                assert!(item["content"].is_null(), "默认列表不应内联正文");
                collected.push((
                    item["id"].as_str().unwrap().to_string(),
                    item["path"].as_str().unwrap().to_string(),
                    item["content_sha256"].as_str().unwrap().to_string(),
                ));
            }
            if !resp["has_more"].as_bool().unwrap() {
                break;
            }
            cursor = resp["next_cursor"].as_str().map(str::to_string);
            assert!(cursor.is_some());
        }
        assert_eq!(pages, 4);
        assert_eq!(collected.len(), 650);
        let uniq_paths: HashSet<&str> = collected.iter().map(|x| x.1.as_str()).collect();
        assert_eq!(uniq_paths.len(), 650);

        // 验证 batch_blobs：Alice 能拉回正文，未加入的 admin 即使知道 SHA-256 也拉不到私有正文
        let sample_hashes: Vec<String> = collected.iter().take(10).map(|x| x.2.clone()).collect();
        let alice_blobs = batch_blobs(
            State(hub.clone()),
            alice_h.clone(),
            Json(BatchBlobsReq { hashes: sample_hashes.clone() }),
        )
        .await
        .unwrap();
        assert_eq!(alice_blobs["blobs"].as_object().unwrap().len(), 10);

        let admin_blobs = batch_blobs(
            State(hub.clone()),
            unjoined_admin_h.clone(),
            Json(BatchBlobsReq { hashes: sample_hashes }),
        )
        .await
        .unwrap();
        assert_eq!(admin_blobs["blobs"].as_object().unwrap().len(), 0, "未授权 admin 不得按 SHA 探测私有正文");

        // 未加入的 admin 尝试删除私有词条 -> 403
        let del_err = delete_entry(State(hub.clone()), unjoined_admin_h, Path(collected[0].0.clone()))
            .await
            .unwrap_err();
        assert_eq!(del_err.0, StatusCode::FORBIDDEN);

        // 孤儿 Blob GC 测试
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_kb_blobs(content_sha256,content,byte_len,created_at) VALUES ('deadbeef_orphan','orphan',6,100)",
                [],
            )
            .unwrap();
            let gc_n = gc_orphan_blobs(&db, now_ms(), 200).unwrap();
            assert_eq!(gc_n, 1);
        }

        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p1_env_mapping_candidate_confirm_cas_legacy_426_and_scoped_prune() {
        let (hub, admin_h, alice_h, _bob_h) = seed_hub();

        // 0. 单快照态下先写入 1 篇历史 repo_sync 与 1 篇飞书共享文档（env_key=''）
        let mut init_sync = default_sync_req(
            "p_sec",
            vec![SyncKbEntryInput {
                path: "docs/legacy.md".into(),
                title: "历史单快照文档".into(),
                category: Some("guide".into()),
                policy: None,
                tags: vec![],
                covers: vec![],
                content: "# 历史单快照\n待迁入默认环境".into(),
            }],
        );
        init_sync.git_commit = Some("0000001".into());
        let _ = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(init_sync)).await.unwrap();
        upsert_feishu_kb_digest(&hub, "p_sec", "doc01", "飞书规格", "https://feishu.cn/d/1", "requirement", "规格内容")
            .unwrap();

        // 1. 保留字 env_key 校验拦截
        assert!(validate_env_key("_team").is_err());
        assert!(validate_env_key("_shared").is_err());
        assert!(validate_env_key("default").is_err());
        assert!(validate_env_key("all").is_err());
        assert!(validate_env_key("local").is_err());
        assert!(validate_branch_name("release/*").is_err());

        // 2. 自动猜测分支仅落 candidate，绝不激活；普通 developer 无权操作候选
        let dev_guess_err = guess_project_envs(
            State(hub.clone()),
            alice_h.clone(),
            Path("p_sec".into()),
            Json(GuessEnvsReq { branches: vec!["origin/main".into(), "origin/test".into()] }),
        )
        .await
        .unwrap_err();
        assert_eq!(dev_guess_err.0, StatusCode::FORBIDDEN);

        let guessed = guess_project_envs(
            State(hub.clone()),
            admin_h.clone(),
            Path("p_sec".into()),
            Json(GuessEnvsReq {
                branches: vec!["origin/main".into(), "origin/test".into(), "origin/feat/pay".into()],
            }),
        )
        .await
        .unwrap();
        assert_eq!(guessed["active_envs"].as_array().unwrap().len(), 0);
        assert_eq!(guessed["candidate_envs"].as_array().unwrap().len(), 2);

        // 普通 developer 查询 envs 看不到未确认 candidate
        let alice_envs = list_project_envs(State(hub.clone()), alice_h.clone(), Path("p_sec".into())).await.unwrap();
        assert_eq!(alice_envs["candidate_envs"].as_array().unwrap().len(), 0);

        // 3. 管理员确认激活 prod(main, default) 与 test(test) -> 历史 '' repo_sync 原子迁入 prod，飞书留在 ''
        let saved = save_project_envs(
            State(hub.clone()),
            admin_h.clone(),
            Path("p_sec".into()),
            Json(SaveEnvsReq {
                envs: vec![
                    SaveEnvItem {
                        env_key: "prod".into(),
                        label: "生产".into(),
                        branch_name: "main".into(),
                        is_default: true,
                        sort_order: Some(0),
                    },
                    SaveEnvItem {
                        env_key: "test".into(),
                        label: "测试".into(),
                        branch_name: "test".into(),
                        is_default: false,
                        sort_order: Some(1),
                    },
                ],
                clear_candidates: true,
            }),
        )
        .await
        .unwrap();
        assert_eq!(saved["default_env_key"], "prod");
        assert_eq!(saved["active_envs"].as_array().unwrap().len(), 2);
        let prod_mv = saved["active_envs"][0]["mapping_version"].as_i64().unwrap();
        let test_mv = saved["active_envs"][1]["mapping_version"].as_i64().unwrap();

        // 验证历史 repo_sync 已迁入 prod，而 @feishu 仍在 '' 跨环境共享层
        {
            let db = hub.db();
            let leg_env: String = db
                .query_row(
                    "SELECT env_key FROM hub_kb_entries WHERE project_id='p_sec' AND path='docs/legacy.md'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(leg_env, "prod");
            let fs_env: String = db
                .query_row(
                    "SELECT env_key FROM hub_kb_entries WHERE project_id='p_sec' AND path='@feishu/doc01.md'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fs_env, "");
        }

        // 4. 旧版客户端不带 env_key 同步必须被 426 Upgrade Required 拒绝
        let legacy_err = sync_project_kb(
            State(hub.clone()),
            alice_h.clone(),
            Json(default_sync_req("p_sec", vec![])),
        )
        .await
        .unwrap_err();
        assert_eq!(legacy_err.0, StatusCode::UPGRADE_REQUIRED);

        // 5. 并发 CAS：先同步 prod 与 test 初始头（expected_head=None）
        let sync_prod = SyncKbReq {
            project_id: "p_sec".into(),
            env_key: Some("prod".into()),
            source_branch: Some("main".into()),
            mapping_version: Some(prod_mv),
            expected_head: None,
            new_head: Some("aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111".into()),
            // 故意传遥远未来时间戳（H2 验证不会导致后续 CAS 永久死锁）
            commit_at: Some(4_102_444_800_000),
            git_commit: None,
            force_reset: false,
            entries: vec![SyncKbEntryInput {
                path: "docs/shared-name.md".into(),
                title: "生产文档".into(),
                category: Some("guide".into()),
                policy: None,
                tags: vec![],
                covers: vec![],
                content: "# PROD\n生产环境内容".into(),
            }],
            prune_repo_paths: true,
            is_final_batch: true,
            all_repo_paths: None,
        };
        let r_prod = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(sync_prod)).await.unwrap();
        assert_eq!(r_prod["report"]["head_commit"], "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111");

        // 另一节点基于旧 expected_head=None 并发写 prod -> 稳定 409 Conflict
        let conflict_req = SyncKbReq {
            project_id: "p_sec".into(),
            env_key: Some("prod".into()),
            source_branch: Some("main".into()),
            mapping_version: Some(prod_mv),
            expected_head: None,
            new_head: Some("bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222".into()),
            commit_at: Some(1_700_000_000_000),
            git_commit: None,
            force_reset: false,
            entries: vec![],
            prune_repo_paths: false,
            is_final_batch: true,
            all_repo_paths: None,
        };
        let conflict_err = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(conflict_req))
            .await
            .unwrap_err();
        assert_eq!(conflict_err.0, StatusCode::CONFLICT);
        assert!(conflict_err.1.contains("HEAD_CONFLICT"));

        // 即使历史提交带有更早的 commit_at，只要 expected_head 匹配即可正常推进（H2 无时间戳死锁）
        let next_prod = SyncKbReq {
            project_id: "p_sec".into(),
            env_key: Some("prod".into()),
            source_branch: Some("main".into()),
            mapping_version: Some(prod_mv),
            expected_head: Some("aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111".into()),
            new_head: Some("cccc3333cccc3333cccc3333cccc3333cccc3333".into()),
            commit_at: Some(1_600_000_000_000),
            git_commit: None,
            force_reset: false,
            entries: vec![SyncKbEntryInput {
                path: "docs/shared-name.md".into(),
                title: "生产文档 v2".into(),
                category: Some("guide".into()),
                policy: None,
                tags: vec![],
                covers: vec![],
                content: "# PROD v2\n生产环境新内容".into(),
            }],
            prune_repo_paths: true,
            is_final_batch: true,
            all_repo_paths: None,
        };
        let r_prod2 = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(next_prod)).await.unwrap();
        assert_eq!(r_prod2["report"]["head_commit"], "cccc3333cccc3333cccc3333cccc3333cccc3333");

        // 6. 同步 test 并随后删除 test 的同名文档：严禁影响 prod 与 _shared 飞书文档
        let sync_test = SyncKbReq {
            project_id: "p_sec".into(),
            env_key: Some("test".into()),
            source_branch: Some("test".into()),
            mapping_version: Some(test_mv),
            expected_head: None,
            new_head: Some("dddd4444dddd4444dddd4444dddd4444dddd4444".into()),
            commit_at: Some(1_700_000_001_000),
            git_commit: None,
            force_reset: false,
            entries: vec![SyncKbEntryInput {
                path: "docs/shared-name.md".into(),
                title: "测试文档".into(),
                category: Some("guide".into()),
                policy: None,
                tags: vec![],
                covers: vec![],
                content: "# TEST\n测试环境内容".into(),
            }],
            prune_repo_paths: true,
            is_final_batch: true,
            all_repo_paths: None,
        };
        let _ = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(sync_test)).await.unwrap();

        let prune_test = SyncKbReq {
            project_id: "p_sec".into(),
            env_key: Some("test".into()),
            source_branch: Some("test".into()),
            mapping_version: Some(test_mv),
            expected_head: Some("dddd4444dddd4444dddd4444dddd4444dddd4444".into()),
            new_head: Some("eeee5555eeee5555eeee5555eeee5555eeee5555".into()),
            commit_at: Some(1_700_000_002_000),
            git_commit: None,
            force_reset: false,
            entries: vec![],
            prune_repo_paths: true,
            is_final_batch: true,
            all_repo_paths: None,
        };
        let r_prune = sync_project_kb(State(hub.clone()), alice_h.clone(), Json(prune_test)).await.unwrap();
        assert_eq!(r_prune["report"]["pruned"], 1);

        // 查询 prod：docs/shared-name.md 与 @feishu/doc01.md 完好无损
        let prod_list = list_entries(
            State(hub.clone()),
            alice_h.clone(),
            Query(ListKbQuery {
                scope: Some("project".into()),
                project_id: Some("p_sec".into()),
                env_key: Some("prod".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let prod_paths: HashSet<&str> = prod_list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert!(prod_paths.contains("docs/shared-name.md"));
        assert!(prod_paths.contains("@feishu/doc01.md"));

        // 查询 test：仅剩跨环境 @feishu/doc01.md，docs/shared-name.md 已清理
        let test_list = list_entries(
            State(hub.clone()),
            alice_h.clone(),
            Query(ListKbQuery {
                scope: Some("project".into()),
                project_id: Some("p_sec".into()),
                env_key: Some("test".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let test_paths: Vec<&str> = test_list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert_eq!(test_paths, vec!["@feishu/doc01.md"]);

        // 7. 管理员改绑 test 分支 -> mapping_version + 1，旧版本同步被 409 拒绝；force_reset 仅允许管理员/维护者
        let rebound = save_project_envs(
            State(hub.clone()),
            admin_h.clone(),
            Path("p_sec".into()),
            Json(SaveEnvsReq {
                envs: vec![
                    SaveEnvItem {
                        env_key: "prod".into(),
                        label: "生产".into(),
                        branch_name: "main".into(),
                        is_default: true,
                        sort_order: Some(0),
                    },
                    SaveEnvItem {
                        env_key: "test".into(),
                        label: "测试".into(),
                        branch_name: "qa".into(),
                        is_default: false,
                        sort_order: Some(1),
                    },
                ],
                clear_candidates: true,
            }),
        )
        .await
        .unwrap();
        let new_test_mv = rebound["active_envs"][1]["mapping_version"].as_i64().unwrap();
        assert_eq!(new_test_mv, test_mv + 1);

        let stale_mv_err = sync_project_kb(
            State(hub.clone()),
            alice_h.clone(),
            Json(SyncKbReq {
                project_id: "p_sec".into(),
                env_key: Some("test".into()),
                source_branch: Some("test".into()),
                mapping_version: Some(test_mv),
                expected_head: None,
                new_head: Some("ffff6666ffff6666ffff6666ffff6666ffff6666".into()),
                commit_at: None,
                git_commit: None,
                force_reset: false,
                entries: vec![],
                prune_repo_paths: false,
                is_final_batch: true,
                all_repo_paths: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(stale_mv_err.0, StatusCode::CONFLICT);
        assert!(stale_mv_err.1.contains("MAPPING_VERSION_MISMATCH"));

        // 普通 developer 不得 force_reset -> 403；管理员可 force_reset -> 200
        let dev_reset_err = sync_project_kb(
            State(hub.clone()),
            alice_h,
            Json(SyncKbReq {
                project_id: "p_sec".into(),
                env_key: Some("prod".into()),
                source_branch: Some("main".into()),
                mapping_version: Some(prod_mv),
                expected_head: Some("wrong_head".into()),
                new_head: Some("9999888899998888999988889999888899998888".into()),
                commit_at: None,
                git_commit: None,
                force_reset: true,
                entries: vec![],
                prune_repo_paths: false,
                is_final_batch: true,
                all_repo_paths: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(dev_reset_err.0, StatusCode::FORBIDDEN);

        let admin_reset_ok = sync_project_kb(
            State(hub),
            admin_h,
            Json(SyncKbReq {
                project_id: "p_sec".into(),
                env_key: Some("prod".into()),
                source_branch: Some("main".into()),
                mapping_version: Some(prod_mv),
                expected_head: Some("wrong_head".into()),
                new_head: Some("9999888899998888999988889999888899998888".into()),
                commit_at: None,
                git_commit: None,
                force_reset: true,
                entries: vec![],
                prune_repo_paths: false,
                is_final_batch: true,
                all_repo_paths: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(admin_reset_ok["report"]["head_commit"], "9999888899998888999988889999888899998888");
    }

    #[tokio::test]
    async fn team_visible_kb_writes_need_membership_and_bulk_prune_needs_maintainer() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let mut heads = std::collections::HashMap::new();
        {
            let db = hub.db();
            db.execute("INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES('p','p','P','team','m',1,1)", []).unwrap();
            for (id, role) in [("m", Some("maintainer")), ("d", Some("developer")), ("x", None)] {
                db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES(?1,?1,?1,'','member',1)", [id]).unwrap();
                if let Some(role) = role {
                    db.execute("INSERT INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES('p',?1,?2,1)", [id, role]).unwrap();
                }
                let token = hub.issue_token(&db, id, None).unwrap();
                let mut h = HeaderMap::new();
                h.insert("authorization", format!("Bearer {token}").parse().unwrap());
                heads.insert(id, h);
            }
        }
        let sync = async |who: &str, n: usize| {
            let entries: Vec<Value> = (0..n).map(|i| json!({"path":format!("docs/{i}.md"),"title":"T","content":format!("内容 {i}")})).collect();
            let req = serde_json::from_value(json!({"project_id":"p","entries":entries,"prune_repo_paths":true,"is_final_batch":true})).unwrap();
            sync_project_kb(State(hub.clone()), heads[who].clone(), Json(req)).await.map(|v| v.0["report"].clone())
        };
        assert_eq!(sync("d", 30).await.unwrap()["created"], 30);
        assert_eq!(sync("x", 0).await.unwrap_err().0, StatusCode::FORBIDDEN, "团队可见不等于可写");
        let write: UpsertEntryReq = serde_json::from_value(json!({"scope":"project","project_id":"p","path":"a.md","title":"A","content":"x"})).unwrap();
        assert_eq!(upsert_entry(State(hub.clone()), heads["x"].clone(), Json(write)).await.unwrap_err().0, StatusCode::FORBIDDEN);

        let r = sync("d", 28).await.unwrap();
        assert_eq!((&r["pruned"], &r["prune_skipped"]), (&json!(2), &json!(0)), "日常删除照常同步");
        let r = sync("d", 1).await.unwrap();
        assert_eq!((&r["pruned"], &r["prune_skipped"]), (&json!(0), &json!(27)));
        let r = sync("m", 1).await.unwrap();
        assert_eq!((&r["pruned"], &r["prune_skipped"]), (&json!(27), &json!(0)));
        let log: Vec<String> = hub.db().prepare("SELECT actor_id||' '||action FROM audit_logs ORDER BY rowid").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(log, ["d kb.prune", "d kb.prune_skipped", "m kb.prune"]);
    }
}
