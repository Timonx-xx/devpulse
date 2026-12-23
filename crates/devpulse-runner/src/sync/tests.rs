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
