//! 已确认需求拆解批次与条目的本机 SQLite 存储实现。
//!
//! 人工确认闸约束：本模块所有写入方法仅在用户明确点击「确认」后调用；
//! 本机表不进入 `change_log`，绝不把需求原文同步到远端。

use rusqlite::{OptionalExtension, Row, params};

use crate::ids::{new_id, now_ms};
use crate::requirements::*;
use crate::store::{Result, Store, StoreError};

fn bad_col(col: usize, v: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, format!("unknown enum {v}").into())
}

fn item_from_row(r: &Row) -> rusqlite::Result<RequirementRecord> {
    let dm_s: String = r.get(11)?;
    let dispatch_mode = RequirementDispatchMode::parse(&dm_s).ok_or_else(|| bad_col(11, dm_s))?;
    let ac_raw: String = r.get(6)?;
    let acceptance_criteria: Vec<String> = serde_json::from_str(&ac_raw).unwrap_or_default();
    Ok(RequirementRecord {
        id: r.get(0)?,
        batch_id: r.get(1)?,
        project_id: r.get(2)?,
        code: r.get(3)?,
        title: r.get(4)?,
        description: r.get(5)?,
        acceptance_criteria,
        source_quote: r.get(7)?,
        source_anchor: r.get(8)?,
        suggested_end: r.get(9)?,
        suggested_module: r.get(10)?,
        priority: r.get(12)?,
        dispatch_mode,
        assignee_user_id: r.get(13)?,
        assignee_name: r.get(14)?,
        bitable_binding_id: r.get(15)?,
        bitable_record_id: r.get(16)?,
        bitable_url: r.get(17)?,
        bitable_status: r.get(18)?,
        bitable_error: r.get(19)?,
        capsule_id: r.get(20)?,
        capsule_no: r.get(21)?,
        linked_task_id: r.get(22)?,
        status: r.get(23)?,
        writeback_status: r.get(24)?,
        created_at: r.get(25)?,
        updated_at: r.get(26)?,
    })
}

const ITEM_SELECT: &str = "
SELECT id, batch_id, project_id, code, title, description, acceptance_criteria_json,
       source_quote, source_anchor, suggested_end, suggested_module, dispatch_mode,
       priority, assignee_user_id, assignee_name, bitable_binding_id, bitable_record_id,
       bitable_url, bitable_status, bitable_error, capsule_id, capsule_no, linked_task_id,
       status, writeback_status, created_at, updated_at
FROM requirement_items
";

impl Store {
    /// 将人工确认通过的拆解批次与条目原子落库到本机 SQLite。
    pub fn insert_confirmed_requirement_batch(
        &mut self,
        input: ConfirmedRequirementBatchInsert,
    ) -> Result<RequirementBatch> {
        self.confirm_requirement_batch(input, None)
    }

    pub fn confirm_requirement_batch(
        &mut self,
        input: ConfirmedRequirementBatchInsert,
        operation: Option<&super::bitable::Operation>,
    ) -> Result<RequirementBatch> {
        let _ = self.get_project(&input.project_id)?;
        let title = input.title.trim();
        if title.is_empty() {
            return Err(StoreError::Invalid("批次标题不能为空".into()));
        }
        if input.items.is_empty() {
            return Err(StoreError::Invalid("请至少保留 1 条已确认需求条目".into()));
        }
        let now = now_ms();
        let batch_id = new_id();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO requirement_batches
             (id, project_id, title, source_kind, source_title, source_ref, source_url, agent, target_binding_id, confirmed_at, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10,?10)",
            params![
                batch_id,
                input.project_id,
                title,
                input.source_kind.as_str(),
                input.source_title.trim(),
                input.source_ref,
                input.source_url,
                input.agent,
                input.target_binding_id,
                now,
            ],
        )?;

