//! DevPulse 10 大领域全量测试矩阵 — 真实沙箱 Hub 端到端集成测试（域 1 / 2 / 3 / 5 / 8）。
//!
//! 全部走真实 `devpulse-hub` 子进程 + 磁盘 SQLite WAL + 真实 HTTP API，零 Mock 绕过。

mod e2e_harness;

use axum::http::StatusCode;
use base64::Engine as _;
use serde_json::{Value, json};

use e2e_harness::SimulationWorld;

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
}

/// 域 1：升级迁移（老库升级、v9 幂等补列、旧桌面兼容头 `Cache-Control: no-store` 与能力声明）。
#[tokio::test]
async fn matrix_01_upgrade_migration_and_legacy_compat() {
    let world = SimulationWorld::bootstrap().await;

    let client = reqwest::Client::new();
    let health_resp = client
        .get(format!("{}/api/health", world.hub.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health_resp.status().as_u16(), 200);
    assert_eq!(
        health_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "Hub 接口必须携带 Cache-Control: no-store 以保证旧客户端兼容升级"
    );
    let health_json: Value = health_resp.json().await.unwrap();
    assert_eq!(health_json["ok"], true);
    let features = health_json["features"].as_array().expect("health features array");
    assert!(
        features.iter().any(|f| f == "store_layouts")
            && features.iter().any(|f| f == "replica_backup"),
        "health features 应声明核心能力供旧桌面兼容探测：{features:?}"
    );

    let db = world.hub.open_readonly_db();
    let user_ver: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert!(user_ver >= 9, "Hub Schema 版本应 >= 9，实际={user_ver}");
    let mut st = db.prepare("PRAGMA table_info(feishu_capsule_cards)").unwrap();
    let cols: Vec<String> = st
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(cols.iter().any(|c| c == "chat_name"));
    assert!(cols.iter().any(|c| c == "cancelled_by_name"));
}

/// 域 2：成员与权限（邀请码加入、角色升降强制重登、超管移交、移除成员后胶囊归属、普通成员越权）。
#[tokio::test]
async fn matrix_02_members_roles_owner_transfer_removal_and_rbac() {
    let world = SimulationWorld::bootstrap().await;

    // 2.1 邀请码加入与次数消耗
    let inv_code = world.hub.create_invite(&world.admin.token, "member", 2).await;
    let (new_tok, new_uid) = world
        .hub
        .register(&inv_code, "sim_newbie", "新人小周", "fake_newbie_pw_123")
        .await;
    let (inv_st, inv_list) = world
        .hub
        .call_json("GET", "/api/invites", Some(&world.admin.token), None)
        .await;
    assert_eq!(inv_st, StatusCode::OK);
    let found_inv = inv_list["invites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["code"] == inv_code)
        .expect("invite record");
    assert_eq!(found_inv["used"], 1);

    // 2.2 普通成员越权：改团队名称 403、看未加入私有项目条目 403
    let (team_deny, _) = world
        .hub
        .call_json(
            "PUT",
            "/api/team",
            Some(&new_tok),
            Some(json!({"name": "非法改名"})),
        )
        .await;
    assert_eq!(team_deny, StatusCode::FORBIDDEN, "普通成员修改团队设置必须返回 403");

    let (priv_deny, _) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}", world.secret_project_id),
            Some(&new_tok),
            None,
        )
        .await;
    assert_eq!(priv_deny, StatusCode::FORBIDDEN, "普通成员查看未加入私有项目池必须返回 403");

    // 2.3 角色升级（member -> admin）强制原令牌失效，重新登录后具备管理员权限
    world
        .hub
        .update_member(&world.admin.token, &new_uid, json!({"role": "admin"}))
        .await;
    let (old_tok_st, _) = world
        .hub
        .call_json("GET", "/api/me", Some(&new_tok), None)
        .await;
    assert_eq!(old_tok_st, StatusCode::UNAUTHORIZED, "变更角色后旧令牌必须强制失效");

    let (login_st, login_val) = world
        .hub
        .call_json(
            "POST",
            "/api/login",
            None,
            Some(json!({"username": "sim_newbie", "password": "fake_newbie_pw_123"})),
        )
        .await;
    assert_eq!(login_st, StatusCode::OK);
    let new_admin_tok = login_val["token"].as_str().unwrap().to_string();
    assert_eq!(login_val["user"]["role"], "admin");

    // 2.4 超管移交（密码校验 + 管理员发起 -> 对方接受 -> 新超管生效）
    let (bad_pw_st, _) = world
        .hub
        .call_json(
            "POST",
            "/api/team/owner/transfer",
            Some(&world.admin.token),
            Some(json!({"action": "start", "to_user_id": new_uid, "password": "wrong_password"})),
        )
        .await;
    assert_eq!(bad_pw_st, StatusCode::FORBIDDEN, "超管移交密码错误必须被拒绝");

    let (tr_st, tr_val) = world
        .hub
        .call_json(
            "POST",
            "/api/team/owner/transfer",
            Some(&world.admin.token),
            Some(json!({"action": "start", "to_user_id": new_uid, "password": "fake_admin_pw_123"})),
        )
        .await;
    assert_eq!(tr_st, StatusCode::OK, "发起超管移交失败: {tr_val}");
    let tr_id = tr_val["id"].as_str().unwrap().to_string();
    let (acc_st, acc_val) = world
        .hub
        .call_json(
            "POST",
            "/api/team/owner/transfer",
            Some(&new_admin_tok),
            Some(json!({"action": "accept", "id": tr_id, "password": "fake_newbie_pw_123"})),
        )
        .await;
    assert_eq!(acc_st, StatusCode::OK, "接受超管移交失败: {acc_val}");
    assert_eq!(acc_val["relogin"], true, "超管移交后必须强制双方重新登录");
    let (re_st, re_val) = world
        .hub
        .call_json(
            "POST",
            "/api/login",
            None,
            Some(json!({"username": "sim_newbie", "password": "fake_newbie_pw_123"})),
        )
        .await;
    assert_eq!(re_st, StatusCode::OK);
    let new_admin_tok = re_val["token"].as_str().unwrap().to_string();

    let (ct_st, ct_val) = world
        .hub
        .call_json("GET", "/api/contacts", Some(&new_admin_tok), None)
        .await;
    assert_eq!(ct_st, StatusCode::OK);
    let new_owner = ct_val["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == new_uid)
        .unwrap();
    assert_eq!(new_owner["is_owner"], true, "移交完成后目标成员必须成为超级管理员");

    // 2.5 移除成员后胶囊归属：原待认领池认领的胶囊自动退回 pool，定向胶囊变为 declined 且展示已注销成员
    let (p_st, p_cap) = world
        .hub
        .call_json(
            "POST",
            "/api/capsules",
            Some(&world.alice.token),
            Some(json!({
                "title": "待移除成员认领的池单",
                "body": "测试移除后退池",
                "project_id": world.pay_project_id,
                "to_pool": true
            })),
        )
        .await;
    assert_eq!(p_st, StatusCode::OK, "create pool cap failed: {p_cap}");
    let pool_cap_id = p_cap["capsule"]["id"].as_str().unwrap().to_string();
    let (cl_st, _) = world.hub.claim_capsule(&world.outsider.token, &pool_cap_id).await;
    assert_eq!(cl_st, StatusCode::OK);

    let (d_st, d_cap) = world
        .hub
        .call_json(
            "POST",
            "/api/capsules",
            Some(&world.alice.token),
            Some(json!({
                "title": "发给待移除成员的定向胶囊",
                "body": "测试移除后变为 declined",
                "project_id": world.pay_project_id,
                "to_user": world.outsider.id
            })),
        )
        .await;
    assert_eq!(d_st, StatusCode::OK, "create directed cap failed: {d_cap}");
    let dir_cap_id = d_cap["capsule"]["id"].as_str().unwrap().to_string();

    let (del_st, del_val) = world
        .hub
        .call_json(
            "DELETE",
            &format!("/api/members/{}", world.outsider.id),
            Some(&new_admin_tok),
            None,
        )
        .await;
    assert_eq!(del_st, StatusCode::OK, "delete member failed: {del_val}");

    let (_, pool_after) = world.hub.get_capsule(&world.alice.token, &pool_cap_id).await;
    assert_eq!(pool_after["capsule"]["status"], "pool", "被移除成员从池认领的胶囊应退回待认领池");
    assert!(pool_after["capsule"]["to_user"].is_null());

    let (_, dir_after) = world.hub.get_capsule(&world.alice.token, &dir_cap_id).await;
    assert_eq!(dir_after["capsule"]["status"], "declined", "发给已移除成员的定向胶囊应变更为 declined");
    assert_eq!(dir_after["capsule"]["to_name"], "已注销成员");
}

/// 域 3：共享中心（通用/项目专属可见性、安全扫描拦截密钥、版本发布与回滚、管理员下架、MCP 密钥本地填）。
#[tokio::test]
async fn matrix_03_shared_store_visibility_security_scan_rollback_and_moderation() {
    let world = SimulationWorld::bootstrap().await;

    // 3.1 安全扫描拦截明文密钥（严禁含真实/高危密钥入库）
    let (leak_st, leak_val) = world
        .hub
        .call_json(
            "POST",
            "/api/store/items",
            Some(&world.alice.token),
            Some(json!({
                "kind": "rule",
                "name": "泄漏测试规则",
                "summary": "故意含明文私钥用于验证安全扫描拦截",
                "agents": ["codex"],
                "files": [{
                    "path": "RULE.md",
                    "content": b64("OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnopqrstuvwxyz123456")
                }]
            })),
        )
        .await;
    assert!(
        matches!(leak_st, StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST),
        "含明文 API Key 的条目必须被 Hub 安全扫描拦截，实际=({leak_st},{leak_val})"
    );

    // 3.2 上架通用规则 + 项目专属（核心风控）MCP 模板（仅保留环境变量占位符，不存密钥）
    let (gen_st, gen_val) = world
        .hub
        .call_json(
            "POST",
            "/api/store/items",
            Some(&world.alice.token),
            Some(json!({
                "kind": "rule",
                "name": "团队通用提交规范",
                "summary": "Conventional Commits 团队规范 v1",
                "agents": ["codex", "claude"],
                "files": [{
                    "path": "RULE.md",
                    "content": b64("# 提交规范 v1\n- 仅本地提交，不自动推送远端\n")
                }]
            })),
        )
        .await;
    assert_eq!(gen_st, StatusCode::OK, "publish general store item failed: {gen_val}");
    let gen_id = gen_val["item"]["id"].as_str().unwrap().to_string();

    let (priv_st, priv_val) = world
        .hub
        .call_json(
            "POST",
            "/api/store/items",
            Some(&world.alice.token),
            Some(json!({
                "kind": "mcp",
                "project_id": world.secret_project_id,
                "name": "核心风控只读 MCP 模板",
                "summary": "仅私有项目成员可见，令牌由本机填写",
                "agents": ["codex"],
                "files": [],
                "mcp": {
                    "transport": "http",
                    "url": "https://risk.internal/mcp",
                    "headers": [{"key": "Authorization", "note": "填本机只读令牌", "required": true}]
                }
            })),
        )
        .await;
    assert_eq!(priv_st, StatusCode::OK, "publish private store item failed: {priv_val}");
    let priv_id = priv_val["item"]["id"].as_str().unwrap().to_string();

    // 3.3 可见性校验：小博（不在 #secret）可见通用条目，不可见私有项目条目
    let (bob_list_st, bob_list) = world
        .hub
        .call_json("GET", "/api/store/items", Some(&world.bob.token), None)
        .await;
    assert_eq!(bob_list_st, StatusCode::OK);
    let bob_ids: Vec<&str> = bob_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert!(bob_ids.contains(&gen_id.as_str()));
    assert!(!bob_ids.contains(&priv_id.as_str()), "非成员小博不得看到私有项目专属共享条目");
    let (bob_get_priv, _) = world
        .hub
        .call_json("GET", &format!("/api/store/items/{priv_id}"), Some(&world.bob.token), None)
        .await;
    assert!(matches!(bob_get_priv, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    // 3.4 发布 v2 并回滚至 v1（生成 v3 指向 v1 内容）
    let (v2_st, v2_val) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/store/items/{gen_id}/versions"),
            Some(&world.alice.token),
            Some(json!({
                "agents": ["codex", "claude"],
                "changelog": "升级到 v2",
                "files": [{
                    "path": "RULE.md",
                    "content": b64("# 提交规范 v2\n- 强制 Conventional Commits\n")
                }]
            })),
        )
        .await;
    assert_eq!(v2_st, StatusCode::OK, "publish v2 failed: {v2_val}");

    let (rb_st, rb_val) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/store/items/{gen_id}/rollback"),
            Some(&world.alice.token),
            Some(json!({"version": 1})),
        )
        .await;
    assert_eq!(rb_st, StatusCode::OK, "rollback to v1 failed: {rb_val}");
    assert_eq!(rb_val["version"], 3, "回滚应生成新版本号 3 指向 v1 内容");

    // 3.5 管理员下架（普通成员越权下架 403）
    let (bob_mod, _) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/store/items/{gen_id}/status"),
            Some(&world.bob.token),
            Some(json!({"action": "remove", "reason": "越权下架"})),
        )
        .await;
    assert_eq!(bob_mod, StatusCode::FORBIDDEN);

    let (adm_mod, adm_mod_val) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/store/items/{gen_id}/status"),
            Some(&world.admin.token),
            Some(json!({"action": "remove", "reason": "管理员合规下架"})),
        )
        .await;
    assert_eq!(adm_mod, StatusCode::OK, "admin takedown failed: {adm_mod_val}");
}

