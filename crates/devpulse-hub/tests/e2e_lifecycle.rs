//! 全链路模拟测试：提单 -> 写表 -> 入池 -> 认领 -> 分析 -> 执行 -> 回写 -> 释放 -> 取消全状态机与四端状态一致性。
//!
//! 全程使用：
//! - 假飞书服务器（真实 HTTP + Protobuf WebSocket 长连接）
//! - 真实沙箱 `devpulse-hub` 子进程（独立临时 SQLite WAL 数据目录）
//! - 假 Agent（真实 `devpulse-core::Store` 本地任务状态机）

mod e2e_harness;

use std::time::Duration;

use axum::http::StatusCode;
use devpulse_core::model::TaskStatus;

use e2e_harness::SimulationWorld;
use e2e_harness::assertions::{ConsistencyExpectation, assert_four_end_consistency};

#[tokio::test]
async fn full_state_machine_pool_claim_analyze_execute_done_and_four_end_consistency() {
    let mut world = SimulationWorld::bootstrap().await;
    // 注入一次受限单选 1254064 拒绝，验证 Hub 提单写表自动降级重试
    world.feishu.set_faults(|f| f.reject_single_select_once = true);

    // 1. 未绑定飞书提单人在群里 @机器人 提单（含脏 HTML 与裸 URL）
    world
        .feishu
        .send_group_message(
            "ev_lc_1",
            "om_lc_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay <p>https://sandbox.feishu.cn/docx/spec123</p>\n支付回调超时缺少幂等重试",
            &[],
            None,
        )
        .await
        .expect("send group intake message");

    assert!(
        world.feishu.state.faults.lock().unwrap().single_select_rejected,
        "应触发一次受限单选 1254064 降级重试"
    );
    assert!(
        world.feishu.reactions_for("om_lc_1").iter().any(|r| r == "GLANCE"),
        "受理后应立即加 GLANCE 表情回应"
    );

    let records = world.feishu.bitable_records();
    assert_eq!(records.len(), 1, "提单后多维表应严格写入 1 条记录");
    let rec_id = records[0].record_id.clone();
    assert_eq!(
        records[0].fields.get("标题").and_then(|v| v.as_str()),
        Some("支付回调超时缺少幂等重试"),
        "多维表标题必须清洗 HTML 标签与裸 URL"
    );
    assert_eq!(
        records[0].fields.get("提出人").and_then(|v| v.as_str()),
        Some("产品小美")
    );

    let card = world
        .feishu
        .latest_card_for_parent("om_lc_1")
        .expect("应回复待认领池交互卡片");
    let card_mid = card.message_id.clone();

    let pool = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await;
    let caps = pool["capsules"].as_array().unwrap();
    assert_eq!(caps.len(), 1);
    let cap_id = caps[0]["id"].as_str().unwrap().to_string();
    assert_eq!(caps[0]["from_user"], "feishu-sync");
    assert_eq!(caps[0]["from_name"], "产品小美");
    assert_eq!(caps[0]["source_meta"]["reporter_unbound"], true);
    assert_eq!(caps[0]["source_meta"]["chat_name"], world.chat_name);

    // 断言阶段 S1（待认领池）四端一致
    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "pool",
            to_user: None,
            card_stage: "pool",
            card_template: "blue",
            bitable_status: "待认领",
            buttons_empty: Some(false),
            required_buttons: &["认领并分析", "认领", "取消"],
            unconsumed_tokens: Some(3),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(5),
    )
    .await;

    // 2. 爱丽丝在飞书卡片点击「认领并分析」 -> S4 分析中 + Outbox 自动回写多维表「进行中」
    let claim_cb = world
        .feishu
        .click_card_button(&card_mid, "认领并分析", &world.alice.open_id)
        .await
        .expect("click claim_analyze");
    assert_eq!(claim_cb["toast"]["type"], "success");

    let analysis_disp = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;
    assert_eq!(analysis_disp.mode, "analysis");
    assert_eq!(analysis_disp.capsule_id.as_deref(), Some(cap_id.as_str()));
    assert_eq!(analysis_disp.chat_name.as_deref(), Some(world.chat_name.as_str()));
    assert_eq!(analysis_disp.reporter_name.as_deref(), Some("产品小美"));
    assert!(!analysis_disp.reporter_bound);

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "accepted",
            to_user: Some(&world.alice.id),
            card_stage: "analyzing",
            card_template: "blue",
            bitable_status: "进行中",
            buttons_empty: Some(false),
            required_buttons: &["取消"],
            unconsumed_tokens: None,
            outbox_empty: true,
            agent_task: Some((&world.alice_agent, &analysis_disp.task_id, TaskStatus::Active)),
        },
        Duration::from_secs(5),
    )
    .await;

    // 3. 假 Agent 回报只读分析完成 -> S5 待确认修改（卡片出现「开始执行」按钮）
    let (rst, rval) = world
        .alice_agent
        .report_result(
            &analysis_disp.dispatch_id,
            &analysis_disp.task_id,
            "analysis_ready",
            "支付网关",
            "fix/pay-idempotent",
            "根因：支付回调缺少幂等键去重。修改方案：按 order_no + event_id 落表防重。",
        )
        .await;
    assert_eq!(rst, StatusCode::OK, "report analysis_ready failed: {rval}");
    assert!(
        world.feishu.find_button(&card_mid, "开始执行").is_some(),
        "分析完成后原位卡片应展示「开始执行」按钮"
    );

    // 4. 爱丽丝点击「开始执行」 -> S6 执行中 -> 假 Agent 续接同一本地 task_id 并回报 completed
    let exec_cb = world
        .feishu
        .click_card_button(&card_mid, "开始执行", &world.alice.open_id)
        .await
        .expect("click start execute");
    assert_eq!(exec_cb["toast"]["type"], "success");

    let exec_disp = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;
    assert_eq!(exec_disp.mode, "execute");
    assert_eq!(
        exec_disp.task_id, analysis_disp.task_id,
        "点击开始执行应复用原分析任务的本地 task_id"
    );

    let (dst, dval) = world
        .alice_agent
        .report_result(
            &exec_disp.dispatch_id,
            &exec_disp.task_id,
            "completed",
            "支付网关",
            "fix/pay-idempotent",
            "已补齐支付回调幂等键唯一索引与重试单测，全部通过。",
        )
        .await;
    assert_eq!(dst, StatusCode::OK, "report completed failed: {dval}");

    // 5. 断言阶段 S7a（已完成）四端完全一致：胶囊 done、卡片绿卡零按钮、旧令牌全消费、多维表待验收、Agent Done
    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "done",
            to_user: Some(&world.alice.id),
            card_stage: "done",
            card_template: "green",
            bitable_status: "待验收",
            buttons_empty: Some(true),
            required_buttons: &[],
            unconsumed_tokens: Some(0),
            outbox_empty: true,
            agent_task: Some((&world.alice_agent, &exec_disp.task_id, TaskStatus::Done)),
        },
        Duration::from_secs(5),
    )
    .await;
}

