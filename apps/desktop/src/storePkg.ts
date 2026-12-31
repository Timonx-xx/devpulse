import type { StoreFile, StoreManifest, StoreMcp } from "./api";

export const KIND: Record<string, string> = { rule: "规则", skill: "技能", mcp: "MCP", plugin: "插件" };
import layouts from "../../../crates/devpulse-core/src/agent_layouts.json";
export const AGENTS = layouts.map(({ id, name }) => [id, name] as const);
export const legacyAgents = layouts.filter((l) => l.legacy).map((l) => l.id);
export const agentNames = (ids: string[] | null) => ids?.includes("all") ? "全部 Agent" : AGENTS.filter(([id]) => ids?.includes(id)).map(([, n]) => n).join("、");

export const encodeText = (s: string) => {
  let bin = "";
  for (const b of new TextEncoder().encode(s)) bin += String.fromCharCode(b);
  return btoa(bin);
};
/** 非文本文件返回 null。 */
export const decodeText = (b64: string): string | null => {
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)));
    return text.includes("\0") ? null : text;
  } catch {
    return null;
  }
};
export const sizeText = (n: number) => (n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`);

/** 一个版本的完整内容。 */
export interface StorePack { manifest: StoreManifest; files: StoreFile[] }
export const EMPTY_MCP: StoreMcp = { transport: "stdio", command: "", args: [], url: "", env: [], headers: [] };

/** MCP 模板的可读文本，用于预览与版本差异。 */
export function mcpText(m: StoreMcp): string {
  const vars = (title: string, list: StoreMcp["env"]) => (list.length ? [title, ...list.map((v) => `  ${v.key}（${v.required ? "必填" : "选填"}）${v.note ? ` ${v.note}` : ""}`)] : []);
  return [
    ...(m.transport === "http" ? ["连接方式：网络地址", `地址：${m.url}`] : ["连接方式：在本机启动命令", `命令：${m.command}`, ...(m.args.length ? ["参数：", ...m.args.map((a) => `  ${a}`)] : [])]),
    ...vars("变量（使用者在本机填写）：", m.env),
    ...vars("请求头（使用者在本机填写）：", m.headers),
  ].join("\n");
}
/** 把 MCP 模板当作一个文件，与规则、技能共用清单和差异。 */
function withMcp(pack: StorePack): StorePack {
  const m = pack.manifest.mcp;
  if (!m) return pack;
  const text = mcpText(m), path = "MCP 模板";
  return { manifest: { ...pack.manifest, files: [{ path, script: false, sha256: "", size: new TextEncoder().encode(text).length }] }, files: [{ path, content: encodeText(text) }] };
}
/** 从本机导入、待填写的一条；`path` 只在本机界面显示。 */
export interface ImportItem { kind: string; name: string; summary: string; agents: string[]; files: StoreFile[]; mcp: StoreMcp | null; path: string }
export const slugOf = (name: string) => name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 64);
export type FileState = "added" | "changed" | "removed" | "same";
export interface FileChange { path: string; state: FileState; script: boolean; size: number; before?: string; after?: string }

/** 按路径对比两个版本；没有旧版时全部视为新增。改动排在前面。 */
export function fileChanges(next: StorePack, prev?: StorePack | null): FileChange[] {
  next = withMcp(next);
  prev = prev && withMcp(prev);
  const old = new Map(prev?.files.map((f) => [f.path, f.content]));
  const body = new Map(next.files.map((f) => [f.path, f.content]));
  const out: FileChange[] = next.manifest.files.map((f) => {
    const before = old.get(f.path), after = body.get(f.path);
    return { path: f.path, script: f.script, size: f.size, before, after, state: before === undefined ? "added" : before === after ? "same" : "changed" };
  });
  for (const f of prev?.manifest.files ?? []) {
    if (!body.has(f.path)) out.push({ path: f.path, script: f.script, size: f.size, before: old.get(f.path), state: "removed" });
  }
  const order: FileState[] = ["changed", "added", "removed", "same"];
  return out.sort((a, b) => order.indexOf(a.state) - order.indexOf(b.state) || (a.path < b.path ? -1 : 1));
}
