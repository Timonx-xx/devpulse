//! 全链路异常注入对抗模拟测试（推广前攻坚七大场景）：
//! 1. 断网与自动重连/Outbox 补写收敛
//! 2. Hub 进程强杀重启（SQLite WAL 持久化 + 长连接自愈 + Outbox 续传）
//! 3. 权限收回（飞书多维表权限收回降级 + 成员退项目/停用 + 飞书应用凭据吊销停重试）
//! 4. 重复提单幂等（同 message_id 重投 + 60s 窗口同内容去重 + 并发同帧去重）
//! 5. 并发认领单赢家（飞书卡片同按钮并发抢单 + 桌面端 API 并发抢单）
//! 6. 取消竞态防复活（分析中取消 vs 迟到回报、S5 开始执行 vs 桌面取消、双人并发取消）
//! 7. 越权拦截矩阵与审计留痕（私有项目隔离、已认领胶囊维护者/陌生人越权取消、跨人确认执行与派活劫持）

mod e2e_harness;

use std::time::Duration;

use axum::http::StatusCode;
use devpulse_core::model::TaskStatus;
use serde_json::json;

use e2e_harness::SimulationWorld;
use e2e_harness::assertions::{ConsistencyExpectation, assert_four_end_consistency};

#[tokio::test]
async fn fault_1_network_disconnect_and_auto_recovery() {
    let world = SimulationWorld::bootstrap().await;

    world
        .feishu
        .send_group_message(
            "ev_net_1",
            "om_net_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 断网恢复演练任务",
            &[],
            None,
        )
        .await
        .expect("send intake before outage");

    let rec_id = world.feishu.bitable_records()[0].record_id.clone();
    let card_mid = world
        .feishu
        .latest_card_for_parent("om_net_1")
        .expect("intake card")
        .message_id;
    let pool = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await;
    let cap_id = pool["capsules"][0]["id"].as_str().unwrap().to_string();

    // 1. 注入全链路断网（掐断 WS + 全部飞书 REST 返回 503）
    world.feishu.cut_network();

    // Hub 长连接状态脱离 connected（进入 failed / reconnecting）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let st = world.hub.bot_status(&world.admin.token).await;
        let state = st["status"]["state"].as_str().unwrap_or("");
        if state != "connected" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "断网后 Hub 飞书状态应脱离 connected，当前={st}"
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    // 2. 断网期间桌面端认领胶囊：本机立即成功不卡死，多维表回写暂留 Outbox 待补发
    let (cst, cval) = world.hub.claim_capsule(&world.alice.token, &cap_id).await;
    assert_eq!(cst, StatusCode::OK, "断网期间桌面认领不得被飞书外网阻塞: {cval}");
    assert_eq!(
        world
            .feishu
            .bitable_record(&rec_id)
            .unwrap()
            .fields
            .get("状态")
            .and_then(|v| v.as_str()),
        Some("待认领"),
        "断网期间假飞书多维表尚未收到回写"
    );

    // 3. 恢复网络：Hub 长连接自动重连 + Outbox 后台自动补写多维表为「进行中」
    world.feishu.restore_network();
    world.feishu.wait_ws_connected(2, Duration::from_secs(10)).await;
    let recovered_st = world.wait_bot_state("connected", Duration::from_secs(8)).await;
    assert!(
        recovered_st["status"]["reconnects"].as_u64().unwrap_or(0) >= 1,
        "恢复网络后应记录至少 1 次重连：{recovered_st}"
    );

    // 等待 Outbox 自动收敛多维表「进行中」并清空队列
    let wb_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let bt_st = world
            .feishu
            .bitable_record(&rec_id)
            .and_then(|r| r.fields.get("状态").and_then(|v| v.as_str()).map(str::to_string));
        let pending_outbox: i64 = world
            .hub
            .open_readonly_db()
            .query_row(
                "SELECT COUNT(*) FROM bitable_writeback_outbox WHERE capsule_id=?1",
                [&cap_id],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        if bt_st.as_deref() == Some("进行中") && pending_outbox == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < wb_deadline,
            "恢复网络后 Outbox 未自动补写多维表（bt_st={bt_st:?}, pending_outbox={pending_outbox}）"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // 4. 断网恢复后正常走完取消收口，验证长连接和四端均完全健康
    let (xst, xval) = world
        .hub
        .cancel_capsule(&world.alice.token, &cap_id, Some("断网恢复验证收口"))
        .await;
    assert_eq!(xst, StatusCode::OK, "cancel after recovery failed: {xval}");

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap_id,
            record_id: &rec_id,
            card_mid: &card_mid,
            capsule_status: "cancelled",
            to_user: Some(&world.alice.id),
            card_stage: "cancelled",
            card_template: "grey",
            bitable_status: "已取消",
            buttons_empty: Some(true),
            required_buttons: &[],
            unconsumed_tokens: Some(0),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(6),
    )
    .await;

    // 确认假 Agent 依然可以正常轮询恢复后的 Hub
    let (pst, _) = world.alice_agent.poll_pending().await;
    assert_eq!(pst, StatusCode::OK);
}

