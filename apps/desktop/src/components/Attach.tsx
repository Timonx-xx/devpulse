import { Dialog } from "./Dialog";
import { useEffect, useRef, useState, type ClipboardEvent } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, type Attachment } from "../api";
import { toast, toastError } from "../store";
import { usePane } from "../pane";
import { Icon } from "./Icon";

const MAX = 10;
export const fmtSize = (n: number) => (n < 1024 ? `${n} B` : n < 1048576 ? `${Math.round(n / 1024)} KB` : `${(n / 1048576).toFixed(1)} MB`);

/** 输入框附件：选择、拖放、粘贴图片。分屏时拖入的文件只进焦点格。 */
export function useAttachments() {
  const [list, setList] = useState<Attachment[]>([]);
  const [over, setOver] = useState(false);
  const { focused } = usePane();
  const active = useRef(focused);
  active.current = focused;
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
      if (!active.current) return setOver(false);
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

function AttachmentCard({ file, onRemove }: { file: Attachment; onRemove?: (path: string) => void }) {
  const [open, setOpen] = useState(false);
  const [src, setSrc] = useState<string>();
  const [error, setError] = useState(false);
  const image = file.kind === "image";
  const media = image || /\.(mp4|m4a|webm|mov|wav|ogg|mp3)$/i.test(file.name);
  const large = file.size > 20 * 1048576;
  const load = image || open;
  useEffect(() => {
    if (large || !load) return;
    let active = true;
    api.attachPreview(file.path).then(url => { if (active) setSrc(url); }, () => { if (active) setError(true); });
    return () => { active = false; };
  }, [file.path, large, load]);
  const label = !media ? "文件" : large ? "超过 20 MB，无法预览" : error ? "预览不可用" : image ? "图片" : "音视频";
  const body = <>
    <span className="att-p">{image && src && !error ? <img src={src} alt="" onError={() => setError(true)} /> : <Icon name={image ? "image" : "file"} />}</span>
    <span className="att-t"><b>{file.name}</b><small>{label} · {fmtSize(file.size)}</small></span>
  </>;
  return <div className={"att-i " + file.kind} title={file.name}>
    {media && !large && !error ? <button className="preview-trigger" aria-label={"预览 " + file.name} onClick={() => setOpen(true)}>{body}</button> : body}
    {onRemove && <button aria-label={`移除 ${file.name}`} onClick={() => onRemove(file.path)}><Icon name="x" size={11} /></button>}
    {open && <Dialog wide title={file.name} onClose={() => { setOpen(false); if (!image) setSrc(undefined); }}>
      <div className="media-preview">{error ? "文件已移除或当前设备不支持该格式" : !src ? "加载中…" :
        src.startsWith("data:image/") ? <img src={src} alt={file.name} /> :
        src.startsWith("data:audio/") ? <audio controls src={src} onError={() => setError(true)} /> :
        <video controls playsInline src={src} onError={() => setError(true)} />}</div>
    </Dialog>}
  </div>;
}

export function AttachStrip({ list, onRemove }: { list: Attachment[]; onRemove?: (path: string) => void }) {
  return list.length ? <div className="att">{list.map(file =>
    <AttachmentCard key={file.path} file={file} onRemove={onRemove} />)}</div> : null;
}
