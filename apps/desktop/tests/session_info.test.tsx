// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TaskDetail, TaskGlance } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
import { SessionInfo } from "../src/components/SessionInfo";
import { getState } from "../src/store";

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => {
  el = document.body.appendChild(document.createElement("div")); root = createRoot(el);
  Object.assign(getState(), { deviceId: "d", devices: { d: "开发机", r: "书房主机" }, agents: [], live: {}, details: {} });
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });

const detail = (status: string, device = "d") => {
  const d = {
    task: { id: "t", title: "补齐幂等键", status: status === "running" ? "active" : "done", project_id: "p", last_activity_at: Date.now() - 15 * 60_000 },
    sessions: [{ id: "s", exec_device: device, engine: "codex", branch: "fix/pay", workspace_mode: "worktree", status: "idle" }],
    turns: [{ id: "u", session_id: "s", status, started_at: Date.now() - 60_000, ended_at: status === "running" ? null : Date.now() }],
    items: [{ turn_id: "u", kind: "agent_message", payload: { text: "**正在**验证构建" } }], usage: [],
  } as unknown as TaskDetail;
  (getState() as any).details = { t: d };
  return d;
};
const glance: TaskGlance = { branch: "fix/pay", files: 3, additions: 128, deletions: 34, commits: 0, last_commit: null, dirty_files: 3, target_ref: "main", git_state: "dirty" };
const show = (d: TaskDetail, g?: TaskGlance | null) => act(async () => root.render(<SessionInfo detail={d} glance={g} project="支付网关" close={() => {}} />));

const card = (label: string) => el.querySelector<HTMLElement>(`.info-card[aria-label="${label}"]`);
const render = (d: TaskDetail, g: TaskGlance | null | undefined, act_: object) => act(async () => root.render(<SessionInfo detail={d} glance={g} project="支付网关" close={() => {}} act={act_} />));

test("依次为进展、改动与分支、环境、上下文与运行四组卡片", async () => {
  await show(detail("running"), glance);
  expect([...el.querySelectorAll(".info-card")].map((b) => b.getAttribute("aria-label"))).toEqual(["当前进展", "改动与分支", "环境", "上下文与运行"]);
  expect(card("当前进展")!.querySelector(".ic-progress")!.textContent).toBe("正在验证构建");
  expect(card("改动与分支")!.className).toBe("info-card dirty");
  expect(card("改动与分支")!.textContent).toBe("3 个文件未提交+128 −34fix/pay合入目标 → main");
  expect(card("改动与分支")!.querySelector(".ic-label")!.getAttribute("title")).toBe("改动只在这台电脑的工作区");
  expect(card("环境")!.textContent).toBe("环境桌面端发起15 分钟前Codex执行开发机支付网关工作区隔离工作区");
  expect(card("上下文与运行")!.textContent).toContain("推理强度未上报");
});

test("改动卡按 Git 状态只给一个下一步；没有接入的动作不显示按钮", async () => {
  const go = { changes: vi.fn(), git: vi.fn(), openProject: vi.fn(), sync: vi.fn() };
  const next = () => card("改动与分支")!.querySelector<HTMLButtonElement>(":scope > .btn");
  await render(detail("completed"), glance, go);
  expect(next()!.textContent).toBe("看改动");
  await act(async () => next()!.click());
  expect(go.changes).toHaveBeenCalledTimes(1);
  for (const [git_state, label] of [["unpushed", "推送分支…"], ["pushed", "合并到 main…"], ["merged", "查看提交图"], ["clean", "打开代码与分支"]] as const) {
    await render(detail("completed"), { ...glance, git_state, commits: 1, files: 0, dirty_files: 0, last_commit: { hash: "abcdef12", short: "abcdef1", subject: "feat: x", time: 0 } as never }, go);
    expect(next()!.textContent, git_state).toBe(label);
  }
  for (const label of ["打开项目目录", "多设备同步设置"]) await act(async () => el.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!.click());
  expect(go.openProject).toHaveBeenCalledTimes(1);
  expect(go.sync).toHaveBeenCalledTimes(1);
  await show(detail("completed"), glance);
  expect(next()).toBeNull();
  expect(el.querySelector('[aria-label="打开项目目录"]')).toBeNull();
});

test("自动降级的说明排在改动卡之上，不替代它", async () => {
  await show({ ...detail("completed"), workspace_fallback: { reason: "仓库存在未清理的 index.lock", branch: "main", protected_branch: true, branch_protection_notice: "请核对改动" } } as unknown as TaskDetail, glance);
  expect([...el.querySelectorAll(".info-card")].slice(0, 2).map((b) => b.getAttribute("aria-label"))).toEqual(["工作区降级", "改动与分支"]);
  expect(card("工作区降级")!.textContent).toBe("工作区自动降级main仓库存在未清理的 index.lock重新检测工作区");
});

