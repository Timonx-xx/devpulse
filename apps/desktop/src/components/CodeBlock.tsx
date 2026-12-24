import hljs from "highlight.js/lib/common";
import dos from "highlight.js/lib/languages/dos";
import { useState } from "react";

hljs.registerLanguage("dos", dos);
hljs.registerAliases("cmd", { languageName: "dos" });

export function codeHtml(text: string, lang: string) {
  const language = /^[\w+#.-]{1,32}$/.test(lang) ? lang.toLowerCase() : "text";
  const body = text.length <= 32000 && hljs.getLanguage(language)
    ? hljs.highlight(text, { language, ignoreIllegals: true }).value
    : text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  return `<div class="snippet"><div class="snippet-head"><span>${language}</span><button type="button" class="copy-code">复制</button></div><pre><code>${body}</code></pre></div>`;
}

export async function copySnippet(button: HTMLElement) {
  const code = button.closest(".snippet")?.querySelector("pre code");
  if (!code) return;
  try {
    await navigator.clipboard.writeText(code.textContent ?? "");
    button.textContent = "已复制";
  } catch {
    button.textContent = "复制失败";
  }
  setTimeout(() => { button.textContent = "复制"; }, 1600);
}

export function outputPreview(value: unknown) {
  if (typeof value !== "string" || !value) return "（无输出）";
  if (value.includes("\0") || /\uFFFD{4}/.test(value)) return "二进制输出，已省略";
  const sample = value.slice(0, 16000).split("\n", 240).join("\n");
  return sample.length < value.length ? sample + "\n… 输出已截断，省略 " + (value.length - sample.length).toLocaleString() + " 个字符" : sample;
}

export function CommandBody({ command, output }: { command: string; output: unknown }) {
  const [show, setShow] = useState(true);
  const lang = /(?:^|[\\/])cmd(?:\.exe)?\s/i.test(command) ? "cmd" : /(?:pwsh|powershell)/i.test(command) ? "powershell" : "bash";
  return <div className="command-body">
    <div onClick={e => { const b = (e.target as HTMLElement).closest<HTMLElement>(".copy-code"); if (b) void copySnippet(b); }}
      dangerouslySetInnerHTML={{ __html: codeHtml(command, lang) }} />
    <button className="titem-h" aria-expanded={show} onClick={() => setShow(!show)}>{show ? "收起输出" : "展开输出"}</button>
    {show && <pre className="out">{outputPreview(output)}</pre>}
  </div>;
}
