//! 四端状态一致性统一断言器：
//! 1. 假飞书多维表（Bitable Record：标题、状态、负责人、提出人、处理说明）
//! 2. 假飞书群卡片（Card Message：颜色模板、按钮集、终态零按钮）
//! 3. 沙箱 Hub（胶囊状态、认领人、卡片阶段、未消费旧令牌计数、Outbox 排空状态）
//! 4. 假 Agent（本地 SQLite `TaskStatus`、活跃派活清理状态）

#![allow(dead_code)]

use std::time::Duration;

use axum::http::StatusCode;
use devpulse_core::model::TaskStatus;

use crate::e2e_harness::fake_agent::FakeAgent;
use crate::e2e_harness::fake_feishu::FakeFeishuServer;
use crate::e2e_harness::sandbox_hub::SandboxHub;

pub struct ConsistencyExpectation<'a> {
    pub capsule_id: &'a str,
    pub record_id: &'a str,
    pub card_mid: &'a str,
    pub capsule_status: &'a str,
    pub to_user: Option<&'a str>,
    pub card_stage: &'a str,
    pub card_template: &'a str,
    pub bitable_status: &'a str,
    /// 若为 `Some(true)`，断言飞书卡片当前不存在任何交互按钮（用于终态 `done` / `cancelled`）。
    pub buttons_empty: Option<bool>,
    /// 必须存在的按钮文案子串列表。
    pub required_buttons: &'a [&'a str],
    /// 若为 `Some(n)`，断言 Hub 数据库中该胶囊未消费的 `feishu_capsule_card_tokens` 条数严格等于 `n`。
    pub unconsumed_tokens: Option<i64>,
    /// 是否要求 `bitable_writeback_outbox` 对该胶囊已排空（0 条滞留）。
    pub outbox_empty: bool,
    /// 可选断言：假 Agent 本机任务状态。
    pub agent_task: Option<(&'a FakeAgent, &'a str, TaskStatus)>,
}

/// 轮询等待异步 Outbox 与原位改卡收敛，然后执行严格四端一致性断言。
pub async fn assert_four_end_consistency(
    feishu: &FakeFeishuServer,
    hub: &SandboxHub,
    viewer_token: &str,
    exp: ConsistencyExpectation<'_>,
    timeout: Duration,
) {
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        match check_once(feishu, hub, viewer_token, &exp).await {
            Ok(()) => return,
            Err(diff) => {
                if tokio::time::Instant::now() >= deadline {
                    panic!(
                        "四端状态一致性断言在 {:?} 内未收敛（capsule={}, record={}, card={}）：\n{}",
                        timeout, exp.capsule_id, exp.record_id, exp.card_mid, diff
                    );
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        }
    }
}

async fn check_once(
    feishu: &FakeFeishuServer,
    hub: &SandboxHub,
    viewer_token: &str,
    exp: &ConsistencyExpectation<'_>,
) -> Result<(), String> {
    let mut errs: Vec<String> = Vec::new();

    // 1. 沙箱 Hub REST 胶囊态
    let (st, cap_resp) = hub.get_capsule(viewer_token, exp.capsule_id).await;
    if st != StatusCode::OK {
        errs.push(format!("Hub GET capsule 失败：HTTP {st} {cap_resp}"));
    } else {
        let cap = &cap_resp["capsule"];
        let got_status = cap["status"].as_str().unwrap_or("");
        if got_status != exp.capsule_status {
            errs.push(format!(
                "Hub 胶囊 status 不一致：期望={}, 实际={got_status}",
                exp.capsule_status
            ));
        }
        let got_to = cap["to_user"].as_str();
        if got_to != exp.to_user {
            errs.push(format!(
                "Hub 胶囊 to_user 不一致：期望={:?}, 实际={got_to:?}",
                exp.to_user
            ));
        }
    }

    // 2. 沙箱 Hub SQLite 内部不变量（只读检查 card_stage / outbox / card_tokens）
    {
        let db = hub.open_readonly_db();
        let stage: Option<String> = db
            .query_row(
                "SELECT card_stage FROM feishu_capsule_cards WHERE capsule_id=?1",
                [exp.capsule_id],
                |r| r.get(0),
            )
            .ok();
        if stage.as_deref() != Some(exp.card_stage) {
            errs.push(format!(
                "Hub feishu_capsule_cards.card_stage 不一致：期望={}, 实际={stage:?}",
                exp.card_stage
            ));
        }
        if exp.outbox_empty {
            let pending: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM bitable_writeback_outbox WHERE capsule_id=?1",
                    [exp.capsule_id],
                    |r| r.get(0),
                )
                .unwrap_or(-1);
            if pending != 0 {
                errs.push(format!(
                    "Hub bitable_writeback_outbox 仍有 {pending} 条未排空"
                ));
            }
        }
        if let Some(expected_toks) = exp.unconsumed_tokens {
            let live: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM feishu_capsule_card_tokens WHERE capsule_id=?1 AND consumed_at IS NULL",
                    [exp.capsule_id],
                    |r| r.get(0),
                )
                .unwrap_or(-1);
            if live != expected_toks {
                errs.push(format!(
                    "Hub 未消费卡片令牌数不一致：期望={expected_toks}, 实际={live}"
                ));
            }
        }
    }

    // 3. 假飞书群卡片态
    match feishu.card(exp.card_mid) {
        None => errs.push(format!("假飞书未找到卡片 {}", exp.card_mid)),
        Some(card) => {
            if card.template != exp.card_template {
                errs.push(format!(
                    "假飞书卡片颜色模板不一致：期望={}, 实际={}（title={}）",
                    exp.card_template, card.template, card.title
                ));
            }
            if let Some(empty) = exp.buttons_empty {
                if empty && !card.buttons.is_empty() {
                    let labels: Vec<&str> = card.buttons.iter().map(|b| b.label.as_str()).collect();
                    errs.push(format!("终态卡片不应残留按钮，实际={labels:?}"));
                } else if !empty && card.buttons.is_empty() {
                    errs.push("非终态卡片缺少交互按钮".into());
                }
            }
            for req_btn in exp.required_buttons {
                if !card.buttons.iter().any(|b| b.label.contains(req_btn)) {
                    let labels: Vec<&str> = card.buttons.iter().map(|b| b.label.as_str()).collect();
                    errs.push(format!(
                        "假飞书卡片缺少按钮 `{req_btn}`（现有={labels:?}）"
                    ));
                }
            }
        }
    }

    // 4. 假飞书多维表记录态
    match feishu.bitable_record(exp.record_id) {
        None => errs.push(format!("假飞书多维表未找到记录 {}", exp.record_id)),
        Some(rec) => {
            let got_bt_status = rec
                .fields
                .get("状态")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if got_bt_status != exp.bitable_status {
                errs.push(format!(
                    "假飞书多维表状态不一致：期望={}, 实际={got_bt_status}（fields={:?}）",
                    exp.bitable_status, rec.fields
                ));
            }
        }
    }

    // 5. 假 Agent 本机任务态
    if let Some((agent, tid, expected_status)) = exp.agent_task {
        let got = agent.task_status(tid);
        if got != expected_status {
            errs.push(format!(
                "假 Agent({}) 本地任务 {tid} 状态不一致：期望={expected_status:?}, 实际={got:?}",
                agent.display_name
            ));
        }
    }

    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}