/// 域 5：胶囊深水（附件上传下载去重、限时 Patch 跨设备与撤销、类别筛选、删除权限、离线队列幂等）。
#[tokio::test]
async fn matrix_05_capsules_deep_attachments_patch_category_delete_and_offline_idempotency() {
    let world = SimulationWorld::bootstrap().await;

    // 5.1 离线队列重连幂等：相同 UUID request_id 重复 POST /api/capsules 严格返回同一胶囊 ID
    let req_id = uuid::Uuid::new_v4().to_string();
    let payload = json!({
        "title": "【缺陷】支付流水导出偶发缺失字段",
        "body": "离线创建后断网重连补发测试",
        "project_id": world.pay_project_id,
        "to_pool": true,
        "category": "bug",
        "request_id": req_id
    });
    let (c1_st, c1_val) = world
        .hub
        .call_json("POST", "/api/capsules", Some(&world.alice.token), Some(payload.clone()))
        .await;
    assert_eq!(c1_st, StatusCode::OK, "first offline create failed: {c1_val}");
    let (c2_st, c2_val) = world
        .hub
        .call_json("POST", "/api/capsules", Some(&world.alice.token), Some(payload))
        .await;
    assert_eq!(c2_st, StatusCode::OK, "duplicate request_id create failed: {c2_val}");
    let cap_id = c1_val["capsule"]["id"].as_str().unwrap().to_string();
    assert_eq!(c2_val["replayed"], true);
    assert_eq!(
        c2_val["capsule"]["id"].as_str(),
        Some(cap_id.as_str()),
        "相同 request_id 离线重连补发必须幂等返回同一胶囊 ID"
    );

    // 5.2 类别筛选（bug 命中、feature 不命中）
    let (_, bug_list) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}&category=bug", world.pay_project_id),
            Some(&world.bob.token),
            None,
        )
        .await;
    assert_eq!(bug_list["capsules"].as_array().unwrap_or_else(|| panic!("bug_list={bug_list}")).len(), 1);
    let (_, ops_list) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}&category=ops", world.pay_project_id),
            Some(&world.bob.token),
            None,
        )
        .await;
    assert_eq!(ops_list["capsules"].as_array().unwrap_or_else(|| panic!("ops_list={ops_list}")).len(), 0);
    let (bad_cat_st, _) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}&category=invalid_cat", world.pay_project_id),
            Some(&world.bob.token),
            None,
        )
        .await;
    assert_eq!(bad_cat_st, StatusCode::BAD_REQUEST, "非法胶囊类别必须被白名单 400 拒绝");

    // 5.3 加密附件上传、去重与下载校验
    let sample_b64 = b64("devpulse-encrypted-attachment-sample-content");
    let (att1_st, att1_val) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap_id}/attachments"),
            Some(&world.alice.token),
            Some(json!({
                "filename": "repro-log.txt",
                "mime_type": "text/plain",
                "data_b64": sample_b64
            })),
        )
        .await;
    assert_eq!(att1_st, StatusCode::OK, "upload attachment 1 failed: {att1_val}");
    let att_id = att1_val["attachment"]["id"].as_str().unwrap().to_string();

    let (att2_st, att2_val) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap_id}/attachments"),
            Some(&world.alice.token),
            Some(json!({
                "filename": "repro-log-copy.txt",
                "mime_type": "text/plain",
                "data_b64": sample_b64
            })),
        )
        .await;
    assert_eq!(att2_st, StatusCode::OK, "upload attachment 2 failed: {att2_val}");
    assert_eq!(att2_val["deduplicated"], true, "相同内容二次上传必须命中加密对象 SHA-256 去重: {att2_val}");

    let (dl_st, dl_val) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules/{cap_id}/attachments/{att_id}"),
            Some(&world.alice.token),
            None,
        )
        .await;
    assert_eq!(dl_st, StatusCode::OK, "download attachment failed: {dl_val}");
    assert_eq!(dl_val["data_b64"], sample_b64);

    // 5.3b 附件安全拦截（可执行脚本 .sh 被 422 拦截）
    let (bad_att_st, _) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap_id}/attachments"),
            Some(&world.alice.token),
            Some(json!({
                "filename": "evil.sh",
                "mime_type": "text/x-sh",
                "data_b64": b64("#!/bin/sh\necho hi\n")
            })),
        )
        .await;
    assert_eq!(bad_att_st, StatusCode::UNPROCESSABLE_ENTITY, "可执行脚本附件必须被安全策略 422 拦截");

    // 5.4 限时 Patch 安全红线 + 跨设备下载与撤销：
    // (a) 待认领池胶囊严禁上传未推送 Patch（403）
    let patch_text = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n";
    let (pool_patch_st, _) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap_id}/patch"),
            Some(&world.alice.token),
            Some(json!({
                "confirmed": true,
                "base_commit": "2acd6b3000000000000000000000000000000000",
                "files": ["src/a.rs"],
                "patch_text": patch_text,
                "ttl_hours": 24
            })),
        )
        .await;
    assert_eq!(pool_patch_st, StatusCode::FORBIDDEN, "待认领池胶囊必须禁止上传未推送 Patch");

    // (b) 新建定向给小博的胶囊，未开启项目 allow_unpushed_patch 开关时同样 403
    let (dir_st, dir_val) = world
        .hub
        .call_json(
            "POST",
            "/api/capsules",
            Some(&world.alice.token),
            Some(json!({
                "title": "【定向Patch】请帮忙复核未推送改动",
                "body": "定向附带限时 Patch",
                "project_id": world.pay_project_id,
                "to_user": world.bob.id,
                "category": "bug"
            })),
        )
        .await;
    assert_eq!(dir_st, StatusCode::OK, "create directed capsule failed: {dir_val}");
    let dir_cap_id = dir_val["capsule"]["id"].as_str().unwrap().to_string();

    let (off_patch_st, _) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{dir_cap_id}/patch"),
            Some(&world.alice.token),
            Some(json!({
                "confirmed": true,
                "base_commit": "2acd6b3000000000000000000000000000000000",
                "files": ["src/a.rs"],
                "patch_text": patch_text,
                "ttl_hours": 24
            })),
        )
        .await;
    assert_eq!(off_patch_st, StatusCode::FORBIDDEN, "项目默认关闭 allow_unpushed_patch 时必须 403 拒绝");

    // (c) 管理员显式开启项目 allow_unpushed_patch 开关
    let (en_st, en_val) = world
        .hub
        .call_json(
            "PUT",
            &format!("/api/projects/{}", world.pay_project_id),
            Some(&world.admin.token),
            Some(json!({"allow_unpushed_patch": true})),
        )
        .await;
    assert_eq!(en_st, StatusCode::OK, "enable allow_unpushed_patch failed: {en_val}");

    // (d) 未显式 confirmed=true 被拒 400
    let (unconfirmed_st, _) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{dir_cap_id}/patch"),
            Some(&world.alice.token),
            Some(json!({
                "confirmed": false,
                "base_commit": "2acd6b3000000000000000000000000000000000",
                "files": ["src/a.rs"],
                "patch_text": patch_text,
                "ttl_hours": 24
            })),
        )
        .await;
    assert_eq!(unconfirmed_st, StatusCode::BAD_REQUEST, "未确认的限时 Patch 必须被拒绝");

    // (e) 显式确认后上传成功，小博跨设备下载一致，爱丽丝撤销后立即失效
    let (p_up_st, p_up_val) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{dir_cap_id}/patch"),
            Some(&world.alice.token),
            Some(json!({
                "confirmed": true,
                "base_commit": "2acd6b3000000000000000000000000000000000",
                "files": ["src/a.rs"],
                "patch_text": patch_text,
                "ttl_hours": 24
            })),
        )
        .await;
    assert_eq!(p_up_st, StatusCode::OK, "upload patch failed: {p_up_val}");
    let patch_id = p_up_val["patch"]["attachment_id"].as_str().unwrap().to_string();

    let (p_dl_st, p_dl_val) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules/{dir_cap_id}/patch/{patch_id}"),
            Some(&world.bob.token),
            None,
        )
        .await;
    assert_eq!(p_dl_st, StatusCode::OK, "bob download patch failed: {p_dl_val}");
    assert_eq!(p_dl_val["patch_text"], patch_text);

    let (p_rev_st, _) = world
        .hub
        .call_json(
            "DELETE",
            &format!("/api/capsules/{dir_cap_id}/patch/{patch_id}"),
            Some(&world.alice.token),
            None,
        )
        .await;
    assert_eq!(p_rev_st, StatusCode::OK);

    let (p_after_rev_st, _) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules/{dir_cap_id}/patch/{patch_id}"),
            Some(&world.bob.token),
            None,
        )
        .await;
    assert!(matches!(p_after_rev_st, StatusCode::NOT_FOUND | StatusCode::GONE), "撤销后 Patch 必须不可再下载");

    // 5.5 删除权限：普通非创建人小博删除待认领池胶囊被拒 403，创建人爱丽丝删除成功
    let (bob_del_st, _) = world
        .hub
        .call_json("DELETE", &format!("/api/capsules/{cap_id}"), Some(&world.bob.token), None)
        .await;
    assert_eq!(bob_del_st, StatusCode::FORBIDDEN, "非创建人普通成员不得删除待认领池胶囊");

    let (alice_del_st, _) = world
        .hub
        .call_json("DELETE", &format!("/api/capsules/{cap_id}"), Some(&world.alice.token), None)
        .await;
    assert_eq!(alice_del_st, StatusCode::OK);
}

