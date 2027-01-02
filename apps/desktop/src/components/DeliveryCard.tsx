import { acceptanceOpen } from "../acceptance";
import { useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { AcceptanceBrief, TaskGlance } from "../api";
import { copyTextToClipboard } from "../diagnostics";
import { deliveryUrl } from "../remoteUrl";
import { toastError } from "../store";
import { Icon, type IconName } from "./Icon";

/** 五格增删比例条。 */
export function DiffStat({ add, del }: { add: number; del: number }) {
  const total = add + del;
  const a = total ? Math.min(5 - (del ? 1 : 0), Math.max(add ? 1 : 0, Math.round((add / total) * 5))) : 0;
  return <span className="dstat" aria-hidden="true">{[0, 1, 2, 3, 4].map((i) => <i key={i} className={!total ? "" : i < a ? "a" : "d"} />)}</span>;
}

/** 增删行数加比例条。 */
export function DiffCount({ add, del }: { add: number; del: number }) {
  return <span className="thc-n"><b className="add">+{add.toLocaleString()}</b><b className="del">−{del.toLocaleString()}</b><DiffStat add={add} del={del} /></span>;
}

type Delivery = { tone: "dirty" | "unpushed" | "pushed" | "merged"; icon: IconName; label: string; note: string };

/** Git 四态：运行中也展示，与任务进展互不覆盖。 */
export function deliveryOf(g: TaskGlance, acceptance?: AcceptanceBrief | null): Delivery | null {
  const own = !!g.branch && g.branch !== g.target_ref;
  switch (g.git_state) {
    case "dirty": return { tone: "dirty", icon: "gitDirty", label: `${Math.max(1, g.dirty_files ?? g.files ?? 1)} 个文件未提交`, note: g.commits > 0 ? `分支上已有 ${g.commits} 次提交` : "改动只在这台电脑的工作区" };
    case "unpushed": return { tone: "unpushed", icon: "gitUnpushed", label: `${Math.max(1, g.commits_ahead ?? g.commits ?? 1)} 个本地提交待推送`, note: "只在这台电脑上，推送后其他人才能看到" };
    case "merged": return { tone: "merged", icon: "merge", label: g.target_ref ? `已合并至 ${g.target_ref}` : "已合并", note: acceptance && acceptanceOpen(acceptance) ? `合并不代表核验通过：${acceptance.headline}` : "可以归档这个任务" };
    case "pushed": return { tone: "pushed", icon: "gitPushed", label: "已提交并推送", note: own && g.target_ref ? `还没有合并到 ${g.target_ref}` : "已与远端同步" };
    // 旧版本返回的数据没有交付状态，有提交时仍给出数量
    case undefined: return g.commits > 0 && g.last_commit ? { tone: "unpushed", icon: "gitUnpushed", label: `${g.commits} 个本地提交`, note: "" } : null;
    default: return null;
  }
}

/** 卡片内的小按钮：仅供鼠标快捷操作，不抢走任务行的焦点。 */
export function CopyButton({ text, label }: { text: string; label: string }) {
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const t = setTimeout(() => setDone(false), 1200);
    return () => clearTimeout(t);
  }, [done]);
  return (
    <button type="button" className="thc-act" tabIndex={-1} title={done ? "已复制" : label} aria-label={done ? "已复制" : label}
      onClick={() => { copyTextToClipboard(text).then((ok) => (ok ? setDone(true) : toastError("复制失败"))); }}>
      <Icon name={done ? "check" : "copy"} size={13} />
    </button>
  );
}

/** 分支 → 目标分支。 */
export function BranchLine({ branch, target, url, copy }: { branch: string; target?: string | null; url?: string | null; copy?: boolean }) {
  const open = url?.includes("/compare/") ? "在浏览器中对比分支" : "在浏览器中打开仓库";
  return (
    <div className="thc-line thc-br"><Icon name="branch" size={13} /><code className="br-c" title={branch}>{branch}</code>
      {copy && <CopyButton text={branch} label="复制分支名" />}
      {target && <><span className="thc-to" aria-label="目标分支">→</span><code className="thc-target">{target}</code></>}
      {url && <button type="button" className="thc-act" tabIndex={-1} title={open} aria-label={open} onClick={() => { openUrl(url).catch(toastError); }}><Icon name="external" size={13} /></button>}
    </div>
  );
}

/** 改动卡：未提交文件数、增删行、分支去向、最近提交与工作区状态。悬浮卡与任务页右侧栏共用。 */
export function DeliveryCard({ glance, branch, remoteUrl }: { glance: TaskGlance; branch: string | null; remoteUrl?: string | null }) {
  const d = deliveryOf(glance);
  if (!d) return null;
  const target = glance.target_ref && glance.target_ref !== branch ? glance.target_ref : null;
  const commit = glance.commits > 0 ? glance.last_commit : null;
  const changed = glance.files > 0 || glance.additions + glance.deletions > 0;
  return (
    <div className={"thc-box thc-git " + d.tone}>
      <div className="thc-st"><Icon name={d.icon} size={14} /><span className="thc-label">{d.label}</span>{changed && <DiffCount add={glance.additions} del={glance.deletions} />}</div>
      {branch && <BranchLine branch={branch} target={target} copy url={deliveryUrl(remoteUrl ?? null, branch, target, d.tone === "pushed")} />}
      {commit && <div className="thc-line"><Icon name="commit" size={13} /><code>{commit.short}</code><span>{commit.subject}</span><CopyButton text={commit.hash} label="复制提交号" /></div>}
      {d.note && <div className="thc-note">{d.note}</div>}
    </div>
  );
}
