//! 需求流程②桌面壳命令层：需求关联、确定性检查、AI 只读 Diff 审计、偏离决策、需求变更草稿与知识库演进同步。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::drift::{
    AiAuditResult, DriftEnforcement, DriftReport, EffectiveDriftPolicy, RequirementCandidate,
    TaskRequirementSpec, UpsertTaskRequirement,
};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::model::{ItemKind, SpaceKind, WorkspaceMode};
use devpulse_runner::{EngineEvent, EngineSettings, drift, git, kb_qa, project};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{Emitter, State};
use tokio::sync::oneshot;

use crate::{AppState, CmdResult, err, project_root, store};

pub fn hub_drift_policy_meta_key(project_id: &str) -> String {
    format!("hub_project_drift_policy:{project_id}")
}

/// 检测与确认时是否自动写入仓库里的演进记录：只对团队空间的任务生效。
/// 个人空间的结果只留在任务里，用户点「同步演进记录」或发起需求变更时才写仓库。
fn auto_sync_kb(s: &Store, space_id: &str) -> bool {
    s.get_space(space_id).is_ok_and(|sp| sp.kind == SpaceKind::Team)
}

/// 解析项目当前生效的偏离策略：团队管理员设为 `block` 时锁定强制阻断，不可在本地降级。
pub fn resolve_effective_policy(
    s: &Store,
    settings: &EngineSettings,
    project_id: Option<&str>,
) -> EffectiveDriftPolicy {
    if let Some(pid) = project_id
        && let Ok(Some(raw)) = s.meta_get(&hub_drift_policy_meta_key(pid))
        && DriftEnforcement::parse(&raw) == DriftEnforcement::Block
    {
        return EffectiveDriftPolicy {
            mode: DriftEnforcement::Block.as_str().into(),
            source: "hub_admin".into(),
            locked_by_admin: true,
            reason: "团队管理员已为该项目启用偏离强制阻断策略（需修复偏离或走需求变更更新基线）".into(),
        };
    }

    if DriftEnforcement::parse(&settings.drift_enforcement) == DriftEnforcement::Block {
        return EffectiveDriftPolicy {
            mode: DriftEnforcement::Block.as_str().into(),
            source: "local_setting".into(),
            locked_by_admin: false,
            reason: "已在本机「设置 → 规范与知识库」开启偏离强制阻断策略".into(),
        };
    }

    EffectiveDriftPolicy {
        mode: DriftEnforcement::WarnConfirm.as_str().into(),
        source: "default".into(),
        locked_by_admin: false,
        reason: "默认策略：偏离时提示走需求变更流程，需勾选确认说明后继续（不静默放行也不硬阻断）".into(),
    }
}

#[derive(Serialize)]
pub struct DocHashResult {
    pub path: String,
    pub hash: String,
    pub snapshot: String,
}

#[derive(Serialize)]
pub struct ChangeFlowResult {
    pub cr_doc_path: Option<String>,
    pub baseline_doc_path: Option<String>,
    pub report: DriftReport,
}

#[derive(Deserialize)]
pub struct DriftRunReq {
    pub task_id: String,
    /// `pre_commit` | `pre_merge` | `manual`
    #[serde(default = "default_manual_trigger")]
    pub trigger: String,
    #[serde(default)]
    pub commit_message: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default = "default_true")]
    pub run_ai: bool,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_true")]
    pub sync_kb: bool,
}

fn default_manual_trigger() -> String {
    "manual".into()
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize)]
struct DriftAuditStreamEvent {
    task_id: String,
    audit_id: String,
    /// `status` | `delta` | `done`
    phase: String,
    text: String,
}

