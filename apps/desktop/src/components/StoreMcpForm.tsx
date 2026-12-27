import type { StoreMcp, StoreMcpVar } from "../api";
import { Icon } from "./Icon";

function Vars({ label, name, list, onChange }: { label: string; name: string; list: StoreMcpVar[]; onChange: (l: StoreMcpVar[]) => void }) {
  const set = (i: number, v: Partial<StoreMcpVar>) => onChange(list.map((x, n) => (n === i ? { ...x, ...v } : x)));
  return (
    <div className="field"><span>{label}</span>
      <div className="store-vars">
        {list.map((v, i) => (
          <div key={i}>
            <input className="input" aria-label={name} placeholder={name} maxLength={64} value={v.key} onChange={(e) => set(i, { key: e.target.value.trim() })} />
            <input className="input" aria-label="用途" placeholder="用途，例如：只读账号连接串" maxLength={200} value={v.note} onChange={(e) => set(i, { note: e.target.value })} />
            <label><input type="checkbox" checked={v.required} onChange={(e) => set(i, { required: e.target.checked })} />必填</label>
            <button type="button" className="btn icon ghost" aria-label={`移除 ${v.key || name}`} onClick={() => onChange(list.filter((_, n) => n !== i))}><Icon name="x" size={13} /></button>
          </div>
        ))}
        <div><button type="button" className="btn small" onClick={() => onChange([...list, { key: "", note: "", required: true }])}><Icon name="plus" size={13} />添加{name === "变量名" ? "变量" : "请求头"}</button></div>
      </div>
    </div>
  );
}

/** MCP 模板表单。只收变量名，没有填值的地方。 */
export function StoreMcpForm({ value: m, onChange }: { value: StoreMcp; onChange: (m: StoreMcp) => void }) {
  const http = m.transport === "http";
  const set = (v: Partial<StoreMcp>) => onChange({ ...m, ...v });
  return (
    <>
      <div className="seg" role="group" aria-label="连接方式">
        <button type="button" className={http ? "" : "on"} aria-pressed={!http} onClick={() => set({ transport: "stdio", url: "", headers: [] })}>在本机启动命令</button>
        <button type="button" className={http ? "on" : ""} aria-pressed={http} onClick={() => set({ transport: "http", command: "", args: [] })}>网络地址</button>
      </div>
      <p className="muted small">不要填写密钥。需要填值的位置写成 <code>{"${变量名}"}</code>，并在下面列出变量，由使用者在自己电脑上填写。</p>
      {http ? (
        <label className="field"><span>地址</span><input className="input block" aria-label="地址" placeholder="https://" value={m.url} onChange={(e) => set({ url: e.target.value.trim() })} /></label>
      ) : (
        <>
          <label className="field"><span>启动命令</span><input className="input block" aria-label="启动命令" placeholder="npx" value={m.command} onChange={(e) => set({ command: e.target.value.trim() })} /></label>
          <label className="field"><span>参数（每行一个，建议写明版本号）</span><textarea className="input" aria-label="参数" rows={5} value={m.args.join("\n")} onChange={(e) => set({ args: e.target.value ? e.target.value.split("\n") : [] })} /></label>
        </>
      )}
      <Vars label="变量" name="变量名" list={m.env} onChange={(env) => set({ env })} />
      {http && <Vars label="请求头" name="请求头名称" list={m.headers} onChange={(headers) => set({ headers })} />}
    </>
  );
}
