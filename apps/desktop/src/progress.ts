import { stripHandoff } from "./relay";
import { useEffect, useState } from "react";
import { api, type TaskDetail, type TaskGlance } from "./api";
import { runningStep } from "./liveStep";
import { actions, liveOf, useStore } from "./store";

/** 卡片只放纯文本：去掉 Markdown 记号并合并空白。 */
export function plainText(md: string) {
  return md.replace(/^\s*\|?(?:\s*:?-{3,}:?\s*\|)+.*$/gm, " ").replace(/^\s*\|.*\|\s*$/gm, (r) => r.replace(/\|/g, " ")).replace(/```[^\n]*\n?/g, " ").replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^\s*(?:#{1,6}|>|[-*+]|\d+\.)\s+/gm, "").replace(/\*\*|__|`/g, "").replace(/\s+/g, " ").trim();
}

function lastReply(detail: TaskDetail) {
  const turn = detail.turns.at(-1);
  const reply = detail.items.findLast((i) => i.turn_id === turn?.id && i.kind === "agent_message" && typeof i.payload?.text === "string");
  return reply && stripHandoff(reply.payload.text as string).trim().slice(0, 240);
}

/** 当前进展一句话：计划步骤 > 正在执行的工具 > 最近一段回复。 */
export function useProgress(id: string, local: boolean, stamp: string) {
  const live = useStore((s) => liveOf(s, id));
  const detail = useStore((s) => s.details[id]);
  const [reply, setReply] = useState<{ key: string; text?: string }>();
  const key = id + ":" + stamp;
  useEffect(() => {
    if (!local || detail) return;
    let active = true;
    api.taskDetail(id).then((d) => {
      if (active) setReply({ key, text: lastReply(d) });
    }).catch(() => { /* 仍可显示工作区概况 */ });
    return () => { active = false; };
  }, [id, key, local, detail]);
  if (!local) return;
  const plan = live.plan?.plan;
  const step = Array.isArray(plan) && plan.find((p) => p.status === "inProgress")?.step;
  const stream = Object.values(live.deltas).findLast((d) => d.kind === "agent")?.text;
  return (typeof step === "string" && step) || runningStep(live) || stream?.slice(-240) ||
    (detail ? lastReply(detail) : reply?.key === key ? reply.text : undefined);
}

/** 上次读到的结果，再次悬停时先显示旧值再刷新，避免闪动。 */
const cache = new Map<string, TaskGlance | null>();

export function useGlance(id: string, local: boolean, stamp: string) {
  const [got, setGot] = useState<{ id: string; value?: TaskGlance | null; failed?: boolean } | null>(null);
  useEffect(() => {
    if (!local) return;
    let on = true;
    api.taskGlance(id).then(
      (value) => {
        cache.set(id, value);
        if (value) actions.cacheDiffTotal?.(id, { additions: value.additions, deletions: value.deletions });
        if (on) setGot({ id, value });
      },
      () => { if (on) { cache.delete(id); setGot({ id, failed: true }); } },
    );
    return () => { on = false; };
  }, [id, local, stamp]);
  const mine = got?.id === id ? got : null;
  return { failed: !!mine?.failed, glance: mine ? mine.value : cache.get(id) };
}
