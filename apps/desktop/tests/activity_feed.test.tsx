// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import type { TeamActivityItem } from "../src/api";
import { activityByline, buildActivityFeed, collapseBatchSyncActivities, isActivityRelatedToMe } from "../src/activityFeed";
import { TeamActivityFeed } from "../src/components/TeamActivityFeed";

let el: HTMLDivElement;
let root: Root;

beforeEach(() => {
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(() => {
  act(() => root.unmount());
  el.remove();
});

const findBtn = (re: RegExp) =>
  [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => re.test(b.textContent ?? ""));

function makeItem(overrides: Partial<TeamActivityItem>): TeamActivityItem {
  return {
    id: overrides.id ?? "cap:1",
    kind: overrides.kind ?? "capsule",
    ref_id: overrides.ref_id ?? "1",
    badge: overrides.badge ?? "#H-1",
    title: overrides.title ?? "测试胶囊",
    summary: overrides.summary ?? "指派给 鲍勃",
    status: overrides.status ?? "open",
    source_kind: "source_kind" in overrides ? overrides.source_kind : "manual",
    actor_id: "actor_id" in overrides ? overrides.actor_id : "u_alice",
    actor_name: overrides.actor_name ?? "爱丽丝",
    from_user: "from_user" in overrides ? overrides.from_user : "u_alice",
    to_user: "to_user" in overrides ? overrides.to_user : "u_bob",
    related_to_me: overrides.related_to_me,
    project_id: "project_id" in overrides ? (overrides.project_id ?? null) : "p1",
    project_name: "project_name" in overrides ? (overrides.project_name ?? null) : "主项目",
    source_url: overrides.source_url ?? null,
    at: overrides.at ?? 1_700_000_000_000,
  };
}

describe("activityFeed noise reduction", () => {
  it("falls back cleanly for legacy Hub items without related_to_me", () => {
    const me = { id: "u_bob", display_name: "鲍勃" };
    expect(
      isActivityRelatedToMe(
        makeItem({ actor_id: undefined, from_user: undefined, to_user: undefined, actor_name: "鲍勃" }),
        me,
      ),
    ).toBe(true);
    expect(
      isActivityRelatedToMe(
        makeItem({ actor_id: undefined, from_user: undefined, to_user: undefined, actor_name: "爱丽丝", summary: "指派给 鲍勃" }),
        me,
      ),
    ).toBe(true);
    expect(
      isActivityRelatedToMe(
        makeItem({ actor_id: undefined, from_user: undefined, to_user: undefined, actor_name: "飞书源同步", summary: "进入待认领池" }),
        me,
      ),
    ).toBe(false);
    expect(isActivityRelatedToMe(makeItem({ related_to_me: false, actor_name: "鲍勃" }), me)).toBe(false);
  });

  it("collapses same-source batch sync items within window into one expandable batch while leaving single items and separate windows intact", () => {
    const base = 1_700_000_000_000;
    const items: TeamActivityItem[] = [
      makeItem({ id: "cap:s1", kind: "intake", source_kind: "feishu_record", actor_name: "飞书源同步", title: "需求 A", at: base + 30_000 }),
      makeItem({ id: "cap:m1", kind: "capsule", source_kind: "manual", actor_name: "爱丽丝", title: "手动交接", at: base + 20_000 }),
      makeItem({ id: "cap:s2", kind: "intake", source_kind: "feishu_record", actor_name: "飞书源同步", title: "需求 B", at: base + 10_000 }),
      makeItem({ id: "cap:s3", kind: "intake", source_kind: "feishu_record", actor_name: "飞书源同步", title: "需求 C", at: base }),
      // 超过 10 分钟时间窗的另一次单独同步不合并
      makeItem({ id: "cap:s_old", kind: "intake", source_kind: "feishu_record", actor_name: "飞书源同步", title: "更早需求", at: base - 20 * 60_000 }),
    ];

    const collapsed = collapseBatchSyncActivities(items);
    expect(collapsed).toHaveLength(3);
    expect(collapsed[0].type).toBe("batch");
    if (collapsed[0].type === "batch") {
      expect(collapsed[0].items.map((x) => x.id)).toEqual(["cap:s1", "cap:s2", "cap:s3"]);
      expect(collapsed[0].title).toContain("飞书多维表批量同步");
      expect(collapsed[0].title).toContain("3 条提单");
    }
    expect(collapsed[1].type).toBe("single");
    expect(collapsed[2].type).toBe("single");
  });

  it("supports default mine scope, type filtering, recent N cap and expand-all toggle in UI", async () => {
    const base = 1_700_000_000_000;
    const me = { id: "u_bob", display_name: "鲍勃" };
    const items: TeamActivityItem[] = [
      ...Array.from({ length: 4 }, (_, i) =>
        makeItem({
          id: `cap:sync_${i}`,
          kind: "intake",
          source_kind: "feishu_record",
          actor_id: "feishu-sync",
          actor_name: "飞书源同步",
          from_user: "feishu-sync",
          to_user: null,
          related_to_me: false,
          title: `飞书批量缺陷 ${i + 1}`,
          at: base + 90_000 - i * 1000,
        }),
      ),
      ...Array.from({ length: 6 }, (_, i) =>
        makeItem({
          id: `cap:mine_${i}`,
          kind: i === 0 ? "kb" : "capsule",
          badge: i === 0 ? "知识沉淀" : `#H-${i + 1}`,
          title: i === 0 ? "我的知识规范" : `我的胶囊 ${i}`,
          related_to_me: true,
          at: base + 50_000 - i * 5000,
        }),
      ),
    ];

    // 1. 默认与我相关 + 最近 3 条，且选中态类与 aria-pressed 准确
    await act(async () => {
      root.render(
        <TeamActivityFeed items={items} me={me} scope="mine" onScopeChange={() => {}} defaultLimit={3} />,
      );
    });
    const mineBtn = findBtn(/^与我相关$/);
    const allScopeBtn = findBtn(/^全部动态$/);
    const initialAllKindBtn = findBtn(/^全部\d*$/);
    const capsuleKindBtn = findBtn(/^胶囊交接/);
    expect(mineBtn?.className).toContain("on");
    expect(mineBtn?.getAttribute("aria-pressed")).toBe("true");
    expect(allScopeBtn?.className).not.toContain("on");
    expect(allScopeBtn?.getAttribute("aria-pressed")).toBe("false");
    expect(initialAllKindBtn?.className).toContain("on");
    expect(initialAllKindBtn?.getAttribute("aria-pressed")).toBe("true");
    expect(capsuleKindBtn?.className).not.toContain("on");
    expect(capsuleKindBtn?.getAttribute("aria-pressed")).toBe("false");
    expect(el.textContent).toContain("我的知识规范");
    expect(el.textContent).toContain("我的胶囊 1");
    expect(el.textContent).toContain("我的胶囊 2");
    expect(el.textContent).not.toContain("我的胶囊 5");
    expect(el.textContent).not.toContain("飞书多维表批量同步");

    // 2. 点击展开全部 -> 全部 6 条可见
    const expandAllBtn = findBtn(/展开全部/);
    expect(expandAllBtn).toBeTruthy();
    await act(async () => expandAllBtn!.click());
    expect(el.textContent).toContain("我的胶囊 5");

    // 3. 类型筛选：仅看「知识沉淀」，验证选中态切换
    const kbChip = findBtn(/知识沉淀/);
    expect(kbChip).toBeTruthy();
    await act(async () => kbChip!.click());
    expect(kbChip?.className).toContain("on");
    expect(kbChip?.getAttribute("aria-pressed")).toBe("true");
    expect(initialAllKindBtn?.className).not.toContain("on");
    expect(initialAllKindBtn?.getAttribute("aria-pressed")).toBe("false");
    expect(el.textContent).toContain("我的知识规范");
    expect(el.textContent).not.toContain("我的胶囊 1");

    // 4. 切换「全部动态」+「全部类型」-> 4 条同源飞书同步合并为 1 条可展开记录
    await act(async () => {
      root.render(
        <TeamActivityFeed items={items} me={me} scope="all" onScopeChange={() => {}} defaultLimit={10} />,
      );
    });
    expect(findBtn(/^全部动态$/)?.className).toContain("on");
    expect(findBtn(/^全部动态$/)?.getAttribute("aria-pressed")).toBe("true");
    expect(findBtn(/^与我相关$/)?.className).not.toContain("on");
    expect(findBtn(/^与我相关$/)?.getAttribute("aria-pressed")).toBe("false");
    const allKindBtn = findBtn(/^全部\d*$/);
    expect(allKindBtn).toBeTruthy();
    await act(async () => allKindBtn!.click());
    expect(allKindBtn?.className).toContain("on");
    expect(allKindBtn?.getAttribute("aria-pressed")).toBe("true");

    const batchBtn = findBtn(/飞书多维表批量同步 · 4 条提单/);
    expect(batchBtn).toBeTruthy();
    expect(batchBtn!.getAttribute("aria-expanded")).toBe("false");
    expect(el.textContent).not.toContain("飞书批量缺陷 4");

    await act(async () => batchBtn!.click());
    expect(batchBtn!.getAttribute("aria-expanded")).toBe("true");
    expect(el.textContent).toContain("飞书批量缺陷 1");
    expect(el.textContent).toContain("飞书批量缺陷 4");
  });

  it("范围用分段控件、类型用无底色页签，空类型不显示数量且仍可选", async () => {
    const onScope = vi.fn();
    await act(async () => {
      root.render(<TeamActivityFeed items={[makeItem({ id: "a", kind: "capsule", related_to_me: true })]} scope="mine" onScopeChange={onScope} />);
    });
    expect(el.querySelector(".team-chip")).toBeNull();
    expect([...el.querySelectorAll(".seg button")].map((b) => b.textContent)).toEqual(["与我相关", "全部动态"]);
    expect([...el.querySelectorAll(".ftabs-l button")].map((b) => b.textContent)).toEqual(["全部1", "胶囊交接1", "任务认领", "飞书提单", "待认领池", "知识沉淀"]);
    await act(async () => findBtn(/^待认领池$/)!.click());
    expect(el.textContent).toContain("没有与你相关的「待认领池」动态");
    await act(async () => findBtn(/^显示全部类型$/)!.click());
    expect(el.querySelectorAll(".act-list .lrow")).toHaveLength(1);
    await act(async () => findBtn(/^全部动态$/)!.click());
    expect(onScope).toHaveBeenCalledWith("all");
  });

  it("加载中、失败、离线与真正为空各有说明，失败时保留旧内容并可重试", async () => {
    const retry = vi.fn();
    const show = (status: "loading" | "ready" | "error" | "offline", items: TeamActivityItem[] = []) =>
      act(async () => root.render(<TeamActivityFeed items={items} scope="all" onScopeChange={() => {}} status={status} onRetry={retry} />));
    await show("loading");
    expect(el.textContent).not.toContain("还没有团队动态");
    await show("offline");
    expect(el.textContent).toContain("团队中心离线");
    await show("ready");
    expect(el.textContent).toContain("还没有团队动态");
    await show("error");
    expect(el.textContent).toContain("动态加载失败");
    await act(async () => findBtn(/^重试$/)!.click());
    expect(retry).toHaveBeenCalledTimes(1);
    await show("error", [makeItem({ id: "a", title: "旧内容" })]);
    expect(el.textContent).toContain("动态刷新失败");
    expect(el.textContent).toContain("旧内容");
  });

  it("页签出现时不把整页滚动到动态区", async () => {
    const into = vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(() => {});
    await act(async () => root.render(<TeamActivityFeed items={[]} scope="all" onScopeChange={() => {}} />));
    expect(into).not.toHaveBeenCalled();
    into.mockRestore();
  });

  it("摘要已写明操作者时不重复人名", () => {
    expect(activityByline("林工", "林工 已认领处理")).toBe("林工 已认领处理");
    expect(activityByline("小美", "指派给 林工")).toBe("小美 · 指派给 林工");
    expect(activityByline("", "进入待认领池")).toBe("进入待认领池");
  });

  it("computes accurate kindCounts on scoped items", () => {
    const view = buildActivityFeed(
      [
        makeItem({ id: "1", kind: "capsule", related_to_me: true }),
        makeItem({ id: "2", kind: "claim", related_to_me: true }),
        makeItem({ id: "3", kind: "kb", related_to_me: false }),
      ],
      { scope: "mine", kind: "capsule", me: { id: "u_bob" }, defaultLimit: 5, expanded: false },
    );
    expect(view.kindCounts.all).toBe(2);
    expect(view.kindCounts.capsule).toBe(1);
    expect(view.kindCounts.claim).toBe(1);
    expect(view.kindCounts.kb).toBe(0);
    expect(view.visibleEntries).toHaveLength(1);
  });
});
