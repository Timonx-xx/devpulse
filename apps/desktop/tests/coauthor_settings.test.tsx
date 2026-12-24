// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { api, type CoAuthorEntry } from "../src/api";
import { CoAuthorSection } from "../src/pages/AgentsSection";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

test("Agent 署名映射表支持查看、编辑与新增自定义映射", async () => {
  let table: CoAuthorEntry[] = [
    {
      key: "codex",
      agent_id: "codex",
      model: null,
      display_name: "Codex",
      email: "noreply@openai.com",
      builtin: true,
      customized: false,
      note: "OpenAI 公开 noreply 邮箱",
    },
    {
      key: "antigravity/gemini-4-neon-high",
      agent_id: "antigravity",
      model: "gemini-4-neon-high",
      display_name: "Antigravity / Gemini Neon (High)",
      email: "antigravity-neon@devpulse.local",
      builtin: true,
      customized: false,
      note: "Antigravity Neon 模型",
    },
  ];
  vi.spyOn(api, "coauthorsList").mockImplementation(async () => table.map((e) => ({ ...e })));
  const saveSpy = vi.spyOn(api, "coauthorsSave").mockImplementation(async (entry) => {
    const key = entry.model ? `${entry.agent_id}/${entry.model}` : entry.agent_id;
    const saved: CoAuthorEntry = {
      ...entry,
      key,
      email: entry.email || `${entry.agent_id}@devpulse.local`,
      customized: true,
    };
    const idx = table.findIndex((x) => x.key === key);
    if (idx >= 0) table[idx] = saved;
    else table = [...table, saved];
    return table.map((e) => ({ ...e }));
  });
  const resetSpy = vi.spyOn(api, "coauthorsReset").mockImplementation(async (key) => {
    if (key === "codex") {
      table[0] = { ...table[0], display_name: "Codex", email: "noreply@openai.com", customized: false };
    }
    return table.map((e) => ({ ...e }));
  });

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<CoAuthorSection />));
    expect(el.textContent).toContain("Co-authored-by: Codex <noreply@openai.com>");
    expect(el.textContent).toContain("Co-authored-by: Antigravity / Gemini Neon (High) <antigravity-neon@devpulse.local>");

    // 编辑第一条（codex）
    const editBtn = [...el.querySelectorAll("button")].find((b) => b.textContent === "编辑")!;
    await act(async () => editBtn.click());
    const nameInput = el.querySelector<HTMLInputElement>('input[aria-label="编辑 codex 显示名"]')!;
    const setInput = (input: HTMLInputElement, val: string) => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(input, val);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    };
    await act(async () => setInput(nameInput, "Codex Team"));
    const saveBtn = [...el.querySelectorAll("button")].find((b) => b.textContent === "保存")!;
    await act(async () => saveBtn.click());
    expect(saveSpy).toHaveBeenCalledWith(expect.objectContaining({ key: "codex", display_name: "Codex Team" }));
    expect(el.textContent).toContain("Co-authored-by: Codex Team <noreply@openai.com>");

    // 恢复默认
    const resetBtn = [...el.querySelectorAll("button")].find((b) => b.textContent === "恢复默认")!;
    await act(async () => resetBtn.click());
    expect(resetSpy).toHaveBeenCalledWith("codex");

    // 新增自定义 Agent 署名
    const addToggle = [...el.querySelectorAll("button")].find((b) => b.textContent?.includes("新增映射"))!;
    await act(async () => addToggle.click());
    await act(async () => {
      setInput(el.querySelector<HTMLInputElement>('input[aria-label="新增署名 Agent ID"]')!, "my-acp");
      setInput(el.querySelector<HTMLInputElement>('input[aria-label="新增署名显示名"]')!, "My ACP");
    });
    const submitNew = [...el.querySelectorAll("button")].find((b) => b.textContent === "保存映射")!;
    await act(async () => submitNew.click());
    expect(el.textContent).toContain("Co-authored-by: My ACP <my-acp@devpulse.local>");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});
