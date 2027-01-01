import { useEffect, useState } from "react";
import { api, type AgentProxy } from "../api";
import { toast, toastError } from "../store";
import { Row } from "./Form";
import { Select } from "./Select";

const EMPTY: AgentProxy = { mode: "inherit", url: "", no_proxy: "", username: "", has_password: false };
const MODES = [
  { value: "inherit", label: "跟随系统" },
  { value: "direct", label: "直连，不走代理" },
  { value: "custom", label: "自定义代理" },
];

/** 单 Agent 代理：只影响这个 Agent，不改系统和其他 Agent。 */
export function AgentProxyRow({ agentId }: { agentId: string }) {
  const [saved, setSaved] = useState<AgentProxy>(EMPTY);
  const [draft, setDraft] = useState<AgentProxy>(EMPTY);
  const [password, setPassword] = useState<string | null>(null);
  const [busy, setBusy] = useState<"save" | "test" | null>(null);
  useEffect(() => {
    let live = true;
    setSaved(EMPTY); setDraft(EMPTY); setPassword(null);
    void api.agentProxyGet(agentId).then((p) => { if (live && p?.mode) { setSaved(p); setDraft(p); } }, () => {});
    return () => { live = false; };
  }, [agentId]);
  const patch = (p: Partial<AgentProxy>) => setDraft((d) => ({ ...d, ...p }));
  const dirty = password !== null || JSON.stringify(draft) !== JSON.stringify(saved);

  const save = async (next = draft) => {
    setBusy("save");
    try {
      const p = await api.agentProxySave(agentId, next, next.mode === "custom" ? password : null);
      setSaved(p); setDraft(p); setPassword(null);
      toast("代理已保存", "运行中的回合结束后生效", "success");
    } catch (e) { toastError(e, "保存代理失败"); } finally { setBusy(null); }
  };
  const test = async () => {
    setBusy("test");
    try { toast("连接正常", `耗时 ${await api.agentProxyTest(agentId, draft, password)} 毫秒`, "success"); }
    catch (e) { toastError(e, "连接测试未通过"); } finally { setBusy(null); }
  };
  return (
    <>
      <Row label="单独设置代理" desc="只影响这个 Agent，其他 Agent 仍各走各的">
        <div className="agent-detail-val">
          <Select
            label="代理方式" value={draft.mode} options={MODES} disabled={!!busy}
            onChange={(mode) => {
              const next = { ...draft, mode: mode as AgentProxy["mode"] };
              setDraft(next);
              if (mode !== "custom") void save(next);
            }}
          />
          <button type="button" className="btn small" disabled={!!busy || (draft.mode === "custom" && !draft.url.trim())} onClick={() => void test()}>
            {busy === "test" ? "测试中…" : "测试连接"}
          </button>
        </div>
      </Row>
      {draft.mode === "custom" && (
        <div className="agent-detail-block agent-proxy-form">
          <label>地址<input className="input" value={draft.url} placeholder="http://127.0.0.1:7890 或 socks5://127.0.0.1:1080" spellCheck={false} onChange={(e) => patch({ url: e.target.value })} /></label>
          <label>账号<input className="input" value={draft.username} placeholder="可选" autoComplete="off" spellCheck={false} onChange={(e) => patch({ username: e.target.value })} /></label>
          <label>密码<input className="input" type="password" autoComplete="new-password" disabled={!draft.username.trim()} value={password ?? ""} placeholder={saved.has_password ? "已保存，留空不变" : "可选，只存在本机"} onChange={(e) => setPassword(e.target.value || null)} /></label>
          <label>不走代理<input className="input" value={draft.no_proxy} placeholder="可选，如 .corp.example,10.0.0.0/8" spellCheck={false} onChange={(e) => patch({ no_proxy: e.target.value })} /></label>
          <div className="agent-proxy-acts">
            <button type="button" className="btn small primary" disabled={!!busy || !dirty || !draft.url.trim()} onClick={() => void save()}>{busy === "save" ? "保存中…" : "保存"}</button>
          </div>
        </div>
      )}
    </>
  );
}
