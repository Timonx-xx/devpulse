import { useMemo, useState } from "react";
import { decodeText, fileChanges, sizeText, type FileState, type StorePack } from "../storePkg";
import { lineDiff } from "../textDiff";
import { DiffView } from "./DiffView";
import { Icon } from "./Icon";

const STATE: Record<FileState, string> = { added: "新增", changed: "修改", removed: "删除", same: "未变" };

/** 文件清单，点开查看全文；给出 `base` 时标出每个文件的变化并默认显示差异。脚本单独标出。 */
export function StoreFiles({ pack, base }: { pack: StorePack; base?: StorePack | null }) {
  const changes = useMemo(() => fileChanges(pack, base), [pack, base]);
  const main = pack.manifest.kind === "rule" ? "RULE.md" : pack.manifest.kind === "skill" ? "SKILL.md" : changes[0]?.path;
  const [sel, setSel] = useState(() => (base && changes[0]?.state !== "same" ? changes[0]?.path : main));
  const [full, setFull] = useState(!base);
  const cur = changes.find((f) => f.path === sel) ?? changes[0];
  const before = useMemo(() => (cur?.before === undefined ? "" : decodeText(cur.before)), [cur]);
  const after = useMemo(() => (cur?.after === undefined ? "" : decodeText(cur.after)), [cur]);
  const scripts = pack.manifest.files.filter((f) => f.script).length;
  const count = (s: FileState) => changes.filter((f) => f.state === s).length;
  const summary = (["added", "changed", "removed", "same"] as const).filter(count).map((s) => `${STATE[s]} ${count(s)}`).join(" · ");
  const text = cur?.state === "removed" ? before : after;
  return (
    <>
      {scripts > 0 && <div className="banner warn"><Icon name="alert" /><span className="banner-t">包含 {scripts} 个脚本，请逐个查看。脚本标记只作提醒，不代表已通过安全检查。</span></div>}
      {pack.manifest.mcp?.transport === "stdio" && <div className="banner warn"><Icon name="alert" /><span className="banner-t">这个 MCP 会在使用者的电脑上以其本人权限运行命令，请核对命令与版本号。</span></div>}
      {changes.length > 0 && (
        <div className="store-pack">
          <div className="store-files" role="group" aria-label="文件清单">
            {changes.map((f) => (
              <button key={f.path} type="button" className={f === cur ? "on" : ""} aria-pressed={f === cur} title={f.path} onClick={() => setSel(f.path)}>
                <Icon name={f.script ? "terminal" : "file"} size={13} /><span>{f.path}</span>{f.script && <em>脚本</em>}
                {base && <i className={"store-ch " + f.state}>{STATE[f.state]}</i>}<small>{sizeText(f.size)}</small>
              </button>
            ))}
          </div>
          <div className="store-body">
            <div className="store-body-h">
              <span className="muted small">{base ? summary : `共 ${changes.length} 个文件`}</span>
              {base && (
                <div className="seg" role="group" aria-label="查看方式">
                  <button type="button" className={full ? "" : "on"} aria-pressed={!full} onClick={() => setFull(false)}>差异</button>
                  <button type="button" className={full ? "on" : ""} aria-pressed={full} onClick={() => setFull(true)}>全文</button>
                </div>
              )}
            </div>
            {before === null || after === null ? <pre className="out">非文本文件，无法预览</pre>
              : full ? <pre className="out">{text}</pre>
              : <div className="store-diff"><DiffView diff={lineDiff(before, after)} /></div>}
          </div>
        </div>
      )}
    </>
  );
}
