import { useEffect, useRef, useState, type ReactNode } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, formatBytes, timeAgo, type AppInfo, type CodexProbe, type EngineSettings, type UpdateConfig } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { setTheme, useTheme, type ThemePref } from "../theme";
import { Group, Row } from "../components/Form";
import { Icon, type IconName } from "../components/Icon";
import { Markdown } from "../components/Markdown";
import { ModelPicker } from "../components/ModelPicker";
import { confirmDialog } from "../components/Modals";
import { Toolbar } from "../components/Toolbar";
import { addProjectFlow } from "./NewTaskPage";
import { FeishuSection } from "./FeishuSection";
import { SyncSection } from "./SyncSection";

type Pane = "general" | "engine" | "prompt" | "projects" | "feishu" | "sync" | "about";
const PANES: [Pane, string, IconName][] = [
  ["general", "外观", "overview"], ["engine", "执行引擎", "terminal"], ["prompt", "规范与知识库", "book"],
  ["projects", "项目", "folder"], ["feishu", "飞书文档", "link"], ["sync", "多设备同步", "device"], ["about", "关于", "alert"],
];
let lastPane: Pane = "general";

export function SettingsPage({ initial }: { initial?: string }) {
  const [pane, setPane] = useState<Pane>(() => (PANES.some((p) => p[0] === initial) ? (initial as Pane) : lastPane));
  const [s, setS] = useState<EngineSettings | null>(null);
  const hasUpdate = useStore((st) => Boolean(st.updateCheck?.has_update));
  const saved = useRef("");
  useEffect(() => {
    api.getSettings().then((v) => { saved.current = JSON.stringify(v); setS(v); }).catch(toastError);
  }, []);
  /** 只在内容真的变化时写入。 */
  const save = async (next: EngineSettings) => {
    setS(next);
    const key = JSON.stringify(next);
    if (key === saved.current) return;
    try { await actions.saveSettings(next); saved.current = key; toast("已保存", "从下一次派活起生效", "success"); } catch (e) { toastError(e); }
  };
  const view: Record<Pane, ReactNode> = {
    general: <Look />,
    engine: s && <Engine s={s} save={save} />,
    prompt: s && <Prompt s={s} setS={setS} save={save} />,
    projects: <Projects />,
    feishu: <FeishuSection />,
    sync: <SyncSection />,
    about: <About />,
  };
  return (
    <div className="page">
      <Toolbar title="设置" />
      <div className="set">
        <nav className="set-nav" aria-label="设置分类">
          {PANES.map(([k, label, icon]) => (
            <button key={k} className={"nav" + (pane === k ? " sel" : "")} aria-current={pane === k ? "page" : undefined} onClick={() => { lastPane = k; setPane(k); }}><Icon name={icon} /><span className="nav-l">{label}</span>{k === "about" && hasUpdate && <span className="dot dot-w" />}</button>
          ))}
        </nav>
        <div className="set-body" key={pane}><div className="set-form"><h2>{PANES.find((p) => p[0] === pane)![1]}</h2>{view[pane]}</div></div>
      </div>
    </div>
  );
}

function Look() {
  const theme = useTheme();
  return (
    <Group note="选“跟随系统”时，会随系统的深浅色自动切换。">
      <div className="looks" role="radiogroup" aria-label="主题">
        {([["system", "跟随系统"], ["light", "浅色"], ["dark", "深色"]] as [ThemePref, string][]).map(([v, label]) => (
          <button key={v} role="radio" aria-checked={theme === v} className={"look" + (theme === v ? " on" : "")} onClick={() => setTheme(v)}>
            <span className={"look-s " + v} aria-hidden="true">{(v === "system" ? ["light", "dark"] : [v]).map((t) => <span key={t} className={"look-w " + t}><i /><u /><u /><b /></span>)}</span>
            {label}
          </button>
        ))}
      </div>
    </Group>
  );
}

interface Edit { s: EngineSettings; setS: (s: EngineSettings) => void; save: (s: EngineSettings) => void }

