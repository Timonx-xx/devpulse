import { Select } from "./Select";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { api, type TaskDetail } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Group, Row } from "./Form";
import { confirmDialog } from "./Modals";

export type Binding = {
  id: string; space?: string; enabled: number; endpoint: string; sas?: string; seen?: number;
  wake_configured?: boolean;
  profile: {name?: string; sub_roles?: string[]};
  projects: {id: string; remote: number}[];
};
type Timing = {task:string; frozen?:number; lease?:number};
const request = <T,>(action:string,data:object={}) => invoke<T>("private_bot",{ action, data });

export function useBotAccess(open:boolean) {
  const [bots,setBots]=useState<Binding[]>([]);
  useEffect(()=>{
    if(open) void request<Binding[]>("list").then(list=>setBots(list??[])).catch(()=>setBots([]));
  },[open]);
  return bots;
}

export function useBotTimes(active:boolean) {
  const [times,setTimes]=useState<Record<string,Timing>>({});
  useEffect(()=>{
    if(!active) return;
    const refresh=()=>void request<Timing[]>("times").then(list=>setTimes(Object.fromEntries(list.map(t=>[t.task,t])))).catch(()=>{});
    refresh();
    const timer=setInterval(refresh,1000);
    return ()=>clearInterval(timer);
  },[active]);
  return times;
}

export function PrivateBots(){
  const projects=useStore(s=>s.projects) ?? [];
  const spaces=useStore(s=>s.spaces) ?? [];
  const [bindings,setBindings]=useState<Binding[]>([]);
  const [editing,setEditing]=useState<Binding>();
  const [selected,setSelected]=useState<string[]>([]);
  const [host,setHost]=useState("127.0.0.1");
  const [space,setSpace]=useState("");
  const [remote,setRemote]=useState(false);
  const [guide,setGuide]=useState("");
  const [busy,setBusy]=useState(false);
  const refresh=()=>request<Binding[]>("list").then(list=>setBindings(list??[]));
  useEffect(()=>{
    void refresh().catch(()=>{});
    const timer=setInterval(()=>void refresh().catch(()=>{}),3000);
    return ()=>clearInterval(timer);
  },[]);
  async function reset(b:Binding){
    if(!b.space || !await confirmDialog("重置私人 Bot 加密通道","这会删除旧中继信箱和未读密文、终止外部回合并生成新的配对命令。请重新核对六位码。")) return;
    setBusy(true);
    setGuide("");
    try {
      await request("revoke",{id:b.id});
      setEditing(undefined);
      setGuide(await request<string>("invite",{space:b.space,projects:b.projects.map(p=>p.id),remote:b.projects.every(p=>!!p.remote)}));
    } catch(e){toastError(e)}
    finally {
      setBusy(false);
      void refresh().catch(toastError);
      void actions.refreshAgents();
    }
  }
  async function run(action:string,b?:Binding){
    if(action==="revoke" && !await confirmDialog("吊销私人 Bot","将终止未完成的外部回合并删除绑定。重新使用时需要重新配对。")) return;
    setBusy(true);
    try{
      const result=await request<string>(action,{id:b?.id,sas:b?.sas,projects:selected,remote,host,space:space||null});
      if(action==="test") toast("已送达",String(result)+" ms","success");
      else setGuide(["invite","wake"].includes(action)?result:"");
      if(action==="permissions"){setEditing(undefined);setSelected([]);setRemote(false);}
      await refresh();
      await actions.refreshAgents();
    }catch(e){toastError(e)}finally{setBusy(false)}
  }
  return <Group title="私人绑定 Bot" note="仅本人可用。默认仅监听本机，离线任务会保留在信箱里。">
    {bindings.map(b=><Row key={b.id} label={b.profile.name||"等待配对"} desc={[b.endpoint,b.profile.sub_roles?.join(" · "),b.projects.map(p=>projects.find(x=>x.id===p.id)?.name+(p.remote?"（双向）":"")).join("、"),b.seen?new Date(b.seen).toLocaleString():""].filter(Boolean).join(" · ")}>
      {!b.enabled && b.sas && <button className="btn primary small" disabled={busy} onClick={()=>void run("confirm",b)}>核对并确认 {b.sas}</button>}
      {!!b.enabled && <>
        <button className="btn small" onClick={()=>{setEditing(b);setSelected(b.projects.map(p=>p.id));setRemote(b.projects.some(p=>!!p.remote));setGuide("")}}>授权</button>
        <button className="btn small" onClick={()=>void run("wake",b)}>配置唤醒</button>
        <button
          className="btn small"
          disabled={busy || b.wake_configured === false}
          title={b.wake_configured === false ? "尚未配置唤醒 Webhook，请先点击「配置唤醒」" : "发送一次测试唤醒请求"}
          onClick={()=>void run("test",b)}
        >测试</button>
      </>}
      {b.space && !!b.enabled && <button className="btn small" disabled={busy} onClick={()=>void reset(b)}>重置加密通道</button>}
      <button className="btn small" disabled={busy} onClick={()=>void run("revoke",b)}>吊销</button>
    </Row>)}
    {!editing && <Row label="连接方式">
      <Select label="Bot 通道" value={space} onChange={setSpace}
        options={[{value:"",label:"直连"},...spaces.filter(s=>s.kind==="team").map(s=>({value:s.id,label:s.name+" · 加密中继"}))]} />
      {!space && <input aria-label="本机网卡 IPv4" title="输入本机回环、局域网或 Tailscale 地址" value={host} onChange={e=>setHost(e.target.value)} />}
    </Row>}
    <Row label={editing?"修改 "+editing.profile.name+" 的授权":"授权项目"} desc="发送任务文本和去除账号信息的仓库地址。请先移除不希望共享的内容。">
      <div style={{display:"grid",gap:6}}>
        {projects.map(p=><label key={p.id}><input type="checkbox" checked={selected.includes(p.id)} onChange={e=>setSelected(e.target.checked?[...selected,p.id]:selected.filter(id=>id!==p.id))}/> {p.name}</label>)}
        {!projects.length && "请先登记项目"}
      </div>
    </Row>
    <Row label="允许反向派活" desc="允许此 Bot 在勾选项目中启动本机 Agent。强制独立工作区，审批留在桌面。">
      <input className="switch" type="checkbox" aria-label="允许反向派活" checked={remote} onChange={e=>setRemote(e.target.checked)}/>
      {editing && <button className="btn small" onClick={()=>{setEditing(undefined);setSelected([]);setRemote(false)}}>取消</button>}
      <button className="btn primary small" disabled={busy||!selected.length} onClick={()=>void run(editing?"permissions":"invite",editing)}>{editing?"保存授权":"绑定私人 Bot"}</button>
    </Row>
    {guide && (
      <div className="bot-guide-box" data-testid="bot-guide-box">
        <div className="bot-guide-head">
          <span className="small">
            {guide.includes(" pair ")
              ? "15 分钟内发给 Bot，核对双方显示的六位码"
              : "30 分钟内配置一次唤醒 Webhook"}
          </span>
          <button
            type="button"
            className="btn small"
            onClick={() => navigator.clipboard.writeText(guide).then(() => toast("已复制", "", "success")).catch(toastError)}
          >
            复制命令
          </button>
        </div>
        <textarea
          className="bot-guide-cmd"
          readOnly
          rows={3}
          aria-label="私人 Bot 配对或唤醒命令"
          value={guide}
          onFocus={(e) => e.target.select()}
        />
      </div>
    )}
  </Group>;
}

