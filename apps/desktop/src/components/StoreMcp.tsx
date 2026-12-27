import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type StoreImportedMcp } from "../api";
import type { StoreMcp } from "../api";

export function StoreMcpImport({ onChange, onName, run }: {
  onChange: (m: StoreMcp) => void; onName: (name: string) => void;
  run: (fn: () => Promise<void>) => Promise<void>;
}) {
  const [options, setOptions] = useState<StoreImportedMcp[]>([]);
  const choose = (m: StoreImportedMcp) => {
    onChange(m.template);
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
  </>;
}
