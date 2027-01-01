use super::*;
use axum::routing::{get, patch, post};
use devpulse_feishu::Brand;
use devpulse_feishu::collab::MessageSegment;
use devpulse_feishu::ws::{InboundCardAction, InboundMessage, MentionInfo};
use std::sync::{Arc, Mutex};

/// 模拟飞书：一张多维表记录 + 群卡片。
#[derive(Default)]
struct Feishu {
    records: Vec<Value>,
    /// (卡片消息 ID, 最新内容)
    cards: Vec<(String, String)>,
    /// 负责人列类型与是否允许多人
    assignee: (i64, bool),
}

struct Rig {
    hub: Hub,
    api: FeishuBotApi,
    feishu: Arc<Mutex<Feishu>>,
    base: String,
    http: reqwest::Client,
    seq: i64,
}

fn text(s: &str) -> MessageSegment {
    MessageSegment::Text(s.into())
}
fn at(id: &str) -> MessageSegment {
    MessageSegment::Mention { open_id: format!("ou_{id}"), name: id.into() }
}

impl Rig {
    async fn new(assignee: (i64, bool)) -> Self {
        let feishu = Arc::new(Mutex::new(Feishu { assignee, ..Default::default() }));
        let (f1, f2, f3, f4, f5, f6) = (feishu.clone(), feishu.clone(), feishu.clone(), feishu.clone(), feishu.clone(), feishu.clone());
        let mock = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t","expire":7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{a}/tables/{t}/fields",
                get(move || {
                    let (ty, multi) = f1.lock().unwrap().assignee;
                    async move {
                        Json(json!({"code":0,"data":{"items":[
                            {"field_id":"f1","field_name":"标题","type":1},{"field_id":"f2","field_name":"描述","type":1},
                            {"field_id":"f3","field_name":"状态","type":1},{"field_id":"f5","field_name":"提出人","type":11},
                            {"field_id":"f4","field_name":"负责人","type":ty,"property":{"multiple":multi}},
                        ]}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{a}/tables/{t}/records",
                post(move |Json(b): Json<Value>| {
                    let mut f = f2.lock().unwrap();
                    f.records.push(b["fields"].clone());
                    let id = format!("rec{}", f.records.len());
                    async move { Json(json!({"code":0,"data":{"record":{"record_id":id}}})) }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{a}/tables/{t}/records/{r}",
                get(move |Path((_, _, r)): Path<(String, String, String)>| {
                    let i: usize = r.trim_start_matches("rec").parse().unwrap();
                    let v = f3.lock().unwrap().records[i - 1].clone();
                    async move { Json(json!({"code":0,"data":{"record":{"record_id":r,"fields":v}}})) }
                })
                .put(move |Path((_, _, r)): Path<(String, String, String)>, Json(b): Json<Value>| {
                    let i: usize = r.trim_start_matches("rec").parse().unwrap();
                    let mut f = f4.lock().unwrap();
                    for (k, v) in b["fields"].as_object().unwrap() {
                        f.records[i - 1][k] = v.clone();
                    }
                    async move { Json(json!({"code":0,"data":{"record":{"record_id":r}}})) }
                }),
            )
            .route("/open-apis/im/v1/messages/{m}/reactions", post(|| async { Json(json!({"code":0,"data":{}})) }))
            .route(
                "/open-apis/im/v1/messages/{m}/reply",
                post(move |Json(b): Json<Value>| {
                    let mut f = f5.lock().unwrap();
                    let id = format!("card{}", f.cards.len() + 1);
                    f.cards.push((id.clone(), b["content"].to_string()));
                    async move { Json(json!({"code":0,"data":{"message_id":id}})) }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{m}",
                patch(move |Path(m): Path<String>, Json(b): Json<Value>| {
                    let mut f = f6.lock().unwrap();
                    if let Some(c) = f.cards.iter_mut().find(|c| c.0 == m) {
                        c.1 = b["content"].to_string();
                    }
                    async move { Json(json!({"code":0,"data":{}})) }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, mock).await.unwrap() });
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let api = FeishuBotApi::with_base("cli", "s", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());
        {
            let db = hub.db();
            for (id, role) in [("boss", "admin"), ("pm", "member"), ("a", "member"), ("b", "member"), ("c", "member"), ("out", "member")] {
                db.execute("INSERT INTO users VALUES (?1,?1,?1,'h',?2,0,NULL)", params![id, role]).unwrap();
                db.execute(
                    "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES (?1,'ou_'||?1,?1,1,1)",
                    [id],
                )
                .unwrap();
            }
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p','pay','支付','private','boss',1,1)",
                [],
            )
            .unwrap();
            for id in ["pm", "a", "b", "c"] {
                db.execute("INSERT INTO hub_project_members VALUES ('p',?1,'developer',1)", [id]).unwrap();
            }
            db.execute(
                "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
                 VALUES ('bind','p','https://acme.feishu.cn/base/App?table=tbl','bitable','App','tbl','requirement','需求表',1,1,'boss',1,1)",
                [],
            )
            .unwrap();
        }
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let router = crate::app(hub.clone());
        tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
        Self { hub, api, feishu, base, http: reqwest::Client::new(), seq: 0 }
    }

    async fn call(&self, who: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        let tok = self.hub.issue_token(&self.hub.db(), who, None).unwrap();
        let r = self
            .http
            .request(method.parse().unwrap(), format!("{}{path}", self.base))
            .bearer_auth(tok)
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    fn message(&mut self, segs: &[MessageSegment]) -> InboundMessage {
        self.seq += 1;
        let mut raw = String::new();
        let mut mentions: Vec<MentionInfo> = Vec::new();
        for s in segs {
            match s {
                MessageSegment::Text(t) => raw.push_str(t),
                MessageSegment::Mention { open_id, name } => {
                    raw.push_str(&format!("@{name}"));
                    mentions.push(MentionInfo { key: String::new(), open_id: open_id.clone(), name: name.clone() });
                }
            }
        }
        InboundMessage {
            event_id: format!("ev{}", self.seq),
            message_id: format!("om{}_{}", self.seq, new_id()),
            parent_id: None,
            place: ChatPlace { id: "oc".into(), kind: ChatKind::Group, name: Some("群".into()) },
            sender_open_id: "ou_pm".into(),
            sender_name: Some("pm".into()),
            sender_type: "user".into(),
            from_self: false,
            text: raw,
            mentions_bot: true,
            reply_to_bot: false,
            other_mentions: mentions,
            segments: segs.to_vec(),
            create_time_ms: now_ms(),
        }
    }

    async fn say(&mut self, segs: &[MessageSegment]) -> InboundMessage {
        let m = self.message(segs);
        feishu_bot::handle_hub_message_for_test(&self.hub, &self.api, m.clone()).await;
        m
    }

    /// 标准三人协作单，返回父胶囊与三个子任务 ID。
    async fn split3(&mut self) -> (String, [String; 3]) {
        self.say(&[text("#pay 支付失败重试 "), at("a"), text(" 前端 重试按钮 "), at("b"), text(" 后端 幂等 "), at("c"), text(" 测试")]).await;
        let parent = self.one("SELECT id FROM capsules WHERE is_parent=1");
        let kid = |n: i64| self.one(&format!("SELECT id FROM capsules WHERE subtask_seq={n}"));
        let kids = [kid(1), kid(2), kid(3)];
        (parent, kids)
    }

    fn one(&self, sql: &str) -> String {
        self.hub.db().query_row(sql, [], |r| r.get::<_, rusqlite::types::Value>(0)).map_or(String::new(), |v| match v {
            rusqlite::types::Value::Text(t) => t,
            rusqlite::types::Value::Integer(i) => i.to_string(),
            _ => String::new(),
        })
    }

    fn status(&self, id: &str) -> String {
        self.one(&format!("SELECT status FROM capsules WHERE id='{id}'"))
    }

    async fn settle(&self) {
        settle(&self.hub).await;
        while feishu_sync::drain_writeback_outbox_once(&self.hub, &self.api).await > 0 {}
        settle(&self.hub).await;
    }

    /// 点击某胶囊当前卡片上的按钮。
    async fn click(&self, who: &str, capsule: &str, kind: &str) -> Value {
        let token = self.one(&format!(
            "SELECT token FROM feishu_capsule_card_tokens WHERE capsule_id='{capsule}' AND action_kind='{kind}' AND consumed_at IS NULL"
        ));
        assert!(!token.is_empty(), "{capsule} 没有 {kind} 按钮");
        self.click_token(who, &token).await
    }

    async fn click_token(&self, who: &str, token: &str) -> Value {
        let act = InboundCardAction {
            event_id: new_id(),
            operator_open_id: format!("ou_{who}"),
            operator_name: Some(who.into()),
            message_id: "card1".into(),
            place: ChatPlace { id: "oc".into(), kind: ChatKind::Group, name: None },
            token: token.into(),
        };
        feishu_bot::handle_hub_card_action(&self.hub, &self.api, act).await.unwrap_or(Value::Null)
    }

    fn people(&self) -> BTreeSet<String> {
        self.feishu.lock().unwrap().records[0]["负责人"]
            .as_array()
            .map(|a| a.iter().map(|p| p["id"].as_str().unwrap().to_string()).collect())
            .unwrap_or_default()
    }

    fn poll(&self, people: &[&str], closed: bool) {
        let r = self.one("SELECT source_ref FROM capsules WHERE is_parent=1");
        let item = devpulse_feishu::parser::HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: r,
            source_url: "https://acme.feishu.cn/x".into(),
            title: "支付失败重试".into(),
            body: "正文".into(),
            table_id: Some("tbl".into()),
            table_name: None,
            record_id: Some("rec1".into()),
            assignee_open_ids: people.iter().map(|s| format!("ou_{s}")).collect(),
            assignee_name: None,
            raw_assignee_name: None,
            reporter_name: None,
            reporter_open_id: None,
            priority: None,
            feishu_status: Some(if closed { "已关闭" } else { "处理中" }.into()),
            is_closed: closed,
            file_type: None,
        };
        feishu_sync::apply_source_items_with_options(&self.hub, "p", "bind", "需求表", "App", &[item], false).unwrap();
    }
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| format!("ou_{s}")).collect()
}

#[tokio::test]
async fn group_message_with_three_people_creates_one_record_one_parent_and_three_subtasks() {
    let mut r = Rig::new((11, true)).await;
    let segs = [text("#pay 支付失败重试 "), at("a"), text(" 前端 重试按钮 "), at("b"), text(" 后端 幂等 "), at("ghost"), text(" 测试")];
    let m = r.say(&segs).await;
    let titles: Vec<String> = {
        let db = r.hub.db();
        let mut st = db.prepare("SELECT title||'|'||status||'|'||COALESCE(to_user,'') FROM capsules ORDER BY no").unwrap();
        st.query_map([], |x| x.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(titles, ["支付失败重试|tracking|", "前端：重试按钮|open|a", "后端：幂等|open|b", "测试：支付失败重试|pool|"]);
    assert_eq!(r.feishu.lock().unwrap().records.len(), 1);
    assert_eq!(r.people(), set(&["a", "b", "ghost"]));
    {
        let f = r.feishu.lock().unwrap();
        assert_eq!(f.cards.len(), 4, "一张需求卡加三张子任务卡");
        assert!(f.cards[0].1.contains("取消整单") && f.cards[0].1.contains("0/3"));
        assert!(f.cards[1].1.contains("属于需求 H-1") && f.cards[1].1.contains("取消子任务"));
    }
    assert_eq!(r.one("SELECT COUNT(*) FROM feishu_dispatches"), "0", "不得自动启动任何本机任务");
    let body = r.one("SELECT body FROM capsules WHERE subtask_seq=1");
    assert!(body.starts_with("负责：前端\n重试按钮") && body.contains("需求单 H-1"));

    // 同一条消息重复投递、60 秒内换个顺序重发，都不再建单
    feishu_bot::handle_hub_message_for_test(&r.hub, &r.api, m).await;
    assert_eq!(r.one("SELECT COUNT(*) FROM capsules"), "4");
    r.say(&segs).await;
    assert_eq!(r.one("SELECT COUNT(*) FROM capsules"), "4");
    assert_eq!(r.feishu.lock().unwrap().records.len(), 1);
}

#[tokio::test]
async fn intake_limits_switch_permission_and_cc() {
    let mut r = Rig::new((11, true)).await;
    // 9 人：拦截，不写表
    let mut nine = vec![text("#pay 大需求 ")];
    for i in 0..9 {
        nine.push(at(&format!("x{i}")));
        nine.push(text(" "));
    }
    r.say(&nine).await;
    assert_eq!((r.feishu.lock().unwrap().records.len(), r.one("SELECT COUNT(*) FROM capsules").as_str()), (0, "0"));
    assert!(r.feishu.lock().unwrap().cards[0].1.contains("一次最多拆给 8 人"));
    // 8 人可以
    nine.truncate(17);
    r.say(&nine).await;
    assert_eq!(r.one("SELECT COUNT(*) FROM capsules WHERE parent_id IS NOT NULL"), "8");
    // 有人无项目权限：整单拒绝
    r.say(&[text("#pay 对账 "), at("a"), text(" "), at("out")]).await;
    assert_eq!(r.feishu.lock().unwrap().records.len(), 1);
    assert!(r.feishu.lock().unwrap().cards.last().unwrap().1.contains("未生成协作单"));
    // 抄送后只剩一人：普通单人提单，且负责人是未抄送的那位
    r.say(&[text("#pay 导出报错 抄送 "), at("a"), text(" "), at("b"), text(" 看下 ")]).await;
    assert_eq!(r.one("SELECT COUNT(*) FROM capsules WHERE is_parent=1"), "1");
    // /fix 不直接启动本机任务
    r.say(&[text("#pay /fix 修复回调 "), at("a"), text(" "), at("b")]).await;
    assert_eq!(r.one("SELECT COUNT(*) FROM feishu_dispatches"), "0");
    assert_eq!(r.one("SELECT title FROM capsules WHERE is_parent=1 ORDER BY no DESC LIMIT 1"), "修复回调");
    // 关闭开关：回到只取首位
    let (st, v) = r.call("boss", "PUT", "/api/projects/p", json!({"multi_assignee_enabled": false})).await;
    assert_eq!((st, &v["project"]["multi_assignee_enabled"]), (200, &json!(false)));
    r.say(&[text("#pay 首页白屏问题 "), at("a"), text(" "), at("b")]).await;
    assert_eq!(r.one("SELECT to_user||is_parent||COALESCE(parent_id,'') FROM capsules ORDER BY no DESC LIMIT 1"), "a0");
    assert!(r.feishu.lock().unwrap().cards.last().unwrap().1.contains("其余 1 人未生成子任务"));
}

#[tokio::test]
async fn parent_closes_only_after_every_subtask_and_writes_all_people_back() {
    let mut r = Rig::new((11, true)).await;
    let (p, k) = r.split3().await;
    // 有人在表里手动加了一位外部人员，回写不得删掉
    r.feishu.lock().unwrap().records[0]["负责人"].as_array_mut().unwrap().push(json!({"id":"ou_extra"}));
    for (i, who) in ["a", "b"].iter().enumerate() {
        assert_eq!(r.call(who, "POST", &format!("/api/capsules/{}/status", k[i]), json!({"status":"accepted"})).await.0, 200);
        assert_eq!(r.call(who, "POST", &format!("/api/capsules/{}/status", k[i]), json!({"status":"done","note":"好了"})).await.0, 200);
    }
    assert_eq!(r.status(&p), "tracking");
    r.settle().await;
    let state = r.feishu.lock().unwrap().records[0]["状态"].as_str().unwrap().to_string();
    assert!(!state.contains("完成") && !state.contains("验收"), "未全部完成不得写完成：{state}");
    // 父胶囊不能直接认领、完成
    assert_eq!(r.call("pm", "POST", &format!("/api/capsules/{p}/status"), json!({"status":"done"})).await.0, 409);
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{p}/claim"), json!({})).await.0, 409);
    // 第三人释放后由 a 认领并完成
    assert_eq!(r.call("c", "POST", &format!("/api/capsules/{}/release", k[2]), json!({})).await.0, 200);
    assert_eq!(r.status(&k[2]), "pool");
    r.settle().await;
    assert_eq!(r.people(), set(&["a", "b", "extra"]));
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{}/claim", k[2]), json!({})).await.0, 200);
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{}/status", k[2]), json!({"status":"done"})).await.0, 200);
    assert_eq!(r.status(&p), "done");
    r.settle().await;
    let f = r.feishu.lock().unwrap();
    assert_ne!(f.records[0]["状态"].as_str().unwrap(), state);
    assert!(f.cards[0].1.contains("3/3"));
    drop(f);
    // 重新打开一个子任务，需求回到进行中
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{}/status", k[2]), json!({"status":"open"})).await.0, 403);
    assert_eq!(r.call("pm", "POST", &format!("/api/capsules/{}/status", k[2]), json!({"status":"open"})).await.0, 200);
    assert_eq!(r.status(&p), "tracking");
}

#[tokio::test]
async fn cancel_rules_for_owner_reporter_and_whole_order() {
    let mut r = Rig::new((11, true)).await;
    let (p, k) = r.split3().await;
    // 旧客户端的「退回」等同释放，不会让子任务停在无法收尾的状态
    assert_eq!(r.call("c", "POST", &format!("/api/capsules/{}/status", k[2]), json!({"status":"declined"})).await.0, 200);
    assert_eq!((r.status(&k[2]).as_str(), r.status(&p).as_str()), ("pool", "tracking"));
    // 负责人不能取消，只能释放
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{}/cancel", k[0]), json!({})).await.0, 403);
    let v = r.click("a", &k[0], "cancel_intake").await;
    assert!(v.to_string().contains("仅提单人或管理员可取消子任务"));
    assert_eq!(r.status(&k[0]), "open");
    // 提单人取消一个，完成其余两个 → 需求完成
    assert_eq!(r.call("pm", "POST", &format!("/api/capsules/{}/cancel", k[0]), json!({})).await.0, 200);
    r.call("b", "POST", &format!("/api/capsules/{}/status", k[1]), json!({"status":"accepted"})).await;
    r.call("b", "POST", &format!("/api/capsules/{}/status", k[1]), json!({"status":"done"})).await;
    assert_eq!(r.status(&p), "tracking");
    // 非提单人不能取消整单；提单人需二次确认
    assert!(r.click("a", &p, "collab_cancel").await.to_string().contains("仅提单人"));
    r.click("pm", &p, "collab_cancel").await;
    assert_eq!(r.status(&p), "tracking");
    r.click("pm", &p, "collab_cancel_yes").await;
    assert_eq!([r.status(&p), r.status(&k[0]), r.status(&k[1]), r.status(&k[2])], ["cancelled", "cancelled", "done", "cancelled"]);
    // 整单重新打开：只恢复被连带取消的那个
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{p}/status"), json!({"status":"open"})).await.0, 409);
    assert_eq!(r.call("pm", "POST", &format!("/api/capsules/{p}/status"), json!({"status":"open"})).await.0, 200);
    assert_eq!([r.status(&p), r.status(&k[0]), r.status(&k[1])], ["tracking", "cancelled", "done"]);
    assert_ne!(r.status(&k[2]), "cancelled");
    // 全部子任务取消 → 需求取消
    assert_eq!(r.call("pm", "POST", &format!("/api/capsules/{p}/cancel"), json!({"reason":"不做了"})).await.0, 200);
    assert_eq!(r.status(&p), "cancelled");
}

#[tokio::test]
async fn reserved_subtask_waits_for_binding_or_reporter_release() {
    let mut r = Rig::new((11, true)).await;
    r.hub.db().execute("DELETE FROM feishu_member_bindings WHERE user_id IN ('b','c')", []).unwrap();
    let (p, k) = r.split3().await;
    let (st, v) = r.call("a", "POST", &format!("/api/capsules/{}/claim", k[1]), json!({})).await;
    assert_eq!(st, 409, "{v}");
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{}/release", k[1]), json!({})).await.0, 409, "无关成员不能退回预留");
    // 提单人退回后任何成员可认领
    assert_eq!(r.call("pm", "POST", &format!("/api/capsules/{}/release", k[1]), json!({})).await.0, 200);
    assert_eq!(r.call("a", "POST", &format!("/api/capsules/{}/claim", k[1]), json!({})).await.0, 200);
    // 绑定后自动转为待接手
    {
        let mut db = r.hub.db();
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('c','ou_c','c',1,1)", []).unwrap();
        feishu_sync::requeue_unbound_assignee_claims_in_tx(&tx, "c", "ou_c", "c").unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(r.status(&k[2]), "open");
    assert_eq!(r.status(&p), "tracking");
}

#[tokio::test]
async fn stopping_the_agent_keeps_the_subtask_with_its_owner() {
    let mut r = Rig::new((11, true)).await;
    let (p, k) = r.split3().await;
    r.hub.db().execute("UPDATE capsules SET status='accepted' WHERE id=?1", [&k[0]]).unwrap();
    let dispatch = |id: &str| {
        r.hub.db().execute(
            "INSERT INTO feishu_dispatches(id,target_user_id,sender_open_id,chat_id,chat_type,message_id,prompt,capsule_id,status,mode,created_at,updated_at)
             VALUES (?1,'a','ou_pm','oc','group',?1,?2,?3,'running','execute',1,1)",
            params![id, "#H-2 干活", k[0]],
        ).unwrap();
    };
    dispatch("d1");
    let (st, v) = r.call("a", "POST", "/api/feishu/dispatches/d1/result", json!({"status":"cancelled","summary":"停"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(r.status(&k[0]), "accepted");
    assert_eq!(r.one(&format!("SELECT card_stage FROM feishu_capsule_cards WHERE capsule_id='{}'", k[0])), "claimed_idle");
    dispatch("d2");
    let (st, _) = r.call("a", "POST", "/api/feishu/dispatches/d2/result", json!({"status":"completed","summary":"改好了"})).await;
    assert_eq!(st, 200);
    assert_eq!((r.status(&k[0]).as_str(), r.status(&p).as_str()), ("done", "tracking"));
}

#[tokio::test]
async fn closed_record_reminds_reporter_once_and_never_touches_subtasks() {
    let mut r = Rig::new((11, true)).await;
    let (p, k) = r.split3().await;
    r.poll(&["a", "b"], true);
    r.poll(&["a", "b"], true);
    assert_eq!(k.iter().map(|id| r.status(id)).collect::<Vec<_>>(), ["open", "open", "open"]);
    assert_eq!(r.status(&p), "tracking");
    assert_eq!(r.one("SELECT COUNT(*) FROM events WHERE user_id='pm' AND kind='capsule_comment'"), "1");
    assert_eq!(r.one("SELECT COUNT(*) FROM events WHERE user_id<>'pm' AND kind='capsule_comment'"), "0");
    let (_, v) = r.call("pm", "GET", &format!("/api/capsules/{p}"), json!({})).await;
    let notes = v["capsule"]["collab_notice"].to_string();
    assert!(notes.contains("移除 1 人") && notes.contains("3 项子任务未完成"), "{notes}");
}

#[tokio::test]
async fn lists_activity_and_old_clients() {
    let mut r = Rig::new((11, true)).await;
    let (p, k) = r.split3().await;
    let ids = |v: &Value| -> BTreeSet<String> {
        v["capsules"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
    };
    // 旧客户端：看不到父胶囊，子任务与普通胶囊无异
    let (_, old) = r.call("pm", "GET", "/api/capsules?box=outbox", json!({})).await;
    assert_eq!(ids(&old), k.iter().cloned().collect());
    // 新客户端：发出的需求只占一行，收到的仍是子任务
    let (_, tree) = r.call("pm", "GET", "/api/capsules?box=outbox&view=tree", json!({})).await;
    assert_eq!(ids(&tree), BTreeSet::from([p.clone()]));
    assert_eq!(tree["capsules"][0]["progress"]["total"], 3);
    let (_, inbox) = r.call("a", "GET", "/api/capsules?box=inbox&view=tree", json!({})).await;
    assert_eq!(ids(&inbox), BTreeSet::from([k[0].clone()]));
    assert_eq!(inbox["capsules"][0]["parent"]["id"], json!(p));
    let (_, col) = r.call("c", "GET", "/api/capsules?box=collab", json!({})).await;
    assert_eq!(ids(&col), BTreeSet::from([p.clone()]));
    assert_eq!(ids(&r.call("out", "GET", "/api/capsules?box=collab", json!({})).await.1).len(), 0);
    // 同项目成员可看彼此的子任务，项目外不行
    assert_eq!(r.call("c", "GET", &format!("/api/capsules/{}", k[0]), json!({})).await.0, 200);
    assert_eq!(r.call("out", "GET", &format!("/api/capsules/{p}"), json!({})).await.0, 403);
    // 动态：树形只有一条需求，旧视图按子任务
    let refs = |v: &Value| -> BTreeSet<String> {
        v["items"].as_array().or(v["activity"].as_array()).unwrap().iter().filter_map(|c| c["ref_id"].as_str().map(str::to_string)).collect()
    };
    let (_, act) = r.call("a", "GET", "/api/activity?view=tree&scope=mine", json!({})).await;
    assert!(refs(&act).contains(&p) && !refs(&act).contains(&k[0]), "{act}");
    let (_, act) = r.call("a", "GET", "/api/activity", json!({})).await;
    assert!(refs(&act).contains(&k[0]) && !refs(&act).contains(&p));
    // 改标题
    assert_eq!(r.call("a", "PATCH", &format!("/api/capsules/{}/title", k[0]), json!({"title":"新标题"})).await.0, 200);
    assert_eq!(r.call("b", "PATCH", &format!("/api/capsules/{}/title", k[0]), json!({"title":"越权"})).await.0, 403);
    // 按来源认领：需求单转到本人的子任务
    let rf = r.one("SELECT source_ref FROM capsules WHERE is_parent=1");
    let (st, v) = r.call("b", "POST", "/api/capsules/claim-by-source", json!({"project_id":"p","source_ref":rf})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!((r.status(&k[1]).as_str(), r.status(&p).as_str()), ("accepted", "tracking"));
}

#[tokio::test]
async fn restricted_assignee_columns_degrade_with_notice() {
    // 人员列只允许一位：只写首位并提示
    let mut r = Rig::new((11, false)).await;
    let (p, _) = r.split3().await;
    r.settle().await;
    assert_eq!(r.people(), set(&["a"]));
    assert!(r.one(&format!("SELECT source_meta_json FROM capsules WHERE id='{p}'")).contains("只允许一位成员"));
    // 文本列：写全部姓名
    let mut r = Rig::new((1, true)).await;
    r.split3().await;
    r.settle().await;
    assert_eq!(r.feishu.lock().unwrap().records[0]["负责人"], json!("a、b、c"));
}

#[tokio::test]
async fn backup_keeps_the_tree() {
    let mut r = Rig::new((11, true)).await;
    let (p, _) = r.split3().await;
    let (_, payload) = replica::export_private_project_l2_payload(&r.hub.db(), "p").unwrap();
    let dst = Hub::open(std::path::Path::new(":memory:")).unwrap();
    dst.db().execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    recovery::materialize_capsules(&dst.db(), payload["capsules"].as_array().unwrap(), &[]).unwrap();
    let db = dst.db();
    assert!(is_parent(&db, &p).unwrap());
    assert_eq!(progress(&db, &p).unwrap().total, 3);
    let seqs: String = db
        .query_row("SELECT group_concat(subtask_seq||role_label) FROM (SELECT * FROM capsules WHERE parent_id=?1 ORDER BY subtask_seq)", [&p], |x| x.get(0))
        .unwrap();
    assert_eq!(seqs, "1前端,2后端,3测试");
    // 只恢复了部分子任务：即使已有的都完成，也不能当作需求完成
    db.execute("DELETE FROM capsules WHERE subtask_seq=3", []).unwrap();
    db.execute("UPDATE capsules SET status='done' WHERE parent_id=?1", [&p]).unwrap();
    drop(db);
    settle(&dst).await;
    assert_eq!(dst.db().query_row("SELECT status FROM capsules WHERE id=?1", [&p], |x| x.get::<_, String>(0)).unwrap(), "tracking");
}

#[test]
fn v9_database_upgrades_with_backup_and_keeps_single_capsules() {
    let dir = std::env::temp_dir().join(new_id());
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("hub.db");
    {
        let h = Hub::open(&path).unwrap();
        h.db()
            .execute_batch(
                "DROP INDEX idx_capsules_parent; DROP INDEX idx_capsules_is_parent;
                 ALTER TABLE capsules DROP COLUMN parent_id; ALTER TABLE capsules DROP COLUMN is_parent;
                 ALTER TABLE capsules DROP COLUMN subtask_seq; ALTER TABLE capsules DROP COLUMN role_label;
                 ALTER TABLE capsules DROP COLUMN cancelled_with_parent;
                 ALTER TABLE hub_projects DROP COLUMN multi_assignee_enabled;
                 INSERT INTO users VALUES ('u','u','u','h','admin',0,NULL);
                 INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p','p','p','team','u',1,1);
                 INSERT INTO capsules(id,no,from_user,to_user,title,body,status,project_id,created_at,updated_at) VALUES ('c',7,'u','u','旧单','b','accepted','p',1,1);
                 PRAGMA user_version=9;",
            )
            .unwrap();
    }
    let h = Hub::open(&path).unwrap();
    let db = h.db();
    let row: (i64, Option<String>, String) =
        db.query_row("SELECT is_parent,parent_id,status FROM capsules WHERE id='c'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(row, (0, None, "accepted".into()));
    assert!(project_enabled(&db, "p"), "升级后默认开启");
    assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), crate::upgrade::VERSION);
    assert!(std::fs::read_dir(&dir).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().contains(&format!("pre-v{}", crate::upgrade::VERSION))));
    drop(db);
    drop(h);
    std::fs::remove_dir_all(dir).unwrap();
}
