use super::*;
use serde_json::json;

const P: &str = "github";
const REPO: &str = "git@github.com:example/demo.git";

fn dev() -> Store {
    let mut s = Store::open_in_memory().unwrap();
    s.set_sync_target(P, "sync-repo").unwrap();
    s
}

/// 把 `from` 的全部本机变更交给 `to`（由游标去重）。
fn pull(to: &mut Store, from: &Store) -> ImportStats {
    let batch = DeviceBatch {
        device_id: from.device_id().into(),
        name: "书房主机".into(),
        last_push_at: 1,
        records: from.export_since(0).unwrap(),
    };
    to.import_batches(P, &[batch]).unwrap()
}

fn seed(s: &mut Store) -> TaskDetail {
    let p = s.add_project("demo", "/work/a/demo", Some(REPO)).unwrap();
    s.create_task(&NewTask { title: Some("TITLE-LOCAL".into()), project_id: Some(p.project.id), ..Default::default() })
        .unwrap()
}

#[test]
fn export_contains_only_structured_state() {
    let mut a = dev();
    let d = seed(&mut a);
    let sid = &d.sessions[0].id;
    a.set_session_workspace(sid, "/work/a/wt", Some("devpulse/abcd1234"), Some("BASE-LOCAL")).unwrap();
    a.set_session_thread(sid, "THREAD-LOCAL").unwrap();
    let t = a.start_turn(sid, TurnIntent::Start, "PROMPT-LOCAL").unwrap();
    a.append_item(&t.id, ItemKind::AgentMessage, None, &json!({"text": "REPLY-LOCAL"})).unwrap();
    a.finish_turn(&t.id, TurnStatus::Failed, Some(("engine_error", "FAIL-LOCAL"))).unwrap();
    let out = serde_json::to_string(&a.export_since(0).unwrap()).unwrap();
    for leak in ["LOCAL", "/work", "example", "github.com"] {
        assert!(!out.contains(leak), "不应导出 {leak}: {out}");
    }
    for keep in ["devpulse/abcd1234", "engine_error", "\"name\":\"demo\""] {
        assert!(out.contains(keep), "缺少 {keep}: {out}");
    }
    // 用户自定义分支名与非标识符失败分类不外发
    a.set_session_workspace(sid, "/work/a/wt", Some("custom-name"), None).unwrap();
    a.finish_turn(&t.id, TurnStatus::Failed, Some(("Some detail text", ""))).unwrap();
    let out = serde_json::to_string(&a.export_since(0).unwrap()).unwrap();
    assert!(!out.contains("custom-name") && !out.contains("detail"));
}

#[test]
fn repo_key_normalizes_and_ignores_local_paths() {
    let k = repo_key(REPO);
    assert!(k.is_some());
    assert_eq!(k, repo_key("https://github.com/Example/Demo"));
    assert_eq!(k, repo_key("ssh://git@github.com/example/demo.git/"));
    assert_ne!(k, repo_key("https://github.com/example/other"));
    for local in ["/srv/repo", "file:///srv/repo", r"C:\repo", "../repo"] {
        assert_eq!(repo_key(local), None, "{local}");
    }
}

#[test]
fn cursor_is_incremental_and_import_does_not_echo() {
    let (mut a, mut b) = (dev(), dev());
    let d = seed(&mut a);
    assert_eq!(pull(&mut b, &a).applied, 3);
    assert!(b.get_task(&d.task.id).unwrap().title.starts_with("书房主机 的任务 #"));
    assert!(b.export_since(0).unwrap().is_empty(), "导入不得产生回声");
    assert_eq!((a.list_local_tasks().unwrap().len(), b.list_local_tasks().unwrap().len()), (1, 0));
    assert_eq!(pull(&mut b, &a), ImportStats::default(), "游标之前的记录不重复处理");
    let head = b.sync_peer(P).unwrap().unwrap().devices[a.device_id()].seq;
    a.set_task_pinned(&d.task.id, true).unwrap();
    assert_eq!(a.export_since(head).unwrap().len(), 1);
    assert_eq!(pull(&mut b, &a).applied, 1);
    assert!(b.get_task(&d.task.id).unwrap().pinned);
    // 换目标后游标清零
    b.set_sync_target(P, "other").unwrap();
    assert!(b.sync_peer(P).unwrap().unwrap().devices.is_empty());
}