        let mut records = Vec::with_capacity(input.items.len());
        for (idx, row) in input.items.into_iter().enumerate() {
            let item_id = new_id();
            let code = {
                let c = row.item.code.trim();
                if c.is_empty() {
                    format!("REQ-{:02}", idx + 1)
                } else {
                    c.to_string()
                }
            };
            let item_title = row.item.title.trim().to_string();
            if item_title.is_empty() {
                return Err(StoreError::Invalid(format!("第 {} 条需求标题不能为空", idx + 1)));
            }
            let ac_json = serde_json::to_string(&row.item.acceptance_criteria)?;
            let priority = normalize_priority(&row.item.priority);
            tx.execute(
                "INSERT INTO requirement_items
                 (id, batch_id, project_id, code, title, description, acceptance_criteria_json,
                  source_quote, source_anchor, suggested_end, suggested_module, priority,
                  dispatch_mode, assignee_user_id, assignee_name, bitable_binding_id,
                  bitable_record_id, bitable_url, bitable_status, bitable_error,
                  capsule_id, capsule_no, linked_task_id, status, writeback_status, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,NULL,?23,NULL,?24,?24)",
                params![
                    item_id,
                    batch_id,
                    input.project_id,
                    code,
                    item_title,
                    row.item.description.trim(),
                    ac_json,
                    row.item.source_quote.trim(),
                    row.item.source_anchor,
                    row.item.suggested_end.trim(),
                    row.item.suggested_module.trim(),
                    priority,
                    row.item.dispatch_mode.as_str(),
                    row.item.assignee_user_id,
                    row.item.assignee_name,
                    row.bitable_binding_id,
                    row.bitable_record_id,
                    row.bitable_url,
                    row.bitable_status,
                    row.bitable_error,
                    row.capsule_id,
                    row.capsule_no,
                    row.status,
                    now,
                ],
            )?;
            let rec = tx.query_row(&format!("{ITEM_SELECT} WHERE id=?1"), [&item_id], item_from_row)?;
            records.push(rec);
        }
        let batch = RequirementBatch {
            id: batch_id,
            project_id: input.project_id,
            title: title.to_string(),
            source_kind: input.source_kind,
            source_title: input.source_title.trim().to_string(),
            source_ref: input.source_ref,
            source_url: input.source_url,
            agent: input.agent,
            target_binding_id: input.target_binding_id,
            confirmed_at: now,
            created_at: now,
            updated_at: now,
            items: records,
        };
        if let Some(op) = operation {
            op.finish(&tx, &batch)?;
        }
        tx.commit()?;
        Ok(batch)
    }

    /// 列出指定项目的已确认需求拆解批次（按确认时间倒序）。
    pub fn list_requirement_batches(&self, project_id: &str) -> Result<Vec<RequirementBatch>> {
        let mut st = self.conn.prepare(
            "SELECT id, project_id, title, source_kind, source_title, source_ref, source_url,
                    agent, target_binding_id, confirmed_at, created_at, updated_at
             FROM requirement_batches
             WHERE project_id=?1
             ORDER BY confirmed_at DESC, id DESC
             LIMIT 50",
        )?;
        let raw_batches: Vec<RequirementBatch> = st
            .query_map([project_id], |r| {
                let sk_s: String = r.get(3)?;
                let source_kind = RequirementSourceKind::parse(&sk_s).ok_or_else(|| bad_col(3, sk_s))?;
                Ok(RequirementBatch {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    title: r.get(2)?,
                    source_kind,
                    source_title: r.get(4)?,
                    source_ref: r.get(5)?,
                    source_url: r.get(6)?,
                    agent: r.get(7)?,
                    target_binding_id: r.get(8)?,
                    confirmed_at: r.get(9)?,
                    created_at: r.get(10)?,
                    updated_at: r.get(11)?,
                    items: Vec::new(),
                })
            })?
            .collect::<std::result::Result<_, _>>()?;

        let mut out = Vec::with_capacity(raw_batches.len());
        let mut item_st = self
            .conn
            .prepare(&format!("{ITEM_SELECT} WHERE batch_id=?1 ORDER BY code ASC, created_at ASC"))?;
        for mut b in raw_batches {
            b.items = item_st
                .query_map([&b.id], item_from_row)?
                .collect::<std::result::Result<_, _>>()?;
            out.push(b);
        }
        Ok(out)
    }

    pub fn get_requirement_item(&self, item_id: &str) -> Result<RequirementRecord> {
        self.conn
            .query_row(&format!("{ITEM_SELECT} WHERE id=?1"), [item_id], item_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("requirement_item {item_id}")))
    }

    /// 更新单条本地已确认需求条目的状态、关联任务与回写结果。
    pub fn update_requirement_item_status(
        &mut self,
        item_id: &str,
        status: &str,
        linked_task_id: Option<&str>,
        writeback_status: Option<&str>,
    ) -> Result<RequirementRecord> {
        let clean_status = status.trim();
        if !matches!(clean_status, "pool" | "open" | "accepted" | "done" | "declined") {
            return Err(StoreError::Invalid(format!("非法需求状态：{clean_status}")));
        }
        let now = now_ms();
        let changed = self.conn.execute(
            "UPDATE requirement_items
             SET status=?1,
                 linked_task_id=COALESCE(?2, linked_task_id),
                 writeback_status=COALESCE(?3, writeback_status),
                 updated_at=?4
             WHERE id=?5",
            params![clean_status, linked_task_id, writeback_status, now, item_id],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!("requirement_item {item_id}")));
        }
        self.get_requirement_item(item_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirement_batch_persists_only_after_confirm_and_tracks_status() {
        let mut s = Store::open_in_memory().unwrap();
        let p = s.add_project("devpulse", "/tmp/dp", None).unwrap();
        let pid = p.project.id.clone();
        assert!(s.list_requirement_batches(&pid).unwrap().is_empty());

        let (operation, _) = s.begin_confirmation(&pid, Some("submit"), &"payload").unwrap();
        let batch = s
            .confirm_requirement_batch(ConfirmedRequirementBatchInsert {
                project_id: pid.clone(),
                title: "需求流程①拆解".into(),
                source_kind: RequirementSourceKind::LocalFile,
                source_title: "prd-v1.md".into(),
                source_ref: Some("prd-v1.md".into()),
                source_url: None,
                agent: Some("codex".into()),
                target_binding_id: None,
                items: vec![ConfirmedRequirementItemInsert {
                    item: RequirementDraftItem {
                        code: "REQ-01".into(),
                        title: "支持本地文档导入".into(),
                        description: "读取 md/docx".into(),
                        acceptance_criteria: vec!["可解析标题".into(), "保留原文溯源".into()],
                        source_quote: "支持本地文件和飞书文档导入".into(),
                        source_anchor: Some("§1.1".into()),
                        suggested_end: "桌面端".into(),
                        suggested_module: "requirements".into(),
                        priority: "P0".into(),
                        dispatch_mode: RequirementDispatchMode::Pool,
                        assignee_user_id: None,
                        assignee_name: None,
                        assignee_open_id: None,
                    },
                    bitable_binding_id: None,
                    bitable_record_id: Some("rec_1".into()),
                    bitable_url: Some("https://acme.feishu.cn/base/App1?table=tbl1&record=rec_1".into()),
                    bitable_status: "written".into(),
                    bitable_error: None,
                    capsule_id: None,
                    capsule_no: None,
                    status: "open".into(),
                }],
            },Some(&operation))
            .unwrap();
        drop(operation);
        let (_, reply) = s.begin_confirmation(&pid, Some("submit"), &"payload").unwrap();
        assert_eq!(
            serde_json::from_str::<RequirementBatch>(&reply.unwrap()).unwrap(),
            batch
        );
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].code, "REQ-01");
        assert_eq!(batch.items[0].acceptance_criteria.len(), 2);

        let updated = s
            .update_requirement_item_status(&batch.items[0].id, "done", None, Some("written_done"))
            .unwrap();
        assert_eq!(updated.status, "done");
        assert_eq!(updated.writeback_status.as_deref(), Some("written_done"));

        let listed = s.list_requirement_batches(&pid).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].items[0].status, "done");
    }
}
