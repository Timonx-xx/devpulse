use super::*;
use serde_json::json;

fn store_with_project() -> (Store, String) {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("demo", "/tmp/demo", None).unwrap();
    (s, p.project.id)
}

#[test]
fn migrations_and_identity() {
    let s = Store::open_in_memory().unwrap();
    assert_eq!(s.schema_version().unwrap(), crate::SCHEMA_VERSION);
    assert!(!s.device_id().is_empty());
    assert!(!s.local_space_id().is_empty());
}

#[test]
fn reopen_file_keeps_device_and_space() {
    let dir = std::env::temp_dir().join(format!("dp-test-{}", new_id()));
    let path = dir.join("t.db");
    let (dev, space) = {
        let s = Store::open(&path).unwrap();
        (s.device_id().to_string(), s.local_space_id().to_string())
    };
    let s = Store::open(&path).unwrap();
    assert_eq!(s.device_id(), dev);
    assert_eq!(s.local_space_id(), space);
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn project_dedupes_by_path() {
    let (mut s, pid) = store_with_project();
    let again = s.add_project("other", "/tmp/demo", None).unwrap();
    assert_eq!(again.project.id, pid);
    assert_eq!(s.list_projects().unwrap().len(), 1);
}

#[test]
fn task_turn_item_flow_with_ordinals_and_seq() {
    let (mut s, pid) = store_with_project();
    let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
    assert_eq!(d.sessions.len(), 1);
    assert_eq!(d.task.title_source, TitleSource::Auto);
    let sid = d.sessions[0].id.clone();

    let t1 = s.start_turn(&sid, TurnIntent::Start, "hello").unwrap();
    assert_eq!(t1.ordinal, 1);
    let i1 = s.append_item(&t1.id, ItemKind::UserMessage, Some("u1"), &json!({"text":"hello"})).unwrap().unwrap();
    let i2 = s.append_item(&t1.id, ItemKind::AgentMessage, Some("a1"), &json!({"text":"hi"})).unwrap().unwrap();
    assert_eq!((i1.seq, i2.seq), (1, 2));
    // 幂等
    assert!(s.append_item(&t1.id, ItemKind::AgentMessage, Some("a1"), &json!({})).unwrap().is_none());
    s.finish_turn(&t1.id, TurnStatus::Completed, None).unwrap();

    let t2 = s.start_turn(&sid, TurnIntent::FollowUp, "more").unwrap();
    assert_eq!(t2.ordinal, 2);
    let i3 = s.append_item(&t2.id, ItemKind::AgentMessage, None, &json!({"text":"ok"})).unwrap().unwrap();
    assert_eq!(i3.seq, 3);

    let detail = s.task_detail(&d.task.id).unwrap();
    assert_eq!(detail.turns.len(), 2);
    assert_eq!(detail.items.len(), 3);
}

#[test]
fn auto_title_does_not_override_user_title() {
    let (mut s, pid) = store_with_project();
    let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
    let t = s.rename_task(&d.task.id, "自动标题", TitleSource::Auto).unwrap();
    assert_eq!(t.title, "自动标题");
    s.rename_task(&d.task.id, "我的标题", TitleSource::User).unwrap();
    let t = s.rename_task(&d.task.id, "又一个自动", TitleSource::Auto).unwrap();
    assert_eq!(t.title, "我的标题");
}

#[test]
fn archive_unarchive_pin() {
    let (mut s, pid) = store_with_project();
    let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
    // 模拟历史旧活跃时间，确认取消归档会刷新活跃时间以免立刻再次触发自动归档
    s.conn.execute("UPDATE tasks SET last_activity_at=1000 WHERE id=?1", [&d.task.id]).unwrap();
    assert!(s.set_task_archived(&d.task.id, true).unwrap().archived_at.is_some());
    let restored = s.set_task_archived(&d.task.id, false).unwrap();
    assert!(restored.archived_at.is_none());
    assert!(restored.last_activity_at > 1000);
    assert!(s.set_task_pinned(&d.task.id, true).unwrap().pinned);
}

#[test]
fn change_log_cursor_and_scratch_isolation() {
    let (mut s, pid) = store_with_project();
    let base = s.changes_since(0, 1000).unwrap();
    let cursor = base.last().unwrap().seq;

    let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
    let t = s.start_turn(&d.sessions[0].id, TurnIntent::Start, "x").unwrap();
    s.append_item(&t.id, ItemKind::AgentMessage, None, &json!({})).unwrap();
    let after = s.changes_since(cursor, 1000).unwrap();
    assert!(after.iter().any(|c| c.entity == "task"));
    assert!(after.iter().any(|c| c.entity == "turn_item"));
    assert!(after.windows(2).all(|w| w[0].seq < w[1].seq));

    // 临时会话：零同步痕迹
    let cursor2 = after.last().unwrap().seq;
    let sc = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
    assert_eq!(sc.sessions[0].workspace_mode, WorkspaceMode::ScratchDir);
    let st = s.start_turn(&sc.sessions[0].id, TurnIntent::Start, "试探").unwrap();
    s.append_item(&st.id, ItemKind::AgentMessage, None, &json!({})).unwrap();
    s.finish_turn(&st.id, TurnStatus::Completed, None).unwrap();
    assert!(s.changes_since(cursor2, 1000).unwrap().is_empty());

    // 关闭即净场
    s.delete_task(&sc.task.id).unwrap();
    assert!(s.get_task(&sc.task.id).is_err());
}

#[test]
fn promote_scratch_backfills_changes() {
    let mut s = Store::open_in_memory().unwrap();
    let sc = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
    let t = s.start_turn(&sc.sessions[0].id, TurnIntent::Start, "x").unwrap();
    s.append_item(&t.id, ItemKind::AgentMessage, None, &json!({})).unwrap();
    let cursor = s.changes_since(0, 1000).unwrap().last().map(|c| c.seq).unwrap_or(0);
    assert!(s.promote_scratch(&sc.task.id, None, "tasks").is_err());
    s.finish_turn(&t.id, TurnStatus::Completed, None).unwrap();
    s.promote_scratch(&sc.task.id, None, "tasks").unwrap();
    assert!(s.promote_scratch(&sc.task.id, None, "tasks").is_err());
    let ch = s.changes_since(cursor, 1000).unwrap();
    let kinds: Vec<_> = ch.iter().map(|c| c.entity.as_str()).collect();
    assert!(kinds.contains(&"task") && kinds.contains(&"session") && kinds.contains(&"turn") && kinds.contains(&"turn_item"));
}

#[test]
fn non_scratch_requires_project() {
    let mut s = Store::open_in_memory().unwrap();
    assert!(s.create_task(&NewTask::default()).is_err());
}

#[test]
fn restart_recovers_running_turns() {
    let dir = std::env::temp_dir().join(format!("dp-test-{}", new_id()));
    let path = dir.join("t.db");
    let task_id;
    {
        let mut s = Store::open(&path).unwrap();
        let p = s.add_project("d", "/tmp/d", None).unwrap();
        let d = s.create_task(&NewTask { project_id: Some(p.project.id), ..Default::default() }).unwrap();
        task_id = d.task.id.clone();
        s.start_turn(&d.sessions[0].id, TurnIntent::Start, "x").unwrap();
    }
    let s = Store::open(&path).unwrap();
    let d = s.task_detail(&task_id).unwrap();
    assert_eq!(d.turns[0].status, TurnStatus::Interrupted);
    assert_eq!(d.task.status, TaskStatus::Attention);
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn project_remote_clean_on_insert_and_reopen() {
    let mut s = Store::open_in_memory().unwrap();
    let raw = "https://changeme:changeme@example.org/demo.git";
    let expected = "https://example.org/demo.git";
    let p = s.add_project("demo", "/tmp/demo", Some(raw)).unwrap();
    assert_eq!(p.project.remote_url.as_deref(), Some(expected));
    s.conn.execute("UPDATE projects SET remote_url=?1", [raw]).unwrap();
    let reopened = Store::init(s.conn).unwrap();
    assert_eq!(reopened.get_project(&p.project.id).unwrap().project.remote_url.as_deref(), Some(expected));
}

#[test]
fn briefs_and_activity_use_latest_turn_and_skip_deleted() {
    let (mut s, pid) = store_with_project();
    let a = s.create_task(&NewTask { project_id: Some(pid.clone()), ..Default::default() }).unwrap();
    let sid = a.sessions[0].id.clone();
    let t1 = s.start_turn(&sid, TurnIntent::Start, "one").unwrap();
    s.finish_turn(&t1.id, TurnStatus::Completed, None).unwrap();
    let t2 = s.start_turn(&sid, TurnIntent::FollowUp, "two").unwrap();
    let empty = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();

    let briefs = s.task_briefs().unwrap();
    assert_eq!(briefs.len(), 2);
    let b = briefs.iter().find(|b| b.task_id == a.task.id).unwrap();
    assert_eq!((b.turns, b.turn_status.as_deref()), (2, Some("running")));
    assert_eq!(b.exec_device, s.device_id());
    assert!(b.ended_at.is_none());
    let e = briefs.iter().find(|b| b.task_id == empty.task.id).unwrap();
    assert_eq!((e.turns, e.turn_status.as_deref()), (0, None));

    let act = s.turn_activity(0).unwrap();
    assert_eq!(act.len(), 2);
    assert_eq!(act[0].project_id.as_deref(), Some(pid.as_str()));
    assert_eq!(act[0].engine, "codex");
    assert_eq!(act[0].exec_device, s.device_id());
    assert_eq!(act[0].task_status, "active");
    assert!(s.turn_activity(now_ms() + 60_000).unwrap().is_empty());

    // 用量可覆盖写；没有采集到的回合为空；不产生同步变更
    let seq = s.changes_since(0, 1000).unwrap().len();
    let u = TurnUsage {
        turn_id: t1.id.clone(),
        model: Some("m".into()),
        input: 10,
        cached: 4,
        output: 3,
        reasoning: 1,
        total: 13,
        calls: 3,
        last_context: 4,
        peak_context: 6,
        context_window: Some(258_400),
        ..Default::default()
    };
    s.set_turn_usage(&TurnUsage { total: 1, ..u.clone() }, Default::default()).unwrap();
    s.set_turn_usage(&u, Default::default()).unwrap();
    // 摘要取最近一次记录到的模型；最新回合还没有用量时沿用上一回合，从未记录则为空
    let model = |s: &Store, id: &str| s.task_briefs().unwrap().into_iter().find(|b| b.task_id == id).unwrap().model;
    assert_eq!((model(&s, &a.task.id).as_deref(), model(&s, &empty.task.id)), (Some("m"), None));
    let act = s.turn_activity(0).unwrap();
    assert_eq!((act[0].usage.as_ref(), act[1].usage.as_ref()), (Some(&u), None));
    assert_eq!(s.task_detail(&a.task.id).unwrap().usage, vec![u]);
    assert_eq!(s.changes_since(0, 1000).unwrap().len(), seq);
    // 临时会话关闭即净场，用量一并清除
    let st = s.start_turn(&empty.sessions[0].id, TurnIntent::Start, "x").unwrap();
    s.set_turn_usage(&TurnUsage { turn_id: st.id.clone(), ..Default::default() }, Default::default()).unwrap();
    s.finish_turn(&st.id, TurnStatus::Completed, None).unwrap();
    s.delete_task(&empty.task.id).unwrap();
    assert_eq!(s.turn_activity(0).unwrap().len(), 2);

    s.finish_turn(&t2.id, TurnStatus::Completed, None).unwrap();
    s.delete_task(&a.task.id).unwrap();
    // 删除任务后只剩去标识的运行记录，数字不变
    let left = s.turn_activity(0).unwrap();
    assert_eq!(left.iter().filter_map(|t| t.usage.as_ref()).map(|u| u.total).sum::<i64>(), 13);
    assert!(left.iter().all(|t| t.task_id != a.task.id && t.task_id == left[0].task_id));
    assert!(s.task_briefs().unwrap().is_empty());
}

#[test]
fn multi_agent_task_creation_and_session_switching() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("demo", "/tmp/demo", None).unwrap();
    let d = s
        .create_task(&NewTask {
            title: Some("多 Agent 协作".into()),
            project_id: Some(p.project.id.clone()),
            engine: Some("claude".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(d.sessions.len(), 1);
    assert_eq!(d.sessions[0].engine, "claude");
    s.set_session_workspace(&d.sessions[0].id, "/tmp/wt-1", Some("devpulse/abc"), Some("deadbeef")).unwrap();

    // 切换到 antigravity：保留工作目录、分支与基线，并新增会话
    let s2 = s.add_session_for_agent(&d.task.id, "antigravity").unwrap();
    assert_eq!(s2.engine, "antigravity");
    assert_eq!(s2.cwd.as_deref(), Some("/tmp/wt-1"));
    assert_eq!(s2.branch.as_deref(), Some("devpulse/abc"));
    assert_eq!(s2.base_commit.as_deref(), Some("deadbeef"));

    // 最新摘要反映切换后的 Agent
    let brief = s.task_briefs().unwrap().into_iter().find(|b| b.task_id == d.task.id).unwrap();
    assert_eq!(brief.engine, "antigravity");
    assert_eq!(s.sessions_of(&d.task.id).unwrap().len(), 2);

    // 非法 Agent ID 被拒绝
    assert!(s.add_session_for_agent(&d.task.id, "Bad Agent!").is_err());
}

#[test]
fn multi_team_spaces_and_hub_project_auto_checkout_isolation() {
    let mut s = Store::open_in_memory().unwrap();
    assert_eq!(s.schema_version().unwrap(), migrations::MIGRATIONS.len() as i64);

    // 个人空间登记本地仓库
    let local_proj = s
        .add_project("devpulse", "/tmp/devpulse", Some("https://git.example.com/org/devpulse.git"))
        .unwrap();
    assert_eq!(local_proj.project.space_id, s.local_space_id());
    assert!(local_proj.project.hub_project_id.is_none());

    // 连接两个独立团队空间
    let team_a = s.upsert_team_space("https://hub-a.example.com/", Some("team-uuid-a"), "团队 A").unwrap();
    let team_b = s.upsert_team_space("https://hub-b.example.com", Some("team-uuid-b"), "团队 B").unwrap();
    assert_eq!(team_a.kind, SpaceKind::Team);
    assert_eq!(team_a.hub_url.as_deref(), Some("https://hub-a.example.com"));
    assert_eq!(s.list_spaces().unwrap().len(), 3);

    // 团队 A 同步远端项目，自动按 repo_key 匹配到本机已有检出路径 /tmp/devpulse
    let hub_a_proj = s
        .upsert_hub_project(
            &team_a.id,
            "hp_a1",
            "DevPulse 中心仓",
            Some("git@git.example.com:org/devpulse.git"),
            None,
        )
        .unwrap();
    assert_eq!(hub_a_proj.project.space_id, team_a.id);
    assert_eq!(hub_a_proj.project.hub_project_id.as_deref(), Some("hp_a1"));
    assert_eq!(hub_a_proj.local_path.as_deref(), Some("/tmp/devpulse"));

    // 团队 B 同步未检出的远端项目
    let hub_b_proj = s
        .upsert_hub_project(&team_b.id, "hp_b1", "财务系统", Some("https://git.example.com/b/fin.git"), None)
        .unwrap();
    assert!(hub_b_proj.local_path.is_none());
    let bound_b = s.bind_project_checkout(&hub_b_proj.project.id, "/tmp/fin").unwrap();
    assert_eq!(bound_b.local_path.as_deref(), Some("/tmp/fin"));

    // 创建任务自动继承所属项目的 space_id，各空间严格隔离
    let t_local = s
        .create_task(&NewTask { title: Some("个人任务".into()), project_id: Some(local_proj.project.id.clone()), ..Default::default() })
        .unwrap();
    let t_a = s
        .create_task(&NewTask { title: Some("团队A任务".into()), project_id: Some(hub_a_proj.project.id.clone()), ..Default::default() })
        .unwrap();
    let t_b = s
        .create_task(&NewTask { title: Some("团队B任务".into()), project_id: Some(hub_b_proj.project.id.clone()), ..Default::default() })
        .unwrap();
    assert_eq!(t_local.task.space_id, s.local_space_id());
    assert_eq!(t_a.task.space_id, team_a.id);
    assert_eq!(t_b.task.space_id, team_b.id);

    assert_eq!(s.list_local_tasks_in_space(&team_a.id).unwrap().len(), 1);
    assert_eq!(s.list_local_tasks_in_space(&team_a.id).unwrap()[0].id, t_a.task.id);
    assert_eq!(s.list_local_tasks_in_space(&team_b.id).unwrap().len(), 1);
    assert_eq!(s.list_local_tasks_in_space(&team_b.id).unwrap()[0].id, t_b.task.id);

    // 权限回收后：有本地任务的团队项目保留本地记录但解绑 hub_project_id 停止同步
    s.detach_stale_hub_projects(&team_a.id, &[]).unwrap();
    let after_detach = s.get_project(&hub_a_proj.project.id).unwrap();
    assert!(after_detach.project.hub_project_id.is_none());
    assert!(s.get_task(&t_a.task.id).is_ok());

    // sync_peers 持久化按 space_id 隔离的 Hub SSE 游标
    assert_eq!(s.hub_cursor_get(&team_a.id).unwrap(), None);
    s.hub_cursor_set(&team_a.id, "https://hub-a.example.com", 42).unwrap();
    s.hub_cursor_set(&team_b.id, "https://hub-b.example.com", 7).unwrap();

    // 更换 Hub 地址：team_id 不一致时强制拦截
    assert!(
        s.update_team_hub_url(&team_b.id, "https://hub-other.example.com", Some("team-uuid-wrong"), None)
            .is_err()
    );
    // 更换 Hub 地址：team_id 一致时原地保留 space_id、项目与本机目录绑定
    let updated_b = s
        .update_team_hub_url(
            &team_b.id,
            "https://hub-b-new.example.com/",
            Some("team-uuid-b"),
            Some("财务新中心"),
        )
        .unwrap();
    assert_eq!(updated_b.id, team_b.id);
    assert_eq!(updated_b.hub_url.as_deref(), Some("https://hub-b-new.example.com"));
    assert_eq!(updated_b.name, "财务新中心");
    let proj_after_switch = s.get_project(&hub_b_proj.project.id).unwrap();
    assert_eq!(proj_after_switch.local_path.as_deref(), Some("/tmp/fin"));
    assert_eq!(s.list_local_tasks_in_space(&team_b.id).unwrap().len(), 1);
    assert_eq!(s.hub_cursor_get(&team_a.id).unwrap(), Some(42));
    assert_eq!(s.hub_cursor_get(&team_b.id).unwrap(), Some(7));
    s.hub_cursor_clear(&team_a.id).unwrap();
    assert_eq!(s.hub_cursor_get(&team_a.id).unwrap(), None);
    assert_eq!(s.hub_cursor_get(&team_b.id).unwrap(), Some(7));
}

#[test]
fn unbound_team_project_uses_empty_dir_and_supports_optional_bind_unbind() {
    let mut s = Store::open_in_memory().unwrap();
    let team = s.upsert_team_space("https://hub.example.com", Some("team-1"), "产品研发组").unwrap();
    let proj = s
        .upsert_hub_project(&team.id, "hp-orders", "订单中心", Some("https://git.example.com/org/orders.git"), None)
        .unwrap();
    assert!(proj.local_path.is_none());

    // 未绑本地仓库时创建任务自动使用 EmptyDir
    let d1 = s
        .create_task(&NewTask {
            title: Some("排查下单超时".into()),
            project_id: Some(proj.project.id.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(d1.task.space_id, team.id);
    assert_eq!(d1.sessions[0].workspace_mode, WorkspaceMode::EmptyDir);

    // 可选绑定本地代码目录后创建任务恢复 Worktree，解绑后恢复 EmptyDir 且不丢失项目与历史任务
    let bound = s.bind_project_checkout(&proj.project.id, "/tmp/orders-repo").unwrap();
    assert_eq!(bound.local_path.as_deref(), Some("/tmp/orders-repo"));
    let d2 = s
        .create_task(&NewTask {
            title: Some("修代码".into()),
            project_id: Some(proj.project.id.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(d2.sessions[0].workspace_mode, WorkspaceMode::Worktree);

    let unbound = s.unbind_project_checkout(&proj.project.id).unwrap();
    assert!(unbound.local_path.is_none());
    assert_eq!(unbound.project.hub_project_id.as_deref(), Some("hp-orders"));
    assert!(s.get_task(&d1.task.id).is_ok());
    assert!(s.get_task(&d2.task.id).is_ok());
}

#[test]
fn task_status_stopped_roundtrip_and_legacy_interrupted_migration() {
    let mut s = Store::open_in_memory().unwrap();
    let d = s
        .create_task(&NewTask {
            title: Some("手动停止验证".into()),
            scratch: true,
            ..Default::default()
        })
        .unwrap();
    let updated = s.set_task_status(&d.task.id, TaskStatus::Stopped).unwrap();
    assert_eq!(updated.status, TaskStatus::Stopped);
    assert_eq!(updated.status.as_str(), "stopped");
    assert_eq!(TaskStatus::parse("stopped"), Some(TaskStatus::Stopped));
    let reloaded = s.get_task(&d.task.id).unwrap();
    assert_eq!(reloaded.status, TaskStatus::Stopped);

    // 验证迁移 0007 逻辑：最新回合为 interrupted 但误标 done 的历史任务可被正确识别并修正为 stopped
    let sid = &d.sessions[0].id;
    let turn = s.start_turn(sid, TurnIntent::FollowUp, "测试中断").unwrap();
    s.finish_turn(&turn.id, TurnStatus::Interrupted, Some(("user", "用户手动停止"))).unwrap();
    s.set_task_status(&d.task.id, TaskStatus::Done).unwrap();
    assert_eq!(s.get_task(&d.task.id).unwrap().status, TaskStatus::Done);
    // 复跑 0007 幂等修正 SQL（验证与 migrations.rs 完全一致）
    s.conn
        .execute_batch(
            "UPDATE tasks SET status = 'stopped'
             WHERE status = 'done'
               AND EXISTS (
                 SELECT 1 FROM sessions s
                 JOIN turns t ON t.session_id = s.id
                 WHERE s.task_id = tasks.id
                   AND t.id = (
                     SELECT t2.id FROM sessions s2
                     JOIN turns t2 ON t2.session_id = s2.id
                     WHERE s2.task_id = tasks.id
                     ORDER BY t2.created_at DESC, t2.ordinal DESC
                     LIMIT 1
                   )
                   AND t.status = 'interrupted'
               );",
        )
        .unwrap();
    assert_eq!(s.get_task(&d.task.id).unwrap().status, TaskStatus::Stopped);
}

#[test]
fn kb_doc_uses_counts_distinct_turns_and_skips_index_only() {
    let (mut s, pid) = store_with_project();
    let sid = s.create_task(&NewTask { project_id: Some(pid.clone()), ..Default::default() }).unwrap().sessions[0].id.clone();
    let t1 = s.start_turn(&sid, TurnIntent::Start, "a").unwrap();
    let plan = json!({"type":"knowledge","entries":[
        {"path":"docs/a.md","mode":"full"}, {"path":"docs/b.md","mode":"index"}, {"path":"docs/old.md"}
    ]});
    s.append_item(&t1.id, ItemKind::Notice, None, &plan).unwrap();
    s.append_item(&t1.id, ItemKind::Notice, None, &json!({"type":"knowledge_expanded","path":"docs/a.md"})).unwrap();
    s.append_item(&t1.id, ItemKind::Notice, None, &json!({"type":"other","path":"docs/c.md"})).unwrap();
    s.finish_turn(&t1.id, TurnStatus::Completed, None).unwrap();
    let t2 = s.start_turn(&sid, TurnIntent::FollowUp, "b").unwrap();
    for p in ["docs/a.md", "docs/b.md"] {
        s.append_item(&t2.id, ItemKind::Notice, None, &json!({"type":"knowledge_expanded","path":p})).unwrap();
    }
    let uses = s.kb_doc_uses(&pid).unwrap();
    assert_eq!((uses.len(), uses["docs/a.md"], uses["docs/b.md"], uses["docs/old.md"]), (3, 2, 1, 1));
    assert!(s.kb_doc_uses("other").unwrap().is_empty());
}

#[test]
fn task_requirement_and_drift_report_lifecycle() {
    use crate::drift::*;
    use crate::ids::{new_id, now_ms};

    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("demo", "/tmp/demo", Some("https://git.example.com/demo.git")).unwrap();
    let d = s
        .create_task(&NewTask {
            title: Some("实现需求偏离检测".into()),
            project_id: Some(p.project.id.clone()),
            ..Default::default()
        })
        .unwrap();
    let sid = d.sessions[0].id.clone();
    s.set_session_workspace(&sid, "/tmp/wt", Some("devpulse/req-101"), Some("abc1234"))
        .unwrap();

    // 1. 按分支反查任务
    let matched = s.find_task_by_project_branch(&p.project.id, "devpulse/req-101").unwrap();
    assert_eq!(matched.as_deref(), Some(d.task.id.as_str()));

    // 2. 绑定需求条目与验收标准（自动标准化编号与路径）
    let saved = s
        .upsert_task_requirement(UpsertTaskRequirement {
            task_id: d.task.id.clone(),
            source: "breakdown".into(),
            requirement_id: "REQ-101".into(),
            requirement_title: "支持合并前偏离检测".into(),
            requirement_summary: "覆盖确定性检查与 AI 只读审计".into(),
            baseline_doc_path: Some("docs/requirements/req-101.md".into()),
            baseline_hash: Some("hash-v1".into()),
            baseline_snapshot: Some("基线内容 v1".into()),
            feishu_item_id: None,
            acceptance_criteria: vec![
                AcceptanceCriterion { id: "".into(), text: "提交前校验单号".into(), required: true },
                AcceptanceCriterion { id: "AC-2".into(), text: "生成逐条证据报告".into(), required: true },
                AcceptanceCriterion { id: "".into(), text: "   ".into(), required: false },
            ],
            allowed_paths: vec!["./crates/devpulse-runner/".into(), "../escape".into(), "apps/desktop/src/".into()],
            forbidden_paths: vec!["crates/devpulse-hub/".into()],
        })
        .unwrap();
    assert_eq!(saved.source, "breakdown");
    assert_eq!(saved.acceptance_criteria.len(), 2);
    assert_eq!(saved.acceptance_criteria[0].id, "AC-1");
    assert_eq!(saved.allowed_paths, vec!["crates/devpulse-runner/", "apps/desktop/src/"]);

    // 3. 刷新基线哈希
    let refreshed = s
        .refresh_task_requirement_baseline(&d.task.id, "hash-v2", Some("基线内容 v2"))
        .unwrap();
    assert_eq!(refreshed.baseline_hash.as_deref(), Some("hash-v2"));
    assert_eq!(refreshed.baseline_snapshot.as_deref(), Some("基线内容 v2"));

    // 4. 保存偏离报告、更新用户决策与知识库路径
    let now = now_ms();
    let rep = DriftReport {
        id: new_id(),
        task_id: d.task.id.clone(),
        project_id: Some(p.project.id.clone()),
        trigger: "pre_merge".into(),
        requirement_id: Some("REQ-101".into()),
        requirement_title: Some("支持合并前偏离检测".into()),
        target_branch: Some("v2-rust".into()),
        base_commit: Some("abc1234".into()),
        head_commit: Some("def5678".into()),
        changed_files: vec!["crates/devpulse-runner/src/drift.rs".into()],
        deterministic_checks: vec![DeterministicCheck {
            rule: "requirement_id".into(),
            label: "需求单号检查".into(),
            status: "pass".into(),
            message: "已包含 REQ-101".into(),
            evidence: vec!["feat(drift): 实施偏离检测 (REQ-101)".into()],
        }],
        ai_audit: Some(AiAuditResult {
            agent: "codex".into(),
            model: Some("gpt-5".into()),
            status: "completed".into(),
            summary: "1 项偏离".into(),
            items: vec![CriterionVerdict {
                criterion_id: "AC-1".into(),
                criterion_text: "提交前校验单号".into(),
                verdict: "drifted".into(),
                evidence: "未在提交入口调用".into(),
                suggestion: Some("补充提交前弹窗".into()),
            }],
            extra_scope_findings: vec![],
            error: None,
        }),
        overall_status: "drifted".into(),
        enforcement_mode: "warn_confirm".into(),
        user_action: "pending".into(),
        user_note: None,
        kb_doc_path: None,
        created_at: now,
        updated_at: now,
    };
    s.save_drift_report(&rep).unwrap();
    let list = s.list_drift_reports(&d.task.id, 10).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].overall_status, "drifted");

    let decided = s
        .update_drift_report_decision(&rep.id, "proceeded_with_ack", Some("产品口头确认延后至下期"))
        .unwrap();
    assert_eq!(decided.user_action, "proceeded_with_ack");
    assert_eq!(decided.user_note.as_deref(), Some("产品口头确认延后至下期"));

    let with_kb = s
        .set_drift_report_kb_path(&rep.id, "docs/guides/evolution-drift.md")
        .unwrap();
    assert_eq!(with_kb.kb_doc_path.as_deref(), Some("docs/guides/evolution-drift.md"));

    // 5. 解除绑定
    s.delete_task_requirement(&d.task.id).unwrap();
    assert!(s.get_task_requirement(&d.task.id).unwrap().is_none());
}

#[test]
fn session_injected_knowledge_tracks_resets_and_ignores_early_failures() {
    let (mut s, pid) = store_with_project();
    let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
    let sid = d.sessions[0].id.clone();

    // 1. 正常回合注入 a.md、b.md
    let t1 = s.start_turn(&sid, TurnIntent::Start, "first").unwrap();
    s.append_item(
        &t1.id,
        ItemKind::Notice,
        None,
        &json!({"type": "knowledge", "manifest": {"items": [{"path": ".ai/RULES.md"}, {"path": "docs/arch.md"}]}}),
    )
    .unwrap();
    s.append_item(&t1.id, ItemKind::AgentMessage, None, &json!({"type": "agentMessage", "text": "ok"})).unwrap();
    s.finish_turn(&t1.id, TurnStatus::Completed, None).unwrap();

    let got1 = s.session_injected_knowledge(&sid).unwrap();
    assert!(got1.contains(".ai/RULES.md") && got1.contains("docs/arch.md") && got1.len() == 2);

    // 2. 启动即失败的回合（无任何回复/工具进度）不污染已注入记录
    let t2 = s.start_turn(&sid, TurnIntent::FollowUp, "broken").unwrap();
    s.append_item(
        &t2.id,
        ItemKind::Notice,
        None,
        &json!({"type": "knowledge", "manifest": {"items": [{"path": "docs/unseen.md"}]}}),
    )
    .unwrap();
    s.finish_turn(&t2.id, TurnStatus::Failed, Some(("cli_error", "not found"))).unwrap();
    assert!(!s.session_injected_knowledge(&sid).unwrap().contains("docs/unseen.md"));

    // 3. 引擎内部 contextCompaction 清空已注入集合
    let t3 = s.start_turn(&sid, TurnIntent::FollowUp, "compact").unwrap();
    s.append_item(&t3.id, ItemKind::Notice, None, &json!({"type": "contextCompaction"})).unwrap();
    s.finish_turn(&t3.id, TurnStatus::Completed, None).unwrap();
    assert!(s.session_injected_knowledge(&sid).unwrap().is_empty());

    // 4. fresh_context 回合清空旧集合并保留该回合新注入的条目（即便后置 compaction 通知也不清空）
    let t4 = s.start_turn(&sid, TurnIntent::FreshContext, "fresh").unwrap();
    s.append_item(
        &t4.id,
        ItemKind::Notice,
        None,
        &json!({"type": "knowledge", "manifest": {"items": [{"path": ".ai/RULES.md"}]}}),
    )
    .unwrap();
    s.append_item(&t4.id, ItemKind::Notice, None, &json!({"type": "compaction", "text": "done"})).unwrap();
    s.finish_turn(&t4.id, TurnStatus::Completed, None).unwrap();
    let got4 = s.session_injected_knowledge(&sid).unwrap();
    assert_eq!(got4.len(), 1);
    assert!(got4.contains(".ai/RULES.md"));
}

#[test]
fn session_last_turn_read_only_tracks_phase_transitions() {
    let (mut s, pid) = store_with_project();
    let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
    let sid = d.sessions[0].id.clone();
    assert!(!s.session_last_turn_was_read_only(&sid).unwrap());

    let t1 = s.start_turn(&sid, TurnIntent::Start, "analyze").unwrap();
    s.append_item(&t1.id, ItemKind::Notice, None, &json!({"type": "phase", "read_only": true})).unwrap();
    s.finish_turn(&t1.id, TurnStatus::Completed, None).unwrap();
    assert!(s.session_last_turn_was_read_only(&sid).unwrap());

    let t2 = s.start_turn(&sid, TurnIntent::FollowUp, "execute").unwrap();
    s.finish_turn(&t2.id, TurnStatus::Completed, None).unwrap();
    assert!(!s.session_last_turn_was_read_only(&sid).unwrap());
}

#[test]
fn task_source_is_local_and_removed_on_delete() {
    let (mut s, pid) = store_with_project();
    let source = Some(TaskSource::feishu(Some("小林"), Some("交付组")));
    let d = s.create_task(&NewTask { project_id: Some(pid), source: source.clone(), ..Default::default() }).unwrap();
    assert_eq!(d.source, source);
    assert_eq!(s.task_briefs().unwrap()[0].source, source);
    assert!(!serde_json::to_string(&d.task).unwrap().contains("交付组"));
    s.delete_task(&d.task.id).unwrap();
    assert!(s.meta_get(&format!("task_source:{}", d.task.id)).unwrap().is_none());
}

#[test]
fn jobs_track_lifecycle_and_converge_on_restart() {
    use super::jobs::{JobStatus, NewJob};
    let dir = std::env::temp_dir().join(format!("dp-jobs-{}", new_id()));
    let path = dir.join("t.db");
    let (task_id, keep) = {
        let mut s = Store::open(&path).unwrap();
        let pid = s.add_project("demo", "/tmp/demo", None).unwrap().project.id;
        let d = s.create_task(&NewTask { project_id: Some(pid), ..Default::default() }).unwrap();
        let sid = d.sessions[0].id.clone();
        let turn = s.start_turn(&sid, TurnIntent::Start, "x").unwrap();
        let before = s.changes_since(0, 1000).unwrap().len();
        let job = |key: &'static str| NewJob {
            task_id: &d.task.id, session_id: &sid, turn_id: &turn.id, item_key: key,
            kind: "command", title: "构建", command: "make", background: false,
        };
        let a = s.job_start(&job("a")).unwrap().unwrap();
        assert!(s.job_start(&job("a")).unwrap().is_none(), "同一条目不重复登记");
        let b = s.job_start(&job("b")).unwrap().unwrap();

        let done = s.job_finish(&a.id, JobStatus::Failed, Some(2), "boom", Some(0)).unwrap().unwrap();
        assert_eq!((done.status, done.exit_code, done.ended_at), (JobStatus::Failed, Some(2), Some(done.started_at)));
        assert!(s.job_finish(&a.id, JobStatus::Completed, Some(0), "", None).unwrap().is_none(), "真实结果不被改写");
        assert_eq!(s.job_output(&a.id).unwrap(), "boom");

        s.job_set_background(&b.id, Some("bg-1"), Some("/tmp/out")).unwrap();
        assert_eq!(s.job_find(&sid, "bg-1").unwrap().unwrap().id, b.id);
        assert_eq!(s.jobs_of_task(&d.task.id).unwrap()[0].id, b.id, "运行中排在最前");
        assert_eq!(s.changes_since(0, 1000).unwrap().len(), before, "作业不进入同步日志");
        (d.task.id, b.id)
    };
    let mut s = Store::open(&path).unwrap();
    let b = s.job_get(&keep).unwrap();
    assert_eq!(b.status, JobStatus::Stopped);
    assert!(b.ended_at.is_some());
    s.delete_task(&task_id).unwrap();
    assert!(s.jobs_of_task(&task_id).unwrap().is_empty());
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn fork_copies_ended_turns_only_and_leaves_source_untouched() {
    use super::fork::TaskFork;
    let (mut s, pid) = store_with_project();
    let src = s.create_task(&NewTask { title: Some("原任务".into()), project_id: Some(pid.clone()), ..Default::default() }).unwrap();
    let sid = src.sessions[0].id.clone();
    let t1 = s.start_turn(&sid, TurnIntent::Start, "一").unwrap();
    s.append_item(&t1.id, ItemKind::AgentMessage, Some("e1"), &serde_json::json!({"text": "答一"})).unwrap();
    s.append_item(&t1.id, ItemKind::Notice, None, &serde_json::json!({"type": "knowledge", "entries": []})).unwrap();
    s.finish_turn(&t1.id, TurnStatus::Completed, None).unwrap();
    // 换 Agent 后的第二个会话也要带上
    let sid2 = s.add_session_for_agent(&src.task.id, "claude").unwrap().id;
    let t2 = s.start_turn(&sid2, TurnIntent::FollowUp, "二").unwrap();
    s.finish_turn(&t2.id, TurnStatus::Interrupted, None).unwrap();
    let t3 = s.start_turn(&sid2, TurnIntent::FollowUp, "三").unwrap();
    s.append_item(&t3.id, ItemKind::AgentMessage, None, &serde_json::json!({"text": "进行中"})).unwrap();
    s.meta_set(&format!("task_kb_prefs:{}", src.task.id), Some("{}")).unwrap();
    assert_eq!(s.task_security_policy_set(&src.task.id, Some("supervised")).unwrap().as_deref(), Some("supervised"));
    assert_eq!(s.task_detail(&src.task.id).unwrap().security_policy.as_deref(), Some("supervised"));
    assert!(s.task_security_policy_set(&src.task.id, Some("invalid_mode")).is_err());
    let before = serde_json::to_value(s.task_detail(&src.task.id).unwrap()).unwrap();
    let activity = s.turn_activity(0).unwrap().len();
    std::thread::sleep(std::time::Duration::from_millis(3));

    let dst = s.create_task(&NewTask { title: Some("原任务（分叉）".into()), project_id: Some(pid), ..Default::default() }).unwrap();
    let fork = TaskFork { source_task_id: src.task.id.clone(), source_title: "原任务".into(), pending: true, ..Default::default() };
    assert_eq!(s.copy_ended_turns(&dst.task.id, &fork).unwrap(), 2);
    assert!(s.copy_ended_turns(&dst.task.id, &fork).is_err(), "不重复复制");

    let d = s.task_detail(&dst.task.id).unwrap();
    assert_eq!(d.fork.as_ref(), Some(&fork));
    assert_eq!(d.turns.iter().map(|t| (t.ordinal, t.prompt.as_str(), t.status)).collect::<Vec<_>>(),
        [(1, "一", TurnStatus::Completed), (2, "二", TurnStatus::Interrupted)]);
    assert_eq!(d.turns[0].created_at, t1.created_at, "保留原时间");
    assert!(d.turns.iter().all(|t| t.engine_turn_id.is_none() && t.session_id == d.sessions[0].id));
    assert_eq!(d.items.len(), 1, "知识库注入提示不复制");
    assert_eq!((d.items[0].payload["text"].as_str(), d.items[0].turn_id.as_str()), (Some("答一"), d.turns[0].id.as_str()));
    assert!(s.meta_get(&format!("task_kb_prefs:{}", dst.task.id)).unwrap().is_some());
    assert_eq!(d.security_policy.as_deref(), Some("supervised"), "分叉会话继承原任务安全策略");
    assert_eq!(s.task_security_policy_set(&dst.task.id, None).unwrap(), None);
    assert_eq!(s.task_detail(&dst.task.id).unwrap().security_policy, None);
    assert_eq!(serde_json::to_value(s.task_detail(&src.task.id).unwrap()).unwrap(), before, "原会话不变");

    assert_eq!(s.turn_activity(0).unwrap().len(), activity, "复制的回合不重复计入统计");
    assert_eq!(s.task_prior_active_ms(&dst.task.id).unwrap(), 0);
    // 继续对话时序号接续
    let t = s.start_turn(&d.sessions[0].id, TurnIntent::FollowUp, "四").unwrap();
    assert_eq!(t.ordinal, 3);
    assert_eq!(s.append_item(&t.id, ItemKind::AgentMessage, None, &serde_json::json!({"text": "x"})).unwrap().unwrap().seq, 2);
    s.finish_turn(&t.id, TurnStatus::Completed, None).unwrap();
    assert_eq!(s.turn_activity(0).unwrap().len(), activity + 1);
    s.delete_task(&dst.task.id).unwrap();
    assert!(s.task_fork_get(&dst.task.id).unwrap().is_none());
}

#[test]
fn onboarding_mark_survives_restart_and_backfills_existing_users() {
    let dir = std::env::temp_dir().join(format!("dp-onboard-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("a.db");
    {
        // 真首装：未完成；期间添加项目并重启，引导仍未完成
        let mut s = Store::open(&db).unwrap();
        assert!(!s.onboarding_done().unwrap());
        s.add_project("甲", "/tmp/onboard-a", None).unwrap();
    }
    {
        let mut s = Store::open(&db).unwrap();
        assert!(!s.onboarding_done().unwrap());
        s.complete_onboarding().unwrap();
    }
    assert!(Store::open(&db).unwrap().onboarding_done().unwrap());
    // 旧版本留下的数据没有标记：已有项目即补记完成
    let mut old = Store::open_in_memory().unwrap();
    old.add_project("乙", "/tmp/onboard-b", None).unwrap();
    assert!(old.onboarding_done().unwrap());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn legacy_feishu_task_titles_are_cleaned_and_source_backfilled_on_open() {
    let dir = std::env::temp_dir().join(format!("dp-feishu-backfill-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("legacy.db");
    let (dirty_id, clean_id) = {
        let mut s = Store::open(&db).unwrap();
        let p = s.add_project("devpulse", "/tmp/dp-backfill", None).unwrap();
        let dirty = s
            .create_task(&NewTask {
                title: Some("[团队飞书] <p>https://acme.feishu.cn/docx/abc</p>".into()),
                project_id: Some(p.project.id.clone()),
                ..Default::default()
            })
            .unwrap();
        let sid = dirty.sessions[0].id.clone();
        let _ = s
            .start_turn(
                &sid,
                TurnIntent::Start,
                "[团队飞书群「支付研发群」· 来自 产品小美]\n<p>https://acme.feishu.cn/docx/abc</p>\n订单提交偶发 502",
            )
            .unwrap();
        let clean = s
            .create_task(&NewTask {
                title: Some("https://example.com 手动任务标题不清洗".into()),
                project_id: Some(p.project.id),
                ..Default::default()
            })
            .unwrap();
        // 模拟老版本数据库尚未执行过回填标记
        s.meta_set("feishu_title_backfill_v1", None).unwrap();
        (dirty.task.id, clean.task.id)
    };
    let s = Store::open(&db).unwrap();
    let d1 = s.task_detail(&dirty_id).unwrap();
    assert_eq!(d1.task.title, "订单提交偶发 502");
    assert_eq!(d1.source, Some(TaskSource::feishu(Some("产品小美"), Some("支付研发群"))));
    let d2 = s.task_detail(&clean_id).unwrap();
    assert_eq!(d2.task.title, "https://example.com 手动任务标题不清洗");
    assert_eq!(d2.source, None);
    assert_eq!(s.meta_get("feishu_title_backfill_v1").unwrap().as_deref(), Some("1"));
    drop(s);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn restart_cleans_zero_turn_orphan_and_split_brain_stuck_tasks() {
    let dir = std::env::temp_dir().join(format!("dp-restart-stuck-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("stuck.db");
    let (zero_turn_id, split_brain_id, orphan_interrupted_id, orphan_completed_id) = {
        let mut s = Store::open(&db).unwrap();
        let p = s.add_project("demo", "/tmp/demo-stuck", None).unwrap();

        // 1) 0 回合卡死在 active（准备阶段崩溃/卡死）
        let t0 = s
            .create_task(&NewTask {
                title: Some("准备期卡死任务".into()),
                project_id: Some(p.project.id.clone()),
                ..Default::default()
            })
            .unwrap();

        // 2) 分裂脏数据：任务已被置 stopped，但会话与回合仍停留在 running
        let t1 = s
            .create_task(&NewTask {
                title: Some("分裂脏数据任务".into()),
                project_id: Some(p.project.id.clone()),
                ..Default::default()
            })
            .unwrap();
        let _turn1 = s.start_turn(&t1.sessions[0].id, TurnIntent::Start, "分析问题").unwrap();
        s.set_session_status(&t1.sessions[0].id, SessionStatus::Running).unwrap();
        s.set_task_status(&t1.task.id, TaskStatus::Stopped).unwrap();

        // 3) 孤儿 active：回合已 interrupted 但任务主状态残留 active
        let t2 = s
            .create_task(&NewTask {
                title: Some("孤儿已中断任务".into()),
                project_id: Some(p.project.id.clone()),
                ..Default::default()
            })
            .unwrap();
        let turn2 = s.start_turn(&t2.sessions[0].id, TurnIntent::Start, "中途停止").unwrap();
        s.finish_turn(&turn2.id, TurnStatus::Interrupted, Some(("user_stopped", "用户停止"))).unwrap();
        s.set_task_status(&t2.task.id, TaskStatus::Active).unwrap();

        // 4) 孤儿 active：回合已完成但缺失 ended_at 且任务状态残留 active
        let t3 = s
            .create_task(&NewTask {
                title: Some("孤儿已完成任务".into()),
                project_id: Some(p.project.id),
                ..Default::default()
            })
            .unwrap();
        let turn3 = s.start_turn(&t3.sessions[0].id, TurnIntent::Start, "完成").unwrap();
        s.conn
            .execute("UPDATE turns SET status='completed', ended_at=NULL WHERE id=?1", [&turn3.id])
            .unwrap();

        (t0.task.id, t1.task.id, t2.task.id, t3.task.id)
    };

    let s = Store::open(&db).unwrap();
    let d0 = s.task_detail(&zero_turn_id).unwrap();
    assert_eq!(d0.task.status, TaskStatus::Stopped, "0 回合历史卡死任务启动时必须清理为 stopped");
    assert_eq!(d0.sessions[0].status, SessionStatus::Idle);

    let d1 = s.task_detail(&split_brain_id).unwrap();
    assert_eq!(d1.task.status, TaskStatus::Stopped, "已停任务不应被误改为 attention");
    assert_eq!(d1.sessions[0].status, SessionStatus::Idle);
    assert_eq!(d1.turns[0].status, TurnStatus::Interrupted);
    assert!(d1.turns[0].ended_at.is_some(), "残留 running 回合必须写入 ended_at 冻结计时");

    let d2 = s.task_detail(&orphan_interrupted_id).unwrap();
    assert_eq!(d2.task.status, TaskStatus::Stopped, "末回合为 interrupted 的孤儿 active 任务必须收敛为 stopped");

    let d3 = s.task_detail(&orphan_completed_id).unwrap();
    assert_eq!(d3.task.status, TaskStatus::Done, "末回合为 completed 的孤儿 active 任务必须收敛为 done");
    assert!(d3.turns[0].ended_at.is_some(), "终态缺失 ended_at 的回合必须补齐结束时间");

    drop(s);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn converge_task_stopped_atomically_settles_turns_sessions_and_freezes_end_time() {
    let (mut s, pid) = store_with_project();
    let d = s
        .create_task(&NewTask {
            title: Some("原子停止测试".into()),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    let sid = d.sessions[0].id.clone();
    let turn = s.start_turn(&sid, TurnIntent::Start, "长时间执行").unwrap();
    s.set_session_status(&sid, SessionStatus::Running).unwrap();
    let frozen_ts = turn.started_at.unwrap() + 1234;

    let (task, sessions, turns) = s
        .converge_task_stopped(&d.task.id, Some(frozen_ts), Some(("user_stopped", "用户已停止")))
        .unwrap();
    assert_eq!(task.status, TaskStatus::Stopped);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].status, SessionStatus::Idle);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].status, TurnStatus::Interrupted);
    assert_eq!(turns[0].ended_at, Some(frozen_ts.min(turns[0].updated_at)));
    assert_eq!(turns[0].failure_kind.as_deref(), Some("user_stopped"));
}

#[test]
fn late_result_cannot_overwrite_settled_turn_or_done_task() {
    let mut s = Store::open_in_memory().unwrap();
    let d = s.create_task(&NewTask { title: Some("迟到结果".into()), scratch: true, ..Default::default() }).unwrap();
    let sid = d.sessions[0].id.clone();
    let t = s.start_turn(&sid, TurnIntent::Start, "x").unwrap();
    let first = s.settle_turn_at(&t.id, TurnStatus::Failed, Some(("silent_timeout", "无输出")), None).unwrap().unwrap();
    assert!(s.settle_turn_at(&t.id, TurnStatus::Interrupted, None, None).unwrap().is_none());
    let kept = s.finish_turn(&t.id, TurnStatus::Completed, None).unwrap();
    assert_eq!((kept.status, kept.failure_kind.as_deref()), (TurnStatus::Failed, Some("silent_timeout")));
    assert_eq!(kept.ended_at, first.ended_at);

    s.set_task_status(&d.task.id, TaskStatus::Done).unwrap();
    let (task, _, turns) = s.converge_task_stopped(&d.task.id, None, Some(("user_stopped", "停止"))).unwrap();
    assert_eq!(task.status, TaskStatus::Done, "已完成的任务不得改成已停止");
    assert!(turns.is_empty());
}

#[test]
fn upgrading_old_database_keeps_backups_of_previous_schema() {
    let dir = std::env::temp_dir().join(format!("dp-mig-bak-{}", new_id()));
    let db = dir.join("devpulse.db");
    drop(Store::open(&db).unwrap());
    let baks = || {
        let mut v: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|f| f.unwrap().file_name().into_string().ok())
            .filter(|n| n.contains(".pre-v"))
            .collect();
        v.sort();
        v
    };
    assert!(baks().is_empty(), "新库无需备份");
    for v in [1, 2, 3] {
        std::fs::remove_file(&db).unwrap();
        for ext in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.join(format!("devpulse.db{ext}")));
        }
        let c = Connection::open(&db).unwrap();
        for sql in migrations::MIGRATIONS.iter().take(v) {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", v as i64).unwrap();
        drop(c);
        drop(Store::open(&db).unwrap());
    }
    assert_eq!(baks(), ["devpulse.db.pre-v2.bak", "devpulse.db.pre-v3.bak"], "只保留最近两份");
    let old = Connection::open(dir.join("devpulse.db.pre-v3.bak")).unwrap();
    assert_eq!(old.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 3);

    // 降级安装：报错且不改动数据
    let c = Connection::open(&db).unwrap();
    c.pragma_update(None, "user_version", 9999).unwrap();
    drop(c);
    assert!(Store::open(&db).err().unwrap().to_string().contains("请升级 DevPulse"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn task_briefs_returns_cached_diff_line_totals() {
    let (mut s, pid) = store_with_project();
    let d = s
        .create_task(&NewTask {
            title: Some("通知行数缓存".into()),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    let brief_before = s.task_briefs().unwrap().into_iter().find(|b| b.task_id == d.task.id).unwrap();
    assert_eq!(brief_before.additions, None);
    assert_eq!(brief_before.deletions, None);

    s.save_task_diff_totals(&d.task.id, DiffLineTotals { additions: 128, deletions: 45 })
        .unwrap();
    let brief_after = s.task_briefs().unwrap().into_iter().find(|b| b.task_id == d.task.id).unwrap();
    assert_eq!(brief_after.additions, Some(128));
    assert_eq!(brief_after.deletions, Some(45));
}

#[test]
fn project_worktree_preflight_and_session_fallback_persist_locally() {
    let (mut s, pid) = store_with_project();
    let initial = s.get_project(&pid).unwrap();
    assert_eq!(initial.default_workspace_mode, Some(WorkspaceMode::Worktree));
    assert!(initial.worktree_preflight.is_none());

    let preflight = WorktreePreflight {
        supported: false,
        recommended_mode: WorkspaceMode::InPlace,
        reason: Some("检测到锁文件 .git/index.lock".into()),
        raw_error: Some("index.lock exists".into()),
        suggestions: vec!["清理残留锁文件".into()],
        checks: vec![WorktreePreflightCheck {
            id: "lock_files".into(),
            label: "仓库锁文件".into(),
            ok: false,
            detail: "检测到 .git/index.lock".into(),
            raw_error: None,
        }],
        current_branch: Some("feat".into()),
        protected_branch: false,
        branch_protection_notice: Some("分支保护提醒：当前在 feat 分支直接修改原目录".into()),
        checked_at: 1_700_000_000_000,
    };
    let updated = s.set_project_worktree_preflight(&pid, &preflight).unwrap();
    assert_eq!(updated.default_workspace_mode, Some(WorkspaceMode::InPlace));
    assert_eq!(updated.worktree_preflight.as_ref(), Some(&preflight));

    // 换绑不同目录时自动重置旧预检，避免沿用过期结论
    let rebound = s.bind_project_checkout(&pid, "/tmp/demo-other").unwrap();
    assert_eq!(rebound.default_workspace_mode, Some(WorkspaceMode::Worktree));
    assert!(rebound.worktree_preflight.is_none());

    // 会话工作区自动降级回写模式 + 持久化 fallback 信息，随 task_detail 一起返回
    let detail = s
        .create_task(&NewTask {
            title: Some("降级测试".into()),
            project_id: Some(pid.clone()),
            ..Default::default()
        })
        .unwrap();
    let sid = detail.sessions[0].id.clone();
    assert_eq!(detail.sessions[0].workspace_mode, WorkspaceMode::Worktree);
    let sess = s
        .set_session_workspace_with_mode(&sid, WorkspaceMode::InPlace, "/tmp/demo-other", Some("feat"), Some("abc123"))
        .unwrap();
    assert_eq!(sess.workspace_mode, WorkspaceMode::InPlace);
    let fb = WorkspaceFallbackInfo {
        source: "runtime_fallback".into(),
        reason: "独立工作区创建失败，已自动降级为直接修改原项目目录".into(),
        raw_error: Some("fatal: Unable to create index.lock".into()),
        branch: Some("feat".into()),
        protected_branch: false,
        branch_protection_notice: "分支保护提醒：当前在原项目目录的「feat」分支修改".into(),
        occurred_at: 1_700_000_000_123,
    };
    s.set_session_workspace_fallback(&sid, Some(&fb)).unwrap();
    let loaded = s.task_detail(&detail.task.id).unwrap();
    assert_eq!(loaded.sessions[0].workspace_mode, WorkspaceMode::InPlace);
    assert_eq!(loaded.workspace_fallback.as_ref(), Some(&fb));

    // 解绑目录后清空预检展示
    let unbound = s.unbind_project_checkout(&pid).unwrap();
    assert_eq!(unbound.default_workspace_mode, None);
    assert!(unbound.worktree_preflight.is_none());
}

#[test]
fn bot_all_projects_covers_new_projects_and_revokes_cleanly() {
    let mut s = Store::open_in_memory().unwrap();
    let a = s.add_project("a", "/tmp/all-a", None).unwrap().project.id;
    s.bot_authorize_existing("b1", "https://h", "sp", &"a".repeat(128), &"b".repeat(128), "Muse", &[], true, true, None, "auto").unwrap();
    assert!(s.bot_grant("b1", &a, true).is_ok());
    let b = s.add_project("b", "/tmp/all-b", None).unwrap().project.id;
    assert!(s.bot_grant("b1", &b, true).is_ok(), "以后新增的项目自动包含");
    // 关闭开任务：已登记过的项目不能残留旧权限
    s.bot_permissions_ex("b1", &[], false, true, None, "auto").unwrap();
    for p in [&a, &b] {
        assert!(s.bot_grant("b1", p, true).is_err());
        assert!(s.bot_grant("b1", p, false).is_ok());
    }
    // 改回指定项目：其余项目立即收回
    s.bot_permissions_ex("b1", &[a.clone()], true, false, None, "auto").unwrap();
    assert!(s.bot_grant("b1", &a, true).is_ok());
    assert!(s.bot_grant("b1", &b, false).is_err());
    assert!(s.bot_permissions_ex("b1", &[], true, false, None, "auto").is_err());
}

#[test]
fn bot_grant_ttl_expires_settles_and_renews() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("p", "/tmp/ttl-p", None).unwrap().project.id;
    s.bot_authorize_existing("b1", "https://h", "sp", &"a".repeat(128), &"b".repeat(128), "Muse", &[p.clone()], true, false, None, "auto").unwrap();
    assert!(s.bots().unwrap()[0]["grant_expires"].is_null());
    s.bot_set_ttl("b1", bots::parse_ttl_days(Some(7)).unwrap()).unwrap();
    assert!(s.bot_grant("b1", &p, true).is_ok());
    assert!(s.bot_settle_expired().unwrap().is_empty());
    s.conn.execute("UPDATE external_bots SET grant_expires=1", []).unwrap();
    assert!(s.bot_grant("b1", &p, true).unwrap_err().to_string().contains("到期"));
    assert_eq!(s.bots().unwrap()[0]["grant_expired"], true);
    assert_eq!(s.bot_settle_expired().unwrap().len(), 1);
    assert!(s.bot_settle_expired().unwrap().is_empty());
    s.bot_set_ttl("b1", None).unwrap();
    assert!(s.bot_grant("b1", &p, true).is_ok());
    assert!(bots::parse_ttl_days(Some(3650)).is_err());
}

#[test]
fn imports_native_session_once_and_keeps_history_out_of_sync() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("p", "/tmp/imp-p", None).unwrap().project.id;
    let before = s.changes_since(0, 1000).unwrap().len();
    let turns = [imports::ImportedTurn { prompt: "修 bug".into(), replies: vec!["好了".into()], started_at: 10, ended_at: 20 }];
    let imp = imports::ImportSession { engine: "claude", thread_id: "th", project_id: &p, cwd: "/tmp/imp-p", branch: None, title: "修 bug", turns: &turns };
    let (task, fresh) = s.import_session(&imp).unwrap();
    assert!(fresh);
    assert_eq!(s.import_session(&imp).unwrap(), (task.clone(), false));
    let d = s.task_detail(&task).unwrap();
    assert_eq!(d.sessions[0].engine_thread_id.as_deref(), Some("th"));
    assert_eq!(d.items.len(), 2);
    assert_eq!(d.task.last_activity_at, 20);
    // 只登记任务与会话元数据，历史正文不进同步日志
    assert_eq!(s.changes_since(0, 1000).unwrap().len(), before + 2);
}

/// 旧版停在「待处理」的只读任务，升级后自动补记为已完成；飞书提单仍等待确认。
#[test]
fn reopen_settles_finished_read_only_tasks_except_feishu() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let (plain, feishu) = {
        let mut s = Store::open(&path).unwrap();
        let mut make = |source: Option<TaskSource>| {
            let d = s.create_task(&NewTask { title: Some("只读".into()), scratch: true, source, ..Default::default() }).unwrap();
            let t = s.start_turn(&d.sessions[0].id, TurnIntent::FollowUp, "看看").unwrap();
            s.append_item(&t.id, ItemKind::Notice, None, &serde_json::json!({"type":"phase","read_only":true})).unwrap();
            s.settle_turn_at(&t.id, TurnStatus::Completed, None, None).unwrap();
            s.set_session_status(&d.sessions[0].id, SessionStatus::Idle).unwrap();
            s.set_task_status(&d.task.id, TaskStatus::Attention).unwrap();
            d.task.id
        };
        (make(None), make(Some(TaskSource::feishu(None, None))))
    };
    let s = Store::open(&path).unwrap();
    assert_eq!(s.get_task(&plain).unwrap().status, TaskStatus::Done);
    assert_eq!(s.get_task(&feishu).unwrap().status, TaskStatus::Attention);
    let waiting: Vec<_> = s.task_briefs().unwrap().into_iter().filter(|b| b.awaiting_confirmation).map(|b| b.task_id).collect();
    assert_eq!(waiting, [feishu]);
}

#[test]
fn multi_team_reused_url_never_rebinds_a_known_identity() {
    let mut s = Store::open_in_memory().unwrap();
    let first = s.upsert_team_space("https://example.test", Some("a"), "个人").unwrap();
    let second = s.upsert_team_space("https://example.test", Some("b"), "团队").unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(s.get_space(&first.id).unwrap().team_id.as_deref(), Some("a"));
    let moved = s.upsert_team_space("https://new.test", Some("a"), "个人").unwrap();
    assert_eq!(first.id, moved.id);
}
