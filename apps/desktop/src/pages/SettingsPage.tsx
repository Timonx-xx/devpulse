import { useEffect, useRef, useState, type ReactNode } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, formatBytes, timeAgo, type AppInfo, type CloseBehavior, type EngineSettings, type MigrationReport, type StorageInfo, type UpdateConfig } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { setTheme, useTheme, type ThemePref } from "../theme";
import { Group, Row } from "../components/Form";
import { Icon, type IconName } from "../components/Icon";
import { Markdown } from "../components/Markdown";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { Toolbar } from "../components/Toolbar";
import { AgentsSection } from "./AgentsSection";
import { addProjectFlow } from "./NewTaskPage";
import { FeishuDocsSettings, FeishuSection } from "./FeishuSection";
import { PdsSection } from "./PdsSection";
import { SyncSection } from "./SyncSection";

type Pane = "general" | "engine" | "prompt" | "projects" | "storage" | "feishu" | "feishu_docs" | "pds" | "sync" | "about";
const PANES: [Pane, string, IconName][] = [
  ["general", "外观与常规", "overview"],
  ["engine", "Agent", "spark"],
  ["prompt", "规范与知识库", "book"],
  ["projects", "项目", "folder"],
  ["storage", "数据目录", "archive"],
  ["feishu", "飞书绑定", "link"],
  ["feishu_docs", "飞书文档", "file"],
  ["pds", "PDS MCP", "tool"],
  ["sync", "多设备同步", "device"],
  ["about", "关于", "alert"],
];
let lastPane: Pane = "general";

export function SettingsPage({ initial }: { initial?: string }) {
  const [pane, setPane] = useState<Pane>(() => (PANES.some((p) => p[0] === initial) ? (initial as Pane) : lastPane));
  const [s, setS] = useState<EngineSettings | null>(null);
  const hasUpdate = useStore((st) => Boolean(st.updateCheck?.has_update));
  const hasAgentUpdate = useStore((st) => Object.values(st.agentVersions).some((v) => v.has_update));
  const saved = useRef("");
  useEffect(() => {
    api.getSettings().then((v) => { saved.current = JSON.stringify(v); setS(v); }).catch(toastError);
  }, []);
  /** 只在内容真的变化时写入。 */
  const save = async (next: EngineSettings) => {
    setS(next);
    const key = JSON.stringify(next);
    if (key === saved.current) return;
    try { await actions.saveSettings(next); saved.current = key; toast("已保存", "配置已更新并生效", "success"); } catch (e) { toastError(e); }
  };
  const view: Record<Pane, ReactNode> = {
    general: <Look />,
    engine: s && <AgentsSection s={s} save={save} />,
    prompt: s && <Prompt s={s} setS={setS} save={save} />,
    projects: <Projects />,
    storage: <Storage />,
    feishu: <FeishuSection />,
    feishu_docs: <FeishuDocsSettings />,
    pds: <PdsSection />,
    sync: <SyncSection />,
    about: <About onOpenStorage={() => { lastPane = "storage"; setPane("storage"); }} />,
  };
  return (
    <div className="page">
      <Toolbar title="设置" />
      <div className="set">
        <nav className="set-nav" aria-label="设置分类">
          {PANES.map(([k, label, icon]) => (
            <button key={k} className={"nav" + (pane === k ? " sel" : "")} aria-current={pane === k ? "page" : undefined} onClick={() => { lastPane = k; setPane(k); }}><Icon name={icon} /><span className="nav-l">{label}</span>{((k === "about" && hasUpdate) || (k === "engine" && hasAgentUpdate)) && <span className="dot dot-w" />}</button>
          ))}
        </nav>
        <div className="set-body" key={pane}><div className="set-form"><h2>{PANES.find((p) => p[0] === pane)![1]}</h2>{view[pane]}</div></div>
      </div>
    </div>
  );
}

const CLOSE_BEHAVIOR_OPTIONS: { value: CloseBehavior; label: string; hint: string }[] = [
  { value: "ask", label: "每次询问（默认首次询问）", hint: "点击右上角关闭按钮时弹窗选择" },
  { value: "minimize", label: "最小化到系统托盘", hint: "隐藏到托盘，后台继续执行任务并接收通知" },
  { value: "quit", label: "直接退出程序", hint: "关闭主窗口时立即停止后台服务并退出" },
];

