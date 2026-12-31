import { useEffect, useState } from "react";

/** 运行时长：0:51 / 12:03 / 1:04:09。 */
export function clock(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const p = (n: number) => String(n).padStart(2, "0");
  const h = Math.floor(s / 3600);
  return h ? `${h}:${p(Math.floor(s / 60) % 60)}:${p(s % 60)}` : `${Math.floor(s / 60)}:${p(s % 60)}`;
}

/** 等宽的运行时长：00:12:34，用于并排的运行卡。 */
export const clockHms = (ms: number) => ["00", ...clock(ms).split(":")].slice(-3).map((x) => x.padStart(2, "0")).join(":");

/** 累计时长：45 秒 / 12 分钟 / 3.5 小时。 */
export function span(ms: number): string {
  if (ms < 60_000) return `${Math.round(ms / 1000)} 秒`;
  if (ms < 3_600_000) return `${Math.round(ms / 60_000)} 分钟`;
  return `${(ms / 3_600_000).toFixed(1)} 小时`;
}

/** Token 数：9,876 / 3.7万 / 120万 / 1.2亿。 */
export function fmtTok(n: number): string {
  if (n < 10_000) return Math.round(n).toLocaleString();
  if (n < 1e8) return `${(n / 1e4).toFixed(n < 1e6 ? 1 : 0).replace(/\.0$/, "")}万`;
  return `${(n / 1e8).toFixed(1).replace(/\.0$/, "")}亿`;
}

/** 每秒刷新一次的当前时间；on 为 false 时不启动计时器。 */
export function useNow(on: boolean): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!on) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [on]);
  return now;
}
