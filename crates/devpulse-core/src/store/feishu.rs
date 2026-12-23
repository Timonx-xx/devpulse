//! 飞书文档绑定与条目 SQLite 存储实现（本机表，不进 change_log、不存密钥明文）。

use rusqlite::{OptionalExtension, Row, params};

use crate::feishu::*;
use crate::ids::{new_id, now_ms};
use crate::store::{Result, Store, StoreError};

const BINDING_SELECT: &str = "SELECT id,project_id,doc_url,doc_type,doc_token,table_id,view_id,kind,title,
  sync_to_kb,kb_path,poll_enabled,last_polled_at,last_synced_at,last_revision,last_error,created_at,updated_at,tables_json
  FROM feishu_bindings";

const ITEM_SELECT: &str = "SELECT id,binding_id,project_id,table_id,table_name,source_kind,external_id,item_type,title,content,
  author_name,author_open_id,mentioned_me,status,source_url,revision_hash,linked_task_id,raw_meta,
  source_updated_at,first_seen_at,updated_at
  FROM feishu_items";

fn bad_col(col: usize, v: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, format!("unknown enum {v}").into())
}

fn binding_from_row(r: &Row) -> rusqlite::Result<FeishuBinding> {
    let dt_s: String = r.get(3)?;
    let doc_type = FeishuDocType::parse(&dt_s).ok_or_else(|| bad_col(3, dt_s))?;
    let kind_s: String = r.get(7)?;
    let kind = FeishuDocKind::parse(&kind_s).ok_or_else(|| bad_col(7, kind_s))?;
    let table_raw: String = r.get(5)?;
    let tables_raw: Option<String> = r.get(18)?;
    let tables: Vec<FeishuSubTable> = tables_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    Ok(FeishuBinding {
        id: r.get(0)?,
        project_id: r.get(1)?,
        doc_url: r.get(2)?,
        doc_type,
        doc_token: r.get(4)?,
        table_id: (!table_raw.is_empty()).then_some(table_raw),
        view_id: r.get(6)?,
        kind,
        title: r.get(8)?,
        tables,
        sync_to_kb: r.get::<_, i64>(9)? != 0,
        kb_path: r.get(10)?,
        poll_enabled: r.get::<_, i64>(11)? != 0,
        last_polled_at: r.get(12)?,
        last_synced_at: r.get(13)?,
        last_revision: r.get(14)?,
        last_error: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

fn item_from_row(r: &Row) -> rusqlite::Result<FeishuItem> {
    let sk_s: String = r.get(5)?;
    let source_kind = FeishuItemSource::parse(&sk_s).ok_or_else(|| bad_col(5, sk_s))?;
    let it_s: String = r.get(7)?;
    let item_type = FeishuItemType::parse(&it_s).ok_or_else(|| bad_col(7, it_s))?;
    let st_s: String = r.get(13)?;
    let status = FeishuItemStatus::parse(&st_s).ok_or_else(|| bad_col(13, st_s))?;
    let raw_meta: Option<String> = r.get(17)?;
    Ok(FeishuItem {
        id: r.get(0)?,
        binding_id: r.get(1)?,
        project_id: r.get(2)?,
        table_id: r.get(3)?,
        table_name: r.get(4)?,
        source_kind,
        external_id: r.get(6)?,
        item_type,
        title: r.get(8)?,
        content: r.get(9)?,
        author_name: r.get(10)?,
        author_open_id: r.get(11)?,
        mentioned_me: r.get::<_, i64>(12)? != 0,
        status,
        source_url: r.get(14)?,
        revision_hash: r.get(15)?,
        linked_task_id: r.get(16)?,
        raw_meta: raw_meta.and_then(|s| serde_json::from_str(&s).ok()),
        source_updated_at: r.get(18)?,
        first_seen_at: r.get(19)?,
        updated_at: r.get(20)?,
    })
}

impl Store {
    /// 新增或更新项目级飞书文档绑定（同项目同文档 token + table_id 幂等覆盖配置）。
    pub fn add_feishu_binding(&mut self, input: NewFeishuBinding) -> Result<FeishuBinding> {
        let _ = self.get_project(&input.project_id)?;
        let parsed = parse_feishu_url(&input.doc_url).map_err(StoreError::Invalid)?;
        let table_key = parsed.table_id.clone().unwrap_or_default();
        let now = now_ms();
        let default_title = match input.kind {
            FeishuDocKind::Buglist => format!("Buglist ({})", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
            FeishuDocKind::Requirement => format!("需求文档 ({})", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
            FeishuDocKind::Doc => format!("飞书文档 ({})", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
        };
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(default_title);

        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM feishu_bindings WHERE project_id=?1 AND doc_token=?2 AND table_id=?3",
                params![input.project_id, parsed.doc_token, table_key],
                |r| r.get(0),
            )
            .optional()?;

        let id = if let Some(id) = existing {
            self.conn.execute(
                "UPDATE feishu_bindings SET doc_url=?1,doc_type=?2,view_id=?3,kind=?4,title=?5,sync_to_kb=?6,poll_enabled=?7,updated_at=?8 WHERE id=?9",
                params![
                    parsed.normalized_url,
                    parsed.doc_type.as_str(),
                    parsed.view_id,
                    input.kind.as_str(),
                    title,
                    i64::from(input.sync_to_kb),
                    i64::from(input.poll_enabled),
                    now,
                    id,
                ],
            )?;
            id
        } else {
            let id = new_id();
            self.conn.execute(
                "INSERT INTO feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,view_id,kind,title,sync_to_kb,poll_enabled,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12)",
                params![
                    id,
                    input.project_id,
                    parsed.normalized_url,
                    parsed.doc_type.as_str(),
                    parsed.doc_token,
                    table_key,
                    parsed.view_id,
                    input.kind.as_str(),
                    title,
                    i64::from(input.sync_to_kb),
                    i64::from(input.poll_enabled),
                    now,
                ],
            )?;
            id
        };
        self.get_feishu_binding(&id)
    }

    pub fn get_feishu_binding(&self, id: &str) -> Result<FeishuBinding> {
        self.conn
            .query_row(&format!("{BINDING_SELECT} WHERE id=?1"), [id], binding_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("feishu_binding {id}")))
    }

    pub fn list_feishu_bindings(&self, project_id: Option<&str>) -> Result<Vec<FeishuBinding>> {
        let mut out = Vec::new();
        match project_id {
            Some(pid) => {
                let mut st = self.conn.prepare(&format!("{BINDING_SELECT} WHERE project_id=?1 ORDER BY updated_at DESC"))?;
                for row in st.query_map([pid], binding_from_row)? {
                    out.push(row?);
                }
            }
            None => {
                let mut st = self.conn.prepare(&format!("{BINDING_SELECT} ORDER BY updated_at DESC"))?;
                for row in st.query_map([], binding_from_row)? {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    pub fn update_feishu_binding_opts(
        &mut self,
        id: &str,
        title: Option<&str>,
        kind: Option<FeishuDocKind>,
        sync_to_kb: Option<bool>,
        poll_enabled: Option<bool>,
    ) -> Result<FeishuBinding> {
        let cur = self.get_feishu_binding(id)?;
        let next_title = title.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&cur.title);
        let next_kind = kind.unwrap_or(cur.kind);
        let next_kb = sync_to_kb.unwrap_or(cur.sync_to_kb);
        let next_poll = poll_enabled.unwrap_or(cur.poll_enabled);
        self.conn.execute(
            "UPDATE feishu_bindings SET title=?1,kind=?2,sync_to_kb=?3,poll_enabled=?4,updated_at=?5 WHERE id=?6",
            params![next_title, next_kind.as_str(), i64::from(next_kb), i64::from(next_poll), now_ms(), id],
        )?;
        self.get_feishu_binding(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_feishu_poll_state(
        &mut self,
        id: &str,
        title: Option<&str>,
        table_id: Option<&str>,
        tables: Option<&[FeishuSubTable]>,
        kb_path: Option<&str>,
        revision: Option<&str>,
        synced_kb: bool,
        last_error: Option<&str>,
    ) -> Result<FeishuBinding> {
        let cur = self.get_feishu_binding(id)?;
        let now = now_ms();
        let next_title = title.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&cur.title);
        let next_table = table_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(cur.table_id)
            .unwrap_or_default();
        let next_tables_json = match tables {
            Some(list) => Some(serde_json::to_string(list)?),
            None => (!cur.tables.is_empty()).then(|| serde_json::to_string(&cur.tables)).transpose()?,
        };
        let next_kb = kb_path.map(str::to_string).or(cur.kb_path);
        let next_rev = revision.map(str::to_string).or(cur.last_revision);
        let next_synced = if synced_kb { Some(now) } else { cur.last_synced_at };
        self.conn.execute(
            "UPDATE feishu_bindings SET title=?1,table_id=?2,tables_json=?3,kb_path=?4,last_polled_at=?5,last_synced_at=?6,last_revision=?7,last_error=?8,updated_at=?5 WHERE id=?9",
            params![next_title, next_table, next_tables_json, next_kb, now, next_synced, next_rev, last_error, id],
        )?;
        self.get_feishu_binding(id)
    }

    pub fn remove_feishu_binding(&mut self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM feishu_bindings WHERE id=?1", [id])?;
        Ok(())
    }

    // ---------------------------------------------------------------- items

    /// 轮询写入条目：按 `(binding_id, source_kind, external_id)` 去重并检测内容变更。
    /// 若条目已被用户忽略或已转任务，仅当内容哈希发生实质变化时保留原状态（已转任务不回退）或更新内容。
    pub fn upsert_feishu_item(&mut self, input: UpsertFeishuItem) -> Result<UpsertItemOutcome> {
        let now = now_ms();
        let raw_meta = input.raw_meta.as_ref().and_then(|v| serde_json::to_string(v).ok());
        let mut existing: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT id, revision_hash, status FROM feishu_items WHERE binding_id=?1 AND source_kind=?2 AND external_id=?3",
                params![input.binding_id, input.source_kind.as_str(), input.external_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        // 兼容升级：旧版多维表记录 external_id 不含 `table_id:` 前缀，平滑原地迁移避免重复行
        if existing.is_none()
            && input.source_kind == FeishuItemSource::Record
            && let Some((_, legacy_rec_id)) = input.external_id.rsplit_once(':')
            && let Some((lid, lhash, lstatus)) = self
                .conn
                .query_row(
                    "SELECT id, revision_hash, status FROM feishu_items WHERE binding_id=?1 AND source_kind='record' AND external_id=?2 AND table_id IS NULL",
                    params![input.binding_id, legacy_rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
        {
            self.conn.execute(
                "UPDATE feishu_items SET external_id=?1 WHERE id=?2",
                params![input.external_id, lid],
            )?;
            existing = Some((lid, lhash, lstatus));
        }

        if let Some((id, old_hash, old_status)) = existing {
            let changed = old_hash != input.revision_hash;
            if changed {
                let next_status = if old_status == "dismissed" { "open" } else { old_status.as_str() };
                self.conn.execute(
                    "UPDATE feishu_items SET table_id=?1,table_name=?2,item_type=?3,title=?4,content=?5,author_name=?6,author_open_id=?7,
                     mentioned_me=?8,status=?9,source_url=?10,revision_hash=?11,raw_meta=?12,source_updated_at=?13,updated_at=?14
                     WHERE id=?15",
                    params![
                        input.table_id,
                        input.table_name,
                        input.item_type.as_str(),
                        input.title,
                        input.content,
                        input.author_name,
                        input.author_open_id,
                        i64::from(input.mentioned_me),
                        next_status,
                        input.source_url,
                        input.revision_hash,
                        raw_meta,
                        input.source_updated_at,
                        now,
                        id,
                    ],
                )?;
            }
            let item = self.get_feishu_item(&id)?;
            return Ok(UpsertItemOutcome {
                item,
                is_new: false,
                content_changed: changed,
            });
        }

        let id = new_id();
        self.conn.execute(
            "INSERT INTO feishu_items(id,binding_id,project_id,table_id,table_name,source_kind,external_id,item_type,title,content,
             author_name,author_open_id,mentioned_me,status,source_url,revision_hash,raw_meta,
             source_updated_at,first_seen_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'open',?14,?15,?16,?17,?18,?18)",
            params![
                id,
                input.binding_id,
                input.project_id,
                input.table_id,
                input.table_name,
                input.source_kind.as_str(),
                input.external_id,
                input.item_type.as_str(),
                input.title,
                input.content,
                input.author_name,
                input.author_open_id,
                i64::from(input.mentioned_me),
                input.source_url,
                input.revision_hash,
                raw_meta,
                input.source_updated_at,
                now,
            ],
        )?;
        let item = self.get_feishu_item(&id)?;
        Ok(UpsertItemOutcome {
            item,
            is_new: true,
            content_changed: false,
        })
    }

    pub fn get_feishu_item(&self, id: &str) -> Result<FeishuItem> {
        self.conn
            .query_row(&format!("{ITEM_SELECT} WHERE id=?1"), [id], item_from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("feishu_item {id}")))
    }

    pub fn list_feishu_items(&self, project_id: Option<&str>, binding_id: Option<&str>) -> Result<Vec<FeishuItem>> {
        let mut out = Vec::new();
        match (project_id, binding_id) {
            (_, Some(bid)) => {
                let mut st = self.conn.prepare(&format!("{ITEM_SELECT} WHERE binding_id=?1 ORDER BY mentioned_me DESC, source_updated_at DESC, updated_at DESC LIMIT 1000"))?;
                for row in st.query_map([bid], item_from_row)? {
                    out.push(row?);
                }
            }
            (Some(pid), None) => {
                let mut st = self.conn.prepare(&format!("{ITEM_SELECT} WHERE project_id=?1 ORDER BY mentioned_me DESC, source_updated_at DESC, updated_at DESC LIMIT 1000"))?;
                for row in st.query_map([pid], item_from_row)? {
                    out.push(row?);
                }
            }
            (None, None) => {
                let mut st = self.conn.prepare(&format!("{ITEM_SELECT} ORDER BY mentioned_me DESC, source_updated_at DESC, updated_at DESC LIMIT 1000"))?;
                for row in st.query_map([], item_from_row)? {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    pub fn set_feishu_item_status(&mut self, id: &str, status: FeishuItemStatus, linked_task_id: Option<&str>) -> Result<FeishuItem> {
        let cur = self.get_feishu_item(id)?;
        let next_task = match status {
            FeishuItemStatus::Converted => linked_task_id.map(str::to_string).or(cur.linked_task_id),
            _ => cur.linked_task_id,
        };
        self.conn.execute(
            "UPDATE feishu_items SET status=?1, linked_task_id=?2, updated_at=?3 WHERE id=?4",
            params![status.as_str(), next_task, now_ms(), id],
        )?;
        self.get_feishu_item(id)
    }

    pub fn count_open_feishu_mentions(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM feishu_items WHERE status='open' AND mentioned_me=1",
            [],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;
    use serde_json::json;

    #[test]
    fn feishu_bindings_and_items_lifecycle() {
        let mut s = Store::open_in_memory().unwrap();
        let p = s.add_project("demo", "/tmp/demo", None).unwrap();

        let b = s
            .add_feishu_binding(NewFeishuBinding {
                project_id: p.project.id.clone(),
                doc_url: "https://acme.feishu.cn/base/App12345?table=tbl01&view=vew01".into(),
                kind: FeishuDocKind::Buglist,
                title: Some("线上 Buglist".into()),
                sync_to_kb: true,
                poll_enabled: true,
            })
            .unwrap();
        assert_eq!(b.doc_type, FeishuDocType::Bitable);
        assert_eq!(b.table_id.as_deref(), Some("tbl01"));

        // 幂等重复绑定更新同一行
        let b2 = s
            .add_feishu_binding(NewFeishuBinding {
                project_id: p.project.id.clone(),
                doc_url: "https://acme.feishu.cn/base/App12345?table=tbl01".into(),
                kind: FeishuDocKind::Buglist,
                title: Some("核心 Buglist".into()),
                sync_to_kb: true,
                poll_enabled: true,
            })
            .unwrap();
        assert_eq!(b.id, b2.id);
        assert_eq!(b2.title, "核心 Buglist");

        // 条目写入、幂等与变更检测
        let r1 = s
            .upsert_feishu_item(UpsertFeishuItem {
                binding_id: b.id.clone(),
                project_id: p.project.id.clone(),
                table_id: Some("tbl01".into()),
                table_name: Some("buglist 二期".into()),
                source_kind: FeishuItemSource::Record,
                external_id: "tbl01:rec_1".into(),
                item_type: FeishuItemType::Bug,
                title: "登录超时".into(),
                content: "重试一次后恢复".into(),
                author_name: Some("李四".into()),
                author_open_id: Some("ou_abc".into()),
                mentioned_me: true,
                source_url: "https://acme.feishu.cn/base/App12345?table=tbl01&record=rec_1".into(),
                revision_hash: "h1".into(),
                raw_meta: Some(json!({"priority": "P1"})),
                source_updated_at: 1000,
            })
            .unwrap();
        assert!(r1.is_new && !r1.content_changed);
        assert_eq!(r1.item.table_name.as_deref(), Some("buglist 二期"));
        assert_eq!(s.count_open_feishu_mentions().unwrap(), 1);

        // 同哈希幂等
        let r2 = s
            .upsert_feishu_item(UpsertFeishuItem {
                binding_id: b.id.clone(),
                project_id: p.project.id.clone(),
                table_id: Some("tbl01".into()),
                table_name: Some("buglist 二期".into()),
                source_kind: FeishuItemSource::Record,
                external_id: "tbl01:rec_1".into(),
                item_type: FeishuItemType::Bug,
                title: "登录超时".into(),
                content: "重试一次后恢复".into(),
                author_name: Some("李四".into()),
                author_open_id: Some("ou_abc".into()),
                mentioned_me: true,
                source_url: "https://acme.feishu.cn/base/App12345?table=tbl01&record=rec_1".into(),
                revision_hash: "h1".into(),
                raw_meta: Some(json!({"priority": "P1"})),
                source_updated_at: 1000,
            })
            .unwrap();
        assert!(!r2.is_new && !r2.content_changed);

        // 忽略后内容变更重新唤醒为 open
        s.set_feishu_item_status(&r1.item.id, FeishuItemStatus::Dismissed, None).unwrap();
        let r3 = s
            .upsert_feishu_item(UpsertFeishuItem {
                binding_id: b.id.clone(),
                project_id: p.project.id.clone(),
                table_id: Some("tbl01".into()),
                table_name: Some("buglist 二期".into()),
                source_kind: FeishuItemSource::Record,
                external_id: "tbl01:rec_1".into(),
                item_type: FeishuItemType::Bug,
                title: "登录超时（必现）".into(),
                content: "补充复现步骤".into(),
                author_name: Some("李四".into()),
                author_open_id: Some("ou_abc".into()),
                mentioned_me: true,
                source_url: "https://acme.feishu.cn/base/App12345?table=tbl01&record=rec_1".into(),
                revision_hash: "h2".into(),
                raw_meta: Some(json!({"priority": "P0"})),
                source_updated_at: 2000,
            })
            .unwrap();
        assert!(r3.content_changed);
        assert_eq!(r3.item.status, FeishuItemStatus::Open);

        // 一键转任务关联 task_id
        let t = s
            .create_task(&NewTask {
                title: Some("[Bug] 登录超时".into()),
                project_id: Some(p.project.id.clone()),
                ..Default::default()
            })
            .unwrap();
        let converted = s
            .set_feishu_item_status(&r1.item.id, FeishuItemStatus::Converted, Some(&t.task.id))
            .unwrap();
        assert_eq!(converted.status, FeishuItemStatus::Converted);
        assert_eq!(converted.linked_task_id.as_deref(), Some(t.task.id.as_str()));
        assert_eq!(s.count_open_feishu_mentions().unwrap(), 0);

        // 删除绑定级联清理条目
        s.remove_feishu_binding(&b.id).unwrap();
        assert!(s.list_feishu_items(Some(&p.project.id), None).unwrap().is_empty());
    }
}
