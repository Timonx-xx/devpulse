use super::*;

fn hub() -> Hub {
    Hub::open(std::path::Path::new(":memory:")).unwrap()
}

#[test]
fn setup_and_event_retention() {
    assert!(valid_setup_token(None, ""));
    assert!(!valid_setup_token(Some("required"), ""));
    assert!(valid_setup_token(Some("required"), "required"));
    assert!(!setup_token_required_from(None));
    assert!(!setup_token_required_from(Some("")));
    assert!(setup_token_required_from(Some("required")));

    assert!(check_setup_token(None, "").is_ok());
    let missing_err = check_setup_token(Some("required"), "   ").unwrap_err();
    assert_eq!(missing_err.0, StatusCode::FORBIDDEN);
    assert!(missing_err.1.contains("请填写初始化口令"));
    let wrong_err = check_setup_token(Some("required"), "wrong").unwrap_err();
    assert_eq!(wrong_err.0, StatusCode::FORBIDDEN);
    assert!(wrong_err.1.contains("初始化口令无效或不正确"));

    let h = hub();
    let health_no_tok = health_payload(&h, None).unwrap();
    assert_eq!(health_no_tok["service"], json!("devpulse-hub"));
    assert_eq!(health_no_tok["product"], json!("miaomo-hub"));
    assert_eq!(health_no_tok["brand"], json!("Miaomo"));
    assert_eq!(health_no_tok["initialized"], json!(false));
    assert_eq!(health_no_tok["setup_token_required"], json!(false));
    let health_empty_tok = health_payload(&h, Some("")).unwrap();
    assert_eq!(health_empty_tok["setup_token_required"], json!(false));
    let health_with_tok = health_payload(&h, Some("secret-24-chars")).unwrap();
    assert_eq!(health_with_tok["setup_token_required"], json!(true));

    let db = h.db();
    for ts in [0, now_ms()] {
        db.execute("INSERT INTO events(user_id,actor_id,kind,title,body,created_at) VALUES('a','b','k','t','b',?1)", [ts])
            .unwrap();
        db.execute("INSERT INTO feishu_webhook_events(event_id,event_type,received_at) VALUES(?1,'t',?1)", [ts]).unwrap();
    }
    prune_events(&db, now_ms()).unwrap();
    for table in ["events", "feishu_webhook_events"] {
        assert_eq!(db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
}

fn signup(name: &str) -> SetupReq {
    serde_json::from_value(json!({"username":name,"password":"changeme","invite_code":"changeme"})).unwrap()
}

fn headers(token: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("authorization", format!("Bearer {token}").parse().unwrap());
    h
}

fn seed(h: &Hub, id: &str, role: &str) -> HeaderMap {
    let db = h.db();
    db.execute("INSERT INTO users VALUES (?1,?1,?1,'changeme',?2,0,NULL)", params![id,role]).unwrap();
    if role == "admin" && owner::owner_id(&db).unwrap().is_none() {
        owner::set_owner(&db, id).unwrap();
    }
    headers(&h.issue_token(&db,id,None).unwrap())
}

async fn transfer(h: &Hub, who: &HeaderMap, v: Value) -> ApiResult {
    owner::post_transfer(State(h.clone()), who.clone(), Json(serde_json::from_value(v).unwrap())).await
}

#[tokio::test]
async fn owner_transfer_needs_password_and_consent() {
    assert_eq!(invite_status(0, 1, 100, None, 100), "expired");
    assert_eq!(invite_status(0, 1, 100, Some(99), 100), "revoked");
    let h = hub();
    let _ = create_user(&h, &signup("boss"), true).unwrap();
    let boss_id = owner::owner_id(&h.db()).unwrap().unwrap();
    let boss = headers(&h.issue_token(&h.db(), &boss_id, None).unwrap());
    let m = seed(&h, "mmm", "member");
    let x = seed(&h, "xxx", "admin");
    let start = |to: &str, pw: &str| json!({"action":"start","to_user_id":to,"password":pw});
    assert_eq!(transfer_admin(State(h.clone()), boss.clone()).await.unwrap_err().0, StatusCode::GONE);
    assert_eq!(transfer(&h, &x, start("mmm", "changeme")).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert_eq!(transfer(&h, &boss, start("mmm", "wrong")).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert!(transfer(&h, &boss, start(&boss_id, "changeme")).await.is_err());
    let id = transfer(&h, &boss, start("mmm", "changeme")).await.unwrap().0["id"].clone();
    assert_eq!(transfer(&h, &boss, start("xxx", "changeme")).await.unwrap_err().0, StatusCode::CONFLICT);
    // 只有对方能接受；无关管理员看不到
    assert!(transfer(&h, &x, json!({"action":"accept","id":id})).await.is_err());
    assert!(transfer(&h, &boss, json!({"action":"accept","id":id})).await.is_err());
    assert!(owner::get_transfer(State(h.clone()), x.clone()).await.unwrap().0["transfer"].is_null());
    assert_eq!(owner::get_transfer(State(h.clone()), m.clone()).await.unwrap().0["transfer"]["id"], id);
    // 过期后不能接受
    h.db().execute("UPDATE owner_transfers SET expires_at=0", []).unwrap();
    assert!(transfer(&h, &m, json!({"action":"accept","id":id})).await.is_err());
    let id = transfer(&h, &boss, start("mmm", "changeme")).await.unwrap().0["id"].clone();
    let _ = transfer(&h, &m, json!({"action":"accept","id":id})).await.unwrap();
    assert!(transfer(&h, &m, json!({"action":"accept","id":id})).await.is_err());
    assert!(h.auth(&boss).is_err() && h.auth(&m).is_err() && h.auth(&x).is_ok());
    let db = h.db();
    assert_eq!(owner::owner_id(&db).unwrap().as_deref(), Some("mmm"));
    let old_role: String = db.query_row("SELECT role FROM users WHERE id=?1", [&boss_id], |r| r.get(0)).unwrap();
    assert_eq!(old_role, "admin");
    assert!(db.execute("DELETE FROM audit_logs", []).is_err());
    assert!(db.execute("UPDATE audit_logs SET action='x'", []).is_err());
}

#[tokio::test]
async fn admins_cannot_touch_owner_or_other_admins() {
    let h = hub();
    let boss = seed(&h, "boss", "admin");
    let a = seed(&h, "aaa", "admin");
    seed(&h, "bbb", "admin");
    let m = seed(&h, "mmm", "member");
    let edit = |actor: &HeaderMap, id: &str, v| {
        update_member(State(h.clone()), actor.clone(), Path(id.to_owned()), Json(serde_json::from_value(v).unwrap()))
    };
    for id in ["boss", "bbb"] {
        for v in [json!({"role":"member"}), json!({"disabled":true}), json!({"revoke":true})] {
            assert_eq!(edit(&a, id, v).await.unwrap_err().0, StatusCode::FORBIDDEN);
        }
        assert_eq!(delete_member(State(h.clone()), a.clone(), Path(id.into())).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let rotate = serde_json::from_value(json!({"target_user_id": id, "was_admin_or_custodian": true})).unwrap();
        let e = recovery::offboard_rotate(State(h.clone()), a.clone(), Json(rotate)).await.unwrap_err();
        assert_eq!(e.0, StatusCode::FORBIDDEN);
    }
    assert_eq!(edit(&a, "mmm", json!({"role":"admin"})).await.unwrap_err().0, StatusCode::FORBIDDEN);
    let invite = |who: &HeaderMap| create_invite(State(h.clone()), who.clone(),
        Json(InviteReq { role: "admin".into(), max_uses: 1, ttl_hours: 1, project_ids: vec![] }));
    assert_eq!(invite(&a).await.unwrap_err().0, StatusCode::FORBIDDEN);
    let _ = invite(&boss).await.unwrap();
    assert_eq!(list_invites(State(h.clone()), a.clone()).await.unwrap().0["invites"], json!([]));
    assert_eq!(close_team(State(h.clone()), a.clone()).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert!(leave_team(State(h.clone()), boss.clone()).await.is_err());
    let _ = edit(&a, "mmm", json!({"revoke":true})).await.unwrap();
    assert!(h.auth(&m).is_err());
    let _ = edit(&boss, "bbb", json!({"role":"member"})).await.unwrap();
    // 停用、启用只在状态真正变化时留痕
    let _ = edit(&boss, "bbb", json!({"disabled":false})).await.unwrap();
    let logs = audit::list(State(h.clone()), a.clone(), Query(serde_json::from_value(json!({})).unwrap())).await.unwrap().0;
    let actions: Vec<_> = logs["logs"].as_array().unwrap().iter().map(|l| l["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["member.role", "member.sign_out"]);
    // 普通成员只见与自己相关的记录
    let m = headers(&h.issue_token(&h.db(), "mmm", None).unwrap());
    let logs = audit::list(State(h.clone()), m, Query(serde_json::from_value(json!({})).unwrap())).await.unwrap().0;
    assert_eq!(logs["logs"].as_array().unwrap().len(), 1);
}

#[test]
fn upgrade_backfills_oldest_enabled_admin_and_revokes_admin_invites() {
    let dir = std::env::temp_dir().join(new_id());
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("hub.db");
    {
        let h = Hub::open(&path).unwrap();
        let db = h.db();
        // 还原成 v5 形态
        db.execute_batch(
            "ALTER TABLE team_meta DROP COLUMN owner_user_id; DROP TABLE owner_transfers; DROP TABLE audit_logs;
             PRAGMA user_version=5;
             INSERT INTO users VALUES ('off','off','停用','h','admin',1,NULL),('old','old','老','h','admin',2,NULL),('new','new','新','h','admin',3,NULL);
             INSERT INTO disabled_users VALUES ('off');",
        ).unwrap();
        for role in ["admin", "member"] {
            db.execute("INSERT INTO invites(code,created_by,role,max_uses,expires_at,created_at) VALUES (?1,'old',?1,5,?2,0)", params![role, i64::MAX]).unwrap();
        }
    }
    let h = Hub::open(&path).unwrap();
    let db = h.db();
    assert_eq!(owner::owner_id(&db).unwrap().as_deref(), Some("old"));
    let live: Vec<String> = db.prepare("SELECT role FROM invites WHERE revoked_at IS NULL").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(live, ["member"]);
    let expected_bak = format!("pre-v{}", upgrade::VERSION);
    assert!(std::fs::read_dir(&dir).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().contains(&expected_bak)));
    drop(db);
    // 命令行重设：原超级管理员保留管理员
    assert_eq!(owner::set_from_cli(&h, "new").unwrap(), "新");
    assert!(owner::set_from_cli(&h, "off").is_err());
    assert_eq!(owner::owner_id(&h.db()).unwrap().as_deref(), Some("new"));
    drop(h);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn team_lifecycle() {
    let h = hub();
    let a = seed(&h,"aaa","admin");
    let m = seed(&h,"mmm","member");
    assert!(close_team(State(h.clone()), m.clone()).await.is_err());
    assert!(leave_team(State(h.clone()), a.clone()).await.is_err());
    let _ = leave_team(State(h.clone()), m.clone()).await.unwrap();
    assert!(h.auth(&m).is_err());
    let b = seed(&h,"bbb","admin");
    assert!(leave_team(State(h.clone()), a.clone()).await.is_err());
    owner::set_owner(&h.db(), "bbb").unwrap();
    let _ = leave_team(State(h.clone()), a.clone()).await.unwrap();
    assert!(h.auth(&a).is_err());
    let other = seed(&h, "other", "member");
    let _ = close_team(State(h.clone()), b.clone()).await.unwrap();
    assert!(h.auth(&other).is_err());
    assert_eq!(health(State(h.clone())).await.unwrap().0["closed"], true);
    assert!(h.auth(&b).is_err());
    assert!(ensure_open(&h.db()).is_err());
}

#[test]
fn single_use_invite_rolls_back_and_has_one_winner() {
    let h = hub();
    seed(&h,"owner","admin");
    h.db()
        .execute(
            "INSERT INTO invites(code,created_by,role,max_uses,used,expires_at,created_at) VALUES ('changeme','owner','member',1,0,?1,0)",
            [now_ms() + 60000],
        )
        .unwrap();
    assert_eq!(create_user(&h,&signup("owner"),false).unwrap_err().0,StatusCode::CONFLICT);
    let workers = ["alice","bob"].map(|name| {
        let h = h.clone();
        std::thread::spawn(move || create_user(&h,&signup(name),false).is_ok())
    });
    assert_eq!(workers.into_iter().map(|w| w.join().unwrap() as usize).sum::<usize>(),1);
    assert_eq!(h.db().query_row("SELECT used FROM invites", [], |r| r.get::<_,i64>(0)).unwrap(),1);
}

#[tokio::test]
async fn admin_controls_and_token_lifetime() {
    let h = hub();
    let admin = seed(&h,"owner","admin");
    let member = seed(&h,"alice","member");
    let edit = |actor, id: &str, v| update_member(State(h.clone()),actor,Path(id.to_owned()),Json(serde_json::from_value(v).unwrap()));
    assert_eq!(edit(member.clone(),"owner",json!({"disabled":true})).await.unwrap_err().0,StatusCode::FORBIDDEN);
    assert!(edit(admin.clone(),"owner",json!({"role":"member"})).await.is_err());
    let _ = edit(admin.clone(),"alice",json!({"disabled":true})).await.unwrap();
    let _ = edit(admin.clone(),"alice",json!({"disabled":false})).await.unwrap();
    assert!(h.auth(&member).is_err());
    let issue = || headers(&h.issue_token(&h.db(),"alice",None).unwrap());
    let other = issue();
    let _ = edit(admin.clone(),"alice",json!({"role":"admin"})).await.unwrap();
    assert!(h.auth(&other).is_err());
    let other = issue();
    assert_eq!(h.auth(&other).unwrap().role,"admin");
    let _ = edit(admin.clone(),"alice",json!({"revoke":true})).await.unwrap();
    assert!(h.auth(&other).is_err());
    let _ = logout(State(h.clone()),admin.clone()).await.unwrap();
    assert!(h.auth(&admin).is_err());
    let expired = issue();
    h.db().execute("UPDATE tokens SET created_at=?1",[now_ms()-TOKEN_TTL]).unwrap();
    assert!(h.auth(&expired).is_err());
}

#[tokio::test]
async fn throttle_case_insensitive_and_reset() {
    let h = hub();
    let attempt = |name: &str| {
        login(
            State(h.clone()),
            axum::extract::ConnectInfo("127.0.0.1:1".parse().unwrap()),
            Json(LoginReq { username: name.into(), password: "changeme".into(), device: None }),
        )
    };
    for _ in 0..5 {
        assert_eq!(attempt("Alice").await.unwrap_err().0,StatusCode::UNAUTHORIZED);
    }
    assert_eq!(attempt(" alice ").await.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        login(
            State(h.clone()),
            axum::extract::ConnectInfo("127.0.0.2:1".parse().unwrap()),
            Json(LoginReq { username: "alice".into(), password: "wrong".into(), device: None })
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::UNAUTHORIZED
    );
    h.db().execute("UPDATE login_failures SET until_ms=0", []).unwrap();
    let _ = create_user(&h, &signup("alice"), true).unwrap();
    let _ = attempt("alice").await.unwrap();
    assert_eq!(h.db().query_row("SELECT COUNT(*) FROM login_failures",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}

fn seed_project(h: &Hub, id: &str, slug: &str, name: &str, members: &[&str]) {
    let db = h.db();
    let creator = members.first().copied().unwrap_or("owner");
    db.execute(
        "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES (?1,?2,?3,'private',?4,1,1)",
        params![id, slug, name, creator],
    )
    .unwrap();
    for (i, uid) in members.iter().enumerate() {
        let role = if i == 0 { "maintainer" } else { "developer" };
        db.execute(
            "INSERT OR IGNORE INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES (?1,?2,?3,1)",
            params![id, uid, role],
        )
        .unwrap();
    }
}

#[tokio::test]
async fn capsule_participants_and_transitions() {
    let h = hub();
    let outsider = seed(&h,"owner","admin");
    let sender = seed(&h,"alice","member");
    let receiver = seed(&h,"bob","member");
    seed_project(&h, "proj_demo", "demo", "演示项目", &["alice", "bob"]);
    let req = serde_json::from_value(json!({"to_user":"bob","project_id":"proj_demo","title":"demo"})).unwrap();
    let result = create_capsule(State(h.clone()),sender.clone(),Json(req)).await.unwrap();
    let id = result["capsule"]["id"].as_str().unwrap().to_owned();
    let change = |actor, status: &str| capsule_status(State(h.clone()),actor,Path(id.clone()),Json(StatusReq {status:status.into(), note: None}));
    assert!(get_capsule(State(h.clone()),outsider.clone(),Path(id.clone()),Query(CapsuleDetailQuery::default())).await.is_err());
    assert!(capsule_comment(State(h.clone()),outsider,Path(id.clone()),Json(CommentReq{body:"x".into()})).await.is_err());
    assert!(change(sender.clone(),"accepted").await.is_err());
    assert!(change(receiver.clone(),"done").await.is_err());
    assert!(change(receiver.clone(),"declined").await.is_ok());
    assert!(change(receiver.clone(),"open").await.is_err());
    assert!(change(sender.clone(),"open").await.is_ok());
    assert!(change(receiver.clone(),"accepted").await.is_ok());
    assert!(change(sender,"done").await.is_err());
    assert!(change(receiver,"done").await.is_ok());
}

#[tokio::test]
async fn structured_capsule_context_roundtrip_and_legacy_migration() {
    // 1. 验证旧库缺 context_json 列时自动无损升级
    let legacy = Connection::open_in_memory().unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE capsules (
               id TEXT PRIMARY KEY, no INTEGER NOT NULL UNIQUE, from_user TEXT NOT NULL, to_user TEXT NOT NULL,
               title TEXT NOT NULL, body TEXT NOT NULL, project_remote TEXT, task_title TEXT,
               status TEXT NOT NULL DEFAULT 'open', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );",
        )
        .unwrap();
    ensure_capsule_context_column(&legacy).unwrap();
    ensure_capsule_context_column(&legacy).unwrap(); // 幂等

    // 2. 创建携带结构化现场的胶囊并核对脱敏、列表轻量视图与详情完整视图
    let h = hub();
    let sender = seed(&h, "alice", "member");
    let receiver = seed(&h, "bob", "member");
    seed_project(&h, "proj_dp", "devpulse", "DevPulse", &["alice", "bob"]);
    let req: NewCapsule = serde_json::from_value(json!({
        "to_user": "bob",
        "project_id": "proj_dp",
        "title": "接力结构化现场",
        "body": "请继续补完 UI 卡片",
        "context": {
            "version": 1,
            "project": { "name": "devpulse", "remote_url": "https://changeme:changeme@example.org/org/devpulse.git" },
            "git": {
                "branch": "v2-rust",
                "head_commit": "abcdef1234567890",
                "dirty": true,
                "staged": 1,
                "unstaged": 2,
                "untracked": 0,
                "recent_commits": [
                    { "hash": "abcdef1234567890", "short": "abcdef12", "author": "Alice", "committed_at": 1000, "subject": "feat: add capsule context" }
                ]
            },
            "diff": {
                "total_files": 2,
                "additions": 42,
                "deletions": 5,
                "files": [
                    { "path": "crates/devpulse-hub/src/main.rs", "status": "M", "additions": 40, "deletions": 5, "binary": false },
                    { "path": "crates/devpulse-core/src/capsule.rs", "status": "A", "additions": 2, "deletions": 0, "binary": false }
                ],
                "summary": "diff --git a/a.rs b/a.rs\n+hello\n"
            },
            "task": {
                "title": "升级胶囊结构化现场",
                "status": "active",
                "workspace_mode": "worktree",
                "turns": 3,
                "goal": "实现胶囊自动打包现场",
                "last_summary": "后端已完成"
            }
        }
    }))
    .unwrap();

    let created = create_capsule(State(h.clone()), sender.clone(), Json(req)).await.unwrap();
    let cap = &created["capsule"];
    let id = cap["id"].as_str().unwrap().to_string();
    assert_eq!(cap["project_remote"], "https://example.org/org/devpulse.git");
    assert_eq!(cap["task_title"], "升级胶囊结构化现场");
    assert_eq!(cap["context"]["version"], 2);
    assert_eq!(cap["context"]["project"]["remote_url"], "https://example.org/org/devpulse.git");
    // v2 写入端自动剥离默认 diff.summary 与 recent_commits，并返回明确删减提示
    assert!(cap["context"]["diff"].get("summary").is_none());
    assert!(cap["context"]["git"].get("recent_commits").is_none());
    assert!(!created["trim_notices"].as_array().unwrap().is_empty());

    // 列表返回分页与轻量结构（无长 diff.summary，保留计数与指针标识）
    let listed = list_capsules(
        State(h.clone()),
        receiver.clone(),
        Query(BoxQuery { b: Some("inbox".into()), project_id: None, category: None, limit: Some(10), offset: Some(0), view: None }),
    )
    .await
    .unwrap();
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["has_more"], false);
    let row = &listed["capsules"][0];
    assert_eq!(row["context"]["code_pointers"][0]["total_files"], 2);
    assert!(row["context"]["code_pointers"][0].get("files").is_none());
    assert!(row["context"]["diff"].get("summary").is_none());

    // 详情返回精简 v2 指针与免仓运维摘要
    let detail = get_capsule(State(h.clone()), receiver, Path(id), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert_eq!(detail["capsule"]["context"]["code_pointers"][0]["files"].as_array().unwrap().len(), 2);
    assert_eq!(detail["capsule"]["context"]["ops_summary"]["service"], "devpulse");
}

fn encrypted(key: &str, body: &[u8]) -> Vec<u8> {
    use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
    use base64::Engine as _;
    let iv = [42u8; 16];
    let mut bytes = iv.to_vec();
    bytes
        .extend(cbc::Encryptor::<aes::Aes256>::new(&Sha256::digest(key), (&iv).into()).encrypt_padded_vec_mut::<Pkcs7>(body));
    serde_json::to_vec(&json!({"encrypt":base64::engine::general_purpose::STANDARD.encode(bytes)})).unwrap()
}

#[tokio::test]
async fn team_feishu_oauth_binding_and_webhook_callback_reserved_flow() {
    let h = hub();
    let admin = seed(&h, "owner", "admin");
    let alice = seed(&h, "alice", "member");
    let bob = seed(&h, "bob", "member");

    assert_eq!(
        feishu::events_callback(State(h.clone()), HeaderMap::new(), axum::body::Bytes::from_static(b"{}"))
            .await
            .unwrap_err()
            .0,
        StatusCode::UNAUTHORIZED
    );
    // 0. 未配置时默认 reserved；仅管理员可读写配置
    let init_caps = feishu::capabilities(State(h.clone()), alice.clone()).await.unwrap();
    assert_eq!(init_caps["feishu"]["mode"], "reserved");
    assert_eq!(feishu::get_config(State(h.clone()), alice.clone()).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert_eq!(
        feishu::save_config(
            State(h.clone()),
            alice.clone(),
            Json(feishu::SaveHubFeishuConfigReq {
                app_id: Some("cli_hub_001".into()),
                app_secret: None,
                clear_app_secret: false,
                verification_token: None,
                clear_verification_token: false,
                encrypt_key: None,
                clear_encrypt_key: false,
                ..Default::default()
            }),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::FORBIDDEN
    );

    let saved = feishu::save_config(
        State(h.clone()),
        admin.clone(),
        Json(feishu::SaveHubFeishuConfigReq {
            app_id: Some("cli_hub_001".into()),
            app_secret: Some("sec_hub_secret_001".into()),
            clear_app_secret: false,
            verification_token: Some("vt_secret_123".into()),
            clear_verification_token: false,
            encrypt_key: Some("ek_secret_456".into()),
            clear_encrypt_key: false,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    // 返回体绝不回显明文密钥
    let saved_json = saved.0.to_string();
    assert!(!saved_json.contains("sec_hub_secret_001"));
    assert!(!saved_json.contains("vt_secret_123"));
    assert!(!saved_json.contains("ek_secret_456"));
    assert_eq!(saved["config"]["app_id"], "cli_hub_001");
    assert_eq!(saved["config"]["has_app_secret"], true);
    assert_eq!(saved["config"]["has_verification_token"], true);
    assert_eq!(saved["config"]["has_encrypt_key"], true);
    assert_eq!(saved["config"]["callback_path"], "/api/feishu/events/callback");

    // 1. 能力声明与成员 OAuth state 签发 + 绑定
    let caps = feishu::capabilities(State(h.clone()), alice.clone()).await.unwrap();
    assert_eq!(caps["feishu"]["mode"], "configured");
    let started = feishu::oauth_start(
        State(h.clone()),
        alice.clone(),
        Json(feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/cb".into() }),
    )
    .await
    .unwrap();
    let st = started["state"].as_str().unwrap().to_string();
    assert!(started["authorize_url"].as_str().unwrap().contains("cli_hub_001"));

    assert!(
        serde_json::from_value::<feishu::CompleteOAuthReq>(json!({
            "state":st, "open_id":"ou_forged", "code":"x"
        }))
        .is_err()
    );
    let finish = |headers, state| {
        feishu::complete(
            h.clone(),
            headers,
            feishu::CompleteOAuthReq { state, code: "test-code".into() },
            |app, _, redirect, code| async move {
                assert_eq!(app, "cli_hub_001");
                assert_eq!(redirect, "http://127.0.0.1:17879/cb");
                assert_eq!(code, "test-code");
                Ok(serde_json::from_value(json!({"open_id":"ou_alice_99","name":"爱丽丝"})).unwrap())
            },
        )
    };
    assert!(finish(bob.clone(), st.clone()).await.is_err());
    assert_eq!(finish(alice.clone(), st.clone()).await.unwrap()["binding"]["open_id"], "ou_alice_99");
    // 成员通讯录可见绑定状态，解绑后清除
    let list_bound = contacts(State(h.clone()), alice.clone()).await.unwrap();
    let alice_entry = list_bound["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["username"] == "alice")
        .unwrap();
    assert_eq!(alice_entry["feishu_bound"], true);
    assert_eq!(alice_entry["feishu_name"], "爱丽丝");
    assert!(finish(alice.clone(), st).await.is_err());
    let other = feishu::oauth_start(
        State(h.clone()),
        bob.clone(),
        Json(feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/cb".into() }),
    )
    .await
    .unwrap();
    assert_eq!(finish(bob.clone(), other["state"].as_str().unwrap().into()).await.unwrap_err().0, StatusCode::CONFLICT);
    // 切到 Lark 品牌时 OAuth URL 指向 accounts.larksuite.com 且不强加文档 scope
    let _ = feishu::save_config(
        State(h.clone()),
        admin.clone(),
        Json(feishu::SaveHubFeishuConfigReq {
            app_id: None,
            app_secret: None,
            verification_token: None,
            encrypt_key: None,
            clear_app_secret: false,
            clear_verification_token: false,
            clear_encrypt_key: false,
            ws_enabled: None,
            brand: Some("lark".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let lark_started = feishu::oauth_start(
        State(h.clone()),
        bob,
        Json(feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/cb".into() }),
    )
    .await
    .unwrap();
    let lark_url = lark_started["authorize_url"].as_str().unwrap();
    assert!(lark_url.starts_with("https://accounts.larksuite.com/open-apis/authen/v1/authorize?"));
    assert!(!lark_url.contains("docx:document:readonly"));

    // 2. Webhook 签名与 URL challenge 验证
    let challenge_body = serde_json::to_vec(&json!({
        "type": "url_verification",
        "token": "vt_secret_123",
        "challenge": "ch_xyz_789"
    }))
    .unwrap();
    // 缺签名被拒
    assert_eq!(
        feishu::events_callback(State(h.clone()), HeaderMap::new(), axum::body::Bytes::from(challenge_body.clone()))
            .await
            .unwrap_err()
            .0,
        StatusCode::UNAUTHORIZED
    );

    let sign_headers = |body: &[u8]| {
        let ts = "1735000000";
        let nonce = "n123";
        let mut hasher = Sha256::new();
        hasher.update(ts.as_bytes());
        hasher.update(nonce.as_bytes());
        hasher.update(b"ek_secret_456");
        hasher.update(body);
        let sig: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let mut hm = HeaderMap::new();
        hm.insert("x-lark-request-timestamp", ts.parse().unwrap());
        hm.insert("x-lark-request-nonce", nonce.parse().unwrap());
        hm.insert("x-lark-signature", sig.parse().unwrap());
        hm
    };

    assert!(
        feishu::events_callback(State(h.clone()), sign_headers(&challenge_body), challenge_body.clone().into())
            .await
            .is_err()
    );
    let challenge_body = encrypted("ek_secret_456", &challenge_body);
    let ch_res =
        feishu::events_callback(State(h.clone()), sign_headers(&challenge_body), axum::body::Bytes::from(challenge_body))
            .await
            .unwrap();
    assert_eq!(ch_res["challenge"], "ch_xyz_789");

    // 3. 推送文档 @提及事件：幂等去重 + 精确路由到已绑定成员的 /api/events
    let ev_body = serde_json::to_vec(&json!({
        "schema": "2.0",
        "header": {
            "event_id": "evt_10001",
            "event_type": "drive.file.edit_v1",
            "token": "vt_secret_123"
        },
        "event": {
            "file_token": "DocTok88",
            "title": "登录 Buglist",
            "summary": "QA 在文档中 @ 了你",
            "mentioned_open_ids": ["ou_alice_99"]
        }
    }))
    .unwrap();
    let ev_body = encrypted("ek_secret_456", &ev_body);
    let r1 = feishu::events_callback(State(h.clone()), sign_headers(&ev_body), axum::body::Bytes::from(ev_body.clone()))
        .await
        .unwrap();
    assert_eq!(r1["routed"], 1);
    assert_eq!(r1["duplicate"], false);

    // 重复投递同一 event_id 幂等忽略
    let r2 = feishu::events_callback(State(h.clone()), sign_headers(&ev_body), axum::body::Bytes::from(ev_body))
        .await
        .unwrap();
    assert_eq!(r2["duplicate"], true);
    assert_eq!(r2["routed"], 0);

    // 成员事件流收到该通知
    let evs = events(State(h.clone()), alice, Query(AfterQuery { after: Some(0) })).await.unwrap();
    assert_eq!(evs["events"].as_array().unwrap().len(), 1);
    assert_eq!(evs["events"][0]["kind"], "feishu_doc_event");
}

#[tokio::test]
async fn hub_feishu_config_db_encryption_persistence_tamper_and_clear() {
    let dir = std::env::temp_dir().join(format!("dp-hub-feishu-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("hub.db");

    // 1. 磁盘 Hub 保存 4 项飞书配置
    let h1 = Hub::open(&db_path).unwrap();
    let admin_hdr = seed(&h1, "admin1", "admin");
    let secret_val = "hub_app_secret_super_9988";
    let vt_val = "hub_vt_token_7766";
    let ek_val = "hub_encrypt_key_5544";

    let _ = feishu::save_config(
        State(h1.clone()),
        admin_hdr.clone(),
        Json(feishu::SaveHubFeishuConfigReq {
            app_id: Some("cli_disk_888".into()),
            app_secret: Some(secret_val.into()),
            clear_app_secret: false,
            verification_token: Some(vt_val.into()),
            clear_verification_token: false,
            encrypt_key: Some(ek_val.into()),
            clear_encrypt_key: false,
            ..Default::default()
        }),
    )
    .await
    .unwrap();

    // 数据库原始密文中绝不出现明文
    let (raw_secret, raw_vt, raw_ek): (String, String, String) = h1
        .db()
        .query_row(
            "SELECT app_secret_enc, verification_token_enc, encrypt_key_enc FROM feishu_config WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(!raw_secret.contains(secret_val));
    assert!(!raw_vt.contains(vt_val));
    assert!(!raw_ek.contains(ek_val));

    // Unix 上主密钥文件为 0600 权限
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(".hub-secret.key")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. 重启 Hub（重新从磁盘打开）仍能正确读取配置并验签回调
    drop(h1);
    let h2 = Hub::open(&db_path).unwrap();
    let cfg_view = feishu::get_config(State(h2.clone()), admin_hdr.clone()).await.unwrap();
    assert_eq!(cfg_view["config"]["app_id"], "cli_disk_888");
    assert_eq!(cfg_view["config"]["has_app_secret"], true);
    assert_eq!(cfg_view["config"]["has_verification_token"], true);
    assert_eq!(cfg_view["config"]["has_encrypt_key"], true);
    assert_eq!(cfg_view["config"]["updated_by_name"], "admin1");

    // 局部更新：只改 app_id 且留空密钥时，既有密钥保持不变
    let partial = feishu::save_config(
        State(h2.clone()),
        admin_hdr.clone(),
        Json(feishu::SaveHubFeishuConfigReq {
            app_id: Some("cli_disk_999".into()),
            app_secret: None,
            clear_app_secret: false,
            verification_token: Some("   ".into()),
            clear_verification_token: false,
            encrypt_key: None,
            clear_encrypt_key: false,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    assert_eq!(partial["config"]["app_id"], "cli_disk_999");
    assert_eq!(partial["config"]["has_app_secret"], true);
    assert_eq!(partial["config"]["has_verification_token"], true);
    assert_eq!(partial["config"]["has_encrypt_key"], true);

    // 重启后验签与 token 仍有效
    let body = serde_json::to_vec(&json!({
        "type": "url_verification",
        "token": vt_val,
        "challenge": "ok_after_restart"
    }))
    .unwrap();
    let body = encrypted(ek_val, &body);
    let ts = "1735000100";
    let nonce = "n999";
    let mut hasher = Sha256::new();
    hasher.update(ts.as_bytes());
    hasher.update(nonce.as_bytes());
    hasher.update(ek_val.as_bytes());
    hasher.update(&body);
    let sig: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let mut hm = HeaderMap::new();
    hm.insert("x-lark-request-timestamp", ts.parse().unwrap());
    hm.insert("x-lark-request-nonce", nonce.parse().unwrap());
    hm.insert("x-lark-signature", sig.parse().unwrap());
    let res = feishu::events_callback(State(h2.clone()), hm, axum::body::Bytes::from(body.clone()))
        .await
        .unwrap();
    assert_eq!(res["challenge"], "ok_after_restart");

    // 3. 跨列替换密文触发 MAC 域分离失败（fail-closed 返回 500）
    h2.db()
        .execute("UPDATE feishu_config SET encrypt_key_enc = app_secret_enc WHERE id = 1", [])
        .unwrap();
    assert_eq!(
        feishu::events_callback(State(h2.clone()), HeaderMap::new(), axum::body::Bytes::from(body))
            .await
            .unwrap_err()
            .0,
        StatusCode::INTERNAL_SERVER_ERROR
    );

    // 4. 清除单个字段与清空全部配置
    let cleared_ek = feishu::save_config(
        State(h2.clone()),
        admin_hdr.clone(),
        Json(feishu::SaveHubFeishuConfigReq {
            app_id: None,
            app_secret: None,
            clear_app_secret: false,
            verification_token: None,
            clear_verification_token: false,
            encrypt_key: None,
            clear_encrypt_key: true,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    assert_eq!(cleared_ek["config"]["has_encrypt_key"], false);
    assert_eq!(cleared_ek["capabilities"]["signature_enforced"], false);

    let deleted = feishu::delete_config(State(h2.clone()), admin_hdr).await.unwrap();
    assert_eq!(deleted["config"]["app_id"], "");
    assert_eq!(deleted["config"]["has_app_secret"], false);
    assert_eq!(deleted["capabilities"]["mode"], "reserved");

    drop(h2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invite_management_validation_list_revoke_and_legacy_migration() {
    // 1. 旧库缺少 revoked_at 列时启动自动无损补列（幂等）
    let legacy = Connection::open_in_memory().unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE invites (
               code TEXT PRIMARY KEY, created_by TEXT NOT NULL, role TEXT NOT NULL, max_uses INTEGER NOT NULL,
               used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL
             );",
        )
        .unwrap();
    ensure_invite_revoked_column(&legacy).unwrap();
    ensure_invite_revoked_column(&legacy).unwrap();

    let h = hub();
    let admin = seed(&h, "owner", "admin");
    let member = seed(&h, "alice", "member");

    // 2. 参数校验与权限校验
    assert_eq!(
        create_invite(State(h.clone()), member.clone(), Json(InviteReq { role: "member".into(), max_uses: 1, ttl_hours: 24, project_ids: vec![] }))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "member".into(), max_uses: 0, ttl_hours: 24, project_ids: vec![] }))
            .await
            .unwrap_err()
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "member".into(), max_uses: 5, ttl_hours: 1000, project_ids: vec![] }))
            .await
            .unwrap_err()
            .0,
        StatusCode::BAD_REQUEST
    );

    // 3. 创建指定次数与有效期的邀请码，并在列表核对状态
    let created = create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "admin".into(), max_uses: 2, ttl_hours: 48, project_ids: vec![] }))
        .await
        .unwrap();
    let code = created["invite"]["code"].as_str().unwrap().to_string();
    assert_eq!(created["invite"]["role"], "admin");
    assert_eq!(created["invite"]["max_uses"], 2);
    assert_eq!(created["invite"]["status"], "active");

    let listed = list_invites(State(h.clone()), admin.clone()).await.unwrap();
    assert_eq!(listed["invites"].as_array().unwrap().len(), 1);
    assert_eq!(listed["invites"][0]["code"], code);
    assert_eq!(listed["invites"][0]["created_by_name"], "owner");
    assert_eq!(listed["invites"][0]["status"], "active");

    // 4. 非管理员不能作废，不存在返回 404
    assert_eq!(revoke_invite(State(h.clone()), member, Path(code.clone())).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert_eq!(revoke_invite(State(h.clone()), admin.clone(), Path("NO_SUCH".into())).await.unwrap_err().0, StatusCode::NOT_FOUND);

    // 5. 管理员作废邀请码后，状态变为 revoked 且不能再注册
    let revoked = revoke_invite(State(h.clone()), admin.clone(), Path(code.clone())).await.unwrap();
    assert_eq!(revoked["ok"], true);
    assert_eq!(revoked["already_inactive"], false);

    let listed_after = list_invites(State(h.clone()), admin.clone()).await.unwrap();
    assert_eq!(listed_after["invites"][0]["status"], "revoked");
    assert!(listed_after["invites"][0]["revoked_at"].as_i64().is_some());

    let reg_req: SetupReq = serde_json::from_value(json!({
        "username": "charlie",
        "password": "changeme",
        "invite_code": code,
    }))
    .unwrap();
    assert_eq!(register(State(h.clone()), Json(reg_req)).await.unwrap_err().0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn lost_ack_replays_without_duplicate_events() {
    let h = hub();
    let a = seed(&h,"aaa","admin");
    seed(&h,"bbb","member");
    seed_project(&h,"pp","pp","project",&["aaa","bbb"]);
    let key = new_id();
    let send = |title: &str| create_capsule(State(h.clone()), a.clone(), Json(serde_json::from_value(
        json!({"title":title,"request_id":key,"project_id":"pp","to_user":"bbb"})
    ).unwrap()));
    let first = send("hello").await.unwrap();
    let second = send("hello").await.unwrap();
    assert_eq!(first["capsule"]["id"], second["capsule"]["id"]);
    assert_eq!(second["replayed"], true);
    assert_eq!(send("changed").await.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(h.db().query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
}

#[tokio::test]
async fn capsule_category_create_filter_and_compose() {
    let h = hub();
    let a = seed(&h, "alice", "member");
    seed_project(&h, "proj_cat", "cat", "类别项目", &["alice"]);
    let send = |v: Value| create_capsule(State(h.clone()), a.clone(), Json(serde_json::from_value(v).unwrap()));
    let c = send(json!({"project_id": "proj_cat", "category": "bug", "title": "登录白屏"})).await.unwrap();
    assert_eq!((c["capsule"]["title"].as_str(), c["capsule"]["category"].as_str()), (Some("缺陷：登录白屏"), Some("bug")));
    // 旧客户端只带标题前缀也能识别；无前缀保持未分类
    let c = send(json!({"project_id": "proj_cat", "title": "运维: 扩容"})).await.unwrap();
    assert_eq!((c["capsule"]["title"].as_str(), c["capsule"]["category"].as_str()), (Some("运维：扩容"), Some("ops")));
    let c = send(json!({"project_id": "proj_cat", "title": "普通事项"})).await.unwrap();
    assert!(c["capsule"]["category"].is_null());
    assert!(send(json!({"project_id": "proj_cat", "category": "other", "title": "x"})).await.is_err());
    assert!(send(json!({"project_id": "proj_cat", "category": "bug", "title": "缺陷："})).await.is_err());

    for (b, pid) in [("pool", None), ("pool", Some("proj_cat")), ("outbox", None), ("outbox", Some("proj_cat"))] {
        let list = |cat: Option<&str>| list_capsules(State(h.clone()), a.clone(), Query(BoxQuery {
            b: Some(b.into()), project_id: pid.map(str::to_string), category: cat.map(str::to_string), ..Default::default()
        }));
        assert_eq!(list(None).await.unwrap()["total"], 3);
        let bugs = list(Some("bug")).await.unwrap();
        assert_eq!((bugs["total"].as_i64(), bugs["capsules"][0]["title"].as_str()), (Some(1), Some("缺陷：登录白屏")));
        assert!(list(Some("x' OR 1=1")).await.is_err());
    }
}

#[test]
fn capsule_category_backfills_existing_titles_once() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    for (i, t) in ["接力：重构", "【缺陷】白屏", "需求评审纪要"].iter().enumerate() {
        db.execute("INSERT INTO capsules(id,no,from_user,title,body,created_at,updated_at) VALUES (?1,?2,'u',?3,'',7,7)", params![format!("c{i}"), i as i64, t]).unwrap();
    }
    ensure_capsule_category_column(&mut db).unwrap();
    db.execute("UPDATE capsules SET category='ops' WHERE id='c0'", []).unwrap();
    ensure_capsule_category_column(&mut db).unwrap();
    let rows: Vec<(String, Option<String>, i64)> = db.prepare("SELECT title,category,updated_at FROM capsules ORDER BY no").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(rows, vec![
        ("接力：重构".into(), Some("ops".into()), 7),
        ("【缺陷】白屏".into(), Some("bug".into()), 7),
        ("需求评审纪要".into(), None, 7),
    ]);
}

#[tokio::test]
async fn member_deletion_cleans_state_and_preserves_capsules() {
    let h = hub();
    let admin = seed(&h, "owner", "admin");
    let alice = seed(&h, "alice", "member");
    let bob = seed(&h, "bob", "admin");

    // bob 作为管理员发了一个邀请码，且与 alice 互发了胶囊、同步了任务
    let bob_inv = create_invite(State(h.clone()), bob.clone(), Json(InviteReq { role: "member".into(), max_uses: 3, ttl_hours: 24, project_ids: vec![] }))
        .await
        .unwrap();
    let bob_code = bob_inv["invite"]["code"].as_str().unwrap().to_string();

    seed_project(&h, "proj_mem", "member-test", "成员测试项目", &["owner", "alice", "bob"]);
    let cap = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"to_user": "bob", "project_id": "proj_mem", "title": "历史接力", "body": "内容"})).unwrap()),
    )
    .await
    .unwrap();
    let cap_id = cap["capsule"]["id"].as_str().unwrap().to_string();
    let _ = capsule_comment(State(h.clone()), bob.clone(), Path(cap_id.clone()), Json(CommentReq { body: "收到".into() }))
        .await
        .unwrap();

    // 非管理员与注销自己均被拒绝
    assert_eq!(delete_member(State(h.clone()), alice.clone(), Path("bob".into())).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert_eq!(delete_member(State(h.clone()), admin.clone(), Path("owner".into())).await.unwrap_err().0, StatusCode::BAD_REQUEST);

    h.db().execute("INSERT INTO capsules(id,no,from_user,to_user,title,body,status,claimed_at,created_at,updated_at,project_id)
        VALUES('claimed',99,'alice','bob','pool','','accepted',1,1,1,'proj_mem')", []).unwrap();
    // 管理员注销 bob
    let res = delete_member(State(h.clone()), admin.clone(), Path("bob".into())).await.unwrap();
    assert_eq!(res["ok"], true);
    assert!(h.auth(&bob).is_err());

    // 通讯录不再包含 bob
    let cts = contacts(State(h.clone()), admin.clone()).await.unwrap();
    assert!(!cts["users"].as_array().unwrap().iter().any(|u| u["id"] == "bob"));

    // bob 发出的邀请码自动作废
    let invs = list_invites(State(h.clone()), admin.clone()).await.unwrap();
    let bob_inv_row = invs["invites"].as_array().unwrap().iter().find(|i| i["code"] == bob_code).unwrap();
    assert_eq!(bob_inv_row["status"], "revoked");
    assert_eq!(bob_inv_row["created_by_name"], "已注销成员");

    // alice 仍能正常查看与 bob 的历史胶囊与评论
    let cap_detail = get_capsule(State(h.clone()), alice.clone(), Path(cap_id.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert_eq!(cap_detail["capsule"]["status"], "declined");
    assert!(h.db().query_row("SELECT status='pool' AND to_user IS NULL AND claimed_at IS NULL FROM capsules WHERE id='claimed'", [], |r| r.get::<_,bool>(0)).unwrap());
    assert_eq!(cap_detail["capsule"]["to_name"], "已注销成员");
    assert_eq!(cap_detail["events"][0]["user_name"], "已注销成员");

    // 注销后的用户名可被新成员通过新邀请码重新注册
    let new_inv = create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "member".into(), max_uses: 1, ttl_hours: 24, project_ids: vec![] }))
        .await
        .unwrap();
    let new_code = new_inv["invite"]["code"].as_str().unwrap().to_string();
    let rejoin: SetupReq = serde_json::from_value(json!({
        "username": "bob",
        "password": "changeme",
        "display_name": "Bob New",
        "invite_code": new_code,
    }))
    .unwrap();
    let rejoined = register(State(h.clone()), Json(rejoin)).await.unwrap();
    assert_eq!(rejoined["user"]["username"], "bob");
}

#[tokio::test]
async fn multi_project_isolation_403_and_invite_preauth() {
    let h = hub();
    let admin = seed(&h, "owner", "admin");

    let pa = projects::create_project(
        State(h.clone()),
        admin.clone(),
        Json(projects::CreateProjectReq {
            name: "核心后端".into(),
            slug: Some("core-api".into()),
            remote_url: Some("https://git.example.com/org/core-api.git".into()),
            visibility: Some("private".into()),
            drift_policy: None,
        }),
    )
    .await
    .unwrap();
    let pa_id = pa["project"]["id"].as_str().unwrap().to_string();

    let pb = projects::create_project(
        State(h.clone()),
        admin.clone(),
        Json(projects::CreateProjectReq {
            name: "财务中台".into(),
            slug: Some("finance".into()),
            remote_url: Some("https://git.example.com/org/finance.git".into()),
            visibility: Some("private".into()),
            drift_policy: None,
        }),
    )
    .await
    .unwrap();
    let pb_id = pb["project"]["id"].as_str().unwrap().to_string();

    let ppub = projects::create_project(
        State(h.clone()),
        admin.clone(),
        Json(projects::CreateProjectReq {
            name: "公共规范".into(),
            slug: Some("shared".into()),
            remote_url: None,
            visibility: Some("team".into()),
            drift_policy: None,
        }),
    )
    .await
    .unwrap();
    let ppub_id = ppub["project"]["id"].as_str().unwrap().to_string();

    // 邀请码预授权进 core-api
    let inv_a = create_invite(
        State(h.clone()),
        admin.clone(),
        Json(InviteReq { role: "member".into(), max_uses: 2, ttl_hours: 24, project_ids: vec![pa_id.clone()] }),
    )
    .await
    .unwrap();
    let code_a = inv_a["invite"]["code"].as_str().unwrap().to_string();
    assert_eq!(inv_a["invite"]["project_ids"], json!([pa_id]));

    let alice_reg = register(
        State(h.clone()),
        Json(serde_json::from_value(json!({"username": "alice", "password": "changeme", "invite_code": code_a})).unwrap()),
    )
    .await
    .unwrap();
    let alice_id = alice_reg["user"]["id"].as_str().unwrap().to_string();
    let alice = headers(alice_reg["token"].as_str().unwrap());

    let bob = seed(&h, "bob", "member");
    let _ = projects::upsert_project_member(
        State(h.clone()),
        admin.clone(),
        Path(pb_id.clone()),
        Json(projects::AddProjectMemberReq { user_id: "bob".into(), project_role: Some("developer".into()) }),
    )
    .await
    .unwrap();

    // 1. Alice 只能看见 core-api 与公共项目，看不见 finance；?all=1 对非管理员无效
    let alice_projs = projects::list_projects(
        State(h.clone()),
        alice.clone(),
        Query(projects::ListProjectsQuery { all: Some(true), include_archived: None }),
    )
    .await
    .unwrap();
    let ids: Vec<&str> = alice_projs["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&pa_id.as_str()));
    assert!(ids.contains(&ppub_id.as_str()));
    assert!(!ids.contains(&pb_id.as_str()));

    // 非项目成员查看私有项目成员列表返回 403
    assert_eq!(
        projects::list_project_members(State(h.clone()), alice.clone(), Path(pb_id.clone()))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );

    // 2. 团队协作动态严格按项目隔离：非成员查询他项目动态返回 403
    assert_eq!(
        team_activity(
            State(h.clone()),
            bob.clone(),
            Query(ActivityQuery { project_id: Some(pa_id.clone()), ..Default::default() }),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::FORBIDDEN
    );

    // 3. 胶囊严格隔离：接收人不在项目内返 403；移除项目成员后历史项目胶囊即刻不可读
    assert_eq!(
        create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "title": "跨项目接力", "project_id": pa_id})).unwrap()),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::FORBIDDEN
    );
    let _ = projects::upsert_project_member(
        State(h.clone()),
        admin.clone(),
        Path(pa_id.clone()),
        Json(projects::AddProjectMemberReq { user_id: "bob".into(), project_role: Some("developer".into()) }),
    )
    .await
    .unwrap();
    let cap = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"to_user": "bob", "title": "项目内接力", "project_id": pa_id})).unwrap()),
    )
    .await
    .unwrap();
    let cap_id = cap["capsule"]["id"].as_str().unwrap().to_string();
    assert_eq!(cap["capsule"]["project_id"], pa_id);

    // 移除 Bob 后 Bob 既查不到该胶囊详情也看不到列表
    let _ = projects::remove_project_member(State(h.clone()), admin.clone(), Path((pa_id.clone(), "bob".into())))
        .await
        .unwrap();
    assert_eq!(
        get_capsule(State(h.clone()), bob.clone(), Path(cap_id.clone()), Query(CapsuleDetailQuery::default())).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );
    let bob_inbox = list_capsules(State(h.clone()), bob.clone(), Query(BoxQuery { b: Some("inbox".into()), project_id: None, ..Default::default() }))
        .await
        .unwrap();
    assert!(bob_inbox["capsules"].as_array().unwrap().is_empty());

    // Alice 仍在项目内，仍可查看
    let alice_cap = get_capsule(State(h.clone()), alice.clone(), Path(cap_id), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert_eq!(alice_cap["capsule"]["from_user"], alice_id);
}

#[test]
fn legacy_single_team_db_migrates_to_default_project_losslessly() {
    let dir = std::env::temp_dir().join(format!("dp-hub-legacy-m1-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("hub.db");

    // 构造 M1 之前的旧库结构与数据（无 hub_projects / project_id / project_ids_json / team_meta）
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(ACCESS_SCHEMA).unwrap();
        conn.execute_batch(feishu::FEISHU_SCHEMA).unwrap();
        conn.execute("INSERT INTO users VALUES ('u1','owner','管理员','hash','admin',10,NULL)", []).unwrap();
        conn.execute("INSERT INTO users VALUES ('u2','alice','爱丽丝','hash','member',20,NULL)", []).unwrap();
        conn.execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,status,created_at,updated_at) VALUES ('c1',1,'u1','u2','旧胶囊','内容','open',100,100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO team_tasks(user_id,id,title,status,archived,last_activity_at,updated_at) VALUES ('u2','t1','旧任务','active',0,200,200)",
            [],
        )
        .unwrap();
    }

    // 启动升级
    let h = Hub::open(&db_path).unwrap();
    let db = h.db();
    let (team_id, team_name) = projects::load_team_meta(&db).unwrap();
    assert!(!team_id.is_empty());
    assert_eq!(team_name, "我的团队");

    let (def_id, def_slug): (String, String) = db
        .query_row("SELECT id, slug FROM hub_projects", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(def_slug, "default");

    let member_count: i64 = db
        .query_row("SELECT COUNT(*) FROM hub_project_members WHERE project_id=?1", [&def_id], |r| r.get(0))
        .unwrap();
    assert_eq!(member_count, 2);

    let cap_pid: String = db.query_row("SELECT project_id FROM capsules WHERE id='c1'", [], |r| r.get(0)).unwrap();
    let task_pid: String = db.query_row("SELECT project_id FROM team_tasks WHERE id='t1'", [], |r| r.get(0)).unwrap();
    assert_eq!(cap_pid, def_id);
    assert_eq!(task_pid, def_id);

    drop(db);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn non_dev_can_submit_capsule_directly_to_project_pool() {
    let h = hub();
    let admin = seed(&h, "admin", "admin");
    let pm = seed(&h, "pm", "member");
    let dev = seed(&h, "dev", "member");

    let p = projects::create_project(
        State(h.clone()),
        admin.clone(),
        Json(projects::CreateProjectReq {
            name: "商城系统".into(),
            slug: Some("mall".into()),
            remote_url: None,
            visibility: Some("private".into()),
            drift_policy: None,
        }),
    )
    .await
    .unwrap();
    let pid = p["project"]["id"].as_str().unwrap().to_string();
    for uid in ["pm", "dev"] {
        let _ = projects::upsert_project_member(
            State(h.clone()),
            admin.clone(),
            Path(pid.clone()),
            Json(projects::AddProjectMemberReq { user_id: uid.into(), project_role: Some("developer".into()) }),
        )
        .await
        .unwrap();
    }

    // 不指定接收人且未选项目被拒绝
    let err = create_capsule(
        State(h.clone()),
        pm.clone(),
        Json(serde_json::from_value(json!({"title": "无项目提单"})).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);

    // 选定中心团队项目后，不指定具体接收人即可直投项目待认领池
    let created = create_capsule(
        State(h.clone()),
        pm.clone(),
        Json(serde_json::from_value(json!({
            "to_user": null,
            "project_id": pid,
            "title": "下单页优惠券叠加异常",
            "body": "满减与新人券同时勾选时价格未重算"
        })).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(created["capsule"]["status"], "pool");
    assert!(created["capsule"]["to_user"].is_null());

    // 研发可在项目待认领池看到该提单
    let pool = list_capsules(
        State(h.clone()),
        dev.clone(),
        Query(BoxQuery { b: Some("pool".into()), project_id: Some(pid), ..Default::default() }),
    )
    .await
    .unwrap();
    let items = pool["capsules"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "下单页优惠券叠加异常");
}

#[tokio::test]
async fn http_project_create_creator_membership_and_bool_query_params() {
    let h = hub();
    let admin_token = {
        let db = h.db();
        db.execute("INSERT INTO users VALUES ('admin1','admin1','管理员','changeme','admin',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('mem1','mem1','成员','changeme','member',0,NULL)", []).unwrap();
        h.issue_token(&db, "admin1", None).unwrap()
    };
    let member_token = {
        let db = h.db();
        h.issue_token(&db, "mem1", None).unwrap()
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app(h).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. 管理员创建私有项目：创建者应自动成为项目维护者成员
    let created_resp = client
        .post(format!("{base}/api/projects"))
        .bearer_auth(&admin_token)
        .json(&json!({
            "name": "订单中心",
            "slug": "order-hub",
            "visibility": "private"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created_resp.status(), reqwest::StatusCode::OK);
    let created: Value = created_resp.json().await.unwrap();
    let pid = created["project"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["project"]["my_role"], "maintainer");
    assert_eq!(created["project"]["is_member"], true);
    assert_eq!(created["project"]["member_count"], 1);

    // 核对成员接口包含创建者（maintainer）
    let mem_resp = client
        .get(format!("{base}/api/projects/{pid}/members"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(mem_resp.status(), reqwest::StatusCode::OK);
    let mem_json: Value = mem_resp.json().await.unwrap();
    let members = mem_json["members"].as_array().unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["user_id"], "admin1");
    assert_eq!(members[0]["project_role"], "maintainer");

    // 2. 经真实 HTTP Query 反序列化校验 ?all=1 / ?all=true / ?all=0 / ?all=false / 无参数
    for path in [
        "/api/projects",
        "/api/projects?all=1",
        "/api/projects?all=true",
        "/api/projects?all=0",
        "/api/projects?all=false",
    ] {
        let r = client
            .get(format!("{base}{path}"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK, "path={path}");
        let body: Value = r.json().await.unwrap();
        let list = body["projects"].as_array().unwrap();
        assert_eq!(list.len(), 1, "path={path}");
        assert_eq!(list[0]["id"], pid, "path={path}");
        assert_eq!(list[0]["my_role"], "maintainer", "path={path}");
        assert_eq!(list[0]["is_member"], true, "path={path}");
    }

    // 非管理员传 ?all=1 返回 200 但仍严格隔离未授权私有项目
    let mem_list = client
        .get(format!("{base}/api/projects?all=1"))
        .bearer_auth(&member_token)
        .send()
        .await
        .unwrap();
    assert_eq!(mem_list.status(), reqwest::StatusCode::OK);
    let mem_body: Value = mem_list.json().await.unwrap();
    assert!(mem_body["projects"].as_array().unwrap().is_empty());

    // 非法布尔值仍返回 400
    let bad_q = client
        .get(format!("{base}/api/projects?all=invalid"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_q.status(), reqwest::StatusCode::BAD_REQUEST);

    // 3. 归档后验证 include_archived=1 / true 均正常生效
    let del = client
        .delete(format!("{base}/api/projects/{pid}"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), reqwest::StatusCode::OK);

    let active_only: Value = client
        .get(format!("{base}/api/projects?all=1"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(active_only["projects"].as_array().unwrap().is_empty());

    for path in [
        "/api/projects?all=1&include_archived=1",
        "/api/projects?all=true&include_archived=true",
    ] {
        let r = client
            .get(format!("{base}{path}"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK, "path={path}");
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["projects"].as_array().unwrap().len(), 1, "path={path}");
    }

    // 4. 顺带回归 /api/kb/entries?include_content=1 / true / 0
    let kb_put = client
        .post(format!("{base}/api/kb/entries"))
        .bearer_auth(&admin_token)
        .json(&json!({
            "scope": "team",
            "path": "docs/rules.md",
            "title": "研发规范",
            "content": "# 团队规范正文"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(kb_put.status(), reqwest::StatusCode::OK);

    for path in [
        "/api/kb/entries?include_content=1",
        "/api/kb/entries?include_content=true",
    ] {
        let r = client
            .get(format!("{base}{path}"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK, "path={path}");
        let body: Value = r.json().await.unwrap();
        let entries = body["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "path={path}");
        assert_eq!(entries[0]["content"], "# 团队规范正文", "path={path}");
    }

    let kb_no_content = client
        .get(format!("{base}/api/kb/entries?include_content=0"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(kb_no_content.status(), reqwest::StatusCode::OK);
    let kb_nc_body: Value = kb_no_content.json().await.unwrap();
    assert!(kb_nc_body["entries"][0]["content"].is_null());

    srv.abort();
}

#[tokio::test]
async fn new_hub_setup_does_not_create_default_project_even_after_reopen() {
    let dir = std::env::temp_dir().join(format!("dp-hub-no-default-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("hub.db");

    let tok = {
        let h = Hub::open(&db_path).unwrap();
        let res = create_user(&h, &signup("owner"), true).unwrap();
        let cnt: i64 = h.db().query_row("SELECT COUNT(*) FROM hub_projects", [], |r| r.get(0)).unwrap();
        assert_eq!(cnt, 0, "新 Hub 初始化不得自动创建默认项目");
        res["token"].as_str().unwrap().to_string()
    };

    // 重启重新打开 DB 后依然不会偷偷生成 #default
    let h2 = Hub::open(&db_path).unwrap();
    let cnt2: i64 = h2.db().query_row("SELECT COUNT(*) FROM hub_projects", [], |r| r.get(0)).unwrap();
    assert_eq!(cnt2, 0, "新 Hub 重启后不得回填创建 #default");
    let list = projects::list_projects(
        State(h2.clone()),
        headers(&tok),
        Query(projects::ListProjectsQuery { all: Some(true), include_archived: Some(true) }),
    )
    .await
    .unwrap();
    assert!(list["projects"].as_array().unwrap().is_empty());

    drop(h2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn upgrade_archives_empty_default_project_and_preserves_non_empty_default() {
    // 辅助：构造升级前的 M1+ 已有 Hub DB（带 #default，尚未运行 archive_empty_default_project_v1）
    let make_existing_hub_db = |tag: &str| -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("dp-hub-upg-{tag}-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(ACCESS_SCHEMA).unwrap();
        conn.execute_batch(feishu::FEISHU_SCHEMA).unwrap();
        feishu::ensure_feishu_bot_columns(&conn).unwrap();
        ensure_capsule_context_column(&conn).unwrap();
        ensure_invite_revoked_column(&conn).unwrap();
        projects::ensure_project_migrations(&conn).unwrap();
        feishu_sync::ensure_m3_migrations(&mut conn).unwrap();
        kb::ensure_kb_migrations(&mut conn, &db_path).unwrap();
        conn.execute("INSERT INTO users VALUES ('u1','owner','管理员','hash','admin',10,NULL)", []).unwrap();
        conn.execute(
            "INSERT INTO hub_projects(id,slug,name,visibility,archived_at,created_by,created_at,updated_at)
             VALUES ('p_def','default','默认项目','private',NULL,'u1',10,10)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO hub_project_members VALUES ('p_def','u1','maintainer',10)", []).unwrap();
        (dir, db_path)
    };

    // 场景 A：空 #default 升级时自动归档隐藏；管理员手动恢复后重启不重复归档
    {
        let (dir, db_path) = make_existing_hub_db("empty");
        let h = Hub::open(&db_path).unwrap();
        let admin_tok = {
            let db = h.db();
            let archived_at: Option<i64> = db
                .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
                .unwrap();
            assert!(archived_at.is_some(), "空默认项目升级后应自动归档");
            h.issue_token(&db, "u1", None).unwrap()
        };
        let admin_h = headers(&admin_tok);
        let active = projects::list_projects(
            State(h.clone()),
            admin_h.clone(),
            Query(projects::ListProjectsQuery { all: Some(true), include_archived: None }),
        )
        .await
        .unwrap();
        assert!(active["projects"].as_array().unwrap().is_empty());

        let with_arch = projects::list_projects(
            State(h.clone()),
            admin_h.clone(),
            Query(projects::ListProjectsQuery { all: Some(true), include_archived: Some(true) }),
        )
        .await
        .unwrap();
        assert_eq!(with_arch["projects"].as_array().unwrap().len(), 1);

        // 管理员手动取消归档后重启，不应被再次归档
        let _ = projects::update_project(
            State(h.clone()),
            admin_h,
            Path("p_def".into()),
            Json(projects::UpdateProjectReq { archived: Some(false), ..Default::default() }),
        )
        .await
        .unwrap();
        drop(h);

        let h2 = Hub::open(&db_path).unwrap();
        let archived_after: Option<i64> = h2
            .db()
            .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
            .unwrap();
        assert!(archived_after.is_none(), "管理员手动恢复后重启不应重新归档");
        drop(h2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 场景 B：#default 有胶囊数据 -> 保留不归档
    {
        let (dir, db_path) = make_existing_hub_db("capsule");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('c1',1,'u1',NULL,'历史提单','','p_def','pool',100,100)",
                [],
            )
            .unwrap();
        }
        let h = Hub::open(&db_path).unwrap();
        let arch: Option<i64> = h
            .db()
            .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
            .unwrap();
        assert!(arch.is_none(), "有胶囊/提单数据时应保留 #default");
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 场景 C：#default 有知识库数据 -> 保留不归档
    {
        let (dir, db_path) = make_existing_hub_db("kb");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO hub_kb_blobs(content_sha256,content,byte_len,created_at) VALUES ('sha','正文',6,100)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO hub_kb_entries(id,scope,project_id,env_key,path,source_kind,title,content_sha256,updated_by,created_at,updated_at)
                 VALUES ('kb1','project','p_def','','docs/a.md','manual','规范','sha','u1',100,100)",
                [],
            )
            .unwrap();
        }
        let h = Hub::open(&db_path).unwrap();
        let arch: Option<i64> = h
            .db()
            .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
            .unwrap();
        assert!(arch.is_none(), "有知识库数据时应保留 #default");
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 场景 D：#default 有飞书提单源绑定 -> 保留不归档
    {
        let (dir, db_path) = make_existing_hub_db("feishu");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,created_by,created_at,updated_at)
                 VALUES ('b1','p_def','https://acme.feishu.cn/base/App1','bitable','App1','tbl1','buglist','缺陷表','u1',100,100)",
                [],
            )
            .unwrap();
        }
        let h = Hub::open(&db_path).unwrap();
        let arch: Option<i64> = h
            .db()
            .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
            .unwrap();
        assert!(arch.is_none(), "有飞书提单源绑定时应保留 #default");
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 场景 E：旧单团队库仅有用户、无历史胶囊/任务/派活记录 -> 不自动建 #default
    {
        let dir = std::env::temp_dir().join(format!("dp-hub-legacy-nodata-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(ACCESS_SCHEMA).unwrap();
            conn.execute_batch(feishu::FEISHU_SCHEMA).unwrap();
            conn.execute("INSERT INTO users VALUES ('u1','owner','管理员','hash','admin',10,NULL)", []).unwrap();
        }
        let h = Hub::open(&db_path).unwrap();
        let cnt: i64 = h.db().query_row("SELECT COUNT(*) FROM hub_projects", [], |r| r.get(0)).unwrap();
        assert_eq!(cnt, 0, "无遗留数据的旧库升级不应生成 #default");
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn unspecified_project_capsule_and_pool_never_fall_back_to_default_and_use_recent_or_require_selection() {
    let h = hub();
    let _owner = seed(&h, "owner", "admin");
    let alice = seed(&h, "alice", "member");
    let _bob = seed(&h, "bob", "member");
    let pm = seed(&h, "pm", "member");

    // 保留的有数据 #default（创建时间最早），外加两个正常项目 proj_a 与 proj_b
    seed_project(&h, "p_def", "default", "默认项目", &["owner", "alice", "bob", "pm"]);
    seed_project(&h, "proj_a", "alpha", "Alpha 业务", &["owner", "alice", "bob", "pm"]);
    seed_project(&h, "proj_b", "beta", "Beta 业务", &["owner", "alice", "pm"]);
    h.db()
        .execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
             VALUES ('c_legacy',1,'alice','bob','历史默认项目胶囊','','p_def','open',100,100)",
            [],
        )
        .unwrap();
    h.db()
        .execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
             VALUES ('c_legacy_pm',2,'pm',NULL,'历史默认项目提单','','p_def','pool',101,101)",
            [],
        )
        .unwrap();

    // 列表排序应将正常项目排在历史 #default 之前
    let listed = projects::list_projects(
        State(h.clone()),
        alice.clone(),
        Query(projects::ListProjectsQuery::default()),
    )
    .await
    .unwrap();
    let slugs: Vec<&str> = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs.last().copied(), Some("default"));

    // 1. 仅在 #default 有历史数据时，未指定项目的定向胶囊与待认领池提单都必须要求选项目（绝不落 #default）
    let err_pool = create_capsule(
        State(h.clone()),
        pm.clone(),
        Json(serde_json::from_value(json!({"title": "未选项目的提单"})).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(err_pool.0, StatusCode::BAD_REQUEST);

    let err_dir = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"to_user": "bob", "title": "未选项目的胶囊"})).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(err_dir.0, StatusCode::BAD_REQUEST);

    // 2. Alice 显式在 proj_a 发胶囊后，再次未指定项目发胶囊自动落用户最近项目 proj_a
    let c_a = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"to_user": "bob", "project_id": "proj_a", "title": "明确发给 Alpha"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(c_a["capsule"]["project_id"], "proj_a");

    let c_recent_a = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"to_user": "bob", "title": "未指定项目应落 Alpha"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(c_recent_a["capsule"]["project_id"], "proj_a");

    // 3. Alice 在 proj_b（Bob 无权访问）提交待认领池提单后：
    //    - 未指定项目的待认领池提单落最新项目 proj_b；
    //    - 未指定项目且发给 Bob 的定向胶囊应落双方均有权的最近项目 proj_a（而非越权 403 或落 #default）
    let _ = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"project_id": "proj_b", "title": "明确提单到 Beta"})).unwrap()),
    )
    .await
    .unwrap();

    let pool_recent_b = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"title": "未指定项目提单应落 Beta"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(pool_recent_b["capsule"]["project_id"], "proj_b");
    assert_eq!(pool_recent_b["capsule"]["status"], "pool");

    let dir_to_bob = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"to_user": "bob", "title": "发给 Bob 应落双方可访问的 Alpha"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(dir_to_bob["capsule"]["project_id"], "proj_a");

    // 4. 显式指定保留的 #default 仍允许，但之后未指定项目的新内容仍不以 #default 为默认落点
    let explicit_def = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"project_id": "p_def", "title": "显式补录历史默认项目"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(explicit_def["capsule"]["project_id"], "p_def");

    let after_def = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"title": "之后未指定项目仍不落默认项目"})).unwrap()),
    )
    .await
    .unwrap();
    assert_ne!(after_def["capsule"]["project_id"], "p_def");
    // 最近一次非默认项目活动是上一步发给 Bob 落入的 proj_a
    assert_eq!(after_def["capsule"]["project_id"], "proj_a");
}

#[tokio::test]
async fn pool_capsule_deletion_enforces_initiator_or_admin_and_unclaimed_guard() {
    let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
    let auth = |tok: &str| {
        let mut hm = HeaderMap::new();
        hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        hm
    };
    let (admin, alice, bob) = {
        let db = h.db();
        db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','h','admin',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','member',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_bob','bob','鲍勃','h','member',0,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at)
             VALUES ('p1','主项目','main-app','team','u_admin',100,100)",
            [],
        )
        .unwrap();
        (
            auth(&h.issue_token(&db, "u_admin", None).unwrap()),
            auth(&h.issue_token(&db, "u_alice", None).unwrap()),
            auth(&h.issue_token(&db, "u_bob", None).unwrap()),
        )
    };

    // 1. Alice 发起一条未认领胶囊池任务 #1
    let c1 = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"project_id": "p1", "title": "池任务一"})).unwrap()),
    )
    .await
    .unwrap();
    let id1 = c1["capsule"]["id"].as_str().unwrap().to_string();

    // 非发起人且非管理员 Bob 删除 -> 403 FORBIDDEN
    let err_bob = delete_capsule(State(h.clone()), bob.clone(), Path(id1.clone())).await.unwrap_err();
    assert_eq!(err_bob.0, StatusCode::FORBIDDEN);

    // 发起人 Alice 删除自己的未认领任务 -> 200 OK
    let ok_alice = delete_capsule(State(h.clone()), alice.clone(), Path(id1.clone())).await.unwrap();
    assert_eq!(ok_alice["ok"], true);
    assert_eq!(ok_alice["deleted_id"], id1);

    // 2. Alice 发起第二条未认领胶囊池任务 #2 -> 团队管理员可删
    let c2 = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"project_id": "p1", "title": "池任务二"})).unwrap()),
    )
    .await
    .unwrap();
    let id2 = c2["capsule"]["id"].as_str().unwrap().to_string();
    let ok_admin = delete_capsule(State(h.clone()), admin.clone(), Path(id2.clone())).await.unwrap();
    assert_eq!(ok_admin["ok"], true);

    // 3. Alice 发起第三条未认领任务 #3，Bob 认领后 -> 发起人与管理员均不可删除（409 CONFLICT）
    let c3 = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"project_id": "p1", "title": "池任务三"})).unwrap()),
    )
    .await
    .unwrap();
    let id3 = c3["capsule"]["id"].as_str().unwrap().to_string();
    let _ = claim_capsule(State(h.clone()), bob.clone(), Path(id3.clone())).await.unwrap();

    let err_claimed_initiator = delete_capsule(State(h.clone()), alice.clone(), Path(id3.clone())).await.unwrap_err();
    assert_eq!(err_claimed_initiator.0, StatusCode::CONFLICT);
    let err_claimed_admin = delete_capsule(State(h.clone()), admin.clone(), Path(id3.clone())).await.unwrap_err();
    assert_eq!(err_claimed_admin.0, StatusCode::CONFLICT);

    // 4. 定向指派任务（非池项）同样不可通过池删除接口删除（409 CONFLICT）
    let c4 = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({"project_id": "p1", "to_user": "u_bob", "title": "定向任务"})).unwrap()),
    )
    .await
    .unwrap();
    let id4 = c4["capsule"]["id"].as_str().unwrap().to_string();
    let err_directed = delete_capsule(State(h.clone()), admin.clone(), Path(id4)).await.unwrap_err();
    assert_eq!(err_directed.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn team_commit_hook_policy_is_admin_only_and_persisted() {
    let h = hub();
    let admin = seed(&h, "admin", "admin");
    let member = seed(&h, "alice", "member");

    // 默认不强制
    let meta0 = projects::get_team_meta(State(h.clone()), member.clone()).await.unwrap();
    assert_eq!(meta0["require_commit_hook"], false);

    // 普通成员不可修改团队强制策略（403 FORBIDDEN）
    let err = projects::update_team_meta(
        State(h.clone()),
        member.clone(),
        Json(projects::UpdateTeamReq {
            name: None,
            require_commit_hook: Some(true),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::FORBIDDEN);

    // 普通成员不可改名；管理员改名后成员收到广播并能读到新名称
    let rename = |name: &str| Json(projects::UpdateTeamReq { name: Some(name.into()), require_commit_hook: None });
    let err = projects::update_team_meta(State(h.clone()), member.clone(), rename("越权")).await.unwrap_err();
    assert_eq!(err.0, StatusCode::FORBIDDEN);
    assert!(projects::update_team_meta(State(h.clone()), admin.clone(), rename("  ")).await.is_err());
    let mut signals = h.stream.subscribe();
    projects::update_team_meta(State(h.clone()), admin.clone(), rename(" 平台组 ")).await.unwrap();
    assert!(signals.try_recv().is_ok(), "改名应广播给在线成员");
    assert_eq!(projects::get_team_meta(State(h.clone()), member.clone()).await.unwrap()["name"], "平台组");

    // 管理员开启强制策略（无需重传团队名称）
    let updated = projects::update_team_meta(
        State(h.clone()),
        admin.clone(),
        Json(projects::UpdateTeamReq {
            name: None,
            require_commit_hook: Some(true),
        }),
    )
    .await
    .unwrap();
    assert_eq!(updated["ok"], true);
    assert_eq!(updated["require_commit_hook"], true);

    // 成员可读到最新强制策略
    let meta1 = projects::get_team_meta(State(h.clone()), member.clone()).await.unwrap();
    assert_eq!(meta1["require_commit_hook"], true);

    // 管理员关闭强制策略
    let off = projects::update_team_meta(
        State(h.clone()),
        admin.clone(),
        Json(projects::UpdateTeamReq {
            name: Some("研发团队".into()),
            require_commit_hook: Some(false),
        }),
    )
    .await
    .unwrap();
    assert_eq!(off["name"], "研发团队");
    assert_eq!(off["require_commit_hook"], false);
}

#[tokio::test]
async fn project_drift_policy_defaults_warn_confirm_and_requires_admin_to_enforce() {
    let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
    let auth = |tok: &str| {
        let mut hm = HeaderMap::new();
        hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        hm
    };
    let (admin, maintainer, member) = {
        let db = h.db();
        db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','h','admin',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_maint','maint','维护者','h','member',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_mem','mem','成员','h','member',0,NULL)", []).unwrap();
        (
            auth(&h.issue_token(&db, "u_admin", None).unwrap()),
            auth(&h.issue_token(&db, "u_maint", None).unwrap()),
            auth(&h.issue_token(&db, "u_mem", None).unwrap()),
        )
    };

    // 创建项目默认 warn_confirm
    let created = projects::create_project(
        State(h.clone()),
        admin.clone(),
        Json(projects::CreateProjectReq {
            name: "订单中心".into(),
            slug: Some("order".into()),
            remote_url: None,
            visibility: Some("team".into()),
            drift_policy: None,
        }),
    )
    .await
    .unwrap();
    let pid = created["project"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["project"]["drift_policy"], "warn_confirm");

    // 设为项目 maintainer 的普通成员也不能修改 drift_policy -> 403
    {
        let db = h.db();
        db.execute(
            "INSERT INTO hub_project_members VALUES (?1,'u_maint','maintainer',100)",
            [&pid],
        )
        .unwrap();
    }
    let err_maint = projects::update_project(
        State(h.clone()),
        maintainer.clone(),
        Path(pid.clone()),
        Json(projects::UpdateProjectReq {
            drift_policy: Some("block".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err_maint.0, StatusCode::FORBIDDEN);

    let err_mem = projects::update_project(
        State(h.clone()),
        member.clone(),
        Path(pid.clone()),
        Json(projects::UpdateProjectReq {
            drift_policy: Some("block".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err_mem.0, StatusCode::FORBIDDEN);

    // 管理员设为强制阻断 -> 200 且列表下发一致
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(h.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let response = reqwest::Client::new()
        .put(format!("http://{addr}/api/projects/{pid}"))
        .headers(admin.clone())
        .json(&json!({"drift_policy":"block"}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated: Value = response.json().await.unwrap();
    server.abort();
    let _ = server.await;
    assert_eq!(updated["project"]["drift_policy"], "block");

    let listed = projects::list_projects(
        State(h.clone()),
        member.clone(),
        Query(projects::ListProjectsQuery::default()),
    )
    .await
    .unwrap();
    assert_eq!(listed["projects"][0]["drift_policy"], "block");
}

#[tokio::test]
async fn unpushed_patch_attachment_lifecycle_and_security_gates() {
    let h = hub();
    let admin = seed(&h, "owner", "admin");
    let alice = seed(&h, "alice", "member");
    let bob = seed(&h, "bob", "member");
    let carol = seed(&h, "carol", "member");
    seed_project(&h, "proj_p3", "p3", "P3项目", &["owner", "alice", "bob"]);

    // 1. 项目开关默认关闭
    let plist = projects::list_projects(State(h.clone()), alice.clone(), Query(projects::ListProjectsQuery::default())).await.unwrap();
    assert_eq!(plist["projects"][0]["allow_unpushed_patch"], false);

    let cap_res = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({
            "to_user": "bob",
            "project_id": "proj_p3",
            "title": "未推送补丁验证",
            "body": "请预览"
        })).unwrap()),
    )
    .await
    .unwrap();
    let cap_id = cap_res["capsule"]["id"].as_str().unwrap().to_string();

    let valid_patch = "diff --git a/src/fix.rs b/src/fix.rs\n--- a/src/fix.rs\n+++ b/src/fix.rs\n@@ -1 +1 @@\n-old\n+new_patch_canary_p3\n";
    let upload = |hdr, cid: &str, confirmed, text: &str, files: Vec<&str>| {
        patch_store::upload_patch(
            State(h.clone()),
            hdr,
            Path(cid.to_string()),
            Json(patch_store::UploadPatchReq {
                confirmed,
                base_commit: "abcdef1234567890".into(),
                files: files.into_iter().map(str::to_string).collect(),
                patch_text: text.into(),
                ttl_hours: Some(24),
            }),
        )
    };

    // 开关未开启 -> 403
    assert_eq!(upload(alice.clone(), &cap_id, true, valid_patch, vec!["src/fix.rs"]).await.unwrap_err().0, StatusCode::FORBIDDEN);

    // 管理员开启项目 allow_unpushed_patch 开关
    let _ = projects::update_project(
        State(h.clone()),
        admin.clone(),
        Path("proj_p3".into()),
        Json(projects::UpdateProjectReq { allow_unpushed_patch: Some(true), ..Default::default() }),
    )
    .await
    .unwrap();

    // 未显式确认 -> 400
    assert_eq!(upload(alice.clone(), &cap_id, false, valid_patch, vec!["src/fix.rs"]).await.unwrap_err().0, StatusCode::BAD_REQUEST);
    // 含敏感密钥 -> 422 拒发
    let secret_patch = "diff --git a/src/a.rs b/src/a.rs\n+const KEY: &str = \"ghp_1234567890abcdef1234\";\n";
    assert_eq!(upload(alice.clone(), &cap_id, true, secret_patch, vec!["src/a.rs"]).await.unwrap_err().0, StatusCode::UNPROCESSABLE_ENTITY);
    // 超 64 KiB -> 413 拒发
    let huge_patch = format!("diff --git a/src/big.rs b/src/big.rs\n+{}\n", "x".repeat(70 * 1024));
    assert_eq!(upload(alice.clone(), &cap_id, true, &huge_patch, vec!["src/big.rs"]).await.unwrap_err().0, StatusCode::PAYLOAD_TOO_LARGE);

    // 待认领池胶囊禁止上传 patch -> 403
    let pool_cap = create_capsule(
        State(h.clone()),
        alice.clone(),
        Json(serde_json::from_value(json!({
            "project_id": "proj_p3",
            "title": "池中任务",
            "body": ""
        })).unwrap()),
    )
    .await
    .unwrap();
    let pool_id = pool_cap["capsule"]["id"].as_str().unwrap().to_string();
    assert_eq!(upload(alice.clone(), &pool_id, true, valid_patch, vec!["src/fix.rs"]).await.unwrap_err().0, StatusCode::FORBIDDEN);

    // 合法上传 -> 加密落库，胶囊详情仅含元数据引用不含正文
    let up_res = upload(alice.clone(), &cap_id, true, valid_patch, vec!["src/fix.rs"]).await.unwrap();
    let att_id = up_res["patch"]["attachment_id"].as_str().unwrap().to_string();
    assert!(!up_res.0.to_string().contains("new_patch_canary_p3"));

    // 数据库原始密文不含明文
    let raw_ct: String = h.db().query_row(
        "SELECT ciphertext FROM capsule_patch_attachments WHERE id=?1",
        [&att_id],
        |r| r.get(0),
    ).unwrap();
    assert!(!raw_ct.contains("new_patch_canary_p3"));

    // 详情与列表均不含 patch 正文
    let detail = get_capsule(State(h.clone()), bob.clone(), Path(cap_id.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert!(!detail.0.to_string().contains("new_patch_canary_p3"));
    assert_eq!(detail["capsule"]["context"]["patch_attachment"]["attachment_id"], att_id);

    // 越权成员（carol 非接收人）下载 -> 403
    assert_eq!(
        patch_store::download_patch(State(h.clone()), carol.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );

    // 指定接收人 bob 按需下载 -> 200 且内容与 SHA 完整
    let dl = patch_store::download_patch(State(h.clone()), bob.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap();
    assert_eq!(dl["patch_text"], valid_patch);

    // 撤除 bob 项目权限后 -> 立即 403 无法下载
    let _ = projects::remove_project_member(State(h.clone()), admin.clone(), Path(("proj_p3".into(), "bob".into()))).await.unwrap();
    assert_eq!(
        patch_store::download_patch(State(h.clone()), bob.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );

    // 发送人撤销 -> 立即清理密文与现场引用，再下载 404
    let _ = patch_store::revoke_patch(State(h.clone()), alice.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap();
    assert_eq!(
        patch_store::download_patch(State(h.clone()), alice.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap_err().0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn dispatch_result_stores_short_summary_and_owner_only_full_result() {
    let h = hub();
    let alice = seed(&h, "alice", "member");
    let bob = seed(&h, "bob", "member");
    let now = now_ms();
    h.db().execute(
        "INSERT INTO feishu_dispatches
         (id, target_user_id, sender_open_id, chat_id, chat_type, message_id, mode, prompt, status, created_at, updated_at)
         VALUES ('disp-p4','alice','ou_sender','oc_1','group','om_p4','execute','请修复','running',?1,?1)",
        [now],
    ).unwrap();

    let full_text = format!(
        "已修复超时问题并补充单测。\n```diff\n+secret_smuggled_diff_line\n```\n{}",
        "详细日志输出与排查明细。".repeat(60)
    );
    let _ = feishu_bot::report_result(
        State(h.clone()),
        alice.clone(),
        Path("disp-p4".into()),
        Json(feishu_bot::DispatchResultReq {
            status: "completed".into(),
            task_id: Some("task-p4".into()),
            task_title: Some("修复导出超时".into()),
            project_name: Some("orders".into()),
            branch: Some("fix/export".into()),
            agent: Some("codex".into()),
            summary: full_text.clone(),
        }),
    )
    .await
    .unwrap();

    // 数据库 result_summary 仅存短结论且不含偷渡 diff
    let stored_sum: String = h.db().query_row(
        "SELECT result_summary FROM feishu_dispatches WHERE id='disp-p4'",
        [],
        |r| r.get(0),
    ).unwrap();
    assert!(stored_sum.chars().count() <= devpulse_core::capsule::MAX_CONCLUSION_CHARS + 2);
    assert!(!stored_sum.contains("secret_smuggled_diff_line"));

    // 他人（bob）按需拉取完整结果 -> 403
    assert_eq!(
        feishu_bot::get_dispatch_result(
            State(h.clone()),
            bob,
            Path("disp-p4".into()),
            Query(feishu_bot::DispatchResultQuery::default()),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::FORBIDDEN
    );

    // 任务所有者（alice）按需分页读取完整结果 -> 200
    let page1 = feishu_bot::get_dispatch_result(
        State(h.clone()),
        alice.clone(),
        Path("disp-p4".into()),
        Query(feishu_bot::DispatchResultQuery { start_char: Some(0), max_chars: Some(250) }),
    )
    .await
    .unwrap();
    assert_eq!(page1["has_full_result"], true);
    assert_eq!(page1["has_more"], true);
    assert!(page1["text"].as_str().unwrap().contains("已修复超时问题"));
}

#[tokio::test]
async fn dispatch_result_redacts_secrets_before_storing_full_and_action_summary() {
    let h = hub();
    let alice = seed(&h, "alice", "member");
    let now = now_ms();
    h.db().execute(
        "INSERT INTO feishu_dispatches
         (id, target_user_id, sender_open_id, chat_id, chat_type, message_id, mode, prompt, status, created_at, updated_at)
         VALUES ('disp-redact','alice','ou_sender','oc_1','group','om_red','analysis','排查连接','running',?1,?1)",
        [now],
    ).unwrap();

    let raw_reply = format!(
        "已完成根因分析：\n数据库连接串 postgres://svc:TopSecret99@10.0.0.5:5432/prod 报错。\nAPI Key: sk-proj-999988887777666655554444\n-----BEGIN RSA PRIVATE KEY-----\nABC123SECRETKEYDATA\n-----END RSA PRIVATE KEY-----\n{}",
        "详细排查步骤说明。".repeat(40)
    );
    let _ = feishu_bot::report_result(
        State(h.clone()),
        alice.clone(),
        Path("disp-redact".into()),
        Json(feishu_bot::DispatchResultReq {
            status: "analysis_ready".into(),
            task_id: Some("task-red".into()),
            task_title: Some("排查数据库连接".into()),
            project_name: Some("orders".into()),
            branch: Some("main".into()),
            agent: Some("codex".into()),
            summary: raw_reply,
        }),
    )
    .await
    .unwrap();

    let (stored_summary, stored_full): (String, Option<String>) = h.db().query_row(
        "SELECT result_summary, result_full FROM feishu_dispatches WHERE id='disp-redact'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    let full = stored_full.expect("长回复应写入 result_full");
    let action_sum: String = h.db().query_row(
        "SELECT summary FROM feishu_dispatch_actions WHERE dispatch_id='disp-redact'",
        [],
        |r| r.get(0),
    ).unwrap();

    for text in [&stored_summary, &full, &action_sum] {
        assert!(!text.contains("TopSecret99"), "DSN 密码泄露: {text}");
        assert!(!text.contains("sk-proj-999988887777666655554444"), "API Key 泄露: {text}");
        assert!(!text.contains("ABC123SECRETKEYDATA"), "PEM 私钥泄露: {text}");
    }
    assert!(full.contains("[REDACTED]"));
    assert!(full.contains("[REDACTED:PEM_KEY]"));
    assert!(full.contains("已完成根因分析"));
}

#[tokio::test]
async fn v1_legacy_capsule_in_db_projects_read_only_without_mutating_row() {
    let h = hub();
    let _alice = seed(&h, "alice", "member");
    let bob = seed(&h, "bob", "member");
    seed_project(&h, "proj_v1", "v1", "V1项目", &["alice", "bob"]);
    let raw_v1 = json!({
        "project": { "name": "legacy-svc" },
        "git": { "branch": "release/1.0", "head_commit": "1234567890abcdef" },
        "environment": "test",
        "note": "历史老单现场说明",
        "secret_ext": "ghp_1234567890abcdef1234"
    }).to_string();
    h.db().execute(
        "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,context_json,status,created_at,updated_at)
         VALUES ('cap-v1',99,'alice','bob','老单','正文','proj_v1',?1,'open',100,100)",
        [&raw_v1],
    ).unwrap();

    // 默认详情投影为标准结构且剥离未知扩展
    let d1 = get_capsule(State(h.clone()), bob.clone(), Path("cap-v1".into()), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert_eq!(d1["capsule"]["context"]["conclusion"]["summary"], "历史老单现场说明");
    assert_eq!(d1["capsule"]["context"]["environment"], "test");
    assert_eq!(d1["capsule"]["context"]["ops_summary"]["service"], "legacy-svc");
    assert!(d1["capsule"]["context"].get("secret_ext").is_none());

    // include_legacy=true 时对未知扩展脱敏显示
    let d2 = get_capsule(
        State(h.clone()),
        bob,
        Path("cap-v1".into()),
        Query(CapsuleDetailQuery { include_legacy: Some(true) }),
    )
    .await
    .unwrap();
    assert_eq!(d2["capsule"]["context"]["secret_ext"], "[REDACTED]");

    // 数据库原始 JSON 未被批量改写
    let db_raw: String = h.db().query_row("SELECT context_json FROM capsules WHERE id='cap-v1'", [], |r| r.get(0)).unwrap();
    assert_eq!(db_raw, raw_v1);
}

#[tokio::test]
async fn team_activity_supports_scope_mine_kind_filter_and_source_metadata() {
    let h = hub();
    let auth = |tok: &str| {
        let mut hm = HeaderMap::new();
        hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        hm
    };
    let (alice, bob) = {
        let db = h.db();
        db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','admin',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_bob','bob','鲍勃','h','member',0,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at)
             VALUES ('p1','主项目','main-app','team','u_alice',100,100)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
             VALUES ('u_bob','ou_bob_1','鲍勃飞书',100,100)",
            [],
        )
        .unwrap();
        // 1. 写入 15 条更新的飞书批量同步待认领条目（与 Bob 无关），模拟海量同步噪声
        for i in 0..15 {
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_url,created_at,updated_at)
                 VALUES (?1,?2,'feishu-sync',NULL,?3,'','p1','pool','feishu_record','https://example.feishu.cn/base/x',?4,?4)",
                params![format!("c_sync_{i}"), 100 + i, format!("飞书批量条目 {i}"), 5000 + i],
            )
            .unwrap();
        }
        // 2. 写入 1 条较早的、由飞书提单人 open_id 匹配 Bob 的条目
        db.execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_meta_json,created_at,updated_at)
             VALUES ('c_bob_rep',201,'feishu-sync',NULL,'鲍勃飞书提单','','p1','pool','feishu_mention',?1,1000,1000)",
            params![json!({"reporter_open_id": "ou_bob_1"}).to_string()],
        )
        .unwrap();
        // 3. 写入 1 条 Alice 指派给 Bob 的胶囊
        db.execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,created_at,updated_at)
             VALUES ('c_to_bob',202,'u_alice','u_bob','给鲍勃的接力','','p1','open','manual',2000,2000)",
            [],
        )
        .unwrap();
        // 4. 写入 2 条知识库条目（1 条飞书同步，1 条 Bob 本人更新）
        db.execute(
            "INSERT INTO hub_kb_blobs(content_sha256,content,byte_len,created_at) VALUES ('sha_body','body',4,100)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO hub_kb_entries(id,scope,project_id,path,category,title,content_sha256,source_kind,version,updated_by,created_at,updated_at)
             VALUES ('k_fs','project','p1','docs/a.md','guide','飞书沉淀文档','sha_body','feishu',1,'feishu-sync',6000,6000)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO hub_kb_entries(id,scope,project_id,path,category,title,content_sha256,source_kind,version,updated_by,created_at,updated_at)
             VALUES ('k_bob','project','p1','docs/b.md','guide','鲍勃规范文档','sha_body','manual',1,'u_bob',1500,1500)",
            [],
        )
        .unwrap();
        (
            auth(&h.issue_token(&db, "u_alice", None).unwrap()),
            auth(&h.issue_token(&db, "u_bob", None).unwrap()),
        )
    };

    // scope=mine + 小 limit=5 时，Bob 相关条目不得被 15 条更新的飞书批量同步挤出
    let bob_mine = team_activity(
        State(h.clone()),
        bob.clone(),
        Query(ActivityQuery {
            view: None,
            project_id: Some("p1".into()),
            limit: Some(5),
            scope: Some("mine".into()),
            kind: None,
        }),
    )
    .await
    .unwrap()
    .0;
    let mine_list = bob_mine["activity"].as_array().unwrap();
    let mine_ids: Vec<&str> = mine_list.iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(mine_ids, vec!["cap:c_to_bob", "kb:k_bob", "cap:c_bob_rep"]);
    assert!(mine_list.iter().all(|x| x["related_to_me"] == true));
    assert_eq!(mine_list[2]["source_kind"], "feishu_mention");

    // scope=all 保留所有授权动态并正确标注 related_to_me 与 source_kind
    let bob_all = team_activity(
        State(h.clone()),
        bob.clone(),
        Query(ActivityQuery {
            view: None,
            project_id: Some("p1".into()),
            limit: Some(30),
            scope: Some("all".into()),
            kind: None,
        }),
    )
    .await
    .unwrap()
    .0;
    let all_list = bob_all["activity"].as_array().unwrap();
    assert_eq!(all_list.len(), 19);
    let fs_kb = all_list.iter().find(|x| x["id"] == "kb:k_fs").unwrap();
    assert_eq!(fs_kb["source_kind"], "feishu");
    assert_eq!(fs_kb["related_to_me"], false);

    // kind=kb 仅返回知识库动态
    let kb_only = team_activity(
        State(h.clone()),
        alice,
        Query(ActivityQuery {
            view: None,
            project_id: Some("p1".into()),
            limit: Some(20),
            scope: Some("all".into()),
            kind: Some("kb".into()),
        }),
    )
    .await
    .unwrap()
    .0;
    let kb_list = kb_only["activity"].as_array().unwrap();
    assert_eq!(kb_list.len(), 2);
    assert!(kb_list.iter().all(|x| x["kind"] == "kb"));
}

#[tokio::test]
async fn claimed_capsule_cancel_enforces_claimer_reporter_admin_only_and_audits() {
    let h = hub();
    let auth = |tok: &str| {
        let mut hm = HeaderMap::new();
        hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        hm
    };
    let (admin, reporter, claimer, maintainer, outsider) = {
        let db = h.db();
        db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','h','admin',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_rep','rep','提单人','h','member',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_clm','clm','认领人','h','member',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_mnt','mnt','项目维护者','h','member',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_out','out','无关成员','h','member',0,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at)
             VALUES ('p1','主项目','main-app','team','u_admin',100,100)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('p1','u_mnt','maintainer',100)", []).unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
             VALUES ('u_rep','ou_rep_1','提单人飞书',100,100)",
            [],
        )
        .unwrap();
        (
            auth(&h.issue_token(&db, "u_admin", None).unwrap()),
            auth(&h.issue_token(&db, "u_rep", None).unwrap()),
            auth(&h.issue_token(&db, "u_clm", None).unwrap()),
            auth(&h.issue_token(&db, "u_mnt", None).unwrap()),
            auth(&h.issue_token(&db, "u_out", None).unwrap()),
        )
    };

    // 1. 提单人发起池胶囊，认领人认领为 accepted
    let created = create_capsule(
        State(h.clone()),
        reporter.clone(),
        Json(serde_json::from_value(json!({"project_id": "p1", "title": "已认领敏感胶囊 1"})).unwrap()),
    )
    .await
    .unwrap();
    let cap1 = created["capsule"]["id"].as_str().unwrap().to_string();
    let _ = claim_capsule(State(h.clone()), claimer.clone(), Path(cap1.clone())).await.unwrap();

    // get_capsule 返回 can_cancel=true 给认领人与提单人
    let det_clm = get_capsule(State(h.clone()), claimer.clone(), Path(cap1.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert_eq!(det_clm["capsule"]["can_cancel"], true);
    let det_rep = get_capsule(State(h.clone()), reporter.clone(), Path(cap1.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
    assert_eq!(det_rep["capsule"]["can_cancel"], true);

    // 无关成员尝试取消 -> 403 且写入 capsule.cancel_denied 审计日志
    let err_out = cancel_capsule(State(h.clone()), outsider.clone(), Path(cap1.clone()), None).await.unwrap_err();
    assert_eq!(err_out.0, StatusCode::FORBIDDEN);

    // 普通项目维护者（非管理员、非认领人、非提单人）尝试取消 -> 403 且写入 capsule.cancel_denied 审计日志
    let err_mnt = cancel_capsule(State(h.clone()), maintainer.clone(), Path(cap1.clone()), None).await.unwrap_err();
    assert_eq!(err_mnt.0, StatusCode::FORBIDDEN);

    // 尝试借道 /status 传 status="cancelled" 绕过 -> 同样 403 且记入审计
    let err_bypass = capsule_status(
        State(h.clone()),
        maintainer.clone(),
        Path(cap1.clone()),
        Json(StatusReq { status: "cancelled".into(), note: None }),
    )
    .await
    .unwrap_err();
    assert_eq!(err_bypass.0, StatusCode::FORBIDDEN);

    let denied_cnt: i64 = h
        .db()
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel_denied' AND target_id=?1",
            [&cap1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(denied_cnt, 3);

    // 认领人取消 -> 200 OK，状态变 cancelled，审计记录 role_label="认领人"
    let ok_clm = cancel_capsule(
        State(h.clone()),
        claimer.clone(),
        Path(cap1.clone()),
        Some(Json(CancelCapsuleReq { reason: Some("方案变更".into()) })),
    )
    .await
    .unwrap();
    assert_eq!(ok_clm["capsule"]["status"], "cancelled");
    assert_eq!(ok_clm["capsule"]["can_cancel"], false);

    // 2. 飞书源提单（from_user='feishu-sync', reporter_open_id='ou_rep_1'）被认领后，已绑定飞书的原提单人可取消
    let cap2 = new_id();
    {
        let db = h.db();
        db.execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_meta_json,reporter_open_id,claimed_at,created_at,updated_at)
             VALUES (?1,902,'feishu-sync','u_clm','飞书提单被认领','','p1','accepted','feishu_record',?2,'ou_rep_1',200,100,200)",
            params![&cap2, json!({"reporter_open_id": "ou_rep_1"}).to_string()],
        )
        .unwrap();
    }
    let ok_rep = cancel_capsule(State(h.clone()), reporter.clone(), Path(cap2.clone()), None).await.unwrap();
    assert_eq!(ok_rep["capsule"]["status"], "cancelled");

    // 3. 团队管理员可取消他人已认领胶囊并写入审计
    let c3 = create_capsule(
        State(h.clone()),
        reporter.clone(),
        Json(serde_json::from_value(json!({"project_id": "p1", "title": "已认领敏感胶囊 3"})).unwrap()),
    )
    .await
    .unwrap();
    let cap3 = c3["capsule"]["id"].as_str().unwrap().to_string();
    let _ = claim_capsule(State(h.clone()), claimer.clone(), Path(cap3.clone())).await.unwrap();
    let ok_adm = cancel_capsule(State(h.clone()), admin.clone(), Path(cap3.clone()), None).await.unwrap();
    assert_eq!(ok_adm["capsule"]["status"], "cancelled");

    let ok_cnt: i64 = h
        .db()
        .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok_cnt, 3);
}

#[tokio::test]
async fn admin_reset_member_password_respects_roles_invalidates_tokens_and_clears_lockout() {
    let h = hub();
    let owner_h = seed(&h, "boss", "admin");
    owner::set_owner(&h.db(), "boss").unwrap();
    let admin_h = seed(&h, "amy", "admin");
    let admin2_h = seed(&h, "ben", "admin");
    let member_h = seed(&h, "cat", "member");
    let peer: SocketAddr = "127.0.0.1:45678".parse().unwrap();

    // 给 cat 写入真实旧密码并触发 6 次失败锁定
    let old_hash = hash_password("oldpass123").unwrap();
    h.db().execute("UPDATE users SET password_hash=?1 WHERE id='cat'", [&old_hash]).unwrap();
    for _ in 0..6 {
        let _ = login(
            State(h.clone()),
            axum::extract::ConnectInfo(peer),
            Json(LoginReq { username: "cat".into(), password: "wrong".into(), device: None }),
        )
        .await;
    }
    assert_eq!(
        login(
            State(h.clone()),
            axum::extract::ConnectInfo(peer),
            Json(LoginReq { username: "cat".into(), password: "oldpass123".into(), device: None }),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );

    // 权限护栏：普通成员 403；管理员不能重置自己(400)、另一管理员(403)或超管(403)
    assert_eq!(
        admin_reset_member_password(State(h.clone()), member_h.clone(), Path("ben".into()), None).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("amy".into()), None).await.unwrap_err().0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("ben".into()), None).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("boss".into()), None).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );

    // 管理员成功重置普通成员密码：返回临时密码、吊销旧令牌、解除登录锁定、写审计且审计不含明文密码
    let res = admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("cat".into()), None)
        .await
        .unwrap()
        .0;
    let temp_pw = res["temporary_password"].as_str().unwrap().to_string();
    assert_eq!(temp_pw.len(), 19);
    assert_eq!(me(State(h.clone()), member_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
    let logged_in = login(
        State(h.clone()),
        axum::extract::ConnectInfo(peer),
        Json(LoginReq { username: "cat".into(), password: temp_pw.clone(), device: Some("dev-1".into()) }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(logged_in["user"]["username"], "cat");
    let audit_detail: String = h
        .db()
        .query_row("SELECT detail_json FROM audit_logs WHERE action='member.reset_password' AND target_id='cat'", [], |r| r.get(0))
        .unwrap();
    assert!(!audit_detail.contains(&temp_pw), "审计日志绝不能记录密码明文");

    // 超级管理员可以重置其他管理员密码，但不能重置停用账号
    let res_ben = admin_reset_member_password(State(h.clone()), owner_h.clone(), Path("ben".into()), None)
        .await
        .unwrap()
        .0;
    assert!(res_ben["temporary_password"].as_str().unwrap().len() >= 16);
    assert_eq!(me(State(h.clone()), admin2_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);

    h.db().execute("INSERT INTO disabled_users VALUES ('cat')", []).unwrap();
    assert_eq!(
        admin_reset_member_password(State(h.clone()), admin_h, Path("cat".into()), None).await.unwrap_err().0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn change_own_password_and_cli_reset_work_end_to_end() {
    let h = hub();
    let owner_h = seed(&h, "boss", "admin");
    owner::set_owner(&h.db(), "boss").unwrap();
    let init_hash = hash_password("initialPass1").unwrap();
    h.db().execute("UPDATE users SET password_hash=?1 WHERE id='boss'", [&init_hash]).unwrap();
    let peer: SocketAddr = "127.0.0.1:45679".parse().unwrap();

    // 给 boss 签发第二个设备令牌，验证改密后保留当前令牌、吊销其他设备令牌
    let other_tok = h.issue_token(&h.db(), "boss", Some("other-device")).unwrap();
    let mut other_h = HeaderMap::new();
    other_h.insert(axum::http::header::AUTHORIZATION, format!("Bearer {other_tok}").parse().unwrap());

    // 当前密码错误 -> 403；过短/相同 -> 400
    assert_eq!(
        change_own_password(
            State(h.clone()),
            owner_h.clone(),
            Json(ChangePasswordReq { current_password: "wrong".into(), new_password: "newPass222".into() }),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        change_own_password(
            State(h.clone()),
            owner_h.clone(),
            Json(ChangePasswordReq { current_password: "initialPass1".into(), new_password: "123".into() }),
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::BAD_REQUEST
    );

    // 正确修改密码：保留当前设备会话、吊销其他设备、新密码可登录、记录审计
    let ok = change_own_password(
        State(h.clone()),
        owner_h.clone(),
        Json(ChangePasswordReq { current_password: "initialPass1".into(), new_password: "newPass222".into() }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(ok["ok"], true);
    assert!(me(State(h.clone()), owner_h.clone()).await.is_ok());
    assert_eq!(me(State(h.clone()), other_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
    assert!(
        login(
            State(h.clone()),
            axum::extract::ConnectInfo(peer),
            Json(LoginReq { username: "boss".into(), password: "newPass222".into(), device: None }),
        )
        .await
        .is_ok()
    );
    let chg_cnt: i64 = h
        .db()
        .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='member.change_password' AND target_id='boss'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(chg_cnt, 1);

    // 服务器 CLI 应急重置超管密码：吊销全部令牌、返回一次性临时密码、记录审计
    let (display, cli_pw) = reset_password_from_cli(&h, "boss").unwrap();
    assert_eq!(display, "boss");
    assert_eq!(me(State(h.clone()), owner_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
    assert!(
        login(
            State(h.clone()),
            axum::extract::ConnectInfo(peer),
            Json(LoginReq { username: "boss".into(), password: cli_pw, device: None }),
        )
        .await
        .is_ok()
    );
    let cli_cnt: i64 = h
        .db()
        .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='member.cli_reset_password' AND target_id='boss'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cli_cnt, 1);
}

async fn claim(h: &Hub, code: &str) -> ApiResult {
    let body = serde_json::from_value(json!({"device":"laptop","code":code})).unwrap();
    pairing::redeem(State(h.clone()), Json(body)).await
}

#[tokio::test]
async fn pairing_is_one_time_scoped_and_revocable() {
    let h = hub();
    let first = seed(&h, "alice", "admin");
    let other = seed(&h, "bob", "member");
    let code = pairing::issue(State(h.clone()), first.clone()).await.unwrap().0;
    let key = code["code"].as_str().unwrap();
    assert!(claim(&hub(), key).await.is_err());
    let result = claim(&h, key).await.unwrap().0;
    assert_eq!(result["user"]["id"], "alice");
    assert!(claim(&h, key).await.is_err());
    let paired = headers(result["token"].as_str().unwrap());
    assert!(h.auth(&paired).is_ok());
    let pending = pairing::issue(State(h.clone()), paired.clone()).await.unwrap().0;
    let list = pairing::sessions(State(h.clone()), first.clone()).await.unwrap().0;
    let devices = list["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    let id = |current: bool| devices.iter().find(|d| d["current"] == current).unwrap()["id"].as_str().unwrap().to_owned();
    assert!(pairing::revoke(State(h.clone()), other, Path(id(false))).await.is_err());
    assert!(pairing::revoke(State(h.clone()), first.clone(), Path(id(true))).await.is_err());
    let _ = pairing::revoke(State(h.clone()), first.clone(), Path(id(false))).await.unwrap();
    assert!(h.auth(&first).is_ok());
    assert!(h.auth(&paired).is_err());
    assert!(claim(&h, pending["code"].as_str().unwrap()).await.is_err());
}

#[tokio::test]
async fn pairing_personal_setup_recovery_expiry_and_cancel() {
    let h = hub();
    let req = serde_json::from_value(json!({"username":"owner","personal":true})).unwrap();
    let result = create_user(&h, &req, true).unwrap().0;
    assert_eq!(result["personal"], json!(true));
    let auth = headers(result["token"].as_str().unwrap());
    assert!(pairing::personal(&h.db()).unwrap());
    let health = health_payload(&h, None).unwrap();
    assert_eq!(health["personal"], json!(true));
    let team_meta = projects::get_team_meta(State(h.clone()), auth.clone()).await.unwrap().0;
    assert_eq!(team_meta["personal"], json!(true));
    let invite = serde_json::from_value(json!({"role":"member","max_uses":1,"ttl_hours":24})).unwrap();
    assert!(create_invite(State(h.clone()), auth.clone(), Json(invite)).await.is_err());
    let old = pairing::from_cli(&h,"owner").unwrap();
    let next = pairing::from_cli(&h,"owner").unwrap();
    assert!(claim(&h,&old).await.is_err());
    h.db().execute("UPDATE pairing_codes SET expires_at=?1",[now_ms()]).unwrap();
    assert!(claim(&h,&next).await.is_err());
    let cancelled = pairing::from_cli(&h,"owner").unwrap();
    let _ = pairing::cancel(State(h.clone()), auth).await.unwrap();
    assert!(claim(&h,&cancelled).await.is_err());
    let valid = pairing::from_cli(&h,"owner").unwrap();
    let paired = claim(&h,&valid).await.unwrap().0;
    assert_eq!(paired["personal"], json!(true));
}
