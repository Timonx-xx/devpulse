//! 桌面端需求流程①（导入 → 本机只读拆解 → 人工确认闸 → 多维表与本地/Hub 分发）Tauri 命令层。

use std::path::PathBuf;
use std::sync::Arc;

use devpulse_core::requirements::{
    ConfirmedRequirementBatchInsert, ConfirmedRequirementItemInsert, RequirementBatch, RequirementDispatchMode,
    RequirementDraftItem, RequirementRecord, RequirementSourceKind, merge_draft_items,
};
use devpulse_runner::{history, kb_qa, requirements as req_engine};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};

use crate::{AppState, CmdResult, err, feishu, kb_context_for_project, load_saved_history_ends, store};

#[tauri::command]
pub async fn req_import_local_file(path: String) -> CmdResult<req_engine::ImportedRequirementDoc> {
    let p = PathBuf::from(path.trim());
    tauri::async_runtime::spawn_blocking(move || req_engine::import_local_file(&p))
        .await
        .map_err(err)?
}

#[tauri::command]
pub async fn req_import_feishu_doc(
    feishu_svc: State<'_, feishu::Handle>,
    url: String,
) -> CmdResult<req_engine::ImportedRequirementDoc> {
    feishu_svc.fetch_document_markdown(&url).await
}

#[tauri::command]
pub fn req_project_ends(st: State<'_, AppState>, project_id: String) -> CmdResult<Vec<history::HistoryEnd>> {
    let saved = load_saved_history_ends(&st, &project_id);
    if let Some(list) = saved {
        return Ok(list);
    }
    let local_root = store(&st)
        .get_project(&project_id)
        .ok()
        .and_then(|p| p.local_path)
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    Ok(match local_root {
        Some(root) => history::detect_ends(&root),
        None => Vec::new(),
    })
}

#[derive(Deserialize)]
pub struct ReqDecomposeStartReq {
    pub project_id: String,
    pub doc: req_engine::ImportedRequirementDoc,
    /// `"agent"`（本机只读 Agent 流式拆解）或 `"deterministic"`（免 Agent 快速结构拆解）
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub extra_instructions: Option<String>,
}

fn default_mode() -> String {
    "agent".into()
}

#[derive(Serialize)]
pub struct ReqDecomposeStartResult {
    pub run_id: String,
    pub mode: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub detected_ends: Vec<history::HistoryEnd>,
    /// 当 `mode == "deterministic"` 时直接返回拆解草稿（仍须人工确认闸审核，未落库）。
    pub immediate: Option<req_engine::DecompositionResult>,
}

#[tauri::command]
pub async fn req_decompose_start(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    qa_svc: State<'_, Arc<kb_qa::KbQaService>>,
    req: ReqDecomposeStartReq,
) -> CmdResult<ReqDecomposeStartResult> {
    let (local_root, overlays, cwd, project_name) = kb_context_for_project(&st, &req.project_id, &[])?;
    let saved_ends = load_saved_history_ends(&st, &req.project_id);
    let doc = req.doc;
    let extra = req.extra_instructions;

    let local_for_ends = local_root.clone();
    let ends = tauri::async_runtime::spawn_blocking(move || {
        saved_ends.unwrap_or_else(|| match local_for_ends.as_deref() {
            Some(root) if root.is_dir() => history::detect_ends(root),
            _ => Vec::new(),
        })
    })
    .await
    .map_err(err)?;

    if req.mode.eq_ignore_ascii_case("deterministic") {
        let ends_clone = ends.clone();
        let immediate = tauri::async_runtime::spawn_blocking(move || req_engine::decompose_deterministic(&doc, &ends_clone))
            .await
            .map_err(err)?;
        return Ok(ReqDecomposeStartResult {
            run_id: devpulse_core::ids::new_id(),
            mode: "deterministic".into(),
            agent: None,
            model: None,
            detected_ends: ends,
            immediate: Some(immediate),
        });
    }

    let _ = std::fs::create_dir_all(&cwd);
    let ends_for_prompt = ends.clone();
    let prompt = tauri::async_runtime::spawn_blocking(move || {
        req_engine::build_decompose_prompt(
            &project_name,
            local_root.as_deref(),
            &overlays,
            &ends_for_prompt,
            &doc,
            extra.as_deref(),
        )
    })
    .await
    .map_err(err)?;

    let emit: kb_qa::QaEmit = Arc::new(move |ev: kb_qa::KbQaEvent| {
        let _ = app.emit("dp-req-decompose", ev);
    });
    let agent = req.agent.trim().to_lowercase();
    if agent.is_empty() {
        return Err("请先选择已就绪的 Agent 后再拆解需求".into());
    }
    let model_out = if agent == "codex" {
        req.model.clone().filter(|m| !m.trim().is_empty())
    } else {
        None
    };

    let run_id = qa_svc
        .start_custom(
            kb_qa::CustomPromptRequest {
                origin: kb_qa::AuxOrigin { purpose: "other", project_id: Some(req.project_id), task_id: None },
                project_root: cwd,
                agent: agent.clone(),
                model: req.model,
                effort: req.effort,
                system_prompt: req_engine::DECOMPOSE_SYSTEM_PROMPT.to_string(),
                prompt,
            },
            emit,
        )
        .await?;

    Ok(ReqDecomposeStartResult {
        run_id,
        mode: "agent".into(),
        agent: Some(agent),
        model: model_out,
        detected_ends: ends,
        immediate: None,
    })
}

