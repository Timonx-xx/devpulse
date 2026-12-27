const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const BARE_HEX_WITH_DIGIT_RE = /^(?=.*\d)[0-9a-f]{6,}$/i;
const BARE_LONG_HEX_RE = /^[0-9a-f]{12,}$/i;
const DEVICE_PREFIX_HEX_RE = /^(?:设备|device)[-_\s]*[0-9a-f]{4,}$/i;
const GENERIC_PLACEHOLDERS = new Set(["其他设备", "未知设备", "未命名设备", "device", "unknown"]);

/**
 * 判断设备显示名是否为空或裸设备 ID 占位（如 `设备 67a1e0`、`67a1e0`、UUID）。
 */
export function isBareDeviceId(name: string | null | undefined, id?: string | null): boolean {
  const trimmed = name?.trim() ?? "";
  if (!trimmed) return true;
  if (
    UUID_RE.test(trimmed) ||
    BARE_HEX_WITH_DIGIT_RE.test(trimmed) ||
    BARE_LONG_HEX_RE.test(trimmed) ||
    DEVICE_PREFIX_HEX_RE.test(trimmed)
  ) return true;
  const cleanId = id?.trim();
  if (cleanId) {
    if (trimmed.toLowerCase() === cleanId.toLowerCase()) return true;
    const tail = cleanId.slice(-6).toLowerCase();
    if (tail.length >= 4 && trimmed.toLowerCase() === tail) return true;
  }
  return false;
}

/**
 * 清洗并提取有效机器名；若是空串、裸 ID 或通用占位词则返回 `null`。
 */
export function cleanDeviceName(raw: string | null | undefined, id?: string | null): string | null {
  const trimmed = raw?.trim() ?? "";
  if (!trimmed || isBareDeviceId(trimmed, id) || GENERIC_PLACEHOLDERS.has(trimmed.toLowerCase())) {
    return null;
  }
  return trimmed;
}

/**
 * 解析本机展示名：优先采用有效机器名，无有效名称时回退指定兜底文案（默认「本机」），永不返回裸 ID。
 */
export function resolveLocalDeviceName(
  candidates: Array<string | null | undefined>,
  id?: string | null,
  fallback = "本机",
): string {
  for (const candidate of candidates) {
    const clean = cleanDeviceName(candidate, id);
    if (clean && clean !== "本机") return clean;
  }
  return fallback;
}

/**
 * 格式化设备展示名：优先展示机器名，不展示裸 ID；无名时本机显示「本机」，远端成员设备优先显示成员名。
 */
export function formatDeviceName(
  raw: string | null | undefined,
  opts: { id?: string | null; isLocal?: boolean; memberName?: string | null; fallback?: string } = {},
): string {
  const clean = cleanDeviceName(raw, opts.id);
  if (clean) return clean;
  if (opts.isLocal) return "本机";
  const member = opts.memberName?.trim();
  if (member && member !== "我") return member;
  return opts.fallback ?? "成员设备";
}