function Look() {
  const theme = useTheme();
  const [closeBehavior, setCloseBehavior] = useState<CloseBehavior>("ask");
  const [savingClose, setSavingClose] = useState(false);

  useEffect(() => {
    api.getCloseBehavior().then(setCloseBehavior).catch(() => {});
    const onChanged = (ev: Event) => {
      const val = (ev as CustomEvent<CloseBehavior>).detail;
      if (val === "ask" || val === "minimize" || val === "quit") setCloseBehavior(val);
    };
    window.addEventListener("dp-close-behavior-changed", onChanged);
    return () => window.removeEventListener("dp-close-behavior-changed", onChanged);
  }, []);

  const updateCloseBehavior = async (next: string) => {
    const val = next as CloseBehavior;
    setCloseBehavior(val);
    setSavingClose(true);
    try {
      const saved = await api.setCloseBehavior(val);
      setCloseBehavior(saved);
      toast("已保存", "关闭主窗口行为已更新", "success");
    } catch (e) {
      toastError(e, "保存关闭行为失败");
      api.getCloseBehavior().then(setCloseBehavior).catch(() => {});
    } finally {
      setSavingClose(false);
    }
  };

  return (
    <>
      <Group title="主题" note="选“跟随系统”时，会随系统的深浅色自动切换。">
        <div className="looks" role="radiogroup" aria-label="主题">
          {([["system", "跟随系统"], ["light", "浅色"], ["dark", "深色"]] as [ThemePref, string][]).map(([v, label]) => (
            <button key={v} role="radio" aria-checked={theme === v} className={"look" + (theme === v ? " on" : "")} onClick={() => setTheme(v)}>
              <span className={"look-s " + v} aria-hidden="true">{(v === "system" ? ["light", "dark"] : [v]).map((t) => <span key={t} className={"look-w " + t}><i /><u /><u /><b /></span>)}</span>
              {label}
            </button>
          ))}
        </div>
      </Group>
      <Group
        title="关闭主窗口"
        note="选择“最小化到系统托盘”后，任务执行、团队实时通知与飞书长连接会在后台保持运行；点击系统托盘图标或右键菜单可随时恢复窗口或彻底退出。"
      >
        <Row label="点击右上角关闭按钮时" desc={savingClose ? "正在保存…" : "可随时在此切换默认关闭动作"}>
          <Select
            label="关闭主窗口行为"
            value={closeBehavior}
            onChange={updateCloseBehavior}
            options={CLOSE_BEHAVIOR_OPTIONS}
          />
        </Row>
      </Group>
    </>
  );
}

interface Edit { s: EngineSettings; setS: (s: EngineSettings) => void; save: (s: EngineSettings) => void }

