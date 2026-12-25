import { api } from "./api";

/** 旧版只记在界面缓存里的「已收起」标记，读到即补记到数据库。 */
const LEGACY_KEY = "dp.dismissPilotChecklist";
let reopen = false;

/** 设置页「重新检查首装环境」：新任务页此时可能还没挂载，先记下请求。 */
export function reopenPilot() {
  reopen = true;
  try { localStorage.removeItem(LEGACY_KEY); } catch { /* 存储受限 */ }
  window.dispatchEvent(new CustomEvent("dp-pilot-reopen"));
}

export function takePilotReopen(): boolean {
  const v = reopen;
  reopen = false;
  return v;
}

export async function completeOnboarding() {
  await api.onboardingComplete?.();
}

/** 是否需要首装引导。读不到标记时按不需要处理，宁可不弹也不打扰老用户。 */
export async function needsOnboarding(): Promise<boolean> {
  try {
    if ((await api.onboardingDone?.()) !== false) return false;
    if (localStorage.getItem(LEGACY_KEY) === "1") {
      await completeOnboarding();
      return false;
    }
    return true;
  } catch {
    return false;
  }
}