#[test]
fn concurrent_edits_converge_on_all_devices() {
    let (mut a, mut b, mut c) = (dev(), dev(), dev());
    let id = seed(&mut a).task.id;
    pull(&mut b, &a);
    pull(&mut c, &a);
    // 同 rev 平局：设备 ID 较大者胜，与到达顺序无关
    a.set_task_status(&id, TaskStatus::Done).unwrap();
    b.set_task_status(&id, TaskStatus::Attention).unwrap();
    let from_a = DeviceBatch { device_id: a.device_id().into(), records: a.export_since(0).unwrap(), ..Default::default() };
    let from_b = DeviceBatch { device_id: b.device_id().into(), records: b.export_since(0).unwrap(), ..Default::default() };
    a.import_batches(P, std::slice::from_ref(&from_b)).unwrap();
    b.import_batches(P, std::slice::from_ref(&from_a)).unwrap();
    c.import_batches(P, &[from_b, from_a]).unwrap();
    let want = if a.device_id() > b.device_id() { TaskStatus::Done } else { TaskStatus::Attention };
    for s in [&a, &b, &c] {
        assert_eq!(s.get_task(&id).unwrap().status, want);
    }
    // rev 更高者胜
    a.set_task_pinned(&id, true).unwrap();
    a.set_task_status(&id, TaskStatus::Done).unwrap();
    b.set_task_status(&id, TaskStatus::Active).unwrap();
    pull(&mut a, &b);
    pull(&mut b, &a);
    for s in [&a, &b] {
        let t = s.get_task(&id).unwrap();
        assert!(t.pinned && t.status == TaskStatus::Done);
    }
}

#[test]
fn delete_wins_and_only_exec_device_may_delete() {
    let (mut a, mut b) = (dev(), dev());
    let id = seed(&mut a).task.id;
    pull(&mut b, &a);
    assert!(b.delete_task(&id).is_err());
    b.set_task_pinned(&id, true).unwrap();
    b.set_task_pinned(&id, false).unwrap();
    a.delete_task(&id).unwrap();
    pull(&mut b, &a);
    pull(&mut a, &b);
    assert!(a.get_task(&id).is_err() && b.get_task(&id).is_err());
}

#[test]
fn single_writer_rule_rejects_foreign_session_records() {
    let (mut a, b) = (dev(), dev());
    let d = seed(&mut a);
    let mut rec = a.export_since(0).unwrap().into_iter().find(|r| r.id == d.sessions[0].id).unwrap();
    rec.rev = 99;
    rec.seq = 1000;
    let batch = DeviceBatch { device_id: b.device_id().into(), records: vec![rec], ..Default::default() };
    assert_eq!(a.import_batches(P, &[batch]).unwrap().rejected, 1);
}

#[test]
fn local_title_survives_remote_updates() {
    let (mut a, mut b) = (dev(), dev());
    let id = seed(&mut a).task.id;
    pull(&mut b, &a);
    b.rename_task(&id, "本机别名", TitleSource::User).unwrap();
    pull(&mut a, &b);
    assert_eq!(a.get_task(&id).unwrap().title, "TITLE-LOCAL");
    a.set_task_pinned(&id, true).unwrap();
    pull(&mut b, &a);
    let t = b.get_task(&id).unwrap();
    assert!(t.pinned && t.title == "本机别名");
}

#[test]
fn same_repo_reuses_synced_project() {
    let (mut a, mut b) = (dev(), dev());
    let pid = seed(&mut a).task.project_id.unwrap();
    pull(&mut b, &a);
    let p = b.add_project("demo", "/work/b/demo", Some("https://github.com/example/demo")).unwrap();
    assert_eq!(p.project.id, pid);
    assert_eq!(b.list_projects().unwrap().len(), 1);
    // B 取消登记不影响 A 的检出
    b.remove_project(&pid).unwrap();
    pull(&mut a, &b);
    assert_eq!(a.list_projects().unwrap().len(), 1);
}

#[test]
fn scratch_is_never_exported() {
    let mut a = dev();
    let d = a.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
    a.start_turn(&d.sessions[0].id, TurnIntent::Start, "x").unwrap();
    assert!(a.export_since(0).unwrap().is_empty());
}

