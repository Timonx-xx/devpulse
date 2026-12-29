import { useEffect, useRef, useState } from "react";
import { api, onHubEvent, type TeamActivityItem } from "../api";
import type { ActivityScope } from "../activityFeed";
import type { ActivityStatus } from "../components/TeamActivityFeed";

/** 概览的团队动态：切换空间或范围后，旧请求晚返回也不会覆盖新结果。 */
export function useTeamActivity(spaceId: string | null, connected: boolean, scope: ActivityScope) {
  const key = `${spaceId}|${scope}`;
  const [data, setData] = useState<{ key: string; items: TeamActivityItem[]; status: ActivityStatus }>({ key: "", items: [], status: "loading" });
  const reload = useRef<() => void>(() => {});
  useEffect(() => {
    reload.current = () => {};
    if (!spaceId || !connected) return;
    let off = false;
    let seq = 0;
    const load = () => {
      const mine = ++seq;
      api.hub("GET", `/api/activity?limit=60&view=tree&scope=${scope}`, undefined, spaceId)
        .then((r) => { if (!off && mine === seq) setData({ key, items: r?.activity ?? [], status: "ready" }); })
        .catch(() => { if (!off && mine === seq) setData((d) => ({ key, items: d.key === key ? d.items : [], status: "error" })); });
    };
    reload.current = load;
    load();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const un = onHubEvent((ev) => {
      if (
        ev.space_id === spaceId &&
        (ev.kind === "event" ||
          (ev.kind === "signal" && ["capsules.updated", "kb.updated", "projects.updated"].includes(ev.topic)) ||
          (ev.kind === "stream_status" && ev.mode === "sse"))
      ) {
        clearTimeout(timer);
        timer = setTimeout(load, 150);
      }
    });
    return () => {
      off = true;
      clearTimeout(timer);
      un.then((f) => f());
    };
  }, [key, spaceId, connected, scope]);
  const current = data.key === key;
  return {
    items: current ? data.items : [],
    status: (!connected ? "offline" : current ? data.status : "loading") as ActivityStatus,
    retry: () => reload.current(),
  };
}
