import { useEffect, useRef, useState, type ClipboardEvent } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, type Attachment } from "../api";
import { toast, toastError } from "../store";
import { Icon } from "./Icon";

const MAX = 10;
export const fmtSize = (n: number) => (n < 1024 ? `${n} B` : n < 1048576 ? `${Math.round(n / 1024)} KB` : `${(n / 1048576).toFixed(1)} MB`);

/** 输入框附件：选择、拖放、粘贴图片。同一时刻只应有一个输入框挂载它。 */
export function useAttachments() {
  const [list, setList] = useState<Attachment[]>([]);
  const [over, setOver] = useState(false);
  const cur = useRef(list);
  cur.current = list;
  const push = (more: Attachment[]) => {
    const fresh = more.filter((a) => !cur.current.some((x) => x.path === a.path));
    if (cur.current.length + fresh.length > MAX) toast("附件太多", `一次最多 ${MAX} 个，多出的没有添加`, "warn");
    cur.current = [...cur.current, ...fresh].slice(0, MAX);
    setList(cur.current);
  };
  const add = async (paths: string[]) => {
    try {
      const got = await api.attachInspect(paths);
      push(got.flatMap((r) => ("Ok" in r ? [r.Ok] : [])));
      const bad = got.flatMap((r) => ("Err" in r ? [r.Err] : []));
      if (bad.length) toast("有文件没有添加", bad.join("\n"), "warn");
    } catch (e) { toastError(e, "添加附件失败"); }
  };
  useEffect(() => {
    let off = false;
    let un: (() => void) | undefined;
    getCurrentWebview().onDragDropEvent(({ payload: p }) => {
      if (p.type === "enter" || p.type === "over") setOver(true);
      else setOver(false);
      if (p.type === "drop" && p.paths.length) add(p.paths);
    }).then((f) => (off ? f() : (un = f))).catch(() => {});
    return () => { off = true; un?.(); };
  }, []);
  return {
    list, over,
    remove: (path: string) => { cur.current = cur.current.filter((a) => a.path !== path); setList(cur.current); },
    clear: () => { cur.current = []; setList([]); },
    choose: async () => {
      const got = await open({ multiple: true, title: "添加图片或文件" }).catch((e) => (toastError(e), null));
      if (got) add(Array.isArray(got) ? got : [got]);
    },
    onPaste: (e: ClipboardEvent) => {
      const files = [...e.clipboardData.files];
      if (!files.length) return;
      e.preventDefault();
      for (const f of files) {
        if (f.size > 20 * 1048576) { toast("没有添加", `${f.name} 超过 20 MB`, "warn"); continue; }
        const r = new FileReader();
        r.onload = () => api.attachPaste(f.name || "粘贴的图片.png", String(r.result).split(",")[1] ?? "").then((a) => push([a])).catch((x) => toastError(x, "粘贴失败"));
        r.readAsDataURL(f);
      }
    },
  };
}

const thumbs = new Map<string, Promise<string | null>>();
function Thumb({ path }: { path: string }) {
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    let off = false;
    if (!thumbs.has(path)) thumbs.set(path, api.attachPreview(path).catch(() => null));
    thumbs.get(path)!.then((s) => !off && setSrc(s));
    return () => { off = true; };
  }, [path]);
  return src ? <img src={src} alt="" /> : <Icon name="image" />;
}

export function AttachStrip({ list, onRemove }: { list: Attachment[]; onRemove?: (path: string) => void }) {
  if (!list.length) return null;
  return (
    <div className="att">
      {list.map((a) => (
        <div key={a.path} className={"att-i " + a.kind} title={`${a.name} · ${fmtSize(a.size)}`}>
          <span className="att-p">{a.kind === "image" ? <Thumb path={a.path} /> : <Icon name="file" />}</span>
          <span className="att-t"><b>{a.name}</b><small>{a.kind === "image" ? "图片" : "文件"} · {fmtSize(a.size)}</small></span>
          {onRemove && <button aria-label={`移除 ${a.name}`} onClick={() => onRemove(a.path)}><Icon name="x" size={11} /></button>}
        </div>
      ))}
    </div>
  );
}
