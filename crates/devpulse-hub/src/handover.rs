//! 工作交接：退回、重新打开与成员离开时，统一联动胶囊、飞书卡片、多维表回写和派活。
use super::*;
use devpulse_feishu::card::{CardOut, CardTemplate};
use devpulse_feishu::{ChatKind, ChatPlace};

const ACTIVE_DISPATCH: &str = "status IN ('queued','running','stopping','awaiting_confirm')";

/// 事务提交后要做的推送与刷新。
#[derive(Default)]
pub(crate) struct After {
    notes: Vec<(String, i64)>,
    cards: Vec<(String, i64)>,
    projects: Vec<(String, i64)>,
    dispatch_cards: Vec<(CardOut, ChatPlace, String)>,
    pub(crate) writeback: bool,
}

impl After {
    pub(crate) fn run(self, hub: &Hub, actor_id: &str) {
        for (uid, seq) in self.notes {
            hub.stream.notify_user_event(&uid, seq);
        }
        for (pid, no) in self.projects {
            hub.stream.notify_capsule_project(&pid, Some(format!("#H-{no}")), now_ms(), actor_id);
        }
        if self.writeback {
            hub.notify_writeback();
        }
        for (id, rev) in self.cards {
            feishu_bot::spawn_sync_capsule_card_update(hub.clone(), id, rev);
        }
        if let (Some(api), Ok(rt)) = (hub.bot.current_api(), tokio::runtime::Handle::try_current()) {
            for (card, place, mid) in self.dispatch_cards {
                let api = api.clone();
                rt.spawn(async move { api.update_card(&place, &mid, &card).await.is_ok() });
            }
        }
    }
}

/// 受影响的未完成工作数量。
#[derive(Debug, Default, PartialEq, serde::Serialize)]
pub(crate) struct Work {
    pub capsules: i64,
    pub dispatches: i64,
}

/// 取消一条派活并让执行设备停下。
#[allow(clippy::too_many_arguments)]
fn cancel_dispatch(
    tx: &rusqlite::Transaction<'_>,
    did: &str,
    target: &str,
    task_id: Option<&str>,
    status: &str,
    card_mid: Option<&str>,
    task_title: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute("UPDATE feishu_dispatches SET status='cancelled', updated_at=?1 WHERE id=?2", params![now, did])?;
    tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [did])?;
    let updated = tx.execute(
        "UPDATE feishu_dispatch_actions SET decision='cancel', decided_at=?1 WHERE dispatch_id=?2 AND decision IS NULL",
        params![now, did],
    )?;
    if updated == 0 && matches!(status, "running" | "stopping") {
        let token = |p: &str| format!("{p}_{}", uuid::Uuid::new_v4().simple());
        tx.execute(
            "INSERT INTO feishu_dispatch_actions
             (token_execute, token_cancel, dispatch_id, task_id, target_user_id, authorized_open_id,
              task_title, summary, card_message_id, decision, decided_at, created_at)
             VALUES (?1,?2,?3,?4,?5,'',?6,'',?7,'cancel',?8,?8)",
            params![token("hexec"), token("hcan"), did, task_id, target, task_title, card_mid.unwrap_or_default(), now],
        )?;
    }
    Ok(())
}