#[tokio::test]
async fn fault_2_hub_restart_preserves_state_ws_and_outbox() {
    let mut world = SimulationWorld::bootstrap().await;

    // 任务 1：进入分析中并由爱丽丝假 Agent 领取，暂停在中途
    world
        .feishu
        .send_group_message(
            "ev_rst_1",
            "om_rst_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay Hub重启演练一号单",
            &[],
            None,
        )
        .await
        .expect("intake 1");
    let rec1_id = world.feishu.bitable_records()[0].record_id.clone();
    let card1_mid = world
        .feishu
        .latest_card_for_parent("om_rst_1")
        .unwrap()
        .message_id;
    let cap1_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = world
        .feishu
        .click_card_button(&card1_mid, "认领并分析", &world.alice.open_id)
        .await
        .unwrap();
    let disp1 = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;

    // 任务 2：入池后断网再由小博桌面端认领，使 Outbox 落盘未投递
    world
        .feishu
        .send_group_message(
            "ev_rst_2",
            "om_rst_2",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay Hub重启演练二号单",
            &[],
            None,
        )
        .await
        .expect("intake 2");
    let rec2_id = world.feishu.bitable_records()[1].record_id.clone();
    let card2_mid = world
        .feishu
        .latest_card_for_parent("om_rst_2")
        .unwrap()
        .message_id;
    let cap2_id = world
        .hub
        .list_capsules(&world.bob.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    world.feishu.cut_network();
    let (cst2, _) = world.hub.claim_capsule(&world.bob.token, &cap2_id).await;
    assert_eq!(cst2, StatusCode::OK);

    // 确认二号单 Outbox 已持久化在磁盘 hub.db 中
    let persisted_outbox: i64 = world
        .hub
        .open_readonly_db()
        .query_row(
            "SELECT COUNT(*) FROM bitable_writeback_outbox WHERE capsule_id=?1",
            [&cap2_id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(persisted_outbox >= 1, "重启前二号单应有未投递的 Outbox 记录");

    // 强杀沙箱 Hub 进程，恢复网络并在同一 --data 目录重启沙箱 Hub！
    world.hub.kill_process();
    world.feishu.restore_network();
    let before_ws = world.feishu.ws_connect_count();
    world.hub.restart().await;
    world
        .feishu
        .wait_ws_connected(before_ws + 1, Duration::from_secs(10))
        .await;
    world.wait_bot_state("connected", Duration::from_secs(8)).await;

    // 1. 验证二号单持久化的 Outbox 在 Hub 重启后自动恢复投递并收敛多维表
    let wb2_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let bt2 = world
            .feishu
            .bitable_record(&rec2_id)
            .and_then(|r| r.fields.get("状态").and_then(|v| v.as_str()).map(str::to_string));
        let out2: i64 = world
            .hub
            .open_readonly_db()
            .query_row(
                "SELECT COUNT(*) FROM bitable_writeback_outbox WHERE capsule_id=?1",
                [&cap2_id],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        if bt2.as_deref() == Some("进行中") && out2 == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < wb2_deadline,
            "Hub 重启后持久化 Outbox 未续传收敛（bt2={bt2:?}, out2={out2}）"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // 2. 验证一号单状态在重启后零丢失：爱丽丝假 Agent 继续回报 analysis_ready -> 开始执行 -> completed
    let (rst1, rval1) = world
        .alice_agent
        .report_result(
            &disp1.dispatch_id,
            &disp1.task_id,
            "analysis_ready",
            "支付网关",
            "fix/restart-survive",
            "Hub 重启后分析结果顺利上报。",
        )
        .await;
    assert_eq!(rst1, StatusCode::OK, "report analysis after hub restart failed: {rval1}");

    let exec_cb = world
        .feishu
        .click_card_button(&card1_mid, "开始执行", &world.alice.open_id)
        .await
        .expect("click execute after restart");
    assert_eq!(exec_cb["toast"]["type"], "success");

    let exec_disp = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;
    let (dst1, dval1) = world
        .alice_agent
        .report_result(
            &exec_disp.dispatch_id,
            &exec_disp.task_id,
            "completed",
            "支付网关",
            "fix/restart-survive",
            "重启后续接执行完成。",
        )
        .await;
    assert_eq!(dst1, StatusCode::OK, "report completed after restart failed: {dval1}");

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap1_id,
            record_id: &rec1_id,
            card_mid: &card1_mid,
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
        Duration::from_secs(6),
    )
    .await;

    // 确认二号单卡片对象仍完整
    assert!(world.feishu.card(&card2_mid).is_some());
}

#[tokio::test]
async fn fault_3_permission_revocation_feishu_and_hub() {
    let world = SimulationWorld::bootstrap().await;

    // ===== 3A. 飞书多维表写权限被收回（99991672）：提单优雅降级收集表提示，不创建孤儿胶囊 =====
    world
        .feishu
        .set_faults(|f| f.bitable_perm_code = Some(99991672));

    world
        .feishu
        .send_group_message(
            "ev_perm_1",
            "om_perm_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 飞书多维表写权限被收回测试",
            &[],
            None,
        )
        .await
        .expect("send intake under revoked bitable perm");

    assert_eq!(
        world.feishu.bitable_records().len(),
        0,
        "多维表权限收回时不得写入记录"
    );
    let pool_after_revoke = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await;
    assert_eq!(
        pool_after_revoke["capsules"].as_array().unwrap().len(),
        0,
        "多维表写入被拒时不得产生孤儿胶囊"
    );
    let fallback_card = world
        .feishu
        .latest_card_for_parent("om_perm_1")
        .expect("应回复只读收集表降级提示卡");
    assert_eq!(fallback_card.template, "orange");
    assert!(
        fallback_card
            .markdown
            .contains("https://sandbox.feishu.cn/share/base/form/pay_fallback"),
        "降级卡片应给出收集表入口：{}",
        fallback_card.markdown
    );

    // 恢复权限正常提单，再收回权限测 Outbox 失败留痕与权限恢复后自动补写
    world.feishu.set_faults(|f| f.bitable_perm_code = None);
    world
        .feishu
        .send_group_message(
            "ev_perm_2",
            "om_perm_2",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 恢复权限后正常提单",
            &[],
            None,
        )
        .await
        .expect("send intake after perm restored");

    let rec_id = world.feishu.bitable_records()[0].record_id.clone();
    let card_mid = world
        .feishu
        .latest_card_for_parent("om_perm_2")
        .unwrap()
        .message_id;
    let cap_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    world
        .feishu
        .set_faults(|f| f.bitable_perm_code = Some(230027));
    let (cst, cval) = world.hub.claim_capsule(&world.alice.token, &cap_id).await;
    assert_eq!(cst, StatusCode::OK);
    assert_eq!(
        cval["writeback"]["ok"],
        json!(false),
        "多维表回写权限被收回时应返回 writeback.ok=false: {cval}"
    );
    // 恢复权限后触发手动重试（I5：权限不足属于永久配置错误，先转待处理 blocked 避免盲打限流，修好权限后手动重试立即补写收敛）
    let blocked_count: i64 = world
        .hub
        .open_readonly_db()
        .query_row(
            "SELECT COUNT(*) FROM bitable_writeback_outbox WHERE capsule_id=?1 AND blocked_at IS NOT NULL",
            [&cap_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(blocked_count, 1, "权限不足（230027）应确定性转入待处理 blocked 态");

    world.feishu.set_faults(|f| f.bitable_perm_code = None);
    let (rst, rval) = world
        .hub
        .call_json(
            "POST",
            &format!("/api/capsules/{cap_id}/writeback/retry"),
            Some(&world.alice.token),
            None,
        )
        .await;
    assert_eq!(rst, StatusCode::OK, "恢复权限后手动重试回写失败: {rval}");
    assert_eq!(rval["queued"], json!(1));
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
            card_stage: "claimed_idle",
            card_template: "blue",
            bitable_status: "进行中",
            buttons_empty: Some(false),
            required_buttons: &["开始只读分析"],
            unconsumed_tokens: Some(3),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(6),
    )
    .await;

    // ===== 3B. Hub 成员权限收回（移出私有项目 + 停用账号吊销令牌）=====
    let (ok_sec, _) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}", world.secret_project_id),
            Some(&world.alice.token),
            None,
        )
        .await;
    assert_eq!(ok_sec, StatusCode::OK);

    world
        .hub
        .remove_project_member(&world.admin.token, &world.secret_project_id, &world.alice.id)
        .await;
    let (denied_sec, _) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}", world.secret_project_id),
            Some(&world.alice.token),
            None,
        )
        .await;
    assert_eq!(
        denied_sec,
        StatusCode::FORBIDDEN,
        "移出私有项目后必须立即返回 403"
    );

    world
        .hub
        .update_member(&world.admin.token, &world.bob.id, json!({"disabled": true}))
        .await;
    let (bob_st, _) = world.bob_agent.poll_pending().await;
    assert_eq!(
        bob_st,
        StatusCode::UNAUTHORIZED,
        "停用成员后原有令牌必须立即失效返回 401"
    );

    // ===== 3C. 飞书应用凭据被吊销（99991660 / 401）：WS 明确进入 unauthorized 并停止自动重试 =====
    world.feishu.set_faults(|f| f.auth_unauthorized = true);
    let unauth_st = world
        .wait_bot_state("unauthorized", Duration::from_secs(8))
        .await;
    assert!(
        unauth_st["next_retry_at"].is_null(),
        "鉴权永久失效后必须停止无限自动重试：{unauth_st}"
    );
}