export function BotFeedback({detail,handoff}:{detail:TaskDetail;handoff?:()=>void}){
  const last=detail.turns.at(-1);
  const items=detail.items.filter(i=>i.turn_id===last?.id);
  const q=last?.status==="waiting_input"?items.filter(i=>i.payload?.type==="bot_question").at(-1)?.payload:null;
  const options:string[]=Array.isArray(q?.options)?q.options.filter((x:unknown)=>typeof x==="string"): [];
  const [picked,setPicked]=useState<string[]>([]);
  const [extra,setExtra]=useState("");
  const [diff,setDiff]=useState("");
  const [busy,setBusy]=useState(false);
  const pointers=items.find(i=>i.payload?.type==="bot_completed")?.payload.code_pointers;
  const pointer=Array.isArray(pointers)?pointers[0]:pointers;
  function choose(value:string){
    setPicked(prev=>q?.multiple?(prev.includes(value)?prev.filter(x=>x!==value):[...prev,value]):[value]);
  }
  useEffect(()=>{
    if(!q) { setPicked([]); setExtra(""); return; }
    const key=(e:KeyboardEvent)=>{
      if(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement || e.metaKey || e.ctrlKey || e.altKey)return;
      if(/^[1-4]$/.test(e.key)&&options[+e.key-1]) choose(options[+e.key-1]);
    };
    window.addEventListener("keydown",key);
    return ()=>window.removeEventListener("keydown",key);
  },[q]);
  const text=[...picked,extra.trim()].filter(Boolean).join("，");
  if(q)return <div className="banner warn" style={{display:"grid",gap:8}}>
    <strong>{String(q.text||q.question||"等待回答")}</strong>
    {options.map((o,i)=><label key={i}><input type={q.multiple?"checkbox":"radio"} checked={picked.includes(o)} onChange={()=>choose(o)}/> {i+1}. {o}</label>)}
    <input value={extra} placeholder="补充回答" onChange={e=>setExtra(e.target.value)}/>
    <button className="btn primary small" disabled={!text||busy} onClick={()=>{setBusy(true);void api.dispatch(detail.task.id,text,"auto").then(()=>{setPicked([]);setExtra("")}).catch(toastError).finally(()=>setBusy(false))}}>回答</button>
  </div>;
  if(last?.status!=="completed"||(!handoff&&!pointer))return null;
  return <div>{handoff && <button className="btn small" onClick={handoff}>审阅并生成交接胶囊</button>}{pointer && <button className="btn small" onClick={()=>request<string>("diff",{...pointer,commit_sha:pointer.commit_sha??pointer.commit,id:detail.task.id}).then(setDiff).catch(toastError)}>拉取远端分支审阅 Diff</button>}
    {diff&&<pre style={{maxHeight:260,overflow:"auto"}}>{diff}</pre>}</div>;
}
