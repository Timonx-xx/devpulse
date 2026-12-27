// 只保存请求摘要和随机键。响应丢失或应用重启后，原内容复用同一键。
export async function confirmOnce<T extends object, R>(
  scope: string[],
  body: T,
  send: (request: T & { idempotency_key: string }) => Promise<R>,
): Promise<R> {
  const bytes = new TextEncoder().encode(JSON.stringify([scope, body]));
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  const slot = "devpulse.pending." + Array.from(digest, n => n.toString(16).padStart(2, "0")).join("");
  const key = localStorage.getItem(slot) ?? crypto.randomUUID();
  localStorage.setItem(slot, key);
  const reply = await send({ ...body, idempotency_key: key });
  if (localStorage.getItem(slot) === key) localStorage.removeItem(slot);
  return reply;
}
