//! 多人协作单：一个需求（父胶囊）拆成每人一个子任务（子胶囊）。
//!
//! 子任务就是普通的单负责人胶囊，照常认领、释放、派活、完成。父胶囊没有负责人，
//! 状态只由子任务推导；任何修改子任务状态的入口都会经过
//! `feishu_sync::enqueue_writeback_in_tx`，由它转到 [`after_subtask_change`] 在同一事务内汇总。

use std::collections::BTreeSet;

use super::*;
use serde::Serialize;
use devpulse_feishu::api::FeishuBotApi;
use devpulse_feishu::card::{ButtonStyle, CardButton, CardOut, CardTemplate, card_callback_response};
use devpulse_feishu::collab::{CollabSplit, subtask_title};
use devpulse_feishu::intake_fields::{IntakeFieldConfig, resolve_status_group_transition};
use devpulse_feishu::parser::{BitableSchemaHint, extract_bitable_cell, is_placeholder_feishu_name};
use devpulse_feishu::{ChatKind, ChatPlace};

pub(crate) const SUBTASK_KIND: &str = "feishu_subtask";
pub(crate) const SYNC_STAGE: &str = "collab_sync";
/// 汇总产生的通知统一使用的触发方，便于后台按序推送。
const ACTOR: &str = "hub-collab";
const CONFIRM_TTL_MS: i64 = 10 * 60_000;
const CARD_RETRY_WINDOW_MS: i64 = 10 * 60_000;
const RESERVE_REMIND_MS: i64 = 24 * 3_600_000;

/// 须在 `ensure_m3_migrations` 之后执行：后者可能重建 `capsules` 表。
pub(crate) fn ensure_migrations(conn: &Connection) -> rusqlite::Result<()> {
    let caps: Vec<String> = conn.prepare("PRAGMA table_info(capsules)")?.query_map([], |r| r.get(1))?.collect::<Result<_, _>>()?;
    // parent_id 不加外键：恢复副本时子任务可能先于父胶囊写入
    for (name, ddl) in [
        ("parent_id", "TEXT"),
        ("is_parent", "INTEGER NOT NULL DEFAULT 0"),
        ("subtask_seq", "INTEGER"),
        ("role_label", "TEXT"),
        ("cancelled_with_parent", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !caps.iter().any(|c| c == name) {
            conn.execute(&format!("ALTER TABLE capsules ADD COLUMN {name} {ddl}"), [])?;
        }
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_capsules_parent ON capsules(parent_id, subtask_seq) WHERE parent_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_capsules_is_parent ON capsules(project_id, status, updated_at DESC) WHERE is_parent = 1;",
    )
}

pub(crate) fn project_enabled(db: &Connection, project_id: &str) -> bool {
    db.query_row("SELECT multi_assignee_enabled FROM hub_projects WHERE id=?1", [project_id], |r| r.get::<_, i64>(0))
        .is_ok_and(|v| v != 0)
}

/// 子任务所属的父胶囊；普通胶囊与父胶囊返回 `None`。
pub(crate) fn parent_of(db: &Connection, capsule_id: &str) -> rusqlite::Result<Option<String>> {
    Ok(db.query_row("SELECT parent_id FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0)).optional()?.flatten())
}

pub(crate) fn is_parent(db: &Connection, capsule_id: &str) -> rusqlite::Result<bool> {
    Ok(db.query_row("SELECT is_parent FROM capsules WHERE id=?1", [capsule_id], |r| r.get::<_, i64>(0)).optional()? == Some(1))
}

/// 属于协作单（父或子）：取消只限提单人和管理员，负责人只能释放。
pub(crate) fn is_collab(db: &Connection, capsule_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM capsules WHERE id=?1 AND (is_parent=1 OR parent_id IS NOT NULL))",
        [capsule_id],
        |r| r.get(0),
    )
}

/// 预留给某位尚未绑定成员的子任务：返回预留人 (open_id, 姓名)。
pub(crate) fn reserved_for(db: &Connection, capsule_id: &str) -> rusqlite::Result<Option<(String, String)>> {
    db.query_row(
        "SELECT intended_assignee_open_id, COALESCE(json_extract(source_meta_json,'$.intended_assignee_name'),'')
         FROM capsules WHERE id=?1 AND parent_id IS NOT NULL AND status='pool' AND to_user IS NULL
           AND COALESCE(intended_assignee_open_id,'')<>''",
        [capsule_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Progress {
    /// 不含已取消的子任务。
    pub total: i64,
    pub done: i64,
    pub active: i64,
    /// 已指派或预留，等本人接手。
    pub waiting: i64,
    /// 公开待认领，无人负责。
    pub unclaimed: i64,
    pub cancelled: i64,
}

impl Progress {
    fn status(self, whole_cancelled: bool) -> &'static str {
        if whole_cancelled || (self.total == 0 && self.cancelled > 0) {
            "cancelled"
        } else if self.total > 0 && self.done == self.total {
            "done"
        } else {
            "tracking"
        }
    }
}

pub(crate) fn progress(db: &Connection, parent_id: &str) -> rusqlite::Result<Progress> {
    let mut p = Progress::default();
    let mut st = db.prepare_cached(
        "SELECT status, COALESCE(intended_assignee_open_id,'')<>'', COUNT(*) FROM capsules WHERE parent_id=?1 GROUP BY 1,2",
    )?;
    for row in st.query_map([parent_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?)))? {
        let (status, reserved, n) = row?;
        match (status.as_str(), reserved) {
            ("cancelled", _) => p.cancelled += n,
            ("done", _) => p.done += n,
            ("accepted", _) => p.active += n,
            ("pool", false) => p.unclaimed += n,
            _ => p.waiting += n,
        }
    }
    p.total = p.done + p.active + p.waiting + p.unclaimed;
    Ok(p)
}

/// 由子任务推导父胶囊状态。子任务从不物理删除，数量少于建单人数说明副本只恢复了一部分，此时不自动收尾。
fn derive_status(db: &Connection, parent_id: &str) -> rusqlite::Result<&'static str> {
    let p = progress(db, parent_id)?;
    let meta = load_meta(db, parent_id)?;
    let expected = meta.get("collab_key").and_then(Value::as_str).map_or(0, |k| k.split(',').count() as i64);
    let whole = meta_flag(&meta, "collab_cancelled");
    Ok(if !whole && p.total + p.cancelled < expected { "tracking" } else { p.status(whole) })
}

pub(crate) struct Subtask {
    pub id: String,
    pub no: i64,
    pub title: String,
    pub status: String,
    pub role: Option<String>,
    pub to_user: Option<String>,
    /// 当前负责人或预留人姓名。
    pub holder: Option<String>,
    /// 当前负责人（未接手时为预留人）的飞书 open_id。
    pub open_id: Option<String>,
    pub updated_at: i64,
}

pub(crate) fn subtasks(db: &Connection, parent_id: &str) -> rusqlite::Result<Vec<Subtask>> {
    db.prepare_cached(
        "SELECT c.id,c.no,c.title,c.status,c.role_label,c.to_user,
                COALESCE(u.display_name, CASE WHEN COALESCE(c.intended_assignee_open_id,'')<>'' THEN json_extract(c.source_meta_json,'$.intended_assignee_name') END),
                CASE WHEN c.to_user IS NULL THEN NULLIF(c.intended_assignee_open_id,'') ELSE b.open_id END,
                c.updated_at
         FROM capsules c LEFT JOIN users u ON u.id=c.to_user LEFT JOIN feishu_member_bindings b ON b.user_id=c.to_user
         WHERE c.parent_id=?1 ORDER BY c.subtask_seq",
    )?
    .query_map([parent_id], |r| {
        Ok(Subtask {
            id: r.get(0)?,
            no: r.get(1)?,
            title: r.get(2)?,
            status: r.get(3)?,
            role: r.get(4)?,
            to_user: r.get(5)?,
            holder: r.get(6)?,
            open_id: r.get(7)?,
            updated_at: r.get(8)?,
        })
    })?
    .collect()
}

fn load_meta(db: &Connection, capsule_id: &str) -> rusqlite::Result<serde_json::Map<String, Value>> {
    let raw: Option<String> =
        db.query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0)).optional()?.flatten();
    Ok(raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default())
}