/// 中止胶囊关联的全部在途派活，并通知执行人的桌面端。
pub(crate) fn cancel_capsule_dispatches(
    tx: &rusqlite::Transaction<'_>,
    actor_id: &str,
    capsule_id: &str,
    label: &str,
    now: i64,
    after: &mut After,
) -> rusqlite::Result<()> {
    let (no, title): (i64, String) =
        tx.query_row("SELECT no, title FROM capsules WHERE id=?1", [capsule_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, String, Option<String>, String, Option<String>)> = tx
        .prepare(&format!(
            "SELECT id, target_user_id, task_id, status, reply_card_id FROM feishu_dispatches WHERE capsule_id=?1 AND {ACTIVE_DISPATCH}"
        ))?
        .query_map([capsule_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    for (did, uid, task_id, status, mid) in rows {
        cancel_dispatch(tx, &did, &uid, task_id.as_deref(), &status, mid.as_deref(), &title, now)?;
        if let Some(seq) = push_event(tx, &uid, actor_id, "feishu_approval_decision", &did, &format!("#H-{no} {label}"), &title)? {
            after.notes.push((uid, seq));
        }
    }
    Ok(())
}

/// 退回待认领池：清空负责人，中止派活，更新卡片并排队回写多维表。调用方负责权限与状态检查。
pub(crate) fn return_to_pool(
    tx: &rusqlite::Transaction<'_>,
    actor: &User,
    capsule_id: &str,
    comment: &str,
    now: i64,
    after: &mut After,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE capsules SET status='pool', to_user=NULL, claimed_at=NULL, intended_assignee_open_id=NULL, updated_at=?1 WHERE id=?2",
        params![now, capsule_id],
    )?;
    for (kind, body) in [("status", "pool"), ("comment", comment)] {
        tx.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![new_id(), capsule_id, actor.id, kind, body, actor.display_name, now],
        )?;
    }
    cancel_capsule_dispatches(tx, &actor.id, capsule_id, "已释放回待认领池", now, after)?;
    if let Some(rev) = advance_feishu_capsule_card_in_tx(tx, capsule_id, "pool", now)? {
        after.cards.push((capsule_id.to_string(), rev));
    }
    after.writeback |= feishu_sync::enqueue_writeback_in_tx(tx, capsule_id, "release", json!({}))?;
    let (pid, no): (Option<String>, i64) =
        tx.query_row("SELECT project_id, no FROM capsules WHERE id=?1", [capsule_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if let Some(pid) = pid {
        after.projects.push((pid, no));
    }
    Ok(())
}

/// 是否本来就面向项目公开（从池中认领，或来自飞书）。成员之间的定向胶囊不能因此变成全项目可见。
pub(crate) fn belongs_to_pool(tx: &Connection, capsule_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT project_id IS NOT NULL AND (to_user IS NULL OR claimed_at IS NOT NULL OR COALESCE(source_kind,'') LIKE 'feishu%')
         FROM capsules WHERE id=?1",
        [capsule_id],
        |r| r.get(0),
    )
}

/// 接收人仍可处理该胶囊：账号存在、未停用、仍能访问项目。
fn assignee_available(tx: &Connection, uid: &str, project_id: Option<&str>) -> rusqlite::Result<bool> {
    let ok: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1) AND NOT EXISTS(SELECT 1 FROM disabled_users WHERE user_id=?1)",
        [uid],
        |r| r.get(0),
    )?;
    Ok(ok && project_id.map_or(Ok(true), |p| projects::can_access_project(tx, uid, p))?)
}

