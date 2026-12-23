import { useState, useSyncExternalStore, type ReactNode } from "react";
import { Dialog } from "./Dialog";

type Req =
  | { id: number; kind: "confirm"; title: string; body?: ReactNode; okText?: string; danger?: boolean; resolve: (v: boolean) => void }
  | { id: number; kind: "prompt"; title: string; body?: ReactNode; value: string; okText?: string; multiline?: boolean; resolve: (v: string | null) => void };

let queue: Req[] = [];
let seq = 1;
const subs = new Set<() => void>();
const emit = () => subs.forEach((f) => f());

export function confirmDialog(title: string, body?: ReactNode, opts?: { okText?: string; danger?: boolean }): Promise<boolean> {
  return new Promise((resolve) => {
    queue = [...queue, { id: seq++, kind: "confirm", title, body, ...opts, resolve }];
    emit();
  });
}

export function promptDialog(title: string, value = "", opts?: { okText?: string; body?: ReactNode; multiline?: boolean }): Promise<string | null> {
  return new Promise((resolve) => {
    queue = [...queue, { id: seq++, kind: "prompt", title, value, ...opts, resolve }];
    emit();
  });
}

function close(id: number) {
  queue = queue.filter((q) => q.id !== id);
  emit();
}

export function ModalHost() {
  const q = useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => queue);
  const top = q[0];
  if (!top) return null;
  return top.kind === "confirm" ? <ConfirmView key={top.id} req={top} /> : <PromptView key={top.id} req={top} />;
}

function ConfirmView({ req }: { req: Extract<Req, { kind: "confirm" }> }) {
  const done = (v: boolean) => {
    req.resolve(v);
    close(req.id);
  };
  return (
    <Dialog
      title={req.title}
      onClose={() => done(false)}
      actions={
        <>
          <button className="btn" onClick={() => done(false)}>取消</button>
          <button className={"btn primary" + (req.danger ? " danger" : "")} autoFocus onClick={() => done(true)}>{req.okText ?? "确定"}</button>
        </>
      }
    >
      {req.body}
    </Dialog>
  );
}

function PromptView({ req }: { req: Extract<Req, { kind: "prompt" }> }) {
  const [v, setV] = useState(req.value);
  const done = (val: string | null) => {
    req.resolve(val);
    close(req.id);
  };
  return (
    <Dialog
      title={req.title}
      onClose={() => done(null)}
      actions={
        <>
          <button className="btn" onClick={() => done(null)}>取消</button>
          <button className="btn primary" onClick={() => done(v)}>{req.okText ?? "确定"}</button>
        </>
      }
    >
      {req.body}
      {req.multiline ? (
        <textarea className="input" rows={5} autoFocus value={v} onChange={(e) => setV(e.target.value)} />
      ) : (
        <input className="input block" autoFocus value={v} onChange={(e) => setV(e.target.value)} onKeyDown={(e) => e.key === "Enter" && done(v)} />
      )}
    </Dialog>
  );
}
