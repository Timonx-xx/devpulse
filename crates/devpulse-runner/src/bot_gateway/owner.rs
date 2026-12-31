use super::*;
use crate::DispatchInput;
use devpulse_core::{ids::new_id, model::NewTask};

fn check_chain(bot: &str, v: &Value, sent: i64) -> Result<()> {
    let chain = v["dispatch_chain"].as_array().cloned().unwrap_or_default();
    let hops = v["hop_count"].as_u64().unwrap_or(chain.len() as u64 + 1);
    if !(1..=2).contains(&hops)
        || chain.len() > 1
        || chain.iter().any(|id| id == bot)
        || sent.saturating_add(
            v["expire_if_unclaimed_ms"]
                .as_i64()
                .unwrap_or(300000)
                .clamp(0, 86400000),
        ) < now_ms()
    {
        return Err("LoopDetected or expired".into());
    }
    Ok(())
}
pub(super) async fn execute(
    e: &Arc<Engine>,
    binding: &Value,
    f: &Frame,
    v: &Value,
) -> Result<Value> {
    let bot = &f.bot;
    let op = v["action"]
        .as_str()
        .filter(|_| f.op == "rpc")
        .unwrap_or(&f.op)
        .trim_start_matches("owner/");
    if op == "devices" {
        let projects: Vec<_> = db(e)
            .list_projects()?
            .into_iter()
            .filter(|p| {
                p.local_path.is_some()
                    && binding["projects"].as_array().is_some_and(|ps| {
                        ps.iter()
                            .any(|a| a["remote"] == 1 && a["id"] == p.project.id)
                    })
            })
            .map(|p| json!({"id":p.project.id,"name":p.project.name}))
            .collect();
        if projects.is_empty() {
            return Err("disabled".into());
        }
        let agents: Vec<_> = e
            .agents_list()
            .into_iter()
            .filter(|a| a.enabled && a.builtin)
            .map(|a| a.id)
            .collect();
        return Ok(json!({"device_id":db(e).device_id(),"projects":projects,"agents":agents}));
    }
    if op == "tasks" || op == "start" {
        check_chain(bot, v, f.sent)?;
        let project = field(v, "project_id")?;
        let agent = field(v, "local_agent")?.trim().to_lowercase();
        if !e
            .agents_list()
            .iter()
            .any(|a| a.id == agent && a.enabled && a.builtin && !agent.starts_with("bot:"))
        {
            return Err("agent".into());
        }
        let prompt = clean(field(v, "text")?);
        if prompt.trim().is_empty() {
            return Err("empty".into());
        }
        let task = {
            let mut s = db(e);
            s.bot_grant(bot, project, true)?;
            s.bot_limit(bot)?;
            if v["target_device_id"]
                .as_str()
                .is_some_and(|t| t != s.device_id())
                || s.get_project(project)?.local_path.is_none()
            {
                return Err("device".into());
            }
            let trace = v["origin_trace_id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(new_id);
            if s.bot_trace(&trace)?.is_some() {
                return Err("LoopDetected".into());
            }
            let input: NewTask = serde_json::from_value(
                json!({"project_id":project,"engine":agent,"workspace_mode":"worktree","title":crate::engine::auto_title(&prompt),"source":{"kind":"private_bot","name":binding["profile"]["name"]}}),
            )?;
            let t = s.create_task(&input)?.task;
            s.bot_mark_remote(&t.id, bot, &trace)?;
            t
        };
        let input = DispatchInput {
            text: prompt,
            model: v["model"].as_str().map(str::to_owned),
            effort: v["effort"].as_str().map(str::to_owned),
            ..Default::default()
        };
        e.dispatch(&task.id, input).await?;
        return Ok(json!({"task_id":task.id}));
    }
    let id = field(v, "task_id")?;
    let detail = {
        let s = db(e);
        if s.bot_remote(id)?.as_deref() != Some(bot) {
            return Err("owner".into());
        }
        let t = s.get_task(id)?;
        s.bot_grant(bot, t.project_id.as_deref().ok_or("project")?, true)?;
        s.task_detail(id)?
    };
    match op.rsplit('/').next().unwrap_or("") {
        "watch" | "events" | "stream" => {
            let after = v["after"].as_i64().unwrap_or_default();
            let items:Vec<_>=detail.items.iter().filter(|i|i.seq>after).take(50).map(|i|json!({"seq":i.seq,"kind":i.kind,"text":clean(i.payload["text"].as_str().unwrap_or("")).chars().take(2000).collect::<String>()})).collect();
            let stat = e.diff_stat(id).unwrap_or_default();
            return Ok(
                json!({"status":detail.task.status,"pending_approval":e.has_pending_approval_for_task(id),"items":items,"files":stat.len(),"additions":stat.iter().map(|i|i.additions).sum::<i64>(),"deletions":stat.iter().map(|i|i.deletions).sum::<i64>()}),
            );
        }
        "approve" | "approval" | "approvals" | "respond_approval" => {
            return Err("ApprovalDesktopOnly: 审批仅允许在桌面端处理".into());
        }
        "stop" => e.interrupt(id).await?,
        "archive" => {
            db(e).ensure_task_idle(id)?;
            e.archive_task(id).await?;
        }
        "answer" | "steer" | "follow_up" | "fresh_context" => {
            check_chain(bot, v, f.sent)?;
            let input = DispatchInput {
                text: clean(field(v, "text")?),
                intent: Some(
                    match op.rsplit('/').next() {
                        Some("steer") => "steer",
                        Some("fresh_context") => "fresh_context",
                        _ => "auto",
                    }
                    .into(),
                ),
                ..Default::default()
            };
            e.dispatch(id, input).await?;
        }
        _ => return Err("operation".into()),
    }
    Ok(json!({"ok":true}))
}
#[test]
fn loop_limit() {
    assert!(check_chain("a", &json!({"hop_count":3}), now_ms()).is_err());
    assert!(check_chain("a", &json!({"dispatch_chain":["a"]}), now_ms()).is_err());
    assert!(check_chain("a", &json!({}), now_ms() - 300001).is_err());
}

#[tokio::test]
async fn bot_isolation_enforces_whitelist_remote_switch_and_desktop_approval() {
    use crate::RuntimeMode;
    use devpulse_core::bot::hash;

    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::open_in_memory().unwrap();
    let allowed = s.add_project("allowed", "/tmp/allowed", None).unwrap().project.id;
    let blocked = s.add_project("blocked", "/tmp/blocked", None).unwrap().project.id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    s.bot_invite(
        &bot,
        "127.0.0.1",
        None,
        &owner.public(),
        "ticket",
        std::slice::from_ref(&allowed),
        false,
    )
    .unwrap();
    let code = s
        .bot_claim(
            &bot,
            "ticket",
            &peer.public(),
            &hash("token"),
            &json!({"name":"HermeshBot"}),
        )
        .unwrap();
    s.bot_confirm(&bot, &code).unwrap();
    let binding_no_remote = s.bots().unwrap().remove(0);

    let e = Engine::new(
        Arc::new(Mutex::new(s)),
        dir.path().to_owned(),
        Arc::new(|_| {}),
    );
    let mut settings = e.settings();
    settings.mode = RuntimeMode::FullAccess;
    e.save_settings(&settings).unwrap();

    // 1. 未开启「允许 Bot 在本机开任务」时，owner/devices 与 owner/start 均被拒绝
    let f_dev = peer.seal(&bot, &owner.public(), "owner/devices", &json!({})).unwrap();
    assert!(execute(&e, &binding_no_remote, &f_dev, &json!({})).await.is_err());

    // 2. 开启反向派活后，仅返回白名单项目，且绝不暴露非白名单项目
    db(&e).bot_permissions(&bot, std::slice::from_ref(&allowed), true).unwrap();
    let binding_remote = db(&e).bots().unwrap().remove(0);
    let devices = execute(&e, &binding_remote, &f_dev, &json!({})).await.unwrap();
    let proj_ids: Vec<_> = devices["projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(proj_ids, vec![allowed.as_str()]);
    assert!(!proj_ids.contains(&blocked.as_str()));

    // 3. 反向派活任务收紧全局 FullAccess → Auto（审批留桌面），且禁止远程审批 RPC
    let local_task = db(&e)
        .create_task(&serde_json::from_value(json!({"project_id":allowed,"engine":"codex"})).unwrap())
        .unwrap()
        .task
        .id;
    let remote_task = db(&e)
        .create_task(&serde_json::from_value(json!({"project_id":allowed,"engine":"codex"})).unwrap())
        .unwrap()
        .task
        .id;
    db(&e).bot_mark_remote(&remote_task, &bot, "trace-approve-guard").unwrap();
    assert_eq!(e.effective_runtime_mode(&local_task), RuntimeMode::FullAccess);
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::Auto);

    for bad_op in ["owner/approve", "owner/approval", "owner/respond_approval"] {
        let f = peer.seal(&bot, &owner.public(), bad_op, &json!({})).unwrap();
        let err = execute(
            &e,
            &binding_remote,
            &f,
            &json!({"task_id":remote_task,"decision":"accept"}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("ApprovalDesktopOnly"), "unexpected err for {bad_op}: {err}");
    }

    // 4. watch 仅提供只读 pending_approval 状态
    let f_watch = peer.seal(&bot, &owner.public(), "owner/watch", &json!({})).unwrap();
    let watch = execute(&e, &binding_remote, &f_watch, &json!({"task_id":remote_task}))
        .await
        .unwrap();
    assert_eq!(watch["pending_approval"], json!(false));
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn reverse_and_handoff_use_real_worktrees() {
    use crate::{agents::AgentConfig, git};
    use devpulse_core::{bot::hash, model::WorkspaceMode};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec![
            "-c",
            "user.name=Bot",
            "-c",
            "user.email=b@example.org",
            "commit",
            "-qm",
            "init",
            "--allow-empty",
        ],
    ] {
        git::run(&repo, &args).unwrap();
    }
    let script = root.join("mock.py");
    std::fs::write(&script,r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    m=json.loads(line)
    if "id" not in m: continue
    result={"initialize":{"protocolVersion":1,"agentCapabilities":{}},"session/new":{"sessionId":"s"},"session/prompt":{"stopReason":"end_turn"}}.get(m["method"],{})
    print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":result}),flush=True)
"#).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let e = Engine::new(
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        root.join("data"),
        Arc::new(|_| {}),
    );
    let cfg: AgentConfig = serde_json::from_value(
        json!({"id":"antigravity","name":"test","driver":"acp","command":script,"enabled":true}),
    )
    .unwrap();
    e.agents_save(cfg).unwrap();
    let project = db(&e)
        .add_project("p", repo.to_str().unwrap(), None)
        .unwrap()
        .project
        .id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let binding = {
        let s = db(&e);
        s.bot_invite(
            &bot,
            "127.0.0.1",
            None,
            &owner.public(),
            "ticket",
            std::slice::from_ref(&project),
            true,
        )
        .unwrap();
        let code = s
            .bot_claim(
                &bot,
                "ticket",
                &peer.public(),
                &hash("token"),
                &json!({"name":"Muse"}),
            )
            .unwrap();
        s.bot_confirm(&bot, &code).unwrap();
        s.bots().unwrap().remove(0)
    };
    let f = peer
        .seal(&bot, &owner.public(), "owner/start", &json!({}))
        .unwrap();
    let remote = execute(
        &e,
        &binding,
        &f,
        &json!({"project_id":project,"local_agent":"antigravity","text":"run"}),
    )
    .await
    .unwrap();
    let id = remote["task_id"].as_str().unwrap();
    assert!(
        e.dispatch(
            id,
            DispatchInput {
                agent: Some(format!("bot:{bot}")),
                text: "loop".into(),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    let external = e
        .create_task(
            NewTask {
                engine: Some(format!("bot:{bot}")),
                project_id: Some(project),
                ..Default::default()
            },
            "plan".to_owned(),
        )
        .await
        .unwrap();
    assert!(external.sessions[0].cwd.is_none());
    let seq = db(&e)
        .bot_pull(&bot, None, 0)
        .unwrap()
        .into_iter()
        .find(|c| c["kind"] == "turn.start")
        .unwrap()["cmd_seq"]
        .as_i64()
        .unwrap();
    let turn = db(&e).bot_ack(&bot, seq).unwrap();
    db(&e)
        .bot_event(&bot, &turn, 1, "completed", &json!({"text":"plan"}))
        .unwrap();
    e.dispatch(
        &external.task.id,
        DispatchInput {
            text: "apply".into(),
            agent: Some("antigravity".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for task in [id, &external.task.id] {
        let session = db(&e).current_session(task).unwrap();
        assert_eq!(session.workspace_mode, WorkspaceMode::Worktree);
        assert_ne!(session.cwd.as_deref(), repo.to_str());
        tokio::time::timeout(Duration::from_secs(20), async {
            while db(&e).is_task_busy(task).unwrap() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
    }
    assert!(
        db(&e)
            .bot_wakes()
            .unwrap()
            .iter()
            .any(|w| w["target_kind"] == "owner")
    );
    e.shutdown().await;
}