#[tokio::test]
async fn full_state_machine_directed_release_desktop_claim_supplement_and_reporter_cancel() {
    let mut world = SimulationWorld::bootstrap().await;

    // 1. 群内 @机器人 @研发爱丽丝 定向提单 -> S2 定向待接手
    world
        .feishu
        .send_group_message(
            "ev_dir_1",
            "om_dir_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 订单导出偶发空列",
            &[(&world.alice.open_id, &world.alice.display_name)],
            None,
        )
        .await
        .expect("send directed intake");

    let rec_id = world.feishu.bitable_records()[0].record_id.clone();
    let card_mid = world
        .feishu
        .latest_card_for_parent("om_dir_1")
        .expect("directed card")
        .message_id;

    let inbox = world
        .hub
        .list_capsules(&world.alice.token, "inbox", Some(&world.pay_project_id))
        .await;
    let cap_id = inbox["capsules"][0]["id"].as_str().unwrap().to_string();

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "open",
            to_user: Some(&world.alice.id),
            card_stage: "directed_open",
            card_template: "blue",
            bitable_status: "待认领",
            buttons_empty: Some(false),
            required_buttons: &["接手", "退回待认领池", "取消"],
            unconsumed_tokens: Some(4),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(5),
    )
    .await;

    // 2. 爱丽丝点击「退回待认领池」 -> S1 池状态
    let rel_cb = world
        .feishu
        .click_card_button(&card_mid, "退回待认领池", &world.alice.open_id)
        .await
        .expect("click return_pool");
    assert_eq!(rel_cb["toast"]["type"], "info");

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.bob.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "pool",
            to_user: None,
            card_stage: "pool",
            card_template: "blue",
            bitable_status: "待认领",
            buttons_empty: Some(false),
            required_buttons: &["认领并分析", "取消"],
            unconsumed_tokens: Some(3),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(5),
    )
    .await;

    // 3. 小博通过桌面端 API 认领 -> S3 claimed_idle（反向原位改卡 + 回写多维表进行中）
    let (cst, cval) = world.hub.claim_capsule(&world.bob.token, &cap_id).await;
    assert_eq!(cst, StatusCode::OK, "desktop claim failed: {cval}");

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.bob.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "accepted",
            to_user: Some(&world.bob.id),
            card_stage: "claimed_idle",
            card_template: "blue",
            bitable_status: "进行中",
            buttons_empty: Some(false),
            required_buttons: &["开始只读分析", "释放回池", "取消"],
            unconsumed_tokens: Some(3),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(5),
    )
    .await;

    // 4. 未绑定原提单人（产品小美）在 S3 阶段引用卡片补充上下文 -> 同步回写多维表描述列
    world
        .feishu
        .send_group_message(
            "ev_dir_supp",
            "om_dir_supp",
            &world.chat_id,
            "ou_pm_unbound",
            "补充：仅 10 万行以上导出会触发空列",
            &[],
            Some(&card_mid),
        )
        .await
        .expect("send supplement reply");

    let supp_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let desc = world
            .feishu
            .bitable_record(&rec_id)
            .and_then(|r| r.fields.get("描述").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or_default();
        if desc.contains("10 万行以上导出会触发空列") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < supp_deadline,
            "引用补充内容未回写多维表描述列：{desc}"
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    // 5. 小博在卡片点击「开始只读分析」 -> 小博假 Agent 领取并绑定本地任务
    let start_cb = world
        .feishu
        .click_card_button(&card_mid, "开始只读分析", &world.bob.open_id)
        .await
        .expect("click start_analyze");
    assert_eq!(start_cb["toast"]["type"], "success");

    let bob_disp = world
        .bob_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;

    // 6. 未绑定原提单人凭 open_id 免绑点击卡片「取消」 -> 灰卡零按钮 + 下发 cancel 同步小博假 Agent 停止
    let cancel_cb = world
        .feishu
        .click_card_button(&card_mid, "取消", "ou_pm_unbound")
        .await
        .expect("reporter cancel");
    assert_eq!(cancel_cb["toast"]["type"], "info");

    let cancelled_list = world.bob_agent.process_decided_actions().await;
    assert!(
        cancelled_list
            .iter()
            .any(|(did, tid)| did == &bob_disp.dispatch_id && tid.as_deref() == Some(bob_disp.task_id.as_str())),
        "取消后假 Agent 必须收到对应 task_id 的 cancel 同步指令并 ACK：{cancelled_list:?}"
    );

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.bob.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "cancelled",
            to_user: Some(&world.bob.id),
            card_stage: "cancelled",
            card_template: "grey",
            bitable_status: "已取消",
            buttons_empty: Some(true),
            required_buttons: &[],
            unconsumed_tokens: Some(0),
            outbox_empty: true,
            agent_task: Some((&world.bob_agent, &bob_disp.task_id, TaskStatus::Stopped)),
        },
        Duration::from_secs(5),
    )
    .await;
}

