import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api, timeAgo,
  type BotStatusSnapshot, type FeishuAppLink, type FeishuBinding, type FeishuBotConfigView, type FeishuMergeDocCheck, type ProjectView,
} from "../api";
import { actions, toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
import { useFeishuDiag } from "../components/FeishuDiagPanel";
import { FeishuGapCard } from "../components/FeishuGapCard";
import { PairCodeView } from "../components/FeishuPairPanel";
import { FeishuManualKeys, FeishuQrStep } from "../components/FeishuQrStep";
import { FeishuMore, FeishuSteadyCard, type HealthRow } from "../components/FeishuSteadyCard";
import { FeishuWizard, Whisper, type WizardStep } from "../components/FeishuWizard";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { RawReason } from "../components/RawReason";
import { Select } from "../components/Select";
import { FEISHU_CONNECTING_TEXT, botProblemText, botRawReasons, feishuConsoleVersionUrl, friendlyDoc } from "../feishuText";
import { copyFeishuText, useFeishuFlow, useLivePoll } from "../feishuFlow";
import { useFeishuPing } from "../feishuPing";
import { groupProjects, projectOptions } from "../projects";
import { PersonalDocsAdvanced } from "./PersonalDocsAdvanced";

/** 已保存的默认项目可能是个人侧登记，保持其 ID 不变，避免静默切换任务所属空间。 */
function botProjectOptions(projects: ProjectView[], saved: string) {
  return projectOptions(groupProjects(projects).map((g) => ({ ...g, id: g.members.find((m) => m.id === saved)?.id ?? g.id })));
}

/** 个人独立飞书：没绑好时是 2 步向导，绑好后是健康总览；聊天与读文档共用一个机器人。 */
export function FeishuBotSection({ onJoinTeam }: { onJoinTeam?: () => void }) {
  const [cfg, setCfg] = useState<FeishuBotConfigView | null>(null);
  const [link, setLink] = useState<FeishuAppLink | null>(null);
  const [docs, setDocs] = useState<FeishuBinding[]>([]);
  const [projects, setProjects] = useState<ProjectView[]>([]);
  const [flow, setFlow] = useFeishuFlow("personal");
  const [replacing, setReplacing] = useState(false);
  const [showGroup, setShowGroup] = useState(false);
  const [showReuse, setShowReuse] = useState(false);
  const [busy, setBusy] = useState(false);
  // 用口令认主人时，机器人收到并回复了消息，本身就证明收发正常
  const [pairedHere, setPairedHere] = useState(false);

  const load = async () => {
    try {
      const [c, l, b] = await Promise.all([api.feishuBotConfig(), api.feishuAppLink(), api.feishuListBindings(null)]);
      setCfg(c);
      setLink(l);
      setDocs(b);
    } catch (e) {
      toastError(e, "读取飞书设置失败");
    }
  };
  useEffect(() => {
    load();
    api.listProjects().then((ps) => setProjects(ps.filter((p) => !!p.local_path))).catch(() => {});
    const un = listen<BotStatusSnapshot>("dp-feishu-bot-status", (ev) => setCfg((prev) => (prev ? { ...prev, status: ev.payload } : prev)));
    return () => { un.then((f) => f()); };
  }, []);

  const bound = Boolean(cfg?.app_id && cfg.has_app_secret);
  const owner = Boolean(cfg?.owner_open_id);
  const online = cfg?.status.state === "connected";
  const ping = useFeishuPing({ scope: "personal", active: bound && owner, asAdmin: true });
  const wizard = flow === "active" || (flow === null && (!bound || !owner));
  const diag = useFeishuDiag({ scope: "personal", connected: online, enabled: bound && owner && !wizard });
  // 接通、认主人都由后台状态推进，不需要手动刷新
  useLivePoll(async () => setCfg(await api.feishuBotConfig()), wizard && bound && (!online || !owner), 2000);

  // 已建好机器人但没认出主人时进入向导，认出后仍要走到完成页
  const resumed = Boolean(cfg) && wizard && bound && flow === null;
  useEffect(() => { if (resumed) setFlow("active"); }, [resumed]);

  if (!cfg || !link) return null;

  const run = async (job: () => Promise<FeishuBotConfigView | void>, done?: string) => {
    setBusy(true);
    try {
      const next = await job();
      if (next) setCfg(next);
      if (done) toast(done, undefined, "success");
      return true;
    } catch (e) {
      toastError(e, "操作没有成功");
      return false;
    } finally {
      setBusy(false);
    }
  };
  const reconnect = () => run(async () => {
    const st = await api.feishuBotReconnect();
    setCfg((prev) => (prev ? { ...prev, status: st } : prev));
  });
  const newPair = () => run(async () => {
    const p = await api.feishuBotPairingCode();
    setPairedHere(true);
    setCfg((prev) => (prev ? { ...prev, pairing: p } : prev));
  });
  const adopt = async () => { setReplacing(false); setFlow("active"); await load(); };

  const botName = cfg.status.bot_name?.trim() || "个人机器人";
  const consoleUrl = feishuConsoleVersionUrl(cfg.brand, cfg.app_id);
  const scopesJson = cfg.manual_guide.scopes_import_json;
  const problem = botProblemText(cfg.status);

  const manual = (
    <FeishuManualKeys
      scopesJson={scopesJson}
      onSave={async (app_id, app_secret) => {
        if (await run(() => api.feishuBotSaveConfig({ app_id, app_secret, enabled: true }))) await adopt();
      }}
    />
  );
  const qr = (
    <FeishuQrStep
      defaultName="DevPulse 个人派活助手"
      replace={replacing}
      denied={<>{onJoinTeam && <button type="button" className="btn small" onClick={onJoinTeam}>我其实是要加入团队</button>}{manual}</>}
      begin={(brand, name) => api.feishuBotQrBegin({ brand, name })}
      poll={(id) => api.feishuBotQrPoll(id)}
      cancel={() => api.feishuBotQrCancel()}
      onDone={() => void adopt()}
    />
  );

  // 只有文档应用的老用户：先问要不要直接复用，不逼着重新扫码
  const docOnly = link.state === "doc_only";
  if (docOnly && !replacing && (flow === null || flow === "later") && (!link.reuse_dismissed || showReuse)) {
    return (
      <section className="fw" data-testid="feishu-reuse">
        <h4>检测到已有飞书应用（尾号 {link.doc_app_tail}）</h4>
        <p className="fw-lead">可以直接用它接收飞书消息派活，现有的文档同步不受影响。</p>
        <div className="fw-acts">
          <button
            type="button"
            className="btn small primary"
            disabled={busy}
            onClick={async () => { if (await run(() => api.feishuBotSaveConfig({ reuse_doc_app: true, enabled: true }))) await adopt(); }}
          >
            一键复用，开启消息派活
          </button>
          <button
            type="button"
            className="btn small"
            disabled={busy}
            onClick={() => run(async () => { setLink(await api.feishuDismissReuse()); setShowReuse(false); })}
          >
            暂不开启消息派活
          </button>
          <button type="button" className="link small" onClick={() => setReplacing(true)}>另外扫码创建一个</button>
        </div>
      </section>
    );
  }

  const more = (
    <FeishuMore label="高级设置">
      {bound && (
        <BotAdvanced
          cfg={cfg}
          projects={projects}
          busy={busy}
          run={run}
          onReplace={() => setReplacing(true)}
          onRemove={async () => {
            if (!(await confirmDialog("移除个人机器人", <p>移除后将停止接收飞书消息；已关联的文档仍可继续同步。</p>, { okText: "移除", danger: true }))) return;
            if (await run(() => api.feishuBotSaveConfig({ clear_secret: true, enabled: false }), "已移除个人机器人")) { setFlow(null); await load(); }
          }}
        />
      )}
      {link.can_rollback && (
        <Row label="恢复原来的文档应用" desc="合并后发现读不到文档时使用">
          <button
            type="button"
            className="btn small"
            disabled={busy}
            onClick={() => run(async () => { setLink(await api.feishuMergeRollback()); await load(); }, "已恢复原来的文档应用")}
          >
            一键回退
          </button>
        </Row>
      )}
      <PersonalDocsAdvanced onChanged={load} />
    </FeishuMore>
  );

  if (docOnly && flow !== "active" && !replacing) {
    return (
      <>
        <Group title="飞书文档">
          <Row label="文档同步" desc={`已关联 ${docs.length} 篇，按设定频率自动同步`}>
            <button type="button" className="btn small" onClick={() => actions.go({ kind: "feishu" })}>管理表格 →</button>
          </Row>
          <Row label="在飞书里派活" desc="给机器人发一句话，就能让本机 AI 干活">
            <button type="button" className="btn small" onClick={() => setShowReuse(true)}>开启</button>
          </Row>
        </Group>
        {more}
      </>
    );
  }

  if (replacing && bound) {
    return (
      <section className="fw">
        <h4>换一个新机器人</h4>
        <p className="fw-lead">扫码完成后原机器人停止收消息；已关联的文档会继续用原机器人读取，直到你合并。</p>
        {qr}
        <button type="button" className="link small" onClick={() => setReplacing(false)}>取消更换</button>
      </section>
    );
  }

  const steps: WizardStep[] = [
    {
      key: "scan",
      title: "扫码建机器人",
      goal: "用手机飞书扫一下，生成只听你指挥的机器人",
      done: bound && online,
      result: `已接通「${botName}」${cfg.owner_name ? ` · 绑定：${cfg.owner_name}` : ""}`,
      body: !bound ? qr : (
        <>
          <p className="fw-lead">{problem ?? "机器人已建好，正在接通。"}</p>
          {problem && (
            <div className="fw-acts">
              {cfg.status.state !== "unauthorized" && (
                <button type="button" className="btn small primary" onClick={() => openUrl(consoleUrl).catch((e) => toastError(e, "打开失败"))}>
                  <Icon name="external" size={13} />打开飞书后台去发布
                </button>
              )}
              {cfg.status.state === "unauthorized" && <button type="button" className="btn small primary" onClick={() => setReplacing(true)}>重新扫码</button>}
              <button type="button" className="btn small" disabled={busy} onClick={reconnect}><Icon name="refresh" size={13} />重连</button>
            </div>
          )}
          <RawReason lines={botRawReasons(cfg.status)} />
        </>
      ),
      waiting: bound && !problem ? FEISHU_CONNECTING_TEXT : null,
      rescue: bound ? (
        <><b>接通花的时间有点长</b><p className="small">请确认这台电脑能正常上网，再点「重连」。</p><button type="button" className="btn small" disabled={busy} onClick={reconnect}>重连</button></>
      ) : (
        <>
          <b>手机提示没有权限创建？</b>
          <p className="small">你们公司的飞书管理员限制了普通员工创建机器人。</p>
          <div className="fw-acts">
            {onJoinTeam && <button type="button" className="btn small" onClick={onJoinTeam}>我其实是要加入团队</button>}
            {manual}
          </div>
        </>
      ),
    },
    owner || !bound ? {
      key: "confirm",
      title: "试收一张卡片",
      goal: "在飞书里点一下卡片上的「确认收到」",
      done: ping.confirmed || (pairedHere && owner),
      result: "飞书收发双向已通",
      body: (
        <>
          <p className="fw-lead">已给你的飞书发了一张卡片，打开和「{botName}」的私聊，点「确认收到」。</p>
          <div className="fw-acts">
            <button type="button" className="btn small" disabled={ping.busy} onClick={() => ping.send()}>{ping.busy ? "发送中…" : "没收到，再发一张"}</button>
            <Whisper>去飞书点一下</Whisper>
          </div>
          {ping.error && <p className="small bad" role="alert">{ping.error}</p>}
        </>
      ),
      waiting: "正在等你在飞书点「确认收到」",
      rescue: <><b>没看到卡片？</b><p className="small">在飞书搜索「{botName}」打开私聊；还是没有就点「再发一张」。</p></>,
    } : {
      key: "pair",
      title: "认出你的账号",
      goal: "发一句口令，让机器人认出你",
      done: false,
      body: <PairCodeView pair={cfg.pairing} botName={cfg.status.bot_name} busy={busy} onRenew={newPair} />,
      waiting: cfg.pairing ? "正在等你在飞书发送口令" : null,
      rescue: <><b>发了没反应？</b><p className="small">口令要私聊发给「{botName}」，不要发在群里。</p></>,
    },
  ];

  if (wizard) {
    return (
      <>
        <FeishuWizard
          title="绑定个人飞书"
          steps={steps}
          onLater={() => { setReplacing(false); setFlow("later"); }}
          onFinish={() => { setFlow(null); void load(); }}
          finale={
            <ul className="fw-sum">
              <li><Icon name="check" size={13} /><span><b>私聊就能派活</b>给「{botName}」发一句话，本机 AI 就开始干活</span></li>
              <li><Icon name="check" size={13} /><span><b>同一个机器人还能读表格</b>把它加进飞书文档，粘贴链接即可关联</span></li>
            </ul>
          }
        />
        {bound || docOnly ? more : null}
      </>
    );
  }

  const gap = !bound ? "手机扫码创建你的机器人" : !owner ? "发一句口令认出你的账号" : !ping.confirmed && flow === "later" ? "在飞书点一下「确认收到」" : null;
  const gapCard = gap && <FeishuGapCard step={gap} onContinue={() => setFlow("active")} />;
  if (!bound) return <>{gapCard}</>;

  const badDocs = docs.filter((d) => d.last_error);
  const synced = Math.max(0, ...docs.map((d) => d.last_synced_at ?? 0));
  const chats = diag.diag?.chats ?? [];
  const denied = diag.diag?.docs.find((d) => d.status !== "ok");
  const rows: HealthRow[] = [
    {
      key: "me", tone: owner ? "ok" : "warn", label: "我的飞书", value: owner ? cfg.owner_name || "已绑定" : "还没认出你",
      action: owner && (
        <button
          type="button"
          className="link small"
          disabled={busy}
          onClick={async () => {
            if (!(await confirmDialog("换绑我的飞书", <p>换绑期间机器人暂停接收任务，用新账号发一次口令即可恢复。</p>, { okText: "换绑", danger: true }))) return;
            if (await run(() => api.feishuBotUnbindOwner())) { setFlow("active"); await newPair(); }
          }}
        >
          换绑
        </button>
      ),
    },
    {
      key: "chats", tone: chats.length ? "ok" : "idle", label: "飞书群", value: chats.length ? `已进 ${chats.length} 个群：${chats.slice(0, 3).map((c) => c.name).join("、")}` : "单聊现已可用，进群可选",
      action: <button type="button" className="link small" aria-expanded={showGroup} onClick={() => setShowGroup((v) => !v)}>{showGroup ? "收起" : chats.length ? "拉进新群" : "想拉进飞书群？"}</button>,
    },
    {
      key: "docs", tone: badDocs.length || denied ? "warn" : docs.length ? "ok" : "idle", label: "表格和文档",
      value: denied ? friendlyDoc(denied, botName).summary : badDocs.length ? `${badDocs.length} 篇同步异常` : docs.length ? `${docs.length} 篇同步正常${synced ? `（最近 ${timeAgo(synced)}）` : ""}` : "还没有关联",
      action: <button type="button" className="link small" onClick={() => actions.go({ kind: "feishu" })}>{docs.length ? "管理表格 →" : "去关联 →"}</button>,
    },
  ];

  return (
    <>
      {gapCard}
      <FeishuSteadyCard
        scope="personal"
        name={botName}
        status={cfg.status}
        rows={rows}
        ping={{ ...ping, ready: online && owner }}
        diag={diag}
        scopesJson={scopesJson}
        canRepair
        onReconnect={cfg.enabled ? reconnect : undefined}
        tips={[
          { text: "私聊派活：直接发一句「帮我看看登录为什么超时」", copy: "帮我看看登录为什么超时", note: "先只读分析，确认后才会改代码" },
          { text: "指定项目：「#项目名 导出订单报 502」", copy: "#项目名 导出订单报 502" },
          { text: "看看有哪些任务：发「任务列表」", copy: "任务列表" },
        ]}
      >
        {!cfg.enabled && (
          <div className="fw-acts">
            <span className="small">已停止接收飞书消息。</span>
            <button type="button" className="btn small primary" disabled={busy} onClick={() => run(() => api.feishuBotSaveConfig({ enabled: true }), "已开启")}>重新开启</button>
          </div>
        )}
        {showGroup && (
          <section className="fw" data-testid="feishu-group-guide">
            <h4>把机器人拉进飞书群</h4>
            <ol className="fw-list">
              <li>打开飞书后台，把「可用范围」改成全部成员或所在部门，点「发布」。</li>
              <li>在目标群的「群设置 → 群机器人」里添加「{botName}」。</li>
            </ol>
            <div className="fw-acts">
              <button type="button" className="btn small primary" onClick={() => openUrl(consoleUrl).catch((e) => toastError(e, "打开失败"))}><Icon name="external" size={13} />打开飞书后台去开放并发布</button>
              <button type="button" className="btn small" onClick={() => copyFeishuText(consoleUrl, "飞书后台链接")}><Icon name="copy" size={13} />复制后台链接</button>
            </div>
          </section>
        )}
        {link.state === "split" && <MergeCard botName={botName} onDone={load} />}
        {more}
      </FeishuSteadyCard>
    </>
  );
}

/** 聊天和文档在用两个不同应用：默认各走各的，用户主动检查且全部通过后才合并。 */
function MergeCard({ botName, onDone }: { botName: string; onDone: () => Promise<void> }) {
  const [checks, setChecks] = useState<FeishuMergeDocCheck[] | null>(null);
  const [busy, setBusy] = useState(false);
  const bad = checks?.filter((c) => !c.probe.ok) ?? [];
  const guard = async (job: () => Promise<unknown>) => {
    setBusy(true);
    try { await job(); } catch (e) { toastError(e, "合并没有完成，原来的设置不变"); } finally { setBusy(false); }
  };
  const preview = () => guard(async () => setChecks(await api.feishuMergePreview()));
  return (
    <section className="fw" data-testid="feishu-merge">
      <h4>聊天和读文档在用两个不同的机器人</h4>
      <p className="fw-lead">两边都在正常工作，可以不管。想只留一个，先检查「{botName}」能不能读到全部文档。</p>
      {checks && bad.map((c) => (
        <div key={c.binding_id} className="fw-row">
          <span className="dot dot-w" /><span>《{c.title}》还没加「{botName}」</span>
          <button type="button" className="btn small" onClick={() => openUrl(c.url).catch((e) => toastError(e, "打开失败"))}><Icon name="external" size={12} />打开去添加</button>
        </div>
      ))}
      {checks && bad.length === 0 && <div className="fw-ok"><Icon name="checkCircle" size={15} />{checks.length ? `${checks.length} 篇文档都能读到，可以合并` : "没有关联的文档，可以直接合并"}</div>}
      <div className="fw-acts">
        {checks && bad.length === 0 ? (
          <button type="button" className="btn small primary" disabled={busy} onClick={() => guard(async () => { await api.feishuMergeApply(); toast("已合并为一个机器人", "高级设置里可以一键回退", "success"); await onDone(); })}>
            合并到「{botName}」
          </button>
        ) : (
          <button type="button" className="btn small" disabled={busy} onClick={preview}>{busy ? "检查中…" : checks ? "加好了，重新检查" : "合并到当前聊天机器人…"}</button>
        )}
      </div>
    </section>
  );
}

function BotAdvanced({ cfg, projects, busy, run, onReplace, onRemove }: {
  cfg: FeishuBotConfigView;
  projects: ProjectView[];
  busy: boolean;
  run: (job: () => Promise<FeishuBotConfigView | void>, done?: string) => Promise<boolean>;
  onReplace: () => void;
  onRemove: () => void;
}) {
  const [appId, setAppId] = useState(cfg.app_id);
  const [secret, setSecret] = useState("");
  const save = (req: Parameters<typeof api.feishuBotSaveConfig>[0]) =>
    run(() => api.feishuBotSaveConfig(req), "飞书设置已保存");
  return (
    <Group title="个人机器人" note="任务只在你这台电脑上运行。">
      <label className="fr">
        <div className="fr-t">接收飞书消息派活<small>DevPulse 运行时，在飞书给机器人发消息即可启动本机任务</small></div>
        <input type="checkbox" className="switch" disabled={busy} checked={cfg.enabled} onChange={(e) => save({ enabled: e.target.checked })} />
      </label>
      <Row label="默认项目" desc="消息中未指定 #项目名 时使用">
        <Select
          label="默认项目"
          value={cfg.default_project_id ?? ""}
          onChange={(v) => save({ default_project_id: v })}
          options={[{ value: "", label: "使用首个本机项目，无项目时开启临时会话" }, ...botProjectOptions(projects, cfg.default_project_id ?? "")]}
        />
      </Row>
      <label className="fr">
        <div className="fr-t">允许群成员发起任务<small>关闭时仅限本人发起，敏感操作始终由本人审批</small></div>
        <input type="checkbox" className="switch" disabled={busy} checked={cfg.allow_others} onChange={(e) => save({ allow_others: e.target.checked })} />
      </label>
      <Row stack label="手动填写机器人凭据" desc={cfg.has_app_secret ? "密钥已加密保存，留空不变" : "已有现成应用时填写"}>
        <div className="feishu-secret-row">
          <input className="input" aria-label="机器人 App ID" value={appId} onChange={(e) => setAppId(e.target.value)} placeholder="cli_xxxxxxxxxxxxxxxx" />
          <input className="input" type="password" aria-label="机器人 App Secret" autoComplete="off" value={secret} onChange={(e) => setSecret(e.target.value)} placeholder="粘贴 App Secret" />
          <button
            type="button"
            className="btn small"
            disabled={busy || !appId.trim() || (appId.trim() === cfg.app_id && !secret.trim())}
            onClick={async () => { if (await save({ app_id: appId.trim(), app_secret: secret.trim() || null })) setSecret(""); }}
          >
            保存
          </button>
        </div>
      </Row>
      <Row label="权限清单" desc="手动建应用时在飞书后台批量导入">
        <button type="button" className="btn small" onClick={() => copyFeishuText(JSON.stringify(cfg.manual_guide.scopes_import_json, null, 2), "权限清单")}>
          <Icon name="copy" size={13} />复制权限清单
        </button>
      </Row>
      <Row label="更换或移除" desc="更换后原机器人停止收消息">
        <button type="button" className="btn small" disabled={busy} onClick={onReplace}>重新扫码更换</button>
        <button type="button" className="link danger" disabled={busy} onClick={onRemove}>移除机器人</button>
      </Row>
    </Group>
  );
}
