import { confirmOnce } from "../requirementSubmission";
import { useEffect, useMemo, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  onReqDecomposeEvent,
  timeAgo,
  type FeishuBinding,
  type HubFeishuBinding,
  type HubProjectMember,
  type HubRequirementBatch,
  type HubRequirementItem,
  type ImportedRequirementDoc,
  type ModelInfo,
  type QaAgentInfo,
  type RequirementBatch,
  type RequirementDispatchMode,
  type RequirementDraftItem,
  type RequirementRecord,
} from "../api";
import { actions, toast, toastError } from "../store";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";
import { Select } from "./Select";

export interface RequirementSplitPanelProps {
  projectId: string;
  projectName: string;
  hubProjectId?: string | null;
  spaceId?: string | null;
  initialFeishuUrl?: string | null;
  initialFeishuTitle?: string | null;
  onClose?: () => void;
}

type FlowStage = "import" | "decompose" | "review" | "dispatched";
type PanelTab = "workflow" | "batches";

const STATUS_META: Record<string, { label: string; cls: string }> = {
  pool: { label: "待认领池", cls: "warn" },
  open: { label: "已指派待接收", cls: "info" },
  accepted: { label: "处理中", cls: "accent" },
  done: { label: "已完成", cls: "ok" },
  declined: { label: "已退回", cls: "danger" },
  deleted: { label: "已移除", cls: "muted" },
};

const BITABLE_META: Record<string, { label: string; cls: string }> = {
  written: { label: "已写多维表", cls: "ok" },
  readonly_fallback: { label: "多维表只读降级", cls: "warn" },
  failed: { label: "多维表写入失败", cls: "danger" },
  skipped: { label: "仅分发胶囊", cls: "muted" },
};

function makeEmptyDraft(nextIndex: number): RequirementDraftItem {
  return {
    code: `REQ-${String(nextIndex).padStart(2, "0")}`,
    title: "",
    description: "",
    acceptance_criteria: [""],
    source_quote: "",
    source_anchor: null,
    suggested_end: "",
    suggested_module: "",
    priority: "P1",
    dispatch_mode: "pool",
    assignee_user_id: null,
    assignee_name: null,
    assignee_open_id: null,
  };
}