#[tauri::command]
pub async fn req_decompose_stop(qa_svc: State<'_, Arc<kb_qa::KbQaService>>, run_id: String) -> CmdResult<()> {
    qa_svc.stop(&run_id).await
}

#[tauri::command]
pub fn req_parse_output(
    raw: String,
    source_title: String,
    source_url: Option<String>,
) -> CmdResult<req_engine::DecompositionResult> {
    req_engine::parse_agent_decomposition(&raw, &source_title, source_url.as_deref())
}

#[tauri::command]
pub fn req_merge_items(
    items: Vec<RequirementDraftItem>,
    indices: Vec<usize>,
) -> CmdResult<Vec<RequirementDraftItem>> {
    merge_draft_items(&items, &indices)
}

#[derive(Deserialize, Serialize)]
pub struct ConfirmLocalReq {
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub project_id: String,
    pub batch_title: String,
    pub source_kind: RequirementSourceKind,
    pub source_title: String,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub target_binding_id: Option<String>,
    #[serde(default)]
    pub write_bitable: bool,
    pub items: Vec<RequirementDraftItem>,
}

/// 个人模式确认闸通过后落库本机 SQLite，并按需写入个人绑定的飞书多维表。
#[tauri::command]
pub async fn req_confirm_local(
    st: State<'_, AppState>,
    feishu_svc: State<'_, feishu::Handle>,
    req: ConfirmLocalReq,
) -> CmdResult<RequirementBatch> {
    if req.items.is_empty() {
        return Err("请至少确认 1 条需求条目".into());
    }
    let binding_id = req
        .target_binding_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if req.items.iter().any(|item| item.title.trim().is_empty()) {
        return Err("需求条目标题不能为空".into());
    }
    if req.batch_title.trim().is_empty() {
        return Err("批次标题不能为空".into());
    }
    let (op, saved) = store(&st)
        .begin_confirmation(&req.project_id, req.idempotency_key.as_deref(), &req)
        .map_err(err)?;
    if let Some(raw) = saved {
        return serde_json::from_str(&raw).map_err(err);
    }
    let mut inserts = Vec::with_capacity(req.items.len());
    for (ordinal, item) in req.items.into_iter().enumerate() {
        let (bid, rid, url, bstatus, berr) = if req.write_bitable
            && let Some(ref target_bid) = binding_id
        {
            match feishu_svc
                .write_requirement_to_bitable(
                    target_bid,
                    (&op, ordinal),
                    &item,
                    &req.batch_title,
                    &req.source_title,
                    req.source_url.as_deref(),
                )
                .await
            {
                Ok((rid, url)) => (Some(target_bid.clone()), Some(rid), Some(url), "written".to_string(), None),
                Err(e) => return Err(format!("多维表写入未确认，请保持内容不变重试，已保留进度：{e}")),
            }
        } else {
            (None, None, None, "skipped".to_string(), None)
        };
        let status = match item.dispatch_mode {
            RequirementDispatchMode::Pool => "pool",
            RequirementDispatchMode::Directed => "open",
        };
        inserts.push(ConfirmedRequirementItemInsert {
            item,
            bitable_binding_id: bid,
            bitable_record_id: rid,
            bitable_url: url,
            bitable_status: bstatus,
            bitable_error: berr,
            capsule_id: None,
            capsule_no: None,
            status: status.to_string(),
        });
    }

    let mut s = store(&st);
    s.confirm_requirement_batch(ConfirmedRequirementBatchInsert {
        project_id: req.project_id,
        title: req.batch_title,
        source_kind: req.source_kind,
        source_title: req.source_title,
        source_ref: req.source_ref,
        source_url: req.source_url,
        agent: req.agent,
        target_binding_id: binding_id,
        items: inserts,
    }, Some(&op))
    .map_err(err)
}

#[tauri::command]
pub fn req_list_local_batches(st: State<'_, AppState>, project_id: String) -> CmdResult<Vec<RequirementBatch>> {
    store(&st).list_requirement_batches(&project_id).map_err(err)
}

#[tauri::command]
pub async fn req_update_local_item_status(
    st: State<'_, AppState>,
    feishu_svc: State<'_, feishu::Handle>,
    item_id: String,
    status: String,
    linked_task_id: Option<String>,
    note: Option<String>,
    writeback: Option<bool>,
) -> CmdResult<RequirementRecord> {
    let existing = store(&st).get_requirement_item(&item_id).map_err(err)?;
    let wb_status = if writeback.unwrap_or(true)
        && let (Some(bid), Some(rid)) = (existing.bitable_binding_id.as_deref(), existing.bitable_record_id.as_deref())
    {
        let feishu_st = match status.as_str() {
            "accepted" => "处理中",
            "done" => "待验收",
            "declined" => "已退回",
            _ => "待处理",
        };
        match feishu_svc
            .update_bitable_record_status(bid, rid, feishu_st, note.as_deref())
            .await
        {
            Ok(()) => Some(format!("ok:{feishu_st}")),
            Err(e) => Some(format!("error:{e}")),
        }
    } else {
        None
    };

    store(&st)
        .update_requirement_item_status(&item_id, &status, linked_task_id.as_deref(), wb_status.as_deref())
        .map_err(err)
}
