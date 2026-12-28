import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { errText, type FeishuDocProbe } from "../api";
import { toastError } from "../store";
import { humanizeFeishuText } from "../feishuText";
import { copyFeishuText } from "../feishuFlow";
import { Icon } from "./Icon";
import { Waiting } from "./FeishuWizard";

export type ProbeState = "idle" | "checking" | "ok" | "blocked" | "unknown";

const looksLikeDoc = (url: string) => /^https?:\/\/[^\s]+\/(base|docx|docs|sheets|wiki)\/\w+/.test(url.trim());

/**
 * 关联飞书文档的两步微向导：先把机器人加进文档，再粘贴链接，停顿即自动核验。
 * 核验只读，不保存；旧版团队中心不支持核验时不阻断关联。
 */
export function FeishuDocProbeField({ value, onChange, botName, fallback = "你的飞书机器人", probe, onState, canOpenConsole, scopesJson, onRescan, autoFocus }: {
  value: string;
  onChange: (v: string) => void;
  /** 飞书里能搜到的真名；不确定时留空。 */
  botName?: string | null;
  fallback?: string;
  probe: (url: string) => Promise<FeishuDocProbe | null>;
  onState?: (s: ProbeState, p: FeishuDocProbe | null) => void;
  /** 能进飞书后台的人（本机用户或团队管理员）。 */
  canOpenConsole: boolean;
  scopesJson?: unknown;
  /** 个人版旧机器人缺少读取权限时，可重新扫码。 */
  onRescan?: () => void;
  autoFocus?: boolean;
}) {
  const [state, setState] = useState<ProbeState>("idle");
  const [result, setResult] = useState<FeishuDocProbe | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const seq = useRef(0);
  const checked = useRef("");
  const name = botName?.trim() || "";
  const settle = (s: ProbeState, p: FeishuDocProbe | null) => { setState(s); setResult(p); onState?.(s, p); };

  const run = async (force = false) => {
    const url = value.trim();
    if (!looksLikeDoc(url) || (!force && checked.current === url)) return;
    checked.current = url;
    const id = ++seq.current;
    setNote(null);
    settle("checking", null);
    try {
      const p = await probe(url);
      if (id !== seq.current) return;
      if (typeof p?.ok !== "boolean") settle("unknown", null);
      else settle(p.ok ? "ok" : "blocked", p);
    } catch (e) {
      if (id !== seq.current) return;
      setNote(humanizeFeishuText(errText(e)));
      settle("unknown", null);
    }
  };

  useEffect(() => {
    seq.current++;
    checked.current = "";
    setNote(null);
    settle("idle", null);
    if (!looksLikeDoc(value)) return;
    const t = window.setTimeout(() => void run(), 500);
    return () => window.clearTimeout(t);
  }, [value]);

  const again = <button type="button" className="btn small" onClick={() => run(true)}>我已处理，重新检测</button>;
  const openDoc = (label: string) => (
    <button type="button" className="btn small primary" onClick={() => openUrl(value.trim()).catch((e) => toastError(e, "打开失败"))}>
      <Icon name="external" size={13} />{label}
    </button>
  );
  const scopesBtn = Boolean(scopesJson) && (
    <button type="button" className="btn small" onClick={() => copyFeishuText(JSON.stringify(scopesJson, null, 2), "在飞书后台「权限管理」批量导入")}>
      <Icon name="copy" size={13} />复制权限清单
    </button>
  );

  return (
    <div className="fw-doc" data-testid="feishu-doc-probe">
      <div className="fw-doc-step">
        <i>1</i>
        <div>
          <b>先把机器人加进文档，就像拉同事进来一样</b>
          <p className="small muted">
            打开那篇表格或文档：右上角「···」→「更多」→「添加文档应用」→ 搜索{name ? <>「<b>{name}</b>」</> : fallback}，权限选「可编辑」（只看不回写选「可阅读」）。
          </p>
          {name && (
            <button type="button" className="btn small" onClick={() => copyFeishuText(name, "在「添加文档应用」里粘贴搜索")}>
              <Icon name="copy" size={13} />复制机器人名
            </button>
          )}
        </div>
      </div>
      <div className="fw-doc-step">
        <i>2</i>
        <div>
          <b>粘贴链接，自动检查能不能读</b>
          <input
            className="input"
            aria-label="飞书文档链接"
            autoFocus={autoFocus}
            value={value}
            onChange={(e) => onChange(e.target.value)}
            onBlur={() => void run()}
            placeholder="https://xxx.feishu.cn/base/... 或 /docx/... /sheets/... /wiki/..."
          />
          {state === "checking" && <Waiting>正在检查这篇文档…</Waiting>}
          {state === "ok" && result && (
            <div className="fw-ok" role="status">
              <Icon name="checkCircle" size={15} />
              <span>
                已识别{result.title ? `《${result.title}》` : "这篇文档"}（{[
                  result.subtable_count ? `含 ${result.subtable_count} 张子表` : null,
                  result.can_write === true ? "可读写" : result.can_write === false ? "只能查看" : "可读取",
                ].filter(Boolean).join(" · ")}）
              </span>
            </div>
          )}
          {state === "ok" && result?.can_write === false && (
            <p className="small muted">认领后不会自动改状态；需要回写时，把机器人的权限改成「可编辑」。</p>
          )}
          {state === "blocked" && result?.status === "missing_app_scope" && (
            <div className="fw-rescue" data-testid="probe-scope">
              <b>这个机器人还没有读取文档的权限</b>
              {canOpenConsole ? (
                <>
                  <p className="small">保留原机器人：到飞书后台「权限管理」导入权限清单，再点「发布」，已加入的群不受影响。</p>
                  <div className="fw-acts">
                    {result.fix_url && (
                      <button type="button" className="btn small primary" onClick={() => openUrl(result.fix_url!).catch((e) => toastError(e, "打开失败"))}>
                        <Icon name="external" size={13} />保留原机器人，去补开权限
                      </button>
                    )}
                    {scopesBtn}
                    {onRescan && <button type="button" className="btn small" onClick={onRescan}>重新扫码生成新机器人</button>}
                    {again}
                  </div>
                </>
              ) : (
                <div className="fw-acts"><span className="small">请团队管理员在「设置 → 飞书」里点「一键体检」补齐权限。</span>{again}</div>
              )}
            </div>
          )}
          {state === "blocked" && result?.status !== "missing_app_scope" && (
            <div className="fw-rescue" data-testid="probe-missing">
              <b>{result?.status === "missing_collaborator" ? `还没在这篇文档里看到${name ? `「${name}」` : "机器人"}` : "暂时读不到这篇文档，请确认链接有效、机器人已加进去"}</b>
              <div className="fw-acts">{openDoc("打开这篇文档去添加")}{again}</div>
            </div>
          )}
          {state === "unknown" && (
            <p className="small muted">{note ? `没能提前检查：${note}` : "没能提前检查"}，可以直接关联，同步时会再确认。</p>
          )}
        </div>
      </div>
    </div>
  );
}
