// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(async () => "config.json") }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type HubProject, type StoreItem } from "../src/api";
import { ModalHost } from "../src/components/Modals";
import { StoreSection } from "../src/pages/StoreSection";
import { decodeText, encodeText, fileChanges } from "../src/storePkg";
import { lineDiff } from "../src/textDiff";

const item = (o: Partial<StoreItem>): StoreItem => ({
  id: "i1", kind: "rule", scope: "general", project_id: null, project_name: null, slug: "r", name: "提交规范", summary: "用中文", author_id: "u2", author_name: "小林",
  author_active: true, forked_credit: null, latest_version: 1, agents: ["codex"], has_script: false, status: "listed", security: false, status_reason: null,
  recommended: false, created_at: 1, updated_at: 1, can_edit: false, can_moderate: false, ...o,
});
const manifest = { agents: ["codex"], files: [{ path: "RULE.md", script: false, sha256: "x", size: 6 }], format: 1, kind: "rule" };
let el: HTMLDivElement;
let root: Root;
let items: StoreItem[];
let features: string[];
const hub = () => vi.mocked(api.hub);
const button = (text: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].filter((b) => b.textContent?.includes(text)).at(-1);
const click = (text: string) => act(async () => { const b = button(text); if (!b) throw new Error("缺少按钮 " + text); b.click(); });
const type = (input: HTMLInputElement | HTMLTextAreaElement, v: string) => act(async () => {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, v);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const mount = (isAdmin = false) => act(async () => root.render(<>
  <StoreSection spaceId="a" isAdmin={isAdmin} projects={[{ id: "p1", name: "甲", is_member: true, archived_at: null }, { id: "p2", name: "乙", is_member: false, archived_at: null }] as HubProject[]} />
  <ModalHost /></>));

beforeEach(() => {
  items = [item({})];
  features = ["store"];
  vi.spyOn(api, "hub").mockImplementation(async (m, path) => {
    if (path === "/api/health") return { features };
    if (path.startsWith("/api/store/items?")) return { items, has_more: false };
    if (path.endsWith("/versions/1")) return { version: 1, manifest, files: [{ path: "RULE.md", content: encodeText("用中文写") }] };
    if (path === "/api/store/moderation") return { items: [{ id: "x", name: "专属", author_name: "小周", status: "listed", security: false }] };
    if (m === "POST" && path === "/api/store/items") return { item: items[0] };
    if (m === "GET") return { item: items[0], versions: [{ version: 1, digest: "d", changelog: "", published_at: 1 }] };
    return { ok: true };
  });
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.restoreAllMocks(); });

const oldHub = (health: object) => hub().mockImplementation(async (_m, path) => {
  if (path === "/api/health") return health;
  throw new Error("团队中心返回 404 Not Found");
});

test("正在运行的程序没有共享中心时，写明实际版本与缺少的能力，升级后可重新检测恢复", async () => {
  const normal = hub().getMockImplementation()!;
  oldHub({ version: "0.2.0", features: ["owner"] });
  await mount();
  expect(el.textContent).toContain("版本 0.2.0 · 未上报构建提交");
  expect(el.textContent).toContain("共享中心（store）");
  expect(el.textContent).toContain("超级管理员");
  expect(el.textContent).toContain("docker compose up -d --build");
  expect(button("上架")).toBeUndefined();
  hub().mockImplementation(normal);
  await click("重新检测");
  expect(el.textContent).toContain("提交规范");
  expect(button("上架")).toBeDefined();
});

test("能力列表是中间层缓存的旧内容、接口实际可用时照常显示", async () => {
  features = ["owner"];
  await mount();
  expect(el.textContent).toContain("提交规范");
});

test("程序具备共享中心但读取失败时显示真实原因，不误报版本过旧", async () => {
  oldHub({ version: "0.2.0", schema: 6, features: ["owner", "audit", "store"] });
  await mount();
  expect(el.textContent).toContain("404");
  expect(el.textContent).not.toContain("缺少能力");
});

test("上架须选范围并预览后才提交，只列已加入的项目", async () => {
  const check = vi.spyOn(api, "storeCheck").mockResolvedValue({ manifest, report: { findings: [], warning_digest: null } });
  await mount();
  await click("上架");
  await type(document.querySelector<HTMLInputElement>(".dialog input")!, "新规则");
  await type(document.querySelector<HTMLTextAreaElement>(".dialog textarea")!, "用中文写");
  expect(button("预览")!.disabled).toBe(true);
  await click("请选择范围");
  expect(button("乙")).toBeUndefined();
  await click("甲");
  await click("预览");
  expect(check).toHaveBeenCalledOnce();
  expect(hub().mock.calls.some(([m]) => m === "POST")).toBe(false);
  expect(document.querySelector(".dialog")!.textContent).toContain("仅「甲」成员可见");
  await click("确认发布");
  expect(hub()).toHaveBeenCalledWith("POST", "/api/store/items", expect.objectContaining({ name: "新规则", project_id: "p1", files: [{ path: "RULE.md", content: encodeText("用中文写") }] }), "a");
});

test("本机校验失败时内容不会发往 Hub", async () => {
  vi.spyOn(api, "storeCheck").mockRejectedValue("RULE.md 疑似包含敏感信息");
  await mount();
  await click("上架");
  await type(document.querySelector<HTMLInputElement>(".dialog input")!, "x");
  await type(document.querySelector<HTMLTextAreaElement>(".dialog textarea")!, "x");
  await click("请选择范围");
  await click("通用");
  await click("预览");
  expect(document.querySelector("[role=alert]")!.textContent).toContain("敏感信息");
  expect(hub().mock.calls.some(([m]) => m === "POST")).toBe(false);
});

test.each(["block", "warning"] as const)("预览展示 %s，只有明确确认的警告可发布", async (severity) => {
  const warning_digest = severity === "warning" ? "this-draft" : null;
  vi.spyOn(api, "storeCheck").mockResolvedValue({
    manifest, report: { findings: [{ severity, code: "example", location: "文件 1 的内容", message: "风险类型" }], warning_digest },
  });
  await mount();
  await click("上架");
  await type(document.querySelector<HTMLInputElement>(".dialog input")!, "规则");
  await type(document.querySelector<HTMLTextAreaElement>(".dialog textarea")!, "正文");
  await click("请选择范围");
  await click("通用");
  await click("预览");
  expect(document.querySelector("[aria-label=安全扫描结果]")!.textContent).toContain("风险类型");
  expect(button("确认发布")!.disabled).toBe(true);
  await click("确认发布");
  expect(hub().mock.calls.some(([m]) => m === "POST")).toBe(false);
  if (severity === "warning") {
    await act(async () => document.querySelector<HTMLInputElement>(".dialog input[type=checkbox]")!.click());
    expect(button("确认发布")!.disabled).toBe(false);
    await click("返回修改");
    await click("预览");
    expect(button("确认发布")!.disabled).toBe(true);
    await act(async () => document.querySelector<HTMLInputElement>(".dialog input[type=checkbox]")!.click());
    await click("确认发布");
    expect(hub()).toHaveBeenCalledWith("POST", "/api/store/items", expect.objectContaining({ warning_digest }), "a");
  } else {
    expect(document.querySelector(".dialog .out")).toBeNull();
  }
});

test("普通成员无管理操作；管理侧下架须填理由", async () => {
  await mount();
  await click("提交规范");
  expect(document.querySelector(".dialog .out")!.textContent).toBe("用中文写");
  expect(document.querySelector(".dialog [aria-label=更多操作]")).toBeNull();
  expect(button("发布新版本")).toBeUndefined();
  await act(async () => root.unmount());
  root = createRoot(el);
  items = [item({ can_moderate: true })];
  await mount(true);
  await click("提交规范");
  await act(async () => document.querySelector<HTMLElement>(".dialog [aria-label=更多操作]")!.click());
  expect(button("修改名称")).toBeUndefined();
  await click("下架…");
  await type([...document.querySelectorAll<HTMLInputElement>(".dialog input")].at(-1)!, "内容过期");
  await click("确认下架");
  expect(hub()).toHaveBeenCalledWith("POST", "/api/store/items/i1/status", { action: "remove", reason: "内容过期" }, "a");
});

test("下架其他项目的条目：普通成员没有入口，管理员只看到标题与发布者", async () => {
  await mount();
  expect(el.textContent).toContain("提交规范");
  expect(button("其他项目的条目")).toBeUndefined();
  expect(hub().mock.calls.some(([, path]) => path === "/api/store/moderation")).toBe(false);
  await act(async () => root.unmount());
  root = createRoot(el);
  await mount(true);
  await click("下架其他项目的条目");
  expect(document.querySelector(".dialog")!.textContent).toContain("只有管理员能看到这个入口");
  const row = [...document.querySelectorAll(".dialog .contact")].at(-1)!;
  expect(row.textContent).toBe("专属小周下架标记安全问题");
});

test("发新版本时预览列出每个文件的变化，并默认显示与最新版的差异", async () => {
  items = [item({ can_edit: true })];
  vi.spyOn(api, "storeCheck").mockResolvedValue({ manifest, report: { findings: [], warning_digest: null } });
  await mount();
  await click("提交规范");
  await click("发布新版本");
  await type(document.querySelector<HTMLTextAreaElement>(".dialog textarea")!, "用英文写");
  await click("预览");
  expect(document.querySelector(".store-files")!.textContent).toContain("修改");
  expect(document.querySelector(".dl.del")!.textContent).toContain("用中文写");
  expect(document.querySelector(".dl.add")!.textContent).toContain("用英文写");
  await click("全文");
  expect(document.querySelector(".store-body .out")!.textContent).toBe("用英文写");
});

test("从本机导入：勾选多项后逐条上架，本机路径不上传；超限项不可选", async () => {
  const row = { kind: "rule" as const, agents: ["claude"], source: "user" as const, description: "", bytes: 9, blocked: null, mcp: null };
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "storeLocalList").mockResolvedValue([
    { ...row, name: "commit", path: "~/.claude/rules/commit.md", raw_path: "/本机/commit.md" },
    { ...row, name: "", path: "~/.claude/CLAUDE.md", raw_path: "/本机/CLAUDE.md" },
    { ...row, name: "big", path: "~/.claude/rules/big.md", raw_path: "/本机/big.md", blocked: "超过 64 KiB" },
  ]);
  const read = vi.spyOn(api, "storeLocalRead").mockResolvedValue({ name: "", files: [{ path: "RULE.md", content: encodeText("本机规则") }] });
  vi.spyOn(api, "storeCheck").mockResolvedValue({ manifest, report: { findings: [], warning_digest: null } });
  await mount();
  await click("上架");
  await click("从本机导入");
  const boxes = () => [...document.querySelectorAll<HTMLInputElement>(".store-local input")];
  expect(boxes().map((b) => b.disabled)).toEqual([false, false, true]);
  await act(async () => { boxes()[0].click(); });
  await act(async () => { boxes()[1].click(); });
  await click("导入所选");
  expect(read).toHaveBeenCalledTimes(2);
  expect(document.querySelector(".dialog")!.textContent).toContain("第 1 / 2 项");
  expect(document.querySelector<HTMLInputElement>(".dialog input")!.value).toBe("commit");
  expect(document.querySelector<HTMLTextAreaElement>(".dialog textarea")!.value).toBe("本机规则");
  await click("请选择范围");
  await click("通用");
  await click("预览");
  await click("确认发布");
  const sent = hub().mock.calls.find(([m]) => m === "POST")![2];
  expect(sent).toMatchObject({ name: "commit", agents: ["claude"] });
  expect(JSON.stringify(sent)).not.toContain("本机/");
  // 第二项：固定文件名不预填名称，可跳过
  expect(document.querySelector(".dialog")!.textContent).toContain("第 2 / 2 项");
  expect(document.querySelector<HTMLInputElement>(".dialog input")!.value).toBe("");
});

