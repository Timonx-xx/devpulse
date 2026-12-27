//! 遗留验收项的真实 Hub 进程端到端证据：
//! 卡片三身份权限与审计、连续换人释放、云文档独立评论闭环、群提单迭代分组。

mod e2e_harness;

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};

use e2e_harness::SimulationWorld;

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while !ok() {
        assert!(tokio::time::Instant::now() < deadline, "等待超时：{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn intake(world: &SimulationWorld, key: &str, from: &str, text: &str, mentions: &[(&str, &str)]) -> String {
    let mid = format!("om_{key}");
    world
        .feishu
        .send_group_message(&format!("ev_{key}"), &mid, &world.chat_id, from, text, mentions, None)
        .await
        .expect("intake");
    world.feishu.latest_card_for_parent(&mid).expect("intake card").message_id
}

async fn click(world: &SimulationWorld, card: &str, label: &str, who: &str) -> String {
    let v = world.feishu.click_card_button(card, label, who).await.expect("click card");
    v["toast"]["type"].as_str().unwrap_or("").to_string()
}

async fn audits(world: &SimulationWorld, action: &str) -> Vec<Value> {
    let v = world.hub.list_audit(&world.admin.token, Some(action)).await;
    v["logs"].as_array().unwrap().clone()
}

async fn sync(world: &SimulationWorld, project: &str, binding: &str) {
    let (st, v) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/projects/{project}/feishu-bindings/{binding}/sync"),
            Some(&world.admin.token),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "sync failed: {v}");
}

#[tokio::test]
async fn card_permissions_three_identities_are_enforced_and_audited() {
    let world = SimulationWorld::bootstrap().await;

    // 未绑定的陌生人不能认领
    let card = intake(&world, "perm", "ou_pm_unbound", "#pay 三身份点卡权限", &[]).await;
    assert_eq!(click(&world, &card, "仅认领", "ou_stranger").await, "warning");
    assert_eq!(audits(&world, "capsule.claim_denied").await.len(), 1);

    // 爱丽丝认领后：管理员、无关成员、陌生人都不能替她启动分析
    assert_eq!(click(&world, &card, "仅认领", &world.alice.open_id).await, "success");
    for who in [&world.admin.open_id, &world.outsider.open_id, &"ou_stranger".to_string()] {
        assert_eq!(click(&world, &card, "开始只读分析", who).await, "warning", "{who}");
    }
    assert_eq!(audits(&world, "capsule.analyze_denied").await.len(), 3);

    // 无关成员与陌生人不能释放；管理员可以，并记下身份
    for who in [&world.outsider.open_id, &"ou_stranger".to_string()] {
        assert_eq!(click(&world, &card, "释放回池", who).await, "warning", "{who}");
    }
    assert_eq!(audits(&world, "capsule.release_denied").await.len(), 2);
    assert_eq!(click(&world, &card, "释放回池", &world.admin.open_id).await, "info");
    let released = audits(&world, "capsule.release").await;
    assert_eq!(released.len(), 1);
    assert_eq!(released[0]["detail"]["role_label"], "管理员");

    // 定向给小博的单：提单人（兼管理员）和无关成员都不能代为接手
    let directed = intake(
        &world,
        "perm_dir",
        "ou_admin",
        "#pay 定向给小博的单",
        &[(&world.bob.open_id, &world.bob.display_name)],
    )
    .await;
    for who in [&world.admin.open_id, &world.outsider.open_id] {
        assert_eq!(click(&world, &directed, "仅接手", who).await, "warning", "{who}");
    }
    assert_eq!(audits(&world, "capsule.accept_denied").await.len(), 2);
    assert_eq!(click(&world, &directed, "仅接手", &world.bob.open_id).await, "success");
}

