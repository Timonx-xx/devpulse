import { useEffect, useState } from "react";
import { api, type AppInfo, type CodexProbe, type EngineSettings } from "../api";
import { toast, toastError, useStore, actions } from "../store";
import { confirmDialog } from "../components/Modals";
import { addProjectFlow } from "./NewTaskPage";
import { SyncSection } from "./SyncSection";
import { Icon } from "../components/Icon";
import { Toolbar } from "../components/Toolbar";

export function SettingsPage() {
  const projects = useStore((s) => s.projects);
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [probe, setProbe] = useState<CodexProbe | null>(null);
  const [probing, setProbing] = useState(false);
  const [s, setS] = useState<EngineSettings | null>(null);
  const [prompt, setPrompt] = useState("");
  const [showPrompt, setShowPrompt] = useState(false);

  const runProbe = () => {
    setProbing(true);
    api.codexProbe().then(setProbe).finally(() => setProbing(false));
  };
  useEffect(() => {
    api.appInfo().then(setInfo);
    api.getSettings().then(setS);
    api.basePrompt().then(setPrompt);
    runProbe();
  }, []);

  const save = async (next: EngineSettings) => {
    setS(next);
    try { await api.saveSettings(next); toast("已保存", "新会话生效", "success"); } catch (e) { toastError(e); }
  };

  return (
    <div className="page">
      <Toolbar title="设置" />
      <div className="page-body narrow">
        <h3>执行引擎（codex）</h3>
        <div className="card">
          {probing ? <p className="muted">检测中…</p> : probe && (
            <dl className="kv">
              <dt>状态</dt><dd>{probe.found && probe.app_server_ok && probe.logged_in ? <span className="pill s-done">可用</span> : <span className="bad">{probe.error ?? (probe.found ? "未登录" : "未安装")}</span>}</dd>
              <dt>版本</dt><dd>{probe.version ?? "—"}</dd>
              <dt>路径</dt><dd><code className="small">{probe.binary_path ?? "—"}</code>{probe.native ? "（原生二进制）" : ""}</dd>
              <dt>账号</dt><dd>{probe.account_type ?? "—"} {probe.plan_type ?? ""}（复用本机官方登录，不读取凭据）</dd>
            </dl>
          )}
          <button className="btn small" onClick={runProbe}>重新检测</button>
        </div>
        {s && (
          <>
            <h3>权限档位</h3>
            <div className="card radios">
              {([
                ["supervised", "严格监督", "命令与改动执行前都需你审批"],
                ["auto", "自动（推荐）", "工作区内自动执行，越界（联网、写工作区外）时请求审批"],
                ["full_access", "完全放开", "不审批、不沙箱。仅在可信环境使用"],
              ] as const).map(([v, label, desc]) => (
                <label key={v} className={"radio" + (s.mode === v ? " on" : "")}>
                  <input type="radio" checked={s.mode === v} onChange={() => save({ ...s, mode: v })} />
                  <span><b>{label}</b><small>{desc}</small></span>
                </label>
              ))}
              <label className="field">模型（留空使用 codex 默认）
                <input className="input" value={s.model ?? ""} placeholder="例如 gpt-5.5-codex" onChange={(e) => setS({ ...s, model: e.target.value || null })} onBlur={() => save(s)} />
              </label>
            </div>
            <h3>内置提示词与团队规范</h3>
            <div className="card">
              <p className="muted small">每次派活自动注入：Git 规范、文档规范（docs/ 为百科信息源）与工作方式；项目内 AGENTS.md 由 codex 自动读取且优先。</p>
              <button className="btn small" onClick={() => setShowPrompt(!showPrompt)}>{showPrompt ? "收起内置提示词" : "查看内置提示词"}</button>
              {showPrompt && <pre className="out">{prompt}</pre>}
              <label className="field">补充规范（追加到内置提示词之后）
                <textarea className="input" rows={5} value={s.extra_instructions ?? ""} onChange={(e) => setS({ ...s, extra_instructions: e.target.value || null })} onBlur={() => save(s)} placeholder="例如：所有接口变更需同步 contracts/；测试命令 pnpm test" />
              </label>
            </div>
          </>
        )}
        <h3>项目</h3>
        <div className="card">
          {projects.map((p) => (
            <div key={p.id} className="proj-row">
              <Icon name="folder" />
              <div className="proj-t"><b>{p.name}</b><div className="muted small">{p.local_path}{p.remote_url ? ` · ${p.remote_url}` : ""}</div></div>
              <button className="link small danger" onClick={async () => {
                if (await confirmDialog(`移除项目 ${p.name}`, <p>只从 DevPulse 移除登记，不删除任何文件。</p>, { danger: true, okText: "移除" })) {
                  try { await api.removeProject(p.id); actions.refreshProjects(); } catch (e) { toastError(e); }
                }
              }}>移除</button>
            </div>
          ))}
          <button className="btn small" onClick={addProjectFlow}><Icon name="plus" size={14} />添加项目…</button>
        </div>
        <SyncSection />
        <h3>关于</h3>
        <div className="card">
          {info && (
            <dl className="kv">
              <dt>版本</dt><dd>DevPulse {info.version}（{info.os}）</dd>
              <dt>设备 ID</dt><dd><code className="small">{info.device_id}</code></dd>
              <dt>数据目录</dt><dd><code className="small">{info.data_dir}</code></dd>
            </dl>
          )}
          <p className="muted small">单人模式零中心：数据只在本机 SQLite。连接团队中心后仅同步任务状态摘要，代码与会话内容驻留执行设备。</p>
        </div>
      </div>
    </div>
  );
}