test("MCP 只提交变量名与模板；团队中心未升级时不能上架", async () => {
  const stdio = { transport: "stdio" as const, command: "npx", args: ["-y", "db-mcp@1.0.0"], url: "", env: [{ key: "DB_DSN", note: "只读账号", required: true }], headers: [] };
  vi.spyOn(api, "storeCheck").mockResolvedValue({ manifest: { agents: ["codex"], files: [], format: 1, kind: "mcp", mcp: stdio }, report: { findings: [], warning_digest: null } });
  await mount();
  await click("上架");
  await click("MCP");
  expect(document.querySelector(".dialog")!.textContent).toContain("还不支持 MCP 条目");
  await act(async () => root.unmount());
  root = createRoot(el);
  features = ["store", "store_mcp"];
  await mount();
  await click("上架");
  await click("MCP");
  await type(document.querySelector<HTMLInputElement>(".dialog input")!, "数据库");
  await type(document.querySelector<HTMLInputElement>("[aria-label=启动命令]")!, "npx");
  await type(document.querySelector<HTMLTextAreaElement>("[aria-label=参数]")!, "-y\ndb-mcp@1.0.0");
  await click("添加变量");
  await type(document.querySelector<HTMLInputElement>("[aria-label=变量名]")!, "DB_DSN");
  await type(document.querySelector<HTMLInputElement>("[aria-label=用途]")!, "只读账号");
  await click("请选择范围");
  await click("通用");
  await click("预览");
  expect(api.storeCheck).toHaveBeenCalledWith("mcp", expect.anything(), [], expect.anything(), stdio);
  expect(document.querySelector(".store-body .out")!.textContent).toContain("DB_DSN（必填） 只读账号");
  await click("确认发布");
  expect(hub()).toHaveBeenCalledWith("POST", "/api/store/items", expect.objectContaining({ kind: "mcp", files: [], mcp: stdio }), "a");
});