#[tokio::test]
async fn fault_4_duplicate_intake_idempotency() {
    let world = SimulationWorld::bootstrap().await;

    // 1. 首次提单
    world
        .feishu
        .send_group_message(
            "ev_dup_1",
            "om_dup_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 重复提单防重测试",
            &[],
            None,
        )
        .await
        .expect("first intake");
    assert_eq!(world.feishu.bitable_records().len(), 1);
    assert_eq!(world.feishu.bitable_create_calls(), 1);
    assert_eq!(world.feishu.cards_replying_to("om_dup_1").len(), 1);

    // 2. 同 message_id 换新 event_id 重投 -> 静默幂等跳过，绝不重复写表或重发卡片
    world
        .feishu
        .send_group_message(
            "ev_dup_1_redeliver",
            "om_dup_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 重复提单防重测试",
            &[],
            None,
        )
        .await
        .expect("redeliver same message_id");
    assert_eq!(world.feishu.bitable_records().len(), 1);
    assert_eq!(world.feishu.bitable_create_calls(), 1);
    assert_eq!(world.feishu.cards_replying_to("om_dup_1").len(), 1);

    // 3. 60s 窗口内同发送人同内容新 message_id -> 轻量去重提示，不重复写表不重复建胶囊
    world
        .feishu
        .send_group_message(
            "ev_dup_win",
            "om_dup_win",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 重复提单防重测试",
            &[],
            None,
        )
        .await
        .expect("quick duplicate within window");
    assert_eq!(world.feishu.bitable_records().len(), 1);
    assert_eq!(world.feishu.bitable_create_calls(), 1);
    let dup_reply = world
        .feishu
        .latest_card_for_parent("om_dup_win")
        .expect("窗口去重应回复一条轻量去重提示");
    assert!(
        dup_reply.title.contains("已") || dup_reply.markdown.contains("重复") || dup_reply.markdown.contains("#H-"),
        "去重提示卡片内容异常：title={}, md={}",
        dup_reply.title,
        dup_reply.markdown
    );

    // 4. 并发连发 3 帧同一 message_id -> 严格只建 1 条多维表记录、1 条胶囊
    let (r1, r2, r3) = tokio::join!(
        world.feishu.send_group_message(
            "ev_dup_burst_1",
            "om_dup_burst",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 并发重复提单防重验证",
            &[],
            None,
        ),
        world.feishu.send_group_message(
            "ev_dup_burst_2",
            "om_dup_burst",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 并发重复提单防重验证",
            &[],
            None,
        ),
        world.feishu.send_group_message(
            "ev_dup_burst_3",
            "om_dup_burst",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 并发重复提单防重验证",
            &[],
            None,
        ),
    );
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok());

    assert_eq!(
        world.feishu.bitable_records().len(),
        2,
        "两笔独立业务单据在多重重投/并发下必须严格只有 2 条多维表记录"
    );
    let pool = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await;
    assert_eq!(pool["capsules"].as_array().unwrap().len(), 2);

    // 5. 开头完全相同、后文不同的两条长需求是两件事：60s 内也不得误并（标题只取前 72 字）
    let prefix = "结算页在弱网下重复点击提交按钮会出现提示不一致的问题".repeat(4);
    for (n, tail) in ["：请修复安卓端", "：请修复苹果端"].iter().enumerate() {
        world
            .feishu
            .send_group_message(
                &format!("ev_dup_long_{n}"),
                &format!("om_dup_long_{n}"),
                &world.chat_id,
                "ou_pm_unbound",
                &format!("#pay {prefix}{tail}"),
                &[],
                None,
            )
            .await
            .expect("long intake");
    }
    assert_eq!(world.feishu.bitable_records().len(), 4, "前 72 字相同但后文不同的需求被误并");
    // 完全相同的长文本仍应去重
    world
        .feishu
        .send_group_message(
            "ev_dup_long_same",
            "om_dup_long_same",
            &world.chat_id,
            "ou_pm_unbound",
            &format!("#pay {prefix}：请修复苹果端"),
            &[],
            None,
        )
        .await
        .expect("same long intake");
    assert_eq!(world.feishu.bitable_records().len(), 4, "完全相同的长需求应去重");
}