#[tauri::command]
pub async fn drift_candidates(st: State<'_, AppState>, project_id: String) -> CmdResult<Vec<RequirementCandidate>> {
    let (root, feishu_items, req_batches) = {
        let s = store(&st);
        let p = s.get_project(&project_id).map_err(err)?;
        let root = p
            .local_path
            .map(PathBuf::from)
            .filter(|d| d.is_dir());
        let items = s.list_feishu_items(Some(&project_id), None).unwrap_or_default();
        let batches = s.list_requirement_batches(&project_id).unwrap_or_default();
        (root, items, batches)
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut out: Vec<RequirementCandidate> = Vec::new();
        // 1. 优先汇总需求流程①已人工确认落库的拆解条目（直连闭环）
        for batch in req_batches {
            let doc_path = batch
                .source_ref
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .and_then(|raw| {
                    let repo = root.as_deref()?;
                    let p = PathBuf::from(raw);
                    if p.is_absolute() {
                        p.strip_prefix(repo)
                            .ok()
                            .map(|r| r.to_string_lossy().replace('\\', "/"))
                    } else {
                        Some(raw.replace('\\', "/"))
                    }
                });
            let baseline_hash = doc_path
                .as_deref()
                .and_then(|dp| root.as_deref().and_then(|r| drift::compute_doc_hash(r, dp).ok()))
                .map(|(h, _)| h);

            for it in batch.items {
                if it.status == "declined" {
                    continue;
                }
                let criteria = it
                    .acceptance_criteria
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, text)| {
                        let t = text.trim().to_string();
                        (!t.is_empty()).then(|| devpulse_core::drift::AcceptanceCriterion {
                            id: format!("AC-{}", idx + 1),
                            text: t,
                            required: true,
                        })
                    })
                    .collect();
                let mut allowed_paths = Vec::new();
                let end_hint = it.suggested_end.trim();
                if !end_hint.is_empty() && end_hint.contains('/') {
                    allowed_paths.push(end_hint.to_string());
                }
                let mod_hint = it.suggested_module.trim();
                if !mod_hint.is_empty() && mod_hint.contains('/') && !allowed_paths.contains(&mod_hint.to_string()) {
                    allowed_paths.push(mod_hint.to_string());
                }
                let hash = baseline_hash.clone().or_else(|| {
                    let seed = format!(
                        "{}\n{}\n{}",
                        it.title, it.description, it.source_quote
                    );
                    Some(drift::compute_content_hash(&seed))
                });
                out.push(RequirementCandidate {
                    source: "breakdown".into(),
                    requirement_id: it.code,
                    title: it.title,
                    summary: if !it.description.trim().is_empty() {
                        it.description
                    } else {
                        it.source_quote
                    },
                    doc_path: doc_path.clone(),
                    baseline_hash: hash,
                    feishu_item_id: None,
                    source_url: it.bitable_url.or_else(|| batch.source_url.clone()),
                    acceptance_criteria: criteria,
                    allowed_paths,
                });
            }
        }
        // 2. 追加知识库需求拆解 Markdown 文档与飞书需求条目
        out.extend(drift::discover_requirement_candidates(root.as_deref(), &feishu_items));
        out
    })
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn drift_doc_hash(
    st: State<'_, AppState>,
    project_id: String,
    doc_path: String,
) -> CmdResult<DocHashResult> {
    let root = project_root(&st, &project_id)?;
    let rel = doc_path.trim().replace('\\', "/");
    tauri::async_runtime::spawn_blocking(move || {
        let (hash, snapshot) = drift::compute_doc_hash(&root, &rel)?;
        Ok(DocHashResult {
            path: rel,
            hash,
            snapshot,
        })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub fn drift_task_spec_get(st: State<'_, AppState>, task_id: String) -> CmdResult<Option<TaskRequirementSpec>> {
    store(&st).get_task_requirement(&task_id).map_err(err)
}

#[tauri::command]
pub async fn drift_task_spec_save(
    st: State<'_, AppState>,
    mut input: UpsertTaskRequirement,
) -> CmdResult<TaskRequirementSpec> {
    // 若指定了基线文档但未携带哈希，自动从项目目录读取计算 SHA-256 锁定基线
    let need_hash = input
        .baseline_doc_path
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty())
        && input
            .baseline_hash
            .as_deref()
            .is_none_or(|h| h.trim().is_empty());

    if need_hash {
        let repo_opt = {
            let s = store(&st);
            let task = s.get_task(&input.task_id).map_err(err)?;
            task.project_id
                .as_deref()
                .and_then(|pid| s.get_project(pid).ok())
                .and_then(|p| p.local_path)
                .map(PathBuf::from)
                .filter(|d| d.is_dir())
        };
        if let (Some(root), Some(doc)) = (repo_opt, input.baseline_doc_path.clone()) {
            let computed = tauri::async_runtime::spawn_blocking(move || drift::compute_doc_hash(&root, &doc))
                .await
                .map_err(err)?;
            if let Ok((hash, snapshot)) = computed {
                input.baseline_hash = Some(hash);
                if input.baseline_snapshot.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    input.baseline_snapshot = Some(snapshot);
                }
            }
        }
    }

    store(&st).upsert_task_requirement(input).map_err(err)
}

#[tauri::command]
pub fn drift_task_spec_delete(st: State<'_, AppState>, task_id: String) -> CmdResult<()> {
    store(&st).delete_task_requirement(&task_id).map_err(err)
}

#[tauri::command]
pub async fn drift_task_spec_refresh_baseline(
    st: State<'_, AppState>,
    task_id: String,
) -> CmdResult<TaskRequirementSpec> {
    let (spec, repo_opt, feishu_rev) = {
        let s = store(&st);
        let spec = s
            .get_task_requirement(&task_id)
            .map_err(err)?
            .ok_or_else(|| "该任务尚未关联需求条目".to_string())?;
        let task = s.get_task(&task_id).map_err(err)?;
        let repo_opt = task
            .project_id
            .as_deref()
            .and_then(|pid| s.get_project(pid).ok())
            .and_then(|p| p.local_path)
            .map(PathBuf::from)
            .filter(|d| d.is_dir());
        let feishu_rev = spec.feishu_item_id.as_deref().and_then(|fid| {
            task.project_id
                .as_deref()
                .and_then(|pid| s.list_feishu_items(Some(pid), None).ok())
                .and_then(|list| list.into_iter().find(|it| it.id == fid))
                .map(|it| it.revision_hash)
        });
        (spec, repo_opt, feishu_rev)
    };

    if let Some(doc_path) = spec.baseline_doc_path.clone() {
        let root = repo_opt.ok_or_else(|| "该项目未绑定本地目录，无法重新计算基线文档哈希".to_string())?;
        let (hash, snapshot) = tauri::async_runtime::spawn_blocking(move || drift::compute_doc_hash(&root, &doc_path))
            .await
            .map_err(err)??;
        return store(&st)
            .refresh_task_requirement_baseline(&task_id, &hash, Some(&snapshot))
            .map_err(err);
    }

    if let Some(rev) = feishu_rev {
        return store(&st)
            .refresh_task_requirement_baseline(&task_id, &rev, None)
            .map_err(err);
    }

    Err("该需求条目未绑定基线文档或飞书条目，无需刷新基线哈希".into())
}

#[tauri::command]
pub fn drift_policy_get(st: State<'_, AppState>, project_id: Option<String>) -> EffectiveDriftPolicy {
    let settings = st.engine.settings();
    resolve_effective_policy(&store(&st), &settings, project_id.as_deref())
}

#[tauri::command]
pub fn drift_find_task_for_branch(
    st: State<'_, AppState>,
    project_id: String,
    branch: String,
) -> CmdResult<Option<String>> {
    store(&st)
        .find_task_by_project_branch(&project_id, &branch)
        .map_err(err)
}

#[tauri::command]
pub fn drift_reports_list(st: State<'_, AppState>, task_id: String) -> CmdResult<Vec<DriftReport>> {
    store(&st).list_drift_reports(&task_id, 30).map_err(err)
}

#[tauri::command]
pub async fn drift_check_stop(qa_svc: State<'_, Arc<kb_qa::KbQaService>>, audit_id: String) -> CmdResult<()> {
    qa_svc.stop(&audit_id).await
}

/// 运行完整偏离检测（确定性检查 + AI 只读 Diff 审计），保存报告、写入任务对话流并同步知识库演进记录。
#[tauri::command]
pub async fn drift_run_check(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    qa_svc: State<'_, Arc<kb_qa::KbQaService>>,
    req: DriftRunReq,
) -> CmdResult<DriftReport> {
    let trigger = match req.trigger.trim() {
        "pre_commit" => "pre_commit".to_string(),
        "pre_merge" => "pre_merge".to_string(),
        _ => "manual".to_string(),
    };
    let settings = st.engine.settings();

    // 1. 收集任务、会话、项目路径、需求绑定、策略与飞书修订版本
    let (
        task,
        session,
        project_name,
        repo_root,
        spec,
        policy,
        feishu_rev,
        latest_turn_id,
    ) = {
        let s = store(&st);
        let detail = s.task_detail(&req.task_id).map_err(err)?;
        let session = detail
            .sessions
            .last()
            .cloned()
            .ok_or_else(|| "任务没有活动会话".to_string())?;
        let proj = detail
            .task
            .project_id
            .as_deref()
            .and_then(|pid| s.get_project(pid).ok());
        let project_name = proj
            .as_ref()
            .map(|p| p.project.name.clone())
            .unwrap_or_else(|| "独立任务".into());
        let repo_root = proj
            .as_ref()
            .and_then(|p| p.local_path.clone())
            .map(PathBuf::from)
            .filter(|d| d.is_dir());
        let spec = s.get_task_requirement(&req.task_id).map_err(err)?;
        let policy = resolve_effective_policy(&s, &settings, detail.task.project_id.as_deref());
        let feishu_rev = spec.as_ref().and_then(|sp| {
            let fid = sp.feishu_item_id.as_deref()?;
            let pid = detail.task.project_id.as_deref()?;
            s.list_feishu_items(Some(pid), None)
                .ok()?
                .into_iter()
                .find(|it| it.id == fid)
                .map(|it| it.revision_hash)
        });
        let latest_turn_id = detail.turns.last().map(|t| t.id.clone());
        (
            detail.task,
            session,
            project_name,
            repo_root,
            spec,
            policy,
            feishu_rev,
            latest_turn_id,
        )
    };

    let work_cwd = session
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|d| d.is_dir());
    let branch_name = req
        .branch
        .clone()
        .or_else(|| session.branch.clone());

    // 2. 在阻塞线程采集 Git 变动文件、提交标题、脱敏 Diff 与确定性检查结果
    let repo_root_c = repo_root.clone();
    let work_cwd_c = work_cwd.clone();
    let trigger_c = trigger.clone();
    let branch_c = branch_name.clone();
    let commit_msg_c = req.commit_message.clone();
    let base_recorded = session.base_commit.clone();
    let in_place = session.workspace_mode == WorkspaceMode::InPlace;
    let spec_c = spec.clone();
    let feishu_rev_c = feishu_rev.clone();

    let (base_commit, head_commit, changed_files, diff_text, deterministic_checks) =
        tauri::async_runtime::spawn_blocking(move || -> CmdResult<_> {
            let mut effective_base = base_recorded.clone();
            let mut head_commit: Option<String> = None;
            let mut commit_subjects: Vec<String> = Vec::new();
            let mut changed_files: Vec<String> = Vec::new();
            let mut diff_text = String::new();

            if trigger_c == "pre_merge"
                && let Some(ref repo) = repo_root_c
                && let Some(ref br) = branch_c
                && git::is_repo(repo)
            {
                head_commit = git::run(repo, &["rev-parse", br]).ok().or_else(|| git::head_commit(repo));
                effective_base = git::run(repo, &["merge-base", "HEAD", br])
                    .ok()
                    .or(effective_base);
                let subj_raw = git::run(repo, &["log", "--format=%s", &format!("HEAD..{br}")])
                    .unwrap_or_default();
                commit_subjects = subj_raw
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                if let Ok((files, diff)) = drift::collect_audit_diff(repo, "HEAD", Some(br)) {
                    changed_files = files;
                    diff_text = diff;
                }
            } else if let Some(ref cwd) = work_cwd_c
                && git::is_repo(cwd)
            {
                head_commit = git::head_commit(cwd);
                let resolved_base = match effective_base.as_deref() {
                    Some(b) if !b.trim().is_empty() => {
                        git::resolve_diff_base(cwd, b, branch_c.as_deref(), in_place)
                    }
                    _ => head_commit.clone().unwrap_or_else(|| "HEAD".into()),
                };
                effective_base = Some(resolved_base.clone());
                if head_commit.as_deref() != Some(resolved_base.as_str()) {
                    let subj_raw = git::run(
                        cwd,
                        &["log", "--format=%s", &format!("{resolved_base}..HEAD")],
                    )
                    .unwrap_or_default();
                    commit_subjects = subj_raw
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                }
                if let Ok((files, diff)) = drift::collect_audit_diff(cwd, &resolved_base, None) {
                    changed_files = files;
                    diff_text = diff;
                }
            }

            let checks = drift::run_deterministic_checks(&drift::DeterministicInput {
                repo_root: repo_root_c.as_deref(),
                work_cwd: work_cwd_c.as_deref(),
                trigger: &trigger_c,
                commit_message: commit_msg_c.as_deref(),
                branch: branch_c.as_deref(),
                changed_files: &changed_files,
                commit_subjects: &commit_subjects,
                spec: spec_c.as_ref(),
                current_feishu_revision: feishu_rev_c.as_deref(),
            });
            Ok((effective_base, head_commit, changed_files, diff_text, checks))
        })
        .await
        .map_err(err)??;

    // 3. AI 只读审计 diff 对照验收标准（仅在启用 AI 且存在验收标准时调用只读 Agent）
    let ai_audit: Option<AiAuditResult> = if !req.run_ai {
        None
    } else if let Some(ref sp) = spec {
        if sp.acceptance_criteria.is_empty() {
            Some(AiAuditResult {
                agent: "none".into(),
                model: None,
                status: "skipped".into(),
                summary: "任务已关联需求但未填写验收标准，已跳过 AI 逐条验收审计（确定性检查已完成）".into(),
                items: vec![],
                extra_scope_findings: vec![],
                error: None,
            })
        } else {
            let audit_root = if trigger == "pre_merge" {
                repo_root.clone().or_else(|| work_cwd.clone())
            } else {
                work_cwd.clone().or_else(|| repo_root.clone())
            };
            if let Some(root_dir) = audit_root {
                Some(
                    run_readonly_ai_audit(
                        &app,
                        qa_svc.inner(),
                        &task.id,
                        task.project_id.as_deref(),
                        &project_name,
                        &task.title,
                        &root_dir,
                        sp,
                        &deterministic_checks,
                        &diff_text,
                        req.agent.as_deref(),
                        req.model.clone(),
                        req.effort.clone(),
                    )
                    .await,
                )
            } else {
                Some(AiAuditResult {
                    agent: "none".into(),
                    model: None,
                    status: "skipped".into(),
                    summary: "当前项目为免仓库空工作区，暂无本地代码 Diff 供 AI 审计".into(),
                    items: vec![],
                    extra_scope_findings: vec![],
                    error: None,
                })
            }
        }
    } else {
        None
    };

    // 4. 综合判定与持久化
    let overall_status =
        drift::compute_overall_status(spec.as_ref(), &deterministic_checks, ai_audit.as_ref())
            .to_string();
    let now = now_ms();
    let mut report = DriftReport {
        id: new_id(),
        task_id: task.id.clone(),
        project_id: task.project_id.clone(),
        trigger,
        requirement_id: spec
            .as_ref()
            .map(|s| s.requirement_id.clone())
            .filter(|s| !s.is_empty()),
        requirement_title: spec
            .as_ref()
            .map(|s| s.requirement_title.clone())
            .filter(|s| !s.is_empty()),
        target_branch: branch_name,
        base_commit,
        head_commit,
        changed_files,
        deterministic_checks,
        ai_audit,
        overall_status: overall_status.clone(),
        enforcement_mode: policy.mode.clone(),
        user_action: if overall_status == "drifted" && policy.mode == "block" {
            "blocked".into()
        } else {
            "pending".into()
        },
        user_note: None,
        kb_doc_path: None,
        created_at: now,
        updated_at: now,
    };

    // 5. 团队任务自动同步写入知识库演进记录（本地已检出项目）
    let write_repo = req.sync_kb && auto_sync_kb(&store(&st), &task.space_id);
    if write_repo
        && let Some(root) = repo_root.clone()
    {
        let pname = project_name.clone();
        let ttitle = task.title.clone();
        let sp_kb = spec.clone();
        let rep_kb = report.clone();
        if let Ok(Ok(kb_path)) = tauri::async_runtime::spawn_blocking(move || {
            drift::sync_report_to_kb_evolution(&root, &pname, &ttitle, sp_kb.as_ref(), &rep_kb)
        })
        .await
        {
            report.kb_doc_path = Some(kb_path);
        }
    }

    // 6. 写入 SQLite 并追加到任务步骤流
    let appended_item = {
        let mut s = store(&st);
        s.save_drift_report(&report).map_err(err)?;
        if let Some(tid) = latest_turn_id.as_deref() {
            let det_drifts = report
                .deterministic_checks
                .iter()
                .filter(|c| c.status == "drift")
                .count();
            let ai_drifts = report
                .ai_audit
                .as_ref()
                .map(|a| a.items.iter().filter(|i| i.verdict == "drifted").count())
                .unwrap_or(0);
            let ai_ok = report
                .ai_audit
                .as_ref()
                .map(|a| a.items.iter().filter(|i| i.verdict == "compliant").count())
                .unwrap_or(0);
            let ai_inc = report
                .ai_audit
                .as_ref()
                .map(|a| a.items.iter().filter(|i| i.verdict == "inconclusive").count())
                .unwrap_or(0);
            let payload = json!({
                "type": "drift_report",
                "reportId": report.id,
                "trigger": report.trigger,
                "overallStatus": report.overall_status,
                "enforcementMode": report.enforcement_mode,
                "requirementId": report.requirement_id,
                "requirementTitle": report.requirement_title,
                "detDrifts": det_drifts,
                "aiCompliant": ai_ok,
                "aiDrifted": ai_drifts,
                "aiInconclusive": ai_inc,
                "summary": report.ai_audit.as_ref().map(|a| a.summary.clone()).unwrap_or_default(),
                "kbDocPath": report.kb_doc_path,
            });
            s.append_item(
                tid,
                ItemKind::Notice,
                Some(&format!("drift:{}", report.id)),
                &payload,
            )
            .ok()
            .flatten()
        } else {
            None
        }
    };

    if let Some(item) = appended_item {
        let _ = app.emit(
            "dp-event",
            EngineEvent::ItemAppended {
                task_id: task.id.clone(),
                item,
            },
        );
    }

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
async fn run_readonly_ai_audit(
    app: &tauri::AppHandle,
    qa_svc: &Arc<kb_qa::KbQaService>,
    task_id: &str,
    project_id: Option<&str>,
    project_name: &str,
    task_title: &str,
    root_dir: &Path,
    spec: &TaskRequirementSpec,
    deterministic: &[devpulse_core::drift::DeterministicCheck],
    diff_text: &str,
    preferred_agent: Option<&str>,
    model: Option<String>,
    effort: Option<String>,
) -> AiAuditResult {
    let available = tauri::async_runtime::spawn_blocking(kb_qa::discover_agents)
        .await
        .unwrap_or_default();

    let chosen = preferred_agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|want| available.iter().find(|a| a.id.eq_ignore_ascii_case(want) && a.available))
        .or_else(|| available.iter().find(|a| a.available));

    let Some(agent_info) = chosen else {
        return AiAuditResult {
            agent: "none".into(),
            model: None,
            status: "skipped".into(),
            summary: "本机未检测到可用只读审计 Agent（Codex / Claude Code / OpenCode / Gemini），已完成确定性检查".into(),
            items: spec
                .acceptance_criteria
                .iter()
                .map(|c| devpulse_core::drift::CriterionVerdict {
                    criterion_id: c.id.clone(),
                    criterion_text: c.text.clone(),
                    verdict: "inconclusive".into(),
                    evidence: "未安装可用只读审计 Agent，无法自动比对 Diff，请人工复核".into(),
                    suggestion: Some("安装并登录 Codex / Claude Code 后即可启用自动 AI 只读审计".into()),
                })
                .collect(),
            extra_scope_findings: vec![],
            error: None,
        };
    };

    let agent_id = agent_info.id.clone();
    let model_used = if agent_id == "codex" {
        model.filter(|m| !m.trim().is_empty())
    } else {
        None
    };
    let prompt = drift::build_audit_prompt(project_name, task_title, spec, deterministic, diff_text);

    let buffer = Arc::new(Mutex::new(String::new()));
    let (done_tx, done_rx) = oneshot::channel::<(String, Option<String>)>();
    let done_slot = Arc::new(Mutex::new(Some(done_tx)));

    let buf_ev = buffer.clone();
    let done_ev = done_slot.clone();
    let app_ev = app.clone();
    let tid_ev = task_id.to_string();

    let emit: kb_qa::QaEmit = Arc::new(move |ev: kb_qa::KbQaEvent| match ev {
        kb_qa::KbQaEvent::Status { qa_id, text } => {
            let _ = app_ev.emit(
                "dp-drift-audit",
                DriftAuditStreamEvent {
                    task_id: tid_ev.clone(),
                    audit_id: qa_id,
                    phase: "status".into(),
                    text,
                },
            );
        }
        kb_qa::KbQaEvent::Delta { qa_id, kind, delta } => {
            if kind == "agent" {
                buf_ev.lock().unwrap_or_else(|e| e.into_inner()).push_str(&delta);
                let _ = app_ev.emit(
                    "dp-drift-audit",
                    DriftAuditStreamEvent {
                        task_id: tid_ev.clone(),
                        audit_id: qa_id,
                        phase: "delta".into(),
                        text: delta,
                    },
                );
            }
        }
        kb_qa::KbQaEvent::Done { qa_id, status, error, .. } => {
            let _ = app_ev.emit(
                "dp-drift-audit",
                DriftAuditStreamEvent {
                    task_id: tid_ev.clone(),
                    audit_id: qa_id,
                    phase: "done".into(),
                    text: error.clone().unwrap_or_else(|| status.clone()),
                },
            );
            if let Some(tx) = done_ev.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send((status, error));
            }
        }
        kb_qa::KbQaEvent::Started { .. } => {}
    });

    let audit_id = match qa_svc
        .start_custom(
            kb_qa::CustomPromptRequest {
                origin: kb_qa::AuxOrigin {
                    purpose: "drift_audit",
                    project_id: project_id.map(str::to_string),
                    task_id: Some(task_id.to_string()),
                },
                project_root: root_dir.to_path_buf(),
                agent: agent_id.clone(),
                model: model_used.clone(),
                effort,
                system_prompt: drift::DRIFT_AUDIT_SYSTEM_PROMPT.to_string(),
                prompt,
            },
            emit,
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            return AiAuditResult {
                agent: agent_id,
                model: model_used,
                status: "failed".into(),
                summary: format!("启动只读审计 Agent 失败：{e}"),
                items: spec
                    .acceptance_criteria
                    .iter()
                    .map(|c| devpulse_core::drift::CriterionVerdict {
                        criterion_id: c.id.clone(),
                        criterion_text: c.text.clone(),
                        verdict: "inconclusive".into(),
                        evidence: format!("AI 审计启动失败：{e}"),
                        suggestion: Some("请检查本机 Agent 登录状态后重试".into()),
                    })
                    .collect(),
                extra_scope_findings: vec![],
                error: Some(e),
            };
        }
    };

    let wait_res = tokio::time::timeout(Duration::from_secs(180), done_rx).await;
    match wait_res {
        Ok(Ok((status, err_opt))) if status == "completed" => {
            let raw = buffer.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut parsed = drift::parse_ai_audit_output(&agent_id, model_used, &raw, &spec.acceptance_criteria);
            if parsed.error.is_none() {
                parsed.error = err_opt;
            }
            parsed
        }
        Ok(Ok((status, err_opt))) => {
            let msg = err_opt.unwrap_or_else(|| format!("AI 审计未完成（状态：{status}）"));
            AiAuditResult {
                agent: agent_id,
                model: model_used,
                status: "failed".into(),
                summary: msg.clone(),
                items: spec
                    .acceptance_criteria
                    .iter()
                    .map(|c| devpulse_core::drift::CriterionVerdict {
                        criterion_id: c.id.clone(),
                        criterion_text: c.text.clone(),
                        verdict: "inconclusive".into(),
                        evidence: msg.clone(),
                        suggestion: Some("可重试偏离检测或人工核对 Diff".into()),
                    })
                    .collect(),
                extra_scope_findings: vec![],
                error: Some(msg),
            }
        }
        _ => {
            let _ = qa_svc.stop(&audit_id).await;
            let msg = "AI 只读审计超时（180 秒），已自动中止".to_string();
            AiAuditResult {
                agent: agent_id,
                model: model_used,
                status: "failed".into(),
                summary: msg.clone(),
                items: spec
                    .acceptance_criteria
                    .iter()
                    .map(|c| devpulse_core::drift::CriterionVerdict {
                        criterion_id: c.id.clone(),
                        criterion_text: c.text.clone(),
                        verdict: "inconclusive".into(),
                        evidence: msg.clone(),
                        suggestion: Some("可缩小改动范围或切换更快模型重试".into()),
                    })
                    .collect(),
                extra_scope_findings: vec![],
                error: Some(msg),
            }
        }
    }
}