function Engine({ s, save }: Omit<Edit, "setS">) {
  const [probe, setProbe] = useState<CodexProbe | null>(null);
  const [probing, setProbing] = useState(false);
  const run = () => { setProbing(true); api.codexProbe().then(setProbe).catch(toastError).finally(() => setProbing(false)); };
  useEffect(run, []);
  const ok = probe?.found && probe.app_server_ok && probe.logged_in;
  return (
    <>
      <Group title="codex" note="直接使用本机 codex 的官方登录，DevPulse 不读取也不保存凭据。">
        <Row label="状态" desc={!probing && probe && !ok ? probe.error ?? (probe.found ? "在终端执行 codex login 后重新检测" : "执行 npm i -g @openai/codex 安装后重新检测") : undefined}>
          {probing ? "检测中…" : probe && <><span className={"dot " + (ok ? "dot-ok" : "dot-w")} />{ok ? "可用" : probe.found ? "未登录或不可用" : "未安装"}</>}
          <button className="btn small" disabled={probing} onClick={run}>重新检测</button>
        </Row>
        {probe?.found && <>
          <Row label="账号">{probe.account_type === "chatgpt" ? "ChatGPT" : probe.account_type ?? "—"} {probe.plan_type ?? ""}</Row>
          <Row label="版本">{probe.version?.replace("codex-cli ", "") ?? "—"}</Row>
          <Row label="位置"><code className="clip" title={probe.binary_path ?? ""}>{probe.binary_path ?? "—"}</code></Row>
        </>}
      </Group>
      <Group title="权限" note="对之后的新会话生效。">
        <div role="radiogroup" aria-label="权限">
          {([
            ["supervised", "严格监督", "每条命令和每次改动都先问你"],
            ["auto", "自动", "工作区内自动执行，联网或写到工作区外时先问你"],
            ["full_access", "完全放开", "不询问也不隔离，只在可信环境使用"],
          ] as const).map(([v, label, desc]) => (
            <label key={v} className="fr pick">
              <div className="fr-t">{label}<small>{desc}</small></div>
              <input type="radio" name="mode" checked={s.mode === v} onChange={() => save({ ...s, mode: v })} />
            </label>
          ))}
        </div>
      </Group>
      <Group title="模型">
        <Row label="模型与推理强度" desc="列表来自 codex，也可以在输入框旁随时切换"><ModelPicker value={s} onChange={(v) => save({ ...s, ...v })} /></Row>
      </Group>
    </>
  );
}

function Prompt({ s, setS, save }: Edit) {
  const [text, setText] = useState("");
  const [show, setShow] = useState(false);
  useEffect(() => { api.basePrompt().then(setText).catch(() => {}); }, []);
  return (
    <>
      <Group title="知识库">
        <label className="fr">
          <div className="fr-t">派活时附带相关条目<small>按任务描述从项目 docs/ 挑选最多 4 篇，随消息发给 codex</small></div>
          <input type="checkbox" className="switch" checked={!s.knowledge_off} onChange={(e) => save({ ...s, knowledge_off: !e.target.checked })} />
        </label>
      </Group>
      <Group title="规范" note="项目自己的 AGENTS.md 由 codex 自动读取，优先于这里的内容。">
        <Row label="内置规范" desc="Git、文档与工作方式，每次派活自动带上"><button className="btn small" aria-expanded={show} onClick={() => setShow(!show)}>{show ? "收起" : "查看"}</button></Row>
        {show && <pre className="out fr-pre">{text}</pre>}
        <Row stack label="补充规范" desc="接在内置规范之后">
          <textarea className="input" aria-label="补充规范" rows={5} value={s.extra_instructions ?? ""} onChange={(e) => setS({ ...s, extra_instructions: e.target.value || null })} onBlur={() => save(s)} placeholder="例如：接口变更要同步 docs/contracts；测试用 pnpm test" />
        </Row>
      </Group>
    </>
  );
}

function Projects() {
  const projects = useStore((s) => s.projects);
  return (
    <Group note="移除只取消登记，不会删除任何文件。">
      {projects.map((p) => (
        <Row key={p.id} label={p.name} desc={<span className="clip" title={p.remote_url ?? undefined}>{p.local_path ?? "本机没有检出"}</span>}>
          <button className="link danger" onClick={async () => {
            if (await confirmDialog(`移除项目 ${p.name}`, <p>只从 DevPulse 移除登记，不删除任何文件。</p>, { danger: true, okText: "移除" })) {
              try { await api.removeProject(p.id); await actions.refreshProjects(); } catch (e) { toastError(e); }
            }
          }}>移除</button>
        </Row>
      ))}
      <Row label={projects.length ? "添加项目" : "还没有项目"} desc="选择本机的 git 仓库目录"><button className="btn small" onClick={addProjectFlow}>选择目录…</button></Row>
    </Group>
  );
}

