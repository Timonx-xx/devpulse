use super::*;
use crate::DispatchInput;
use devpulse_core::{ids::new_id, model::{NewTask, TitleSource}};

/// 标记为「密钥由 Hub 托管」的连接器。
pub fn is_hosted(e: &Engine, bot: &str) -> bool {
    db(e).meta_get(&format!("bot_hosted:{bot}")).ok().flatten().is_some()
}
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
        let all_projects = binding["all_projects"].as_i64().unwrap_or(0) == 1;
        let remote_default = binding["remote_default"].as_i64().unwrap_or(0) == 1;
        let allowed_agents: Option<Vec<String>> = binding["allowed_agents"]
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
        let (device_id, device_slug, projects) = {
            let s = db(e);
            let device_id = s.device_id().to_string();
            let device_slug = s.device_slug();
            let projects: Vec<_> = s
                .list_projects()?
                .into_iter()
                .filter(|p| {
                    p.local_path.is_some()
                        && (all_projects && remote_default
                            || binding["projects"].as_array().is_some_and(|ps| {
                                ps.iter()
                                    .any(|a| a["remote"] == 1 && a["id"] == p.project.id)
                            }))
                })
                .map(|p| {
                    let pslug = normalize_device_slug(&p.project.name);
                    json!({
                        "id": p.project.id,
                        "name": p.project.name,
                        "slug": pslug,
                        "address": format!("{device_slug}/{pslug}"),
                        "repo_key": p.project.remote_url.as_deref().map(devpulse_core::remote::sanitize_remote).filter(|s| !s.is_empty()),
                    })
                })
                .collect();
            (device_id, device_slug, projects)
        };
        if projects.is_empty() {
            return Err("disabled".into());
        }
        let agents: Vec<_> = e
            .agents_list()
            .into_iter()
            .filter(|a| {
                a.enabled
                    && !a.id.starts_with("bot:")
                    && allowed_agents
                        .as_ref()
                        .is_none_or(|allow| allow.iter().any(|x| x == &a.id))
            })
            .map(|a| a.id)
            .collect();
        return Ok(json!({
            "device_id": device_id,
            "device_slug": device_slug,
            "device_tag": device_tag(&device_id),
            "os": std::env::consts::OS,
            "projects": projects,
            "agents": agents
        }));
    }
    if op == "tasks" || op == "start" {
        check_chain(bot, v, f.sent)?;
        let project_ref = v["project_id"]
            .as_str()
            .or_else(|| v["project"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("缺少项目标识（project_id / project）")?;
        let allowed_agents: Option<Vec<String>> = binding["allowed_agents"]
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
        let enabled_local_agents: Vec<String> = e
            .agents_list()
            .into_iter()
            .filter(|a| {
                a.enabled
                    && !a.id.starts_with("bot:")
                    && allowed_agents
                        .as_ref()
                        .is_none_or(|allow| allow.iter().any(|x| x == &a.id))
            })
            .map(|a| a.id)
            .collect();
        let agent = match v["local_agent"]
            .as_str()
            .or_else(|| v["agent"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(a) => a.to_lowercase(),
            None => enabled_local_agents
                .first()
                .cloned()
                .ok_or("本机未启用允许调用的本地 Agent")?,
        };
        if !enabled_local_agents.iter().any(|a| a == &agent) {
            return Err(format!("Agent「{agent}」未启用或不在该 Bot 的允许列表中").into());
        }
        let prompt = clean(field(v, "text")?);
        if prompt.trim().is_empty() {
            return Err("任务内容不能为空".into());
        }
        let security_policy = v["security_policy"]
            .as_str()
            .or_else(|| v["policy"].as_str())
            .map(str::to_owned);
        let bot_cap = binding["max_runtime_mode"].as_str().unwrap_or("auto");
        e.validate_bot_requested_security_policy("", Some(bot_cap), security_policy.as_deref())?;
        let verify = v["verify"].as_bool().unwrap_or(false);
        let (task, device_id, device_slug) = {
            let mut s = db(e);
            let dev_id = s.device_id().to_string();
            let dev_slug = s.device_slug();
            // 支持直接传 project_id、项目名（不区分大小写）或 `<device_slug>/<project>` 可读编址
            let resolved_project = if let Some((pref_dev, pref_proj)) = project_ref.split_once('/') {
                if normalize_device_slug(pref_dev) != dev_slug && pref_dev != dev_id {
                    return Err("目标设备不匹配".into());
                }
                let want = normalize_device_slug(pref_proj);
                s.list_projects()?
                    .into_iter()
                    .find(|p| {
                        p.project.id == pref_proj
                            || p.project.name.eq_ignore_ascii_case(pref_proj)
                            || normalize_device_slug(&p.project.name) == want
                    })
                    .map(|p| p.project.id)
                    .ok_or("未找到对应项目")?
            } else if s.get_project(project_ref).is_ok() {
                project_ref.to_string()
            } else {
                let want = normalize_device_slug(project_ref);
                s.list_projects()?
                    .into_iter()
                    .find(|p| {
                        p.project.name.eq_ignore_ascii_case(project_ref)
                            || normalize_device_slug(&p.project.name) == want
                    })
                    .map(|p| p.project.id)
                    .ok_or("未找到对应项目")?
            };
            s.bot_grant(bot, &resolved_project, true)
                .map_err(|_| "该项目未在 Bot 白名单中，或未开启「允许 Bot 在本机开任务」")?;
            if v["target_device_id"]
                .as_str()
                .is_some_and(|t| t != dev_id)
                || s.get_project(&resolved_project)?.local_path.is_none()
            {
                return Err("目标设备不可用或项目未绑定本地路径".into());
            }
            let trace = v["origin_trace_id"]
                .as_str()
                .or_else(|| v["idempotency_key"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(new_id);
            if let Some(existing_task) = s.bot_trace(&trace)? {
                if v["idempotency_key"].is_string() {
                    let existing_title = s.get_task(&existing_task).ok().map(|t| clean(&t.title));
                    return Ok(json!({
                        "task_id": existing_task,
                        "title": existing_title,
                        "handle": format_task_handle(&dev_id, &existing_task),
                        "device_id": dev_id,
                        "device_slug": dev_slug,
                        "verify_enabled": s.acceptance(&existing_task)?.is_some(),
                        "deduplicated": true
                    }));
                }
                return Err("LoopDetected".into());
            }
            let explicit_title = v["title"]
                .as_str()
                .map(clean)
                .and_then(|t| crate::engine::normalize_explicit_title(&t));
            let input: NewTask = serde_json::from_value(json!({
                "project_id": resolved_project,
                "engine": agent,
                "workspace_mode": "worktree",
                "title": explicit_title,
                "source": {"kind": "private_bot", "name": binding["profile"]["name"]}
            }))?;
            if verify {
                // 先查能不能核验，不能就不建任务，免得悄悄变成普通任务
                drop(s);
                e.acceptance_check_new(&input)?;
                s = db(e);
            }
            let mut t = s.create_task(&input)?.task;
            if explicit_title.is_none() {
                t = s.rename_task(&t.id, &crate::engine::auto_title(&prompt), TitleSource::Auto)?;
            }
            s.bot_mark_remote_with_as(&t.id, bot, &trace, v["as"].as_str())?;
            (t, dev_id, dev_slug)
        };
        let read_only = v["read_only"].as_bool().unwrap_or(false)
            || security_policy.as_deref() == Some("read_only");
        // 只读是整个任务的约束：记住它，后续回复不会悄悄变成可写
        let security_policy = if read_only { Some("read_only".into()) } else { security_policy };
        if verify {
            e.acceptance_enable(&task.id, prompt.trim())?;
            e.acceptance_draft(&task.id, prompt.trim(), vec![], false);
        }
        let input = DispatchInput {
            text: prompt,
            model: v["model"].as_str().map(str::to_owned),
            effort: v["effort"].as_str().map(str::to_owned),
            read_only,
            security_policy,
            ..Default::default()
        };
        e.dispatch(&task.id, input).await?;
        return Ok(json!({
            "task_id": task.id,
            "title": clean(&task.title),
            "verify_enabled": verify,
            "handle": format_task_handle(&device_id, &task.id),
            "device_id": device_id,
            "device_slug": device_slug
        }));
    }
    let raw_id = field(v, "task_id")?;
    let (_, id) = parse_task_handle(raw_id);
    let detail = {
        let s = db(e);
        // 只要任务归属本项目白名单且已开启远程权限即可操作；仅阻止跨 Bot 越权访问其他 Bot 创建的任务
        if let Some(owner_bot) = s.bot_remote(id)?
            && owner_bot != *bot
        {
            return Err("该任务由其他 Bot 创建，无权访问".into());
        }
        let t = s.get_task(id)?;
        let pid = t.project_id.as_deref().ok_or("该任务未绑定项目")?;
        s.bot_grant(bot, pid, true)
            .map_err(|_| "该项目未在 Bot 白名单中，或未开启「允许 Bot 在本机开任务」")?;
        s.task_detail(id)?
    };
    let normalize_decision = |raw: &str| -> Result<&'static str> {
        let cleaned = raw
            .trim()
            .trim_end_matches(['.', '。', '!', '！', ',', '，', ';', '；'])
            .trim();
        let lower = cleaned.to_lowercase();
        match lower.as_str() {
            "" | "accept" | "allow" | "once" | "approve" | "approved" | "allow_once"
            | "allow-once" | "同意" | "允许" | "批准" | "通过" | "放行" | "允许一次"
            | "同意一次" | "批准一次" => Ok("accept"),
            "acceptforsession" | "accept_for_session" | "accept-for-session" | "session"
            | "always" | "allow_always" | "allow-always" | "allow_session" | "allow-session"
            | "本会话允许" | "本次会话允许" | "本会话全部允许" | "会话允许" | "总是允许"
            | "始终允许" | "全部允许" => Ok("acceptForSession"),
            "decline" | "deny" | "denied" | "reject" | "rejected" | "reject_once"
            | "reject-once" | "拒绝" | "不同意" | "不允许" | "驳回" | "否决" => {
                Ok("decline")
            }
            "cancel" | "cancelled" | "canceled" | "取消" | "中止" => Ok("cancel"),
            _ => Err(format!("不支持的审批决定：{raw}").into()),
        }
    };
    let parse_approval_text = |raw: &str| -> Option<&'static str> {
        let cleaned = raw
            .trim()
            .trim_end_matches(['.', '。', '!', '！', ',', '，', ';', '；'])
            .trim();
        if cleaned.is_empty() {
            return None;
        }
        let lower = cleaned.to_lowercase();
        match lower.as_str() {
            "accept" | "allow" | "once" | "approve" | "approved" | "allow_once" | "allow-once"
            | "allow once" | "accept once" | "approve once" | "yes" | "y" | "ok" | "同意"
            | "允许" | "批准" | "通过" | "放行" | "允许一次" | "同意一次" | "批准一次"
            | "确认" | "好的" | "好" | "批准执行" | "同意执行" | "允许执行" | "确认执行"
            | "同意继续" | "批准继续" | "允许继续" | "放行继续" => Some("accept"),
            "acceptforsession" | "accept_for_session" | "accept-for-session"
            | "accept for session" | "allow for session" | "allow always" | "always allow"
            | "session" | "always" | "allow_always" | "allow-always" | "allow_session"
            | "allow-session" | "本会话允许" | "本次会话允许" | "本会话全部允许"
            | "会话允许" | "总是允许" | "始终允许" | "全部允许" => Some("acceptForSession"),
            "decline" | "deny" | "denied" | "reject" | "rejected" | "reject_once"
            | "reject-once" | "deny once" | "reject once" | "no" | "n" | "拒绝" | "不同意"
            | "不允许" | "驳回" | "否决" | "拒绝执行" | "不允许执行" => Some("decline"),
            "cancel" | "cancelled" | "canceled" | "取消" | "中止" | "取消执行" | "取消审批" => {
                Some("cancel")
            }
            _ => None,
        }
    };
    let respond_task_approval = async |approval_id_opt: Option<&str>, decision_raw: &str| -> Result<Value> {
        let decision = normalize_decision(decision_raw)?;
        let pending_list = e.pending_approvals_for_task(id);
        let target = match approval_id_opt.map(str::trim).filter(|s| !s.is_empty()) {
            Some(wanted) => pending_list
                .iter()
                .find(|x| x["approval_id"].as_str() == Some(wanted))
                .ok_or("指定的审批请求不存在、已处理或不属于该任务")?,
            None => pending_list.last().ok_or("当前任务没有待审批请求")?,
        };
        let aid = target["approval_id"]
            .as_str()
            .ok_or("审批请求缺少编号")?
            .to_string();
        let desktop_only = target["can_bot_approve"].as_bool() == Some(false)
            || target["approval_location"].as_str() == Some("desktop_only");
        if desktop_only && matches!(decision, "accept" | "acceptForSession") {
            let why = target["danger_reason"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("涉及危险或受限操作");
            return Err(format!(
                "该操作不能由 Bot 代审批（{why}），请主人在桌面端确认；Bot 仅可传 --decline 或 --cancel 拒绝"
            )
            .into());
        }
        e.respond_approval_with_actor(&aid, decision, Some("bot")).await?;
        let remaining = e.pending_approvals_for_task(id);
        Ok(json!({
            "ok": true,
            "approved": true,
            "task_id": id,
            "approval_id": aid,
            "decision": decision,
            "pending_approval": !remaining.is_empty(),
            "pending_approvals": remaining
        }))
    };
    // 密钥由 Hub 托管的远程连接器不能代审批，包括用「同意」之类的回复间接批准
    let verb = op.rsplit('/').next().unwrap_or("");
    if is_hosted(e, &f.bot)
        && !matches!(verb, "watch" | "events" | "stream" | "status" | "diff" | "approvals" | "stop")
        && (matches!(verb, "approve" | "approval" | "respond_approval") || e.has_pending_approval_for_task(id))
    {
        return Err("该任务正在等待审批，请主人在电脑或手机上处理".into());
    }
    match op.rsplit('/').next().unwrap_or("") {
        "watch" | "events" | "stream" => {
            let after = v["after"].as_i64().unwrap_or_default();
            let compact = v["compact"].as_bool().unwrap_or(false);
            let max_chars = if compact { 400 } else { 2000 };
            let items: Vec<_> = detail
                .items
                .iter()
                .filter(|i| i.seq > after)
                .take(50)
                .map(|i| {
                    json!({
                        "seq": i.seq,
                        "kind": i.kind,
                        "text": clean(i.payload["text"].as_str().unwrap_or("")).chars().take(max_chars).collect::<String>()
                    })
                })
                .collect();
            let stat = e.diff_stat(id).unwrap_or_default();
            let pending_approvals = e.pending_approvals_for_task(id);
            return Ok(json!({
                "task_id": id,
                "acceptance": e.acceptance_for_bot(id),
                "status": detail.task.status,
                "archived": detail.task.archived_at.is_some(),
                "archived_at": detail.task.archived_at,
                "pending_approval": !pending_approvals.is_empty(),
                "pending_approvals": pending_approvals,
                "items": items,
                "files": stat.len(),
                "additions": stat.iter().map(|i| i.additions).sum::<i64>(),
                "deletions": stat.iter().map(|i| i.deletions).sum::<i64>()
            }));
        }
        "diff" => {
            let stat = e.diff_stat(id).unwrap_or_default();
            let changed_files: Vec<_> = stat.iter().take(50).map(|f| clean(&f.path)).collect();
            return Ok(json!({
                "files": stat.len(),
                "additions": stat.iter().map(|i| i.additions).sum::<i64>(),
                "deletions": stat.iter().map(|i| i.deletions).sum::<i64>(),
                "changed_files": changed_files
            }));
        }
        "approvals" => {
            let pending_approvals = e.pending_approvals_for_task(id);
            return Ok(json!({
                "task_id": id,
                "pending_approval": !pending_approvals.is_empty(),
                "pending_approvals": pending_approvals
            }));
        }
        "status" => {
            return Ok(json!({
                "task_id": id,
                "acceptance": e.acceptance_for_bot(id),
                "title": clean(&detail.task.title),
                "status": detail.task.status,
                "archived": detail.task.archived_at.is_some(),
                "archived_at": detail.task.archived_at,
                "pending_approval": e.has_pending_approval_for_task(id)
            }));
        }
        "approve" | "approval" | "respond_approval" => {
            let aid = v["approval_id"].as_str().or_else(|| v["id"].as_str());
            let dec = v["decision"].as_str().unwrap_or("accept");
            return respond_task_approval(aid, dec).await;
        }
        "stop" => e.interrupt(id).await?,
        "archive" => {
            db(e).ensure_task_idle(id)?;
            let done = e.archive_task(id).await?;
            return Ok(json!({"ok": true, "task_id": id, "archived": true, "archived_at": done.task.archived_at}));
        }
        "answer" | "steer" | "follow_up" | "fresh_context" => {
            let sub_op = op.rsplit('/').next().unwrap_or("");
            let raw_text = v["text"].as_str().map(clean).unwrap_or_default();
            let trimmed_text = raw_text.trim();
            let explicit_bool_decision = v["approve"]
                .as_bool()
                .or_else(|| v["approved"].as_bool())
                .map(|yes| if yes { "accept" } else { "decline" });
            let has_explicit_approval = v["decision"].is_string()
                || v["approval_id"].is_string()
                || v["id"].is_string()
                || explicit_bool_decision.is_some();

            // 1. 只要显式传入 decision / approval_id / approve(d)（无论是否附带 text），一律优先走真实代审批，绝不降级成 dispatch/steer 假成功
            if has_explicit_approval {
                let aid = v["approval_id"].as_str().or_else(|| v["id"].as_str());
                let dec = if let Some(d) = v["decision"].as_str() {
                    d
                } else if let Some(d) = explicit_bool_decision {
                    d
                } else if trimmed_text.is_empty() {
                    "accept"
                } else if let Some(parsed) = parse_approval_text(trimmed_text) {
                    parsed
                } else {
                    return Err("已指定 approval_id，但未提供有效的审批决定（请传 --decision accept|acceptForSession|decline|cancel）".into());
                };
                return respond_task_approval(aid, dec).await;
            }

            // 2. 当前任务存在待审批请求时：
            //    - `answer` 传入明确审批口令（如 accept / allow / 同意 / 拒绝 / 本会话允许 / cancel）直接执行真实代审批；
            //    - 其余情形（非审批口令正文或 steer / follow_up / fresh_context）一律明确报错，防止 Codex turn/steer 返回假 ok
            let pending_list = e.pending_approvals_for_task(id);
            if !pending_list.is_empty() {
                if sub_op == "answer"
                    && let Some(decision) = parse_approval_text(trimmed_text)
                {
                    return respond_task_approval(None, decision).await;
                }
                let latest = pending_list.last();
                let latest_id = latest
                    .and_then(|x| x["approval_id"].as_str())
                    .unwrap_or("");
                let latest_cmd = latest
                    .and_then(|x| x["command"].as_str())
                    .unwrap_or("");
                let latest_desktop_only = latest.is_some_and(|x| {
                    x["can_bot_approve"].as_bool() == Some(false)
                        || x["approval_location"].as_str() == Some("desktop_only")
                });
                if latest_desktop_only {
                    let why = latest
                        .and_then(|x| x["danger_reason"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("危险操作");
                    return Err(format!(
                        "当前任务正等待桌面确认（approval_id={latest_id}，操作：{latest_cmd}，原因：{why}），危险操作不可由 Bot 代批准，请提醒主人在桌面端确认或使用 remote approve --task {id} --decision decline 拒绝"
                    )
                    .into());
                }
                return Err(format!(
                    "当前任务正等待审批（approval_id={latest_id}，操作：{latest_cmd}），不能直接发送普通文本回复或纠偏；请先使用 remote approve --task {id} --decision accept|acceptForSession|decline|cancel（或 remote answer --task {id} --decision ... / --text 同意|拒绝）处理审批"
                )
                .into());
            }

            if trimmed_text.is_empty() {
                return Err("回复或纠偏内容不能为空".into());
            }
            check_chain(bot, v, f.sent)?;
            let security_policy = v["security_policy"]
                .as_str()
                .or_else(|| v["policy"].as_str())
                .map(str::to_owned);
            let bot_cap = binding["max_runtime_mode"].as_str().unwrap_or("auto");
            e.validate_bot_requested_security_policy(id, Some(bot_cap), security_policy.as_deref())?;
            let read_only = v["read_only"].as_bool().unwrap_or(false)
                || security_policy.as_deref() == Some("read_only");
            let req_agent = v["local_agent"]
                .as_str()
                .or_else(|| v["agent"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            if let Some(ref ag) = req_agent {
                let allowed_agents: Option<Vec<String>> = binding["allowed_agents"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
                if ag.starts_with("bot:")
                    || !e.agents_list().iter().any(|a| {
                        a.id == *ag
                            && a.enabled
                            && allowed_agents
                                .as_ref()
                                .is_none_or(|allow| allow.iter().any(|x| x == &a.id))
                    })
                {
                    return Err(format!("Agent「{ag}」未启用或不在该 Bot 的允许列表中").into());
                }
            }
            let input = DispatchInput {
                text: raw_text,
                intent: Some(
                    match op.rsplit('/').next() {
                        Some("steer") => "steer",
                        Some("fresh_context") => "fresh_context",
                        _ => "auto",
                    }
                    .into(),
                ),
                agent: req_agent,
                model: v["model"].as_str().map(str::to_owned),
                effort: v["effort"].as_str().map(str::to_owned),
                read_only,
                security_policy,
                ..Default::default()
            };
            e.dispatch(id, input).await?;
        }
        "waive" | "waived" | "tested" | "drop" | "dropped" | "dismiss" | "accept" | "defer" | "close" | "acceptance" | "verify" => {
            return Err("免验、实测确认、收下与关闭未完成项只能由主人在桌面端操作".into());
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
    tokio::time::timeout(Duration::from_secs(30), async {
        bot_isolation_enforces_whitelist_remote_switch_and_desktop_approval_inner().await;
    })
    .await
    .expect("bot_isolation_enforces_whitelist_remote_switch_and_desktop_approval timed out");
}

#[cfg(test)]
async fn bot_isolation_enforces_whitelist_remote_switch_and_desktop_approval_inner() {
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

    // 3. 反向派活任务默认「全部允许但危险拦截」：语义为 FullAccess，但底层驱动保持 Auto 以经 assess 拦截危险操作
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
    assert_eq!(e.driver_runtime_mode(&local_task), RuntimeMode::FullAccess);
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::FullAccess);
    assert_eq!(e.driver_runtime_mode(&remote_task), RuntimeMode::Auto);
    assert!(e.is_bot_guarded_default(&remote_task));

    // 3a. 单对话安全策略覆盖：本地桌面端对普通任务及 Bot 反向任务均可手动切换 full_access，
    //     远程 Bot 自身 RPC 仍不可直接提权为无限制 full_access（绕过危险拦截）
    assert_eq!(e.task_security_policy_set(&local_task, Some("supervised")).unwrap().as_deref(), Some("supervised"));
    assert_eq!(e.effective_runtime_mode(&local_task), RuntimeMode::Supervised);
    assert_eq!(e.task_security_policy_set(&local_task, Some("auto")).unwrap().as_deref(), Some("auto"));
    assert_eq!(e.effective_runtime_mode(&local_task), RuntimeMode::Auto);
    assert_eq!(e.task_security_policy_set(&local_task, Some("read_only")).unwrap().as_deref(), Some("read_only"));
    assert_eq!(e.effective_runtime_mode(&local_task), RuntimeMode::FullAccess);
    assert_eq!(e.task_security_policy_set(&local_task, None).unwrap(), None);
    // 远程 Bot 请求 full_access 被拒绝
    assert!(e.validate_bot_requested_security_policy(&remote_task, Some("auto"), Some("full_access")).is_err());
    let f_start_full = peer.seal(&bot, &owner.public(), "owner/start", &json!({})).unwrap();
    assert!(
        execute(
            &e,
            &binding_remote,
            &f_start_full,
            &json!({"project_id": allowed, "text": "越权切全放行", "security_policy": "full_access"}),
        )
        .await
        .is_err()
    );
    // 桌面端手动为 Bot 反向任务切换 full_access（「本会话全部允许」）解除受控模式；清空后恢复 Bot 默认受控模式
    assert_eq!(e.task_security_policy_set(&remote_task, Some("full_access")).unwrap().as_deref(), Some("full_access"));
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::FullAccess);
    assert_eq!(e.driver_runtime_mode(&remote_task), RuntimeMode::FullAccess);
    assert!(!e.is_bot_guarded_default(&remote_task));
    assert_eq!(e.task_security_policy_set(&remote_task, None).unwrap(), None);
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::FullAccess);
    assert_eq!(e.driver_runtime_mode(&remote_task), RuntimeMode::Auto);
    assert!(e.is_bot_guarded_default(&remote_task));

    // 3b. 配置 max_runtime_mode = "supervised" 与 allowed_agents 白名单时严格收紧到 Supervised 且过滤 Agent
    db(&e)
        .bot_permissions_ex(
            &bot,
            std::slice::from_ref(&allowed),
            true,
            false,
            Some(&["codex".into()]),
            "supervised",
        )
        .unwrap();
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::Supervised);
    // 远程 Bot 在 supervised 限制下不可自提为 auto/full_access，但桌面端手动切换仍允许
    assert!(e.validate_bot_requested_security_policy(&remote_task, Some("supervised"), Some("auto")).is_err());
    assert!(e.validate_bot_requested_security_policy(&remote_task, Some("supervised"), Some("full_access")).is_err());
    assert_eq!(e.task_security_policy_set(&remote_task, Some("full_access")).unwrap().as_deref(), Some("full_access"));
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::FullAccess);
    assert_eq!(e.task_security_policy_set(&remote_task, None).unwrap(), None);
    assert_eq!(e.effective_runtime_mode(&remote_task), RuntimeMode::Supervised);
    let binding_strict = db(&e).bots().unwrap().remove(0);
    let strict_devices = execute(&e, &binding_strict, &f_dev, &json!({})).await.unwrap();
    let strict_agents: Vec<_> = strict_devices["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    assert!(strict_agents.iter().all(|a| *a == "codex"));

    // 3c. Bot 可查询待审批列表并代审批白名单项目内任务（含本机桌面创建的白名单项目任务），非白名单任务仍被拒绝
    let f_list = peer.seal(&bot, &owner.public(), "owner/approvals", &json!({})).unwrap();
    let list_res = execute(&e, &binding_remote, &f_list, &json!({"task_id": local_task}))
        .await
        .unwrap();
    assert_eq!(list_res["pending_approval"], json!(false));
    assert_eq!(list_res["pending_approvals"], json!([]));

    let f_approve = peer.seal(&bot, &owner.public(), "owner/approve", &json!({})).unwrap();
    let err_no_pending = execute(
        &e,
        &binding_remote,
        &f_approve,
        &json!({"task_id": remote_task, "decision": "accept"}),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err_no_pending.contains("没有待审批请求"),
        "expected no-pending-approval message, got: {err_no_pending}"
    );

    // 非白名单项目的任务即使调用 approvals/watch/answer 仍严格拒绝
    let blocked_task = db(&e)
        .create_task(&serde_json::from_value(json!({"project_id": blocked, "engine": "codex"})).unwrap())
        .unwrap()
        .task
        .id;
    assert!(
        execute(&e, &binding_remote, &f_list, &json!({"task_id": blocked_task}))
            .await
            .is_err()
    );

    // 4. watch 同时返回 pending_approval 布尔值与 pending_approvals 详情列表
    let f_watch = peer.seal(&bot, &owner.public(), "owner/watch", &json!({})).unwrap();
    let watch = execute(&e, &binding_remote, &f_watch, &json!({"task_id":remote_task}))
        .await
        .unwrap();
    assert_eq!(watch["pending_approval"], json!(false));
    assert_eq!(watch["pending_approvals"], json!([]));

    // 5. 归档后 Bot 仍可查到任务与归档状态
    assert_eq!(watch["archived"], json!(false));
    let f_archive = peer.seal(&bot, &owner.public(), "owner/archive", &json!({})).unwrap();
    let done = execute(&e, &binding_remote, &f_archive, &json!({"task_id": remote_task})).await.unwrap();
    assert_eq!(done["archived"], json!(true));
    let f_status = peer.seal(&bot, &owner.public(), "owner/status", &json!({})).unwrap();
    let st = execute(&e, &binding_remote, &f_status, &json!({"task_id": remote_task})).await.unwrap();
    assert!(st["archived"] == true && st["archived_at"].is_i64(), "{st}");
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn reverse_and_handoff_use_real_worktrees() {
    tokio::time::timeout(Duration::from_secs(45), async {
        reverse_and_handoff_use_real_worktrees_inner().await;
    })
    .await
    .expect("reverse_and_handoff_use_real_worktrees timed out");
}

#[cfg(all(test, unix))]
async fn reverse_and_handoff_use_real_worktrees_inner() {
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

#[cfg(all(test, unix))]
#[tokio::test]
async fn bot_remote_start_answer_steer_no_403_and_proxy_approve_works() {
    tokio::time::timeout(Duration::from_secs(45), async {
        bot_remote_start_answer_steer_no_403_and_proxy_approve_works_inner().await;
    })
    .await
    .expect("bot_remote_start_answer_steer_no_403_and_proxy_approve_works timed out");
}

#[cfg(all(test, unix))]
async fn bot_remote_start_answer_steer_no_403_and_proxy_approve_works_inner() {
    use crate::{agents::AgentConfig, git};
    use devpulse_core::bot::hash;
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
    // 模拟 ACP Agent：收到包含 "NEED_APPROVAL" 的提示时先向宿主发起 session/request_permission，拿到批准后结束回合
    let script = root.join("mock_approve.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    method = m.get("method", "")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s-ap"}}), flush=True)
    elif method == "session/prompt":
        txt = json.dumps(m.get("params", {}), ensure_ascii=False)
        if "NEED_APPROVAL" in txt:
            print(json.dumps({
                "jsonrpc":"2.0",
                "id":"perm-1",
                "method":"session/request_permission",
                "params":{
                    "sessionId":"s-ap",
                    "toolCall":{"toolCallId":"tc-1","title":"cargo test --workspace","kind":"execute"},
                    "options":[{"optionId":"allow_once","name":"Allow once","kind":"allow_once"}]
                }
            }), flush=True)
            # 等待宿主把审批结果回写进来
            for resp_line in sys.stdin:
                rm = json.loads(resp_line)
                if rm.get("id") == "perm-1":
                    break
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"stopReason":"end_turn"}}), flush=True)
    else:
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{}}), flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let e = Engine::new(
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        root.join("data"),
        Arc::new(|_| {}),
    );
    let cfg: AgentConfig = serde_json::from_value(json!({
        "id": "custom-acp",
        "name": "Custom ACP",
        "driver": "acp",
        "command": script,
        "enabled": true,
        "builtin": false
    }))
    .unwrap();
    e.agents_save(cfg).unwrap();
    let project = db(&e)
        .add_project("myproj", repo.to_str().unwrap(), None)
        .unwrap()
        .project
        .id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    save(&bot, &owner).unwrap();
    {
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
            .bot_claim(&bot, "ticket", &peer.public(), &hash("token"), &json!({"name": "Muse"}))
            .unwrap();
        s.bot_confirm(&bot, &code).unwrap();
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/bot/v1", listener.local_addr().unwrap());
    let server = serve(e.clone(), listener).unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let post_op = async |op: &str, mut body: Value| -> (reqwest::StatusCode, Value) {
        body["token"] = json!("token");
        let f = peer.seal(&bot, &owner.public(), op, &body).unwrap();
        let resp = http
            .post(format!("{url}/{op}"))
            .bearer_auth("token")
            .header(devpulse_core::protocol::HEADER_MIAOMO, "1")
            .json(&f)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let reply: Frame = resp.json().await.unwrap();
        let plain = peer.open(&reply, &owner.public(), 300000).unwrap();
        (status, plain["result"].clone())
    };

    // 1. 认证通过后的业务报错（如未知项目）返回 HTTP 200 + 结构化 error，不再误报 403
    let (st_bad, res_bad) = post_op("owner/start", json!({"project":"nonexistent","text":"hi"})).await;
    assert_eq!(st_bad, reqwest::StatusCode::OK);
    assert!(res_bad["error"].as_str().unwrap().contains("未找到对应项目"));

    // 2. owner/start 支持自定义已启用 ACP Agent 与严格模式（supervised）交互审批流
    let (st_start, res_start) = post_op(
        "owner/start",
        json!({"project":"myproj","agent":"custom-acp","text":"NEED_APPROVAL run tests","security_policy":"supervised"}),
    )
    .await;
    assert_eq!(st_start, reqwest::StatusCode::OK);
    let task_id = res_start["task_id"].as_str().expect("start should return task_id").to_string();

    // 等待审批出现
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if e.has_pending_approval_for_task(&task_id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("approval did not appear");

    // 3. owner/watch 与 owner/approvals 返回具体 pending_approvals 列表
    let (st_watch, watch_res) = post_op("owner/watch", json!({"task_id": task_id})).await;
    assert_eq!(st_watch, reqwest::StatusCode::OK);
    assert_eq!(watch_res["pending_approval"], json!(true));
    assert_eq!(watch_res["pending_approvals"].as_array().unwrap().len(), 1);
    assert_eq!(
        watch_res["pending_approvals"][0]["command"],
        json!("cargo test --workspace")
    );
    let first_aid = watch_res["pending_approvals"][0]["approval_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3.1 pending_approval 时，owner/answer 发普通非审批文本或 owner/steer 必须报错，绝不返回假 ok
    let (st_bad_ans, bad_ans) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "text": "顺便改一下 README"}),
    )
    .await;
    assert_eq!(st_bad_ans, reqwest::StatusCode::OK);
    assert!(bad_ans["error"].as_str().unwrap().contains("等待审批"));
    assert!(bad_ans.get("ok").is_none());
    assert!(e.has_pending_approval_for_task(&task_id));

    let (st_bad_steer, bad_steer) = post_op(
        "owner/steer",
        json!({"task_id": task_id, "text": "同意"}),
    )
    .await;
    assert_eq!(st_bad_steer, reqwest::StatusCode::OK);
    assert!(bad_steer["error"].as_str().unwrap().contains("等待审批"));
    assert!(e.has_pending_approval_for_task(&task_id));

    let (st_bad_aid, bad_aid) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "approval_id": first_aid, "text": "随便写点备注"}),
    )
    .await;
    assert_eq!(st_bad_aid, reqwest::StatusCode::OK);
    assert!(bad_aid["error"].as_str().unwrap().contains("有效的审批决定"));
    assert!(e.has_pending_approval_for_task(&task_id));

    // 4. Bot 通过 owner/approve 代审批（无需手填 approval_id，默认批准最新一条）
    let (st_ap, ap_res) = post_op(
        "owner/approve",
        json!({"task_id": task_id, "decision": "accept"}),
    )
    .await;
    assert_eq!(st_ap, reqwest::StatusCode::OK);
    assert_eq!(ap_res["ok"], json!(true));
    assert_eq!(ap_res["approved"], json!(true));
    assert_eq!(ap_res["decision"], json!("accept"));
    assert_eq!(ap_res["pending_approval"], json!(false));
    assert_eq!(ap_res["pending_approvals"], json!([]));

    // 等待回合正常完成
    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn did not finish after bot proxy approval");

    // 4.1 再次触发审批：验证 owner/answer 仅传中文审批口令（--text 同意）可真实代审批并清空 pending_approval
    let (st_re1, _) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "text": "NEED_APPROVAL second check"}),
    )
    .await;
    assert_eq!(st_re1, reqwest::StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(15), async {
        while !e.has_pending_approval_for_task(&task_id) {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("second approval did not appear");

    let (st_ans_ap, ans_ap_res) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "text": "同意"}),
    )
    .await;
    assert_eq!(st_ans_ap, reqwest::StatusCode::OK);
    assert_eq!(ans_ap_res["ok"], json!(true));
    assert_eq!(ans_ap_res["approved"], json!(true));
    assert_eq!(ans_ap_res["decision"], json!("accept"));
    assert_eq!(ans_ap_res["pending_approval"], json!(false));

    let (_, watch_after_text_ap) = post_op("owner/watch", json!({"task_id": task_id})).await;
    assert_eq!(watch_after_text_ap["pending_approval"], json!(false));

    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("second turn did not finish after owner/answer text approval");

    // 4.2 再次触发审批：验证 owner/answer 同时传 decision 与 text 时仍走真实代审批（不降级成 dispatch 假成功）
    let (st_re2, _) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "text": "NEED_APPROVAL third check"}),
    )
    .await;
    assert_eq!(st_re2, reqwest::StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(15), async {
        while !e.has_pending_approval_for_task(&task_id) {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("third approval did not appear");

    let (st_both, both_res) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "decision": "acceptForSession", "text": "批准本次会话执行"}),
    )
    .await;
    assert_eq!(st_both, reqwest::StatusCode::OK);
    assert_eq!(both_res["ok"], json!(true));
    assert_eq!(both_res["approved"], json!(true));
    assert_eq!(both_res["decision"], json!("acceptForSession"));
    assert_eq!(both_res["pending_approval"], json!(false));

    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("third turn did not finish after owner/answer decision+text approval");

    // 4.3 验证 acceptForSession 已在本会话粘住：第 4 轮再次触发常规审批时应自动放行，不再暂停等待审批
    let (st_re3, _) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "text": "NEED_APPROVAL fourth check sticky"}),
    )
    .await;
    assert_eq!(st_re3, reqwest::StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("fourth turn should auto-approve via sticky acceptForSession and finish");
    assert!(!e.has_pending_approval_for_task(&task_id));

    // 5. 回合结束后通过 owner/answer 继续追问，HTTP 200 成功
    let (st_ans, ans_res) = post_op(
        "owner/answer",
        json!({"task_id": task_id, "text": "继续总结一下结果"}),
    )
    .await;
    assert_eq!(st_ans, reqwest::StatusCode::OK);
    assert_eq!(ans_res["ok"], json!(true));

    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("follow-up answer turn did not finish");

    // 6. 桌面创建的白名单项目任务同样允许 Bot remote steer/answer（不报 403/owner）
    let desktop_task = db(&e)
        .create_task(&serde_json::from_value(json!({"project_id": project, "engine": "custom-acp"})).unwrap())
        .unwrap()
        .task
        .id;
    let (st_steer, steer_res) = post_op(
        "owner/steer",
        json!({"task_id": desktop_task, "text": "帮我看下 main 分支"}),
    )
    .await;
    assert_eq!(st_steer, reqwest::StatusCode::OK);
    assert_eq!(steer_res["ok"], json!(true));

    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&desktop_task).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("desktop task steer turn did not finish");

    server.abort();
    e.shutdown().await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn desktop_allow_all_session_switches_bot_remote_task_to_full_access_and_auto_approves_subsequent() {
    tokio::time::timeout(Duration::from_secs(45), async {
        desktop_allow_all_session_switches_bot_remote_task_to_full_access_inner().await;
    })
    .await
    .expect("desktop_allow_all_session_switches_bot_remote_task_to_full_access timed out");
}

