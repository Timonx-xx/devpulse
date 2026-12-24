use super::*;
use devpulse_core::model::{NewTask, TaskStatus};

struct Lab(PathBuf);
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Lab {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("dp-gitsync-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        git::run(&dir, &["init", "--quiet", "--bare", "remote.git"]).unwrap();
        Self(dir)
    }
    fn remote(&self) -> String {
        self.0.join("remote.git").to_string_lossy().into_owned()
    }
    fn device(&self, name: &str) -> GithubSync {
        let dir = self.0.join(name);
        let store = Store::open(dir.join("devpulse.db")).unwrap();
        let g = GithubSync::new(Arc::new(Mutex::new(store)), &dir);
        g.enable(&self.remote(), name).unwrap();
        g
    }
}

fn add_task(g: &GithubSync) -> String {
    let mut s = lock(&g.store);
    let path = format!("/work/{}", devpulse_core::ids::new_id());
    let p = s.add_project("demo", &path, None).unwrap().project.id;
    s.create_task(&NewTask { project_id: Some(p), ..Default::default() }).unwrap().task.id
}

fn sync(g: &GithubSync) -> SyncReport {
    let r = g.sync_now().unwrap().unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    r
}

#[test]
fn target_whitelist() {
    for ok in ["https://github.com/me/sync.git", "https://github.com/me/sync", "git@github.com:me/sync.git"] {
        assert_eq!(parse_target(ok).unwrap(), "me/sync");
    }
    for bad in [
        "https://changeme@github.com/me/sync.git",
        "http://github.com/me/sync.git",
        "https://github.com/me/sync.git?x=1",
        "https://github.com/me/a/b",
        "https://example.com/me/sync.git",
        "--upload-pack=x",
        "/srv/repo",
    ] {
        let e = parse_target(bad).unwrap_err().to_string();
        assert!(!e.contains("changeme"), "错误信息不得回显输入");
    }
}

#[test]
fn two_devices_roundtrip_and_idle_makes_no_commit() {
    let lab = Lab::new();
    let (a, b) = (lab.device("a"), lab.device("b"));
    let id = add_task(&a);
    assert_eq!(sync(&a).pushed, 3);
    assert_eq!(sync(&b).applied, 3);
    lock(&b.store).set_task_status(&id, TaskStatus::Done).unwrap();
    assert_eq!(sync(&b).pushed, 1);
    assert_eq!(sync(&a).applied, 1);
    assert_eq!(lock(&a.store).get_task(&id).unwrap().status, TaskStatus::Done);
    let count = || git::run(Path::new(&lab.remote()), &["rev-list", "--count", "refs/heads/main"]).unwrap();
    let before = count();
    assert_eq!(sync(&a).pushed + sync(&b).pushed, 0);
    assert_eq!(count(), before, "空闲轮询不产生提交");
    assert_eq!(a.status().unwrap().devices.values().next().unwrap().name, "b");
}

#[test]
fn concurrent_pushes_retry_without_loss() {
    let lab = Lab::new();
    let devices: Vec<_> = ["a", "b", "c"].iter().map(|n| Arc::new(lab.device(n))).collect();
    let ids: Vec<_> = devices.iter().map(|d| add_task(d)).collect();
    let threads: Vec<_> = devices
        .iter()
        .cloned()
        .map(|d| std::thread::spawn(move || d.sync_now().unwrap().unwrap().pushed))
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap(), 3);
    }
    for d in &devices {
        sync(d);
        assert_eq!(lock(&d.store).list_tasks().unwrap().len(), ids.len());
    }
}

#[test]
fn survives_lost_cache_and_wiped_remote() {
    let lab = Lab::new();
    let (a, b) = (lab.device("a"), lab.device("b"));
    let id = add_task(&a);
    sync(&a);
    std::fs::remove_dir_all(a.dir.lock().unwrap().join("repo")).unwrap();
    assert_eq!(sync(&a).pushed, 0, "缓存丢失后以远端为准，不重复推送");
    git::run(Path::new(&lab.remote()), &["update-ref", "-d", "refs/heads/main"]).unwrap();
    assert_eq!(sync(&a).pushed, 3, "远端清空后自动全量重推");
    sync(&b);
    assert!(lock(&b.store).get_task(&id).is_ok());
}