test("历史版本：列出发布者、哈希与扫描结论，可看改动；作者可回滚", async () => {
  features = ["store", "store_history"];
  items = [item({ can_edit: true, latest_version: 2 })];
  const normal = hub().getMockImplementation()!;
  hub().mockImplementation(async (m, path, ...rest) => {
    if (path.endsWith("/versions/2")) return { version: 2, manifest, files: [{ path: "RULE.md", content: encodeText("用英文写") }] };
    if (path.endsWith("/rollback/scan")) return { report: { findings: [{ severity: "warning", code: "public_ip", location: "正文", message: "公网 IP" }], warning_digest: "rollback-1" } };
    if (path.startsWith("/api/audit")) return { logs: [{ seq: 2, at: 1, actor_name: "小林", action: "store.version", target_id: "i1", detail: { name: "提交规范", version: 2 } }, { seq: 1, at: 1, actor_name: "小周", action: "store.publish", target_id: "其他", detail: { name: "无关" } }] };
    if (m === "GET" && path === "/api/store/items/i1") return { item: items[0], versions: [
      { version: 2, digest: "b".repeat(64), changelog: "改用英文", published_at: 2, published_by: "小林", scan: [] },
      { version: 1, digest: "a".repeat(64), changelog: "", published_at: 1, published_by: "小林", scan: null }] };
    return normal(m, path, ...rest);
  });
  await mount();
  await click("提交规范");
  await click("历史版本 2");
  const rows = [...document.querySelectorAll(".store-hist > li")].map((r) => r.textContent!);
  expect(rows[0]).toContain("bbbbbbbbbbbb");
  expect(rows[0]).toContain("扫描无命中");
  expect(rows[1]).toContain("发布时未扫描");
  await act(async () => document.querySelector<HTMLElement>(".store-hist button")!.click());
  expect(document.querySelector(".dl.add")!.textContent).toContain("用英文写");
  expect(document.querySelector(".dl.del")!.textContent).toContain("用中文写");
  await click("回滚到此版");
  await click("确认回滚");
  expect(hub()).toHaveBeenCalledWith("POST", "/api/store/items/i1/rollback", { version: 1, warning_digest: "rollback-1" }, "a");
  await click("操作记录");
  expect(document.querySelector(".audit-list")!.textContent).toContain("发布 「提交规范」 第 2 版");
  expect(document.querySelector(".audit-list")!.textContent).not.toContain("无关");
});