function About() {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [cfg, setCfg] = useState<UpdateConfig | null>(null);
  const [repoInput, setRepoInput] = useState("");
  const [savingRepo, setSavingRepo] = useState(false);
  const [showNotes, setShowNotes] = useState(false);

  const check = useStore((s) => s.updateCheck);
  const checking = useStore((s) => s.updateChecking);
  const checkErr = useStore((s) => s.updateError);
  const installing = useStore((s) => s.updateInstalling);
  const progress = useStore((s) => s.updateProgress);

  useEffect(() => {
    api.appInfo().then(setInfo).catch(toastError);
    api.updateConfig().then((c) => {
      setCfg(c);
      setRepoInput(c.repo);
    }).catch(toastError);
  }, []);

  const saveConfig = async (nextRepo: string, nextPre?: boolean) => {
    setSavingRepo(true);
    try {
      const updated = await api.updateSaveConfig({
        repo: nextRepo,
        include_prerelease: nextPre ?? cfg?.include_prerelease,
      });
      setCfg(updated);
      setRepoInput(updated.repo);
      toast("更新源已保存", updated.repo, "success");
      await actions.checkUpdate(false);
    } catch (e) {
      toastError(e, "保存更新源失败");
    } finally {
      setSavingRepo(false);
    }
  };

  const latest = check?.latest ?? null;
  const pct = progress?.percent != null ? Math.round(progress.percent) : null;
  const versionLabel = info
    ? `DevPulse ${info.version}${info.build_tag ? ` (${info.build_tag})` : info.build_commit ? ` (${info.build_commit})` : ""}`
    : "—";

  const statusText = checking
    ? "正在检查 GitHub Release…"
    : checkErr
      ? <span className="bad">{checkErr}</span>
      : !check
        ? "尚未检查"
        : check.has_update && latest
          ? <><span className="dot dot-w" />发现新版本 {latest.tag_name}</>
          : <><span className="dot dot-ok" />已是最新版本</>;

  const statusDesc = check
    ? `上次检查：${timeAgo(check.checked_at)} · 仓库 ${check.repo}`
    : cfg
      ? `将从 GitHub Release（${cfg.repo}）检查更新`
      : undefined;

  const repoDirty = cfg != null && repoInput.trim() !== cfg.repo;
  const isCustomRepo = cfg != null && cfg.repo !== cfg.default_repo;

  return (
    <>
      <Group title="版本与更新">
        <Row label="当前版本" desc={statusDesc}>
          <span>{versionLabel}</span>
          <button className="btn small" disabled={checking || installing} onClick={() => actions.checkUpdate(false)}>
            {checking ? <><span className="spin" />检查中…</> : "检查更新"}
          </button>
        </Row>
        <Row label="更新状态">
          {statusText}
        </Row>
        {check?.has_update && latest && (
          <div className="fr stack update-card">
            <div className="update-card-h">
              <div className="update-line">
                <strong>{latest.name || latest.tag_name}</strong>
                <span className="pill">{latest.tag_name}</span>
                {latest.prerelease && <span className="pill s-attention">预发布</span>}
              </div>
              <div className="update-actions">
                {latest.asset ? (
                  <button className="btn small primary" disabled={installing} onClick={() => actions.installUpdate()}>
                    {installing ? "更新中…" : "一键下载并安装更新"}
                  </button>
                ) : (
                  <button className="btn small primary" onClick={() => openUrl(latest.html_url).catch(toastError)}>
                    <Icon name="external" size={14} />前往发布页下载
                  </button>
                )}
                <button className="btn small" onClick={() => setShowNotes((v) => !v)}>
                  {showNotes ? "收起说明" : "更新说明"}
                </button>
                <button className="link" onClick={() => openUrl(latest.html_url).catch(toastError)}>
                  GitHub Release
                </button>
              </div>
            </div>
            <small className="muted">
              {latest.asset
                ? `匹配安装包：${latest.asset.name}（${formatBytes(latest.asset.size)}${latest.asset.sha256 ? " · 自动校验 SHA-256" : ""}）`
                : "该版本暂未附带当前系统架构的安装包，请点击“前往发布页下载”。"}
            </small>
            {installing && progress && (
              <div className="update-prog-wrap">
                <div className="update-prog">
                  <i style={{ width: `${pct ?? 18}%` }} />
                </div>
                <small className="muted">
                  {progress.message}
                  {pct != null ? ` ${pct}%` : ""}
                  {progress.total ? `（${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)}）` : ""}
                </small>
              </div>
            )}
            {showNotes && (
              <div className="update-notes compact">
                <Markdown text={latest.body?.trim() || "该版本未提供文字更新说明。"} />
              </div>
            )}
          </div>
        )}
      </Group>

      <Group title="更新源" note={`默认仓库为 ${cfg?.default_repo ?? "PengRunhAn/devpulse"}，支持填写 owner/repo 或 GitHub 仓库链接。`}>
        <Row stack label="GitHub Release 仓库">
          <div className="update-repo-row">
            <input
              className="input"
              aria-label="GitHub Release 仓库"
              value={repoInput}
              placeholder={cfg?.default_repo ?? "PengRunhAn/devpulse"}
              onChange={(e) => setRepoInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !savingRepo && repoDirty) saveConfig(repoInput);
              }}
            />
            <button className="btn small primary" disabled={savingRepo || !repoDirty} onClick={() => saveConfig(repoInput)}>
              {savingRepo ? "保存中…" : "保存"}
            </button>
            {isCustomRepo && (
              <button className="btn small" disabled={savingRepo} onClick={() => saveConfig(cfg.default_repo)}>
                恢复默认
              </button>
            )}
          </div>
        </Row>
        <label className="fr">
          <div className="fr-t">
            接收预发布版本（Pre-release）
            <small>当前 v2-rust 测试包以预发布形式发布，关闭后仅检查正式版</small>
          </div>
          <input
            type="checkbox"
            className="switch"
            disabled={savingRepo || !cfg}
            checked={cfg?.include_prerelease ?? true}
            onChange={(e) => cfg && saveConfig(cfg.repo, e.target.checked)}
          />
        </label>
      </Group>

      <Group title="本机信息" note="数据保存在本机。连接团队中心后只同步任务状态摘要，代码与会话内容留在执行设备上。">
        <Row label="数据目录"><code className="clip" title={info?.data_dir}>{info?.data_dir ?? "—"}</code></Row>
        <Row label="设备 ID"><code className="clip" title={info?.device_id}>{info?.device_id ?? "—"}</code></Row>
      </Group>
    </>
  );
}
