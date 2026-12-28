import { useState } from "react";

/** 「查看原因」：默认只留按钮，点开后才渲染原始报错，供管理员或本机用户排查。 */
export function RawReason({ lines }: { lines: string[] }) {
  const [open, setOpen] = useState(false);
  if (lines.length === 0) return null;
  return (
    <div className="feishu-raw">
      <button type="button" className="link small" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        {open ? "收起原因" : "查看原因"}
      </button>
      {open && (
        <div className="feishu-scope-alert-detail">
          {lines.map((l, i) => (
            <div key={i}>{l}</div>
          ))}
        </div>
      )}
    </div>
  );
}
