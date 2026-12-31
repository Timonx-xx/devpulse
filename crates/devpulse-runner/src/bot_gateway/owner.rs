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
                json!({"project_id":project,"engine":agent,"title":crate::engine::auto_title(&prompt),"source":{"kind":"private_bot","name":binding["profile"]["name"]}}),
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
                json!({"status":detail.task.status,"items":items,"files":stat.len(),"additions":stat.iter().map(|i|i.additions).sum::<i64>(),"deletions":stat.iter().map(|i|i.deletions).sum::<i64>()}),
            );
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