/// 记录用户对偏离报告的处理决定（如确认偏离继续并留痕、或标记发起需求变更），团队任务同步更新知识库演进记录。
#[tauri::command]
pub async fn drift_record_decision(
    st: State<'_, AppState>,
    report_id: String,
    user_action: String,
    user_note: Option<String>,
) -> CmdResult<DriftReport> {
    let (mut report, task_title, project_name, repo_root, spec) = {
        let mut s = store(&st);
        let report = s
            .update_drift_report_decision(&report_id, &user_action, user_note.as_deref())
            .map_err(err)?;
        let task = s.get_task(&report.task_id).map_err(err)?;
        let proj = task
            .project_id
            .as_deref()
            .and_then(|pid| s.get_project(pid).ok());
        let project_name = proj
            .as_ref()
            .map(|p| p.project.name.clone())
            .unwrap_or_else(|| "独立任务".into());
        let repo_root = proj
            .as_ref()
            .and_then(|p| p.local_path.clone())
            .map(PathBuf::from)
            .filter(|d| d.is_dir() && auto_sync_kb(&s, &task.space_id));
        let spec = s.get_task_requirement(&report.task_id).ok().flatten();
        (report, task.title, project_name, repo_root, spec)
    };

    if let Some(root) = repo_root {
        let rep_kb = report.clone();
        if let Ok(Ok(kb_path)) = tauri::async_runtime::spawn_blocking(move || {
            drift::sync_report_to_kb_evolution(&root, &project_name, &task_title, spec.as_ref(), &rep_kb)
        })
        .await
        {
            if let Ok(updated) = store(&st).set_drift_report_kb_path(&report.id, &kb_path) {
                report = updated;
            }
        }
    }
    Ok(report)
}