#[test]
fn segments_roll_over() {
    let lab = Lab::new();
    let (a, b) = (lab.device("a"), lab.device("b"));
    for _ in 0..(SEGMENT / 3 + 5) {
        add_task(&a);
    }
    let n = sync(&a).pushed;
    let me = lock(&a.store).device_id().to_string();
    let log = a.dir.lock().unwrap().join("repo/devices").join(me).join("log");
    assert_eq!(list(&log, false).unwrap().len(), 2);
    assert_eq!(sync(&b).applied, n);
    add_task(&a);
    assert_eq!(sync(&a).pushed, 3);
    assert_eq!(sync(&b).applied, 3);
}

#[test]
fn copied_database_is_detected() {
    let lab = Lab::new();
    let a = lab.device("a");
    add_task(&a);
    let copy = lab.0.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    lock(&a.store).meta_set("probe", Some("1")).unwrap();
    for ext in ["", "-wal"] {
        let f = format!("devpulse.db{ext}");
        let _ = std::fs::copy(lab.0.join("a").join(&f), copy.join(&f));
    }
    let b = lab.device("copy");
    add_task(&a);
    add_task(&b);
    sync(&a);
    let e = b.sync_now().unwrap_err().to_string();
    assert!(e.contains("同一设备 ID"), "{e}");
    assert!(b.status().unwrap().last_error.is_some());
}

