import { codeHtml, copySnippet } from "./CodeBlock";
import { useMemo } from "react";
import { Marked } from "marked";
import DOMPurify from "dompurify";
import { openUrl } from "@tauri-apps/plugin-opener";

const parser = new Marked({ gfm: true, breaks: false, renderer: {
  code: ({ text, lang }) => codeHtml(text, lang?.split(/\s/)[0] || "text"),
} });

export function Markdown({ text, className }: { text: string; className?: string }) {
  const html = useMemo(() => DOMPurify.sanitize(parser.parse(text ?? "", { async: false }) as string), [text]);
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
