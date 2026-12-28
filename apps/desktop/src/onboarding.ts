import { api } from "./api";

/** 旧版只记在界面缓存里的「已收起」标记，读到即补记到数据库。 */
const LEGACY_KEY = "dp.dismissPilotChecklist";
/** 新任务页底部示例任务状态：仅首次使用的新用户跳过向导后为 eligible，一旦关闭或产生历史任务即永久 dismissed。 */
const SAMPLE_TASKS_STATE_KEY = "dp.sampleTasksState";
let reopen = false;

export type SampleTasksState = "eligible" | "dismissed" | null;

export function getSampleTasksState(): SampleTasksState {
  try {
    const v = localStorage.getItem(SAMPLE_TASKS_STATE_KEY);
    return v === "eligible" || v === "dismissed" ? v : null;
  } catch {
    return null;
  }
}

/** 真新用户跳过首次向导且尚无历史任务时启用示例任务；已永久关闭的不再重新开启。 */
export function enableNewUserSampleTasks(): SampleTasksState {
  if (getSampleTasksState() === "dismissed") return "dismissed";
  try {
    localStorage.setItem(SAMPLE_TASKS_STATE_KEY, "eligible");
  } catch {
    /* 存储受限 */
  }
  return "eligible";
}

/** 永久关闭新任务页底部示例任务（用户点击「不再显示」或已有历史任务后自动记住）。 */
export function dismissSampleTasks(): "dismissed" {
  try {
    localStorage.setItem(SAMPLE_TASKS_STATE_KEY, "dismissed");
  } catch {
    /* 存储受限 */
  }
  return "dismissed";
}

/**
 * 判断新任务页底部是否应展示示例任务卡片：
 * 1. 必须已完成初始任务加载（避免冷启动首帧闪烁）且首装状态已确认；
 * 2. 首次使用向导展开时不重复展示；
 * 3. 只要全库存在任意历史任务（跨所有空间、包含已归档任务）即视为老用户，一律不显示；
 * 4. 仅明确处于新用户待试跑态（eligible）才显示，老用户（null）及已永久关闭（dismissed）一律不显示。
 */
export function shouldShowSampleTasks(params: {
  tasksLoaded: boolean;
  onboarding: boolean | null;
  showPilotChecklist: boolean;
  totalTaskCount: number;
  sampleState: SampleTasksState;
}): boolean {
  if (!params.tasksLoaded) return false;
  if (params.onboarding !== false) return false;
  if (params.showPilotChecklist) return false;
  if (params.totalTaskCount > 0) return false;
  return params.sampleState === "eligible";
}

export interface SampleTaskTemplate {
  id: string;
  title: string;
  desc: string;
  prompt: string;
  badge: string;
  readOnly: boolean;
  scratchOnly?: boolean;
}

const REPO_SAMPLES: SampleTaskTemplate[] = [
  {
    id: "repo-overview",
    title: "摸清这个项目",
    desc: "快速梳理目录结构、技术栈与本地启动方式",
    prompt: "请用 5 句话概括当前项目的目录结构、技术栈和启动方式，只分析不修改任何文件。",
    badge: "只看不改 · 放心试跑",
    readOnly: true,
  },
  {
    id: "repo-recent",
    title: "看最近改了什么",
    desc: "总结最近 5 次提交的改动范围与潜在风险",
    prompt: "请总结最近 5 次 Git 提交改动了哪些模块，并指出有没有值得注意的风险，只给结论不改代码。",
    badge: "只看不改 · 放心试跑",
    readOnly: true,
  },
  {
    id: "repo-improve",
    title: "找一处可优化点",
    desc: "挑出最值得补测试或清理的 1 个小问题",
    prompt: "请帮我找出当前项目里最值得补测试或清理的 1 个小问题，给出具体文件位置和建议，暂不修改代码。",
    badge: "只看不改 · 放心试跑",
    readOnly: true,
  },
];

const FREE_SAMPLES: SampleTaskTemplate[] = [
  {
    id: "free-intro",
    title: "快速试跑对话",
    desc: "用通俗语言了解隔离副本与直接改目录的区别",
    prompt: "请用通俗易懂的语言解释一下 DevPulse 里「隔离工作区（独立副本）」和「直接改项目目录」的区别，并给出适用场景。",
    badge: "零风险 · 随便聊聊",
    readOnly: true,
    scratchOnly: true,
  },
  {
    id: "free-req",
    title: "口语需求拆解",
    desc: "把一段简单想法整理成带验收标准的任务清单",
    prompt: "请帮我把下面这个想法拆成清晰的任务步骤和验收标准：给内部工具增加一个配置状态自检页，一眼看清哪些配置正常、哪些失败并给出修复指引。",
    badge: "零风险 · 随便聊聊",
    readOnly: true,
    scratchOnly: true,
  },
  {
    id: "free-kb",
    title: "体验团队知识库问答",
    desc: "基于项目共享文档梳理核心业务流程",
    prompt: "请结合当前团队项目的共享文档，梳理核心业务流程与常见排查入口，只做梳理不改代码。",
    badge: "只看不改 · 放心试跑",
    readOnly: true,
  },
];

/** 按当前是否绑定本地代码仓库与团队模式，返回 3 张零破坏性示例任务卡。 */
export function sampleTasksForMode(hasLocalRepo: boolean, inTeam: boolean): SampleTaskTemplate[] {
  if (hasLocalRepo) return REPO_SAMPLES;
  if (inTeam) return [FREE_SAMPLES[2], FREE_SAMPLES[1], FREE_SAMPLES[0]];
  return FREE_SAMPLES;
}

/** 设置页或侧栏「重新打开首次向导 / 重新检查首装环境」：新任务页未挂载时先记下请求。 */
export function reopenPilot() {
  reopen = true;
  try { localStorage.removeItem(LEGACY_KEY); } catch { /* 存储受限 */ }
  window.dispatchEvent(new CustomEvent("dp-pilot-reopen"));
}

/** 重新打开三步首次使用向导（与 reopenPilot 共用入口状态）。 */
export function reopenOnboardingWizard() {
  reopenPilot();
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
