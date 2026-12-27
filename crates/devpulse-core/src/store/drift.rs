//! 需求关联与偏离检测报告的 SQLite 存储方法（本机表，不进入多设备同步 change_log）。

use rusqlite::{OptionalExtension, Row, params};

use crate::drift::{
    AcceptanceCriterion, AiAuditResult, DeterministicCheck, DriftReport, TaskRequirementSpec,
    UpsertTaskRequirement, normalize_criteria, normalize_path_rules, normalize_source,
};
use crate::ids::now_ms;
use crate::store::{Result, Store, StoreError};

fn row_to_spec(r: &Row) -> rusqlite::Result<TaskRequirementSpec> {
    let criteria_json: String = r.get(9)?;
    let allowed_json: String = r.get(10)?;
    let forbidden_json: String = r.get(11)?;
    Ok(TaskRequirementSpec {
        task_id: r.get(0)?,
        source: r.get(1)?,
        requirement_id: r.get(2)?,
        requirement_title: r.get(3)?,
        requirement_summary: r.get(4)?,
        baseline_doc_path: r.get(5)?,
        baseline_hash: r.get(6)?,
        baseline_snapshot: r.get(7)?,
        feishu_item_id: r.get(8)?,
        acceptance_criteria: serde_json::from_str::<Vec<AcceptanceCriterion>>(&criteria_json).unwrap_or_default(),
        allowed_paths: serde_json::from_str::<Vec<String>>(&allowed_json).unwrap_or_default(),
        forbidden_paths: serde_json::from_str::<Vec<String>>(&forbidden_json).unwrap_or_default(),
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

fn row_to_report(r: &Row) -> rusqlite::Result<DriftReport> {
    let changed_json: String = r.get(9)?;
    let det_json: String = r.get(10)?;
    let ai_json: Option<String> = r.get(11)?;
    Ok(DriftReport {
        id: r.get(0)?,
        task_id: r.get(1)?,
        project_id: r.get(2)?,
        trigger: r.get(3)?,
        requirement_id: r.get(4)?,
        requirement_title: r.get(5)?,
        target_branch: r.get(6)?,
        base_commit: r.get(7)?,
        head_commit: r.get(8)?,
        changed_files: serde_json::from_str::<Vec<String>>(&changed_json).unwrap_or_default(),
        deterministic_checks: serde_json::from_str::<Vec<DeterministicCheck>>(&det_json).unwrap_or_default(),
        ai_audit: ai_json.and_then(|s| serde_json::from_str::<AiAuditResult>(&s).ok()),
        overall_status: r.get(12)?,
        enforcement_mode: r.get(13)?,
        user_action: r.get(14)?,
        user_note: r.get(15)?,
        kb_doc_path: r.get(16)?,
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
    })
}

const SPEC_COLS: &str = "task_id, source, requirement_id, requirement_title, requirement_summary, \
    baseline_doc_path, baseline_hash, baseline_snapshot, feishu_item_id, \
    acceptance_criteria_json, allowed_paths_json, forbidden_paths_json, created_at, updated_at";

const REPORT_COLS: &str = "id, task_id, project_id, trigger, requirement_id, requirement_title, \
    target_branch, base_commit, head_commit, changed_files_json, deterministic_json, ai_audit_json, \
    overall_status, enforcement_mode, user_action, user_note, kb_doc_path, created_at, updated_at";

impl Store {
    /// 读取某任务关联的需求条目与验收标准。
    pub fn get_task_requirement(&self, task_id: &str) -> Result<Option<TaskRequirementSpec>> {
        let sql = format!("SELECT {SPEC_COLS} FROM task_requirement_links WHERE task_id=?1");
        Ok(self.conn.query_row(&sql, [task_id], row_to_spec).optional()?)
    }

    /// 绑定或更新任务的需求条目、验收标准、路径范围与基线哈希。
    pub fn upsert_task_requirement(&mut self, input: UpsertTaskRequirement) -> Result<TaskRequirementSpec> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND deleted_at IS NULL)",
            [&input.task_id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(StoreError::NotFound(format!("task {}", input.task_id)));
        }

        let source = normalize_source(&input.source);
        let req_id = input.requirement_id.trim().to_string();
        let req_title = input.requirement_title.trim().to_string();
        let req_summary = input.requirement_summary.trim().to_string();
        let baseline_doc_path = input
            .baseline_doc_path
            .as_deref()
            .map(|s| s.trim().replace('\\', "/"))
            .filter(|s| !s.is_empty());
        let baseline_hash = input
            .baseline_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let baseline_snapshot = input
            .baseline_snapshot
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(4000).collect::<String>());
        let feishu_item_id = input
            .feishu_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let criteria = normalize_criteria(input.acceptance_criteria);
        let allowed_paths = normalize_path_rules(input.allowed_paths);
        let forbidden_paths = normalize_path_rules(input.forbidden_paths);

        let now = now_ms();
        let criteria_json = serde_json::to_string(&criteria)?;
        let allowed_json = serde_json::to_string(&allowed_paths)?;
        let forbidden_json = serde_json::to_string(&forbidden_paths)?;

        self.conn.execute(
            "INSERT INTO task_requirement_links (
               task_id, source, requirement_id, requirement_title, requirement_summary,
               baseline_doc_path, baseline_hash, baseline_snapshot, feishu_item_id,
               acceptance_criteria_json, allowed_paths_json, forbidden_paths_json,
               created_at, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13)
             ON CONFLICT(task_id) DO UPDATE SET
               source=excluded.source,
               requirement_id=excluded.requirement_id,
               requirement_title=excluded.requirement_title,
               requirement_summary=excluded.requirement_summary,
               baseline_doc_path=excluded.baseline_doc_path,
               baseline_hash=excluded.baseline_hash,
               baseline_snapshot=excluded.baseline_snapshot,
               feishu_item_id=excluded.feishu_item_id,
               acceptance_criteria_json=excluded.acceptance_criteria_json,
               allowed_paths_json=excluded.allowed_paths_json,
               forbidden_paths_json=excluded.forbidden_paths_json,
               updated_at=excluded.updated_at",
            params![
                input.task_id,
                source,
                req_id,
                req_title,
                req_summary,
                baseline_doc_path,
                baseline_hash,
                baseline_snapshot,
                feishu_item_id,
                criteria_json,
                allowed_json,
                forbidden_json,
                now,
            ],
        )?;

        self.get_task_requirement(&input.task_id)?
            .ok_or_else(|| StoreError::NotFound(format!("task_requirement {}", input.task_id)))
    }

    /// 解除任务的需求绑定。
    pub fn delete_task_requirement(&mut self, task_id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM task_requirement_links WHERE task_id=?1", [task_id])?;
        Ok(())
    }

    /// 仅刷新某任务已绑定的基线文档哈希与快照（走完需求变更流程更新基线后调用）。
    pub fn refresh_task_requirement_baseline(
        &mut self,
        task_id: &str,
        new_hash: &str,
        new_snapshot: Option<&str>,
    ) -> Result<TaskRequirementSpec> {
        let now = now_ms();
        let n = self.conn.execute(
            "UPDATE task_requirement_links
             SET baseline_hash=?1,
                 baseline_snapshot=COALESCE(?2, baseline_snapshot),
                 updated_at=?3
             WHERE task_id=?4",
            params![
                new_hash.trim(),
                new_snapshot.map(|s| s.chars().take(4000).collect::<String>()),
                now,
                task_id
            ],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("task_requirement {task_id}")));
        }
        self.get_task_requirement(task_id)?
            .ok_or_else(|| StoreError::NotFound(format!("task_requirement {task_id}")))
    }

    /// 根据项目 ID 与分支名反查最新关联任务 ID（用于 GitPage 合并分支前自动挂接需求偏离检查）。
    pub fn find_task_by_project_branch(&self, project_id: &str, branch: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT t.id
                 FROM tasks t
                 JOIN sessions s ON s.task_id = t.id
                 WHERE t.project_id = ?1
                   AND t.deleted_at IS NULL
                   AND s.deleted_at IS NULL
                   AND s.branch = ?2
                 ORDER BY s.updated_at DESC, t.updated_at DESC
                 LIMIT 1",
                params![project_id, branch],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// 持久化一份偏离检测报告。
    pub fn save_drift_report(&mut self, report: &DriftReport) -> Result<()> {
        let changed_json = serde_json::to_string(&report.changed_files)?;
        let det_json = serde_json::to_string(&report.deterministic_checks)?;
        let ai_json = report
            .ai_audit
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        self.conn.execute(
            "INSERT INTO task_drift_reports (
               id, task_id, project_id, trigger, requirement_id, requirement_title,
               target_branch, base_commit, head_commit, changed_files_json,
               deterministic_json, ai_audit_json, overall_status, enforcement_mode,
               user_action, user_note, kb_doc_path, created_at, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
             ON CONFLICT(id) DO UPDATE SET
               deterministic_json=excluded.deterministic_json,
               ai_audit_json=excluded.ai_audit_json,
               overall_status=excluded.overall_status,
               enforcement_mode=excluded.enforcement_mode,
               user_action=excluded.user_action,
               user_note=excluded.user_note,
               kb_doc_path=excluded.kb_doc_path,
               updated_at=excluded.updated_at",
            params![
                report.id,
                report.task_id,
                report.project_id,
                report.trigger,
                report.requirement_id,
                report.requirement_title,
                report.target_branch,
                report.base_commit,
                report.head_commit,
                changed_json,
                det_json,
                ai_json,
                report.overall_status,
                report.enforcement_mode,
                report.user_action,
                report.user_note,
                report.kb_doc_path,
                report.created_at,
                report.updated_at,
            ],
        )?;
        Ok(())
    }

    /// 按 ID 读取单份偏离检测报告。
    pub fn get_drift_report(&self, report_id: &str) -> Result<Option<DriftReport>> {
        let sql = format!("SELECT {REPORT_COLS} FROM task_drift_reports WHERE id=?1");
        Ok(self.conn.query_row(&sql, [report_id], row_to_report).optional()?)
    }

    /// 查询某任务的偏离检测报告历史（按时间倒序）。
    pub fn list_drift_reports(&self, task_id: &str, limit: usize) -> Result<Vec<DriftReport>> {
        let sql = format!(
            "SELECT {REPORT_COLS} FROM task_drift_reports WHERE task_id=?1 ORDER BY created_at DESC LIMIT ?2"
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params![task_id, limit.clamp(1, 100) as i64], row_to_report)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// 读取某任务最新一份偏离检测报告。
    pub fn latest_drift_report(&self, task_id: &str) -> Result<Option<DriftReport>> {
        let mut list = self.list_drift_reports(task_id, 1)?;
        Ok(list.pop())
    }

    /// 更新用户对偏离报告的处理决定（如确认继续并记录说明、或发起需求变更流程）。
    pub fn update_drift_report_decision(
        &mut self,
        report_id: &str,
        user_action: &str,
        user_note: Option<&str>,
    ) -> Result<DriftReport> {
        let clean_action = match user_action.trim() {
            "proceeded_with_ack" => "proceeded_with_ack",
            "change_flow_started" => "change_flow_started",
            "blocked" => "blocked",
            "pending" => "pending",
            other => return Err(StoreError::Invalid(format!("不支持的偏离处理动作：{other}"))),
        };
        let note = user_note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(1000).collect::<String>());
        let now = now_ms();
        let n = self.conn.execute(
            "UPDATE task_drift_reports SET user_action=?1, user_note=?2, updated_at=?3 WHERE id=?4",
            params![clean_action, note, now, report_id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("drift_report {report_id}")));
        }
        self.get_drift_report(report_id)?
            .ok_or_else(|| StoreError::NotFound(format!("drift_report {report_id}")))
    }

    /// 回填偏离报告写入的知识库演进记录路径。
    pub fn set_drift_report_kb_path(&mut self, report_id: &str, kb_doc_path: &str) -> Result<DriftReport> {
        let now = now_ms();
        let n = self.conn.execute(
            "UPDATE task_drift_reports SET kb_doc_path=?1, updated_at=?2 WHERE id=?3",
            params![kb_doc_path.trim(), now, report_id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("drift_report {report_id}")));
        }
        self.get_drift_report(report_id)?
            .ok_or_else(|| StoreError::NotFound(format!("drift_report {report_id}")))
    }
}