#[tokio::test]
async fn fault_5_concurrent_claim_single_winner() {
    let world = SimulationWorld::bootstrap().await;

    // ===== 5A. 飞书卡片同按钮并发抢单（爱丽丝 vs 小博）=====
    world
        .feishu
        .send_group_message(
            "ev_race_card",
            "om_race_card",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 飞书卡片并发抢单测试",
            &[],
            None,
        )
        .await
        .expect("intake for card race");

    let card_mid = world
        .feishu
        .latest_card_for_parent("om_race_card")
        .unwrap()
        .message_id;
    let btn = world
        .feishu
        .find_button(&card_mid, "认领并分析")
        .expect("claim_analyze button");
    let cap1_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (res_a, res_b) = tokio::join!(
        world.feishu.click_card_token(
            &card_mid,
            &btn.place_id,
            btn.dm,
            &btn.token,
            &world.alice.open_id,
        ),
        world.feishu.click_card_token(
            &card_mid,
            &btn.place_id,
            btn.dm,
            &btn.token,
            &world.bob.open_id,
        ),
    );
    let cb_a = res_a.expect("alice click ack");
    let cb_b = res_b.expect("bob click ack");
    let a_won = cb_a["toast"]["type"] == "success";
    let b_won = cb_b["toast"]["type"] == "success";
    assert_ne!(
        a_won, b_won,
        "并发点飞书抢单按钮必须严格一赢一输：alice={cb_a}, bob={cb_b}"
    );

    let winner_id = if a_won { &world.alice.id } else { &world.bob.id };
    let winner_tok = if a_won { &world.alice.token } else { &world.bob.token };
    let loser_agent = if a_won { &world.bob_agent } else { &world.alice_agent };
    let winner_agent = if a_won { &world.alice_agent } else { &world.bob_agent };

    let (_, cap1) = world.hub.get_capsule(winner_tok, &cap1_id).await;
    assert_eq!(cap1["capsule"]["status"], "accepted");
    assert_eq!(cap1["capsule"]["to_user"].as_str(), Some(winner_id.as_str()));

    // 严格只生成 1 条派活给胜者，败者队列为 0
    let (_, w_pend) = winner_agent.poll_pending().await;
    let (_, l_pend) = loser_agent.poll_pending().await;
    assert_eq!(w_pend["dispatches"].as_array().unwrap().len(), 1);
    assert_eq!(l_pend["dispatches"].as_array().unwrap().len(), 0);

    // ===== 5B. 桌面端 REST API 并发抢单（爱丽丝 vs 小博）=====
    world
        .feishu
        .send_group_message(
            "ev_race_api",
            "om_race_api",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 桌面端API并发抢单测试",
            &[],
            None,
        )
        .await
        .expect("intake for api race");
    let cap2_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ((st_a, body_a), (st_b, body_b)) = tokio::join!(
        world.hub.claim_capsule(&world.alice.token, &cap2_id),
        world.hub.claim_capsule(&world.bob.token, &cap2_id),
    );
    let statuses = [st_a, st_b];
    assert!(
        statuses.contains(&StatusCode::OK) && statuses.contains(&StatusCode::CONFLICT),
        "桌面端并发抢单必须严格一 200 OK、一 409 CONFLICT：alice=({st_a},{body_a}), bob=({st_b},{body_b})"
    );
}