/// 重新打开：接收人仍在则重新交给他，否则池内单回到池中。返回最终状态。
pub(crate) fn reopen(tx: &rusqlite::Transaction<'_>, actor: &User, capsule_id: &str, now: i64, after: &mut After) -> Result<&'static str, ApiError> {
    let (to_user, project_id): (Option<String>, Option<String>) =
        tx.query_row("SELECT to_user, project_id FROM capsules WHERE id=?1", [capsule_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if let Some(parent) = collab::parent_of(tx, capsule_id)? {
        collab::clear_whole_cancel(tx, &parent)?;
    }
    let holder = match to_user {
        Some(u) if assignee_available(tx, &u, project_id.as_deref())? => Some(u),
        _ => None,
    };
    let Some(uid) = holder else {
        if !belongs_to_pool(tx, capsule_id)? {
            return Err(bad("接收人已注销或离开项目，请重新选择成员发送"));
        }
        return_to_pool(tx, actor, capsule_id, "已重新打开，回到待认领池", now, after)?;
        return Ok("pool");
    };
    tx.execute("UPDATE capsules SET status='open', updated_at=?1 WHERE id=?2", params![now, capsule_id])?;
    tx.execute(
        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,'status','open',?4,?5)",
        params![new_id(), capsule_id, actor.id, actor.display_name, now],
    )?;
    let (name, open_id): (String, Option<String>) = tx.query_row(
        "SELECT u.display_name, b.open_id FROM users u LEFT JOIN feishu_member_bindings b ON b.user_id=u.id WHERE u.id=?1",
        [&uid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if let Some(rev) = advance_feishu_capsule_card_in_tx(tx, capsule_id, "directed_open", now)? {
        tx.execute(
            "UPDATE feishu_capsule_cards SET intended_assignee_open_id=?1, intended_assignee_name=?2, cancelled_by_name=NULL WHERE capsule_id=?3",
            params![open_id, name, capsule_id],
        )?;
        feishu_bot::issue_capsule_card_tokens_in_tx(tx, capsule_id, rev, &["accept_analyze", "accept_only", "return_pool", "cancel_intake"])?;
        after.cards.push((capsule_id.to_string(), rev));
    }
    after.writeback |= feishu_sync::enqueue_writeback_in_tx(
        tx,
        capsule_id,
        "claim",
        json!({"assignee_open_id": open_id.unwrap_or_default(), "assignee_name": name}),
    )?;
    Ok("open")
}

/// 成员名下未完成的工作；指定项目时只统计该项目。
pub(crate) fn member_work(db: &Connection, uid: &str, project: Option<&str>) -> rusqlite::Result<Work> {
    Ok(Work {
        capsules: db.query_row(
            "SELECT COUNT(*) FROM capsules WHERE to_user=?1 AND status IN ('open','accepted') AND (?2 IS NULL OR project_id=?2)",
            params![uid, project],
            |r| r.get(0),
        )?,
        dispatches: db.query_row(
            &format!(
                "SELECT COUNT(*) FROM feishu_dispatches WHERE target_user_id=?1 AND {ACTIVE_DISPATCH}
                 AND (?2 IS NULL OR project_id=?2 OR capsule_id IN (SELECT id FROM capsules WHERE project_id=?2))"
            ),
            params![uid, project],
            |r| r.get(0),
        )?,
    })
}

/// 成员注销、停用或移出项目时交接其未完成工作：池内单回池，定向单退回发起人，在途派活全部取消。
pub(crate) fn release_member_work(
    tx: &rusqlite::Transaction<'_>,
    actor: &User,
    uid: &str,
    project: Option<&str>,
    now: i64,
    after: &mut After,
) -> rusqlite::Result<Work> {
    let work = member_work(tx, uid, project)?;
    let name: String = tx.query_row("SELECT display_name FROM users WHERE id=?1", [uid], |r| r.get(0))?;
    let comment = format!("{name} 已离开{}，由系统交接", if project.is_some() { "项目" } else { "团队" });
    #[allow(clippy::type_complexity)]
    let capsules: Vec<(String, i64, String, String, Option<String>)> = tx
        .prepare(
            "SELECT id, no, title, from_user, project_id FROM capsules
             WHERE to_user=?1 AND status IN ('open','accepted') AND (?2 IS NULL OR project_id=?2)",
        )?
        .query_map(params![uid, project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    for (id, no, title, from_user, pid) in capsules {
        if belongs_to_pool(tx, &id)? {
            return_to_pool(tx, actor, &id, &comment, now, after)?;
            continue;
        }
        tx.execute("UPDATE capsules SET status='declined', updated_at=?1 WHERE id=?2", params![now, id])?;
        for (kind, body) in [("status", "declined"), ("comment", comment.as_str())] {
            tx.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![new_id(), id, actor.id, kind, body, actor.display_name, now],
            )?;
        }
        cancel_capsule_dispatches(tx, &actor.id, &id, "已退回", now, after)?;
        if let Some(seq) = push_event(tx, &from_user, &actor.id, "capsule_status", &id, &format!("#H-{no} 已退回"), &format!("{comment}：{title}"))? {
            after.notes.push((from_user, seq));
        }
        if let Some(pid) = pid {
            after.projects.push((pid, no));
        }
    }
    // 没有关联胶囊的派活：直接取消并更新原卡片
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, Option<String>, String, Option<String>, String, String, String)> = tx
        .prepare(&format!(
            "SELECT id, task_id, status, reply_card_id, chat_id, chat_type, COALESCE(NULLIF(task_title,''), prompt)
             FROM feishu_dispatches WHERE target_user_id=?1 AND {ACTIVE_DISPATCH}
             AND (?2 IS NULL OR project_id=?2 OR capsule_id IN (SELECT id FROM capsules WHERE project_id=?2))"
        ))?
        .query_map(params![uid, project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })?
        .collect::<Result<_, _>>()?;
    for (did, task_id, status, mid, chat_id, chat_type, title) in rows {
        cancel_dispatch(tx, &did, uid, task_id.as_deref(), &status, mid.as_deref(), &title, now)?;
        let Some(mid) = mid.filter(|m| !m.is_empty()) else { continue };
        let short: String = title.chars().take(80).collect();
        after.dispatch_cards.push((
            CardOut {
                title: Some(format!("已取消 · {name} 已离开")),
                template: CardTemplate::Grey,
                markdown: format!("{short}\n\n<font color='grey'>执行人已离开，本次派活不会执行，请重新指派。</font>"),
                buttons: Vec::new(),
                muted: true,
            },
            ChatPlace { id: chat_id, kind: ChatKind::parse(&chat_type), name: None },
            mid,
        ));
    }
    Ok(work)
}

#[derive(Deserialize, Default)]
pub(crate) struct WorkQuery {
    #[serde(default)]
    project_id: Option<String>,
}

/// 操作前查看成员离开会影响多少未完成工作。
pub(crate) async fn get_member_work(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<WorkQuery>,
) -> ApiResult {
    let db = hub.db();
    let u = hub.auth_db(&db, &headers)?;
    let allowed = match q.project_id.as_deref() {
        Some(p) => projects::can_manage_project(&db, &u, p)?,
        None => u.id == id || u.role == "admin",
    };
    if !allowed {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该成员的工作交接信息".into()));
    }
    // 团队可见项目移出成员名单后仍可访问，工作不受影响
    if let Some(p) = q.project_id.as_deref()
        && projects::is_team_visible(&db, p)?
    {
        return Ok(Json(json!(Work::default())));
    }
    Ok(Json(json!(member_work(&db, &id, q.project_id.as_deref())?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(h: &Hub, id: &str, role: &str) -> HeaderMap {
        let db = h.db();
        db.execute("INSERT INTO users VALUES (?1,?1,?1,'x',?2,0,NULL)", params![id, role]).unwrap();
        let tok = h.issue_token(&db, id, None).unwrap();
        let mut m = HeaderMap::new();
        m.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        m
    }

    /// owner 管理员；alice/bob 为私有项目 p 成员。c_pool 由 bob 从池认领，c_fs 飞书定向给 bob，c_dir 为 alice 私发 bob。
    fn setup() -> (Hub, HeaderMap, HeaderMap, HeaderMap) {
        let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let (o, a, b) = (seed(&h, "owner", "admin"), seed(&h, "alice", "member"), seed(&h, "bob", "member"));
        let db = h.db();
        db.execute(
            "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p','p','项目','private','owner',1,1)",
            [],
        )
        .unwrap();
        for u in ["alice", "bob"] {
            db.execute(
                "INSERT INTO hub_project_members VALUES ('p',?1,'developer',1)",
                [u],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
             VALUES ('b','p','https://x.feishu.cn/base/app?table=tbl','bitable','app','tbl','buglist','表',1,1,'owner',1,1)",
            [],
        )
        .unwrap();
        let meta = json!({"binding_id": "b", "app_token": "app", "table_id": "tbl", "record_id": "rec", "writeback_enabled": true}).to_string();
        for (id, no, from, kind, claimed, st, meta) in [
            ("c_pool", 1, "alice", "manual", Some(1), "accepted", None),
            ("c_fs", 2, "alice", "feishu_record", None, "open", Some(meta.as_str())),
            ("c_dir", 3, "alice", "manual", None, "accepted", None),
        ] {
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,claimed_at,source_meta_json,created_at,updated_at)
                 VALUES (?1,?2,?3,'bob','t','b','p',?4,?5,?6,?7,1,1)",
                params![id, no, from, st, kind, claimed, meta],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO feishu_capsule_cards(capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,updated_at)
             VALUES ('c_fs','p','oc','group','om_s','om_c','ou_r','提单人','directed_open',1,1)",
            [],
        )
        .unwrap();
        for (id, cap, st) in [("d_cap", Some("c_fs"), "running"), ("d_free", None, "queued")] {
            db.execute(
                "INSERT INTO feishu_dispatches(id,target_user_id,sender_open_id,chat_id,chat_type,message_id,reply_card_id,project_id,mode,prompt,capsule_id,status,created_at,updated_at)
                 VALUES (?1,'bob','ou','oc','group',?1,'om_x','p','analysis','查问题',?2,?3,1,1)",
                params![id, cap, st],
            )
            .unwrap();
        }
        drop(db);
        (h, o, a, b)
    }

    fn cap(h: &Hub, id: &str) -> (String, Option<String>) {
        h.db().query_row("SELECT status,to_user FROM capsules WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    }
    fn text(h: &Hub, sql: &str) -> String {
        h.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }
    async fn change(h: &Hub, who: &HeaderMap, id: &str, status: &str) -> ApiResult {
        capsule_status(State(h.clone()), who.clone(), Path(id.into()), Json(StatusReq { status: status.into(), note: None })).await
    }

    #[tokio::test]
    async fn declining_feishu_capsule_returns_to_pool_and_syncs_card_table_dispatch() {
        let (h, _, _, bob) = setup();
        let r = change(&h, &bob, "c_fs", "declined").await.unwrap();
        assert_eq!(r["status"], "pool");
        assert_eq!(cap(&h, "c_fs"), ("pool".into(), None));
        assert_eq!(text(&h, "SELECT card_stage FROM feishu_capsule_cards"), "pool");
        assert_eq!(text(&h, "SELECT stage FROM bitable_writeback_outbox WHERE capsule_id='c_fs'"), "release");
        assert_eq!(text(&h, "SELECT status FROM feishu_dispatches WHERE id='d_cap'"), "cancelled");
        assert_eq!(text(&h, "SELECT decision FROM feishu_dispatch_actions WHERE dispatch_id='d_cap'"), "cancel");
    }

    #[tokio::test]
    async fn reopening_goes_back_to_holder_or_pool() {
        let (h, _, alice, bob) = setup();
        // 取消过的池内单没有接收人：回到池中，不再误报「接收人已注销」
        h.db().execute("UPDATE capsules SET status='cancelled', to_user=NULL, claimed_at=NULL WHERE id='c_pool'", []).unwrap();
        assert_eq!(change(&h, &alice, "c_pool", "open").await.unwrap()["status"], "pool");
        assert_eq!(cap(&h, "c_pool"), ("pool".into(), None));
        // 接收人还在：重新交给他，卡片与多维表同步
        h.db().execute("UPDATE capsules SET status='done' WHERE id='c_fs'", []).unwrap();
        h.db().execute("UPDATE feishu_capsule_cards SET card_stage='done'", []).unwrap();
        assert_eq!(change(&h, &alice, "c_fs", "open").await.unwrap()["status"], "open");
        assert_eq!(cap(&h, "c_fs"), ("open".into(), Some("bob".into())));
        assert_eq!(text(&h, "SELECT card_stage FROM feishu_capsule_cards"), "directed_open");
        assert_eq!(text(&h, "SELECT stage FROM bitable_writeback_outbox WHERE capsule_id='c_fs'"), "claim");
        // 定向私发单的接收人离开后：不得公开到池里
        change(&h, &bob, "c_dir", "done").await.unwrap();
        h.db().execute("DELETE FROM hub_project_members WHERE user_id='bob'", []).unwrap();
        assert!(change(&h, &alice, "c_dir", "open").await.unwrap_err().1.contains("接收人"));
        assert_eq!(cap(&h, "c_dir").0, "done");
    }

    #[tokio::test]
    async fn leaving_by_disable_project_removal_or_deletion_releases_work() {
        for how in ["disable", "project", "delete"] {
            let (h, owner, alice, _) = setup();
            let pid = (how == "project").then(|| "p".to_string());
            let q = || Query(WorkQuery { project_id: pid.clone() });
            let w = get_member_work(State(h.clone()), owner.clone(), Path("bob".into()), q()).await.unwrap();
            assert_eq!((w["capsules"].as_i64(), w["dispatches"].as_i64()), (Some(3), Some(2)));
            assert!(get_member_work(State(h.clone()), alice.clone(), Path("bob".into()), q()).await.is_err());
            let r = match how {
                "disable" => {
                    let req = serde_json::from_value(json!({"disabled": true})).unwrap();
                    update_member(State(h.clone()), owner.clone(), Path("bob".into()), Json(req)).await
                }
                "project" => projects::remove_project_member(State(h.clone()), owner.clone(), Path(("p".into(), "bob".into()))).await,
                _ => delete_member(State(h.clone()), owner.clone(), Path("bob".into())).await,
            }
            .unwrap();
            assert_eq!(r["released"]["capsules"], 3, "{how}");
            assert_eq!(cap(&h, "c_pool"), ("pool".into(), None), "{how}");
            assert_eq!(cap(&h, "c_fs"), ("pool".into(), None), "{how}");
            assert_eq!(cap(&h, "c_dir").0, "declined", "{how}：私发单退回发起人，不公开");
            assert_eq!(text(&h, "SELECT card_stage FROM feishu_capsule_cards"), "pool");
            assert_eq!(text(&h, "SELECT stage FROM bitable_writeback_outbox"), "release");
            let live: i64 = h
                .db()
                .query_row(&format!("SELECT COUNT(*) FROM feishu_dispatches WHERE {ACTIVE_DISPATCH}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(live, 0, "{how}");
        }
    }
}
