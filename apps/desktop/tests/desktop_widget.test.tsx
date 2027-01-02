// @vitest-environment happy-dom
import {
  MULTI_TOSS_BEAT_MS,
  SINGLE_TOSS_CYCLE_MS,
  SINGLE_TOSS_FLIGHT_MS,
  SINGLE_TOSS_LAUNCH_MS,
  pawThread,
  yarnPose,
} from "../src/widget/yarnMotion";
import { agentAsset } from "../src/components/agentAssets";
import { KNOWN_AGENT_YARN_TONES, WIDGET_STAGE_METRICS } from "../src/widget/widgetModel";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  buildWidgetScene,
  computeHitRegions,
  computePawPips,
  formatElapsedClock,
  parseExitCode,
  widgetSnapshotDigest,
  type WidgetSnapshot,
  type WidgetStatePayload,
  type WidgetTaskItem,
} from "../src/widget/widgetModel";
import { buildWidgetSnapshotFromStore } from "../src/widget/widgetBridge";
import { WidgetApp } from "../src/widget/WidgetApp";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLElement;
let root: Root;

beforeEach(() => {
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  host.remove();
});

function mkTask(overrides: Partial<WidgetTaskItem> & { id: string }): WidgetTaskItem {
  return {
    space_id: "sp-local",
    title: `任务 ${overrides.id}`,
    engine: "codex",
    status: "running",
    step: "修改 Sidebar.tsx",
    started_at: 1_700_000_000_000,
    ended_at: null,
    progress_done: 3,
    progress_total: 5,
    additions: null,
    deletions: null,
    files_changed: null,
    exit_code: null,
    is_bot: false,
    updated_at: 1_700_000_100_000,
    ...overrides,
  };
}

function mkState(overrides?: Partial<WidgetStatePayload>): WidgetStatePayload {
  return {
    config: {
      enabled: true,
      size: "md",
      popover_style: "cloud",
      always_on_top: true,
      x: null,
      y: null,
    },
    popover_side: "left",
    window_width: 498,
    window_height: 192,
    ...overrides,
  };
}

