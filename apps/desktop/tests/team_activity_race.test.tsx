// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";

const calls: { url: string; ok: (v: unknown) => void; bad: (e: unknown) => void }[] = [];
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: { hub: (_m: string, url: string) => new Promise((ok, bad) => calls.push({ url, ok, bad })) },
  onHubEvent: () => Promise.resolve(() => {}),
}));

import { useTeamActivity } from "../src/overview/useTeamActivity";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;

test("快速切换范围时晚到的旧结果不覆盖新范围，失败与离线可区分", async () => {
  const el = document.createElement("div");
  const root = createRoot(el);
  function Probe({ scope, on = true }: { scope: "mine" | "all"; on?: boolean }) {
    const a = useTeamActivity("t1", on, scope);
    return <p>{a.status}:{a.items.map((i) => i.id).join()}</p>;
  }
  await act(async () => root.render(<Probe scope="mine" />));
  await act(async () => root.render(<Probe scope="all" />));
  expect(el.textContent).toBe("loading:");
  await act(async () => calls[1].ok({ activity: [{ id: "new" }] }));
  await act(async () => calls[0].ok({ activity: [{ id: "old" }] }));
  expect(calls.map((c) => c.url.split("scope=")[1])).toEqual(["mine", "all"]);
  expect(el.textContent).toBe("ready:new");

  await act(async () => root.render(<Probe scope="mine" />));
  await act(async () => calls[2].bad(new Error("x")));
  expect(el.textContent).toBe("error:");
  await act(async () => root.render(<Probe scope="mine" on={false} />));
  expect(el.textContent).toBe("offline:");
  await act(async () => root.unmount());
});
