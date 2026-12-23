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
