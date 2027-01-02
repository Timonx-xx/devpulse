import type { HubProbeResult } from "./api";

export type SetupTokenFieldMode = "hidden" | "required" | "legacy_optional";
export type HubKind = "personal" | "team";

export const CMD_DOCKER = "docker compose up -d --build";
export const CMD_BINARY = "miaomo-hub --listen 0.0.0.0:7878 --data ./hub-data";
export const CMD_CARGO = "cargo miaomo-hub --listen 0.0.0.0:7878 --data ./hub-data";

export function hubInstallCommand(raw: string): string {
  const domain = raw.trim().toLowerCase();
  if (domain.length > 253 || !/^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(domain)) return "";
  return `curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh && bash install-hub.sh ${domain}`;
}

/** 判断输入是否为结构完整、可用于探测的 http(s) Hub 地址。 */
export function isProbableHubUrl(raw: string): boolean {
  const clean = raw.trim().replace(/\/+$/, "");
  if (!(clean.startsWith("http://") || clean.startsWith("https://"))) return false;
  try {
    const parsed = new URL(clean);
    return parsed.hostname.length > 0;
  } catch {
    return false;
  }
}

export function isInsecureHubHttp(raw: string): boolean {
  try {
    const { protocol, hostname } = new URL(raw);
    return (
      protocol === "http:" &&
      !["localhost", "[::1]"].includes(hostname) &&
      !/^127[.]\d+[.]\d+[.]\d+$/.test(hostname)
    );
  } catch {
    return false;
  }
}

/**
 * 决定创建 Hub 表单中「初始化口令」字段的展示与校验模式：
 * - 新版 Hub 明确返回 `setup_token_required === true` → 展示必填字段；
 * - 新版 Hub 明确返回 `setup_token_required === false` / 尚未探测 / 已初始化或已关闭 → 完全隐藏不占位；
 * - 旧版 Hub 未返回该标记（`null`/`undefined`）→ 兼容旧行为，展示选填字段并注明。
 */
export function resolveSetupTokenMode(probe: HubProbeResult | null | undefined): SetupTokenFieldMode {
  if (!probe) return "hidden";
  if (probe.initialized || probe.closed) return "hidden";
  if (probe.setup_token_required === true) return "required";
  if (probe.setup_token_required === false) return "hidden";
  return "legacy_optional";
}

export function formatHubDateTime(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}/${pad(d.getMonth() + 1)}/${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}