test("我的上架只列自己的条目；安装记录只保存在本机且不统计人数", async () => {
  items = [item({}), item({ id: "i2", name: "我的规则", can_edit: true })];
  await mount();
  await click("我的上架");
  expect([...el.querySelectorAll(".store-row b")].map((b) => b.textContent)).toEqual(["我的规则"]);
  await click("安装记录");
  expect(el.textContent).toContain("不统计安装人数");
  expect(el.querySelector(".store-row")).toBeNull();
});

test("缺少必填项时说明还差什么", async () => {
  await mount();
  await click("上架");
  expect(document.querySelector(".store-lack")!.textContent).toBe("还需填写：名称、谁能看到、规则正文");
});

test("文件变化：区分新增、修改、删除、未变；差异行号正确", () => {
  const pack = (o: Record<string, string>) => ({ manifest: { ...manifest, kind: "skill", files: Object.keys(o).map((path) => ({ path, script: false, sha256: "", size: 1 })) }, files: Object.entries(o).map(([path, content]) => ({ path, content })) });
  expect(fileChanges(pack({ a: "1", b: "2", d: "4" }), pack({ a: "1", b: "x", c: "3" })).map((f) => f.path + ":" + f.state)).toEqual(["b:changed", "d:added", "c:removed", "a:same"]);
  expect(lineDiff("a\n", "a\n")).toBe("");
  expect(lineDiff("1\n2\n3\n4\n5\n6\n", "1\n2\n3\n4\nx\n6\n", 1)).toBe("@@ -4,3 +4,3 @@\n 4\n-5\n+x\n 6");
  expect(lineDiff("", "a\nb")).toBe("@@ -1,0 +1,2 @@\n+a\n+b");
});

test("文本编解码：保留中文，识别二进制", () => {
  expect(decodeText(encodeText("中文 ✓"))).toBe("中文 ✓");
  expect(decodeText(btoa("\xff\xfe"))).toBeNull();
});

