/** 显示用版本号：去掉旧分支后缀（`v0.2.53-v2-rust.b3c46d3f` / `v0.2.76-v2-rust.g03623308` → `v0.2.53` / `v0.2.76`），也可用于整段文字。 */
export function displayVersion(text: string): string {
  return text.replace(/-v2-rust(\.g?[0-9a-f]{7,40})?/gi, "");
}