#[tokio::test]
async fn release_after_two_claimers_leaves_no_previous_assignee() {
    let world = SimulationWorld::bootstrap().await;
    let card = intake(&world, "rel", "ou_pm_unbound", "#pay 连续换人释放", &[]).await;
    let rec = world.feishu.bitable_records()[0].record_id.clone();
    let field = |name: &str| world.feishu.bitable_record(&rec).unwrap().fields.get(name).cloned().unwrap_or(Value::Null);

    assert_eq!(click(&world, &card, "仅认领", &world.alice.open_id).await, "success");
    eventually("爱丽丝写入负责人", || field("负责人").to_string().contains("ou_alice")).await;

    // 认领期间同步一次，把负责人与状态带进胶囊正文
    let (_, bindings) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/projects/{}/feishu-bindings", world.pay_project_id),
            Some(&world.admin.token),
            None,
        )
        .await;
    let binding = bindings["bindings"][0]["id"].as_str().expect("binding id").to_string();
    sync(&world, &world.pay_project_id, &binding).await;

    assert_eq!(click(&world, &card, "释放回池", &world.alice.open_id).await, "info");
    let md = world.feishu.card(&card).unwrap().markdown;
    assert!(!md.contains("负责人：研发爱丽丝"), "释放后的卡片残留前认领人：{md}");
    eventually("爱丽丝释放后清空负责人", || !field("负责人").to_string().contains("ou_alice")).await;

    // 不经同步，小博接着认领再释放：不得把爱丽丝当成原负责人写回
    assert_eq!(click(&world, &card, "仅认领", &world.bob.open_id).await, "success");
    eventually("小博写入负责人", || field("负责人").to_string().contains("ou_bob")).await;
    assert_eq!(click(&world, &card, "释放回池", &world.bob.open_id).await, "info");
    eventually("小博释放后清空负责人", || !field("负责人").to_string().contains("ou_bob")).await;
    assert!(!field("负责人").to_string().contains("ou_alice"), "{}", field("负责人"));

    let pool = world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await;
    let body = pool["capsules"][0]["body"].as_str().unwrap();
    assert!(!body.contains("研发爱丽丝") && !body.contains("研发小博"), "正文残留前认领人：{body}");
}