/// 偏离时一键发起需求变更流程：在知识库生成 CR 变更申请草稿、标记报告为 `change_flow_started` 并更新演进记录。
#[tauri::command]
pub async fn drift_start_change_flow(
    st: State<'_, AppState>,
    task_id: String,
    report_id: String,
    note: Option<String>,
) -> CmdResult<ChangeFlowResult> {
    let (mut report, task_title, project_name, repo_root, spec) = {
        let mut s = store(&st);
        let report = s
            .update_drift_report_decision(
                &report_id,
                "change_flow_started",
                note.as_deref().or(Some("已走需求变更流程更新基线")),
            )
            .map_err(err)?;
        let task = s.get_task(&task_id).map_err(err)?;
        let proj = task
            .project_id
            .as_deref()
            .and_then(|pid| s.get_project(pid).ok());
        let project_name = proj
            .as_ref()
            .map(|p| p.project.name.clone())
            .unwrap_or_else(|| "独立任务".into());
        let repo_root = proj
            .as_ref()
            .and_then(|p| p.local_path.clone())
            .map(PathBuf::from)
            .filter(|d| d.is_dir());
        let spec = s.get_task_requirement(&task_id).ok().flatten();
        (report, task.title, project_name, repo_root, spec)
    };

    let baseline_doc_path = spec.as_ref().and_then(|sp| sp.baseline_doc_path.clone());
    let mut cr_doc_path: Option<String> = None;

    if let Some(root) = repo_root {
        let pname = project_name.clone();
        let ttitle = task_title.clone();
        let sp_c = spec.clone();
        let rep_c = report.clone();
        let (cr_res, kb_res) = tauri::async_runtime::spawn_blocking(move || {
            let cr = drift::write_change_flow_draft(&root, &pname, &ttitle, sp_c.as_ref(), &rep_c);
            let kb = drift::sync_report_to_kb_evolution(&root, &pname, &ttitle, sp_c.as_ref(), &rep_c);
            (cr, kb)
        })
        .await
        .map_err(err)?;
        if let Ok(p) = cr_res {
            cr_doc_path = Some(p);
        }
        if let Ok(kb_path) = kb_res
            && let Ok(updated) = store(&st).set_drift_report_kb_path(&report.id, &kb_path)
        {
            report = updated;
        }
    }

    Ok(ChangeFlowResult {
        cr_doc_path,
        baseline_doc_path,
        report,
    })
}