function Prompt({ s, setS, save }: Edit) {
  const [text, setText] = useState("");
  const [show, setShow] = useState(false);
  useEffect(() => { api.basePrompt().then(setText).catch(() => {}); }, []);
  return (
    <>
      <Group title="知识库" note="支持自动发现项目根 docs/、根 .ai/ 与子项目 .ai/；不会覆盖已有文件。">
        <label className="fr">
          <div className="fr-t">派活时附带相关条目<small>AGENT_RULES 与 SOP 高权重注入，变更流水降权，历史快照仅检索不注入（最多 6 篇）</small></div>
          <input type="checkbox" className="switch" checked={!s.knowledge_off} onChange={(e) => save({ ...s, knowledge_off: !e.target.checked })} />
        </label>
        <label className="fr">
          <div className="fr-t">新项目或无目录时自动创建 .ai 与 docs 骨架<small>开启后，添加项目或打开缺少 .ai/、docs/ 的项目时自动补齐规则入口（AGENT_RULES.md）、SOP 模板与文档骨架</small></div>
          <input type="checkbox" className="switch" checked={!!s.auto_scaffold_kb} onChange={(e) => save({ ...s, auto_scaffold_kb: e.target.checked })} />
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
  const spaces = useStore((s) => s.spaces);
  const spaceName = (sid: string) => spaces.find((x) => x.id === sid)?.name;
  const teamProjects = projects.filter((p) => !!p.hub_project_id);
  const localProjects = projects.filter((p) => !p.hub_project_id);

  const bindCheckout = async (id: string, name: string) => {
    const dir = await open({ directory: true, multiple: false, title: `为「${name}」绑定本地代码目录（开发可选）` });
    if (!dir || Array.isArray(dir)) return;
    try {
      await api.bindProjectPath(id, dir);
      await actions.refreshProjects();
      toast("已绑定本地代码目录", `${name} → ${dir}`, "success");
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  const unbindCheckout = async (id: string, name: string) => {
    const ok = await confirmDialog(
      `解绑「${name}」的本地代码目录`,
      <p>仅解除本机目录映射，不会删除本地文件、中心团队项目或历史任务；解绑后恢复免仓库模式。</p>,
      { okText: "解绑本地目录" },
    );
    if (!ok) return;
    try {
      await api.unbindProjectPath(id);
      await actions.refreshProjects();
      toast("已切回免仓库模式", name, "info");
    } catch (e) {
      toastError(e, "解绑目录失败");
    }
  };

  return (
    <>
      {teamProjects.length > 0 && (
        <Group
          title="团队项目（来自团队中心 · 免仓库可用）"
          note="非开发成员无需绑定本地 Git 仓库，直接选项目即可提单、看认领池与查共享知识库；开发人员可按需绑定本地代码目录。"
        >
          {teamProjects.map((p) => (
            <Row
              key={p.id}
              label={`${p.name}${spaceName(p.space_id) ? ` · ${spaceName(p.space_id)}` : ""}`}
              desc={
                <span className="clip" title={p.local_path ?? p.remote_url ?? undefined}>
                  {p.local_path ? `已绑本地代码（开发模式）：${p.local_path}` : "免仓库模式（未绑定本地代码目录）"}
                </span>
              }
            >
              <button className="btn small" onClick={() => bindCheckout(p.id, p.name)}>
                {p.local_path ? "改绑本地目录…" : "绑定本地目录（开发可选）…"}
              </button>
              {p.local_path && (
                <button className="link" onClick={() => unbindCheckout(p.id, p.name)}>解绑</button>
              )}
            </Row>
          ))}
        </Group>
      )}
      <Group title={teamProjects.length ? "个人空间本地项目" : undefined} note="移除只取消登记，不会删除任何文件。">
        {localProjects.map((p) => (
          <Row key={p.id} label={p.name} desc={<span className="clip" title={p.remote_url ?? undefined}>{p.local_path ?? "本机没有检出"}</span>}>
            <button className="link danger" onClick={async () => {
              if (await confirmDialog(`移除项目 ${p.name}`, <p>只从 DevPulse 移除登记，不删除任何文件。</p>, { danger: true, okText: "移除" })) {
                try { await api.removeProject(p.id); await actions.refreshProjects(); } catch (e) { toastError(e); }
              }
            }}>移除</button>
          </Row>
        ))}
        <Row label={localProjects.length ? "添加本地仓库项目" : "还没有本地项目"} desc="选择本机的 git 仓库目录（用于个人空间）"><button className="btn small" onClick={addProjectFlow}>选择目录…</button></Row>
      </Group>
    </>
  );
}

function Storage() {
  const [info, setInfo] = useState<StorageInfo | null>(null);
  const [target, setTarget] = useState("");
  const [migrateExisting, setMigrateExisting] = useState(true);
  const [cleanupOld, setCleanupOld] = useState(false);
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<MigrationReport | null>(null);

  const load = () => api.storageInfo().then(setInfo).catch(toastError);
  useEffect(() => { load(); }, []);

  const chooseDir = async () => {
    const dir = await open({ directory: true, multiple: false, title: "选择新的数据保存目录" });
    if (dir && !Array.isArray(dir)) setTarget(dir);
  };

  const apply = async () => {
    const dest = target.trim();
    if (!dest || !info || busy) return;
    const ok = await confirmDialog(
      migrateExisting ? "确认迁移数据目录？" : "确认切换数据目录？",
      <div>
        <p>目标位置：<code>{dest}</code></p>
        <p className="muted small">
          {migrateExisting
            ? `将安全备份本地 SQLite 数据库、隔离工作区、附件与加密凭据库到新目录并校验完整性${cleanupOld ? "；校验通过后清理原目录中的 DevPulse 数据" : "；原目录文件将保留作为备份"}。`
            : "不搬移现有数据，直接切换到目标目录的本地库（如不存在将初始化新库）。"}
        </p>
      </div>,
      { okText: migrateExisting ? "开始迁移" : "切换目录" },
    );
    if (!ok) return;
    setBusy(true);
    try {
      const r = await api.storageMigrate(dest, migrateExisting, migrateExisting && cleanupOld);
      setReport(r);
      setTarget("");
      await load();
      await actions.refresh();
      window.dispatchEvent(new CustomEvent("dp-storage-changed"));
      toast(
        r.migrated ? "数据目录已迁移并生效" : "已切换数据目录",
        r.migrated ? `共迁移 ${r.copied_files} 个文件（${formatBytes(r.copied_bytes)}）` : r.new_dir,
        "success",
      );
    } catch (e) {
      toastError(e, "数据目录操作失败");
    } finally {
      setBusy(false);
    }
  };

  const sourceLabel = !info ? "—" : info.from_env ? "环境变量（DEVPULSE_DATA_DIR）" : info.configured_dir ? "自定义目录" : "默认目录";

  return (
    <>
      {info?.on_c_drive && (
        <div className="banner warn set-banner">
          <Icon name="alert" />
          <span className="banner-t">
            <b>当前数据目录位于 Windows C 盘</b>：隔离工作区（worktrees）、附件与本地数据库会持续占用系统盘空间，建议迁移到其他磁盘
            {info.suggested_dir ? <>（推荐 <code>{info.suggested_dir}</code>）</> : ""}。
          </span>
          {info.suggested_dir && !info.from_env && (
            <button className="btn small primary" onClick={() => setTarget(info.suggested_dir!)}>填入推荐目录</button>
          )}
        </div>
      )}
      {info?.from_env && (
        <div className="banner set-banner">
          <Icon name="alert" />
          <span className="banner-t">当前由环境变量 <code>DEVPULSE_DATA_DIR</code> 指定保存位置，如需在设置页切换，请先移除该环境变量并重启应用。</span>
        </div>
      )}
      <Group title="当前保存位置" note="本地数据库、隔离工作区、任务附件与加密凭据保险箱均存放在数据目录内；代码仓库主检出不受影响。">
        <Row label="生效目录"><code className="clip" title={info?.data_dir}>{info?.data_dir ?? "—"}</code></Row>
        <Row label="配置来源"><span className="pill">{sourceLabel}</span></Row>
        {info && (
          <Row label="空间占用" desc={`数据库 ${formatBytes(info.usage.db_bytes)} · 工作区 ${formatBytes(info.usage.worktrees_bytes)} · 附件 ${formatBytes(info.usage.attachments_bytes)} · 其余 ${formatBytes(info.usage.other_bytes)}`}>
            <b>{formatBytes(info.usage.total_bytes)}</b>
            <span className="muted small">（{info.usage.total_files} 个文件）</span>
          </Row>
        )}
      </Group>

      <Group title="修改与迁移" note="迁移前会校验无正在运行的任务，使用 SQLite VACUUM INTO 一致备份并自动修正库内路径与 git worktree 关联。">
        <Row stack label="新数据目录" desc={info?.on_c_drive ? "建议选择 D 盘等非系统盘路径" : "可选择空目录（迁移现有数据）或已有的 DevPulse 数据目录（仅切换）"}>
          <div className="row gap">
            <input
              className="input"
              style={{ flex: 1 }}
              disabled={busy || !!info?.from_env}
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder={info?.suggested_dir ?? "输入或选择绝对路径"}
            />
            <button className="btn" disabled={busy || !!info?.from_env} onClick={chooseDir}>选择目录…</button>
          </div>
        </Row>
        <label className="fr">
          <div className="fr-t">迁移现有数据到新目录<small>拷贝数据库、工作区、附件与飞书加密凭据并自动修正路径；取消勾选则仅切换目录</small></div>
          <input type="checkbox" className="switch" disabled={busy || !!info?.from_env} checked={migrateExisting} onChange={(e) => setMigrateExisting(e.target.checked)} />
        </label>
        {migrateExisting && (
          <label className="fr">
            <div className="fr-t">迁移校验通过后清理原目录<small>仅删除原目录中 DevPulse 自身的库与缓存，绝不删除目录内其他无关文件</small></div>
            <input type="checkbox" className="switch" disabled={busy || !!info?.from_env} checked={cleanupOld} onChange={(e) => setCleanupOld(e.target.checked)} />
          </label>
        )}
        <Row label="执行" desc={info?.configured_dir && info.default_dir !== info.data_dir ? `默认目录：${info.default_dir}` : undefined}>
          {info?.configured_dir && !info.from_env && (
            <button className="btn small" disabled={busy} onClick={() => setTarget(info.default_dir)}>填入默认目录</button>
          )}
          <button className="btn primary" disabled={busy || !!info?.from_env || !target.trim()} onClick={apply}>
            {busy ? "正在处理…" : migrateExisting ? "迁移并切换" : "切换目录"}
          </button>
        </Row>
      </Group>

      {report && (
        <Group title="最近一次迁移结果">
          <Row label="新目录"><code className="clip" title={report.new_dir}>{report.new_dir}</code></Row>
          <Row label="迁移明细">
            {report.migrated
              ? `复制 ${report.copied_files} 个文件（${formatBytes(report.copied_bytes)}），修正 ${report.rewritten_sessions} 个会话路径${report.repaired_worktrees ? `，修复 ${report.repaired_worktrees} 个 worktree` : ""}${report.cleaned_old ? "，已清理原目录" : "，原目录已保留备份"}`
              : "已直接切换到目标目录"}
          </Row>
          {report.warnings.length > 0 && (
            <Row stack label="提示">
              <pre className="out fr-pre">{report.warnings.join("\n")}</pre>
            </Row>
          )}
        </Group>
      )}
    </>
  );
}

function About({ onOpenStorage }: { onOpenStorage: () => void }) {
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
                {latest.asset && !latest.asset.sha256 && <span className="pill s-attention">未提供 SHA-256 校验值</span>}
              </div>
              <div className="update-actions">
                {latest.asset ? (
                  <button
                    className="btn small primary"
                    disabled={installing}
                    onClick={async () => {
                      if (!latest.asset) return;
                      if (!latest.asset.sha256) {
                        const ok = await confirmDialog(
                          "未提供 SHA-256 校验值",
                          <p>
                            该安装包（<code>{latest.asset.name}</code>）未提供 SHA-256 校验值，无法自动校验下载文件完整性。请确认信任该发布源后再继续安装。
                          </p>,
                          { danger: true, okText: "确认并继续安装" },
                        );
                        if (!ok) return;
                        actions.installUpdate(true);
                        return;
                      }
                      actions.installUpdate(false);
                    }}
                  >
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
                ? `匹配安装包：${latest.asset.name}（${formatBytes(latest.asset.size)}${latest.asset.sha256 ? " · 自动校验 SHA-256" : " · 未提供 SHA-256 校验值"}）`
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

      <Group title="更新源" note={`默认仓库为 ${cfg?.default_repo ?? "Timonx-xx/devpulse"}，支持填写 owner/repo 或 GitHub 仓库链接。`}>
        <Row stack label="GitHub Release 仓库">
          <div className="update-repo-row">
            <input
              className="input"
              aria-label="GitHub Release 仓库"
              value={repoInput}
              placeholder={cfg?.default_repo ?? "Timonx-xx/devpulse"}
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
        <Row label="数据目录">
          <code className="clip" title={info?.data_dir}>{info?.data_dir ?? "—"}</code>
          <button className="btn small" onClick={onOpenStorage}>更改/迁移…</button>
        </Row>
        <Row label="设备 ID"><code className="clip" title={info?.device_id}>{info?.device_id ?? "—"}</code></Row>
      </Group>
    </>
  );
}