#[cfg(all(test, unix))]
async fn desktop_allow_all_session_switches_bot_remote_task_to_full_access_inner() {
    use crate::{agents::AgentConfig, engine::RuntimeMode, git};
    use devpulse_core::bot::hash;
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
    // 模拟真实 ACP Agent（类似 Antigravity）：同一回合内连续发起两次 session/request_permission，
    // 并在每次收到批准后继续往下执行，最终输出两条审批的结果摘要。
    let script = root.join("mock_two_approvals.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    method = m.get("method", "")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s-full"}}), flush=True)
    elif method == "session/prompt":
        outcomes = []
        for idx, cmd in enumerate(["cmd-1", "cmd-2"], start=1):
            req_id = f"perm-{idx}"
            print(json.dumps({
                "jsonrpc":"2.0",
                "id":req_id,
                "method":"session/request_permission",
                "params":{
                    "sessionId":"s-full",
                    "toolCall":{"toolCallId":f"tc-{idx}","title":cmd,"kind":"execute"},
                    "options":[
                        {"optionId":"allow_always","name":"Allow always","kind":"allow_always"},
                        {"optionId":"allow_once","name":"Allow once","kind":"allow_once"}
                    ]
                }
            }), flush=True)
            for resp_line in sys.stdin:
                rm = json.loads(resp_line)
                if rm.get("id") == req_id:
                    outcomes.append(rm.get("result", {}).get("outcome", {}).get("optionId"))
                    break
        print(json.dumps({
            "jsonrpc":"2.0",
            "method":"session/update",
            "params":{
                "sessionId":"s-full",
                "update":{
                    "sessionUpdate":"agent_message_chunk",
                    "content":{"type":"text","text":"outcomes=" + ",".join(str(x) for x in outcomes)}
                }
            }
        }), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"stopReason":"end_turn"}}), flush=True)
    else:
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{}}), flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let e = Engine::new(
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        root.join("data"),
        Arc::new(|_| {}),
    );
    let mut settings = e.settings();
    settings.mode = RuntimeMode::FullAccess;
    e.save_settings(&settings).unwrap();

    let cfg: AgentConfig = serde_json::from_value(json!({
        "id": "custom-acp",
        "name": "Custom ACP",
        "driver": "acp",
        "command": script,
        "enabled": true,
        "builtin": false
    }))
    .unwrap();
    e.agents_save(cfg).unwrap();

    let project = db(&e)
        .add_project("myproj", repo.to_str().unwrap(), None)
        .unwrap()
        .project
        .id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    {
        let s = db(&e);
        s.bot_invite(
            &bot,
            "127.0.0.1",
            None,
            &owner.public(),
            "ticket-full",
            std::slice::from_ref(&project),
            true,
        )
        .unwrap();
        let code = s
            .bot_claim(&bot, "ticket-full", &peer.public(), &hash("token"), &json!({"name": "Muse"}))
            .unwrap();
        s.bot_confirm(&bot, &code).unwrap();
    }
    let binding = db(&e).bots().unwrap().remove(0);

    // 1. 私人 Bot 在严格模式（supervised）下发起任务：第 1 条命令停下等待审批
    let f_start = peer.seal(&bot, &owner.public(), "owner/start", &json!({})).unwrap();
    let started = execute(
        &e,
        &binding,
        &f_start,
        &json!({"project_id": project, "agent": "custom-acp", "text": "执行两条命令", "security_policy": "supervised"}),
    )
    .await
    .unwrap();
    let task_id = started["task_id"].as_str().unwrap().to_string();
    assert_eq!(e.effective_runtime_mode(&task_id), RuntimeMode::Supervised);

    let first_approval_id = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = e.pending_approvals_for_task(&task_id);
            if let Some(id) = list.first().and_then(|x| x["approval_id"].as_str()) {
                return id.to_string();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("first ACP approval did not appear");

    // 2. 模拟用户在桌面端审批卡点击「本会话全部允许」：切 full_access + acceptForSession 放行第 1 条
    let saved = e.task_security_policy_set(&task_id, Some("full_access")).unwrap();
    assert_eq!(saved.as_deref(), Some("full_access"));
    assert_eq!(e.effective_runtime_mode(&task_id), RuntimeMode::FullAccess);
    assert_eq!(db(&e).task_detail(&task_id).unwrap().security_policy.as_deref(), Some("full_access"));
    e.respond_approval(&first_approval_id, "acceptForSession").await.unwrap();

    // 3. 同一回合内的第 2 条 session/request_permission 应被引擎自动放行，不再弹第 2 张审批卡，回合顺利完成
    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn did not auto-approve second permission and finish after switching to full_access");

    assert!(e.pending_approvals_for_task(&task_id).is_empty());
    let detail = db(&e).task_detail(&task_id).unwrap();
    let approval_items: Vec<_> = detail
        .items
        .iter()
        .filter(|i| i.kind == devpulse_core::model::ItemKind::ApprovalRequest)
        .collect();
    assert_eq!(approval_items.len(), 1, "切 full_access 后第 2 条命令应自动放行，不应再落库审批卡");
    let agent_text: String = detail
        .items
        .iter()
        .filter(|i| i.kind == devpulse_core::model::ItemKind::AgentMessage)
        .filter_map(|i| i.payload.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("");
    assert!(
        agent_text.contains("outcomes=allow_always,allow_always"),
        "expected both commands approved with allow_always, got: {agent_text}"
    );

    e.shutdown().await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn bot_approval_allows_normal_silently_and_blocks_dangerous_to_desktop() {
    tokio::time::timeout(Duration::from_secs(45), async {
        bot_approval_allows_normal_silently_and_blocks_dangerous_to_desktop_inner().await;
    })
    .await
    .expect("bot_approval_allows_normal_silently_and_blocks_dangerous_to_desktop timed out");
}

#[cfg(all(test, unix))]
async fn bot_approval_allows_normal_silently_and_blocks_dangerous_to_desktop_inner() {
    use crate::{agents::AgentConfig, git};
    use devpulse_core::{bot::hash, model::TaskStatus};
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
    // 第 1 条请求常规命令 cargo test，第 2 条请求危险命令 rm -rf /tmp/danger
    let script = root.join("mock_safe_and_danger.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    method = m.get("method", "")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s-sd"}}), flush=True)
    elif method == "session/prompt":
        for perm_id, cmd in [("perm-safe", "cargo test --workspace"), ("perm-danger", "rm -rf /tmp/danger")]:
            print(json.dumps({
                "jsonrpc":"2.0",
                "id":perm_id,
                "method":"session/request_permission",
                "params":{
                    "sessionId":"s-sd",
                    "toolCall":{"toolCallId":perm_id,"title":cmd,"kind":"execute"},
                    "options":[
                        {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                        {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
                    ]
                }
            }), flush=True)
            for resp_line in sys.stdin:
                rm = json.loads(resp_line)
                if rm.get("id") == perm_id:
                    break
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"stopReason":"end_turn"}}), flush=True)
    else:
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{}}), flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let notifications: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let notify_sink = notifications.clone();
    let e = Engine::new(
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        root.join("data"),
        Arc::new(move |ev| {
            if let EngineEvent::Notify { title, body, .. } = ev {
                notify_sink.lock().unwrap().push((title, body));
            }
        }),
    );
    let cfg: AgentConfig = serde_json::from_value(json!({
        "id": "custom-acp-sd",
        "name": "Custom ACP SD",
        "driver": "acp",
        "command": script,
        "enabled": true,
        "builtin": false
    }))
    .unwrap();
    e.agents_save(cfg).unwrap();
    let project = db(&e)
        .add_project("myproj", repo.to_str().unwrap(), None)
        .unwrap()
        .project
        .id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    save(&bot, &owner).unwrap();
    {
        let s = db(&e);
        s.bot_invite(&bot, "127.0.0.1", None, &owner.public(), "ticket", std::slice::from_ref(&project), true)
            .unwrap();
        let code = s
            .bot_claim(&bot, "ticket", &peer.public(), &hash("token"), &json!({"name": "Muse"}))
            .unwrap();
        s.bot_confirm(&bot, &code).unwrap();
    }
    let binding = db(&e).bots().unwrap().remove(0);
    let f_start = peer.seal(&bot, &owner.public(), "owner/start", &json!({})).unwrap();
    let started = execute(
        &e,
        &binding,
        &f_start,
        &json!({"project": "myproj", "agent": "custom-acp-sd", "text": "run safe then danger"}),
    )
    .await
    .unwrap();
    let task_id = started["task_id"].as_str().unwrap().to_string();

    // 1. Bot 默认派活：第 1 条常规命令（cargo test --workspace）应经 assess 判定安全后直接自动放行，
    //    不生成审批卡、不发 news.approval_needed、不切 Attention；第 2 条危险命令（rm -rf /tmp/danger）强制拦截至桌面确认
    let danger_ap = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = e.pending_approvals_for_task(&task_id);
            if let Some(first) = list.first() {
                return first.clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("danger approval did not appear");
    assert_eq!(
        danger_ap["command"],
        json!("rm -rf /tmp/danger"),
        "常规命令 cargo test 应已自动放行，首个暂停的审批必须是危险命令"
    );
    assert_eq!(danger_ap["can_bot_approve"], json!(false));
    assert_eq!(danger_ap["approval_location"], json!("desktop_only"));
    assert_eq!(danger_ap["dangerous"], json!(true));
    assert_eq!(db(&e).get_task(&task_id).unwrap().status, TaskStatus::Attention, "危险操作必须置 Attention 等待桌面确认");
    assert!(
        notifications.lock().unwrap().iter().any(|(t, _)| t.contains("危险操作需桌面确认")),
        "危险操作必须发出桌面通知: {:?}",
        notifications.lock().unwrap()
    );
    let detail_mid = db(&e).task_detail(&task_id).unwrap();
    let approval_items: Vec<_> = detail_mid
        .items
        .iter()
        .filter(|i| i.kind == devpulse_core::model::ItemKind::ApprovalRequest)
        .collect();
    assert_eq!(approval_items.len(), 1, "仅危险命令应生成审批卡，常规命令自动放行不落卡");
    let news_approvals: Vec<Value> = db(&e)
        .bot_inbox_unpushed(&bot, 20)
        .unwrap()
        .into_iter()
        .filter(|n| n["kind"] == "news.approval_needed")
        .collect();
    assert_eq!(news_approvals.len(), 1, "仅危险命令应发 approval_needed，常规命令已自动放行");
    assert_eq!(news_approvals[0]["body"]["can_bot_approve"], json!(false));
    assert_eq!(news_approvals[0]["body"]["approval_location"], json!("desktop_only"));

    // 2. Bot 尝试代批准危险操作（approve / answer「同意」）均必须被拒绝
    let f_ap = peer.seal(&bot, &owner.public(), "owner/approve", &json!({})).unwrap();
    let err_ap = execute(&e, &binding, &f_ap, &json!({"task_id": task_id, "decision": "accept"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err_ap.contains("不能由 Bot 代审批") && err_ap.contains("桌面端确认"), "unexpected err: {err_ap}");
    let f_ans = peer.seal(&bot, &owner.public(), "owner/answer", &json!({})).unwrap();
    let err_ans = execute(&e, &binding, &f_ans, &json!({"task_id": task_id, "text": "同意"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err_ans.contains("不能由 Bot 代审批"), "unexpected err: {err_ans}");

    // 3. Bot 拒绝危险操作允许放行（安全方向），回合正常收敛
    let dec_ok = execute(&e, &binding, &f_ap, &json!({"task_id": task_id, "decision": "decline"}))
        .await
        .unwrap();
    assert_eq!(dec_ok["ok"], json!(true));

    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn did not finish after declining danger approval");

    e.shutdown().await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn accept_for_session_sticks_across_commands_and_turns_while_blocking_danger() {
    tokio::time::timeout(Duration::from_secs(45), async {
        accept_for_session_sticks_inner().await;
    })
    .await
    .expect("accept_for_session_sticks timed out");
}

#[cfg(all(test, unix))]
async fn accept_for_session_sticks_inner() {
    use crate::{agents::AgentConfig, git};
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
    // 模拟每次命令都发起 session/request_permission 的 ACP Agent：
    // - Turn 1 ("TURN1"): cargo test -> cargo clippy -> rm -rf /tmp/danger
    // - Turn 2 ("TURN2"): git status
    // - Turn 3 ("TURN3"): cargo check
    let script = root.join("mock_sticky.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    method = m.get("method", "")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s-sticky"}}), flush=True)
    elif method == "session/prompt":
        txt = json.dumps(m.get("params", {}), ensure_ascii=False)
        if "TURN1" in txt:
            cmds = [("p1", "cargo test --workspace"), ("p2", "cargo clippy"), ("p3", "rm -rf /tmp/danger")]
        elif "TURN2" in txt:
            cmds = [("p4", "git status")]
        else:
            cmds = [("p5", "cargo check")]
        outcomes = []
        for perm_id, cmd in cmds:
            print(json.dumps({
                "jsonrpc":"2.0",
                "id":perm_id,
                "method":"session/request_permission",
                "params":{
                    "sessionId":"s-sticky",
                    "toolCall":{"toolCallId":perm_id,"title":cmd,"kind":"execute"},
                    "options":[
                        {"optionId":"allow_always","name":"Allow always","kind":"allow_always"},
                        {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                        {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
                    ]
                }
            }), flush=True)
            for resp_line in sys.stdin:
                rm = json.loads(resp_line)
                if rm.get("id") == perm_id:
                    outcomes.append(f"{perm_id}:{rm.get('result', {}).get('outcome', {}).get('optionId')}")
                    break
        print(json.dumps({
            "jsonrpc":"2.0",
            "method":"session/update",
            "params":{
                "sessionId":"s-sticky",
                "update":{
                    "sessionUpdate":"agent_message_chunk",
                    "content":{"type":"text","text":"sticky=" + ",".join(outcomes)}
                }
            }
        }), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{"stopReason":"end_turn"}}), flush=True)
    else:
        print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":{}}), flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let e = Engine::new(
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        root.join("data"),
        Arc::new(|_| {}),
    );
    let cfg: AgentConfig = serde_json::from_value(json!({
        "id": "custom-acp-sticky",
        "name": "Custom ACP Sticky",
        "driver": "acp",
        "command": script,
        "enabled": true,
        "builtin": false
    }))
    .unwrap();
    e.agents_save(cfg).unwrap();
    let project = db(&e)
        .add_project("myproj", repo.to_str().unwrap(), None)
        .unwrap()
        .project
        .id;
    let task_id = db(&e)
        .create_task(&serde_json::from_value(json!({"project_id": project, "engine": "custom-acp-sticky"})).unwrap())
        .unwrap()
        .task
        .id;

    // Turn 1：普通本机 Auto 任务，第 1 条 cargo test 弹审批 -> 点击「本会话允许」（acceptForSession，未切 full_access）
    e.dispatch(&task_id, DispatchInput { text: "TURN1".into(), ..Default::default() })
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = e.pending_approvals_for_task(&task_id);
            if let Some(x) = list.first() {
                return x.clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("first approval did not appear");
    assert_eq!(first["command"], json!("cargo test --workspace"));
    e.respond_approval(first["approval_id"].as_str().unwrap(), "acceptForSession")
        .await
        .unwrap();

    // 第 2 条 cargo clippy 应被粘性「本会话允许」自动放行，直接停在第 3 条危险命令 rm -rf /tmp/danger
    let danger = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = e.pending_approvals_for_task(&task_id);
            if let Some(x) = list.first() {
                return x.clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("danger approval did not appear");
    assert_eq!(danger["command"], json!("rm -rf /tmp/danger"), "cargo clippy 应已粘性自动放行");
    assert_eq!(danger["dangerous"], json!(true));
    e.respond_approval(danger["approval_id"].as_str().unwrap(), "decline")
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn 1 did not finish");

    // Turn 2：同会话追问，git status 应继续被「本会话允许」粘住自动放行，无需再审批
    e.dispatch(&task_id, DispatchInput { text: "TURN2".into(), ..Default::default() })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn 2 should auto-approve via sticky session allow");
    assert!(e.pending_approvals_for_task(&task_id).is_empty());

    // 显式切回「每次询问」（supervised）后应清除粘性放行，Turn 3 的 cargo check 须再次弹出审批
    e.task_security_policy_set(&task_id, Some("supervised")).unwrap();
    e.dispatch(&task_id, DispatchInput { text: "TURN3".into(), ..Default::default() })
        .await
        .unwrap();
    let third = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = e.pending_approvals_for_task(&task_id);
            if let Some(x) = list.first() {
                return x.clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn 3 should prompt again after switching to supervised");
    assert_eq!(third["command"], json!("cargo check"));
    e.respond_approval(third["approval_id"].as_str().unwrap(), "accept")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while db(&e).is_task_busy(&task_id).unwrap() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("turn 3 did not finish");

    let detail = db(&e).task_detail(&task_id).unwrap();
    let approval_cmds: Vec<&str> = detail
        .items
        .iter()
        .filter(|i| i.kind == devpulse_core::model::ItemKind::ApprovalRequest)
        .filter_map(|i| i.payload.pointer("/params/command").and_then(Value::as_str))
        .collect();
    assert_eq!(
        approval_cmds,
        vec!["cargo test --workspace", "rm -rf /tmp/danger", "cargo check"],
        "cargo clippy 与 git status 必须被本会话允许粘住自动放行，不落审批卡"
    );

    e.shutdown().await;
}

#[tokio::test]
async fn bot_gateway_http_errors_distinguish_rate_limit_from_auth_failure() {
    use devpulse_core::bot::hash;

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let mut s = Store::open_in_memory().unwrap();
    let pid = s
        .add_project("myproj", &repo.to_string_lossy(), None)
        .unwrap()
        .project
        .id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    s.bot_invite(
        &bot,
        "127.0.0.1",
        None,
        &owner.public(),
        "ticket",
        std::slice::from_ref(&pid),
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

    // 预置一条已存在 origin_trace_id，用于触发 LoopDetected 限流保护（HTTP 429）
    let existing = s
        .create_task(&serde_json::from_value(json!({"project_id": pid, "engine": "codex"})).unwrap())
        .unwrap()
        .task
        .id;
    s.bot_mark_remote(&existing, &bot, "dup-trace-1").unwrap();

    let e = Engine::new(
        Arc::new(Mutex::new(s)),
        dir.path().to_path_buf(),
        Arc::new(|_| {}),
    );
    let cfg: crate::agents::AgentConfig = serde_json::from_value(json!({
        "id": "codex",
        "name": "Codex",
        "driver": "codex_app_server",
        "command": "codex",
        "enabled": true,
        "builtin": true
    }))
    .unwrap();
    e.agents_save(cfg).unwrap();
    save(&bot, &owner).unwrap();

    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let server = serve(e.clone(), l).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{port}/api/bot/v1");

    // 1. 触发循环/重复请求限流保护：返回 HTTP 429 且文案明确提示限流，绝不误报未授权或鉴权失效
    let loop_frame = peer
        .seal(
            &bot,
            &owner.public(),
            "owner/start",
            &json!({"token":"token","project":"myproj","text":"dup","origin_trace_id":"dup-trace-1"}),
        )
        .unwrap();
    let loop_resp = http
        .post(format!("{url}/owner/start"))
        .bearer_auth("token")
        .header(devpulse_core::protocol::HEADER_MIAOMO, "1")
        .json(&loop_frame)
        .send()
        .await
        .unwrap();
    assert_eq!(loop_resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let loop_body: Value = loop_resp.json().await.unwrap();
    let loop_err = loop_body["error"].as_str().unwrap_or("");
    assert!(loop_err.contains("限流"), "expected rate-limit error, got: {loop_err}");
    assert!(!loop_err.contains("未授权") && !loop_err.contains("鉴权失效"));

    // 2. 真实错误令牌：前 5 次返回 HTTP 403 且明确提示鉴权失效，第 6 次触发临时限流返回 HTTP 429
    for i in 0..6 {
        let bad_resp = http
            .post(format!("{url}/owner/start"))
            .bearer_auth("wrong-token")
            .header(devpulse_core::protocol::HEADER_MIAOMO, "1")
            .json(&loop_frame)
            .send()
            .await
            .unwrap();
        let status = bad_resp.status();
        let body: Value = bad_resp.json().await.unwrap();
        let msg = body["error"].as_str().unwrap_or("");
        if i < 5 {
            assert_eq!(status, reqwest::StatusCode::FORBIDDEN);
            assert!(msg.contains("鉴权失效") && !msg.contains("限流"), "unexpected 403 msg: {msg}");
        } else {
            assert_eq!(status, reqwest::StatusCode::TOO_MANY_REQUESTS);
            assert!(msg.contains("限流"), "unexpected 429 msg: {msg}");
        }
    }

    server.abort();
    e.shutdown().await;
}

#[tokio::test]
async fn bot_start_supports_separate_title_and_strips_model_prefix_when_auto_extracted() {
    tokio::time::timeout(Duration::from_secs(30), async {
        bot_start_supports_separate_title_and_strips_model_prefix_when_auto_extracted_inner().await;
    })
    .await
    .expect("bot_start_supports_separate_title_and_strips_model_prefix_when_auto_extracted timed out");
}

#[cfg(test)]
async fn bot_start_supports_separate_title_and_strips_model_prefix_when_auto_extracted_inner() {
    use devpulse_core::bot::hash;

    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo-title");
    std::fs::create_dir_all(&repo_dir).unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo_dir).status().unwrap().success());
    assert!(std::process::Command::new("git").args(["config", "user.email", "t@e.c"]).current_dir(&repo_dir).status().unwrap().success());
    assert!(std::process::Command::new("git").args(["config", "user.name", "T"]).current_dir(&repo_dir).status().unwrap().success());
    std::fs::write(repo_dir.join("README.md"), "hi\n").unwrap();
    assert!(std::process::Command::new("git").args(["add", "."]).current_dir(&repo_dir).status().unwrap().success());
    assert!(std::process::Command::new("git").args(["commit", "-q", "-m", "init"]).current_dir(&repo_dir).status().unwrap().success());

    let mut s = Store::open_in_memory().unwrap();
    let project = s
        .add_project("myproj", &repo_dir.to_string_lossy(), None)
        .unwrap()
        .project
        .id;
    let bot = new_id();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    s.bot_invite(&bot, "127.0.0.1", None, &owner.public(), "ticket", std::slice::from_ref(&project), true).unwrap();
    let code = s.bot_claim(&bot, "ticket", &peer.public(), &hash("token"), &json!({"name":"Muse"})).unwrap();
    s.bot_confirm(&bot, &code).unwrap();
    let binding = s.bots().unwrap().remove(0);

    let e = Engine::new(Arc::new(Mutex::new(s)), dir.path().to_owned(), Arc::new(|_| {}));

    // 注册一个立即结束的轻量假 ACP Agent
    let mock_bin = dir.path().join("mock-acp-title.py");
    std::fs::write(
        &mock_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}}) + "\n")
    elif m == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"s-title"}}) + "\n")
    elif m == "session/prompt":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cfg: crate::agents::AgentConfig = serde_json::from_value(json!({
        "id": "mock-acp-title",
        "name": "Mock Title ACP",
        "driver": "acp",
        "command": mock_bin,
        "enabled": true,
        "builtin": false
    }))
    .unwrap();
    e.agents_save(cfg).unwrap();

    // 1. 显式传入独立 title 字段：直接使用独立标题（TitleSource::User），不改动 prompt 正文
    let f1 = peer.seal(&bot, &owner.public(), "owner/start", &json!({})).unwrap();
    let res1 = execute(
        &e,
        &binding,
        &f1,
        &json!({
            "project_id": project,
            "agent": "mock-acp-title",
            "title": "独立标题：支持 Bot 标题字段",
            "text": "[gpt-5.4] 详细任务正文\n请按规范实现"
        }),
    )
    .await
    .unwrap();
    let tid1 = res1["task_id"].as_str().unwrap();
    assert_eq!(res1["title"], json!("独立标题：支持 Bot 标题字段"));
    let t1 = db(&e).get_task(tid1).unwrap();
    assert_eq!(t1.title, "独立标题：支持 Bot 标题字段");
    assert_eq!(t1.title_source, TitleSource::User);

    // 2. 不传 title 字段且正文带模型前缀：自动剥离模型前缀并标记 TitleSource::Auto
    let f2 = peer.seal(&bot, &owner.public(), "owner/start", &json!({})).unwrap();
    let res2 = execute(
        &e,
        &binding,
        &f2,
        &json!({
            "project_id": project,
            "agent": "mock-acp-title",
            "text": "[Claude Opus 4.6] 修复登录页白屏\n补充单测"
        }),
    )
    .await
    .unwrap();
    let tid2 = res2["task_id"].as_str().unwrap();
    assert_eq!(res2["title"], json!("修复登录页白屏"));
    let t2 = db(&e).get_task(tid2).unwrap();
    assert_eq!(t2.title, "修复登录页白屏");
    assert_eq!(t2.title_source, TitleSource::Auto);

    // 3. 传空白 title 且首行仅为模型元数据行：回退自动提取并跳过模型元数据行
    let f3 = peer.seal(&bot, &owner.public(), "owner/start", &json!({})).unwrap();
    let res3 = execute(
        &e,
        &binding,
        &f3,
        &json!({
            "project_id": project,
            "agent": "mock-acp-title",
            "title": "   ",
            "text": "模型：gpt-5.4\n用 codex 排查审批阻塞"
        }),
    )
    .await
    .unwrap();
    let tid3 = res3["task_id"].as_str().unwrap();
    assert_eq!(res3["title"], json!("排查审批阻塞"));
    let t3 = db(&e).get_task(tid3).unwrap();
    assert_eq!(t3.title, "排查审批阻塞");
    assert_eq!(t3.title_source, TitleSource::Auto);

    e.shutdown().await;
}