describe("desktop widget model & choreography", () => {
  it("handles 0, 1, 2, 3, and 5+ running tasks with overflow bead", () => {
    const idle = buildWidgetScene([]);
    expect(idle.mode).toBe("idle");
    expect(idle.animate).toBe(false);

    const one = buildWidgetScene([mkTask({ id: "t1", engine: "codex" })]);
    expect(one.mode).toBe("juggle");
    expect(one.animate).toBe(true);
    expect(one.juggleBalls.map((t) => t.id)).toEqual(["t1"]);

    const five = buildWidgetScene([
      mkTask({ id: "t1", engine: "codex", updated_at: 5 }),
      mkTask({ id: "t2", engine: "claude", updated_at: 4 }),
      mkTask({ id: "t3", engine: "gemini", updated_at: 3 }),
      mkTask({ id: "t4", engine: "opencode", updated_at: 2 }),
      mkTask({ id: "t5", engine: "codebuddy", updated_at: 1 }),
    ]);
    expect(five.mode).toBe("juggle");
    expect(five.juggleBalls.map((t) => t.id)).toEqual(["t1", "t2", "t3"]);
    expect(five.overflowTasks.map((t) => t.id)).toEqual(["t4", "t5"]);
  });

  it("separates mixed alerts (attention & failed) out of juggle orbit and keeps non-running states 0 FPS", () => {
    const mixed = buildWidgetScene([
      mkTask({ id: "run-1", status: "running", engine: "codex" }),
      mkTask({ id: "run-2", status: "running", engine: "claude" }),
      mkTask({ id: "att-1", status: "attention", engine: "gemini", step: "cargo test -p devpulse-hub" }),
      mkTask({ id: "fail-1", status: "failed", engine: "opencode", step: "exit code 1", exit_code: 1 }),
    ]);
    expect(mixed.mode).toBe("juggle");
    expect(mixed.animate).toBe(true);
    expect(mixed.juggleBalls.length).toBe(2);
    expect(mixed.attentionBall?.id).toBe("att-1");
    expect(mixed.failedBall?.id).toBe("fail-1");

    const attOnly = buildWidgetScene([mkTask({ id: "att-1", status: "attention" })]);
    expect(attOnly.mode).toBe("attention_only");
    expect(attOnly.animate).toBe(false);

    const failOnly = buildWidgetScene([mkTask({ id: "fail-1", status: "failed" })]);
    expect(failOnly.mode).toBe("failed_only");
    expect(failOnly.animate).toBe(false);

    const unreadOnly = buildWidgetScene([mkTask({ id: "done-1", status: "unread", additions: 142, deletions: 28 })]);
    expect(unreadOnly.mode).toBe("unread_only");
    expect(unreadOnly.animate).toBe(false);
  });

  it("formats elapsed clock, paw pips, exit codes, hit regions, and stable digest", () => {
    expect(formatElapsedClock(1000, 135_000)).toBe("02:14");
    expect(parseExitCode("process failed with exit code 1")).toBe(1);
    expect(parseExitCode("退出码: 127")).toBe(127);

    const paws = computePawPips(3, 5);
    expect(paws).toEqual({ pips: [true, true, true, false, false], label: "3/5" });

    const idleRegions = computeHitRegions({ size: "md", side: "left", hasActiveBalls: false, hasPopover: false });
    expect(idleRegions.length).toBe(1);
    const popRegions = computeHitRegions({
      size: "md",
      side: "left",
      hasActiveBalls: true,
      hasPopover: true,
      popoverRect: { x: 6, y: 16, w: 298, h: 110 },
    });
    expect(popRegions.length).toBeGreaterThan(idleRegions.length);

    const s1: WidgetSnapshot = { theme: "dark", tasks: [mkTask({ id: "t1" })], updated_at: 100 };
    const s2: WidgetSnapshot = { theme: "dark", tasks: [mkTask({ id: "t1" })], updated_at: 999 };
    expect(widgetSnapshotDigest(s1)).toBe(widgetSnapshotDigest(s2));
  });

  it("builds accurate snapshot from main store slice (live plan, approval, failure, unread, skipping archived)", () => {
    const snap = buildWidgetSnapshotFromStore(
      {
        tasks: [
          {
            id: "t-run",
            space_id: "sp1",
            project_id: "p1",
            title: "新增桌面小组件原型",
            title_source: "user",
            status: "active",
            scratch: false,
            pinned: false,
            archived_at: null,
            last_activity_at: 2000,
            created_at: 1000,
            updated_at: 2000,
            rev: 1,
            origin_device: "d1",
          },
          {
            id: "t-att",
            space_id: "sp1",
            project_id: "p1",
            title: "重构 Hub 飞书重连",
            title_source: "user",
            status: "attention",
            scratch: false,
            pinned: false,
            archived_at: null,
            last_activity_at: 1900,
            created_at: 1000,
            updated_at: 1900,
            rev: 1,
            origin_device: "d1",
          },
          {
            id: "t-done",
            space_id: "sp1",
            project_id: "p1",
            title: "清理导出脱敏正则",
            title_source: "user",
            status: "done",
            scratch: false,
            pinned: false,
            archived_at: null,
            last_activity_at: 1800,
            created_at: 1000,
            updated_at: 1800,
            rev: 1,
            origin_device: "d1",
          },
          {
            id: "t-arch",
            space_id: "sp1",
            project_id: "p1",
            title: "已归档任务",
            title_source: "user",
            status: "active",
            scratch: false,
            pinned: false,
            archived_at: 3000,
            last_activity_at: 3000,
            created_at: 1000,
            updated_at: 3000,
            rev: 1,
            origin_device: "d1",
          },
        ],
        briefs: {
          "t-run": {
            task_id: "t-run",
            engine: "codex",
            model: "gpt-5",
            exec_device: "d1",
            branch: "feat/widget",
            turns: 1,
            turn_status: "running",
            started_at: 1000,
            ended_at: null,
            failure_message: null,
          },
          "t-att": {
            task_id: "t-att",
            engine: "claude",
            model: null,
            exec_device: "d1",
            branch: "main",
            turns: 1,
            turn_status: "waiting_input",
            started_at: 1000,
            ended_at: null,
            failure_message: null,
          },
          "t-done": {
            task_id: "t-done",
            engine: "antigravity",
            model: null,
            exec_device: "d1",
            branch: "main",
            turns: 1,
            turn_status: "completed",
            started_at: 1000,
            ended_at: 1800,
            failure_message: null,
            additions: 142,
            deletions: 28,
          },
        },
        details: {},
        live: {
          "t-run": {
            deltas: {},
            running: { x: { type: "fileChange" } },
            plan: {
              steps: [
                { title: "设计", status: "completed" },
                { title: "编码", status: "in_progress" },
                { title: "测试", status: "pending" },
              ],
            },
            progress: {
              stage: "running",
              label: "正在修改",
              startedAt: 1000,
              lastActivityAt: 2000,
              steps: [],
            },
            diffTick: 0,
          },
        },
        diffTotals: {},
        unread: { "t-done": true },
        pendingApprovals: new Set(["t-att"]),
      },
      "dark",
      5000,
    );

    expect(snap.theme).toBe("dark");
    expect(snap.tasks.map((t) => [t.id, t.status])).toEqual([
      ["t-run", "running"],
      ["t-att", "attention"],
      ["t-done", "unread"],
    ]);
    const run = snap.tasks.find((t) => t.id === "t-run")!;
    expect(run.progress_done).toBe(1);
    expect(run.progress_total).toBe(3);
    expect(run.step).toBe("修改文件");
    const done = snap.tasks.find((t) => t.id === "t-done")!;
    expect(done.additions).toBe(142);
    expect(done.deletions).toBe(28);
  });
});