/// 手动将指定偏离报告重新同步到知识库演进记录。
#[tauri::command]
pub async fn drift_sync_report_to_kb(st: State<'_, AppState>, report_id: String) -> CmdResult<DriftReport> {
    let (report, task_title, project_name, repo_root, spec) = {
        let s = store(&st);
        let report = s
            .get_drift_report(&report_id)
            .map_err(err)?
            .ok_or_else(|| "未找到偏离检测报告".to_string())?;
        let task = s.get_task(&report.task_id).map_err(err)?;
        let proj = task
            .project_id
            .as_deref()
            .and_then(|pid| s.get_project(pid).ok())
            .ok_or_else(|| "该任务未关联项目，无法写入知识库".to_string())?;
        let root = proj
            .local_path
            .map(PathBuf::from)
            .filter(|d| d.is_dir())
            .ok_or_else(|| "该项目尚未绑定本地代码目录，无法写入知识库演进记录".to_string())?;
        let spec = s.get_task_requirement(&report.task_id).ok().flatten();
        (report, task.title, proj.project.name, root, spec)
    };

    let rep_kb = report.clone();
    let kb_path = tauri::async_runtime::spawn_blocking(move || {
        drift::sync_report_to_kb_evolution(&repo_root, &project_name, &task_title, spec.as_ref(), &rep_kb)
    })
    .await
    .map_err(err)??;

    store(&st)
        .set_drift_report_kb_path(&report.id, &kb_path)
        .map_err(err)
}

