import type { StoreFinding } from "../api";
import { Icon } from "./Icon";

const TYPE: Record<string, string> = { secret: "密钥", ip: "IP 地址", device: "设备标识", script: "危险命令", injection: "提示词注入" };

/** 安全扫描结果：只有位置与类别，不显示命中的原文。 */
export function StoreFindings({ list }: { list: StoreFinding[] }) {
  if (!list.length) return <p className="muted small">本机扫描没有命中已知的密钥、IP、设备标识、危险命令或提示词注入。</p>;
  const block = list.filter((f) => f.level === "block").length;
  const warn = list.length - block;
  return (
    <>
      <div className="banner warn"><Icon name="alert" /><span className="banner-t">
        {block ? `安全扫描命中 ${block} 处拦截项，处理后才能上架${warn ? `；另有 ${warn} 条提醒` : ""}` : `安全扫描有 ${warn} 条提醒，请逐条核对`}
      </span></div>
      <ul className="store-finds" aria-label="安全扫描结果">
        {list.map((f, i) => (
          <li key={i}>
            <span className={"pill " + (f.level === "block" ? "team-pill-danger" : "team-st-warn")} style={{ flex: "none" }}>{f.level === "block" ? "拦截" : "提醒"}</span>
            <span>{f.label}</span>
            <small>{TYPE[f.kind] ?? f.kind} · {f.path}{f.line > 0 && ` 第 ${f.line} 行`}</small>
          </li>
        ))}
      </ul>
    </>
  );
}