export function RequirementSplitPanel({
  projectId,
  projectName,
  hubProjectId,
  spaceId,
  initialFeishuUrl,
  initialFeishuTitle,
  onClose,
}: RequirementSplitPanelProps) {
  const isTeam = Boolean(hubProjectId && spaceId);
  const [panelTab, setPanelTab] = useState<PanelTab>("workflow");
  const [stage, setStage] = useState<FlowStage>("import");

  // ① 导入状态（仅驻留本机内存）
  const [sourceMode, setSourceMode] = useState<"local_file" | "feishu_doc">(
    initialFeishuUrl ? "feishu_doc" : "local_file",
  );
  const [feishuUrl, setFeishuUrl] = useState(initialFeishuUrl ?? "");
  const [importing, setImporting] = useState(false);
  const [doc, setDoc] = useState<ImportedRequirementDoc | null>(null);
  const [pasteTitle, setPasteTitle] = useState("");
  const [pasteContent, setPasteContent] = useState("");
  const [showPaste, setShowPaste] = useState(false);

  // ② 本机只读拆解状态
  const [agents, setAgents] = useState<QaAgentInfo[]>([]);
  const [decomposeMode, setDecomposeMode] = useState<"agent" | "deterministic">("agent");
  const [agentId, setAgentId] = useState("codex");
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [modelId, setModelId] = useState("");
  const [effort, setEffort] = useState("");
  const [extraInstructions, setExtraInstructions] = useState("");
  const [detectedEnds, setDetectedEnds] = useState<{ id: string; name: string; paths: string[] }[]>([]);
  const [runningId, setRunningId] = useState<string | null>(null);
  const [streamStatus, setStreamStatus] = useState("");
  const [streamText, setStreamText] = useState("");
  const [streamReasoning, setStreamReasoning] = useState("");
  const [decomposeError, setDecomposeError] = useState<string | null>(null);
  const streamTextRef = useRef("");
  const docRef = useRef<ImportedRequirementDoc | null>(null);
  docRef.current = doc;

  // ③ 人工确认闸草稿（未确认绝不落库不分发）
  const [batchTitle, setBatchTitle] = useState("");
  const [summary, setSummary] = useState("");
  const [drafts, setDrafts] = useState<RequirementDraftItem[]>([]);
  const [selectedIdxs, setSelectedIdxs] = useState<number[]>([]);
  const [writeBitable, setWriteBitable] = useState(true);
  const [writebackEnabled, setWritebackEnabled] = useState(true);
  const [targetBindingId, setTargetBindingId] = useState("");
  const [confirming, setConfirming] = useState(false);
  const [lastDispatchSummary, setLastDispatchSummary] = useState<{
    total: number;
    directed: number;
    pool: number;
    bitable_written: number;
    bitable_notice?: string | null;
  } | null>(null);

  // 项目绑定、成员与已确认历史批次
  const [personalBindings, setPersonalBindings] = useState<FeishuBinding[]>([]);
  const [hubBindings, setHubBindings] = useState<HubFeishuBinding[]>([]);
  const [members, setMembers] = useState<HubProjectMember[]>([]);
  const [hubBatches, setHubBatches] = useState<HubRequirementBatch[]>([]);
  const [localBatches, setLocalBatches] = useState<RequirementBatch[]>([]);
  const [loadingBatches, setLoadingBatches] = useState(false);
  const [retryingItemId, setRetryingItemId] = useState<string | null>(null);

  const bitableOptions = useMemo(() => {
    if (isTeam) {
      return hubBindings
        .filter((b) => b.doc_type === "bitable" || b.doc_type === "wiki")
        .map((b) => ({
          id: b.id,
          label: `${b.title}${b.kind === "requirement" ? "（需求）" : ""}${b.writeback_enabled ? " · 已开回写" : ""}`,
          url: b.doc_url,
        }));
    }
    return personalBindings
      .filter((b) => b.doc_type === "bitable" || b.doc_type === "wiki")
      .map((b) => ({
        id: b.id,
        label: `${b.title}${b.kind === "requirement" ? "（需求）" : ""}`,
        url: b.doc_url,
      }));
  }, [isTeam, hubBindings, personalBindings]);

  const feishuImportChoices = useMemo(() => {
    const out: { url: string; label: string }[] = [];
    const seen = new Set<string>();
    for (const b of personalBindings) {
      if (!seen.has(b.doc_url)) {
        seen.add(b.doc_url);
        out.push({ url: b.doc_url, label: `[个人绑定] ${b.title}` });
      }
    }
    for (const b of hubBindings) {
      if (!seen.has(b.doc_url)) {
        seen.add(b.doc_url);
        out.push({ url: b.doc_url, label: `[团队飞书源] ${b.title}` });
      }
    }
    return out;
  }, [personalBindings, hubBindings]);

  // 加载本机可用 Agent、项目端列表、绑定与成员
  useEffect(() => {
    api
      .kbQaAgents()
      .then((list) => {
        setAgents(list);
        const firstAvail = list.find((a) => a.available);
        if (firstAvail) {
          setAgentId(firstAvail.id);
          setDecomposeMode("agent");
        } else {
          setDecomposeMode("deterministic");
        }
      })
      .catch(() => {});

    api
      .reqProjectEnds(projectId)
      .then((ends) => setDetectedEnds(ends))
      .catch(() => setDetectedEnds([]));

    api
      .feishuListBindings(projectId)
      .then((bs) => setPersonalBindings(bs))
      .catch(() => setPersonalBindings([]));

    if (isTeam && hubProjectId && spaceId) {
      api
        .hub("GET", `/api/projects/${hubProjectId}/feishu-bindings`, undefined, spaceId)
        .then((r) => setHubBindings(r.bindings ?? []))
        .catch(() => setHubBindings([]));
      api
        .hub("GET", `/api/projects/${hubProjectId}/members`, undefined, spaceId)
        .then((r) => setMembers((r.members ?? []).filter((m: HubProjectMember) => !m.disabled)))
        .catch(() => setMembers([]));
    } else {
      setHubBindings([]);
      setMembers([]);
    }
  }, [projectId, isTeam, hubProjectId, spaceId]);

  // 选中默认目标多维表
  useEffect(() => {
    if (bitableOptions.length > 0 && !bitableOptions.some((b) => b.id === targetBindingId)) {
      setTargetBindingId(bitableOptions[0].id);
    } else if (bitableOptions.length === 0) {
      setTargetBindingId("");
    }
  }, [bitableOptions, targetBindingId]);

  // Codex 可选模型
  useEffect(() => {
    if (agentId !== "codex") return;
    api
      .agentModels("codex", false)
      .then((list) => setModels(list))
      .catch(() => setModels([]));
  }, [agentId]);

  const loadBatches = async () => {
    setLoadingBatches(true);
    try {
      if (isTeam && hubProjectId && spaceId) {
        const r = await api.hub("GET", `/api/projects/${hubProjectId}/requirements/batches`, undefined, spaceId);
        setHubBatches(r.batches ?? []);
      } else {
        const list = await api.reqListLocalBatches(projectId);
        setLocalBatches(list);
      }
    } catch (e) {
      toastError(e, "加载需求拆解批次失败");
    } finally {
      setLoadingBatches(false);
    }
  };

  useEffect(() => {
    loadBatches();
  }, [projectId, isTeam, hubProjectId, spaceId]);

  // 监听 Hub 胶囊实时更新事件，自动刷新批次里的认领/完成/回写状态
  useEffect(() => {
    if (!isTeam || !spaceId) return;
    const un = onHubEvent((ev) => {
      if (ev.space_id === spaceId && ev.kind === "signal" && ev.topic === "capsules.updated") {
        loadBatches();
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, [isTeam, spaceId, hubProjectId]);

  // 若从飞书文档页点了某篇绑定文档的「拆解需求」，自动拉取该飞书文档
  useEffect(() => {
    if (initialFeishuUrl) {
      setSourceMode("feishu_doc");
      setFeishuUrl(initialFeishuUrl);
      importFromFeishu(initialFeishuUrl, initialFeishuTitle ?? undefined);
    }
  }, [initialFeishuUrl]);

  // 订阅本机只读拆解流式事件
  useEffect(() => {
    const un = onReqDecomposeEvent((ev) => {
      if (!runningId || ev.qa_id !== runningId) return;
      if (ev.type === "status") {
        setStreamStatus(ev.text);
      } else if (ev.type === "delta") {
        if (ev.kind === "reasoning") {
          setStreamReasoning((prev) => prev + ev.delta);
        } else {
          streamTextRef.current += ev.delta;
          setStreamText(streamTextRef.current);
        }
      } else if (ev.type === "done") {
        setRunningId(null);
        if (ev.status === "completed") {
          const curDoc = docRef.current;
          setStreamStatus("本机只读拆解完成，正在解析标准条目…");
          api
            .reqParseOutput(
              streamTextRef.current,
              curDoc?.source_title ?? "需求文档",
              curDoc?.source_url ?? null,
            )
            .then((parsed) => {
              setSummary(parsed.summary);
              setDrafts(parsed.items);
              setSelectedIdxs([]);
              setBatchTitle(`${curDoc?.source_title ?? projectName} · 需求拆解`);
              setStage("review");
              setDecomposeError(null);
              toast("本机拆解完成", `共 ${parsed.items.length} 条待确认需求，请在人工确认闸核对后落库分发`, "success");
            })
            .catch((e) => {
              setDecomposeError(errText(e));
            });
        } else if (ev.status === "interrupted") {
          setStreamStatus("已手动停止拆解");
        } else {
          setDecomposeError(ev.error ?? "拆解失败");
        }
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, [runningId, projectName]);

  const pickLocalFile = async () => {
    try {
      const picked = await open({
        multiple: false,
        title: "选择需求文档（仅在本机读取，不上传 Hub）",
        filters: [
          {
            name: "需求文档",
            extensions: ["md", "markdown", "txt", "docx", "html", "htm", "json", "yaml", "yml", "csv"],
          },
        ],
      });
      if (!picked || Array.isArray(picked)) return;
      setImporting(true);
      const imported = await api.reqImportLocalFile(picked);
      setDoc(imported);
      setBatchTitle(`${imported.source_title} · 需求拆解`);
      setStage("decompose");
      setDecomposeError(null);
      toast("已导入本机需求文档", `${imported.source_title}（${imported.char_count} 字，仅留本机）`, "success");
    } catch (e) {
      toastError(e, "导入本地文档失败");
    } finally {
      setImporting(false);
    }
  };

  const applyPastedDoc = () => {
    const content = pasteContent.trim();
    if (!content) {
      toast("请粘贴需求文档内容", undefined, "warn");
      return;
    }
    const title = pasteTitle.trim() || `${projectName} 需求草稿`;
    const imported: ImportedRequirementDoc = {
      source_kind: "local_file",
      source_title: title,
      source_ref: "manual-paste.md",
      source_url: null,
      content,
      char_count: content.length,
      truncated: false,
      warnings: [],
    };
    setDoc(imported);
    setBatchTitle(`${title} · 需求拆解`);
    setStage("decompose");
    setShowPaste(false);
    setDecomposeError(null);
  };

  const importFromFeishu = async (urlOverride?: string, titleFallback?: string) => {
    const targetUrl = (urlOverride ?? feishuUrl).trim();
    if (!targetUrl) {
      toast("请填写或选择飞书文档链接", undefined, "warn");
      return;
    }
    setImporting(true);
    try {
      let imported: ImportedRequirementDoc;
      try {
        // 优先使用本机个人飞书凭证直接拉取（零经由 Hub）
        imported = await api.reqImportFeishuDoc(targetUrl);
      } catch (localErr) {
        if (isTeam && hubProjectId && spaceId) {
          const preview = await api.hub(
            "POST",
            `/api/projects/${hubProjectId}/feishu-doc-preview`,
            { doc_url: targetUrl },
            spaceId,
          );
          imported = preview as ImportedRequirementDoc;
          imported.warnings = [
            ...(imported.warnings ?? []),
            "通过团队飞书应用瞬时读取到本机（Hub 不留存原文，拆解仍在本机执行）",
          ];
        } else {
          throw localErr;
        }
      }
      if (titleFallback && imported.source_title.startsWith("飞书文档 (")) {
        imported.source_title = titleFallback;
      }
      setDoc(imported);
      setBatchTitle(`${imported.source_title} · 需求拆解`);
      setStage("decompose");
      setDecomposeError(null);
      toast("已拉取飞书需求文档到本机", `${imported.source_title}（${imported.char_count} 字）`, "success");
    } catch (e) {
      toastError(e, "读取飞书文档失败");
    } finally {
      setImporting(false);
    }
  };

  const startDecompose = async (modeOverride?: "agent" | "deterministic") => {
    if (!doc) {
      toast("请先导入需求文档", undefined, "warn");
      return;
    }
    const mode = modeOverride ?? decomposeMode;
    setDecomposeError(null);
    setStreamText("");
    setStreamReasoning("");
    streamTextRef.current = "";
    setStreamStatus(mode === "deterministic" ? "正在本机执行结构拆解…" : "正在启动本机只读 Agent…");
    setStage("decompose");

    try {
      const res = await api.reqDecomposeStart({
        project_id: projectId,
        doc,
        mode,
        agent: agentId,
        model: agentId === "codex" && modelId ? modelId : null,
        effort: agentId === "codex" && effort ? effort : null,
        extra_instructions: extraInstructions.trim() || null,
      });
      if (res.detected_ends?.length) setDetectedEnds(res.detected_ends);
      if (res.immediate) {
        setSummary(res.immediate.summary);
        setDrafts(res.immediate.items);
        setSelectedIdxs([]);
        setBatchTitle(`${doc.source_title} · 需求拆解`);
        setStage("review");
        setStreamStatus("");
        toast("本机快速拆解完成", `共 ${res.immediate.items.length} 条待确认需求，未确认前不会落库`, "success");
      } else {
        setRunningId(res.run_id);
      }
    } catch (e) {
      setRunningId(null);
      setDecomposeError(errText(e));
      toastError(e, "启动本机拆解失败");
    }
  };

  const stopDecompose = async () => {
    if (!runningId) return;
    const id = runningId;
    setRunningId(null);
    await api.reqDecomposeStop(id).catch(() => {});
    setStreamStatus("已停止本机只读拆解");
  };

  const reparseRawOutput = async () => {
    if (!streamTextRef.current.trim()) return;
    try {
      const parsed = await api.reqParseOutput(
        streamTextRef.current,
        doc?.source_title ?? "需求文档",
        doc?.source_url ?? null,
      );
      setSummary(parsed.summary);
      setDrafts(parsed.items);
      setSelectedIdxs([]);
      setStage("review");
      setDecomposeError(null);
    } catch (e) {
      setDecomposeError(errText(e));
      toastError(e, "解析输出失败");
    }
  };

  // 人工确认闸：编辑 / 删改 / 合并 / 新增 / 重排
  const updateDraft = (idx: number, patch: Partial<RequirementDraftItem>) => {
    setDrafts((prev) => prev.map((it, i) => (i === idx ? { ...it, ...patch } : it)));
  };

  const removeDraft = (idx: number) => {
    setDrafts((prev) => prev.filter((_, i) => i !== idx));
    setSelectedIdxs((prev) => prev.filter((i) => i !== idx).map((i) => (i > idx ? i - 1 : i)));
  };

  const toggleSelect = (idx: number) => {
    setSelectedIdxs((prev) => (prev.includes(idx) ? prev.filter((i) => i !== idx) : [...prev, idx]));
  };

  const mergeSelected = async () => {
    if (selectedIdxs.length < 2) return;
    try {
      const merged = await api.reqMergeItems(drafts, selectedIdxs);
      setDrafts(merged);
      setSelectedIdxs([]);
      toast("已合并选中条目", `合并后剩余 ${merged.length} 条，保留全部验收标准与原文溯源`, "success");
    } catch (e) {
      toastError(e, "合并失败");
    }
  };

  const renumberDrafts = () => {
    setDrafts((prev) =>
      prev.map((it, i) => ({
        ...it,
        code: `REQ-${String(i + 1).padStart(2, "0")}`,
      })),
    );
  };

  const addDraft = () => {
    setDrafts((prev) => [...prev, makeEmptyDraft(prev.length + 1)]);
  };

  const confirmAndDispatch = async () => {
    if (!doc) return;
    const cleanItems = drafts.map((d, i) => ({
      ...d,
      code: d.code.trim() || `REQ-${String(i + 1).padStart(2, "0")}`,
      title: d.title.trim(),
      description: d.description.trim(),
      acceptance_criteria: d.acceptance_criteria.map((c) => c.trim()).filter(Boolean),
      source_quote: d.source_quote.trim(),
      suggested_end: d.suggested_end.trim(),
      suggested_module: d.suggested_module.trim(),
      dispatch_mode: (d.dispatch_mode === "directed" && d.assignee_user_id ? "directed" : "pool") as RequirementDispatchMode,
    }));
    if (cleanItems.length === 0) {
      toast("请至少保留 1 条需求条目", undefined, "warn");
      return;
    }
    const emptyIdx = cleanItems.findIndex((it) => !it.title);
    if (emptyIdx >= 0) {
      toast(`第 ${emptyIdx + 1} 条需求缺少标题`, "请补充标题或删除空条目后再确认", "warn");
      return;
    }

    const directedCnt = cleanItems.filter((it) => it.dispatch_mode === "directed").length;
    const poolCnt = cleanItems.length - directedCnt;
    const bitableName = bitableOptions.find((b) => b.id === targetBindingId)?.label;

    const ok = await confirmDialog(
      "人工确认闸 · 确认落库并分发",
      <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
        <p>
          确认将以下 <b>{cleanItems.length}</b> 条已审核需求正式落库并分发？（原文全文与本地代码不会上传至 Hub）
        </p>
        <ul className="small muted" style={{ margin: "4px 0 0 18px", padding: 0 }}>
          {writeBitable && bitableName ? (
            <li>同步写入飞书多维表：<b>{bitableName}</b>{writebackEnabled ? "（开启状态回写）" : ""}</li>
          ) : (
            <li>飞书多维表：不写入（仅分发至 DevPulse）</li>
          )}
          {isTeam ? (
            <li>
              协作分发：<b>{directedCnt}</b> 条定向胶囊 + <b>{poolCnt}</b> 条进入项目待认领池
            </li>
          ) : (
            <li>个人模式：落库到本机需求拆解批次，可逐条一键转任务并同步状态回写</li>
          )}
        </ul>
      </div>,
      { okText: "确认落库并分发" },
    );
    if (!ok) return;

    setConfirming(true);
    try {
      const finalBatchTitle = batchTitle.trim() || `${doc.source_title} · 需求拆解`;
      if (isTeam && hubProjectId && spaceId) {
        const path = `/api/projects/${hubProjectId}/requirements/dispatch`;
        const res = await confirmOnce([spaceId, path], {
          batch_title: finalBatchTitle,
          source_kind: doc.source_kind,
          source_title: doc.source_title,
          source_url: doc.source_url,
          binding_id: writeBitable && targetBindingId ? targetBindingId : null,
          write_bitable: writeBitable && Boolean(targetBindingId),
          writeback_enabled: writebackEnabled,
          items: cleanItems,
        }, (body) => api.hub("POST", path, body, spaceId));
        setLastDispatchSummary(res.summary);
        setStage("dispatched");
        setPanelTab("batches");
        toast(
          "需求已确认落库并分发",
          `共 ${res.summary.total} 条：定向 ${res.summary.directed} · 待认领池 ${res.summary.pool} · 多维表写入 ${res.summary.bitable_written}`,
          "success",
        );
      } else {
        const batch = await confirmOnce(["local", projectId], {
          project_id: projectId,
          batch_title: finalBatchTitle,
          source_kind: doc.source_kind,
          source_title: doc.source_title,
          source_ref: doc.source_ref,
          source_url: doc.source_url,
          agent: decomposeMode === "agent" ? agentId : "deterministic",
          target_binding_id: writeBitable && targetBindingId ? targetBindingId : null,
          write_bitable: writeBitable && Boolean(targetBindingId),
          items: cleanItems,
        }, api.reqConfirmLocal);
        const written = batch.items.filter((i) => i.bitable_status === "written").length;
        setLastDispatchSummary({
          total: batch.items.length,
          directed: 0,
          pool: batch.items.length,
          bitable_written: written,
        });
        setStage("dispatched");
        setPanelTab("batches");
        toast("已确认落库本机需求批次", `共 ${batch.items.length} 条${written ? `，已写入多维表 ${written} 条` : ""}`, "success");
      }
      await loadBatches();
    } catch (e) {
      toastError(e, "确认落库并分发失败");
    } finally {
      setConfirming(false);
    }
  };

  const retryHubWriteback = async (item: HubRequirementItem) => {
    if (!hubProjectId || !spaceId) return;
    setRetryingItemId(item.id);
    try {
      const r = await api.hub(
        "POST",
        `/api/projects/${hubProjectId}/requirements/items/${item.id}/writeback`,
        undefined,
        spaceId,
      );
      const wb = r.writeback;
      if (wb?.ok) {
        toast("已回写飞书多维表状态", `${item.code} ${item.title}`, "success");
      } else {
        toast("未完成状态回写", wb?.error ?? wb?.reason ?? "请检查多维表写权限或状态列", "warn");
      }
      await loadBatches();
    } catch (e) {
      toastError(e, "重试回写失败");
    } finally {
      setRetryingItemId(null);
    }
  };

  const updateLocalStatus = async (item: RequirementRecord, status: string) => {
    try {
      await api.reqUpdateLocalItemStatus(item.id, status, null, null, true);
      toast("已更新条目状态", `${item.code} → ${STATUS_META[status]?.label ?? status}`, "success");
      await loadBatches();
    } catch (e) {
      toastError(e, "更新状态失败");
    }
  };

  const convertLocalItemToTask = (item: RequirementRecord) => {
    const lines = [
      `请实施需求 [${item.code}] ${item.title}：`,
      "",
      `- 建议端：${item.suggested_end || "待定"} · 建议模块：${item.suggested_module || "待定"} · 优先级：${item.priority}`,
      ...(item.description ? ["", "### 需求说明", item.description] : []),
      ...(item.acceptance_criteria.length
        ? ["", "### 验收标准", ...item.acceptance_criteria.map((c) => `- [ ] ${c}`)]
        : []),
      ...(item.source_quote ? ["", "### 原文溯源", `> ${item.source_quote}`] : []),
    ];
    actions.go({ kind: "new", projectId, prompt: lines.join("\n") });
    if (onClose) onClose();
  };

  const batchCount = isTeam ? hubBatches.length : localBatches.length;
  const stageIdx = stage === "import" ? 0 : stage === "decompose" ? 1 : stage === "review" ? 2 : 4;
  const steps = [
    { key: "import", label: "① 导入文档" },
    { key: "decompose", label: "② 本机只读拆解" },
    { key: "review", label: "③ 人工确认闸" },
    { key: "dispatch", label: "④ 写多维表 & 分发" },
    { key: "track", label: "⑤ 状态与回写" },
  ];

  const availableAgentOptions = useMemo(() => {
    const opts = agents.map((a) => ({
      value: a.id,
      label: a.available ? a.name : `${a.name}（未安装）`,
    }));
    return opts.length ? opts : [{ value: "codex", label: "Codex" }];
  }, [agents]);

  return (
    <div className="req-panel">
      {/* 顶部流程状态可见栏 */}
      <div className="req-top">
        <div className="req-steps" role="list" aria-label="需求拆解分发流程状态">
          {steps.map((s, idx) => {
            const cls = idx < stageIdx ? "done" : idx === stageIdx ? "active" : "todo";
            return (
              <span key={s.key} role="listitem" className={"req-step " + cls}>
                {idx < stageIdx && <Icon name="check" size={11} />}
                {s.label}
              </span>
            );
          })}
        </div>
        <div className="req-top-right">
          <span className="pill req-privacy-pill" title="需求导入与 Agent 拆解均在本机只读执行，原文与代码绝不上传 Hub">
            <Icon name="shield" size={11} />本机只读 · 原文不上传 Hub
          </span>
          <div className="seg" role="group" aria-label="拆解视图切换">
            <button className={panelTab === "workflow" ? "on" : ""} onClick={() => setPanelTab("workflow")}>
              拆解分发
            </button>
            <button className={panelTab === "batches" ? "on" : ""} onClick={() => { setPanelTab("batches"); loadBatches(); }}>
              已分发状态{batchCount > 0 ? <span className="team-tab-n">{batchCount}</span> : null}
            </button>
          </div>
        </div>
      </div>

      {panelTab === "workflow" ? (
        <div className="req-body">
          {/* ① 导入需求文档 */}
          <section className="req-card">
            <div className="req-card-head">
              <b>① 需求文档导入</b>
              <div className="seg">
                <button
                  className={sourceMode === "local_file" ? "on" : ""}
                  onClick={() => setSourceMode("local_file")}
                >
                  本地文件
                </button>
                <button
                  className={sourceMode === "feishu_doc" ? "on" : ""}
                  onClick={() => setSourceMode("feishu_doc")}
                >
                  飞书文档
                </button>
              </div>
              {doc && (
                <span className="muted small" style={{ marginLeft: "auto" }}>
                  已载入：<b>{doc.source_title}</b>（{doc.char_count} 字{doc.truncated ? " · 已截断" : ""}）
                </span>
              )}
            </div>

            {sourceMode === "local_file" ? (
              <div className="req-import-row">
                <button className="btn primary small" disabled={importing} onClick={pickLocalFile}>
                  <Icon name="folder" size={13} />{importing ? "读取中…" : "选择本地需求文档…"}
                </button>
                <button className="btn small" onClick={() => setShowPaste((v) => !v)}>
                  <Icon name="pencil" size={13} />{showPaste ? "收起粘贴区" : "直接粘贴需求文本"}
                </button>
                <span className="muted small">支持 .md / .txt / .docx / .html / .json / .yaml / .csv（上限 5 MB，仅留本机）</span>
              </div>
            ) : (
              <div className="req-feishu-import">
                {feishuImportChoices.length > 0 && (
                  <Select
                    label="已绑定飞书文档"
                    value={feishuImportChoices.some((c) => c.url === feishuUrl) ? feishuUrl : ""}
                    onChange={(v) => setFeishuUrl(v)}
                    placeholder="从项目已绑定飞书文档快选…"
                    options={feishuImportChoices.map((c) => ({ value: c.url, label: c.label }))}
                  />
                )}
                <input
                  className="input"
                  style={{ flex: 1, minWidth: 220 }}
                  value={feishuUrl}
                  onChange={(e) => setFeishuUrl(e.target.value)}
                  placeholder="粘贴飞书云文档 / 知识库 / 多维表链接（https://xxx.feishu.cn/docx/...）"
                />
                <button className="btn primary small" disabled={importing || !feishuUrl.trim()} onClick={() => importFromFeishu()}>
                  <Icon name="link" size={13} />{importing ? "读取中…" : "拉取到本机"}
                </button>
              </div>
            )}

            {showPaste && sourceMode === "local_file" && (
              <div className="req-paste-box">
                <input
                  className="input"
                  value={pasteTitle}
                  onChange={(e) => setPasteTitle(e.target.value)}
                  placeholder="需求文档标题（例如 订单导出二期 PRD）"
                />
                <textarea
                  className="input req-textarea"
                  rows={6}
                  value={pasteContent}
                  onChange={(e) => setPasteContent(e.target.value)}
                  placeholder="粘贴 Markdown / 纯文本需求说明…"
                />
                <div className="row-flex">
                  <button className="btn primary small" onClick={applyPastedDoc}>载入到本机拆解区</button>
                  <button className="btn small ghost" onClick={() => setShowPaste(false)}>取消</button>
                </div>
              </div>
            )}

            {doc && (
              <details className="req-doc-preview">
                <summary>
                  <span>原文预览（仅驻留本机，绝不上传 Hub）</span>
                  {doc.warnings.length > 0 && <span className="warn small"> · {doc.warnings.join("；")}</span>}
                </summary>
                <pre>{doc.content.slice(0, 4000)}{doc.content.length > 4000 ? "\n…（更多原文已折叠）" : ""}</pre>
              </details>
            )}
          </section>

          {/* ② 本机 Agent 只读拆解 */}
          {doc && (
            <section className="req-card">
              <div className="req-card-head">
                <b>② 本机只读拆解</b>
                <div className="seg">
                  <button
                    className={decomposeMode === "agent" ? "on" : ""}
                    onClick={() => setDecomposeMode("agent")}
                  >
                    本机 Agent 只读拆解
                  </button>
                  <button
                    className={decomposeMode === "deterministic" ? "on" : ""}
                    onClick={() => setDecomposeMode("deterministic")}
                  >
                    快速结构拆解（免 Agent）
                  </button>
                </div>
                {detectedEnds.length > 0 && (
                  <span className="muted small" style={{ marginLeft: "auto" }}>
                    已探测端：{detectedEnds.map((e) => e.name).join(" / ")}
                  </span>
                )}
              </div>

              <div className="req-decompose-bar">
                {decomposeMode === "agent" && (
                  <>
                    <Select
                      label="本机 Agent"
                      value={agentId}
                      onChange={setAgentId}
                      options={availableAgentOptions}
                    />
                    {agentId === "codex" && models.length > 0 && (
                      <Select
                        label="模型"
                        value={modelId}
                        onChange={setModelId}
                        placeholder="默认模型"
                        options={[{ value: "", label: "默认模型" }, ...models.map((m) => ({ value: m.id, label: m.name || m.id }))]}
                      />
                    )}
                    {agentId === "codex" && (
                      <Select
                        label="推理强度"
                        value={effort}
                        onChange={setEffort}
                        options={[
                          { value: "", label: "默认" },
                          { value: "low", label: "low" },
                          { value: "medium", label: "medium" },
                          { value: "high", label: "high" },
                        ]}
                      />
                    )}
                  </>
                )}
                <input
                  className="input"
                  style={{ flex: 1, minWidth: 200 }}
                  value={extraInstructions}
                  onChange={(e) => setExtraInstructions(e.target.value)}
                  placeholder="可选拆解偏好，例如：按前后端拆细、明确异常边界验收条件…"
                />
                {runningId ? (
                  <button className="btn danger small" onClick={stopDecompose}>
                    <Icon name="stop" size={12} />停止拆解
                  </button>
                ) : (
                  <button className="btn primary small" onClick={() => startDecompose()}>
                    <Icon name="spark" size={13} />{drafts.length > 0 ? "重新只读拆解" : "开始本机只读拆解"}
                  </button>
                )}
              </div>

              {(runningId || streamStatus || decomposeError || streamText) && (
                <div className="req-stream-box">
                  <div className="req-stream-head">
                    <span className="small muted">{streamStatus || (runningId ? "正在本机只读分析…" : "拆解输出")}</span>
                    <div className="spacer" />
                    {!runningId && streamText.trim() && (
                      <button className="link small" onClick={reparseRawOutput}>重新解析为条目</button>
                    )}
                    {!runningId && decomposeError && (
                      <button className="link small" onClick={() => startDecompose("deterministic")}>改用快速结构拆解</button>
                    )}
                  </div>
                  {decomposeError && <div className="banner warn" style={{ margin: "6px 0" }}><Icon name="alert" />{decomposeError}</div>}
                  {streamReasoning && (
                    <details className="hist-sum-reason">
                      <summary className="muted small">思考摘要</summary>
                      <pre>{streamReasoning}</pre>
                    </details>
                  )}
                  {streamText && (
                    <details open={Boolean(runningId || decomposeError)}>
                      <summary className="muted small">本机 Agent 原始输出（{streamText.length} 字）</summary>
                      <pre className="req-stream-pre">{streamText}</pre>
                    </details>
                  )}
                </div>
              )}
            </section>
          )}

          {/* ③ 人工确认闸（可编辑 / 删改 / 合并条目，未确认不落库不分发） */}
          {drafts.length > 0 && (
            <section className="req-card req-gate-card">
              <div className="banner warn" style={{ marginBottom: 10 }}>
                <Icon name="shield" />
                <span className="banner-t">
                  <b>人工确认闸（未确认不落库、不写飞书多维表、不分发胶囊）</b>：当前共 <b>{drafts.length}</b> 条草稿仅驻留本机内存，请逐条核对编号、标题、验收标准、原文溯源与建议端/模块，支持编辑、删改与多选合并。
                </span>
              </div>

              {summary && <div className="muted small" style={{ marginBottom: 8 }}>{summary}</div>}

              <div className="req-gate-toolbar">
                <label className="small" style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}>
                  <input
                    type="checkbox"
                    checked={selectedIdxs.length === drafts.length && drafts.length > 0}
                    onChange={(e) => setSelectedIdxs(e.target.checked ? drafts.map((_, i) => i) : [])}
                  />
                  全选（已选 {selectedIdxs.length}）
                </label>
                <button
                  className="btn small"
                  disabled={selectedIdxs.length < 2}
                  onClick={mergeSelected}
                  title="合并选中的 2 条及以上草稿，保留全部验收标准与原文溯源"
                >
                  <Icon name="merge" size={13} />合并选中条目 ({selectedIdxs.length})
                </button>
                <button className="btn small" onClick={addDraft}>
                  <Icon name="plus" size={13} />新增条目
                </button>
                <button className="btn small" onClick={renumberDrafts}>
                  重排编号
                </button>
                <div className="spacer" />
                <button
                  className="btn small ghost"
                  onClick={async () => {
                    const ok = await confirmDialog("清空当前未确认草稿？", <p>草稿尚未落库，清空后需重新拆解。</p>, {
                      danger: true,
                      okText: "清空草稿",
                    });
                    if (ok) {
                      setDrafts([]);
                      setSelectedIdxs([]);
                      setStage("decompose");
                    }
                  }}
                >
                  丢弃草稿
                </button>
              </div>

              <div className="req-draft-list">
                {drafts.map((item, idx) => {
                  const checked = selectedIdxs.includes(idx);
                  return (
                    <article key={idx} className={"req-draft-item" + (checked ? " sel" : "")}>
                      <div className="req-draft-head">
                        <input
                          type="checkbox"
                          checked={checked}
                          aria-label={`选中 ${item.code}`}
                          onChange={() => toggleSelect(idx)}
                        />
                        <input
                          className="input req-code-in"
                          value={item.code}
                          onChange={(e) => updateDraft(idx, { code: e.target.value })}
                          placeholder="REQ-01"
                          aria-label="需求编号"
                        />
                        <select
                          className="input req-prio-in"
                          value={item.priority}
                          onChange={(e) => updateDraft(idx, { priority: e.target.value })}
                          aria-label="优先级"
                        >
                          <option value="P0">P0</option>
                          <option value="P1">P1</option>
                          <option value="P2">P2</option>
                          <option value="P3">P3</option>
                        </select>
                        <input
                          className="input req-title-in"
                          value={item.title}
                          onChange={(e) => updateDraft(idx, { title: e.target.value })}
                          placeholder="需求标题（必填）"
                          aria-label="需求标题"
                        />
                        <button
                          className="btn icon ghost"
                          title="删除此条目"
                          aria-label="删除条目"
                          onClick={() => removeDraft(idx)}
                        >
                          <Icon name="trash" size={14} />
                        </button>
                      </div>

                      <div className="req-draft-grid">
                        <label className="req-field">
                          <span>建议端</span>
                          <input
                            className="input"
                            list={`req-ends-${projectId}`}
                            value={item.suggested_end}
                            onChange={(e) => updateDraft(idx, { suggested_end: e.target.value })}
                            placeholder="如 后端 / 桌面端"
                          />
                        </label>
                        <label className="req-field">
                          <span>建议模块</span>
                          <input
                            className="input"
                            value={item.suggested_module}
                            onChange={(e) => updateDraft(idx, { suggested_module: e.target.value })}
                            placeholder="如 feishu_sync / CapsulesPage"
                          />
                        </label>
                        {isTeam && (
                          <label className="req-field">
                            <span>分发去向</span>
                            <div className="req-dispatch-pick">
                              <select
                                className="input"
                                value={item.dispatch_mode}
                                onChange={(e) => {
                                  const mode = e.target.value as RequirementDispatchMode;
                                  if (mode === "pool") {
                                    updateDraft(idx, {
                                      dispatch_mode: "pool",
                                      assignee_user_id: null,
                                      assignee_name: null,
                                    });
                                  } else {
                                    const first = members[0];
                                    updateDraft(idx, {
                                      dispatch_mode: "directed",
                                      assignee_user_id: first?.user_id ?? null,
                                      assignee_name: first?.display_name ?? null,
                                    });
                                  }
                                }}
                              >
                                <option value="pool">项目待认领池</option>
                                <option value="directed">定向胶囊</option>
                              </select>
                              {item.dispatch_mode === "directed" && (
                                <select
                                  className="input"
                                  value={item.assignee_user_id ?? ""}
                                  onChange={(e) => {
                                    const m = members.find((x) => x.user_id === e.target.value);
                                    updateDraft(idx, {
                                      assignee_user_id: m?.user_id ?? null,
                                      assignee_name: m?.display_name ?? null,
                                    });
                                  }}
                                >
                                  {members.length === 0 && <option value="">暂无可选成员</option>}
                                  {members.map((m) => (
                                    <option key={m.user_id} value={m.user_id}>
                                      {m.display_name}（@{m.username}）
                                    </option>
                                  ))}
                                </select>
                              )}
                            </div>
                          </label>
                        )}
                      </div>

                      <div className="req-draft-grid two">
                        <label className="req-field">
                          <span>验收标准（每行一条）</span>
                          <textarea
                            className="input req-textarea"
                            rows={3}
                            value={item.acceptance_criteria.join("\n")}
                            onChange={(e) =>
                              updateDraft(idx, {
                                acceptance_criteria: e.target.value.split("\n"),
                              })
                            }
                            placeholder="每行一条可验证的验收标准"
                          />
                        </label>
                        <label className="req-field">
                          <span>原文溯源（摘录 + 定位）</span>
                          <input
                            className="input"
                            style={{ marginBottom: 4 }}
                            value={item.source_anchor ?? ""}
                            onChange={(e) => updateDraft(idx, { source_anchor: e.target.value || null })}
                            placeholder="原文定位（章节 / 链接）"
                          />
                          <textarea
                            className="input req-textarea"
                            rows={2}
                            value={item.source_quote}
                            onChange={(e) => updateDraft(idx, { source_quote: e.target.value })}
                            placeholder="原文摘录关键句"
                          />
                        </label>
                      </div>

                      <label className="req-field" style={{ marginTop: 4 }}>
                        <span>需求说明（可选补充）</span>
                        <textarea
                          className="input req-textarea"
                          rows={2}
                          value={item.description}
                          onChange={(e) => updateDraft(idx, { description: e.target.value })}
                          placeholder="关键业务规则与实现要点"
                        />
                      </label>
                    </article>
                  );
                })}
              </div>

              <datalist id={`req-ends-${projectId}`}>
                {detectedEnds.map((e) => (
                  <option key={e.id} value={e.name} />
                ))}
              </datalist>

              {/* ④ 确认落库与多维表/胶囊分发配置 */}
              <div className="req-confirm-bar">
                <div className="req-confirm-opts">
                  <label className="req-field">
                    <span>批次名称</span>
                    <input
                      className="input"
                      value={batchTitle}
                      onChange={(e) => setBatchTitle(e.target.value)}
                      placeholder="本次需求拆解批次标题"
                    />
                  </label>
                  <label className="req-field">
                    <span>目标飞书多维表</span>
                    <div className="row-flex">
                      <label className="small" style={{ display: "flex", alignItems: "center", gap: 5, whiteSpace: "nowrap" }}>
                        <input
                          type="checkbox"
                          checked={writeBitable}
                          onChange={(e) => setWriteBitable(e.target.checked)}
                        />
                        写入多维表
                      </label>
                      {writeBitable && (
                        bitableOptions.length > 0 ? (
                          <select
                            className="input"
                            style={{ flex: 1 }}
                            value={targetBindingId}
                            onChange={(e) => setTargetBindingId(e.target.value)}
                          >
                            {bitableOptions.map((b) => (
                              <option key={b.id} value={b.id}>
                                {b.label}
                              </option>
                            ))}
                          </select>
                        ) : (
                          <span className="muted small">当前项目尚未绑定飞书多维表（将仅分发胶囊 / 本机落库）</span>
                        )
                      )}
                    </div>
                  </label>
                  {isTeam && writeBitable && bitableOptions.length > 0 && (
                    <label className="small" style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}>
                      <input
                        type="checkbox"
                        checked={writebackEnabled}
                        onChange={(e) => setWritebackEnabled(e.target.checked)}
                      />
                      认领 / 接手 / 完成后自动回写飞书多维表状态（处理中 / 待验收）
                    </label>
                  )}
                </div>

                <div className="req-confirm-cta">
                  <button
                    className="btn primary"
                    disabled={confirming || drafts.length === 0}
                    onClick={confirmAndDispatch}
                  >
                    <Icon name="checkCircle" size={14} />
                    {confirming ? "正在写入与分发…" : `确认落库并分发（${drafts.length} 条）`}
                  </button>
                </div>
              </div>
            </section>
          )}
        </div>
      ) : (
        /* ⑤ 已分发批次与实时状态/回写追踪 */
        <div className="req-body">
          {lastDispatchSummary && (
            <div className="banner ok">
              <Icon name="checkCircle" />
              <span className="banner-t">
                最近一次分发完成：共 <b>{lastDispatchSummary.total}</b> 条（多维表写入 <b>{lastDispatchSummary.bitable_written}</b> 条
                {isTeam ? ` · 定向胶囊 ${lastDispatchSummary.directed} 条 · 待认领池 ${lastDispatchSummary.pool} 条` : ""}）
                {lastDispatchSummary.bitable_notice ? ` · ${lastDispatchSummary.bitable_notice}` : ""}
              </span>
              {isTeam && (
                <button
                  className="btn small"
                  onClick={() => {
                    actions.go({ kind: "capsules" });
                    if (onClose) onClose();
                  }}
                >
                  前往协作胶囊
                </button>
              )}
            </div>
          )}

          <div className="req-batch-bar">
            <span className="muted small">
              {isTeam
                ? "实时关联 Hub 协作胶囊与待认领池状态，认领 / 接手 / 完成后自动回写飞书多维表"
                : "本机已确认落库的需求拆解批次，支持一键转任务与状态回写"}
            </span>
            <div className="spacer" />
            <button className="btn small" disabled={loadingBatches} onClick={loadBatches}>
              <Icon name="refresh" size={13} />{loadingBatches ? "刷新中…" : "刷新状态"}
            </button>
            <button className="btn small primary" onClick={() => setPanelTab("workflow")}>
              <Icon name="plus" size={13} />新建拆解
            </button>
          </div>

          {isTeam ? (
            hubBatches.length === 0 ? (
              <div className="empty">
                <Icon name="file" size={24} className="empty-i" />
                <span>暂无已确认分发的需求批次</span>
                <span className="muted small">导入本地文件或飞书文档，在本机只读拆解并通过人工确认闸后即可在此追踪全流程状态。</span>
              </div>
            ) : (
              <div className="req-batches">
                {hubBatches.map((b) => {
                  const doneCount = b.items.filter((i) => i.capsule_status === "done").length;
                  const activeCount = b.items.filter((i) => i.capsule_status === "accepted").length;
                  const poolCount = b.items.filter((i) => i.capsule_status === "pool").length;
                  return (
                    <section key={b.id} className="req-card">
                      <div className="req-card-head">
                        <b>{b.title}</b>
                        <span className="pill">{b.source_kind === "feishu_doc" ? "飞书文档" : "本地文件"}</span>
                        <span className="muted small">
                          {b.source_title} · {b.created_by_name} 确认于 {timeAgo(b.confirmed_at)}
                        </span>
                        <div className="spacer" />
                        <span className="small muted">
                          总 {b.items.length} · 待认领 {poolCount} · 处理中 {activeCount} · 已完成 {doneCount}
                        </span>
                      </div>
                      <div className="req-status-table">
                        {b.items.map((it) => {
                          const st = STATUS_META[it.capsule_status] ?? { label: it.capsule_status, cls: "muted" };
                          const bt = BITABLE_META[it.bitable_status] ?? { label: it.bitable_status, cls: "muted" };
                          const wb = it.last_writeback;
                          return (
                            <div key={it.id} className="req-status-row">
                              <div className="req-status-main">
                                <div className="req-status-title">
                                  <code className="req-code-badge">{it.code}</code>
                                  <span className="pill">{it.priority}</span>
                                  <b>{it.title}</b>
                                  {it.capsule_no && (
                                    <button
                                      className="link small"
                                      onClick={() => {
                                        actions.go({ kind: "capsules" });
                                        if (onClose) onClose();
                                      }}
                                    >
                                      #H-{it.capsule_no}
                                    </button>
                                  )}
                                  <span className={"pill req-st-" + st.cls}>{st.label}</span>
                                  {it.current_assignee_name && (
                                    <span className="small muted">负责人：{it.current_assignee_name}</span>
                                  )}
                                </div>
                                <div className="req-status-sub muted small">
                                  {(it.suggested_end || it.suggested_module) && (
                                    <span>端/模块：{it.suggested_end || "-"} / {it.suggested_module || "-"}</span>
                                  )}
                                  {it.acceptance_criteria.length > 0 && (
                                    <span>· 验收 {it.acceptance_criteria.length} 条</span>
                                  )}
                                  <span className={"req-bt-" + bt.cls}>· {bt.label}</span>
                                  {wb?.attempted && (
                                    <span className={wb.ok ? "ok" : "danger"} title={wb.error ?? ""}>
                                      · {wb.ok ? `已回写(${wb.stage === "done" ? "待验收" : "处理中"})` : `回写失败：${wb.error ?? "未知错误"}`}
                                    </span>
                                  )}
                                </div>
                              </div>
                              <div className="req-status-acts">
                                {it.bitable_url && (
                                  <button className="link small" onClick={() => openUrl(it.bitable_url!).catch(toastError)}>
                                    多维表
                                  </button>
                                )}
                                {it.bitable_record_id && (it.capsule_status === "accepted" || it.capsule_status === "done") && (
                                  <button
                                    className="link small"
                                    disabled={retryingItemId === it.id}
                                    onClick={() => retryHubWriteback(it)}
                                  >
                                    {retryingItemId === it.id ? "回写中…" : "同步回写"}
                                  </button>
                                )}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </section>
                  );
                })}
              </div>
            )
          ) : localBatches.length === 0 ? (
            <div className="empty">
              <Icon name="file" size={24} className="empty-i" />
              <span>暂无已确认的本机需求拆解批次</span>
              <span className="muted small">点击上方「新建拆解」导入需求文档并在本机只读拆解。</span>
            </div>
          ) : (
            <div className="req-batches">
              {localBatches.map((b) => (
                <section key={b.id} className="req-card">
                  <div className="req-card-head">
                    <b>{b.title}</b>
                    <span className="pill">{b.source_kind === "feishu_doc" ? "飞书文档" : "本地文件"}</span>
                    <span className="muted small">{b.source_title} · 确认于 {timeAgo(b.confirmed_at)}</span>
                  </div>
                  <div className="req-status-table">
                    {b.items.map((it) => {
                      const st = STATUS_META[it.status] ?? { label: it.status, cls: "muted" };
                      const bt = BITABLE_META[it.bitable_status] ?? { label: it.bitable_status, cls: "muted" };
                      return (
                        <div key={it.id} className="req-status-row">
                          <div className="req-status-main">
                            <div className="req-status-title">
                              <code className="req-code-badge">{it.code}</code>
                              <span className="pill">{it.priority}</span>
                              <b>{it.title}</b>
                              <span className={"pill req-st-" + st.cls}>{st.label}</span>
                            </div>
                            <div className="req-status-sub muted small">
                              <span>端/模块：{it.suggested_end || "-"} / {it.suggested_module || "-"}</span>
                              <span>· 验收 {it.acceptance_criteria.length} 条</span>
                              <span className={"req-bt-" + bt.cls}>· {bt.label}</span>
                              {it.writeback_status && <span>· 回写：{it.writeback_status}</span>}
                            </div>
                          </div>
                          <div className="req-status-acts">
                            {it.bitable_url && (
                              <button className="link small" onClick={() => openUrl(it.bitable_url!).catch(toastError)}>
                                多维表
                              </button>
                            )}
                            {it.status !== "accepted" && it.status !== "done" && (
                              <button className="link small" onClick={() => updateLocalStatus(it, "accepted")}>
                                标记处理中
                              </button>
                            )}
                            {it.status !== "done" && (
                              <button className="link small" onClick={() => updateLocalStatus(it, "done")}>
                                标记完成
                              </button>
                            )}
                            <button className="btn small" onClick={() => convertLocalItemToTask(it)}>
                              <Icon name="spark" size={12} />转任务
                            </button>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </section>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