fn save_meta(db: &Connection, capsule_id: &str, meta: &serde_json::Map<String, Value>) -> rusqlite::Result<()> {
    let raw = serde_json::to_string(meta).unwrap_or_else(|_| "{}".into());
    db.execute("UPDATE capsules SET source_meta_json=?1 WHERE id=?2", params![raw, capsule_id]).map(|_| ())
}

pub(crate) fn set_meta(db: &Connection, capsule_id: &str, key: &str, value: Option<Value>) -> rusqlite::Result<()> {
    let mut meta = load_meta(db, capsule_id)?;
    match value {
        Some(v) => meta.insert(key.into(), v),
        None => meta.remove(key),
    };
    save_meta(db, capsule_id, &meta)
}

fn meta_flag(meta: &serde_json::Map<String, Value>, key: &str) -> bool {
    meta.get(key).and_then(Value::as_bool) == Some(true)
}

fn add_event(tx: &Connection, id: &str, user: &str, kind: &str, body: &str, name: Option<&str>, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![new_id(), id, user, kind, body, name, now],
    )
    .map(|_| ())
}

/// 需求提单人对应的团队成员（已绑定时）。
fn reporter_uid(db: &Connection, capsule_id: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT COALESCE((SELECT id FROM users WHERE id=c.from_user), b.user_id)
         FROM capsules c LEFT JOIN feishu_member_bindings b ON b.open_id=NULLIF(c.reporter_open_id,'') WHERE c.id=?1",
        [capsule_id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// 推进父卡版本；旧按钮全部失效，由后台按最新版本刷新。
fn bump_parent_card(tx: &rusqlite::Transaction<'_>, parent_id: &str, stage: &str, now: i64) -> rusqlite::Result<()> {
    let rev: Option<i64> = tx
        .query_row("SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1", [parent_id], |r| r.get(0))
        .optional()?;
    let Some(rev) = rev else { return Ok(()) };
    tx.execute(
        "UPDATE feishu_capsule_card_tokens SET consumed_at=?1 WHERE capsule_id=?2 AND consumed_at IS NULL",
        params![now, parent_id],
    )?;
    tx.execute(
        "UPDATE feishu_capsule_cards SET card_stage=?1, card_revision=?2, active_dispatch_id=NULL, updated_at=?3 WHERE capsule_id=?4",
        params![stage, rev + 1, now, parent_id],
    )?;
    let actions: &[&'static str] = match stage {
        "collab" => &["collab_cancel"],
        "collab_confirm" => &["collab_cancel_yes", "collab_cancel_no"],
        _ => &[],
    };
    feishu_bot::issue_capsule_card_tokens_in_tx(tx, parent_id, rev + 1, actions)?;
    Ok(())
}

/// 子任务变化后，在同一事务内重算父胶囊：状态、动态、通知、父卡与多维表回写。
pub(crate) fn after_subtask_change(tx: &rusqlite::Transaction<'_>, parent_id: &str) -> rusqlite::Result<()> {
    let row: Option<(i64, String, String)> = tx
        .query_row("SELECT no, status, title FROM capsules WHERE id=?1 AND is_parent=1", [parent_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    // 恢复副本中途可能只有子任务，等父胶囊到齐后由对账补算
    let Some((no, old, title)) = row else { return Ok(()) };
    let now = now_ms();
    tx.execute(
        "UPDATE capsules SET cancelled_with_parent=0 WHERE parent_id=?1 AND cancelled_with_parent=1 AND status<>'cancelled'",
        [parent_id],
    )?;
    let next = derive_status(tx, parent_id)?;
    tx.execute("UPDATE capsules SET status=?1, updated_at=?2 WHERE id=?3", params![next, now, parent_id])?;
    if next != old {
        add_event(tx, parent_id, "feishu-sync", "status", next, Some("子任务汇总"), now)?;
        let mut targets: BTreeSet<String> = reporter_uid(tx, parent_id)?.into_iter().collect();
        if next != "tracking" {
            targets.extend(subtasks(tx, parent_id)?.into_iter().filter_map(|s| s.to_user));
        }
        for uid in targets {
            push_event(tx, &uid, ACTOR, "capsule_status", parent_id, &format!("#H-{no} 状态已更新"), &title)?;
        }
    }
    bump_parent_card(tx, parent_id, if next == "tracking" { "collab" } else { next }, now)?;
    feishu_sync::enqueue_writeback_in_tx(tx, parent_id, SYNC_STAGE, json!({}))?;
    Ok(())
}

pub(crate) struct Intake<'a> {
    pub split: &'a CollabSplit,
    pub chat_id: Option<&'a str>,
    pub message_id: &'a str,
    pub reporter_open_id: &'a str,
    pub reporter_name: &'a str,
    /// 负责人列为人员列时，建记录时已写入的 open_id。
    pub written: Vec<String>,
}

/// 把刚建好的单人胶囊原地转为父胶囊并生成子任务。重复调用时直接返回。
/// 轮询可能抢先建单并已有人接手，此时接手人的进度并入他自己的子任务。
pub(crate) fn split_in_tx(tx: &rusqlite::Transaction<'_>, capsule_id: &str, intake: &Intake) -> rusqlite::Result<()> {
    if is_parent(tx, capsule_id)? {
        return Ok(());
    }
    #[allow(clippy::type_complexity)]
    let (no, from_user, holder, status, claimed_at, title, body, pid, url, category): (
        i64, String, Option<String>, String, Option<i64>, String, String, String, Option<String>, Option<String>,
    ) = tx.query_row(
        "SELECT no,from_user,to_user,status,claimed_at,title,body,project_id,source_url,category FROM capsules WHERE id=?1",
        [capsule_id],
        |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
        },
    )?;
    let now = now_ms();
    let mut meta = load_meta(tx, capsule_id)?;
    let shared: Vec<(String, Value)> = ["reporter_open_id", "reporter_name", "reporter_unbound", "reporter_user_id", "chat_name", "priority"]
        .iter()
        .filter_map(|k| meta.get(*k).map(|v| (k.to_string(), v.clone())))
        .collect();
    for k in ["assignee_name", "assignee_open_ids", "assignee_unbound", "intended_assignee_open_id", "intended_assignee_name"] {
        meta.remove(k);
    }
    meta.insert("collab_key".into(), json!(intake.split.members_key()));
    meta.insert("last_written".into(), json!(intake.written));
    save_meta(tx, capsule_id, &meta)?;
    tx.execute(
        "UPDATE capsules SET is_parent=1, status='tracking', to_user=NULL, claimed_at=NULL, intended_assignee_open_id=NULL, updated_at=?1 WHERE id=?2",
        params![now, capsule_id],
    )?;
    add_event(tx, capsule_id, &from_user, "status", "tracking", Some(intake.reporter_name), now)?;
    let card = |id: &str, stage: &str, oid: Option<&str>, name: Option<&str>| -> rusqlite::Result<()> {
        let Some(chat) = intake.chat_id else { return Ok(()) };
        tx.execute(
            "INSERT OR REPLACE INTO feishu_capsule_cards
             (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,
              intended_assignee_open_id,intended_assignee_name,card_stage,card_revision,updated_at)
             VALUES (?1,?2,?3,'group',?4,'',?5,?6,?7,?8,?9,1,?10)",
            params![id, pid, chat, intake.message_id, intake.reporter_open_id, intake.reporter_name, oid, name, stage, now],
        )?;
        let actions: &[&'static str] =
            if stage == "collab" { &["collab_cancel"] } else { &["accept_analyze", "accept_only", "return_pool", "cancel_intake"] };
        feishu_bot::issue_capsule_card_tokens_in_tx(tx, id, 1, actions).map(|_| ())
    };
    card(capsule_id, "collab", None, None)?;

    for (i, part) in intake.split.parts.iter().enumerate() {
        let seq = i + 1;
        let member: Option<(String, String)> = tx
            .query_row(
                "SELECT u.id,u.display_name FROM feishu_member_bindings b JOIN users u ON u.id=b.user_id
                 WHERE b.open_id=?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                [&part.open_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let name = member.as_ref().map_or(part.name.as_str(), |(_, n)| n.as_str());
        let mut child_meta: serde_json::Map<String, Value> = shared.iter().cloned().collect();
        child_meta.insert("intended_assignee_open_id".into(), json!(part.open_id));
        child_meta.insert("intended_assignee_name".into(), json!(name));
        child_meta.insert("assignee_name".into(), json!(name));
        child_meta.insert("assignee_unbound".into(), json!(member.is_none()));
        // 派活只截取正文开头，先写本人负责的部分
        let duty = match (part.role.as_deref(), part.work.trim()) {
            (Some(r), "") => format!("负责：{r}"),
            (Some(r), w) => format!("负责：{r}\n{w}"),
            (None, "") => "负责：见需求原文".into(),
            (None, w) => format!("负责：{w}"),
        };
        let child_body = format!("{duty}\n\n需求单 H-{no}《{title}》原文：\n{body}");
        let mine = member.as_ref().is_some_and(|(uid, _)| holder.as_deref() == Some(uid.as_str())) && status == "accepted";
        let (st, claimed) = match (&member, mine) {
            (_, true) => ("accepted", claimed_at),
            (Some(_), _) => ("open", None),
            (None, _) => ("pool", None),
        };
        let id = new_id();
        let child_no: i64 = tx.query_row("SELECT COALESCE(MAX(no),0)+1 FROM capsules", [], |r| r.get(0))?;
        let child_title = subtask_title(part, seq, &title);
        tx.execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_url,source_meta_json,claimed_at,
                                  created_at,updated_at,category,reporter_open_id,reporter_name,intended_assignee_open_id,parent_id,subtask_seq,role_label)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13,?14,NULLIF(?15,''),NULLIF(?16,''),?17,?18,?19,?20)",
            params![
                id, child_no, from_user, member.as_ref().map(|(u, _)| u), child_title, child_body, pid, st, SUBTASK_KIND, url,
                Value::Object(child_meta).to_string(), claimed, now, category, intake.reporter_open_id, intake.reporter_name,
                part.open_id, capsule_id, seq as i64, part.role
            ],
        )?;
        card(&id, if mine { "claimed_idle" } else { "directed_open" }, Some(&part.open_id), Some(name))?;
        if mine {
            tx.execute("UPDATE feishu_dispatches SET capsule_id=?1 WHERE capsule_id=?2", params![id, capsule_id])?;
            tx.execute("DELETE FROM feishu_capsule_card_tokens WHERE capsule_id=?1", [&id])?;
            feishu_bot::issue_capsule_card_tokens_in_tx(tx, &id, 1, &["start_analyze", "return_pool", "cancel_intake"])?;
        }
        if let Some((uid, _)) = &member {
            push_event(tx, uid, ACTOR, "capsule", &id, &format!("#H-{child_no} 飞书指派给你"), &child_title)?;
        }
    }
    Ok(())
}

/// 成员绑定飞书后：预留给他的子任务转为待接手；没有项目权限的保持预留并告知提单人。
/// 已接手的子任务补写负责人列。返回受影响的子任务数。
pub(crate) fn on_member_bound(tx: &rusqlite::Transaction<'_>, user_id: &str, open_id: &str, name: &str) -> rusqlite::Result<usize> {
    let now = now_ms();
    let reserved: Vec<(String, String, i64, String, String)> = tx
        .prepare(
            "SELECT id,parent_id,no,title,COALESCE(project_id,'') FROM capsules
             WHERE parent_id IS NOT NULL AND status='pool' AND to_user IS NULL AND intended_assignee_open_id=?1",
        )?
        .query_map([open_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    let mut parents = BTreeSet::new();
    let mut n = 0;
    for (id, parent, no, title, pid) in reserved {
        if !projects::can_access_project(tx, user_id, &pid)? {
            if let Some(rep) = reporter_uid(tx, &parent)? {
                add_event(tx, &id, "feishu-sync", "comment", &format!("{name} 已绑定飞书，但不在该项目成员中，暂不能接手"), None, now)?;
                push_event(tx, &rep, ACTOR, "capsule_comment", &id, "", "")?;
            }
            continue;
        }
        tx.execute("UPDATE capsules SET status='open', to_user=?1, updated_at=?2 WHERE id=?3", params![user_id, now, id])?;
        add_event(tx, &id, user_id, "status", "open", Some(name), now)?;
        set_meta(tx, &id, "assignee_unbound", Some(json!(false)))?;
        if let Some(rev) = advance_feishu_capsule_card_in_tx(tx, &id, "directed_open", now)? {
            feishu_bot::issue_capsule_card_tokens_in_tx(tx, &id, rev, &["accept_analyze", "accept_only", "return_pool", "cancel_intake"])?;
        }
        push_event(tx, user_id, ACTOR, "capsule", &id, &format!("#H-{no} 飞书指派给你"), &title)?;
        parents.insert(parent);
        n += 1;
    }
    let held: Vec<String> = tx
        .prepare("SELECT DISTINCT parent_id FROM capsules WHERE to_user=?1 AND parent_id IS NOT NULL AND status IN ('open','accepted')")?
        .query_map([user_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    parents.extend(held);
    for parent in parents {
        after_subtask_change(tx, &parent)?;
    }
    Ok(n)
}

/// 重新打开子任务前清除整单取消标记，否则父胶囊会一直停在已取消。
pub(crate) fn clear_whole_cancel(tx: &Connection, parent_id: &str) -> rusqlite::Result<()> {
    set_meta(tx, parent_id, "collab_cancelled", None)
}

/// 取消整单：未完成的子任务一起取消并中止派活，已完成的保留。调用方负责权限检查。
pub(crate) fn cancel_whole(
    tx: &rusqlite::Transaction<'_>,
    parent_id: &str,
    actor_uid: &str,
    actor_name: &str,
    actor_open_id: Option<&str>,
) -> rusqlite::Result<Vec<(String, i64)>> {
    let now = now_ms();
    set_meta(tx, parent_id, "collab_cancelled", Some(json!(true)))?;
    tx.execute("UPDATE feishu_capsule_cards SET cancelled_by_name=?1 WHERE capsule_id=?2", params![actor_name, parent_id])?;
    add_event(tx, parent_id, actor_uid, "comment", "已取消整单，未完成的子任务一并取消", Some(actor_name), now)?;
    let mut notes = Vec::new();
    for s in subtasks(tx, parent_id)?.iter().filter(|s| !matches!(s.status.as_str(), "done" | "cancelled")) {
        if let Some((_, _, n)) =
            feishu_bot::sync_capsule_cancelled_in_tx(tx, &s.id, actor_uid, actor_name, actor_open_id, "随需求整单取消", ACTOR)?
        {
            notes.extend(n);
        }
        tx.execute("UPDATE capsules SET cancelled_with_parent=1 WHERE id=?1", [&s.id])?;
    }
    after_subtask_change(tx, parent_id)?;
    Ok(notes)
}

/// 重新打开整单取消的需求：只恢复被连带取消的子任务。
pub(crate) fn reopen_whole(
    tx: &rusqlite::Transaction<'_>,
    actor: &User,
    parent_id: &str,
    now: i64,
    after: &mut handover::After,
) -> Result<(), ApiError> {
    let ids: Vec<String> = tx
        .prepare("SELECT id FROM capsules WHERE parent_id=?1 AND cancelled_with_parent=1 AND status='cancelled' ORDER BY subtask_seq")?
        .query_map([parent_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Err(ApiError(StatusCode::CONFLICT, "请选择要重新打开的子任务".into()));
    }
    for id in ids {
        handover::reopen(tx, actor, &id, now, after)?;
    }
    Ok(())
}

/// Agent 被停止时，子任务仍归负责人，只把卡片退回「已认领待启动」。
pub(crate) fn keep_after_stop(tx: &rusqlite::Transaction<'_>, capsule_id: &str) -> rusqlite::Result<Option<String>> {
    let now = now_ms();
    let (status, pid): (String, Option<String>) =
        tx.query_row("SELECT status, project_id FROM capsules WHERE id=?1", [capsule_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if status == "accepted" {
        advance_feishu_capsule_card_in_tx(tx, capsule_id, "claimed_idle", now)?;
        add_event(tx, capsule_id, "feishu-sync", "comment", "本机任务已停止，子任务仍由负责人处理", None, now)?;
    }
    Ok(pid)
}

/// 派活回报完成时能否完成该胶囊：父胶囊不能，子任务只限负责人本人。
pub(crate) fn may_complete(db: &Connection, capsule_id: &str, user_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT is_parent=0 AND (parent_id IS NULL OR (to_user=?2 AND status<>'cancelled')) FROM capsules WHERE id=?1",
        params![capsule_id, user_id],
        |r| r.get(0),
    )
    .optional()
    .map(|v| v.unwrap_or(true))
}

// ---------------------------------------------------------------- 接口数据

pub(crate) fn subtasks_json(db: &Connection, parent_id: &str) -> rusqlite::Result<Vec<Value>> {
    Ok(subtasks(db, parent_id)?
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id, "no": s.no, "title": s.title, "status": s.status, "role_label": s.role, "to_user": s.to_user,
                "holder_name": s.holder, "reserved": s.status == "pool" && s.open_id.is_some(), "updated_at": s.updated_at,
            })
        })
        .collect())
}

/// 给胶囊附上协作信息与协作操作权限；普通胶囊不加任何字段。
pub(crate) fn decorate_json(db: &Connection, user: &User, cap: &mut Value) -> rusqlite::Result<()> {
    let id = cap["id"].as_str().unwrap_or_default().to_string();
    #[allow(clippy::type_complexity)]
    let row: Option<(i64, Option<String>, Option<i64>, Option<String>, String, Option<String>, String, String, Option<String>, Option<String>)> = db
        .prepare_cached(
            "SELECT is_parent,parent_id,subtask_seq,role_label,status,to_user,COALESCE(project_id,''),from_user,source_meta_json,reporter_open_id
             FROM capsules WHERE id=?1 AND (is_parent=1 OR parent_id IS NOT NULL)",
        )?
        .query_row([&id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
        })
        .optional()?;
    let Some((parent_flag, parent_id, seq, role, status, to_user, pid, from_user, meta, rep_oid)) = row else { return Ok(()) };
    let is_reporter = is_capsule_reporter_in_db(db, &user.id, &id, &from_user, meta.as_deref(), rep_oid.as_deref());
    let manage = projects::can_manage_project(db, user, &pid)?;
    let closed = matches!(status.as_str(), "done" | "cancelled");
    if parent_flag == 1 {
        cap["is_parent"] = json!(true);
        cap["progress"] = json!(progress(db, &id)?);
        let subs = subtasks_json(db, &id)?;
        let restorable: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM capsules WHERE parent_id=?1 AND cancelled_with_parent=1 AND status='cancelled')",
            [&id],
            |r| r.get(0),
        )?;
        cap["subtasks"] = json!(subs);
        cap["collab_notice"] = json!(notices(&load_meta(db, &id)?));
        cap["can_reopen"] = json!(status == "cancelled" && restorable && (is_reporter || manage));
        cap["can_claim"] = json!(false);
        cap["can_release"] = json!(false);
        return Ok(());
    }
    let parent = parent_id.unwrap_or_default();
    let brief: Option<(i64, String, String)> = db
        .query_row("SELECT no,title,status FROM capsules WHERE id=?1", [&parent], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    cap["parent_id"] = json!(parent);
    cap["subtask_seq"] = json!(seq);
    cap["role_label"] = json!(role);
    if let Some((no, title, pst)) = brief {
        cap["parent"] = json!({"id": parent, "no": no, "title": title, "status": pst, "progress": progress(db, &parent)?});
    }
    let reserved = reserved_for(db, &id)?;
    let my_oid: Option<String> =
        db.query_row("SELECT open_id FROM feishu_member_bindings WHERE user_id=?1", [&user.id], |r| r.get(0)).optional()?;
    let reserved_me = reserved.as_ref().is_some_and(|(oid, _)| my_oid.as_deref() == Some(oid));
    cap["reserved_for"] = json!(reserved.as_ref().map(|(_, n)| if n.is_empty() { "指定成员" } else { n.as_str() }));
    cap["can_claim"] = json!(status == "pool" && (reserved.is_none() || reserved_me));
    cap["can_release"] = json!(match status.as_str() {
        "accepted" => to_user.as_deref() == Some(&user.id) || manage,
        "open" => to_user.as_deref() == Some(&user.id) || manage || is_reporter,
        "pool" => reserved.is_some() && (manage || is_reporter || reserved_me),
        _ => false,
    });
    cap["can_reopen"] = json!(closed && (is_reporter || manage));
    cap["can_rename"] = json!(!closed && (is_reporter || manage || to_user.as_deref() == Some(&user.id)));
    Ok(())
}

/// 需要让人看到的提示：表格负责人变化、表格已关闭、回写受限。
fn notices(meta: &serde_json::Map<String, Value>) -> Vec<String> {
    ["people_notice", "closed_notice", "writeback_notice", "quote_notice", "group_notice", "intake_notice"]
        .iter()
        .filter_map(|k| meta.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Deserialize)]
pub(crate) struct TitleReq {
    title: String,
}

/// 修改子任务标题（提单人、负责人、项目维护者）。
pub(crate) async fn update_title(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<TitleReq>,
) -> ApiResult {
    let title = req.title.trim();
    if title.is_empty() || title.chars().count() > 72 {
        return Err(bad("子任务标题需为 1-72 个字符"));
    }
    let (user_id, cap) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, &headers)?;
        let mut cap = load_capsule_shared(&tx, &id, &u, false)?;
        decorate_json(&tx, &u, &mut cap)?;
        if cap["can_rename"] != json!(true) {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅提单人、负责人或项目维护者可修改未结束子任务的标题".into()));
        }
        let now = now_ms();
        tx.execute("UPDATE capsules SET title=?1, updated_at=?2 WHERE id=?3", params![title, now, id])?;
        add_event(&tx, &id, &u.id, "comment", &format!("标题改为：{title}"), Some(&u.display_name), now)?;
        if let Some(parent) = parent_of(&tx, &id)? {
            after_subtask_change(&tx, &parent)?;
        }
        tx.commit()?;
        cap["title"] = json!(title);
        (u.id, cap)
    };
    hub.notify_writeback();
    if let Some(pid) = cap["project_id"].as_str() {
        hub.stream.notify_capsule_project(pid, cap["no"].as_i64().map(|n| format!("#H-{n}")), now_ms(), &user_id);
    }
    Ok(Json(json!({"ok": true, "capsule": cap})))
}

/// 需求单未完成子任务的负责人；普通胶囊与子任务返回空。
pub(crate) fn open_holders(db: &Connection, parent_id: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare_cached("SELECT DISTINCT to_user FROM capsules WHERE parent_id=?1 AND status IN ('open','accepted')")?
        .query_map([parent_id], |r| r.get(0))?
        .collect()
}

/// 动态流里的需求：摘要取最近变化的子任务，并带上进度。
pub(crate) fn decorate_activity(db: &Connection, user: &User, item: &mut Value) -> rusqlite::Result<()> {
    let id = item["ref_id"].as_str().unwrap_or_default().to_string();
    let p = progress(db, &id)?;
    let subs = subtasks(db, &id)?;
    let latest = subs.iter().max_by_key(|s| s.updated_at);
    let summary = match (item["status"].as_str(), latest) {
        (Some("done"), _) => format!("需求已完成 · {}", progress_label(p)),
        (Some("cancelled"), _) => "需求已取消".to_string(),
        (_, Some(s)) => {
            let who = s.holder.as_deref().unwrap_or("成员");
            let what = short(&s.title, 30);
            let act = match s.status.as_str() {
                "done" => format!("{who} 完成了 {what}"),
                "accepted" => format!("{who} 正在处理 {what}"),
                "open" => format!("{what} 待 {who} 接手"),
                "pool" => format!("{what} 待认领"),
                _ => format!("{what} 已取消"),
            };
            format!("{act} · {}", progress_label(p))
        }
        _ => progress_label(p),
    };
    if subs.iter().any(|s| s.to_user.as_deref() == Some(&user.id)) {
        item["related_to_me"] = json!(true);
    }
    item["summary"] = json!(summary);
    item["is_parent"] = json!(true);
    item["progress"] = json!(p);
    item["subtasks"] = json!(subtasks_json(db, &id)?);
    Ok(())
}

// ---------------------------------------------------------------- 飞书卡片

fn short(s: &str, max: usize) -> String {
    let mut it = s.chars();
    let head: String = it.by_ref().take(max).collect();
    if it.next().is_some() { format!("{head}…") } else { head }
}

fn progress_label(p: Progress) -> String {
    let mut s = format!("{}/{}", p.done, p.total);
    if p.unclaimed > 0 {
        s.push_str(&format!(" · {} 项无人负责", p.unclaimed));
    }
    if p.cancelled > 0 {
        s.push_str(&format!(" · 已取消 {} 项", p.cancelled));
    }
    s
}

pub(crate) type CardSnapshot = (CardOut, ChatPlace, String, i64, String);

/// 父卡：需求进度与「取消整单」，没有接手或派活按钮。
pub(crate) fn render_parent_card(db: &Connection, parent_id: &str) -> rusqlite::Result<Option<CardSnapshot>> {
    #[allow(clippy::type_complexity)]
    let row: Option<(String, String, String, String, String, i64, i64, String, String, Option<String>, String, Option<String>)> = db
        .query_row(
            "SELECT fc.chat_id,fc.chat_type,fc.card_message_id,fc.reporter_name,fc.card_stage,fc.card_revision,c.no,c.title,c.status,
                    c.source_url,COALESCE(hp.name,''),fc.cancelled_by_name
             FROM feishu_capsule_cards fc JOIN capsules c ON c.id=fc.capsule_id LEFT JOIN hub_projects hp ON hp.id=c.project_id
             WHERE fc.capsule_id=?1",
            [parent_id],
            |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?,
                    r.get(10)?, r.get(11)?,
                ))
            },
        )
        .optional()?;
    let Some((chat, chat_type, mid, reporter, stage, rev, no, title, status, url, project, cancelled_by)) = row else {
        return Ok(None);
    };
    let p = progress(db, parent_id)?;
    let mut lines = vec![format!("**{}**", short(&title, 64))];
    let rows: Vec<String> = subtasks(db, parent_id)?
        .iter()
        .map(|s| {
            let who = s.holder.as_deref().unwrap_or("无人负责");
            let (icon, state) = match s.status.as_str() {
                "done" => ("✅", "已完成"),
                "accepted" => ("🔵", "处理中"),
                "open" => ("⚪", "待接手"),
                "pool" if s.open_id.is_some() => ("⚪", "待绑定"),
                "pool" => ("🟠", "待认领"),
                _ => ("➖", "已取消"),
            };
            format!("{icon} {} · {who} · {state} · #H-{}", short(&s.title, 40), s.no)
        })
        .collect();
    lines.push(rows.join("\n"));
    if stage == "collab_confirm" {
        lines.push("**确认取消整单？** 未完成的子任务会一起取消并停止本机任务，已完成的保留。10 分钟内有效。".into());
    }
    let mut meta = vec![format!("提单人：{reporter}")];
    if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("[查看飞书源记录]({u})"));
    }
    if status == "cancelled" {
        meta.push(format!("已由 {} 取消", cancelled_by.as_deref().filter(|s| !s.is_empty()).unwrap_or("提单人")));
    }
    lines.push(format!("<font color='grey'>{}</font>", meta.join(" · ")));
    for n in notices(&load_meta(db, parent_id)?) {
        lines.push(format!("<font color='orange'>提示：{n}</font>"));
    }
    let toks: std::collections::HashMap<String, String> = db
        .prepare_cached("SELECT action_kind,token FROM feishu_capsule_card_tokens WHERE capsule_id=?1 AND card_revision=?2 AND consumed_at IS NULL")?
        .query_map(params![parent_id, rev], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let button = |kind: &str, label: &str, style| toks.get(kind).map(|t| CardButton { label: label.into(), style, token: t.clone() });
    let buttons = [
        button("collab_cancel", "取消整单", ButtonStyle::Default),
        button("collab_cancel_yes", "确认取消", ButtonStyle::Danger),
        button("collab_cancel_no", "返回", ButtonStyle::Default),
    ]
    .into_iter()
    .flatten()
    .collect();
    let (label, template) = match status.as_str() {
        "done" => ("已完成（待验收）", CardTemplate::Green),
        "cancelled" => ("已取消", CardTemplate::Grey),
        _ if p.active + p.done > 0 => ("协作中", CardTemplate::Blue),
        _ => ("待接手", CardTemplate::Blue),
    };
    let card = CardOut {
        title: Some(format!("{label} {} · #H-{no} · {}", progress_label(p), short(&project, 20))),
        template,
        markdown: lines.join("\n\n"),
        buttons,
        muted: status == "cancelled",
    };
    Ok(Some((card, ChatPlace { id: chat, kind: ChatKind::parse(&chat_type), name: None }, mid, rev, reporter)))
}