/// 合并前钩子增强：若 `branch` 对应某已关联需求的任务，自动追加确定性偏离检查项（策略为 `block` 时升为阻断）。
pub fn pre_merge_drift_findings(
    s: &Store,
    settings: &EngineSettings,
    project_id: &str,
    repo: &Path,
    branch: &str,
    target_branch: Option<&str>,
) -> Vec<project::HookFinding> {
    let Ok(Some(task_id)) = s.find_task_by_project_branch(project_id, branch) else {
        return Vec::new();
    };
    let Ok(Some(spec)) = s.get_task_requirement(&task_id) else {
        return Vec::new();
    };
    let policy = resolve_effective_policy(s, settings, Some(project_id));
    let base_ref = target_branch
        .map(str::trim)
        .filter(|t| !t.is_empty() && git::branch_exists(repo, t))
        .unwrap_or("HEAD");
    let subjects: Vec<String> = git::run(repo, &["log", "--format=%s", &format!("{base_ref}..{branch}")])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    let files: Vec<String> = git::run(repo, &["diff", "--name-only", &format!("{base_ref}...{branch}")])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    let feishu_rev = spec.feishu_item_id.as_deref().and_then(|fid| {
        s.list_feishu_items(Some(project_id), None)
            .ok()?
            .into_iter()
            .find(|it| it.id == fid)
            .map(|it| it.revision_hash)
    });

    let checks = drift::run_deterministic_checks(&drift::DeterministicInput {
        repo_root: Some(repo),
        work_cwd: Some(repo),
        trigger: "pre_merge",
        commit_message: None,
        branch: Some(branch),
        changed_files: &files,
        commit_subjects: &subjects,
        spec: Some(&spec),
        current_feishu_revision: feishu_rev.as_deref(),
    });

    let mut out = Vec::new();
    for chk in checks {
        if chk.status == "drift" {
            let level = if policy.mode == "block" { "block" } else { "warn" };
            let suffix = if chk.evidence.is_empty() {
                String::new()
            } else {
                format!("（{}）", chk.evidence.iter().take(2).cloned().collect::<Vec<_>>().join("；"))
            };
            out.push(project::HookFinding {
                level: level.into(),
                rule: format!("drift-{}", chk.rule),
                message: format!("[偏离检测] {}{suffix}", chk.message),
            });
        }
    }
    out
}