test("结束后不再显示当前进展；没有改动、工作区释放、其他设备都说明原因", async () => {
  const text = () => card("改动与分支")!.textContent;
  await show(detail("completed"), { ...glance, files: 0, additions: 0, deletions: 0, dirty_files: 0, git_state: "clean" });
  expect(card("当前进展")).toBeNull();
  expect(text()).toContain("工作区没有改动");
  await show(detail("completed"), null);
  expect(text()).toContain("当前工作区不可用");
  await show(detail("completed", "r"), null);
  expect(text()).toContain("远程设备执行");
  expect(text()).toContain("改动详情仅在执行设备（书房主机）上可见");
  expect(card("环境")!.textContent).toContain("书房主机同步");
});

test("上下文与运行优先取本回合上报，运行中回退实时进度模型/思考强度，追问缺账单时回退同会话历史或分叉来源", async () => {
  const d = detail("running");
  (getState() as any).live = {
    t: {
      deltas: {},
      running: {},
      plan: null,
      diffTick: 0,
      progress: {
        stage: "streaming",
        label: "生成输出",
        model: "gpt-5.4",
        effort: "high",
        startedAt: Date.now() - 5000,
        lastActivityAt: Date.now(),
        steps: [],
      },
    },
  };
  await show(d, glance);
  expect(card("上下文与运行")!.textContent).toContain("gpt-5.4");
  expect(card("上下文与运行")!.textContent).toContain("推理强度高");
  expect(card("上下文与运行")!.textContent).not.toContain("未上报");

  // 追问回合尚未上报 usage 时，回退同会话上一回合上报的 model/effort
  (getState() as any).live = {};
  const multiTurn = {
    ...detail("completed"),
    turns: [
      { id: "u1", session_id: "s", status: "completed", started_at: Date.now() - 120_000, ended_at: Date.now() - 60_000 },
      { id: "u2", session_id: "s", status: "completed", started_at: Date.now() - 30_000, ended_at: Date.now() },
    ],
    usage: [{ turn_id: "u1", model: "claude-sonnet-4-5", effort: "medium", input: 100, cached: 0, output: 50, reasoning: 0, total: 150 }],
  } as unknown as TaskDetail;
  await show(multiTurn, glance);
  expect(card("上下文与运行")!.textContent).toContain("claude-sonnet-4-5");
  expect(card("上下文与运行")!.textContent).toContain("推理强度中");
});

test("运行中优先展示实时模型与后缀推导强度，当前进展卡带动态进度条", async () => {
  const d = detail("running");
  (getState() as any).live = {
    t: {
      deltas: {},
      running: {},
      plan: null,
      diffTick: 0,
      progress: {
        stage: "streaming",
        label: "正在生成输出…",
        model: "gemini-4-neon-high",
        effort: null,
        startedAt: Date.now() - 4000,
        lastActivityAt: Date.now(),
        steps: [],
      },
    },
  };
  await show(d, glance);
  expect(card("上下文与运行")!.textContent).toContain("gemini-4-neon-high");
  expect(card("上下文与运行")!.textContent).toContain("推理强度高");
  const barFill = card("当前进展")!.querySelector(".ic-bar-fill");
  expect(barFill).not.toBeNull();
  expect(barFill!.className).toContain("is-indeterminate");
});

test("任务处于待审批时，右侧信息面板展示等待审批入口卡并隐藏旋转中的当前进展卡", async () => {
  const focusApproval = vi.fn();
  const base = detail("running");
  const waitingDetail = {
    ...base,
    task: { ...base.task, status: "attention" },
    sessions: [{ ...base.sessions[0], status: "waiting_input" }],
    pending_approvals: [
      {
        approval_id: "ap-side-1",
        turn_id: "u",
        method: "item/commandExecution/requestApproval",
        command: "cargo test --workspace",
        dangerous: false,
        bot_managed: false,
        can_bot_approve: false,
        params: { command: "cargo test --workspace" },
      },
    ],
  } as unknown as TaskDetail;
  (getState() as any).pendingApprovals = new Set();
  await render(waitingDetail, glance, { focusApproval });
  expect(card("当前进展")).toBeNull();
  const apCard = card("等待审批")!;
  expect(apCard).not.toBeNull();
  expect(apCard.textContent).toContain("等待你的审批");
  expect(apCard.textContent).toContain("cargo test --workspace");
  const jumpBtn = [...apCard.querySelectorAll("button")].find((b) => b.textContent === "审批卡")!;
  await act(async () => jumpBtn.click());
  expect(focusApproval).toHaveBeenCalledTimes(1);
});
