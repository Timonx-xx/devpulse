import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));

import { AUDIT_FILTER_OPTIONS, auditText } from "../src/components/TeamOwner";

/** Hub 源码里写入的全部审计动作名 */
function hubActions() {
  const dir = fileURLToPath(new URL("../../../crates/devpulse-hub/src", import.meta.url));
  const found = new Set<string>();
  for (const f of readdirSync(dir, { recursive: true }).filter((f) => f.endsWith(".rs"))) {
    const src = readFileSync(join(dir, f), "utf8");
    // 覆盖 audit::log(…) 直接传入与经变量、封装函数传入的动作名
    for (const m of src.matchAll(/"((?:capsule|capsule_storage|member|owner|migration|store|project|team|kb)\.[a-z_]+)"/g)) {
      if (!/\.(updated|stream_updated)$/.test(m[1])) found.add(m[1]);
    }
  }
  expect(found.size).toBeGreaterThan(40);
  return [...found];
}

test("Hub 写入的每个审计动作都有中文描述", () => {
  expect(hubActions().filter((a) => auditText({ action: a, detail: {} }) === a)).toEqual([]);
});

test("动作筛选与 Hub 写入的动作一一对应，同组内名称不重复", () => {
  const options = AUDIT_FILTER_OPTIONS.filter((o) => o.value);
  expect(options.map((o) => o.value).sort()).toEqual(hubActions().sort());
  const names = options.map((o) => `${o.group}/${o.label}`);
  expect(new Set(names).size).toBe(names.length);
});