#[tokio::test]
async fn fault_6_cancel_races_prevent_resurrection() {
    let mut world = SimulationWorld::bootstrap().await;

    // ===== 6A. 分析中卡片取消 vs 假 Agent 并发迟到回报（防复活）=====
    world
        .feishu
        .send_group_message(
            "ev_crace_1",
            "om_crace_1",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 取消竞态防复活演练一",
            &[],
            None,
        )
        .await
        .expect("intake 6A");
    let rec1_id = world.feishu.bitable_records()[0].record_id.clone();
    let card1_mid = world
        .feishu
        .latest_card_for_parent("om_crace_1")
        .unwrap()
        .message_id;
    let cap1_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = world
        .feishu
        .click_card_button(&card1_mid, "认领并分析", &world.alice.open_id)
        .await
        .unwrap();
    let disp1 = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;

    // 原提单人点击取消
    let cancel_cb = world
        .feishu
        .click_card_button(&card1_mid, "取消", "ou_pm_unbound")
        .await
        .expect("reporter cancel in 6A");
    assert_eq!(cancel_cb["toast"]["type"], "info");

    // 紧接着假 Agent 迟到回报 analysis_ready 与 completed -> 必须全部被忽略（ignored="cancelled"），严禁复活卡片/胶囊！
    let (st_late1, val_late1) = world
        .alice_agent
        .report_result(
            &disp1.dispatch_id,
            &disp1.task_id,
            "analysis_ready",
            "支付网关",
            "fix/late",
            "迟到的分析结果，绝不能复活已取消胶囊",
        )
        .await;
    assert_eq!(st_late1, StatusCode::OK);
    assert_eq!(
        val_late1["ignored"],
        json!("cancelled"),
        "取消后迟到的 analysis_ready 必须被忽略：{val_late1}"
    );

    let (st_late2, val_late2) = world
        .alice_agent
        .report_result(
            &disp1.dispatch_id,
            &disp1.task_id,
            "completed",
            "支付网关",
            "fix/late",
            "迟到的完成回报，绝不能复活已取消胶囊",
        )
        .await;
    assert_eq!(st_late2, StatusCode::OK);
    assert_eq!(
        val_late2["ignored"],
        json!("cancelled"),
        "取消后迟到的 completed 必须被忽略：{val_late2}"
    );

    // 假 Agent 消费 cancel 指令并置本地任务为 Stopped
    let acked = world.alice_agent.process_decided_actions().await;
    assert!(acked.iter().any(|(d, _)| d == &disp1.dispatch_id));

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap1_id,
            record_id: &rec1_id,
            card_mid: &card1_mid,
            capsule_status: "cancelled",
            to_user: Some(&world.alice.id),
            card_stage: "cancelled",
            card_template: "grey",
            bitable_status: "已取消",
            buttons_empty: Some(true),
            required_buttons: &[],
            unconsumed_tokens: Some(0),
            outbox_empty: true,
            agent_task: Some((&world.alice_agent, &disp1.task_id, TaskStatus::Stopped)),
        },
        Duration::from_secs(5),
    )
    .await;

    // ===== 6B. S5「开始执行」 vs 桌面端「取消」并发竞态 + 双人并发取消 =====
    world
        .feishu
        .send_group_message(
            "ev_crace_2",
            "om_crace_2",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay S5执行与桌面取消并发竞态",
            &[],
            None,
        )
        .await
        .expect("intake 6B");
    let rec2_id = world.feishu.bitable_records()[1].record_id.clone();
    let card2_mid = world
        .feishu
        .latest_card_for_parent("om_crace_2")
        .unwrap()
        .message_id;
    let cap2_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = world
        .feishu
        .click_card_button(&card2_mid, "认领并分析", &world.alice.open_id)
        .await
        .unwrap();
    let disp2 = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;
    let (rst2, _) = world
        .alice_agent
        .report_result(
            &disp2.dispatch_id,
            &disp2.task_id,
            "analysis_ready",
            "支付网关",
            "fix/s5-race",
            "分析完成等待确认执行",
        )
        .await;
    assert_eq!(rst2, StatusCode::OK);

    let exec_btn = world
        .feishu
        .find_button(&card2_mid, "开始执行")
        .expect("S5 开始执行按钮");

    // 并发赛跑：爱丽丝在飞书点「开始执行」 vs 管理员在桌面端调「取消胶囊」
    let (exec_res, (desk_st, desk_val)) = tokio::join!(
        world.feishu.click_card_token(
            &card2_mid,
            &exec_btn.place_id,
            exec_btn.dm,
            &exec_btn.token,
            &world.alice.open_id,
        ),
        world
            .hub
            .cancel_capsule(&world.admin.token, &cap2_id, Some("并发取消测试")),
    );
    let exec_cb = exec_res.expect("exec click ack");
    let exec_won = exec_cb["toast"]["type"] == "success";
    let desk_won = desk_st == StatusCode::OK;
    assert!(
        exec_won || desk_won,
        "并发竞态中至少一方必须成功落地：exec={exec_cb}, desk=({desk_st},{desk_val})"
    );
    // 无论哪方先抢到锁，若 desktop 取消已胜出，四端最终必须严格停留在 cancelled；若 exec 先胜出但 desktop 紧跟取消，同样最终收敛为 cancelled
    if !desk_won {
        let (xst, _) = world
            .hub
            .cancel_capsule(&world.admin.token, &cap2_id, Some("补取消收敛"))
            .await;
        assert_eq!(xst, StatusCode::OK);
    }
    let _ = world.alice_agent.process_decided_actions().await;

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &cap2_id,
            record_id: &rec2_id,
            card_mid: &card2_mid,
            capsule_status: "cancelled",
            to_user: Some(&world.alice.id),
            card_stage: "cancelled",
            card_template: "grey",
            bitable_status: "已取消",
            buttons_empty: Some(true),
            required_buttons: &[],
            unconsumed_tokens: Some(0),
            outbox_empty: true,
            agent_task: None,
        },
        Duration::from_secs(6),
    )
    .await;

    // ===== 6C. 双人并发点同一取消按钮（认领人 + 原提单人）=====
    world
        .feishu
        .send_group_message(
            "ev_crace_3",
            "om_crace_3",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 双人并发取消防重",
            &[],
            None,
        )
        .await
        .expect("intake 6C");
    let card3_mid = world
        .feishu
        .latest_card_for_parent("om_crace_3")
        .unwrap()
        .message_id;
    let cancel_btn = world
        .feishu
        .find_button(&card3_mid, "取消")
        .expect("pool cancel btn");
    let (c1, c2) = tokio::join!(
        world.feishu.click_card_token(
            &card3_mid,
            &cancel_btn.place_id,
            cancel_btn.dm,
            &cancel_btn.token,
            "ou_pm_unbound",
        ),
        world.feishu.click_card_token(
            &card3_mid,
            &cancel_btn.place_id,
            cancel_btn.dm,
            &cancel_btn.token,
            &world.admin.open_id,
        ),
    );
    let cb1 = c1.expect("c1 ack");
    let cb2 = c2.expect("c2 ack");
    assert_ne!(cb1["toast"]["type"], "error");
    assert_ne!(cb2["toast"]["type"], "error");
    assert_eq!(world.feishu.card(&card3_mid).unwrap().template, "grey");
}

