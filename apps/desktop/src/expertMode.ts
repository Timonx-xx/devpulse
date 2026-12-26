import { useSyncExternalStore } from "react";

const FLAGS_KEY = "dp.expertFlags";
const LEGACY_KEY = "dp.expertMode";

export interface ExpertFlags {
  /** 上下文 token 账单与本机扩展（Skills / 外部服务）固定开销估算 */
  tokenBill: boolean;
  /** 知识注入细目（核心/参考/全文/节选、系统指令、去重统计与任务类型手动指定） */
  injectionDetails: boolean;
  /** 规则与扩展冲突裁决明细（冲突覆盖、路径对比与差量停用） */
  ruleConflicts: boolean;
  /** ACP 启动握手与会话创建超时参数 */
  acpTimeout: boolean;
  /** 多设备同步入口（实验性，默认在普通界面隐藏） */
  multiDeviceSync: boolean;
}

export type ExpertFlagKey = keyof ExpertFlags;

export const DEFAULT_EXPERT_FLAGS: Readonly<ExpertFlags> = Object.freeze({
  tokenBill: false,
  injectionDetails: false,
  ruleConflicts: false,
  acpTimeout: false,
  multiDeviceSync: false,
});

export const EXPERT_FLAG_META: ReadonlyArray<{
  key: ExpertFlagKey;
  label: string;
  desc: string;
}> = [
  {
    key: "tokenBill",
    label: "Token 用量账单",
    desc: "显示首轮上下文合计、单文档估算、本轮实耗及本机 Skills / 外部服务开销",
  },
  {
    key: "injectionDetails",
    label: "知识注入细目与任务类型",
    desc: "显示文档分层（核心/参考/节选）、系统指令与工具说明，以及手动指定任务类型",
  },
  {
    key: "ruleConflicts",
    label: "规则冲突裁决明细",
    desc: "展开本机与项目规则、Skills 或外部服务的重复裁决详情与逐项处置按钮",
  },
  {
    key: "acpTimeout",
    label: "ACP 启动与超时参数",
    desc: "在「设置 → Agent」查看各 ACP Agent 的历史启动耗时、冷启动自适应档案与探活诊断日志（超时自动适应，无需手动调秒）",
  },
  {
    key: "multiDeviceSync",
    label: "多设备同步（实验性）",
    desc: "在设置侧栏与概览链路中显示多设备同步入口（默认隐藏，普通界面不露出）",
  },
];

const FLAG_KEYS: ExpertFlagKey[] = ["tokenBill", "injectionDetails", "ruleConflicts", "acpTimeout", "multiDeviceSync"];

function allFlags(on: boolean): ExpertFlags {
  return {
    tokenBill: on,
    injectionDetails: on,
    ruleConflicts: on,
    acpTimeout: on,
    multiDeviceSync: on,
  };
}

let cachedRaw: string | null | undefined;
let cachedLegacy: string | null | undefined;
let cachedFlags: ExpertFlags = { ...DEFAULT_EXPERT_FLAGS };

function readStoredFlags(): ExpertFlags {
  let raw: string | null = null;
  let legacy: string | null = null;
  try {
    raw = localStorage.getItem(FLAGS_KEY);
    legacy = localStorage.getItem(LEGACY_KEY);
  } catch {
    return cachedFlags;
  }

  if (raw === cachedRaw && legacy === cachedLegacy) return cachedFlags;
  cachedRaw = raw;
  cachedLegacy = legacy;

  if (raw) {
    try {
      const parsed = JSON.parse(raw) as Partial<Record<ExpertFlagKey, unknown>>;
      cachedFlags = {
        tokenBill: parsed.tokenBill === true,
        injectionDetails: parsed.injectionDetails === true,
        ruleConflicts: parsed.ruleConflicts === true,
        acpTimeout: parsed.acpTimeout === true,
        multiDeviceSync: parsed.multiDeviceSync === true,
      };
      return cachedFlags;
    } catch {
      /* 忽略损坏数据，回退默认全关 */
    }
  }

  cachedFlags = legacy === "1" ? allFlags(true) : { ...DEFAULT_EXPERT_FLAGS };
  return cachedFlags;
}

const subs = new Set<() => void>();

function notify() {
  subs.forEach((fn) => fn());
}

function persistFlags(next: ExpertFlags) {
  cachedFlags = next;
  const serialized = JSON.stringify(next);
  const anyOn = isAnyExpertOn(next);
  try {
    if (anyOn) {
      localStorage.setItem(FLAGS_KEY, serialized);
      cachedRaw = serialized;
    } else {
      localStorage.removeItem(FLAGS_KEY);
      cachedRaw = null;
    }
    localStorage.removeItem(LEGACY_KEY);
    cachedLegacy = null;
  } catch {
    cachedRaw = serialized;
    cachedLegacy = null;
  }
  notify();
}

export function isAllExpertOn(flags: ExpertFlags): boolean {
  return FLAG_KEYS.every((k) => flags[k]);
}

export function isAnyExpertOn(flags: ExpertFlags): boolean {
  return FLAG_KEYS.some((k) => flags[k]);
}

export function countExpertOn(flags: ExpertFlags): number {
  return FLAG_KEYS.reduce((n, k) => n + (flags[k] ? 1 : 0), 0);
}

/** 读取全部专家子项开关（默认全关；引用稳定，可直接用于 useSyncExternalStore）。 */
export function getExpertFlags(): ExpertFlags {
  return readStoredFlags();
}

/** 独立开关单个专家子项。 */
export function setExpertFlag(key: ExpertFlagKey, value: boolean) {
  const cur = readStoredFlags();
  if (cur[key] === !!value) return;
  persistFlags({ ...cur, [key]: !!value });
}

/** 总开关：一键全开或一键全关所有专家子项。 */
export function setAllExpertFlags(enabled: boolean) {
  persistFlags(allFlags(!!enabled));
}

export function useExpertFlags(): ExpertFlags {
  return useSyncExternalStore(
    (cb) => {
      subs.add(cb);
      return () => subs.delete(cb);
    },
    getExpertFlags,
    () => DEFAULT_EXPERT_FLAGS,
  );
}

export function useExpertFlag(key: ExpertFlagKey): boolean {
  return useExpertFlags()[key];
}

export function resolveExpertFlags(
  override: boolean | Partial<ExpertFlags> | undefined,
  global: ExpertFlags,
): ExpertFlags {
  if (override === undefined) return global;
  if (typeof override === "boolean") return allFlags(override);
  return {
    tokenBill: override.tokenBill ?? global.tokenBill,
    injectionDetails: override.injectionDetails ?? global.injectionDetails,
    ruleConflicts: override.ruleConflicts ?? global.ruleConflicts,
    acpTimeout: override.acpTimeout ?? global.acpTimeout,
    multiDeviceSync: override.multiDeviceSync ?? global.multiDeviceSync,
  };
}

/** 兼容入口：是否至少开启了一项专家显示。 */
export function getExpertMode(): boolean {
  return isAnyExpertOn(getExpertFlags());
}

/** 兼容入口：一键全开或全关专家模式。 */
export function setExpertMode(next: boolean) {
  setAllExpertFlags(next);
}

export function useExpertMode(): boolean {
  return isAnyExpertOn(useExpertFlags());
}
