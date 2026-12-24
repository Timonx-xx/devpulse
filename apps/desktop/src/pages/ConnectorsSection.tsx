import { useEffect, useState, type ComponentType } from "react";
import { toast, toastError } from "../store";
import { Group } from "../components/Form";
import { Icon, type IconName } from "../components/Icon";
import { pdsConnector } from "./PdsSection";
import { grafanaConnector } from "./GrafanaSection";

export interface ConnectorStatus {
  enabled: boolean;
  /** 必填项是否齐备；未齐备时打开开关会先进入配置页。 */
  configured: boolean;
  tone: "ok" | "warn" | "off";
  text: string;
}

/** 新增连接器：实现本接口并加入 CONNECTORS，列表、开关与配置入口自动生成。 */
export interface ConnectorDef {
  id: string;
  name: string;
  icon: IconName;
  desc: string;
  status: () => Promise<ConnectorStatus>;
  setEnabled: (enabled: boolean) => Promise<ConnectorStatus>;
  Config: ComponentType;
}

const CONNECTORS: ConnectorDef[] = [pdsConnector, grafanaConnector];

const DOT = { ok: "dot-ok", warn: "dot-w", off: "dot-off" } as const;

/** 设置页「连接器」：外部数据源列表，点「配置」进入单个连接器的详情。 */
export function ConnectorsSection() {
  const [openId, setOpenId] = useState<string | null>(null);
  const current = CONNECTORS.find((c) => c.id === openId);

  if (current) {
    return (
      <>
        <div className="conn-back">
          <button className="btn small" autoFocus onClick={() => setOpenId(null)}>
            <Icon name="chevron" size={13} className="conn-back-i" />全部连接器
          </button>
          <b>{current.name}</b>
        </div>
        <current.Config />
      </>
    );
  }

  return (
    <Group note="连接器为 Agent 提供外部数据，默认全部关闭。Apifox 接口摘要目前在「项目知识库」中按项目导入。">
      {CONNECTORS.map((c) => <ConnectorCard key={c.id} def={c} onConfigure={() => setOpenId(c.id)} />)}
    </Group>
  );
}

function ConnectorCard({ def, onConfigure }: { def: ConnectorDef; onConfigure: () => void }) {
  const [st, setSt] = useState<ConnectorStatus | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    def.status().then(setSt).catch((e) => { setFailed(true); toastError(e, `读取 ${def.name} 配置失败`); });
  }, [def]);

  const toggle = async (next: boolean) => {
    if (next && !st?.configured) {
      toast(`请先配置 ${def.name}`, "填好连接信息后即可开启", "info");
      onConfigure();
      return;
    }
    setBusy(true);
    try {
      setSt(await def.setEnabled(next));
      toast(next ? `已开启 ${def.name}` : `已关闭 ${def.name}`, undefined, next ? "success" : "info");
    } catch (e) {
      toastError(e, next ? `开启 ${def.name} 失败` : `关闭 ${def.name} 失败`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fr conn-card">
      <span className="conn-ic"><Icon name={def.icon} size={18} /></span>
      <div className="fr-t">
        <b>{def.name}</b>
        <small>{def.desc}</small>
        <span className="conn-st">
          <span className={"dot " + DOT[st?.tone ?? "off"]} />{st?.text ?? (failed ? "读取失败" : "读取中…")}
        </span>
      </div>
      <button className="btn small" aria-label={`配置 ${def.name}`} onClick={onConfigure}>配置</button>
      <input
        type="checkbox"
        className="switch"
        aria-label={`启用 ${def.name}`}
        disabled={busy || !st}
        checked={st?.enabled ?? false}
        onChange={(e) => toggle(e.target.checked)}
      />
    </div>
  );
}
