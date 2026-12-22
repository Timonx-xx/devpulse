/** 极简 unified diff 渲染（行号 + 增删着色）。 */
export function DiffView({ diff }: { diff: string }) {
  if (!diff.trim()) return <div className="muted pad">没有差异</div>;
  const rows: { cls: string; a: string; b: string; text: string }[] = [];
  let a = 0, b = 0;
  for (const line of diff.split("\n")) {
    if (line.startsWith("@@")) {
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(line);
      if (m) { a = +m[1]; b = +m[2]; }
      rows.push({ cls: "hunk", a: "", b: "", text: line });
    } else if (/^(diff --git|index |--- |\+\+\+ |new file|deleted file|similarity|rename |old mode|new mode)/.test(line)) {
      rows.push({ cls: "meta", a: "", b: "", text: line });
    } else if (line.startsWith("+")) {
      rows.push({ cls: "add", a: "", b: String(b++), text: line });
    } else if (line.startsWith("-")) {
      rows.push({ cls: "del", a: String(a++), b: "", text: line });
    } else if (line.startsWith("\\")) {
      rows.push({ cls: "meta", a: "", b: "", text: line });
    } else {
      rows.push({ cls: "", a: String(a++), b: String(b++), text: line });
    }
  }
  return (
    <div className="diff">
      {rows.map((r, i) => (
        <div key={i} className={"dl " + r.cls}>
          <span className="ln">{r.a}</span>
          <span className="ln">{r.b}</span>
          <span className="dt">{r.text || " "}</span>
        </div>
      ))}
    </div>
  );
}
