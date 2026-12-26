//! 全链路模拟测试脚手架统一入口（假飞书服务器 + 沙箱 Hub + 假 Agent + 四端一致性断言）。

#![allow(dead_code)]

pub mod assertions;
pub mod fake_agent;
pub mod fake_feishu;
pub mod sandbox_hub;

use std::time::Duration;

use fake_agent::FakeAgent;
use fake_feishu::FakeFeishuServer;
use sandbox_hub::SandboxHub;

pub struct SimUser {
    pub id: String,
    pub token: String,
    pub open_id: String,
    pub display_name: String,
}

/// 完整的全链路模拟世界：包含假飞书、真实沙箱 Hub 进程、5 名多角色成员、公开/私有两项目与双假 Agent。
pub struct SimulationWorld {
    pub feishu: FakeFeishuServer,
    pub hub: SandboxHub,
    pub admin: SimUser,
    pub alice: SimUser,
    pub bob: SimUser,
    pub maintainer: SimUser,
    pub outsider: SimUser,
    pub pay_project_id: String,
    pub secret_project_id: String,
    pub chat_id: String,
    pub chat_name: String,
    pub alice_agent: FakeAgent,
    pub bob_agent: FakeAgent,
}

impl SimulationWorld {
    pub async fn bootstrap() -> Self {
        let feishu = FakeFeishuServer::start().await;
        let chat_id = "oc_sim_prod_grp".to_string();
        let chat_name = "产研联调群".to_string();

        feishu.register_chat(
            &chat_id,
            &chat_name,
            &[
                ("ou_admin", "管理员老王"),
                ("ou_alice", "研发爱丽丝"),
                ("ou_bob", "研发小博"),
                ("ou_mnt", "维护者小陈"),
                ("ou_outsider", "外围小赵"),
                ("ou_pm_unbound", "产品小美"),
                ("ou_stranger", "陌生人路人甲"),
            ],
        );
        feishu.register_bitable("AppPaySim", "tblPaySim");
        feishu.register_bitable("AppSecretSim", "tblSecretSim");

        let hub = SandboxHub::start(&feishu.base_url).await;

        let (admin_tok, admin_id) = hub
            .setup("sim_admin", "管理员老王", "fake_admin_pw_123", "全链路演练团队")
            .await;
        let invite = hub.create_invite(&admin_tok, "member", 10).await;
        let (alice_tok, alice_id) = hub
            .register(&invite, "sim_alice", "研发爱丽丝", "fake_alice_pw_123")
            .await;
        let (bob_tok, bob_id) = hub
            .register(&invite, "sim_bob", "研发小博", "fake_bob_pw_123")
            .await;
        let (mnt_tok, mnt_id) = hub
            .register(&invite, "sim_mnt", "维护者小陈", "fake_mnt_pw_123")
            .await;
        let (out_tok, out_id) = hub
            .register(&invite, "sim_out", "外围小赵", "fake_out_pw_123")
            .await;

        // 1. 公开团队项目 `#pay`（团队成员可见，maintainer 担任项目维护者）
        let pay_project_id = hub
            .create_project(&admin_tok, "pay", "支付网关", "team")
            .await;
        hub.add_project_member(&admin_tok, &pay_project_id, &alice_id, "developer")
            .await;
        hub.add_project_member(&admin_tok, &pay_project_id, &bob_id, "developer")
            .await;
        hub.add_project_member(&admin_tok, &pay_project_id, &mnt_id, "maintainer")
            .await;

        // 2. 私有项目 `#secret`（仅管理员 + 爱丽丝可见，小博/外围小赵无权访问）
        let secret_project_id = hub
            .create_project(&admin_tok, "secret", "核心风控", "private")
            .await;
        hub.add_project_member(&admin_tok, &secret_project_id, &alice_id, "developer")
            .await;

        // 3. 在线写入团队飞书配置并等待沙箱 Hub 与假飞书建立真实 Protobuf WebSocket 长连接
        hub.save_feishu_config(
            &admin_tok,
            &feishu.state.app_id,
            &feishu.state.app_secret,
            true,
        )
        .await;
        feishu.wait_ws_connected(1, Duration::from_secs(10)).await;

        // 4. 走真实配对码单聊流绑定成员飞书身份（绝不直插数据库）
        for (idx, (tok, oid)) in [
            (&admin_tok, "ou_admin"),
            (&alice_tok, "ou_alice"),
            (&bob_tok, "ou_bob"),
            (&mnt_tok, "ou_mnt"),
            (&out_tok, "ou_outsider"),
        ]
        .into_iter()
        .enumerate()
        {
            let code = hub.pair_start(tok).await;
            feishu
                .send_dm_message(
                    &format!("ev_pair_{idx}"),
                    &format!("om_pair_{idx}"),
                    oid,
                    &format!("绑定 {code}"),
                )
                .await
                .expect("pair bind dm failed");
        }

        // 5. 为两项目绑定假飞书多维表（带收集表降级 URL 供权限收回演练使用）
        hub.create_bitable_binding(
            &admin_tok,
            &pay_project_id,
            "AppPaySim",
            "tblPaySim",
            "支付缺陷表",
            Some("https://sandbox.feishu.cn/share/base/form/pay_fallback"),
        )
        .await;
        hub.create_bitable_binding(
            &admin_tok,
            &secret_project_id,
            "AppSecretSim",
            "tblSecretSim",
            "风控缺陷表",
            Some("https://sandbox.feishu.cn/share/base/form/secret_fallback"),
        )
        .await;

        let alice_agent = FakeAgent::new(
            &hub.base_url,
            &alice_tok,
            &alice_id,
            "研发爱丽丝",
            "mac-alice",
            &[
                (&pay_project_id, "支付网关"),
                (&secret_project_id, "核心风控"),
            ],
        );
        let bob_agent = FakeAgent::new(
            &hub.base_url,
            &bob_tok,
            &bob_id,
            "研发小博",
            "mac-bob",
            &[(&pay_project_id, "支付网关")],
        );

        Self {
            feishu,
            hub,
            admin: SimUser {
                id: admin_id,
                token: admin_tok,
                open_id: "ou_admin".into(),
                display_name: "管理员老王".into(),
            },
            alice: SimUser {
                id: alice_id,
                token: alice_tok,
                open_id: "ou_alice".into(),
                display_name: "研发爱丽丝".into(),
            },
            bob: SimUser {
                id: bob_id,
                token: bob_tok,
                open_id: "ou_bob".into(),
                display_name: "研发小博".into(),
            },
            maintainer: SimUser {
                id: mnt_id,
                token: mnt_tok,
                open_id: "ou_mnt".into(),
                display_name: "维护者小陈".into(),
            },
            outsider: SimUser {
                id: out_id,
                token: out_tok,
                open_id: "ou_outsider".into(),
                display_name: "外围小赵".into(),
            },
            pay_project_id,
            secret_project_id,
            chat_id,
            chat_name,
            alice_agent,
            bob_agent,
        }
    }

    /// 等待 Hub bot_status 达到期望状态（如 `connected` / `unauthorized` / `failed`）。
    pub async fn wait_bot_state(&self, expected: &str, timeout: Duration) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let st = self.hub.bot_status(&self.admin.token).await;
            if st["status"]["state"].as_str() == Some(expected) {
                return st;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "等待 Hub 飞书长连接状态变为 `{expected}` 超时，当前快照={st}"
            );
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
}
