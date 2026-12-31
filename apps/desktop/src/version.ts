/** 显示用版本号：去掉旧分支后缀（`v0.2.53-v2-rust.b3c46d3f` / `v0.2.76-v2-rust.g03623308` → `v0.2.53` / `v0.2.76`），也可用于整段文字。 */
export function displayVersion(text: string): string {
  return text.replace(/-v2-rust(\.g?[0-9a-f]{7,40})?/gi, "");
}

/**
 * 取发布说明里的更新内容给弹窗用：去掉应用内更新用不到的安装、下载段落与对比链接，
 * 以及打包脚本写入的「Miaomo v1.2.3」/「DevPulse v1.2.3」占位文字。
 */
export function releaseHighlights(body: string | null | undefined): string {
  const text = (body ?? "").replace(/\r\n/g, "\n").trim();
  if (/^(Miaomo|DevPulse) v?\d[\w.+-]*$/i.test(text)) return "";
  const lines = text.split("\n");
  const cut = lines.findIndex((l) => /^#{1,6}\s.*(首次打开|下载哪个文件)/.test(l));
  return displayVersion((cut === -1 ? lines : lines.slice(0, cut)).filter((l) => !/^\*\*Full Changelog\*\*/i.test(l)).join("\n")).trim();
}