#[tokio::test]
async fn docx_standalone_comment_closes_loop_in_original_thread() {
    let world = SimulationWorld::bootstrap().await;
    let doc = "DocxSimOpenItems01";
    world.feishu.add_drive_comment(doc, "cmt_main", "ou_pm_unbound", "导出按钮点了没反应 ", Some("ou_pm_unbound"));
    world.feishu.add_drive_comment(doc, "cmt_chat", "ou_pm_unbound", "普通讨论，不是需求", None);

    let (st, v) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/projects/{}/feishu-bindings", world.pay_project_id),
            Some(&world.admin.token),
            Some(json!({
                "doc_url": format!("https://sandbox.feishu.cn/docx/{doc}"),
                "title": "需求评审文档",
                "writeback_enabled": true,
                "poll_enabled": false
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "bind docx: {v}");
    let binding = v["binding"]["id"].as_str().unwrap().to_string();
    sync(&world, &world.pay_project_id, &binding).await;

    // 只有带 @ 的独立评论入池
    let pool = world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await;
    let caps = pool["capsules"].as_array().unwrap();
    assert_eq!(caps.len(), 1, "{pool}");
    let cap = caps[0]["id"].as_str().unwrap().to_string();

    let thread = |cid: &str| world.feishu.drive_threads(doc).into_iter().find(|t| t.0 == cid).unwrap();
    let has = |s: &str| thread("cmt_main").2.iter().any(|t| t.contains(s));

    let (st, v) = world.hub.claim_capsule(&world.alice.token, &cap).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    eventually("认领写回原线程", || has("已认领处理")).await;

    let (st, v) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap}/comments"),
            Some(&world.alice.token),
            Some(json!({"body": "已定位到导出权限判断"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    eventually("回复写回原线程", || has("已定位到导出权限判断")).await;

    let (st, v) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap}/status"),
            Some(&world.alice.token),
            Some(json!({"status": "done", "note": "导出已恢复"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    eventually("完成说明写回并标记已解决", || has("导出已恢复") && thread("cmt_main").1).await;

    // 重复同步不新增胶囊、不重复回帖，也不碰无关评论或新开全文评论
    let before = world.feishu.drive_threads(doc);
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].2.len(), 4, "原评论 + 认领 + 回复 + 完成：{before:?}");
    sync(&world, &world.pay_project_id, &binding).await;
    sync(&world, &world.pay_project_id, &binding).await;
    assert_eq!(world.feishu.drive_threads(doc), before);
    let pool = world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await;
    assert!(pool["capsules"].as_array().unwrap().is_empty(), "{pool}");
}

#[tokio::test]
async fn unbound_reporter_group_intake_fills_iteration_group() {
    let world = SimulationWorld::bootstrap().await;
    let select = |id: &str, name: &str, opts: &[&str]| {
        let options: Vec<Value> = opts.iter().map(|o| json!({"id": o, "name": o})).collect();
        json!({"field_id": id, "field_name": name, "type": 3, "property": {"options": options}})
    };
    world.feishu.register_bitable_with_fields(
        "AppIterSim",
        "tblIterSim",
        vec![
            json!({"field_id": "f1", "field_name": "需求名称", "type": 1}),
            select("f2", "状态", &["待讨论", "待处理", "开发中", "已完成"]),
            select("f3", "迭代版本", &["v1.0", "v1.1", "待排期"]),
            json!({"field_id": "f4", "field_name": "提出人", "type": 1}),
        ],
    );
    let project = world.hub.create_project(&world.admin.token, "iter", "迭代项目", "team").await;
    let binding = world
        .hub
        .create_bitable_binding(&world.admin.token, &project, "AppIterSim", "tblIterSim", "需求管理", None)
        .await;

    intake(&world, "iter_none", "ou_pm_unbound", "#iter 登录页偶发空白", &[]).await;
    intake(&world, "iter_v11", "ou_pm_unbound", "#iter v1.1 修复结算按钮", &[]).await;

    let groups = || -> Vec<Value> {
        world
            .feishu
            .bitable_records()
            .iter()
            .map(|r| r.fields.get("迭代版本").cloned().unwrap_or(Value::Null))
            .collect()
    };
    assert_eq!(groups(), [json!("待排期"), json!("v1.1")]);
    assert!(
        world.feishu.bitable_records().iter().all(|r| r.fields["提出人"].to_string().contains("产品小美")),
        "未绑定提单人的姓名必须写进原表"
    );

    for _ in 0..2 {
        sync(&world, &project, &binding).await;
    }
    assert_eq!(groups(), [json!("待排期"), json!("v1.1")], "同步后分组不得丢失");
    let pool = world.hub.list_capsules(&world.admin.token, "pool", Some(&project)).await;
    assert_eq!(pool["capsules"].as_array().unwrap().len(), 2, "重复同步不得新增胶囊");
}

/// 真机 #H-74：认领人绑定的飞书账号不返回昵称，写回响应只有 open_id，读表得到「飞书个人用户」。
#[tokio::test]
async fn claimer_without_feishu_nickname_is_written_correctly_and_not_flagged_as_misbound() {
    let world = SimulationWorld::bootstrap().await;
    // 自助解绑后改绑到一个不返回昵称的账号
    let (st, v) = world
        .hub
        .call_json("DELETE", "/api/feishu/oauth/binding", Some(&world.alice.token), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let unbind = audits(&world, "member.feishu_unbind").await;
    assert_eq!(unbind.len(), 1, "本人自助解绑必须留审计");
    assert_eq!(unbind[0]["target_id"], world.alice.id);

    let nameless = "ou_nameless_account_01";
    world.feishu.register_user(nameless, "飞书个人用户");
    let code = world.hub.pair_start(&world.alice.token).await;
    world
        .feishu
        .send_dm_message("ev_rebind", "om_rebind", nameless, &format!("绑定 {code}"))
        .await
        .expect("rebind");

    let card = intake(&world, "nick", "ou_pm_unbound", "#pay 昵称缺失认领写回", &[]).await;
    let rec = world.feishu.bitable_records()[0].record_id.clone();
    let cap = world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(click(&world, &card, "仅认领", nameless).await, "success");
    eventually("负责人写回", || {
        world.feishu.bitable_record(&rec).unwrap().fields.get("负责人") == Some(&json!([{"id": nameless}]))
    })
    .await;

    let (_, bindings) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/projects/{}/feishu-bindings", world.pay_project_id),
            Some(&world.admin.token),
            None,
        )
        .await;
    let binding = bindings["bindings"][0]["id"].as_str().unwrap().to_string();
    for round in 0..3 {
        if round > 0 {
            sync(&world, &world.pay_project_id, &binding).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let meta = loop {
            let (_, v) = world.hub.get_capsule(&world.alice.token, &cap).await;
            let m = v["capsule"]["source_meta"].clone();
            if m["last_writeback"]["ok"] == true || tokio::time::Instant::now() > deadline {
                break m;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(meta["assignee_name"], world.alice.display_name.as_str(), "第 {round} 轮：{meta}");
        assert_eq!(meta["assignee_open_ids"], json!([nameless]), "第 {round} 轮");
        assert_eq!(meta["feishu_name_missing"], true, "第 {round} 轮：{meta}");
        assert_eq!(meta["last_writeback"]["assignee_readback_open_id"], nameless, "必须回读到同一账号才报成功：{meta}");
        for k in ["feishu_account_mismatch", "feishu_account_name", "feishu_raw_assignee_name", "assignee_mismatch"] {
            assert!(meta[k].is_null(), "第 {round} 轮不应有 {k}：{meta}");
        }
        assert!(meta["last_writeback"]["feishu_raw_assignee_name"].is_null(), "{meta}");
    }
}

/// 胶囊总数（含已完结）、待认领池条数与飞书表记录数，三者一起断言是否真的多建或误并。
async fn intake_counts(world: &SimulationWorld) -> (i64, usize, usize) {
    let total = world
        .hub
        .open_readonly_db()
        .query_row("SELECT COUNT(*) FROM capsules WHERE project_id=?1", [&world.pay_project_id], |r| r.get(0))
        .unwrap();
    let pool = world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await;
    (total, pool["capsules"].as_array().unwrap().len(), world.feishu.bitable_records().len())
}

/// 60 秒全文去重：入口是飞书群 @机器人 提单，走真实长连接事件。
#[tokio::test]
async fn intake_dedup_compares_full_text_within_sixty_seconds() {
    let world = SimulationWorld::bootstrap().await;
    let prefix = "结算页在弱网下重复点击提交按钮会出现提示不一致的问题".repeat(4);
    assert!(prefix.chars().count() > 72, "共同开头必须超过标题截取长度");
    let android = format!("#pay {prefix}：请修复安卓端");
    let ios = format!("#pay {prefix}：请修复苹果端");
    let reporter = "ou_pm_unbound";

    // 开头相同、后文不同：两条都要入池
    let first = intake(&world, "dd_a", reporter, &android, &[]).await;
    intake(&world, "dd_b", reporter, &ios, &[]).await;
    assert_eq!(intake_counts(&world).await, (2, 2, 2), "后文不同的需求被误并");
    // 前一条恰好是后一条的开头，也是两件事
    intake(&world, "dd_c", reporter, &format!("{android}，并补充埋点"), &[]).await;
    assert_eq!(intake_counts(&world).await, (3, 3, 3), "补充了内容的需求被误并");

    // 全文相同：不新增，并指回原单号
    let title = world.feishu.card(&first).unwrap().title;
    let no: String = title.split("#H-").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect();
    let dup = intake(&world, "dd_same", reporter, &android, &[]).await;
    assert_eq!(world.feishu.card(&dup).unwrap().title, format!("已自动去重 · #H-{no}"));
    assert_eq!(intake_counts(&world).await, (3, 3, 3), "全文相同的提单应去重");

    // 换一个提单人不去重
    intake(&world, "dd_other", "ou_stranger", &android, &[]).await;
    assert_eq!(intake_counts(&world).await, (4, 4, 4), "不同提单人不应互相去重");

    // 窗口内（约 50 秒前）仍去重；超过 60 秒则视为新提单
    world.hub.backdate_capsules(&world.pay_project_id, 50_000);
    intake(&world, "dd_50s", reporter, &ios, &[]).await;
    assert_eq!(intake_counts(&world).await, (4, 4, 4), "60 秒内应去重");
    world.hub.backdate_capsules(&world.pay_project_id, 11_000);
    intake(&world, "dd_61s", reporter, &ios, &[]).await;
    assert_eq!(intake_counts(&world).await, (5, 5, 5), "超过 60 秒不应去重");
}

/// 飞书卡片每一种被拒动作：审计内容完整、可按动作筛出、不混入其他动作，且胶囊状态不变。
#[tokio::test]
async fn denied_card_actions_are_audited_and_filterable() {
    let mut world = SimulationWorld::bootstrap().await;
    let stranger = "ou_stranger".to_string();
    let cap_of = |v: &Value| v["capsules"][0]["id"].as_str().unwrap().to_string();

    // 私有项目：小博不是成员
    let secret_card = intake(&world, "den_sec", "ou_admin", "#secret 私有项目越权认领", &[]).await;
    let secret = cap_of(&world.hub.list_capsules(&world.alice.token, "pool", Some(&world.secret_project_id)).await);
    assert_eq!(click(&world, &secret_card, "仅认领", &world.bob.open_id).await, "warning");

    let card = intake(&world, "den_pay", "ou_pm_unbound", "#pay 被拒动作逐项留痕", &[]).await;
    let cap = cap_of(&world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await);
    assert_eq!(click(&world, &card, "仅认领", &stranger).await, "warning");
    assert_eq!(click(&world, &card, "仅认领", &world.alice.open_id).await, "success");
    assert_eq!(click(&world, &card, "开始只读分析", &world.bob.open_id).await, "warning");
    assert_eq!(click(&world, &card, "释放回池", &world.bob.open_id).await, "warning");
    assert_eq!(click(&world, &card, "取消", &world.bob.open_id).await, "warning");
    let (_, v) = world.hub.get_capsule(&world.alice.token, &cap).await;
    assert_eq!(v["capsule"]["status"], "accepted", "被拒动作不得改变胶囊：{v}");
    assert_eq!(v["capsule"]["to_user"], world.alice.id.as_str());

    // 分析完成后，确认执行只认执行人本人
    assert_eq!(click(&world, &card, "开始只读分析", &world.alice.open_id).await, "success");
    let d = world.alice_agent.wait_and_claim_dispatch(Duration::from_secs(5)).await;
    let (st, v) = world
        .alice_agent
        .report_result(&d.dispatch_id, &d.task_id, "analysis_ready", "支付网关", "fix/denied", "分析完成")
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(click(&world, &card, "开始执行", &world.bob.open_id).await, "warning");

    // 定向单：非被指派人不能代接手
    let directed = intake(
        &world,
        "den_dir",
        "ou_pm_unbound",
        "#pay 定向单越权接手",
        &[(&world.alice.open_id, &world.alice.display_name)],
    )
    .await;
    assert_eq!(click(&world, &directed, "仅接手", &world.bob.open_id).await, "warning");

    let bob = (world.bob.id.clone(), world.bob.open_id.clone());
    let guest = (format!("feishu:{stranger}"), stranger.clone());
    let expected: [(&str, Vec<(&(String, String), &str)>); 6] = [
        ("capsule.claim_denied", vec![(&guest, "未绑定团队飞书账号"), (&bob, "不在该项目成员中")]),
        ("capsule.analyze_denied", vec![(&bob, "仅当前认领人可启动只读分析")]),
        ("capsule.release_denied", vec![(&bob, "仅当前处理人或项目管理员可释放回待认领池")]),
        ("capsule.cancel_denied", vec![(&bob, "仅认领人、提单人或管理员可取消/停止")]),
        ("capsule.execute_denied", vec![(&bob, "仅任务执行成员本人可确认修改代码")]),
        ("capsule.accept_denied", vec![(&bob, "仅被指派人本人可接手")]),
    ];
    for (action, want) in &expected {
        let logs = audits(&world, action).await;
        assert_eq!(logs.len(), want.len(), "{action}：{logs:?}");
        for (l, ((actor, open_id), reason)) in logs.iter().zip(want) {
            assert_eq!(l["action"], *action);
            assert_eq!(l["actor_id"], actor.as_str(), "{l}");
            assert_eq!(l["detail"]["operator_open_id"], open_id.as_str(), "{l}");
            assert_eq!(l["detail"]["reason"], *reason, "{l}");
            assert_eq!(l["target_kind"], "capsule", "{l}");
            assert!(l["detail"]["no"].is_i64(), "缺少胶囊编号：{l}");
        }
    }
    assert_eq!(audits(&world, "capsule.claim_denied").await[1]["target_id"], secret.as_str());
    assert_eq!(audits(&world, "capsule.cancel_denied").await[0]["target_id"], cap.as_str());
    assert!(audits(&world, "capsule.no_such_action").await.is_empty(), "未知动作应返回空结果");

    // 筛选不放宽可见性：小博看不到私有项目里别人的记录，但看得到自己被拒的
    let (_, v) = world.hub.call_json("GET", "/api/audit?action=capsule.claim_denied", Some(&world.maintainer.token), None).await;
    assert!(v["logs"].as_array().unwrap().iter().all(|l| l["target_id"] != secret.as_str()), "{v}");

    // 筛选与翻页同时生效
    let page = "/api/audit?action=capsule.claim_denied&limit=1";
    let (_, p1) = world.hub.call_json("GET", page, Some(&world.admin.token), None).await;
    assert_eq!((p1["logs"].as_array().unwrap().len(), &p1["has_more"]), (1, &json!(true)));
    let next = format!("{page}&before={}", p1["logs"][0]["seq"]);
    let (_, p2) = world.hub.call_json("GET", &next, Some(&world.admin.token), None).await;
    assert_eq!((p2["logs"].as_array().unwrap().len(), &p2["has_more"]), (1, &json!(false)));
    assert_eq!(p2["logs"][0]["action"], "capsule.claim_denied");
}

/// 自助解绑飞书留审计：记录本人与账号尾号，不落完整 open_id；没有绑定时不产生空记录。
#[tokio::test]
async fn self_unbind_is_audited_once_and_filterable() {
    let world = SimulationWorld::bootstrap().await;
    for _ in 0..2 {
        let (st, v) = world
            .hub
            .call_json("DELETE", "/api/feishu/oauth/binding", Some(&world.bob.token), None)
            .await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    let logs = audits(&world, "member.feishu_unbind").await;
    assert_eq!(logs.len(), 1, "重复解绑不应产生空记录：{logs:?}");
    let l = &logs[0];
    assert_eq!((&l["actor_id"], &l["target_id"]), (&json!(world.bob.id), &json!(world.bob.id)));
    assert_eq!(l["detail"]["name"], world.bob.display_name.as_str());
    assert_eq!(l["detail"]["open_id_tail"], "_bob");
    assert!(!l.to_string().contains(&world.bob.open_id), "审计不得记录完整 open_id：{l}");

    let (_, v) = world.hub.call_json("GET", "/api/audit?action=member.feishu_unbind", Some(&world.alice.token), None).await;
    assert!(v["logs"].as_array().unwrap().is_empty(), "无关成员看不到他人解绑记录：{v}");
}

async fn last_writeback(world: &SimulationWorld, cap: &str, ok: bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let (_, v) = world.hub.get_capsule(&world.alice.token, cap).await;
        let wb = v["capsule"]["source_meta"]["last_writeback"].clone();
        if wb["ok"] == ok {
            return wb;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待回写结果 ok={ok} 超时：{v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 飞书接口返回成功，但单元格落成了另一个账号：必须报失败并给出两个尾号，修复后重试才算成功。
#[tokio::test]
async fn claim_writeback_reports_failure_when_cell_holds_another_open_id() {
    let world = SimulationWorld::bootstrap().await;
    let card = intake(&world, "rb", "ou_pm_unbound", "#pay 回读核对", &[]).await;
    let rec = world.feishu.bitable_records()[0].record_id.clone();
    let pool = world.hub.list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id)).await;
    let cap = pool["capsules"][0]["id"].as_str().unwrap().to_string();

    world.feishu.set_faults(|f| f.person_write_lands_as = Some("ou_someone_else_9999".into()));
    assert_eq!(click(&world, &card, "仅认领", &world.alice.open_id).await, "success");
    let wb = last_writeback(&world, &cap, false).await;
    assert_eq!(wb["state"], "blocked", "不得自动重试覆盖：{wb}");
    let err = wb["error"].as_str().unwrap();
    assert!(err.contains("回读核对不一致") && err.contains("…lice") && err.contains("…9999"), "{err}");
    assert!(wb["assignee_written"].is_null() && wb["assignee_open_id"].is_null(), "{wb}");
    let writes = world.feishu.bitable_update_calls();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(world.feishu.bitable_update_calls(), writes, "核对失败后不应反复写表");

    // 同步用同一应用读表，会把单元格里的真实账号标成负责人不一致
    let (_, b) = world
        .hub
        .call_json("GET", &format!("/api/projects/{}/feishu-bindings", world.pay_project_id), Some(&world.admin.token), None)
        .await;
    sync(&world, &world.pay_project_id, b["bindings"][0]["id"].as_str().unwrap()).await;
    let (_, v) = world.hub.get_capsule(&world.alice.token, &cap).await;
    let meta = &v["capsule"]["source_meta"];
    assert_eq!(meta["assignee_mismatch"], true, "{meta}");
    assert_eq!(meta["assignee_open_ids"], json!(["ou_someone_else_9999"]), "同步后以单元格实际值为准：{meta}");

    world.feishu.set_faults(|f| f.person_write_lands_as = None);
    let (st, v) = world
        .hub
        .call_json("POST", &format!("/api/capsules/{cap}/writeback/retry"), Some(&world.alice.token), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let wb = last_writeback(&world, &cap, true).await;
    assert_eq!(wb["assignee_readback_open_id"], world.alice.open_id.as_str(), "{wb}");
    assert_eq!(
        world.feishu.bitable_record(&rec).unwrap().fields["负责人"],
        json!([{"id": world.alice.open_id}])
    );
}