/// 子卡：注明所属需求与进度，并把「取消提单」改为「取消子任务」。普通胶囊不变。
pub(crate) fn decorate_card(db: &Connection, capsule_id: &str, card: &mut CardOut) {
    let Ok(Some(parent)) = parent_of(db, capsule_id) else { return };
    let Ok((no, title)) =
        db.query_row("SELECT no,title FROM capsules WHERE id=?1", [&parent], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
    else {
        return;
    };
    let p = progress(db, &parent).unwrap_or_default();
    card.markdown.push_str(&format!(
        "\n\n<font color='grey'>属于需求 H-{no}「{}」· 进度 {}</font>",
        short(&title, 40),
        progress_label(p)
    ));
    for b in &mut card.buttons {
        if b.label.starts_with("取消") {
            b.label = "取消子任务".into();
        }
    }
}

/// 父卡按钮：首次点击要求确认，确认后级联取消。
pub(crate) fn handle_parent_card_action(hub: &Hub, parent_id: &str, action_kind: &str, op_oid: &str, op_name: &str) -> Value {
    let run = || -> Result<(String, Option<(CardOut, ChatPlace)>, Vec<(String, i64)>, bool), ApiError> {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = now_ms();
        let (reporter, stage, shown_at, no, pid, from_user): (String, String, i64, i64, Option<String>, String) = tx.query_row(
            "SELECT fc.reporter_open_id,fc.card_stage,fc.updated_at,c.no,c.project_id,c.from_user
             FROM feishu_capsule_cards fc JOIN capsules c ON c.id=fc.capsule_id WHERE fc.capsule_id=?1",
            [parent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        let member: Option<User> = tx
            .query_row(
                "SELECT u.id,u.username,u.display_name,u.role FROM feishu_member_bindings b JOIN users u ON u.id=b.user_id
                 WHERE b.open_id=?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                [op_oid],
                |r| Ok(User { id: r.get(0)?, username: r.get(1)?, display_name: r.get(2)?, role: r.get(3)? }),
            )
            .optional()?;
        let allowed = (!op_oid.is_empty() && reporter == op_oid)
            || member.as_ref().is_some_and(|u| u.role == "admin" || u.id == from_user);
        let actor = member.unwrap_or_else(|| User {
            id: format!("feishu:{op_oid}"),
            username: String::new(),
            display_name: op_name.to_string(),
            role: "member".into(),
        });
        if !allowed {
            audit::log(&tx, &actor, "capsule.cancel_denied", ("capsule", parent_id), pid.as_deref(), json!({"no": no, "via": "feishu_card"}))?;
            tx.commit()?;
            return Ok(("仅提单人或团队管理员可取消整单".into(), None, Vec::new(), false));
        }
        let mut notes = Vec::new();
        let toast = match action_kind {
            "collab_cancel" => {
                bump_parent_card(&tx, parent_id, "collab_confirm", now)?;
                "请确认是否取消整单"
            }
            "collab_cancel_yes" if stage == "collab_confirm" && now - shown_at <= CONFIRM_TTL_MS => {
                notes = cancel_whole(&tx, parent_id, &actor.id, &actor.display_name, Some(op_oid))?;
                audit::log(&tx, &actor, "capsule.collab_cancel", ("capsule", parent_id), pid.as_deref(), json!({"no": no, "via": "feishu_card"}))?;
                "已取消整单"
            }
            "collab_cancel_yes" => {
                bump_parent_card(&tx, parent_id, "collab", now)?;
                "确认已超时，请重新点击取消整单"
            }
            _ => {
                bump_parent_card(&tx, parent_id, "collab", now)?;
                "已返回"
            }
        };
        let card = render_parent_card(&tx, parent_id)?.map(|(c, p, _, _, _)| (c, p));
        tx.commit()?;
        Ok((toast.into(), card, notes, true))
    };
    match run() {
        Ok((toast, card, notes, ok)) => {
            for (uid, seq) in notes {
                hub.stream.notify_user_event(&uid, seq);
            }
            hub.notify_writeback();
            card_callback_response(if ok { "info" } else { "warning" }, &toast, card.as_ref().map(|(c, p)| (c, p)))
        }
        Err(e) => card_callback_response("error", &format!("操作失败：{}", e.1), None),
    }
}

/// 发出尚未发送的卡片（先父卡后子卡）。失败的保持为空，由后台稍后补发。
pub(crate) async fn send_pending_cards(hub: &Hub, api: &FeishuBotApi, parent_id: &str) {
    let ids: Vec<(String, String)> = {
        let db = hub.db();
        let read = || -> rusqlite::Result<Vec<(String, String)>> {
            db.prepare(
                "SELECT c.id, fc.source_message_id FROM feishu_capsule_cards fc JOIN capsules c ON c.id=fc.capsule_id
                 WHERE (c.id=?1 OR c.parent_id=?1) AND fc.card_message_id='' ORDER BY c.is_parent DESC, c.subtask_seq",
            )?
            .query_map([parent_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
        };
        read().unwrap_or_default()
    };
    for (id, source) in ids {
        let snap = feishu_bot::render_capsule_card_snapshot(&hub.db(), &id).ok().flatten();
        let Some((card, place, _, rev, _)) = snap else { continue };
        let sent = api.send_card(&place, Some(&source).filter(|s| !s.is_empty()).map(|s| s.as_str()), &card).await;
        let moved_on = {
            let db = hub.db();
            let mid = sent.unwrap_or_default();
            let _ = db.execute(
                "UPDATE feishu_capsule_cards SET card_message_id=?1, updated_at=?2 WHERE capsule_id=?3 AND card_message_id=''",
                params![mid, now_ms(), id],
            );
            if !mid.is_empty() {
                let _ = set_meta(&db, &id, "intake_card_message_id", Some(json!(mid)));
                let _ = set_meta(&db, &id, "last_card_sync", Some(json!({"ok": true, "revision": rev, "at": now_ms()})));
            }
            db.query_row("SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1", [&id], |r| r.get::<_, i64>(0))
                .ok()
                .filter(|now_rev| !mid.is_empty() && *now_rev != rev)
        };
        if let Some(rev) = moved_on {
            feishu_bot::sync_capsule_card_now(hub, &id, rev).await;
        }
    }
}

// ---------------------------------------------------------------- 后台对账

/// 对账并完成事务外的收尾：补算遗漏的父状态、推送通知、刷新父卡、补发卡片。由回写协程周期调用。
pub(crate) async fn settle(hub: &Hub) {
    let mut refresh: Vec<(String, i64)> = Vec::new();
    let mut resend: BTreeSet<String> = BTreeSet::new();
    let work = || -> rusqlite::Result<(Vec<(String, i64)>, Vec<(String, i64)>, Vec<String>)> {
        let mut conn = hub.db();
        let parents: Vec<(String, String, i64)> = conn
            .prepare_cached("SELECT id,status,no FROM capsules WHERE is_parent=1 AND (status='tracking' OR updated_at>?1)")?
            .query_map([now_ms() - 24 * 3_600_000], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        if parents.is_empty() {
            return Ok(Default::default());
        }
        for (id, status, no) in parents {
            let want = derive_status(&conn, &id)?;
            if want != status {
                eprintln!("[devpulse-hub] 需求 #H-{no} 状态与子任务不一致（{status} → {want}），已修正");
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                after_subtask_change(&tx, &id)?;
                tx.commit()?;
            }
        }
        remind_reserved(&conn)?;
        let cursor = hub.collab_cursor.load(AtomicOrdering::Relaxed);
        let events: Vec<(String, i64)> = conn
            .prepare_cached("SELECT user_id,seq FROM events WHERE seq>?1 AND actor_id=?2 ORDER BY seq")?
            .query_map(params![cursor, ACTOR], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if let Some((_, seq)) = events.last() {
            hub.collab_cursor.store(*seq, AtomicOrdering::Relaxed);
        }
        let stale: Vec<(String, i64)> = conn
            .prepare_cached(
                "SELECT c.id,fc.card_revision FROM capsules c JOIN feishu_capsule_cards fc ON fc.capsule_id=c.id
                 WHERE (c.is_parent=1 OR (c.parent_id IS NOT NULL AND fc.card_stage IN ('directed_open','pool','claimed_idle','cancelled')))
                   AND fc.card_message_id<>'' AND c.updated_at>?1
                   AND fc.card_revision<>COALESCE(json_extract(c.source_meta_json,'$.last_card_sync.revision'),0)",
            )?
            .query_map([now_ms() - 24 * 3_600_000], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let unsent: Vec<String> = conn
            .prepare_cached(
                "SELECT DISTINCT COALESCE(c.parent_id,c.id) FROM capsules c JOIN feishu_capsule_cards fc ON fc.capsule_id=c.id
                 WHERE (c.is_parent=1 OR c.parent_id IS NOT NULL) AND fc.card_message_id='' AND c.created_at>?1 AND fc.updated_at<?2",
            )?
            .query_map(params![now_ms() - CARD_RETRY_WINDOW_MS, now_ms() - 60_000], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok((events, stale, unsent))
    };
    match work() {
        Ok((events, stale, unsent)) => {
            for (uid, seq) in events {
                hub.stream.notify_user_event(&uid, seq);
            }
            refresh.extend(stale);
            resend.extend(unsent);
        }
        Err(e) => eprintln!("[devpulse-hub] 协作单对账失败：{e}"),
    }
    let Some(api) = hub.feishu_api() else { return };
    for (id, rev) in refresh {
        feishu_bot::sync_capsule_card_now(hub, &id, rev).await;
    }
    for parent in resend {
        send_pending_cards(hub, &api, &parent).await;
    }
}

/// 预留超过 24 小时仍未绑定，提醒提单人一次。
fn remind_reserved(db: &Connection) -> rusqlite::Result<()> {
    let ids: Vec<(String, String)> = db
        .prepare_cached(
            "SELECT id,parent_id FROM capsules WHERE parent_id IS NOT NULL AND status='pool' AND COALESCE(intended_assignee_open_id,'')<>''
               AND created_at<?1 AND json_extract(source_meta_json,'$.reserve_reminded') IS NULL",
        )?
        .query_map([now_ms() - RESERVE_REMIND_MS], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, parent) in ids {
        set_meta(db, &id, "reserve_reminded", Some(json!(true)))?;
        add_event(db, &id, "feishu-sync", "comment", "指定成员超过 24 小时未绑定飞书，可退回待认领池改由他人处理", None, now_ms())?;
        if let Some(uid) = reporter_uid(db, &parent)? {
            push_event(db, &uid, ACTOR, "capsule_comment", &id, "", "")?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- 多维表

/// 应写入的负责人 = 子任务负责人 ∪ 表里他人手动添加的人（表中当前 − 上次由本系统写入）。
fn merge_people(want: &[String], current: &[String], last: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in want.iter().chain(current.iter().filter(|c| !last.contains(c))) {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

/// 发送时读取最新状态整体回写一次，合并、乱序和重试都以数据库为准。
pub(crate) async fn perform_sync(
    hub: &Hub,
    api: &FeishuBotApi,
    target: (&str, &str, &str),
    parent_id: &str,
    cfg: &IntakeFieldConfig,
) -> Result<Value, String> {
    let (app, table, record) = target;
    let read = || -> rusqlite::Result<(String, Vec<Subtask>, Vec<String>, Vec<String>)> {
        let db = hub.db();
        let status = db.query_row("SELECT status FROM capsules WHERE id=?1", [parent_id], |r| r.get(0))?;
        let subs = subtasks(&db, parent_id)?;
        let last = load_meta(&db, parent_id)?
            .get("last_written")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let mut results = Vec::new();
        for s in subs.iter().filter(|s| s.status == "done") {
            let note: Option<String> = db
                .query_row(
                    "SELECT body FROM capsule_events WHERE capsule_id=?1 AND kind='comment' AND body LIKE '完成说明：%' ORDER BY created_at DESC LIMIT 1",
                    [&s.id],
                    |r| r.get(0),
                )
                .optional()?;
            let what = s.role.clone().unwrap_or_else(|| short(&s.title, 30));
            let text = note.as_deref().map_or("已完成", |n| n.trim_start_matches("完成说明："));
            results.push(format!("{what}（{}）：{}", s.holder.as_deref().unwrap_or("成员"), short(text, 300)));
        }
        Ok((status, subs, last, results))
    };
    let (status, subs, last, results) = read().map_err(|e| format!("读取协作单失败：{e}"))?;
    let defs = api.list_bitable_fields(app, table).await.map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&defs);
    let live: Vec<&Subtask> = subs.iter().filter(|s| s.status != "cancelled").collect();
    let mut patch = serde_json::Map::new();
    let mut notice: Option<String> = None;
    let mut written = last.clone();
    let mut verify: Option<(String, Vec<String>)> = None;

    if let Some((col, ftype)) = hint.resolve_assignee_field(cfg.field_mapping.assignee.as_deref()) {
        let rec = api.get_bitable_record(app, table, record).await.map_err(|e| format!("读取多维表原记录失败：{e}"))?;
        let cell = rec.get("fields").and_then(|f| f.get(&col)).map(|v| extract_bitable_cell(v, &Default::default()));
        if ftype == 11 {
            let want: Vec<String> = live.iter().filter_map(|s| s.open_id.clone()).collect();
            let skipped = live.iter().filter(|s| s.to_user.is_some() && s.open_id.is_none()).count();
            if skipped > 0 {
                notice = Some(format!("{skipped} 位负责人未绑定飞书，暂未写入多维表"));
            }
            let current = cell.map(|c| c.person_open_ids).unwrap_or_default();
            let mut next = merge_people(&want, &current, &last);
            let single = hint.find_field(&col).and_then(|f| f.raw_property.as_ref()).and_then(|p| p.get("multiple")).and_then(Value::as_bool)
                == Some(false);
            if single && next.len() > 1 {
                next.truncate(1);
                notice = Some(format!("「{col}」列只允许一位成员，仅写入第一位；请在飞书表开启允许添加多个成员"));
            }
            written = next.iter().filter(|id| want.contains(id)).cloned().collect();
            if next.iter().collect::<BTreeSet<_>>() != current.iter().collect::<BTreeSet<_>>() {
                patch.insert(col.clone(), json!(next.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()));
                verify = Some((col, next));
            }
        } else if ftype == 3 {
            notice = Some(format!("「{col}」是单选列，无法写入多位负责人"));
        } else {
            let mut want: Vec<String> = Vec::new();
            for n in live.iter().filter_map(|s| s.holder.as_deref()).map(str::trim).filter(|n| !is_placeholder_feishu_name(n)) {
                if !want.iter().any(|w| w == n) {
                    want.push(n.to_string());
                }
            }
            let current: Vec<String> = cell
                .map(|c| c.text.split(['、', ',', '，']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default();
            let next = merge_people(&want, &current, &last);
            if next != current {
                if ftype == 4 {
                    if let Some(field) = hint.find_field(&col) {
                        for n in next.iter().filter(|n| !field.options.iter().any(|o| &&o.name == n)) {
                            let _ = api.add_bitable_field_option(app, table, field, n).await;
                        }
                    }
                    patch.insert(col, json!(next));
                } else {
                    patch.insert(col, json!(next.join("、")));
                }
            }
            written = want;
        }
    }

    let stage = match status.as_str() {
        "done" => "done",
        "cancelled" => "cancel",
        _ if live.iter().any(|s| matches!(s.status.as_str(), "accepted" | "done")) => "claim",
        _ => "create",
    };
    let mut selects: Vec<String> = Vec::new();
    let mut status_written = None;
    if let Some(col) = hint.status_field.clone() {
        let val = hint.resolve_status_value(stage);
        status_written = Some(val.clone());
        patch.insert(col.clone(), json!(val));
        selects.push(col);
    }
    if let Some((col, val)) = resolve_status_group_transition(&hint, cfg, if stage == "create" { "release" } else { stage }) {
        patch.insert(col.clone(), val);
        selects.push(col);
    }
    if let Some(col) = hint.note_field.clone() {
        match stage {
            "done" => drop(patch.insert(col, json!(results.join("\n")))),
            "cancel" => drop(patch.insert(col, json!("已取消整单"))),
            _ => {}
        }
    }
    if !patch.is_empty()
        && let Err(e) = api.update_bitable_record(app, table, record, Value::Object(patch.clone())).await
    {
        // 受限单选列拒收状态值时，退回只写负责人与说明
        selects.iter().for_each(|c| drop(patch.remove(c)));
        if patch.is_empty() || selects.is_empty() {
            return Err(format!("回写多维表失败：{e}"));
        }
        status_written = None;
        api.update_bitable_record(app, table, record, Value::Object(patch))
            .await
            .map_err(|e2| format!("回写多维表失败：{e}（降级重试亦失败：{e2}）"))?;
    }
    if let Some((col, ids)) = &verify {
        feishu_sync::verify_person_readback(api, app, table, record, col, ids).await?;
    }
    {
        let mut conn = hub.db();
        let save = || -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut meta = load_meta(&tx, parent_id)?;
            let old_notice = meta.get("writeback_notice").and_then(Value::as_str).map(str::to_string);
            meta.insert("last_written".into(), json!(written));
            match &notice {
                Some(n) => drop(meta.insert("writeback_notice".into(), json!(n))),
                None => drop(meta.remove("writeback_notice")),
            }
            if let Some(s) = &status_written {
                meta.insert("feishu_status".into(), json!(s));
            }
            save_meta(&tx, parent_id, &meta)?;
            if old_notice != notice {
                bump_parent_card(&tx, parent_id, if status == "tracking" { "collab" } else { &status }, now_ms())?;
            }
            tx.commit()
        };
        let mut save = save;
        save().map_err(|e| format!("保存回写结果失败：{e}"))?;
    }
    Ok(json!({
        "attempted": true, "ok": true, "stage": SYNC_STAGE, "status_written": status_written, "notice": notice, "at": now_ms(),
    }))
}

/// 轮询读到协作单对应的记录：只更新内容；人员与关闭状态只提示，不改动子任务。返回是否有变化。
pub(crate) fn apply_source(
    tx: &rusqlite::Transaction<'_>,
    parent_id: &str,
    item: &devpulse_feishu::parser::HubFeishuSourceItem,
) -> rusqlite::Result<bool> {
    let now = now_ms();
    let (status, title, body): (String, String, String) =
        tx.query_row("SELECT status,title,body FROM capsules WHERE id=?1", [parent_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let old = load_meta(tx, parent_id)?;
    let mut meta = old.clone();
    for (k, v) in [("feishu_status", &item.feishu_status), ("priority", &item.priority)] {
        match v {
            Some(v) => drop(meta.insert(k.into(), json!(v))),
            None => drop(meta.remove(k)),
        }
    }
    let last: Vec<String> = meta
        .get("last_written")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let added = item.assignee_open_ids.iter().filter(|o| !last.contains(o)).count();
    let removed = last.iter().filter(|o| o.starts_with("ou_") && !item.assignee_open_ids.contains(o)).count();
    let mut change = Vec::new();
    if added > 0 {
        change.push(format!("新增 {added} 人"));
    }
    if removed > 0 {
        change.push(format!("移除 {removed} 人"));
    }
    if change.is_empty() || status != "tracking" {
        meta.remove("people_notice");
    } else {
        meta.insert("people_notice".into(), json!(format!("飞书表负责人有变化（{}），子任务未自动调整", change.join("、"))));
    }
    let p = progress(tx, parent_id)?;
    let newly_closed = item.is_closed && status == "tracking" && !old.contains_key("closed_notice");
    if item.is_closed && status == "tracking" {
        meta.insert("closed_notice".into(), json!(format!("飞书表已关闭，但还有 {} 项子任务未完成", p.total - p.done)));
    } else {
        meta.remove("closed_notice");
    }
    if newly_closed {
        add_event(tx, parent_id, "feishu-sync", "comment", "飞书表已改为关闭，仍有子任务未完成，请提单人处理剩余子任务", None, now)?;
        if let Some(uid) = reporter_uid(tx, parent_id)? {
            push_event(tx, &uid, ACTOR, "capsule_comment", parent_id, "", "")?;
        }
    }
    if meta == old && title == item.title && body == item.body {
        return Ok(false);
    }
    save_meta(tx, parent_id, &meta)?;
    tx.execute(
        "UPDATE capsules SET title=?1, body=?2, source_url=?3, updated_at=?4 WHERE id=?5",
        params![item.title, item.body, item.source_url, now, parent_id],
    )?;
    if title != item.title || notices(&meta) != notices(&old) {
        bump_parent_card(tx, parent_id, if status == "tracking" { "collab" } else { &status }, now)?;
    }
    Ok(true)
}

#[cfg(test)]
#[path = "collab_tests.rs"]
mod tests;
