/** 逐行差异，输出 DiffView 可渲染的 unified diff；内容相同返回空串。 */
export function lineDiff(before: string, after: string, context = 3): string {
  if (before === after) return "";
  const split = (s: string) => (s ? s.replace(/\n$/, "").split("\n") : []);
  const a = split(before), b = split(after);
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const x = a.slice(head, a.length - tail), y = b.slice(head, b.length - tail);
  const ops: [" " | "-" | "+", string][] = a.slice(0, head).map((l) => [" ", l]);
  // 改动区过大时不求最小差异，整段按先删后增显示，避免卡住界面
  if (x.length * y.length > 4_000_000) {
    x.forEach((l) => ops.push(["-", l]));
    y.forEach((l) => ops.push(["+", l]));
  } else {
    const w = y.length + 1;
    const lcs = new Uint32Array((x.length + 1) * w);
    for (let i = x.length - 1; i >= 0; i--)
      for (let j = y.length - 1; j >= 0; j--)
        lcs[i * w + j] = x[i] === y[j] ? lcs[(i + 1) * w + j + 1] + 1 : Math.max(lcs[(i + 1) * w + j], lcs[i * w + j + 1]);
    let i = 0, j = 0;
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) { ops.push([" ", x[i++]]); j++; }
      else if (i < x.length && (j === y.length || lcs[(i + 1) * w + j] >= lcs[i * w + j + 1])) ops.push(["-", x[i++]]);
      else ops.push(["+", y[j++]]);
    }
  }
  a.slice(a.length - tail).forEach((l) => ops.push([" ", l]));
  // 只差末尾换行
  if (!ops.some(([k]) => k !== " ")) return "\\ 仅文件末尾换行不同";

  const near = new Uint8Array(ops.length);
  ops.forEach(([k], n) => { if (k !== " ") near.fill(1, Math.max(0, n - context), n + context + 1); });
  const out: string[] = [];
  let la = 1, lb = 1;
  for (let n = 0; n < ops.length;) {
    if (!near[n]) { la++; lb++; n++; continue; }
    const at = out.push("") - 1;
    const [sa, sb] = [la, lb];
    for (; n < ops.length && near[n]; n++) {
      const [k, l] = ops[n];
      if (k !== "+") la++;
      if (k !== "-") lb++;
      out.push(k + l);
    }
    out[at] = `@@ -${sa},${la - sa} +${sb},${lb - sb} @@`;
  }
  return out.join("\n");
}