#[test]
fn bad_or_newer_peer_does_not_block_others() {
    let lab = Lab::new();
    let (a, b, c) = (lab.device("a"), lab.device("b"), lab.device("c"));
    add_task(&a);
    add_task(&b);
    sync(&a);
    sync(&b);
    // 篡改：a 升级到未来格式，b 的日志末尾损坏
    let w = lab.0.join("w");
    git::run(&lab.0, &["clone", "--quiet", "-b", "main", &lab.remote(), "w"]).unwrap();
    let (ida, idb) = (lock(&a.store).device_id().to_string(), lock(&b.store).device_id().to_string());
    std::fs::write(w.join("devices").join(ida).join("device.json"), r#"{"format":99,"name":"a","last_push_at":0}"#).unwrap();
    let log = w.join("devices").join(idb).join("log");
    let f = log.join(&list(&log, false).unwrap()[0]);
    let text = std::fs::read_to_string(&f).unwrap() + "{broken\n";
    std::fs::write(&f, text).unwrap();
    git::run(&w, &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qam", "x"]).unwrap();
    git::run(&w, &["push", "-q", "origin", "main"]).unwrap();
    let r = c.sync_now().unwrap().unwrap();
    assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
    assert_eq!(r.applied, 3, "损坏行之前的记录仍应生效");
}

#[test]
fn unreachable_remote_reports_error_and_keeps_changes() {
    let lab = Lab::new();
    let a = lab.device("a");
    add_task(&a);
    let (from, away) = (lab.0.join("remote.git"), lab.0.join("away.git"));
    std::fs::rename(&from, &away).unwrap();
    assert!(a.sync_now().is_err());
    std::fs::rename(&away, &from).unwrap();
    assert_eq!(sync(&a).pushed, 3);
    a.disable().unwrap();
    assert!(a.sync_now().unwrap().is_none());
}

#[test]
fn public_probe_distinguishes_auth_denied_from_network_error() {
    assert_eq!(classify_probe_output(true, ""), PublicProbe::Public);
    assert_eq!(
        classify_probe_output(false, "fatal: could not read Username for 'https://github.com': terminal prompts disabled"),
        PublicProbe::PrivateOrAuthRequired
    );
    assert_eq!(
        classify_probe_output(false, "remote: Repository not found.\nfatal: repository 'https://github.com/a/b.git/' not found"),
        PublicProbe::PrivateOrAuthRequired
    );
    assert!(matches!(
        classify_probe_output(false, "fatal: unable to access 'https://github.com/a/b.git/': Could not resolve host: github.com"),
        PublicProbe::Unreachable(_)
    ));
}

#[test]
fn periodic_history_compaction_squashes_old_commits_and_keeps_recent_window() {
    let lab = Lab::new();
    let (a, b) = (lab.device("a"), lab.device("b"));
    let policy = CompactionPolicy { keep_recent: 4, trigger_commits: 10, min_interval_ms: 0 };
    a.set_compaction_policy(policy);
    b.set_compaction_policy(policy);

    let mut task_ids = Vec::new();
    // 连续推送 9 次，尚未达到 10 次触发阈值
    for _ in 0..9 {
        task_ids.push(add_task(&a));
        let r = sync(&a);
        assert_eq!(r.compacted_commits, 0);
    }
    let count = || -> usize {
        git::run(Path::new(&lab.remote()), &["rev-list", "--count", "refs/heads/main"])
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_eq!(count(), 9);
    // B 在压缩前先同步一次
    sync(&b);
    assert_eq!(lock(&b.store).list_tasks().unwrap().len(), 9);

    // 第 10 次推送触发定期压缩：6 条旧提交压成 1 条根提交 + 保留最近 4 条 = 5 条
    task_ids.push(add_task(&a));
    let r10 = sync(&a);
    assert_eq!(r10.compacted_commits, 6, "应压缩 6 条旧提交");
    assert_eq!(count(), 5, "压缩后应保留 1 条快照根提交 + 4 条最近窗口提交");
    let root_sha = git::run(Path::new(&lab.remote()), &["rev-list", "--max-parents=0", "refs/heads/main"]).unwrap();
    let root_msg = git::run(Path::new(&lab.remote()), &["log", "-1", "--format=%s", &root_sha]).unwrap();
    assert!(root_msg.contains("compact 6 commits"), "{root_msg}");

    // 压缩后 B 继续同步并追加新任务，透明无缝适配
    sync(&b);
    assert_eq!(lock(&b.store).list_tasks().unwrap().len(), 10);
    task_ids.push(add_task(&b));
    assert_eq!(sync(&b).pushed, 3);
    assert_eq!(count(), 6);

    // 压缩后新加入的设备 C 仍可完整拉取全部历史任务
    let c = lab.device("c");
    sync(&c);
    for id in &task_ids {
        assert!(lock(&c.store).get_task(id).is_ok(), "新设备应能拉取任务 {id}");
    }
}

#[test]
fn manual_compact_now_squashes_and_is_idempotent_within_window() {
    let lab = Lab::new();
    let a = lab.device("a");
    // 自动阈值设高，验证手动压缩忽略自动阈值
    a.set_compaction_policy(CompactionPolicy { keep_recent: 3, trigger_commits: 100, min_interval_ms: 86_400_000 });
    for _ in 0..7 {
        add_task(&a);
        assert_eq!(sync(&a).compacted_commits, 0);
    }
    let r1 = a.compact_now().unwrap();
    assert_eq!(r1, CompactReport { before_commits: 7, after_commits: 4, squashed_commits: 4 });
    let st = a.status().unwrap();
    assert_eq!(st.history_commits, Some(4));
    assert!(st.last_compact_at.is_some());

    // 再次手动压缩：旧提交仅 1 条（根提交），幂等不重复重写
    let r2 = a.compact_now().unwrap();
    assert_eq!(r2, CompactReport { before_commits: 4, after_commits: 4, squashed_commits: 0 });
}

#[test]
fn end_to_end_same_repo_merge_title_switch_and_conflict_resolution() {
    let lab = Lab::new();
    let (a, b) = (lab.device("a"), lab.device("b"));
    assert!(!a.status().unwrap().share_task_titles);

    // 两设备各自添加同一仓库并建任务；A 开启标题共享，B 保持关闭
    let (pa, ta) = {
        let mut s = lock(&a.store);
        let p = s.add_project("app-a", "/work/a/app", Some("git@github.com:Team/App.git")).unwrap().project.id;
        let t = s
            .create_task(&NewTask { title: Some("修复登录".into()), project_id: Some(p.clone()), ..Default::default() })
            .unwrap()
            .task
            .id;
        (p, t)
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    let tb = {
        let mut s = lock(&b.store);
        let p = s.add_project("app-b", "/work/b/app", Some("https://github.com/team/app/")).unwrap().project.id;
        s.create_task(&NewTask { title: Some("私密标题".into()), project_id: Some(p), ..Default::default() })
            .unwrap()
            .task
            .id
    };

    a.set_share_task_titles(true).unwrap();
    sync(&a);
    let rb = sync(&b);
    assert!(rb.projects_merged >= 1);
    sync(&a);

    // 两端均只剩 1 个规范项目，A 的标题同步给 B，B 的私密标题不外泄
    assert_eq!(lock(&a.store).list_projects().unwrap().len(), 1);
    assert_eq!(lock(&b.store).list_projects().unwrap().len(), 1);
    assert_eq!(lock(&b.store).get_task(&ta).unwrap().title, "修复登录");
    assert_ne!(lock(&a.store).get_task(&tb).unwrap().title, "私密标题");
    assert_eq!(lock(&b.store).get_task(&tb).unwrap().project_id.as_deref(), Some(pa.as_str()));

    // 不同字段并发修改自动合并
    lock(&a.store).set_task_pinned(&ta, true).unwrap();
    lock(&b.store).set_task_status(&ta, TaskStatus::Done).unwrap();
    sync(&a);
    let rb2 = sync(&b);
    assert_eq!(rb2.auto_merged, 1);
    assert_eq!(rb2.conflicts, 0);
    sync(&a);
    for dev in [&a, &b] {
        let t = lock(&dev.store).get_task(&ta).unwrap();
        assert!(t.pinned && t.status == TaskStatus::Done);
    }

    // 同字段并发修改保留双版本冲突并经人工裁决收敛
    lock(&a.store).set_task_status(&ta, TaskStatus::Stopped).unwrap();
    lock(&b.store).set_task_status(&ta, TaskStatus::Attention).unwrap();
    sync(&a);
    let rb3 = sync(&b);
    assert_eq!(rb3.conflicts, 1);
    let conflicts = b.list_conflicts().unwrap();
    assert_eq!(conflicts.len(), 1);
    b.resolve_conflict(&conflicts[0].id, ConflictResolution::Local).unwrap();
    sync(&b);
    sync(&a);
    assert!(a.list_conflicts().unwrap().is_empty());
    assert!(b.list_conflicts().unwrap().is_empty());
    assert_eq!(lock(&a.store).get_task(&ta).unwrap().status, TaskStatus::Attention);
    assert_eq!(lock(&b.store).get_task(&ta).unwrap().status, TaskStatus::Attention);
}

#[test]
fn device_name_avoids_bare_id_placeholder_and_normalizes_hostname() {
    assert_eq!(normalize_hostname("TimonxdeMac-Mini.local\n").as_deref(), Some("TimonxdeMac-Mini"));
    assert_eq!(normalize_hostname("Timonx的Mac Mini").as_deref(), Some("Timonx的Mac Mini"));
    assert_eq!(normalize_hostname("localhost.localdomain"), None);
    assert_eq!(normalize_hostname("   \n"), None);
    assert!(is_bare_device_placeholder("设备 67a1e0"));
    assert!(!is_bare_device_placeholder("书房主机"));

    let mut store = Store::open_in_memory().unwrap();
    let default_name = device_name(&store).unwrap();
    assert!(!default_name.is_empty());
    assert!(
        !is_bare_device_placeholder(&default_name),
        "默认设备名不得回退成裸 ID 占位：{default_name}"
    );

    store.meta_set(META_NAME, Some("工位主机")).unwrap();
    assert_eq!(device_name(&store).unwrap(), "工位主机");
}