#[test]
fn restart_converges_only_local_sessions_and_logs_it() {
    let dir = std::env::temp_dir().join(format!("dp-sync-{}", crate::ids::new_id()));
    let path = dir.join("b.db");
    let mut a = dev();
    let da = seed(&mut a);
    a.start_turn(&da.sessions[0].id, TurnIntent::Start, "x").unwrap();
    let (local_turn, head) = {
        let mut b = Store::open(&path).unwrap();
        b.set_sync_target(P, "t").unwrap();
        pull(&mut b, &a);
        let p = b.add_project("own", "/work/b/own", None).unwrap();
        let d = b.create_task(&NewTask { project_id: Some(p.project.id), ..Default::default() }).unwrap();
        let t = b.start_turn(&d.sessions[0].id, TurnIntent::Start, "y").unwrap();
        (t.id, b.export_since(0).unwrap().last().unwrap().seq)
    };
    let b = Store::open(&path).unwrap();
    assert_eq!(b.task_detail(&da.task.id).unwrap().turns[0].status, TurnStatus::Running);
    assert_eq!(b.get_turn(&local_turn).unwrap().status, TurnStatus::Interrupted);
    assert!(b.export_since(head).unwrap().iter().any(|r| r.id == local_turn));
    drop(b);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn missing_parent_defers_cursor_until_parent_arrives() {
    let (mut a, mut b, mut c) = (dev(), dev(), dev());
    // A 创建项目，B 拉取到项目后在其下创建任务
    let p = a.add_project("demo", "/work/a/demo", Some(REPO)).unwrap();
    pull(&mut b, &a);
    let task_b = b
        .create_task(&NewTask { project_id: Some(p.project.id.clone()), ..Default::default() })
        .unwrap();

    // C 先只拉取 B 的记录（此时 A 尚未推送，C 缺少父项目）
    let st1 = pull(&mut c, &b);
    assert_eq!(st1.applied, 0);
    assert!(st1.rejected >= 1);
    assert!(c.get_task(&task_b.task.id).is_err());
    let cursor_before = c.sync_peer(P).unwrap().unwrap().devices[b.device_id()].seq;
    let b_max_seq = b.export_since(0).unwrap().iter().map(|r| r.seq).max().unwrap();
    assert!(cursor_before < b_max_seq, "缺父记录时游标不得越过该 seq");

    // 随后 A 推送到达 C，C 再次拉取 B 时自动补齐该任务与会话
    pull(&mut c, &a);
    let st2 = pull(&mut c, &b);
    assert_eq!(st2.applied, 2);
    assert!(c.get_task(&task_b.task.id).is_ok());
    assert_eq!(c.sync_peer(P).unwrap().unwrap().devices[b.device_id()].seq, b_max_seq);
}

#[test]
fn line_merge_3way_auto_merges_different_lines_and_keeps_same_line_conflict() {
    let base = "line1\nline2\nline3\nline4";
    // 同文件不同行修改：自动合并，无冲突
    let local = "line1-A\nline2\nline3\nline4";
    let remote = "line1\nline2\nline3\nline4-B";
    let clean = merge_lines_3way(base, local, remote);
    assert!(clean.is_clean(), "不同行改动不应冲突: {:?}", clean.conflicts);
    assert_eq!(clean.merged, "line1-A\nline2\nline3\nline4-B");

    // 同一行改为相同内容：自动消解，无冲突
    let same = merge_lines_3way(base, "line1\nline2-X\nline3\nline4", "line1\nline2-X\nline3\nline4");
    assert!(same.is_clean());
    assert_eq!(same.merged, "line1\nline2-X\nline3\nline4");

    // 同一行改为不同内容 + 不同行改动混合：不同行自动合并，同行冲突保留双版本
    let local_c = "line1-A\nline2-LOCAL\nline3\nline4";
    let remote_c = "line1\nline2-REMOTE\nline3\nline4-B";
    let res = merge_lines_3way(base, local_c, remote_c);
    assert!(!res.is_clean());
    assert_eq!(res.conflicts.len(), 1);
    assert_eq!(res.conflicts[0].base_lines, vec!["line2"]);
    assert_eq!(res.conflicts[0].local_lines, vec!["line2-LOCAL"]);
    assert_eq!(res.conflicts[0].remote_lines, vec!["line2-REMOTE"]);
    assert!(res.merged.contains("<<<<<<< local\nline2-LOCAL\n=======\nline2-REMOTE\n>>>>>>> remote"));
    assert!(res.merged.contains("line1-A"));
    assert!(res.merged.contains("line4-B"));

    // 人工选择保留本机或远端
    assert_eq!(
        apply_line_conflict_choices(&res.merged, &[FieldSide::Local]),
        "line1-A\nline2-LOCAL\nline3\nline4-B"
    );
    assert_eq!(
        apply_line_conflict_choices(&res.merged, &[FieldSide::Remote]),
        "line1-A\nline2-REMOTE\nline3\nline4-B"
    );
}

#[test]
fn different_field_concurrent_edits_auto_merge_without_conflict() {
    let (mut a, mut b) = (dev(), dev());
    let id = seed(&mut a).task.id;
    pull(&mut b, &a);

    // A 连续多次修改 pinned（rev 更高），B 同时修改 status 与 archived（不同字段）
    a.set_task_pinned(&id, true).unwrap();
    a.set_task_pinned(&id, false).unwrap();
    a.set_task_pinned(&id, true).unwrap();
    b.set_task_status(&id, TaskStatus::Done).unwrap();
    b.set_task_archived(&id, true).unwrap();

    let st_a = pull(&mut a, &b);
    assert_eq!(st_a.conflicts, 0, "不同字段修改不应报冲突");
    assert_eq!(st_a.auto_merged, 1, "应自动合并不同字段修改");
    assert!(a.list_sync_conflicts().unwrap().is_empty());

    let ta = a.get_task(&id).unwrap();
    assert!(ta.pinned);
    assert_eq!(ta.status, TaskStatus::Done);
    assert!(ta.archived_at.is_some());

    // A 将合并结果同步回 B，B 干净收敛且不产生额外冲突
    let st_b = pull(&mut b, &a);
    assert_eq!(st_b.conflicts, 0);
    let tb = b.get_task(&id).unwrap();
    assert!(tb.pinned);
    assert_eq!(tb.status, TaskStatus::Done);
    assert!(tb.archived_at.is_some());
}

#[test]
fn same_field_conflict_preserves_both_versions_and_manual_resolution_converges() {
    let (mut a, mut b) = (dev(), dev());
    let id = seed(&mut a).task.id;
    pull(&mut b, &a);

    // 两端离线同时改 status 为不同值；A 另外还改了 pinned（不冲突字段应自动保留）
    a.set_task_pinned(&id, true).unwrap();
    a.set_task_status(&id, TaskStatus::Done).unwrap();
    b.set_task_status(&id, TaskStatus::Attention).unwrap();

    let st_a = pull(&mut a, &b);
    assert_eq!(st_a.conflicts, 1, "同字段并发修改应产生待人工选择冲突");
    let conflicts = a.list_sync_conflicts().unwrap();
    assert_eq!(conflicts.len(), 1);
    let c = &conflicts[0];
    assert_eq!(c.entity, "task");
    assert_eq!(c.entity_id, id);
    assert_eq!(c.conflict_fields, vec!["status"]);
    assert_eq!(c.local["status"], "done");
    assert_eq!(c.remote["status"], "attention");
    assert!(a.get_task(&id).unwrap().pinned, "不冲突的 pinned 改动应自动保留");

    // 人工在 A 选择采用远端版本（Attention）
    a.resolve_sync_conflict(&c.id, ConflictResolution::Remote).unwrap();
    assert!(a.list_sync_conflicts().unwrap().is_empty());
    let ta = a.get_task(&id).unwrap();
    assert_eq!(ta.status, TaskStatus::Attention);
    assert!(ta.pinned);

    // 同步回 B：B 自动收敛到人工裁决结果，且无冲突残留
    pull(&mut b, &a);
    assert!(b.list_sync_conflicts().unwrap().is_empty());
    let tb = b.get_task(&id).unwrap();
    assert_eq!(tb.status, TaskStatus::Attention);
    assert!(tb.pinned);
}

#[test]
fn merging_duplicate_bindings_keeps_local_records_and_links() {
    let mut db = dev();
    let a = db.add_project("a", "/a", None).unwrap().project.id;
    let b = db.add_project("b", "/b", None).unwrap().project.id;
    let task = db.create_task(&NewTask { project_id: Some(b.clone()), ..Default::default() }).unwrap().task.id;
    let me = db.device_id().to_owned();
    let tx = db.conn.transaction().unwrap();
    for (binding, pid) in [("a", &a), ("b", &b)] {
        tx.execute("INSERT INTO feishu_bindings(id,project_id,doc_url,doc_type,doc_token,kind,title,created_at,updated_at)
            VALUES (?1,?2,'url','bitable','doc','requirement','title',1,1)", params![binding,pid]).unwrap();
    }
    for (id, binding, pid, ext) in [("first","a",&a,"x"),("second","b",&b,"x"),("unique","b",&b,"y")] {
        tx.execute("INSERT INTO feishu_items(id,binding_id,project_id,external_id,source_kind,item_type,title,content,source_url,
            revision_hash,source_updated_at,first_seen_at,updated_at) VALUES (?1,?2,?3,?4,'record','requirement','title','','','',1,1,1)",
            params![id,binding,pid,ext]).unwrap();
    }
    tx.execute("INSERT INTO task_requirement_links(task_id,feishu_item_id,created_at,updated_at) VALUES (?1,'second',1,1)", [&task]).unwrap();
    merge_project_into(&tx, &me, &b, &a, "example/demo").unwrap();
    assert_eq!(tx.query_row("SELECT count(*) FROM feishu_items WHERE project_id=?1 AND binding_id='a'", [&a], |r| r.get::<_,i64>(0)).unwrap(), 2);
    assert_eq!(tx.query_row("SELECT feishu_item_id FROM task_requirement_links", [], |r| r.get::<_,String>(0)).unwrap(), "first");
}

#[test]
fn two_devices_independently_added_same_repo_merge_into_one_project() {
    let (mut a, mut b) = (dev(), dev());
    // 两设备离线各自登记同一仓库（不同协议、大小写与后缀），并各自创建任务
    let pa = a.add_project("demo-a", "/work/a/demo", Some("git@github.com:Org/Demo.git")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let pb = b.add_project("demo-b", "/work/b/demo", Some("https://github.com/org/demo/")).unwrap();
    assert_ne!(pa.project.id, pb.project.id);

    let ta = a
        .create_task(&NewTask { title: Some("A任务".into()), project_id: Some(pa.project.id.clone()), ..Default::default() })
        .unwrap();
    let tb = b
        .create_task(&NewTask { title: Some("B任务".into()), project_id: Some(pb.project.id.clone()), ..Default::default() })
        .unwrap();

    // B 端给项目挂一个 PDS 启用配置，验证合并时连带迁移
    b.meta_set("pds_mcp_config", Some(&json!({"enabled_project_ids": [pb.project.id]}).to_string())).unwrap();

    b.meta_set("grafana_loki_config", Some(&json!({"enabled_project_ids": [pb.project.id]}).to_string())).unwrap();
    b.meta_set(
        "custom_connectors_v1",
        Some(&json!([{"id":"c1","name":"Custom","enabled_project_ids":[pb.project.id]}]).to_string()),
    )
    .unwrap();
    b.conn.execute("INSERT INTO requirement_batches(id,project_id,title,source_kind,source_title,confirmed_at,created_at,updated_at)
        VALUES ('batch',?1,'demo','local_file','spec',1,1,1)", [&pb.project.id]).unwrap();
    b.conn.execute("INSERT INTO requirement_items(id,batch_id,project_id,code,title,created_at,updated_at)
        VALUES ('item','batch',?1,'R1','demo',1,1)", [&pb.project.id]).unwrap();
    b.conn.execute("INSERT INTO task_drift_reports(id,task_id,project_id,trigger,overall_status,created_at,updated_at)
        VALUES ('report',?1,?2,'manual','inconclusive',1,1)", [&tb.task.id, &pb.project.id]).unwrap();

    // A 拉 B、B 拉 A
    let st_a = pull(&mut a, &b);
    let st_b = pull(&mut b, &a);
    assert!(st_a.projects_merged >= 1, "A 应识别并合并同仓项目");
    assert!(st_b.projects_merged >= 1, "B 应识别并合并同仓项目");

    let projs_a = a.list_projects().unwrap();
    let projs_b = b.list_projects().unwrap();
    assert_eq!(projs_a.len(), 1, "A 合并后只应有 1 个项目");
    assert_eq!(projs_b.len(), 1, "B 合并后只应有 1 个项目");
    assert_eq!(projs_a[0].project.id, pa.project.id);
    assert_eq!(projs_b[0].project.id, pa.project.id);
    assert_eq!(projs_a[0].local_path.as_deref(), Some("/work/a/demo"));
    assert_eq!(projs_b[0].local_path.as_deref(), Some("/work/b/demo"));

    // 两端任务全部归属同一个规范项目
    assert_eq!(a.get_task(&ta.task.id).unwrap().project_id.as_deref(), Some(pa.project.id.as_str()));
    assert_eq!(a.get_task(&tb.task.id).unwrap().project_id.as_deref(), Some(pa.project.id.as_str()));
    assert_eq!(b.get_task(&ta.task.id).unwrap().project_id.as_deref(), Some(pa.project.id.as_str()));
    assert_eq!(b.get_task(&tb.task.id).unwrap().project_id.as_deref(), Some(pa.project.id.as_str()));

    for table in ["requirement_batches", "requirement_items", "task_drift_reports"] {
        let id: String = b.conn.query_row(&format!("SELECT project_id FROM {table}"), [], |r| r.get(0)).unwrap();
        assert_eq!(id, pa.project.id);
    }
    let grafana: serde_json::Value = serde_json::from_str(&b.meta_get("grafana_loki_config").unwrap().unwrap()).unwrap();
    assert_eq!(grafana["enabled_project_ids"], json!([pa.project.id]));
    let pds_cfg: serde_json::Value = serde_json::from_str(&b.meta_get("pds_mcp_config").unwrap().unwrap()).unwrap();
    assert_eq!(pds_cfg["enabled_project_ids"], json!([pa.project.id]));
    let custom_cfg: serde_json::Value =
        serde_json::from_str(&b.meta_get("custom_connectors_v1").unwrap().unwrap()).unwrap();
    assert_eq!(custom_cfg[0]["enabled_project_ids"], json!([pa.project.id]));
}

#[test]
fn optional_task_title_sharing_defaults_off_and_supports_conflict_choice() {
    let (mut a, mut b) = (dev(), dev());
    assert!(!a.sync_share_task_titles().unwrap(), "默认不共享任务标题");

    let d = seed(&mut a);
    let id = d.task.id;
    pull(&mut b, &a);
    assert!(b.get_task(&id).unwrap().title.starts_with("书房主机 的任务 #"));

    // 开启 A 的任务标题共享后，已有任务标题自动同步给 B
    let queued = a.set_sync_share_task_titles(true).unwrap();
    assert_eq!(queued, 1);
    pull(&mut b, &a);
    assert_eq!(b.get_task(&id).unwrap().title, "TITLE-LOCAL");

    // 两端都开启标题共享并并发重命名为不同标题 -> 产生 title 冲突并保留双版本
    b.set_sync_share_task_titles(true).unwrap();
    a.rename_task(&id, "A的新标题", TitleSource::User).unwrap();
    b.rename_task(&id, "B的新标题", TitleSource::User).unwrap();
    let st_b = pull(&mut b, &a);
    assert_eq!(st_b.conflicts, 1);
    let c = &b.list_sync_conflicts().unwrap()[0];
    assert_eq!(c.conflict_fields, vec!["title"]);
    assert_eq!(c.local["title"], "B的新标题");
    assert_eq!(c.remote["title"], "A的新标题");

    // 逐字段选择采用本机标题
    let mut picks = BTreeMap::new();
    picks.insert("title".into(), FieldSide::Local);
    b.resolve_sync_conflict(&c.id, ConflictResolution::Fields(picks)).unwrap();
    assert_eq!(b.get_task(&id).unwrap().title, "B的新标题");

    // 关闭标题共享后不再导出标题
    b.set_sync_share_task_titles(false).unwrap();
    b.rename_task(&id, "SECRET-TITLE-OFF", TitleSource::User).unwrap();
    let exported = serde_json::to_string(&b.export_since(0).unwrap()).unwrap();
    assert!(!exported.contains("SECRET-TITLE-OFF"), "关闭共享后不得导出标题");
}
