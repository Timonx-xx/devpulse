import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type StoreImportedMcp } from "../api";
import { decodeText, encodeText } from "../storePkg";

type Fields = { transport: "stdio" | "http"; command: string; args: string; url: string; keys: string };
function fields(m?: Partial<StoreImportedMcp>): Fields {
  return { transport: m?.transport ?? "stdio", command: m?.command ?? "", url: m?.url ?? "",
    args: m?.args?.join("\n") ?? "", keys: m?.env_keys?.join("\n") ?? "" };
}

export function initialMcp(content?: string): Fields {
  if (!content) return fields();
  try { return fields(JSON.parse(decodeText(content) ?? "")); }
  catch { return fields(); }
}

export function mcpFile(m: Fields) {
  const env_keys = m.keys.split(/\s+/).filter(Boolean);
  const data = m.transport === "stdio"
    ? { transport: m.transport, command: m.command.trim(), args: m.args === "" ? [] : m.args.split("\n"), env_keys }
    : { transport: m.transport, url: m.url.trim(), env_keys };
  return { path: "mcp.json", content: encodeText(JSON.stringify(data, null, 2)) };
}

export function StoreMcp({ value, onChange, onName, run }: {
  value: Fields; onChange: (m: Fields) => void; onName: (name: string) => void;
  run: (fn: () => Promise<void>) => Promise<void>;
}) {
  const [options, setOptions] = useState<StoreImportedMcp[]>([]);
  const choose = (m: StoreImportedMcp) => {
    onChange(fields(m));
    onName(m.name);
    setOptions([]);
  };
  const pick = () => run(async () => {
    const path = await open({ multiple: false, filters: [{ name: "MCP JSON", extensions: ["json"] }] });
    if (!path || Array.isArray(path)) return;
    const list = await api.storeReadMcp(path);
    if (list.length === 1) choose(list[0]);
    else setOptions(list);
  });
  return <>
    <button className="btn small" onClick={pick}>导入 JSON 配置</button>
    <p className="muted small">仅提取命令与参数或服务地址，以及环境变量键名。请检查参数和地址，移除凭据后再发布。</p>
    {options.length > 0 && <div className="team-bar">选择一个服务
      {options.map((m) => <button className="btn small" key={m.name} onClick={() => choose(m)}>{m.name}</button>)}
    </div>}
    <div className="seg" role="group" aria-label="传输方式">
      {(["stdio", "http"] as const).map((transport) => <button key={transport} className={value.transport === transport ? "on" : ""}
        aria-pressed={value.transport === transport} onClick={() => onChange({ ...value, transport })}>{transport === "stdio" ? "本地命令" : "HTTP"}</button>)}
    </div>
    {value.transport === "stdio" ? <>
      <label className="field"><span>启动命令</span><input className="input block" placeholder="npx" value={value.command} onChange={(e) => onChange({ ...value, command: e.target.value })} /></label>
      <label className="field"><span>参数（每行一个，保留空格）</span><textarea className="input" rows={4} value={value.args} onChange={(e) => onChange({ ...value, args: e.target.value })} /></label>
    </> : <label className="field"><span>服务地址</span><input className="input block" placeholder="https://example.org/mcp" value={value.url} onChange={(e) => onChange({ ...value, url: e.target.value })} /></label>}
    <label className="field"><span>环境变量键名（每行一个，不填值）</span><textarea className="input" rows={3} placeholder="API_KEY" value={value.keys} onChange={(e) => onChange({ ...value, keys: e.target.value })} /></label>
  </>;
}
