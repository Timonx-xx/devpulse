import { codeHtml, copySnippet } from "./CodeBlock";
import { useMemo } from "react";
import { Marked } from "marked";
import DOMPurify from "dompurify";
import { openUrl } from "@tauri-apps/plugin-opener";

const parser = new Marked({ gfm: true });
const conversation = new Marked({ gfm: true, breaks: false, renderer: {
  // Markdown 中的原始 HTML 只作文字，清洗仍覆盖解析器和高亮器生成的标签。
  html: ({ text }) => text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;"),
  code: ({ text, lang }) => codeHtml(text, lang?.split(/\s/)[0] || "text"),
} });

export function Markdown({ text, className, inThread = false }: { text: string; className?: string; inThread?: boolean }) {
  const html = useMemo(() => DOMPurify.sanitize((inThread ? conversation : parser).parse(text ?? "", { async: false }) as string), [text, inThread]);
  return (
    <div
      className={"md " + (className ?? "")}
      dangerouslySetInnerHTML={{ __html: html }}
      onClick={(e) => {
        const button = (e.target as HTMLElement).closest<HTMLElement>(".copy-code");
        if (button) { void copySnippet(button); return; }
        const a = (e.target as HTMLElement).closest("a");
        if (a && a.getAttribute("href")?.match(/^https?:/)) {
          e.preventDefault();
          openUrl(a.getAttribute("href")!).catch(() => {});
        }
      }}
    />
  );
}