describe("WidgetApp v5 cloud & hangtag UI interactions", () => {
  it("keeps popover unmounted when not hovered and freezes idle state at 0 FPS", async () => {
    await act(async () => {
      root.render(
        <WidgetApp
          previewState={mkState()}
          previewSnapshot={{ theme: "light", tasks: [], updated_at: 1 }}
        />,
      );
    });
    expect(host.querySelector('[data-testid="widget-popover-cloud"]')).toBeNull();
    expect(host.querySelector('[data-testid="widget-popover-hangtag"]')).toBeNull();
    const stage = host.querySelector('[data-testid="widget-cat-stage"]')!;
    expect(stage.getAttribute("data-mode")).toBe("idle");
    expect(stage.getAttribute("data-animate")).toBe("false");
    expect(stage.className).toContain("st-quiet");
    const cat = host.querySelector('[data-testid="widget-idle-cat"]')!;
    expect(cat.querySelector("circle[data-gaze]")).not.toBeNull();
    expect(cat.querySelector(".kitten-toy circle")?.getAttribute("r")).toBe("74");
    expect(cat.querySelector(".kitten-tail")).not.toBeNull();
    expect(stage.querySelector(".cat-floor-shadow")).toBeNull();
  });

  it("freezes juggle on ball hover, shows organic cloud with paw progress, and opens task on click", async () => {
    const onOpen = vi.fn();
    const tasks = [
      mkTask({ id: "t-codex", title: "新增桌面小组件原型", engine: "codex", step: "修改 Sidebar.tsx", progress_done: 3, progress_total: 5 }),
      mkTask({ id: "t-claude", title: "重构 Hub 飞书重连", engine: "claude", status: "attention", step: "cargo test -p hub" }),
      mkTask({ id: "t-gemini", title: "排查 Windows 边框", engine: "gemini", step: "搜索 widget.rs", progress_done: 2, progress_total: 5 }),
    ];
    await act(async () => {
      root.render(
        <WidgetApp
          previewState={mkState()}
          previewSnapshot={{ theme: "light", tasks, updated_at: 1 }}
          onPreviewOpenTask={onOpen}
        />,
      );
    });

    expect(host.querySelector('[data-testid="widget-popover-cloud"]')).toBeNull();
    const ball = host.querySelector('[data-testid="widget-ball-t-codex"]')!;
    await act(async () => {
      ball.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
      ball.dispatchEvent(new MouseEvent("mouseenter", { bubbles: false }));
    });

    const stage = host.querySelector('[data-testid="widget-cat-stage"]')!;
    expect(stage.className).toContain("is-paused");

    const cloud = host.querySelector('[data-testid="widget-popover-cloud"]')!;
    expect(cloud).not.toBeNull();
    expect(cloud.textContent).toContain("新增桌面小组件原型");
    expect(cloud.textContent).toContain("修改 Sidebar.tsx");
    expect(cloud.textContent).toContain("3/5");

    await act(async () => {
      cloud.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onOpen).toHaveBeenCalledWith("t-codex", null);
  });

  it("shows idle hover light feedback (perk-up + tail wag + idle cloud) and opens new task on click", async () => {
    const onOpen = vi.fn();
    await act(async () => {
      root.render(
        <WidgetApp
          previewState={mkState()}
          previewSnapshot={{ theme: "light", tasks: [], updated_at: 1 }}
          onPreviewOpenTask={onOpen}
        />,
      );
    });

    const stage = host.querySelector('[data-testid="widget-cat-stage"]')!;
    expect(stage.getAttribute("data-idle-hover")).toBe("false");
    expect(host.querySelector('[data-testid="widget-idle-cat"]')?.getAttribute("data-awake")).toBe("false");
    expect(host.querySelector('[data-testid="widget-popover-cloud"]')).toBeNull();

    const catBody = host.querySelector('[data-testid="widget-cat-body"]')!;
    await act(async () => {
      catBody.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
      catBody.dispatchEvent(new MouseEvent("mouseenter", { bubbles: false }));
    });

    expect(stage.getAttribute("data-idle-hover")).toBe("true");
    expect(host.querySelector('[data-testid="widget-idle-cat"]')?.getAttribute("data-awake")).toBe("true");
    expect(stage.className).toContain("is-idle-hov");
    const idleCloud = host.querySelector('[data-testid="widget-popover-cloud"]')!;
    expect(idleCloud).not.toBeNull();
    expect(idleCloud.textContent).toContain("Miaomo");
    expect(idleCloud.textContent).toContain("空闲中");
    expect(idleCloud.textContent).toContain("暂无进行中任务");
    expect(idleCloud.textContent).toContain("去派活");
    expect(idleCloud.textContent).not.toContain("蜷");
    expect(idleCloud.textContent).not.toContain("随时开工");

    await act(async () => {
      idleCloud.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onOpen).toHaveBeenCalledWith(null, "new_task");
  });

  it("renders handmade yarn hangtag mode for attention state and opens clicked ball directly", async () => {
    const onOpen = vi.fn();
    const attTask = mkTask({
      id: "t-att",
      title: "重构 Hub 飞书长连接退避",
      engine: "claude",
      status: "attention",
      step: "cargo test -p devpulse-hub",
    });
    await act(async () => {
      root.render(
        <WidgetApp
          previewState={mkState({
            config: { enabled: true, size: "md", popover_style: "hangtag", always_on_top: true, x: null, y: null },
          })}
          previewSnapshot={{ theme: "dark", tasks: [attTask], updated_at: 1 }}
          previewHoverKey="t-att"
          onPreviewOpenTask={onOpen}
        />,
      );
    });

    const tag = host.querySelector('[data-testid="widget-popover-hangtag"]')!;
    expect(tag).not.toBeNull();
    expect(tag.textContent).toContain("重构 Hub 飞书长连接退避");
    expect(tag.textContent).toContain("待审批");
    expect(tag.textContent).toContain("去确认");

    const ball = host.querySelector('[data-testid="widget-ball-t-att"]')!;
    await act(async () => {
      ball.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onOpen).toHaveBeenCalledWith("t-att", null);
  });

  it("renders unread completed cloud with +/- diff lines and failed cloud with exit code", async () => {
    const doneTask = mkTask({
      id: "t-done",
      title: "清理导出脱敏正则",
      engine: "antigravity",
      status: "unread",
      additions: 142,
      deletions: 28,
      files_changed: 3,
      ended_at: Date.now() - 10_000,
    });
    await act(async () => {
      root.render(
        <WidgetApp
          previewState={mkState()}
          previewSnapshot={{ theme: "dark", tasks: [doneTask], updated_at: 1 }}
          previewHoverKey="t-done"
        />,
      );
    });
    const cloud = host.querySelector('[data-testid="widget-popover-cloud"]')!;
    expect(cloud.textContent).toContain("清理导出脱敏正则");
    expect(cloud.textContent).toContain("+142");
    expect(cloud.textContent).toContain("-28");
    expect(cloud.textContent).toContain("看改动");

    const failTask = mkTask({
      id: "t-fail",
      title: "同步 Apifox 接口摘要",
      engine: "opencode",
      status: "failed",
      step: "ACP 进程异常中断",
      exit_code: 1,
    });
    await act(async () => {
      root.render(
        <WidgetApp
          previewState={mkState()}
          previewSnapshot={{ theme: "dark", tasks: [failTask], updated_at: 2 }}
          previewHoverKey="t-fail"
        />,
      );
    });
    const failCloud = host.querySelector('[data-testid="widget-popover-cloud"]')!;
    expect(failCloud.textContent).toContain("同步 Apifox 接口摘要");
    expect(failCloud.textContent).toContain("退出码 1");
    expect(failCloud.textContent).toContain("看报错");
  });
});

describe("前爪拨球与品牌毛线球", () => {
  it("线头固定在前爪，另一端随球移动", () => {
    expect(pawThread(0, { x: 1030, y: 524 }, 192)).toMatch(/^M855 798 C.* 1030 524$/);
    for (const count of [1, 2, 3]) {
      const span = count === 1 ? SINGLE_TOSS_CYCLE_MS : count * MULTI_TOSS_BEAT_MS;
      for (let ms = 0; ms < span; ms += 40) {
        const { balls, y, curl } = yarnPose(ms, count, "running");
        for (const ball of balls) {
          const d = pawThread(Math.min(0, (y - 625) / 32), ball, curl);
          const [x0, y0] = d.slice(1).split(" ").map(Number);
          expect(Math.hypot(x0 - 459, y0 - 798)).toBeCloseTo(396);
          expect(d.endsWith(` ${ball.x} ${ball.y}`)).toBe(true);
        }
      }
    }
  });

  it("起抛、落回和卸力共用舒缓拨球节拍", () => {
    const landMs = SINGLE_TOSS_LAUNCH_MS + SINGLE_TOSS_FLIGHT_MS;
    expect(SINGLE_TOSS_CYCLE_MS).toBeGreaterThanOrEqual(3600);
    expect(SINGLE_TOSS_FLIGHT_MS).toBeGreaterThanOrEqual(1000);
    expect(MULTI_TOSS_BEAT_MS).toBeGreaterThanOrEqual(1600);
    for (let ms = 0; ms <= SINGLE_TOSS_CYCLE_MS; ms += 10) {
      const { balls: [ball], y } = yarnPose(ms, 1, "running");
      if (ms > SINGLE_TOSS_LAUNCH_MS && ms < landMs) expect(ball.y).toBeLessThan(y);
      else expect(ball.y).toBeCloseTo(y);
    }
    expect(yarnPose(landMs, 1, "running").y).toBeLessThan(yarnPose(2060, 1, "running").y);
    expect(yarnPose(0, 1, "running")).toEqual(yarnPose(SINGLE_TOSS_CYCLE_MS, 1, "running"));
  });

  it("最大尺寸下，悬停放大也不会裁掉球顶", () => {
    const {winH, svgH} = WIDGET_STAGE_METRICS.lg;
    const top = winH - svgH - 6;
    let min = Infinity;
    for (let ms = 0; ms < SINGLE_TOSS_CYCLE_MS; ms += 2) {
      const {balls, radius} = yarnPose(ms, 1, "running");
      min = Math.min(min, top + (balls[0].y + 35 - radius * 1.035) * svgH / 935);
    }
    expect(min).toBeGreaterThan(0);
  });

  it("2、3 颗球轮流落回爪边，球体在周期内互不重叠", () => {
    for (const count of [2, 3]) {
      for (let ms = 0; ms < count * MULTI_TOSS_BEAT_MS; ms += 20) {
        const { balls, radius, y } = yarnPose(ms, count, "running");
        if (ms % MULTI_TOSS_BEAT_MS === 0) expect(balls.some(b => Math.abs(b.y - y) < .01)).toBe(true);
        for (let i = 0; i < balls.length; i++) {
          const a = balls[i], b = balls[(i + 1) % count];
          expect(Math.hypot(a.x - b.x, a.y - b.y)).toBeGreaterThan(2 * radius);
        }
      }
    }
  });

  it("各尺寸和展开方向的球心均可被原生窗口命中", () => {
    for (const size of ["sm", "md", "lg"] as const) {
      const m = WIDGET_STAGE_METRICS[size];
      for (const side of ["left", "right"] as const) {
        const regions = computeHitRegions({size, side, hasActiveBalls: true, hasHeadBall: true, hasPopover: false});
        const points = [{x:284,y:90}, {x:522,y:90}, {x:754,y:85}];
        for (let t = 0; t < 3 * MULTI_TOSS_BEAT_MS; t += 40) {
          for (const n of [1,2,3]) points.push(...yarnPose(t,n,"running").balls);
        }
        const missed = points.filter(p => {
          const dx = 8 + (p.x - 130) * m.svgW / 1160;
          const x = side === "left" ? m.winW - dx : dx;
          const y = m.winH - 6 - m.svgH + (p.y + 35) * m.svgH / 935;
          return !regions.some(r => r.kind === "circle" ? Math.hypot(r.cx-x,r.cy-y) <= r.r
            : x >= r.x && x <= r.x+r.w && y >= r.y && y <= r.y+r.h);
        });
        expect(missed).toEqual([]);
      }
    }
  });

  it("任务切换沿用同一只猫，回到空闲清除追球姿态", async () => {
    let head: Element | null = null;
    for (const status of ["running", "attention", "failed", "unread", "sleep"] as const) {
      const tasks = status === "sleep" ? [] : [mkTask({ id: "a", status, ended_at: Date.now() })];
      await act(async () => root.render(<WidgetApp previewState={mkState()}
        previewSnapshot={{ theme: "light", tasks, updated_at: Date.now() }} />));
      const cat = host.querySelector(".kitten")!;
      expect(cat.getAttribute("data-mood")).toBe(status);
      head ??= cat.querySelector(".kitten-head");
      expect(cat.querySelector(".kitten-head")).toBe(head);
      expect(cat.querySelector(".kitten-paws")).not.toBeNull();
      if (status === "sleep") expect(cat.querySelector("[data-lean]")?.hasAttribute("transform")).toBe(false);
    }
  });

  it("共用主界面图标并保留自定义引擎缩写", async () => {
    for (const engine of KNOWN_AGENT_YARN_TONES) expect(agentAsset(engine)).toBeTruthy();
    await act(async () => root.render(<WidgetApp previewState={mkState()}
      previewSnapshot={{ theme:"dark", tasks:[mkTask({ id:"external", engine:"bot:qa-runner", status:"attention" })], updated_at:1 }} />));
    expect(host.querySelector(".wgt-agent-fallback")?.textContent).toBe("QA");
    expect(host.querySelector(".wool-status.attention + .wool-symbol")).not.toBeNull();
    expect(host.querySelector("[data-tip]")?.getAttribute("d")).toBeTruthy();
  });
});
