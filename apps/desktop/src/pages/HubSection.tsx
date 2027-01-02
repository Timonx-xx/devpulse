import { useEffect, useRef, useState } from "react";
import { api, errText, type HubProbeResult, type HubSpaceState } from "../api";
import { ChangeHubUrlDialog } from "../components/ChangeHubUrlDialog";
import { Group } from "../components/Form";
import { HubDevicesPanel } from "../components/HubDevicesPanel";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { HumanErrorCard } from "../components/PilotChecklist";
import {
  CMD_BINARY,
  CMD_CARGO,
  CMD_DOCKER,
  hubInstallCommand,
  isInsecureHubHttp,
  isProbableHubUrl,
  resolveSetupTokenMode,
  type HubKind,
  type SetupTokenFieldMode,
} from "../hubConfig";
import { humanizePilotError } from "../pilot";
import { actions, toast, toastError, useStore } from "../store";

type AuthMode = "pair" | "register" | "setup";

async function copyCmd(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    toast("已复制部署命令", "粘贴到服务器终端运行即可", "success");
    return true;
  } catch {
    toast("复制失败", "请手动选中命令复制", "warn");
    return false;
  }
}

/** 设置页：个人 Hub 与团队 Hub 配置入口，支持多 Hub 共存与免密配对。 */
export function HubSection() {
  const hubSpaces = useStore((s) => s.hubSpaces);
  const activeSpaceId = useStore((s) => s.activeSpaceId);

  const [hubKind, setHubKind] = useState<HubKind>("personal");
  const [authMode, setAuthMode] = useState<AuthMode>("pair");
  const [url, setUrl] = useState("");
  const [code, setCode] = useState("");
  const [inviteCode, setInviteCode] = useState("");
  const [username, setUsername] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [hubName, setHubName] = useState("");
  const [setupToken, setSetupToken] = useState("");
  const [reconnectTarget, setReconnectTarget] = useState<HubSpaceState | null>(null);

  const [busy, setBusy] = useState(false);
  const [probing, setProbing] = useState(false);
  const [probeState, setProbeState] = useState<{ url: string; result: HubProbeResult } | null>(null);
  const [connectErr, setConnectErr] = useState<string | null>(null);
  const [setupTokenErr, setSetupTokenErr] = useState<string | null>(null);
  const probeSeq = useRef(0);
  const setupTokenInputRef = useRef<HTMLInputElement | null>(null);
  const urlInputRef = useRef<HTMLInputElement | null>(null);

  const [deployOpen, setDeployOpen] = useState(false);
  const [cmdKind, setCmdKind] = useState<"auto" | "docker" | "binary" | "cargo">("auto");
  const [domain, setDomain] = useState("");
  const [copiedCmd, setCopiedCmd] = useState(false);

  const [expandedDevicesId, setExpandedDevicesId] = useState<string | null>(null);
  const [changingUrlTeam, setChangingUrlTeam] = useState<HubSpaceState | null>(null);
  const [detectedPersonal, setDetectedPersonal] = useState<Record<string, boolean>>({});
  const [rowBusyId, setRowBusyId] = useState<string | null>(null);

  const cleanUrl = url.trim().replace(/\/+$/, "");
  const activeProbe = probeState && probeState.url === cleanUrl ? probeState.result : null;
  const setupTokenMode = authMode === "setup" ? resolveSetupTokenMode(activeProbe) : "hidden";

  const isPersonalSpace = (h: HubSpaceState) => Boolean(detectedPersonal[h.space_id] ?? h.personal);

  const selectKind = (next: HubKind) => {
    setHubKind(next);
    setConnectErr(null);
    setSetupTokenErr(null);
    if (next === "personal" && authMode === "register") {
      setAuthMode("pair");
    }
  };

  const selectMode = (next: AuthMode) => {
    setAuthMode(next);
    setConnectErr(null);
    setSetupTokenErr(null);
  };

  const runProbe = async (targetUrl = cleanUrl, silent = false): Promise<HubProbeResult | null> => {
    const clean = targetUrl.trim().replace(/\/+$/, "");
    if (!isProbableHubUrl(clean)) {
      setProbeState(null);
      setSetupTokenErr(null);
      if (!silent) toast("地址格式不对", "请填写完整的 http:// 或 https:// Hub 地址", "warn");
      return null;
    }
    const seq = ++probeSeq.current;
    setProbing(true);
    if (!silent) setConnectErr(null);
    try {
      const res = await api.hubProbe(clean, reconnectTarget?.team_id ?? null);
      if (probeSeq.current !== seq) return null;
      setProbeState({ url: clean, result: res });
      if (res.setup_token_required === false) {
        setSetupTokenErr(null);
        setSetupToken("");
      }
      if (!silent) {
        if (res.closed) {
          toast("该 Hub 已关闭", clean, "warn");
        } else if (!res.initialized) {
          toast(
            res.setup_token_required === true ? "检测到空白 Hub（需初始化口令）" : "检测到空白 Hub",
            res.setup_token_required === true ? "请切到「首次初始化」并填写初始化口令" : "可切到「首次初始化」直接免密创建",
            "info",
          );
        } else if (res.personal === true) {
          toast("连接正常 · 个人 Hub", `${res.team_name ?? clean}（${res.latency_ms} ms）`, "success");
        } else {
          toast("连接正常 · 团队 Hub", `${res.team_name ?? clean}（${res.latency_ms} ms）`, "success");
        }
      }
      return res;
    } catch (e) {
      if (probeSeq.current !== seq) return null;
      setProbeState(null);
      if (!silent) setConnectErr(errText(e));
      return null;
    } finally {
      if (probeSeq.current === seq) setProbing(false);
    }
  };

  // 首次初始化模式下，填完完整地址后自动探测 setup_token_required
  useEffect(() => {
    if (authMode !== "setup") return;
    if (!isProbableHubUrl(cleanUrl)) {
      probeSeq.current += 1;
      setProbeState(null);
      setProbing(false);
      setSetupTokenErr(null);
      return;
    }
    if (probeState?.url === cleanUrl) return;
    const timer = setTimeout(() => {
      void runProbe(cleanUrl, true);
    }, 280);
    return () => clearTimeout(timer);
  }, [authMode, cleanUrl, probeState?.url]);

  const submit = async () => {
    setConnectErr(null);
    setSetupTokenErr(null);
    if (!cleanUrl || cleanUrl === "http://" || cleanUrl === "https://") {
      toast("请填写 Hub 地址", "例如 https://hub.example.com 或 http://192.168.1.10:7878", "warn");
      urlInputRef.current?.focus();
      return;
    }
    if (!isProbableHubUrl(cleanUrl)) {
      toast("地址格式不对", "请以 http:// 或 https:// 开头并包含有效主机名", "warn");
      return;
    }

    if (authMode === "pair") {
      const cleanCode = code.trim().replaceAll("-", "");
      if (!/^[a-f0-9]{16}$/i.test(cleanCode)) {
        setConnectErr("请填写完整的 16 位设备配对码");
        return;
      }
      setBusy(true);
      try {
        const target = await api.hubProbe(cleanUrl, reconnectTarget?.team_id ?? null);
        setProbeState({ url: cleanUrl, result: target });
        if (!target.features.includes("pairing_v1")) {
          throw new Error("请先升级 Hub 以使用设备配对");
        }
        if (reconnectTarget?.team_id && target.team_id !== reconnectTarget.team_id) {
          throw new Error("Hub 标识不一致，已拦截防连错空间");
        }
        const space = await api.hubAuth(cleanUrl, "pair", { code: cleanCode });
        localStorage.removeItem(`dp.hubCursor.${space.space_id}`);
        setCode("");
        setReconnectTarget(null);
        await actions.refreshSpaces();
        toast("设备已配对", `${space.name}（${cleanUrl}）`, "success");
      } catch (e) {
        const raw = errText(e);
        setConnectErr(raw);
        toast("配对失败", humanizePilotError(raw, "team").title, "error");
      } finally {
        setBusy(false);
      }
      return;
    }

    const trimmedUser = username.trim();
    if (trimmedUser.length < 2) {
      toast("请填写用户名", "用户名需 2-32 位字母、数字或 . _ -", "warn");
      return;
    }
    if (authMode === "register" && !inviteCode.trim()) {
      toast("请填写邀请码", "向团队管理员索取邀请码后再提交", "warn");
      return;
    }
    if (authMode === "setup" && setupTokenMode === "required" && !setupToken.trim()) {
      const msg = "服务器已设置初始化口令，请填写初始化口令后再试";
      setSetupTokenErr("请填写初始化口令");
      setConnectErr(msg);
      toast("请填写初始化口令", "该 Hub 已开启初始化口令保护，请向服务器管理员获取后填写", "warn");
      setTimeout(() => setupTokenInputRef.current?.focus(), 0);
      return;
    }

    setBusy(true);
    try {
      let effectiveSetupMode: SetupTokenFieldMode = setupTokenMode;
      if (authMode === "setup") {
        let latestProbe = probeState?.url === cleanUrl ? probeState.result : null;
        if (!latestProbe) {
          const seq = ++probeSeq.current;
          latestProbe = await api.hubProbe(cleanUrl, null);
          if (probeSeq.current === seq) {
            setProbeState({ url: cleanUrl, result: latestProbe });
          }
        }
        if (!latestProbe.features.includes("pairing_v1")) {
          throw new Error("请升级 Hub 后再免密初始化");
        }
        if (latestProbe.closed) {
          const msg = "该 Hub 已关闭，无法初始化";
          setConnectErr(msg);
          toast("初始化失败", humanizePilotError(msg, "team").title, "error");
          return;
        }
        if (latestProbe.initialized) {
          const msg = "该 Hub 已初始化，请使用设备配对码或团队邀请码连接";
          setConnectErr(msg);
          toast("该 Hub 已初始化", humanizePilotError(msg, "team").title, "warn");
          return;
        }
        effectiveSetupMode = resolveSetupTokenMode(latestProbe);
        if (effectiveSetupMode === "required" && !setupToken.trim()) {
          const msg = "服务器已设置初始化口令，请填写初始化口令后再试";
          setSetupTokenErr("请填写初始化口令");
          setConnectErr(msg);
          toast("请填写初始化口令", "该 Hub 已开启初始化口令保护，请向服务器管理员获取后填写", "warn");
          setTimeout(() => setupTokenInputRef.current?.focus(), 0);
          return;
        }
      }

      const isPersonalSetup = hubKind === "personal";
      const payload =
        authMode === "register"
          ? {
              username: trimmedUser,
              display_name: displayName.trim(),
              invite_code: inviteCode.trim(),
            }
          : {
              username: trimmedUser,
              display_name: displayName.trim(),
              personal: isPersonalSetup,
              setup_token: effectiveSetupMode !== "hidden" ? setupToken : undefined,
              team_name: hubName.trim() || (isPersonalSetup ? "个人 Hub" : ""),
            };
      const space = await api.hubAuth(cleanUrl, authMode, payload);
      localStorage.removeItem(`dp.hubCursor.${space.space_id}`);
      if (authMode === "setup") {
        setDetectedPersonal((prev) => ({ ...prev, [space.space_id]: isPersonalSetup }));
      }
      setInviteCode("");
      setSetupToken("");
      setReconnectTarget(null);
      await actions.refreshSpaces();
      toast(
        authMode === "setup" ? (isPersonalSetup ? "个人 Hub 已创建并连接" : "团队 Hub 已创建并连接") : "已免密加入团队",
        `${space.name}（${cleanUrl}）`,
        "success",
      );
    } catch (e) {
      const raw = errText(e);
      setConnectErr(raw);
      if (authMode === "setup" && /初始化口令|setup_token/i.test(raw)) {
        setSetupTokenErr(/请填写|必填|缺少|不能为空/.test(raw) ? "请填写初始化口令" : "初始化口令不正确，请核对后重试");
        setTimeout(() => setupTokenInputRef.current?.focus(), 0);
      }
      toast(authMode === "setup" ? "初始化失败" : "加入失败", humanizePilotError(raw, "team").title, "error");
    } finally {
      setBusy(false);
    }
  };

  const disconnectHub = async (h: HubSpaceState, removeSpace: boolean) => {
    const label = isPersonalSpace(h) ? "个人 Hub" : "团队 Hub";
    const ok = await confirmDialog(
      removeSpace ? `移除${label}「${h.name}」` : `断开${label}「${h.name}」`,
      <p>
        {removeSpace
          ? "仅移除本机入口与登录态，不会影响其他 Hub，也不会删除本机个人空间和历史对话。"
          : "仅断开本机与该 Hub 的连接，其他已配置的 Hub 和本机个人空间不受影响；后续可用配对码重新连接。"}
      </p>,
      { okText: removeSpace ? "移除" : "断开", danger: true },
    );
    if (!ok) return;
    setRowBusyId(h.space_id);
    try {
      await api.hubLogout(h.space_id, removeSpace);
      localStorage.removeItem(`dp.hubCursor.${h.space_id}`);
      if (expandedDevicesId === h.space_id) setExpandedDevicesId(null);
      await actions.refreshSpaces();
      toast(removeSpace ? "已移除 Hub 入口" : "已断开 Hub 连接", h.name, "info");
    } catch (e) {
      toastError(e);
      await actions.refreshSpaces();
    } finally {
      setRowBusyId(null);
    }
  };

  const startReconnect = (h: HubSpaceState) => {
    const isP = isPersonalSpace(h);
    setHubKind(isP ? "personal" : "team");
    setAuthMode("pair");
    setUrl(h.url);
    setCode("");
    setProbeState(null);
    setConnectErr(null);
    setReconnectTarget(h);
    setTimeout(() => urlInputRef.current?.focus(), 0);
  };

  const cmdText =
    cmdKind === "auto"
      ? hubInstallCommand(domain)
      : cmdKind === "docker"
        ? CMD_DOCKER
        : cmdKind === "binary"
          ? CMD_BINARY
          : CMD_CARGO;

  const addrLabel = hubKind === "personal" ? "个人 Hub 地址" : "团队 Hub 地址";

  return (
    <>
      <p className="muted small hub-lead">
        单机使用无需 Hub，本机个人空间始终独立。可同时连接多个个人 Hub 与团队 Hub，全部采用免密配对，不设置登录密码。
      </p>

      <Group
        title={hubSpaces.length > 0 ? `已配置的 Hub（${hubSpaces.length}）` : "已配置的 Hub"}
        note="各 Hub 空间彼此隔离；点击任意已连接 Hub 的「设备配对」可为自己的其他电脑生成 16 位免密配对码或撤销旧设备。"
      >
        {hubSpaces.length === 0 ? (
          <div className="fr">
            <div className="fr-t">
              尚未连接任何 Hub
              <small>当前为纯单机模式；在下方选择「个人 Hub」或「团队 Hub」并填写地址即可连接。</small>
            </div>
          </div>
        ) : (
          <div className="hub-list" data-testid="hub-configured-list">
            {hubSpaces.map((h) => {
              const personal = isPersonalSpace(h);
              const isCurrent = activeSpaceId === h.space_id;
              const expanded = expandedDevicesId === h.space_id;
              const rowBusy = rowBusyId === h.space_id;
              return (
                <div key={h.space_id} className="hub-item" data-testid={`hub-item-${h.space_id}`}>
                  <div className="hub-item-row">
                    <div className="hub-item-info">
                      <div className="hub-item-head">
                        <span
                          className={"dot " + (h.connected ? "dot-ok" : "dot-w")}
                          role="img"
                          aria-label={h.connected ? "已连接" : "未连接"}
                        />
                        <b>{h.name}</b>
                        <span className={"pill " + (personal ? "hub-pill-personal" : "hub-pill-team")}>
                          {personal ? "个人 Hub" : "团队 Hub"}
                        </span>
                        {isCurrent && <span className="pill s-done">当前空间</span>}
                      </div>
                      <div className="hub-item-meta muted small">
                        <code>{h.url}</code>
                        {h.user?.username && <span>· @{h.user.username}</span>}
                        <span>· {h.connected ? "已连接" : "离线（需重新配对）"}</span>
                      </div>
                    </div>
                    <div className="hub-item-acts">
                      {h.connected ? (
                        <>
                          <button
                            type="button"
                            className={"btn small" + (expanded ? " primary" : "")}
                            disabled={rowBusy}
                            onClick={() => setExpandedDevicesId(expanded ? null : h.space_id)}
                          >
                            {expanded ? "收起配对" : "设备配对"}
                          </button>
                          <button
                            type="button"
                            className="btn small"
                            disabled={rowBusy}
                            onClick={() => setChangingUrlTeam(h)}
                          >
                            改地址
                          </button>
                          <button
                            type="button"
                            className="btn small"
                            disabled={rowBusy}
                            onClick={() => actions.selectSpace(h.space_id, { kind: "team" })}
                          >
                            进入
                          </button>
                          <button
                            type="button"
                            className="btn small danger"
                            disabled={rowBusy}
                            onClick={() => void disconnectHub(h, false)}
                          >
                            断开
                          </button>
                        </>
                      ) : (
                        <>
                          <button
                            type="button"
                            className="btn small primary"
                            disabled={rowBusy}
                            onClick={() => startReconnect(h)}
                          >
                            重新配对
                          </button>
                          <button
                            type="button"
                            className="btn small"
                            disabled={rowBusy}
                            onClick={() => setChangingUrlTeam(h)}
                          >
                            改地址
                          </button>
                          <button
                            type="button"
                            className="btn small danger"
                            disabled={rowBusy}
                            onClick={() => void disconnectHub(h, true)}
                          >
                            移除
                          </button>
                        </>
                      )}
                    </div>
                  </div>
                  {expanded && h.connected && (
                    <HubDevicesPanel
                      team={h}
                      compact
                      onPersonalChange={(sid, isP) =>
                        setDetectedPersonal((prev) => (prev[sid] === isP ? prev : { ...prev, [sid]: isP }))
                      }
                    />
                  )}
                </div>
              );
            })}
          </div>
        )}
      </Group>

      <Group
        title="添加或连接 Hub"
        note="个人 Hub 与团队 Hub 可同时共存，添加新 Hub 不会覆盖已有空间。Miaomo 不提供官方 Hub，请填写自己或团队自托管的服务器地址。"
      >
        <div className="hub-add-body">
          <div className="hub-kind-grid" role="group" aria-label="选择 Hub 类型">
            <button
              type="button"
              className={"team-mode" + (hubKind === "personal" ? " on" : "")}
              aria-pressed={hubKind === "personal"}
              data-testid="hub-kind-personal"
              onClick={() => selectKind("personal")}
            >
              <div className="team-mode-top">
                <span className="team-mode-ic"><Icon name="user" size={16} /></span>
                <b>个人 Hub</b>
                <span className="pill">仅本人设备</span>
              </div>
              <p>供自己多台电脑免密配对与 Bot 共用，服务器禁止邀请其他成员。</p>
            </button>

            <button
              type="button"
              className={"team-mode" + (hubKind === "team" ? " on" : "")}
              aria-pressed={hubKind === "team"}
              data-testid="hub-kind-team"
              onClick={() => selectKind("team")}
            >
              <div className="team-mode-top">
                <span className="team-mode-ic"><Icon name="team" size={16} /></span>
                <b>团队 Hub</b>
                <span className="pill">多人协作</span>
              </div>
              <p>与同事共享项目、知识库、协作胶囊与共享中心，支持免密配对或邀请码加入。</p>
            </button>
          </div>

          <div className="hub-mode-bar">
            <div className="seg" role="group" aria-label="连接方式">
              <button
                type="button"
                className={authMode === "pair" ? "on" : ""}
                aria-pressed={authMode === "pair"}
                onClick={() => selectMode("pair")}
              >
                设备配对（免密）
              </button>
              {hubKind === "team" && (
                <button
                  type="button"
                  className={authMode === "register" ? "on" : ""}
                  aria-pressed={authMode === "register"}
                  onClick={() => selectMode("register")}
                >
                  邀请码加入（免密）
                </button>
              )}
              <button
                type="button"
                className={authMode === "setup" ? "on" : ""}
                aria-pressed={authMode === "setup"}
                onClick={() => selectMode("setup")}
              >
                首次初始化
              </button>
            </div>
            {reconnectTarget && (
              <span className="hub-reconnect-tag small muted">
                正在重连「{reconnectTarget.name}」
                <button type="button" className="link small" onClick={() => setReconnectTarget(null)}>
                  取消重连
                </button>
              </span>
            )}
          </div>

          <div className="team-form">
            <label className="field">
              <span>{addrLabel}</span>
              <div className="mig-inline">
                <input
                  ref={urlInputRef}
                  className="input"
                  aria-label={addrLabel}
                  data-testid="hub-url-input"
                  value={url}
                  onChange={(e) => {
                    setUrl(e.target.value);
                    setProbeState(null);
                    setSetupTokenErr(null);
                    if (reconnectTarget && e.target.value.trim().replace(/\/+$/, "") !== reconnectTarget.url) {
                      setReconnectTarget(null);
                    }
                  }}
                  placeholder="https://hub.example.com 或 http://192.168.1.10:7878"
                />
                <button
                  type="button"
                  className="btn small"
                  disabled={probing || busy || !isProbableHubUrl(cleanUrl)}
                  onClick={() => void runProbe(cleanUrl, false)}
                >
                  {probing ? "检测中…" : "检测连接"}
                </button>
              </div>
              <small className="team-field-hint">
                填写以 http:// 或 https:// 开头的自托管 Hub 地址，公网环境请使用 HTTPS。
              </small>
            </label>

            {isInsecureHubHttp(cleanUrl) && (
              <div className="banner warn">HTTP 会明文传输配对码和令牌，建议使用 HTTPS。</div>
            )}

            {activeProbe && (
              <div
                className={
                  "mig-probe-card " +
                  (activeProbe.closed || !activeProbe.protocol_ok || activeProbe.team_id_status === "mismatch"
                    ? "is-danger"
                    : "is-ok")
                }
                role="status"
              >
                <div className="mig-probe-head">
                  <b>
                    {activeProbe.closed
                      ? "该 Hub 已关闭"
                      : !activeProbe.protocol_ok
                        ? "协议版本不兼容"
                        : activeProbe.team_id_status === "mismatch"
                          ? "Hub 标识不一致（已拦截防连错空间）"
                          : !activeProbe.initialized
                            ? "空白 Hub · 等待首次初始化"
                            : activeProbe.personal === true
                              ? `已就绪 · 个人 Hub（${activeProbe.team_name ?? "个人 Hub"}）`
                              : `已就绪 · 团队 Hub（${activeProbe.team_name ?? "默认团队"}）`}
                  </b>
                  <span className="muted small">
                    {activeProbe.latency_ms} ms · v{activeProbe.version || "?"} (Schema v{activeProbe.schema})
                  </span>
                </div>
                {!activeProbe.features.includes("pairing_v1") && (
                  <p className="muted small hub-probe-note">该 Hub 版本较旧，暂不支持免密设备配对，请先升级服务端。</p>
                )}
                {!activeProbe.initialized && authMode !== "setup" && !activeProbe.closed && (
                  <div className="hub-probe-acts">
                    <span className="muted small">这台 Hub 尚未初始化，可立即创建首位账号。</span>
                    <button type="button" className="btn small" onClick={() => selectMode("setup")}>
                      切到首次初始化
                    </button>
                  </div>
                )}
                {activeProbe.initialized && authMode === "setup" && !activeProbe.closed && (
                  <div className="hub-probe-acts">
                    <span className="muted small">该 Hub 已初始化，请使用设备配对码或邀请码连接。</span>
                    <button type="button" className="btn small" onClick={() => selectMode("pair")}>
                      切到设备配对
                    </button>
                  </div>
                )}
                {activeProbe.initialized && activeProbe.personal === true && authMode === "register" && (
                  <div className="hub-probe-acts">
                    <span className="muted small">这是一台个人 Hub，禁止邀请他人，请改用设备配对。</span>
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => {
                        selectKind("personal");
                        selectMode("pair");
                      }}
                    >
                      切到个人 Hub 配对
                    </button>
                  </div>
                )}
              </div>
            )}

            {authMode === "pair" && (
              <label className="field">
                <span>设备配对码</span>
                <input
                  className="input team-mono-input"
                  aria-label="设备配对码"
                  data-testid="hub-pair-code-input"
                  autoComplete="off"
                  spellCheck={false}
                  value={code}
                  placeholder="xxxx-xxxx-xxxx-xxxx"
                  onChange={(e) => setCode(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !busy) void submit();
                  }}
                />
                <small className="team-field-hint">
                  在已连接电脑的「设置 → Hub → 设备配对」生成，或在服务器运行 <code>devpulse-hub pair 用户名</code>。
                </small>
              </label>
            )}

            {authMode === "register" && (
              <>
                <label className="field">
                  <span>邀请码</span>
                  <input
                    className="input team-mono-input"
                    aria-label="邀请码"
                    value={inviteCode}
                    onChange={(e) => setInviteCode(e.target.value)}
                    placeholder="粘贴管理员提供的邀请码"
                  />
                </label>
                <div className="team-form-grid">
                  <label className="field">
                    <span>用户名</span>
                    <input
                      className="input"
                      aria-label="用户名"
                      value={username}
                      onChange={(e) => setUsername(e.target.value)}
                      placeholder="2-32 位字母、数字或 . _ -"
                    />
                  </label>
                  <label className="field">
                    <span>你的称呼（选填）</span>
                    <input
                      className="input"
                      aria-label="你的称呼（选填）"
                      value={displayName}
                      onChange={(e) => setDisplayName(e.target.value)}
                      placeholder="同事看到的名字，例如 张三"
                    />
                  </label>
                </div>
              </>
            )}

            {authMode === "setup" && (
              <>
                <div className="team-form-grid">
                  <label className="field">
                    <span>{hubKind === "personal" ? "个人 Hub 名称（选填）" : "团队名称（选填）"}</span>
                    <input
                      className="input"
                      aria-label={hubKind === "personal" ? "个人 Hub 名称（选填）" : "团队名称（选填）"}
                      value={hubName}
                      onChange={(e) => setHubName(e.target.value)}
                      placeholder={hubKind === "personal" ? "默认：个人 Hub" : "例如 核心研发组"}
                    />
                  </label>
                  <label className="field">
                    <span>{hubKind === "personal" ? "用户名" : "管理员用户名"}</span>
                    <input
                      className="input"
                      aria-label={hubKind === "personal" ? "用户名" : "管理员用户名"}
                      value={username}
                      onChange={(e) => setUsername(e.target.value)}
                      placeholder="2-32 位字母、数字或 . _ -"
                    />
                  </label>
                </div>
                <label className="field">
                  <span>你的称呼（选填）</span>
                  <input
                    className="input"
                    aria-label="你的称呼（选填）"
                    value={displayName}
                    onChange={(e) => setDisplayName(e.target.value)}
                    placeholder={hubKind === "personal" ? "显示名称，留空则同用户名" : "同事看到的名字，例如 李四"}
                  />
                </label>

                {setupTokenMode === "required" && (
                  <label className="field">
                    <span>
                      初始化口令<em className="team-req" aria-hidden="true">*</em>
                      <span className="muted small">（服务器已开启口令保护，必填）</span>
                    </span>
                    <input
                      ref={setupTokenInputRef}
                      className={"input" + (setupTokenErr ? " is-error" : "")}
                      aria-label="初始化口令"
                      aria-required="true"
                      aria-invalid={!!setupTokenErr}
                      required
                      type="password"
                      autoComplete="off"
                      value={setupToken}
                      onChange={(e) => {
                        setSetupToken(e.target.value);
                        if (setupTokenErr) {
                          setSetupTokenErr(null);
                          setConnectErr(null);
                        }
                      }}
                      placeholder="请输入服务器配置的初始化口令"
                    />
                    {setupTokenErr && <small className="team-field-err" role="alert">{setupTokenErr}</small>}
                  </label>
                )}

                {setupTokenMode === "legacy_optional" && (
                  <label className="field">
                    <span>初始化口令（旧版中心兼容 · 选填）</span>
                    <input
                      ref={setupTokenInputRef}
                      className={"input" + (setupTokenErr ? " is-error" : "")}
                      aria-label="初始化口令"
                      aria-invalid={!!setupTokenErr}
                      type="password"
                      autoComplete="off"
                      value={setupToken}
                      onChange={(e) => {
                        setSetupToken(e.target.value);
                        if (setupTokenErr) {
                          setSetupTokenErr(null);
                          setConnectErr(null);
                        }
                      }}
                      placeholder="若服务器设置了初始化口令请填写，未设置可留空"
                    />
                    {setupTokenErr && <small className="team-field-err" role="alert">{setupTokenErr}</small>}
                  </label>
                )}

                <p className="muted small">
                  无需设置登录密码。初始化后可在上方列表中随时生成 16 位配对码连接其他电脑；请记住用户名以备全设备断开时在服务器恢复配对。
                </p>

                <div className="hub-deploy-box">
                  <button
                    type="button"
                    className="link small"
                    aria-expanded={deployOpen}
                    onClick={() => setDeployOpen((v) => !v)}
                  >
                    <Icon name="terminal" size={13} />
                    {deployOpen ? "收起服务器部署命令" : "还没有服务器？查看一键部署命令"}
                  </button>
                  {deployOpen && (
                    <div className="hub-deploy-panel">
                      <div className="seg">
                        <button type="button" className={cmdKind === "auto" ? "on" : ""} onClick={() => setCmdKind("auto")}>一键部署</button>
                        <button type="button" className={cmdKind === "docker" ? "on" : ""} onClick={() => setCmdKind("docker")}>源码 Docker</button>
                        <button type="button" className={cmdKind === "binary" ? "on" : ""} onClick={() => setCmdKind("binary")}>直接运行</button>
                        <button type="button" className={cmdKind === "cargo" ? "on" : ""} onClick={() => setCmdKind("cargo")}>源码运行</button>
                      </div>
                      {cmdKind === "auto" && (
                        <label className="field">
                          <span>Hub 域名</span>
                          <input
                            className="input"
                            placeholder="hub.example.com"
                            value={domain}
                            onChange={(e) => {
                              const next = e.target.value.trim().toLowerCase();
                              setDomain(next);
                              setCopiedCmd(false);
                              const nextUrl = hubInstallCommand(next) ? `https://${next}` : "";
                              if (nextUrl) setUrl(nextUrl);
                            }}
                          />
                        </label>
                      )}
                      <div className="team-cmd">
                        <code>{cmdText || "请输入完整域名，不带协议、端口或路径"}</code>
                        <button
                          type="button"
                          className="btn small"
                          disabled={!cmdText}
                          onClick={async () => {
                            if (await copyCmd(cmdText)) {
                              setCopiedCmd(true);
                              setTimeout(() => setCopiedCmd(false), 1800);
                            }
                          }}
                        >
                          <Icon name={copiedCmd ? "check" : "copy"} size={13} />
                          {copiedCmd ? "已复制" : "复制命令"}
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              </>
            )}

            {connectErr && (
              <HumanErrorCard
                hint={humanizePilotError(connectErr, "team")}
                stage="team"
                compact
                onDismiss={() => setConnectErr(null)}
              />
            )}

            <div className="team-panel-acts">
              <button type="button" className="btn primary" disabled={busy} onClick={() => void submit()}>
                {busy
                  ? "正在连接…"
                  : authMode === "pair"
                    ? "配对并连接"
                    : authMode === "register"
                      ? "免密加入团队"
                      : hubKind === "personal"
                        ? "创建个人 Hub 并连接"
                        : "创建团队 Hub 并连接"}
              </button>
            </div>
          </div>
        </div>
      </Group>

      {changingUrlTeam && (
        <ChangeHubUrlDialog
          team={changingUrlTeam}
          onClose={() => setChangingUrlTeam(null)}
          onSwitched={async () => {
            await actions.refreshSpaces();
          }}
        />
      )}
    </>
  );
}