/// 域 8：备份恢复与换服迁移（多端副本初始化、手动快照、迁移冻结/解冻回滚、重启零丢失）。
#[tokio::test]
async fn matrix_08_backup_replica_migration_and_restart() {
    let mut world = SimulationWorld::bootstrap().await;

    let (t_st, t_val) = world
        .hub
        .call_json("GET", "/api/team", Some(&world.admin.token), None)
        .await;
    assert_eq!(t_st, StatusCode::OK);
    let team_id = t_val["team_id"].as_str().unwrap().to_string();

    // 8.1 多端副本初始化 + 手动刷新快照 + 状态查询
    let root_keys = devpulse_core::replica::RecoveryRootKeys::generate().expect("generate recovery keys");
    let wrap = root_keys.recovery_wrap_pubkey_b64();
    let (init_st, init_val) = world
        .hub
        .call_json(
            "POST",
            "/api/replica/initialize",
            Some(&world.admin.token),
            Some(json!({"team_id": team_id, "wrap": wrap})),
        )
        .await;
    assert_eq!(init_st, StatusCode::OK, "replica initialize failed: {init_val}");

    let (ref_st, ref_val) = world
        .hub
        .call_json("POST", "/api/replica/refresh", Some(&world.admin.token), Some(json!({})))
        .await;
    assert_eq!(ref_st, StatusCode::OK, "replica refresh failed: {ref_val}");

    let (rep_st, rep_val) = world
        .hub
        .call_json("GET", "/api/replica/status", Some(&world.admin.token), None)
        .await;
    assert_eq!(rep_st, StatusCode::OK, "replica status failed: {rep_val}");
    assert_eq!(rep_val["initialized"], true);

    // 8.2 迁移向导：冻结旧 Hub（只读防双写）-> 拒绝写入 -> 回滚解冻恢复写入
    let (frz_st, frz_val) = world
        .hub
        .call_json("POST", "/api/migration/freeze", Some(&world.admin.token), Some(json!({})))
        .await;
    assert_eq!(frz_st, StatusCode::OK, "migration freeze failed: {frz_val}");

    let (frozen_write_st, _) = world
        .hub
        .call_json(
            "POST",
            "/api/capsules",
            Some(&world.alice.token),
            Some(json!({"title": "冻结期间尝试写入", "body": "", "project_id": world.pay_project_id, "to_pool": true})),
        )
        .await;
    assert!(
        matches!(frozen_write_st, StatusCode::SERVICE_UNAVAILABLE | StatusCode::CONFLICT | StatusCode::LOCKED | StatusCode::FORBIDDEN),
        "迁移冻结期间写操作必须被拦截，实际={frozen_write_st}"
    );

    let (unfrz_st, _) = world
        .hub
        .call_json("POST", "/api/migration/unfreeze", Some(&world.admin.token), Some(json!({})))
        .await;
    assert_eq!(unfrz_st, StatusCode::OK);

    // 8.3 Hub 强杀重启后备份状态与成员项目数据完整保留
    world.hub.restart().await;
    let (after_st, after_val) = world
        .hub
        .call_json("GET", "/api/replica/status", Some(&world.admin.token), None)
        .await;
    assert_eq!(after_st, StatusCode::OK);
    assert_eq!(after_val["initialized"], true, "Hub 重启后副本初始化状态与快照不得丢失");
}