#[tokio::test]
async fn desktop_release_and_cancel_reverse_sync_four_end_consistency() {
    let mut world = SimulationWorld::bootstrap().await;

    world
        .feishu
        .send_group_message(
            "ev_rev_1",
            "om_rev_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 结算对账脚本偶发漏单",
            &[],
            None,
        )
        .await
        .expect("send intake");

    let rec_id = world.feishu.bitable_records()[0].record_id.clone();
    let card_mid = world
        .feishu
        .latest_card_for_parent("om_rev_1")
        .expect("intake card")
        .message_id;
    let pool = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await;
    let cap_id = pool["capsules"][0]["id"].as_str().unwrap().to_string();

    // 爱丽丝认领并启动分析
    let _ = world
        .feishu
        .click_card_button(&card_mid, "认领并分析", &world.alice.open_id)
        .await
        .unwrap();
    let alice_disp = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;

    // 1. 爱丽丝在桌面端执行「释放回待认领池」 -> 反向改卡回 S1 + 通知假 Agent 停止 + 多维表回写待认领
    let (rst, rval) = world.hub.release_capsule(&world.alice.token, &cap_id).await;
    assert_eq!(rst, StatusCode::OK, "desktop release failed: {rval}");
    let stopped = world.alice_agent.process_decided_actions().await;
    assert!(
        stopped.iter().any(|(d, _)| d == &alice_disp.dispatch_id),
        "桌面释放回池应同步中止运行中的分析派活"
    );

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "pool",
            to_user: None,
            card_stage: "pool",
            card_template: "blue",
            bitable_status: "待认领",
            buttons_empty: Some(false),
            required_buttons: &["认领并分析", "取消"],
            unconsumed_tokens: Some(3),
            outbox_empty: true,
            agent_task: Some((&world.alice_agent, &alice_disp.task_id, TaskStatus::Stopped)),
        },
        Duration::from_secs(5),
    )
    .await;

    // 2. 小博桌面端认领后，管理员通过桌面端取消 -> 反向灰卡零按钮 + 多维表已取消 + 审计留痕
    let (cst, _) = world.hub.claim_capsule(&world.bob.token, &cap_id).await;
    assert_eq!(cst, StatusCode::OK);
    let (xst, xval) = world
        .hub
        .cancel_capsule(&world.admin.token, &cap_id, Some("需求排期取消"))
        .await;
    assert_eq!(xst, StatusCode::OK, "admin desktop cancel failed: {xval}");

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.bob.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "cancelled",
            to_user: Some(&world.bob.id),
            card_stage: "cancelled",
            card_template: "grey",
            bitable_status: "已取消",
            buttons_empty: Some(true),
            required_buttons: &[],
            unconsumed_tokens: Some(0),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(5),
    )
    .await;

    let audits = world.hub.list_audit(&world.admin.token, Some("capsule.cancel")).await;
    assert!(
        audits["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["target_id"] == cap_id),
        "桌面取消必须写入 capsule.cancel 审计日志：{audits}"
    );
}