/// 后端强制门禁兜底：当管理员启用 `block` 强制策略时，若存在未解决偏离则直接拒绝执行 `commit` / `merge`。
pub fn enforce_mandatory_gate(
    s: &Store,
    settings: &EngineSettings,
    target: &str,
    repo: &Path,
    trigger: &str,
    commit_message: Option<&str>,
    merge_branch: Option<&str>,
) -> Result<(), String> {
    enforce_mandatory_gate_with_target(s, settings, target, repo, trigger, commit_message, merge_branch, None)
}

/// 后端强制门禁兜底（支持指定合并目标分支）。
#[allow(clippy::too_many_arguments)]
pub fn enforce_mandatory_gate_with_target(
    s: &Store,
    settings: &EngineSettings,
    target: &str,
    repo: &Path,
    trigger: &str,
    commit_message: Option<&str>,
    merge_branch: Option<&str>,
    merge_target: Option<&str>,
) -> Result<(), String> {
    let (project_id, task_id) = if let Some(tid) = target.strip_prefix("task:") {
        let pid = s.get_task(tid).ok().and_then(|t| t.project_id);
        (pid, Some(tid.to_string()))
    } else if let Some(pid) = target
        .strip_prefix("project:")
        .or_else(|| target.strip_prefix("hub:"))
        .or_else(|| target.strip_prefix("hub_project:"))
    {
        let tid = merge_branch.and_then(|br| s.find_task_by_project_branch(pid, br).ok().flatten());
        (Some(pid.to_string()), tid)
    } else {
        (None, None)
    };

    let policy = resolve_effective_policy(s, settings, project_id.as_deref());
    if policy.mode != "block" {
        return Ok(());
    }
    let Some(tid) = task_id else {
        return Ok(());
    };
    let Ok(Some(spec)) = s.get_task_requirement(&tid) else {
        return Ok(());
    };

    let repo_root = project_id
        .as_deref()
        .and_then(|pid| s.get_project(pid).ok())
        .and_then(|p| p.local_path)
        .map(PathBuf::from)
        .filter(|d| d.is_dir());
    let session = s.current_session(&tid).ok();
    let base_commit = session.as_ref().and_then(|se| se.base_commit.as_deref());
    let branch_name = merge_branch.or_else(|| session.as_ref().and_then(|se| se.branch.as_deref()));

    let (changed_files, commit_subjects) = if trigger == "pre_merge"
        && let Some(br) = merge_branch
    {
        let base_ref = merge_target
            .map(str::trim)
            .filter(|t| !t.is_empty() && git::branch_exists(repo, t))
            .unwrap_or("HEAD");
        let files = git::run(repo, &["diff", "--name-only", &format!("{base_ref}...{br}")])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        let subjects = git::run(repo, &["log", "--format=%s", &format!("{base_ref}..{br}")])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        (files, subjects)
    } else {
        let base = base_commit.unwrap_or("HEAD");
        let files = git::diff_stat(repo, base)
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.path)
            .collect::<Vec<_>>();
        (files, vec![])
    };

    let feishu_rev = spec.feishu_item_id.as_deref().and_then(|fid| {
        let pid = project_id.as_deref()?;
        s.list_feishu_items(Some(pid), None)
            .ok()?
            .into_iter()
            .find(|it| it.id == fid)
            .map(|it| it.revision_hash)
    });

    let checks = drift::run_deterministic_checks(&drift::DeterministicInput {
        repo_root: repo_root.as_deref().or(Some(repo)),
        work_cwd: Some(repo),
        trigger,
        commit_message,
        branch: branch_name,
        changed_files: &changed_files,
        commit_subjects: &commit_subjects,
        spec: Some(&spec),
        current_feishu_revision: feishu_rev.as_deref(),
    });
    let det_drifts: Vec<String> = checks
        .iter()
        .filter(|c| c.status == "drift")
        .map(|c| format!("{}：{}", c.label, c.message))
        .collect();
    if !det_drifts.is_empty() {
        return Err(format!(
            "管理员已启用偏离检测强制阻断策略，请先修复偏离或走需求变更流程更新基线：{}",
            det_drifts.join("；")
        ));
    }

    // 若存在最新偏离报告且 AI 审计结果仍为偏离，同样阻断
    if let Ok(Some(latest)) = s.latest_drift_report(&tid)
        && latest.overall_status == "drifted"
    {
        return Err("管理员已启用偏离检测强制阻断策略：最新偏离检测报告仍为「偏离」，请先修复实现或走需求变更流程更新基线并重新检测通过后再操作".into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_team_tasks_auto_write_evolution_doc() {
        let dir = std::env::temp_dir().join(format!("dp-drift-kb-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Store::open(dir.join("test.db")).unwrap();
        let local = s.local_space_id().to_string();
        let team = s.upsert_team_space("http://hub.example.com", Some("t1"), "示例团队").unwrap();
        assert!(!auto_sync_kb(&s, &local));
        assert!(auto_sync_kb(&s, &team.id));
        // 空间查不到时不写用户仓库
        assert!(!auto_sync_kb(&s, "missing"));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
