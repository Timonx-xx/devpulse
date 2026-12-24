import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, timeAgo, type ConflictResolution, type SyncConflict, type SyncFieldSide, type SyncStatus } from "../api";
import { toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
import { confirmDialog } from "../components/Modals";

const FIELD_LABELS: Record<string, string> = {
  status: "任务状态",
  pinned: "置顶",
  archived_at: "归档状态",
  project_id: "所属项目",
  title: "任务标题",
  name: "项目名称",
  repo_key: "仓库标识",
};

const STATUS_LABELS: Record<string, string> = {
  active: "进行中",
  attention: "待处理",
  stopped: "已停止",
  done: "已完成",
};

function formatFieldValue(field: string, value: unknown): string {
  if (value === null || value === undefined) return field === "archived_at" ? "未归档" : "（空）";
  if (field === "pinned") return value ? "已置顶" : "未置顶";
  if (field === "archived_at") return typeof value === "number" ? `已归档（${timeAgo(value)}）` : "已归档";
  if (field === "status" && typeof value === "string") return STATUS_LABELS[value] ?? value;
  return String(value);
}

/** 设置页：GitHub 私有仓多设备同步。 */
export function SyncSection() {
  const [st, setSt] = useState<SyncStatus | null>(null);
  const [url, setUrl] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [fieldPicks, setFieldPicks] = useState<Record<string, Record<string, SyncFieldSide>>>({});

  const load = () => api.syncStatus().then(setSt).catch(toastError);
  useEffect(() => {
    load();
    const un = listen("dp-sync", load);
    return () => { un.then((f) => f()); };
  }, []);

  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try { await f(); } catch (e) { toastError(e, "同步失败"); } finally { setBusy(false); load(); }
  };

  const syncNow = async () => {
    const r = await api.syncNow();
    if (!r) return;
    const parts = [`推送 ${r.pushed} 条`, `应用 ${r.applied} 条`];
    if (r.auto_merged) parts.push(`自动合并 ${r.auto_merged} 条`);
    if (r.projects_merged) parts.push(`归并同仓项目 ${r.projects_merged} 个`);
    if (r.compacted_commits) parts.push(`压缩旧提交 ${r.compacted_commits} 条`);
    if (r.conflicts) parts.push(`待人工选择冲突 ${r.conflicts} 条`);
    if (r.rejected) parts.push(`拒绝 ${r.rejected} 条`);
    toast("同步完成", parts.join("，"), r.conflicts ? "info" : "success");
    if (r.warnings.length) toast("部分设备未完全同步", r.warnings.join("\n"), "error");
  };

  const toggleShareTitles = async (enabled: boolean) => {
    await run(async () => {
      const queued = await api.syncSetShareTitles(enabled);
      if (enabled) {
        toast("已开启任务标题共享", queued > 0 ? `已将 ${queued} 个本机任务标题加入同步队列` : "后续同步将包含任务标题", "success");
        if (st?.enabled) await syncNow();
      } else {
        toast("已关闭任务标题共享", "后续同步仅发送结构化状态，不再上传任务标题", "info");
      }
    });
  };

  const compactNow = async () => {
    await run(async () => {
      const r = await api.syncCompactNow();
      if (r.squashed_commits > 0) {
        toast("同步仓历史已压缩", `合并 ${r.squashed_commits} 条旧提交，当前保留 ${r.after_commits} 条提交（含最近窗口）`, "success");
      } else {
        toast("暂无需压缩", `当前仅 ${r.before_commits} 条提交，未超出保留窗口`, "info");
      }
    });
  };

  const resolveConflict = async (c: SyncConflict, resolution: ConflictResolution) => {
    await run(async () => {
      await api.syncResolveConflict(c.id, resolution);
      toast("冲突已解决", "已应用所选版本；下一次同步将传播到其他设备", "success");
      if (st?.enabled) await syncNow();
    });
  };

  const setPick = (conflictId: string, field: string, side: SyncFieldSide) => {
    setFieldPicks((prev) => ({
      ...prev,
      [conflictId]: { ...(prev[conflictId] ?? {}), [field]: side },
    }));
  };

  const note = "默认只同步项目名与任务、会话、回合的状态；提示词、回复、代码、仓库地址和本机路径始终留在本机。同实体不同字段并发改动会自动合并，同字段冲突保留双版本供人工选择，跨设备同仓库项目按远端地址自动归并。步骤见 docs/github-sync.md。";
  if (!st) return null;

  const shareRow = (
    <Row
      label="共享任务标题"
      desc="默认关闭（只同步结构化状态）；开启后任务标题会写入私有同步仓，便于其他设备直接辨认"
    >
      <input
        type="checkbox"
        className="switch"
        aria-label="共享任务标题"
        disabled={busy}
        checked={st.share_task_titles}
        onChange={(e) => toggleShareTitles(e.target.checked)}
      />
    </Row>
  );

  if (!st.enabled) return (
    <Group title="GitHub 私有仓" note={note}>
      <Row stack label="私有仓库地址"><input className="input" aria-label="私有仓库地址" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="git@github.com:<owner>/devpulse-sync.git" /></Row>
      <Row stack label="本机名称" desc="会显示在其他设备上"><input className="input" aria-label="本机名称" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：书房主机" /></Row>
      {shareRow}
      <Row label="同步状态" desc="当前未启用"><button className="btn small primary" disabled={busy || !url.trim()} onClick={() => run(async () => { await api.syncConfigure(url, name); await syncNow(); })}>{busy ? "正在验证…" : "启用同步"}</button></Row>
    </Group>
  );

  const others = Object.entries(st.devices);
  const compactDesc = [
    st.history_commits !== null ? `当前约 ${st.history_commits} 条提交` : "尚未统计提交数",
    `保留最近 ${st.keep_recent_commits} 条，满 ${st.compact_trigger_commits} 条自动定期压缩`,
    st.last_compact_at ? `上次压缩 ${timeAgo(st.last_compact_at)}` : null,
  ].filter(Boolean).join(" · ");

  return (
    <>
      <Group title="GitHub 私有仓" note={note}>
        <Row label="上次同步" desc={st.last_error && <span className="bad">最近一次失败：{st.last_error}</span>}>{st.last_ok_at ? timeAgo(st.last_ok_at) : "尚未同步"}<button className="btn small" disabled={busy} onClick={() => run(syncNow)}>{busy ? "同步中…" : "立即同步"}</button></Row>
        <Row label="仓库"><code className="clip" title={st.target ?? ""}>{st.target}</code></Row>
        <Row label="本机名称">{st.device_name}</Row>
        {shareRow}
        <Row label="同步仓历史压缩" desc={compactDesc}>
          <button className="btn small" disabled={busy} onClick={compactNow}>立即压缩</button>
        </Row>
        <Row label="停用同步" desc="只影响本机，远端仓库和已同步的状态都保留"><button className="link danger" disabled={busy} onClick={async () => {
          if (await confirmDialog("停用多设备同步", <p>仅停用本机同步；远端仓库和已同步的任务状态都会保留。</p>, { danger: true, okText: "停用" })) run(api.syncDisable);
        }}>停用</button></Row>
      </Group>

      {st.conflicts.length > 0 && (
        <Group
          title={`待人工选择冲突（${st.conflicts.length}）`}
          note="同一实体的相同字段被多台设备并发修改为不同值，已保留本机与远端双版本，请选择最终保留版本。"
        >
          <div className="sync-conflicts">
            {st.conflicts.map((c) => {
              const picks = fieldPicks[c.id] ?? {};
              const multi = c.conflict_fields.length > 1;
              return (
                <div className="sync-conflict" key={c.id}>
                  <div className="sync-conflict-h">
                    <strong>{c.entity === "project" ? "项目" : "任务"}：{c.entity_label}</strong>
                    <span className="muted">来自 {c.remote_name || c.remote_device} · {timeAgo(c.updated_at)}</span>
                  </div>
                  <div className="sync-conflict-grid">
                    {c.conflict_fields.map((field) => {
                      const side = picks[field] ?? "local";
                      return (
                        <div className="sync-conflict-row" key={field}>
                          <span className="sync-conflict-field">{FIELD_LABELS[field] ?? field}</span>
                          <label className={"sync-ver" + (multi && side === "local" ? " sel" : "")}>
                            {multi && <input type="radio" name={`${c.id}-${field}`} checked={side === "local"} onChange={() => setPick(c.id, field, "local")} />}
                            <small>本机</small>
                            <span>{formatFieldValue(field, c.local?.[field])}</span>
                          </label>
                          <label className={"sync-ver" + (multi && side === "remote" ? " sel" : "")}>
                            {multi && <input type="radio" name={`${c.id}-${field}`} checked={side === "remote"} onChange={() => setPick(c.id, field, "remote")} />}
                            <small>远端（{c.remote_name || "他机"}）</small>
                            <span>{formatFieldValue(field, c.remote?.[field])}</span>
                          </label>
                        </div>
                      );
                    })}
                  </div>
                  <div className="sync-conflict-act">
                    <button className="btn small" disabled={busy} onClick={() => resolveConflict(c, { mode: "local" })}>保留本机</button>
                    <button className="btn small" disabled={busy} onClick={() => resolveConflict(c, { mode: "remote" })}>采用远端</button>
                    {multi && (
                      <button
                        className="btn small primary"
                        disabled={busy}
                        onClick={() => {
                          const fields: Record<string, SyncFieldSide> = {};
                          for (const f of c.conflict_fields) fields[f] = picks[f] ?? "local";
                          resolveConflict(c, { mode: "fields", fields });
                        }}
                      >
                        按字段应用
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </Group>
      )}

      <Group title="其他设备">{others.length === 0 ? <Row label={<span className="muted">还没有其他设备</span>} /> : others.map(([id, d]) => <Row key={id} label={d.name || id}>{timeAgo(d.last_push_at)}</Row>)}</Group>
    </>
  );
}