#[tokio::test]
async fn fault_7_unauthorized_access_matrix_and_audit() {
    let mut world = SimulationWorld::bootstrap().await;

    // ===== 7A. 私有项目隔离：非成员定向指派、池查询、桌面认领与卡片认领一律拦截 =====
    world
        .feishu
        .send_group_message(
            "ev_auth_sec_dir",
            "om_auth_sec_dir",
            &world.chat_id,
            "ou_admin",
            "#secret 尝试把私有项目指派给非成员小博",
            &[(&world.bob.open_id, &world.bob.display_name)],
            None,
        )
        .await
        .expect("unauthorized directed intake");
    let deny_dir_card = world
        .feishu
        .latest_card_for_parent("om_auth_sec_dir")
        .expect("应返回无权指派提示卡");
    assert_eq!(deny_dir_card.template, "orange");
    assert!(deny_dir_card.title.contains("无权指派"));
    assert_eq!(world.feishu.bitable_records().len(), 0);

    // 管理员合法提交私有项目池单
    world
        .feishu
        .send_group_message(
            "ev_auth_sec_pool",
            "om_auth_sec_pool",
            &world.chat_id,
            "ou_admin",
            "#secret 核心风控阈值微调",
            &[],
            None,
        )
        .await
        .expect("authorized secret pool intake");
    let sec_card_mid = world
        .feishu
        .latest_card_for_parent("om_auth_sec_pool")
        .unwrap()
        .message_id;
    let sec_cap_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.secret_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 非成员小博：查池 403、桌面认领 403、飞书卡片点认领被拒（warning）
    let (bob_pool_st, _) = world
        .hub
        .call_json(
            "GET",
            &format!("/api/capsules?box=pool&project_id={}", world.secret_project_id),
            Some(&world.bob.token),
            None,
        )
        .await;
    assert_eq!(bob_pool_st, StatusCode::FORBIDDEN);
    let (bob_claim_st, _) = world.hub.claim_capsule(&world.bob.token, &sec_cap_id).await;
    assert_eq!(bob_claim_st, StatusCode::FORBIDDEN);

    let bob_card_claim = world
        .feishu
        .click_card_button(&sec_card_mid, "认领并分析", &world.bob.open_id)
        .await
        .expect("bob unauthorized card claim");
    assert_eq!(bob_card_claim["toast"]["type"], "warning");
    assert_eq!(
        world
            .hub
            .list_capsules(&world.alice.token, "pool", Some(&world.secret_project_id))
            .await["capsules"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "越权点击认领后私有项目胶囊必须仍留在 pool"
    );

    // ===== 7B. 已认领胶囊取消权限矩阵：项目维护者/陌生人越权取消全部拒绝并写审计日志 =====
    world
        .feishu
        .send_group_message(
            "ev_auth_pay",
            "om_auth_pay",
            &world.chat_id,
            "ou_pm_unbound",
            "#pay 已认领胶囊越权防护演练",
            &[],
            None,
        )
        .await
        .expect("pay intake");
    let pay_rec_id = world.feishu.bitable_records()[1].record_id.clone();
    let pay_card_mid = world
        .feishu
        .latest_card_for_parent("om_auth_pay")
        .unwrap()
        .message_id;
    let pay_cap_id = world
        .hub
        .list_capsules(&world.alice.token, "pool", Some(&world.pay_project_id))
        .await["capsules"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = world
        .feishu
        .click_card_button(&pay_card_mid, "认领并分析", &world.alice.open_id)
        .await
        .unwrap();
    let alice_disp = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;

    // 1. 项目维护者（非管理员/非认领人/非提单人）点飞书卡片取消 -> warning + capsule.cancel_denied 审计
    let mnt_card_deny = world
        .feishu
        .click_card_button(&pay_card_mid, "取消", &world.maintainer.open_id)
        .await
        .expect("maintainer card cancel deny");
    assert_eq!(mnt_card_deny["toast"]["type"], "warning");
    assert!(
        mnt_card_deny["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("仅认领人、提单人或管理员")
    );

    // 2. 项目维护者调桌面端取消 API -> 403 + 第二条 capsule.cancel_denied 审计
    let (mnt_api_st, _) = world
        .hub
        .cancel_capsule(&world.maintainer.token, &pay_cap_id, Some("越权尝试"))
        .await;
    assert_eq!(mnt_api_st, StatusCode::FORBIDDEN);

    // 3. 未绑定陌生人（open_id != 原提单人）点飞书卡片取消 -> warning + 第三条审计
    let stranger_deny = world
        .feishu
        .click_card_button(&pay_card_mid, "取消", "ou_stranger")
        .await
        .expect("stranger card cancel deny");
    assert_eq!(stranger_deny["toast"]["type"], "warning");

    let denied_audits = world
        .hub
        .list_audit(&world.admin.token, Some("capsule.cancel_denied"))
        .await;
    let denied_for_cap: Vec<_> = denied_audits["logs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["target_id"] == pay_cap_id)
        .collect();
    assert!(
        denied_for_cap.len() >= 3,
        "三次越权取消尝试均应写入 capsule.cancel_denied 审计日志，实际={denied_for_cap:?}"
    );
    assert!(
        denied_audits["logs"].as_array().unwrap().iter().all(|l| l["action"] == "capsule.cancel_denied"),
        "按 action 过滤必须由服务端生效"
    );
    let claim_denied = world
        .hub
        .list_audit(&world.admin.token, Some("capsule.claim_denied"))
        .await;
    assert_eq!(
        claim_denied["logs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l["target_id"] == sec_cap_id)
            .count(),
        2,
        "桌面端与飞书卡片各一次越权认领都要留痕：{claim_denied}"
    );

    // ===== 7C. 跨成员派活劫持 & S5 确认执行越权拦截 =====
    // 小博尝试代报爱丽丝的派活结果 -> 403 Forbidden
    let (hijack_res_st, _) = world
        .bob_agent
        .call_json(
            "POST",
            &format!("/api/feishu/dispatches/{}/result", alice_disp.dispatch_id),
            Some(json!({
                "status": "completed",
                "task_id": "fake_hijack",
                "summary": "越权篡改结果"
            })),
        )
        .await;
    assert_eq!(hijack_res_st, StatusCode::FORBIDDEN);

    // 爱丽丝正常上报分析结果进入 S5，小博尝试代点「开始执行」 -> warning 拦截
    let (rst, _) = world
        .alice_agent
        .report_result(
            &alice_disp.dispatch_id,
            &alice_disp.task_id,
            "analysis_ready",
            "支付网关",
            "fix/auth-guard",
            "分析完成，等待本人确认执行",
        )
        .await;
    assert_eq!(rst, StatusCode::OK);

    let bob_exec_deny = world
        .feishu
        .click_card_button(&pay_card_mid, "开始执行", &world.bob.open_id)
        .await
        .expect("bob unauthorized execute");
    assert_eq!(bob_exec_deny["toast"]["type"], "warning");
    assert!(
        bob_exec_deny["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("仅任务执行成员本人")
    );
    let exec_denied = world
        .hub
        .list_audit(&world.admin.token, Some("capsule.execute_denied"))
        .await;
    assert_eq!(exec_denied["logs"].as_array().unwrap().len(), 1, "{exec_denied}");
    assert_eq!(exec_denied["logs"][0]["target_id"], pay_cap_id);

    // 爱丽丝本人正常点「开始执行」并完成，验证所有越权拦截后原流程仍健康闭环
    let alice_exec_ok = world
        .feishu
        .click_card_button(&pay_card_mid, "开始执行", &world.alice.open_id)
        .await
        .expect("alice authorized execute");
    assert_eq!(alice_exec_ok["toast"]["type"], "success");

    let exec_disp = world
        .alice_agent
        .wait_and_claim_dispatch(Duration::from_secs(5))
        .await;
    let (dst, _) = world
        .alice_agent
        .report_result(
            &exec_disp.dispatch_id,
            &exec_disp.task_id,
            "completed",
            "支付网关",
            "fix/auth-guard",
            "越权拦截验证后由本人正常完成",
        )
        .await;
    assert_eq!(dst, StatusCode::OK);

    assert_four_end_consistency(
        &world.feishu,
        &world.hub,
        &world.alice.token,
        ConsistencyExpectation {
            capsule_id: &pay_cap_id,
            record_id: &pay_rec_id,
            card_mid: &pay_card_mid,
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