test("MCP 多服务导入只预览选中的白名单字段，确认后发送同一份模板", async () => {
  features = ["store", "store_mcp"];
  vi.spyOn(api, "storeReadMcp").mockResolvedValue([
    { name: "远端", template: { transport: "http", url: "https://example.org", args: [], command: "", env: [], headers: [] } },
    { name: "本地示例", template: { transport: "stdio", command: "tool", args: ["a b", "-y"], env: [{ key: "API_KEY", note: "", required: true }], headers: [], url: "" } },
  ]);
  const check = vi.spyOn(api, "storeCheck").mockImplementation(async (_, agents, files, _metadata, mcp) => ({
    manifest: { ...manifest, agents, kind: "mcp", files: [], mcp: mcp! }, report: { findings: [], warning_digest: null },
  }));
  await mount();
  await click("上架");
  await click("MCP");
  await click("导入 JSON 配置");
  await click("本地示例");
  await click("请选择范围");
  await click("通用");
  await click("预览");
  const mcp = check.mock.calls[0][4];
  expect(mcp).toEqual({ transport: "stdio", command: "tool", args: ["a b", "-y"], env: [{ key: "API_KEY", note: "", required: true }], headers: [], url: "" });
  expect(hub().mock.calls.some(([m]) => m === "POST")).toBe(false);
  await click("确认发布");
  expect(hub()).toHaveBeenCalledWith("POST", "/api/store/items", expect.objectContaining({ name: "本地示例", kind: "mcp", files: [], mcp }), "a");
});

test("安装需要本机预览与摘要，再次核对 Hub 版本，安装操作不上报", async () => {
  const install = vi.spyOn(api, "storeInstall").mockImplementation(async (r) => {
    if (r.action === "list") return { agents: ["codex"], active: [], history: [] };
    return { target: "~/.codex/AGENTS.md", token: "previewed", warnings: [], before: "", after: "用中文写", report: { findings: [] } };
  });
  await mount();
  await click("提交规范");
  await click("安装第 1 版");
  expect(document.body.textContent).toContain("~/.codex/AGENTS.md");
  expect(install.mock.calls.some(([r]) => r.action === "apply")).toBe(false);
  await click("确认安装");
  expect(install.mock.calls.find(([r]) => r.action === "apply")?.[0]).toMatchObject({ token: "previewed", package: { agent: "codex", digest: "d" } });
  expect(hub().mock.calls.every(([m]) => m === "GET")).toBe(true);
});

test("钉住后隐藏更新提示，操作历史保留已卸载记录", async () => {
  items = [item({ latest_version: 3 })];
  const entry = { item: "i1", agent: "codex", name: "提交规范", version: 1, kind: "rule", pinned: true, id: "local" };
  vi.spyOn(api, "storeInstall").mockResolvedValue({ agents: ["codex"], active: [entry], history: [{ ...entry, action: "卸载", at: 1 }] });
  await mount();
  await click("安装记录");
  expect(el.textContent).toContain("已钉住");
  expect(el.textContent).toContain("本机操作历史");
  expect(el.textContent).not.toContain("有新版");
});

test("MCP 本机填值只交给安装请求，不出现在 Hub 调用中", async () => {
  items = [item({ kind: "mcp", name: "示例连接器" })];
  const mcp = { transport: "stdio", command: "tool", args: ["--verbose"], env: [{ key: "DEMO", required: true }], headers: [], url: "" };
  const original = hub().getMockImplementation()!;
  hub().mockImplementation(async (method, path, data, space) => path.endsWith("/versions/1")
    ? { version: 1, manifest: { ...manifest, kind: "mcp", files: [], mcp }, files: [] } : original(method, path, data, space));
  const install = vi.spyOn(api, "storeInstall").mockImplementation(async (r) => r.action === "list"
    ? { agents: ["codex"], active: [], history: [] } : { target: "DevPulse", token: "checked", warnings: [], report: { findings: [] } });
  await mount();
  await click("示例连接器");
  await click("安装第 1 版");
  expect(button("确认安装")?.disabled).toBe(true);
  await type(document.querySelector<HTMLInputElement>('.dialog input[type=password]')!, "only-on-device");
  await act(async () => { [...document.querySelectorAll<HTMLInputElement>('.dialog input[type=checkbox]')].at(-1)!.click(); });
  await click("确认安装");
  expect(install.mock.calls.find(([r]) => r.action === "apply")?.[0]).toMatchObject({ action: "apply", values: { DEMO: "only-on-device" } });
  expect(JSON.stringify(hub().mock.calls)).not.toContain("only-on-device");
});
